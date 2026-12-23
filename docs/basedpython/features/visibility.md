# visibility

`private` and `protected` limit where a class member can be used:

```by
class Account:
    protected rate: float = 0.05
    init(private let balance: int)

    def interest(self) -> float:
        return self.balance * self.rate


class Savings(Account):
    def bonus(self) -> float:
        return self.rate * 2


def audit(account: Account) -> int:
    return account.balance  # error: [inaccessible-member]
```

| modifier    | can be used in               | name in the output |
| ----------- | ---------------------------- | ------------------ |
| `private`   | the class                    | `__name`           |
| `protected` | the class and its subclasses | `_name`            |

in the source, the member always has the name that it was declared with. python
[mangles](https://docs.python.org/3/reference/expressions.html#private-name-mangling) a name
that starts with two underscores, so outside of the declaration `self.balance` transpiles to
`self._Account__balance`

they can be used on:

- methods, attributes, nested classes and [properties](properties.md)
- [parameters of `init`](init-method.md), and [`init`](init-method.md#private-constructors)
    itself
- class variables:

```by
class Counter:
    private class var made: int = 0
    protected class let LIMIT: int = 3

    @classmethod
    def total(cls) -> int:
        return cls.made + cls.LIMIT
```

- type aliases:

```by
class Shape:
    private type Size = int | float

    width: Size = 1

    def area(self) -> Size:
        return self.width ** 2

def measure(shape: Shape) -> Shape.Size: ...  # error: [inaccessible-member]
```

the names in `__slots__`, `__match_args__` and class patterns such as `case Point(x=0)` are also
changed in the output

`protected` can only be used in a class. neither can be used on a variable in a function

private members are also used by [safe variance](safe-variance.md)

## public and module exports

every name that a module defines is exported, unless it is `private` or starts with an
underscore. `public` can be written, and has no effect:

```by
def api(): ...
public def also_exported(): ...
private def helper(): ...

helper()
```

transpiles to:

```python
def api(): ...
def also_exported(): ...
def _helper(): ...

_helper()
__all__ = ["api", "also_exported"]
```

`export` is not a modifier for a declaration. `export def f()` is a syntax error. see
[module exports](export-imports.md)

## private module members

`private` works on a function, class, type alias or variable of a module. using it from another
module is an error:

| rule                  | reported for                              |
| --------------------- | ----------------------------------------- |
| `private-import`      | `from helpers import count`               |
| `inaccessible-member` | `helpers.count`                           |
| `private-export`      | listing `count` in the module's `__all__` |

the name starts with an underscore in the output, everywhere in the module. a name that already
starts with an underscore is kept. if the module already has a `_helper`, a private `helper`
becomes `_helper2`

`import count.sub` in a module with a private `count` is an error (`invalid-visibility`)

## visibility and inheritance

an override has to have the same visibility as the member that it overrides
(`invalid-override-visibility`):

```by
class A:
    def f(self) -> int:
        return 1

    protected def g(self) -> int:
        return 1


class B(A):
    private def f(self) -> int:  # error: `f` is public in `A`
        return 2

    def g(self) -> int:          # error: `g` is protected in `A`
        return 2
```

a `private` member is not inherited, so a subclass can declare an unrelated member with the same
name:

```by
class Base:
    private def step(self, n: int) -> int:
        return n


class Derived(Base):
    def step(self) -> str:
        return "x"
```

## where a visibility modifier cannot be used

these are errors (`invalid-visibility`):

- a field of a dataclass, named tuple or typed dict
- an enum member
- `private` on an abstract method
- a member whose name in the output is already used:

```by
class A:
    def _m(self) -> int:
        return 1

    protected def m(self) -> int:  # error: `_m` is taken
        return 2
```

on some names a visibility modifier has no effect, which is also an error
(`ineffective-private`):

- a dunder, other than `init`
- `protected` on a name that starts with two underscores
- `private` in a class whose name only has underscores

## a leading underscore means unused

in a `.by` file, a name that starts with an underscore is an unused name. using one is a warning
(`used-underscore-name`):

```by
def _parse(text: str) -> int:
    return int(text)

_parse("1")  # warning: [used-underscore-name]
```

remove the underscore, or use `private`:

```by
private def parse(text: str) -> int:
    return int(text)

parse("1")
```

for a class member, use `protected`. it keeps the name `_parse` in the output

the rule applies to variables, parameters, functions, classes, modules, imports, keyword
arguments and class members. it does not apply to:

- `_` and dunders
- a name that is declared in python or in a stub, such as `sys._getframe`
- an override of such a name, such as `_missing_` in an enum
- a member of a class that has a base that cannot be resolved
- a name that basedpython defines, such as `field` in a property, `_0` in an
    [enum](enums.md) variant, or the assignment of an [`init(let _x: int)`](init-method.md)

an alias counts as a name of its own. `from lib import helper as _helper` is reported where
`_helper` is used. `from helpers import _parse as parse` is reported at the import

python files are not checked. a file converted with
[`by transpile --reverse`](../cli-reference.md) keeps its names, so the names with an underscore
are reported after the conversion
