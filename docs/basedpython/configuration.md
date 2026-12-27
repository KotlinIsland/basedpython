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

`by check`, `by lint`, `by format`, `by run`, `by build` and the other commands all read the same
configuration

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
| `lint`        | which rules [`by lint`](features/linter.md) reports, and the options of each     |
| `format`      | how `by format` [writes files](#linting-and-formatting)                          |
| `terminal`    | diagnostic output format, and whether warnings fail the run                      |
| `run`         | the project entry point for [`by run`](by-run.md)                                |
| `build`       | what a build and a wheel hold (see [packaging](packaging.md))                    |
| `lowering`    | how the transpiler writes some constructs as python                              |
| `compile`     | what [native compilation](features/compilation.md) may assume                    |
| `editor`      | editor behaviour                                                                 |
| `overrides`   | per-path variations of `rules`, `analysis`, `lint` and `format`                  |

individual options are documented with the feature they belong to, for example
[`analysis.sound-types`](features/sound-types.md),
[`analysis.precise-unsolved-typevars`](features/precise-unsolved-typevars.md) and
[`rules.override-raise`](features/exceptions.md#overrides). `by check --help`
lists the command line equivalents

## linting and formatting

`by lint` and `by format` are configured beside everything else. `line-length` and
`indent-width` are for both:

```toml
[tool.basedpython]
line-length = 100

[tool.basedpython.lint]
select = ["E", "F", "I", "BY"]

[tool.basedpython.lint.isort]
combine-as-imports = true

[tool.basedpython.format]
quote-style = "single"
```

the `lint` and `format` tables have the options of ruff's
[`lint`](https://docs.astral.sh/ruff/settings/#lint) and
[`format`](https://docs.astral.sh/ruff/settings/#format) tables

the settings `by check` already has are not repeated for the linter:

| ruff's setting                         | what `by lint` and `by format` use                      |
| -------------------------------------- | ------------------------------------------------------- |
| `target-version`                       | `environment.python-version`, or else `requires-python` |
| `src`                                  | `environment.root`, or else the layout of the project   |
| `include`, `exclude`, `extend-exclude` | `src.include` and `src.exclude`                         |
| `respect-gitignore`                    | `src.respect-ignore-files`                              |
| `output-format`                        | `terminal.output-format`                                |

ruff's other settings outside `lint` and `format`, such as `fix` and `cache-dir`, have no place in
the configuration. most of them can be given as command line options, such as `by lint --fix`

one configuration is for the whole project. a `ruff.toml` or a `[tool.ruff]` in one of its
directories is not read, with a warning. use an [override](#per-path-overrides) where a directory differs.
a directory with a `basedpython.toml` or a `[tool.basedpython]` of its own is
[another project](#project-discovery), and is linted and formatted with that configuration

a file is linted the same wherever the command is run, and in an editor. a directory configured by a
`ty.toml` or a `[tool.ty]` is linted with the configuration above it, unless it also has a
`ruff.toml` or a `[tool.ruff]`

### projects configured for ruff

a project with no basedpython configuration is linted and formatted as ruff does it, from its
`ruff.toml` or `[tool.ruff]`. once the project has a `basedpython.toml` or a
`[tool.basedpython]`, ruff's configuration is ignored as a whole, with a warning. to move it:

- `[tool.ruff.lint]` becomes `[tool.basedpython.lint]`, and `[tool.ruff.format]` becomes
    `[tool.basedpython.format]`
- `line-length` and `indent-width` move to `[tool.basedpython]`
- the settings in the table above move to the options beside them. `src.include` and `src.exclude`
    match paths from the root of the project, so ruff's `exclude = ["legacy"]`, which leaves out
    every directory of that name, is `src.exclude = ["**/legacy"]`
- the configuration of a nested directory becomes an `[[tool.basedpython.overrides]]`

## ty's names are read too

basedpython is built on [ty](https://github.com/astral-sh/ty), and a project
configured for ty is checked with that configuration: a `ty.toml` is read like a
`basedpython.toml`, and a `[tool.ty]` section like `[tool.basedpython]`. they do not
configure the linter or the formatter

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
1. the file given to `--config-file`, which replaces the project's own configuration. `by lint` and
    `by format` have no `--config-file`: their `--config` takes a file as well as `KEY=VALUE`
1. the project's `basedpython.toml`, else the `[tool.basedpython]` section of its `pyproject.toml`,
    else its `ty.toml`, else the `[tool.ty]` section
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
directory is read as a fallback. a project's setting beats the same setting here, but an
`[[overrides]]` here still applies over the project's top-level settings

its `lint` and `format` settings apply to a project with a basedpython configuration, and where
neither basedpython nor ruff is configured. they do not apply to a project configured for ruff

## per-path overrides

an override applies settings to the files it matches: `rules`, `analysis`, `lint`, `format`,
`line-length` and `indent-width`. use one to turn a strict option on or off for part of a project:

```toml
[analysis]
sound-types = false

[[overrides]]
include = ["src/core/**"]

[overrides.analysis]
sound-types = true
```

or to lint and format the tests differently:

```toml
[[overrides]]
include = ["tests/**"]

[overrides.lint]
extend-select = ["PT"]

[overrides.format]
quote-style = "double"
```

`extend-select` adds to the rules of the project, and `select` replaces them

an override cannot set the preset

`include` defaults to everything and `exclude` to nothing; within one override
`exclude` wins. later overrides beat earlier ones, and all of them beat the
top-level settings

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

`by lint` and `by format` do not read the table: they configure a script by its project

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
