## What it does

Checks whether the class name passed to a functional enum constructor, such as `Enum`, `IntEnum`, or
`Flag`, differs from the assigned variable's name.

This rule is only applied if ty infers a string literal type for the class name argument.

In a class body, the expected name is the variable's name qualified by the names of the enclosing
classes, back to the nearest function or the module: `"Config.Color"` for `Color` in `class Config`.
That is the name pickle finds a class attribute by. A function's locals are found by no name, so in
a function, and in a class a function defines, the path starts over. This applies under
`analysis.qualified-class-attribute-names`, which the `ty-compatible` preset turns off, leaving the
variable's name alone expected.

## Why is this bad?

A mismatched name can be a typo and can make an enum's runtime representation confusing.

## Default level

This rule is disabled by default because enum names are not required to match their assigned
variables, and sometimes the preferred `__repr__` for an enum may include non-identifier characters.

Enable this rule to enforce consistent enum naming.

## Examples

```toml
[analysis]
qualified-class-attribute-names = true
```

```python
from enum import Enum

# error: [mismatched-enum-name] "Expected "Color", got "Colour""
Color = Enum("Colour", "RED BLUE")
```

In a class body, use the qualified name:

```python
from enum import Enum


class Config:
    # error: [mismatched-enum-name] "Expected "Config.Color", got "Color""
    Color = Enum("Color", "RED BLUE")
    Shade = Enum("Config.Shade", "LIGHT DARK")
```

## Fix safety

This rule's autofix is always marked as unsafe because the runtime name may intentionally differ
from the variable name.

## Rule history

- v0.0.108: Split out from `mismatched-type-name`.
