# type tests and identity

`is` tests whether a value has a type, and `===` tests identity:

```by
if x === y:
    ...
if x !== y:
    ...
if x is int:
    ...
if x is not str:
    ...
```

transpiles to:

```python
if x is y:
    ...
if x is not y:
    ...
if isinstance(x, int):
    ...
if not isinstance(x, str):
    ...
```

`==` is the same as in python

## the right-hand side is a type

the right-hand side of `is` is a type, written as in an annotation:

```by
def f(v: object):
    if v is int | str: ...        # a union
    if v is int?: ...             # an `int` or `None`
    if v is list: ...             # a class
    if v is 1 | 2: ...            # one of a set of values
    if v is type[int]: ...        # a class object
    if v is f"item-{int}": ...    # a string that matches a pattern
```

anything that is not allowed in an annotation is an error here too, such as `v is os` where
`os` is a module

`v is (int, str)` tests for a tuple of an `int` and a `str`. to test for either of them, as
`isinstance(v, (int, str))` does, write `v is int | str`

in `v is int?` the `?` is part of the type. after any other comparison operator it is not, so
write `v == (t?)` to compare with an optional type

## `None` and other values

`None`, a literal and an enum member are types with one value. testing for them compares the
value:

| basedpython    | python                                |
| -------------- | ------------------------------------- |
| `a is None`    | `a is None`                           |
| `flag is True` | `type(flag) is bool and flag == True` |
| `n is 1`       | `type(n) is int and n == 1`           |
| `g is Genre.A` | `g is Genre.A`                        |

the class is tested as well because `1 == True` in python

## types that cannot be tested

some types cannot be tested at runtime. using one is an error (`erased-type-check`):

```by
if v is Any: ...                # error: `Any` admits every value
if v is Callable[[], int]: ...  # error: the signature is not recorded on the value
if v is Movie: ...              # error: a `TypedDict` instance is a plain dict
if v is list[int]: ...          # error: the type arguments are not recorded on the value
```

see [parametric type tests](types-at-runtime.md#type-tests) for tests of your own generic classes

a protocol can be tested. each member is compared with the annotations of the value's class. a
protocol with `@runtime_checkable` is tested with `isinstance` instead, which only looks at the
names of the members

## a test that can never hold

`non-overlapping-type-test` is a warning for a test that is always false:

```by
class Shape: ...

def f(x: None, s: Shape):
    if x is int: ...      # warning: `None` and `int` are non-overlapping
    if s is str: ...      # warning: `Shape` and `str` are non-overlapping

def g(o: object):
    if o is int: ...      # ok
```

`redundant-type-test` is a warning for a test that is always true:

```by
def f(x: int):
    if x is int: ...  # warning: `int` is a subtype of `int`
```

the test uses the narrowed type of the value. after `c = 1`, `c is str` is reported because
`c` is `1`. a constructor call has the type
[`final A`](type-modifiers.md#a-constructor-call-is-inferred-final), so `A() is str` is reported
even when `A` can be subclassed

a union on the right-hand side is only reported when every member of it is impossible

the test still runs, and the type checker treats the branch that cannot be reached as
unreachable

## chaining

a type test cannot be part of a chained comparison, so `a is int is str` and `x < 1 is int`
are syntax errors. join the tests with `and`, or use parentheses: `(x < 1) is bool`

`===` and `!==` can be chained
