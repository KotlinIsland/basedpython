# lexical return callable type variables

the `lexical-return-callable-typevars` option changes how a type parameter that is only used in
the return type is read:

```python
from typing import Callable

def remembers_first[T]() -> Callable[[T], T]:
    state: list[T] = []

    def remember(t: T) -> T:
        if state:
            return state[0]
        state.append(t)
        return t

    return remember

remember: Callable[[int], int] = remembers_first()
remember(1) + 1
remember("a")  # error: [invalid-argument-type]
```

to turn it on:

```toml
[tool.basedpython.analysis]
lexical-return-callable-typevars = true
```

- when it is off, which is the default, the returned callable is generic. each call of
    `remember` solves `T` again, and the call with `"a"` is accepted when `remember` has no
    annotation, although it returns `1`
- when it is on, `T` belongs to `remembers_first`. each call of `remembers_first` has one `T`

if a call does not determine `T`, the result is `(Unknown) -> Unknown`. so
`remember = remembers_first()` without an annotation reports nothing in either case

the option applies to `.py` and `.by` files

## returning a generic callable

with the option on, a function that returns a generic callable has to declare it with a
protocol:

```python
from typing import Protocol

class Identity(Protocol):
    def __call__[T](self, t: T, /) -> T: ...

def identity_factory() -> Identity:
    def identity[T](t: T) -> T:
        return t

    return identity

identity = identity_factory()
identity(1)
identity("a")
```

## decorator factories in dependencies

many packages declare a decorator factory as `def route(rule: str) -> Callable[[F], F]`. with
the option on, a function decorated with one has the type `Unknown`

the option is applied to each module by its own setting, so it can be turned on for the code of
the project only:

```toml
[[tool.basedpython.overrides]]
include = ["src/**"]

[tool.basedpython.overrides.analysis]
lexical-return-callable-typevars = true
```

## the standard library

the option does not apply to the stubs of the standard library, where decorators such as
`unittest.skip` are declared in this way. to include them:

```toml
[tool.basedpython.analysis]
lexical-return-callable-typevars = true
lexical-return-callable-typevars-in-typeshed = true
```
