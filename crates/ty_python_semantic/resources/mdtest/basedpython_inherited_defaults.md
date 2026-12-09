# basedpython: a method's defaults reach its overrides

what a method's parameters default to is part of what the method declares, alongside their types. so
an override that re-declares a parameter without a default of its own keeps the one the overridden
method gave it, and a call may still leave that argument out.

```toml
[environment]
python-version = "3.12"
```

## a default reaches the override

`B.f` says nothing about what `a` defaults to, so it defaults to what `A.f` says, and the call may
leave it out.

```by
class A:
    def f(self, a = 1): ...

class B(A):
    override def f(self, a): ...

B().f()
B().f(2)
```

## a keyword-only default

a parameter is matched to the base's by name and by whether it is positional or keyword-only, the
same way an argument is matched to a parameter.

```by
class A:
    def f(self, *, a = "x"): ...

class B(A):
    override def f(self, *, a): ...

B().f()
```

## a positional-only default

```by
class A:
    def f(self, a = 1, /): ...

class B(A):
    override def f(self, a, /): ...

B().f()
```

## a default carried down a chain of overrides

each override declares the default it inherited, so the next one down inherits it in turn.

```by
class A:
    def f(self, a = 1): ...

class B(A):
    override def f(self, a): ...

class C(B):
    override def f(self, a): ...

C().f()
```

## a default that initialises the override's type parameter

the override is what the call binds against, so an inherited default is solved against the
override's annotation rather than the one the base wrote it for. `1` fits `T` only when `T` is
something `1` is, so a call that leaves `a` out solves `T` from the default, as it would from a
default the override wrote itself (see [parameter defaults](generics/parameter_defaults.md)).

```by
class A:
    def f(self, a: int = 1) -> int:
        return a

class B(A):
    override def f[T](self, a: T) -> T:
        return a

n: int = B().f()
# error: [invalid-assignment]
s: str = B().f()
```

## an inherited default the override's annotation can't take

a default the base's annotation takes may fit no specialization of the override's. a call that
leaves the argument out would still run the override with it, so it is reported where the override
is written, the same as a default the override wrote itself.

```by
from typing import Any

class A:
    def f(self, a: Any = "x") -> object:
        return a

class B(A):
    # error: [invalid-parameter-default] "Inherited default value of type `"x"` is not assignable to annotated parameter type `int`"
    override def f(self, a: int) -> int:
        return a
```

## a parameter the base does not default stays required

```by
class A:
    def f(self, a, b = 1): ...

class B(A):
    override def f(self, a, b): ...

# error: [missing-argument] "No argument provided for required parameter `a`"
B().f()
```

## a parameter the override renamed takes nothing

a renamed parameter is not the same parameter — a caller that passed `a=` by keyword can no longer
call the override at all, which `invalid-method-override` reports.

```by
class A:
    def f(self, a = 1): ...

class B(A):
    # error: [incompatible-method-override] "Definition is incompatible with `A.f`"
    override def f(self, b): ...

# error: [missing-argument] "No argument provided for required parameter `b`"
B().f()
```

## a default that is an expression rather than a value

basedpython re-evaluates a non-scalar default on every call, so what such a default stands for is
the expression, which runs in the scope its own `def` was written in. there is no value to carry to
the override, and the parameter stays required.

```by
class A:
    def f(self, a = []): ...

class B(A):
    # error: [incompatible-method-override] "Definition is incompatible with `A.f`"
    override def f(self, a): ...
```

## a value python has no literal for

`1e400` overflows to an infinity, which is a value — but not one that can be written back into a
signature, since python spells it with a name (`math.inf`) rather than a literal. so it is not
carried either.

```by
class A:
    def f(self, a = 1e400): ...

class B(A):
    # error: [incompatible-method-override] "Definition is incompatible with `A.f`"
    override def f(self, a): ...
```

nor is a complex with a negative zero part: python writes `0j * -1.0` as `(-0+0j)`, but reads
`(-0+0j)` back as `-0 + 0j`, which is `0j`

```by
class A:
    def f(self, a = 0j * -1.0): ...

class B(A):
    # error: [incompatible-method-override] "Definition is incompatible with `A.f`"
    override def f(self, a): ...
```

## a default reaching across modules

`base.by`:

```by
class A:
    def f(self, a = 1, b = None): ...
```

`main.by`:

```by
from base import A

class B(A):
    override def f(self, a, b): ...

B().f()
```

## python carries nothing

this is a basedpython rule, and the lowering to python is what makes it true at runtime. a `.py`
file gets python's own reading, where an override that drops a default drops it.

```py
class A:
    def f(self, a=1): ...

class B(A):
    # error: [incompatible-method-override] "Definition is incompatible with `A.f`"
    def f(self, a): ...

# error: [missing-argument] "No argument provided for required parameter `a`"
B().f()
```

## the standard library's stubs carry nothing

the vendored stubs are typeshed's description of python's standard library, written as basedpython.
the modules they describe are python, where an override that drops a default drops it, so an
override there takes no default from its base: tkinter's `Menubutton.__init__` defaults `master` to
`None`, and `OptionMenu.__init__` requires it, as the module does.

```py
from tkinter import OptionMenu, StringVar

def _(variable: StringVar):
    # error: [missing-argument] "No argument provided for required parameter `master`"
    OptionMenu(variable=variable, value="a")
```

## the base's own defaults are untouched

an override taking a default does not give one to a parameter of the base that never had one.

```by
class A:
    def f(self, a): ...

class B(A):
    override def f(self, a): ...

# error: [missing-argument] "No argument provided for required parameter `a`"
A().f()
```
