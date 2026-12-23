# inline protocol types

`protocol(...)` in an annotation is a protocol without a name. its members are separated by
`;`:

```by
def render(x: protocol(name: str; def greet(self, who: str) -> str)) -> str:
    return f"{x.name}: {x.greet('world')}"
```

any class with matching members is accepted. two inline protocols with the same members are the
same type

## members

| member                | meaning                                                 |
| --------------------- | ------------------------------------------------------- |
| `name: T`             | an attribute of exactly type `T`, which can be assigned |
| `let name: T`         | an attribute or property that can be read as a `T`      |
| `def name(self) -> T` | a method                                                |

```by
class Point:
    x: bool = True

def show(p: protocol(let x: int)): ...

show(Point())  # ok, a `bool` can be read as an `int`
```

the first parameter of a method is always the receiver. the ones after it are written as in a
[callable type](callable.md), so a type without a name is a positional-only parameter:

```by
a: protocol(def m(self, n: int) -> str)  # a.m is `(n: int) -> str`
b: protocol(def m(self, int) -> str)     # b.m is `(int, /) -> str`
c: protocol(m: (int) -> str)             # an attribute that holds a callable
```

members can be spread over several lines. a `;` after the last one is optional:

```by
def f(
    x: protocol(
        a: int;
        def m(self) -> str;
    ),
): ...
```

## as a bound

a method call on a type parameter gives the return type of the actual class, and not only the
one that the protocol declares. see [symbolic type operations](symbolic-type-ops.md):

```by
class B
class C(B)

class X:
    def foo(self) -> C:
        return C()

def f[T: protocol(def foo(self) -> B)](t: T):
    return t.foo()

reveal_type(f(X()))  # C
```

## keyword packs

`**Kwargs` adds a member for each field of a [keyword-variadic pack](keyword-variadic.md). it
can be combined with other members, as in `protocol(tag: int; **Kwargs)`:

```by
class A[**Kwargs]:
    init(**kwargs: **Kwargs)

    def get(self) -> protocol(**Kwargs): ...

a = A(foo=1, bar="x")
reveal_type(a.get().foo)  # int
```

## `protocol` as a name

`protocol(x)` is still a call of a function named `protocol`. it is a type when the first thing
in the parentheses is `def`, `let` or `name: T`. in a `.by` file, `protocol(**Pack)` is a type too

## transpilation

each inline protocol becomes a class at the top of the module, with the same base class as a
[`protocol`](modifiers.md#class-modifiers):

```by
def f(x: protocol(a: int; def m(self) -> str)): ...
```

transpiles to:

```python
class _Protocol_66269af6(_ByProtocol):
    a: "int"
    def m(self) -> "str": ...

def f(x: _Protocol_66269af6): ...
```

the members from a `**Kwargs` are left out, because they are not known at runtime
