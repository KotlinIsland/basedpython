# unused return value

a call written as a statement of its own keeps whatever the call did on the way to its answer, and
throws the answer away. `unused-return-value` reports that

```python
def parse(text: str) -> int: ...

parse("1")  # warning: the parsed number goes nowhere
```

the classic instance is a method that looks like it changes its receiver and does not — `str` is
immutable, so the stripped string was the whole result

```python
def clean(text: str) -> str:
    text.strip()  # warning: strips nothing
    return text
```

a function that returns `None` has no answer to throw away, so nothing is reported

```python
def log(message: str) -> None: ...

log("started")  # ok
```

neither is a call that does not come back at all (`-> Never`), nor one whose result is gradual —
there is nothing known to have been discarded

## opting out

some results really are optional. `@ignorable_return_value` says so, and calls to that function stop
being reported

```by
@ignorable_return_value
def prime_cache(key: str) -> bytes: ...

prime_cache("k")  # ok — the call was for the caching
```

the marker is available without importing it, like the rest of basedpython's vocabulary, and it
leaves no trace in the emitted python — nothing runs, the checker just reads it

on a class it covers every method the class body defines, and constructing the class. that is the
shape of a fluent builder, where each step answers with the receiver it was given

```by
@ignorable_return_value
class Query:
    def where(self, clause: str) -> Query:
        return self

    @must_use_return_value
    def rows(self) -> list[str]:
        return []

q = Query()
q.where("id = 1")  # ok — the class is marked
q.rows()           # warning: `rows` is marked back
```

`@must_use_return_value` takes a member of a marked class back. on a declaration that carries both
markers it wins, since it is the more specific of the two

### in a python module

a `.py` file has none of basedpython's vocabulary in scope, so it imports the markers from
`basedpython.markers`, which the `basedpython` distribution installs

```python
from basedpython.markers import ignorable_return_value

@ignorable_return_value
def prime_cache(key: str) -> bytes: ...

prime_cache("k")  # ok
```

each marker hands back what it decorates unchanged, so the function runs exactly as it would
without it. a stub (`.pyi`) imports them from `ty_extensions`, which only the checker reads

## declarations you can't decorate

a function in a package or the standard library is not yours to decorate, so the
`ignorable-return-value` and `must-use-return-value` settings mark it instead

```toml
[tool.basedpython.analysis]
ignorable-return-value = ["requests.post"]
```

```python
import requests

requests.post(url, json=event)  # ok
```

an entry is a dotted name, and it names

- a function or a method (`requests.Session.close`)
- a class, standing for its constructor and every method its body defines, as the decorator on a
    class does
- a module or a package, standing for everything declared in it, its submodules included

an entry is resolved as an import of it would be, so `requests.post` names the function
`requests` re-exports from `requests.api`, and an attribute of a class it inherits names the base
class's member: `fluent.Sub.step` marks `fluent.Builder.step` when `Sub` inherits it, for every
subclass alike

each level a declaration is marked at is read in turn, the most specific first: the function, the
class whose body defines it, then its module, innermost package first. the first level that marks it
decides, so `must-use-return-value` takes one member of an ignorable package back

```toml
[tool.basedpython.analysis]
ignorable-return-value = ["fluent"]
must-use-return-value = ["fluent.Builder.build"]
```

a decorator counts at the level of what it decorates, together with an entry naming the same
declaration. so a decorated function is decided by its decorator over an entry for its class or
module, and at one level must-use wins whichever spelled it: an entry in `must-use-return-value`
overrides an `@ignorable_return_value` on the same function

an entry that is not a dotted name is an `invalid-declaration-name` error, and one that names no
module, class or function is an `unresolved-declaration-name` warning, since it marks nothing

## the quick fix

the editor offers a fix for an `unused-return-value` warning that marks the declaration the warning
names as ignorable

- a declaration of the project's own gets `@ignorable_return_value`, in the file it is declared in,
    above its other decorators. a `.py` file gains
    `from basedpython.markers import ignorable_return_value`, which needs `basedpython` installed
    where the module runs, and a `.pyi` the same import from `ty_extensions`, unless the file binds
    the marker by some name already. a method is marked rather than its class, and an overloaded
    function on its implementation, or on its first overload in a stub
- a declaration of a package or the standard library is added to `ignorable-return-value` in the
    project's configuration: the `[tool.basedpython]` or `[tool.ty]` section of `pyproject.toml`, or
    the `basedpython.toml` or `ty.toml` the project uses. it is listed under the name the call
    imported it by, `requests.post` rather than `requests.api.post`

a discarded instance (`Job()`) is offered no fix, since marking a class marks all of its methods
too, and neither is a declaration marked `@must_use_return_value`, which stays reported however it
is also marked

## a call that hands back what it was given

a function whose result is a type variable solved from its arguments hands back what it was given,
so throwing that result away loses only what the argument was. the discard is judged by the argument

```by
def touch[T: Base](item: T) -> T:
    item.touched = True
    return item

touch(item)      # ok — `item` still holds it
touch(cached())  # ok — `cached` is `@ignorable_return_value`
touch(fetch())   # warning: what `fetch` made is lost
item = touch(fetch())  # ok
```

an argument is judged by what it is

- a name or an attribute is still held there, so nothing is lost, and neither is one a walrus binds
- a call is judged by that call's own declaration, the way the call would be on its own
- anything else, a display, a literal or a lambda, was made for this one call, so it is reported

the receiver of a method returning `Self` is what that method hands back, so a fluent chain on a
builder held by a name loses nothing, and a chain on a builder made for the statement loses it

```by
q.where("a").where("b")  # ok
Query().where("a")       # warning
```

a parameter that is a callable returning the type variable hands back what calling it returns, so
`run(lambda: parse("1"))` is judged by `parse`, a lambda by its result expression. a [trailing block](trailing-lambdas.md) returns
`None`, so the call it is passed to has no result to discard, and a call in the block is reported as
a statement of the block

only a callee with exactly one place its result can come from hands back what it was given. one
with several picks which value to hand back, and the pick is the result, so throwing it away loses
what throwing away `max(a, b)` would. it is judged as itself

```by
import random

def pick[T](a: T, b: T) -> T:
    return random.choice((a, b))

pick(a, b)  # warning: which one was picked is lost
```

a variadic parameter (`*values: T`, `**values: T`) counts as several, since it takes any number of
values, and so do a receiver beside a parameter typed `Self`, and a callable returning the type
variable beside a parameter of it or another such callable. the places are counted in the signature,
not the call, so `first(x)` is reported for `def first[T](*values: T) -> T` as `first(x, y)` is

the callee is judged as itself, as any other call is, when

- it has a parameter that can give it a value of the type variable other than as an argument
    itself, such as `items: list[T]` or `factory: type[T]`. one that only takes such values, as
    `key: (T) -> int` does, changes nothing
- a parameter it would hand back is left to its default
- it is marked: `@must_use_return_value` reports every discarded call whatever it was given, and
    `@ignorable_return_value` none
- it has no declaration to be marked at, as the callable a decorator returns has none

the signature is what says a callee hands back what it was given, so a method of a package that is
declared `-> Self` and returns a copy (`frame.dropna()`) reads as handing back its receiver. naming
it, or its class or package, in `must-use-return-value` reports it again

## discarding one result

the markers and the settings say what a *declaration* means, so they are the wrong tool for a single
call. assigning the result to `_` says the discard was meant, at the one place it was meant

```python
import ast

def check(source: str) -> bool:
    try:
        _ = ast.parse(source)  # called for the `SyntaxError`, not the tree
    except SyntaxError:
        return False
    return True
```

nothing is reported for it: the result was used, by a name that says it is going nowhere

## the standard library

the stdlib is checked like anything else, and the members whose result is idiomatically thrown away
carry the marker in basedpython's own stubs

```python
entries = [1, 2]
entries.pop()               # ok — `pop` is for the removing
handle.write("done")        # ok — the byte count is for a partial write
subprocess.run(["ls"])      # ok
"done".strip()              # warning
```

the bar for a member is that discarding must be *idiomatic*, not merely common: `path.read_text()`
discarded is a bug, `path.write_text(...)` discarded is how it is written

the members that hand back a new value of what they were given, a copy or a variant of the
receiver, are marked `@must_use_return_value`, so they are reported whatever they were given

```python
copy.copy(items)             # warning
dataclasses.replace(point, x=1)  # warning
path.with_suffix(".txt")     # warning
os.path.normpath(name)       # warning
```

## a statement expression's value

the last expression of a branch is what a [statement expression](statement-expressions.md)
produces, so it is read by whatever the statement expression stands in, and nothing is reported for
it. a call written earlier in the same branch is discarded like any other

```by
def parse(text: str) -> int: ...

def f(c: bool) -> int:
    return if c:
        parse("1")  # warning: this one goes nowhere
        parse("2")  # ok — this is the value
    else:
        0
```

## coroutines

a coroutine that reaches the end of a statement is missing its `await`, which is
`unused-coroutine`'s to report — so it is not reported twice. once awaited, what the coroutine
answered with is an ordinary result

```python
async def fetch() -> bytes: ...

async def main() -> None:
    fetch()        # warning: object of type `Coroutine[...]` is not awaited
    await fetch()  # warning: the bytes go nowhere
```
