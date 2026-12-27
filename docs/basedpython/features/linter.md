# linting

`by lint` lints `.by` and `.py` files, and `by format` formats them. they are ruff, so they have every
rule and option of ruff:

```toml
[tool.basedpython.lint]
select = ["E", "F", "BY"]
```

see [configuration](../configuration.md#linting-and-formatting) for how they are configured, and
what happens in a project that already configures ruff

## basedpython rules

rules that start with `BY` are specific to basedpython. most of them find python code that has
a shorter form in basedpython:

| code    | name                       | reports                                                                         |
| ------- | -------------------------- | ------------------------------------------------------------------------------- |
| `BY001` | `manual-none-coalesce`     | a conditional expression that can be written with [`??`](none-coalesce.md)      |
| `BY002` | `manual-optional-chain`    | a conditional expression that can be written with [`?.`](optional-chaining.md)  |
| `BY003` | `manual-isinstance`        | an `isinstance` call that can be written with [`is`](identity-swap.md)          |
| `BY004` | `manual-super-call`        | `super()` where [`super`](super.md) can be used                                 |
| `BY007` | `manual-any-annotation`    | `Any` where [`dynamic`](dynamic.md) can be used                                 |
| `BY009` | `manual-unpack-annotation` | `Unpack[…]` where [`*`](unpack-syntax.md) can be used                           |
| `BY010` | `manual-typeof-annotation` | `TypeOf[…]` where [`typeof`](typeof.md) can be used                             |
| `BY011` | `manual-re-export`         | `import name as name`, which can be written with [`export`](export-imports.md)  |
| `BY012` | `redundant-typing-import`  | an import of a name that is [available without one](implicit-typing.md)         |
| `BY017` | `unnecessary-stub-body`    | a `: ...` body that can be [left out](empty-declarations.md)                    |
| `BY019` | `manual-sentinel`          | a `Sentinel(…)` assignment, which can be written with [`sentinel`](sentinel.md) |
| `BY020` | `manual-cast-call`         | a `typing.cast` call, which can be written with [`cast`](cast.md)               |
| `BY021` | `manual-property`          | a `@property`, which can be written as a [property declaration](properties.md)  |
| `BY022` | `manual-modifier`          | a decorator that can be written as a [modifier](modifiers.md)                   |
| `BY023` | `manual-tuple-annotation`  | a `tuple[…]` annotation, which can be written as a [tuple type](tuple-types.md) |
| `BY101` | `redundant-none-coalesce`  | a `??` whose fallback cannot change the result                                  |

### fixes

these rules have a fix, with some exceptions:

- the fix of `BY020` is always unsafe. it writes `cast!`, which is [checked](cast.md#cast-raise-on-a-mismatch)
    when the program runs, and `typing.cast` is not
- the fix of `BY003` is always unsafe. an `is` test that the type checker can already decide may
    not run a check. there is no fix for an `isinstance` call with a tuple of classes
- `BY021` has no fix when the property contains a comment. its fix is unsafe when the getter has a
    return type and the parameter of the setter has no annotation
- the other fixes are unsafe when they would remove a comment

unsafe fixes are only applied with `--unsafe-fixes`

the rules can follow a fix from ruff. `SIM108` turns this into a conditional expression, and
`BY001` then rewrites that:

```by
if a is None:
    result = b
else:
    result = a
```

after `by lint --fix`:

```by
result = a ?? b
```

## what the linter does not check

the linter does not know the types in a program. a rule that needs types is part of `by check`.
for example, `once-not-called` and [`unused-import`](unused-imports.md) are reported by
`by check`

`F401` does not check `.by` and `.byi` files, because an import can be there only for the
[extensions](extensions.md) in the module. use `# ty: ignore[unused-import]` to suppress
`unused-import`. a `# noqa: F401` in a `.by` file has no effect

## ruff's rules in `.by` files

some rules of ruff behave differently in a `.by` file:

| rule                         | in a `.by` file                                                                                                                                                                                     |
| ---------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `SIM222`, `SIM223`, `RUF021` | do not report `or` and `and` [in a type](type-operators.md#or-and-and)                                                                                                                              |
| `UP037`                      | does not remove the quotes of a [string literal type](literal-types.md)                                                                                                                             |
| `F632`                       | reports `===` and `!==` with a literal. `is` is a [type test](identity-swap.md), and is not reported                                                                                                |
| `E721`                       | suggests the operators of basedpython                                                                                                                                                               |
| `E701`                       | does not report the cases of a [match type](match-types.md)                                                                                                                                         |
| `B007`                       | reports unused names in a [destructuring](destructuring.md) loop                                                                                                                                    |
| `F841`                       | does not report unused names in a destructuring. one in an `if let` is reported                                                                                                                     |
| `SIM300`                     | does not report a comparison with a type parameter on the left, such as `T == int`                                                                                                                  |
| `F821`                       | does not report names in a [trailing lambda](trailing-lambdas.md) block, or an [enum variant](context-sensitive-resolution.md) written without its enum. `by check` reports those that do not exist |

a rule that looks for an import does not see a name that is
[available without one](implicit-typing.md). `UP045` rewrites `Optional[int]` to `int | None`
only when `Optional` is imported

## linting and formatting in an editor

[`by server`](editor.md) shows what `by lint` reports, and formats a whole file or a selection as
`by format` does. its settings `ty.lint.enable` and `ty.format.enable` turn either off

## rules and options in an editor

the editor completes the codes in a `# noqa:` or `# ruff: noqa:` comment, with the
documentation of each rule. hovering a code shows its rule:

```python
import os  # noqa: F40‸
```

this offers `F401` to `F407`

codes are not completed after `# ruff: ignore[`, `# ruff: disable[` or `# ruff: enable[`

in a `# ty: ignore[...]` comment, it completes the rules of `by check`. see
[quick fixes](editor.md#quick-fixes)
