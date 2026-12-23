# unused return value

`unused-return-value` reports a call whose result is not used:

```python
def parse(text: str) -> int:
    return int(text)

parse("1")  # warning: the result of this call is unused
```

for example, `str.strip` returns a new string, so this does nothing:

```python
def clean(text: str) -> str:
    text.strip()  # warning
    return text
```

it is not reported when the call returns `None`, `Never` or a [`dynamic`](dynamic.md) value

## ignoring one result

assign it to `_`:

```python
import ast

def check(source: str) -> bool:
    try:
        _ = ast.parse(source)
    except SyntaxError:
        return False
    return True
```

## functions with an optional result

`@ignorable_return_value` marks a function whose result can be ignored:

```by
@ignorable_return_value
def prime_cache(key: str) -> bytes: ...

prime_cache("k")  # ok
```

it can be used without an import, and is not in the output

on a class, it applies to the constructor and to all of the methods in its body. `@must_use_return_value` turns the
warning on again for one of them:

```by
@ignorable_return_value
class Query:
    def where(self, clause: str) -> Query:
        return self

    @must_use_return_value
    def rows(self) -> list[str]:
        return []

q = Query()
q.where("id = 1")  # ok
q.rows()           # warning
```

when a declaration has both, `@must_use_return_value` is used

### in a python module

a `.py` file has to import the decorators from `basedpython.markers`, which is part of the `basedpython` package. they
return the function unchanged:

```python
from basedpython.markers import ignorable_return_value

@ignorable_return_value
def prime_cache(key: str) -> bytes: ...

prime_cache("k")  # ok
```

a stub file (`.pyi`) imports them from `ty_extensions`

## functions from a package

`ignorable-return-value` and `must-use-return-value` mark functions that you cannot add a decorator to:

```toml
[tool.basedpython.analysis]
ignorable-return-value = ["requests.post", "fluent"]
must-use-return-value = ["fluent.Builder.build"]
```

each entry is the name of:

- a function or a method, such as `requests.Session.close`
- a class, for its constructor and all of the methods in its body
- a module or a package, for everything in it, including submodules

the name can be any name that the function can be imported by, so `requests.post` works although it is defined in
`requests.api`. for an inherited method, `fluent.Sub.step` marks the method of the base class

the most specific level that is marked is used: first the function, then its class, its module, and the packages around
it. a decorator and an entry for the same declaration are on the same level, where `must-use` is used over `ignorable`

an entry that is not a dotted name is an error (`invalid-declaration-name`), and one that does not exist is a warning
(`unresolved-declaration-name`)

## the quick fix

in the editor, the quick fix of the warning marks the function as ignorable:

- in your own project it adds `@ignorable_return_value`, and the import when it is needed
- for a package or the standard library, it adds the function to `ignorable-return-value` in the configuration file

there is no quick fix for an unused instance, such as `Job()`, or for a function that is marked with
`@must_use_return_value`

## functions that return their argument

when a function returns a type parameter that comes from one argument, it is that argument that decides whether there is a
warning:

```by
def touch[T: Base](item: T) -> T:
    item.touched = True
    return item

touch(item)            # ok, `item` is a variable
touch(fetch())         # warning, the result of `fetch` is lost
item = touch(fetch())  # ok
```

- a variable, an attribute or a `:=` is ok
- a call depends on the function that is called, so one with `@ignorable_return_value` is ok
- any other expression, such as a literal, is reported

a method that returns `Self` works the same way, with the object that it is called on:

```by
q.where("a").where("b")  # ok
Query().where("a")       # warning
```

for a parameter that is a function returning the type parameter, the result of the lambda is used, so
`run(lambda: parse("1"))` is reported because of `parse`

this does not apply, and the call is reported as any other, when:

- the result could come from more than one parameter, as in `def pick[T](a: T, b: T) -> T`, or from a `*args` parameter
- the type parameter is part of another type, as in `items: list[T]` or `factory: type[T]`
- the argument is left out, and the default is used
- the function is marked with `@must_use_return_value`

a method that is declared as `-> Self` but returns a copy is not reported when it is called on a variable. add it to
`must-use-return-value` to report it

## the standard library

functions of the standard library are marked when their result is usually ignored, and functions that return a changed copy
are always reported:

```python
entries = [1, 2]
entries.pop()                     # ok
Path("a").write_text("a")         # ok
subprocess.run(["ls"])            # ok

"done".strip()                    # warning
copy.copy(entries)                # warning
Path("a").with_suffix(".txt")     # warning
os.path.normpath("a")             # warning
```

## statement expressions

the last expression in a branch of a [statement expression](statement-expressions.md) is its value, so it is not
reported. other calls in the branch are:

```by
def f(c: bool) -> int:
    return if c:
        parse("1")  # warning
        parse("2")  # ok
    else:
        0
```

## coroutines

a coroutine that is not awaited is reported as `unused-coroutine`. when it is awaited, its result is checked like any
other:

```python
async def fetch() -> bytes:
    return b""

async def main():
    fetch()        # warning: [unused-coroutine]
    await fetch()  # warning: [unused-return-value]
```
