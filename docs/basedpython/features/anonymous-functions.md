# anonymous functions

a `def` without a name can be written where a value is expected. its value is the function, and its
body is an ordinary suite, so it is not limited to the single expression of a lambda:

```by
let greet = def (name: str) -> str:
    print("greeting", name)
    return f"hello {name}"
```

transpiles to:

```python
from typing import Final
def __by_stmt_expr_0__(name: str) -> str:
    print("greeting", name)
    return f"hello {name}"
greet: Final = __by_stmt_expr_0__
```

the header is a function header with the name left out, so everything a named `def` can say is
available: parameter kinds and defaults, a return type, a `raises` clause, type parameters and
`async`

```by
let ident = def [T](x: T) -> T:
    return x

let fetch = async def (url: str) -> bytes:
    return await download(url)

let double = def (x: int) -> int: return x * 2
```

an anonymous function is checked exactly like a named one: its body against its return type, and
calls against its signature. a return type that is not written is inferred from the body

## where it can be written

an anonymous function is a [statement expression](statement-expressions.md), so its suite has to be
the whole value of the statement it is written in, and that statement has to be the first on its
line:

```by
def make_adder(n: int) -> (int) -> int:
    return def (x: int) -> int:
        return x + n

handlers["click"] = def (event: Event) -> None:
    log(event)

class Shape:
    area = def (self) -> float:
        return 0.0
```

anywhere else — a call's argument, an operand — is a syntax error. use a named `def`, or a
[typed lambda](typed-lambda.md) for a single expression

on a line of its own, `def (` starts an anonymous function, since a named one always follows `def`
with its name. this is how one is the value of a branch:

```by
let parse = match format:
    case "json":
        def (text: str) -> object:
            return json.loads(text)
    case _:
        def (text: str) -> object:
            return text
```

a `def (` on a line of its own whose value is not the value of a branch is a syntax error, since
nothing reads it: it is a function with its name left out

an anonymous function needs a body, and cannot be decorated: a `def` without a body declares a
signature for the name it is given, and a decorator is applied to what a name is bound to, and an
anonymous one has no name

## its name at runtime

python takes a function's name from the `def` that makes it, so at runtime an anonymous function is
named after the temporary it is written into, as above. in a class body the temporary is deleted
once it is read, so the class has no member beyond the name the function is assigned to

the type checker and the linter treat it as a value, as they do a lambda: a diagnostic about a call
to it names it by the name it is called through, if it names it at all, and no rule about a
function's name or docstring applies to it

## unannotated parameters

a parameter written without an annotation is unknown, as it is in a named `def`. unlike a lambda's,
it is not taken from the type the function is assigned to
