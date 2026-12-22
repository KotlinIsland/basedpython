# basedpython: overrides may not raise more than what they override

A call is checked against the type it can see. When a base-class method cannot raise, nothing at a
call on the base type says an exception can escape — yet a subclass substituted for it can still
raise from that call.

`override-raise` closes that hole by making a base method's exception set bound every override of
it. It is a strictness option and off by default, since honouring it makes the base's set part of
its contract.

```toml
[environment]
python-version = "3.12"

[rules]
override-raise = "error"
```

## an override may not introduce an exception

```by
def a() -> A:
    return B()

class A:
    def foo(self):
        pass

class B(A):
    # error: [override-raise] "`foo` can raise `TypeError`, which the method it overrides cannot"
    override def foo(self):
        raise TypeError

def main():
    a().foo()
```

## an override raising what the base already raises is fine

```by
class A:
    def foo(self) raises TypeError: ...

class B(A):
    override def foo(self):
        raise TypeError
```

## an override may raise less

```by
class A:
    def foo(self) raises TypeError | ValueError: ...

class B(A):
    override def foo(self):
        raise TypeError

class C(A):
    override def foo(self):
        pass
```

## only the part outside the base's set is reported

```by
class A:
    def foo(self) raises TypeError: ...

class B(A):
    # error: [override-raise] "`foo` can raise `ValueError`, which the method it overrides cannot"
    override def foo(self):
        if True:
            raise TypeError
        raise ValueError
```

## a gradual base opts its overrides out

```by
class A:
    def foo(self) raises ...: ...

class B(A):
    override def foo(self):
        raise TypeError
```

## a gradual override is not reported either

An override that declares it may raise anything has opted out of tracking, exactly as anywhere else.

```by
class A:
    def foo(self): ...

class B(A):
    override def foo(self) raises ...:
        raise TypeError
```

## the exception is traced through calls

```by
def boom():
    raise TypeError

class A:
    def foo(self): ...

class B(A):
    # error: [override-raise] "`foo` can raise `TypeError`, which the method it overrides cannot"
    override def foo(self):
        boom()
```

## only the nearest defining superclass is blamed

`C` matches what `B` declares, so `C` is not reported for a bound `B` already violates.

```by
class A:
    def foo(self): ...

class B(A):
    # error: [override-raise] "`foo` can raise `TypeError`, which the method it overrides cannot"
    override def foo(self) raises TypeError:
        raise TypeError

class C(B):
    override def foo(self) raises TypeError:
        raise TypeError
```

## a generic base bounds its overrides as the subclass specializes it

A base method's clause can name the base's type parameter. What bounds an override is that clause as
the subclass specializes the base: `FileReader(Reader[OSError])` inherits a `read` that raises
`OSError`, and a subclass passing its own `U` inherits one that raises `U`.

```by
class Reader[T: BaseException]:
    def read(self) raises T:
        return

class FileReader(Reader[OSError]):
    override def read(self) raises OSError:
        return

class Forwarding[U: BaseException](Reader[U]):
    override def read(self) raises U:
        return

class Wider(Reader[OSError]):
    # error: [override-raise] "`read` can raise `ValueError`, which the method it overrides cannot"
    override def read(self) raises OSError | ValueError:
        return
```

## a constructor is checked only when it says it overrides

`ty` exempts constructors from override compatibility unless `override` asks for it, and this
follows that.

```by
class A:
    def __init__(self): ...

class B(A):
    def __init__(self):
        raise TypeError

class C(A):
    # error: [override-raise] "`__init__` can raise `TypeError`, which the method it overrides cannot"
    override def __init__(self):
        raise TypeError
```

## a generator's override may not swallow more than its base

What a generator does with an exception thrown in is part of its set, and a caller of the base
method relies on it — a `contextmanager` built from it swallows what it says — so an override may
swallow no more, and suppress no less:

`managers.byi`:

```byi
from collections.abc import Generator
from _basedpython_extensions import Yield

class Base:
    def items(self) -> Generator[None] raises Yield[Suppresses=KeyError]: ...

class Same(Base):
    override def items(self) -> Generator[None] raises Yield[Suppresses=KeyError]: ...  # no diagnostic

class SuppressesMore(Base):
    # error: [override-raise] "`items` can swallow `IndexError` thrown in, which the method it overrides cannot"
    override def items(self) -> Generator[None] raises Yield[Suppresses=KeyError | IndexError]: ...

class Swallows(Base):
    # error: [override-raise] "`items` can swallow `BaseException` thrown in, which the method it overrides cannot"
    override def items(self) -> Generator[None] raises Yield[Suppresses=KeyError, MaySuppress=BaseException]: ...

class Passes(Base):
    # error: [override-raise] "`items` can let `KeyError` thrown in escape, which the method it overrides suppresses"
    override def items(self) -> Generator[None] raises Yield: ...
```

```by
import managers
```
