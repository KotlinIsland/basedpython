# automatic forward references

an annotation can name a class that is defined further down, or the class that it is in,
without quotes:

```by
def root() -> Tree:
    return Tree()


class Tree(list[Tree]):
    children: list[Tree]

    def add(self, child: Tree) -> Tree:
        self.append(child)
        return child
```

for a target before python 3.14, this transpiles to:

```python
def root() -> "Tree":
    return Tree()


class Tree(list["Tree"]):
    children: "list[Tree]"

    def add(self, child: "Tree") -> "Tree":
        self.append(child)
        return child
```

## what is quoted

an annotation is quoted when it uses a name that is not defined at that point:

- a class defined further down
- the class that the annotation is in
- a name imported under `if TYPE_CHECKING:`

this applies to parameters, return types, and variables in a class body or at module level.
the whole annotation is quoted, in its transpiled form: `Tree?` becomes `"Tree | None"`

annotations are not quoted when python does not evaluate them:

- the target is python 3.14 or later
- the file has `from __future__ import annotations`. it is added for targets before 3.10
- the annotation is on a local variable

## outside an annotation

these can use a class that is defined later too:

- the type arguments of a generic, such as `dict[str, Plugin]()` or a base class `Node[Tree]`
- the types passed to `TypeVar`, `NewType`, and the functional forms of `NamedTuple` and
    `TypedDict`

```by
from typing import TypeVar

registry = dict[str, Plugin]()
P = TypeVar("P", bound=Plugin)

class Items(list[Plugin]): ...

class Plugin: ...
```

transpiles to:

```python
from typing import TypeVar

registry = _by_forward(dict[str, "Plugin"], __name__)()
P = TypeVar("P", bound="Plugin")

class Items(list["Plugin"]): ...

class Plugin: ...
```

`_by_forward` is a helper that makes the reference resolvable at runtime. python evaluates
these on every version, so they are quoted for every target

a string in a type is a [literal type](literal-types.md), so write a forward reference as the
name, without quotes

in some positions python needs the class itself. using a name before its definition is an
error there (`unresolved-reference`):

- a base class: `class A(A)`, or `class Bar(Plugin)` above `Plugin`
- a class keyword such as `metaclass=Meta`, except for the `extra_items=` of a `TypedDict`
- a type argument of a class with [reified](types-at-runtime.md#reified-type-parameters-of-a-class) type parameters,
    including inside another type, as in `list[Box[Plugin]]`
- the type in an `is`, `cast`, `cast!` or `cast?`
- a value inside a type: an argument of `Literal[…]`, or the metadata of `Annotated[…]`

## converting python

`by transpile --reverse` removes the quotes from forward references:

| python                       | basedpython                |
| ---------------------------- | -------------------------- |
| `-> "Tree"`                  | `-> Tree`                  |
| `"Tree \| None"`             | `Tree?`                    |
| `List["Tree"]`               | `List[Tree]`               |
| `TypeVar("T", bound="Tree")` | `TypeVar("T", bound=Tree)` |

strings that are values are kept: the arguments of `Literal[…]`, the metadata of
`Annotated[…]`, and a lookup such as `Colour["Red"]` on an enum

`cast("Later", o)` above `class Later` becomes `cast(Later, o)`, which is an
`unresolved-reference` error. move the call below the class to fix it
