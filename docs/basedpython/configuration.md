# configuration

a project is configured by a `basedpython.toml` at its root, or by the
`[tool.basedpython]` section of its `pyproject.toml`

```toml
# basedpython.toml
[run]
main = "app.cli"

[rules]
override-raise = "ignore"
```

the same settings in `pyproject.toml`, where every table is prefixed:

```toml
[tool.basedpython.run]
main = "app.cli"

[tool.basedpython.rules]
override-raise = "ignore"
```

`by check`, `by run`, `by build` and the other commands all read the same options

## experimental features

a feature under `[experimental]` is off unless the project turns it on by name. it
may change or be removed without a deprecation period:

```toml
# basedpython.toml
[experimental]
module-api = true
```

| option         | what it turns on                                                 |
| -------------- | ---------------------------------------------------------------- |
| `module-api`   | [`implements` declarations](features/module-api.md) are enforced |
| `build-stamps` | a [`build:` block](features/build-stamps.md) declares stamps     |

the setting applies to the whole project: `[[overrides]]` does not read this section

using an experimental construct without turning it on is an error

## the preset

`type-checking-preset` supplies the defaults that `rules` and `analysis` start from:

```toml
type-checking-preset = "ty-compatible"
```

| preset          | what it means                                                                                                |
| --------------- | ------------------------------------------------------------------------------------------------------------ |
| `strict`        | basedpython's diagnostics and its stricter analysis options are on. this is the default                      |
| `ty-compatible` | [ty](https://github.com/astral-sh/ty)'s own defaults: basedpython's diagnostics and analysis options are off |

`rules` and `analysis` settings win over the preset:

```toml
type-checking-preset = "ty-compatible"

[analysis]
# but keep this one basedpython feature
precise-unsolved-typevars = true
```

the preset also decides which diagnostics exist. a basedpython-only rule does not exist
under `ty-compatible`: naming it in `rules` is reported as an unknown rule, and
`rules = { all = "error" }` does not turn it on

## option groups

| group         | what it configures                                                               |
| ------------- | -------------------------------------------------------------------------------- |
| `environment` | the python version, platform, and where to find dependencies                     |
| `src`         | which files belong to the project (`include`, `exclude`, `respect-ignore-files`) |
| `rules`       | the severity of each diagnostic: `ignore`, `warn` or `error`                     |
| `analysis`    | how types are inferred, including the basedpython-only strictness switches       |
| `terminal`    | diagnostic output format, and whether warnings fail the run                      |
| `run`         | the project entry point for [`by run`](by-run.md)                                |
| `build`       | what a build and a wheel hold (see [packaging](packaging.md))                    |
| `lowering`    | how the transpiler writes some constructs as python                              |
| `compile`     | what [native compilation](features/compilation.md) may assume                    |
| `editor`      | editor behaviour                                                                 |
| `overrides`   | per-path variations of `rules` and `analysis`                                    |

individual options are documented with the feature they belong to, for example
[`analysis.sound-types`](features/sound-types.md),
[`analysis.precise-unsolved-typevars`](features/precise-unsolved-typevars.md) and
[`rules.override-raise`](features/exceptions.md#overrides). `by check --help`
lists the command line equivalents

## ty's names are read too

basedpython is built on [ty](https://github.com/astral-sh/ty), and a project
configured for ty is checked with that configuration: a `ty.toml` is read like a
`basedpython.toml`, and a `[tool.ty]` section like `[tool.basedpython]`

where both appear, basedpython's name wins and ty's is ignored as a whole, with a
warning. the two are never mixed:

```toml
[tool.ty.rules]
division-by-zero = "ignore"  # not read

[tool.basedpython.rules]
unresolved-import = "warn"
```

so a project that adds `[tool.basedpython]` moves everything it had in `[tool.ty]`
there. [`by ty`](cli-reference.md#ruff-and-ty) is the other way around: it reads
ty's names and never basedpython's

## precedence

for a given project, highest precedence first:

1. command line options, such as `--python-version`, `--error` and `--config KEY=VALUE`
1. the file given to `--config-file`, which replaces the project's own configuration
1. the project's `basedpython.toml`, else its `ty.toml`, else the `[tool.basedpython]` section of
    its `pyproject.toml`, else the `[tool.ty]` section
1. the [user-level configuration](#user-level-configuration)

where a configuration file replaces the `pyproject.toml` sections, the `[project]`
table is still read: the project keeps its name, and the `requires-python` lower
bound still supplies the python version when `environment.python-version` is unset

## project discovery

the project root is the closest ancestor directory of the checked path that has
a `basedpython.toml`, a `ty.toml`, or a `pyproject.toml` with a
`[tool.basedpython]` or `[tool.ty]` section. failing that it is the closest
directory with any `pyproject.toml`, and failing that the path itself, checked
with default options

a nested package with its own configuration is its own project, and does not read
the configuration above it

## user-level configuration

a `basedpython.toml` in the config directory applies to every project:

| platform     | path                                     |
| ------------ | ---------------------------------------- |
| linux, macos | `~/.config/basedpython/basedpython.toml` |
| windows      | `%APPDATA%\basedpython\basedpython.toml` |

`$XDG_CONFIG_HOME` is honoured where it is set, and `ty/ty.toml` in the same
directory is read as a fallback. any project setting beats it

## per-path overrides

an override applies `rules` and `analysis` settings to the files it matches. use one
to turn a strict option on or off for part of a project:

```toml
[analysis]
sound-types = false

[[overrides]]
include = ["src/core/**"]

[overrides.analysis]
sound-types = true
```

an override cannot set the preset

`include` defaults to everything and `exclude` to nothing; within one override
`exclude` wins. later overrides beat earlier ones, and all of them beat the
top-level `rules` and `analysis`

## per-file configuration

a [PEP 723](https://peps.python.org/pep-0723/) script can carry its own
configuration, which then applies to that file in place of the project's:

```by
# /// script
# [tool.basedpython.rules]
# division-by-zero = "ignore"
# ///

print(4 / 0)
```

a script with a `[tool.basedpython]` or `[tool.ty]` table ignores the project's
configuration, its `[[overrides]]` included, so a rule the table does not
mention is at its default. an empty table is enough to check a script apart from
its project. the command line and the editor still win over the table, the
user-level configuration still fills in under it, and an explicit
`--config-file` replaces it

a script with neither table is configured by its project like any other file,
and an `[[overrides]]` entry that matches it applies

the table can also choose the preset the script's `rules` and `analysis` start
from:

```by
# /// script
# [tool.basedpython]
# type-checking-preset = "ty-compatible"
# ///
```

the script's preset replaces the project's for that script alone. a preset also
decides which rules exist, so a rule the script's preset leaves out is reported
as an `unknown-rule` and does not apply to the script
