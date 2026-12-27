# declared dependencies

imports are checked against the dependencies declared in `pyproject.toml`:

```toml
[project]
name = "my-lib"
dependencies = ["requests"]

[dependency-groups]
dev = ["pytest"]
```

```python
import charset_normalizer  # warning: not a declared dependency
```

`charset_normalizer` is installed here because `requests` depends on it. the import works until
`requests` stops depending on it

## what is checked

- `undeclared-dependency`: the imported module is from a distribution that the project does not
    declare. the message names the declared dependency that installed it
- `misplaced-dependency`: the module is from a distribution that is only in a dependency group, and
    the import is in code the project ships. dependency groups are not installed for users of the
    project, so the import fails for them:

```python
# my_lib/fixtures.py
import pytest  # warning: `pytest` is in dependency group `dev`
```

the same import in `tests/` is not reported, because tests are not shipped

declare the distribution that installs the module, and not the one with its stubs: `import django`
needs `django`, and `django-stubs` does not count. a stub distribution only counts when the module
itself is not installed

an import in a stub, or under `if TYPE_CHECKING:`, is not checked

## what ships

a project ships the module named after it: a project named `my-lib` ships `my_lib` and everything
under it. when there is no such module, or the project has no name, `misplaced-dependency` is never
reported

to ship other modules, list them:

```toml
[tool.basedpython.analysis]
shipped-modules = ["my_lib", "my_lib_plugins"]
```

to choose the groups that some files may import from, use an override:

```toml
[[tool.basedpython.overrides]]
include = ["src/my_lib/_dev_only/**"]

[tool.basedpython.overrides.analysis]
dependency-groups = ["*"]
```

`project` is `[project].dependencies`, an extra or a dependency group has its own name, and `*` is
every group

## dependencies a library exports

a library can list the dependencies that are part of its interface, as numpy is for a library that
returns numpy arrays. a project that depends on the library can then import them without declaring
them:

```toml
# the library's pyproject.toml
[project]
name = "my-lib"
dependencies = ["numpy"]

[tool.basedpython.analysis]
exported-dependencies = ["numpy"]
```

`by build` writes the list to the `by.typed` marker in the built package, where the library's users
can read it

- a distribution can only export its own dependencies
- exports are not transitive: if `fastapi` exports `starlette`, the dependencies of `starlette` still
    have to be declared, unless `starlette` exports them
- what is exported by a distribution in a dependency group cannot be imported by shipped code

## extras

shipped code can import a dependency from an extra. it is not checked whether the import is guarded

## completions

a distribution that is only installed because something else depends on it is left out of import
completions and auto-import, until its name is typed: `import charset_no` completes

## adding a dependency

an editor offers a quick fix for both rules, and for an import that cannot be resolved. there is one
action for each dependency group

in a project with a `uv.lock`, its own or its workspace's, the action runs `uv add`:

```text
Run `uv add numpy`
Run `uv add --group dev numpy`
```

this also installs the distribution, and the warning goes away when it finishes. the output of uv is
in the editor's log

in other projects the action adds the requirement to `pyproject.toml`, and keeps the file's
formatting and comments

for a module that is not installed, the name of the distribution is guessed from the name of the
module. the guess can be wrong, as for `yaml`, which `PyYAML` installs

## where the declaration is read from

`[project].dependencies`, `[project.optional-dependencies]`, PEP 735 `[dependency-groups]`
(including `include-group`), `[tool.uv].dev-dependencies`, and the PEP 723 metadata block of a
single-file script

nothing is reported for a project without a `pyproject.toml`, or for a module that was not installed
by a distribution
