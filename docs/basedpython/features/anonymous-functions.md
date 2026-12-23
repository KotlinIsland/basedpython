# anonymous functions

a `def` without a name can be written where a value is expected. its value is the function, and its
body can hold any statements, where a lambda is limited to one expression:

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

the header takes everything the header of a named `def` does: every kind of parameter, defaults, a
return type, a `raises` clause, type parameters and `async`:

```by
let ident = def [T](x: T) -> T:
    return x

let fetch = async def (url: str) -> bytes:
    return await download(url)

let double = def (x: int) -> int: return x * 2
```

the body is checked against the return type, and calls are checked against the signature, as for a
named function. a return type that is not written is inferred from the body

## where it can be written

an anonymous function is a [statement expression](statement-expressions.md). it has to be the whole
value of the statement it is written in, and that statement has to be the first on its line:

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

anywhere else, such as a call's argument or an operand, it is a syntax error. use a named `def`
there, or a [typed lambda](typed-lambda.md) for a single expression

an anonymous function on a line of its own can be the value of a branch:

```by
let parse = match format:
    case "json":
        def (text: str) -> object:
            return json.loads(text)
    case _:
        def (text: str) -> object:
            return text
```

on a line of its own anywhere else, its value is not used, and it is a syntax error

an anonymous function needs a body, and cannot be decorated

## its name at runtime

a function's `__name__` comes from the `def` that makes it, so an anonymous function is named after
the temporary in the transpiled python, `__by_stmt_expr_0__` in the first example. in a class body
the temporary is deleted, so the class has no extra member

lint rules about a function's name or docstring do not apply to an anonymous function

## unannotated parameters

a parameter without an annotation is treated as it is in a named `def`. unlike a lambda's parameter,
it does not take its type from the type the function is assigned to
