# call sites

a [`context` parameter](context-parameters.md) of type `CallSite` receives the
position of each call in the source, so a function can report its caller's line:

```by
def expect(ok: bool, message: str, context site: CallSite):
    if not ok:
        raise AssertionError(f"{site.file}:{site.start_line}: {message}")

def withdraw(balance: int, amount: int) -> int:
    expect(amount <= balance, "overdrawn")
    return balance - amount

print(withdraw(10, 20))  # AssertionError: app.by:6: overdrawn
```

transpiles to:

```python
_by_site_0 = CallSite("app.by", 6, 5, 6, 43, None, 0xf368934596d3fe01)
def expect(ok: bool, message: str, site: CallSite):
    if not ok:
        raise AssertionError(f"{site.file}:{site.start_line}: {message}")

def withdraw(balance: int, amount: int) -> int:
    expect(amount <= balance, "overdrawn", site=_by_site_0)
    return balance - amount
```

the module makes each site once, when it is imported, and the call passes it by
keyword

## using a site as a key

one call in the source has the same site every time it runs, and two calls have
different sites. so a site can be the key for state that belongs to a call.
`name` is the name the call's value is bound to:

```by
class Counter:
    def __init__(self, name: str):
        self.name = name
        self.value = 0

let counters: dict[int, Counter] = {}

def counter(context site: CallSite) -> Counter:
    if site.key not in counters:
        counters[site.key] = Counter(site.name ?? "unnamed")
    return counters[site.key]

def handle(ok: bool):
    let requests = counter()
    requests.value += 1
    if not ok:
        let errors = counter()
        errors.value += 1

for ok in [True, False, True]:
    handle(ok)
for c in counters.values():
    print(c.name, c.value)  # requests 3, then errors 1
```

a helper that calls `counter()` contains one call, so all its callers share one
counter. a helper that declares a `CallSite` parameter gives each caller its own
(see [nesting](#nesting)):

```by
def shared():
    let hits = counter()  # one counter, whoever calls `shared`
    hits.value += 1

def per_caller(context site: CallSite):
    let hits = counter()  # a counter for each call of `per_caller`
    hits.value += 1
```

sites are compared by identity:

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

def branch(flag: bool) -> CallSite:
    if flag:
        return state(1)
    else:
        return state(2)

branch(True) === branch(True)   # True
branch(True) === branch(False)  # False
```

## members

| member                                                 | is                                                                                                    |
| ------------------------------------------------------ | ----------------------------------------------------------------------------------------------------- |
| `file`                                                 | the `.by` file the call is written in, relative to its packaging root, `/`-separated                  |
| `start_line`, `start_column`, `end_line`, `end_column` | the span of the call, numbered as `by check` numbers a diagnostic                                     |
| `name`                                                 | the name the call's value is bound to, or `None` (see [binding names](#binding-names))                |
| `key`                                                  | an integer that stays the same while the file is edited elsewhere (see [durable keys](#durable-keys)) |
| `parent`                                               | the site this one is a child of, or `None` for a call's own site                                      |
| `location`                                             | the outermost site in the chain of parents                                                            |
| `at(child)`                                            | this site's child for the call site `child`. the same arguments give the same object                  |
| `CallSite.here()`                                      | a site for the current position (see [python callers](#python-callers))                               |

## nesting

inside a function that has a `CallSite` parameter, a call receives a child of the
function's site. two calls in the function have two different children, and calling
the function from two places gives two different pairs:

```by
def pair(context site: CallSite) -> (CallSite, CallSite):
    return (state(0), state(1))  # the child of `pair`'s site for each
```

transpiles to:

```python
def pair(site: CallSite) -> tuple[CallSite, CallSite]:
    _by_site_of_pair = site
    return (state(0, site=_by_site_of_pair.at(_by_site_0)), state(1, site=_by_site_of_pair.at(_by_site_1)))
```

the parent is the site of the nearest enclosing function that declares a `CallSite`
parameter, looking outwards through nested `def`s, lambdas, comprehensions and class
bodies. it is the site the function was called with, even where the parameter's name
is shadowed, assigned again or deleted:

```by
def rebinds(sites: list[CallSite], context site: CallSite) -> CallSite:
    for site in sites:
        pass
    return state(0)  # still the child of the site `rebinds` was called with
```

a call in a parameter's default belongs to the function outside the one with the
parameter

only a parameter typed `CallSite`, or an alias of it, receives a site. one typed
`CallSite | None` or `object` is an ordinary `context` parameter. a call in a
function with two `CallSite` parameters is an error (`ambiguous-context-argument`)

a child has the position and name of its own call, and a key derived from its
parent's key and the call's

`location` follows `parent` to the outermost site. use it to report a position to
the person reading the program

## binding names

a call has a `name` when it is the whole value bound to one target:

| written                                      | `name`               |
| -------------------------------------------- | -------------------- |
| `let count = state(0)`                       | `"count"`            |
| `count: CallSite = state(0)`                 | `"count"`            |
| `let (a, b) := (state(0), state(1))`         | `"a"`, `"b"`         |
| `a, b = state(0), state(1)`                  | `"a"`, `"b"`         |
| `a, *rest, b = state(0), state(1), state(2)` | `"a"`, `None`, `"b"` |
| `if (s := state(0)).value:`                  | `"s"`                |
| `if let s := state(0):`                      | `"s"`                |
| `self.total = state(0)`                      | `"self.total"`       |
| `cells[0] = state(0)`                        | `"cells[0]"`         |
| `let block = each(): ...`                    | `"block"`            |
| `a = b = state(0)`                           | `None`               |
| `total += state(0).value`                    | `None`               |
| `let n = 1 + state(0).value`                 | `None`               |
| `for site in [state(0)]:`                    | `None`               |
| `print(state(0))`                            | `None`               |

an augmented assignment and a chained assignment give no name

## an explicit argument

a site can be saved, and passed to another call explicitly:

```by
let saved = state(0)
state(1, site=saved) === saved  # True
```

a `CallSite` parameter is never filled from a `context` declaration, and declaring one,
`context let s: CallSite = saved`, is an error (`invalid-context-declaration`)

## calls through a value

a call through a [callable type](callable.md) that declares the parameter also
receives its site:

```by
def run(f: (int, context site: CallSite) -> CallSite) -> CallSite:
    return f(1)  # the site of `f(1)`
```

a function with a required `CallSite` parameter is not assignable to a callable
type without it:

```by
lost: (int) -> CallSite = state  # error: invalid-assignment
```

a decorator typed with a [parameter specification](generics.md#parameter-specifications)
keeps the parameter, and `(**P, context site: CallSite) -> R` adds one

a [trailing block](trailing-lambdas.md) is never passed to a `CallSite` parameter.
`each:` written without parentheses receives the site of `each`

## python callers

python code has to pass the site itself. it can pass on a site it was given, or make
one for its current position with `CallSite.here()`. the same position gives the same
object each time:

```by
def tracked() -> CallSite:
    return CallSite.here()

tracked() === tracked()  # True
```

a site made with `here()` has

- the `file` of the running code: the `.by` path under `by run`, and the `.py` path in a
    module written by `by build`
- the position of the current expression in that file. on python 3.10 and below only the
    line is known, and the columns are 0
- `None` as its `name`

a `.py` module cannot import `CallSite` in a way that both checks and runs, see
[limitations](#limitations)

## durable keys

`key` stays the same across edits elsewhere in the file, so it can name state that is
saved and read back later. it is unique within its module. to store the state of several
modules, combine it with `file`

the key depends on

- the path of the function and classes around the call, such as `Form.render`, or
    `Person.age.get` for a property accessor. a lambda, a comprehension and a trailing block
    are part of the function they are written in
- how many definitions with the same path come before it in the file, such as two versions
    of a function in the branches of an `if`
- the position of the call, counted from the start of the function's body

so the key does not change when you edit another function, add a decorator, split the
signature over several lines, indent the whole function or change the line endings. it
changes when you edit the same function above the call

the position of a call at module level is counted from the top of the file, so any edit above
the call changes its key

## when it fails

| what you see                                  | why                                                                   |
| --------------------------------------------- | --------------------------------------------------------------------- |
| `missing-argument` for `site` in a `.py` file | python code has to pass a site, see [python callers](#python-callers) |
| `missing-argument` for `site` at `c()`        | `c` is an object with `__call__`, or a union of functions             |
| `missing-argument` for `site` at `Box()`      | a constructor call does not fill `context` parameters                 |
| `missing-context-argument` above `@deco`      | a decoration does not fill `context` parameters                       |
| `ambiguous-context-argument`                  | the function the call is in declares two `CallSite` parameters        |
| `invalid-context-declaration`                 | a site was declared as a `context` value                              |
| `invalid-assignment` for a callable type      | the type does not declare the site the function needs                 |

## limitations

- like any `context` parameter, a `CallSite` parameter is not filled by a constructor call,
    a decoration, a call that unpacks its arguments, a call of an object with `__call__`, a
    call of a union of functions or an operator. see the
    [limitations of context parameters](context-parameters.md#limitations)
- in a `.py` module, `from ty_extensions import CallSite` type checks and fails to import.
    python code can make a site with `type(site).here()` from one it was given
- in a `.by` module, `CallSite` needs no import. `from ty_extensions import CallSite` works
    at module level only: inside a function, or read as `ty_extensions.CallSite`, it type
    checks and raises `ModuleNotFoundError` at runtime
- `copy.copy(site)` and `copy.deepcopy(site)` return the site itself, and pickling one
    raises `TypeError`
- `by compile` does not compile a function that contains a call receiving a site
