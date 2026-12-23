# inherited parameter types

a parameter of an override that has no annotation gets its type from the method it overrides:

```by
class A:
    def f(self, a: int): ...

class B(A):
    override def f(self, a):
        reveal_type(a)  # int

B().f("s")  # error: [invalid-argument-type]
```

an editor shows the type as an inlay hint (`ty.inlayHints.inheritedParameterTypes`). the
transpiled output is not annotated

this applies in `.by` files, and in `.py` files when the types of unannotated parameters are
inferred there (`infer-unannotated-signatures`). see [sound types](sound-types.md)

## which method

the type comes from every base class that defines the method, whether or not the override is
marked `override`. when there are several, the type is the union:

```by
class A:
    def f(self, a: str): ...

class B:
    def f(self, a: bytes): ...

class C(A, B):
    override def f(self, a): ...  # a: str | bytes
```

the type arguments of the base class are applied: with `class B(A[int])`, a parameter of type
`T` in `A` is an `int` in `B`

constructors do not inherit parameter types. this covers `__init__`, `__new__`,
`__post_init__` and `__init_subclass__`

## which parameter

- a positional-only parameter corresponds to the one at the same position
- a keyword-only parameter corresponds to the one with the same name
- any other parameter has to match both the position and the name
- `*args` and `**kwargs` correspond to `*args` and `**kwargs`

```by
class A:
    def f(self, a: int, /, *, k: str): ...

class B(A):
    override def f(self, x, /, k): ...  # x: int, k: str
```

## overloads

when the overridden method is overloaded, the type is the union over its overloads. the
implementation of an overloaded function gets its parameter types from its own overloads in
the same way

## when no type is inherited

the type of the parameter is then inferred from the body, as for any other function. this
happens when:

- the parameter of the base method has no annotation, and does not inherit a type either
- its type uses a type parameter of the base method, or `Self`
- it is a `*args` or `**kwargs` whose annotation describes all of the arguments together, such
    as `*Ts`, `*tuple[int, str]`, `P.args` or `Unpack[TD]`
- the parameter receives the arguments of more than one parameter of the base method, as in
    `def f(self, *args, **kwargs)` over a method with ordinary parameters
- one of the base classes defines the name as something other than a method, such as an
    attribute

when one of several base classes or overloads has no usable type, no type is inherited from the
others

## see also

- [inherited default values](inherited-defaults.md)
