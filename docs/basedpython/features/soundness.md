# runtime type-soundness checks

some types cannot be proven by the type checker, such as the result of a `def t[T]() -> T`, or a
value of type `dynamic`. where such a value is used as a specific type, the transpiled output
checks it at runtime:

```by
def t[T]() -> T: ...

def f():
    a: str = t()
```

transpiles to:

```python
def _soundness_check(_v, _t):
    if not isinstance(_v, _t):
        raise TypeError(
            f"type soundness violation: expected {getattr(_t, '__name__', _t)}, "
            f"got {type(_v).__name__}"
        )
    return _v

def t[T]() -> T: ...

def f():
    a: str = _soundness_check(t(), str)
```

if `t()` returns something other than a `str`, a `TypeError` is raised there

## positions

a check is inserted at these positions. each can be turned on or off:

| position        | checks                                                | example                            |
| --------------- | ----------------------------------------------------- | ---------------------------------- |
| `generic-calls` | the result of a call whose type comes from a type var | `d.get(k)` on a `dict[str, int]`   |
| `projections`   | an element read from a container                      | `a[0]` on an `a: list[str]`        |
| `iterations`    | each element of a loop or comprehension               | `for x in a` on `a: list[str]`     |
| `assignments`   | a `dynamic` value assigned to an annotated variable   | `a: str = value`                   |
| `returns`       | a `dynamic` value that is returned                    | `def g() -> str: return value`     |
| `arguments`     | a `dynamic` argument                                  | `takes(value)` for `takes(s: str)` |
| `parameters`    | the parameters of a function, when it is called       | `def f(a: A[int]): ...`            |

all of them except `parameters` are on by default

`iterations` checks each element as the loop reaches it: `for x in a` becomes
`for x in _soundness_iter(a, str)`

### `parameters`

`parameters` protects a function from callers that are not type checked, such as python code that
imports it. it runs on every call, so it is off by default:

```by
class A[T]:
    t: T

def f(a: A[int]): ...
```

with `parameters` on, `f` transpiles to:

```python
def f(a: A[int]):
    _soundness_parametric(a, A[int], (0,))
    ...
```

`self`, `*args`, `**kwargs`, unannotated parameters, and parameters whose type cannot be checked
are skipped

## configuration

`by run`, `by repl`, `by build`, `by compile` and `by transpile` have a `--soundness` option:

```sh
by run --soundness all main                   # everything, including `parameters`
by run --soundness none main                  # no checks
by run --soundness parameters main            # only `parameters`
by run --soundness returns,arguments main     # only these two
by transpile --soundness projections main.by  # only `projections`
```

the value is `default`, `all`, `none`, or a list of positions separated by commas

### in a build

`build.soundness` sets the checks included in a wheel, an editable install, and the output of
`by build` and `by compile`:

```toml
[tool.basedpython.build]
soundness = "none"
```

it takes the same names, with positions written as a list:

```toml
[tool.basedpython.build]
soundness = ["returns", "arguments"]
```

`--soundness` on the command line wins over it

`by run` does not read it, so a project that ships without the checks still has them there. an
editable install is a build, so `python` and `pytest` run without them

## what is checked

the check is an `isinstance` with the class of the type. the contents of a container are not
checked until they are read:

| type          | checked as          |
| ------------- | ------------------- |
| `str`         | `str`               |
| `int \| None` | `(int, type(None))` |
| `list[str]`   | `list`              |
| `1 \| 2`      | `int`               |
| a user class  | the class           |

these are not checked:

- protocols, callable types, type parameters, `object` and `None`
- a class that is not available at runtime, such as one imported under `TYPE_CHECKING`, imported
    only on some paths, or shadowed by a local variable
- at module level, a class that is declared further down the module. in a function, the check is
    made if the class has been declared by the time the function runs

### generic classes

for a generic class declared in basedpython, the type arguments are checked too:

```by
class A[T]:
    t: T

def f(a: A[int]): ...

def g(x: dynamic):
    f(x)
```

here `f(x)` becomes `f(_soundness_parametric(x, A[int], (0,)))`. it raises a `TypeError` if `x` is
an `A[bool]`. the [variance](variance.md) of the parameter is respected, so a subtype is accepted
for an `out T`

a value that was created without type arguments, such as `A()`, is accepted. the type arguments of
builtin collections, such as `list[int]`, do not exist at runtime and are not checked

## limitations

nothing is checked for:

- the result of `await`
- unpacking, `a, b = value`
- `*args` and `**kwargs` in a call
- the arguments of a class constructor or an overloaded function
