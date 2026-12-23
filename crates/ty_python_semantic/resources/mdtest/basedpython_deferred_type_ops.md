# basedpython: deferred type-level operations

basedpython folds operations on literals at the type level — `Array[1 + 1]` is `Array[2]`, `1 < 2`
is `Literal[True]`, `"ab".startswith("a")` is `Literal[True]`. when an operand of such an operation
is a type parameter, the operation cannot be evaluated at definition time. instead of collapsing it
to the parameter's bound (which would lose the relationship), the operation is kept symbolic and
re-evaluated when the parameter is specialized at a call site.

## arithmetic on a type parameter

```by
class Array[Dim: int]

def extend[Dim: int](a: Array[Dim]) -> Array[Dim + 1]:
    raise NotImplementedError

def foo(data: Array[5]):
    data2 = extend(data)
    reveal_type(data2)  # revealed: Array[6]
```

## a plain value type parameter

```by
def succ[I: int](i: I) -> I + 1:
    return i + 1

reveal_type(succ(4))  # revealed: 5
reveal_type(succ(41))  # revealed: 42
```

## the operation is re-applied each time it is specialized

```by
class Array[Dim: int]:
    pass

def extend[Dim: int](a: Array[Dim]) -> Array[Dim + 1]:
    raise NotImplementedError

def shrink[Dim: int](a: Array[Dim]) -> Array[Dim - 2]:
    raise NotImplementedError

def foo(data: Array[5]):
    reveal_type(extend(extend(data)))  # revealed: Array[7]
    reveal_type(shrink(data))  # revealed: Array[3]
```

## nested arithmetic

```by
def f[I: int](i: I) -> I * 2 + 1:
    return i * 2 + 1

reveal_type(f(10))  # revealed: 21

def g[I: int](i: I) -> -I + 1:
    return -i + 1

reveal_type(g(5))  # revealed: -4
```

## unary operations

```by
def neg[I: int](i: I) -> -I:
    return -i

def inv[I: int](i: I) -> ~I:
    return ~i

reveal_type(neg(5))  # revealed: -5
reveal_type(inv(0))  # revealed: -1
```

## comparisons

```by
def lt[I: int](i: I) -> I < 10:
    return i < 10

def eq[I: int](i: I) -> I == 5:
    return i == 5

reveal_type(lt(3))  # revealed: True
reveal_type(lt(20))  # revealed: False
reveal_type(eq(5))  # revealed: True
reveal_type(eq(6))  # revealed: False
```

## only a single rich comparison folds

a chain and a membership test have no fold, so they are rejected — and the message has to say which
shape *does* fold, since the arm above proves comparisons are allowed here in general.

```by
class Holder[I: int]:
    # error: [invalid-type-form] "A chained comparison has no symbolic fold"
    def chained(self) -> 0 < I < 10:
        return True

    # error: [invalid-type-form] "An identity or membership comparison has no symbolic fold"
    def member(self) -> I in (1, 2, 3):
        return True
```

## method calls on a type parameter

a method call in a type expression views a bare type parameter as an instance of its bound (the same
view a method body has), and re-folds known literal methods once the parameter is a literal

```by
def starts[S: str](s: S) -> S.startswith("foo"):
    return s.startswith("foo")

reveal_type(starts("foobar"))  # revealed: True
reveal_type(starts("bar"))  # revealed: False
```

## calls of a type parameter

a plain call in a type expression is the type the call returns. the callee and the arguments are
type expressions, each standing for a value of the type it names, so `Fn(A)` is what calling an `Fn`
with an `A` returns. while the callee is a type parameter the call stays symbolic, and a call site
makes it again with the callee and arguments it specializes

```by
def apply[A, Fn: (A) -> object](fn: Fn, a: A) -> Fn(A):
    return fn(a)

def takes_int(a: int) -> str:
    return ""

reveal_type(apply(takes_int, 1))  # revealed: str
reveal_type(apply(len, "abc"))  # revealed: 3
reveal_type(apply(str.upper, "abc"))  # revealed: LiteralString
```

## a call is checked against the callee's bound

a call of a type parameter, in a body or in a type expression, is checked against the parameter's
bound, as `I + 1` needs `I` to support `+`. a bound that admits the call is what lets every
specialization make it

```by
def pair[A, Fn: (A) -> object](
    fn: Fn,
    a: A,
) -> Fn(A, A):  # error: [too-many-positional-arguments] "Too many positional arguments: expected 1, got 2"
    return fn(a, a)  # error: [too-many-positional-arguments] "Too many positional arguments: expected 1, got 2"
```

## a returned callable makes the call when it is called

a type parameter only the returned callable mentions belongs to that callable, so the call it
returns waits for an argument to be passed for `b`

```by
def partial[A, Y, Fn: (A, Y) -> object, B: Y](fn: Fn, a: A) -> (b: B) -> Fn(A, B):
    return lambda b: fn(a, b)

def concat(a: int, b: str) -> bytes:
    return b""

p = partial(concat, 1)
reveal_type(p)  # revealed: [B'return](b: B'return) -> concat(1, B'return)
reveal_type(p("x"))  # revealed: bytes
p(b"x")  # error: [invalid-argument-type]
```

## a generic callee waits only on what a specialization substitutes

a callee that is generic itself binds its own type parameters, so the call waits only for the ones a
specialization substitutes

```by
def partial[A, Y, Fn: (A, Y) -> object, B: Y](fn: Fn, a: A) -> (b: B) -> Fn(A, B):
    return lambda b: fn(a, b)

def choose[T](x: T | None, y: T) -> T | None:
    return x if x is not None else y

q = partial(choose, None)
reveal_type(q)  # revealed: [B'return](b: B'return) -> choose(None, B'return)
reveal_type(q(2))  # revealed: 2 | None
```

## a fully concrete operation folds immediately

operations whose operands are already concrete are folded at definition time, in type position just
as on values

```by
def lit() -> "ab".startswith("a"):
    return "ab".startswith("a")

reveal_type(lit())  # revealed: True

class Array[Dim: int]:
    pass

def two() -> Array[1 + 1]:
    return Array[2]()

reveal_type(two())  # revealed: Array[2]
```

## specializing with a non-literal keeps the reduced form

when a type parameter is specialized to a non-literal (here `int`), the deferred operation reduces
to the ordinary operation result

```by
class Array[Dim: int]:
    pass

def extend[Dim: int](a: Array[Dim]) -> Array[Dim + 1]:
    raise NotImplementedError

def foo(data: Array[int]):
    reveal_type(extend(data))  # revealed: Array[int]
```

## a specialization that raises is `Never`

an operation that raises once its parameter is specialized folds to `Never`, as it does on values

```by
class Array[Dim: int]:
    pass

def split[Dim: int](a: Array[Dim]) -> Array[Dim // 0]:
    raise NotImplementedError

def foo(data: Array[5]):
    reveal_type(split(data))  # revealed: Array[Never]
```

## a body is checked against the operation, not its reduced form

`I + 1` names one value per specialization, so a body has to produce *that* value. checking against
the reduced form would ask only for an `int`, which `i` already is.

```by
def wrong[I: int](i: I) -> I + 1:
    # error: [invalid-explicit-return] "Return type does not match returned value: expected `I + 1`, found `I`"
    return i

def off_by_one[I: int](i: I) -> I + 1:
    # error: [invalid-explicit-return] "Return type does not match returned value: expected `I + 1`, found `I + 2`"
    return i + 2

def unrelated[I: int](i: I, n: int) -> I + 1:
    # error: [invalid-explicit-return] "Return type does not match returned value: expected `I + 1`, found `int`"
    return n
```

the arithmetic on values is kept symbolic for this, so the two sides can be compared at all:

```by
def succ[I: int](i: I) -> I + 1:
    reveal_type(i + 1)  # revealed: I + 1
    return i + 1
```

## agreement is decided by value, not by shape

two expressions naming the same value need not be written the same way. operands may be commuted,
constants folded together, and terms cancelled.

```by
def commuted[I: int](i: I) -> I + 1:
    return 1 + i

def cancelling[I: int](i: I) -> I + 1:
    return (i + 3) - 2

def rearranged[I: int](i: I) -> I * 2 + 1:
    return 1 + 2 * i

def scaled[I: int](i: I) -> I * 2:
    return i + i
```

a bare type parameter is the expression `I`, so the agreement is decided the same way when only the
*body* is arithmetic — the terms cancelling back to what was asked for is an agreement like any
other:

```by
def cancels[I: int](i: I) -> I:
    return i + 1 - 1

def added_nothing[I: int](i: I) -> I:
    return i + 0

def scaled_by_one[I: int](i: I) -> I:
    return i * 1

def twice_negated[I: int](i: I) -> I:
    return -(-i)

def off_by_one[I: int](i: I) -> I:
    # error: [invalid-explicit-return] "Return type does not match returned value: expected `I`, found `I + 1`"
    return i + 1
```

which is the same relation the other way round, where the annotation carries the terms that cancel:

```by
def annotated[I: int](i: I) -> I + 0:
    return i
```

that holds of several parameters at once — the terms are compared as terms, not in the order the
expression happens to introduce them:

```by
def sum_of[A: int, B: int](a: A, b: B) -> A + B:
    return b + a

def difference[A: int, B: int](a: A, b: B) -> A - B:
    # error: [invalid-explicit-return] "Return type does not match returned value: expected `A - B`, found `B - A`"
    return b - a
```

a call whose own return type is symbolic composes, so applying `succ` twice reaches `I + 2`:

```by
def succ[I: int](i: I) -> I + 1:
    return i + 1

def twice[I: int](i: I) -> I + 2:
    return succ(succ(i))

def thrice[I: int](i: I) -> I + 3:
    # error: [invalid-explicit-return] "Return type does not match returned value: expected `I + 3`, found `I + 1 + 1`"
    return succ(succ(i))
```

## subtraction and the unary operators

```by
def pred[I: int](i: I) -> I - 1:
    return i - 1

def negate[I: int](i: I) -> -I:
    return -i

def wrong_sign[I: int](i: I) -> -I:
    # error: [invalid-explicit-return] "Return type does not match returned value: expected `-I`, found `I`"
    return i

def invert[I: int](i: I) -> ~I:
    return ~i
```

`~I` is left whole rather than rewritten as `-I - 1`, so it agrees with itself and nothing else:

```by
def spelled_out[I: int](i: I) -> ~I:
    # error: [invalid-explicit-return] "Return type does not match returned value: expected `~I`, found `-I - 1`"
    return -i - 1
```

## a union arm is met by the arm, not by the reduced type

a symbolic value has to meet a union target arm by arm. reducing it to `int` first would ask the
question of a value nobody wrote, and `(I + 1) | None` would then reject `i + 1`.

```by
def deferred_arm[I: int](i: I) -> (I + 1) | None:
    return i + 1

def other_arm[I: int](i: I) -> (I + 1) | None:
    return None

def cancelling_arm[I: int](i: I) -> I | None:
    return i + 1 - 1

def annotated_arm[I: int](i: I) -> (I + 0) | None:
    return i

def not_that_value[I: int](i: I) -> (I + 1) | None:
    # error: [invalid-explicit-return] "Return type does not match returned value: expected `I + 1 | None`, found `I`"
    return i
```

## a narrowed value still names the same value

`i + 1 or i + 2` narrows its left arm to `(I + 1) & ~AlwaysFalsy`: the same value, known to be
truthy. each element of an intersection or a union is compared on its own, so the narrowing does not
hide which value the left arm names

```by
def either[I: int](i: I) -> (I + 1) | (I + 2):
    return i + 1 or i + 2

def truthy[I: int](i: I) -> I + 1:
    if result := i + 1:
        return result
    return i + 1

def some_parameter(a: some int) -> a + 1 | a + 2:
    return a + 1 or a + 2

def still_not_that_value[I: int](i: I) -> I + 1:
    # error: [invalid-explicit-return]
    return i or i + 1
```

## a narrowed value is what its reduced form narrows to

`t.f()` names the value the call returns, which is one of the `str | None` that `A.f` returns.
narrowing it by `is not None` leaves `T.f() & not None`, which reduces as `T & not None` does: to
the `str` that is left once `None` is excluded

```by
class A:
    def f(self) -> str?:
        return "a"

def present[T: A](t: T) -> str:
    x = t.f()
    assert x is not None
    reveal_type(x)  # revealed: T.f() & not None
    y: str = x
    return y

def not_that_type[T: A](t: T) -> int:
    x = t.f()
    assert x is not None
    # error: [invalid-explicit-return]
    return x
```

a value excluded from every part of the reduced form leaves nothing

```by
def exhausted[T: A](t: T):
    x = t.f()
    # error: [redundant-type-test] "`T.f() & not str` is a subtype of `None`, so this test is always `False`"
    if not isinstance(x, str) and x is not None:
        reveal_type(x)  # revealed: Never
```

a narrowed value joined with another is assignable to a union that takes both

```by
from pathlib import Path

class B:
    def f(self) -> str?:
        return "b"

def save(x: str | Path): ...

def joined[T: B](t: T, i: int):
    x = t.f()
    if x is None:
        x = str(i)
    reveal_type(x)  # revealed: (T.f() & not None) | final str
    save(x)  # ok
```

## a narrowed value meets a symbolic return type only by naming its value

reading a narrowed value as its reduced form says which type it belongs to, not which value it
names, so it does not meet a symbolic return type the value itself would not meet. a call whose
callee returns `Any` still names its own value, not the one the annotation names

```by
from typing import Any

def narrowed_other[I: int, J: int](i: I, j: J) -> I + 1:
    if result := j + 1:
        # error: [invalid-explicit-return]
        return result
    return i + 1

def gradual_callee[A, Fn: (A) -> object, Gn: (A) -> Any](fn: Fn, gn: Gn, a: A) -> Fn(A):
    if result := gn(a):
        # error: [invalid-explicit-return]
        return result
    return fn(a)
```

## a gradual value still satisfies a symbolic return type

`Unknown` stands for anything, including the value the annotation names — rejecting it would make an
unannotated helper unusable in symbolic code.

```by
from _basedpython_extensions import Unknown

def unannotated(x) -> Unknown:
    return x

def gradual[I: int](i: I) -> I + 1:
    return unannotated(i)
```

## a method call agrees only with the same call

`+`, `-`, `*` and the unary operators flatten to a form that decides whether two expressions name
the same value. a method call has no such form, but it does not need one: it stands for itself, so
the only body that names its value is the one that makes the same call.

```by
def starts[S: str](s: S) -> S.startswith("foo"):
    return s.startswith("foo")

reveal_type(starts("foobar"))  # revealed: True
reveal_type(starts("bar"))  # revealed: False

def wrong[S: str](s: S) -> S.startswith("foo"):
    # error: [invalid-explicit-return]
    return False

def other_prefix[S: str](s: S) -> S.startswith("foo"):
    # error: [invalid-explicit-return]
    return s.startswith("bar")
```

## a call of a type parameter agrees only with the same call

```by
def apply[A, Fn: (A) -> object](fn: Fn, a: A) -> Fn(A):
    result = fn(a)
    return result

def wrong[A, Fn: (A) -> object](fn: Fn, a: A) -> Fn(A):
    # error: [invalid-explicit-return]
    return 1
```

## a symbolic value in a new list widens as a literal does

a list built without an expected type widens the value of a literal expression in it, so `[1]` is a
`list[int]`. the value of a symbolic expression widens the same way, to the type it reduces to: the
list can be given any other value of that type later.

```by
def each[T, F: (T) -> str](f: F, xs: list[T]) -> list[str]:
    out = [f(x) for x in xs]
    reveal_type(out)  # revealed: list[str]
    return out

def plus[I: int](i: I):
    reveal_type([i + 1])  # revealed: list[int]
```

## a written symbolic type stays in a list

a type somebody wrote stays as it is, as a declared `Literal[1]` does: a parameter declared `I + 1`,
and the return type of a function put in a list.

```by
def declared[I: int](x: I + 1, xs: list[I + 1]):
    reveal_type([x])  # revealed: list[I + 1]
    reveal_type([*xs])  # revealed: list[I + 1]

def inc[I: int](i: I) -> I + 1:
    return i + 1

reveal_type([inc][0](3))  # revealed: 4
```

## an expected type keeps a symbolic value in a list

the list is checked against the return type, so the value is kept. a list inferred on its own first
has already widened.

```by
def exact[F: (int) -> str](f: F, n: int) -> list[F(int)]:
    return [f(n)]

def widened[F: (int) -> str](f: F, n: int) -> list[F(int)]:
    out = [f(n)]
    # error: [invalid-explicit-return]
    return out
```

## a call on a `some` parameter

a `some` annotation opens an ordinary type parameter, so a call on it is checked the same way.

```by
def starts(s: some str) -> s.startswith("foo"):
    return s.startswith("foo")

reveal_type(starts("foobar"))  # revealed: True

def wrong(s: some str) -> s.startswith("foo"):
    # error: [invalid-explicit-return]
    return True
```

## a comparison and an attribute type are checked only against their reduced form

neither has a decision procedure: a comparison has no value-level counterpart to compare against,
and an attribute type is *defined* to read as the bound's member before specialization. a body
annotated with either is checked only against the reduced type.

```by
class A:
    a: int

def compares[I: int](i: I) -> I < 10:
    return True

def member[T: A](t: T) -> T.a:
    return 1
```

## a product of two parameters is not linear

neither operand is a constant, so the product stands for itself and agrees only with an identical
expression.

```by
def area[W: int, H: int](w: W, h: H) -> W * H:
    return w * h

def transposed[W: int, H: int](w: W, h: H) -> W * H:
    # error: [invalid-explicit-return] "Return type does not match returned value: expected `W * H`, found `H * W`"
    return h * w
```

## an unprovable body can be cast

a body may be correct for a reason the checker cannot see. the escape hatch is the one every other
unprovable assignment uses.

```by
def from_len[I: int](i: I, xs: list[int]) -> I + 1:
    return len(xs) cast! I + 1
```

## an operation nested past the limit stands for its reduced form

keeping an operation symbolic is worth it for a relationship somebody wrote down, and those are one
or two operations deep. past a fixed depth the operation reads as the type it already reads as
everywhere but under type-mapping, so the chain stops growing.

```by
def near[I: int](i: I) -> I + 1 + 1 + 1:
    return i + 1 + 1 + 1

reveal_type(near(10))  # revealed: 13

def past[I: int](i: I) -> int:
    return i + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1

reveal_type(past(10))  # revealed: int
```

## arithmetic accumulated by a loop terminates

a loop that adds to a value typed by an unannotated parameter's hole builds one more operation every
time round the fixpoint. the depth limit is what gives that a fixed point instead of running the
checker out of cycle iterations.

```by
def count_up(start=1):
    i = start
    while True:
        reveal_type(i)  # revealed: int
        i += 1
```

## arithmetic accumulated from a literal terminates

a value that starts as a literal is a union by the second time round the loop, `0 | 0 + I`. the
depth limit counts the deepest element of the union, so the loop still reaches a fixed point.

```by
def total[I: int](i: I) -> int:
    t = 0
    for _ in range(3):
        reveal_type(t)  # revealed: int
        t = t + i
    return t
```

## calls accumulated by a loop terminate

the same limit stops a loop that calls a type parameter, whether it adds the result to what it has
or passes what it has back in.

```by
def total[F: (int) -> int](f: F) -> int:
    t = 0
    for i in range(3):
        reveal_type(t)  # revealed: int
        t = t + f(i)
    return t
```

## a call fed its own result terminates

`t = f(t)` reads `t` as the value the loop has not finished building. the call of that value stands
for its reduced form, so the loop settles on `int`, which is not a `str`.

```by
def apply_three[F: (int) -> int](f: F) -> str:
    t = 0
    for _ in range(3):
        reveal_type(t)  # revealed: int
        t = f(t)
    # error: [invalid-explicit-return]
    return t
```

## a call fed its narrowed result terminates

the condition of a `while` narrows the value the loop feeds back, and the limit sees through that
too.

```by
def until_zero[F: (int) -> int](f: F) -> str:
    t = 1
    while t:
        t = f(t)
    # error: [invalid-explicit-return]
    return t
```

## a method's own call takes the value it returns

a call through a type parameter is kept symbolic, except a call of a method whose return type is
inferred from the body the call is in: that call is the return type being inferred, so it takes each
value the return type passes through until the two agree, as it does for a method on a parameter
that is not generic.

```by
class A:
    def k[T: A](self, t: T, n: int):
        if n:
            return 1
        return t.k(t, n - 1)

    def plain(self, a: A, n: int):
        if n:
            return 1
        return a.plain(a, n - 1)

reveal_type(A().k(A(), 3))  # revealed: 1
reveal_type(A().plain(A(), 3))  # revealed: 1
```

so a narrowed `x` takes each value `k` returns, and the `x + 1` they lead to is part of `k`'s return
type. `k` never returns `None`, so the `assert` narrows nothing, which is reported.

```by
class B:
    def k[T: B](self, t: T, n: int):
        if n:
            return 1
        x = t.k(t, n - 1)
        # error: [non-overlapping-type-test]
        assert x is not None
        reveal_type(x + 1)  # revealed: LiteralRange[2, None]
        if n == 2:
            return x
        return x + 1

reveal_type(B().k(B(), 1))  # revealed: LiteralRange[1, None]
# error: [invalid-assignment]
one: 1 = B().k(B(), 0)
```

a call from a function nested in the method, or from a lambda, reads the return type being inferred
the same way, as does a call of a classmethod or a staticmethod.

```by
class C:
    def k[T: C](self, t: T, n: int):
        if n:
            return 1
        def inner():
            return t.k(t, n - 1)
        x = inner()
        # error: [non-overlapping-type-test]
        assert x is not None
        if n == 2:
            return x
        return x + 1

    @classmethod
    def m[T: C](cls, t: T, n: int):
        if n:
            return 1
        f = lambda: t.m(t, n - 1)
        x = f()
        # error: [non-overlapping-type-test]
        assert x is not None
        if n == 2:
            return x
        return x + 1

    @staticmethod
    def s[T: C](t: T, n: int):
        if n:
            return 1
        x = t.s(t, n - 1)
        # error: [non-overlapping-type-test]
        assert x is not None
        if n == 2:
            return x
        return x + 1

reveal_type(C().k(C(), 1))  # revealed: LiteralRange[1, None]
reveal_type(C.m(C(), 1))  # revealed: LiteralRange[1, None]
reveal_type(C.s(C(), 1))  # revealed: LiteralRange[1, None]
```

a method whose return type is annotated has nothing to infer, so its call stays symbolic, and stands
for itself.

```by
class D:
    def k[T: D](self, t: T, n: int) -> int:
        if n:
            x: T.k(T, int) = t.k(t, n - 1)
            return x
        return 1
```

## methods that return each other's call terminate

a call of another method is kept symbolic, and it reduces to that method's return type. methods that
return each other's call make a cycle of reductions: `T.m(T)` reduces to `T.k(T)`, which reduces to
`T.m(T)`. the calls on a cycle are solved together: each is given the least type that agrees with
what the others are given. a pair that return nothing but each other's call settles on `Divergent`,
as a method returning its own call does without a type parameter.

```by
class A:
    def k[T: A](self, t: T):
        x = t.m(t)
        # a test of the call reads its reduced form
        if x:
            pass
        return x

    def m[T: A](self, t: T):
        return t.k(t)

# calling either method recurses without end, so the calls are only checked
def calls(a: A):
    reveal_type(a.k(a))  # revealed: Divergent
```

each call on the cycle keeps what else its method returns, and which of them is reduced first does
not matter: here every call reduces to `"s"`, the only value any of the three methods returns, which
`c` reaches through `a` alone.

```by
class B:
    def a[T: B](self, t: T, n: int):
        if n == 0:
            return "s"
        return t.c(t, n)

    def b[T: B](self, t: T, n: int):
        return t.c(t, n - 1)

    def c[T: B](self, t: T, n: int):
        if n == 0:
            return t.a(t, n)
        return t.b(t, n)

def calls[T: B](t: T):
    # error: [invalid-assignment]
    x: int = t.b(t, 1)
    # error: [invalid-assignment]
    y: int = t.c(t, 1)
    # error: [invalid-assignment]
    z: int = t.a(t, 1)
    s: str = t.b(t, 1)  # ok

reveal_type(B().b(B(), 1))  # revealed: "s"
reveal_type(B().a(B(), 1))  # revealed: "s"
```

a call with a concrete receiver evaluates the cycle the same way, as each value the methods return.

```by
class C:
    def m0[T: C](self, t: T, n: int):
        if n == 0:
            return 0
        return t.m1(t, n)

    def m1[T: C](self, t: T, n: int):
        if n == 1:
            return 1
        return t.m0(t, n)

reveal_type(C().m0(C(), 1))  # revealed: 0 | 1
# error: [invalid-assignment]
zero: 0 = C().m0(C(), 1)
```

a cycle that holds no value of its own, such as a return type annotated as the call itself, settles
on `Divergent` as well, so code after the call that runs is still checked.

```by
from typing import Any

def load() -> Any:
    return 1

class D:
    def k[T: D](self, t: T) -> T.k(T):
        return load()

def calls[T: D](t: T):
    x = t.k(t)
    if isinstance(x, int):
        # error: [invalid-assignment]
        y: str = 1
```

## methods that wrap their arguments for each other's call terminate

methods that call each other with an argument wrapped would make a new call each time round:
`A().k(A(), 0)` calls `m` with a `list[int]`, which calls `k` with a `list[list[int]]`, and so on.
so a call through a type parameter is resolved as a call written on its receiver is: the calls the
methods make are resolved once, against the arguments as the methods pass them, and the call's own
arguments are substituted into the result. resolved that way, `k`'s call of `m` leads back to `k`, a
cycle, which settles as one does without type parameters: on `Divergent` for a pair that returns
nothing else.

```by
class A:
    def k[T: A](self, t: T, u):
        return t.m(t, [u])

    def m[T: A](self, t: T, u):
        return t.k(t, [u])

def calls():
    reveal_type(A().k(A(), 0))  # revealed: Divergent
```

a value one of the methods returns is what every call is given, through a concrete receiver and
through a type parameter alike.

```by
class B:
    def k[T: B](self, t: T, u):
        return t.m(t, [u])

    def m[T: B](self, t: T, u):
        return t.j(t, (u,))

    def j[T: B](self, t: T, u):
        if u:
            return 1
        return t.k(t, {u})

def calls[T: B](t: T):
    x: int = t.k(t, 0)  # ok
    # error: [invalid-assignment]
    y: str = t.k(t, 0)

reveal_type(B().k(B(), 0))  # revealed: 1
```

a method that returns its argument returns it at every depth the calls reach, `int`, `list[int]`,
`list[list[int]]` and so on without end. past the depth a return type read off a body may nest, what
the calls return is not known, and the type says so with `Unknown` rather than leaving out the
deeper values the calls do return. so the type is not assignable to the type of any one depth:

```by
class C:
    def k[T: C](self, t: T, u, n: int):
        if n == 0:
            return u
        return t.m(t, [u], n - 1)

    def m[T: C](self, t: T, u, n: int):
        if n == 0:
            return u
        return t.k(t, [u], n - 1)

def calls():
    # error: [invalid-assignment]
    x: int = C().k(C(), 0, 10)
    # error: [invalid-assignment]
    y: list[int] = C().m(C(), 0, 10)
```

a call through a type parameter that is still symbolic is reduced the same way, and keeps the type
parameter a method returns: `pick` returns `other`'s call, which returns its argument.

```by
class D:
    def other[T: D](self, t: T):
        return t

    def pick[T: D](self, t: T):
        return t.other(t)

def picks[T: D](t: T) -> T:
    return t.pick(t)  # ok
```

a method that wraps its argument only for a call that narrows it terminates too:

```by
class E:
    def m[T: E](self, t: T, u):
        if isinstance(u, list):
            return u
        return t.n(t, [u])

    def n[T: E](self, t: T, u):
        return t.m(t, u)

def calls():
    # error: [invalid-assignment]
    x: list[int] = E().m(E(), 0)
```

## overloaded methods that return each other's call settle on what they return

an overloaded method has no single return type to resolve its calls against, so a call of one
through a type parameter reduces through the overload it matches. `k` of an `int` returns `m`'s call
or an `int`, and `m` of an `int` returns `k`'s call: the two reduce to each other, and settle on the
`int` the cycle returns.

```by
from typing import overload

class A:
    @overload
    def k[T: A](self, t: T, x: int) -> T.m(T, 0) | int: ...
    @overload
    def k[T: A](self, t: T, x: str) -> str: ...
    def k(self, t, x) -> object:
        return x

    @overload
    def m[T: A](self, t: T, x: int) -> T.k(T, 0): ...
    @overload
    def m[T: A](self, t: T, x: str) -> bytes: ...
    def m(self, t, x) -> object:
        return x

def f[T: A](t: T):
    # error: [invalid-assignment]
    b: str = t.k(t, 0)
    return t.k(t, 0)

reveal_type(f(A()))  # revealed: int
```

## a static method called through a type parameter is a plain call

a static method does not bind the receiver it is looked up on, so calling one through a type
parameter calls the function, as `k(t)` would for a function `k`. no specialization changes which
function that is, so the call is not kept symbolic:

```by
class A:
    @staticmethod
    def k[T: A](t: T, n: int):
        if n:
            return "s"
        return t.m(t, n)

    @staticmethod
    def m[T: A](t: T, n: int):
        return t.k(t, n - 1)

def calls[T: A](t: T):
    reveal_type(t.m(t, 3))  # revealed: "s"
```

static methods that wrap their arguments for each other's call terminate, as functions that do:

```by
class B:
    @staticmethod
    def k[T: B](t: T, u, n: int):
        if n == 0:
            return u
        return t.m(t, [u], n - 1)

    @staticmethod
    def m[T: B](t: T, u, n: int):
        return t.k(t, [u], n - 1)

def calls():
    return B.k(B(), 0, 4)
```

## a call through a type parameter keeps its method when it is mapped

a call made in a generic function is made again with each receiver the function is called with. a
receiver that is itself a type parameter keeps the method the call was made with: here `U.f()` is
`B.f()` for a `B`, not each of the methods `U`'s bound could give it.

```by
from typing import override

class A:
    def f(self) -> int | str:
        return 1

class B(A):
    @override
    def f(self) -> int:
        return 1

class C(A):
    @override
    def f(self) -> str:
        return "s"

def h[T: A](t: T):
    return t.f()

def k[U: B | C](u: U):
    return h(u)

x: int = k(B())  # ok
```

## a loop over a call through a type parameter terminates

```by
class A:
    def g[I: int](self, i: I) -> I + 1:
        return i + 1

def h[T: A, J: int](t: T, j: J):
    acc = j
    for _ in range(3):
        acc = t.g(acc)
    return acc

reveal_type(h(A(), 1))  # revealed: int
```

## a call type with a keyword argument

`Fn(A, key=B)` is what calling an `Fn` with an `A`, and a `B` named `key`, returns:

```by
def apply[A, B, Fn: (A, *, key: B) -> object](f: Fn, a: A, b: B) -> Fn(A, key=B):
    return f(a, key=b)

def pair[X, Y](x: X, key: Y) -> (X, Y):
    return (x, key)

def _(n: int, s: str):
    reveal_type(apply(pair, n, s))  # revealed: (int, str)
```

keyword arguments are the same call in any order, and a different call under any other name:

```by
def reordered[A, Fn: (*, a: A, b: A) -> object](f: Fn, x: A) -> Fn(a=A, b=A):
    return f(b=x, a=x)

def positional[A, Fn: (key: A) -> object](f: Fn, a: A) -> Fn(key=A):
    return f(a)  # error: [invalid-explicit-return]
```

the call is checked against the parameter's bound:

```by
def unknown_name[A, Fn: (A) -> object](f: Fn, a: A) -> Fn(A, other=A):  # error: [unknown-argument]
    return f(a)
```

## a call type with an unpacked pack

`*Bs` passes the values of a `TypeVarTuple`, as `f(*bs)` does:

```by
def apply[A, *Bs, Fn: (A, *Bs) -> object](f: Fn, a: A, *bs: *Bs) -> Fn(A, *Bs):
    return f(a, *bs)

def triple[X, Y, Z](x: X, y: Y, z: Z) -> (X, Y, Z):
    return (x, y, z)

def _(n: int, s: str, b: bytes):
    reveal_type(apply(triple, n, s, b))  # revealed: (int, str, bytes)
```

the pack is also found from the function alone, when no argument is passed for it:

```by
def bind[A, *Bs, Fn: (A, *Bs) -> object](f: Fn, a: A) -> (*Bs) -> Fn(A, *Bs):
    def inner(*bs: *Bs) -> Fn(A, *Bs):
        return f(a, *bs)
    return inner

def describe(a: int, b: str) -> float:
    return 1.0

def _(n: int):
    reveal_type(bind(describe, n))  # revealed: (str) -> float
    bind(describe, n)(1)  # error: [invalid-argument-type]
```

## a call type with a `ParamSpec`

`**P` passes every parameter of `P`, as `f(*args, **kwargs)` does with the `args` and `kwargs` of
`P`:

```by
def forward[A, P: (*: *, **: *), Fn: (A, **P) -> object](f: Fn, a: A) -> (**P) -> Fn(A, **P):
    def inner(*args: *P, **kwargs: **P) -> Fn(A, **P):
        return f(a, *args, **kwargs)
    return inner

def describe(a: int, b: str, *, c: bytes = b"") -> float:
    return 1.0

def _(n: int):
    g = forward(describe, n)
    reveal_type(g("x"))  # revealed: float
    reveal_type(g("x", c=b"y"))  # revealed: float
    g(1)  # error: [invalid-argument-type]
    g("x", d=1)  # error: [unknown-argument]
```

passing one half without the other is not that call:

```by
def half[A, P: (*: *, **: *), Fn: (A, **P) -> object](f: Fn, a: A, *args: *P, **kwargs: **P) -> Fn(A, **P):
    return f(a, *args)  # error: [invalid-explicit-return]
```

a generic function keeps its type parameters, so each argument passed later keeps its own type:

```by
def pair[X, Y](x: X, y: Y) -> (X, Y):
    return (x, y)

def _(n: int, s: str):
    reveal_type(forward(pair, n))  # revealed: [X, Y](y: Y) -> (int, Y)
    reveal_type(forward(pair, n)(s))  # revealed: (int, str)
```

so does one that is wrapped again:

```by
def wrap[P: (*: *, **: *), Fn: (**P) -> object](f: Fn) -> (**P) -> Fn(**P):
    def inner(*args: *P, **kwargs: **P) -> Fn(**P):
        return f(*args, **kwargs)
    return inner

def _():
    reveal_type(wrap(wrap(pair)))  # revealed: [X, Y](x: X, y: Y) -> (X, Y)
```

a keyword-only parameter and `**kwargs` are both passed by name:

```by
def named(*, k: int, **kw: bytes) -> bytes:
    return b""

def _():
    reveal_type(wrap(named))  # revealed: (*, k: int, **kw: bytes) -> bytes
```

`**P` can only be passed once:

```by
def twice[P: (*: *, **: *), Fn: (**P) -> object](f: Fn) -> (**P) -> Fn(**P, **P):  # error: [parameter-already-assigned]
    raise NotImplementedError
```

## a call type with a `ParamSpec`, called in one step

the arguments decide the type parameters of a generic function, as they do when it is called
directly:

```by
def call[P: (*: *, **: *), Fn: (**P) -> object](f: Fn, *args: *P, **kwargs: **P) -> Fn(**P):
    return f(*args, **kwargs)

def pair[X, Y](x: X, y: Y) -> (X, Y):
    return (x, y)

def _(n: int, s: str):
    reveal_type(call(pair, n, s))  # revealed: (int, str)
    call(pair, n)  # error: [missing-argument]
```

## a call type with the `ParamSpec` of an overloaded function

each overload returns what the function returns for the parameters of that overload:

```by
from typing import overload

def wrap[P: (*: *, **: *), Fn: (**P) -> object](f: Fn) -> (**P) -> Fn(**P):
    def inner(*args: *P, **kwargs: **P) -> Fn(**P):
        return f(*args, **kwargs)
    return inner

@overload
def convert(x: int) -> int: ...
@overload
def convert(x: str, base: int = 10) -> str: ...
def convert(x: int | str, base: int = 10) -> int | str:
    return x

def _(n: int, s: str):
    reveal_type(wrap(convert))  # revealed: Overload[(x: int) -> int, (x: str, base: int = 10) -> str]
    reveal_type(wrap(convert)(n))  # revealed: int
    reveal_type(wrap(convert)(s, 2))  # revealed: str
```

a type that the call is only part of has no overload to go by, so it holds what any of them returns:

```by
def listed[P: (*: *, **: *), Fn: (**P) -> object](f: Fn) -> (**P) -> list[Fn(**P)]:
    raise NotImplementedError

def _(n: int):
    reveal_type(listed(convert)(n))  # revealed: list[int | str]
```

## a bound that names a type parameter of its own function

a type parameter that only the bound of another mentions is found from the argument for that other
one, as it is when the parameter is annotated with the bound itself:

```by
def direct[T](f: (T) -> object) -> (T) -> T:
    return lambda x: x

def through_bound[T, Fn: (T) -> object](f: Fn) -> (T) -> T:
    return lambda x: x

def anything(x: object) -> None: ...

reveal_type(direct(anything))  # revealed: (object) -> object
reveal_type(through_bound(anything))  # revealed: (object) -> object
```

## a callable that mentions a type parameter of the function around the call

```by
def one[A, Fn: (A) -> object](f: Fn) -> (A) -> int:
    raise NotImplementedError

def several[*Bs, Fn: (*Bs) -> object](f: Fn) -> (*Bs) -> int:
    raise NotImplementedError

def whole[P: (*: *, **: *), Fn: (**P) -> object](f: Fn) -> (**P) -> int:
    raise NotImplementedError

def keywords[**K, Fn: (**K) -> object](f: Fn) -> (**K) -> int:
    raise NotImplementedError

def outer[X](x: X, h: (*, x: X) -> int):
    def g(z: X): ...
    reveal_type(one(g))  # revealed: (X) -> int
    reveal_type(several(g))  # revealed: (X) -> int
    reveal_type(whole(g))  # revealed: (z: X) -> int
    reveal_type(keywords(h))  # revealed: (*, x: X) -> int
```

## a call type with a keyword-variadic pack

`**K` passes the fields of a [keyword-variadic pack](basedpython_keyword_variadic.md), as
`f(**kwargs)` does:

```by
def forward[A, **K, Fn: (A, **K) -> object](f: Fn, a: A) -> (**K) -> Fn(A, **K):
    def inner(**kwargs: **K) -> Fn(A, **K):
        return f(a, **kwargs)
    return inner

def describe(a: int, *, c: bytes) -> float:
    return 1.0

def _(n: int):
    g = forward(describe, n)
    reveal_type(g)  # revealed: (*, c: bytes) -> float
    reveal_type(g(c=b"y"))  # revealed: float
    g(c=1)  # error: [invalid-argument-type]
    g()  # error: [missing-argument]
```

## a call type with a tuple argument

a body is checked against the call when an argument is a tuple type, as it is for any other
argument:

```by
def apply[A, B, Fn: ((A, B)) -> object](f: Fn, a: A, b: B) -> Fn((A, B)):
    return f((a, b))

def wrong[A, B, Fn: ((A, B)) -> object](f: Fn, a: A, b: B) -> Fn((A, B)):
    return 1  # error: [invalid-explicit-return]
```

## a method call type with a keyword argument

```by
def split[S: str](s: S, n: int) -> S.split(maxsplit=int):
    return s.split(maxsplit=n)

def _(line: str):
    reveal_type(split(line, 1))  # revealed: list[str]
```

## a call through a bound that no type satisfies

a type parameter that only the bound of a callable mentions is inferred from the function. it is an
error when none of the types its declaration allows fit:

```by
def constrained[T in (int, str), F: (T) -> object](f: F) -> F:
    return f

def bounded[T: int, F: (T) -> object](f: F) -> F:
    return f

def ranged[T: bool..int, F: (T) -> object](f: F) -> F:
    return f

def from_bytes(x: bytes) -> bytes:
    return x

def from_object(x: object) -> int:
    return 1

constrained(from_bytes)  # error: [invalid-argument-type]
bounded(from_bytes)  # error: [invalid-argument-type]
ranged(from_bytes)  # error: [invalid-argument-type]

constrained(from_object)  # ok
bounded(from_object)  # ok
ranged(from_object)  # ok
```

a function that takes only some of the types is accepted for those:

```by
def narrowed[T: int, F: (T) -> object](f: F) -> (T) -> object:
    return f

def from_object(x: object) -> int:
    return 1

def from_bool_or_bytes(x: bool | bytes) -> int:
    return 1

reveal_type(narrowed(from_object))  # revealed: (int) -> object
reveal_type(narrowed(from_bool_or_bytes))  # revealed: (bool) -> object
```

## a body that passes the arguments in another order

nothing can follow `*args` by position in `Fn(A, **P)`, so a body that puts `a` there does not make
that call:

```by
def first[A, P: (*: *, **: *), Fn: Callable[dynamic, object]](f: Fn, a: A, *args: *P, **kwargs: **P) -> Fn(A, **P):
    return f(a, *args, **kwargs)

def last[A, P: (*: *, **: *), Fn: Callable[dynamic, object]](f: Fn, a: A, *args: *P, **kwargs: **P) -> Fn(A, **P):
    return f(*args, a, **kwargs)  # error: [invalid-explicit-return]
```

passing `args` and `kwargs` themselves is not a call with their contents:

```by
def packed[P: (*: *, **: *), Fn: Callable[dynamic, object]](f: Fn, *args: *P, **kwargs: **P) -> Fn(**P):
    return f(args, kwargs)  # error: [invalid-explicit-return]
```

## a call type of a function with an unpacked `*args`

```by
def wrap[P: (*: *, **: *), Fn: (**P) -> object](f: Fn) -> (**P) -> Fn(**P):
    def inner(*args: *P, **kwargs: **P) -> Fn(**P):
        return f(*args, **kwargs)
    return inner

def collect[*Ts](*args: *Ts) -> (*Ts):
    return args

reveal_type(wrap(collect)(1, "s"))  # revealed: (1, "s")
```

## an overloaded function called in one step

the overload that the arguments select decides the result:

```by
from typing import overload

@overload
def first[T](x: list[T]) -> T | None: ...
@overload
def first(x: int) -> int: ...
def first(x: object) -> object:
    return x

def call[P: (*: *, **: *), Fn: (**P) -> object](f: Fn, *args: *P, **kwargs: **P) -> Fn(**P):
    return f(*args, **kwargs)

def _(names: list[str]):
    reveal_type(call(first, names))  # revealed: str | None
    reveal_type(call(first, 1))  # revealed: int
```

## a one-step call inside a generic function

```by
def bind[A, P: (*: *, **: *), Fn: (A, **P) -> object](f: Fn, a: A, *args: *P, **kwargs: **P) -> Fn(A, **P):
    return f(a, *args, **kwargs)

def pair[X, Y](x: X, y: Y) -> (X, Y):
    return (x, y)

def with_one[X](x: X) -> None:
    reveal_type(bind(pair, x, 1))  # revealed: (X, 1)
```
