# call sites

a [`context` parameter](context-parameters.md) of type `CallSite` is filled at
each call with the site of that call: an object that stands for the call as it
is written. it says where the call is, so a function can report its caller's
line:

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

each site is a constant the module builds once, as it is imported, and the call
passes it by keyword. nothing is looked up at runtime, so a site costs a
keyword argument

## a site is the call it stands for

a site is also an identity: the same written call is the same site every time
it runs, in a loop or on a second call of the function it is in, and two calls
are two sites. so a site can key state that belongs to the place a call is
written, and `name` says what the call's value is bound to:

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

it is the call as written that counts, not who runs it. a helper that calls
`counter()` has one call, so every caller of the helper shares the one counter,
unless the helper declares a site of its own, which gives each of its callers a
counter of their own (see [nesting](#nesting)):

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

## what a site says

| member                                                 | is                                                                                                    |
| ------------------------------------------------------ | ----------------------------------------------------------------------------------------------------- |
| `file`                                                 | the `.by` file the call is written in, relative to its packaging root, `/`-separated                  |
| `start_line`, `start_column`, `end_line`, `end_column` | the span of the call, numbered as `by check` numbers a diagnostic                                     |
| `name`                                                 | the name the call's value is bound to, or `None` (see [binding names](#binding-names))                |
| `key`                                                  | an integer that stays the same while the file is edited elsewhere (see [durable keys](#durable-keys)) |
| `parent`                                               | the site this one is a child of, or `None` for a call's own site                                      |
| `location`                                             | the outermost site of the chain, the call that was written where the chain started                    |
| `at(child)`                                            | this site's child for the call site `child`, the same object every time                               |
| `CallSite.here()`                                      | a site for the place the frame asking is at (see [python callers](#python-callers))                   |

## nesting

inside a function that declares a `CallSite` parameter of its own, a call is
given that parameter's child for the call rather than the call's own site. a
helper that calls `state` twice gives each of them a site of its own under the
helper's, and calls of the helper from two places give them two different pairs:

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

the function that counts is the nearest one lexically that declares a
`CallSite` parameter, through nested `def`s, lambdas, comprehensions and class
bodies. which one that is follows from how the functions nest, and not from what
the parameter's name means where the call is written: the function binds its
site to a name of its own as it is entered, and its calls read it from there. a
scope between that binds the name (`let site = 1`, `global site`, a `for site in`
or a comprehension's), or the function binding it again or deleting it, leaves
the parent as it is:

```by
def rebinds(sites: list[CallSite], context site: CallSite) -> CallSite:
    for site in sites:
        pass
    return state(0)  # still the child of the site `rebinds` was called with
```

a default is written outside the function it belongs to, so a call in one is
given the child of the site of the function around that function

only a parameter typed `CallSite`, or an alias of it, counts, and only a
parameter typed `CallSite` is filled with a site: one typed `CallSite | None` or
`object` is an ordinary `context` parameter. a function with two `CallSite`
parameters is ambiguous, as two `context` declarations in one scope are, and is
reported with `ambiguous-context-argument`

a child has the place and the name of the call it was made for and a key of its
own, read off its parent's key and that call's, so the two pairs above are told
apart by key as well as by identity

`location` walks the `parent` chain to its root, the call the chain started at,
which is what to report to a person reading the program

## binding names

a site's `name` is read off the syntax and nothing else. a call is named when
it is the whole value one target is bound to:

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

an augmented assignment binds what the operator returns, not the call's value,
and a chained assignment has more than one name for it, so neither names one

## an explicit argument

an argument the call writes is passed as it is, so a site can be saved and
handed on:

```by
let saved = state(0)
state(1, site=saved) === saved  # True
```

a site is never filled from a declaration in scope, and is not one to declare:
`context let s: CallSite = saved` is reported with
`invalid-context-declaration`. a declaration typed wider, `context let s: object = saved`,
is an ordinary one

## calls through a value

a call through a value of a [callable type](callable.md) that declares the
parameter is given its own site, as a call of a function is:

```by
def run(f: (int, context site: CallSite) -> CallSite) -> CallSite:
    return f(1)  # the site of `f(1)`
```

a function with a required `CallSite` parameter is not assignable to a callable
type that leaves it out, which would lose the site:

```by
lost: (int) -> CallSite = state  # error: invalid-assignment
```

a decorator typed with a [parameter specification](generics.md#parameter-specifications)
keeps the parameter, and one written after the pack, `(**P, context site: CallSite) -> R`,
adds it

a [trailing block](trailing-lambdas.md) never takes a `CallSite` parameter, and
`each:` written without parentheses is given the site of `each`

## python callers

python code calling a function that takes a site passes one itself. a site it
was handed can be passed on, and `CallSite.here()` makes one for the place the
frame asking is at, the same object each time it asks from there:

```by
def tracked() -> CallSite:
    return CallSite.here()

tracked() === tracked()  # True
```

its `file` is the frame's file name, its `name` is `None`, and its span is the
frame's position, which python records from 3.11 on, its columns counted in
characters where the file can be read and in bytes where it can't; below 3.11
the columns are 0. under `by run` a `.by` module runs as its `.by`, so the file
is the `.by`'s path and the span is the place in it. a module `by build` wrote
runs as the `.py`, so the file is the `.py`'s path and the span is the place in
the transpiled python. a `.py` module has no import of `CallSite` that both
checks and runs, see [limitations](#limitations)

## durable keys

`key` is a hash of where the call is written within the definition it is
written in, so a key can name state that is saved and read back across edits
that move the call's line. a key is unique within its module; a store that holds
the state of more than one module combines it with `file`

it reads:

- the path of the `def`s and classes around the call, `Form.render`, with `get`
    or `set` added for an accessor block of a property, `Person.age.get`. a
    lambda, a comprehension and a trailing block are a part of the definition
    they are written in
- for any but the first definition of that path in the module, how many come
    before it in the file, so two functions written in the two branches of an
    `if` are told apart
- where the call starts and ends, each as `line:column`: the line counted from
    the line the definition's body starts on, from 0, and the column in characters
    counted from the definition's own, so a character indented as the `def` is is
    column 1

so an edit to another definition, a decorator added to the definition, its
signature written over more lines, the whole definition indented further, into
an `if`, or a change of the file's line endings leaves the key as it was. an
edit inside the definition above the call moves it

a call at module level is counted from the first line of the file, from 0, and
from column 1, so any edit above a module-level call moves its key

the hash is the 64-bit FNV-1a of the path, for a later definition of the path a
NUL and the count, then a NUL, the start, a NUL and the end. `let count = state(0)`
written at module level on line 4, its call at columns 13 to 21, hashes the text `"\x003:13\x003:21"`,
an empty path and lines counted from 0, and is keyed `0xa154989115576f5e`. a
child's key, made by `at`, is the hash of the parent's key, a NUL and the child
call's key, each in decimal

## how other languages do it

| language        | how a function learns its caller's place                | can a caller pass one | does a wrapper forward it                |
| --------------- | ------------------------------------------------------- | --------------------- | ---------------------------------------- |
| swift           | `file: String = #file, line: Int = #line` defaults      | yes                   | by hand, as an argument of its own       |
| c#              | `[CallerLineNumber]` and friends on optional parameters | yes                   | by hand, as an argument of its own       |
| c++             | a `std::source_location::current()` default             | yes                   | by hand, as an argument of its own       |
| rust            | `#[track_caller]`, read with `Location::caller()`       | no                    | only if every function between is marked |
| jetpack compose | a hidden key the compiler passes to a `@Composable`     | through `key(...)`    | yes, the compiler passes it on           |
| basedpython     | a `context site: CallSite` parameter                    | yes, by keyword       | yes, a function with a site passes it on |

a site in basedpython is:

- **a parameter the compiler fills**, so it is in the signature and the type of
    the function, and a callable type that leaves it out is reported rather than
    losing it
- **passed explicitly where a caller wants to**: a `.py` caller has to, and
    passing one site to two calls on purpose makes them one identity
- **forwarded without writing anything**: a function that declares a site
    gives its calls children of it, so a wrapper needs no argument of its own
- **never taken from scope**: a site is not an ambient value, so
    `context let s: CallSite = saved` is reported. a site in a variable reaches
    a call only when it is written as the call's argument

two different calls written in the program share a site only when a site was
passed to both of them explicitly

## when it fails

| what you see                                  | why                                                                         |
| --------------------------------------------- | --------------------------------------------------------------------------- |
| `missing-argument` for `site` in a `.py` file | a python caller passes a site itself, see [python callers](#python-callers) |
| `missing-argument` for `site` at `c()`        | a call of a `__call__` instance, or of a union of functions, fills nothing  |
| `missing-argument` for `site` at `Box()`      | a constructor call does not fill `context` parameters                       |
| `missing-context-argument` above `@deco`      | a decoration writes no argument list to pass a site in                      |
| `ambiguous-context-argument`                  | the function the call is in declares two `CallSite` parameters              |
| `invalid-context-declaration`                 | a site was declared as a `context` value                                    |
| `invalid-assignment` for a callable type      | the type leaves out the site the function needs                             |

## limitations

- a constructor call, `Box()`, and a decoration, `@deco`, do not fill a
    `CallSite` parameter, as they fill no `context` parameter (see the
    [limitations of context parameters](context-parameters.md#limitations))
- a call that unpacks its arguments, `f(*args)`, is not filled, and neither is
    a call of a `__call__` instance, of a union of functions, or an operator's
    dunder, as no `context` parameter is there
- a `.py` module has no import of `CallSite` that both checks and runs:
    `from ty_extensions import CallSite` checks and fails to import. a python
    caller can pass on a site it was handed, or make one with
    `type(site).here()`
- in a `.by` module only a `from ty_extensions import CallSite` written at
    module level is replaced by the runtime's class. one written in a function,
    or `import ty_extensions` read as `ty_extensions.CallSite`, checks and fails
    to import with `ModuleNotFoundError`, as it does for `Character`. the name
    `CallSite` needs no import at all
- `CallSite.here()` gives the place of the python that runs, which is the
    `.by` under `by run` and the transpiled `.py` of a build, see
    [python callers](#python-callers)
- a site is its own copy, `copy.copy(site)` and `copy.deepcopy(site)` give
    back the site itself, and pickling one raises `TypeError`: an unpickled site
    would be another object, with an identity of its own
- `by compile` leaves a function whose calls are given a site to its
    interpreted definition, which is given the site the module binds
