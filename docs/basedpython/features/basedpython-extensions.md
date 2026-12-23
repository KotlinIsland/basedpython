# basedpython-extensions

`basedpython_extensions` is the module of the typing features basedpython adds to python. it is
the `basedpython-extensions` distribution, and a module that imports from it, `.py` or `.by`, runs
where the distribution is installed:

```python
from basedpython_extensions import LiteralRange, ignorable_return_value

@ignorable_return_value
def score(text: str) -> LiteralRange[0, 101]:
    return 50

score("hi")  # ok: the result may be thrown away
```

```bash
uv add basedpython-extensions
```

the distribution is a dependency like any other, so a project that imports it declares it, or the
import is an [`undeclared-dependency`](dependencies.md)

the module is written in basedpython, and the wheel carries its `.by` source beside the python it
transpiles to. go to definition on an imported name opens the `.by` source, where each name is
declared with its types and documented

## names a `.by` file needs no import for

some of these names are in scope in every `.by` file, and there they need neither an import nor the
distribution:

```by
@ignorable_return_value
def prime(key: str) -> bytes:
    return b""

def initial(name: str) -> Character?:
    return name.first
```

`Character` and `Overlapping` are implicit in a type expression, `CallSite` wherever it is written,
and `required_init` and the return value markers where a decorator is written. the checker's
`Character` and `CallSite` and the ones the distribution defines are the same classes, so a
`Character` a string hands out is a `basedpython_extensions.Character`, and an `isinstance` holds
whichever of the two made it

## the names

| name                                              | what it is                                      | at run time                                              |
| ------------------------------------------------- | ----------------------------------------------- | -------------------------------------------------------- |
| `ignorable_return_value`, `must_use_return_value` | [return value markers](unused-return-value.md)  | hands back what it decorates                             |
| `required_init`                                   | [a constructor promise](required-init.md)       | hands back what it decorates                             |
| `builtin_function`                                | [a function written in C](#builtin_function)    | hands back what it decorates                             |
| `abstract`                                        | [an abstract class or method](#abstract)        | `abc.abstractmethod` on a method, nothing on a class     |
| `LiteralRange[start, stop]`                       | [a range of ints](range-types.md)               | the range, which `get_type_hints` reads an annotation as |
| `Character`                                       | [one user-perceived character](character.md)    | a `str` subclass                                         |
| `CallSite`                                        | [the identity of a call](call-sites.md)         | the class a call's site is an instance of                |
| `Overlapping[T]`                                  | [a parameter that overlaps `T`](overlapping.md) | a marker that can be subscripted                         |
| `UnsafeUnion[A, B]`                               | [a union usable as either](unsafe-union.md)     | a marker that can be subscripted                         |
| `TypeInfo`                                        | [the argument of a type function](type-def.md)  | a class with instances only in the body of a `type def`  |
| `Repeating[T]`                                    | [any number of `T`](explicit-gradual.md)        | a marker that can be subscripted                         |
| `Yield`                                           | [what a generator suppresses](exceptions.md)    | a class nothing is an instance of                        |
| `Unknown`                                         | the type of a value the checker could not infer | a marker that can be subscripted                         |

## `abstract`

`@abstract` is how a `.py` module writes the [`abstract` modifier](modifiers.md#class-modifiers). on
a class it says that only its subclasses have instances, and on a method it is
`abc.abstractmethod`:

```python
from typing import override

from basedpython_extensions import abstract

@abstract
class Shape:
    @abstract
    def area(self) -> float: ...

class Square(Shape):
    @override
    def area(self) -> float:
        return 1.0

Shape()   # error: `Shape` is abstract
Square()  # ok
```

a class marked with it can't be constructed even when it has no abstract method. a subclass isn't
abstract for inheriting from it, but it can't be constructed while an abstract method is
unimplemented

the checker is what reports these. python itself only refuses to construct a class with an
unimplemented abstract method, and only when its metaclass is `abc.ABCMeta`

python looks an `@abstract` method up as it does an `@abc.abstractmethod`, so unlike an
`abstract def` it isn't implemented by
[a class mixed in later](modifiers.md#a-class-mixed-in-later-implements-an-abstract-method)

## `builtin_function`

python makes a method of a function written in python when an instance reads it off its class, and
hands back one written in C as it is. a stub declares both with a `def`, so the stub of an extension
module marks the functions that are written in C:

```python
from basedpython_extensions import builtin_function

@builtin_function
def measure(value: object) -> int: ...
```

a class attribute that holds `measure` is then `measure` itself on an instance too. see
[callable attributes](callable-attributes.md)

## `ty_extensions`

the typing features ty adds, `Intersection`, `Not`, `Top`, `Bottom`, `AlwaysTruthy`, `AlwaysFalsy`,
`JustFloat`, `JustComplex` and `static_assert`, stay in `ty_extensions`, whose runtime is astral's
[`ty-extensions`](https://pypi.org/project/ty-extensions/) distribution. a `.by` file needs neither
installed
