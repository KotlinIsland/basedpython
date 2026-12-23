# postfix await (`.await`)

`expr.await` awaits `expr`, and chains without parentheses:

```by
async def f():
    g().await.bar().await
```

transpiles to:

```python
async def f():
    await (await g()).bar()
```

## semantics

`expr.await` has the same runtime behaviour and type as `await expr`. it is valid
only where `await` is

## precedence

`.await` binds as tightly as `.attr`, `(...)` and `[...]`, so it applies to everything
to its left:

| basedpython             | python                  |
| ----------------------- | ----------------------- |
| `g().await`             | `await g()`             |
| `g().await.bar`         | `(await g()).bar`       |
| `g().await[0]`          | `(await g())[0]`        |
| `g().await + h().await` | `await g() + await h()` |

## completion

inside an `async def`, `await` is offered as a completion after a `.`, beside the
object's own members

## prefix `await` still works

a prefix `await expr` is unchanged, and the two forms can be mixed
