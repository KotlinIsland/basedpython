# parametric type tests

`isinstance(x, int)`). when the right-hand side is a *parameterized* generic,
`x is C[args]` means `type(x) <: C[args]`, so it follows `C`'s
[variance](variance.md):

```by
class Box[out T]:
    def __init__(self): ...

b: Box[int] = Box[int]()
b is Box[object]   # True — Box is covariant, and int <: object
```

## why `isinstance` can't answer this

plain `isinstance` cannot answer a parameterized test — `x is A[int]`:
`isinstance(x, A[int])` is a runtime `TypeError`. basedpython answers it at run
time from what the value records about its type arguments, and chooses how
from the static types

## how a test resolves

the value's static type and the target decide how the test runs:

- **never from the value's type**. a value's static type is what the checker
    believes, and a test is how a program checks it, so a test always runs.
    where the types settle the answer anyway, the checker reports it:
    `redundant-type-test` when the test always holds,
    `non-overlapping-type-test` when it never does. only a target every value
    is, such as `object`, or one no value is, such as `Never`, is answered
    without running

- **reified type parameter → token equality**. a value typed by a reified
    type parameter carries the specialization in that parameter's runtime cell,
    so the test compares cells: `x: T` against `C[args]` lowers to
    `T == C[args]`; `x: list[T]` against `list[int]` unifies structurally to
    `T == int`. the parameter is [reified](reified-generics.md) for this. this
    works against a builtin target too — the cell holds the alias, nothing is
    erased

- **undecidable, user-generic target → `__orig_class__` probe**. when none of
    the above apply, the last resort reads the value's `__orig_class__` — which
    `A[int](…)` [stamps](type-reification.md) on user generics — and matches
    each type argument by the target's variance. it discriminates a union
    soundly (`x: A[int] | A[str]` against `A[int]`); answers `False` for values
    that carry no `__orig_class__`. a value built inside a generic function
    carries one too, since [the function is given the type argument](reified-generics.md#a-type-parameter-the-body-forwards)

- **undecidable, protocol target → structural check**. a protocol's instances
    record no specialization, but basedpython reifies class attribute
    annotations, so the value's class is inspected member by member — each
    reified annotation against the member's specialized type, by that member's
    variance. a method member is checked the same way through its parameter and
    return annotations. see [below](#a-protocol-target-is-checked-structurally)

- **erased union parameter → the call site answers**. a parameter typed as a
    union of specializations of one erased origin (`list[int] | list[str]`)
    cannot be discriminated by looking at the value — both arms are the same
    C-level `list`. the missing fact is not a property of the value but of the
    *binding*, so it travels with the call: the parameter is given a reified
    type parameter and the test compares that cell. see
    [below](#an-erased-union-parameter-carries-its-specialization)

- **builtin collection target → error**. any other test against a `list` /
    `dict` / `set` / `frozenset` specialization is an
    [`erased-type-check`](#the-erased-type-check-error) error, whatever the
    value's static type: a runtime collection carries no record of its type
    arguments. there is deliberately no "check the first element" heuristic,
    since an empty collection has no element. a `tuple` target is checked
    element by element, which is exact because a tuple can't change, so only a
    builtin collection nested in it is rejected

- **undecidable, target the runtime cannot subscript → error**. both runtime
    residues name the target as written, and a c type is generic to the checker
    well before cpython lets you subscript it — `array.array` gained a
    `__class_getitem__` in 3.12, `memoryview` in 3.14. below those versions
    evaluating `array.array[int]` raises `TypeError` instead of answering the
    test, so it is an [`erased-type-check`](#the-erased-type-check-error) too.
    a target is rejected only when the version being targeted is *known* to
    lack the method, so an ordinary abc target (`x is Sequence[int]`) is
    unaffected

so of the two undecidable cases, only the *target* distinguishes them:

```by
class A[T]: ...

def f(a: object):
    a is A[int]      # valid — A's instances carry __orig_class__
    a is list[int]   # error — a runtime list erases its element type
```

## the target may be spelled through an alias

The target need not be a literal subscript. A name bound to a specialization, or a PEP 695 `type`
alias for one, resolves the same way — `x is X` behaves exactly like `x is A[int]`:

```by
class A[T]: ...

X = A[int]          # implicit alias
type Y = A[int]     # PEP 695 alias

def f(a: object):
    a is X          # same as `a is A[int]`
    a is Y          # same as `a is A[int]`
```

A bare class name that is *not* a specialization (`a is int`) stays an ordinary instance test. One
limitation: the [reified-cell](#how-a-test-resolves) path spells `T == <arg>` from the target's
syntax, so it needs a literal subscript — `x: T is X` through an alias falls back to the probe rather
than the cell comparison.

## variance

the probe reads the *effective* variance of each type
argument: the declared variance combined with any [use-site
projection](variance.md#use-site-variance) the target spells. so an invariant
`T` can be matched covariantly for one test by asking for it:

```by
class A[in out T]:
    def __init__(self): ...

def f(a: A[*]):
    print(a is A[out int])   # True for an A[bool] — `out` projects T covariantly
    print(a is A[int])       # False for an A[bool] — T is invariant unprojected
```

this is the same combination that decides assignability, so a test can never
contradict the annotation: wherever `b: A[out int] = a` is accepted,
`a is A[out int]` is `True`.

## narrowing

the positive branch narrows to the tested specialization. the negative
branch does not narrow — a value that carries no `__orig_class__` answers
`False` even when its static type matches, so the test does not prove the
negation:

```by
class A[T]:
    def __init__(self, t: T):
        self.v: list[T] = [t]

def f(x: A[int] | A[str]):
    if x is A[int]:
        reveal_type(x)  # A[int]
    else:
        reveal_type(x)  # A[int] | A[str]
```

## the erased-type-check error

a parametric test against a builtin collection is reported under the
`erased-type-check` rule:

```by
def f(x):
    return x is list[int]  # error: builtin collections erase their type arguments
```

to make the test work, reify the type parameter (so it compares the cell) or
test against a user-defined generic (whose instances carry `__orig_class__`):

```by
def f[T](x: T) -> bool:
    return x is list[int]   # ok — compares the reified `T`

class A[T]: ...
def g(x) -> bool:
    return x is A[int]      # ok — probes `x.__orig_class__`
```

the same rule reports a target the target runtime cannot subscript, since the
runtime residue has to name it:

```by
import array

# on a target below python 3.12
def f(x):
    return x is array.array[int]  # error: not subscriptable at runtime

def g(x):
    return x is array.array       # ok — an ordinary isinstance
```

and a target naming a class the program does not have where the test runs, since the test reads
it there: one imported only under `if TYPE_CHECKING:` (or past any other condition that reads the
constant, such as `match TYPE_CHECKING:` or `if TYPE_CHECKING and ready:`), or imported only on some
paths

```by
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from decimal import Decimal

def f(x) -> bool:
    return x is Decimal  # error: `Decimal` is not bound when it runs
```

a module can import a class for the checker and bind the name some other way as it runs, in the
`else:` of the same block. the checker reads the block as always taken, so the class it resolves is
the `TYPE_CHECKING` one, and the name the test would read need not be that class — so that is
refused too:

```by
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from decimal import Decimal
else:
    Decimal = float

def f(x) -> bool:
    return x is Decimal  # error: the `Decimal` bound when it runs need not be the class the checker resolved
```

import the class as the program runs to test against it

## `===` is unaffected

the `===` / `!==` identity operators keep python semantics; only the `is` /
`is not` keyword form is a type test

```by
xs = [1, 2]
xs === list[int]   # plain identity — the list is not the class object
```

## requirements

a user-generic probe works on any target version. the reified-cell token
equality path is only reached inside a [reified generic](reified-generics.md),
which already requires python 3.12+

## a protocol target is checked structurally

a protocol has no identity to record, so there is nothing on the value saying
which specialization it satisfies. what there *is* is the value's class, whose
annotations basedpython reifies — so the check is done member by member against
those, each by its own variance:

```by
from typing import Protocol

class HasA[T](Protocol):
    a: T

class IntAttr:
    a: int

def f(x: object):
    x is HasA[int]      # True for an `IntAttr`
```

an invariant member is exact and a covariant one follows subtyping, the same way
the target's own variance decides every other parametric test. a method member is
checked through its annotations too — parameters contravariantly, the return
covariantly.

### only a class-level annotation survives

python records nothing for a `self.a: int` written inside `__init__`, so a member
declared there cannot be read back at runtime. the checker still accepts such a
class as satisfying the protocol, so answering `False` would put the two halves
in contradiction — the test raises instead:

```by
class InitLevel:
    def __init__(self) -> None:
        self.a: int = 1

InitLevel() is HasA[int]    # TypeError: its type is declared inside a method
```

declare the member in the class body and the check answers. this is the same
line the erased builtin target takes: refuse, never guess.

### a default evaluated per call records no type

a method parameter with no annotation is checked by the type of its default.
a default that is not a scalar has no value until a call
[evaluates it](mutable-defaults.md#what-inspectsignature-shows), so nothing at
runtime records the type the checker reads off it, and the test raises:

```by
class Foo: ...

class Feeds[T](Protocol):
    def m(self, x: T) -> int: ...

class TakesFoo:
    def m(self, x = Foo()) -> int:
        return 1

def g(v: object):
    v is Feeds[Foo]    # TypeError for a `TakesFoo`: annotate `x`
```

annotate the parameter and the check answers

### the cast forms usually never get here

a [checked cast](checked-cast.md) shares this engine, but only for a value the
checker could not already decide. `InitLevel() cast? HasA[int]` is decided
*statically* — ty accepts that class as satisfying the protocol — so the cast
folds to a pass-through and no runtime check is emitted at all. the `is` above
raises only because its value is an `object`, where nothing is known statically
and the residue has to run.

so the two can differ on the same class: the cast succeeds, the test refuses.
both are right for what they were asked, but it is worth knowing the cast is not
re-verifying what the checker already concluded.

## an erased union parameter carries its specialization

A union of specializations of one erased origin is undecidable at runtime — `list[int]` and
`list[str]` are the same `list`, and a builtin rejects the `__orig_class__` stamp. Looking at the
value can't tell the arms apart:

```by
def f(data: list[int] | list[str]):
    if data is list[int]: ...   # which list is it?
    if data is list[str]: ...
```

The specialization is a static fact about the binding, known wherever the argument was written. So
it travels with the call instead of being asked of the value: the parameter becomes generic over the
differing argument, and that type parameter is [reified](reified-generics.md).

```by
def f(data: list[int] | list[str]):
    if data is list[int]:       # compares the reified cell
        print("it's ints")
```

This is a lowering detail, not surface syntax. The checker keeps seeing the union you declared —
`reveal_type(data)` is `list[int] | list[str]`, and nothing basedpython reports ever names the
synthesized parameter.

The rewrite is driven by the *signature*, so a function that only forwards its value is rewritten
too and the specialization survives the hop:

```by
def middle(data: list[int] | list[str]):
    f(data)                     # forwards its own cell

middle(list[int]())             # supplies the specialization
```

### when it does not apply

- **below python 3.12.** Reification compiles the type parameter into a PEP 695 closure cell, which
    needs native type-parameter syntax in the output. On an older target the parameter keeps its
    union, and the test is an [`erased-type-check`](#the-erased-type-check-error) error, as any
    other test against a builtin collection is.
- **a union the runtime can already discriminate.** Different origins (`list[int] | set[int]`) are
    separated by `isinstance`, and a user-defined generic carries `__orig_class__`.
- **more than one differing argument.** `dict[str, int] | dict[bool, str]` varies in two positions,
    so no single type parameter stands for the difference.
- **an argument with no runtime spelling**, such as a scope-local class.

### when the call site cannot supply it

Reaching the function through a value whose type the checker could not pin down — a callable
variable, a dynamic value — leaves nothing to supply the specialization. That raises rather than
guessing:

```text
TypeError: f() cannot tell which specialization it was given: the argument's
type arguments are erased at runtime, and the call site did not record them
```

This is the same line the erased builtin target takes: refuse, never guess.
