<!-- WARNING: This file is auto-generated (cargo dev generate-all). Edit the lint-declarations in 'crates/ty_python_semantic/src/types/diagnostic.rs' if you want to change anything here. -->

# Rules

## `abstract-and-final-method`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.64">0.0.64</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22abstract-and-final-method%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5060" target="_blank">View source</a>
</small>


**What it does**


Checks for methods decorated with both `@abstractmethod` and `@final`.

**Why is this bad?**


An abstract method must be overridden for a subclass to become concrete, but a final method cannot
be overridden. Combining the decorators therefore makes it impossible for a subclass to provide a
concrete implementation.

**Example**


```python
from abc import ABC, abstractmethod
from typing import final


class Base(ABC):
    @final
    @abstractmethod
    def method(self) -> None: ...  # error
```

## `abstract-class-instantiation`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.100">0.0.100</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22abstract-class-instantiation%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5130" target="_blank">View source</a>
</small>


**What it does**


Checks for direct instantiation of protocol classes, classes with unimplemented abstract methods,
and classes declared abstract with `@basedpython_extensions.abstract` or basedpython's `abstract`
keyword.

**Why is this bad?**


Abstract methods describe behavior that a subclass must implement before it can be instantiated.
Classes using `ABCMeta` enforce this at runtime. ty also checks classes without `ABCMeta` and
rejects direct instantiation of protocols. A class declared abstract is meant to be constructed only
through its subclasses, even when it has no abstract method.

**Examples**


```python
from abc import ABC, abstractmethod


class Abstract(ABC):
    @abstractmethod
    def method(self) -> int: ...


# `method` has not been implemented.
Abstract()  # error


class Concrete(Abstract):
    def method(self) -> int:
        return 42


Concrete()  # OK
```

```python
from typing import Protocol


class HasName(Protocol):
    name: str


HasName()  # error
```

**Classes declared abstract**


```by
abstract class Shape:
    name: str = "shape"

class Square(Shape)

Shape()  # error
Square()  # OK
```

<a id="call-abstract-method"></a>

## `abstract-method-call`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.16">0.0.16</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22abstract-method-call%22+OR+%22call-abstract-method%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5121" target="_blank">View source</a>
</small>


**What it does**


Checks for calls to abstract `@classmethod`s or `@staticmethod`s with "trivial bodies" when accessed
on the class object itself.

"Trivial bodies" are bodies that solely consist of `...`, `pass`, a docstring, and/or
`raise NotImplementedError`.

**Why is this bad?**


An abstract method with a trivial body has no concrete implementation to execute, so calling such a
method directly on the class will probably not have the desired effect.

It is also unsound to call these methods directly on the class. Unlike other methods, ty permits
abstract methods with trivial bodies to have non-`None` return types even though they can return
`None` at runtime. This is because it is expected that these methods will always be overridden
rather than being called directly. As a result of this exception to the normal rule, ty may infer an
incorrect type if one of these methods is called directly, which may then mean that type errors
elsewhere in your code go undetected by ty.

Calling abstract classmethods or staticmethods via `type[X]` is allowed, since the actual runtime
type could be a concrete subclass with an implementation.

**Example**


```python
from abc import ABC, abstractmethod


class Foo(ABC):
    @classmethod
    @abstractmethod
    def method(cls) -> int: ...


# cannot call abstract classmethod
Foo.method()  # error
```

**Rule history**


- v0.0.102: Renamed from [`call-abstract-method`](#call-abstract-method).

    [`call-abstract-method`](#call-abstract-method) remains as a compatibility alias for this rule.

## `abstract-method-in-final-class`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.14">0.0.14</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22abstract-method-in-final-class%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5069" target="_blank">View source</a>
</small>


**What it does**


Checks for `@final` classes that have unimplemented abstract methods.

**Why is this bad?**


A class decorated with `@final` cannot be subclassed. If such a class has abstract methods that are
not implemented, the class can never be properly instantiated, as the abstract methods can never be
implemented (since subclassing is prohibited).

At runtime, instantiation of classes with unimplemented abstract methods is only prevented for
classes that have `ABCMeta` (or a subclass of it) as their metaclass. However, type checkers also
enforce this for classes that do not use `ABCMeta`, since the intent for the class to be abstract is
clear from the use of `@abstractmethod`.

**Example**


```python
from abc import ABC, abstractmethod
from typing import final


class Base(ABC):
    @abstractmethod
    def method(self) -> int: ...


@final
# `Derived` does not implement `method`
class Derived(Base):  # error
    pass
```

## `ambiguous-context-argument`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.61">0.0.61</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22ambiguous-context-argument%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4628" target="_blank">View source</a>
</small>


**What it does**

Checks for calls where several `context` declarations in the same scope
could fill one `context` parameter.

**Why is this bad?**

The implicit argument is chosen by assignability, not by name. When two
declarations in the winning scope both match, either choice would be
arbitrary — the call must pass the argument explicitly (or the extra
declaration must move to another scope).

**Examples**

```python
def f(a: int, context b: str): ...

context s1 = "hello"
context s2 = "world"
f(1)          # error: `s1` and `s2` both match
f(1, b=s1)    # ok — explicit
```

## `ambiguous-conversion`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.39">0.0.1-alpha.39</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22ambiguous-conversion%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2096" target="_blank">View source</a>
</small>


**What it does**

Checks for conversion sites where more than one conversion applies — two
dunders, a dunder and an in-scope conformance, or two applicable
`implementation`s of the same interface and type. A plain tuple literal
that more than one expected anonymous named tuple accepts is one too:
`(1,)` where `(a: int) | (b: int)` is expected.

**Why is this bad?**

`__from__` and `__into__` are hand-written bodies that can disagree, so
which one runs must not depend on arbitrary ordering. Remove one of them,
or write the conversion you want explicitly. A plain tuple literal is
constructed as the anonymous named tuple it stands for, which decides the
field names the value has, and nothing in the literal says which one was
meant: name the fields, as in `(a=1)`.

**Example**


```by
class Celsius:
    def __into__(self) -> Fahrenheit: ...

class Fahrenheit:
    @classmethod
    def __from__(cls, value: Celsius) -> Self: ...

report(Celsius())  # error: two conversions apply
```

## `ambiguous-extension-member`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.3">0.0.1-alpha.3</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22ambiguous-extension-member%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1906" target="_blank">View source</a>
</small>


**What it does**

Checks for attribute accesses that resolve to a member supplied by more
than one applicable basedpython extension.

**Why is this bad?**

When two extensions in scope both add the same member to the receiver's
type, the access is ambiguous — which implementation runs would depend
on arbitrary ordering. Constrain one of the extensions (or drop the
import that brings the second into scope) so exactly one applies.

**Example**


```by
extension list:
    def second(self) -> Element: ...

extension list:
    def second(self) -> Element: ...

[1, 2].second()  # error: ambiguous extension member
```

## `ambiguous-protocol-member`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.20">0.0.1-alpha.20</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22ambiguous-protocol-member%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L585" target="_blank">View source</a>
</small>


**What it does**


Checks for protocol classes with members that will lead to ambiguous interfaces.

**Why is this bad?**


Assigning to an undeclared variable in a protocol class, or to an undeclared attribute through a
protocol method's `self` or `cls` receiver, leads to an ambiguous interface which may lead to the
type checker inferring unexpected things. It's recommended to ensure that all members of a protocol
class are explicitly declared.

**Examples**


```py
from typing import ClassVar, Protocol


class BaseProto(Protocol):
    a: int  # fine (explicitly declared as `int`)
    instance_member: str
    class_member: ClassVar[str]

    # fine: a method definition using `def` is considered a declaration
    def method_member(self) -> int: ...

    def method(self) -> None:
        self.instance_member = "value"  # fine (declared in the class body)
        self.implicit = "value"  # error: [ambiguous-protocol-member]

    @classmethod
    def class_method(cls) -> None:
        cls.class_member = "value"  # fine (declared in the class body)
        cls.implicit_class = "value"  # error: [ambiguous-protocol-member]

    # no explicit declaration, leading to ambiguity
    c = "some variable"  # error
    # no explicit declaration, leading to ambiguity
    b = method_member  # error

    # This creates implicit assignments of `d` and `e` in the protocol class body.
    # Were they really meant to be considered protocol members?
    # error: "`d` is not declared as a protocol member"
    # error: "`e` is not declared as a protocol member"
    for d, e in enumerate(range(42)):
        pass


class SubProto(BaseProto, Protocol):
    a = 42  # fine (declared in superclass)
```

## `assert-type-unspellable-subtype`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.14">0.0.14</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22assert-type-unspellable-subtype%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5167" target="_blank">View source</a>
</small>


**What it does**


Checks for `assert_type()` calls where the actual type is an unspellable subtype of the asserted
type.

**Why is this bad?**


`assert_type()` is intended to ensure that the inferred type of a value is exactly the same as the
asserted type. But in some situations, ty has nonstandard extensions to the type system that allow
it to infer more precise types than can be expressed in user annotations. ty emits a different error
code to [`type-assertion-failure`](#type-assertion-failure) in these situations so that users can easily differentiate between
the two cases.

**Example**


```toml
[environment]
python-version = "3.11"
```

```python
from typing import assert_type


def _(x: int):
    assert_type(x, int)  # fine
    if x:
        # the actual type is `int & ~AlwaysFalsy`,
        # which excludes types like `Literal[0]`
        # error: [assert-type-unspellable-subtype]
        assert_type(x, int)
```

## `blanket-ignore-comment`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · Level under <code>ty-compatible</code>: <code>ignore</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.58">0.0.58</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22blanket-ignore-comment%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fsuppression.rs#L76" target="_blank">View source</a>
</small>


**What it does**


Checks for `ty: ignore` comments that don't specify which rules to ignore.

**Why is this bad?**


A blanket `ty: ignore` comment suppresses every type-checking diagnostic on the applicable line or
file. Specifying rule codes documents which diagnostics are expected and prevents the comment from
silencing unrelated errors.

**Examples**


```py
# error
value = unknown  # ty: ignore
```

Use instead:

```py
value = unknown  # ty: ignore[unresolved-reference]
```

## `bool-as-int`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.61">0.0.61</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22bool-as-int%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4418" target="_blank">View source</a>
</small>


**What it does**

Checks for a `bool` value in a position that expects a number, where it is
admitted only because `bool` is a subclass of `int`.

**Why is this bad?**

Nothing is converted here — `bool` really is a subclass of `int`, and `True`
and `False` really are `1` and `0`. That is the problem: the value satisfies
an `int` (or `float`, or `complex`) annotation silently, so a boolean that
reached a numeric slot by mistake type-checks exactly like one that was meant
to. Writing `int(...)` says the number is what you meant, and widening the
annotation to `bool` says the flag is.

The value has to be a boolean and the target a number for this to fire, so
arithmetic on booleans, a `bool` annotation, and a container of booleans are
all left alone. Note that `int | bool` is not an escape hatch: a union of a
class and its subclass simplifies to the supertype, so that annotation *is*
`int` and is reported as such.

**Examples**

```python
def take(n: int): ...

a: int = True       # warning: `bool` used as `int`
take(True)          # warning: `bool` used as `int`

a2: int = int(True) # ok — explicit
a3: bool = True     # ok
a4 = True + 1       # ok — a boolean used as a boolean
```

<a id="call-top-callable"></a>

## `call-to-function-with-unknown-signature`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.7">0.0.7</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22call-to-function-with-unknown-signature%22+OR+%22call-top-callable%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L439" target="_blank">View source</a>
</small>


**What it does**


Detects calls to objects where ty knows that the object is callable, but cannot determine what the
signature of the callable object is.

Specifically, this diagnostic emits errors on calls to objects inferred as having the type
`Top[Callable[..., T]]`. This type represents the "infinite union" of all callable types with return
type `T`.

**Why is this bad?**


When ty's `analysis.strict-generic-narrowing` setting is enabled, `if callable(x)` and
`if isinstance(x, Callable)` will narrow `x` to `Top[Callable[..., object]]`. We know that `x` is
callable, but we don't know its precise signature. `Top[Callable[..., object]]` represents the set
of all possible callable types (including, e.g., functions that take no arguments and functions that
require arguments), so no specific set of arguments can be guaranteed to be valid.

**Examples**


```toml
[analysis]
strict-generic-narrowing = true
```

```python
def f(x: object):
    if callable(x):
        # We know `x` is callable, but not what arguments it accepts
        x()  # error
```

**Rule history**


- v0.0.102: Renamed from [`call-top-callable`](#call-top-callable) to [`call-to-function-with-unknown-signature`](#call-to-function-with-unknown-signature).

    [`call-top-callable`](#call-top-callable) remains as a compatibility alias for this rule.

## `composable-outside-composition`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.40">0.0.1-alpha.40</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22composable-outside-composition%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4086" target="_blank">View source</a>
</small>


**What it does**


Checks for a call to a `basedpython_ui` composable (a function decorated `@composable`) or to one
of the framework's widget builders (`Text`, `Button`, `Column`, …) from somewhere that is not a
composition: a function that is not itself a composable, a handler block, a lambda or a nested
`def`. A composable's body, the `once` content blocks and `local` blocks written in it, and the
`root` of `run_app` / `open_window` / `compose_test`, written as a block, a lambda or a function,
are compositions.

**Why is this bad?**


A composable opens a scope in the composition being built and a builder emits into it; neither has
anything to build into outside of one. The runtime raises `CompositionError` at the call; this
check reports it at the source.

**Examples**


```by
from basedpython_ui import composable, run_app, Button, Text

@composable
def Counter(): ...

def helper():
    Counter()                 # error: `helper` is not a composable

@composable
def App():
    Button("x"):
        Text("clicked")       # error: a handler runs after composition

def main():
    run_app("app"):
        App()                 # ok: the root of the composition
```

## `conditional-slot`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.40">0.0.1-alpha.40</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22conditional-slot%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3992" target="_blank">View source</a>
</small>


**What it does**


Checks for a `basedpython_ui` slot — `state`, `state_list`, `state_dict`, `derived`, `remember`,
`launched_effect`, `disposable_effect`, `side_effect` — created under a condition in a composable:
inside an `if`, `for`, `while`, `try` or `match`, inside a comprehension, or inside a block that is
not a `once` content block (a handler block, a lambda, a nested `def`).

**Why is this bad?**


A slot lives as long as its enclosing composition scope and is identified by its call site, so a
conditional slot is created when the condition first holds and disposed — its state lost, its
effect cancelled — as soon as it stops holding. That is rarely what the code means: state that
should outlive a condition belongs above it, and a slot created from a handler has no scope to live
in at all. The runtime keys slots by call site, so this is safe at runtime; the check makes the
lifetime visible.

**Examples**


```by
from basedpython_ui import composable, state, Text

@composable
def Profile(show: bool):
    if show:
        let clicks = state(0)   # warning: created and disposed as `show` changes
        Text(f"{clicks.value}")

@composable
def Fixed(show: bool):
    let clicks = state(0)       # ok: lives as long as `Fixed`
    if show:
        Text(f"{clicks.value}")
```

## `conflicting-declarations`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22conflicting-declarations%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L457" target="_blank">View source</a>
</small>


**What it does**


Checks whether a variable has been declared as two conflicting types.

**Why is this bad**


A variable with two conflicting declarations likely indicates a mistake. Moreover, it could lead to
incorrect or ill-defined type inference for other code that relies on these variables.

**Examples**


```python
if __name__ == "__main__":
    a: int
else:
    a: str

a = 1  # error
```

## `conflicting-metaclass`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22conflicting-metaclass%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L466" target="_blank">View source</a>
</small>


**What it does**


Checks for class definitions where the metaclass of the class being created would not be a subclass
of the metaclasses of all the class's bases.

**Why is it bad?**


Such a class definition raises a `TypeError` at runtime.

**Examples**


```pyi
class M1(type): ...
class M2(type): ...
class A(metaclass=M1): ...
class B(metaclass=M2): ...

# TypeError: metaclass conflict
class C(A, B): ...  # error
```

## `conflicting-playwright-plugins`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22conflicting-playwright-plugins%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1878" target="_blank">View source</a>
</small>


**What it does**

Checks for an import of Playwright in an environment that has both `pytest-playwright` and
`pytest-playwright-asyncio` installed.

**Why is this bad?**

Each refuses to run beside the other, so pytest does not start unless one is turned off, as
`-p no:playwright` does.

**Example**


```console
$ uv add --dev pytest-playwright pytest-playwright-asyncio
```

```py
from playwright.sync_api import Page  # error
```

Keep the plugin of the API the tests use.

## `content-block-control-flow`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.40">0.0.1-alpha.40</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22content-block-control-flow%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4034" target="_blank">View source</a>
</small>


**What it does**


Checks for a `return` inside a `once` content block that is itself written inside another
trailing-lambda block.

**Why is this bad?**


A `once` block runs exactly once, inline, so a `return` inside it is allowed to leave the enclosing
scope — but only one level: the language propagates a block's `return` to the scope the block is
written in. When that scope is itself a block, the `return` leaves the inner block and stops there;
the enclosing function keeps running, and the returned value is silently discarded.

(A `break` or `continue` inside any block is already rejected as `break` outside loop: a block is
its own function.)

**Examples**


```by
def Column(once content: () -> None):
    content()

def Row(once content: () -> None):
    content()

def App(done: bool) -> int:
    Column:
        Row:
            if done:
                return 1  # error: [content-block-control-flow]
        return 2  # ok: one level, leaves `App`
    return 0
```

## `cyclic-class-definition`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22cyclic-class-definition%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L475" target="_blank">View source</a>
</small>


**What it does**


Checks for class definitions that inherit (directly or indirectly) from themselves.

**Why is it bad?**


It is impossible to resolve a consistent [method resolution order] for a class that inherits from
itself.

**Examples**


In a stub file, this diagnostic can be triggered simply using forward references:

`foo.pyi`:

```pyi
class A(B): ...  # error
class B(A): ...  # error
```

In `.py` files, the diagnostic can only occur if your code uses cyclic imports:

`a.py`:

```py
from b import B


class A(B): ...  # error
```

`b.py`:

```py
from a import A


class B(A): ...  # error
```

[method resolution order]: https://docs.python.org/3/glossary.html#term-method-resolution-order

## `cyclic-fixture-dependency`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.6">0.0.6</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22cyclic-fixture-dependency%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3158" target="_blank">View source</a>
</small>


**What it does**

Checks for pytest fixtures that request each other in a cycle, and for a fixture that
requests its own name with no fixture of that name further out for it to override.

A fixture that requests its own name is given the fixture of that name it overrides: one
in a `conftest.py` further out, or a plugin's. That is not a cycle. pytest counts the
fixtures of a name that are being set up already, so a request of a name whose every
fixture is being set up already is refused, however the fixtures in between are reached.

Requests are looked up as pytest looks them up for every test that may use the fixture.
pytest blames the request that leads back to the first fixture of the cycle a test asks
for, which depends on the test, so every request on the cycle is reported. A request that
leads into a cycle from outside it is not. A request that something other than a fixture
may supply, such as a `parametrize` mark or a `pytest_generate_tests` hook, a plugin's
fixture, and a fixture whose parameters are not known are never taken to be part of one.
There is no fixture of a name further out only where a request of the name would be
reported as [`unknown-fixture`](#unknown-fixture): a plugin that a `conftest.py` registers as pytest runs, or
one that cannot be read, may provide one.

A fixture no test uses is checked too, as a function nothing calls is: it fails whenever a
test comes to use it.

**Why is this bad?**

None of the fixtures can be set up. pytest fails every test that uses one of them with a
"recursive dependency" error as it sets the test up.

**Example**


```py
import pytest

@pytest.fixture
def ping(pong): ...  # error: [cyclic-fixture-dependency]

@pytest.fixture
def pong(ping): ...  # error: [cyclic-fixture-dependency]
```

## `cyclic-type-alias-definition`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.29">0.0.1-alpha.29</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22cyclic-type-alias-definition%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L484" target="_blank">View source</a>
</small>


**What it does**


Checks for circular type alias definitions.

**Why is it bad?**


Recursive aliases are valid when recursive references occur inside another type, such as
`list[Tree]`. An alias cannot expand directly to itself or include itself as a union member. This
applies to implicit type aliases, aliases annotated with `TypeAlias`, `type` statements, and aliases
created with `TypeAliasType`.

**Examples**


```toml
[environment]
python-version = "3.12"
```

```python
from typing import TypeAlias, TypeAliasType, Union

type Itself = Itself  # error

type A = B  # error
type B = A  # error

type IntOr = int | IntOr  # error

Cycle = TypeAliasType("Cycle", "Cycle")  # error

LegacyCycle: TypeAlias = "int | LegacyCycle"  # error

ImplicitCycle = Union[int, "ImplicitCycle"]  # error
value: ImplicitCycle

type Tree = int | list[Tree]  # valid recursive alias
```

## `deprecated`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.16">0.0.1-alpha.16</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22deprecated%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L503" target="_blank">View source</a>
</small>


**What it does**


Checks for uses of deprecated items.

**Why is this bad?**


Deprecated items should no longer be used.

**Examples**


```toml
[environment]
python-version = "3.13"
```

```python
import warnings


@warnings.deprecated("use new_func instead")
def old_func(): ...


old_func()  # error: [deprecated]
```

An argument with a gradual type such as `Any` or `list[Any]` can leave several overloads possible. A
more precise type for that argument might select a non-deprecated overload, so ty warns only if all
the remaining overloads are deprecated.

When ty checks the members of a union separately, it warns if any member requires a deprecated
overload.

```python
from typing import Any, overload


@overload
@warnings.deprecated("Pass an integer instead")
def convert(value: str) -> int: ...
@overload
def convert(value: int) -> int: ...
def convert(value: str | int) -> int:
    return int(value)


def example(dynamic: Any, union: int | str):
    convert(dynamic)  # ok
    convert(union)  # error: [deprecated]
```

## `direct-fixture-call`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.6">0.0.6</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22direct-fixture-call%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3241" target="_blank">View source</a>
</small>


**What it does**

Checks for calls of a name that certainly holds a pytest fixture: every binding of it that
may reach the call is a function `@pytest.fixture` decorates, or the result of applying the
decorator by calling it.

A call is reported only where it certainly fails a test: in the body of a test or a
fixture, where it runs whenever the function runs on past what comes before it, outside any
`try` and any `with`, whose handlers or context manager may catch what it raises, and where
pytest may neither skip the test nor expect it to fail, as [`missing-request-param`](#missing-request-param) reads a
`request.param`. A call in any other function, which may never be called, is not.

**Why is this bad?**

What `@pytest.fixture` gives back fails the test whenever it is called, with
`Failed: Fixture "user" called directly`, an exception `except Exception` does not catch. A
test or a fixture gets a fixture's value by requesting it as a parameter.

**Example**


```py
import pytest

@pytest.fixture
def user() -> str:
    return "alice"

def test_user():
    name = user()  # error: [direct-fixture-call]
    assert name == "alice"
```

Use instead:

```py
def test_user(user):
    assert user == "alice"
```

## `disjoint-cast`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.78">0.0.78</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22disjoint-cast%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5466" target="_blank">View source</a>
</small>


**What it does**


Detects `cast` calls where the inferred type of the value is disjoint from the destination type.

Two types are disjoint if they are entirely non-overlapping. For example, `str` and `int` are
disjoint types because it is impossible to create a Python object that is both a `str` and an `int`
at the same time: Python forbids multiple inheritance between these two classes:

```pycon
>>> class StrAndInt(int, str): ...
Traceback (most recent call last):
  File "<python-input-0>", line 1, in <module>
    class StrAndInt(int, str): ...
TypeError: multiple bases have instance lay-out conflict
```

This means that any object of type `int` can never also be of type `str`, and any object of type
`str` can never also inhabit the type `int`. The only common subtype of these two types is
[`Never`][never], the uninhabited type, which has no members.

**Why is this bad?**


`cast()` is deliberately designed as an "escape hatch" in the type system that is neither validated
at runtime nor, by default, by type checkers. While upcasting to a supertype is always sound, and
casting to a subtype can be sound in some situations if accompanied by careful validation checks,
`cast()` is also deliberately designed to allow unsound narrowing, and most useful applications of
`cast()` in real-world code cannot be fully validated by a type checker.

Nonetheless, even while acknowledging the fact that `cast()` is intentionally designed to allow
unsoundness, casting a value to an entirely *disjoint* type is especially likely to indicate a
mistake in your code. A cast from an `int` to a `str`, for example, likely indicates a bug or
misunderstanding.

This rule therefore provides a means for codebases to partially validate their uses of `cast()`
without banning the API -- or even banning all unsound uses of the API -- entirely.

**Example**


```py
from typing import cast


def parse(value: int) -> str:
    return cast(str, value)  # error: [disjoint-cast]
```

Casts between overlapping (non-disjoint) types are allowed:

```py
from collections.abc import Sequence
from typing import cast


def validate(numbers: Sequence[int | None]) -> Sequence[int]:
    if None in numbers:
        raise TypeError("must provide a sequence of numbers!")
    return cast(Sequence[int], numbers)
```

Note that disjointness between types can sometimes be surprising. For example, `list[int]` is
disjoint from `list[bool]` even though `bool` is a subtype of `int`. Due to the fact that `list` is
[mutable and invariant], it would be deeply unsound for ty to ever narrow an object of type
`list[int]` to the type `list[bool]`. As such, ty will complain about a cast from `list[int]` to
`list[bool]` when this rule is enabled.

Similarly, two `NewType`s can be disjoint even when they share the same underlying nominal base
type, unless one `NewType` is explicitly declared as a sub-newtype of the other.

```py
from typing import NewType, cast


UserId = NewType("UserId", int)
ProUserId = NewType("ProUserId", int)


def f(x: list[int], user_id: UserId):
    y = cast(list[bool], x)  # error: [disjoint-cast]
    pro_user_id = cast(ProUserId, user_id)  # error: [disjoint-cast]
```

**Alternatives**


In many cases, the diagnostic can be avoided by switching to use covariant generic types rather than
invariant ones:

```py
# `Sequence`, unlike `list`, is immutable and covariant
from collections.abc import Sequence
from typing import cast


def f(x: Sequence[int]):
    y = cast(Sequence[bool], x)  # no diagnostic
```

Though if you're able to use covariant types, a type-safe narrowing mechanism that provides runtime
validation, such as using `TypeIs`, is generally preferable to using `cast`:

```py
# `Sequence`, unlike `list`, is immutable and covariant
from collections.abc import Sequence
from typing_extensions import TypeIs, reveal_type


def is_sequence_of_bools(x: Sequence[int]) -> TypeIs[Sequence[bool]]:
    return all(isinstance(item, bool) for item in x)


def f(x: Sequence[int]):
    assert is_sequence_of_bools(x)
    reveal_type(x)  # revealed: Sequence[bool]
```

If you're unable to switch to an immutable, covariant generic type, other solutions to this
particular diagnostic might include assigning a new list altogether:

```py
def f(x: list[int]):
    y: list[bool] = []
    for item in x:
        assert isinstance(item, bool)
        y.append(item)
```

Or using a `TypeGuard`. While the "narrowing" below is still unsound, there is at least some runtime
validation of the element types taking place, making it superior to the `cast`:

```py
from typing_extensions import TypeGuard, reveal_type


def is_list_of_bools(x: list[int]) -> TypeGuard[list[bool]]:
    return all(isinstance(item, bool) for item in x)


def f(x: list[int]):
    assert is_list_of_bools(x)
    reveal_type(x)  # revealed: list[bool]
```

**Default level**


This rule is disabled by default. It is designed as a strict rule for users who want additional
soundness checks from their type checker, and it may have false positives in some situations.

**See also**


- The Ruff rule [`banned-api`][banned-api] can be used to ban the use of `cast()` entirely in your
    codebase.
- [`redundant-cast`](#redundant-cast) detects casts where the value already has the destination type.

[banned-api]: https://docs.astral.sh/ruff/rules/banned-api/
[mutable and invariant]: https://docs.astral.sh/ty/reference/typing-faq/#invariant-generics
[never]: https://docs.python.org/3/library/typing.html#typing.Never

## `disjoint-type-is-narrowing`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.106">0.0.106</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22disjoint-type-is-narrowing%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1186" target="_blank">View source</a>
</small>


**What it does**


Checks for `TypeIs[T]` return annotations where `T` is disjoint from and [not assignable to] the
declared type of the parameter being narrowed.

**Why is this bad?**


When a `TypeIs[T]` function returns `True`, ty narrows the argument to the values that match both
its existing type and `T`. If no value can belong to both types simultaneously, the check can never
truthfully return `True` for an argument of the declared parameter type.

**Examples**


```python
from typing_extensions import TypeIs


def is_string(value: int) -> TypeIs[str]:  # error
    return isinstance(value, str)
```

If the function is meant to distinguish strings from integers, accept both in the parameter type:

```python
def is_string(value: int | str) -> TypeIs[str]:
    return isinstance(value, str)
```

**See also**


This rule exclusively covers cases where the parameter type is disjoint from the narrowed type,
which is always useless. Its sibling rule, [`suspicious-type-is-narrowing`](#suspicious-type-is-narrowing), covers cases where the
two types are not disjoint, but where the narrowed type is [not assignable to] the parameter type.

**References**


[Typing specification] rules for `TypeIs` functions.

**Rule history**


- v0.0.1-alpha.11: First reported as part of [`invalid-type-guard-definition`](#invalid-type-guard-definition).
- v0.0.106: Split out from [`invalid-type-guard-definition`](#invalid-type-guard-definition) as a standalone rule.

[not assignable to]: https://typing.python.org/en/latest/spec/glossary.html#term-assignable
[typing specification]: https://typing.python.org/en/latest/spec/narrowing.html#typeis

## `division-by-zero`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · Level under <code>ty-compatible</code>: <code>ignore</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22division-by-zero%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L493" target="_blank">View source</a>
</small>


**What it does**


It detects division by zero.

**Why is this bad?**


Dividing by zero raises a `ZeroDivisionError` at runtime.

**Rule status**


This rule is currently disabled by default because of the number of false positives it can produce.

**Examples**


```python
5 / 0  # error
```

## `duplicate-base`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22duplicate-base%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L512" target="_blank">View source</a>
</small>


**What it does**


Checks for class definitions with duplicate bases.

**Why is this bad?**


Class definitions with duplicate bases raise `TypeError` at runtime.

**Examples**


```python
class A: ...


# TypeError: duplicate base class
class B(A, A): ...  # error
```

## `duplicate-kw-only`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.12">0.0.1-alpha.12</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22duplicate-kw-only%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L521" target="_blank">View source</a>
</small>


**What it does**


Checks for dataclass definitions with more than one field annotated with `KW_ONLY`.

**Why is this bad?**


`dataclasses.KW_ONLY` is a special marker used to emulate the `*` syntax in normal signatures. It
can only be used once per dataclass.

Attempting to annotate two different fields with it will lead to a runtime error.

**Examples**


```python
from dataclasses import dataclass, KW_ONLY


# Crash at runtime
@dataclass
class A:  # error
    b: int
    _1: KW_ONLY
    c: str
    _2: KW_ONLY
    d: bytes
```

## `duplicate-template-block`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22duplicate-template-block%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L354" target="_blank">View source</a>
</small>


**What it does**

Checks for a `{% block %}` or a `{% partialdef %}` whose name the template
has already used.

**Why is this bad?**

Django raises `TemplateSyntaxError` when it compiles the template, so the
page does not render at all. A block's name is what a child template
overrides it by, so a template can have only one block of a name, wherever
in it the two are written.

Only a template the settings say one of Django's own engines loads is
read, and only as far as every tag before the block is one whose reading
of the template is known.

**Examples**

```django
{% block title %}one{% endblock %}
{% block title %}two{% endblock %}    {# error: `title` is defined twice #}
```

## `dynamic-function-decorator-return`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.73">0.0.73</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22dynamic-function-decorator-return%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L693" target="_blank">View source</a>
</small>


**What it does**


Detects decorator applications that replace a function with `Any` or another [dynamic type].

**Why is this bad?**


A decorator can replace the function it receives with any object. Type checkers therefore use the
decorator's return type as the type of the decorated function. If the decorator returns `Any` or
`Unknown`, the original type is lost, along with the type checker's ability to catch invalid calls
and attribute accesses. basedpython infers an unannotated return, so a decorator reaches this state
by saying `Any` outright, or by coming from code the checker cannot read:

```py
from collections.abc import Callable
from typing import Any


def untyped_decorator(function: Callable[..., object]) -> Any:
    return function


# error: "Decorator returns `Any`"
@untyped_decorator
def stringify(value: int) -> str:
    return str(value)


# No type error is reported, even though `stringify` expects an integer.
stringify("not an integer")
```

This rule identifies the point where a decorator erases useful type information, before that
imprecision spreads to every use of the decorated function. It can be especially useful in cases
where the decorator is defined in a third-party library. Whereas linter rules such as
[`ANN201`][ann201] and [`ANN202`][ann202] can complain about missing annotations in your first-party
code, they cannot identify instances where unsound types leak into your code due to missing type
annotations in third-party code installed into `site-packages`.

**Examples**


`third_party_library.py`:

```py
from collections.abc import Callable
from typing import Any


def untyped_decorator(function: Callable[..., object]) -> Any:
    return function
```

`first_party.py`:

```py
from third_party_library import untyped_decorator


# error: "Decorator returns `Any`"
@untyped_decorator
def greet(name: str) -> str:
    return f"Hello, {name}!"
```

If making a PR to the third-party library to improve their annotations is not possible, fixes for
this diagnostic could include writing your own decorator or introducing a type-safe wrapper:

```py
from collections.abc import Callable
from typing import TypeVar

from third_party_library import untyped_decorator


FunctionT = TypeVar("FunctionT", bound=Callable[..., object])


def typed_wrapper(f: FunctionT) -> FunctionT:
    decorated = untyped_decorator(f)
    assert decorated is f
    return decorated


@typed_wrapper
def greet(name: str) -> str:
    return f"Hello, {name}!"
```

**Default level**


This rule is disabled by default. It is intended for advanced users wanting additional soundness
checks from their type checker, not for users who have just started to use type checkers on their
Python code.

[ann201]: https://docs.astral.sh/ruff/rules/missing-return-annotation-for-public-function/
[ann202]: https://docs.astral.sh/ruff/rules/missing-return-annotation-for-private-function/
[dynamic type]: https://typing.python.org/en/latest/spec/glossary.html#term-dynamic-type

## `erased-cast-argument`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.61">0.0.61</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22erased-cast-argument%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4184" target="_blank">View source</a>
</small>


**What it does**

Checks for a basedpython `cast` / `cast?` whose target type carries type
arguments that are erased at runtime, or a template pattern no runtime
check can test.

**Why is this bad?**

A checked cast validates its value with `isinstance`, which can only test
a class — a builtin container erases its type arguments, so `list[int]`
is checkable only as `list`. The cast still narrows the static type to
`list[int]`, but nothing verifies the `int` claim at runtime, which is
exactly the assumption a checked cast exists to rule out.

This only fires where the claim really is assumed. A *user* generic
carries `__orig_class__`, so `A[int]` is checked in full. A value typed by
a *reified* type parameter carries the answer in a runtime cell, so
casting `list[T]` to `list[int]` compares `T == int` exactly. A *protocol*
is checked structurally against the value's reified annotations — data
members against class annotations, method members against
parameter/return annotations. Only a protocol member whose specialized
type has no runtime spelling (a callable attribute) leaves the cast with
no runtime residue, so the whole cast — not just its arguments — is left
unchecked.

A template literal type is checked with a regular expression. A hole that
no regular expression spells, a `LiteralRange` or a `Character`, leaves
only the `str` to check, and the pattern is assumed.

**Example**


```by
from typing import Protocol
from collections.abc import Callable
from basedpython_extensions import LiteralRange

def f(x: object):
    a = x cast! list[int]   # warning: only `list` is checked
    b = x cast! list        # ok — no argument claimed

class A[T]:
    init(self, t: T)

def g(x: object):
    a = x cast! A[int]      # ok — checked in full via `__orig_class__`

def r[T](data: list[T]):
    a = data cast! list[int]  # ok — the reified `T` cell decides it

class HasCb[T](Protocol):
    cb: Callable[[T], T]

def h(x: object):
    a = x cast! HasCb[int]  # warning: a callable member has no runtime check

def t(x: object):
    a = x cast! f"id{int}"                  # ok — checked with a regular expression
    b = x cast! f"id{LiteralRange[0, 10]}"  # warning: only `str` is checked
```

## `erased-type-check`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.3">0.0.1-alpha.3</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22erased-type-check%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4880" target="_blank">View source</a>
</small>


**What it does**

Checks for parametric type tests (`x is P[int]`) that have no sound
runtime residue — against a protocol, or against a class the runtime
refuses to subscript.

**Why is this bad?**

A parametric `is` test is answered from static types wherever possible
(Rust-style). When it cannot be — the value's type is dynamic or a mixed
union — the last resort is a runtime probe that unwinds the value's
`__orig_class__` and its class's generic bases across the mro. A protocol
has nothing to unwind: an instance's `__orig_class__` names its concrete
class, never the protocol, and a structural `isinstance` check sees no
type arguments (and raises outright unless the protocol is
`@runtime_checkable`). So the test can never confirm the specialization.

The probe also has to name the target specialization at runtime, and a
class can be generic to a type checker well before the runtime lets you
subscript it: `array.array` only grew a `__class_getitem__` in 3.12, and
`memoryview` in 3.14. Below those versions, evaluating the probe's target
raises `TypeError` instead of answering the test.

**Example**


```by
from typing import Protocol
class P[T](Protocol):
    def get(self) -> T: ...

def f(x):
    return x is P[int]  # error: a protocol records no specialization
```

```by
# on a target below python 3.12
import array

def g(x):
    return x is array.array[int]  # error: not subscriptable at runtime
```

Reify the type parameter (so the test compares the reified cell), or test
against a concrete class that fixes the arguments (a user generic, or a
subclass whose `__orig_bases__` records the specialization):

```by
def f[T](x: T):
    return x is list[int]  # ok — compares the reified `T`

class A[T]: ...
def g(x):
    return x is A[int]     # ok — unwinds `x`'s mro
```

A target that isn't subscriptable at runtime still has a bare-class test:

```by
import array

def h(x):
    return x is array.array  # ok — an ordinary `isinstance`
```

## `escape-character-in-forward-annotation`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22escape-character-in-forward-annotation%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fstring_annotation.rs#L41" target="_blank">View source</a>
</small>


**What it does**


Checks for forward annotations that contain escape characters.

**Why is this bad?**


Static analysis tools like ty can't analyze type annotations that contain escape characters.

**Example**


```python
def foo() -> "intt\b": ...  # error
```

## `escaping-local`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22escaping-local%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2436" target="_blank">View source</a>
</small>


**What it does**

Checks for a basedpython `local` parameter whose value escapes the call it
is bound in — returned to the caller, stored on a parameter-rooted object,
assigned to a `global` / `nonlocal` binding, or passed on to a parameter
that is not itself a borrow.

A callable type may declare its own parameters `local` too
(`(local int) -> None`), which puts the same constraint on the trailing
lambda block filling it: the block's implicit `it` is borrowed from the
call.

**Why is this bad?**

A `local` parameter is borrowed only for the duration of the call. Letting
its value outlive the call defeats the borrow: the caller may release the
underlying resource, leaving a dangling reference behind.

**Example**


```by
_saved: object

def f(local fn: () -> None):
    global _saved
    _saved = fn  # error: `fn` is local and cannot escape the call
```

## `escaping-loop-variable`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22escaping-loop-variable%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3831" target="_blank">View source</a>
</small>


**What it does**

Checks for a trailing-lambda block inside a loop that captures a loop
variable while its callee's callback parameter is **not** a borrow
(`local` / `once`).

**Why is this bad?**

A trailing-lambda block lowers to a closure that captures the loop variable
by reference. If the callee is a borrow (`local` / `once`), it runs the
block synchronously — the variable still holds this iteration's value. But
a non-borrow callee may store the block and call it after the loop has
advanced, at which point every deferred call sees the loop variable's final
value — the classic late-binding trap.

This is the type-aware complement to ruff's syntactic `B023`, which cannot
resolve the callee's marker. An opaque callee (not a resolvable function or
bound method) is left alone.

**Example**


```by
def defer(fn: () -> None):  # not a borrow — may keep `fn`
    _saved.append(fn)

for x in [1, 2, 3]:
    defer:
        print(x)  # error: captures loop variable `x`
```

## `experimental-syntax`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.50">0.0.50</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22experimental-syntax%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L421" target="_blank">View source</a>
</small>


**What it does**


Checks for experimental syntax that is not part of the Python typing specification.

**Why is this bad?**


Experimental syntax is specific to ty. It may be rejected by other type checkers and may never be
standardized, or be subject to breaking changes. There are also tools and libraries that inspect
and/or evaluate type annotations at runtime, including stringized annotations (e.g. Pydantic,
typeguard or beartype). Using experimental syntax may lead to runtime errors in this context.

If you need Python to evaluate these annotations, install
[`ty-extensions`](https://pypi.org/project/ty-extensions/) and use `Intersection[A, B]` and `Not[A]`
from `ty_extensions` instead of `A & B` and `~A`.

Conversely, if you are only using ty as your type checker, and if you are not relying on runtime
inspection of type annotations, you can safely ignore this rule.

**Examples**


```toml
[environment]
python-version = "3.14"
```

```python
class A: ...


class B: ...


def f(value: A & B) -> None: ...  # error: [experimental-syntax]
def g(value: ~A) -> None: ...  # error: [experimental-syntax]
```

## `final-on-non-method`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.20">0.0.20</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22final-on-non-method%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5012" target="_blank">View source</a>
</small>


**What it does**


Checks for `@final` decorators applied to non-method functions.

**Why is this bad?**


The `@final` decorator is only meaningful on methods and classes. Applying it to a module-level
function or a nested function has no effect and is likely a mistake.

**Example**


```python
from typing import final


# @final is not allowed on non-method functions
@final  # error
def my_function() -> int:
    return 0
```

## `final-on-variable`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.40">0.0.40</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22final-on-variable%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5021" target="_blank">View source</a>
</small>


**What it does**

Checks for the basedpython `final` modifier applied to a bare variable
assignment outside of a class body, e.g. `final a = 1`.

**Why is this bad?**

`final` is a class/method modifier. On a bare assignment it lowers to a
plain assignment and makes the variable no more final than before, so it
is almost certainly a mistake. A final variable is declared with `let`,
which lowers to `Final`.

`final override` is a legitimate assignment marker and is not flagged.

**Example**


```by
# Error: `final` on a variable has no effect
final a = 1

# Correct: `let` declares a final variable
let a = 1
```

## `final-without-value`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.15">0.0.15</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22final-without-value%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5051" target="_blank">View source</a>
</small>


**What it does**


Checks for `Final` symbols that are declared without a value and are never assigned a value in their
scope.

**Why is this bad?**


A `Final` symbol must be initialized with a value at the time of declaration or in a subsequent
assignment. At module or function scope, the assignment must occur in the same scope. In a class
body, the assignment may occur in `__init__`. Protocol members are declarations of an interface and
do not require a value. `Final` declarations in stub files can also omit the value.

**Examples**


```python
from typing import Final

# `Final` symbol without a value
MY_CONSTANT: Final[int]  # error

# OK: `Final` symbol with a value
INITIALIZED_CONSTANT: Final[int] = 1
```

## `fixture-scope-mismatch`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.6">0.0.6</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22fixture-scope-mismatch%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3115" target="_blank">View source</a>
</small>


**What it does**

Checks for a pytest fixture that requests a fixture of a narrower scope than its own, such
as a `session` fixture requesting a `function` one. The request is looked up as pytest
looks it up for every test that may use the fixture, so a fixture that overrides the one
the declaration sees counts for the tests that see the override, and every fixture the
request may resolve to has to be narrower.

A scope is read only where it is written as one string literal, or as a value whose type
is one. A scope a callable decides is not known until pytest registers the fixture. A
fixture that a `parametrize` mark passes a parameter indirectly is set up with the mark's
scope instead, which may be narrower, and is not checked, and neither is a fixture of a
module that is neither a test module nor a `conftest.py`, whose tests may be anywhere.

A fixture no test uses is checked too, as a function nothing calls is: it fails whenever a
test comes to use it.

**Why is this bad?**

A fixture is set up once for its whole scope, so it cannot use a value that pytest makes
afresh for a narrower one. pytest fails every test that uses the fixture with a
`ScopeMismatch` as it sets the fixture up.

**Example**


```py
import pytest

@pytest.fixture
def user() -> str:
    return "alice"

@pytest.fixture(scope="session")
def database(user: str) -> None:  # error: [fixture-scope-mismatch]
    ...
```

## `implicit-declaration`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.72">0.0.72</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22implicit-declaration%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L768" target="_blank">View source</a>
</small>


**What it does**


Checks for a variable that a basedpython file assigns without ever declaring it.

**Why is this bad?**


Python introduces a variable by assigning to it, so a typo makes a new variable rather than an
error, and reading a statement tells you nothing about whether the name is new or one you have seen
before.

basedpython has a keyword for each: `let` for a binding that never changes, and `var` for one that
does. With this rule on, every variable a scope binds has to be declared once with one of them, and
every later assignment is visibly a re-assignment.

This rule is off by default, because a file written without the keywords is valid basedpython.

**Examples**


Every assignment to a name the scope never declares is reported, so a variable introduced this way
is reported wherever it is written:

`undeclared.by`:

```by
count = 0  # error: [implicit-declaration]
count = count + 1  # error: [implicit-declaration]
```

Declaring it once answers all of them:

`declared.by`:

```by
var count = 0
count = count + 1
```

An assignment to something other than a plain name — an attribute, a subscript, an item of an
unpacking — is not a declaration, and is never reported.

## `implicit-object-repr`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.68">0.0.68</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22implicit-object-repr%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5872" target="_blank">View source</a>
</small>


**What it does**

Checks for a value rendered as text when its class says nothing about
how it should look.

**Why is this bad?**

A class that defines nothing the site can use falls back to the
interpreter's own default, which prints the class name and the address
the object happens to sit at — `<__main__.A object at 0x102bcc6a0>`.
That is never what the message was meant to say, and the address makes
the output differ on every run.

Which dunders count depends on what the site asks for, because the
fallbacks run one way only: `object.__str__` calls `__repr__`, and
`object.__format__` calls `str`, but nothing falls back to `__str__`.

- `repr(x)`, `ascii(x)`, `f"{x!r}"` — only `__repr__`
- `str(x)`, `print(x)`, `f"{x!s}"` — `__str__` or `__repr__`
- `format(x)`, `f"{x}"` — `__format__`, `__str__` or `__repr__`

Only a class written in source is judged. A stub leaves these dunders
out whether or not the runtime class has them — `int` declares none of
the three and still prints as a number — so a class that comes from a
stub, or that inherits from one, is not reported. The exception is a
stub named in `analysis.implicit-object-repr-report-types`, which
defaults to `types.FunctionType` and `builtins.type`: printing a bare
function or class object is the same mistake, and neither stub is
hiding a rendering.

**Options**

- `analysis.implicit-object-repr-exempt-types`
- `analysis.implicit-object-repr-report-types`

**Examples**

```python
class Point:
    def __init__(self, x: int):
        self.x = x

print(Point(1))    # warning: prints `<__main__.Point object at 0x...>`
f"at {Point(1)}"   # warning

class Spoken:
    def __str__(self) -> str:
        return "Spoken()"

print(Spoken())    # ok
repr(Spoken())     # warning: `__str__` is not what `repr` asks for

class Labelled:
    def __repr__(self) -> str:
        return "Labelled()"

print(Labelled())  # ok — `str` falls back to `__repr__`
repr(Labelled())   # ok

def helper() -> None: ...

print(helper)      # warning: prints `<function helper at 0x...>`
print(Labelled)    # warning: prints `<class '__main__.Labelled'>`
```

<a id="implicit-concatenated-string-type-annotation"></a>

## `implicit-string-concatenation-in-annotation`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22implicit-string-concatenation-in-annotation%22+OR+%22implicit-concatenated-string-type-annotation%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fstring_annotation.rs#L23" target="_blank">View source</a>
</small>


**What it does**


Checks for [type expressions][type expression] written as two or more adjacent string literals.

**Why is this bad?**


ty can't resolve a string annotation when a [type expression] spans multiple string literals.

**Examples**


<!-- fmt:off -->

```python
from typing import Literal

def test() -> "Literal[" "5" "]":  # error
    return 5
```

<!-- fmt:on -->

Use instead:

```python
from typing import Literal


def test() -> "Literal[5]":
    return 5
```

Note that this rule is only applied to [type expressions][type expression] in annotations. Regions
in type annotations that are interpreted as _value_ expressions -- for example, the second argument
to `Annotated[]` -- are not reported by this rule:

<!-- fmt:off -->

```python
from typing import Annotated

# the first argument to `Annotated[]` is interpreted as a type expression, so is reported
count: Annotated["in" "t", "item count"]  # error

# all remaining arguments to `Annotated[]` are interpreted as value expressions, so are not reported
total: Annotated[int, "item " "count"]  # ok
```

<!-- fmt:on -->

**Rule history**


- v0.0.102: Renamed from [`implicit-concatenated-string-type-annotation`](#implicit-concatenated-string-type-annotation).

    [`implicit-concatenated-string-type-annotation`](#implicit-concatenated-string-type-annotation) remains as a compatibility alias for this rule.

[type expression]: https://typing.python.org/en/latest/spec/annotations.html#type-and-annotation-expressions

<a id="unresolved-import"></a>

## `import-not-found`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22import-not-found%22+OR+%22unresolved-import%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5381" target="_blank">View source</a>
</small>


**What it does**


Checks for imports where ty cannot resolve the module.

**Why is this bad?**


Importing a missing module raises `ModuleNotFoundError` at runtime.

These diagnostics can often be caused due to ty's Python environment or search paths being
configured incorrectly. See the
[import troubleshooting FAQ](https://docs.astral.sh/ty/reference/typing-faq/#why-cant-ty-resolve-my-imports)
for more details.

**Examples**


```python
# ModuleNotFoundError: No module named 'mathh'
import mathh  # error
```

**Rule history**


- v0.0.97: Renamed from [`unresolved-import`](#unresolved-import).

    [`unresolved-import`](#unresolved-import) remains as a compatibility alias for this rule.

- v0.0.105: [`missing-module-member`](#missing-module-member) was split into a separate rule.

## `inaccessible-member`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.80">0.0.80</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22inaccessible-member%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1610" target="_blank">View source</a>
</small>


**What it does**

Checks for reads and writes of a `private` or `protected` class member
from outside the code allowed to reach it, and for a module's `private`
symbol reached as an attribute of the module from another one.

**Why is this bad?**

A visibility keyword draws a boundary around a member: `private` says only
the declaring class's own body may use it, and `protected` extends that to
a subclass's body. Reaching past the boundary defeats the point of drawing
it, and the member may be renamed or removed without notice.

It is also very likely to fail at runtime. The lowering spells the
visibility in the member's name, and for `private` that name is one python
mangles: an access written outside the class names a different attribute,
or none at all.

**Example**


```by
class Account:
    init(private let balance: int)

def audit(account: Account) -> int:
    return account.balance  # error: `balance` is private to `Account`
```

<a id="invalid-attribute-override"></a>

## `incompatible-attribute-override`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.33">0.0.33</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22incompatible-attribute-override%22+OR+%22invalid-attribute-override%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5547" target="_blank">View source</a>
</small>


**What it does**


Detects attribute overrides that change whether an inherited attribute is a class variable or an
instance variable, expose an incompatible value type, or make a writable attribute read-only.

Narrowing a mutable attribute's type is checked separately by the [`incompatible-mutable-override`](#incompatible-mutable-override)
rule. Overrides involving properties are checked by [`incompatible-property-override`](#incompatible-property-override).

**Why is this bad?**


Pure class variables and instance variables have different access and assignment behavior.
Overriding one with the other violates the
[Liskov Substitution Principle][liskov-substitution-principle] ("LSP"), because code that is valid
for the superclass may no longer be valid for the subclass.

**Example**


```python
from typing import ClassVar, Final


class Base:
    instance_attr: int
    class_attr: ClassVar[int]
    name: str
    count: int


class Sub(Base):
    instance_attr: ClassVar[int]  # error: [incompatible-attribute-override]
    class_attr: int  # error: [incompatible-attribute-override]
    name: bytes  # error: [incompatible-attribute-override]
    count: Final[int] = 0  # error: [incompatible-attribute-override]
```

Code that reads `Base.name` on an instance expects a string. Code that accepts a `Base` can also
assign to `count`; making it final in the subclass removes that operation.

**Rule history**


- v0.0.100: Renamed from [`invalid-attribute-override`](#invalid-attribute-override).

    [`invalid-attribute-override`](#invalid-attribute-override) remains as a compatibility alias for this rule.

[liskov-substitution-principle]: https://en.wikipedia.org/wiki/Liskov_substitution_principle

## `incompatible-constructor-override`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22incompatible-constructor-override%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5583" target="_blank">View source</a>
</small>


**What it does**

Checks for a subclass whose constructor doesn't accept every call the constructor of a
`@required_init` ancestor accepts.

**Why is this bad?**

A constructor is otherwise free to change in a subclass, which leaves every call that
builds through a class it can't name statically unsound: `t(...)` for a `t: type[A]`,
`type(a)(...)`, `cls(...)` in a classmethod, and `dataclasses.replace(a, ...)`, which
builds a `type(a)`. `@required_init` (the `required` keyword on an `init(...)` in a
basedpython file) promises those calls are safe, so a subclass that takes less breaks
the promise.

A subclass may take more: a wider type for a parameter, or a new parameter with a
default. It may not narrow a parameter, require a new one, or drop one.

**Example**


```python
from dataclasses import dataclass, replace
from basedpython_extensions import required_init

@required_init
@dataclass(frozen=True)
class A:
    a: int

@dataclass(frozen=True)
class B(A):  # error: `B` can't be built with `A`'s arguments
    a: bool

def bump(a: A) -> A:
    return replace(a, a=a.a + 1)  # would build a `B` holding an `int`
```

<a id="invalid-method-override"></a>

## `incompatible-method-override`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.20">0.0.1-alpha.20</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22incompatible-method-override%22+OR+%22invalid-method-override%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5574" target="_blank">View source</a>
</small>


**What it does**


Detects method overrides that violate the
[Liskov Substitution Principle][liskov-substitution-principle] ("LSP").

The LSP states that an instance of a subtype should be substitutable for an instance of its
supertype. Applied to Python, this means:

1. All argument combinations a superclass method accepts must also be accepted by an overriding
    subclass method.
1. The return type of an overriding subclass method must be a subtype of the return type of the
    superclass method.

An otherwise compatible override that renames a positional-or-keyword parameter or makes it
positional-only can trigger [`lost-keyword-for-regular-parameter`](#lost-keyword-for-regular-parameter).

**Why is this bad?**


Violating the Liskov Substitution Principle will lead to many of ty's assumptions and inferences
being incorrect, which will mean that it will fail to catch many possible type errors in your code.

**Example**


```python
class Super:
    def method(self, x) -> int:
        return 42


class Sub(Super):
    # Liskov violation: `str` is not a subtype of `int`,
    # but the supertype method promises to return an `int`.
    def method(self, x) -> str:  # error: [incompatible-method-override]
        return "foo"


def accepts_super(s: Super) -> int:
    return s.method(x=42)


# The result of this call is a string, but ty will infer it to be an `int`
# due to the violation of the Liskov Substitution Principle.
accepts_super(Sub())
```

**Common issues**


**Why does ty complain about my `__eq__` method?**


`__eq__` and `__ne__` methods in Python are generally expected to accept arbitrary objects as their
second argument, for example:

```python
class A:
    x: int

    def __eq__(self, other: object) -> bool:
        # gracefully handle an object of an unexpected type
        # without raising an exception
        if not isinstance(other, A):
            return False
        return self.x == other.x
```

If `A.__eq__` here were annotated as only accepting `A` instances for its second argument, it would
imply that you wouldn't be able to use `==` between instances of `A` and instances of unrelated
classes without an exception possibly being raised. While some classes in Python do indeed behave
this way, the strongly held convention is that it should be avoided wherever possible. As part of
this check, therefore, ty enforces that `__eq__` and `__ne__` methods accept `object` as their
second argument.

**Why does ty disagree with Ruff about how to write my method?**


Ruff has several rules that will encourage you to rename a parameter, or change its type signature,
if it thinks you're falling into a certain anti-pattern. For example, Ruff's
[`ARG002`](https://docs.astral.sh/ruff/rules/unused-method-parameter/) rule recommends that an
unused parameter should either be removed or renamed to start with `_`. Renaming the parameter in an
override can trigger [`lost-keyword-for-regular-parameter`](#lost-keyword-for-regular-parameter) if the base method accepts it by keyword.
Removing the parameter can trigger [`incompatible-method-override`](#incompatible-method-override) if the override no longer accepts
a call allowed by the base method.

This can usually be resolved by adding [`@typing.override`][override] to your method definition.
Ruff knows that a method decorated with `@typing.override` is intended to override a method by the
same name on a superclass, and avoids reporting rules like `ARG002` for such methods; it knows that
the changes recommended by `ARG002` would violate the Liskov Substitution Principle.

Correct use of `@override` is enforced by ty's [`invalid-explicit-override`](#invalid-explicit-override) rule.

**Rule history**


- v0.0.100: ty used to have a rule called [`invalid-method-override`](#invalid-method-override) that covered both
    [`incompatible-method-override`](#incompatible-method-override) and [`lost-keyword-for-regular-parameter`](#lost-keyword-for-regular-parameter).

    The old [`invalid-method-override`](#invalid-method-override) name is now an alias for [`incompatible-method-override`](#incompatible-method-override) only. If
    you previously had any configuration for [`invalid-method-override`](#invalid-method-override) specifically, you should go
    through [`lost-keyword-for-regular-parameter`](#lost-keyword-for-regular-parameter) to see if you want to configure it in the same way.

[liskov-substitution-principle]: https://en.wikipedia.org/wiki/Liskov_substitution_principle
[override]: https://docs.python.org/3/library/typing.html#typing.override

<a id="invalid-mutable-override"></a>

## `incompatible-mutable-override`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.81">0.0.81</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22incompatible-mutable-override%22+OR+%22invalid-mutable-override%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5565" target="_blank">View source</a>
</small>


**What it does**


Detects overrides that narrow the type of a writable attribute.

**Why is this bad?**


A subclass must accept every write allowed by the superclass. Narrowing a mutable attribute's type
allows code using the superclass interface to invalidate the subclass's attribute type.

**Example**


```python
class Base:
    value: int


class Child(Base):
    value: bool  # error: [incompatible-mutable-override]


def reset(obj: Base) -> None:
    obj.value = 42


reset(Child())  # The value is no longer a bool.
```

Use the same annotation in both classes, or expose a read-only property if callers do not need to
write the attribute.

**Rule history**


- v0.0.100: Renamed from [`invalid-mutable-override`](#invalid-mutable-override).

    [`invalid-mutable-override`](#invalid-mutable-override) remains as a compatibility alias for this rule.

<a id="invalid-property-type-override"></a>

## `incompatible-property-override`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.81">0.0.81</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22incompatible-property-override%22+OR+%22invalid-property-type-override%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5556" target="_blank">View source</a>
</small>


**What it does**


Detects overrides that change the readable type of an inherited property incompatibly, restrict the
values accepted by its setter, or remove a required write operation.

**Why is this bad?**


Code using the superclass interface must continue to work on subclass instances. A getter can return
a more specific type, but a setter must accept every value accepted by the superclass. A writable
attribute cannot be replaced by a read-only property.

**Example**


```python
class Base:
    @property
    def value(self) -> int:
        return 0


class Child(Base):
    @property
    def value(self) -> str:  # error: [incompatible-property-override]
        return ""
```

An override returning `bool` would be valid because `bool` is a subtype of `int`.

**Rule history**


- v0.0.100: Renamed from [`invalid-property-type-override`](#invalid-property-type-override).

    [`invalid-property-type-override`](#invalid-property-type-override) remains as a compatibility alias for this rule.

## `incompatible-stub-attribute`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.3">0.0.3</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22incompatible-stub-attribute%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3543" target="_blank">View source</a>
</small>


**What it does**

Checks that a module variable or class attribute annotated in a module described by a stub
has the type the stub declares for it.

**Why is this bad?**

Importers are typed by the stub: they read the stub's type from the variable and may
assign it values of that type. A variable declared with another type holds values the
importers were not told about, or is handed values the module does not expect.

A variable the module leaves unannotated is declared by the stub, so its assignments are
checked as any declared variable's are.

**Example**


```pyi
# m.pyi
x: int
```

```python
# m.py
x: str = ""  # error: `str` is not the stub's `int`
```

## `incompatible-stub-bases`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.3">0.0.3</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22incompatible-stub-bases%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3575" target="_blank">View source</a>
</small>


**What it does**

Checks that a class a stub declares inherits from every class the stub lists as a base.

**Why is this bad?**

Importers are typed by the stub, so an instance of the class is accepted wherever one of
the stub's bases is, and `isinstance` against a base is taken to be true. A class that does
not inherit from it fails both at runtime.

Protocol bases are structural and are not checked, and nor is a base the stub defines for
itself with no runtime class to compare against, or a class with a decorator, which may
replace it with a class of other bases.

**Example**


```pyi
# m.pyi
class E(ValueError): ...
```

```python
# m.py
class E(Exception): ...  # error: `E` does not inherit from `ValueError`
```

## `incompatible-stub-signature`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.3">0.0.3</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22incompatible-stub-signature%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3504" target="_blank">View source</a>
</small>


**What it does**

Checks that a function a stub declares accepts every call the stub accepts and returns what
the stub says it returns: each parameter the stub declares can be passed as the stub
declares it (by position, by keyword, or left out where the stub gives it a default), every
parameter the stub does not declare can be left out, a parameter annotation accepts what
the stub's does, and a return annotation promises no more than the stub's.

A function the stub overloads is held to every overload in the code that runs, as the
implementation of overloads is.

**Why is this bad?**

Importers are typed by the stub, so a call the stub accepts is one they may make. A
function that cannot take it fails at runtime, and a return value of another type reaches
code that was checked against the stub's.

A parameter or return type the function leaves unannotated takes the stub's, so only the
annotations the function writes can disagree with it.

**Example**


```pyi
# m.pyi
def f(a: int, b: str = ...) -> int: ...
```

```python
# m.py
def f(a: str, b) -> object:  # error: three times
    ...
```

## `inconsistent-fixture-type`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.7">0.0.7</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22inconsistent-fixture-type%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2705" target="_blank">View source</a>
</small>


**What it does**

Checks what pytest passes the parameters of a test, and of every fixture it sets up for
the test, wherever it runs the test, against the types the bodies were typed with.

A test's or a fixture's body is typed with what the place it is written in gives it: its
module, the classes it is defined in, the `conftest.py` files above it and the plugins.
pytest runs the test again under every class that inherits it and in every module that
imports it, and there a fixture of a subclass, of the importing module or of a
`parametrize` mark there may pass a parameter something else. Each such test pytest runs
is replayed as pytest sets it up, in the order it requests the fixtures, so a fixture
asking for the name it overrides is passed the fixture it overrides, and a name a
`parametrize` mark passes directly is passed its values in every fixture that asks for it.

What the place a body is written in already gives it is checked by [`invalid-fixture-type`](#invalid-fixture-type).

**Why is this bad?**

The body was checked against a type the parameter does not have where pytest runs it, so
errors in it are hidden there.

**Example**


```py
import pytest

class TestBase:
    @pytest.fixture
    def backend(self) -> int:
        return 1

    def test_roundtrip(self, backend):  # typed with `int`
        ...

class TestStr(TestBase):  # error: `test_roundtrip` is passed a `str` here
    @pytest.fixture
    def backend(self) -> str:
        return ""
```

## `inconsistent-mro`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22inconsistent-mro%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L612" target="_blank">View source</a>
</small>


**What it does**


Checks for classes with an inconsistent [method resolution order] (MRO).

**Why is this bad?**


Classes with an inconsistent MRO will raise a `TypeError` at runtime.

**Examples**


```python
class A: ...


class B(A): ...


# TypeError: Cannot create a consistent method resolution order
class C(A, B): ...  # error
```

[method resolution order]: https://docs.python.org/3/glossary.html#term-method-resolution-order

## `inconsistent-overload-decorator`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.100">0.0.100</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22inconsistent-overload-decorator%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L6133" target="_blank">View source</a>
</small>


**What it does**


Checks for inconsistent use of decorators on overloaded methods. If one definition uses
`@staticmethod` or `@classmethod`, every overload and the implementation, if present, must use the
same decorator.

**Why is this bad?**


Python's runtime doesn't know about overloads, but it does have a different binding behavior for
instance methods, class methods and staticmethods. Overloads therefore need to be consistent about
their use of `@staticmethod` and `@classmethod` decorators.

**Example**


```pyi
from typing import overload

class Reader:
    @staticmethod
    @overload
    def read() -> str: ...
    @overload
    def read(self, size: int) -> str: ...  # error
```

If `read` is an instance method, remove `@staticmethod` and add `self` to the first overload. Both
overloads then account for the implicit `self` in `reader.read()` and `reader.read(10)`.

**References**


- [Typing specification: Invalid overload definitions](https://typing.python.org/en/latest/spec/overload.html#invalid-overload-definitions)

## `inconsistent-overload-implementation`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.100">0.0.100</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22inconsistent-overload-implementation%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L6124" target="_blank">View source</a>
</small>


**What it does**


Checks for overload implementations that are incompatible with one or more overloads.

After decorators are applied, the implementation must accept every call allowed by the overloads.
Each overload's return type must be assignable to the implementation's return type.

**Why is this bad?**


Callers rely on the overloads to know which arguments they can pass and what type to expect in
return.

**Examples**


**Incompatible parameters**


```py
from typing import overload


@overload
def read() -> str: ...  # error
@overload
def read(size: int) -> str: ...
def read(size: int) -> str:
    return "x" * size
```

The first overload allows `read()`. At runtime, that call raises `TypeError` because the
implementation requires a `size` argument.

**Incompatible return type**


```py
from typing import overload


@overload
def double(value: int) -> int: ...  # error
@overload
def double(value: str) -> str: ...
def double(value: int | str) -> str:
    return str(value) * 2
```

The first overload promises an `int`, but `double(3)` returns the string `"33"`.

**A decorator makes the implementation uncallable**


```py
from collections.abc import Callable
from typing import overload

handlers: list[Callable[..., str]] = []


def register(func: Callable[..., str]) -> None:
    handlers.append(func)


@overload
def greet() -> str: ...
@overload
def greet(name: str) -> str: ...
@register
def greet(name: str = "world") -> str:  # error
    return f"Hello, {name}!"
```

`register` returns `None`, so `@register` leaves `greet` bound to `None`. Calling `greet()` raises
`TypeError`.

**Implementation default an overload's default doesn't describe**


A call matching an overload that leaves an argument out is solved from the overload's default, but
the implementation runs with its own.

```py
from typing import TypeVar, overload

T = TypeVar("T")


@overload
def foo(x: T = 1) -> T: ...  # error
@overload
def foo(x: int, y: int) -> int: ...
def foo(x: object = "a", y: int = 0) -> object:
    return x
```

**References**


- [Typing specification: Implementation consistency](https://typing.python.org/en/latest/spec/overload.html#implementation-consistency)

## `index-out-of-bounds`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22index-out-of-bounds%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L621" target="_blank">View source</a>
</small>


**What it does**


Checks for attempts to use an out of bounds index to get an item from a container.

**Why is this bad?**


Using an out of bounds index will raise an `IndexError` at runtime.

**Examples**


```python
t = (0, 1, 2)
# IndexError: tuple index out of range
t[3]  # error
```

## `ineffective-final`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.33">0.0.1-alpha.33</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22ineffective-final%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5003" target="_blank">View source</a>
</small>


**What it does**


Checks for calls to `final()` that type checkers cannot interpret.

**Why is this bad?**


The `final()` function is designed to be used as a decorator. When called directly as a function
(e.g., `final(type(...))`), type checkers will not understand the application of `final` and will
not prevent subclassing.

**Example**


```python
from typing import final

# Incorrect: type checkers will not prevent subclassing
MyClass = final(type("MyClass", (), {}))  # error


# Correct: use `final` as a decorator
@final
class MyClass: ...
```

## `ineffective-private`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.79">0.0.79</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22ineffective-private%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1478" target="_blank">View source</a>
</small>


**What it does**

Checks for the `private` modifier on a class member whose name it cannot
hide.

**Why is this bad?**

`private` hides a class member by renaming it so python's name-mangling
applies, and python mangles only a name with at most one trailing
underscore. A dunder is therefore left with the name it was written
with, and the modifier does nothing — which is worse than an error,
because the declaration reads as though the member were hidden.

`init` is the exception. It is the one dunder `private` says something
about, and it is enforced at the construction site rather than by hiding
a name: see [[`private-constructor`](#private-constructor)](private-constructor.md).

**Example**


```by
class Point:
    private def __repr__(self) -> str:  # error: `private` does nothing here
        return "Point()"
```

## `instance-layout-conflict`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.12">0.0.1-alpha.12</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22instance-layout-conflict%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L566" target="_blank">View source</a>
</small>


**What it does**


Checks for classes definitions which will fail at runtime due to "instance memory layout conflicts".

This error is usually caused by attempting to combine multiple classes that define non-empty
`__slots__` in a class's [Method Resolution Order][method-resolution-order] (MRO), or by attempting
to combine multiple builtin classes in a class's MRO.

**Why is this bad?**


Inheriting from bases with conflicting instance memory layouts will lead to a `TypeError` at
runtime.

An instance memory layout conflict occurs when CPython cannot determine the memory layout instances
of a class should have, because the instance memory layout of one of its bases conflicts with the
instance memory layout of one or more of its other bases.

For example, if a Python class defines non-empty `__slots__`, this will impact the memory layout of
instances of that class. Multiple inheritance from more than one different class defining non-empty
`__slots__` can cause a layout conflict:

```python
class A:
    __slots__ = ("a", "b")


class B:
    __slots__ = ("a", "b")  # Even if the values are the same


# TypeError: multiple bases have instance lay-out conflict
class C(A, B): ...  # error
```

An instance layout conflict can also be caused by attempting to use multiple inheritance with two
builtin classes, due to the way that these classes are implemented in a CPython C extension:

```python
# TypeError: multiple bases have instance lay-out conflict
class A(int, float): ...  # error
```

Note that pure-Python classes with no `__slots__`, or pure-Python classes with empty `__slots__`,
are always compatible:

```python
class A: ...


class B:
    __slots__ = ()


class C:
    __slots__ = ("a", "b")


# fine
class D(A, B, C): ...
```

Classes that define non-empty `__slots__` are examples of *disjoint bases*. If two disjoint bases
appear in a class's MRO, ty reports an instance layout conflict unless one is a subclass of the
other.

You can use `@disjoint_base` to tell ty that the same restriction applies to a class even if it has
no `__slots__`. This can be especially useful when writing stubs for C extensions whose layout
restrictions aren't otherwise apparent from the stub. For example, the stubs for `int` and `float`
both use the decorator, which is how ty detects the conflict in `class A(int, float)` above.

```python
from typing_extensions import disjoint_base


@disjoint_base
class Base1: ...


@disjoint_base
class Base2: ...


class Combined(Base1, Base2): ...  # error
```

**Known problems**


Classes whose `__slots__` values cannot be determined statically are not always considered disjoint
bases by ty. Static definitions can include string literals, fixed-length tuples, and literal lists,
sets, or dictionaries of string literals.

**Further reading**


- [CPython documentation: `__slots__`](https://docs.python.org/3/reference/datamodel.html#slots)
- [CPython documentation: Method Resolution Order](https://docs.python.org/3/glossary.html#term-method-resolution-order)
- [CPython documentation: `@typing.disjoint_base`](https://docs.python.org/3/library/typing.html#typing.disjoint_base)
- [Typing specification: `@typing.disjoint_base`](https://typing.python.org/en/latest/spec/directives.html#disjoint-base)

[method-resolution-order]: https://docs.python.org/3/glossary.html#term-method-resolution-order

## `invalid-argument-type`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-argument-type%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L657" target="_blank">View source</a>
</small>


**What it does**


Detects call arguments whose type is not assignable to the corresponding typed parameter.

**Why is this bad?**


Passing an argument of a type the function (or callable object) does not accept violates the
expectations of the function author. It may cause unexpected runtime errors within the body of the
function.

**Examples**


```python
def func(x: int): ...


func("foo")  # error: [invalid-argument-type]
```

## `invalid-assignment`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-assignment%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L797" target="_blank">View source</a>
</small>


**What it does**


Checks for assignments where the type of the value is not [assignable to] the type of the assignee.

**Why is this bad?**


Such assignments break the rules of the type system and weaken a type checker's ability to
accurately reason about your code.

**Examples**


```python
a: int = ""  # error
```

[assignable to]: https://typing.python.org/en/latest/spec/glossary.html#term-assignable

## `invalid-attribute-access`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-attribute-access%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5457" target="_blank">View source</a>
</small>


**What it does**


Checks for assignments to class variables from instances and assignments to instance-only attributes
from their class. Also checks for reads and writes of generic instance attributes through a generic
class or a specialized generic alias.

An "instance-only" variable is one which is only ever assigned to or declared when accessed via
`self` in an instance method.

A generic instance attribute has a type that depends on the class's type parameters. Specializing a
generic class does not create separate class attribute storage, so these attributes cannot be
accessed through the generic class or a specialized alias. Access through a `type[...]` receiver is
allowed because it can refer to a concrete subclass with its own class attributes.

**Why is this bad?**


Incorrect assignments break the rules of the type system and weaken a type checker's ability to
accurately reason about your code.

**Examples**


```python
from typing import ClassVar


class C:
    instance_var: int
    class_var: ClassVar[int] = 1

    def __init__(self):
        # instance variable declared in the class body
        self.instance_var = 42

        # instance-only variable not declared in the class body
        self.instance_only_var: int = 42


C.class_var = 3  # okay

C.instance_var = 56  # okay
C().instance_var = 72  # okay

C().instance_only_var = 100  # okay

# Cannot assign to class variable from instance
C().class_var = 3  # error

# Cannot assign to instance-only variable from class
C.instance_only_var = 56  # error
```

```python
from typing import Generic, TypeVar

T = TypeVar("T")


class Box(Generic[T]):
    value: T


Box[int].value = 1  # error
Box.value  # error

box = Box[int]()
box.value = 1  # okay
```

## `invalid-await`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.19">0.0.1-alpha.19</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-await%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L815" target="_blank">View source</a>
</small>


**What it does**


Checks for `await` being used with types that are not [Awaitable][awaitable-abc].

**Why is this bad?**


Such expressions will lead to `TypeError` being raised at runtime.

**Examples**


```python
import asyncio


class InvalidAwait:
    def __await__(self) -> int:
        return 5


async def main() -> None:
    await InvalidAwait()  # error: [invalid-await]
    await 42  # error: [invalid-await]


asyncio.run(main())
```

[awaitable-abc]: https://docs.python.org/3/library/collections.abc.html#collections.abc.Awaitable

## `invalid-base`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-base%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L824" target="_blank">View source</a>
</small>


**What it does**


Checks for class definitions that have bases which will lead to exceptions at runtime.

**Why is this bad?**


At runtime, a class base must either be an instance of `type` or have a valid `__mro_entries__`
method. A class base that fails both criteria will lead to `TypeError` being raised at runtime.

**Examples**


```python
class A(42): ...  # error: [invalid-base]
```

**See also**


- [`unsupported-base`](#unsupported-base) detects class bases that may succeed at runtime, but which ty cannot
    understand.

## `invalid-build-stamps`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.79">0.0.79</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-build-stamps%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2035" target="_blank">View source</a>
</small>


**What it does**

Checks that a `build:` block is one the project has asked for. Build
stamps are experimental, so a project opts in by name:

```toml
# basedpython.toml
[experimental]
build-stamps = true
```

**Why is this bad?**

The block parses and lowers whether or not the project opted in, because a
program that reads `build.GIT_SHA` has to keep working when the feature is
turned off — so nothing at the point of use says the value was never
settled. A stamp declared without a default fails the transpile, and one
with a default quietly stands for that default in an artifact that claims
to know what commit it came from.

**Example**


```by
build:  # error: `build` is an experimental feature, and is off
    GIT_SHA: str
```

## `invalid-conformance`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.5">0.0.1-alpha.5</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-conformance%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1936" target="_blank">View source</a>
</small>


**What it does**

Checks for invalid basedpython conformance declarations
(`extension str(A):`): an interface that is neither a protocol nor an
abstract class, or a requirement nothing answers.

**Why is this bad?**

A conformance states that an existing type satisfies an existing
interface, and registers a witness table so that a call through an
interface-typed receiver reaches it. Conforming to a concrete class would
mean promising its fields, which a conformance has nowhere to store; and a
requirement neither the block, a default on the interface's own extension,
nor the type itself answers is an `AttributeError` the first time anything
dispatches through the conformance.

**Example**


```by
protocol A:
    def bar(self)

extension str(A):  # error: `str` does not answer every member of `A`
    ...
```

## `invalid-context-declaration`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-context-declaration%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4656" target="_blank">View source</a>
</small>


**What it does**

Checks for `context` declarations of a `CallSite`.

**Why is this bad?**

A `context` parameter of type `CallSite` is filled with the site of the
call that passes it, never from a declaration in scope, so a declaration
of one fills nothing. A site comes only from a call: one a framework
saved is passed explicitly.

**Examples**

```by
def state(initial: int, context site: CallSite) -> int: ...

def replay(saved: CallSite):
    context let s: CallSite = saved  # error
    state(0, site=saved)             # ok — explicit
```

## `invalid-context-manager`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-context-manager%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L852" target="_blank">View source</a>
</small>


**What it does**


Checks for expressions used in `with` statements that do not implement the context manager protocol.

**Why is this bad?**


Such a statement will raise `TypeError` at runtime.

**Examples**


```python
# TypeError: 'int' object does not support the context manager protocol
with 1:  # error
    print(2)
```

## `invalid-conversion`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.39">0.0.1-alpha.39</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-conversion%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2068" target="_blank">View source</a>
</small>


**What it does**

Checks that the basedpython conversion dunders have the shape their
lowered call needs: `__from__` and `__of__` are classmethods on the target
taking one value and returning it, and `__into__` is a plain instance
method on the source taking nothing.

**Why is this bad?**

A conversion site lowers to `Target.__from__(value)` or `value.__into__()`.
A `__from__` that is not a classmethod would bind the value to its first
parameter, and an overloaded `__into__` would have nothing to dispatch on —
so a malformed dunder converts nothing, silently, wherever it was meant to.

**Example**


```by
class Fahrenheit:
    def __from__(cls, value: Celsius) -> Self:  # error: not a classmethod
        ...
```

## `invalid-dataclass`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.13">0.0.13</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-dataclass%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L548" target="_blank">View source</a>
</small>


**What it does**


Checks for invalid applications of the `@dataclass` decorator.

**Why is this bad?**


Applying `@dataclass` with incompatible arguments raises an exception while creating the class:

- `order=True` with `eq=False`
- `weakref_slot=True` with `slots=False`
- `slots=True` when the class already defines `__slots__`

Applying `@dataclass` to a class that inherits from `NamedTuple`, `TypedDict`, `Enum`, or `Protocol`
is also invalid:

- `NamedTuple` classes will raise an exception at runtime when instantiating the class.
- `Enum` classes with `@dataclass` are [explicitly not supported] at runtime.
- `Protocol` classes define interfaces and cannot be instantiated.
- `TypedDict` classes always create instances of `dict` at runtime when they are instantiated, so
    applying the `@dataclass` decorator to these classes serves no useful purpose and is likely a
    mistake.

**Examples**


```python
from dataclasses import dataclass
from typing import NamedTuple


@dataclass(order=True, eq=False)  # error: [invalid-dataclass]
class Ordered: ...


@dataclass
class Foo(NamedTuple):  # error: [invalid-dataclass]
    x: int
```

See: <https://docs.python.org/3/library/dataclasses.html#dataclasses.dataclass>

**Rule history**


- v0.0.105: [`invalid-dataclass-post-init`](#invalid-dataclass-post-init) was split into a separate rule.

[explicitly not supported]: https://docs.python.org/3/howto/enum.html#dataclass-support

<a id="dataclass-field-order"></a>

## `invalid-dataclass-field-order`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.15">0.0.15</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22invalid-dataclass-field-order%22+OR+%22dataclass-field-order%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L530" target="_blank">View source</a>
</small>


**What it does**


Checks for dataclass definitions where required positional-or-keyword fields are defined after
positional-or-keyword fields with default values.

**Why is this bad?**


In dataclasses, all positional-or-keyword fields that are "required" (do not have default values)
must be defined before any positional-or-keyword fields with default values. `@dataclass` raises
`TypeError` at runtime if the generated `__init__` would place a required positional-or-keyword
parameter after one with a default.

**Example**


```python
from dataclasses import dataclass


@dataclass
class Example:
    x: int = 1  # Positional-or-keyword field with default value
    # Required positional-or-keyword field after one with a default
    y: str  # error
```

**Use instead**


To fix this diagnostic, either reorder your dataclass fields:

```py
from dataclasses import dataclass


# Fine
@dataclass
class FixedExample:
    y: str
    x: int = 1
```

Or make all fields on your dataclass keyword-only:

```py
# Also fine
@dataclass(kw_only=True)
class FixedExample2:
    x: int = 1
    y: str
```

Or make only some fields on your dataclass keyword-only:

```py
from dataclasses import KW_ONLY


# Also fine
@dataclass
class FixedExample2:
    x: int = 1
    _: KW_ONLY
    y: str
```

**Rule history**


- v0.0.102: Renamed from [`dataclass-field-order`](#dataclass-field-order).

    [`dataclass-field-order`](#dataclass-field-order) remains as a compatibility alias for this rule.

## `invalid-dataclass-override`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.13">0.0.13</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-dataclass-override%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L539" target="_blank">View source</a>
</small>


**What it does**


Checks for dataclass definitions that have both `frozen=True` and a custom `__setattr__` or
`__delattr__` method defined.

**Why is this bad?**


Frozen dataclasses synthesize `__setattr__` and `__delattr__` methods which raise a
`FrozenInstanceError` to emulate immutability.

Overriding either of these methods raises a runtime error.

**Examples**


```python
from dataclasses import dataclass


@dataclass(frozen=True)
class A:
    def __setattr__(self, name: str, value: object) -> None: ...  # error
```

## `invalid-dataclass-post-init`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.105">0.0.105</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-dataclass-post-init%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L557" target="_blank">View source</a>
</small>


**What it does**


Checks whether a dataclass's `__post_init__` method accepts the arguments passed by the generated
`__init__` method.

**Why is this bad?**


If a dataclass defines a `__post_init__` method, its generated `__init__` method will pass every
`InitVar` field as a positional argument to the `__post_init__` method. If the number or kind of
parameters is incompatible with that call, constructing an instance raises `TypeError`. If a
parameter has an incompatible type, the method can receive a value it cannot handle.

**Example**


```python
from dataclasses import InitVar, dataclass


@dataclass
class Sample:
    count: InitVar[int]

    # `count` is declared as `int` in the field body, but declared as `str` in `__post_init__`:
    #
    # error: [invalid-dataclass-post-init]
    def __post_init__(self, count: str) -> None: ...
```

**Rule history**


- v0.0.105: Split out from [`invalid-dataclass`](#invalid-dataclass).

## `invalid-declaration`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-declaration%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L861" target="_blank">View source</a>
</small>


**What it does**


Checks for declarations where the inferred type of an existing symbol is not [assignable to] its
post-hoc declared type.

**Why is this bad?**


Such declarations break the rules of the type system and weaken a type checker's ability to
accurately reason about your code.

**Examples**


```python
a = 1
a: str  # error
```

[assignable to]: https://typing.python.org/en/latest/spec/glossary.html#term-assignable

## `invalid-decorator-def`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.82">0.0.82</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-decorator-def%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L748" target="_blank">View source</a>
</small>


**What it does**


Checks for a `decorator def` whose parameters, or whose position, leave it with no decorator to
expand into.

**Why is this bad?**


A `decorator def` is lowered to a pair of overloads and a runtime dispatcher, built from a first
parameter that receives the decorated function and options that each carry a default. A declaration
that does not have that shape has nothing to build from, and the lowering refuses it. Reported here,
the refusal arrives while the file is being checked rather than when it is transpiled.

**Examples**


The first parameter is the one a decoration hands the function to, so there has to be one:

```by
# error: [invalid-decorator-def]
decorator def logged() -> int:
    return 1
```

Every shape the decorator is applied in supplies that function, so the parameter never falls back to
a default:

```by
def nothing() -> None: ...

# error: [invalid-decorator-def]
decorator def retry(fn: (...) -> object = nothing) -> int:
    return 1
```

The options are what `@traced` decorates without, so each of them needs a default:

```by
# error: [invalid-decorator-def]
decorator def traced(fn: (...) -> object, label: str) -> int:
    return 1
```

`decorator def` is module-scope only. A decorator written in a class body is a plain `def` that
returns a callable:

```by
class Registry:
    # error: [invalid-decorator-def]
    decorator def register(fn: (...) -> object) -> int:
        return 1
```

The form the lowering accepts is a decorated parameter followed by options that each have a default:

```by
decorator def traced(fn: (...) -> object, label: str = "") -> int:
    return len(label)
```

## `invalid-descriptor-override`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-descriptor-override%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3708" target="_blank">View source</a>
</small>


**What it does**

Checks for a class with a `__get__` whose base has none, where reading a value of the class
doesn't give a value of the base.

**Why is this bad?**

Python looks for a `__get__` on the class of a value stored in a class. Where it finds one,
reading the attribute gives what `__get__` returns, and otherwise the value itself. So a
subclass that adds a `__get__` changes what is read from an attribute typed as its base.

A class that defines no `__get__` is treated as having one that returns the value itself. A
subclass's `__get__` has to accept a read through any instance and through the class, and
return a value of the base's type. A class with no base but `object` is not checked.

The class itself is a value too, read through the `__get__` of its metaclass. So a class
whose metaclass has one is checked against each base whose metaclass has none.

**Example**


```python
class A:
    size: int = 1

class B(A):
    def __get__(self, instance: object, owner: type) -> int:  # error: not an `A`
        return 1

class C:
    a: A = B()

C().a.size  # AttributeError: 'int' object has no attribute 'size'
```

Return a value of the base's type instead, or don't inherit from the base:

```python
class A:
    size: int = 1

class B(A):
    def __get__(self, instance: object, owner: type) -> A:
        return A()
```

## `invalid-enum-member-annotation`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.21">0.0.21</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-enum-member-annotation%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L879" target="_blank">View source</a>
</small>


**What it does**


Checks for enum members that have explicit type annotations.

**Why is this bad?**


The [typing spec] states that type checkers should infer a literal type for all enum members. An
explicit type annotation on an enum member is misleading because the annotated type will be
incorrect — the actual runtime type is the enum class itself, not the annotated type.

In CPython's `enum` module, annotated assignments with values are still treated as members at
runtime, but the annotation will confuse readers of the code.

**Examples**


```python
from enum import Enum


class Pet(Enum):
    CAT = 1  # OK
    # enum members should not be annotated
    DOG: int = 2  # error
```

Use instead:

```python
from enum import Enum


class Pet(Enum):
    CAT = 1
    DOG = 2
```

**References**


- [Typing spec: Enum members](https://typing.python.org/en/latest/spec/enums.html#enum-members)

[typing spec]: https://typing.python.org/en/latest/spec/enums.html#enum-members

## `invalid-exception-caught`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-exception-caught%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L870" target="_blank">View source</a>
</small>


**What it does**


Checks for exception handlers that catch non-exception classes.

**Why is this bad?**


Catching classes that do not inherit from `BaseException` will raise a `TypeError` at runtime.

**Example**


```python
import random


def might_raise() -> float:
    return 1 / random.choice([0, 1, 2, 3, 4, 5])


try:
    might_raise()
except 1:  # error
    ...
```

Use instead:

```python
import random


def might_raise() -> float:
    return 1 / random.choice([0, 1, 2, 3, 4, 5])


try:
    might_raise()
except ZeroDivisionError:
    ...
```

**References**


- [Python documentation: except clause](https://docs.python.org/3/reference/compound_stmts.html#except-clause)
- [Python documentation: Built-in Exceptions](https://docs.python.org/3/library/exceptions.html#built-in-exceptions)

**Ruff rule**


This rule corresponds to Ruff's
[`except-with-non-exception-classes` (`B030`)](https://docs.astral.sh/ruff/rules/except-with-non-exception-classes)

## `invalid-explicit-override`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.28">0.0.1-alpha.28</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-explicit-override%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5139" target="_blank">View source</a>
</small>


**What it does**


Checks for methods that are decorated with `@override` but do not override any method in a
superclass.

**Why is this bad?**


Decorating a method with `@override` declares to the type checker that the intention is that it
should override a method from a superclass.

**Example**


```toml
[environment]
python-version = "3.12"
```

```python
from typing import override


class A:
    @override
    def foo(self): ...  # error


class B(A):
    @override
    def ffooo(self): ...  # error


class C:
    @override
    def __repr__(self): ...  # fine: overrides `object.__repr__`


class D(A):
    @override
    def foo(self): ...  # fine: overrides `A.foo`
```

<a id="invalid-return-type"></a>

## `invalid-explicit-return`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22invalid-explicit-return%22+OR+%22invalid-return-type%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L675" target="_blank">View source</a>
</small>


**What it does**


Checks for `return` statements where the value returned is inconsistent with the function's
return-type annotation.

**Why is this bad?**


A caller relying on the annotated return type can receive a value of an unexpected type and fail at
runtime.

**Details and Examples**


In a regular (non-generator) function, the value returned by a `return` statement must be assignable
to the function's annotated return type:

```py
def meaning_of_life() -> int:
    return 42  # OK


def bad() -> int:
    return "not a number"  # error: [invalid-explicit-return]
```

This applies in the same way to async functions:

```py
async def meaning_of_life_async() -> int:
    return 42  # OK


async def bad_async() -> int:
    return "not a number"  # error: [invalid-explicit-return]
```

Note that a bare `return` statement -- without an explicit value being returned -- always returns
`None`, so this can also be flagged by the rule:

```py
def fallible_meaning_of_life(should_answer: bool) -> int | None:
    if not should_answer:
        return  # OK: the return-type annotation allows returning `None`
    return 42


def bad_fallible_function(coinflip: bool) -> int:
    if coinflip:
        # This statement returns `None`, which is not allowed by the return-type annotation:
        return  # error: [invalid-explicit-return]
    return 42
```

For a synchronous generator function annotated with `Generator`, `GeneratorType` or similar,
however, a `return` statement is only valid if it returns a value consistent with the third type
parameter supplied to `Generator`/`GeneratorType`:

```python
from collections.abc import Generator


def gen_func(coinflip: bool) -> Generator[int, None, str]:
    yield 42

    if coinflip:
        # this statement returns `None`, which is not assignable to the third type
        # parameter (`str`) supplied to `Generator` in the return annotation
        return  # error: [invalid-explicit-return]

    yield 42

    # and this returns a `bytes` object, which is also not assignable to `str`
    return b"oops, a bytestring"  # error: [invalid-explicit-return]
```

**Rule history**


- v0.0.1-alpha.1: Initially added under the name [`invalid-return-type`](#invalid-return-type)

- v0.0.14: [`empty-body`](#empty-body) (since renamed as [`invalid-implicit-return-in-function-with-stub-body`](#invalid-implicit-return-in-function-with-stub-body)) was
    split into a separate rule.

- v0.0.102: [`invalid-implicit-return`](#invalid-implicit-return) and [`invalid-generator-return-type`](#invalid-generator-return-type) were split into separate
    rules, and the rule was renamed as [`invalid-explicit-return`](#invalid-explicit-return). [`invalid-return-type`](#invalid-return-type) remains as a
    compatibility alias for this rule.

## `invalid-extension`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.3">0.0.1-alpha.3</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-extension%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1704" target="_blank">View source</a>
</small>


**What it does**

Checks for invalid basedpython `extension` declarations: an extended
name that does not resolve to a class, a bracket type parameter the
extended type does not declare, or a member that would add stored state.

**Why is this bad?**

An extension adds behaviour to an existing type. Its name must reference
a class declaration, its bracket parameters reuse (and constrain) that
class's own type parameters by name, and its members are resolved at
transpile time with nowhere to store new fields on already-constructed
instances.

**Example**


```by
extension list[T: int]:  # error: `list` declares no type parameter `T`
    def total(self) -> int:
        return sum(self)
```

## `invalid-field-lookup`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.4">0.0.1-alpha.4</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-field-lookup%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2132" target="_blank">View source</a>
</small>


**What it does**

Checks django ORM lookups, `create()` keywords, and field-name string
arguments (`order_by`, `only`, …) against the model's fields.

**Why is this bad?**

The queryset API accepts `**kwargs`, so a mistyped field name or an
operand of the wrong type for a lookup is silently accepted by the
stubs and only fails at runtime.

**Example**


```py
Author.objects.filter(nam="x")            # error: no field `name`
Author.objects.filter(name__startswith=1) # error: lookup wants `str`
```

## `invalid-fixture-type`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.36">0.0.1-alpha.36</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-fixture-type%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2662" target="_blank">View source</a>
</small>


**What it does**

Checks that a pytest test or fixture parameter's type annotation is
compatible with what pytest passes it: the type provided by the fixture
of the same name, or each value a `parametrize` mark of the test passes
it directly, which is reported where the value is written.

A mark's values are checked where every value it may pass the parameter
is read: written out where the mark is applied, each a value whose type
does not depend on what the mark's call expects of it, such as a literal
or a name, in every module that may collect the test. A value of a
gradual type is not checked.

**Why is this bad?**

pytest fills the parameter by name from the fixture registry, or from the
values of a `parametrize` mark. If the annotation drifts from what pytest
passes, the test body is checked against a type the parameter never
actually has, hiding real errors.

**Example**


```py
import pytest

@pytest.fixture
def user() -> str:
    return "alice"

def test_user(user: int) -> None:  # error: fixture provides `str`
    ...

@pytest.mark.parametrize("count", [1, "two"])  # error: `"two"` is not an `int`
def test_count(count: int) -> None:
    ...
```

## `invalid-format-spec`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.68">0.0.68</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-format-spec%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5829" target="_blank">View source</a>
</small>


**What it does**

Checks the format spec in an f-string replacement field against the
`__format__` that will read it.

**Why is this bad?**

`f"{value:spec}"` calls `type(value).__format__(value, "spec")`, so a
spec the type does not accept is a `TypeError` or `ValueError` at
runtime, on a line that looks like nothing but text.

Two things are checked. The spec has to be an argument `__format__`
accepts, which for a class that defines none of its own means the empty
spec, because that is all `object.__format__` can do. And when the
`__format__` reached is one of the four that read the [format
specification mini-language] — `str`, `int`, `float`, `complex` — the
spec has to be one those rules allow: `str` has no sign, `int` has no
precision, and neither has the other's presentation types.

A type with a `__format__` of its own outside that set is checked only
as a call. `datetime` reads the same string as strftime codes, and
nothing about the mini-language applies to it.

**Examples**

```python
class Point:
    pass

f"{Point():>10}"  # error: `Point` only has `object.__format__`
f"{'name':d}"     # error: `d` is not a presentation type for `str`
f"{1:.2}"         # error: an integer has no precision
f"{1:.2f}"        # ok — `f` formats the integer as a float
f"{'name':>10}"   # ok
```

[format specification mini-language]: https://docs.python.org/3/library/string.html#format-specification-mini-language

## `invalid-frozen-dataclass-subclass`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.35">0.0.1-alpha.35</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-frozen-dataclass-subclass%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5662" target="_blank">View source</a>
</small>


**What it does**


Checks for dataclasses with invalid frozen inheritance:

- A frozen dataclass cannot inherit from a non-frozen dataclass.
- A non-frozen dataclass cannot inherit from a frozen dataclass.

**Why is this bad?**


Python raises a `TypeError` at runtime when either of these inheritance patterns occurs.

**Example**


```python
from dataclasses import dataclass


@dataclass
class Base:
    x: int


@dataclass(frozen=True)
class Child(Base):  # error
    y: int


@dataclass(frozen=True)
class FrozenBase:
    x: int


@dataclass
class NonFrozenChild(FrozenBase):  # error
    y: int
```

## `invalid-generator-return-type`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.102">0.0.102</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-generator-return-type%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L666" target="_blank">View source</a>
</small>


**What it does**


Checks whether a generator function's return annotation allows the generator object it produces.

**Why is this bad?**


Calling a generator function produces a generator object. A synchronous generator function's
return-type annotation must be a supertype of `types.GeneratorType[Never, object, Never]`, and an
asynchronous generator function's return-type annotation must be a supertype of
`types.AsyncGeneratorType[Never, object]`. Other return-type annotations contradict what the
function does; a caller relying on the annotated return type could receive a generator object
instead of the expected type and fail at runtime.

**Examples**


```python
from collections.abc import Generator


# error: [invalid-generator-return-type]
def numbers() -> int:
    yield 1


# error: [invalid-generator-return-type]
async def numbers() -> Generator[int]:
    yield 1
```

Use instead:

```py
from collections.abc import AsyncGenerator, Generator


def numbers() -> Generator[int]:
    yield 1


async def numbers() -> AsyncGenerator[int]:
    yield 1
```

**See also**


- [`invalid-explicit-return`](#invalid-explicit-return) emits errors on synchronous generator functions where the return-type
    annotation is a valid supertype of `types.GeneratorType` but specific `return` statements in the
    body of the generator function are not consistent with the third type parameter supplied to
    `types.GeneratorType`, `collections.abc.Generator` or similar in the return-type annotation.

- [`invalid-implicit-return`](#invalid-implicit-return) emits errors on synchronous generator functions where a non-`None` type
    is provided in the return-type annotation as the third type argument to `types.GeneratorType`,
    `collections.abc.Generator` or similar, yet the function body includes code paths that
    implicitly return `None`.

**Rule history**


- v0.0.0-alpha.5: First added to ty as part of the pre-existing [`invalid-return-type`](#invalid-return-type) diagnostic

- v0.0.102: [`invalid-generator-return-type`](#invalid-generator-return-type) was split out as a standalone rule from
    [`invalid-return-type`](#invalid-return-type), and [`invalid-return-type`](#invalid-return-type) was renamed as [`invalid-explicit-return`](#invalid-explicit-return)

## `invalid-generic-class`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-generic-class%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L897" target="_blank">View source</a>
</small>


**What it does**


Checks for the creation of invalid generic classes

**Why is this bad?**


There are several requirements that you must follow when defining a generic class. Many of these
result in `TypeError` being raised at runtime if they are violated.

**Examples**


```toml
[environment]
python-version = "3.12"
```

```python
from typing_extensions import Generic, TypeVar

T = TypeVar("T")
U = TypeVar("U", default=int)
V = TypeVar("V", covariant=True)


# class uses both PEP-695 syntax and legacy syntax
class C[U](Generic[T]): ...  # error


# type parameter with default comes before type parameter without default
class D(Generic[U, T]): ...  # error


# covariant type parameter used in a position that requires contravariance
class E(Generic[V]):
    def set(self, value: V) -> None: ...  # error
```

**References**


- [Typing spec: Generics](https://typing.python.org/en/latest/spec/generics.html#introduction)

## `invalid-generic-enum`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.12">0.0.12</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-generic-enum%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L888" target="_blank">View source</a>
</small>


**What it does**


Checks for enum classes that are also generic.

**Why is this bad?**


Enum classes cannot be generic. Python does not support generic enums: attempting to create one will
either result in an immediate `TypeError` at runtime, or will create a class that cannot be
specialized in the way that a normal generic class can.

**Examples**


```toml
[environment]
python-version = "3.12"
```

```python
from enum import Enum
from typing import Generic, TypeVar

T = TypeVar("T")


# enum class cannot be generic (class creation fails with `TypeError`)
class E[T](Enum):  # error
    A = 1


# enum class cannot be generic (class creation fails with `TypeError`)
class F(Enum, Generic[T]):  # error
    A = 1


# enum class cannot be generic -- the class creation does not immediately fail...
class G(Generic[T], Enum):  # error
    A = 1


# ...but this raises `KeyError`:
x: G[int]
```

**References**


- [Python documentation: Enum](https://docs.python.org/3/library/enum.html)

## `invalid-ignore-comment`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-ignore-comment%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fsuppression.rs#L67" target="_blank">View source</a>
</small>


**What it does**


Checks for `type: ignore` and `ty: ignore` comments that are syntactically incorrect.

**Why is this bad?**


A syntactically incorrect ignore comment is probably a mistake and is useless.

**Examples**


```py
# error
a = 20 / 1  # type: ignoree
```

Use instead:

```py
a = 20 / 0  # type: ignore
```

## `invalid-implicit-return`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.102">0.0.102</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-implicit-return%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L684" target="_blank">View source</a>
</small>


**What it does**


Detects nonempty functions that can reach the end of their body and implicitly return `None`,
despite the fact that their return-type annotations do not allow `None` to be returned.

This rule only covers functions with non-empty bodies. Functions with empty "stub" bodies are
covered by the separate [`invalid-implicit-return-in-function-with-stub-body`](#invalid-implicit-return-in-function-with-stub-body) rule.

**Why is this bad?**


When execution reaches the end of a function, Python implicitly returns `None`. If the return-type
annotation does not permit `None` to be returned, a caller relying on the annotated return type can
then fail at runtime.

For a regular non-generator function, an implicit return is only allowed if the return-type
annotation is `None` or a supertype of `None`. For a synchronous generator function annotated with
`Generator[YieldType, SendType, ReturnType]` or similar, an implicit return is only allowed if
`ReturnType` is `None` or a supertype of `None`.

**Examples**


```python
from collections.abc import Generator
from hashlib import sha256
from pathlib import Path
from typing import BinaryIO


# error: [invalid-implicit-return]
def find_pyproject() -> Path:
    """Search upward for pyproject.toml, returning None if no such file is found."""
    cwd = Path.cwd()
    for directory in (cwd, *cwd.parents):
        config = directory / "pyproject.toml"
        if config.is_file():
            return config

    # If no `pyproject.toml` file was found, we get to here, and the function implicitly
    # returns `None`. The docstring states that this is intentional, so adjusting the return
    # annotation is appropriate here.


# error: [invalid-implicit-return]
def sale_price(price_in_cents: int, *, on_sale: bool) -> int:
    """If `on_sale` is `True`, return half the usual price; otherwise, return the usual price"""
    if on_sale:
        return price_in_cents // 2

    # If `on_sale=False`, we get to here, and the function implicitly returns `None`.
    # This function is missing a `return price_in_cents` statement at the end.


# error: [invalid-implicit-return]
def read_chunks(source: BinaryIO) -> Generator[bytes, None, str]:
    """Yield chunks of bytes and return the file's SHA-256 digest when the stream ends."""
    checksum = sha256()

    while chunk := source.read(8192):
        checksum.update(chunk)
        yield chunk

    # The generator implicitly returns `None` after all chunks have been yielded,
    # contradicting the third type argument of the return-type annotation.
    # Per the docstring, the user meant to add `return checksum.hexdigest()` at the end.
```

Use instead:

```py
from collections.abc import Generator
from hashlib import sha256
from pathlib import Path
from typing import BinaryIO


def find_pyproject() -> Path | None:
    """Search upward for pyproject.toml, returning None if no such file is found."""
    cwd = Path.cwd()
    for directory in (cwd, *cwd.parents):
        config = directory / "pyproject.toml"
        if config.is_file():
            return config


def sale_price(price_in_cents: int, *, on_sale: bool) -> int:
    """If `on_sale` is `True`, return half the usual price; otherwise, return the usual price"""
    if on_sale:
        return price_in_cents // 2
    return price_in_cents


def read_chunks(source: BinaryIO) -> Generator[bytes, None, str]:
    """Yield chunks of bytes and return the file's SHA-256 digest when the stream ends."""
    checksum = sha256()

    while chunk := source.read(8192):
        checksum.update(chunk)
        yield chunk

    return checksum.hexdigest()
```

**Rule history**


- v0.0.0-alpha.2: First added to ty as part of the [`invalid-return-type`](#invalid-return-type) diagnostic (since renamed
    to [`invalid-explicit-return`](#invalid-explicit-return)).
- v0.0.102: Split out from [`invalid-return-type`](#invalid-return-type) as a standalone rule.

<a id="empty-body"></a>

## `invalid-implicit-return-in-function-with-stub-body`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.14">0.0.14</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22invalid-implicit-return-in-function-with-stub-body%22+OR+%22empty-body%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L729" target="_blank">View source</a>
</small>


**What it does**


Detects functions with stub-like bodies whose return-type annotations exclude `None`.

The errors reported by this rule have the same motivation as the [`invalid-implicit-return`](#invalid-implicit-return) rule. The
diagnostic exists as a separate error code to allow users to disable this rule while prototyping
code. While we strongly recommend enabling this rule if possible, users migrating from other type
checkers may also find it useful to temporarily disable this rule on some or all of their codebase
if they find it results in a large number of diagnostics.

**Why is this bad?**


A function with an empty body (containing only `...`, `pass`, or a docstring) will implicitly return
`None` at runtime. Returning `None` when the return type is non-`None` is unsound, and will lead to
ty inferring incorrect types elsewhere.

Functions with empty bodies are permitted in certain contexts where they serve as declarations
rather than implementations:

- Functions in stub files (`.pyi`)
- Methods in Protocol classes
- Abstract methods decorated with `@abstractmethod`
- Overload declarations decorated with `@overload`
- Functions in `if TYPE_CHECKING` blocks

**Examples**


```python
def foo() -> int: ...  # error: [invalid-implicit-return-in-function-with-stub-body]


def bar() -> str:  # error: [invalid-implicit-return-in-function-with-stub-body]
    """A function that does nothing."""
    pass
```

**Rule history**


- v0.0.0-alpha.2: First added to ty as part of the [`invalid-return-type`](#invalid-return-type) diagnostic (since renamed
    to [`invalid-explicit-return`](#invalid-explicit-return)).

- v0.0.14: Split out from [`invalid-return-type`](#invalid-return-type) as a new [`empty-body`](#empty-body) diagnostic.

- v0.0.102: Renamed from [`empty-body`](#empty-body) to [`invalid-implicit-return-in-function-with-stub-body`](#invalid-implicit-return-in-function-with-stub-body).

    [`empty-body`](#empty-body) remains as a compatibility alias for this rule.

## `invalid-init-type-variable`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.83">0.0.83</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-init-type-variable%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1138" target="_blank">View source</a>
</small>


**What it does**


Checks for type variables from outer scopes in an explicit annotation of the `self` parameter of
`__init__`.

**Why is this bad?**


An explicit `self` annotation on `__init__` can determine the type arguments of the constructed
class. Referring to type variables bound to the class or an enclosing scope in this annotation can
make their meaning ambiguous. The
[typing specification](https://typing.python.org/en/latest/spec/constructors.html#init-method)
allows type variables scoped to `__init__` instead.

**Example**


```toml
[environment]
python-version = "3.12"
```

```python
class Container[T]:
    # error: [invalid-init-type-variable]
    def __init__(self: "Container[list[T]]", value: T) -> None: ...
```

Use a type variable scoped to `__init__` instead:

```python
class ListContainer[T]:
    def __init__[U](self: "ListContainer[list[U]]", value: U) -> None: ...
```

If the receiver annotation does not change the class's type arguments, it can be omitted:

```python
class Box[T]:
    def __init__(self, value: T) -> None: ...
```

This restriction also applies to type variables declared with legacy syntax:

```python
from typing import Generic, TypeVar

T = TypeVar("T")


class LegacyContainer(Generic[T]):
    # error: [invalid-init-type-variable]
    def __init__(self: "LegacyContainer[list[T]]", value: T) -> None: ...
```

**References**


- [Typing specification: `__init__` method](https://typing.python.org/en/latest/spec/constructors.html#init-method)

## `invalid-legacy-positional-parameter`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.15">0.0.15</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-legacy-positional-parameter%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5680" target="_blank">View source</a>
</small>


**What it does**


Checks for parameters that appear to be attempting to use the legacy convention to specify that a
parameter is positional-only, but do so incorrectly.

The "legacy convention" for specifying positional-only parameters was specified in
[PEP 484][pep-484]. Parameters whose names start but do not end with `__` should be considered
positional-only by type checkers. [PEP 570][pep-570], introduced in Python 3.8, added dedicated
syntax for specifying positional-only parameters, rendering the legacy convention obsolete. However,
some codebases may still use the legacy convention for compatibility with older Python versions.

This rule is disabled by default because modern code may use `__`-prefixed parameter names for other
purposes. Enable it if your codebase uses the legacy convention and you want to check that it is
applied consistently.

**Why is this bad?**


In most cases, a type checker will not consider a parameter to be positional-only if it comes after
a positional-or-keyword parameter, even if its name starts with `__`. This may be unexpected if the
author intended to use the legacy convention.

**Example**


```python
# `__y` is not considered positional-only
def f(x, __y):  # error
    pass
```

Use instead:

```python
def f(__x, __y):  # If you need compatibility with Python <=3.7
    pass
```

or:

```python
def f(x, y, /):  # Python 3.8+ syntax
    pass
```

**References**


- [Typing spec: positional-only parameters (legacy syntax)](https://typing.python.org/en/latest/spec/historical.html#pos-only-double-underscore)
- [Python glossary: parameters](https://docs.python.org/3/glossary.html#term-parameter)

[pep-484]: https://peps.python.org/pep-0484/#positional-only-arguments
[pep-570]: https://peps.python.org/pep-0570/

## `invalid-legacy-type-variable`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-legacy-type-variable%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L924" target="_blank">View source</a>
</small>


**What it does**


Checks for the creation of invalid legacy `TypeVar`s

**Why is this bad?**


There are several requirements that you must follow when creating a legacy `TypeVar`.

**Examples**


```python
from typing import TypeVar

T = TypeVar("T")  # okay
T = TypeVar("T")  # error: "Cannot redefine `T` as a type variable"


# TypeVar must be immediately assigned to a variable
# error
def f(t: TypeVar("U")): ...  # ty: ignore[invalid-type-form]
```

**References**


- [Typing spec: Generics](https://typing.python.org/en/latest/spec/generics.html#introduction)

**Rule history**


- v0.0.105: Instantiating a legacy `TypeVar` with exactly one constraint passed to the constructor
    now triggers [`invalid-type-variable-constraints`](#invalid-type-variable-constraints). In earlier versions of ty, it caused
    [`invalid-legacy-type-variable`](#invalid-legacy-type-variable) to be emitted.

## `invalid-match-pattern`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.18">0.0.18</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-match-pattern%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1156" target="_blank">View source</a>
</small>


**What it does**


Checks for invalid match patterns.

**Why is this bad?**


Invalid match patterns can cause a `TypeError` or a `SyntaxError` at runtime. This includes:

- Using a non-type object in a class pattern.
- Providing positional subpatterns when `__match_args__` is missing or has an invalid static type.
- Matching against `collections.abc.Callable` with positional subpatterns.
- basedpython: a bare `case A:` that captures rather than naming a member of the subject's type.

**Examples**


```python
class Point:
    __match_args__ = ("x", "y")


def describe(p: Point) -> None:
    match p:
        # TypeError at runtime: Point() accepts 2 positional sub-patterns (3 given)
        case Point(x, y, z):  # error: [invalid-match-pattern]
            ...
```

```python
NotAClass = 42

match object():
    # TypeError at runtime: called match pattern must be a class
    case NotAClass():  # error: [invalid-match-pattern]
        ...
```

## `invalid-metaclass`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-metaclass%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1055" target="_blank">View source</a>
</small>


**What it does**


Checks for arguments to `metaclass=` that are invalid.

**Why is this bad?**


Python allows arbitrary expressions to be used as the argument to `metaclass=`. These expressions,
however, need to be callable and accept the same arguments as `type.__new__`.

**Example**


```python
# TypeError: 'int' object is not callable
class B(metaclass=42): ...  # error
```

**References**


- [Python documentation: Metaclasses](https://docs.python.org/3/reference/datamodel.html#metaclasses)

## `invalid-model-definition`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-model-definition%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2248" target="_blank">View source</a>
</small>


**What it does**

Checks a django model's definition for what django refuses: where the
model's class is created, or in the system checks `manage.py` runs before
any command.

**Why is this bad?**

django raises at import for an error of the first kind, and stops
`runserver`, `migrate` and every other command for one of the second.

**Example**


```py
from django.db import models

class Book(models.Model):
    # error: `SET_NULL` on a field that can't be null (`fields.E320`)
    author = models.ForeignKey("Author", on_delete=models.SET_NULL)
```

## `invalid-module-api`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.72">0.0.72</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-module-api%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1968" target="_blank">View source</a>
</small>


**What it does**

Checks that an `implements` declaration is one a module can be held to:
that it names a protocol, that a `for` clause is written in a package's
`__init__` with patterns relative to that package and reaching something,
and that the module it obliges can actually be checked.

**Why is this bad?**

An obligation nothing can check is worse than no obligation: it reads, in
review and in the editor, as a promise that is being enforced. A rule
whose patterns match no module, or one written where no module will look
for it, enforces nothing at all.

This also covers a declaration written while the feature is off. `implements`
is experimental, so a project opts in by name:

```toml
# basedpython.toml
[experimental]
module-api = true
```

**Example**


```by
class Backend:
    def connect(self) -> None: ...

implements Backend  # error: `Backend` is not a protocol
```

## `invalid-module-getattr-call`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.72">0.0.72</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-module-getattr-call%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L906" target="_blank">View source</a>
</small>


**What it does**


Checks for imports that fail when calling a module-level `__getattr__` function.

**Why is this bad?**


If a module defines `__getattr__`, Python calls it when a `from` import requests a name that is not
otherwise defined. The import raises an exception if `__getattr__` cannot accept the requested name.

**Examples**


`module.py`:

```python
def __getattr__() -> str:
    return "fallback"
```

`main.py`:

```python
# TypeError: __getattr__() takes 0 positional arguments but 1 was given
from module import missing  # error
```

## `invalid-named-tuple`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.19">0.0.1-alpha.19</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-named-tuple%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L594" target="_blank">View source</a>
</small>


**What it does**


Checks for invalid definitions of `typing.NamedTuple` and `collections.namedtuple` classes.

**Why is this bad?**


An invalidly defined `NamedTuple` class may lead to the type checker drawing incorrect conclusions.
It may also lead to errors at runtime, such as `ValueError`, `TypeError`, or `AttributeError`.

**Examples**


A class definition cannot combine `NamedTuple` with other base classes in multiple inheritance;
doing so raises a `TypeError` at runtime. The sole exception to this rule is `Generic[]`, which can
be used alongside `NamedTuple` in a class's bases list.

```pycon
>>> from typing import NamedTuple
>>> class Foo(NamedTuple, object): ...
TypeError: can only inherit from a NamedTuple type and Generic
```

Further, `NamedTuple` field names cannot start with an underscore:

```pycon
>>> from typing import NamedTuple
>>> class Foo(NamedTuple):
...     _bar: int
ValueError: Field names cannot start with an underscore: '_bar'
```

Nor can they be keywords:

```pycon
>>> from collections import namedtuple
>>> X = namedtuple("X", ["class"])
ValueError: Type names and field names cannot be a keyword: 'class'
```

or invalid identifiers:

```pycon
>>> from collections import namedtuple
>>> X = namedtuple("X", ["-"])
ValueError: Type names and field names must be valid identifiers: '-'
```

Similar restrictions apply to the `typename` argument:

```pycon
>>> from typing import NamedTuple
>>> X = NamedTuple("class", [])
ValueError: Type names and field names cannot be a keyword: 'class'
>>> X = NamedTuple("x-", [])
ValueError: Type names and field names must be valid identifiers: 'x-'
```

`NamedTuple` classes also have certain synthesized attributes (like `_asdict`, `_make`, `_replace`,
etc.) that cannot be overwritten. Attempting to assign to these attributes without a type annotation
will raise an `AttributeError` at runtime.

```pycon
>>> from typing import NamedTuple
>>> class Foo(NamedTuple):
...     x: int
...     _asdict = 42
AttributeError: Cannot overwrite NamedTuple attribute _asdict
```

Finally, `NamedTuple` field annotations cannot use the `ClassVar` or `Final` type qualifiers. These
qualifiers also cause a runtime error when annotations are evaluated eagerly:

```pycon
>>> from typing import ClassVar, NamedTuple
>>> class Foo(NamedTuple):
...     x: ClassVar[int]
TypeError: typing.ClassVar[int] is not valid as type argument
```

## `invalid-named-tuple-override`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.31">0.0.31</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-named-tuple-override%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L603" target="_blank">View source</a>
</small>


**What it does**


Checks for subclass members that override inherited `NamedTuple` fields.

**Why is this bad?**


Reusing an inherited `NamedTuple` field name in a subclass creates a class where tuple indexing and
`repr()` still reflect the original field, while attribute access follows the subclass member.

**Default level**


This rule is a warning by default because these overrides do not make the class invalid at runtime.

**Examples**


```python
from typing import NamedTuple


class User(NamedTuple):
    name: str


class Admin(User):
    name = "shadowed"  # error: [invalid-named-tuple-override]


admin = Admin("Alice")
admin.name  # "shadowed"
admin[0]  # "Alice"
```

## `invalid-newtype`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.27">0.0.1-alpha.27</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-newtype%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L951" target="_blank">View source</a>
</small>


**What it does**


Checks for the creation of invalid `NewType`s

**Why is this bad?**


There are several requirements that you must follow when creating a `NewType`.

**Examples**


```python
from typing import NewType

Foo = NewType("Foo", int)  # okay
# The first argument to `NewType` must be a string
Bar = NewType(42, int)  # error
# invalid base for `typing.NewType`
Baz = NewType("Baz", int | str)  # error
```

## `invalid-operator-override`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.2">0.0.2</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-operator-override%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3647" target="_blank">View source</a>
</small>


**What it does**

Checks that an operator dunder a subclass has, which python asks where code typed against an
ancestor expects another dunder, answers as that dunder does: a reflected dunder
(`__radd__`, `__gt__`, ...) asked before the ancestor's own, an in-place dunder
(`__iadd__`, ...) the ancestor doesn't have, and an override that takes operands the
overridden dunder hands back.

**Why is this bad?**

When the right operand's class is a subclass of the left operand's, python asks the right
operand first: for a binary operator where the subclass answers the reflected dunder
differently, and for a comparison even where it inherits it. Code typed against the
ancestor can't see that coming: `a1 + a2`, with both typed `A`, is what `A.__add__`
returns, but a `B` in `a2` answers with `B.__radd__`. So the reflected dunder has to return
what the ancestor's dunder returns, or hand the operand back with `NotImplemented`, after
which python asks the ancestor's dunder.

The check applies to a reflected dunder a class inherits too: in `class C(B, A)`,
`B.__radd__` answers `A() + C()` before `A.__add__`. A class whose own `__lt__` and
`__gt__` disagree is reported unless it is `@final`, since a subclass asks its inherited
`__gt__` first.

Likewise `x += y` asks `x`'s `__iadd__`, and only without one `x.__add__`. A class that adds
an `__iadd__` to an ancestor without one has to take only what the ancestor's `__add__`
takes, and answer as it does.

And an operand an ancestor's dunder hands back is answered by what python asks next, so an
operator dunder override may take only what the dunder it overrides takes, though the
ordinary override check allows a wider parameter.

**Example**


```python
class A:
    def __add__(self, other: object) -> int:
        return 1

class B(A):
    def __radd__(self, other: object) -> str:  # error: `A.__add__` answers `int`
        return "s"
```

Use instead:

```python
class A:
    def __add__(self, other: object) -> int:
        return 1

class B(A):
    def __radd__(self, other: object) -> int:
        return 2
```

## `invalid-override-visibility`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.80">0.0.80</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-override-visibility%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1644" target="_blank">View source</a>
</small>


**What it does**

Checks for a class member declared less visible than the one it inherits
under the same name.

**Why is this bad?**

A visibility keyword decides the name the member is emitted under, so a
member declared less visible than the one it inherits does not override
it. It sits beside it under a different name, and the inherited member is
still what a call finds — which is never what the declaration looks like
it does.

**Example**


```by
class A:
    def f(self) -> int:
        return 1

class B(A):
    private def f(self) -> int:  # error: `f` is public on `A`
        return 2

B().f()  # 1, not 2
```

## `invalid-parameter-default`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-parameter-default%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1082" target="_blank">View source</a>
</small>


**What it does**


Checks for default values that can't be assigned to the parameter's annotated type.

A default only needs to fit *some* specialization of the type variables the annotation names: a call
that leaves the argument out is solved as if the default had been passed. The default is reported
when no such specialization exists. Only the type variables of the function itself (and, for a
method, of its class) can be chosen that way; one of an enclosing function is fixed for every call.
A default whose own type names one of those type variables, such as `[1]` inferred against `list[T]`
as `list[T | int]`, is reported too: it is a single value shared by every call, so no call can make
it fit.

In basedpython, a default an override inherits from the method it overrides is checked against the
override's annotation in the same way.

**Why is this bad?**


This breaks the rules of the type system and weakens a type checker's ability to accurately reason
about your code.

**Examples**


```python
from typing import TypeVar

T = TypeVar("T")
S = TypeVar("S", bound=str)


def f(a: int = ""): ...  # error


# fine: `g()` solves `T` from the default
def g(a: T = 1) -> T:
    return a


# no `S` bounded by `str` holds `1`
def h(a: S = 1) -> S:  # error
    return a
```

## `invalid-parametrize`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.36">0.0.1-alpha.36</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-parametrize%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2982" target="_blank">View source</a>
</small>


**What it does**

Checks the `@pytest.mark.parametrize` marks of a test, its own and those of the classes and
the module it is collected under, for what pytest refuses as it collects the test:

- a name the test does not use
- a value set of other than as many values as there are names, or one that is no sequence
- a name given twice, by one mark or by two
- `request`, the name of pytest's own fixture
- an `ids` list of other than as many ids as there are value sets
- `pytest.HIDDEN_PARAM` hiding the ids of more than one value set
- an `indirect` list naming a name the mark does not pass
- a `pytest.param` given a `usefixtures` mark
- what the configuration refuses: two value sets given one id under
  `strict_parametrization_ids`, a value too long for an id under
  `parametrize_long_str_id_strategy = disallow`, and no value sets at all under
  `empty_parameter_set_mark = fail_at_collect`

A test uses the names it asks the fixtures for, those its `usefixtures`
marks and the autouse fixtures that serve it give, those a
`pytest_generate_tests` hook adds to `metafunc.fixturenames`, and those
the fixtures of any of these ask for in turn. A name is reported only
when every name the test may use can be read. Anything else is reported only when every
value it is made of is written out, so that nothing that runs before pytest may change it.

A mark is read only where nothing may change it before pytest applies it: its arguments are
written where it is applied, rather than in a mark a variable holds, no
`pytest_generate_tests` hook that may change the marks of `metafunc.definition` serves the
test, and the module or class body that binds the test or its classes gives them no mark
beyond their decorators, nor uses them in a way that may change their marks. Nothing is reported for a test pytest may not collect, or may collect in its own
way: one only some paths bind, one of a module whose import may skip, one a falsy `__test__`
may leave out, a generator test, or one of a module a collection hook, a
`pytest_pycollect_makemodule` or `pytest_pycollect_makeitem` hook or `-p no:python` may
collect otherwise. A mark's error is reported once, at the mark, whichever tests it is
raised for.

**Why is this bad?**

pytest fails the collection of the module the test is in, or of the class it is collected
under, and so runs none of its tests. This happens only when the tests are collected.

**Example**


```py
import pytest

@pytest.mark.parametrize("a, b", [(1, 2), (3,)])  # error: row has 1 value, expected 2
def test_add(a: int, b: int) -> None:
    ...

@pytest.mark.parametrize("x", [1, 2], ids=["one"])  # error: 1 id for 2 value sets
def test_ids(x: int) -> None:
    ...
```

## `invalid-paramspec`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-paramspec%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L933" target="_blank">View source</a>
</small>


**What it does**


Checks for the creation of invalid `ParamSpec`s

**Why is this bad?**


There are several requirements that you must follow when creating a `ParamSpec`.

**Examples**


```python
from typing import ParamSpec

P1 = ParamSpec("P1")  # okay
# ParamSpec requires a name
P2 = ParamSpec()  # error
```

**References**


- [Typing spec: ParamSpec](https://typing.python.org/en/latest/spec/generics.html#paramspec)

## `invalid-playwright-selector`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-playwright-selector%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1816" target="_blank">View source</a>
</small>


**What it does**

Checks for a literal selector passed to Playwright that Playwright can't parse.

**Why is this bad?**

A selector is typed as a `str`, so one that is not valid only fails once the line runs.

The parts `>>` separates and the CSS in them are checked. The body of another engine, as
in `xpath=...`, is not, and neither is the name of an engine, as a project can register
its own.

**Example**


```py
from playwright.sync_api import Page

def test_save(page: Page):
    page.locator("button[name=save").click()  # error
```

## `invalid-protocol`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-protocol%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L575" target="_blank">View source</a>
</small>


**What it does**


Checks for protocol classes that are invalid at runtime or do not satisfy the typing specification.

**Why is this bad?**


An invalidly defined protocol class may lead to the type checker inferring unexpected things or
accepting unsafe operations. Some invalid protocol definitions also raise `TypeError` at runtime.

**Examples**


A `Protocol` class cannot inherit from a non-`Protocol` class; this raises a `TypeError` at runtime:

```pycon
>>> from typing import Protocol
>>> class Foo(int, Protocol): ...
Traceback (most recent call last):
  File "<python-input-1>", line 1, in <module>
    class Foo(int, Protocol): ...
TypeError: Protocols can only inherit from other protocols, got <class 'int'>
```

A generic protocol's declared type-variable variance must match how that variable is used by its
protocol members. For example, the following protocol uses `T` only as the return type of `read`, so
it must be covariant:

```py
from typing import Protocol, TypeVar

T = TypeVar("T")


class Source(Protocol[T]):  # error: [invalid-protocol]
    def read(self) -> T: ...
```

Although Python constructs this protocol successfully at runtime, it is invalid for static typing.
Declare the type variable with `TypeVar("T", covariant=True)` instead.

## `invalid-raise`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-raise%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1091" target="_blank">View source</a>
</small>


Checks for `raise` statements that raise non-exceptions or use invalid causes for their raised
exceptions.

**Why is this bad?**


Only subclasses or instances of `BaseException` can be raised. For an exception's cause, the same
rules apply, except that `None` is also permitted. Violating these rules results in a `TypeError` at
runtime.

**Examples**


```python
def something():
    raise NameError


def cause() -> None:
    pass


def f():
    try:
        something()
    except NameError:
        # error: "Cannot raise object of type `Literal["oops!"]`"
        # error: "Cannot use object of type `def cause()` as an exception cause"
        raise "oops!" from cause


def g():
    # error: "Cannot raise `NotImplemented`"
    # error: "Cannot use object of type `Literal[42]` as an exception cause"
    raise NotImplemented from 42
```

Use instead:

```python
def something():
    raise NameError


def f():
    try:
        something()
    except NameError as e:
        raise RuntimeError("oops!") from e


def g():
    raise NotImplementedError from None
```

**References**


- [Python documentation: The `raise` statement](https://docs.python.org/3/reference/simple_stmts.html#raise)
- [Python documentation: Built-in Exceptions](https://docs.python.org/3/library/exceptions.html#built-in-exceptions)

## `invalid-raises-clause`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.37">0.0.1-alpha.37</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-raises-clause%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2609" target="_blank">View source</a>
</small>


**What it does**

Checks for a basedpython `raises` clause that does not describe a set of
exceptions.

**Why is this bad?**

Only a `BaseException` subclass can be raised, so a clause with no
exception in it can never be satisfied by anything the function does.

A type parameter in a clause stands for one type the caller chooses, so
it has to be declared an exception as well — a parameter with no bound
can be `int` as easily as `OSError`.

**Example**


```by
def f() raises int:  # error: `int` is not an exception
    ...

def g[T](value: T) raises T:  # error: `T@g` is not always an exception
    ...
```

## `invalid-regex`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.36">0.0.1-alpha.36</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-regex%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2881" target="_blank">View source</a>
</small>


**What it does**

Checks a literal regular expression passed to the `re` module: that it
compiles at all, and that every group a match is asked for exists in it.

**Why is this bad?**

The stubs type every `re` pattern as a plain `str`, so a pattern that
`re.compile` rejects, or a `m.group(3)` on a pattern with two groups,
only fails once the line runs.

**Example**


```py
import re

re.compile("(")  # error: missing ), unterminated subpattern at position 0

if m := re.match("(a)(b)", "ab"):
    m.group(3)  # error: No such group: 3
```

## `invalid-reified-type-param`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.62">0.0.62</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-reified-type-param%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4789" target="_blank">View source</a>
</small>


**What it does**

Checks for a basedpython `reified` type parameter declared somewhere
reification cannot happen.

**Why is this bad?**

Reification is a property of a *function* or a *class*: a function
rebuilds its closure at the call so the body sees the type argument as a
runtime value, and a class records it on the specialization its instances
are built from. A type alias and a `type def` have no such step — their
type parameters are erased — and neither has a class's keyword-variadic
pack, which a subscript has no way to supply. `reified` there promises a
runtime value that never arrives.

**Example**


```by
type Alias[reified T] = list[T]  # error: an alias's parameters are erased
```

## `invalid-repeated-underscore`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.83">0.0.83</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-repeated-underscore%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L758" target="_blank">View source</a>
</small>


**What it does**


Checks for a parameter list that repeats `_` in a shape the lowering has no python spelling for, and
for a read of `_` that may be one of those parameters.

**Why is this bad?**


Python refuses two parameters of one name, so every `_` after the first is given a name of its own.
That name is the lowering's rather than the author's, so a call reaches the parameter by position
alone: it is positional-only. Where that cannot be written, or would change a parameter the author
named, the lowering refuses the definition. Reported here, the refusal arrives while the file is
being checked rather than when it is transpiled.

**Examples**


Python's `/` makes every parameter before it positional-only, so a named parameter ahead of a
repeated `_` would stop being reachable by keyword:

```by
# error: [invalid-repeated-underscore]
def pair(a: int, _: int, b: int, _: int) -> int:
    return a + b
```

Writing the `/` says so, and is accepted:

```by
def explicit(a: int, _: int, b: int, _: int, /) -> int:
    return a + b
```

A repeated `_` after `*` is keyword-only, and only a keyword reaches it:

```by
# error: [invalid-repeated-underscore]
def keyword(_: int, *, _: int) -> None: ...
```

Python before 3.8 has no `/` at all, so a module targeting it cannot make a repeated `_`
positional-only, and every definition that needs the `/` is refused there.

A method that overrides one takes the names the overridden method gives those positions. A name the
body reads from an enclosing scope would then read the parameter instead. Refused, the override
keeps no names a caller of the base could pass by keyword, which is reported too:

```by
x = 1

class Base:
    def f(self, x: int, y: int) -> int:
        return x + y

class Override(Base):
    # error: [invalid-repeated-underscore]
    # error: [lost-keyword-for-regular-parameter]
    override def f(self, _: int, _: int) -> int:
        return x
```

Python binds `_` to only one of the parameters, the first, while ty reads a body as binding each `_`
in turn. A read of `_` would mean a different parameter to each, so it is reported, wherever the
parameters may be the binding it reads — in the body, in a nested function, lambda or comprehension,
and in `_ += 1`:

```by
def first(_: int, _: str) -> str:
    # error: [invalid-repeated-underscore]
    return _
```

A read that only a binding the body makes reaches reads that binding, and `del _` reads no value:

```by
def rebound(_: int, _: int) -> int:
    _ = 5
    return _
```

## `invalid-required-init`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-required-init%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5624" target="_blank">View source</a>
</small>


**What it does**

Checks for `@required_init` where it makes no promise: on a function that isn't a
class's own `__init__` or `__new__`, on a constructor another decorator turns into
something other than a function, on a protocol, a `TypedDict` or an enum, on a class
whose constructor a dynamic base may supply, and on a class whose constructor takes a
parameter that narrows with `Self`, which no subclass can take as the promise does.

**Why is this bad?**

The marker promises that every subclass of a class can be built with its constructor's
arguments. It says that on the class, or on the class's own constructor; anywhere else
it promises nothing, and the subclasses it was meant to bind aren't held to anything.

**Example**


```python
from basedpython_extensions import required_init

class A:
    @required_init  # error: not a constructor
    def build(self) -> None: ...
```

## `invalid-route-arguments`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-route-arguments%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L280" target="_blank">View source</a>
</small>


**What it does**

Checks the arguments a `{% url %}` passes against the route's own pattern,
and the arguments a route is reversed with in Python: the `args` and
`kwargs` of `reverse()` and `reverse_lazy()`, and what `redirect()` and
`resolve_url()` are given after the name.

**Why is this bad?**

Django raises `NoReverseMatch` when it renders the template or runs the
call, so the page 500s. A route's pattern names the arguments it takes and
the converter each of them goes through, so a missing, extra or misnamed
argument — and a literal the converter would reject — is a reversal that
cannot match.

Only a route whose whole pattern is known is checked, and a name several
routes share is reported only when none of them accepts the arguments.

In Python the arguments are held against the pattern and every pattern it
is included under, by their number where they are given by position and
by their names where they are given by name; a value is not checked.
Arguments that are not written out at the call (a variable, a `*args`)
are left alone, and so is a pattern Django's own reader does not reverse,
such as a regular expression with an alternation. Giving arguments both
by position and by name is reported whatever the route takes: Django
refuses the mix.

**Examples**

```django
{# path("<int:pk>/", detail, name="detail") #}
{% url 'detail' %}          {# error: `pk` is missing #}
{% url 'detail' pk='x' %}   {# error: `pk` goes through `int` #}
{% url 'detail' pk=1 %}     {# ok #}
```

```python
reverse("detail")                    # error: `detail` needs an argument named `pk`
reverse("detail", kwargs={"id": 1})  # error: `detail` takes no argument named `id`
redirect("detail", 1, 2)             # error: `detail` takes 1 argument, not 2
redirect("detail", pk=1)             # ok
```

## `invalid-route-handler`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-route-handler%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L574" target="_blank">View source</a>
</small>


**What it does**

Checks that the view a route names can take the arguments the route's
pattern gives it.

**Why is this bad?**

A route pattern names its arguments, and django hands each of them to the
view as a keyword argument. A view that names them differently, or does
not take them at all, raises `TypeError` when the url is requested — a
failure nothing reports until the page 500s.

Only a project whose url tree could be walked in full is checked, since a
route's arguments include the ones the patterns it is mounted behind
contribute. A view taking `*args` or `**kwargs` accepts anything and is
never reported, nor is one reached through a decorator the type checker
cannot see through. A class-based view is checked through the handler
methods it declares itself: what it inherits from django takes `**kwargs`.

**Examples**

```python
path("books/<int:pk>/", views.detail, name="detail")
```

```python
def detail(request, id): ...     # error: the route names `pk`
def detail(request): ...         # error: `pk` has nowhere to go
def detail(request, pk): ...     # ok
```

## `invalid-route-parameter-type`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-route-parameter-type%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L609" target="_blank">View source</a>
</small>


**What it does**

Checks the type a view declares for a route argument against the type the
route's converter produces.

**Why is this bad?**

A path converter parses the url before django calls the view:
`<int:pk>` hands the view an `int` and `<uuid:key>` a `uuid.UUID`. A view
declaring something else is annotated with a type its argument never has,
so everything written against the annotation is written against a value
that is not there.

Unlike [`invalid-route-handler`](#invalid-route-handler) this does not stop the request: django
calls the view and the wrong value arrives silently.
An unannotated parameter declares nothing and is never reported,
and neither is one matched by a regular expression, which goes through no
converter at all.

**Examples**

```python
path("books/<int:pk>/", views.detail, name="detail")
```

```python
def detail(request, pk: str): ...    # warning: the converter gives an `int`
def detail(request, pk: int): ...    # ok
```

## `invalid-serializer-field`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.8">0.0.8</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-serializer-field%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2331" target="_blank">View source</a>
</small>


**What it does**

Checks a field a drf serializer declares for what drf raises on as it serializes with it:
a `SerializerMethodField` whose method the serializer doesn't have.

**Why is this bad?**

drf reads the method a `SerializerMethodField` names, `get_<field>` unless `method_name=`
names another, off the serializer as it serializes an instance, and raises
`AttributeError` where there is none.

**Example**


```py
from rest_framework import serializers

class BookSerializer(serializers.Serializer):
    shout = serializers.SerializerMethodField()  # error: no method `get_shout`
```

Define the method:

```py
class BookSerializer(serializers.Serializer):
    shout = serializers.SerializerMethodField()

    def get_shout(self, obj) -> str:
        return str(obj).upper()
```

## `invalid-setting-value`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-setting-value%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2275" target="_blank">View source</a>
</small>


**What it does**

Checks the project's django settings module for a setting it gives a value django
refuses:

- `ALLOWED_HOSTS`, `INSTALLED_APPS`, `LOCALE_PATHS`, `SECRET_KEY_FALLBACKS` and the rest
  of the settings django's `Settings` requires to be a list or a tuple, given anything
  else
- `STATIC_URL` and `MEDIA_URL` given a url that doesn't end with a slash
- `AUTH_USER_MODEL` given a name not of the form `app_label.model_name`, where
  `django.contrib.auth` is installed
- a dotted path django imports, in `MIDDLEWARE`, `INSTALLED_APPS`, `WSGI_APPLICATION`,
  `TEMPLATES` and the other settings that name code by path, that names nothing python
  can import

**Why is this bad?**

django raises `ImproperlyConfigured` as it loads the settings for the first, and as it
sets up `django.contrib.auth` for the third, so no command, request or test runs. its
system checks refuse the second as `urls.E006`, which stops `manage.py`'s commands,
unless `SILENCED_SYSTEM_CHECKS` names the check. django raises as it imports a path that
names nothing: as it is set up for `INSTALLED_APPS`, before it serves a request for
`MIDDLEWARE`, and only as the feature that reads it runs for some, such as
`EMAIL_BACKEND` as it sends mail.

A path is resolved as python imports it in the project's environment, as
[`unresolved-import`](#unresolved-import) resolves an import. A module that may bind a name no statement of it
names, by a module `__getattr__` or by writing its globals by any name, is left alone, as
are the `OPTIONS` of a template backend other than django's own.

Only a value the settings module certainly holds once it has run is checked, at the
assignment that gives it: in the settings module, or in a module it takes the setting
from by `from .base import *`. A value read from the environment, given by a call that
can't be followed, or changed by an augmented assignment, is left alone.

**Example**


```py
# settings.py
ALLOWED_HOSTS = "*"  # error: django requires a list or a tuple
MIDDLEWARE = ["django.middleware.common.CorsMiddleware"]  # error: names nothing
```

Use a list, and a path that names the class:

```py
ALLOWED_HOSTS = ["*"]
MIDDLEWARE = ["corsheaders.middleware.CorsMiddleware"]
```

## `invalid-signal-receiver`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.8">0.0.8</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-signal-receiver%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2367" target="_blank">View source</a>
</small>


**What it does**

Checks a receiver connected to a django signal, by the `receiver` decorator or the
signal's `connect`, for a `**kwargs` parameter.

**Why is this bad?**

django's `Signal.connect` raises `ValueError` for a receiver that takes no `**kwargs`
under `DEBUG`, and `send()` passes every receiver `signal=`, `sender=` and the signal's
own arguments by keyword, so one that can't take them raises `TypeError` as the signal
is sent.

**Example**


```py
from django.db.models.signals import post_save
from django.dispatch import receiver

@receiver(post_save)
def on_save(sender, instance):  # error: takes no `**kwargs`
    ...
```

Take the rest of the arguments as `**kwargs`:

```py
@receiver(post_save)
def on_save(sender, instance, **kwargs):
    ...
```

## `invalid-static-resource`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.79">0.0.79</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-static-resource%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1100" target="_blank">View source</a>
</small>


**What it does**


Checks for basedpython static resource imports that cannot be read.

**Why is this bad?**


`import "data/config.yaml" as config` says the file is part of the program. A path that names
nothing, a path that names a place on one machine, a file in a format that is not `.json`, `.toml`,
`.yaml` or `.yml`, and a document the format's own parser rejects all leave the import with no value
to bind.

**Examples**


`main.by`:

```by
# error: [invalid-static-resource]
import "data/config.txt" as config

# error: [invalid-static-resource]
import "/etc/hosts.json" as hosts

# error: [invalid-static-resource]
import "data/missing.json" as missing
```

## `invalid-super-argument`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-super-argument%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1120" target="_blank">View source</a>
</small>


**What it does**


Detects `super()` calls where:

- the first argument is not a valid class literal, or
- the second argument is not an instance or subclass of the first argument.

**Why is this bad?**


`super(type, obj)` expects:

- the first argument to be a class,
- and the second argument to satisfy one of the following:
    - `isinstance(obj, type)` is `True`
    - `issubclass(obj, type)` is `True`

Violating this relationship will raise a `TypeError` at runtime.

**Examples**


```python
class A: ...


class B(A): ...


super(A, B())  # it's okay! `A` satisfies `isinstance(B(), A)`

# `A()` is not a class
super(A(), B())  # error

# `A()` does not satisfy `isinstance(A(), B)`
super(B, A())  # error
# `A` does not satisfy `issubclass(A, B)`
super(B, A)  # error
```

**References**


- [Python documentation: super()](https://docs.python.org/3/library/functions.html#super)

## `invalid-syntax-in-forward-annotation`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-syntax-in-forward-annotation%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fstring_annotation.rs#L32" target="_blank">View source</a>
</small>


**What it does**


Checks for string-literal annotations where the string cannot be parsed as a Python expression.

**Why is this bad?**


Type annotations are expected to be Python expressions that describe the expected type of a
variable, parameter, attribute or `return` statement.

Type annotations are permitted to be string-literal expressions, in order to enable forward
references to names not yet defined. However, it must be possible to parse the contents of that
string literal as a normal Python expression.

**Example**


```python
def foo() -> "instance of C":  # error
    return 42


class C: ...
```

Use instead:

```python
def foo() -> "C":
    return C()


class C: ...
```

**References**


- [Typing spec: The meaning of annotations](https://typing.python.org/en/latest/spec/annotations.html#the-meaning-of-annotations)
- [Typing spec: String annotations](https://typing.python.org/en/latest/spec/annotations.html#string-annotations)

## `invalid-template-expression`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-template-expression%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L489" target="_blank">View source</a>
</small>


**What it does**

Checks for a `{{ }}` or a tag's argument that Django cannot read as a
variable or a literal followed by its filters, and for a `{{ }}` or a
`{% %}` with nothing in it.

**Why is this bad?**

Django raises `TemplateSyntaxError` when it compiles the template, so the
page does not render at all.

A variable is a run of names joined by dots, none of which starts with an
underscore, and a string is closed by the quote that opened it. Anything
left over after the last filter is refused.

**Examples**

```django
{{ }}                      {# error: nothing to render #}
{{ user name }}            {# error: `name` cannot follow `user` #}
{{ user._meta }}           {# error: an attribute cannot start with `_` #}
{{ title|default:"none }}  {# error: the string is never closed #}
```

## `invalid-template-filter-arguments`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-template-filter-arguments%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L460" target="_blank">View source</a>
</small>


**What it does**

Checks that a filter in a Django template is given the argument its
function takes: none where the function has no parameter for one, and one
where that parameter has no default.

**Why is this bad?**

Django raises `TemplateSyntaxError` when it compiles the template, so the
page does not render at all.

What a filter takes is read from the function registered under its name,
in Django's `defaultfilters` or in a tag library of the project or of an
installed package. A filter whose function is wrapped by a decorator other
than Django's `stringfilter`, or whose library is not read in full, is not
checked. What the argument is worth is never checked.

**Examples**

```django
{{ title|upper:"x" }}          {# error: `upper` takes no argument #}
{{ title|default }}            {# error: `default` needs an argument #}
{{ title|truncatewords:3 }}    {# ok #}
```

## `invalid-template-tag-arguments`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-template-tag-arguments%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L413" target="_blank">View source</a>
</small>


**What it does**

Checks the arguments of Django's own template tags against what each
tag's compile function takes, and the arguments of a tag a library
registers with `simple_tag`, `inclusion_tag` or `simple_block_tag` against
the parameters of its function.

**Why is this bad?**

Django raises `TemplateSyntaxError` when it compiles the template, so the
page does not render at all.

A tag is Django's own by the library that registers it. One a library of
the project registers under the same name reads its arguments its own
way, and is not checked.

A `simple_tag` is checked the way Django's `parse_bits` checks it: too
many positional arguments, a keyword argument the function has no
parameter for or that is given twice, a positional argument after a
keyword one, and a parameter without a default that is given nothing. A
tag whose function is wrapped by a decorator, or whose library is not read
in full, is not checked.

Only what a tag's compile function refuses is reported, never what its
arguments are worth when the template renders: a variable that isn't
there, a route that doesn't exist, a format `{% now %}` can't use.

**Examples**

```django
{% block %}{% endblock %}             {# error: `block` takes a name #}
{% extends "a.html" "b.html" %}       {# error: `extends` takes one template #}
{% filter escape %}{% endfilter %}    {# error: `filter` does not take `escape` #}
{% for book %}{% endfor %}            {# error: `for` is written `for x in y` #}
{% if a and %}{% endif %}             {# error: not a condition `if` can read #}
{% with book %}{% endwith %}          {# error: `with` needs a `name=value` #}
{% include "a.html" only only %}      {# error: `include` takes `only` once #}
{% widthratio a b %}                  {# error: `widthratio` takes three values #}
{% load nope from i18n %}             {# error: `i18n` has no `nope` #}
{% translate %}                       {# error: nothing to translate #}
{% greet "a" "b" "c" %}               {# error: too many for `greet(name, punctuation)` #}
```

## `invalid-total-ordering`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-total-ordering%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5671" target="_blank">View source</a>
</small>


**What it does**


Checks for classes decorated with `@functools.total_ordering` that don't define any ordering method
(`__lt__`, `__le__`, `__gt__`, or `__ge__`).

**Why is this bad?**


The `@total_ordering` decorator requires the class to define at least one ordering method. If none
is defined, Python raises a `ValueError` at runtime.

**Example**


```python
from functools import total_ordering


# no ordering method defined
@total_ordering  # error
class MyClass:
    def __eq__(self, other: object) -> bool:
        return True
```

Use instead:

```python
from functools import total_ordering


@total_ordering
class MyClass:
    def __eq__(self, other: object) -> bool:
        return True

    def __lt__(self, other: "MyClass") -> bool:
        return True
```

## `invalid-type-alias-type`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.6">0.0.1-alpha.6</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-type-alias-type%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L942" target="_blank">View source</a>
</small>


**What it does**


Checks for the creation of invalid `TypeAliasType`s

**Why is this bad?**


There are several requirements that you must follow when creating a `TypeAliasType`.

**Examples**


```toml
[environment]
python-version = "3.12"
```

```python
from typing import TypeAliasType, TypeVar

IntOrStr = TypeAliasType("IntOrStr", int | str)  # okay
# TypeAliasType name must be a string
NewAlias = TypeAliasType(42, int)  # error

T = TypeVar("T")
GenericAlias = TypeAliasType("GenericAlias", list[T], type_params=(T,))  # okay
# TypeAliasType type parameters must be type variables
InvalidAlias = TypeAliasType("InvalidAlias", list[T], type_params=(list[T],))  # error
```

## `invalid-type-arguments`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.29">0.0.1-alpha.29</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-type-arguments%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1333" target="_blank">View source</a>
</small>


**What it does**


Checks for invalid type arguments in explicit type specialization.

**Why is this bad?**


Providing the wrong number of type arguments or type arguments that don't satisfy the type
variable's bounds or constraints will lead to incorrect type inference and may indicate a
misunderstanding of the generic type's interface.

**Examples**


Using legacy type variables:

```toml
[environment]
python-version = "3.12"
```

```python
from typing import Generic, TypeVar

T1 = TypeVar("T1", int, str)
T2 = TypeVar("T2", bound=int)


class Foo1(Generic[T1]): ...


class Foo2(Generic[T2]): ...


# bytes does not satisfy T1's constraints
Foo1[bytes]  # error
# str does not satisfy T2's bound
Foo2[str]  # error
```

Using PEP 695 type variables:

```python
class Foo[T]: ...


class Bar[T, U]: ...


# too many arguments
Foo[int, str]  # error
# too few arguments
Bar[int]  # error
```

## `invalid-type-checking-constant`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-type-checking-constant%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1129" target="_blank">View source</a>
</small>


**What it does**


Checks for a value other than `False` assigned to the `TYPE_CHECKING` variable, or an annotation not
assignable from `bool`.

**Why is this bad?**


The name `TYPE_CHECKING` is reserved for a flag that can be used to provide conditional code seen
only by the type checker, and not at runtime. Normally this flag is imported from `typing` or
`typing_extensions`, but it can also be defined locally. If defined locally, it must be assigned the
value `False` at runtime; the type checker will consider its value to be `True`. If annotated, it
must be annotated as a type that can accept `bool` values.

**Examples**


```python
TYPE_CHECKING: str  # error
TYPE_CHECKING = ""  # error
```

## `invalid-type-form`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-type-form%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1147" target="_blank">View source</a>
</small>


**What it does**


Checks for expressions that are used as [type expressions] but cannot validly be interpreted as
such.

**Why is this bad?**


Such expressions cannot be understood by ty. In some cases, they might raise errors at runtime.

**Examples**


```python
from typing import Annotated

# Int literals are not allowed in this context in type expressions
a: list[1]  # error
# `Annotated` expects at least two arguments
b: Annotated[int]  # error
```

[type expressions]: https://typing.python.org/en/latest/spec/annotations.html#type-and-annotation-expressions

## `invalid-type-guard-definition`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.11">0.0.1-alpha.11</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-type-guard-definition%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1165" target="_blank">View source</a>
</small>


**What it does**


Checks for type guard functions without a first non-self-like non-keyword-only non-variadic
parameter.

**Why is this bad?**


Type narrowing functions must accept at least one positional argument (non-static methods must
accept another in addition to `self`/`cls`).

Extra parameters are allowed. They can affect the narrowed type but are not narrowing targets.

**Examples**


```toml
[environment]
python-version = "3.13"
```

```python
from typing import TypeIs


# no parameter
def f() -> TypeIs[int]:  # error
    return True


# no positional arguments allowed
def f(*, v: object) -> TypeIs[int]:  # error
    return True


# expected variadic arguments
def f(*args: object) -> TypeIs[int]:  # error
    return True


class C:
    # only positional argument is `self`
    def f(self) -> TypeIs[int]:  # error
        return True
```

**Rule history**


- v0.0.106: The checks for incompatible `TypeIs` narrowings moved to [`disjoint-type-is-narrowing`](#disjoint-type-is-narrowing)
    and [`suspicious-type-is-narrowing`](#suspicious-type-is-narrowing).

## `invalid-type-variable-bound`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.15">0.0.15</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-type-variable-bound%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1213" target="_blank">View source</a>
</small>


**What it does**


Checks for [type variables][type variable] whose bounds reference type variables that are not in
scope where the bound is written.

**Why is this bad?**


A type parameter's bound may reference a type parameter that is already in scope *and* substituted
where the bound is used: an earlier entry in the same type parameter list, an entry in the list of a
function around a nested function, which calling the outer function settles, or — for a method — an
entry in its class's list, which binding the receiver settles.

Anything else has nothing to resolve to. A later entry is not yet in scope, a parameter is not in
scope inside its own bound, and a legacy `TypeVar` is declared by an assignment, so it has no list
to hold a position in. A nested class can see the type parameters around it, but they are never
substituted in it, so the reference would still be standing at every use of the generic. A variadic
pack's bound describes its members rather than the pack's own value, so it cannot reference a type
parameter at all.

**Examples**


```toml
[environment]
python-version = "3.12"
```

```python
from typing import TypeVar

# error: [invalid-type-variable-bound]
RecursiveT = TypeVar("RecursiveT", bound=list["RecursiveT"])
U = TypeVar("U")
# error: [invalid-type-variable-bound]
BoundT = TypeVar("BoundT", bound=U)


def f[T: list[T]](): ...  # error: [invalid-type-variable-bound]
def g[T: U, U](): ...  # error: [invalid-type-variable-bound]


# `U` precedes `T`, so `T`'s bound can name it
def h[U, T: U](x: U, y: T): ...


class Owner[U]:
    # the receiver settles `U`, so a method's bound can name it
    def narrow[T: U](self, x: T) -> U:
        return x

    # nothing settles `U` for a nested class
    class Inner[T: U]: ...  # error: [invalid-type-variable-bound]
```

[type variable]: https://docs.python.org/3/library/typing.html#typing.TypeVar

## `invalid-type-variable-constraints`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-type-variable-constraints%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1204" target="_blank">View source</a>
</small>


**What it does**


Checks that constrained [type variables] have at least two constraints and that none of their
constraints reference type variables.

**Why is this bad?**


A constrained type variable must have at least two constraints.

**Examples**


```toml
[environment]
python-version = "3.12"
```

```python
from typing import TypeVar

I = TypeVar("I", bound=int)
# constraint references `I`
S = TypeVar("S", list[I], int)  # error

# a constrained type variable needs at least two constraints
N = TypeVar("N", int)  # error


def f[T: (int,)](): ...  # error
```

Use instead:

```python
from typing import TypeVar

U = TypeVar("U", str, int)  # valid constrained TypeVar

# or

T = TypeVar("T", bound=str)  # valid bound TypeVar

V = TypeVar("V", list[int], int)  # valid constrained Type
```

**Rule history**


- v0.0.105: This rule now also reports legacy `TypeVar` instantiations with exactly one constraint.
    Previously, this rule only applied to PEP-695 type variables, and [`invalid-legacy-type-variable`](#invalid-legacy-type-variable)
    reported the error for legacy type variables.

[type variables]: https://docs.python.org/3/library/typing.html#typing.TypeVar

## `invalid-type-variable-default`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.17">0.0.17</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-type-variable-default%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1222" target="_blank">View source</a>
</small>


**What it does**


Checks for [type variables] whose default type is not compatible with the type variable's bound or
constraints.

**Why is this bad?**


If a type variable has a bound, the default must be assignable to that bound (see: [bound rules]).
If a type variable has constraints, the default must be one of the constraints (see:
[constraint rules]).

**Examples**


```toml
[environment]
python-version = "3.13"
```

```python
from typing import TypeVar

T = TypeVar("T", bound=str, default=int)  # error: [invalid-type-variable-default]
U = TypeVar("U", int, str, default=bytes)  # error: [invalid-type-variable-default]
```

[bound rules]: https://typing.python.org/en/latest/spec/generics.html#bound-rules
[constraint rules]: https://typing.python.org/en/latest/spec/generics.html#constraint-rules
[type variables]: https://docs.python.org/3/library/typing.html#typing.TypeVar

## `invalid-typed-dict-field`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.28">0.0.28</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-typed-dict-field%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5529" target="_blank">View source</a>
</small>


**What it does**


Detects invalid `TypedDict` field declarations.

**Why is this bad?**


`TypedDict` subclasses cannot redefine inherited fields incompatibly. Doing so breaks the subtype
guarantees that `TypedDict` inheritance is meant to preserve.

**Example**


```python
from typing import TypedDict


class Base(TypedDict):
    x: int


class Child(Base):
    x: str  # error: [invalid-typed-dict-field]
```

## `invalid-typed-dict-header`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.14">0.0.14</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-typed-dict-header%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5538" target="_blank">View source</a>
</small>


**What it does**


Detects errors in `TypedDict` class headers, such as unexpected arguments or invalid base classes.

**Why is this bad?**


The typing spec states that `TypedDict`s are not permitted to have custom metaclasses. Using `**`
unpacking in a `TypedDict` header is also prohibited by ty, as it means that ty cannot statically
determine whether keys in the `TypedDict` are intended to be required or optional.

**Example**


```python
from typing import TypedDict


class Meta(type): ...


class Foo(TypedDict, metaclass=Meta):  # error: [invalid-typed-dict-header]
    ...


def f(options: dict[str, object]):
    class Bar(TypedDict, **options):  # error: [invalid-typed-dict-header]
        ...
```

<a id="invalid-key"></a>

## `invalid-typed-dict-key`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.100">0.0.100</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22invalid-typed-dict-key%22+OR+%22invalid-key%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L630" target="_blank">View source</a>
</small>


**What it does**


Checks for invalid keys when accessing or assigning items on a `TypedDict`.

This rule flags invalid keys such as a misspelled string literal or an integer. If the rejected key
is a string whose value is unknown, ty reports [`non-literal-typed-dict-key`](#non-literal-typed-dict-key) instead.

**Why is this bad?**


Reading a missing key raises `KeyError`. Assigning to an undeclared key can silently add it to the
dictionary.

**Example**


```python
from typing import TypedDict


class Person(TypedDict):
    name: str
    age: int


alice = Person(name="Alice", age=30)

# KeyError: 'height'
print(f"The height of Alice is {alice['height']}")  # error
```

**Rule history**


- v0.0.100: ty used to have a rule called [`invalid-key`](#invalid-key) that covered [`invalid-typed-dict-key`](#invalid-typed-dict-key),
    [`unknown-typed-dict-constructor-key`](#unknown-typed-dict-constructor-key), and [`non-literal-typed-dict-key`](#non-literal-typed-dict-key).

    The old [`invalid-key`](#invalid-key) name is now an alias for [`invalid-typed-dict-key`](#invalid-typed-dict-key) only. If you previously
    had any configuration for [`invalid-key`](#invalid-key) specifically, you should go through the other two rules
    to see if you want to configure them in the same way.

## `invalid-typed-dict-statement`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-typed-dict-statement%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5520" target="_blank">View source</a>
</small>


**What it does**


Detects unsupported statements in `TypedDict` class bodies.

Supported statements must be one of the following:

- An annotated declaration (`x: int`, etc.)
- A `pass` statement
- A `...` expression
- A class or field docstring
- Or an `if` statement in which every statement in every branch is a supported `TypedDict` statement

**Why is this bad?**


A `TypedDict` class declaration exists primarily for type-checking purposes. At runtime,
"instantiating" a `TypedDict` simply creates an instance of `dict`. Any methods defined on the
class, or any values assigned to fields in the class body, will not be available on "instances" of
the `TypedDict`, and therefore likely indicate a mistake on the part of the author of the code.

**Example**


```python
from typing import TypedDict


class Foo(TypedDict):
    def bar(self):  # error: [invalid-typed-dict-statement]
        pass
```

## `invalid-variance-declaration`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.62">0.0.62</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-variance-declaration%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4816" target="_blank">View source</a>
</small>


**What it does**

Checks for a basedpython variance keyword (`in`, `out`, `in out`) that
the program does not honour: one on a type parameter that never
specializes, and one on a type alias that names a variance its expansion
does not have.

**Why is this bad?**

Variance says how two *specializations* relate. A function's type
parameter is solved afresh at each call and never specializes, and a
`type def` is erased before anything could observe one — so the keyword
decides nothing in either position. Reported rather than dropped, because
a keyword nothing checks reads as a promise that something does.

A generic class and a generic type alias both specialize and both keep
the keyword. An alias has no variance of its own — it relates exactly as
the type it expands to does — so its keyword is a claim about that
expansion, and a claim the expansion contradicts is reported too. A
class's own keyword is checked against its members by
[`invalid-generic-class`](#invalid-generic-class).

**Example**


```by
def f[out T](t: T) -> None: ...  # error: a function's `T` has no variance

type Alias[out T] = list[T]      # error: `list` is invariant
```

## `invalid-visibility`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.80">0.0.80</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-visibility%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1509" target="_blank">View source</a>
</small>


**What it does**

Checks for a visibility keyword written where it cannot do what it says.

**Why is this bad?**

A visibility keyword renames the member or symbol it is written on, since
that is the only enforcement python offers. Some names cannot be renamed
without changing what they mean: a dataclass field's name is its
constructor's keyword, an enum member's name is how the enum is looked up,
a `private` abstract method can never be overridden, and a dotted import
binds a package no rename can keep. The declaration would read as
restricted while doing something else.

The rename can also land on a name the class, a base class or a subclass
already stores another member under: `protected def m` is stored as `_m`,
so beside a `def _m` one of the two replaces the other at runtime while
the checker still sees both.

**Example**


```by
from dataclasses import dataclass

@dataclass
class Point:
    private x: int  # error: a dataclass field's name is its constructor's keyword
```

## `invalid-yield`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.25">0.0.25</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22invalid-yield%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L711" target="_blank">View source</a>
</small>


**What it does**


Detects `yield` and `yield from` expressions where the "yield" or "send" type is incompatible with
the generator function's annotated return type.

**Why is this bad?**


Yielding a value of a type that doesn't match the generator's declared yield type, or using
`yield from` with a sub-iterator whose yield or send type is incompatible, is a type error that may
cause downstream consumers of the generator to receive values of an unexpected type.

**Examples**


```python
from typing import Iterator


def gen() -> Iterator[int]:
    yield "not an int"  # error: [invalid-yield]
```

## `isinstance-against-protocol`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.14">0.0.14</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22isinstance-against-protocol%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L639" target="_blank">View source</a>
</small>


**What it does**


Reports invalid runtime checks against `Protocol` classes. This includes explicit calls
`isinstance()`/`issubclass()` against non-runtime-checkable protocols, `issubclass()` calls against
protocols that have non-method members, and implicit `isinstance()` checks against
non-runtime-checkable protocols via pattern matching.

**Why is this bad?**


These calls (implicit or explicit) raise `TypeError` at runtime.

**Examples**


```python
from typing_extensions import Protocol, runtime_checkable


class HasX(Protocol):
    x: int


@runtime_checkable
class HasY(Protocol):
    y: int


def f(arg: object, arg2: type):
    # not runtime-checkable
    isinstance(arg, HasX)  # error: [isinstance-against-protocol]
    # not runtime-checkable
    issubclass(arg2, HasX)  # error: [isinstance-against-protocol]


def g(arg: object):
    match arg:
        # not runtime-checkable
        case HasX():  # error: [isinstance-against-protocol]
            pass


def h(arg2: type):
    isinstance(arg2, HasY)  # fine (runtime-checkable)

    # `HasY` is runtime-checkable, but has non-method members,
    # so it still can't be used in `issubclass` checks)
    issubclass(arg2, HasY)  # error: [isinstance-against-protocol]
```

**References**


- [Typing documentation: `@runtime_checkable`](https://docs.python.org/3/library/typing.html#typing.runtime_checkable)

## `isinstance-against-typed-dict`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.15">0.0.15</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22isinstance-against-typed-dict%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L648" target="_blank">View source</a>
</small>


**What it does**


Reports runtime checks against `TypedDict` classes. This includes explicit calls to
`isinstance()`/`issubclass()` and implicit checks performed by `match` class patterns.

**Why is this bad?**


Using a `TypedDict` class in these contexts raises `TypeError` at runtime.

**Examples**


```python
from typing_extensions import TypedDict


class Movie(TypedDict):
    name: str
    director: str


def f(arg: object, arg2: type):
    isinstance(arg, Movie)  # error: [isinstance-against-typed-dict]
    issubclass(arg2, Movie)  # error: [isinstance-against-typed-dict]


def g(arg: object):
    match arg:
        case Movie():  # error: [isinstance-against-typed-dict]
            pass
```

**References**


- [Typing specification: `TypedDict`](https://typing.python.org/en/latest/spec/typeddict.html)

## `iteration-over-character`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.36">0.0.1-alpha.36</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22iteration-over-character%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4950" target="_blank">View source</a>
</small>


**What it does**

Checks for iteration over a basedpython `Character` (a single-character string).

**Why is this bad?**

A `Character` always has a length of exactly 1, so iterating over it yields a
single element — the `Character` itself. Code that does this almost always
meant to iterate over the enclosing string instead, or believed the value
was a longer string.

**Example**


```by
def f(s: str):
    first = s[0]
    for c in first:  # warning: iterating over a `Character`
        ...
```

## `lost-keyword-for-regular-parameter`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.100">0.0.100</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22lost-keyword-for-regular-parameter%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5653" target="_blank">View source</a>
</small>


**What it does**


Detects method overrides that rename a positional-or-keyword parameter or make it positional-only.

**Why is this bad?**


Code that uses the base class's interface can pass the argument by keyword. The same call may raise
`TypeError` on an instance of the subclass.

**Example**


```python
class Base:
    def scale(self, factor: int) -> int:
        return factor * 2


class Wrong1(Base):
    # error: [lost-keyword-for-regular-parameter]
    def scale(self, multiplier: int) -> int:
        return multiplier * 3


class Wrong2(Base):
    # error: [lost-keyword-for-regular-parameter]
    def scale(self, factor: int, /) -> int:
        return factor * 3


def scale_by_two(obj: Base) -> int:
    return obj.scale(factor=2)


scale_by_two(Wrong1())  # Raise TypeError
scale_by_two(Wrong2())  # Raise TypeError
```

To fix this, rename `multiplier` to `factor` in `Wrong1.scale`, or remove the positional-only
modifier `/` in `Wrong2.scale`.

**See also**


- [`incompatible-method-override`](#incompatible-method-override) reports other signature incompatibilities, such as a narrower
    parameter type or an incompatible return type, even when the override also drops a keyword name.

## `marked-fixture`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.4">0.0.4</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22marked-fixture%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3043" target="_blank">View source</a>
</small>


**What it does**

Checks for a pytest mark applied to a fixture, above or below `@pytest.fixture`, where
the installed pytest is 9.0 or later. A fixture is checked where importing its module
certainly defines it: at the top of the module or of a class body in it, outside any other
statement, in a module whose import may not skip.

**Why is this bad?**

A mark does nothing to a fixture, and pytest 9 refuses one as it is applied: importing the
module fails, and pytest runs none of the tests that need it. pytest 8 warns instead.

**Example**


```py
import pytest

@pytest.mark.usefixtures("database")  # error: [marked-fixture]
@pytest.fixture
def user(): ...
```

## `mismatched-enum-name`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.108">0.0.108</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22mismatched-enum-name%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L974" target="_blank">View source</a>
</small>


**What it does**


Checks whether the class name passed to a functional enum constructor, such as `Enum`, `IntEnum`, or
`Flag`, differs from the assigned variable's name.

This rule is only applied if ty infers a string literal type for the class name argument.

In a class body, the expected name is the variable's name qualified by the names of the enclosing
classes, back to the nearest function or the module: `"Config.Color"` for `Color` in `class Config`.
That is the name pickle finds a class attribute by. A function's locals are found by no name, so in
a function, and in a class a function defines, the path starts over. This applies under
`analysis.qualified-class-attribute-names`, which the `ty-compatible` preset turns off, leaving the
variable's name alone expected.

**Why is this bad?**


A mismatched name can be a typo and can make an enum's runtime representation confusing.

**Default level**


This rule is disabled by default because enum names are not required to match their assigned
variables, and sometimes the preferred `__repr__` for an enum may include non-identifier characters.

Enable this rule to enforce consistent enum naming.

**Examples**


```toml
[analysis]
qualified-class-attribute-names = true
```

```python
from enum import Enum

# error: [mismatched-enum-name] "Expected "Color", got "Colour""
Color = Enum("Colour", "RED BLUE")
```

In a class body, use the qualified name:

```python
from enum import Enum


class Config:
    # error: [mismatched-enum-name] "Expected "Config.Color", got "Color""
    Color = Enum("Color", "RED BLUE")
    Shade = Enum("Config.Shade", "LIGHT DARK")
```

**Fix safety**


This rule's autofix is always marked as unsafe because the runtime name may intentionally differ
from the variable name.

**Rule history**


- v0.0.108: Split out from `mismatched-type-name`.

## `mismatched-namedtuple-name`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.108">0.0.108</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22mismatched-namedtuple-name%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L983" target="_blank">View source</a>
</small>


**What it does**


Checks whether the `typename` passed to `typing.NamedTuple` or `collections.namedtuple` differs from
the assigned variable's name.

This rule is only applied if ty infers a string literal type for the `typename` argument.

**Why is this bad?**


A mismatched name can be a typo and can make a namedtuple's runtime representation confusing.

**Default level**


This rule is disabled by default because namedtuple names are not required to match their assigned
variables.

Enable this rule to enforce consistent namedtuple naming.

**Examples**


```python
from collections import namedtuple
from typing import NamedTuple

# error: [mismatched-namedtuple-name] "Expected "Point", got "Vector""
Point = NamedTuple("Vector", [("x", int)])
# error: [mismatched-namedtuple-name] "Expected "Pair", got "Coordinates""
Pair = namedtuple("Coordinates", "x y")
```

**Fix safety**


This rule's autofix is always marked as unsafe because the runtime name may intentionally differ
from the variable name.

**See also**


[`invalid-named-tuple`](#invalid-named-tuple) is emitted on namedtuples that will actually lead to exceptions being raised
at runtime, due to a `typename` that is either an invalid identifier or a keyword.

**Rule history**


- v0.0.108: Split out from `mismatched-type-name`.

## `mismatched-newtype-name`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.108">0.0.108</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22mismatched-newtype-name%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L992" target="_blank">View source</a>
</small>


**What it does**


Checks whether the name passed to `NewType` differs from the assigned variable, or if ty cannot
determine the value of a string passed to the `name` argument.

In a class body, the expected name is the variable's name qualified by the names of the enclosing
classes, back to the nearest function or the module: `"Config.UserId"` for `UserId` in
`class Config`. That is the name pickle finds a class attribute by. A function's locals are found by
no name, so in a function, and in a class a function defines, the path starts over. This applies
under `analysis.qualified-class-attribute-names`, which the `ty-compatible` preset turns off,
leaving the variable's name alone expected.

**Why is this bad?**


The `name` argument sets the newtype's `__name__`. A typo can make the type appear under an
unexpected name in diagnostics.

**Examples**


```toml
[analysis]
qualified-class-attribute-names = true
```

```python
from typing import NewType

# error: "Expected "UserId", got "Id""
UserId = NewType("Id", int)


def f(x: str):
    # error: "Cannot verify that a value of type `str` matches "Id""
    Id = NewType(x, int)
```

In a class body, use the qualified name:

```python
from typing import NewType


class Config:
    # error: "Expected "Config.UserId", got "UserId""
    UserId = NewType("UserId", int)
    GroupId = NewType("Config.GroupId", int)
```

**Fix safety**


This rule's autofix is usually marked as safe. ty marks it as unsafe if either of the following
conditions holds:

- The definition is outside module scope in a non-stub file. Changing the name can break pickling in
    these scenarios.
- The `name` argument is more complex than a single string literal or a simple variable name like
    `x`. Replacing a more complex expression can remove comments between adjacent literals or skip
    side effects.

**Rule history**


- v0.0.108: Split out from `mismatched-type-name`.

## `mismatched-paramspec-name`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.108">0.0.108</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22mismatched-paramspec-name%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1001" target="_blank">View source</a>
</small>


**What it does**


Checks whether the name passed to `ParamSpec` differs from the assigned variable, or if ty cannot
determine the value of a string passed to the `name` argument.

In a class body, the expected name is the variable's name qualified by the names of the enclosing
classes, back to the nearest function or the module: `"Config.P"` for `P` in `class Config`. That is
the name pickle finds a class attribute by. A function's locals are found by no name, so in a
function, and in a class a function defines, the path starts over. This applies under
`analysis.qualified-class-attribute-names`, which the `ty-compatible` preset turns off, leaving the
variable's name alone expected.

**Why is this bad?**


The `name` argument identifies the parameter specification in a callable's signature. A mismatch can
make it harder to connect that signature to the definition.

**Examples**


```toml
[analysis]
qualified-class-attribute-names = true
```

```python
from typing import ParamSpec

# error: "Expected "P", got "Q""
P = ParamSpec("Q")


def f(x: str):
    # error: "Cannot verify that a value of type `str` matches "Q""
    Q = ParamSpec(x)
```

In a class body, use the qualified name:

```python
from typing import ParamSpec


class Config:
    # error: "Expected "Config.P", got "P""
    P = ParamSpec("P")
    Q = ParamSpec("Config.Q")
```

**Fix safety**


This rule's autofix is usually marked as safe. ty marks it as unsafe if either of the following
conditions holds:

- The definition is outside module scope in a non-stub file. Changing the name can break pickling in
    these scenarios.
- The `name` argument is more complex than a single string literal or a simple variable name like
    `x`. Replacing a more complex expression can remove comments between adjacent literals or skip
    side effects.

**Rule history**


- v0.0.108: Split out from `mismatched-type-name`.

## `mismatched-sentinel-name`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.87">0.0.87</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22mismatched-sentinel-name%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1046" target="_blank">View source</a>
</small>


**What it does**


Checks for `builtins.sentinel` and `typing_extensions.Sentinel` definitions whose `name` argument
does not match the variable they are assigned to. In a class body, the expected name is the
variable's name qualified by the names of the enclosing classes, such as `"Container.UNSET"` for
`UNSET` in `class Container`. That is the name pickle finds a class attribute by. This applies under
`analysis.qualified-class-attribute-names`, which the `ty-compatible` preset turns off, leaving the
variable's name alone or its full class path expected.

**Why is this bad?**


A mismatched name can be a typo and can make a sentinel's runtime representation confusing.

**Default level**


This rule is disabled by default because sentinel names are not required to match their assigned
variables, and sometimes the preferred `__repr__` for a sentinel may include non-identifier
characters.

Enable this rule to enforce consistent sentinel naming.

**Examples**


```toml
[analysis]
qualified-class-attribute-names = true
```

```python
from typing_extensions import Sentinel

MISSING = Sentinel("OTHER")  # error: [mismatched-sentinel-name]


class Container:
    UNSET = Sentinel("UNSET")  # error: [mismatched-sentinel-name]
```

Use a matching name instead, qualified by the class path in a class body:

```python
from typing_extensions import Sentinel

MISSING = Sentinel("MISSING")


class Container:
    UNSET = Sentinel("Container.UNSET")
```

**Fix safety**


This rule's autofix is always marked as unsafe because the runtime name may intentionally differ
from the variable name.

## `mismatched-type-alias-name`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.108">0.0.108</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22mismatched-type-alias-name%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1010" target="_blank">View source</a>
</small>


**What it does**


Checks whether the name passed to `TypeAliasType` differs from the assigned variable, or if ty
cannot determine the value of a string passed to the `name` argument.

In a class body, the expected name is the variable's name qualified by the names of the enclosing
classes, back to the nearest function or the module: `"Config.UserId"` for `UserId` in
`class Config`. That is the name pickle finds a class attribute by. A function's locals are found by
no name, so in a function, and in a class a function defines, the path starts over. This applies
under `analysis.qualified-class-attribute-names`, which the `ty-compatible` preset turns off,
leaving the variable's name alone expected.

**Why is this bad?**


A mismatched name can be a typo and can make a type alias's runtime representation confusing.

**Examples**


```toml
[analysis]
qualified-class-attribute-names = true
```

```python
from typing_extensions import TypeAliasType

# error: "Expected "UserId", got "Id""
UserId = TypeAliasType("Id", int)


def f(x: str):
    # error: "Cannot verify that a value of type `str` matches "Id""
    Id = TypeAliasType(x, int)
```

In a class body, use the qualified name:

```python
from typing_extensions import TypeAliasType


class Config:
    # error: "Expected "Config.UserId", got "UserId""
    UserId = TypeAliasType("UserId", int)
    GroupId = TypeAliasType("Config.GroupId", int)
```

**Fix safety**


This rule's autofix is usually marked as safe. ty marks it as unsafe if either of the following
conditions holds:

- The definition is outside module scope in a non-stub file. Changing the name can break pickling in
    these scenarios.
- The `name` argument is more complex than a single string literal or a simple variable name like
    `x`. Replacing a more complex expression can remove comments between adjacent literals or skip
    side effects.

**Rule history**


- v0.0.108: Split out from `mismatched-type-name`.

## `mismatched-typeddict-name`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.108">0.0.108</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22mismatched-typeddict-name%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1019" target="_blank">View source</a>
</small>


**What it does**


Checks whether the name passed to the functional form of `TypedDict` differs from the assigned
variable, or if ty cannot determine the value of a string passed to the `typename` argument.

In a class body, the expected name is the variable's name qualified by the names of the enclosing
classes, back to the nearest function or the module: `"Config.Movie"` for `Movie` in `class Config`.
That is the name pickle finds a class attribute by. A function's locals are found by no name, so in
a function, and in a class a function defines, the path starts over. This applies under
`analysis.qualified-class-attribute-names`, which the `ty-compatible` preset turns off, leaving the
variable's name alone expected.

**Why is this bad?**


A mismatched name can be a typo and can make a `TypedDict`'s runtime representation confusing.

**Examples**


```toml
[analysis]
qualified-class-attribute-names = true
```

```python
from typing import TypedDict

# error: "Expected "Movie", got "Film""
Movie = TypedDict("Film", {"title": str})


def f(x: str):
    # error: "Cannot verify that a value of type `str` matches "Film""
    Film = TypedDict(x, {"title": str})
```

In a class body, use the qualified name:

```python
from typing import TypedDict


class Config:
    # error: "Expected "Config.Movie", got "Movie""
    Movie = TypedDict("Movie", {"title": str})
    Show = TypedDict("Config.Show", {"title": str})
```

**Fix safety**


This rule's autofix is usually marked as safe. ty marks it as unsafe if either of the following
conditions holds:

- The definition is outside module scope in a non-stub file. Changing the name can break pickling in
    these scenarios.
- The `typename` argument is more complex than a single string literal or a simple variable name
    like `x`. Replacing a more complex expression can remove comments between adjacent literals or
    skip side effects.

**Rule history**


- v0.0.108: Split out from `mismatched-type-name`.

## `mismatched-typevar-name`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.108">0.0.108</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22mismatched-typevar-name%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1028" target="_blank">View source</a>
</small>


**What it does**


Checks whether the name passed to `TypeVar` differs from the assigned variable, or if ty cannot
determine the value of a string passed to the `name` argument.

In a class body, the expected name is the variable's name qualified by the names of the enclosing
classes, back to the nearest function or the module: `"Config.T"` for `T` in `class Config`. That is
the name pickle finds a class attribute by. A function's locals are found by no name, so in a
function, and in a class a function defines, the path starts over. This applies under
`analysis.qualified-class-attribute-names`, which the `ty-compatible` preset turns off, leaving the
variable's name alone expected.

**Why is this bad?**


A mismatched name can be a typo and can make a `TypeVar`'s runtime representation confusing.

**Examples**


```toml
[analysis]
qualified-class-attribute-names = true
```

```python
from typing import TypeVar

# error: "Expected "T", got "U""
T = TypeVar("U")


def f(x: str):
    # error: "Cannot verify that a value of type `str` matches "U""
    U = TypeVar(x)
```

In a class body, use the qualified name:

```python
from typing import TypeVar


class Config:
    # error: "Expected "Config.T", got "T""
    T = TypeVar("T")
    U = TypeVar("Config.U")
```

**Fix safety**


This rule's autofix is usually marked as safe. ty marks it as unsafe if either of the following
conditions holds:

- The definition is outside module scope in a non-stub file. Changing the name can break pickling in
    these scenarios.
- The `name` argument is more complex than a single string literal or a simple variable name like
    `x`. Replacing a more complex expression can remove comments between adjacent literals or skip
    side effects.

**Rule history**


- v0.0.108: Split out from `mismatched-type-name`.

## `mismatched-typevartuple-name`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.108">0.0.108</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22mismatched-typevartuple-name%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1037" target="_blank">View source</a>
</small>


**What it does**


Checks whether the name passed to `TypeVarTuple` differs from the assigned variable, or if ty cannot
determine the value of a string passed to the `name` argument.

In a class body, the expected name is the variable's name qualified by the names of the enclosing
classes, back to the nearest function or the module: `"Config.Ts"` for `Ts` in `class Config`. That
is the name pickle finds a class attribute by. A function's locals are found by no name, so in a
function, and in a class a function defines, the path starts over. This applies under
`analysis.qualified-class-attribute-names`, which the `ty-compatible` preset turns off, leaving the
variable's name alone expected.

**Why is this bad?**


A mismatched name can be a typo and can make a `TypeVarTuple`'s runtime representation confusing.

**Examples**


```toml
[analysis]
qualified-class-attribute-names = true
```

```python
from typing_extensions import TypeVarTuple

# error: "Expected "Ts", got "Us""
Ts = TypeVarTuple("Us")


def f(x: str):
    # error: "Cannot verify that a value of type `str` matches "Us""
    Us = TypeVarTuple(x)
```

In a class body, use the qualified name:

```python
from typing_extensions import TypeVarTuple


class Config:
    # error: "Expected "Config.Ts", got "Ts""
    Ts = TypeVarTuple("Ts")
    Us = TypeVarTuple("Config.Us")
```

**Fix safety**


This rule's autofix is usually marked as safe. ty marks it as unsafe if either of the following
conditions holds:

- The definition is outside module scope in a non-stub file. Changing the name can break pickling in
    these scenarios.
- The `name` argument is more complex than a single string literal or a simple variable name like
    `x`. Replacing a more complex expression can remove comments between adjacent literals or skip
    side effects.

**Rule history**


- v0.0.108: Split out from `mismatched-type-name`.

## `misplaced-dependency`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.39">0.0.1-alpha.39</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22misplaced-dependency%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5311" target="_blank">View source</a>
</small>


**What it does**


Checks for imports, from code the project ships, of a distribution declared
only in a dependency group.

**Why is this bad?**


A dependency group is for the people working on the project, not the people
installing it. Nothing installs one alongside the project, so an import of
one from shipped code raises `ModuleNotFoundError` for every user — and
never for the person who wrote it, whose environment has the whole group.

**Examples**


```toml
[project]
name = "my-lib"
dependencies = ["requests"]

[dependency-groups]
dev = ["pytest"]
```

```python
# src/my_lib/fixtures.py
import pytest  # error: [misplaced-dependency]
```

The same import from `tests/` is fine: tests are not shipped.

**Configuration**


Which files ship is derived from the name the project gives itself — a
project named `my-lib` ships the module `my_lib` — and can be stated
outright when that is not right:

```toml
[tool.ty.analysis]
shipped-modules = ["my_lib", "my_lib_plugins"]
```

A file's groups can also be set directly, which overrides the derivation:

```toml
[[tool.ty.overrides]]
include = ["src/my_lib/_dev_only/**"]

[tool.ty.overrides.analysis]
dependency-groups = ["*"]
```

A project that does not name itself ships nothing this check can identify,
and nothing is reported.

## `misplaced-overload-decorator`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.100">0.0.100</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22misplaced-overload-decorator%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L6142" target="_blank">View source</a>
</small>


**What it does**


Checks for `@final` or `@override` decorators applied to the wrong definition of an overloaded
method. If the overload set has an implementation function, put the decorator on the implementation.
Otherwise, e.g. in a stub file, put the decorator on the first overload.

**Why is this bad?**


These decorators apply to the whole method. Placing one on an individual overload suggests that only
that overload is final or overrides a superclass method.

**Example**


```pyi
from typing_extensions import overload, override

class Decoder:
    def decode(self, data: bytes) -> str: ...

class BatchDecoder(Decoder):
    @overload
    def decode(self, data: bytes) -> str: ...
    @overload
    @override
    def decode(self, data: list[bytes]) -> list[str]: ...  # error
```

Move `@override` to the first overload of `BatchDecoder.decode`.

**References**


- [Typing specification: Invalid overload definitions](https://typing.python.org/en/latest/spec/overload.html#invalid-overload-definitions)

## `misplaced-template-tag`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22misplaced-template-tag%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L381" target="_blank">View source</a>
</small>


**What it does**

Checks for a tag written where Django does not take it: an `{% extends %}`
that is not the first tag of its template, that is written twice or that
is inside another tag, and an `{% else %}`, `{% elif %}` or `{% empty %}`
where the tag open there does not take one.

**Why is this bad?**

Django raises `TemplateSyntaxError` when it compiles the template, so the
page does not render at all.

Text and `{# #}` comments may come before an `{% extends %}`. Anything
else, a `{% load %}` and a `{% comment %}` included, may not.

An `{% else %}` belongs to the `{% if %}` or `{% ifchanged %}` it is
directly inside, an `{% elif %}` to an `{% if %}` that has not reached its
`{% else %}`, and an `{% empty %}` to a `{% for %}`.

**Examples**

```django
{% load i18n %}
{% extends "base.html" %}    {# error: `extends` must come first #}

{% if user %}a{% else %}b{% elif staff %}c{% endif %}    {# error: `elif` after `else` #}
```

## `missing-argument`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-argument%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1240" target="_blank">View source</a>
</small>


**What it does**


Checks for missing required arguments in a call.

**Why is this bad?**


Failing to provide a required argument will raise a `TypeError` at runtime.

**Examples**


```python
def func(x: int): ...


# TypeError: func() missing 1 required positional argument: 'x'
func()  # error
```

<a id="unresolved-attribute"></a>

## `missing-attribute`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22missing-attribute%22+OR+%22unresolved-attribute%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5243" target="_blank">View source</a>
</small>


**What it does**


Checks for references to attributes that ty cannot find on the object's type. For a union, this rule
applies when every member lacks the attribute. If only some members lack it, ty reports
[`missing-union-attribute`](#missing-union-attribute).

**Why is this bad?**


Accessing an unbound attribute will raise an `AttributeError` at runtime. An unresolved attribute is
not guaranteed to exist from the type alone, so this could also indicate that the object is not of
the type that the user expects.

**Examples**


```python
class A: ...


# AttributeError: 'A' object has no attribute 'foo'
A().foo  # error
```

**Rule history**


- v0.0.100: ty used to have a rule called [`unresolved-attribute`](#unresolved-attribute) that covered both
    [`missing-attribute`](#missing-attribute) and [`missing-union-attribute`](#missing-union-attribute).

    The old [`unresolved-attribute`](#unresolved-attribute) name is now an alias for [`missing-attribute`](#missing-attribute) only. If you
    previously had any configuration for [`unresolved-attribute`](#unresolved-attribute) specifically, you should go through
    [`missing-union-attribute`](#missing-union-attribute) to see if you want to configure it in the same way.

## `missing-context-argument`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.61">0.0.61</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-context-argument%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4594" target="_blank">View source</a>
</small>


**What it does**

Checks for calls that leave a basedpython `context` parameter unfilled:
no explicit argument matches it and no `context` declaration in scope
has a type assignable to it. A decoration is also reported, because it
is a call with no argument list to supply the value in.

**Why is this bad?**

A `context` parameter has no default — the call raises `TypeError` at
runtime unless something supplies the argument. One that does have a
default quietly takes it instead of the ambient value the declaration
promised.

**Examples**

```python
def f(a: int, context b: str): ...

f(1)                  # error: no context value in scope
context s = "hello"
f(1)                  # ok — `s` is passed implicitly

def deco(fn: (...) -> object, context b: str = "d") -> object: ...

@deco                 # error: `b` cannot be filled at a decoration
def g(): ...
```

## `missing-direct-dependency`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> ·
Preview (since <a href="https://github.com/astral-sh/ty/releases/tag/0.0.76">0.0.76</a>) ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-direct-dependency%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5399" target="_blank">View source</a>
</small>


**What it does**


Checks for imports from installable packages that the current project or PEP 723 script does not
declare as direct dependencies.

The name used in dependency declarations can differ from the import name: for example, the `pillow`
package is imported as `PIL`.

**Why is this bad?**


A dependency can be installed because another package requires it. Importing that dependency without
declaring it makes your code rely on another package's dependency list. If that package removes the
dependency, your imports can fail.

Declare the packages that provide your imports in `project.dependencies` or
`project.optional-dependencies` in `pyproject.toml`. Non-package files, such as tests and
development scripts, can also use dependencies declared in dependency groups.

See uv's [guide to managing dependencies](https://docs.astral.sh/uv/concepts/projects/dependencies/)
for how to add these declarations.

**Rule status**


This rule is disabled by default and requires uv 0.13.2 or newer.

For projects, set `project-manager.project = "uv"` in your ty configuration and use an existing,
synchronized environment. Running [`uv check`](https://docs.astral.sh/uv/reference/cli/#uv-check)
synchronizes the environment automatically before invoking ty, unless `--no-sync` is passed. For
these checks, ty reads the dependency graph and module ownership returned by `uv workspace metadata`
without changing installed packages. uv may update the lockfile to match the current dependency
declarations.

For PEP 723 scripts, set `project-manager.script = "uv"` in your ty configuration. ty synchronizes
each script's environment and checks imports against its inline `dependencies` list. Declarations
and environments from the enclosing workspace or other scripts do not apply.

**Known limitations**


Imports guarded by `TYPE_CHECKING` are not reported because they are not executed at runtime. They
can use development-only dependencies, such as type stub packages, without requiring those packages
as runtime dependencies.

ty skips imports replaced with `Any` by `analysis.replace-imports-with-any`.

Standard-library imports and imports whose owning package cannot be identified unambiguously are
also not reported.

Imports of [namespace packages](https://docs.python.org/3/reference/import.html#namespace-packages)
themselves, such as `import ns`, are not reported: the namespace can contain modules from several
installable packages. Imports of their submodules, such as `import ns.child`, are checked when the
owning package is known. An `__init__.pyi` stub does not change this distinction.

Native packages that ty can resolve only as namespace packages at runtime are also skipped. For
other native modules, ty can use stubs to resolve the import and uv's ownership map to identify
which package to declare.

Some editable installations add the whole project directory to Python's import path, making both
package code and files such as `tests/test_app.py` importable. If uv does not identify which modules
belong to the installable package, ty allows dependency-group imports throughout that directory,
including in package code, to avoid incorrectly flagging imports in tests and scripts.

**Examples**


With `requests` as a direct dependency, `urllib3` may also be installed because `requests` depends
on it:

```python {data-mdtest="ignore"}
import requests
import urllib3  # error: [missing-direct-dependency]
```

Add `urllib3` to `project.dependencies` if your code imports it directly.

## `missing-framework-stubs`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.4">0.0.1-alpha.4</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-framework-stubs%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1732" target="_blank">View source</a>
</small>


**What it does**

Checks for imports of frameworks that ship no inline type annotations
when their external PEP 561 stubs package is not installed.

**Why is this bad?**

Without the stubs package the framework's types resolve from its untyped
runtime source, so most framework-aware checking silently degrades to
`Unknown`. Installing the stubs package restores precise types.

**Example**


```py
from django.db import models  # warning: install `django-stubs` for precise types
```

## `missing-function-body`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.81">0.0.81</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-function-body%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L738" target="_blank">View source</a>
</small>


**What it does**


Checks for a `def` written with no body at all, in a position that needs an implementation.

**Why is this bad?**


A `def` with no body declares a signature. The lowering fills in `: ...`, so the function exists and
returns `None`. That is what a declaration means in a stub file; anywhere else it is an
implementation that was never written, silently stood in for by one that does nothing.

A body may be left out where a declaration is what the position asks for:

- in a stub file
- in an `if TYPE_CHECKING` block
- as a member of a protocol class
- as an `abstract def`, or an `@abstractmethod`-decorated method
- as an overload declaration, written `@overload` or as a run of same-name `def`s

An `init(...)` may also be written without a body: what it does is store the attribute parameters it
declares, and that body is built for it.

**Examples**


```by
def parse(s: str) -> int  # ok: the run below makes this an overload declaration
def parse(s: bytes) -> int
def parse(s):
    return int(s)

# error: [missing-function-body]
def lookup() -> int
```

A function that is meant to do nothing says so with a body of its own:

```by
def ignore(event: str): ...
```

## `missing-method-receiver`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.72">0.0.72</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-method-receiver%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4758" target="_blank">View source</a>
</small>


**What it does**

Checks for a decorated method whose decorator returns a callable with no parameter
for the instance.

**Why is this bad?**

A `def` in a class is read as a method, so a call through an instance passes the
instance first. A callable that takes no positional argument raises a `TypeError`
on every such call.

**Example**


```by
def constant(fn: object) -> () -> int:
    return lambda: 1

class A:
    @constant  # error: `() -> int` can't take the instance
    def value(self) -> int:
        return 1
```

Return a callable that takes the instance, or add `@staticmethod` above the decorator.

## `missing-module-member`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.105">0.0.105</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-module-member%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5390" target="_blank">View source</a>
</small>


**What it does**


Checks for names in a `from ... import ...` statement that ty cannot find in the resolved module.
For a package, an importable submodule also satisfies the import.

**Why is this bad?**


Importing a missing name from an existing module raises `ImportError` at runtime. Check the spelling
of the imported name and whether the installed version of the module provides it.

**Examples**


```python
from math import sine  # error
```

Use instead:

```python
from math import sin
```

**Rule history**


- v0.0.105: Split from [`import-not-found`](#import-not-found).

## `missing-overload-implementation`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.100">0.0.100</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-overload-implementation%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L6115" target="_blank">View source</a>
</small>


**What it does**


Checks for overloaded functions and methods without a required implementation. An implementation can
be omitted in any of the following cases:

- The overloads are defined in a stub file (`.pyi`).
- All overloads are defined inside `if TYPE_CHECKING` blocks.
- The overloaded method is defined in a protocol.
- The method is defined in an abstract base class and every overload is decorated with
    `@abstractmethod`.

**Why is this bad?**


The `@overload` definitions describe the calls a type checker should accept. A separate
implementation handles those calls at runtime. Calling an overloaded function without an
implementation raises `NotImplementedError`.

**Example**


```py
from typing import overload


@overload
def foo() -> None: ...  # error
@overload
def foo(x: int) -> int: ...
```

**References**


- [Python documentation: `@overload`](https://docs.python.org/3/library/typing.html#typing.overload)

## `missing-override-decorator`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · Level under <code>ty-compatible</code>: <code>ignore</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.41">0.0.41</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-override-decorator%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5148" target="_blank">View source</a>
</small>


**What it does**


Checks for methods that override a method or attribute in a superclass but are not decorated with
`@override`.

This rule is disabled by default. Enable it to opt in to strict `@override` enforcement for a
project.

**Exemptions**


Overriding `__init__`, `__new__`, `__init_subclass__`, or `__post_init__` does not require
`@override`, even if the method is explicitly declared by a superclass.

**Why is this bad?**


Without an `@override` annotation, refactors can silently change whether a method is an override.
Requiring `@override` on every override lets ty report when an intended override stops overriding
anything, and when a method unexpectedly starts overriding a superclass member.

**Example**


```toml
[environment]
python-version = "3.12"
```

```python
from typing import override


class Parent:
    def method(self) -> int:
        return 1


class Child(Parent):
    # when the rule is enabled
    def method(self) -> int:  # error
        return 2


class ExplicitChild(Parent):
    @override
    def method(self) -> int:  # fine
        return 2
```

## `missing-request-param`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.6">0.0.6</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-request-param%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3204" target="_blank">View source</a>
</small>


**What it does**

Checks for `request.param` read off the `request` pytest gives a test, or a fixture that
pytest never passes a parameter: one that declares no `params`, and that no `parametrize`
mark of any test passes a parameter with `indirect`.

A fixture is checked only where every test of the project that may parametrize it is read,
as for the type of `request.param`, so a fixture of a module that is neither a test module
nor a `conftest.py`, whose tests may be anywhere, is not. A read is reported only where it
certainly fails the test: it runs whenever the function runs on past what comes before it,
outside any `try` and any `with`, which a check such as `hasattr(request, "param")` would
have it be in, and pytest may neither skip the test nor expect it to fail, as a `skip`,
`skipif` or `xfail` mark has it do. A fixture is reported only where no test that may use
it may be skipped or expected to fail.

**Why is this bad?**

pytest sets `request.param` only for a fixture it passes a parameter. The read raises
`AttributeError: 'SubRequest' object has no attribute 'param'`, which fails every test
that uses the fixture as pytest sets it up.

**Example**


```py
import pytest

@pytest.fixture
def number(request) -> int:
    return request.param  # error: [missing-request-param]
```

## `missing-runtime-member`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.3">0.0.3</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-runtime-member%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3429" target="_blank">View source</a>
</small>


**What it does**

Checks that a module described by a stub defines every public member the stub declares,
and that each class the stub declares has every member the stub gives it.

**Why is this bad?**

Importers of a module that has a stub are typed by the stub, so they are told the member
exists. If the module never defines it, the import or the attribute access type-checks and
then fails at runtime.

What a stub declares only for a type checker is not expected of the module: private names,
anything `@type_check_only`, type variables, type aliases, `__all__`, and a `__getattr__`
saying there are attributes the stub does not list. Nor is anything a module- or
class-level `__getattr__` could supply, or a class member the runtime class inherits.

The runtime module's own definitions are read from its source, so a member it creates in
a way its source does not show (through `globals()`, `setattr` or `exec`) is reported as
missing.

**Example**


```pyi
# m.pyi
def f() -> None: ...
def g() -> None: ...
```

```python
# m.py: error: `g` is declared by the stub but not defined here
def f():
    pass
```

## `missing-slot`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.75">0.0.75</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-slot%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5372" target="_blank">View source</a>
</small>


**What it does**


Checks for assignments to declared attributes that have no matching `__slots__` entry on the class
or its bases, and no instance dictionary to store their values.

**Why is this bad?**


Most Python objects store their attributes in an "instance dictionary". Assigning to a new attribute
adds an entry to this dictionary; deleting that attribute removes it again. Accordingly, most Python
objects allow for **arbitrary attributes to be set and read**. The advantage of this is that it
allows for many dynamic features; the disadvantage is that it can be costly in terms of memory, and
can easily allow for typos to slip in accidentally, e.g.:

```py
class Foo:
    def __init__(self, x):
        self.x = x

    def update_x(self, x):
        self.xx = x  # oops, this was meant to be the same attribute set in `__init__`,
        # but ended up being an entirely separate one!
```

Defining `__slots__` lets a class reserve space for a fixed set of instance attributes instead.
Unless an instance dictionary is inherited from a base class or requested by including `"__dict__"`
in `__slots__`, instances of the class have no dictionary in which to store additional attributes.
Attempting to assign to an attribute not declared in `__slots__` will often raise `AttributeError`
at runtime if the instance has no instance dictionary.

**Examples**


**Class definitions**


```python
class Item:
    __slots__ = ()
    value: int


Item().value = 1  # error: [missing-slot]
```

If you control the class, include the attribute in `__slots__` to make the assignment valid:

```python
class Item:
    __slots__ = ("value",)
    value: int


Item().value = 1
```

**Stub files**


Stub files can use properties to indicate that instances have attributes that are readable and
writable but do not appear in `__slots__`, for example:

```pyi
class Item:
    __slots__ = ()
    @property
    def value(self) -> int: ...
    @value.setter
    def value(self, value: int) -> None: ...
```

**References**


- [Python data model: `__slots__`](https://docs.python.org/3/reference/datamodel.html#slots)

## `missing-stub-member`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.3">0.0.3</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-stub-member%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3469" target="_blank">View source</a>
</small>


**What it does**

Checks that every public member of a module described by a stub, and of each class the
stub declares, is declared by the stub.

**Why is this bad?**

Importers are typed by the stub, so a member the stub leaves out is one they are told does
not exist, though the module defines it. That is often deliberate: a stub describes the
supported interface, and a module's other public names are implementation details. So this
rule is disabled by default; enable it for a module whose stub is meant to be complete.

A member is public when its name has no leading underscore and it is not a dunder, and
where the module defines `__all__`, when `__all__` lists it. An import counts only when
`__all__` lists it, and a type variable or type alias does not count.

**Example**


```pyi
# m.pyi
def f() -> None: ...
```

```python
# m.py
def f(): ...
def g(): ...  # error: `g` is not declared by the stub
```

## `missing-type-argument`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · Level under <code>ty-compatible</code>: <code>ignore</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.45">0.0.45</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-type-argument%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1249" target="_blank">View source</a>
</small>


**What it does**


Checks for cases where failing to provide a type argument for a generic type leads to the type being
implicitly specialized with `Unknown` by ty.

**Why is this bad?**


`Unknown` is assignable to any type, so an omitted type argument can hide type errors elsewhere in
your code. For example, if a function is annotated as returning `list`, ty treats its return type as
`list[Unknown]`. ty therefore accepts the result as an argument to `str.join`, which expects an
iterable of strings, even if the function returns a list of integers at runtime:

```python
def user_ids() -> list:  # error: [missing-type-argument]
    return [1, 2, 3]


", ".join(user_ids())  # TypeError at runtime; not detected by ty
```

Specifying the element type lets ty catch the error at the call to `join`.

```python
def user_ids() -> list[int]:
    return [1, 2, 3]


", ".join(user_ids())  # error: [no-matching-overload]
```

Type arguments can be omitted for types that provide defaults for their type parameters:

```toml
[environment]
python-version = "3.13"
```

```python
from typing import reveal_type


class Box[T = int]:
    value: T


# no error: the default specialization of `Box` is `Box[int]`, not `Box[Unknown]`
def unbox(box: Box) -> int:
    reveal_type(box)  # revealed: Box[int]
    return box.value
```

## `missing-typed-dict-key`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.20">0.0.1-alpha.20</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-typed-dict-key%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5511" target="_blank">View source</a>
</small>


**What it does**


Detects missing required keys when constructing `TypedDict` instances.

**Why is this bad?**


`TypedDict` requires all non-optional keys to be provided during construction. Missing items can
lead to a `KeyError` at runtime.

**Example**


```python
from typing import TypedDict


class Person(TypedDict):
    name: str
    age: int


# missing required key 'age'
alice: Person = {"name": "Alice"}  # error

# missing required key 'name'
graham = Person(age=42)  # error

alice["age"]  # KeyError
```

## `missing-union-attribute`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.100">0.0.100</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22missing-union-attribute%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L6088" target="_blank">View source</a>
</small>


**What it does**


Checks for reads or deletions of attributes that are present on some members of a union and missing
from others.

**Why is this bad?**


Reading or deleting the attribute raises an `AttributeError` when the runtime value lacks it.

**Examples**


```python
def normalize(value: str | bytes) -> str:
    return value.decode()  # error: [missing-union-attribute]
```

Narrow the type before accessing the attribute:

```python
def normalize(value: str | bytes) -> str:
    if isinstance(value, bytes):
        return value.decode()
    return value
```

**See also**


- [`missing-attribute`](#missing-attribute) reports attributes missing from every union member and explains how to migrate
    from [`unresolved-attribute`](#unresolved-attribute).

## `mutable-state-value`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.40">0.0.1-alpha.40</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22mutable-state-value%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3867" target="_blank">View source</a>
</small>


**What it does**


Checks for a value that is not deeply immutable being placed in `basedpython_ui` state: the
initial value of `state(...)` / `State(...)`, the elements of `state_list(...)` / `StateList(...)`,
the value computed by `derived(...)` / `remember(...)`, a value assigned to a `State`'s `.value`,
appended to or inserted into a `StateList`, stored into a `StateDict`, or given to `provide(...)`.

**Why is this bad?**


A `State` notifies its readers when it is *assigned*. A change made *inside* the held value —
`items.append(1)` on a held `list`, a field written on a held plain class — notifies nobody, so the
ui keeps showing the old value until something unrelated recomposes it. The runtime refuses such a
value with a `TypeError`; this check reports it at the source.

A value is deeply immutable when nothing reachable from it can change: the scalars, enum members, a
`tuple` or `frozenset` of immutable elements, a `frozen data class` or `NamedTuple` of immutable
fields, a type object, a callable, or one of the framework's own observables (`State`, `StateList`,
`StateDict`, `Derived`, `Ambient`).

**Examples**


```by
from basedpython_ui import composable, state, state_list

frozen data class Todo:
    title: str

@composable
def App():
    let items = state([1, 2])           # error: `list[int]` cannot be held in state
    let names = state((1, 2))           # ok: a tuple of immutables
    let todos = state_list([Todo("a")]) # ok: an observable list of frozen records
```

## `narrowing-guard-as-value`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22narrowing-guard-as-value%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3368" target="_blank">View source</a>
</small>


**What it does**

Checks for a call to a basedpython assertion guard whose result is used as a value.

**Why is this bad?**

An assertion guard narrows once it *returns*, so it is written as a statement:
`check(x)`. Its value is `None` — it raises when the assertion doesn't hold — so
testing that value (`if check(x):`) or binding it (`ok = check(x)`) never gets the
narrowing, and the test is always false.

**Example**


```by
def check(x: int | None) -> asserts x:
    assert x

def f(a: int | None):
    if check(a):  # error: the guard narrows as a statement, not as a test
        ...
```

## `negative-queryset-index`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.40">0.0.1-alpha.40</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22negative-queryset-index%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2156" target="_blank">View source</a>
</small>


**What it does**

Checks for a negative index, or a slice with a negative start or stop, given to a
django queryset.

**Why is this bad?**

A queryset is read from the database a slice at a time, and django's
`QuerySet.__getitem__` raises `ValueError` for a negative index or bound, which the
database can't count from.

**Example**


```py
Book.objects.all()[-1]   # error: negative indexing is not supported
Book.objects.all()[:-1]  # error
```

Use `last()` or a reversed ordering instead:

```py
Book.objects.order_by("pk").last()
Book.objects.order_by("-pk")[:1]
```

## `no-matching-overload`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22no-matching-overload%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1315" target="_blank">View source</a>
</small>


**What it does**


Checks for calls to an overloaded function that do not match any of the overloads.

**Why is this bad?**


Passing arguments that do not match any overloads of a function (or callable object) violates the
expectations of the function author. It may cause unexpected runtime errors within the body of the
function.

**Examples**


```python
from typing import overload


@overload
def func(x: int): ...
@overload
def func(x: bool): ...
def func(x: int | bool): ...


func("string")  # error: [no-matching-overload]
```

## `non-callable-init-subclass`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.30">0.0.30</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22non-callable-init-subclass%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L915" target="_blank">View source</a>
</small>


**What it does**


Checks for class definitions that will fail due to non-callable `__init_subclass__` methods.

**Why is this bad?**


If a class defines a non-callable `__init_subclass__` method/attribute, any attempt to subclass that
class will raise a `TypeError` at runtime.

**Examples**


```python
class Super:
    __init_subclass__ = None


class Sub(Super): ...  # error: [non-callable-init-subclass]
```

**References**


- [Python data model: Customizing class creation](https://docs.python.org/3/reference/datamodel.html#customizing-class-creation)

## `non-exhaustive-match`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/1.5.0">1.5.0</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22non-exhaustive-match%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5708" target="_blank">View source</a>
</small>


**What it does**


Detects `match` statements that may not cover every possible subject value.

**Why is this bad?**


If no `case` matches, none of the `case` bodies runs, and execution continues after the `match`
statement. Missing a `case` can therefore leave a value unhandled, especially when a new member is
added to an enum or a union.

**Rule status**


This rule is disabled by default. Exhaustive matches can make code more robust, but requiring every
match to be exhaustive is an opinionated choice: a non-exhaustive match can be intentional and is
not necessarily incorrect.

**Example**


```py
from enum import Enum


class Direction(Enum):
    NORTH = 1
    SOUTH = 2


def describe(direction: Direction) -> None:
    match direction:  # error: [non-exhaustive-match]
        case Direction.NORTH:
            print("north")
```

Handle the missing `case`:

```py
def describe_complete(direction: Direction) -> None:
    match direction:
        case Direction.NORTH:
            print("north")
        case Direction.SOUTH:
            print("south")
```

If the other values are intentionally ignored, use a wildcard `case` to make that explicit:

```py
def describe_north(direction: Direction) -> None:
    match direction:
        case Direction.NORTH:
            print("north")
        case _:
            pass
```

**Known issues**


A guard can prevent a `case` from running even when its pattern matches. ty can use some guards to
determine which values a `case` handles. For example, in a `match` on `value`, ty knows that
`case _ if value is None` handles `None`.

ty cannot always prove that guards cover every possibility. Here, every integer satisfies one of the
two guards, but ty cannot combine the comparisons to prove that the `match` is exhaustive.

```py
def describe_sign(value: int) -> None:
    match value:  # error: [non-exhaustive-match]
        case n if n >= 0:
            print("nonnegative")
        case n if n < 0:
            print("negative")
```

Since the first branch handles every nonnegative integer, the last branch can use a wildcard
instead.

```py
def describe_sign_complete(value: int) -> None:
    match value:
        case n if n >= 0:
            print("nonnegative")
        case _:
            print("negative")
```

**Fix safety**


ty's autofix appends `case` branches that raise `NotImplementedError`. The fix is unsafe because
values that previously fell through the `match` now raise an exception. ty cannot infer what each
`case` branch should do, so after applying the fix you need to replace each placeholder with the
intended behavior.

If `NotImplementedError` is shadowed from the builtin scope, ty will show the suggested `case`
branches when rendering the diagnostic on the command line, but will not offer a quick fix in an
IDE.

## `non-exhaustive-statement-expression`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.39">0.0.1-alpha.39</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22non-exhaustive-statement-expression%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2558" target="_blank">View source</a>
</small>


**What it does**

Checks for a basedpython statement expression that can complete without
producing a value.

**Why is this bad?**

A statement expression stands where a value is expected. If some path
through it reaches the end of the statement without evaluating a tail
expression or a `break <value>`, there is no value to stand in.

**Examples**

```by
def f(x: int | str) -> int:
    # error: no value when `x` is a `str`
    return match x:
        case int():
            1
```

## `non-literal-typed-dict-key`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.100">0.0.100</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22non-literal-typed-dict-key%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L6097" target="_blank">View source</a>
</small>


**What it does**


Reports attempts to subscript `TypedDict` instances with a key of type `str`.

**Why is this bad?**


A `TypedDict` declares a mapping type where a known set of keys may exist and each key may have a
distinct value type. Given an arbitrary `str`, ty cannot check for possible `KeyError`s, and cannot
infer a precise type for the subscript expression.

`TypedDict`s that explicitly set the `extra_items` keyword are excluded from this check.

**Example**


```python
from typing import TypedDict


class Movie(TypedDict):
    title: str
    year: int


def get_field(movie: Movie, key: str) -> str | int:
    return movie[key]  # error: [non-literal-typed-dict-key]
```

Use instead:

```py
from typing import Literal, TypedDict


class Movie(TypedDict):
    title: str
    year: int


def get_known_field(movie: Movie, key: Literal["title", "year"]) -> str | int:
    return movie[key]  # OK
```

Or alternatively, declare that unknown keys should be accepted by explicitly setting the
`extra_items` keyword at the definition of the `TypedDict`:

```py
from typing_extensions import TypedDict


class Movie(TypedDict, extra_items=int):
    title: str
    year: int


def get_field(movie: Movie, key: str) -> str | int:
    return movie[key]  # OK
```

**See also**


- [`invalid-typed-dict-key`](#invalid-typed-dict-key) reports other invalid subscripts, such as a misspelled field name or an
    integer key.

**References**


- [Python documentation: `TypedDict`](https://docs.python.org/3/library/typing.html#typing.TypedDict)
- [Typing specification: `TypedDict`](https://typing.python.org/en/latest/spec/typeddict.html)

## `non-overlapping-cast`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.61">0.0.61</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22non-overlapping-cast%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4285" target="_blank">View source</a>
</small>


**What it does**

Checks for a `cast` whose value type is disjoint from the target type,
so no value could ever belong to both.

**Why is this bad?**

A cast between non-overlapping types can never succeed: `cast!` always
raises at runtime, and `cast?` always yields `None`. The cast is almost
certainly a mistake.

**Examples**

```by
def f(a: object):
    a cast! int      # ok — `object` overlaps `int`
    "" cast! int     # warning: `str` and `int` are disjoint
```

## `non-overlapping-type-test`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.62">0.0.62</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22non-overlapping-type-test%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4309" target="_blank">View source</a>
</small>


**What it does**

Checks for an `is` / `is not` type test whose tested value is disjoint
from the type it is tested against, so no value could ever belong to both.

**Why is this bad?**

The test has a constant answer: `is` is always `False` and `is not` is
always `True`. Either the branch it guards is dead code, or the wrong type
was named.

The value's *narrowed* type is what is tested, which is often sharper
than its declaration: a constructor call is a `final Shape`, a value whose
runtime class is exactly `Shape`'s.

**Examples**

```by
class Shape

def f(x: None):
    if x is int:          # warning: `None` and `int` are disjoint
        ...
    s = Shape()
    if s is str:          # warning: `final Shape` and `str` are disjoint
        ...

def g(o: object, shape: Shape):
    if o is int:          # ok — `object` overlaps `int`
        ...
    if shape is str:      # ok — a `Shape` subclass could inherit `str`
        ...
```

## `non-retrying-assertion`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22non-retrying-assertion%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1755" target="_blank">View source</a>
</small>


**What it does**

Checks for an `assert` of what a Playwright locator or page shows at that moment, as
`assert locator.is_visible()`.

**Why is this bad?**

A page changes after the action that changes it returns. `is_visible()`, `text_content()`,
`count()` and their like read it once, so the test passes or fails by how fast the page
was. An assertion of `expect` reads it again until it holds or its timeout passes.

**Example**


```py
from playwright.sync_api import Page

def test_save(page: Page):
    page.get_by_role("button", name="Save").click()
    assert page.get_by_text("Saved").is_visible()  # error
```

Use instead:

```py
from playwright.sync_api import Page, expect

def test_save(page: Page):
    page.get_by_role("button", name="Save").click()
    expect(page.get_by_text("Saved")).to_be_visible()
```

## `non-terminating-function`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22non-terminating-function%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5990" target="_blank">View source</a>
</small>


**What it does**

Checks for a function that declares a return type but can never return, because a
`while` loop in its body has no way out: once it is entered, it goes round until
something raises.

**Why is this bad?**

A call to the function never finishes, but its signature says that it hands back a
value, so every caller is written as if it continues after the call. `Never` is the
return type of a function that does not return: with it, the code after a call is
known to be unreachable, and a loop that was meant to stop is told apart from one that
was meant to run forever.

The loop has to be able to go round: one whose body always raises is not what keeps
the function from returning, and a function that never returns because it always
raises is not reported. Neither is a generator, whose call returns before its body
runs.

**Examples**

```python
def f() -> int:  # warning: `f` never returns
    while True:
        pass

def serve() -> Never:  # ok
    while True:
        handle()

def first_line() -> str:  # ok — the loop can be left through `return`
    while True:
        if line := input():
            return line
```

<a id="call-non-callable"></a>

## `not-callable`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22not-callable%22+OR+%22call-non-callable%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L430" target="_blank">View source</a>
</small>


**What it does**


Checks for calls to non-callable objects.

**Why is this bad?**


Calling a non-callable object will raise a `TypeError` at runtime.

**Example**


```python
# TypeError: 'int' object is not callable
4()  # error
```

**See also**


- [`abstract-class-instantiation`](#abstract-class-instantiation) reports attempts to instantiate a protocol class or a class with
    unimplemented abstract methods.

**Rule history**


- v0.0.102: Renamed from [`call-non-callable`](#call-non-callable), which remains as a deprecated alias for this rule.

## `not-iterable`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22not-iterable%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1342" target="_blank">View source</a>
</small>


**What it does**


Checks for objects that are not iterable but are used in a context that requires them to be.

**Why is this bad?**


Iterating over an object that is not iterable will raise a `TypeError` at runtime.

**Examples**


```python
# TypeError: 'int' object is not iterable
for i in 34:  # error
    pass
```

**Common issues**


**Async generator stubs**


Calling an `async def` function whose body contains `yield` produces an async iterator, which can be
consumed with `async for`. Without `yield`, calling the function produces a coroutine, and its
return annotation describes the result of awaiting that coroutine.

This distinction matters in stub files, where replacing the implementation with `...` removes the
`yield`. For example, this stub describes a coroutine function, even though its return annotation is
`AsyncIterator[int]`:

`stubs.pyi`:

```pyi
from collections.abc import AsyncIterator

async def values() -> AsyncIterator[int]: ...
```

Iterating over the coroutine is an error. An `async for` loop awaits each item; it does not
automatically await a coroutine to obtain the iterator:

`main.py`:

```python
from stubs import values


async def consume() -> None:
    # error: "Object of type `CoroutineType[Any, Any, AsyncIterator[int]]` is not async-iterable"
    async for value in values():
        print(value)
```

To declare a function that directly produces an async iterator, use `def` rather than `async def` in
the stub:

`with_def.pyi`:

```pyi
from collections.abc import AsyncIterator

def values() -> AsyncIterator[int]: ...
```

Alternatively, keep `async def` and include a `yield` expression in the stub body:

`with_yield.pyi`:

```pyi
from collections.abc import AsyncIterator

async def values() -> AsyncIterator[int]:
    yield 1
```

If the function intentionally returns a coroutine that produces an async iterator, await it before
iterating: `async for value in await values(): ...`.

## `not-subscriptable`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22not-subscriptable%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1324" target="_blank">View source</a>
</small>


**What it does**


Checks for subscripting objects that do not support subscripting.

**Why is this bad?**


Subscripting an object that does not support it will raise a `TypeError` at runtime.

**Examples**


```python
# TypeError: 'int' object is not subscriptable
4[1]  # error
```

## `once-called-twice`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22once-called-twice%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3286" target="_blank">View source</a>
</small>


**What it does**

Checks for a basedpython `once` callback parameter that a function body may
call more than once — two unconditional calls, or a call inside a loop.

**Why is this bad?**

A `once` callback must be called exactly once. Calling it again — or in a
loop that may run more than once — breaks that contract.

**Example**


```by
def f(once done: () -> None):
    for _ in range(3):
        done()  # error: `done` may be called more than once
```

## `once-not-called`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22once-not-called%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2639" target="_blank">View source</a>
</small>


**What it does**

Checks for a basedpython `once` callback parameter that the function body
never calls.

**Why is this bad?**

A `once` callback must be called exactly once. A body that never mentions
it has forgotten to call it — a common completion-handler bug.

**Example**


```by
def f(once done: () -> None):
    do_work()  # error: `done` is never called
```

## `optional-object-conversion`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.61">0.0.61</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22optional-object-conversion%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4381" target="_blank">View source</a>
</small>


**What it does**

Checks for an optional value passed where `object` is expected, silently
discarding a layer of optionality.

**Why is this bad?**

`object` swallows both the present value and `None`, so consuming an
optional as `object` loses the information that the value could be
absent. It is almost always unintended: either the value should be
unwrapped first with `!`, or the widening should be made explicit with
`cast object`.

Assigning an optional to a declared `object` variable is *not* flagged —
the target narrows back to the optional type, so nothing is lost there.
The diagnostic surfaces at each use of the value as `object` instead.

Nor is an argument whose type the call tests — the first argument of
`isinstance`, or the one a `TypeIs` return narrows. The test reads the
`None` rather than losing it.

**Examples**

```by
def sink(o: object): ...

def f(x: int?):
    sink(x)             # warning: `int | None` widened to `object`
    sink(x!)            # ok — unwrapped first
    sink(x cast object) # ok — explicit
```

## `overlapping-condition`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.62">0.0.62</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22overlapping-condition%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5744" target="_blank">View source</a>
</small>


**What it does**

Checks for a truthiness test whose selected branch holds a value that is
always there alongside one that is only sometimes there.

**Why is this bad?**

A condition collapses a value to a single bit, so two members that answer
the test the same way become indistinguishable inside the branch. The case
that bites is a sentinel meeting the falsy corner of a value that normally
belongs to the other branch — `False` meeting `[]` in `if not result:`. A
`None` sentinel is reported by [`truthiness-test-of-none-union`](#truthiness-test-of-none-union) instead.

Only the branch the condition *selects* is analyzed: `if a` looks at the
truthy members, `if not a` at the falsy ones. A boolean operator is one
condition per operand rather than one over its value, since each operand's
truthiness is tested on its own.

Two members that are *each* only partly in the branch are not reported:
`if x:` over a `str | bytes` conflates nothing the union did not already
conflate. Neither are members of one class, or of two classes where one
derives the other, which a condition was never going to tell apart:
`Literal[1] | Literal[2]` and `list[A] | list[B]` are each one kind of
value.

**Examples**

```python
from typing import Literal

def f(result: list[int] | Literal[False]):
    if result:             # ok — only a non-empty list is truthy
        ...
    if not result:         # warning: `False` and `[]` are both falsy
        ...
    if result is False:    # ok — the members are told apart
        ...
```

**Options**

- `analysis.overlapping-condition-exempt-types`
- `analysis.overlapping-condition-assume-truthy-instances`

## `override-of-final-method`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.29">0.0.1-alpha.29</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22override-of-final-method%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4985" target="_blank">View source</a>
</small>


**What it does**


Checks for methods on subclasses that override superclass methods decorated with `@final`.

**Why is this bad?**


Decorating a method with `@final` declares to the type checker that it should not be overridden on
any subclass.

**Example**


```python
from typing import final


class A:
    @final
    def foo(self): ...


class B(A):
    def foo(self): ...  # error
```

## `override-of-final-variable`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.17">0.0.17</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22override-of-final-variable%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4994" target="_blank">View source</a>
</small>


**What it does**


Checks for class variables on subclasses that override a superclass variable that has been declared
as `Final`.

**Why is this bad?**


Declaring a variable as `Final` indicates to the type checker that it should not be overridden on
any subclass.

**Example**


```python
from typing import Final


class A:
    X: Final[int] = 1


class B(A):
    X = 2  # error
```

## `override-raise`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.38">0.0.1-alpha.38</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22override-raise%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2496" target="_blank">View source</a>
</small>


**What it does**

Checks for a method that can raise an exception the method it overrides
cannot.

**Why is this bad?**

A call is checked against the type it can see. When a base-class method
cannot raise, its callers are told nothing escapes — but a subclass
substituted for the base can still raise from that call, and no caller
on the base type has any reason to handle it.

This is off by default: it is a strictness option, and honouring it means
a base method's exception set bounds every override of it.

**Example**


```by
class A:
    def foo(self): ...

class B(A):
    override def foo(self):
        raise TypeError  # error: `A.foo` cannot raise

def get() -> A:
    return B()

def main():
    get().foo()  # nothing here says this can raise
```

## `parameter-already-assigned`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22parameter-already-assigned%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1360" target="_blank">View source</a>
</small>


**What it does**


Checks for calls which provide more than one argument for a single parameter.

**Why is this bad?**


Providing multiple values for a single parameter will raise a `TypeError` at runtime.

**Examples**


```python
def f(x: int) -> int:
    return x


f(1, x=2)  # error
```

## `playwright-sync-api-in-async`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22playwright-sync-api-in-async%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1843" target="_blank">View source</a>
</small>


**What it does**

Checks for `sync_playwright()` entered or started in the body of an `async def`.

**Why is this bad?**

The sync API runs an event loop of its own, and raises an error where asyncio is already
running one, as it is in a coroutine it runs.

**Example**


```py
from playwright.sync_api import sync_playwright

async def main():
    with sync_playwright() as playwright:  # error
        playwright.chromium.launch()
```

Use instead:

```py
from playwright.async_api import async_playwright

async def main():
    async with async_playwright() as playwright:
        await playwright.chromium.launch()
```

## `positional-only-parameter-as-kwarg`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.22">0.0.1-alpha.22</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22positional-only-parameter-as-kwarg%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5234" target="_blank">View source</a>
</small>


**What it does**


Checks for keyword arguments in calls that match positional-only parameters of the callable.

**Why is this bad?**


Providing a positional-only parameter as a keyword argument will raise `TypeError` at runtime.

**Example**


```python
def f(x: int, /) -> int:
    return x


f(x=1)  # error
```

## `possibly-missing-attribute`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · Level under <code>ty-compatible</code>: <code>ignore</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.22">0.0.1-alpha.22</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22possibly-missing-attribute%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1369" target="_blank">View source</a>
</small>


**What it does**


Checks for possibly missing attributes.

**Why is this bad?**


Attempting to access a missing attribute will raise an `AttributeError` at runtime.

**Rule status**


This rule is currently disabled by default because of the number of false positives it can produce.

**Examples**


```python
class A:
    if __name__ == "__main__":
        c = 0


# AttributeError: type object 'A' has no attribute 'c'
A.c  # error
```

## `possibly-missing-implicit-call`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.22">0.0.1-alpha.22</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22possibly-missing-implicit-call%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L448" target="_blank">View source</a>
</small>


**What it does**


Checks for implicit calls to possibly missing methods.

**Why is this bad?**


Expressions such as `x[y]` and `Foo()` call methods under the hood (`__getitem__` and
`__new__`/`__init__` respectively). Calling a missing method can lead to an exception such as
`TypeError` being raised at runtime.

**Examples**


```python
import datetime


class A:
    # subscripts are only allowed on Saturdays.
    if datetime.date.today().weekday() != 6:

        def __getitem__(self, v): ...


# TypeError: 'A' object is not subscriptable
A()[0]  # error
```

## `possibly-missing-import`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · Level under <code>ty-compatible</code>: <code>ignore</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.22">0.0.1-alpha.22</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22possibly-missing-import%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1388" target="_blank">View source</a>
</small>


**What it does**


Checks for imports of symbols that may be missing.

**Why is this bad?**


Importing a missing module or name will raise a `ModuleNotFoundError` or `ImportError` at runtime.

**Rule status**


This rule is currently disabled by default because of the number of false positives it can produce.

**Examples**


`module.py`:

```python
import datetime

if datetime.date.today().weekday() != 6:
    a = 1
```

`main.py`:

```python
# ImportError: cannot import name 'a' from 'module'
from module import a  # error
```

## `possibly-missing-submodule`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.23">0.0.23</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22possibly-missing-submodule%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1379" target="_blank">View source</a>
</small>


**What it does**


Checks for accesses of submodules that might not've been imported.

**Why is this bad?**


When module `a` has a submodule `b`, `import a` isn't generally enough to let you access `a.b.` You
either need to explicitly `import a.b`, or else you need the `__init__.py` file of `a` to include
`from . import b`. Without one of those, `a.b` is an `AttributeError`.

**Examples**


```python
import html

# AttributeError: module 'html' has no attribute 'parser'
html.parser  # error
```

## `possibly-unresolved-reference`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · Level under <code>ty-compatible</code>: <code>ignore</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22possibly-unresolved-reference%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1398" target="_blank">View source</a>
</small>


**What it does**


Checks for references to names that are possibly not defined.

**Why is this bad?**


Using an undefined variable will raise a `NameError` at runtime.

**Rule status**


This rule is currently disabled by default because of the number of false positives it can produce.

**Example**


```python
for i in range(int(input())):
    x = i

# NameError: name 'x' is not defined
print(x)  # error
```

## `private-constructor`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.79">0.0.79</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22private-constructor%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1444" target="_blank">View source</a>
</small>


**What it does**

Checks for constructing a class whose `init` is declared `private`, from
outside that class's own body.

**Why is this bad?**

A `private` constructor says the class decides how its instances are
made: callers go through a factory the class provides, which can pick a
subclass, return a cached instance, or reject the arguments. Calling the
constructor directly bypasses that.

A subclass is outside the class's body too, so it cannot construct the
base either.

**Example**


```by
class Id:
    private init(let raw: str)

    @classmethod
    def parse(cls, text: str) -> Id:
        return Id(text.strip())  # ok: inside the class

Id("x")  # error: `Id`'s constructor is private
```

## `private-export`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.80">0.0.80</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22private-export%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1584" target="_blank">View source</a>
</small>


**What it does**

Checks for a `private` symbol listed in the module's `__all__`.

**Why is this bad?**

`__all__` lists the module's interface, and a `private` symbol is declared
not to be part of it. The lowering renames the symbol with a leading
underscore, so `from m import *` would look up a name the module does not
have, and raise.

**Example**


```by
private def helper() -> int:
    return 1

__all__ = ["helper"]  # error: `helper` is private
```

## `private-import`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22private-import%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1677" target="_blank">View source</a>
</small>


**What it does**

Checks for imports of a symbol another module declared `private`.

**Why is this bad?**

A `private` declaration is part of its module's implementation, not its
interface. It is renamed with a leading underscore by the lowering, so an
importing module is reaching past a boundary the author drew explicitly,
and the symbol may be renamed or removed without notice.

**Example**


```by
# helpers.by
private type Key = str | int

# main.by
from helpers import Key  # error: `Key` is private to `helpers`
```

## `pydantic-discarded-extra-argument`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.60">0.0.60</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22pydantic-discarded-extra-argument%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5221" target="_blank">View source</a>
</small>


**What it does**


Checks for extra keyword arguments that Pydantic silently discards when a model uses
`extra="ignore"`, either implicitly or explicitly.

**Why is this bad?**


A discarded argument has no effect on the constructed model, but it may indicate a misspelled field
name or an incorrect assumption about the model's schema.

**Example**


```python {data-mdtest="ignore"}
from pydantic import BaseModel


class User(BaseModel):
    name: str
    admin: bool = False


user = User(name="Alice", admni=True)  # error: [pydantic-discarded-extra-argument]
```

If the field name has been misspelled, fix the typo. Otherwise, consider removing the extra
argument, or explicitly configure the model with `extra="allow"`.

## `raw-string-type-annotation`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22raw-string-type-annotation%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fstring_annotation.rs#L14" target="_blank">View source</a>
</small>


**What it does**


Checks for raw-strings in type annotation positions.

**Why is this bad?**


Static analysis tools like ty can't analyze type annotations that use raw-string notation.

**Examples**


```python
def test() -> r"int":  # error
    return 1
```

Use instead:

```python
def test() -> "int":
    return 1
```

## `redundant-boolean-comparison`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.62">0.0.62</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22redundant-boolean-comparison%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5792" target="_blank">View source</a>
</small>


**What it does**

Checks for a comparison of a `bool` against `True` or `False`.

**Why is this bad?**

The operand is already the value the comparison produces, so the
comparison only adds noise. Testing the operand — or its negation —
says the same thing.

An operand that is *not* a `bool` is left alone: `x == True` where
`x: bool | None` really does tell `True` apart from `False` and `None`,
and `x == True` where `x: int` is a value comparison. A chained comparison
(`a == True == b`) is left alone too: it is two comparisons over one
literal, and neither the operand nor its negation replaces the chain.

**Examples**

```python
def f(a: bool):
    if a == True:   # warning: redundant comparison
        ...
    if a is False:  # warning: redundant comparison
        ...
    if a:           # ok
        ...

def g(a: bool | None):
    if a == True:  # ok — tells `True` apart from `False` and `None`
        ...
```

## `redundant-cast`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22redundant-cast%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5475" target="_blank">View source</a>
</small>


**What it does**


Detects redundant `cast` calls where the value already has the target type.

**Why is this bad?**


These casts have no effect and can be removed.

**Example**


```python
from typing import cast


def f() -> int:
    return 10


# Redundant
cast(int, f())  # error
```

## `redundant-condition`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.79">0.0.79</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22redundant-condition%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5699" target="_blank">View source</a>
</small>


**What it does**


Detects boolean conditions where the condition can be statically inferred to be always true or
always false due to the inferred type of the condition.

This rule is enabled by default, and is deliberately not comprehensive. In order to avoid false
positives, it excludes conditions that meet any of these criteria:

- The boolean test is inferred as evaluating to `True` itself, `False` itself, or an exact integer
    such as `1` or `0`.
- The boolean test can be inferred as always truthy or always falsy, but this inference is due to
    numeric literal values or boolean-test short-circuiting in `if` conditions, `while` conditions
    or `assert` tests rather than the inferred type of the boolean test.
- The condition uses a walrus operator (`:=`). The assignment's side effect may be intentional, even
    when its result has fixed truthiness.

**Why is this bad?**


A boolean condition that is always true or always false usually indicates a mistake in your code,
and can often lead to incorrect behavior. If an `if` condition is inferred as always false,
moreover, ty will infer all code within that `if` branch as being unreachable, and will not report
any diagnostics on code in that region.

**Examples**


A common error that triggers this rule is to forget to call a function, for example:

```py
import random


def should_do_action() -> bool:
    return random.choice([True, False])


# oops! You forgot the parentheses here... this should have been `if should_do_action()`.
# Because it's not, this will always be `True`:
if should_do_action:  # error: [redundant-condition]
    print("Doing stuff...")
```

Another common mistake is to forget to `await` a coroutine:

```py
import random


async def should_do_async_action():
    return random.choice([True, False])


async def main():
    # oops! Forgot the await here... this should have been `if await should_do_async_action()`.
    # Because it's not, this will always be `True`:
    if should_do_async_action():  # error: [redundant-condition]
        print("Doing stuff async...")
```

Or to forget that `tuple[X]` means "A tuple with exactly one element" rather than "a tuple with an
arbitrary number of elements" (for which you'd use `tuple[X, ...]`):

```py
# you almost certainly meant to write `tuple[str, ...]` here rather than `tuple[str]`...
def consume_tuples(x: tuple[str]):
    # ...and that means that this later condition is inferred as always being True by ty:
    if x:  # error: [redundant-condition]
        print("Got a non-empty tuple")
```

Some Pythonistas fall into the trap of thinking that a generator expression will be falsy if it has
zero elements inside it -- but generator expressions are lazy, and so they're always truthy unless
you collect them into a tuple:

```py
def test_my_data(data: list[int]):
    # this will always be `True`, because the asserted object is a `types.GeneratorType` instance,
    # not a `tuple`! `assert any(item for item in data if item > 42)`
    # is probably what you meant instead.
    assert (item for item in data if item > 42)  # error: [redundant-condition]
```

**Boolean operators used to compute values**


The rule checks `and` and `or` operands when the expression is used as a condition: in an `if`,
`elif`, `while`, or `assert` test, a conditional expression, a comprehension filter, a match guard,
or as the operand of `not`. It does not flag `and` or `or` expressions used to compute values --
even if an operand in an `and` or `or` expression is always truthy, it doesn't necessarily make the
expression redundant:

```py
def f(): ...
def g(): ...


def test(coinflip: bool):
    # could also be written as `func = f if coinflip else g`,
    # but use of an `and` expression for this is common in older codebases.
    func = coinflip and f or g

    # `func` will be the `f` function if `coinflip` is `True`,
    # and the `g` function otherwise
    func()
```

This also allows calls that are deliberately always falsy but are used for their side effects:

```py
from unittest.mock import patch


def ask_to_continue() -> bool:
    return input("Continue? ") == "yes"


def test_ask_to_continue():
    prompts = []
    with patch(
        "builtins.input",
        side_effect=lambda prompt: prompts.append(prompt) or "yes",
    ):
        assert ask_to_continue()

    assert prompts == ["Continue? "]
```

By contrast, `not` always produces a boolean, so we will still emit a diagnostic on the following
example -- negating the truthiness of a function object is pointless, since a function object is
always truthy:

```py
def f(): ...


value = not f  # error: [redundant-condition]
```

**Known issues and workarounds**


This rule can sometimes trigger on code that is not incorrect, but could be written in a clearer
way. For example, the rule will flag this code:

```py
def find_duplicate_coordinates(coordinates: list[tuple[int, int]]):
    seen: set[tuple[int, int]] = set()
    # error: [redundant-condition] "Expression `seen.add(coord)` is always falsy (has type `None`)"
    duplicates = {coord for coord in coordinates if coord in seen or seen.add(coord)}
    print(f"Duplicates are {duplicates}")
```

The error here is triggered due to `seen.add(coord)` being used in a boolean expression, despite the
fact that `set.add()` always returns `None`. Here this is deliberate: `set.add()` is being used for
its side effect.

To workaround this issue, the above code could be rewritten like this, which may also be easier for
some readers to understand:

```py
def find_duplicate_coordinates(coordinates: list[tuple[int, int]]):
    seen: set[tuple[int, int]] = set()
    duplicates: set[tuple[int, int]] = set()

    for coord in coordinates:
        if coord in seen:
            duplicates.add(coord)
        else:
            seen.add(coord)

    print(f"Duplicates are {duplicates}")
```

**See also**


- [`truthiness-test-of-callable`](#truthiness-test-of-callable) detects suspicious boolean tests where `Callable`-typed variables
    are tested for their truthiness
- [`truthiness-test-of-iterable`](#truthiness-test-of-iterable) detects suspicious boolean tests where `Iterable`-typed variables
    are tested for their truthiness

## `redundant-condition-strict`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.79">0.0.79</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22redundant-condition-strict%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5717" target="_blank">View source</a>
</small>


**What it does**


Detects boolean conditions where the condition can be statically inferred to be always true or
always false.

This rule is disabled by default. It exclusively covers cases that its sibling (enabled-by-default)
rule [`redundant-condition`](#redundant-condition) does not cover. These cases often flag real bugs in user code, but also
have a significantly higher rate of unavoidable false positives than other cases.

This rule reports redundant conditions that meet any of these criteria:

- The boolean test is inferred as evaluating to `True` itself, `False` itself, or an exact integer
    such as `1` or `0`.
- Short-circuit evaluation or the values of numeric literals in a compound condition mean the
    condition can be guaranteed to be always truthy or always falsy despite fixed truthiness not
    being guaranteed by the inferred type of the expression's value (see "Short-circuiting boolean
    conditions" below for an example).
- The condition uses a walrus operator (`:=`). The assignment's side effect may be intentional, even
    when its result has fixed truthiness.

**Why is this bad?**


A boolean condition that is always true or always false usually indicates a mistake in your code,
and can often lead to incorrect behavior. If an `if` condition is inferred as always false,
moreover, ty will infer all code within that `if` branch as being unreachable, and will not report
any diagnostics on code in that region.

**Examples**


A common error in Python code is to make the mistake of thinking that indexing into a `bytes` object
will get you an object of type `bytes`. But `bytes` work differently to `str`s in Python -- although
a string is a sequence of strings, a bytestring is a sequence of `int`s, so indexing into a `bytes`
object gives you an `int`. This rule can catch that error by alerting you to the fact that checking
whether a `bytes` object is unequal to an `int` will always evaluate to `True`:

```py
def validate_record(data: bytes) -> None:
    if data[0] != b"\x1e":  # error: [redundant-condition-strict]
        raise ValueError("Invalid record separator")
```

Another common mistake is to assume that annotating `**kwargs` with `dict[str, str]` describes the
dictionary containing the keyword arguments. In fact, a `**kwargs` annotation describes each
individual keyword argument, so this annotation says that every value is itself a dictionary.
Comparing one of those values with a string will therefore always evaluate to `False`:

```py
def trace(**kwargs: dict[str, str]) -> None:
    if kwargs.get("operation") == "task":  # error: [redundant-condition-strict]
        print("Tracing task")
```

**Short-circuiting boolean conditions**


In some situations, ty can know that a condition will always be true, or it can know that a
condition will always be false, even when this is not guaranteed by the inferred type of that
condition. This is because of the way that Python short-circuits evaluation of conditions in the
context of `if` tests, `while` tests and `assert` statements.

Consider a class whose comparison method has an `object` return type:

```py
from typing_extensions import reveal_type


class Comparable:
    def __lt__(self, other: int) -> object: ...


def check(value: Comparable):
    reveal_type(value < 1 < 0)  # revealed: ~AlwaysTruthy

    if value < 1 < 0:  # error: [redundant-condition-strict] "always false"
        pass
```

Outside the context of an `if` test, the revealed type of the condition here is `~AlwaysTruthy`: in
other words, ty knows that this expression is not *always true*, but cannot guarantee that it is
definitely *always false*. It could be an object that is sometimes true and sometimes false -- for
example, a `list` (which is falsy when it is empty, and truthy otherwise).

Nonetheless, when `value < 1 < 0` is used directly as a condition, ty knows that the condition will
always be falsy and the `if` branch will never be taken. Python tests the truthiness of the object
returned by `Comparable.__lt__` once: if it is falsy, the condition fails immediately. If it is
truthy, Python evaluates `1 < 0`, which is false. There is no second truthiness test of the object
returned by `__lt__`.

If the chained comparison is saved as a variable first, its value can be the object returned by
`__lt__`, if that object was falsy when first tested. The `if result` statement then tests that
object's truthiness again. A user-defined `__bool__` method can return a different result on that
second call, so ty cannot guarantee that the saved value is still falsy, and no diagnostic is
emitted:

```py
def check_saved(value: Comparable):
    result = value < 1 < 0
    if result:  # no diagnostic
        pass
```

**Exemptions**


Like [`redundant-condition`](#redundant-condition), this rule checks subexpressions of an `and` or `or` expression only when
the outer expression is used as a condition. This is to avoid emitting false-positive diagnostics on
code like the following, where the `and` expression is clearly not redundant despite the fact that
both `CONSTANT_1` and `CONSTANT_2` are always truthy:

```py
from typing import Final


CONSTANT_1: Final = 1
CONSTANT_2: Final = 2


def do_something(coinflip: bool):
    # could also be written as `constant_to_use = CONSTANT_1 if coinflip else CONSTANT_2`,
    # but use of an `and` expression for this is common in older codebases.
    constant_to_use = coinflip and CONSTANT_1 or CONSTANT_2

    # do something with `constant_to_use` now...
    ...
```

Unlike `and` and `or`, however, `not` explicitly converts its operand to a boolean, so the rule
checks `not` expressions in every context.

Another exemption applied by this rule concerns `assert`-statement tests. A common pattern in Python
code is to use defensive `assert`s to enforce behaviour at runtime, even when the asserted condition
can be inferred statically to be always true. For example:

```py
def add_one(x: int) -> int:
    assert isinstance(x, int)  # no diagnostic
    return x + 1
```

This kind of defensive behaviour is often reasonable, since the author of a library cannot guarantee
that end users of the library will run a type checker on code calling into the library, meaning that
it's entirely possible at runtime for an object passed into the `x`a parameter above to be a `str`
(for example) even though the parameter annotation states that only `int`s can ever be passed in.
This rule therefore also exempts all assertion tests or subexpressions that evaluate to a subtype of
`int` or `bool`, or whose fixed truthiness cannot be inferred from their type alone.

[`redundant-condition-strict`](#redundant-condition-strict) can still trigger on `assert` statements in some contexts, however. For
example, [`redundant-condition-strict`](#redundant-condition-strict) will be emitted on the below example, where the left-hand side
of the `and` expression is always true and not a subtype of `bool` or `int`, but where the condition
is nonetheless excluded from the enabled-by-default [`redundant-condition`](#redundant-condition) rule due to the use of the
walrus operator:

```py
def func() -> bool:
    return True


def test_func():
    assert (result := func) and result != func()  # error: [redundant-condition-strict]
```

For similar reasons to the `assert` exemptions, this rule also exempts always-false `if` or `elif`
conditions when their bodies end in a defensive check: a `raise`, an assertion that could fail, a
call returning `Never`, an `await` to a call returning `Never`, or `return NotImplemented`:

```py
import sys


def add_two(x: int) -> int:
    if not isinstance(x, int):  # no diagnostic
        raise TypeError("need an int!!")
    return x + 2


def add_three(x: int) -> int:
    if not isinstance(x, int):  # no diagnostic
        assert False, "unreachable"
    return x + 3


def add_four(x: int) -> int:
    if not isinstance(x, int):  # no diagnostic
        sys.exit(1)
    return x + 4


class Foo:
    def __init__(self, data: int):
        self.data = data

    def __add__(self, other: "Foo"):
        if not isinstance(other, Foo):  # no diagnostic
            return NotImplemented
        return Foo(self.data + other.data)
```

And an exemption is applied for always-true `if` or `elif` statements that are followed by branches
which contain defensive checks:

```py
from typing_extensions import assert_never


def parse_data(data: int | str):
    if isinstance(data, int):
        print("got an int")
    elif isinstance(data, str):  # Always true, but no diagnostic, since
        # the `else` branch following this branch is always terminal.
        # (`assert_never` returns `Never`, indicating that it always raises an exception)
        print("got a str")
    else:
        assert_never(data)


def parse_data_early_return(data: int | str):
    if isinstance(data, int):
        print("got an int")
        return

    # Always true, but no diagnostic, since
    # the suite following this branch is always terminal
    # (every control-flow path following this `if` statement ends in a `raise` statement)
    if isinstance(data, str):
        print("got a str")
        return

    raise AssertionError("unexpected data")
```

Any conditions defined in relation to `sys.version_info`, `sys.platform`, `os.name` or
`typing.TYPE_CHECKING` are also exempted. The rule recursively follows the definitions of names and
attributes across module boundaries to determine if a name or attribute was indirectly defined in
relation to one of these highly special-cased symbols:

```toml
[environment]
python-version = "3.14"
python-platform = "linux"
```

```py
import os
import sys
from typing import TYPE_CHECKING

if sys.version_info >= (3, 14):  # inferred as always true here, but no diagnostic
    pass

if sys.platform == "win32":  # inferred as always false here, but no diagnostic
    pass

LINE_ENDING = "\n" if os.name == "posix" else "\r\n"

if LINE_ENDING == "\n":  # inferred as always true here, but no diagnostic
    pass

if TYPE_CHECKING:  # inferred as always true, but no diagnostic
    pass
```

Conditions involving these constants, or conditions involving values defined in relation to these
constants, can often be inferred as always-true or always-false by ty. Indeed, these conditions
usually *will* be always true or always false across a single invocation run of a Python programme.
Nonetheless, Python code is often written so that it can work on multiple different Python versions
and/or multiple different operating systems, and a condition that is always true on one operating
system might very well be always false on another operating system (for example). Flagging these
conditions as being always true or always false would only add noise: the aim of the rule is to flag
conditions that are *unintentionally* always true or always false.

Lastly, conditions that are literal numbers or booleans in the AST are also exempted: there's no
reason why you'd use a condition like this unless it was intentional.

```py
if True:  # inferred as always true (obviously), but no diagnostic
    pass

if 0:
    pass  # inferred as always false, but no diagnostic
```

**Known issues and workarounds**


This rule can often trigger on code that is not incorrect, but could be written in a clearer way.
For example, the rule will flag this code:

```py
from enum import Enum


class YesOrNo(Enum):
    YES = 1
    NO = 0


def say_yes_or_no(what_to_say: YesOrNo):
    if what_to_say == YesOrNo.YES:
        print("yes")
    elif what_to_say == YesOrNo.NO:  # error: [redundant-condition-strict]
        print("no")
```

This snippet could be written more clearly as this, which would not trigger the rule owing to the
exemptions described in the section above:

```py
def say_yes_or_no(what_to_say: YesOrNo):
    if what_to_say == YesOrNo.YES:
        print("yes")
    else:
        assert what_to_say == YesOrNo.NO
        print("no")
```

or the snippet could also be rewritten as this, which would also be fine according to the rule's
heuristics:

```py
from typing_extensions import assert_never


def say_yes_or_no(what_to_say: YesOrNo):
    if what_to_say == YesOrNo.YES:
        print("yes")
    elif what_to_say == YesOrNo.NO:
        print("no")
    else:
        assert_never(what_to_say)
```

In a similar vein, this rule can often flag `and` or `or` expressions that have operands which are
deliberately always truthy or deliberately always falsy, because the purpose of the operand is to
have some side effect occur. For example:

```py
import random
from typing import Literal


def want_to_go_fishing() -> bool:
    return random.choice([True, False])


def weather_report() -> Literal["rainy", "sunny", "cloudy"]:
    return random.choice(["rainy", "sunny", "cloudy"])


def have_fishing_supplies() -> bool:
    return random.choice([True, False])


def main():
    if (
        want_to_go_fishing()
        and (weather := weather_report())  # error: [redundant-condition-strict]
        and have_fishing_supplies()
    ):
        print(f"The weather is {weather}, let's go fishing")
```

The middle operand in the above `and` expression is always truthy. This might be deliberate, but
even if it is, the function would arguably be clearer if it were written like this instead:

```py
def main():
    if want_to_go_fishing():
        weather = weather_report()
        if have_fishing_supplies():
            print(f"The weather is {weather}, let's go fishing")
```

Lastly, the rule cannot reliably distinguish in all cases comparisons that are intentionally always
true/false from those that are unintentionally always true/false. The rule takes care to avoid
flagging code that uses `if TYPE_CHECKING`, `if sys.version_info < (X, Y)`, `if sys.platform == ...`
and `if os.name == ...`. But it cannot reliably determine that code like this was written the way it
was meant to be:

```py
DEBUGGING = 0

if DEBUGGING:  # error: [redundant-condition-strict]
    print("Doing debugging stuff...")
```

**See also**


- [`truthiness-test-of-callable`](#truthiness-test-of-callable) detects suspicious boolean tests where `Callable`-typed variables
    are tested for their truthiness
- [`truthiness-test-of-iterable`](#truthiness-test-of-iterable) detects suspicious boolean tests where `Iterable`-typed variables
    are tested for their truthiness

## `redundant-final-classvar`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.18">0.0.18</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22redundant-final-classvar%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5484" target="_blank">View source</a>
</small>


**What it does**


Checks for redundant combinations of the `ClassVar` and `Final` type qualifiers.

**Why is this bad?**


An attribute that is marked `Final` in a class body is implicitly a class variable. Marking it as
`ClassVar` is therefore redundant.

Note that this diagnostic is not emitted for dataclass fields or protocol members, where
`ClassVar[Final[int]]` has a distinct meaning from `Final[int]`.

**Examples**


```python
from typing import ClassVar, Final


class C:
    # redundant
    x: ClassVar[Final[int]] = 1  # error
    # redundant
    y: Final[ClassVar[int]] = 1  # error
```

## `redundant-force-unwrap`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22redundant-force-unwrap%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4530" target="_blank">View source</a>
</small>


**What it does**

Checks for a force-unwrap (`x!`, or the `!` of `x?!`) of a value that has nothing
absent to unwrap: no `None`, no wrapped optional and no error.

**Why is this bad?**

The force-unwrap does nothing, and reads as if the value could be absent where it
cannot. In `x?!`, the `?` already short-circuits on `None`, so on an `x: int?` the
`!` has nothing left: write `x` there.

**Examples**

```by
def f(count: int, maybe: int?):
    a = count!    # warning: `count` is never absent
    b = maybe?!   # warning: the `?` took the only `None`
    c = maybe!    # ok
```

## `redundant-return-annotation`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.62">0.0.62</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22redundant-return-annotation%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5941" target="_blank">View source</a>
</small>


**What it does**

Checks for an explicit `-> None` return annotation that leaves the function's
type exactly where deleting it would.

**Why is this bad?**

Once unannotated signatures are recovered, `None` is what a `def` already
means when it says nothing about its return type, so writing it out adds a
word without adding information. Leaving it off is also how the type reads
back: `reveal_type` of such a function shows `def f()`, not `def f() -> None`.

Nothing is reported when neither option below is on — there `-> None` is
load-bearing, since removing it makes the function return `Unknown`.

Where the type would come from instead does not matter, only whether it is
still `None`. A `def` that would return something else keeps its annotation: a
body that always raises returns `Never`, a generator returns a generator, and
an override or an overload implementation returns whatever it inherits.

**Examples**

```python
def f() -> None:  # warning: redundant `-> None`
    print("hi")

def g():  # ok — says the same thing
    print("hi")

def h() -> None:  # ok — the body returns `Never`, not `None`
    raise ValueError

class Base:
    def m(self) -> int | None: ...

class Sub(Base):
    def m(self) -> None:  # ok — without it, `m` would return `int | None`
        print("hi")
```

**Options**

- `analysis.return-type-inference`
- `analysis.sound-types`

## `redundant-type-test`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22redundant-type-test%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4348" target="_blank">View source</a>
</small>


**What it does**

Checks for an `is` / `is not` type test whose tested value always has the
type it is tested against.

**Why is this bad?**

The test has a constant answer: `is` is always `True` and `is not` is
always `False`. Either the branch it guards always runs, or the wrong type
was named.

The test still runs: the value's type is what the checker knows of it,
and the test is what asks the value itself.

A test answered by what a value records, such as `x is Box[int]`, is not
reported: a `Box` made where nothing recorded its type argument answers
`False`, so the test is not a constant.

**Examples**

```by
def f(x: int, o: object):
    if x is int:          # warning: every `int` is an `int`
        ...
    if o is int:          # ok — an `object` need not be an `int`
        ...
```

## `refutable-destructuring`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.62">0.0.62</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22refutable-destructuring%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L778" target="_blank">View source</a>
</small>


**What it does**


Checks for a basedpython destructuring binder whose pattern may not match the value it destructures,
with nothing to handle the failure.

**Why is this bad?**


A destructuring binder — a `let` statement, a `for` target, a `with` item, a parameter — binds its
captures unconditionally. A pattern that does not match leaves them unbound, which is a `NameError`
at the first use.

A `let` statement can handle the failure with an `else` block, but only if the block diverges:
control that falls out of it reaches the same unbound captures.

**Examples**


```by
def f(value: int | str) -> int:
    let int(n) := value  # error: [refutable-destructuring]
    return n

def g(value: int | str) -> int:
    let int(n) := value else:  # error: [refutable-destructuring]
        print("not an int")
    return n  # error: [possibly-unresolved-reference]
```

Use a pattern that matches every value of the type, or an `else` block that diverges:

```by
def f(value: int | str) -> int:
    let int(n) := value else:
        return 0
    return n
```

## `refutable-unpacking`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.71">0.0.71</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22refutable-unpacking%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L788" target="_blank">View source</a>
</small>


**What it does**


Checks for an unpacking assignment whose value is not known to have the number of elements the
targets require.

**Why is this bad?**


`a, b = value` binds both names unconditionally, but the unpacking only succeeds if `value` yields
exactly two elements. A `tuple[int, ...]`, a `list[int]`, or any other iterable whose length is not
part of its type satisfies the annotation at every length, so nothing rules out a `ValueError` at
runtime.

A starred target absorbs any number of elements, so it only requires the ones around it:
`a, *rest = value` still needs at least one element, and reports for the same reason. A splatted
argument is the same question against a parameter list: `f(*value)` binds the parameters
positionally, so a length that does not match raises `TypeError` rather than `ValueError`.

Three values are left alone: one whose type is `Any`, which has opted out of checking altogether;
one whose element type is `Unknown`, which ty fills in where the code said nothing at all; and an
unannotated parameter, whose type is bounded by what its function's body asks of it — including the
unpacking itself.

**Examples**


```python
def f() -> tuple[int, ...]:
    return ()


def take(a: int, b: int) -> None: ...


a, b = f()  # error: [refutable-unpacking]
take(*f())  # error: [refutable-unpacking]
```

Give the value a length the type carries, or narrow it to one:

```python
def f() -> tuple[int, int]:
    return (1, 2)


a, b = f()


def g(values: tuple[int, ...]) -> None:
    if len(values) == 2:
        c, d = values  # ok — narrowed to `tuple[int, int]`
```

## `reified-classmethod`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.3">0.0.1-alpha.3</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22reified-classmethod%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4852" target="_blank">View source</a>
</small>


**What it does**

Checks for classmethods whose type parameters are reified.

**Why is this bad?**

A type parameter referenced in a value position is *reified*: the
specialization step (`f[int]`) becomes a runtime operation that
rebuilds the function's closure with the type arguments. The
classmethod binding hides the underlying function behind an opaque
bound method, so a reified classmethod can be neither specialized
nor called at runtime.

**Example**


```by
class C:
    @classmethod
    def make[T](cls) -> object:
        return T()  # error: `T` is reified, but `make` is a classmethod
```

## `reified-without-receiver`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.72">0.0.72</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22reified-without-receiver%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4727" target="_blank">View source</a>
</small>


**What it does**

Checks for a read of a reified class type parameter where nothing can
answer it.

**Why is this bad?**

A class's type argument belongs to the *instance* that carries it, so a
read is answered through the receiver of the method it sits in. The class
body itself, a method's decorators and parameter defaults, and the body of
a class nested directly in the class all run while the class is being
built, before any instance exists; a `staticmethod` runs later but is
handed no receiver. A read in any of those has no type argument to name.

**Example**


```by
class C[T]:
    kind = T  # error: the class body has no instance to read from

    @staticmethod
    def make():
        return T()  # error: a static method is handed no receiver
```

## `renamed-rule-in-ignore-comment`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.98">0.0.98</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22renamed-rule-in-ignore-comment%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fsuppression.rs#L58" target="_blank">View source</a>
</small>


**What it does**


Checks for renamed rules in `ty: ignore` and `type: ignore[ty:...]` comments.

**Why is this bad?**


When ty renames a rule, the old name still works in ignore comments. Prefer the current name to keep
ignore comments consistent across your codebase.

**Examples**


If ty renames `old-rule-name` to `new-rule-name`, the automatic fix changes
`# ty: ignore[old-rule-name]` to `# ty: ignore[new-rule-name]`.

## `runtime-checkable`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.2">0.0.2</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22runtime-checkable%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5078" target="_blank">View source</a>
</small>


**What it does**

Checks for `runtime_checkable` in basedpython source.

**Why is this bad?**

`runtime_checkable` makes `isinstance` test a value against a protocol by whether it
has attributes with the protocol's member names, and nothing else: a value whose
`size` is a string passes an `isinstance` test against a protocol whose `size` returns
an `int`. so the test says a value is something it isn't. `is` tests a value against a
protocol member by member, against the annotations the value's class has.

`runtime_checkable` takes only a `typing` protocol, and a `protocol` lowers onto
basedpython's own runtime base unless `lowering.compatibility` is set, so applying it
to one is reported as an [`invalid-argument-type`](#invalid-argument-type) error besides.

**Example**


```by
from typing import Protocol, runtime_checkable

@runtime_checkable  # warning: tests nothing but the member names
class Sized(Protocol):
    def size(self) -> int
```

Use instead:

```by
protocol Sized:
    def size(self) -> int

def f(x: object):
    if x is Sized:
        print(x.size())
```

## `shadowed-first-party-module`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.3">0.0.3</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22shadowed-first-party-module%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L6078" target="_blank">View source</a>
</small>


**What it does**


Checks for a module name that `by check` resolves to another module than python imports once
`by build` or `by run` has laid the project out, such as a `lib/config.by` beside a
`config/__init__.by` at the project root when `lib` and the project root are both module roots (see
`environment.root`). It is reported in the module python imports instead, where that is a source of
the project, and otherwise in the module `by check` resolves the name to, or, for a package without
an initializer, in the first module `by check` reads inside it. Where `by check` reads no module of
either, as of two extension modules, it is reported nowhere, and only `by build` and `by run` refuse
the project.

**Why is this bad?**


`by build`, `by run` and `by compile` lay the project out as it is, every file at its path below the
project root, and the program is given the project's search paths on `PYTHONPATH` in the order
`by check` reads them: `environment.extra-paths`, then the program's own `PYTHONPATH`, then the
`environment.root` entries. Ahead of them all, python puts the directory a program runs from: the
project root for a module run as `python -m` runs one, and a script's own directory for a script. In
each directory, python imports a package before a module of one name, an extension module before a
source and a module before a namespace package, and it never reads a stub. `by check` searches the
same directories but not the one at the head, and takes the first module or package it finds. Where
the two take a name for different modules, the program runs other code than the code that was
checked: a name the project root provides is python's first, while `by check` reads it from the
project root only where the project root is a module root, and only in its place among them.

Python imports some modules of the standard library as it starts, before the program runs, such as
`os` and the `stat` it imports, and a module run imports `runpy` first, and more with it. An import
of one takes the module already imported, whatever a directory of `sys.path` holds, so a module of
the project of such a name, on any version of python from the one checked for, is never imported.

The two agree where they take the same module file or the same package, and where `by check` reads a
stub (`.pyi` or `.byi`) of the kind of module python imports: a stub module for a module, a stub
package for a package. So a module in one root beside a namespace package in another, or a stub in
one root beside its implementation in another, is not reported. A package of one root and a
directory of its name in another are one package to neither: both take the first, and an import of a
module of the other is reported as unresolved.

A module `by check` resolves where python finds nothing of its name is reported too, as a program
`by check` passes would fail to import it: one of an extra search path or a module root outside the
project, which the build never lays out, at each import of it. A source an ignore file hides, which
the build never transpiles, is refused by `by build` and `by run`, but not reported: `by check`
reads an ignore file only to choose the files it checks. Not so a module the build leaves out by a
rule: one the project excludes, or `build.exclude` does where it is no basedpython source, one in a
hidden directory or in one named `build`, `out`, `target`, `env`, `site-packages`, `.pytest_cache`
or `__pycache__`, and a symlink, which `by check` reads through and the build never lays out, which
says it is no module of the program, though an import of one is reported. Nor a stub, which declares
a module the program gets by other means, as an extension module built after the project. A
namespace package python finds nothing of is no disagreement of its own: the names inside it are
asked about in turn.

A file below no module root and no extra search path is no module an import can name, so it runs
only as a script, with its own directory at the head. Each name the program it starts imports, what
the script imports and what each module of the project it imports imports in turn, is asked about
with that directory first, and reported at the import of the script that brings it in.

A file below module roots nested in one another is a module of each of them: `lib/mod.py` of the
roots `.` and `lib` is `lib.mod` and `mod`. `by check` reads it as the name the first of them gives
it, and resolves its relative imports against that name, while python resolves them against the name
the program imports it as, so `import mod` runs it in no package, where `from . import other` fails.
Such an import is reported where python fails a relative import of the module, or takes one for
another module than `by check` does, and so is one where a module python runs as another name
through a relative import does.

`by build` and `by run` refuse a project with such a module, whether or not the rule is enabled,
asking the same question of the project as they lay it out, unless a suppression comment suppresses
each report of it. An import in `if TYPE_CHECKING:`, which the program never runs, is not asked
about. Any other is, and is reported in code `by check` takes for unreachable too: it reads the code
as it runs on one version of python, with `TYPE_CHECKING` true, while the program runs on every
version from that one on, with `TYPE_CHECKING` false, so the `else` of `if TYPE_CHECKING:` runs, and
so can `if sys.version_info >= (3, 14):`. It cannot tell such code from code that never runs, as
`if sys.version_info < (3, 9):` in a project for python 3.12 and later, so an import in either is
reported, and refused. `by run` given a script by its path asks it of the names that script's
program imports, with the script's own directory at the head, even of a module of a module root,
which `by check` reads as a module, with the project root at the head. A module of the standard
library or the installed packages imports what it imports unasked.

**Examples**


```toml
[environment]
root = ["lib", "."]
```

`lib/config.by`:

```by
debug = False
```

`config/__init__.by`:

```by
debug = True  # error
```

Run from the project root, python imports the package, while `by check` reads `lib` first. Rename or
remove one of the two modules. Keeping the module `by check` resolves out of the build with
`build.exclude` is no fix, as `by check` still resolves it.

## `shadowed-receiver-member`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.71">0.0.71</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22shadowed-receiver-member%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L6031" target="_blank">View source</a>
</small>


**What it does**

Checks for a declaration inside a [trailing lambda] block that gives the block a
name the block's receiver already has a member for.

**Why is this bad?**

The declaration takes the name away from the member for the whole block. A bare
`href = "/x"` there writes the receiver's `href`, and reading `href` means the
receiver's `href` — so a `let href` two lines away silently makes both mean
something else.

Shadowing is what a declaration is for, so this is a warning rather than an error:
it is how you ask for a name of your own when the receiver happens to have one
already. Renaming the local says the same thing without the ambiguity.

**Examples**

```by
class Tag:
    var href: str

    def div(self, block: Tag.() -> None) -> None:
        block(self)

def build(t: Tag) -> None:
    t.div:
        href = "/x"      # ok, writes `t.href`
        let href = "/x"  # warning: shadows `t.href` for the whole block
```

[trailing lambda]: https://basedpython.org/features/trailing-lambdas/

## `shadowed-type-variable`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.20">0.0.20</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22shadowed-type-variable%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5493" target="_blank">View source</a>
</small>


**What it does**


Checks for type variables in nested generic classes or functions that shadow type variables from an
enclosing scope.

**Why is this bad?**


Shadowing type variables makes the code confusing and is disallowed by the typing spec.

**Examples**


```toml
[environment]
python-version = "3.12"
```

```python
class Outer[T]:
    # `T` is already used by `Outer`
    class Inner[T]: ...  # error

    # `T` is already used by `Outer`
    def method[T](self, x: T) -> T:  # error
        return x
```

**References**


- [Typing spec: Generics](https://typing.python.org/en/latest/spec/generics.html#introduction)

## `shared-field-default`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.8">0.0.8</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22shared-field-default%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2404" target="_blank">View source</a>
</small>


**What it does**

Checks the default of a django `JSONField`, `ArrayField` or `HStoreField` for a value that
is neither `None` nor callable, which django's system checks warn of as `fields.E010`.

**Why is this bad?**

django gives every instance of the model that one value as the field's default, so a
change one instance makes to a mutable default is seen by all of them.

**Example**


```py
from django.db import models

class Book(models.Model):
    tags = models.JSONField(default=[])  # warning: shared between all field instances
```

Pass a callable that makes a fresh value instead:

```py
class Book(models.Model):
    tags = models.JSONField(default=list)
```

## `silent-mutation`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.40">0.0.1-alpha.40</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22silent-mutation%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3909" target="_blank">View source</a>
</small>


**What it does**


Checks for an in-place mutation written inside a `basedpython_ui` composable — in its body, in a
`once` content block written in it, or in a handler block, lambda or nested `def` written in it: a
mutating method call (`append`, `extend`, `insert`, `pop`, `remove`, `clear`, `sort`, `reverse`,
`update`, `setdefault`, `popitem`, `add`, `discard`, …) on a builtin mutable container, an in-place
operator (`+=`, `|=`, …) on one, a subscript store or delete on one, or an attribute store on an
instance of a class that is not frozen and not an observable.

A container the same body creates itself — bound to a display, a comprehension or a constructor
call — is a fresh local, and mutating it is allowed.

**Why is this bad?**


A composition re-runs when an observable it read is written. A `list` or a plain object is not
observable: mutating it in place changes what the ui *should* show without telling the runtime,
so the change is not seen until something unrelated recomposes the scope. Mutate a `StateList` /
`StateDict`, or rebuild an immutable value and assign it to a `State`, and the change notifies.

**Examples**


```by
from basedpython_ui import composable, state_list, Button

@composable
def TodoList(items: list[str]):
    Button("add"):
        items.append("x")     # error: mutates `list[str]` in place

@composable
def Observed():
    let items = state_list(["a"])
    Button("add"):
        items.append("x")     # ok: a `StateList` write notifies its readers
```

## `single-overload`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.100">0.0.100</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22single-overload%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1064" target="_blank">View source</a>
</small>


**What it does**


Checks for functions and methods with only one `@overload` declaration.

**Why is this bad?**


An overload describes one of several ways to call a function. If one signature describes all valid
calls, keep the implementation and remove the overload declaration. In a stub file, keep the
declaration and remove the `@overload` decorator.

**Example**


```py
from typing import overload


# This overload definition can be removed.
@overload
def foo(x: int) -> int: ...  # error: [single-overload]
def foo(x: int) -> int:
    return x
```

**References**


- [Typing specification: Invalid overload definitions](https://typing.python.org/en/latest/spec/overload.html#invalid-overload-definitions)

**Rule history**


- v0.0.102: Changed the default severity from `error` to `warn`.

- v0.0.100: ty used to have a rule called `invalid-overload` that covered [`single-overload`](#single-overload),
    [`missing-overload-implementation`](#missing-overload-implementation), [`inconsistent-overload-implementation`](#inconsistent-overload-implementation),
    [`inconsistent-overload-decorator`](#inconsistent-overload-decorator), and [`misplaced-overload-decorator`](#misplaced-overload-decorator).

    The old `invalid-overload` rule was removed. If you previously had any configuration for
    `invalid-overload` specifically, you should go through the five rules to see if you want to
    configure them in the same way.

## `sliced-queryset-change`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.7">0.0.7</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22sliced-queryset-change%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2187" target="_blank">View source</a>
</small>


**What it does**

Checks for a method that changes the query of a django queryset called once a slice with
a limit or an offset was taken of it.

**Why is this bad?**

django raises `TypeError` for `filter()`, `exclude()` and `get()` given a lookup, and for
`delete()`, `update()`, `order_by()`, `distinct()`, `extra()`, `earliest()`, `latest()`,
`in_bulk()` and `last()`, on a sliced queryset.

**Example**


```py
Book.objects.all()[:5].filter(title="x")  # error: cannot filter a query once a slice has been taken
```

Filter before taking the slice:

```py
Book.objects.filter(title="x")[:5]
```

## `state-write-in-composition`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.40">0.0.1-alpha.40</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22state-write-in-composition%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3953" target="_blank">View source</a>
</small>


**What it does**


Checks for a write to `basedpython_ui` state made while a composition is running: in a composable's
body or in a `once` content block written in it, an assignment to a `State`'s `.value` (plain or
augmented), a call to `State.set` / `State.update`, or a mutating call, subscript store or delete
on a `StateList` / `StateDict`.

Writes made from a handler block, a lambda, a nested `def` or an effect block are not in
composition: those run later, in response to an event, and are the right place for them.

**Why is this bad?**


Composition is a pure description of the ui for the current state. A write made while composing
invalidates the very scope being composed (or one already composed this frame), which would loop
or show a frame that is half old and half new. The runtime raises `CompositionError` before
applying such a write; this check reports it at the source.

**Examples**


```by
from basedpython_ui import composable, state, Button, Text

@composable
def Counter():
    let count = state(0)
    count.value = 1           # error: written while `Counter` is composing
    Text(f"{count.value}")
    Button("+"):
        count.value += 1      # ok: a handler runs after composition
```

## `static-assert-error`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22static-assert-error%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5448" target="_blank">View source</a>
</small>


**What it does**


Makes sure that the argument of `static_assert` is statically known to be true.

**Why is this bad?**


A `static_assert` call represents an explicit request from the user for the type checker to emit an
error if the argument cannot be verified to evaluate to `True` in a boolean context.

**Examples**


```python
from ty_extensions import static_assert

# evaluates to `False`
static_assert(1 + 1 == 3)  # error

# does not have a statically known truthiness
static_assert(int(2.0 * 3.0) == 6)  # error
```

Note that running this example would require the
[`ty-extensions`](https://pypi.org/project/ty-extensions/) package.

## `subclass-of-dataclass-with-order`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.39">0.0.39</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22subclass-of-dataclass-with-order%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4976" target="_blank">View source</a>
</small>


**What it does**


Checks for classes that inherit from a dataclass with `order=True`.

**Why is this bad?**


When a dataclass has `order=True`, comparison methods (`__lt__`, `__le__`, `__gt__`, `__ge__`) are
generated that compare instances as tuples of their fields. These methods raise a `TypeError` at
runtime when comparing instances of different classes in the inheritance hierarchy, even if one is a
subclass of the other.

This violates the [Liskov Substitution Principle][liskov-substitution-principle] because child class
instances cannot be used in all contexts where parent class instances are expected.

**Example**


```python
from dataclasses import dataclass


@dataclass(order=True)
class Parent:
    value: int


class Child(Parent):  # error
    pass


# At runtime, this raises TypeError:
# Child(1) < Parent(2)
```

Consider using [`functools.total_ordering`][total_ordering] instead, which does not have this
limitation.

[liskov-substitution-principle]: https://en.wikipedia.org/wiki/Liskov_substitution_principle
[total_ordering]: https://docs.python.org/3/library/functools.html#functools.total_ordering

## `subclass-of-final-class`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22subclass-of-final-class%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1408" target="_blank">View source</a>
</small>


**What it does**


Checks for classes that subclass final classes.

**Why is this bad?**


Decorating a class with `@final` declares to the type checker that it should not be subclassed.

**Example**


```python
from typing import final


@final
class A: ...


class B(A): ...  # error
```

## `subclass-of-sealed-class`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22subclass-of-sealed-class%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1417" target="_blank">View source</a>
</small>


**What it does**

Checks for classes that subclass a basedpython `sealed` class from outside
the workspace in which the sealed class is defined.

**Why is this bad?**

A `sealed` class declares a closed set of subclasses. It may be subclassed
freely from anywhere within its own workspace, but not from a dependency,
so that the set of subclasses is fully known.

**Example**


```by
# in a dependency:
sealed class Shape

# in your workspace:
class Circle(Shape): ...  # error: `Shape` is sealed in another workspace
```

## `super-call-in-named-tuple-method`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.30">0.0.1-alpha.30</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22super-call-in-named-tuple-method%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5194" target="_blank">View source</a>
</small>


**What it does**


Checks for calls to `super()` inside methods of `NamedTuple` classes.

**Why is this bad?**


Using `super()` in a method of a `NamedTuple` class will raise an exception at runtime.

**Examples**


```python
from typing import NamedTuple


class F(NamedTuple):
    x: int

    def method(self):
        # super() is not supported in methods of NamedTuple classes
        super()  # error
```

**References**


- [Python documentation: super()](https://docs.python.org/3/library/functions.html#super)

## `suspicious-type-is-narrowing`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.106">0.0.106</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22suspicious-type-is-narrowing%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1195" target="_blank">View source</a>
</small>


**What it does**


Checks for `TypeIs[T]` return annotations where `T` can overlap with the declared type of the
parameter being narrowed but is not [assignable to] it.

This is a sibling rule to [`disjoint-type-is-narrowing`](#disjoint-type-is-narrowing), which flags `TypeIs` functions where `T` is
disjoint from the declared type of the parameter being narrowed. Unlike those cases, which are
always useless, the cases caught by this rule can be sound and useful in some situations.
Nonetheless, their usefulness is rare; this rule can often help identify mistakes in your code.

**Why is this bad?**


`TypeIs` allows you to define functions that help ty narrow the type of an object based on a runtime
check. For example:

```python
from typing_extensions import TypeIs


def is_string(value: object) -> TypeIs[str]:
    return isinstance(value, str)


def process(value: int | str) -> None:
    if is_string(value):
        print(value.upper())  # value is a str
    else:
        print(value.bit_length())  # value is an int
```

When a `TypeIs[T]` function returns `True`, ty combines its existing knowledge of the argument's
type with the knowledge that it is also of type `T`. When the function returns `False`, ty can
exclude `T` from the argument's possible types.

For the inputs the function accepts, `TypeIs[T]` promises to return `True` exactly when the argument
is a `T`. Checking that `T` is [assignable to] the parameter type helps catch mistakes in the choice
of `T`. A target that is too broad can be a sign that the annotation describes a different test from
the one the function performs.

**Examples**


`bad.py`:

```python
from collections.abc import Sequence
from typing_extensions import TypeIs, TypeAlias

Selection: TypeAlias = int | list[int] | set[int]


# error: "`Sequence[int]` is not assignable to the declared parameter type `int | list[int] | set[int]`"
def is_collection(value: Selection) -> TypeIs[Sequence[int]]:
    return isinstance(value, (list, set))


def first_three(value: Selection) -> None:
    if is_collection(value):
        # this will raise an exception if `value` is a `set`,
        # but the `TypeIs[Sequence[int]]` annotation tells ty the value is a sequence
        print(value[:3])


first_three({1, 2, 3})  # 💥
```

Lists of integers match both `Selection` and `Sequence[int]`. Tuples of integers also match
`Sequence[int]`, which makes it too broad for `Selection`. The function returns `True` for sets even
though a set is outside the declared narrowed type.

Declare the types for which the function returns `True`. ty can then flag the slice on a set:

`good.py`:

```py
from typing_extensions import TypeIs, TypeAlias

Selection: TypeAlias = int | list[int] | set[int]


# no error: `list[int] | set[int]` is assignable to `int | list[int] | set[int]`
def is_collection(value: Selection) -> TypeIs[list[int] | set[int]]:
    return isinstance(value, (list, set))


def first_three(value: Selection) -> None:
    if is_collection(value):
        # with the corrected `TypeIs` function, ty can now detect the invalid
        # subscription and emit an appropriate error:
        #
        # error: [not-subscriptable] "Cannot subscript object of type `set[int]`"
        print(value[:3])


first_three({1, 2, 3})  # 💥
```

**Rule status**


This rule has [warning severity] by default because violating the assignability restriction does not
necessarily make a narrowing function unsafe.

For example, the following function performs sound narrowing, but is still flagged by this rule:

<!-- fmt:off -->

```python
from typing_extensions import TypeIs


class Foo: ...
class Bar: ...
class Both(Foo, Bar): ...


# Although `Bar` is not assignable to `Foo`, an object can be an instance of both classes.
def is_bar(value: Foo) -> TypeIs[Bar]:  # error: "`Bar` is not assignable to the declared parameter type `Foo`"
    return isinstance(value, Bar)
```

<!-- fmt:on -->

**References**


[Typing specification] rules for `TypeIs` functions.

**Rule history**


- v0.0.1-alpha.11: First reported as part of [`invalid-type-guard-definition`](#invalid-type-guard-definition).
- v0.0.106: Split out from [`invalid-type-guard-definition`](#invalid-type-guard-definition) as a standalone rule.

[assignable to]: https://typing.python.org/en/latest/spec/glossary.html#term-assignable
[typing specification]: https://typing.python.org/en/latest/spec/narrowing.html#typeis
[warning severity]: https://docs.astral.sh/ty/rules/#rule-levels

## `template-member-alters-data`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22template-member-alters-data%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L545" target="_blank">View source</a>
</small>


**What it does**

Checks for a `{{ }}` lookup landing on a method django refuses to call
from a template.

**Why is this bad?**

Django calls whatever a lookup lands on, except a method marked
`alters_data = True` — a template is not allowed to write to the
database. Rather than call it, django renders `string_if_invalid` — the
empty string by default — silently, with no error and no output.

The methods django marks are the ones that write: `save`, `delete` and
their `async` twins on a model, and the `create`/`update`/`bulk_*`
family on a queryset, a manager and the manager behind a relation.
Overriding one keeps the mark, so an override is reported too, exactly
as django's own `AltersData` propagates it at runtime.

**Examples**

```django
{{ book.save }}     {# warning: renders nothing #}
{{ book.title }}    {# ok #}
```

## `template-member-needs-arguments`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22template-member-needs-arguments%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L517" target="_blank">View source</a>
</small>


**What it does**

Checks for a `{{ }}` lookup landing on a method that cannot be called
without arguments.

**Why is this bad?**

Django calls whatever a lookup lands on. A method that needs an argument
cannot be called, so django renders `string_if_invalid` — the empty string
by default — silently, with no error and no output.

**Examples**

```python
class Book:
    def headline(self, length: int) -> str: ...
    def title(self) -> str: ...
```

```django
{{ book.headline }}    {# warning: renders nothing #}
{{ book.title }}       {# ok #}
```

## `too-many-positional-arguments`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22too-many-positional-arguments%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5176" target="_blank">View source</a>
</small>


**What it does**


Checks for calls that pass more positional arguments than the callable can accept.

**Why is this bad?**


Passing too many positional arguments will raise `TypeError` at runtime.

**Example**


```python
def f(): ...


f("foo")  # error
```

## `trailing-lambda-control-flow`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22trailing-lambda-control-flow%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3310" target="_blank">View source</a>
</small>


**What it does**

Checks for a `return` in a trailing-lambda block whose callback is **not**
`once`.

**Why is this bad?**

A block bound to a `once` callback runs exactly once, like a `with` body,
so its `return` may target the enclosing function. A non-`once` callback
may run any number of times (or not at all), so the block is an ordinary
closure — a `return` would leave the block, not the enclosing scope, which
is almost never what the caller intends.

A `break` / `continue` that would leave the block is already reported as
being outside a loop (the block is a function scope), so this lint covers
only `return`.

**Example**


```by
def each(items: list[int], fn: (int) -> None): ...

def find(items: list[int]) -> int:
    each(items):
        return it  # error: `return` in a non-`once` block leaves the block
    return -1
```

## `trailing-lambda-parameters`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22trailing-lambda-parameters%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3789" target="_blank">View source</a>
</small>


**What it does**

Checks for a trailing-lambda block and its callback disagreeing about
what the call passes: a callback that takes arguments the block has no
parameter for, and a body that reads an `it` the callback never fills.

**Why is this bad?**

A block binds one argument, as `it` — plus its callback's implicit
receiver, which the body spells `self` and reads members off
unqualified. A callback that takes more than that, or takes a variadic
parameter, passes arguments the block cannot name, and would be called
with more arguments than it declares.

The other direction is a callback that passes nothing. The block still
has its `it` parameter — the lambda the lowering writes always declares
one, so `it` inside the block always means that parameter and never an
outer name — but a callback invoked as `fn()` leaves it at its `None`
default, so reading it reads a value the call never sent.

**Example**


```by
def f(a: (int, str) -> None):
    a(1, "two")

f:  # error: the block binds only `it`, so `"two"` has nowhere to go
    print(it)

def g(a: () -> None):
    a()

g:
    print(it)  # error: `g`'s callback passes nothing for `it`
```

## `trailing-lambda-return-type`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22trailing-lambda-return-type%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3759" target="_blank">View source</a>
</small>


**What it does**

Checks for a trailing-lambda block whose callback's declared return type
does not accept `None`.

**Why is this bad?**

A trailing-lambda block lowers to a function that returns `None` (in a
`once` block a `return` targets the *enclosing* function, not the block).
A callback whose return type does not accept `None` — `int`, `str`, … —
can never be satisfied by the block. A return type that merely accepts
`None` (`None` itself, `int | None`, `object`) is fine; other non-`None`
return types are not yet supported.

**Example**


```by
def f(a: (int) -> str):  # callback returns `str`
    print(a(1))

f:  # error: the block returns `None`, not `str`
    print(it)
```

## `truthiness-test-of-callable`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.83">0.0.83</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22truthiness-test-of-callable%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5726" target="_blank">View source</a>
</small>


**What it does**


Detects suspicious truthiness tests of `Callable`-typed values and unions of callable types.

**Why is this bad?**


`Callable`-typed variables are nearly always functions in practice, and functions are always truthy.
If `predicate` is a variable inferred as having a `Callable` type, therefore, a boolean test such as
`if predicate:` is usually not what you want; `if predicate()` (or similar) is usually what was
intended.

**Examples**


```py
from collections.abc import Callable


def announce_if_ready(is_ready: Callable[[], bool]):
    if is_ready:  # error: [truthiness-test-of-callable]
        print("Ready")
```

You probably meant to call the value instead:

```py
def announce_if_ready_fixed(is_ready: Callable[[], bool]):
    if is_ready():  # no diagnostic
        print("Ready")
```

**See also**


- [`redundant-condition`](#redundant-condition) and [`redundant-condition-strict`](#redundant-condition-strict) detect conditions that can be inferred as
    always being truthy or falsy
- [`truthiness-test-of-iterable`](#truthiness-test-of-iterable) detects suspicious boolean tests where `Iterable`-typed variables
    are tested for their truthiness

## `truthiness-test-of-iterable`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.83">0.0.83</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22truthiness-test-of-iterable%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5735" target="_blank">View source</a>
</small>


**What it does**


Detects boolean conditions where variables typed as `Iterable`, `Iterator`, `Generator` or similar
are tested for their truthiness.

**Why is this bad?**


Testing an `Iterable` object for truthiness strongly suggests that the code expects the object to
evaluate as falsy in a boolean context if it is empty. However, even empty `Iterable` objects can be
truthy if they do not define `__len__` or `__bool__`. The classic example of this is a generator:
unevaluated generators in Python are always truthy, even if they do not yield any elements at
runtime.

**Examples**


```py
from collections.abc import Iterable


def process(items: Iterable[int]):
    if items:  # error: [truthiness-test-of-iterable]
        print("Received items")
    else:
        print("Didn't receive any items")


# prints "Received items", even though the passed-in generator is empty!
process(x for x in range(42) if x > 43)
```

If `process` in the above example does not need to accept generators, one solution is to rewrite the
annotation to use `Collection` instead of `Iterable`. `Collection` mandates that the object passed
in must define `__len__`, making a truthiness test much more likely to be meaningful:

```py
from collections.abc import Collection


def process(items: Collection[int]):
    if items:  # no diagnostic
        print("Received items")
    else:
        print("Didn't receive any items")


# passing in a generator is now rejected:
# error: [invalid-argument-type] "Expected `Collection[int]`, found `GeneratorType[Never, None, None]`"
process(x for x in range(42) if x > 43)
```

If the function must also accept generators, another solution can be to collect the iterable into a
tuple or list before testing its length:

```py
def process(items: Iterable[int]):
    collected = tuple(items)
    if collected:  # no diagnostic
        print("Received items")
    else:
        print("Didn't receive any items")


# correctly prints "Didn't receive any items"
process(x for x in range(42) if x > 43)
```

**See also**


- [`redundant-condition`](#redundant-condition) and [`redundant-condition-strict`](#redundant-condition-strict) detect conditions that can be inferred as
    always being truthy or falsy
- [`truthiness-test-of-callable`](#truthiness-test-of-callable) detects suspicious boolean tests where `Callable`-typed variables
    are tested for their truthiness

## `truthiness-test-of-none-union`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · Level under <code>ty-compatible</code>: <code>ignore</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.85">0.0.85</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22truthiness-test-of-none-union%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5689" target="_blank">View source</a>
</small>


**What it does**


Detects truthiness checks of unions with `None` whose non-`None` part can also be falsy, like an
`if value: ...` check on a value of type `int | None`.

This rule warns by default, and is disabled under the `ty-compatible` preset. It can catch mistakes
where a valid value is confused with missing data, but may also flag code that deliberately treats
`None` and other falsy values alike.

**Why is this bad?**


`None` is a sentinel often used to indicate the absence of a meaningful value. A variable annotated
as `int | None` can hold an integer or `None`. Since `None` is falsy, testing an object's truthiness
is a common way to check whether a value is present, but this can lead to incorrect behavior. An
object of type `int | None` can still be falsy even if it is an integer, since `0` is falsy. Boolean
tests on objects of type `str | None`, `bytes | None`, or `list | None` have similar pitfalls: an
empty string, bytestring, or list is also falsy in Python.

**Examples**


Consider a function that returns at most a given number of items, or all items if no limit was
provided:

```py
def take(items: list[str], limit: int | None = None) -> list[str]:
    if not limit:  # error: [truthiness-test-of-none-union]
        return items
    return items[:limit]
```

The intention here is that `take(items, 0)` should return no items. But because both `None` and `0`
are falsy, it returns all of them instead. Checking explicitly for `None` fixes the mistake:

```py
def take(items: list[str], limit: int | None = None) -> list[str]:
    if limit is None:
        return items
    return items[:limit]
```

**Known issues and workarounds**


This rule can trigger on conditions that intentionally treat missing and empty values alike. For
example, the following function intentionally treats both `None` and empty lists as equivalent:

```py
def default_preset(presets: list[str] | None) -> str:
    if presets:  # error: [truthiness-test-of-none-union]
        return presets[0]
    return "auto"
```

Replacing the condition with `presets is not None` would introduce an `IndexError` for an empty
list.

Checking that `presets` is a list before testing its truthiness preserves the intended behavior
without triggering the rule:

```py
def default_preset(presets: list[str] | None) -> str:
    if isinstance(presets, list) and presets:
        return presets[0]
    return "auto"
```

**See also**


[`redundant-condition`](#redundant-condition) and [`redundant-condition-strict`](#redundant-condition-strict) detect Boolean conditions that are always
true or always false.

## `type-assertion-failure`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22type-assertion-failure%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5158" target="_blank">View source</a>
</small>


**What it does**


Checks for `assert_type()` and `assert_never()` calls where the actual type is not the same as the
asserted type.

**Why is this bad?**


`assert_type()` allows confirming the inferred type of a certain value.

**Example**


```toml
[environment]
python-version = "3.11"
```

```python
from typing import assert_type


def _(x: int):
    assert_type(x, int)  # fine
    # Actual type does not match asserted type
    assert_type(x, str)  # error
```

## `unannotated-model-field`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.4">0.0.1-alpha.4</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unannotated-model-field%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2470" target="_blank">View source</a>
</small>


**What it does**

Checks for a pydantic model field assigned a field specifier
(`Field(...)`) without a type annotation.

**Why is this bad?**

Pydantic requires every field to be annotated. An unannotated
`name = Field(...)` is not collected as a field and raises
`PydanticUserError` when the model class is created.

**Example**


```py
from pydantic import BaseModel, Field

class User(BaseModel):
    name = Field(default="")  # error: needs a type annotation
```

## `unavailable-implicit-super-arguments`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unavailable-implicit-super-arguments%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5185" target="_blank">View source</a>
</small>


**What it does**


Detects invalid `super()` calls where implicit arguments like the enclosing class or first method
argument are unavailable.

**Why is this bad?**


When `super()` is used without arguments, Python tries to find two things: the nearest enclosing
class and the first argument of the immediately enclosing function (typically self or cls). If
either of these is missing, the call will fail at runtime with a `RuntimeError`.

**Examples**


```python
# no enclosing class or function found
super()  # error


def func():
    # no enclosing class or first argument exists
    super()  # error


class A:
    # no enclosing function to provide the first argument
    f = super()  # error

    def method(self):
        def nested():
            # first argument does not exist in this nested function
            super()  # error

        # first argument does not exist in this lambda
        lambda: super()  # error

        # argument is not available in generator expression
        (super() for _ in range(10))  # error

        super()  # okay! both enclosing class and first argument are available
```

**References**


- [Python documentation: super()](https://docs.python.org/3/library/functions.html#super)

## `unbound-type-variable`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.21">0.0.21</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unbound-type-variable%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1231" target="_blank">View source</a>
</small>


**What it does**


Checks for type variables that are used in a scope where they are not bound to any enclosing generic
context.

**Why is this bad?**


Using a type variable outside of a scope that binds it has no well-defined meaning.

**Examples**


```python
from typing import TypeVar, Generic

T = TypeVar("T")
S = TypeVar("S")

# unbound type variable in module scope
x: T  # error


class C(Generic[T]):
    # S is not in this class's generic context
    x: list[S] = []  # error
```

**References**


- [Typing spec: Scoping rules for type variables](https://typing.python.org/en/latest/spec/generics.html#scoping-rules-for-type-variables)

## `uncalled-assertion`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22uncalled-assertion%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1792" target="_blank">View source</a>
</small>


**What it does**

Checks for an assertion of Playwright's `expect` that is a statement of its own and is
not called.

**Why is this bad?**

Nothing is checked, and the test passes whatever the page shows.

**Example**


```py
from playwright.sync_api import Page, expect

def test_title(page: Page):
    expect(page.get_by_role("heading")).to_be_visible  # error
```

## `unclosed-template-block`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unclosed-template-block%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L40" target="_blank">View source</a>
</small>


**What it does**

Checks for a block tag in a django template whose closing tag is missing.

**Why is this bad?**

Django raises `TemplateSyntaxError` when it compiles the template, so the
page does not render at all.

Only a tag known to open a block is reported: one of django's own, or one
the project registers with `@register.simple_block_tag`.

**Examples**

```django
{% if user.is_staff %}    {# error: no `{% endif %}` #}
  <p>hello</p>
```

## `undeclared-dependency`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.39">0.0.1-alpha.39</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22undeclared-dependency%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5252" target="_blank">View source</a>
</small>


**What it does**


Checks for imports of an installed distribution the project never declared
a dependency on.

**Why is this bad?**


The import only works because something else the project depends on
happened to pull the distribution in. Nothing keeps that true: the
dependency that brought it can drop it, or move to a version that no longer
needs it, and then the import fails for everyone installing the project
fresh — while continuing to work in the environment it was written in.

Depending on something means saying so.

**Examples**


`requests` installs `charset_normalizer`, but a project that only declares
`requests` has not declared `charset_normalizer`:

```toml
[project]
name = "my-lib"
dependencies = ["requests"]
```

```python
import charset_normalizer  # error: [undeclared-dependency]
```

Adding it to `[project].dependencies` fixes the import. In an editor this
is offered as a quick fix.

**Configuration**


The check is only made when the project says what it depends on: a project
with no `[project]` table, an environment with no install metadata, and a
module ty cannot attribute to a distribution are all cases where nothing is
reported.

A dependency can also declare that part of what it hands out is another
distribution, and then importing that one is not reported:

```toml
# the dependency's own pyproject.toml
[tool.basedpython.analysis]
exported-dependencies = ["numpy"]
```

A build writes this into the `by.typed` marker its package ships, which is
what the projects depending on it read.

## `undeclared-raise`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.37">0.0.1-alpha.37</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22undeclared-raise%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2534" target="_blank">View source</a>
</small>


**What it does**

Checks for a basedpython function that can raise an exception its
`raises` clause does not include.

**Why is this bad?**

A `raises` clause is the function's contract about what can escape a
call to it. Callers rely on that set to decide what they must handle, so
an exception outside it escapes somewhere nobody expects it.

**Example**


```by
def f() raises TypeError:
    raise ValueError  # error: `ValueError` is not declared
```

## `undefined-reveal`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22undefined-reveal%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5203" target="_blank">View source</a>
</small>


**What it does**


Checks for calls to `reveal_type` without importing it.

**Why is this bad?**


Using `reveal_type` without importing it will raise a `NameError` at runtime.

**Examples**


```python
# NameError: name 'reveal_type' is not defined
# error
reveal_type(1)  # revealed: Literal[1]
```

## `unestablished-assertion-guard`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.40">0.0.1-alpha.40</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unestablished-assertion-guard%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3396" target="_blank">View source</a>
</small>


**What it does**

Checks that a function with a basedpython assertion guard establishes what it asserts
wherever it returns.

**Why is this bad?**

`-> asserts x` tells every caller that `x` is truthy once the call has returned, and each
call narrows its argument on the strength of that. A body that can return without having
established it — by falling off its end, or through a `return` — narrows the caller's
argument to something it may not be.

**Example**


```by
def check(x: int | None) -> asserts x:  # error: `x` can still be `0` here
    if x is None:
        raise ValueError
```

Use instead:

```by
def check(x: int | None) -> asserts x:
    assert x
```

## `unguarded-operand`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.2">0.0.2</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unguarded-operand%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3607" target="_blank">View source</a>
</small>


**What it does**

Checks that an operator dunder of a `.py` class tests its operand before it returns a
value with it, or raises.

**Why is this bad?**

Python calls `__add__`, `__eq__` and the other operator dunders with whatever the other
operand is. An operand outside what the parameter's annotation can tell apart at runtime
is read as handed back with `NotImplemented`, so that python asks the other operand next,
and the type of `a + b` is worked out on the strength of that. A method that returns a
value for such an operand answers an operation that was typed as answered somewhere else.

A `.by` operator dunder is lowered with the test, so this only applies to a `.py` one, and
only while `analysis.checked-operator-operands` is enabled.

**Example**


```python
class Money:
    def __add__(self, other: "Money") -> "Money":
        return Money()  # error: `other` may be outside `Money` here
```

Use instead:

```python
class Money:
    def __add__(self, other: "Money") -> "Money":
        if not isinstance(other, Money):
            return NotImplemented
        return Money()
```

## `unhandled-exception`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.37">0.0.1-alpha.37</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unhandled-exception%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2584" target="_blank">View source</a>
</small>


**What it does**

Checks for an exception that can escape a basedpython `main` function.

**Why is this bad?**

`main` is the program's entry point, so it has no caller to handle what
it raises. An exception escaping it terminates the program with a
traceback rather than an error the program chose to report.

**Example**


```by
def read() raises OSError: ...

def main():
    read()  # error: `OSError` can escape `main`
```

## `unknown-argument`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unknown-argument%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5212" target="_blank">View source</a>
</small>


**What it does**


Checks for keyword arguments in calls that don't match any parameter of the callable.

**Why is this bad?**


Providing an unknown keyword argument will raise `TypeError` at runtime.

**Example**


```python
def f(x: int) -> int:
    return x


f(x=1, y=2)  # error
```

## `unknown-fixture`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.36">0.0.1-alpha.36</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unknown-fixture%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2909" target="_blank">View source</a>
</small>


**What it does**

Checks a pytest test or fixture parameter that resolves to no known
fixture, and a fixture's name written as a string where pytest looks
it up as it looks up a parameter of that name: an argument of a
`usefixtures` mark, and the argument of `request.getfixturevalue`
called on the `request` pytest gives a test or a fixture.

**Why is this bad?**

pytest fails such a request with a "fixture not found" error, as it
sets the test up, or for `getfixturevalue`, as the call runs. A renamed
or misspelled fixture leaves a request that no provider satisfies.

`getfixturevalue` raises `FixtureLookupError`, which code may catch, so
a call is reported only where that certainly fails the test: the call
runs whenever the function runs on past what comes before it, in no
`try` or `with`, and the test may not be marked `xfail`. A string is
not reported for a test whose marks may come from something besides the
marks written on it, such as a decorator or a module that applies a
`parametrize` mark to it. A fixture declared with `params` that the test
does not parametrize, as what the test asks for before it runs shows, is
reported too, as pytest refuses to set it up.

**Plugins**

A fixture can come from a plugin rather than the project: pytest's own
plugins, the `pytest11` entry points of the installed distributions,
and the plugins `-p` in the configuration's `addopts` or a
`pytest_plugins` names. Those are searched too, and a `-p no:<name>`
or `--disable-plugin-autoload` in `addopts` is honored.

Nothing is reported for an argument that something this check cannot
read may supply: a plugin that does not resolve or computes its
`pytest_plugins` or its fixtures, a `pytest_generate_tests` hook that
may parametrize that name, an import or assignment of that name in the
module or a `conftest.py`, a fixture declared inside a function of a
plugin, the module or a `conftest.py` that may be bound under that
name, or a decorator that is not a pytest mark.

A hook parametrizes only the names its `metafunc.parametrize(...)`
calls spell, unless it passes `metafunc` itself on or reads attributes
of it other than `fixturenames`, `definition` and `config`. A name
parametrized with `indirect=True` still needs a fixture.

Reading `metafunc.definition` or `metafunc.config`, even to pass them
on, is assumed to parametrize nothing. Through private API the test
item and the configuration can add fixtures, but so can the ones every
other hook receives, and those are not taken to add any either.

A fixture declared inside a function may be bound under the name its
decorator gives it, under a name its f-string name matches, or under
any name when it is given none or a name that is not literal text.

Fixtures a plugin registers while it runs cannot be seen, and neither
can the environment or command line pytest is run with.

**Example**


```py
def test_thing(no_such_fixture) -> None:  # requests an unknown fixture
    ...

@pytest.mark.usefixtures("no_such_fixture")  # so does this mark
def test_marked(request) -> None:
    request.getfixturevalue("no_such_fixture")  # and this call
```

## `unknown-mark`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.4">0.0.4</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unknown-mark%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3071" target="_blank">View source</a>
</small>


**What it does**

Checks for a pytest mark that pytest refuses by its name as it imports a test module: one
no marker is registered for under strict markers, which `--strict-markers` or `--strict`
in `addopts` before pytest 9.0, and the `strict_markers` or `strict` option from 9.0,
turn on, a misspelling of `parametrize`, which pytest refuses whatever its options say,
and a name that starts with `_`. A mark is checked where importing the module certainly
makes it from pytest's own `pytest.mark`: in a decorator, a parameter's default, a class's
bases or an assignment at the top of the module or of a class body in it, outside any
other statement, where nothing pytest imports before it is configured imports the module.

The markers are those pytest registers, those the `markers` option of the configuration
gives, and those the hooks of every plugin and `conftest.py` a run may load register with
`config.addinivalue_line("markers", ...)`. Every use a hook makes of the configuration,
the plugin manager or the parser is read, and where one cannot be read, or code writes the
private state of `pytest.mark`, or `addopts` gives `--confcutdir`, no mark is reported for
its name.

**Why is this bad?**

Importing the module fails, and pytest collects none of its tests. Without strict
markers pytest only warns of an unregistered mark, which this rule leaves alone.

**Example**


```toml
[tool.pytest.ini_options]
addopts = "--strict-markers"
markers = ["slow: tests that take long"]
```

```py
import pytest

@pytest.mark.slo  # error: [unknown-mark]
def test_import() -> None: ...
```

<a id="ignore-comment-unknown-rule"></a>

## `unknown-rule-in-ignore-comment`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22unknown-rule-in-ignore-comment%22+OR+%22ignore-comment-unknown-rule%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fsuppression.rs#L49" target="_blank">View source</a>
</small>


**What it does**


Checks for `ty: ignore[code]` or `type: ignore[ty:code]` comments where `code` isn't a known lint
rule.

**Why is this bad?**


A `ty: ignore[code]` or a `type: ignore[ty:code]` directive with a `code` that doesn't match any
known rule will not suppress any type errors, and is probably a mistake.

**Examples**


```py
# error
a = 20 / 1  # ty: ignore[division-by-zer]
```

Use instead:

```py
a = 20 / 0  # ty: ignore[division-by-zero]
```

**Rule history**


- v0.0.109: Renamed from [`ignore-comment-unknown-rule`](#ignore-comment-unknown-rule) to [`unknown-rule-in-ignore-comment`](#unknown-rule-in-ignore-comment).

    [`ignore-comment-unknown-rule`](#ignore-comment-unknown-rule) remains as a compatibility alias for this rule.

## `unknown-template-block`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unknown-template-block%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L327" target="_blank">View source</a>
</small>


**What it does**

Checks for a `{% block %}` overriding a block no ancestor template
declares.

**Why is this bad?**

A child template's blocks are rendered by the parent, so a block the
parent never declares is never rendered — silently, with no error and no
output.

Only a block written at the top level of a template that `{% extends %}`
something is reported. A block nested inside another one is rendered as
part of its enclosing block and needs no declaration above it.

**Examples**

```django
{# base.html declares `content`, and nothing else #}
{% extends "base.html" %}
{% block sidebar %}hello{% endblock %}    {# warning: never rendered #}
```

## `unknown-template-filter`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unknown-template-filter%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L136" target="_blank">View source</a>
</small>


**What it does**

Checks for a filter no library the template can reach registers.

**Why is this bad?**

Django raises `TemplateSyntaxError` when it compiles the template, so the
page does not render at all.

A filter whose library the template has simply not loaded is reported as
[`unloaded-template-library`](#unloaded-template-library) instead.

**Examples**

```django
{{ book.title|uppercase }}    {# error: the filter is `upper` #}
```

## `unknown-template-library`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unknown-template-library%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L90" target="_blank">View source</a>
</small>


**What it does**

Checks for a `{% load %}` of a tag library the project does not have.

**Why is this bad?**

Django raises `TemplateSyntaxError` when it compiles the template, so the
page does not render at all.

A library is a `templatetags` module of the project or of one of the apps
`INSTALLED_APPS` names. Nothing is reported unless the settings module was
found and every installed app resolved, since a library that cannot be
reached is not a library that is missing.

**Examples**

```django
{% load blog_xtras %}    {# error: the library is `blog_extras` #}
```

## `unknown-template-tag`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unknown-template-tag%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L114" target="_blank">View source</a>
</small>


**What it does**

Checks for a tag no library the template can reach registers.

**Why is this bad?**

Django raises `TemplateSyntaxError` when it compiles the template, so the
page does not render at all.

A tag whose library the template has simply not loaded is reported as
[`unloaded-template-library`](#unloaded-template-library) instead.

**Examples**

```django
{% iff user.is_staff %}    {# error: no such tag #}
```

## `unknown-typed-dict-constructor-key`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.100">0.0.100</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unknown-typed-dict-constructor-key%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L6106" target="_blank">View source</a>
</small>


**What it does**


Reports `TypedDict` constructions where an unknown key is or may be provided.

**Why is this bad?**


An unexpected key in a constructor often means a field name was misspelled. Even an implicitly open
`TypedDict` rejects an explicitly supplied key it does not declare.

**Examples**


```python
from typing_extensions import TypedDict, NotRequired


class Person(TypedDict):
    name: str
    age: NotRequired[int]


# error: "Unknown key "aeg""
carol = Person(name="Carol", aeg=25)  # typo!


# error: "Unknown key "nickname""
bob: Person = {"name": "Robert", "nickname": "Bob", "age": 30}  # unknown key!
```

If a `TypedDict` is declared with `closed=True`, this rule will also flag a string key being passed
to the constructor, as this might introduce an illegal extra item:

```py
import json
from typing_extensions import TypedDict


class NotificationPatch(TypedDict, closed=True, total=False):
    email: bool
    sms: bool


def encode_patch(channel: str, enabled: bool) -> str:
    # error: "Non-literal string key may be unknown"
    payload: NotificationPatch = {channel: enabled}
    return json.dumps(payload)
```

## `unloaded-template-library`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unloaded-template-library%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L158" target="_blank">View source</a>
</small>


**What it does**

Checks for a tag or filter used without the `{% load %}` it needs.

**Why is this bad?**

Django raises `TemplateSyntaxError` when it compiles the template, so the
page does not render at all — the tag exists, but not in this template.

A library named by `TEMPLATES[*]["OPTIONS"]["builtins"]` is loaded into
every template already and is never reported.

**Examples**

```django
{% static 'css/site.css' %}    {# error: needs `{% load static %}` #}
```

## `unmatched-template-close`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unmatched-template-close%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L63" target="_blank">View source</a>
</small>


**What it does**

Checks for a closing tag in a django template that closes nothing.

**Why is this bad?**

Django raises `TemplateSyntaxError` when it compiles the template, so the
page does not render at all.

An `{% endblock %}` that names a block closes nothing where the block open
there has another name.

**Examples**

```django
{% for book in books %}
  <p>{{ book.title }}</p>
{% endwith %}    {# error: nothing here opened a `{% with %}` #}
{% endfor %}

{% block title %}{% endblock content %}    {# error: the block open is `title` #}
```

## `unmet-module-api`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.72">0.0.72</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unmet-module-api%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2006" target="_blank">View source</a>
</small>


**What it does**

Checks a module against the interfaces it is obliged to answer, whether it
declared one itself with `implements` or a package it lives in imposed one
with `implements ... for`.

**Why is this bad?**

A module that is meant to be used through an interface — a plugin, a
backend, a settings module — is otherwise only checked where something
assigns it to an interface-typed place. A plugin loaded by name is never
checked at all, and an error that does surface lands on the consumer
rather than on the module that broke.

**Example**


```by
protocol Backend:
    static def connect(url: str) -> None

implements Backend  # error: this module does not answer `Backend`
```

## `unnamed-aggregate`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.8">0.0.8</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unnamed-aggregate%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2216" target="_blank">View source</a>
</small>


**What it does**

Checks for an aggregate given to django's `annotate()`, `alias()` or `aggregate()` as a
positional argument that django can't name.

**Why is this bad?**

django names a positional aggregate by its `default_alias`, `"price__sum"` for
`Sum("price")`, which it gives only an aggregate of one named source expression. for any
other, as `Count("*")`, an aggregate given a `filter` or `Sum(F("price") + 1)`, it raises
`TypeError`.
`annotate()` and `alias()` raise `ValueError` for a keyword argument given the name a
positional aggregate is given, as `annotate(Sum("price"), price__sum=...)`.

**Example**


```py
Book.objects.annotate(Count("*"))  # error: django can't name the aggregate
```

Give it a name as a keyword argument instead:

```py
Book.objects.annotate(rows=Count("*"))
```

## `unobservable-dependency`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.40">0.0.1-alpha.40</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unobservable-dependency%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4130" target="_blank">View source</a>
</small>


**What it does**


Checks for a read, made while a `basedpython_ui` composition runs, of a value it cannot observe:
a load of a parameter of the composable (a `context` parameter included), of a module global, or
of a local captured from an enclosing function, whose type is neither deeply immutable nor one of
the framework's observables (`State`, `StateList`, `StateDict`, `Derived`, `Ambient`).

What runs while composing is the composable's body, the `once` content blocks and `local` blocks
written in it, and the lambda given to `derived(...)` / `remember(...)`. A handler block, a lambda,
a nested `def` or an effect block runs later, so a read there is not a dependency of the
composition. A name the composition binds itself — a local of the body or of a block, a `for`
target, a comprehension variable — is this run's own value and is not reported, whatever its
type; a `dynamic` value is exempt, as everywhere. A read-only view (`list[out str]`) is reported
like a plain `list`: it restricts this reader, not the other holders of the list.

**Why is this bad?**


A mutation of non-observable data is never a trigger: an immutable value cannot change, an
observable notifies its readers when it does, and a mutable value changes without telling anyone.
A composition that reads a mutable parameter or global therefore shows a stale ui after any change
to it — wherever that change is made: another module, a `.py` caller, a `dynamic` value, a
callback. [`silent-mutation`](#silent-mutation) reports the writes it can see; this check is what makes the guarantee
general, by keeping a composition from depending on such a value in the first place.

Hold the value in state (`state_list`, `state_dict`), pass an immutable value (a `tuple`, a
`frozen data class`), or read it only in a handler.

**Examples**


```by
from basedpython_ui import composable, state_list, Text

@composable
def Names(items: list[str]):
    Text(str(len(items)))       # error: read while `Names` composes, but nothing observes it

@composable
def Frozen(items: tuple[str, ...]):
    Text(str(len(items)))       # ok: a tuple cannot change

@composable
def Held():
    let items = state_list(["a"])
    Text(str(len(items)))       # ok: a `StateList` notifies its readers
```

## `unreadable-naming-pattern`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unreadable-naming-pattern%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2840" target="_blank">View source</a>
</small>


**What it does**

Checks for a write a pytest hook makes to one of the options pytest collects tests by,
`python_files`, `python_classes` and `python_functions`, whose pattern the checker cannot
read: a call of `config.addinivalue_line` whose option or line is not a literal, the list
`config.getini` returns for one of these options handed to other code, either method read
other than to call it, a hook that cannot be read, or a plugin registered at runtime
that cannot be read. A write made only by a hook pytest may call after it collects the
tests, such as `pytest_sessionfinish`, is reported too: only the hooks pytest calls as it
registers a plugin, such as `pytest_configure`, are known to run before. So is a write
some runs may not make: a call a hook may not make each time it runs, one on a value that
may not be the configuration, one passing one of several literals, and one made through a
hook, a function or a plugin a run may not read, as a hook defined under an `if` is.

A pattern a hook adds that is read collects what it names, and what pytest passes the
tests it collects is checked. A pattern that cannot be read adds nothing: no function or
class is taken to be a test for it, and the tests it names are not checked.

**Why is this bad?**

pytest may collect tests by the pattern, and what it passes them is not checked against
their bodies.

**Example**


```py
# conftest.py
import os

def pytest_configure(config):
    config.addinivalue_line("python_functions", os.environ["PREFIX"])  # warning
```

Write the pattern as a literal, or in the configuration file.

## `unresolved-global`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.15">0.0.1-alpha.15</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unresolved-global%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5502" target="_blank">View source</a>
</small>


**What it does**


Detects variables declared as `global` in an inner scope that have no explicit bindings or
declarations in the global scope.

**Why is this bad?**


Function bodies with `global` statements can run in any order (or not at all), which makes it hard
for static analysis tools to infer the types of globals without explicit definitions or
declarations.

**Example**


**Assigning without a global-scope declaration**


```python
def f():
    # unresolved global
    global x  # error
    x = 42


def g():
    print(x)  # unresolved reference
```

**Use instead**


**Declare the global**


```python
x: int


def f():
    global x
    x = 42


def g():
    print(x)
```

**Initialize the global**


```python
x: int | None = None


def f():
    global x
    x = 42


def g():
    print(x)
```

## `unresolved-narrowing-guard`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unresolved-narrowing-guard%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L3344" target="_blank">View source</a>
</small>


**What it does**

Checks for a basedpython narrowing return annotation whose place doesn't exist.

**Why is this bad?**

`-> asserts x` and `-> x is T` name the place a call narrows. The name is
resolved against the function's parameters, and otherwise against the places
visible where the guard is written. A name that is neither — a typo, or a
parameter that was later renamed — silently narrows nothing at every call site.

**Example**


```by
def check(value: int | None) -> asserts values:  # error: `values` is nothing
    assert value
```

## `unresolved-reference`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unresolved-reference%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5412" target="_blank">View source</a>
</small>


**What it does**


Checks for references to names that are not defined.

**Why is this bad?**


Using an undefined variable will raise a `NameError` at runtime.

**Example**


```python
# NameError: name 'x' is not defined
print(x)  # error
```

## `unresolved-route`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unresolved-route%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L243" target="_blank">View source</a>
</small>


**What it does**

Checks for a `{% url %}` naming a route the url configuration does not
have, and for a route named in Python: the name given to `reverse()`,
`reverse_lazy()`, `redirect()` or `resolve_url()`.

**Why is this bad?**

Django raises `NoReverseMatch` when it renders the template or runs the
call, so the page 500s.

The route names are the ones the walk from `ROOT_URLCONF` finds. A project
that does not say where its url tree starts, or whose tree could not be
walked in full, reports nothing.

A name written in Python is held against every url configuration Django
may run the project under: the one each settings module names and the one
a test overrides `ROOT_URLCONF` with. Where part of the tree is not
written out (patterns a function builds, a router's urls), any name may be
a route of that part: of the whole tree, or of the namespace the part is
included under. What `redirect()` and `resolve_url()` take for a url (a
string that holds a `/` or a `.`) is not a route name.

**Examples**

```django
<a href="{% url 'blog:show' book.pk %}">    {# error: it is `blog:detail` #}
```

```python
redirect("blog:show", pk=book.pk)  # error: the route is `blog:detail`
```

## `unresolved-static-file`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unresolved-static-file%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L219" target="_blank">View source</a>
</small>


**What it does**

Checks for a `{% static %}` naming a file that is not there.

**Why is this bad?**

Django's default storage builds the url from the name without checking it,
so the page renders and the asset 404s — a failure nothing reports.

A name whose directory holds no discovered file at all is left alone: that
is what a bundle built into `static/` at deploy time looks like, and it is
not something the source tree can answer.

**Examples**

```django
{% load static %}
<link href="{% static 'css/sight.css' %}">    {# warning: it is `css/site.css` #}
```

## `unresolved-template`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.69">0.0.69</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unresolved-template%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fdjango_template.rs#L180" target="_blank">View source</a>
</small>


**What it does**

Checks for an `{% extends %}` or `{% include %}` naming a template that
is not there, and for a template named in Python where Django is asked
to load it: `render()`, `render_to_string()`, `get_template()`,
`select_template()`, `TemplateResponse`, `SimpleTemplateResponse`, and
the `template_name` of a class-based view.

**Why is this bad?**

Django raises `TemplateDoesNotExist` when it renders the template, so the
page 500s.

Nothing is reported unless the project's template directories are known:
a project with no readable settings *and* no directory named `templates`
is one whose template set cannot be established.

A name written in Python is held to more than that. It is reported only
where the settings write out every directory Django searches: each
engine is Django's own and names no `loaders`, each of its `DIRS` is an
absolute path, every installed app can be found, and nothing in the
project overrides `TEMPLATES` or `INSTALLED_APPS`. A list of names is
reported where none of them is there, and a view class only where
nothing but `TemplateResponseMixin` picks its template.

**Examples**

```django
{% extends "blog/bass.html" %}    {# error: the template is `blog/base.html` #}
```

```python
render(request, "blog/psot.html")  # error: the template is `blog/post.html`
```

## `unshippable-first-party-module`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.3">0.0.3</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unshippable-first-party-module%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L6068" target="_blank">View source</a>
</small>


**What it does**


Checks a project packaged with `basedpython.build`, the `build-backend` of its `pyproject.toml`, for
a module name that `by check` resolves to another module than python imports once a wheel of the
project is installed, and for a module the wheel ships that imports one it does not ship. A name the
packages provide is reported as [`shadowed-first-party-module`](#shadowed-first-party-module) reports one, and an import of an
unshipped module at the import.

**Why is this bad?**


A wheel installs the packages of the project's packaging roots, the module roots it declares, or the
project root where it declares none, into one directory among the installed packages. A package two
roots provide is one package there, and a module outside a package, at the top of a packaging root,
or below no packaging root, is not shipped at all. Python searches the installed packages after
`PYTHONPATH` and the standard library, so a package named as a module of the standard library's, of
any version of python from the one checked for, is never imported there. Every other distribution
installs into the same directory, so a package another distribution of the checked environment
installs too, other than the project's own, is one of the two overwriting the other's files.
`by check` searches the module roots ahead of the standard library and reads a package of the first
root alone, so a program it passes would, installed, run other code than it checked, or fail to
import a module it resolved.

`uv build` refuses to package a project with such a module, whether or not the rule is enabled,
asking the same question, unless a suppression comment suppresses each report of it. An import in
`if TYPE_CHECKING:`, which the program never runs, is not asked about. Any other is, and is reported
in code `by check` takes for unreachable too, as [`shadowed-first-party-module`](#shadowed-first-party-module) explains.

**Examples**


```toml
[environment]
root = ["src", "lib"]
```

`pyproject.toml`:

```text
[build-system]
build-backend = "basedpython.build"
```

`lib/helpers.by`:

```by
x = 1
```

`src/app/__init__.by`:

```by
import helpers  # error
```

Move `helpers` into a package the wheel ships, or out of the module the wheel ships.

## `unsound-assignment`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.74">0.0.74</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unsound-assignment%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L806" target="_blank">View source</a>
</small>


**What it does**


Detects variable assignments that unsoundly assign a type that is not a [subtype] of a variable's
declared type.

This rule is a stricter version of [`invalid-assignment`](#invalid-assignment). Whereas that rule also flags assignments to
attributes and subscripts, however, this rule is only applied to variable assignments.

This rule has no effect on stub files.

**Why is this bad?**


By default, type checkers consider an assignment valid if the inferred type of the assigned value is
[assignable] to the target's declared type. However, this makes it easy for incorrect types to
percolate through your code unexpectedly due to a single expression being inferred as `Any`. This
can easily lead to runtime errors that are not caught by the type checker:

```py
from typing import Any


def returns_any() -> Any:
    return "not an integer"


# error: "Unsound assignment: `Any` is not a subtype of `int`"
my_integer: int = returns_any()

# Fails at runtime, even though the type checker infers both operands as being of type `int`!
my_integer + 42
```

This rule treats ["fully static"][fully-static] declared types as "typed boundaries" for your code.
With this rule enabled, ty would emit an error on the `my_integer: int = returns_any()` assignment,
since the `returns_any()` call is inferred as having type `Any`, and `Any` is not a subtype of
`int`. This helps prevent the unsoundness from spreading far from its original source (in this case,
the return type of the `returns_any` function).

Note that this rule is only applied to assignments where the declared type is
[fully static][fully-static]. It will not trigger if `Any` or `Unknown` appear anywhere in the
declared type, either implicitly or explicitly:

```py
from typing import Any


def returns_any() -> Any:
    return "not an integer"


explicitly_dynamic: Any = returns_any()  # no error
also_dynamic: list[Any] = returns_any()  # no error

# no `unsound-assignment` error, since `list` is implicitly the same as `list[Unknown]`
# (which is what the `missing-type-argument` error is complaining about)
#
# error: [missing-type-argument]
implicitly_dynamic: list = returns_any()
```

This rule works especially well when combined with ty's [`missing-type-argument`](#missing-type-argument) rule.

**Examples**


```py
from typing import Any


def returns_any() -> Any:
    return 42


# error: "Unsound assignment: `Any` is not a subtype of `int`"
my_integer: int = returns_any()

another_integer: int

# error: "Unsound assignment: `Any` is not a subtype of `int`"
another_integer = returns_any()
```

Narrow the value before assigning it to fix the diagnostics:

```py
from typing import Any


def returns_any() -> Any:
    return 42


value = returns_any()
assert isinstance(value, int)
my_integer: int = value  # no error: `Any & int` is a subtype of `int`
```

**Default level**


This rule is disabled by default. It is intended for advanced users wanting additional soundness
checks from their type checker, not for users who have just started to use type checkers on their
Python code.

**See also**


- [`unsound-return`](#unsound-return) is a similar rule that triggers on unsound `return` statements rather than
    unsound assignments
- [`unsound-yield`](#unsound-yield) is a similar rule that triggers on unsound `yield` expressions rather than unsound
    assignments

[assignable]: https://typing.python.org/en/latest/spec/glossary.html#term-assignable
[fully-static]: https://typing.python.org/en/latest/spec/glossary.html#term-fully-static-type
[subtype]: https://typing.python.org/en/latest/spec/glossary.html#term-subtype

## `unsound-cast`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.71">0.0.71</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unsound-cast%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4250" target="_blank">View source</a>
</small>


**What it does**

Checks for a plain `cast` that is not a widening — one whose value is not
already known to be the target type.

**Why is this bad?**

`cast` reinterprets a value without looking at it, so it is only ever
truthful when the checker can already prove the value is the target.
Casting *down* — `object` to `int` — makes a claim about the value that
nothing verifies, and the program carries on with a type it may not have.

The two suffixed forms make the claim honest by saying what happens when
it turns out to be false: `cast!` raises a `TypeError`, and `cast?`
yields `None`, so its type is `<target> | None`.

A gradual `Any` or `Unknown` value is not "already the target" either —
nothing is known about it, which is exactly when a check is worth having.

**Examples**

```by
def f(a: object, b: int, c: Any):
    b cast object    # ok — `int` is already an `object`
    a cast int       # error: `object` is not already an `int`
    c cast int       # error: nothing is known about an `Any`

    a cast! int      # raises unless `a` really is an `int`
    a cast? int      # `int | None`
```

<a id="unsound-return-statement"></a>

## `unsound-return`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.70">0.0.70</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22unsound-return%22+OR+%22unsound-return-statement%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L702" target="_blank">View source</a>
</small>


**What it does**


Detects `return` statements that unsoundly return a type that is not a [subtype] of the function's
annotated return type.

This lint is a stricter version of [`invalid-explicit-return`](#invalid-explicit-return).

**Why is this bad?**


By default, type checkers consider a `return` statement valid if the inferred type of the object
being returned is [assignable] to the annotated return type of the function it's in. However, this
makes it easy for incorrect types to percolate through your code unexpectedly due to a single
expression being inferred as `Any`. This can easily lead to runtime errors that are not caught by
the type checker:

```py
from typing import Any


def returns_any() -> Any:
    return "foo"


def returns_int() -> int:
    # error: "Unsound return statement: `Any` is not a subtype of `int`"
    return returns_any()


# fails at runtime, even though the type checker infers both operands as being of type `int`!
returns_int() + 42
```

This rule allows you to use ["fully static"][fully-static] return types as "typed boundaries" for
your code. With this rule enabled, ty would emit an error on the `return returns_any()` statement in
`returns_int`, since the `returns_any()` call is inferred as having type `Any`, and `Any` is not a
subtype of `int`. This helps prevent the unsoundness from spreading far from its original source (in
this case, the return type of the `returns_any` function).

Note that this rule is only applied to functions annotated as returning [fully static][fully-static]
types. It will not trigger if `Any` or `Unknown` appear anywhere in your return type, either
implicitly or explicitly:

```py
from typing import Any


def returns_any() -> Any:
    return "foo"


# error: [missing-type-argument]
def returns_unparameterized_tuple() -> tuple:
    # no error, since the return type is implicitly `tuple[Unknown, ...]`
    # (which is what the `missing-type-argument` error is complaining about on the line above!)
    return returns_any()


def returns_list_of_any() -> list[Any]:
    # no error, since the return type is explicitly `list[Any]`
    return returns_any()
```

This rule works especially well when combined with ty's [`missing-type-argument`](#missing-type-argument) and
[`unsound-assignment`](#unsound-assignment) rules, as well as the Ruff rules [`ANN201`][ann201], [`ANN202`][ann202],
[`ANN204`][ann204], [`ANN205`][ann205], and [`ANN206`][ann206]. Enabling all these rules at once
effectively makes it much less likely that a `return` statement can lead to unsoundness "leaking"
out of a function unless that function has been *explicitly* annotated with a dynamic type in some
way (`-> Any` or `-> tuple[Any]`, for example).

This rule is analogous to mypy's [`no-any-return`][no-any-return] error code, which is enabled by
mypy’s [`--strict`][mypy-strict] mode and can also be enabled on its own using mypy’s
[`--warn-return-any`][warn-return-any] option.

**Examples**


```py
from typing import Any


def returns_any() -> Any:
    return 42


def returns_int() -> int:
    # error: "Unsound return statement: `Any` is not a subtype of `int`"
    return returns_any()
```

Narrow the type to a subtype of `int` to fix the diagnostic:

```py
from typing import Any
from typing_extensions import reveal_type


def returns_any() -> Any:
    return 42


def returns_int() -> int:
    my_int = returns_any()
    assert isinstance(my_int, int)
    reveal_type(my_int)  # revealed: Any & int
    return my_int  # no error: `Any & int` is a subtype of `int`
```

**Default level**


This rule is disabled by default. It is intended for advanced users wanting additional soundness
checks from their type checker, not for users who have just started to use type checkers on their
Python code.

**See also**


- [`unsound-yield`](#unsound-yield) is a similar rule that triggers on unsound `yield` expressions rather than unsound
    `return` statements
- [`unsound-assignment`](#unsound-assignment) is a similar rule that triggers on unsound assignments

**Rule history**


- v0.0.70: Added as [`unsound-return-statement`](#unsound-return-statement).
- v0.0.102: Renamed to [`unsound-return`](#unsound-return). [`unsound-return-statement`](#unsound-return-statement) remains as a compatibility alias
    for this rule.

[ann201]: https://docs.astral.sh/ruff/rules/missing-return-annotation-for-public-function/
[ann202]: https://docs.astral.sh/ruff/rules/missing-return-annotation-for-private-function/
[ann204]: https://docs.astral.sh/ruff/rules/missing-return-annotation-for-special-method/
[ann205]: https://docs.astral.sh/ruff/rules/missing-return-annotation-for-static-method/
[ann206]: https://docs.astral.sh/ruff/rules/missing-return-annotation-for-class-method/
[assignable]: https://typing.python.org/en/latest/spec/glossary.html#term-assignable
[fully-static]: https://typing.python.org/en/latest/spec/glossary.html#term-fully-static-type
[mypy-strict]: https://mypy.readthedocs.io/en/stable/command_line.html#cmdoption-mypy-strict
[no-any-return]: https://mypy.readthedocs.io/en/stable/error_code_list2.html#code-no-any-return
[subtype]: https://typing.python.org/en/latest/spec/glossary.html#term-subtype
[warn-return-any]: https://mypy.readthedocs.io/en/stable/command_line.html#cmdoption-mypy-warn-return-any

## `unsound-yield`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.70">0.0.70</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unsound-yield%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L720" target="_blank">View source</a>
</small>


**What it does**


Detects `yield` and `yield from` expressions that unsoundly yield a type that is not a [subtype] of
the generator function's annotated yield type.

This lint is a stricter version of [`invalid-yield`](#invalid-yield).

**Why is this bad?**


By default, type checkers consider a yielded value valid if its inferred type is [assignable] to the
generator's annotated yield type. However, this makes it easy for incorrect types to percolate
through your code unexpectedly due to a single expression being inferred as `Any`. This can easily
lead to runtime errors that are not caught by the type checker:

```py
from typing import Any, Generator


def returns_any() -> Any:
    return "not an integer"


def integers() -> Generator[int]:
    # error: "Unsound `yield`: `Any` is not a subtype of `int`"
    yield returns_any()


# Fails at runtime, even though the type checker infers `integers` as yielding only `int`s!
sum(integers())
```

This rule treats ["fully static"][fully-static] yield types as "typed boundaries" for your code.
With this rule enabled, ty would emit an error on the `yield returns_any()` statement in `integers`,
since the `returns_any()` call is inferred as having type `Any`, and `Any` is not a subtype of
`int`. This helps prevent the unsoundness from spreading far from its original source (in this case,
the return type of the `returns_any` function).

Note that this rule is only applied to functions annotated as yielding [fully static][fully-static]
types. It will not trigger if `Any` or `Unknown` appear anywhere in your function's yield type,
either implicitly or explicitly. It will still trigger on functions that have non-fully-static send
and/or return types, however:

```py
from typing import Any, Generator


def returns_any() -> Any:
    return "not an integer"


def dynamic_yield_type() -> Generator[Any]:
    # no error
    yield returns_any()


def static_yield_type() -> Generator[int, Any, Any]:
    # error: "Unsound `yield`: `Any` is not a subtype of `int`"
    yield returns_any()
```

This rule works especially well when combined with ty's [`missing-type-argument`](#missing-type-argument) and
[`unsound-assignment`](#unsound-assignment) rules, as well as the Ruff rules [`ANN201`][ann201], [`ANN202`][ann202],
[`ANN204`][ann204], [`ANN205`][ann205], and [`ANN206`][ann206]. Enabling all these rules at once
effectively makes it much less likely that a `yield` expression can lead to unsoundness "leaking"
out of a function unless that function has been *explicitly* annotated with a dynamic type in some
way (`-> Generator[Any]` or `-> Generator[tuple[Any]]`, for example).

**Examples**


```py
from typing import Any, Iterator


def returns_any() -> Any:
    return "foo"


def any_iterator() -> Iterator[Any]:
    yield "foo"


def integers() -> Iterator[int]:
    # error: "Unsound `yield`: `Any` is not a subtype of `int`"
    yield returns_any()
    # error: "Unsound `yield from`: `Any` is not a subtype of `int`"
    yield from any_iterator()
```

Narrow the value before yielding it to fix the diagnostics:

```py
from typing import Any, Iterator


def returns_any() -> Any:
    return 42


def any_iterator() -> Iterator[Any]:
    yield "foo"


def integers() -> Iterator[int]:
    value = returns_any()
    assert isinstance(value, int)
    yield value

    for value in any_iterator():
        assert isinstance(value, int)
        yield value
```

**Default level**


This rule is disabled by default. It is intended for users who want stricter soundness checks at
generator boundaries.

**See also**


- [`unsound-return`](#unsound-return) is a similar rule that triggers on unsound `return` statements rather than
    unsound `yield` expressions
- [`unsound-assignment`](#unsound-assignment) is a similar rule that triggers on unsound assignments

[ann201]: https://docs.astral.sh/ruff/rules/missing-return-annotation-for-public-function/
[ann202]: https://docs.astral.sh/ruff/rules/missing-return-annotation-for-private-function/
[ann204]: https://docs.astral.sh/ruff/rules/missing-return-annotation-for-special-method/
[ann205]: https://docs.astral.sh/ruff/rules/missing-return-annotation-for-static-method/
[ann206]: https://docs.astral.sh/ruff/rules/missing-return-annotation-for-class-method/
[assignable]: https://typing.python.org/en/latest/spec/glossary.html#term-assignable
[fully-static]: https://typing.python.org/en/latest/spec/glossary.html#term-fully-static-type
[subtype]: https://typing.python.org/en/latest/spec/glossary.html#term-subtype

## `unspecialized-reified-generic`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.3">0.0.1-alpha.3</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unspecialized-reified-generic%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4682" target="_blank">View source</a>
</small>


**What it does**

Checks for calls to a basedpython reified generic function whose
specialization is neither written explicitly nor inferable from the
arguments.

**Why is this bad?**

A function whose type parameter is referenced in a value position is
*reified*: the type parameter behaves like a positional parameter that
is filled by the `[...]` specialization step, and a reified generic
*class* records its type arguments on the specialization its instances
are built from. Either is legal without writing the step only when the
transpiler can inject it — every type parameter must solve, from the
arguments or its PEP 696 default, to a type with a runtime spelling
there. Otherwise the parameter has no value at runtime.

**Example**


```by
def f[T](t: object):
    print(T)

f[int](1)  # ok
f(1)       # error: `T` appears nowhere in the signature

def g[T](t: T):
    print(T)

g(1)       # ok — transpiles to g[int](1)

class A[T]:
    def kind(self) -> type[T]:
        return T

a: A[int] = A()  # ok — transpiles to A[int]()
A()              # error: nothing says which specialization this is
```

## `unstable-parameter`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.40">0.0.1-alpha.40</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unstable-parameter%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4044" target="_blank">View source</a>
</small>


**What it does**


Checks for a parameter of a `basedpython_ui` composable whose declared type is not *stable*:
not deeply immutable, and not a read-only view of immutable elements (`list[out int]`).

**Why is this bad?**


A composable is skipped on recomposition only when every argument is stable and equal to the last
one. A `list`, `dict`, `set` or non-frozen class can be changed behind the composable's back, so the
runtime cannot compare it and never skips the scope: the composable re-runs on every recomposition
of its parent, however little changed. Prefer an immutable spelling (`tuple[int, ...]`, a
`frozen data class`) or an observable (`state_list`, `state_dict`).

This is a warning about skipping alone: a mutable parameter that only a handler touches never
triggers a re-render, but does not make the composition stale on its own. Reading one while
composing is what does that, and is reported as an [`unobservable-dependency`](#unobservable-dependency). A read-only view
(`list[out int]`) is stable for skipping — the runtime compares it structurally at recomposition —
but is still unobservable when read, so it is not the spelling to reach for.

**Examples**


```by
from basedpython_ui import composable, StateList

@composable
def TodoList(items: list[int]): ...        # warning: never skipped

@composable
def Skippable(items: tuple[int, ...]): ...  # ok

@composable
def Observed(items: StateList[int]): ...   # ok: an observable handle
```

## `unsupported-base`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.7">0.0.1-alpha.7</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unsupported-base%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L833" target="_blank">View source</a>
</small>


**What it does**


Checks for class definitions that have bases which are unsupported by ty.

**Why is this bad?**


If a class has a base that is an instance of a complex type such as a union type, ty will not be
able to resolve the [method resolution order] (MRO) for the class. This will lead to an inferior
understanding of your codebase and unpredictable type-checking behavior.

**Examples**


```python
import datetime


class A: ...


class B: ...


if datetime.date.today().weekday() != 6:
    C = A
else:
    C = B


class D(C): ...  # error: [unsupported-base]
```

[method resolution order]: https://docs.python.org/3/glossary.html#term-method-resolution-order

## `unsupported-bool-conversion`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unsupported-bool-conversion%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1351" target="_blank">View source</a>
</small>


**What it does**


Checks for bool conversions where the object doesn't correctly implement `__bool__`.

**Why is this bad?**


If an exception is raised when you attempt to evaluate the truthiness of an object, using the object
in a boolean context will fail at runtime.

**Examples**


```python
class NotBoolable:
    __bool__ = None

    def __lt__(self, other: object) -> "NotBoolable":
        return self


b1 = NotBoolable()
b2 = NotBoolable()

# exception raised here
if b1:  # error
    pass

# exception raised here
b1 and b2  # error
# exception raised here
not b1  # error

# A chained comparison converts the result of `b1 < b2` to bool.
# exception raised here
b1 < b2 < b1  # error
```

## `unsupported-dynamic-base`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · Level under <code>ty-compatible</code>: <code>ignore</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.12">0.0.12</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unsupported-dynamic-base%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L842" target="_blank">View source</a>
</small>


**What it does**


Checks for dynamic class definitions (using `type()`) that have bases which are unsupported by ty.

This is equivalent to [`unsupported-base`](#unsupported-base) but applies to classes created via `type()` rather than
`class` statements.

**Why is this bad?**


If a dynamically created class has a base that is an unsupported type such as `type[T]`, ty will not
be able to resolve the [method resolution order] (MRO) for the class. This may lead to an inferior
understanding of your codebase and unpredictable type-checking behavior.

**Default level**


This rule is disabled by default because it will not cause a runtime error, and may be noisy on
codebases that use `type()` in highly dynamic ways.

**Examples**


```python
class Base: ...


def factory(base: type[Base]) -> type:
    # `base` can be `Base` or a subclass of `Base`
    return type("Dynamic", (base,), {})  # error: [unsupported-dynamic-base]
```

[method resolution order]: https://docs.python.org/3/glossary.html#term-method-resolution-order

## `unsupported-operator`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unsupported-operator%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5421" target="_blank">View source</a>
</small>


**What it does**


Checks for binary expressions, comparisons, and unary expressions where the operands don't support
the operator.

**Why is this bad?**


Attempting to use an unsupported operator will raise a `TypeError` at runtime.

**Examples**


```python
class A: ...


# TypeError: unsupported operand type(s) for +: 'A' and 'A'
A() + A()  # error
```

## `untyped-fixture-request`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'ignore'."><code>ignore</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.10">0.0.10</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22untyped-fixture-request%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2795" target="_blank">View source</a>
</small>


**What it does**

Checks for a parameter without an annotation of a pytest test that is not a test where it
is written, but that pytest collects elsewhere: a method of a class pytest does not
collect, run under a test class that inherits it, or a function of a module pytest does
not collect, run in a test module that imports it.

A test's body is typed with what the place it is written in gives it. There the function is
not a test, so its parameters are given no fixture's type, and the body takes whatever
pytest passes it. [`inconsistent-fixture-type`](#inconsistent-fixture-type) checks what pytest passes a parameter
against the type its body was typed with, which for such a parameter admits anything.

**Why is this bad?**

The body is not checked against what pytest passes the parameter, so a misuse of the value
goes unnoticed.

**Example**


```py
# shared.py
class SharedTests:
    def test_roundtrip(self, backend):  # warning: `backend` is not typed
        backend.missing()

# test_memory.py
import pytest

from shared import SharedTests

class TestMemory(SharedTests):
    @pytest.fixture
    def backend(self) -> str:
        return "memory"
```

Annotate the parameter with the type pytest passes it, which is then checked wherever
pytest runs the test.

## `unusable-resource-key`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.79">0.0.79</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unusable-resource-key%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1110" target="_blank">View source</a>
</small>


**What it does**


Checks for keys in an imported static resource that python cannot name.

**Why is this bad?**


A static resource is read through attributes, so a key that is not a valid python identifier —
`build-backend`, `class`, `2` — has no attribute to be read through, and is left out of the value
the import binds. The document still holds it; nothing in the program can reach it.

Names with two leading underscores are left out for the same reason: python mangles `__x` inside a
class body, so the attribute the reader would write is not the one that would exist.

**Examples**


`data/project.json`:

```json
{ "build-backend": "hatchling.build", "root": "." }
```

`main.by`:

```by
# error: [unusable-resource-key]
import "data/project.json" as project

reveal_type(project.root)  # revealed: "."
```

<a id="unused-awaitable"></a>

## `unused-coroutine`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.21">0.0.21</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%28%22unused-coroutine%22+OR+%22unused-awaitable%22%29" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5430" target="_blank">View source</a>
</small>


**What it does**


Checks for coroutines that are used as expression statements without being awaited.

The rule recognizes `types.CoroutineType` (the type returned by calls to coroutine functions),
`collections.abc.Coroutine`, `typing.Coroutine`, and their explicit subclasses. It also recognizes
aliases of these types. A class that implements the `Coroutine` protocol without inheriting from
`Coroutine` does not trigger the rule.

Other awaitables, such as `asyncio.Task` and `asyncio.Future`, can make progress without being
awaited and do not trigger this rule.

**Why is this bad?**


Calling an `async def` function returns a coroutine object. If the coroutine is never awaited, the
body of the async function will never execute, which is almost always a bug. Python emits a
`RuntimeWarning: coroutine was never awaited` at runtime in this case.

**Examples**


```python
async def fetch_data() -> str:
    return "data"


async def main() -> None:
    # Warning: coroutine is not awaited
    fetch_data()  # error
    await fetch_data()  # OK
```

**Rule history**


- v1.4.0: Renamed from [`unused-awaitable`](#unused-awaitable) to [`unused-coroutine`](#unused-coroutine).

    [`unused-awaitable`](#unused-awaitable) remains as a compatibility alias for this rule.

## `unused-ignore-comment`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unused-ignore-comment%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fsuppression.rs#L31" target="_blank">View source</a>
</small>


**What it does**


Checks for `ty: ignore` directives that are no longer applicable.

**Why is this bad?**


A `ty: ignore` directive that no longer matches any diagnostic violations is likely included by
mistake, and should be removed to avoid confusion.

**Examples**


```py
# error
a = 20 / 2  # ty: ignore[division-by-zero]
```

Use instead:

```py
a = 20 / 2
```

## `unused-import`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-beta.2">0.0.1-beta.2</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unused-import%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4456" target="_blank">View source</a>
</small>


**What it does**

Checks a basedpython file for an import that nothing uses: no name it binds
is read, and no `extension` or conformance it brings into scope supplies
anything the file relies on.

**Why is this bad?**

An unused import costs time when the module is imported, can create an
import cycle, and tells a reader the module depends on something it does
not.

The extension members a module declares are only applicable in the files
that import it, so an import can be used without its name ever being read.
This rule counts that as a use, which a linter working one file at a time
cannot — so in a `.by` file it takes the place of `by lint`'s `F401`, which
leaves `.by` files alone.

Otherwise the rule is `F401`'s:

- a read of a binding counts for every later binding of that name in the
  scope. An import nothing reads before another import rebinds the name
  is reported too, as `F811` reports the redefinition, so one round of
  fixes removes every one. An import inside a class body is never
  reported
- `import a as a`, `from a import b as b` and `from a export b` are
  re-exports, a name listed in `__all__` is exported, and
  `from __future__ import …` is a directive — none of them is reported
- in a package's `__init__.by`, and inside a `try` that handles
  `ImportError`, an unused import is reported without a fix: it may be a
  re-export, or a test for whether the module is installed

**Examples**

```by
# colours.by
from enum import Enum

extension Enum:
    let lower_name: str
        get() = self.name.lower()
```

```by
# main.by
import json         # error: `json` imported but unused
import colours      # ok — the extension it declares is used below
from enum import Enum

class Colour(Enum):
    RED = 1

def describe(colour: Colour) -> str:
    return colour.lower_name
```

Use instead:

```by
import colours
from enum import Enum
```

**Fix safety**

The fix removes the import, and is safe: nothing in the file reads it.
Removing an import also stops the imported module from being run, which
matters only if the module's import has a side effect the program relies
on.

## `unused-return-value`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.71">0.0.71</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unused-return-value%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L4555" target="_blank">View source</a>
</small>


**What it does**

Checks for a call, written as a statement of its own, whose result is
thrown away.

**Why is this bad?**

A call on a line of its own keeps whatever the call did on the way to its
answer, and discards the answer. For most functions that is a mistake:
`text.strip()` on its own line reads as if it strips `text`, and strips
nothing — `str` is immutable, and the stripped string was the result.

A function whose result really is optional says so with
`@ignorable_return_value`, and a member of a class that says so says
otherwise with `@must_use_return_value`. A function returning `None` has
no result to discard and is never reported.

**Examples**

```python
def parse(text: str) -> int: ...
def log(message: str) -> None: ...

parse("1")      # warning: the parsed number goes nowhere
log("started")  # ok — nothing was returned
```

```by
@ignorable_return_value
def prime_cache(key: str) -> bytes: ...

prime_cache("k")  # ok — the call was for the caching
```

## `unused-type-ignore-comment`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.15">0.0.15</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unused-type-ignore-comment%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Fsuppression.rs#L40" target="_blank">View source</a>
</small>


**What it does**


Checks for `type: ignore` directives that are no longer applicable.

**Why is this bad?**


A `type: ignore` directive that no longer matches any diagnostic violations is likely included by
mistake, and should be removed to avoid confusion.

**Examples**


```py
# error
a = 20 / 2  # type: ignore
```

Use instead:

```py
a = 20 / 2
```

**Options**


This rule is skipped if
[`analysis.respect-type-ignore-comments`](https://docs.astral.sh/ty/reference/configuration/#respect-type-ignore-comments)
is set to `false`.

## `unverifiable-fixture-type`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.7">0.0.7</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22unverifiable-fixture-type%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L2751" target="_blank">View source</a>
</small>


**What it does**

Checks for a parameter of a pytest test, or of a fixture pytest sets up for a test, whose
value where pytest runs the test may come from something the checker cannot read, while
its body was typed with a type that is not gradual.

[`inconsistent-fixture-type`](#inconsistent-fixture-type) checks what pytest passes each parameter wherever it runs the
test. Where the value may come from a source that cannot be read, such as a `parametrize`
mark whose names are not static, a `pytest_generate_tests` hook that may parametrize the
name, whose values are not read, a fixture registered in a loop, a `mock.patch` of a subclass or a plugin the checker
cannot read, that check cannot be made. This rule reports such a parameter, naming the
source, unless its type is gradual: an unannotated parameter the place it is written in
gives no type, or one whose type includes `Any`.

**Why is this bad?**

The body was checked against a type that nothing shows the parameter has where pytest
runs it, so a value of another type would go unnoticed.

**Example**


```py
import pytest

@pytest.fixture
def backend() -> int:
    return 1

def pytest_generate_tests(metafunc):
    metafunc.parametrize(metafunc.fixturenames[0], ["memory"])

def test_roundtrip(backend: int):  # warning: the hook may parametrize `backend`
    ...
```

Annotate the parameter with the type every source gives it, or with `Any` where that is
not known.

## `used-underscore-name`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> · basedpython only, so absent under <code>ty-compatible</code> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.81">0.0.81</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22used-underscore-name%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1544" target="_blank">View source</a>
</small>


**What it does**

Checks for a use of a name that a `.by` file spelled with a leading
underscore: a variable, a parameter, a function, a class, an import, or a
member of a class declared in a `.by` file.

**Why is this bad?**

basedpython spells privacy with `private` and `protected`, so a leading
underscore says one thing only: the name is unused. A use contradicts it,
and a reader who trusts the underscore skips over code that matters.

A name spelled by python or a stub is not reported — a library's
`_internal`, `_asdict`, an override of a python base class's `_hook` — and
neither is `_` or a dunder, which python gives meanings of their own.

**Example**


```by
def _parse(text: str) -> int:
    return int(text)

_parse("1")  # warning: `_parse` is used
```

Drop the underscore, or declare the name `private`:

```by
private def parse(text: str) -> int:
    return int(text)

parse("1")
```

## `useless-overload-body`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'warn'."><code>warn</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.22">0.0.1-alpha.22</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22useless-overload-body%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L1073" target="_blank">View source</a>
</small>


**What it does**


Checks for various `@overload`-decorated functions that have non-stub bodies.

**Why is this bad?**


Functions decorated with `@overload` are ignored at runtime; they are overridden by the
implementation function that follows the series of overloads. While it is not illegal to provide a
body for an `@overload`-decorated function, it may indicate a misunderstanding of how the
`@overload` decorator works.

**Example**


```toml
[environment]
python-version = "3.11"
```

```py
from typing import overload


@overload
def foo(x: int) -> int:
    # will never be executed
    return x + 1  # error


@overload
def foo(x: str) -> str:
    # will never be executed
    return "Oh no, got a string"  # error


def foo(x: int | str) -> int | str:
    raise Exception("unexpected type encountered")
```

Use instead:

```py
from typing import assert_never, overload


@overload
def foo(x: int) -> int: ...


@overload
def foo(x: str) -> str: ...


def foo(x: int | str) -> int | str:
    if isinstance(x, int):
        return x + 1
    elif isinstance(x, str):
        return "Oh no, got a string"
    else:
        assert_never(x)
```

**References**


- [Python documentation: `@overload`](https://docs.python.org/3/library/typing.html#typing.overload)

## `zero-stepsize-in-slice`

<small>
Default level: <a href="../../rules#rule-levels" title="This lint has a default level of 'error'."><code>error</code></a> ·
Added in <a href="https://github.com/astral-sh/ty/releases/tag/0.0.1-alpha.1">0.0.1-alpha.1</a> ·
<a href="https://github.com/astral-sh/ty/issues?q=sort%3Aupdated-desc%20is%3Aissue%20is%3Aopen%20%22zero-stepsize-in-slice%22" target="_blank">Related issues</a> ·
<a href="https://github.com/astral-sh/ruff/blob/main/crates%2Fty_python_semantic%2Fsrc%2Ftypes%2Fdiagnostic.rs#L5439" target="_blank">View source</a>
</small>


**What it does**


Checks for a step size of zero in slices when the operation is known to fail.

**Why is this bad?**


Python's built-in sequence types raise a `ValueError` when sliced with a step size of zero.

**Known problems**


This check is not exhaustive. It reports zero-step slices for certain built-in sequence types where
the operation is known to fail. A custom `__getitem__` implementation can accept or reject such a
slice, so ty cannot detect every runtime failure.

**Examples**


```python
values = list(range(10))
# ValueError: slice step cannot be zero
values[1:10:0]  # error

tuple_values = (1, 2, 3)
# ValueError: slice step cannot be zero
tuple_values[1:10:0]  # error
```

## Removed rules

### `invalid-overload`

Removed in [0.0.100](https://github.com/astral-sh/ty/releases/tag/0.0.100).

**Why was this rule removed?**

This rule has been split into multiple focussed rules with different severities.

Use [`single-overload`](#single-overload), [`inconsistent-overload-decorator`](#inconsistent-overload-decorator), [`misplaced-overload-decorator`](#misplaced-overload-decorator),
[`missing-overload-implementation`](#missing-overload-implementation), and/or [`inconsistent-overload-implementation`](#inconsistent-overload-implementation) instead.

### `invalid-type-guard-call`

Removed in [0.0.60](https://github.com/astral-sh/ty/releases/tag/0.0.60).

**Why was this rule removed?**

Type guard calls without a narrowing target are valid and have no narrowing effect.

**What it did**


Checked for type guard function calls without a valid target.

**Examples**


```toml
[environment]
python-version = "3.13"
```

```python
from typing import TypeIs


def is_int(value: object = object()) -> TypeIs[int]:
    return isinstance(value, int)


# no positional narrowing target
is_int()  # error

# narrowing target passed by keyword
is_int(value=1)  # error
```

### `mismatched-type-name`

Removed in [0.0.108](https://github.com/astral-sh/ty/releases/tag/0.0.108).

**Why was this rule removed?**

This rule has been split into a separate rule for each kind of type.

Use [`mismatched-enum-name`](#mismatched-enum-name), [`mismatched-namedtuple-name`](#mismatched-namedtuple-name), [`mismatched-newtype-name`](#mismatched-newtype-name),
[`mismatched-paramspec-name`](#mismatched-paramspec-name), [`mismatched-type-alias-name`](#mismatched-type-alias-name), [`mismatched-typeddict-name`](#mismatched-typeddict-name),
[`mismatched-typevar-name`](#mismatched-typevar-name), and/or [`mismatched-typevartuple-name`](#mismatched-typevartuple-name) instead.

