# empty declarations

classes and functions can be declared without a body:

```by
class Empty
class Stub(Base)

protocol Reader:
    def read(self) -> str
```

transpiles to:

```python
class Empty: ...
class Stub(Base): ...

class Reader(_ByProtocol):
    def read(self) -> str: ...
```

`_ByProtocol` is the runtime's equivalent of `typing.Protocol`

an `abstract def` without a body gets `: raise NotImplementedError`

## where a function can have no body

a `def` without a body is allowed

- in a stub file
- in a protocol
- as an abstract method
- as an [overload](overloads.md)
- in an `if TYPE_CHECKING` block

anywhere else it is an error (`missing-function-body`):

```by
def parse(s: str) -> int      # ok, an overload
def parse(s: bytes) -> int
def parse(s):
    return int(s)

def lookup() -> int           # error: no body
```

to write a function that does nothing, give it a body: `def ignore(event: str): ...`

a `class` without a body is allowed everywhere

## with modifiers

```by
final class Sentinel
data class Empty
```

transpiles to:

```python
@final
class Sentinel: ...

@dataclass(slots=True)
class Empty: ...
```
