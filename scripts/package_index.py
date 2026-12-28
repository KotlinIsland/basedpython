# /// script
# requires-python = ">=3.12"
# dependencies = [
#     "packaging>=24.2",
# ]
#
# [tool.uv]
# no-build = true
# exclude-newer = "P7D"
# require-build-hashes = true
# preview-features = ["build-dependency-hashes", "missing-exclude-newer-package-lock"]
# ///

"""check and stage basedpython's wheels for a github release, and write the package index of them

basedpython is published through github releases, and its pages site serves a PEP 503
"simple" index that links to the wheels and sdist attached to each release, so pip and uv
resolve `basedpython` from it as from any index

`check` and `stage` run in the release workflow. `check` checks the wheels and sdist the
build made against the release's version and the archives cargo-dist planned: one wheel for
each archive, and one sdist. `stage` checks the same, then writes each file's core metadata
beside it as `<file>.metadata` (PEP 658), and moves them all into the directory the release
uploads. an sdist's metadata is written only when it is static (PEP 643)

`build` runs on every pages deploy, since a deploy replaces the whole site. it reads the
repository's releases and writes `index.html` and `basedpython/index.html` under the output
directory: one link per wheel and sdist, with the sha256 and upload time github records for
the file, and the `Requires-Python` of its `.metadata`. it refuses to drop a file the
deployed index lists, or to change its hash, unless told the change is meant

`pypi` checks the same as `check`, then picks out the files a stable release uploads to
pypi: the sdist, and the wheels for 64-bit x86 and arm. pypi caps a project's size, and the
wheels for other architectures are about half of a release, so they are on the index alone. a
pre-release is on the index alone too

a release is yanked (PEP 592) by a line of its notes that reads `<!-- yanked: <reason> -->`,
which the rendered notes don't show. its files stay in the index, marked, so a lock file that
pins them still installs. editing the notes deploys nothing: dispatch the docs workflow after
"""

from __future__ import annotations

import argparse
import contextlib
import email
import hashlib
import html
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from email.message import Message
from html.parser import HTMLParser
from pathlib import Path
from typing import Any, override

from packaging.utils import (
    InvalidSdistFilename,
    InvalidWheelFilename,
    canonicalize_name,
    parse_sdist_filename,
    parse_wheel_filename,
)
from packaging.version import InvalidVersion, Version

PROJECT = "basedpython"
YANKED = re.compile(r"<!--\s*yanked:(.*?)-->")
# the first core metadata version whose fields are what the sdist builds, unless `Dynamic`
STATIC_METADATA = Version("2.2")
# the architectures whose wheels go to pypi, as the end of a wheel's platform tag
PYPI_ARCHITECTURES = ("x86_64", "aarch64", "arm64", "amd64")


class PackageIndexError(Exception):
    """a release, or the files built for one, that the index can't be written from"""


@dataclass(frozen=True)
class Distribution:
    """a file named as one of basedpython's wheels or sdists"""

    filename: str
    version: Version
    is_wheel: bool


def parse_distribution(filename: str) -> Distribution | None:
    """read a wheel or sdist filename, or `None` for any file that isn't basedpython's

    cargo-dist's archives, `basedpython-<target>.tar.gz`, don't parse as an sdist, since a
    target isn't a version
    """
    if filename.endswith(".whl"):
        try:
            name, version, _, _ = parse_wheel_filename(filename)
        except InvalidWheelFilename:
            return None
        is_wheel = True
    elif filename.endswith(".tar.gz"):
        try:
            name, version = parse_sdist_filename(filename)
        except InvalidSdistFilename:
            return None
        is_wheel = False
    else:
        return None
    if name != canonicalize_name(PROJECT):
        return None
    return Distribution(filename, version, is_wheel)


def parse_metadata(data: bytes, filename: str, version: Version) -> Message:
    """parse a core metadata file, checking it names the distribution it was read for"""
    metadata = email.message_from_bytes(data)
    name = metadata.get("Name")
    if name is None or canonicalize_name(name) != canonicalize_name(PROJECT):
        raise PackageIndexError(
            f"`{filename}`'s metadata names `{name}`, not `{PROJECT}`"
        )
    try:
        metadata_version = Version(metadata.get("Version", ""))
    except InvalidVersion:
        metadata_version = None
    if metadata_version != version:
        raise PackageIndexError(
            f"`{filename}`'s metadata is version `{metadata.get('Version')}`, not `{version}`"
        )
    return metadata


def is_static(metadata: Message, field: str) -> bool:
    """whether a metadata field is what the distribution installs with (PEP 643)

    a wheel's fields always are. an sdist's are from core metadata 2.2, unless `Dynamic`
    names them
    """
    try:
        metadata_version = Version(metadata.get("Metadata-Version", ""))
    except InvalidVersion:
        return False
    dynamic = {value.lower() for value in metadata.get_all("Dynamic") or []}
    return metadata_version >= STATIC_METADATA and field.lower() not in dynamic


def wheel_metadata(wheel: Path, version: Version) -> bytes:
    """read the `METADATA` of a wheel's `{name}-{version}.dist-info` directory"""
    # the `.dist-info` directory is named by the filename's own name and version parts
    member = "-".join(wheel.name.split("-")[:2]) + ".dist-info/METADATA"
    with zipfile.ZipFile(wheel) as archive:
        try:
            data = archive.read(member)
        except KeyError:
            raise PackageIndexError(f"`{wheel.name}` has no `{member}`") from None
    _ = parse_metadata(data, wheel.name, version)
    return data


def sdist_metadata(sdist: Path, version: Version) -> bytes | None:
    """read the `PKG-INFO` of an sdist, or `None` when its metadata isn't static"""
    member = f"{sdist.name.removesuffix('.tar.gz')}/PKG-INFO"
    with tarfile.open(sdist) as archive:
        try:
            extracted = archive.extractfile(member)
        except KeyError:
            raise PackageIndexError(f"`{sdist.name}` has no `{member}`") from None
        if extracted is None:
            raise PackageIndexError(f"`{sdist.name}`'s `{member}` is not a file")
        data = extracted.read()
    metadata = parse_metadata(data, sdist.name, version)
    try:
        static = Version(metadata.get("Metadata-Version", "")) >= STATIC_METADATA
    except InvalidVersion:
        static = False
    return data if static else None


def planned_archive_count(manifest: dict[str, Any]) -> int:
    return sum(
        1
        for artifact in manifest["artifacts"].values()
        if artifact["kind"] == "executable-zip"
    )


def check(wheels: Path, manifest: dict[str, Any], tag: str) -> list[Distribution]:
    """check the built wheels and sdist against the release's version and planned archives"""
    try:
        version = Version(tag)
    except InvalidVersion:
        raise PackageIndexError(f"the release tag `{tag}` is not a version") from None

    distributions = []
    for path in sorted(wheels.iterdir()):
        distribution = parse_distribution(path.name)
        if distribution is None:
            raise PackageIndexError(f"`{path.name}` is not a {PROJECT} wheel or sdist")
        if distribution.version != version:
            raise PackageIndexError(
                f"`{path.name}` is version `{distribution.version}`, not `{version}`"
            )
        distributions.append(distribution)

    # the wheel is the same build as an archive's binaries, and holds no python extension,
    # so it is tagged for its platform alone: one wheel per archive
    wheel_count = sum(1 for distribution in distributions if distribution.is_wheel)
    expected = planned_archive_count(manifest)
    if wheel_count != expected:
        raise PackageIndexError(
            f"{wheel_count} wheel(s) were built for {expected} planned archive(s)"
        )
    sdists = [
        distribution.filename
        for distribution in distributions
        if not distribution.is_wheel
    ]
    if len(sdists) != 1:
        raise PackageIndexError(f"expected one sdist, got {sdists}")

    for distribution in distributions:
        path = wheels / distribution.filename
        if distribution.is_wheel:
            _ = wheel_metadata(path, version)
        else:
            _ = sdist_metadata(path, version)
    return distributions


def stage(
    wheels: Path, artifacts: Path, manifest: dict[str, Any], tag: str
) -> list[str]:
    """`check` the built files, write their `.metadata`, and move them to `artifacts`

    returns the names of the files it put in `artifacts`
    """
    version = Version(tag)
    staged = []
    for distribution in check(wheels, manifest, tag):
        path = wheels / distribution.filename
        metadata = (
            wheel_metadata(path, version)
            if distribution.is_wheel
            else sdist_metadata(path, version)
        )
        names = [distribution.filename]
        if metadata is not None:
            names.append(f"{distribution.filename}.metadata")
        for name in names:
            if (artifacts / name).exists():
                raise PackageIndexError(
                    f"`{name}` is already among the release's files"
                )
        if metadata is not None:
            (artifacts / names[1]).write_bytes(metadata)
        shutil.move(path, artifacts / distribution.filename)
        staged.extend(names)
    return staged


def is_for_pypi(distribution: Distribution) -> bool:
    """whether a release uploads this file to pypi: the sdist, or a wheel for 64-bit x86 or arm"""
    if not distribution.is_wheel:
        return True
    _, _, _, tags = parse_wheel_filename(distribution.filename)
    return all(
        tag.platform.endswith(tuple(f"_{arch}" for arch in PYPI_ARCHITECTURES))
        for tag in tags
    )


def select_for_pypi(
    wheels: Path, out: Path, manifest: dict[str, Any], tag: str
) -> list[str]:
    """`check` the built files, and move the ones a release uploads to pypi to `out`

    returns their names. `out` has to be empty, and the selection has to hold a wheel
    """
    if any(out.iterdir()):
        raise PackageIndexError(f"`{out}` is not empty")
    selected = [
        distribution
        for distribution in check(wheels, manifest, tag)
        if is_for_pypi(distribution)
    ]
    if not any(distribution.is_wheel for distribution in selected):
        raise PackageIndexError(
            f"no wheel in `{wheels}` is for {', '.join(PYPI_ARCHITECTURES)}"
        )
    for distribution in selected:
        shutil.move(wheels / distribution.filename, out / distribution.filename)
    return [distribution.filename for distribution in selected]


@dataclass(frozen=True)
class Link:
    """one file of the index's project page"""

    distribution: Distribution
    url: str
    sha256: str
    upload_time: str | None
    requires_python: str | None
    metadata_sha256: str | None
    yanked: str | None

    def render(self) -> str:
        attributes = []
        if self.upload_time is not None:
            attributes.append(("data-upload-time", self.upload_time))
        if self.requires_python is not None:
            attributes.append(("data-requires-python", self.requires_python))
        if self.metadata_sha256 is not None:
            # `data-dist-info-metadata` is the name PEP 658 gave it, which older pips read
            attributes.append(("data-core-metadata", f"sha256={self.metadata_sha256}"))
            attributes.append(
                ("data-dist-info-metadata", f"sha256={self.metadata_sha256}")
            )
        if self.yanked is not None:
            attributes.append(("data-yanked", self.yanked))
        rendered = "".join(
            f' {key}="{html.escape(value)}"' for key, value in attributes
        )
        href = html.escape(f"{self.url}#sha256={self.sha256}")
        return f'<a href="{href}"{rendered}>{html.escape(self.distribution.filename)}</a><br>'


def asset_sha256(asset: dict[str, Any], tag: str) -> str:
    digest = str(asset.get("digest") or "")
    if not digest.startswith("sha256:"):
        raise PackageIndexError(
            f"`{asset['name']}` of release `{tag}` has no sha256 digest"
        )
    return digest.removeprefix("sha256:")


def yanked_reason(body: str | None) -> str | None:
    for line in (body or "").splitlines():
        if match := YANKED.fullmatch(line.strip()):
            return match.group(1).strip()
    return None


class MetadataFetcher:
    """downloads `.metadata` assets, each distinct file once

    a release's wheels have one `METADATA` between them, so most of its `.metadata` assets
    are the same file
    """

    def __init__(self, fetch: Callable[[str], bytes]):
        self.fetch = fetch
        self.by_sha256: dict[str, bytes] = {}

    def read(self, asset: dict[str, Any], tag: str) -> tuple[str, bytes]:
        sha256 = asset_sha256(asset, tag)
        if sha256 not in self.by_sha256:
            data = self.fetch(asset["browser_download_url"])
            if hashlib.sha256(data).hexdigest() != sha256:
                raise PackageIndexError(
                    f"`{asset['name']}` of release `{tag}` doesn't match its digest"
                )
            self.by_sha256[sha256] = data
        return sha256, self.by_sha256[sha256]


def release_links(release: dict[str, Any], metadata: MetadataFetcher) -> list[Link]:
    """the index's links to the wheels and sdist attached to one release"""
    tag = release["tag_name"]
    assets = {asset["name"]: asset for asset in release["assets"]}
    distributions = [
        distribution
        for name in sorted(assets)
        if (distribution := parse_distribution(name)) is not None
    ]
    if not distributions:
        return []
    try:
        version = Version(tag)
    except InvalidVersion:
        raise PackageIndexError(
            f"release `{tag}` holds {PROJECT} files, but its tag is not a version"
        ) from None
    yanked = yanked_reason(release.get("body"))

    links = []
    for distribution in distributions:
        if distribution.version != version:
            raise PackageIndexError(
                f"release `{tag}` holds `{distribution.filename}`, of version `{distribution.version}`"
            )
        asset = assets[distribution.filename]
        requires_python = metadata_sha256 = None
        metadata_asset = assets.get(f"{distribution.filename}.metadata")
        if metadata_asset is not None:
            metadata_sha256, data = metadata.read(metadata_asset, tag)
            parsed = parse_metadata(data, distribution.filename, version)
            if distribution.is_wheel or is_static(parsed, "Requires-Python"):
                requires_python = parsed.get("Requires-Python")
        links.append(
            Link(
                distribution,
                asset["browser_download_url"],
                asset_sha256(asset, tag),
                asset.get("created_at"),
                requires_python,
                metadata_sha256,
                yanked,
            )
        )
    return links


PAGE = """<!DOCTYPE html>
<html>
  <head>
    <meta name="pypi:repository-version" content="1.0">
    <title>{title}</title>
  </head>
  <body>
    <h1>{title}</h1>
{links}
  </body>
</html>
"""


def build(
    releases: Iterable[dict[str, Any]],
    fetch: Callable[[str], bytes],
    deployed: dict[str, str | None] | None,
    *,
    allow_changes: bool,
) -> dict[str, str]:
    """the index's pages, by their path under its root

    `deployed` maps each file the deployed project page lists to the sha256 its link names,
    or is `None` when there is no deployed index yet
    """
    metadata = MetadataFetcher(fetch)
    links = [
        link
        for release in releases
        if not release["draft"]
        for link in release_links(release, metadata)
    ]
    links.sort(key=lambda link: (link.distribution.version, link.distribution.filename))
    hashes: dict[str, str] = {}
    for link in links:
        if link.distribution.filename in hashes:
            raise PackageIndexError(
                f"`{link.distribution.filename}` is attached to two releases"
            )
        hashes[link.distribution.filename] = link.sha256

    if deployed is not None and not allow_changes:
        removed = sorted(deployed.keys() - hashes.keys())
        changed = sorted(
            filename
            for filename, sha256 in deployed.items()
            if filename in hashes and hashes[filename] != sha256
        )
        problems = []
        if removed:
            problems.append(
                "lists files no release holds any more: " + ", ".join(removed)
            )
        if changed:
            problems.append(
                "names other hashes for files a release holds: " + ", ".join(changed)
            )
        if problems:
            raise PackageIndexError(
                "the deployed index "
                + "; it ".join(problems)
                + ". if that was meant, deploy with changes allowed"
            )

    project = canonicalize_name(PROJECT)
    return {
        "index.html": PAGE.format(
            title="Simple index",
            links=f'    <a href="{project}/">{project}</a><br>',
        ),
        f"{project}/index.html": PAGE.format(
            title=f"Links for {project}",
            links="\n".join(f"    {link.render()}" for link in links),
        ),
    }


class _Anchors(HTMLParser):
    def __init__(self):
        super().__init__()
        self.href: str | None = None
        self.text = ""
        self.anchors: list[tuple[str, str | None]] = []

    @override
    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]):
        if tag == "a":
            self.href = dict(attrs).get("href") or ""
            self.text = ""

    @override
    def handle_endtag(self, tag: str):
        if tag == "a" and self.href is not None:
            fragment = urllib.parse.urlsplit(self.href).fragment
            sha256 = (
                fragment.removeprefix("sha256=")
                if fragment.startswith("sha256=")
                else None
            )
            self.anchors.append((self.text.strip(), sha256))
            self.href = None

    @override
    def handle_data(self, data: str):
        if self.href is not None:
            self.text += data


def listed_files(page: str) -> dict[str, str | None]:
    """the files a project page links to, as its anchors' text names them, and their sha256"""
    parser = _Anchors()
    parser.feed(page)
    return dict(parser.anchors)


def fetch_url(url: str) -> bytes:
    with contextlib.closing(urllib.request.urlopen(url, timeout=60)) as response:
        return bytes(response.read())


def fetch_deployed(url: str) -> dict[str, str | None] | None:
    try:
        page = fetch_url(url)
    except urllib.error.HTTPError as error:
        if error.code == 404:
            return None
        raise
    return listed_files(page.decode())


def fetch_releases(repository: str) -> list[dict[str, Any]]:
    result = subprocess.run(
        ["gh", "api", "--paginate", "--slurp", f"repos/{repository}/releases"],
        check=True,
        capture_output=True,
        text=True,
    )
    return [release for page in json.loads(result.stdout) for release in page]


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    commands = parser.add_subparsers(dest="command", required=True)

    for command, description in [
        ("check", "check a release's wheels and sdist"),
        ("stage", "check and stage a release's wheels and sdist"),
    ]:
        command_parser = commands.add_parser(command, help=description)
        command_parser.add_argument(
            "--wheels", type=Path, required=True, help="the built wheels and sdist"
        )
        command_parser.add_argument(
            "--manifest", type=Path, required=True, help="the `dist plan` manifest"
        )
        command_parser.add_argument("--tag", required=True, help="the release's tag")
        if command == "stage":
            command_parser.add_argument(
                "--artifacts",
                type=Path,
                required=True,
                help="the files the release uploads",
            )

    pypi_parser = commands.add_parser(
        "pypi", help="move the files a release uploads to pypi into a directory"
    )
    pypi_parser.add_argument(
        "--wheels", type=Path, required=True, help="the built wheels and sdist"
    )
    pypi_parser.add_argument(
        "--out", type=Path, required=True, help="where to put the files for pypi"
    )
    pypi_parser.add_argument(
        "--manifest", type=Path, required=True, help="the `dist plan` manifest"
    )
    pypi_parser.add_argument("--tag", required=True, help="the release's tag")

    build_parser = commands.add_parser("build", help="write the index of every release")
    build_parser.add_argument(
        "--repository", default=os.environ.get("GITHUB_REPOSITORY"), help="`owner/name`"
    )
    build_parser.add_argument(
        "--out", type=Path, required=True, help="the index's root directory"
    )
    build_parser.add_argument("--deployed", help="the url of the deployed project page")
    build_parser.add_argument(
        "--allow-changes",
        action="store_true",
        help="write the index even if it drops a file the deployed index lists, or changes its hash",
    )

    args = parser.parse_args()
    try:
        if args.command in ("check", "stage"):
            manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
            if args.command == "check":
                for distribution in check(args.wheels, manifest, args.tag):
                    print(f"checked {distribution.filename}")
            else:
                for name in stage(args.wheels, args.artifacts, manifest, args.tag):
                    print(f"staged {name}")
        elif args.command == "pypi":
            args.out.mkdir(parents=True, exist_ok=True)
            manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
            for name in select_for_pypi(args.wheels, args.out, manifest, args.tag):
                print(f"for pypi: {name}")
        else:
            if not args.repository:
                parser.error("`--repository` is required outside github actions")
            deployed = fetch_deployed(args.deployed) if args.deployed else None
            pages = build(
                fetch_releases(args.repository),
                fetch_url,
                deployed,
                allow_changes=args.allow_changes,
            )
            for path, page in pages.items():
                target = args.out / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(page, encoding="utf-8")
                print(f"wrote {target}")
    except PackageIndexError as error:
        sys.exit(f"error: {error}")


if __name__ == "__main__":
    main()
