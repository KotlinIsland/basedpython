# inherited default values

a parameter of an override that has no default gets the default from the method it overrides:

```by
class A:
    def f(self, a = 1): ...

class B(A):
    override def f(self, a):
        print(a)

B().f()  # prints 1
```

transpiles to:

```python
class A:
    def f(self, a = 1): ...

class B(A):
    @override
    def f(self, a=1):
        print(a)

B().f()
```

a default that the override writes itself is used as it is

## which parameter

the default comes from the parameter with the same name and the same kind, positional or
keyword-only:

```by
class A:
    def f(self, a = 1, *, k = "x"): ...

class B(A):
    override def f(self, a, *, k): ...

B().f()
```

a parameter with a different name gets no default

## which defaults

numbers, strings, `bool`, `None` and `...` are inherited. a default that has to be constructed,
such as a list or a tuple, is not, because it is
[evaluated on every call](mutable-defaults.md). the override then has to write its own:

```by
class A:
    def f(self, a = []): ...

class B(A):
    # error: [incompatible-method-override] parameter `a` must have a default value
    override def f(self, a): ...
```

## inlay hints

an editor shows an inherited default where it could be written:

```by
class A:
    def f(self, a = 1, b: str = "x"): ...

class B(A):
    override def f(self, a⟨=1⟩, b: str⟨ = "x"⟩): ...
```

to turn this off, set `ty.inlayHints.inheritedParameterDefaults`. see
[editor features](editor.md)

## python files

defaults are not inherited in `.py` files. an override that leaves out a default there is an
error (`incompatible-method-override`)
