## What it does

Checks whether the name passed to the functional form of `TypedDict` differs from the assigned
variable, or if ty cannot determine the value of a string passed to the `typename` argument.

In a class body, the expected name is the variable's name qualified by the names of the enclosing
classes, back to the nearest function or the module: `"Config.Movie"` for `Movie` in `class Config`.
That is the name pickle finds a class attribute by. A function's locals are found by no name, so in
a function, and in a class a function defines, the path starts over. This applies under
`analysis.qualified-class-attribute-names`, which the `ty-compatible` preset turns off, leaving the
variable's name alone expected.

## Why is this bad?

A mismatched name can be a typo and can make a `TypedDict`'s runtime representation confusing.

## Examples

```toml
[analysis]
qualified-class-attribute-names = true
```

```python
from typing import TypedDict

# error: "Expected "Movie", got "Film""
Movie = TypedDict("Film", {"title": str})


def f(x: str):
    # error: "Cannot verify that a value of type `str` matches "Film""
    Film = TypedDict(x, {"title": str})
```

In a class body, use the qualified name:

```python
from typing import TypedDict


class Config:
    # error: "Expected "Config.Movie", got "Movie""
    Movie = TypedDict("Movie", {"title": str})
    Show = TypedDict("Config.Show", {"title": str})
```

## Fix safety

This rule's autofix is usually marked as safe. ty marks it as unsafe if either of the following
conditions holds:

- The definition is outside module scope in a non-stub file. Changing the name can break pickling in
    these scenarios.
- The `typename` argument is more complex than a single string literal or a simple variable name
    like `x`. Replacing a more complex expression can remove comments between adjacent literals or
    skip side effects.

## Rule history

- v0.0.108: Split out from `mismatched-type-name`.
