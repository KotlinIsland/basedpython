# generic parameter syntax

a list of type parameters accepts the same markers as the parameters of a function: `/`, `*`,
`*Args` and `**Kwargs`:

```by
class A[Positional, /, PositionalOrNamed, *, Named]

class B[Positional, /, PositionalOrNamed, *Args, Named, **Kwargs]
```

type arguments are then given by position or by name:

```by
a: A[
    int,                    # Positional
    PositionalOrNamed=str,
    Named=int,
]

b: B[
    int,                    # Positional
    str,                    # PositionalOrNamed
    int,                    # Args
    str,                    # Args
    Named=int,
    foo=str,                # Kwargs
    bar=int,                # Kwargs
]
```

`*Args` is a type variable tuple. `**Kwargs` collects the named type arguments that are left
over, as a [keyword-variadic pack](keyword-variadic.md)

giving a type argument in a way that its marker does not allow is an error
(`invalid-type-arguments`)

## parameter specifications

a type parameter with the bound `(*: *, **: *)` stands for the parameters of a function. it
replaces python's `ParamSpec`. `**P` uses it in a callable type:

```by
def f[P: (*: *, **: *)](fn: (**P) -> None) -> (**P) -> int: ...
```

`*` as a type accepts every type, so the bound means any positional and any keyword arguments

a list of parameters can be given as a type argument:

```by
f[(int, str)](lambda *_: None)

class A[P = (int, *: str)]

a: A[(bool, a: str, b: str)]
```

the parameter list is one type argument, so it always has its own parentheses. a list of one
parameter needs a trailing comma. it can be written next to other type arguments:

```by
class Task[P: (*: *, **: *), R]

a: Task[(int, name: str), bool]
b: Task[(int,), bool]
```

a parameter specification includes the [`context`](context-parameters.md) modifier of each
parameter. it does not include [`local` and `once`](local-lifetimes.md)

## adding parameters

to add parameters before or after those of `P`, write them next to `**P`. this replaces
python's `Concatenate`:

```by
def f[P: (*: *, **: *)](fn: (**P) -> None) -> (int, **P) -> None: ...
```

parameters after `**P` are keyword-only:

```by
def f[P: (*: *, **: *)](fn: (**P) -> None) -> (**P, context trace: Trace) -> None: ...
```

## forwarding

a wrapper takes the positional arguments as `*args: *P` and the keyword arguments as
`**kwargs: **P`:

```by
def deco[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P) -> R:
    def inner(*args: *P, **kwargs: **P) -> R:
        return fn(*args, **kwargs)

    return inner
```

python's `P.args` and `P.kwargs` are errors in a `.by` file (`invalid-paramspec`)

## a bound can name another type parameter

a bound can use a type parameter that comes before it in the same list, or one from an
enclosing function, or from the class of an enclosing method. a nested class can't use the type
parameters around it in a bound:

```by
def pick[T, R: T](t: T, r: R) -> T:
    return r

class Owner[T]:
    def narrow[U: T](self, u: U) -> T:
        return u
```

the bound is used to solve the call, so `T` has to include `R`:

```by
class Animal
class Dog(Animal)

pick(Dog(), Animal())  # T is Animal
```

`T` can be solved from the bound alone:

```by
def only_bound[T, R: T](r: R) -> T:
    return r

only_bound(1)  # T is `1`
```

a bound cannot name a type parameter that comes later, the parameter itself, or a `TypeVar`
from `typing` (`invalid-type-variable-bound`):

```by
def f[S: T, T](s: S, t: T): ...  # error
def g[T: list[T]](x: T) -> T: ...  # error
```

neither can the bound of a [variadic pack](pack-bounds.md)

## see also

- [bounds on a variadic pack](pack-bounds.md): what a bound means on `*Args` or `**Kwargs`
- [keyword-variadic packs](keyword-variadic.md): what `**Kwargs` declares
- [type parameter separators](type-param-separators.md): the `/` and `*` markers
