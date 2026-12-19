## What it does

Checks whether the name passed to `TypeAliasType` differs from the assigned variable, or if ty
cannot determine the value of a string passed to the `name` argument.

In a class body, the expected name is the variable's name qualified by the names of the enclosing
classes, back to the nearest function or the module: `"Config.UserId"` for `UserId` in
`class Config`. That is the name pickle finds a class attribute by. A function's locals are found by
no name, so in a function, and in a class a function defines, the path starts over. This applies
under `analysis.qualified-class-attribute-names`, which the `ty-compatible` preset turns off,
leaving the variable's name alone expected.

## Why is this bad?

A mismatched name can be a typo and can make a type alias's runtime representation confusing.

## Examples

```toml
[analysis]
qualified-class-attribute-names = true
```

```python
from typing_extensions import TypeAliasType

# error: "Expected "UserId", got "Id""
UserId = TypeAliasType("Id", int)


def f(x: str):
    # error: "Cannot verify that a value of type `str` matches "Id""
    Id = TypeAliasType(x, int)
```

In a class body, use the qualified name:

```python
from typing_extensions import TypeAliasType


class Config:
    # error: "Expected "Config.UserId", got "UserId""
    UserId = TypeAliasType("UserId", int)
    GroupId = TypeAliasType("Config.GroupId", int)
```

## Fix safety

This rule's autofix is usually marked as safe. ty marks it as unsafe if either of the following
conditions holds:

- The definition is outside module scope in a non-stub file. Changing the name can break pickling in
    these scenarios.
- The `name` argument is more complex than a single string literal or a simple variable name like
    `x`. Replacing a more complex expression can remove comments between adjacent literals or skip
    side effects.

## Rule history

- v0.0.108: Split out from `mismatched-type-name`.
