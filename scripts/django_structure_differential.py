# /// script
# requires-python = ">=3.11"
# ///
"""Compare `by/djangoStructure` with what django itself reports for the same project.

`by` answers the request without running anything; django answers by being set up. This asks a
real `by server` for the structure of a project, has the project's own python set django up and
read its registries, and prints what each has that the other lacks:

    uv run --no-project scripts/django_structure_differential.py path/to/by path/to/project
        --python path/to/project/.venv/bin/python [--settings mysite.settings]
        [--edit polls/views.py:34:"    pass"]

What is compared is what django keeps a registry of once it is set up:

- the installed apps, by label and name, in order (`apps.get_app_configs()`)
- the concrete models of each app (`apps.get_models()`); `by` lists abstract models too, flagged,
  and those are left out of the comparison
- each model's own fields, auto-created ones left out (`_meta.local_fields` and
  `local_many_to_many`), with the field class, and for a relation its kind, its target's label and
  its reverse accessor (`remote_field.get_accessor_name()`)
- the admin registry (`admin.site._registry`): each model with the class registering it, or
  django's default `ModelAdmin`
- the management commands, with the label of the app defining each (`get_commands()`)
- `DATABASES`, as the settings write it
- the url tree: each route the resolver serves with the view handling it, for views in the
  project's own apps
- the receivers of django's own model signals, for receivers in the project's own apps

Every section is printed in both directions, "django has, we lack" and "we have, django lacks",
even when both are empty. The exit status is 1 when any section differs.
"""

from __future__ import annotations

import argparse
import json
import os
import queue
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any

DJANGO_SIDE = r"""
import json, os, sys
project, settings = sys.argv[1], sys.argv[2]
sys.path.insert(0, project)
os.environ["DJANGO_SETTINGS_MODULE"] = settings
import django
django.setup()
from django.apps import apps
from django.conf import settings as conf
from django.core.management import get_commands
from django.db.models import signals
from django.urls import URLPattern, URLResolver, get_resolver

project_path = os.path.realpath(project)
venv_paths = [os.path.realpath(path) for path in sys.path if "site-packages" in path]


def own_app(module):
    config = apps.get_containing_app_config(module)
    if config is None:
        return None
    path = os.path.realpath(config.path)
    if not path.startswith(project_path + os.sep):
        return None
    if any(path.startswith(venv + os.sep) for venv in venv_paths):
        return None
    return config


out = {"apps": [[config.label, config.name] for config in apps.get_app_configs()]}

models = []
for model in apps.get_models():
    fields = []
    for field in model._meta.local_fields + model._meta.local_many_to_many:
        if field.auto_created:
            continue
        entry = {"name": field.name, "kind": type(field).__name__}
        if field.is_relation and field.related_model is not None:
            if field.many_to_many:
                kind = "manyToMany"
            elif field.one_to_one:
                kind = "oneToOne"
            else:
                kind = "foreignKey"
            related = field.related_model
            entry["relation"] = {
                "kind": kind,
                "target": related._meta.label if not isinstance(related, str) else related,
                "relatedName": field.remote_field.get_accessor_name(),
            }
        fields.append(entry)
    models.append({"label": model._meta.label, "fields": fields})
out["models"] = models

registry = {}
if apps.is_installed("django.contrib.admin"):
    from django.contrib import admin
    for model, model_admin in admin.site._registry.items():
        cls = type(model_admin)
        registry[model._meta.label] = (
            None if cls.__module__ == "django.contrib.admin.options" and cls.__name__ == "ModelAdmin"
            else cls.__name__
        )
out["registry"] = registry

labels = {config.name: config.label for config in apps.get_app_configs()}
out["commands"] = {
    name: ("django" if app == "django.core" else labels.get(app, app))
    for name, app in get_commands().items()
}

databases = []
for alias, entry in conf.DATABASES.items():
    databases.append({
        "alias": alias,
        **{key.lower(): str(entry[key]) for key in ("ENGINE", "NAME", "HOST", "PORT", "USER")
           if key in entry and entry[key] not in ("", None)},
    })
out["databases"] = databases


def walk(patterns, prefix):
    for pattern in patterns:
        part = str(pattern.pattern)
        if pattern.pattern.__class__.__name__ == "RegexPattern":
            part = part.removeprefix("^").removesuffix("$")
        if isinstance(pattern, URLResolver):
            yield from walk(pattern.url_patterns, prefix + part)
        elif isinstance(pattern, URLPattern):
            callback = pattern.callback
            view = getattr(callback, "view_class", callback)
            yield view, "/" + prefix + part


def routes():
    found = []
    for view, path in walk(get_resolver().url_patterns, ""):
        module = getattr(view, "__module__", None)
        if module is None or own_app(module) is None:
            continue
        found.append([view.__qualname__.rsplit(".", 1)[-1], path])
    return found


# importing the urlconf runs the project's views modules, which may need a service running
try:
    out["routes"] = routes()
except Exception as error:
    out["routes"] = {"error": f"{type(error).__name__}: {error}"}

senders = {id(model): model._meta.label for model in apps.get_models()}
receivers = []
for name in ("pre_init", "post_init", "pre_save", "post_save", "pre_delete", "post_delete",
             "m2m_changed", "pre_migrate", "post_migrate", "class_prepared"):
    signal = getattr(signals, name)
    for key, reference, *_ in signal.receivers:
        receiver = reference() if callable(reference) and not hasattr(reference, "__code__") else reference
        if receiver is None:
            continue
        module = getattr(receiver, "__module__", None)
        if module is None or own_app(module) is None:
            continue
        sender = senders.get(key[1])
        receivers.append([name, receiver.__name__, sender])
out["receivers"] = receivers
print(json.dumps(out))
"""


class Server:
    """A `by server` on the other end of a pipe, with its output drained."""

    def __init__(self, by: Path, root: Path):
        # `uv run` points `VIRTUAL_ENV` at the environment it runs this script in, which `by`
        # would take over the project's own
        environment = {
            name: value for name, value in os.environ.items() if name != "VIRTUAL_ENV"
        }
        self.process = subprocess.Popen(
            [by, "server"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            cwd=root,
            env=environment,
        )
        stdin, stdout = self.process.stdin, self.process.stdout
        if stdin is None or stdout is None:
            raise RuntimeError("the server started without the pipes it was given")
        self.stdin, self.stdout = stdin, stdout
        self.messages: queue.Queue[dict[str, Any]] = queue.Queue()
        self.reader = threading.Thread(target=self._read_forever, daemon=True)
        self.reader.start()
        self.next_id = 0

    def _read_forever(self):
        while True:
            length = None
            while True:
                line = self.stdout.readline()
                if not line:
                    return
                line = line.strip()
                if not line:
                    break
                if line.lower().startswith(b"content-length:"):
                    length = int(line.split(b":")[1])
            if length is None:
                return
            self.messages.put(json.loads(self.stdout.read(length)))

    def send(self, message: dict[str, Any]):
        body = json.dumps(message).encode()
        self.stdin.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
        self.stdin.flush()

    def request(self, method: str, params: Any, timeout: float) -> Any:
        self.next_id += 1
        request_id = self.next_id
        self.send(
            {"jsonrpc": "2.0", "id": request_id, "method": method, "params": params}
        )
        deadline = time.monotonic() + timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"{method} was not answered in {timeout}s")
            message = self.messages.get(timeout=remaining)
            if message.get("id") == request_id and "method" not in message:
                if "error" in message:
                    raise RuntimeError(f"{method} failed: {message['error']}")
                return message.get("result")
            if "method" in message and "id" in message:
                # a request of the server's own, such as for the client's configuration
                self.send({"jsonrpc": "2.0", "id": message["id"], "result": None})

    def close(self):
        try:
            self.request("shutdown", None, timeout=30)
            self.send({"jsonrpc": "2.0", "method": "exit"})
            self.process.wait(timeout=30)
        except (TimeoutError, RuntimeError, subprocess.TimeoutExpired, queue.Empty):
            self.process.kill()
            self.process.wait()


def by_structure(
    by: Path, root: Path, timeout: float, edit: str | None
) -> tuple[Any, float]:
    """`by/djangoStructure` of the project at `root`, with how long it took to answer.

    With `edit`, `path:line:text`, the answer is asked for again after `text` is inserted as
    line `line` (1-based) of the open document `path`, and how long that took is printed.
    """
    server = Server(by, root)
    try:
        uri = root.resolve().as_uri()
        server.request(
            "initialize",
            {
                "processId": None,
                "rootUri": uri,
                "workspaceFolders": [{"uri": uri, "name": root.name}],
                "capabilities": {"workspace": {"workspaceFolders": True}},
            },
            timeout=timeout,
        )
        server.send({"jsonrpc": "2.0", "method": "initialized", "params": {}})
        started = time.monotonic()
        structure = server.request("by/djangoStructure", {}, timeout=timeout)
        elapsed = time.monotonic() - started
        if edit is not None:
            path, _, rest = edit.partition(":")
            line, _, text = rest.partition(":")
            document = root / path
            lines = document.read_text().splitlines(keepends=True)
            lines.insert(int(line) - 1, text + "\n")
            server.send(
                {
                    "jsonrpc": "2.0",
                    "method": "textDocument/didOpen",
                    "params": {
                        "textDocument": {
                            "uri": document.resolve().as_uri(),
                            "languageId": "python",
                            "version": 1,
                            "text": "".join(lines),
                        }
                    },
                }
            )
            again = time.monotonic()
            edited = server.request("by/djangoStructure", {}, timeout=timeout)
            print(
                f"after inserting a line into {path}, by answered in "
                f"{time.monotonic() - again:.2f}s, "
                f"{'with' if edited is not None else 'without'} a structure"
            )
        return structure, elapsed
    finally:
        server.close()


def django_side(python: Path, root: Path, settings: str) -> dict[str, Any]:
    completed = subprocess.run(
        [python, "-c", DJANGO_SIDE, str(root), settings],
        capture_output=True,
        text=True,
        check=False,
        cwd=root,
    )
    if completed.returncode != 0:
        sys.exit(f"django could not be set up:\n{completed.stderr}")
    return json.loads(completed.stdout.splitlines()[-1])


def ours(project: dict[str, Any]) -> dict[str, set[tuple[Any, ...]]]:
    apps = project["apps"]
    found: dict[str, set[tuple[Any, ...]]] = {
        "apps": {(index, app["label"], app["name"]) for index, app in enumerate(apps)},
        "models": set(),
        "fields": set(),
        "relations": set(),
        "admin registry": set(),
        "commands": {
            (command["name"], command["app"]) for command in project["commands"]
        },
        "databases": set(),
        "routes": set(),
        "receivers": set(),
    }
    for app in apps:
        for model in app["models"]:
            if model["abstract"]:
                continue
            label = f"{app['label']}.{model['symbol']['name']}"
            found["models"].add((label,))
            for field in model["fields"]:
                found["fields"].add((label, field["symbol"]["name"], field["kind"]))
                relation = field.get("relation")
                if relation is not None:
                    found["relations"].add(
                        (
                            label,
                            field["symbol"]["name"],
                            relation["kind"],
                            relation["target"],
                            relation.get("relatedName"),
                        )
                    )
            if model["inAdmin"]:
                admins = [admin["name"] for admin in model["admins"]]
                found["admin registry"].add((label, admins[0] if admins else None))
        for view in app["views"]:
            for route in view["routes"]:
                found["routes"].add((view["symbol"]["name"], route))
        for receiver in app["receivers"]:
            found["receivers"].add(
                (receiver["signal"], receiver["symbol"]["name"], receiver.get("sender"))
            )
    for database in project["databases"]:
        found["databases"].add(
            tuple(
                sorted(
                    (key, database[key])
                    for key in ("alias", "engine", "name", "host", "port", "user")
                    if key in database
                )
            )
        )
    return found


def theirs(django: dict[str, Any]) -> dict[str, set[tuple[Any, ...]] | None]:
    models: set[tuple[Any, ...]] = set()
    fields: set[tuple[Any, ...]] = set()
    relations: set[tuple[Any, ...]] = set()
    for model in django["models"]:
        models.add((model["label"],))
        for field in model["fields"]:
            fields.add((model["label"], field["name"], field["kind"]))
            relation = field.get("relation")
            if relation is not None:
                relations.add(
                    (
                        model["label"],
                        field["name"],
                        relation["kind"],
                        relation["target"],
                        relation["relatedName"],
                    )
                )
    return {
        "apps": {
            (index, label, name) for index, (label, name) in enumerate(django["apps"])
        },
        "models": models,
        "fields": fields,
        "relations": relations,
        "admin registry": {
            (label, admin) for label, admin in django["registry"].items()
        },
        "commands": set(django["commands"].items()),
        "databases": {
            tuple(sorted(database.items())) for database in django["databases"]
        },
        # `None` where django could not answer: importing the urlconf failed
        "routes": (
            {tuple(route) for route in django["routes"]}
            if isinstance(django["routes"], list)
            else None
        ),
        "receivers": {tuple(receiver) for receiver in django["receivers"]},
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("by", type=Path)
    parser.add_argument("project", type=Path)
    parser.add_argument("--python", type=Path, required=True)
    parser.add_argument(
        "--settings",
        help="the settings module to compare; by default the first project by answers for",
    )
    parser.add_argument("--timeout", type=float, default=600)
    parser.add_argument("--dump", type=Path, help="write by's answer here as json")
    parser.add_argument(
        "--edit",
        metavar="PATH:LINE:TEXT",
        help="time a second answer after inserting TEXT as line LINE of PATH, below the project",
    )
    arguments = parser.parse_args()
    # the server and python run in the project, where a relative path no longer leads anywhere,
    # and a virtual environment's python must not be resolved past its link
    arguments.by = arguments.by.absolute()
    arguments.project = arguments.project.absolute()
    arguments.python = arguments.python.absolute()

    structure, elapsed = by_structure(
        arguments.by, arguments.project, arguments.timeout, arguments.edit
    )
    if arguments.dump is not None:
        arguments.dump.write_text(json.dumps(structure, indent=2))
    if structure is None:
        print("by answered null: no settings module found")
        return 1
    projects = structure["projects"]
    if arguments.settings is not None:
        projects = [
            project
            for project in projects
            if project["settings"]["name"] == arguments.settings
        ]
    if not projects:
        print("by answered no project for those settings")
        return 1
    project = projects[0]
    settings = project["settings"]["name"]
    print(f"by answered in {elapsed:.2f}s; comparing the project of {settings}")

    django_answer = django_side(arguments.python, arguments.project, settings)
    django = theirs(django_answer)
    by = ours(project)
    differs = False
    for section, ours_section in by.items():
        theirs_section = django[section]
        if theirs_section is None:
            print(f"\n== {section}: django could not answer, by {len(ours_section)}")
            print(f"  {django_answer[section]['error']}")
            continue
        lacking = sorted(theirs_section - ours_section, key=repr)
        extra = sorted(ours_section - theirs_section, key=repr)
        differs |= bool(lacking or extra)
        print(f"\n== {section}: django {len(theirs_section)}, by {len(ours_section)}")
        print("django has, we lack:" + ("" if lacking else " (none)"))
        for item in lacking:
            print(f"  {item}")
        print("we have, django lacks:" + ("" if extra else " (none)"))
        for item in extra:
            print(f"  {item}")
    return 1 if differs else 0


if __name__ == "__main__":
    sys.exit(main())
