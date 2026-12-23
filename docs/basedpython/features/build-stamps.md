# build stamps

a `build:` block declares values that are filled in when the project is built, such as
the commit it was built from. each one is read as an attribute of `build`:

```by
build:
    GIT_SHA: str

def main():
    print(build.GIT_SHA)
```

transpiles to:

```python
class build:
    GIT_SHA: str = "e6f9ac1d4b2a7c3f9081be2d5a4c7e13f8b0d6a2"
def main():
    print(build.GIT_SHA)
if __name__ == "__main__":
    main()
```

the value is written into the built file, so every run of that build reports the same
commit. `build.GIT_SHA` is a `str` to the type checker, and reading a stamp the block
does not declare is an error

build stamps are [experimental](../configuration.md#experimental-features), and have to
be turned on:

```toml
# basedpython.toml
[experimental]
build-stamps = true
```

a `build:` block without this is an error (`invalid-build-stamps`)

## what the build supplies

| stamp            | type   | is                                               |
| ---------------- | ------ | ------------------------------------------------ |
| `GIT_SHA`        | `str`  | the commit `HEAD` names                          |
| `GIT_SHA_SHORT`  | `str`  | its first twelve characters                      |
| `GIT_BRANCH`     | `str`  | the branch checked out                           |
| `GIT_TAG`        | `str`  | the tag on this commit, empty when there is none |
| `GIT_DIRTY`      | `bool` | whether the tree had uncommitted changes         |
| `BUILT_AT`       | `str`  | when the build ran, RFC 3339 in UTC              |
| `PYTHON_VERSION` | `str`  | the python the output was lowered to             |

only the stamps that the block declares are written

declare `GIT_DIRTY` with `GIT_SHA`, because a build from a tree with uncommitted changes
does not match the commit it names:

```by
build:
    GIT_SHA_SHORT: str
    GIT_DIRTY: bool

def version() -> str:
    return build.GIT_SHA_SHORT + ("-dirty" if build.GIT_DIRTY else "")
```

## a stamp the build cannot supply

transpiling fails when a stamp with no default has no value. the git stamps have none
when `git` is not installed or the source is not a checkout, such as an unpacked tarball:

```text
the build supplied no value for the stamp `GIT_SHA`, and it has no default
```

with a default, the default is used instead:

```by
build:
    GIT_SHA: str = "unreleased"
```

## supplying a stamp

`--stamp NAME=VALUE` supplies a stamp, and overrides the value the build would have used.
`by build`, `by compile`, `by run`, `by repl` and `by transpile` take it:

```sh
by build --stamp GIT_SHA=$GITHUB_SHA --stamp BUILD_NUMBER=$GITHUB_RUN_NUMBER
```

```by
build:
    GIT_SHA: str
    BUILD_NUMBER: int
```

a stamp can be declared `str`, `int` or `bool`. a `bool` is true for `true`, `1`, `yes`
and `on`, and false for `false`, `0`, `no`, `off` and an empty value. a value that does
not match the declared type is an error:

```text
the stamp `RUN` is declared `int`, but the build supplied `later`, which is not one
```

## reproducible builds

`BUILT_AT` differs between two builds of the same source. when `SOURCE_DATE_EPOCH` is
set, it is used instead of the clock, so the two builds are identical:

```sh
SOURCE_DATE_EPOCH=$(git log -1 --format=%ct) by build
```

## the version is not a stamp

there is no `VERSION` stamp. read the version from the installed package's metadata:

```by
from importlib.metadata import version

def about() -> str:
    return version("app")
```

to stamp a version anyway, use `--stamp VERSION=…`

## a wheel built from a source distribution

a source distribution contains the transpiled python, with the stamps already filled in.
a wheel built from it, or a `pip install` from source, has the same values

## stamps are not a place for secrets

a stamp is written into the built file as a literal, so anyone who has the wheel can read
it. a stamp value that is rejected is also printed in the build log. read a secret from
the environment at startup instead
