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
| `LiteralRange[start, stop]`                       | [a range of ints](range-types.md)               | the range, which `get_type_hints` reads an annotation as |
| `Character`                                       | [one user-perceived character](character.md)    | a `str` subclass                                         |
| `CallSite`                                        | [the identity of a call](call-sites.md)         | the class a call's site is an instance of                |
| `Overlapping[T]`                                  | [a parameter that overlaps `T`](overlapping.md) | a marker that can be subscripted                         |
| `UnsafeUnion[A, B]`                               | [a union usable as either](unsafe-union.md)     | a marker that can be subscripted                         |
| `Yield`                                           | [what a generator suppresses](exceptions.md)    | a class nothing is an instance of                        |
| `Unknown`                                         | the type of a value the checker could not infer | a marker that can be subscripted                         |

## `ty_extensions`

the typing features ty adds, `Intersection`, `Not`, `Top`, `Bottom`, `AlwaysTruthy`, `AlwaysFalsy`,
`JustFloat`, `JustComplex` and `static_assert`, stay in `ty_extensions`, whose runtime is astral's
[`ty-extensions`](https://pypi.org/project/ty-extensions/) distribution. a `.by` file needs neither
installed
