"""check that the `basedpython` crate builds with the release profile of the root workspace

the wheels and the release archives are built from `crates/basedpython`, which is a workspace of
its own, and cargo reads `[profile.*]` from the workspace root alone. so the root `Cargo.toml`'s
`[profile.release]`, with its per-package overrides, is repeated in that crate's manifest, and
without this check the release binaries would quietly stop getting the settings, as they once
did: built with cargo's default release profile, with no link-time optimization
"""

# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///

from __future__ import annotations

import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).parent.parent
WORKSPACE = Path("Cargo.toml")
WHEEL_CRATE = Path("crates/basedpython/Cargo.toml")


def release_profile(manifest: Path) -> object:
    with (ROOT / manifest).open("rb") as file:
        return tomllib.load(file).get("profile", {}).get("release", {})


def main():
    workspace = release_profile(WORKSPACE)
    wheel_crate = release_profile(WHEEL_CRATE)
    if workspace == wheel_crate:
        return
    sys.exit(
        f"`[profile.release]` of `{WHEEL_CRATE}` differs from `{WORKSPACE}`'s:\n"
        f"  {WORKSPACE}: {workspace}\n"
        f"  {WHEEL_CRATE}: {wheel_crate}\n"
        "the release binaries are built from the crate, so give it the same profile"
    )


if __name__ == "__main__":
    main()
