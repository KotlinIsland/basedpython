# callable attributes

a class attribute typed as a callable is that callable, whether it is read off the class or off
an instance:

```by
def greet(name: str) -> str:
    return f"hello {name}"

class Button:
    on_click: (str) -> str = greet

print(Button().on_click("world"))  # hello world
```

transpiles to:

```python
def greet(name: str) -> str:
    return f"hello {name}"

@_by_nobind_members("on_click")
class Button:
    on_click: Callable[[str], str] = greet

print(Button().on_click("world"))
```

in python the same call is `greet(Button(), "world")`, which raises a `TypeError`

## why

python makes a method of a function an instance reads off its class, and hands back most other
callables as they are. `(str) -> str` says nothing about which of the two a value is, so python
decides what the call passes from a detail the type doesn't show

basedpython goes by the type. `_by_nobind_members` puts a value that would become a method in a
`staticmethod`, and leaves any other value as it is. the same goes for a decorated function whose
own class has a `__get__`, if the attribute's type doesn't say so

it is run once the class body and the other decorators of the class have finished, so the body
itself reads the plain value

## writes to a class

a write to an attribute of a class is treated the same way:

```by
Button.on_click = greet
```

transpiles to:

```python
_by_nobind_class(Button).on_click = greet
```

a write to an instance needs nothing, as python never makes a method of a value it finds on the
instance

## what still becomes a method

an attribute whose type says how it is read is read that way:

- a `def` in the class body, decorated or not, where its type is still a function's
- an alias of a function, as in `also = greet`. its inferred type is `greet` itself, and not just
    something callable. python makes no method of a function written in C, so `size = len` is
    `len` on an instance too
- any type with a `__get__`

name the type to have an alias read as the plain function:

```by
class Button:
    bound = greet                       # a method: `Button().bound()`
    on_click: (str) -> str = greet      # not one: `Button().on_click("world")`
```

a dunder is no exception. `__neg__: (Number) -> Number = negate` is not a method, so `-Number()`
is an error, where in a `.py` file it is taken to be one. write a `def`, or leave out the type

an override that gives no type of its own is read as the attribute it overrides in a base of its
class. here `press` is a method, as it is in `Button`:

```by
class Button:
    def press(self) -> str:
        return "pressed"

def describe() -> (object) -> str:
    return lambda button: "described"

class Labelled(Button):
    press = describe()

print(Labelled().press())  # described
```

with nothing to override, `press = describe()` is as much a callable attribute as one that names
the type

## what is not covered

- `Any` promises nothing about the read, so an attribute typed as `Any` is left to python
- a union where one alternative has a `__get__` is left to python as well, as the value alone
    doesn't say which alternative it is
- an override that is read as a method is taken to hold a function python makes a method of. one
    that holds `str`, or an object with a `__call__`, is called without the instance
- a class written in a `.py` file, and a write through `setattr`, are not transpiled
- a write to a class through a protocol it satisfies is not seen to be one to a class
- code that runs while the class is still being made, such as an `__init_subclass__` that makes an
    instance, reads the class as python does
