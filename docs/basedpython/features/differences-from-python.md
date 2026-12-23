# differences from python

almost all python source means the same thing in a `.by` file. this page lists the
constructs that don't, so check it before renaming a `.py` file to `.by`

!!! tip "porting existing python"

    [`by transpile --reverse`](../getting-started.md#converting-python-to-basedpython)
    rewrites python source into basedpython idioms, including the constructs
    below

## runtime behaviour

the same source behaves differently when it runs

### `is` is an instance check

`is` means `isinstance` and `===` means identity:

| you write    | python does            |
| ------------ | ---------------------- |
| `x is y`     | `isinstance(x, y)`     |
| `x is not y` | `not isinstance(x, y)` |
| `x === y`    | `x is y`               |
| `x !== y`    | `x is not y`           |

`x is None` stays `x is None` in python, because testing for the type of `None` and testing for
its value have the same result

see [type tests and identity](identity-swap.md)

### a mutable default is re-evaluated per call

```by
def append_one(items=[]):
    items.append(1)
    return items
```

python returns the same list each time, one element longer. basedpython returns
`[1]` every time. numbers, bools, strings, `None` and `...` stay as plain python
defaults. see
[default argument re-evaluation](mutable-defaults.md)

### a loop target is a fresh binding per iteration

```by
fns = []
for i in [1, 2, 3]:
    fns.append(lambda: print(i))
```

python prints `3 3 3`, because the loop has one cell shared by every iteration.
basedpython prints `1 2 3`. comprehension targets bind the same way. see
[unique loop bindings](unique-loop-bindings.md)

### a callable in a class attribute isn't made a method

```by
class Button:
    on_click: (str) -> str = greet

print(Button().on_click("world"))
```

python calls `greet(Button(), "world")`, because `greet` happens to be a function; basedpython
calls `greet("world")`, as the annotation says. a `def` and an attribute with no annotation are
methods as before. see [callable attributes](callable-attributes.md)

### imports are lazy by default

every `import` and `from ... import` in a `.by` file is marked lazy, so the
module's body does not execute until something first touches it:

```by
import os

print(os)   # this is what loads it
```

so an import made for its side effect, such as registering a plugin, has no
effect until the module is used. `from __future__ import ...`,
`from x import *`, and an unaliased `import a.b` stay eager. below python 3.15 a name imported with `from` is read off its module
on first use, and is in the importing module's namespace only from then on. see
[lazy imports](lazy-imports.md)

### below `src/`, a directory holding a module is a regular package

python needs an `__init__.py` to make a directory a regular package, and without
one it is a namespace package. in basedpython a directory below a package root,
`src/` by default, holding a `.by` module is a regular package whether or not it
has an `__init__.by`, and the build writes the `__init__.py`. so it shadows a
package of the same name installed in the environment, it outranks a module of
its name, and its `__file__` is a string rather than `None`. a directory declared
in `environment.namespace-packages` stays a namespace package. see
[packages without `__init__.by`](packages.md)

### an annotation read at runtime is its python spelling

a program that reads its own annotations reads the python they were lowered to:

```by
def f(x: int?, cb: (int) -> str): ...

print(f.__annotations__)
```

prints `{'x': int | None, 'cb': typing.Callable[[int], str]}`.
where python keeps annotations as strings (below python 3.10, or under
`from __future__ import annotations`), the strings hold the lowered text too:
`'int | None'` or `'Union[int, None]'` instead of `'int?'`. `typing.get_type_hints` and `inspect.signature` read the
same annotations, and so do a dataclass's fields

## what an annotation means

the same annotation denotes a different type

### a string is a string type, not a forward reference

```by
x: "Foo"
```

in python this is a forward reference to the name `Foo`. in basedpython it is the
string literal type, both in an annotation and in a type argument
(`list["a"]()`). write a forward reference without quotes: the transpiler
[adds them](forward-references.md) when the runtime requires it

### `float` means `float`

python's typing spec special-cases `float` to mean `int | float`, and `complex`
to mean `int | float | complex`. basedpython does not:

```by
def takes(x: float) -> None: ...

takes(1)   # rejected
```

see [strict `float` and `complex`](no-number-promotions.md)

### `[T: (int, str)]` is a tuple bound, not constraints

in python a tuple after a type parameter's `:` is a list of constraints. in
basedpython it is a bound, here the type `tuple[int, str]`:

```by
def bounded[T: (int, str)](x: T) -> T:
    reveal_type(x[0])  # int
```

constraints are written with `in`:

```by
def constrained[T in (int, str)](x: T) -> T: ...
```

when porting python, rewrite `[T: (int, str)]` to `[T in (int, str)]`.
[`by transpile --reverse`](../getting-started.md#converting-python-to-basedpython)
does this for you. see [type parameter constraints](type-constraints.md)

### `class A[**Kwargs]` is keyword type arguments, not a parameter specification

in python `**P` declares a parameter specification. in basedpython a parameter
specification is an ordinary type parameter bounded by `(*: *, **: *)`, and `**`
declares a pack of keyword type arguments:

```by
def f[P: (...)](fn: (**P) -> None): ...

f[(int, str, foo: bool)]

class HasKeywords[**Kwargs]

HasKeywords[foo=int, bar=str]
```

python also lets a class whose only type parameter is a parameter specification leave out
the brackets around the list, so `A[int, str]` there means `A[[int, str]]`. basedpython
reads two type arguments, which is an error, and the list is written in parentheses:

```by
class A[P: (...)]

A[(int, str)]
A[(int,)]
```

[`by transpile --reverse`](../getting-started.md#converting-python-to-basedpython) adds the
parentheses for you

see [generics](generics.md)

### a parameter specification is forwarded with stars

python writes `*args: P.args` and `**kwargs: P.kwargs`. basedpython writes `*args: *P` and
`**kwargs: **P`, and the attribute spelling is an error:

```by
def deco[P: (...), R](fn: (**P) -> R) -> (**P) -> R:
    def inner(*args: *P, **kwargs: **P) -> R:
        return fn(*args, **kwargs)

    return inner
```

see [forwarding](generics.md#forwarding)

## type checking

the code runs the same, but the type checker reports different errors

### `...` is any parameters, and doesn't turn checking off

python's typing reads `Callable[..., R]` as a callable that can be called with anything. in
basedpython `(...) -> R` is a callable with some parameters that nobody knows, so it can't be
called. the unchecked one is `Callable[dynamic, R]`, and `tuple[int, ...]` is written `(*: int)`:

```by
def run(callback: (...) -> object):
    callback()  # error
```

see [explicit gradual types](explicit-gradual.md)

### a generic with no type arguments is its top

a `list` annotation is `list[*]`, a list of something that isn't known, where python's typing makes
it a list of unchecked elements. the unchecked one is `list[dynamic]`

see [generics with no arguments](explicit-gradual.md#generics-with-no-arguments)

### an unsolved type variable is `Never`

where nothing solves a type variable, other type checkers infer `Unknown`, which
turns off checking for the value. basedpython infers `Never` in covariant and
bivariant positions, so the value is still checked. see
[precise unsolved type variables](precise-unsolved-typevars.md)

### inference is sound where python's is gradual

basedpython infers a precise type in places where the typing spec allows a gradual
one, so code that relied on an implicit `Any` can report new errors. see
[sound types](sound-types.md)

### an operator dunder's operand is whatever python passes

python calls `__add__` and the other operator dunders with whatever the other operand
is. so in a `.py` file, an operand's type includes values outside its annotation until
the body tests it. returning a value without testing the operand is reported as
`unguarded-operand`. see
[operator dispatch](operator-dispatch.md#a-py-dunder-tests-its-operand-itself)

### the stdlib is typed differently

[typeshed improvements](typeshed.md) lists every change. these are the
most likely to report errors in existing code:

- an optional `re` capture group is `str | None`, not `Any`, so
    `m.group(1).upper()` is an error
- a `functools.cache`d function keeps its parameter list, so a wrong-arity call
    to it is an error, and so is an unhashable argument
- `dict` / `set` keys are bounded by `Hashable`
- a membership test checks that the operands
    [overlap](overlapping.md), so `"a" in [1, 2]` is an error
