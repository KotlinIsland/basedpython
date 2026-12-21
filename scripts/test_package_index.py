"""tests for staging a release's wheels and writing the package index

run with::

    uv run --no-project --with pytest --with 'packaging>=24.2' pytest scripts/test_package_index.py

the releases below have the shape `gh api repos/{owner}/{repo}/releases` gives: cargo-dist's
archives, installers and `source.tar.gz` beside the wheels, each asset with its `digest`
"""

# /// script
# requires-python = ">=3.12"
# dependencies = ["pytest", "packaging>=24.2"]
#
# # the module under test is the sibling script, imported the way pytest imports it
# [tool.ty.environment]
# extra-paths = ["."]
#
# # an inline `[tool.ty]` replaces the project's configuration, its overrides included,
# # so the settings `pyproject.toml` gives every other script are repeated here
# [tool.ty.project-manager]
# script = "uv"
#
# [tool.ty.analysis]
# return-type-inference = "always"
#
# [tool.ty.rules]
# truthiness-test-of-none-union = "warn"
# blanket-ignore-comment = "warn"
# missing-type-argument = "warn"
# possibly-unresolved-reference = "warn"
# unsound-return = "warn"
# unsound-yield = "warn"
# unsupported-dynamic-base = "warn"
# division-by-zero = "warn"
# dynamic-function-decorator-return = "warn"
# unsound-assignment = "warn"
# redundant-condition-strict = "warn"
# disjoint-cast = "warn"
# missing-direct-dependency = "warn"
# mismatched-enum-name = "warn"
# mismatched-namedtuple-name = "warn"
# ///

from __future__ import annotations

import hashlib
import io
import re
import tarfile
import urllib.error
import zipfile
from email.message import Message
from pathlib import Path
from typing import Any

import package_index
import pytest
from package_index import (
    PackageIndexError,
    build,
    check,
    fetch_deployed,
    is_for_pypi,
    listed_files,
    parse_distribution,
    select_for_pypi,
    stage,
)

DOWNLOAD = "https://github.com/KotlinIsland/basedpython/releases/download"
WHEEL = "basedpython-{version}-py3-none-macosx_11_0_arm64.whl"
UPLOADED = "2026-12-15T17:08:54Z"


def metadata(version: str, requires_python: str = ">=3.9", *, extra: str = "") -> bytes:
    return (
        f"Metadata-Version: 2.4\nName: basedpython\nVersion: {version}\n"
        f"Requires-Python: {requires_python}\n{extra}"
    ).encode()


def asset(tag: str, name: str, content: bytes = b"") -> dict[str, Any]:
    return {
        "name": name,
        "digest": f"sha256:{hashlib.sha256(content or name.encode()).hexdigest()}",
        "browser_download_url": f"{DOWNLOAD}/{tag}/{name}",
        "created_at": UPLOADED,
    }


def release(
    tag: str,
    *names: str,
    metadata_files: dict[str, bytes] | None = None,
    body: str = "",
    draft: bool = False,
) -> dict[str, Any]:
    assets = [asset(tag, name) for name in names]
    assets += [
        asset(tag, f"{name}.metadata", content)
        for name, content in (metadata_files or {}).items()
    ]
    return {"tag_name": tag, "draft": draft, "body": body, "assets": assets}


def cargo_dist_assets() -> list[str]:
    return [
        "basedpython-aarch64-apple-darwin.tar.gz",
        "basedpython-aarch64-apple-darwin.tar.gz.sha256",
        "basedpython-x86_64-pc-windows-msvc.zip",
        "basedpython-installer.sh",
        "source.tar.gz",
        "sha256.sum",
        "dist-manifest.json",
    ]


class Fetcher:
    """serves the content of the releases' `.metadata` assets, counting each download"""

    def __init__(self, releases: list[dict[str, Any]], files: dict[str, bytes]):
        self.urls = {
            a["browser_download_url"]: files[a["name"]]
            for r in releases
            for a in r["assets"]
            if a["name"] in files
        }
        self.fetched: list[str] = []

    def __call__(self, url: str) -> bytes:
        self.fetched.append(url)
        return self.urls[url]


def project_page(
    releases: list[dict[str, Any]], files: dict[str, bytes] | None = None, **kwargs: Any
) -> str:
    kwargs.setdefault("deployed", None)
    kwargs.setdefault("allow_changes", False)
    return build(releases, Fetcher(releases, files or {}), **kwargs)[
        "basedpython/index.html"
    ]


def names(page: str) -> set[str]:
    return set(listed_files(page))


def sha256_of(name: str) -> str:
    return hashlib.sha256(name.encode()).hexdigest()


@pytest.mark.parametrize(
    "name",
    [
        "basedpython-aarch64-apple-darwin.tar.gz",
        "basedpython-x86_64-pc-windows-msvc.zip",
        "source.tar.gz",
        "basedpython_pygments-0.1-py3-none-any.whl",
        "basedpython-0.0.10-py3-none-any.whl.metadata",
    ],
)
def test_cargo_dist_files_and_other_projects_are_not_distributions(name: str):
    assert parse_distribution(name) is None


def test_the_project_page_links_each_wheel_and_sdist_with_its_hash_and_upload_time():
    wheel = WHEEL.format(version="0.0.10")
    releases = [
        release("0.0.10", wheel, "basedpython-0.0.10.tar.gz", *cargo_dist_assets())
    ]
    page = project_page(releases)
    assert listed_files(page) == {
        wheel: sha256_of(wheel),
        "basedpython-0.0.10.tar.gz": sha256_of("basedpython-0.0.10.tar.gz"),
    }
    assert f'href="{DOWNLOAD}/0.0.10/{wheel}#sha256={sha256_of(wheel)}"' in page
    assert page.count(f'data-upload-time="{UPLOADED}"') == 2


def test_the_requires_python_and_metadata_hash_come_from_the_metadata_asset():
    wheel = WHEEL.format(version="0.0.10")
    files = {f"{wheel}.metadata": metadata("0.0.10", ">=3.9")}
    releases = [
        release("0.0.10", wheel, metadata_files={wheel: files[f"{wheel}.metadata"]})
    ]
    page = project_page(releases, files)
    digest = hashlib.sha256(files[f"{wheel}.metadata"]).hexdigest()
    assert 'data-requires-python="&gt;=3.9"' in page
    assert f'data-core-metadata="sha256={digest}"' in page
    assert f'data-dist-info-metadata="sha256={digest}"' in page


def test_an_sdists_static_requires_python_is_listed():
    sdist = "basedpython-0.0.10.tar.gz"
    files = {f"{sdist}.metadata": metadata("0.0.10", ">=3.9")}
    releases = [
        release("0.0.10", sdist, metadata_files={sdist: files[f"{sdist}.metadata"]})
    ]
    assert 'data-requires-python="&gt;=3.9"' in project_page(releases, files)


def test_an_sdists_dynamic_requires_python_is_not_listed():
    sdist = "basedpython-0.0.10.tar.gz"
    content = metadata("0.0.10", ">=3.9", extra="Dynamic: Requires-Python\n")
    files = {f"{sdist}.metadata": content}
    releases = [release("0.0.10", sdist, metadata_files={sdist: content})]
    page = project_page(releases, files)
    assert "data-requires-python" not in page
    assert "data-core-metadata" in page


def test_each_release_has_its_own_requires_python():
    old, new = WHEEL.format(version="0.0.10"), WHEEL.format(version="0.0.11")
    files = {
        f"{old}.metadata": metadata("0.0.10", ">=3.9"),
        f"{new}.metadata": metadata("0.0.11", ">=3.11"),
    }
    releases = [
        release("0.0.11", new, metadata_files={new: files[f"{new}.metadata"]}),
        release("0.0.10", old, metadata_files={old: files[f"{old}.metadata"]}),
    ]
    lines = project_page(releases, files).splitlines()
    assert any(old in line and "&gt;=3.9" in line for line in lines)
    assert any(new in line and "&gt;=3.11" in line for line in lines)


def test_a_metadata_file_shared_by_wheels_is_downloaded_once():
    wheels = [
        "basedpython-0.0.10-py3-none-any.whl",
        "basedpython-0.0.10-py3-none-win_amd64.whl",
    ]
    content = metadata("0.0.10")
    files = {f"{wheel}.metadata": content for wheel in wheels}
    releases = [
        release("0.0.10", *wheels, metadata_files=dict.fromkeys(wheels, content))
    ]
    fetch = Fetcher(releases, files)
    page = build(releases, fetch, None, allow_changes=False)["basedpython/index.html"]
    assert page.count('data-requires-python="&gt;=3.9"') == 2
    assert len(fetch.fetched) == 1


def test_a_file_without_a_metadata_asset_has_no_requires_python():
    page = project_page([release("0.0.10", WHEEL.format(version="0.0.10"))])
    assert "data-requires-python" not in page
    assert "data-core-metadata" not in page


def test_a_metadata_asset_that_does_not_match_its_digest_is_an_error():
    wheel = WHEEL.format(version="0.0.10")
    releases = [release("0.0.10", wheel, metadata_files={wheel: metadata("0.0.10")})]
    with pytest.raises(PackageIndexError, match="doesn't match its digest"):
        _ = project_page(releases, {f"{wheel}.metadata": metadata("0.0.10", ">=3.12")})


def test_a_pre_release_tag_is_read_as_its_pep_440_version():
    wheel = WHEEL.format(version="0.0.11b2")
    assert names(project_page([release("0.0.11-b2", wheel)])) == {wheel}


def test_a_file_of_another_version_than_its_release_is_an_error():
    with pytest.raises(PackageIndexError, match=re.escape("of version `0.0.9`")):
        _ = project_page([release("0.0.10", WHEEL.format(version="0.0.9"))])


def test_a_file_attached_to_two_releases_is_an_error():
    # `0.0.11-b2` and `0.0.11b2` are one version, so both can hold its files
    wheel = WHEEL.format(version="0.0.11b2")
    with pytest.raises(PackageIndexError, match="attached to two releases"):
        _ = project_page([release("0.0.11-b2", wheel), release("0.0.11b2", wheel)])


def test_an_asset_without_a_digest_is_an_error():
    releases = [release("0.0.10", WHEEL.format(version="0.0.10"))]
    del releases[0]["assets"][0]["digest"]
    with pytest.raises(PackageIndexError, match="no sha256 digest"):
        _ = project_page(releases)


def test_a_release_with_no_wheels_contributes_nothing():
    assert names(project_page([release("0.0.9", *cargo_dist_assets())])) == set()


def test_a_draft_release_is_left_out():
    draft = release("0.0.10", WHEEL.format(version="0.0.10"), draft=True)
    assert names(project_page([draft])) == set()


def test_a_yanked_release_stays_listed_and_marked():
    wheel = WHEEL.format(version="0.0.10")
    body = 'notes\n<!-- yanked: miscompiles `cast` & "is" -->\n'
    page = project_page([release("0.0.10", wheel, body=body)])
    assert names(page) == {wheel}
    assert 'data-yanked="miscompiles `cast` &amp; &quot;is&quot;"' in page


def test_a_line_of_notes_that_starts_with_yanked_does_not_yank():
    wheel = WHEEL.format(version="0.0.10")
    body = "- fixes\nyanked: releases are now marked in the index\n"
    assert "data-yanked" not in project_page([release("0.0.10", wheel, body=body)])


def test_files_are_sorted_by_version_then_name():
    wheels = [
        "basedpython-0.0.10-py3-none-win_amd64.whl",
        "basedpython-0.0.10-py3-none-any.whl",
    ]
    releases = [
        release("0.0.10", *wheels),
        release("0.0.9", WHEEL.format(version="0.0.9")),
    ]
    page = project_page(releases)
    positions = [
        page.index(name) for name in [WHEEL.format(version="0.0.9"), *sorted(wheels)]
    ]
    assert positions == sorted(positions)


def test_the_same_releases_write_the_same_bytes():
    files = [WHEEL.format(version="0.0.10"), "basedpython-0.0.10.tar.gz"]
    assert project_page([release("0.0.10", *files)]) == project_page(
        [release("0.0.10", *reversed(files))]
    )


def test_dropping_a_deployed_file_is_an_error():
    wheel = WHEEL.format(version="0.0.10")
    with pytest.raises(PackageIndexError, match=re.escape(wheel)):
        _ = project_page([], deployed={wheel: sha256_of(wheel)})


def test_changing_a_deployed_files_hash_is_an_error():
    wheel = WHEEL.format(version="0.0.10")
    with pytest.raises(PackageIndexError, match="other hashes"):
        _ = project_page([release("0.0.10", wheel)], deployed={wheel: "0" * 64})


def test_a_deployed_file_unchanged_is_fine():
    wheel = WHEEL.format(version="0.0.10")
    deployed = {wheel: sha256_of(wheel)}
    assert names(project_page([release("0.0.10", wheel)], deployed=deployed)) == {wheel}


def test_dropping_or_changing_a_deployed_file_is_allowed_when_asked():
    old, new = WHEEL.format(version="0.0.9"), WHEEL.format(version="0.0.10")
    deployed = {old: sha256_of(old), new: "0" * 64}
    page = project_page([release("0.0.10", new)], deployed=deployed, allow_changes=True)
    assert listed_files(page) == {new: sha256_of(new)}


def test_an_empty_index_is_written_when_none_is_deployed():
    assert names(project_page([], deployed=None)) == set()


def test_the_root_page_lists_the_project():
    root = build([], Fetcher([], {}), None, allow_changes=False)["index.html"]
    assert names(root) == {"basedpython"}


def test_a_deployed_index_that_is_not_there_yet_is_none(
    monkeypatch: pytest.MonkeyPatch,
):
    def missing(url: str) -> bytes:
        raise urllib.error.HTTPError(url, 404, "Not Found", Message(), None)

    monkeypatch.setattr(package_index, "fetch_url", missing)
    assert fetch_deployed("https://example.invalid/simple/basedpython/") is None


def test_a_deployed_index_that_fails_to_load_is_an_error(
    monkeypatch: pytest.MonkeyPatch,
):
    def unavailable(url: str) -> bytes:
        raise urllib.error.HTTPError(url, 503, "Service Unavailable", Message(), None)

    monkeypatch.setattr(package_index, "fetch_url", unavailable)
    with pytest.raises(urllib.error.HTTPError):
        _ = fetch_deployed("https://example.invalid/simple/basedpython/")


def test_a_deployed_page_reads_back_as_written():
    wheel = WHEEL.format(version="0.0.10")
    page = project_page([release("0.0.10", wheel, "basedpython-0.0.10.tar.gz")])
    assert listed_files(page) == {
        wheel: sha256_of(wheel),
        "basedpython-0.0.10.tar.gz": sha256_of("basedpython-0.0.10.tar.gz"),
    }


def write_wheel(
    directory: Path,
    version: str,
    *,
    dist_info_version: str | None = None,
    platform: str = "macosx_11_0_arm64",
) -> Path:
    path = directory / f"basedpython-{version}-py3-none-{platform}.whl"
    with zipfile.ZipFile(path, "w") as wheel:
        wheel.writestr("basedpython/__init__.py", "")
        wheel.writestr(
            f"basedpython-{version}.dist-info/METADATA",
            metadata(dist_info_version or version),
        )
    return path


def write_sdist(directory: Path, version: str, pkg_info: bytes) -> Path:
    path = directory / f"basedpython-{version}.tar.gz"
    with tarfile.open(path, "w:gz") as sdist:
        info = tarfile.TarInfo(f"basedpython-{version}/PKG-INFO")
        info.size = len(pkg_info)
        sdist.addfile(info, io.BytesIO(pkg_info))
    return path


def manifest(archives: int) -> dict[str, Any]:
    artifacts: dict[str, Any] = {
        f"archive-{i}.tar.gz": {"kind": "executable-zip"} for i in range(archives)
    }
    artifacts["source.tar.gz"] = {"kind": "source-tarball"}
    return {"artifacts": artifacts}


@pytest.fixture
def staging(tmp_path: Path) -> tuple[Path, Path]:
    wheels, artifacts = tmp_path / "wheels", tmp_path / "artifacts"
    wheels.mkdir()
    artifacts.mkdir()
    return wheels, artifacts


def test_staging_moves_the_files_and_writes_their_metadata(
    staging: tuple[Path, Path],
):
    wheels, artifacts = staging
    wheel = write_wheel(wheels, "0.0.10")
    sdist = write_sdist(wheels, "0.0.10", metadata("0.0.10"))
    staged = stage(wheels, artifacts, manifest(1), "0.0.10")
    assert sorted(staged) == sorted(
        [wheel.name, f"{wheel.name}.metadata", sdist.name, f"{sdist.name}.metadata"]
    )
    assert sorted(path.name for path in artifacts.iterdir()) == sorted(staged)
    assert list(wheels.iterdir()) == []
    assert (artifacts / f"{wheel.name}.metadata").read_bytes() == metadata("0.0.10")
    assert (artifacts / f"{sdist.name}.metadata").read_bytes() == metadata("0.0.10")


def test_an_sdist_with_metadata_older_than_2_2_gets_no_metadata_file(
    staging: tuple[Path, Path],
):
    wheels, artifacts = staging
    _ = write_wheel(wheels, "0.0.10")
    pkg_info = metadata("0.0.10").replace(
        b"Metadata-Version: 2.4", b"Metadata-Version: 2.1"
    )
    sdist = write_sdist(wheels, "0.0.10", pkg_info)
    assert f"{sdist.name}.metadata" not in stage(
        wheels, artifacts, manifest(1), "0.0.10"
    )


def test_checking_leaves_the_files_where_they_are(staging: tuple[Path, Path]):
    wheels, _ = staging
    wheel = write_wheel(wheels, "0.0.10")
    sdist = write_sdist(wheels, "0.0.10", metadata("0.0.10"))
    checked = check(wheels, manifest(1), "0.0.10")
    assert sorted(distribution.filename for distribution in checked) == sorted(
        [wheel.name, sdist.name]
    )
    assert sorted(path.name for path in wheels.iterdir()) == sorted(
        [wheel.name, sdist.name]
    )


def test_staging_over_a_file_the_release_already_has_is_an_error(
    staging: tuple[Path, Path],
):
    wheels, artifacts = staging
    wheel = write_wheel(wheels, "0.0.10")
    _ = write_sdist(wheels, "0.0.10", metadata("0.0.10"))
    (artifacts / wheel.name).write_bytes(b"")
    with pytest.raises(PackageIndexError, match="already among the release's files"):
        _ = stage(wheels, artifacts, manifest(1), "0.0.10")


def test_staging_fewer_wheels_than_archives_is_an_error(staging: tuple[Path, Path]):
    wheels, artifacts = staging
    _ = write_wheel(wheels, "0.0.10")
    _ = write_sdist(wheels, "0.0.10", metadata("0.0.10"))
    with pytest.raises(PackageIndexError, match="1 wheel"):
        _ = stage(wheels, artifacts, manifest(2), "0.0.10")


def test_staging_without_an_sdist_is_an_error(staging: tuple[Path, Path]):
    wheels, artifacts = staging
    _ = write_wheel(wheels, "0.0.10")
    with pytest.raises(PackageIndexError, match="one sdist"):
        _ = stage(wheels, artifacts, manifest(1), "0.0.10")


def test_staging_a_wheel_of_another_version_is_an_error(staging: tuple[Path, Path]):
    wheels, artifacts = staging
    _ = write_wheel(wheels, "0.0.9")
    with pytest.raises(PackageIndexError, match=re.escape("not `0.0.10`")):
        _ = stage(wheels, artifacts, manifest(1), "0.0.10")


def test_staging_a_wheel_whose_metadata_disagrees_is_an_error(
    staging: tuple[Path, Path],
):
    wheels, artifacts = staging
    _ = write_wheel(wheels, "0.0.10", dist_info_version="0.0.9")
    _ = write_sdist(wheels, "0.0.10", metadata("0.0.10"))
    with pytest.raises(PackageIndexError, match="metadata is version"):
        _ = stage(wheels, artifacts, manifest(1), "0.0.10")


def test_staging_a_file_that_is_not_a_distribution_is_an_error(
    staging: tuple[Path, Path],
):
    wheels, artifacts = staging
    (wheels / "notes.txt").write_text("")
    with pytest.raises(PackageIndexError, match="not a basedpython wheel or sdist"):
        _ = stage(wheels, artifacts, manifest(0), "0.0.10")


@pytest.mark.parametrize(
    ("platform", "for_pypi"),
    [
        ("manylinux2014_x86_64.manylinux_2_17_x86_64", True),
        ("manylinux2014_aarch64.manylinux_2_17_aarch64", True),
        ("musllinux_1_2_x86_64", True),
        ("macosx_10_12_x86_64", True),
        ("macosx_11_0_arm64", True),
        ("win_amd64", True),
        ("win_arm64", True),
        ("linux_armv6l", False),
        ("manylinux2014_armv7l.manylinux_2_17_armv7l", False),
        ("musllinux_1_2_i686", False),
        ("manylinux2014_ppc64le.manylinux_2_17_ppc64le", False),
        ("manylinux2014_s390x.manylinux_2_17_s390x", False),
        ("manylinux_2_31_riscv64", False),
        ("win32", False),
    ],
)
def test_pypi_gets_the_wheels_for_64_bit_x86_and_arm(platform: str, for_pypi: bool):
    distribution = parse_distribution(f"basedpython-0.0.10-py3-none-{platform}.whl")
    assert distribution is not None
    assert is_for_pypi(distribution) is for_pypi


def test_pypi_gets_the_sdist():
    distribution = parse_distribution("basedpython-0.0.10.tar.gz")
    assert distribution is not None
    assert is_for_pypi(distribution)


def test_selecting_for_pypi_moves_its_files_and_leaves_the_rest(
    staging: tuple[Path, Path],
):
    wheels, out = staging
    _ = write_wheel(wheels, "0.0.10", platform="win_amd64")
    _ = write_wheel(wheels, "0.0.10", platform="win32")
    _ = write_sdist(wheels, "0.0.10", metadata("0.0.10"))
    selected = [
        "basedpython-0.0.10-py3-none-win_amd64.whl",
        "basedpython-0.0.10.tar.gz",
    ]
    assert select_for_pypi(wheels, out, manifest(2), "0.0.10") == selected
    assert sorted(path.name for path in out.iterdir()) == selected
    assert [path.name for path in wheels.iterdir()] == [
        "basedpython-0.0.10-py3-none-win32.whl"
    ]


def test_selecting_for_pypi_checks_the_release_first(staging: tuple[Path, Path]):
    wheels, out = staging
    _ = write_wheel(wheels, "0.0.10", platform="win_amd64")
    _ = write_wheel(wheels, "0.0.9", platform="win32")
    _ = write_sdist(wheels, "0.0.10", metadata("0.0.10"))
    with pytest.raises(PackageIndexError, match=re.escape("not `0.0.10`")):
        _ = select_for_pypi(wheels, out, manifest(2), "0.0.10")
    assert list(out.iterdir()) == []


def test_selecting_for_pypi_without_a_wheel_for_it_is_an_error(
    staging: tuple[Path, Path],
):
    wheels, out = staging
    _ = write_wheel(wheels, "0.0.10", platform="win32")
    _ = write_sdist(wheels, "0.0.10", metadata("0.0.10"))
    with pytest.raises(PackageIndexError, match="no wheel"):
        _ = select_for_pypi(wheels, out, manifest(1), "0.0.10")
    assert list(out.iterdir()) == []


def test_selecting_for_pypi_into_a_directory_with_files_is_an_error(
    staging: tuple[Path, Path],
):
    wheels, out = staging
    _ = write_wheel(wheels, "0.0.10", platform="win_amd64")
    _ = write_sdist(wheels, "0.0.10", metadata("0.0.10"))
    (out / "pyproject.toml").write_text("")
    with pytest.raises(PackageIndexError, match="is not empty"):
        _ = select_for_pypi(wheels, out, manifest(1), "0.0.10")
