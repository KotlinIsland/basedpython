# basedpython: runs of type arguments

a subscript takes what a parameter list does, with `=` where the parameter list has `:`. `*=T` is
any number of positional arguments `T`, and `**=T` any number of keyword ones

```toml
[environment]
python-version = "3.13"
```

## a run between other arguments

```by
class A[*Ts]:
    def get(self) -> (*Ts):
        raise NotImplementedError

def f(a: A[int, *=str, bool]):
    reveal_type(a)  # revealed: A[int, *=str, bool]
    reveal_type(a.get())  # revealed: (int, *: str, bool)
```

## the rest of a keyword pack

```by
class A[**Kwargs]:
    def get(self) -> (**Kwargs) -> None:
        raise NotImplementedError

def f(a: A[foo=int, **=str]):
    reveal_type(a)  # revealed: A[foo=int, **=str]
    call = a.get()
    call(foo=1, bar="a", baz="b")
    call(foo=1)
    call(foo="a")  # error: [invalid-argument-type]
    call(foo=1, bar=1)  # error: [invalid-argument-type]
    call()  # error: [missing-argument]
```

## positional and keyword runs together

```by
class A[*Args, **Kwargs]: ...

def f(a: A[int, *=str, bool, foo=int, bar=bool, **=str]):
    reveal_type(a)  # revealed: A[int, *=str, bool, foo=int, bar=bool, **=str]
```

## gradual runs

`*=dynamic` is any number of unchecked arguments, and `*=*dynamic` leaves their number unchecked
too:

```by
class A[*Ts]:
    def get(self) -> (*Ts):
        raise NotImplementedError

def f(elements: A[*=dynamic], unknown: A[*=*dynamic], short: A[*dynamic]):
    a: (int, str) = elements.get()  # error: [invalid-assignment]
    b: (int, str) = unknown.get()  # ok
    c: (int, str) = short.get()  # ok
```

## a rest without a keyword pack

```by
class A[*Ts]: ...

def f(
    # error: [invalid-type-arguments] "`**=` gives fields to a keyword-variadic pack for class `A`, which has none"
    a: A[int, **=str]
): ...
```

## a rest is the last argument

```by
class A[**Kwargs]: ...

def f(
    # error: [invalid-syntax] "`**=` stands for the rest of the keyword arguments, so it must be the last argument"
    a: A[foo=int, **=str, bar=bool]
): ...
```
