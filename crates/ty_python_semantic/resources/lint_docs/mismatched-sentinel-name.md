## What it does

Checks for `builtins.sentinel` and `typing_extensions.Sentinel` definitions whose `name` argument
does not match the variable they are assigned to. In a class body, the expected name is the
variable's name qualified by the names of the enclosing classes, such as `"Container.UNSET"` for
`UNSET` in `class Container`. That is the name pickle finds a class attribute by. This applies under
`analysis.qualified-class-attribute-names`, which the `ty-compatible` preset turns off, leaving the
variable's name alone or its full class path expected.

## Why is this bad?

A mismatched name can be a typo and can make a sentinel's runtime representation confusing.

## Default level

This rule is disabled by default because sentinel names are not required to match their assigned
variables, and sometimes the preferred `__repr__` for a sentinel may include non-identifier
characters.

Enable this rule to enforce consistent sentinel naming.

## Examples

```toml
[analysis]
qualified-class-attribute-names = true
```

```python
from typing_extensions import Sentinel

MISSING = Sentinel("OTHER")  # error: [mismatched-sentinel-name]


class Container:
    UNSET = Sentinel("UNSET")  # error: [mismatched-sentinel-name]
```

Use a matching name instead, qualified by the class path in a class body:

```python
from typing_extensions import Sentinel

MISSING = Sentinel("MISSING")


class Container:
    UNSET = Sentinel("Container.UNSET")
```

## Fix safety

This rule's autofix is always marked as unsafe because the runtime name may intentionally differ
from the variable name.
