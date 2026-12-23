# optional chaining

`a?.b` is `None` when `a` is `None`, and `a.b` otherwise:

```by
city = user?.address.city
```

transpiles to:

```python
city = (None if user is None else user.address.city)
```

## chains

when the value before `?.` is `None`, the rest of the chain is skipped. the rest of the chain is
every attribute, call and subscript that follows:

```by
name = user?.profile.display_name()
first = user?.orders[0]
```

transpiles to:

```python
name = (None if user is None else user.profile.display_name())
first = (None if user is None else user.orders[0])
```

a chain can have more than one `?.`. each part is evaluated once:

```by
country = user?.address?.country
```

transpiles to:

```python
country = (None if user is None else None if (__by_t_0__ := user.address) is None else __by_t_0__.country)
```

the chain ends at the next operator. `user?.age + 1` is an error, because `user?.age` can be
`None`. write `(user?.age ?? 0) + 1`

## types

the type of a chain is the type of its last part, or `None`. `user?.profile.display_name()` has
the type `str | None`. when the value before `?.` cannot be `None`, neither can the result

`?.` only checks the value directly before it. an attribute that can be `None` itself needs its
own `?.`:

```by
class User:
    cb: Callable[[], int] | None
    address: Address | None

def f(user: User?):
    user?.cb()           # error: [not-callable]
    user?.address.city   # error: [missing-union-attribute]
    user?.address?.city
```

`missing-union-attribute` has a quick fix that adds the `?.`. the fix is unsafe, because the
expression is then `None` where it raised an error before

## `?!` force-unwraps inside a chain

`a?!` is `None` when `a` is `None`, and [unwraps](wrapped-results.md) `a` otherwise. the rest of
the chain follows it:

```by
def f(count: int??):
    bits = count?!.bit_length()
```

`!` is not part of a chain. `user?.age!` unwraps the whole chain, and raises an error when `user`
is `None`

## extension members

a member from an [extension](extensions.md) can be used in a chain:

```by
extension str:
    def shout(self) -> str:
        return self.upper()

def f(name: str?):
    loud = name?.shout()
```

## limits

- there is no optional call, `a?.()`, and no optional subscript, `a?.[k]`. both are syntax errors
- in the first iterable of a comprehension in a class body, a chain cannot use a name from the
    class body

## see also

- [none-coalesce operator](none-coalesce.md): `user?.name ?? "anonymous"`
