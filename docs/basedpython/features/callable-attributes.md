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

a method of one class written to another, as in `Button.press = Other.press`, goes through
`_by_bind_class(Button)`, which makes a [method](#decorated-methods) of it where python would not.
any other value written over a method is left to python, so a `Mock()` isn't passed the instance

a write to an instance needs nothing, as python never makes a method of a value it finds on the
instance

## what still becomes a method

an attribute whose type says how it is read is read that way:

- a `def` in the class body, decorated or not. see [decorated methods](#decorated-methods)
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
class, if it can take the instance. here `press` is a method, as it is in `Button`:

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

## decorated methods

a decorated `def` in a class body is a method if its decorator is typed to return a callable,
whatever object that turns out to be:

```by
from typing import Any

class Twice:
    def __init__(self, function: (object) -> str):
        self.function = function

    def __call__(self, target: object) -> str:
        return self.function(target) * 2

def twice(function: (Any) -> str) -> (object) -> str:
    return Twice(function)

class Dog:
    @twice
    def bark(self) -> str:
        return "woof"

print(Dog().bark())  # woofwoof
```

transpiles to:

```python
@_by_bind_members("bark")
class Dog:
    @twice
    def bark(self) -> str:
        return "woof"
```

in python `Dog().bark()` raises a `TypeError`, as python makes a method of a function but not of a
`Twice`. reading `Dog.bark` off the class is still the `Twice` itself. a decorated `classmethod`
gets `_by_bind_class_members`, which passes the class

an object that already binds is left as it is. what `functools.cache` returns is one, and so is an
object of a class with its own `__get__`, whose `__get__` decides what the call passes

a decorator whose result can't take the instance is a `missing-method-receiver` error:

```by
def constant(function: object) -> () -> int:
    return lambda: 1

class Dog:
    @constant  # error: missing-method-receiver
    def age(self) -> int:
        return 1
```

a method the class body deletes or binds again is not reported, as nothing reads it through an
instance

a decorator that is typed to return anything else is left alone: `Any`, a type with its own
`__get__` such as `property`, or a class such as `Twice` by name, which is read as the `Twice`. so is
one typed to return `Callable[dynamic, str]` or `(...) -> str`, as neither says whether the instance
is one of the arguments

## what is not covered

- `Any` promises nothing about the read, so an attribute typed as `Any` is left to python
- a union where one alternative has a `__get__` is left to python as well, as the value alone
    doesn't say which alternative it is
- a name that is an instance method in one branch of an `if` and a classmethod in the other is left
    to python too
- an `Enum` makes a member of a decorated method that isn't a function or an object with a
    `__get__`, as python does for any value in its body
- an overloaded method with a decorated implementation is taken to hold a function
- a class written in a `.py` file, and a write through `setattr`, are not transpiled
- a write to a class through a protocol it satisfies is not seen to be one to a class
- code that runs while the class is still being made, such as an `__init_subclass__` that makes an
    instance, reads the class as python does
