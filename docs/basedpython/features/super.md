# `super` keyword

`super` can be used without calling it:

```by
class A:
    def greet(self): ...

class B(A):
    def f(self):
        super.greet()
```

transpiles to:

```python
class A:
    def greet(self): ...

class B(A):
    def f(self):
        super().greet()
```

`super` is only a keyword when an attribute is read from it. it can still be used as a name:

```by
class B(A):
    def f(self, super: int):
        super.greet()  # calls `A.greet`
        print(super)   # prints the parameter
```

## where it can be used

`super.x` can be used wherever python's `super()` can. it uses the first parameter of the function or
lambda that it is written in. these are errors (`unavailable-implicit-super-arguments`):

- `super.x` outside a method
- `super.x` in a comprehension, or in a lambda without parameters

in a lambda with parameters, the first parameter of the lambda is used, and not `self`

attributes cannot be assigned or deleted through `super`. python raises an `AttributeError` for
this, so `super.x = 1` and `del super.x` are errors. use `self.x = 1` instead

## `super[T]`

`super[T].x` finds `x` on the class `T`, or on the classes after it in the method resolution order:

```by
class A:
    def f(self): ...

class B:
    def f(self): ...

class C(A, B):
    override def f(self):
        super.f()     # calls `A.f`
        super[B].f()  # calls `B.f`
```

`T` has to be a class in the method resolution order of the enclosing class, other than the enclosing
class itself. anything else is an error (`invalid-super-argument`):

```by
class C(A):
    def f(self):
        super[B].f()  # error: `B` is not in the MRO of `C`
```

`T` has to be a single class. `super[A if c else B]`, or a value of type `type[A]`, is an error too
