# polyfills

python syntax that is newer than the target version is rewritten into an older equivalent. with a
target of python 3.11, this:

```python
class Map[K, V]: ...
```

transpiles to:

```python
from typing import TypeVar, Generic

_K = TypeVar("_K")
_V = TypeVar("_V")

class Map(Generic[_K, _V]): ...
```

the target is the python version of the project, or the `--min-version` flag of `by run` and
`by transpile`. the oldest target is python 3.7

syntax that is newer than the target, and has no polyfill, is an error:

```text
error[invalid-syntax]: Cannot use `except*` on Python 3.10 (syntax was added in Python 3.11)
```

## summary

<!-- begin generated: summary -->

| feature                                                       | added in | output for an older target  | oldest target |
| ------------------------------------------------------------- | -------- | --------------------------- | ------------- |
| [`except A, B:`](#except-without-parentheses)                 | 3.14     | `except (A, B):`            | 3.7           |
| [type parameter defaults](#generic-classes-and-functions)     | 3.13     | `typing_extensions.TypeVar` | 3.7           |
| [`class A[T]` and `def f[T]`](#generic-classes-and-functions) | 3.12     | `TypeVar` and `Generic`     | 3.7           |
| [`type` statements](#type-aliases)                            | 3.12     | `TypeAliasType`             | 3.7           |
| [`match`](#match-statements)                                  | 3.10     | `if` and `elif`             | 3.8           |
| [`X \| Y` at runtime](#unions)                                | 3.10     | `Union[X, Y]`               | 3.7           |

<!-- end generated -->

[names from `typing`](#names-from-typing) and [three functions of the standard library](#standard-library)
are replaced too

these have no polyfill, and are an error for an older target:

<!-- begin generated: not polyfilled -->

| feature                                                                              | oldest target |
| ------------------------------------------------------------------------------------ | ------------- |
| `except*`                                                                            | 3.11          |
| t-strings. a [custom string tag](string-tags.md) works on every version              | 3.14          |
| quotes that are reused inside an f-string                                            | 3.12          |
| [reified type parameters](types-at-runtime.md#reified-type-parameters-of-a-function) | 3.12          |
| reified type parameters with a default                                               | 3.13          |
| [destructuring](destructuring.md)                                                    | 3.10          |
| [`if let`](if-let.md)                                                                | 3.10          |

<!-- end generated -->

`list[int]` and other subscripted builtin classes that are evaluated at runtime fail below python 3.9.
this is not reported as an error

## `except` without parentheses

```python
try:
    connect()
except TimeoutError, ConnectionRefusedError:
    retry()
```

transpiles to:

```python
try:
    connect()
except (TimeoutError, ConnectionRefusedError):
    retry()
```

the same goes for `except*`

## generic classes and functions

| source                                                                 | output                                        |
| ---------------------------------------------------------------------- | --------------------------------------------- |
| `class A[T]: ...`                                                      | `class A(Generic[_T]): ...`                   |
| `class A[K, V](dict[K, V]): ...`                                       | `class A(dict[_K, _V], Generic[_K, _V]): ...` |
| `def f[T](x: T) -> T: ...`                                             | `def f(x: _T) -> _T: ...`                     |
| `[T: int]`                                                             | `_T = TypeVar("_T", bound=int)`               |
| `[T in (int, str)]` ([type parameter constraint](type-constraints.md)) | `_T = TypeVar("_T", int, str)`                |
| `[out T]` ([variance](variance.md))                                    | `_T = TypeVar("_T", covariant=True)`          |
| `[T = int]`                                                            | `_T = TypeVar("_T", default=int)`             |
| `[*Ts]`                                                                | `_Ts = TypeVarTuple("_Ts")`                   |
| `[**P]`                                                                | `_P = ParamSpec("_P")`                        |

`default=` needs python 3.13, so with a default, `TypeVar`, `TypeVarTuple` and `ParamSpec` are
imported from `typing_extensions`:

```python
class Row[T = str, *Ts = *tuple[int, str]]: ...
```

transpiles to:

```python
from typing import Generic
from typing_extensions import TypeVar, TypeVarTuple, Unpack

_T = TypeVar("_T", default=str)
_Ts = TypeVarTuple("_Ts", default=Unpack[tuple[int, str]])

class Row(Generic[_T, *_Ts]): ...
```

with a target of python 3.12, only the declarations with a default are rewritten

### where the type variables are declared

- a `TypeVar` is declared at module level, above the class or function that uses it. a bound or
    default that uses a local name of a function is declared in that function
- a bound that uses a name from the enclosing class becomes a string, as in
    `TypeVar("_T", bound="Config.Inner")`
- a second type parameter of the same name, with a different declaration, gets a number: `_T_1`
- a name that the module already uses is avoided. a module with its own `_T` gets `_T2`, and one
    that imports `TypeVar` from `typing` gets `_TypeVar` for the one from `typing_extensions`

## `type` aliases

```python
type Point = tuple[int, int]
type Grid[T] = list[list[T]]
```

transpiles to:

```python
from typing import TypeVar
from typing_extensions import TypeAliasType

Point = TypeAliasType("Point", tuple[int, int])

_T = TypeVar("_T")
Grid = TypeAliasType("Grid", list[list[_T]], type_params=(_T,))
```

an alias in a class body includes the name of the class, as in `TypeAliasType("Config.Point", ...)`,
so that it can be pickled. the `__name__` of an alias that python creates is only `Point`

## `match` statements

a `match` becomes a chain of `if` and `elif`:

```python
def f(point: Point):
    match point:
        case Point(0, y) if y > 0:
            north(y)
        case _:
            elsewhere()
```

transpiles to:

```python
def f(point: Point):
    if [__by_match_0__ := (point)]:
        if isinstance(__by_match_0__, (__by_match_1__ := (Point))) and ...:
            north(y)
        else:
            elsewhere()
```

this includes the `match` statements that [statement expressions](statement-expressions.md) and
[enums](enums.md) produce

- the subject is evaluated once, and the cases are tried in order
- the case bodies stay on the same lines
- a comment inside a pattern is removed
- the temporary variables (`__by_match_0__`) still exist after the statement

## unions

`int | str` raises `TypeError` below python 3.10, so a union that is evaluated at runtime is
rewritten:

```python
Alias = int | str
isinstance(x, int | None)
cast(int | str, value)
Rows = list[int | None]
class Items(list[int | str]): ...
```

transpiles to:

```python
Alias = Union[int, str]
isinstance(x, (int, type(None),))
cast(Union[int, str], value)
Rows = list[Union[int, None]]
class Items(list[Union[int, str]]): ...
```

- the second argument of `isinstance` and `issubclass` becomes a tuple, because they do not accept
    a `Union`
- the bound, default and constraints of a type parameter are rewritten too
- a `|` in an annotation is not changed. the output starts with
    `from __future__ import annotations`, so annotations are not evaluated
- [`T?`](optional-types.md) and `A or B` become `Union[T, None]` and `Union[A, B]`, in annotations
    too
- `|` between values that are not types is not changed

a union that is assigned to a name cannot be passed to `isinstance`. with `Alias = int | str`,
`isinstance(x, Alias)` is an `invalid-argument-type` error. write the union in the call instead

## names from `typing`

a name that is newer than the target is imported from
[`typing_extensions`](https://pypi.org/project/typing-extensions/):

```python
from typing import Self, TypeVar
```

transpiles to:

```python
from typing import TypeVar
from typing_extensions import Self
```

<!-- begin generated: typing names -->

| added in | names                                                                                                                                                                                          |
| -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 3.10     | `Concatenate`, `ParamSpec`, `ParamSpecArgs`, `ParamSpecKwargs`, `TypeAlias`, `TypeGuard`, `is_typeddict`                                                                                       |
| 3.11     | `LiteralString`, `Never`, `NotRequired`, `Required`, `Self`, `TypeVarTuple`, `Unpack`, `assert_never`, `assert_type`, `clear_overloads`, `dataclass_transform`, `get_overloads`, `reveal_type` |
| 3.12     | `TypeAliasType`, `override`                                                                                                                                                                    |
| 3.13     | `NoDefault`, `ReadOnly`, `TypeIs`, `get_protocol_members`, `is_protocol`, `deprecated` from `warnings`                                                                                         |

<!-- end generated -->

this only applies to `from typing import ...`. with `import typing`, `typing.Never` is an error on
an older version

the project then needs `typing_extensions` at runtime. a build adds the
[dependency](../packaging.md#dependencies-lowering-adds) to the wheel

## standard library

for a target without them, these are rewritten when written exactly like this, with the name of the
module:

<!-- begin generated: standard library -->

| source            | added in | output                  |
| ----------------- | -------- | ----------------------- |
| `datetime.UTC`    | 3.11     | `datetime.timezone.utc` |
| `sys.exception()` | 3.11     | `sys.exc_info()[1]`     |
| `math.exp2(x)`    | 3.11     | `2 ** (x)`              |

<!-- end generated -->

the type checker still reports them as a `missing-attribute`

nothing else in the standard library is replaced. using a function or module that the target
version does not have is an error
