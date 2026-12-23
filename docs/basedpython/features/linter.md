# linting

`buff` lints and formats `.by` source. it is ruff, so it reads ruff's
configuration out of `pyproject.toml` and every rule ruff ships is available:

```toml
[tool.ruff.lint]
select = ["E", "F", "BY"]
```

`BY` is basedpython's own rule prefix. most of those rules look for a python
spelling of something basedpython has syntax for:

| code    | name                       | what it finds                                                              |
| ------- | -------------------------- | -------------------------------------------------------------------------- |
| `BY001` | `manual-none-coalesce`     | a conditional expression that is a [`??`](none-coalesce.md)                |
| `BY002` | `manual-optional-chain`    | a conditional expression that is a [`?.`](optional-chaining.md)            |
| `BY003` | `manual-isinstance`        | an `isinstance` call that is an [`is`](identity-swap.md)                   |
| `BY004` | `manual-super-call`        | `super()` where [`super`](super.md) will do                                |
| `BY007` | `manual-any-annotation`    | `Any` where [`dynamic`](dynamic.md) will do                                |
| `BY009` | `manual-unpack-annotation` | `Unpack[…]` where [`*`](unpack-syntax.md) will do                          |
| `BY010` | `manual-typeof-annotation` | `TypeOf[…]` where [`typeof`](typeof.md) will do                            |
| `BY011` | `manual-re-export`         | `import name as name`, which is [`export`](export-imports.md)              |
| `BY012` | `redundant-typing-import`  | an import of a member [already implicit](implicit-typing.md)               |
| `BY017` | `unnecessary-stub-body`    | a `: ...` body an [empty declaration](empty-declarations.md) needs no more |
| `BY019` | `manual-sentinel`          | a `Sentinel(…)` assignment, which is [`sentinel`](sentinel.md)             |
| `BY020` | `manual-cast-call`         | a `typing.cast` call, which is the [`cast`](cast.md) keyword               |
| `BY021` | `manual-property`          | a `@property`, which is a [declaration with accessors](properties.md)      |
| `BY022` | `manual-modifier`          | a decorator that is a [modifier keyword](modifiers.md)                     |
| `BY023` | `manual-tuple-annotation`  | a `tuple[…]` annotation, which is a [tuple type](tuple-types.md)           |
| `BY101` | `redundant-none-coalesce`  | a `??` whose fallback cannot change the result                             |

every one of them is fixable. `BY020`'s fix is the only one that is always
unsafe — the `cast!` it writes is [checked](checked-cast.md) where `typing.cast`
is a no-op, so the rewrite adds a way for the program to fail.

`BY021` is the only one that sometimes has no fix to offer. an accessor body is
re-rendered when it is lowered and does not keep a comment, so a property with a
comment in it is reported and left for you to move. a tuple type is re-rendered
the same way, so `BY023`'s fix is unsafe on an annotation with a comment in it.

they also compose with the upstream rules that produce their input. `SIM108`
turns an `if` / `else` block into a conditional expression, and `BY001` takes it
the rest of the way, so one `--fix` run rewrites

```by
if a is None:
    result = b
else:
    result = a
```

into

```by
result = a ?? b
```

## formatting in an editor

`buff server` formats a `.by` document as it formats python, the whole of it
with `textDocument/formatting` and a selection with
`textDocument/rangeFormatting`, which lays out again only the statements the
range covers. to a client that registers formatting dynamically it registers
both for the `basedpython` language as well as `python`, so a client that names
`.by` documents `basedpython` is offered them. the server reports its name as
`buff` in the `serverInfo` of its `initialize` answer, and `buff` is the source of
its diagnostics

an editor that shows the project's code style, or draws its right margin
where `buff` wraps, asks `buff/formatSettings` for a document it has opened:

```json
{ "textDocument": { "uri": "file:///src/main.by" } }
```

and is answered with the settings `buff` formats that document with, resolved
from the configuration that governs it and whatever the editor's own settings
override in it, spelled as the configuration spells them:

```json
{
  "lineLength": 100,
  "indentWidth": 4,
  "indentStyle": "space",
  "quoteStyle": "single",
  "lineEnding": "auto",
  "configurationFile": "file:///pyproject.toml"
}
```

`indentStyle` is `space` or `tab`, `quoteStyle` is `double`, `single` or
`preserve`, and `lineEnding` is `auto`, `lf`, `cr-lf` or `native`.
`configurationFile` is the project's configuration file the settings were read
from, and `null` when none configures the document; a configuration file the
editor's own settings name is merged over it without being named here. the
answer is `null` for a document the editor has not opened

to preview that style, an editor asks `buff/formatSample` to format a sample of
its own as `buff` would format a document it has opened:

```json
{
  "textDocument": { "uri": "file:///src/main.by" },
  "text": "def f(a):\n    return call(\"first\", \"second\")\n"
}
```

and is answered with the sample formatted, parsed as that document is, so as
basedpython for a `.by` document, and laid out with the settings
`buff/formatSettings` answers for it. with `line-length = 30`, `indent-width = 2`
and `quote-style = "single"`:

```json
"def f(a):\n  return call(\n    'first', 'second'\n  )\n"
```

the sample stands in for the document's text, which is left as it is, though
settings in the document's own script metadata still apply to it. a sample for
a notebook cell keeps the trailing newline it had or lacked, as formatting the
cell does, and a sample for a markdown document is markdown, whose python code
blocks are formatted. line endings are the ones `line-ending` names, and with
`auto` the sample's own. the answer is `null` for a document the editor has not
opened, that the configuration excludes from formatting or whose script
metadata is invalid, and for a sample that does not parse

## rules and options in an editor

an editor that gives every rule an inspection of its own asks `buff server`
for the rules before any diagnostic arrives, and one that completes and
documents `[tool.ruff]` asks for the options. `buff/explainRule` takes a rule's
`code`, `F401`, or its name, and the others take no parameters:

| request              | answers                                                        |
| -------------------- | -------------------------------------------------------------- |
| `buff/rules`         | every rule `buff` reports under                                |
| `buff/linters`       | the linters the rules come from, as `buff linter` lists them   |
| `buff/configOptions` | every option and section of the configuration, `buff config`'s |
| `buff/explainRule`   | one rule's documentation, by its `code`, `F401`, or its name   |

`buff/rules` answers each rule with the `code` a diagnostic carries, its `name`,
the `prefix` of its `linter` in `buff/linters`, its one-line `summary`, whether a
`fix` is offered `always`, `sometimes` or `none`, its `status` (`stable`,
`preview` or `deprecated`), whether the default selection, the one with no
`select` in any configuration and preview off, reports it as `defaultSelected`,
and the `documentation` `buff rule` prints for it. the `summary` is the first
of the messages the rule reports, with placeholders such as `{name}` left in:

```json
[
  {
    "code": "F401",
    "name": "unused-import",
    "linter": "F",
    "summary": "`{name}` imported but unused; consider using `importlib.util.find_spec` to test for availability",
    "fix": "sometimes",
    "status": "stable",
    "defaultSelected": true,
    "documentation": "# unused-import (F401)\n\nDerived from the **Pyflakes** linter.\n\n..."
  }
]
```

a removed rule is left out. a rule that has only a name, as the preview rule
`pytest-fixture-autouse`, has no `code` and no `linter`, and its diagnostics carry
its name, as every diagnostic does with preview's human-readable names on and
`output-prefer-rule-codes` off.
pycodestyle's codes start with `E` or `W` and pylint's with `PLC`, `PLE`, `PLR`
or `PLW`, so `buff/linters` gives those two their `categories`, and pycodestyle's
own `prefix` is empty:

```json
[
  { "prefix": "F", "name": "Pyflakes", "url": "https://pypi.org/project/pyflakes/" },
  {
    "prefix": "",
    "name": "pycodestyle",
    "url": "https://pypi.org/project/pycodestyle/",
    "categories": [{ "prefix": "E", "name": "Error" }, { "prefix": "W", "name": "Warning" }]
  }
]
```

`buff/configOptions` answers a list, each section right before what it holds,
each entry by its `name` dotted from the top of `[tool.ruff]`, or of a
`ruff.toml`, and of `kind` `section` or `field`. a section has its `doc`, and a
field its `doc`, `default`, `valueType` and the `example` TOML written in the
section's table, with its `scope` where the example is written in a table of its
own, and `deprecated`, with `since` and `message`, for an option no longer to be
used:

```json
[
  { "name": "lint", "kind": "section", "doc": "Configures how Ruff checks your code.\n\n..." },
  {
    "name": "lint.select",
    "kind": "field",
    "doc": "A list of rule codes or prefixes to enable. ...",
    "default": "See https://docs.astral.sh/ruff/default-rules/ or run `ruff check --show-settings --isolated`",
    "valueType": "list[RuleSelector]",
    "example": "# On top of the defaults, enable flake8-bugbear (`B`) and flake8-quotes (`Q`).\nextend-select = [\"B\", \"Q\"]"
  }
]
```

writing the codes of a `# noqa:`, or of a file-level `# ruff: noqa:` on a line
of its own, completion offers each code that starts with what is written of it,
right after the `:`, a `,` or the space after a code every code, each with the
rule's name and the documentation `buff rule` prints for it, in a `.by` file as
in a python one. a code is written in capitals, as it is read: a lowercase word
starts the reason. hovering a code shows what its rule is. nothing completes
anywhere else, the reason after the codes and a `# ruff: ignore[...]`,
`# ruff: disable[...]` or `# ruff: enable[...]` included, so `buff server`
answers an empty list there, leaving completion to `by server`:

```python
import os  # noqa: F40‸
```

offers `F401` to `F407`

in a `# ty: ignore[...]` comment, `by server` completes the type checker's rules (see
[quick fixes](editor.md#quick-fixes))

## what the linter does not check

the linter reads one file at a time and has no types. anything that takes a type
to decide is `by check`'s job instead, and reporting it in both places would
mean two answers that can disagree. that split is why a `once` callback the
callee never calls is `once-not-called` in the checker and has no `BY` rule
here, and why `t[0]` is not reported as a
[tuple member access](tuple-index.md) — whether `t` is a tuple is a type
question

`F401` is the one upstream rule that follows from that split. whether an
import is used can be a type question in a `.by` file — an import may be there
only for the [extensions](extensions.md) its module declares — so `F401` does
not check `.by` or `.byi` files, and `by check` reports them as
[`unused-import`](unused-imports.md), with `F401`'s rules. a `# noqa: F401` in a
`.by` file suppresses nothing any more, and `RUF100` reports it where it is
enabled; write `# ty: ignore[unused-import]` instead

## upstream rules on `.by` source

ruff's own rules are written for python source, and two things follow from that.

a rule that resolves a name through its import does not see a name basedpython
resolves for you. `UP045` rewrites `Optional[int]` to `int | None` when
`Optional` was imported, and says nothing when it was left to
[implicit typing](implicit-typing.md) — the same annotation, reported or not
depending on a line that basedpython does not need

a rule that suggests a replacement suggests the python one. `SIM108` above is
the case where that composes; where it does not, the suggestion is still valid
`.by`, just not the shortest way to write it. `E721` is the exception, and names
basedpython's operators instead, because python's advice there — reach for `is`
— spells [a type test](parametric-type-tests.md) in `.by` rather than the
identity comparison it means in python

a rule that reads a construct as the python it resembles is a false positive,
and each one is answered where the misreading is, not by silencing the rule:

- `or` and `and` inside a type expression are
    [union and intersection](or-and-types.md), so the boolean rules — `SIM222`,
    `SIM223`, `RUF021` — say nothing there
- a bare string in a type position is
    [the literal type](literal-types.md), not a forward reference, so `UP037`
    does not offer to take its quotes off
- `is` is a type test unless its right-hand side is a literal, so `F632` reports
    only what really compares identity: the `===` and `!==` spellings, and an
    `is` against a literal
- a [match type](match-types.md)'s `case` arms are types, so `E701` does not
    read the `:` in one as opening a suite
- a [destructuring](destructuring.md) binder always binds, so its captures are
    reported the way the equivalent python unpacking's are — `B007` for a loop,
    `F841` never
- a type parameter is not a constant, however the one-letter convention spells
    it, so `assert T == int` is not a `SIM300` yoda condition

`F821` is the older instance of the same thing: an unqualified builder inside a
[trailing-lambda](trailing-lambdas.md) block resolves against the block's
[implicit receiver](implicit-receivers.md), and the linter cannot see receiver
types, so it defers every unresolved name inside a block to `by check`. the
same deferral covers `self` and an
[enum variant](context-sensitive-resolution.md) written bare
