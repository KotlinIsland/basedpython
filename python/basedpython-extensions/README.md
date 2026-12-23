# basedpython-extensions

the typing features [basedpython](https://github.com/KotlinIsland/basedpython) adds to python, at
run time

a module that imports one of its names, `.py` or `.by`, runs where this package is installed:

```bash
uv add basedpython-extensions
```

```python
from basedpython_extensions import LiteralRange, ignorable_return_value


@ignorable_return_value
def score(text: str) -> LiteralRange[0, 101]: ...
```

| name                                                 | at run time                                              |
| ---------------------------------------------------- | -------------------------------------------------------- |
| `ignorable_return_value`, `must_use_return_value`    | hand back what they decorate                             |
| `required_init`                                      | hands back what it decorates                             |
| `builtin_function`                                   | hands back what it decorates                             |
| `abstract`                                           | `abc.abstractmethod` on a method, nothing on a class     |
| `LiteralRange[start, stop]`                          | the range, which `get_type_hints` reads an annotation as |
| `Character`                                          | a `str` subclass, one user-perceived character           |
| `CallSite`                                           | the class a call's site is an instance of                |
| `Overlapping`, `UnsafeUnion`, `Repeating`, `Unknown` | a marker that can be subscripted                         |
| `Yield`                                              | a class nothing is an instance of                        |
| `TypeInfo`                                           | a class with instances only in the body of a `type def`  |

the package is written in basedpython, and its wheel carries the typed, documented `.by` source
beside the python it transpiles to

see [the docs](https://kotlinisland.github.io/basedpython/features/basedpython-extensions/)
