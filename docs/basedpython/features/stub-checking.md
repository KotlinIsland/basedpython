# modules checked against their stubs

when a module has a stub, the module's own code is checked against it. this applies to a `.pyi` or
`.byi` file beside the module, a `foo-stubs` package, and the standard library's stubs, and to `.py`
and `.by` modules:

```python
# shapes.pyi
class Square:
    side: int
    def scale(self, factor: int) -> "Square": ...

def area(side: int) -> int: ...
```

```python
# shapes.py
def area(side):
    reveal_type(side)  # int
    return str(side * side)  # error: `str` is not `int`

class Square:
    def __init__(self):
        self.side = "1"  # error: `str` is not `int`

    def scale(self, factor):
        reveal_type(factor)  # int
        square = Square()
        square.side = self.side * factor
        return square
```

code that imports the module uses the types of the stub, as usual

## unannotated code

a parameter, return type, module variable or class attribute without an annotation has the type that
the stub declares:

- for an overloaded function, a parameter has the union of its types in the overloads, and so does the
    return type
- where the stub has a branch on `sys.version_info` or `sys.platform`, the branch that applies is used
- a class or type parameter of the stub becomes the one with the same name or position in the module. in
    the example, `scale` returns the `Square` of `shapes.py`
- a type that refers to something that only exists in the stub is not used

an annotation in the module takes priority over the stub, and is compared with it

an editor can show the types as [inlay hints](editor.md) (`stubTypes`)

## differences from the stub

| rule                          | default | reports                                                                                                  |
| ----------------------------- | ------- | -------------------------------------------------------------------------------------------------------- |
| `missing-runtime-member`      | warn    | a member of the stub that the module or class does not have                                              |
| `incompatible-stub-signature` | error   | a call that the stub accepts and the function does not, or an annotation that is different from the stub |
| `incompatible-stub-attribute` | error   | a variable with a different type than in the stub                                                        |
| `incompatible-stub-bases`     | error   | a class that does not inherit from a base that it has in the stub                                        |
| `missing-stub-member`         | off     | a public member of the module that the stub does not have                                                |

`missing-runtime-member` has a fix that adds the member. it does not report:

- private names, type variables, type aliases, `__all__`, and anything marked `@type_check_only`
- a member that a `__getattr__` could provide, or that a class inherits

turn on `missing-stub-member` for a module whose stub is meant to be complete
