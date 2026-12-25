# Callables as descriptors?

```toml
[environment]
python-version = "3.14"
```

## Introduction

Some common callable objects (all functions, including lambdas) are also bound-method descriptors.
That is, they have a `__get__` method which returns a bound-method object that binds the receiver
instance to the first argument. The bound-method object therefore has a different signature, lacking
the first argument:

```py
from ty_extensions._internal import RegularCallableTypeOf
from typing import Any, Callable

class C1:
    def method(self: C1, x: int) -> str:
        return str(x)

def _(
    accessed_on_class: RegularCallableTypeOf[C1.method],
    accessed_on_instance: RegularCallableTypeOf[C1().method],
):
    reveal_type(accessed_on_class)  # revealed: (self: C1, x: int) -> str
    reveal_type(accessed_on_instance)  # revealed:        (x: int) -> str
```

Other callable objects (`staticmethod` objects, instances of classes with a `__call__` method but no
dedicated `__get__` method) are *not* bound-method descriptors. If accessed as class attributes via
an instance, they are simply themselves:

```py
class NonDescriptorCallable2:
    def __call__(self, c2: C2, x: int) -> str:
        return str(x)

class C2:
    non_descriptor_callable: NonDescriptorCallable2 = NonDescriptorCallable2()

def _(
    accessed_on_class: RegularCallableTypeOf[C2.non_descriptor_callable],
    accessed_on_instance: RegularCallableTypeOf[C2().non_descriptor_callable],
):
    reveal_type(accessed_on_class)  # revealed:    (c2: C2, x: int) -> str
    reveal_type(accessed_on_instance)  # revealed: (c2: C2, x: int) -> str
```

Both kinds of objects can inhabit the same `Callable` type:

```py
class NonDescriptorCallable3:
    def __call__(self, c3: C3, x: int) -> str:
        return str(x)

class C3:
    def method(self: C3, x: int) -> str:
        return str(x)
    non_descriptor_callable: NonDescriptorCallable3 = NonDescriptorCallable3()

    callable_m: Callable[[C3, int], str] = method
    callable_n: Callable[[C3, int], str] = non_descriptor_callable
```

However, when they are accessed on instances of `C3`, they have different signatures:

```py
def _(
    method_accessed_on_instance: RegularCallableTypeOf[C3().method],
    callable_accessed_on_instance: RegularCallableTypeOf[C3().non_descriptor_callable],
):
    reveal_type(method_accessed_on_instance)  # revealed:           (x: int) -> str
    reveal_type(callable_accessed_on_instance)  # revealed: (c3: C3, x: int) -> str
```

This leaves the question how the `callable_m` and `callable_n` attributes should be treated when
accessed on instances of `C3`. If we treat `Callable` as being equivalent to a protocol that defines
a `__call__` method (and no `__get__` method), then they should show no bound-method behavior. This
is what we currently do:

```py
reveal_type(C3().callable_m)  # revealed: (C3, int, /) -> str
reveal_type(C3().callable_n)  # revealed: (C3, int, /) -> str
```

However, this leads to unsoundness: `C3().callable_m` is actually `C3.method` which *is* a
bound-method descriptor. We currently allow the following call, which will fail at runtime:

```py
C3().callable_m(C3(), 1)  # runtime error! ("takes 2 positional arguments but 3 were given")
```

If we were to treat `Callable`s as bound-method descriptors, then the signatures of `callable_m` and
`callable_n` when accessed on instances would bind the `self` argument:

- `C3().callable_m`: `(x: int) -> str`
- `C3().callable_n`: `(x: int) -> str`

This would be equally unsound, because now we would allow a call to `C3().callable_n(1)` which would
also fail at runtime.

There is no perfect solution here, but we can use some heuristics to improve the situation for
certain use cases (at the cost of purity and simplicity).

## Use case: Decorating a method with a `Callable`-typed decorator

A commonly used pattern in the ecosystem is to use a `Callable`-typed decorator on a method with the
intention that it shouldn't influence the method's descriptor behavior. For example, we treat
`method_decorated` below as a bound method, even though its type is `Callable[[C1, int], str]`:

```py
from typing import Any, Callable

def memoize[**P, R](f: Callable[P, R]) -> Callable[P, R]:
    raise NotImplementedError

class C1:
    def method(self, x: int) -> str:
        return str(x)

    @memoize
    def method_decorated(self, x: int) -> str:
        return str(x)

C1().method(1)

C1().method_decorated(1)
```

This also works with an argumentless `Callable` annotation:

```py
def memoize2(f: Callable[..., Any]) -> Callable[..., Any]:
    raise NotImplementedError

class C2:
    @memoize2
    def method_decorated(self, x: int) -> str:
        return str(x)

C2().method_decorated(1)
```

A generic decorator must preserve a type variable bound by the method's enclosing class, even when
the decorator uses an ellipsis instead of a `ParamSpec`:

```py
def preserve_return[R](function: Callable[..., R]) -> Callable[..., R]:
    return function

class DecoratedBox[T]:
    @preserve_return
    def value(self) -> T:
        raise NotImplementedError

    @preserve_return
    def values(self) -> list[T]:
        raise NotImplementedError

reveal_type(DecoratedBox[int]().value())  # revealed: int
reveal_type(DecoratedBox[int]().values())  # revealed: list[int]
```

The same behavior applies to decorators and classes using legacy type variables:

```py
from typing import Generic, TypeVar

LegacyT = TypeVar("LegacyT")
LegacyR = TypeVar("LegacyR")

def legacy_preserve_return(function: Callable[..., LegacyR]) -> Callable[..., LegacyR]:
    return function

class LegacyDecoratedBox(Generic[LegacyT]):
    @legacy_preserve_return
    def value(self) -> LegacyT:
        raise NotImplementedError

reveal_type(LegacyDecoratedBox[int]().value())  # revealed: int
```

And if the callable-typed decorator leaves some generic parameters unconstrained, we should keep
those parameters unspecialized rather than collapsing them to `Never`:

```py
def passthrough[T, R](f: Callable[[T], R]) -> Callable[[T], R]:
    raise NotImplementedError

@passthrough
def f(x):
    return x

reveal_type(f)  # revealed: (Unknown, /) -> Unknown
reveal_type(f(1))  # revealed: Unknown
```

And with unions of `Callable` types:

```py
from typing import Callable

def expand(f: Callable[[C3, int], int]) -> Callable[[C3, int], int] | Callable[[C3, int], str]:
    raise NotImplementedError

class C3:
    @expand
    def method_decorated(self, x: int) -> int:
        return x

reveal_type(C3().method_decorated(1))  # revealed: int | str
```

Transparent decorators are also treated consistently when spelled as an equivalent assignment:

```py
class C4:
    def method(self, x: int) -> str:
        return str(x)
    method_decorated = memoize(method)

C4().method_decorated(1)
```

For non-transparent decorators, avoid resolving the decorated function's signature before the
decorator itself has been rejected. Doing so can introduce a cycle when the signature refers back to
the decorated name:

```py
decorated = lambda: decorated
try:
    pass
except* Exception:
    pass

unknown_decorator: Any

# error: [dynamic-function-decorator-return]
@unknown_decorator  # error: [unresolved-reference]
def decorated(argument: lambda: decorated, /):  # error: [invalid-type-form]
    pass
```

In general, a function call might however return a `Callable` that is unrelated to the argument
passed in. And here, it seems more reasonable and safe to treat the `Callable` as a non-descriptor.
This allows correct programs like the following to pass type checking (that are currently rejected
by pyright and mypy with a heuristic that apparently applies in a wider range of situations):

```py
class SquareCalculator:
    def __init__(self, post_process: Callable[[float], int]):
        self.post_process = post_process

    def __call__(self, x: float) -> int:
        return self.post_process(x * x)

def square_then(c: Callable[[float], int]) -> Callable[[float], int]:
    return SquareCalculator(c)

class Calculator:
    square_then_round = square_then(round)

reveal_type(Calculator().square_then_round(3.14))  # revealed: int
```

## Generic decorators with protocol-bound receivers

A signature-preserving decorator whose type variable is bounded by a protocol preserves method
binding. A class with the decorated method can satisfy that protocol, and subclasses can override
the method with the same signature.

```py
from typing import Callable, Protocol

class P(Protocol):
    def method(self) -> None: ...

def identity[T: P](func: Callable[[T], None]) -> Callable[[T], None]:
    return func

class Base:
    @identity
    def method(self) -> None:
        pass

class Derived(Base):
    def method(self) -> None:
        pass

base: P = Base()
reveal_type(Base().method)  # revealed: () -> None
Base().method()
```

## Decorators with explicit protocol receivers

The same applies when a nongeneric decorator names the protocol as the receiver type directly.
Checking whether the class satisfies the protocol requires binding the same decorated method.

```py
from typing import Callable, Protocol

class P(Protocol):
    def method(self) -> int: ...

def identity(func: Callable[[P], int]) -> Callable[[P], int]:
    return func

class Base:
    @identity
    def method(self: P) -> int:
        return 1

base: P = Base()
reveal_type(Base().method)  # revealed: () -> int
```

Binding the receiver does not make incompatible overrides or protocol implementations valid.

```py
class ExtraArgument(Base):
    def method(self, value: int) -> int:  # error: [incompatible-method-override]
        return value

class WrongReturn(Base):
    def method(self) -> str:  # error: [incompatible-method-override]
        return "wrong result"

wrong_return: P = WrongReturn()  # error: [invalid-assignment]
```

## Use case: Wrappers with explicit receivers

`trio` defines multiple functions that takes in a callable with `Concatenate`-prepended receiver
types, and returns a wrapper function with a different receiver type. They should still preserve
descriptor behavior when the returned callable is assigned in the class body.

```py
from collections.abc import Callable, Iterable
from typing import Concatenate, ParamSpec, TypeVar

P = ParamSpec("P")
T = TypeVar("T")

class RawPath:
    def write_bytes(self, data: bytes) -> int:
        raise NotImplementedError

def _wrap_method(
    fn: Callable[Concatenate[RawPath, P], T],
) -> Callable[Concatenate["Path", P], T]:
    raise NotImplementedError

class Path:
    write_bytes = _wrap_method(RawPath.write_bytes)

def check(path: Path) -> None:
    # TODO: shouldn't be errors, should reveal `int`
    # error: [missing-argument]
    # error: [invalid-argument-type]
    reveal_type(path.write_bytes(b""))  # revealed: int
```

## Use case: Treating dunder methods as bound-method descriptors

pytorch defines a `__pow__` dunder attribute on [`TensorBase`] in a similar way to the following
example. We generally treat dunder attributes as bound-method descriptors since they all take a
`self` argument. This allows us to type-check the following code correctly:

```py
from typing import Callable

def pow_impl(tensor: Tensor, exponent: int) -> Tensor:
    raise NotImplementedError

class Tensor:
    __pow__: Callable[[Tensor, int], Tensor] = pow_impl

Tensor() ** 2
```

The following example is also taken from a real world project. Here, the `__lt__` dunder attribute
is not declared. The attribute type is inferred as `Callable[…]`, but we still treat it as a
bound-method descriptor:

```py
def make_comparison_operator(name: str) -> Callable[[Matrix, Matrix], bool]:
    raise NotImplementedError

class Matrix:
    __lt__ = make_comparison_operator("lt")

Matrix() < Matrix()
```

The dunder-name heuristic does not apply when the callable takes no arguments, because it cannot
accept a receiver:

```py
class Thunk:
    __value_thunk__: Callable[[], int]

    def replace(self, other: "Thunk") -> None:
        self.__value_thunk__ = other.__value_thunk__

reveal_type(Thunk().__value_thunk__)  # revealed: () -> int
```

For other concrete signatures, the heuristic does not check whether the first parameter can accept
the instance:

```py
def descriptor_candidate(value: str) -> int:
    return len(value)

class DescriptorCandidate:
    __value__: Callable[[str], int] = descriptor_candidate

reveal_type(DescriptorCandidate().__value__)  # revealed: () -> int
```

A gradual callable signature might accept the receiver, so we preserve the function-descriptor
heuristic. This also preserves function attributes on class access:

```py
from typing import Any

class Method:
    __call__: Callable[..., Any]

Method.__call__.__code__
```

## Dunder attributes of a basedpython class

A class body in a `.by` file keeps a value from binding when the type of its attribute says nothing
about binding. The attribute therefore reads as declared, whatever its name:

`module.by`:

```by
def negate(value: Number) -> Number:
    return value

def make_comparison() -> (Number, Number) -> bool:
    raise NotImplementedError

class Number:
    __neg__: (Number) -> Number = negate
    __lt__ = make_comparison()

    def __pos__(self) -> Number:
        return self

reveal_type(Number().__neg__)  # revealed: (Number) -> Number

# error: [unsupported-operator]
-Number()

# error: [unsupported-operator]
Number() < Number()

+Number()  # ok
```

Only the class that holds the value matters, so a Python class still gives its `.by` subclass a
bound method:

`python_base.py`:

```py
from typing import Callable

def negate_base(value: "Base") -> "Base":
    return value

class Base:
    __neg__: Callable[["Base"], "Base"] = negate_base
```

`subclass.by`:

```by
from python_base import Base

class Sub(Base): ...

reveal_type(-Sub())  # revealed: Base
```

An override that gives no type of its own takes the one of the base, and is read the way the base
is. Anything that handles a `Base` can then handle it too:

`override.by`:

```by
from python_base import Base, negate_base

class Override(Base):
    __neg__ = negate_base

reveal_type(-Override())  # revealed: Base
```

## Overriding a method with a callable

A binding without a type of its own is read as the class that declares the name reads it, whatever
the name is, so what replaces a method is a method:

`replaced.by`:

```by
def describe() -> (object) -> str:
    return lambda x: "described"

class Button:
    def press(self) -> str:
        return "pressed"
    def __neg__(self) -> str:
        return "negated"
    on_click: (object) -> str = describe()

class Labelled(Button):
    press = describe()
    __neg__ = describe()
    on_click = describe()
    unrelated = describe()

class Derived(Labelled): ...

reveal_type(Labelled().press())  # revealed: str
reveal_type(Derived().press())  # revealed: str
reveal_type(-Labelled())  # revealed: str
reveal_type(Labelled().on_click(1))  # revealed: str
reveal_type(Labelled().unrelated(1))  # revealed: str
```

A `let` that names no type declares none either, and an alias of a callable type is that type:

`let.by`:

```by
type Description = (object) -> str

def describe() -> Description:
    return lambda x: "described"

class Button:
    def press(self) -> str:
        return "pressed"

class Labelled(Button):
    let press = describe()

reveal_type(Labelled().press())  # revealed: str
```

What a class overrides is found among its own bases, as those are all its body knows of. Here
`Mixin` holds a callable, whichever class it is mixed with later:

`mixed.by`:

```by
def describe() -> (object) -> str:
    return lambda x: "described"

class Button:
    def press(self) -> str:
        return "pressed"

class Mixin:
    press = describe()

class Mixed(Mixin, Button): ...

reveal_type(Mixed().press(1))  # revealed: str
```

A `.py` file reads any dunder as a method, so an override of one that it only binds is a method too:

`python_base.py`:

```py
from collections.abc import Callable

def negate() -> Callable[[object], str]:
    return lambda x: "negated"

class Number:
    __neg__ = negate()
    __pos__: Callable[[object], str] = negate()
```

`negated.by`:

```by
from python_base import Number, negate

class Whole(Number):
    __neg__ = negate()
    __pos__ = negate()

reveal_type(-Whole())  # revealed: str
reveal_type(+Whole())  # revealed: str
```

## Decorated methods of a basedpython class

A `def` in a class body is read as a method whatever its decorators returned, and the runtime makes
one of a value that python would not. The callable therefore has to take what it is bound to:

`decorated.by`:

```by
def describe(fn: object) -> (object) -> str:
    return lambda x: "described"

def constant(fn: object) -> () -> int:
    return lambda: 1

def keywords(fn: object) -> (*, x: int) -> int:
    raise NotImplementedError

def anything(fn: object) -> (*: object) -> int:
    raise NotImplementedError

class A:
    @describe
    def described(self) -> str:
        return ""

    # error: [missing-method-receiver] "Method `one` can't take the instance it is read through"
    @constant
    def one(self) -> int:
        return 1

    @keywords  # error: [missing-method-receiver]
    def two(self) -> int:
        return 1

    # error: [missing-method-receiver] "Method `on_class` can't take the class it is read through"
    @constant
    @classmethod
    def on_class(cls) -> int:
        return 1

    @anything  # ok
    def many(self) -> int:
        return 1

    @staticmethod  # ok
    @constant
    def static() -> int:
        return 1

@constant  # ok
def free() -> int:
    return 1

reveal_type(A().described())  # revealed: str
reveal_type(A.described(1))  # revealed: str
reveal_type(A().many())  # revealed: int
reveal_type(A().static())  # revealed: int
```

## Functions written in C

Python makes a method of a function written in Python, and hands back one written in C as it is. The
stubs of the standard library mark the second kind with `@builtin_function`, and a class attribute
that holds one is the function itself on an instance too:

```py
import math
import textwrap

class Holder:
    size = len
    root = math.sqrt
    dedent = textwrap.dedent

reveal_type(Holder.size)  # revealed: (obj: Sized, /) -> int
reveal_type(Holder().size)  # revealed: (obj: Sized, /) -> int
reveal_type(Holder().size([1]))  # revealed: int
reveal_type(Holder().root(2.0))  # revealed: int | float

# error: [too-many-positional-arguments]
# error: [invalid-argument-type]
Holder().dedent("")
```

Such a function is a `types.BuiltinFunctionType`, which has neither the attributes nor the `__get__`
of a `types.FunctionType`:

```py
from types import BuiltinFunctionType, FunctionType

builtin: BuiltinFunctionType = len

# error: [invalid-assignment]
function: FunctionType = len

# error: [missing-attribute]
len.__code__
# error: [missing-attribute]
len.__get__
```

It is as callable as any other, and a decorator that takes a function takes it:

```py
from typing import Callable

def call(f: Callable[[list[int]], int]) -> int:
    return f([1])

call(len)  # ok

class Static:
    size = staticmethod(len)

reveal_type(Static().size([1]))  # revealed: int
```

An `enum` makes no member of a function, as it is a descriptor, but does make one of a function
written in C:

```py
from enum import Enum

def double(x: int) -> int:
    return 2 * x

class Operation(Enum):
    DOUBLE = double
    LENGTH = len

reveal_type(Operation.DOUBLE)  # revealed: (x: int) -> int
# the enum's only member, which its type is therefore named after
reveal_type(Operation.LENGTH)  # revealed: Operation
```

Two names for the same one are two names of a single member:

```py
class Sized(Enum):
    LENGTH = len
    SIZE = len
    MAGNITUDE = abs

reveal_type(Sized.SIZE)  # revealed: Literal[Sized.LENGTH]
reveal_type(Sized.MAGNITUDE)  # revealed: Literal[Sized.MAGNITUDE]
```

## Functions of an extension module

A stub for an extension module can mark the functions it declares with `@builtin_function`:

`extension.pyi`:

```pyi
from _basedpython_extensions import builtin_function

@builtin_function
def measure(value: object) -> int: ...
```

`uses_extension.py`:

```py
from extension import measure

class Ruler:
    measure = measure

reveal_type(Ruler().measure("a"))  # revealed: int
```

The marker replaces nothing, however it is spelled, so a call of a marked function that never
returns still ends the flow:

`stopping.pyi`:

```pyi
import _basedpython_extensions
from _basedpython_extensions import builtin_function as marked
from typing import Never

@_basedpython_extensions.builtin_function
def stop() -> Never: ...
@marked
def halt() -> Never: ...
```

`uses_stopping.py`:

```py
from stopping import halt, stop

def f(flag: bool) -> int:
    if flag:
        return 1
    stop()

def g(flag: bool) -> int:
    if flag:
        return 1
    halt()
```

## `self`-binding behaviour of function-like `Callable`s

Binding the `self` parameter of a function-like `Callable` creates a new `Callable` that is also
function-like:

`main.py`:

```py
from typing import Callable

def my_lossy_decorator(fn: Callable[..., int]) -> Callable[..., int]:
    return fn

class MyClass:
    @my_lossy_decorator
    def method(self) -> int:
        return 42

reveal_type(MyClass().method)  # revealed: (...) -> int
reveal_type(MyClass().method.__name__)  # revealed: str
```

## classmethods passed through Callable-returning decorators

The behavior described above is also applied to classmethods. If a method is decorated with
`@classmethod`, and also with another decorator which returns a Callable type, we make the
assumption that the decorator returns a callable which still has the classmethod descriptor
behavior.

```py
from typing import Callable

def callable_identity[**P, R](func: Callable[P, R]) -> Callable[P, R]:
    return func

class C:
    @callable_identity
    @classmethod
    def f1(cls, x: int) -> str:
        return "a"

    @classmethod
    @callable_identity
    def f2(cls, x: int) -> str:
        return "a"

# error: [too-many-positional-arguments]
# error: [invalid-argument-type]
C.f1(C, 1)
C.f1(1)
C().f1(1)
C.f2(1)
C().f2(1)
```

## Decorators returning unions of callables

A decorator can return a union of callables with different signatures. `staticmethod` accepts the
union and leaves each signature unchanged.

```py
from collections.abc import Callable

def static_decorator(function: object) -> Callable[[int], int] | Callable[[int, str], str]:
    raise NotImplementedError

class C:
    @staticmethod
    @static_decorator
    def static() -> None: ...

reveal_type(C.static)  # revealed: ((int, /) -> int) | ((int, str, /) -> str)
reveal_type(C().static)  # revealed: ((int, /) -> int) | ((int, str, /) -> str)
```

`classmethod` binds the first parameter of each alternative to the class. This also works when the
union is expressed through a type alias.

```py
type ClassCallables = Callable[[type, int], int] | Callable[[type, int, str], str]

def class_decorator(function: object) -> ClassCallables:
    raise NotImplementedError

class D:
    @classmethod
    @class_decorator
    def class_method(cls) -> None: ...

reveal_type(D.class_method)  # revealed: ((int, /) -> int) | ((int, str, /) -> str)
reveal_type(D().class_method)  # revealed: ((int, /) -> int) | ((int, str, /) -> str)
```

In the following example, both decorators return a union of callables with instance-method behavior.
Stacking them preserves that behavior, so calling the method supplies the receiver to either
alternative.

```py
def instance_decorator(function: object) -> Callable[[object, int], int] | Callable[[object, int], str]:
    raise NotImplementedError

class E:
    @instance_decorator
    @instance_decorator
    def method(self, value: int) -> int:
        return value

reveal_type(E().method(1))  # revealed: int | str
```

## Decorators returning a possibly non-callable value

A decorator might return a non-callable value. We report an error when `staticmethod` is applied to
such a return type.

```py
from collections.abc import Callable

def maybe_callable(function: object) -> Callable[[], int] | int:
    raise NotImplementedError

class Invalid:
    # error: [invalid-argument-type]
    @staticmethod
    @maybe_callable
    def method() -> None: ...
```

## Callable wrappers retain attributes and overloads

An object returned by a decorator can have attributes and an overloaded `__call__` method. Here,
`Wrapper` exposes a `reset` method and returns its second argument, with overloads for `int` and
`str`.

```py
from collections.abc import Callable
from typing import overload

class Wrapper:
    def __init__(self, function: Callable[..., object]) -> None: ...
    def reset(self) -> None: ...
    @overload
    def __call__(self, receiver: object, value: int) -> int: ...
    @overload
    def __call__(self, receiver: object, value: str) -> str: ...
    def __call__(self, receiver: object, value: int | str) -> int | str:
        return value
```

Accessing a staticmethod through a class or instance returns the wrapper unchanged. Its attributes
remain accessible, and each call uses the matching overload's return type.

```py
class C:
    @staticmethod
    @Wrapper
    def static(receiver: object, value: int | str) -> int | str:
        return value

C.static.reset()
reveal_type(C.static(None, 1))  # revealed: int
reveal_type(C().static(None, "a"))  # revealed: str
```

Accessing a classmethod supplies the class as the wrapper's first argument. The bound method also
exposes the wrapper's attributes and preserves its overloads.

```py
class D:
    @classmethod
    @Wrapper
    def class_method(cls, value: int | str) -> int | str:
        return value

D().class_method.reset()
reveal_type(D.class_method(1))  # revealed: int
reveal_type(D().class_method("a"))  # revealed: str
```

Calling `staticmethod` and `classmethod` explicitly has the same effect as using them as decorators.

```py
class Explicit:
    static = staticmethod(C.static)
    class_method = classmethod(C.static)

Explicit.static.reset()
Explicit().class_method.reset()
reveal_type(Explicit.static(None, 1))  # revealed: int
reveal_type(Explicit().static(None, "a"))  # revealed: str
reveal_type(Explicit.class_method(1))  # revealed: int
reveal_type(Explicit().class_method("a"))  # revealed: str

# error: [no-matching-overload]
Explicit.class_method(None)
```

A bound classmethod is assignable to a `Callable` whose signature matches one of its overloads after
the class argument has been supplied.

```py
method: Callable[[int], int] = Explicit.class_method
```

The bound method's `__self__` attribute identifies the class, and `__func__` exposes the wrapper.
Calling `__call__` explicitly also supplies the class argument.

```py
reveal_type(Explicit.class_method.__self__)  # revealed: <class 'Explicit'>
reveal_type(Explicit.class_method.__func__)  # revealed: Wrapper
reveal_type(Explicit.class_method.__call__(1))  # revealed: int
```

## Checking the receiver of a wrapped classmethod

Calling a classmethod passes the owner class to its wrapped callable. That implicit argument must be
compatible with the callable's first parameter, just like an explicit argument.

```py
class Wrapper:
    def __call__(self, cls: int) -> int:
        return cls + 1

class C:
    method = classmethod(Wrapper())

C.method()  # error: [invalid-argument-type]
C().method()  # error: [invalid-argument-type]
```

Receiver checking also selects the appropriate overload for the class used to access the method. The
selected overload still checks the explicit arguments.

```py
from typing import overload

class OverloadedWrapper:
    @overload
    def __call__(self, cls: type[Base], value: int) -> int: ...
    @overload
    def __call__(self, cls: type[Other], value: str) -> str: ...
    def __call__(self, cls: type[Base] | type[Other], value: int | str) -> int | str:
        return value

class Base:
    method = classmethod(OverloadedWrapper())

class Child(Base): ...

class Other:
    method = classmethod(OverloadedWrapper())

reveal_type(Base.method(1))  # revealed: int
reveal_type(Child.method(1))  # revealed: int
reveal_type(Other.method("x"))  # revealed: str
Base.method("x")  # error: [no-matching-overload]
Other.method(1)  # error: [no-matching-overload]
```

The same overload selection applies when we pass these bound methods as callbacks. Here,
`Executor.submit` forwards arguments to the supplied method and returns a future for its result, so
the selected overload determines both the accepted arguments and the future's result type. The
simplified definitions below are based on typeshed's `concurrent.futures` stubs.

```py
from typing import Callable, Generic, ParamSpec, TypeVar

P = ParamSpec("P")
R = TypeVar("R")

class Future(Generic[R]): ...

class Executor:
    def submit(self, fn: Callable[P, R], /, *args: P.args, **kwargs: P.kwargs) -> Future[R]:
        raise NotImplementedError

def check(executor: Executor):
    reveal_type(executor.submit(Base.method, 1))  # revealed: Future[int]
    reveal_type(executor.submit(Other.method, "x"))  # revealed: Future[str]
    executor.submit(Base.method, "x")  # error: [invalid-argument-type] "Expected `int`"
    executor.submit(Other.method, 1)  # error: [invalid-argument-type] "Expected `str`"
```

## Extracted `__call__` methods do not bind again

A bound method's `__call__` retains the method's signature. Storing it on another class does not
bind that class's instance to its first remaining parameter.

```py
from types import MethodWrapperType

class A:
    def method(self, value: int) -> int:
        return value

callback = A().method.__call__
reveal_type(callback.__name__)  # revealed: str
reveal_type(callback.__qualname__)  # revealed: str
reveal_type(bool(callback))  # revealed: Literal[True]
method_wrapper: MethodWrapperType = callback

class B:
    callback = callback

reveal_type(B.callback(1))  # revealed: int
reveal_type(B().callback(1))  # revealed: int
B().callback("wrong")  # error: [invalid-argument-type]
```

The same applies to `__call__` extracted from a `staticmethod` descriptor: its underlying function
still requires all its declared arguments after the extracted method is stored on a class.

```py
def stringify(value: int) -> str:
    return str(value)

wrapped = staticmethod(stringify)
callback = wrapped.__call__
reveal_type(callback.__name__)  # revealed: str
reveal_type(callback.__qualname__)  # revealed: str
reveal_type(bool(callback))  # revealed: Literal[True]
method_wrapper: MethodWrapperType = callback

class C:
    callback = callback

reveal_type(C.callback(1))  # revealed: str
reveal_type(C().callback(1))  # revealed: str
C().callback("wrong")  # error: [invalid-argument-type]
```

## Generic inference for method wrappers

When a generic function returns a mutable container, inference can widen literal types in its
argument. A method wrapper remains assignable to the inferred type when its callable's return type
widens from a string literal to `str`.

```py
def as_list[T](value: T) -> list[T]:
    return [value]

reveal_type(as_list(classmethod(lambda cls: ""))[0].__func__(object))  # revealed: str
reveal_type(as_list(staticmethod(lambda: ""))[0]())  # revealed: str
```

## Type relations between method wrappers

Wrappers of the same kind preserve the type relationships between their wrapped callables. A
callable returning `str` can be used where one returning `object` is expected, but the reverse is
not safe. The wrapper types overlap because they can contain the same callable.

```py
from typing import Callable
from ty_extensions import static_assert
from ty_extensions._internal import TypeOf, is_assignable_to, is_disjoint_from, is_subtype_of

def _(str_fn: Callable[[object], str], object_fn: Callable[[object], object]):
    str_class = classmethod(str_fn)
    object_class = classmethod(object_fn)
    str_static = staticmethod(str_fn)
    object_static = staticmethod(object_fn)

    static_assert(is_subtype_of(TypeOf[str_class], TypeOf[object_class]))
    static_assert(not is_assignable_to(TypeOf[object_class], TypeOf[str_class]))
    static_assert(not is_disjoint_from(TypeOf[str_class], TypeOf[object_class]))

    static_assert(is_subtype_of(TypeOf[str_static], TypeOf[object_static]))
    static_assert(not is_assignable_to(TypeOf[object_static], TypeOf[str_static]))
    static_assert(not is_disjoint_from(TypeOf[str_static], TypeOf[object_static]))
    # Classmethods and staticmethods are distinct descriptor types, even with the same callable.
    static_assert(not is_assignable_to(TypeOf[str_class], TypeOf[str_static]))
    static_assert(not is_assignable_to(TypeOf[str_static], TypeOf[str_class]))
    static_assert(is_disjoint_from(TypeOf[str_class], TypeOf[str_static]))
```

The wrapped object's attributes also matter. Sharing a call signature does not make a base-class
instance assignable to a subclass that provides additional attributes.

```py
class Base:
    def __call__(self, cls: object) -> str:
        return ""

class Derived(Base):
    extra: int

def _(base: Base, derived: Derived):
    base_method = classmethod(base)
    derived_method = classmethod(derived)

    static_assert(is_subtype_of(TypeOf[derived_method], TypeOf[base_method]))
    static_assert(not is_assignable_to(TypeOf[base_method], TypeOf[derived_method]))
    static_assert(not is_disjoint_from(TypeOf[base_method], TypeOf[derived_method]))
```

Descriptors wrapping distinct function objects are disjoint, even when those functions have the same
signature.

```py
def first(cls: object) -> None: ...
def second(cls: object) -> None: ...

first_method = classmethod(first)
second_method = classmethod(second)
static_assert(is_disjoint_from(TypeOf[first_method], TypeOf[second_method]))
```

## Assigning wrappers to annotated descriptor types

A `staticmethod` annotation constrains both the parameters and the return type of the wrapped
callable. A wrapper returning `str` cannot satisfy a descriptor that promises to return `int`.

```py
def stringify(value: int) -> str:
    return str(value)

def consume(method: staticmethod[[int], int]) -> int:
    return method(1) + 1

wrapped = staticmethod(stringify)
consume(wrapped)  # error: [invalid-argument-type]
valid: staticmethod[[int], str] = wrapped
wrong_parameter: staticmethod[[str], str] = wrapped  # error: [invalid-assignment]
wider_return: staticmethod[[int], object] = wrapped
```

The class argument is part of a `classmethod` annotation's wrapped-callable contract.

```py
class Owner: ...
class Other: ...

def make(cls: type[Owner], value: int) -> str:
    return str(value)

class_wrapped = classmethod(make)
# TODO: basedpython's `classmethod.__func__` loses its leading `type[Owner]` parameter when
# specialized, so this valid assignment is rejected
valid_class: classmethod[Owner, [int], str] = class_wrapped  # error: [invalid-assignment]
wrong_return: classmethod[Owner, [int], int] = class_wrapped  # error: [invalid-assignment]
wrong_owner: classmethod[Other, [int], str] = class_wrapped  # error: [invalid-assignment]
wrong_kind: staticmethod[[type[Owner], int], str] = class_wrapped  # error: [invalid-assignment]
```

An overloaded wrapper can satisfy the signature selected by the descriptor annotation without
combining unrelated overload return types.

```py
from typing import overload

@overload
def convert(value: int) -> str: ...
@overload
def convert(value: str) -> int: ...
def convert(value: int | str) -> int | str:
    return str(value) if isinstance(value, int) else len(value)

int_to_str: staticmethod[[int], str] = staticmethod(convert)
str_to_int: staticmethod[[str], int] = staticmethod(convert)
invalid_overload: staticmethod[[int], int] = staticmethod(convert)  # error: [invalid-assignment]
```

## Decorators returning a different function

An inner decorator can replace a method with a function defined elsewhere. The outer `classmethod`
decorator binds that replacement function to the class, even though the replacement's own definition
has no decorators.

```py
from ty_extensions._internal import TypeOf

def replacement(cls: type, value: int) -> int:
    return value

def replace_method(original: object) -> TypeOf[replacement]:
    return replacement

class C:
    @classmethod
    @replace_method
    def method(cls, value: int) -> int:
        return value

reveal_type(C.method(1))  # revealed: int
reveal_type(C().method(1))  # revealed: int
```

The bound method's `__func__` refers to the replacement function.

```py
reveal_type(C.method.__func__)  # revealed: def replacement(cls: type, value: int) -> int
```

## Types are not bound-method descriptors

```toml
[environment]
python-version = "3.14"
```

The callable type of a type object is not function-like.

```py
from typing import ClassVar
from ty_extensions._internal import RegularCallableTypeOf

class WithNew:
    # `__new__` is an implicit staticmethod, so its first parameter is an ordinary one and an
    # unannotated one would open a hole that `ClassVar` cannot hold
    def __new__(self: type[WithNew], x: int) -> WithNew:
        return super().__new__(WithNew)

class WithInit:
    def __init__(self, x: int) -> None:
        pass

class C:
    with_new: ClassVar[RegularCallableTypeOf[WithNew]]
    with_init: ClassVar[RegularCallableTypeOf[WithInit]]

C.with_new(1)
C().with_new(1)
C.with_init(1)
C().with_init(1)
```

## Decorators returning PEP 695 type aliases

When a decorator's return type is a PEP 695 type alias that wraps a `Callable` type, the decorated
method should still behave as a bound-method descriptor. This also works correctly with `super()`.

```py
from typing import Any
from collections.abc import Callable

type Func = Callable[[Any], str]

def noop(func: Func) -> Func:
    return func

class Base:
    @noop
    def foo(self) -> str:
        return "base"

class Derived(Base):
    @noop
    def foo(self) -> str:
        return super().foo()

reveal_type(Base().foo)  # revealed: () -> str
reveal_type(Derived().foo)  # revealed: () -> str

# These calls should work without errors
Base().foo()
Derived().foo()
```

The same applies to methods accessed via `super()` directly:

```py
from typing import Any
from collections.abc import Callable

type MethodType = Callable[[Any, int], str]

def decorator(func: MethodType) -> MethodType:
    return func

class Parent:
    @decorator
    def method(self, x: int) -> str:
        return str(x)

class Child(Parent):
    @decorator
    def method(self, x: int) -> str:
        # super().method should be a bound method, not require `self`
        return super().method(x)

reveal_type(Parent().method)  # revealed: (int, /) -> str
reveal_type(Child().method)  # revealed: (int, /) -> str

Parent().method(1)
Child().method(1)
```

## Recursive receiver protocols across overloads

Each overload introduces its own type variables, even when two overloads have identical signatures.
Binding the receiver preserves these variables when its protocol refers back to the same method.

```py
from typing import Protocol, overload

class P[T](Protocol):
    def method(self) -> T: ...

@overload
def method[T](obj: P[T]) -> T: ...
@overload
def method[U](obj: P[U]) -> U: ...
@overload
def method(obj: object) -> int: ...
def method(obj):
    raise NotImplementedError

class C:
    method = method

reveal_type(C().method)  # revealed: Overload[[T]() -> T, [U]() -> U, () -> int]
```

## Concrete overload alternatives with a recursive receiver

A recursive protocol-typed receiver also works with concrete overloads that accept different
argument types. Binding the receiver preserves both concrete alternatives.

```py
from typing import Protocol, overload

class P[T](Protocol):
    def method(self, arg: T) -> None: ...

@overload
def method[T](obj: P[T], arg: T) -> None: ...
@overload
def method(obj: object, arg: int) -> None: ...
@overload
def method(obj: object, arg: str) -> None: ...
def method(obj, arg):
    raise NotImplementedError

class C:
    method = method

reveal_type(C().method)  # revealed: Overload[[T](arg: T) -> None, (arg: int) -> None, (arg: str) -> None]
```

## Recursive receiver protocols with tuple parameters

The receiver's type variables can occur together in a tuple parameter and separately in the return
type. Binding the receiver preserves both variables and the concrete overload alternatives.

```py
from typing import Protocol, overload

class P[A, R](Protocol):
    def method(self, arg: tuple[A, R]) -> R: ...

@overload
def method[A, R](obj: P[A, R], arg: tuple[A, R]) -> R: ...
@overload
def method(obj: object, arg: tuple[int, str]) -> str: ...
@overload
def method(obj: object, arg: tuple[str, int]) -> int: ...
def method(obj, arg):
    raise NotImplementedError

class C:
    method = method

# revealed: Overload[[A, R](arg: tuple[A, R]) -> R, (arg: tuple[int, str]) -> str, (arg: tuple[str, int]) -> int]
reveal_type(C().method)
C().method((1, "x"))
C().method(("x", 1))
C().method((1,))  # error: [no-matching-overload]
```

## Recursive receiver protocols with invariant containers

Type variables in invariant containers also survive receiver binding. Calls still enforce the
parameter's container shape after the recursive receiver constraints have been resolved.

```py
from typing import Protocol, overload

class P[A, R](Protocol):
    def method(self, arg: list[A]) -> list[R]: ...

@overload
def method[A, R](obj: P[A, R], arg: list[A]) -> list[R]: ...
@overload
def method(obj: object, arg: list[int]) -> list[int]: ...
@overload
def method(obj: object, arg: list[str]) -> list[str]: ...
def method(obj, arg):
    raise NotImplementedError

class C:
    method = method

# revealed: Overload[[A, R](arg: list[A]) -> list[R], (arg: list[int]) -> list[int], (arg: list[str]) -> list[str]]
reveal_type(C().method)
C().method([1])
C().method(["x"])
C().method(1)  # error: [no-matching-overload]
```

## Builtin functions with recursive receiver protocols

Assigning `pow` to a class's `__pow__` attribute is valid. Its overloads accept protocols describing
that same method, so receiver checking is recursive.

```py
class C:
    __pow__ = pow
```

One alternative of what a decorator returns is enough:

`decorated_union.by`:

```by
def either(fn: object) -> (() -> int) | ((object) -> int):
    return lambda: 1

class A:
    @either  # error: [missing-method-receiver]
    def value(self) -> int:
        return 1
```

A function the class body deletes or binds again is only the body's to call, so it needs no
receiver:

`decorated_helper.by`:

```by
def constant(fn: object) -> () -> int:
    return lambda: 1

class A:
    @constant  # ok
    def table() -> int:
        return 1
    size = table()
    del table

    @constant  # ok
    def static() -> int:
        return 1
    static = staticmethod(static)

reveal_type(A.size)  # revealed: int
```

A method an extension adds is called with the value it extends:

`decorated_extension.by`:

```by
def constant(fn: object) -> () -> int:
    return lambda: 1

extension str:
    @constant  # error: [missing-method-receiver]
    def size(self) -> int:
        return 1
```

[`tensorbase`]: https://github.com/pytorch/pytorch/blob/f3913ea641d871f04fa2b6588a77f63efeeb9f10/torch/_tensor.py#L1084-L1092
