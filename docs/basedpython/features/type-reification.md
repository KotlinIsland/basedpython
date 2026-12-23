# type reification

when a generic class is instantiated, the type arguments that the type checker infers are written into the
output:

```by
class A[T]:
    def __init__(self, t: T):
        self.t = t

a1 = A(1)
a2 = A("x")
```

transpiles to:

```python
class A[T]:
    def __init__(self, t: T):
        self.t = t

a1 = A[int](1)
a2 = A[str]("x")
```

python then records them on the instance, as `a1.__orig_class__`. they are used by
[parametric type tests](parametric-type-tests.md) such as `x is A[int]`

type arguments that are written in the source, as in `A[int](1)`, are kept

## when no type arguments are added

the call is left as it is written:

- when a type argument is not known, as for `A()`, or `A(x)` where `x` has no annotation
- when a type argument is a type parameter of a class or a classmethod. a type parameter of a function
    [can be used](reified-generics.md#a-type-parameter-the-body-forwards)
- when a type argument cannot be written where the call is, such as a class declared inside a function
- when the class cannot be subscripted in the target version of python
- when the class is in the standard library

for the default value of a function's parameter, see [mutable defaults](mutable-defaults.md)

this does not cause errors. to require the type arguments at runtime, use
[reified generics](reified-generics.md)

## classes from the standard library

builtin classes cannot record their type arguments, so lists, dicts and calls of standard library classes are not
changed:

```by
xs = [1, 2]
pairs = zip([1, 2], [True, False])
letters = list("ab")
```

for the same reason, `x is list[int]` cannot be tested by looking at the list. see
[parametric type tests](parametric-type-tests.md)

a class such as `map` cannot be subscripted in python, but it can be in basedpython. an annotation with one is written
as a string in the output, and in other places a helper is used:

```by
a = map[int]
def f(x: map[int]): ...
```

transpiles to:

```python
a = _by_subscript(map, int)
def f(x: "map[int]"): ...
```
