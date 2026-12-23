# type holes

`_` in place of a type argument leaves that argument out, and the value or the
call works it out:

```by
x: dict[str, _] = {"a": [1]}  # dict[str, list[int]]
```

transpiles to:

```python
x: dict[str, list[int]] = {"a": [1]}
```

the arguments that are written are checked as they always are. `{1: 2}` is an
error above, as its key is no `str`

## in a call

a generic function or class takes the arguments given to it, and the call gives
the others:

```by
def pair[A, B](a: A, b: B) -> (A, B):
    return (a, b)

pair[_, str](1, "a")  # (1, str)
dict[str, _]({"a": 1})  # dict[str, int]
```

each `_` is worked out on its own, so `dict[_, _]` may have two different types.
one `_` is always one type: with `x: int | str`, `list[_]([x])` is a
`list[int | str]`.
what a `_` is given still has to meet the bound of the type parameter it is given
to

the lowered python has the argument written out. one that python has no way to
write is `Any` there, and is still checked as what it is in the `.by` file

## where it isn't allowed

a `_` where nothing gives the argument is an error (`invalid-type-form`):

```by
var a: list[_]  # error: there is no value
def f(xs: list[_]): ...  # error: every call passes another
IntoStr = dict[str, _]  # error: nothing is constructed here
```

a parameter that takes a list of anything is `list[*]`
([star projections](star-projection.md)), and one whose elements the rest of the
signature names has a [type parameter](generics.md): `def f[T](xs: list[T]) -> T`

`_` is one type argument and not a whole type. `a: _ = 1` is an error, and `a = 1`
already takes the type of its value. it stands for no
[parameter list](generics.md#parameter-specifications) either, and given to a
`*Ts` it is one element

## in python files

a python file under [`explicit-gradual`](explicit-gradual.md) reads `_` the same
way
