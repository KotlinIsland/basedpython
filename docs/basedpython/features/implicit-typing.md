# implicit typing imports

names from `typing` can be used in a `.by` file without importing them. the import is added to
the output:

```by
a: Sequence[int]
```

transpiles to:

```python
from typing import Sequence
a: Sequence[int]
```

a name that is too new for the target python version, such as `Self` or `LiteralString`, is
imported from `typing_extensions`

if the file imports or defines the name itself, no import is added

## which names

the names that describe a type are available:

- abstract base classes, such as `Sequence`, `Mapping`, `Iterable` and `Iterator`
- `Any`, `Self`, `Never`, `LiteralString`, `Optional`, `Union`, `Annotated` and `TypeGuard`
- `Required`, `NotRequired` and `ReadOnly`
- `Callable`, which can also be written with the [callable syntax](callable.md)
- the `Supports*` protocols, such as `SupportsInt`

names that basedpython has its own syntax for have to be imported:

| name                                                | use instead                                        |
| --------------------------------------------------- | -------------------------------------------------- |
| `Final`, `ClassVar`, `NewType`, `final`, `override` | [modifiers](modifiers.md)                          |
| `Literal`                                           | [literal types](literal-types.md)                  |
| `Protocol`                                          | [`protocol`](modifiers.md#class-modifiers)         |
| `Generic`, `TypeVar`, `ParamSpec`, `TypeVarTuple`   | [type parameters](generics.md)                     |
| `Unpack`                                            | [unpack syntax](unpack-syntax.md)                  |
| `NamedTuple`                                        | [anonymous named tuples](anonymous-named-tuple.md) |
| `TypedDict`                                         | [typed dict literals](typed-dict-literal.md)       |
| `TypeIs`                                            | [type narrowing predicates](type-is.md)            |
| `TypeAlias`                                         | the `type X = …` statement                         |

functions such as `cast`, `overload`, `get_args` and `assert_type` have to be imported too
