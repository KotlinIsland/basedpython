# local and once parameters

a `local` parameter can be used by the function, but not kept after the call:

```by
def run(local fn: () -> None):
    fn()

def keep(local fn: () -> None) -> () -> None:
    return fn  # error: [escaping-local]
```

a `once` parameter is a callback that the function has to call exactly once:

```by
def with_transaction(once commit: () -> None):
    do_work()
    commit()
```

both are only used by the type checker. `run` transpiles to:

```python
def run(fn: Callable[[], None]):
    fn()
```

they can only be used in `.by` files

## local parameters

these are errors (`escaping-local`):

| use                                           | example                               |
| --------------------------------------------- | ------------------------------------- |
| returning it                                  | `return fn`                           |
| storing it in a global or nonlocal variable   | `global registry` and `registry = fn` |
| storing it on an object                       | `self.callback = fn`                  |
| adding it to a container                      | `handlers.append(fn)`, `return [fn]`  |
| passing it to a parameter that is not `local` | `schedule(fn)`                        |

these are allowed:

- calling it, reading its attributes, indexing it, iterating over it and calling its methods
- assigning it to a local variable
- passing it to another `local` parameter
- copying it with a constructor, such as `list(xs)` or `str(xs)`

```by
def log_each(local items: Iterable[str]): ...

def f(local items: Iterable[str]):
    log_each(items)
```

`*args` and `**kwargs` can be `local` too. it applies to every argument they collect, so an item
of one cannot be kept either:

```by
def run_all(*local callbacks: () -> None):
    for callback in callbacks:
        callback()

def first(*local callbacks: () -> None) -> () -> None:
    return callbacks[0]  # error: [escaping-local]
```

### builtins

these builtin functions have `local` parameters, so a `local` value can be passed to them:
`len`, `sum`, `any`, `all`, `repr`, `ascii`, `hash`, `isinstance` and `issubclass`

other functions of the standard library do not. for example, `print(xs)`, `min(xs)` and
`sorted(xs)` are reported. to call one, pass a copy, such as `sorted(list(xs))`

## once callbacks

| rule                | reported when                                                               |
| ------------------- | --------------------------------------------------------------------------- |
| `once-not-called`   | the function never uses the callback                                        |
| `once-called-twice` | the callback can be called more than once, by two calls or by one in a loop |

calls in separate branches count as one:

```by
def f(once done: () -> None, ready: bool):
    if ready:
        done()
    else:
        done()
```

a call that some paths skip, such as `if ready: done()` without an `else`, is not reported

a `once` parameter is also `local`. it can only be passed to another `once` parameter, because
a `local` parameter does not have to be called:

```by
def keep(once cb: () -> None): cb()
def borrow(local cb: () -> None): cb()

def f(once done: () -> None):
    keep(done)

def g(once done: () -> None):
    borrow(done)  # error: [escaping-local]
```

## borrowed callback arguments

a parameter in a [callable type](callable.md) can also be `local` or `once`. it then applies to
the [trailing lambda](trailing-lambdas.md) block that is passed as the callback:

```by
def use(once fn: (local Resource) -> None):
    fn(Resource())

let result: Resource
use:
    result = it  # error: [escaping-local]

use:
    it.read()
```

the parameter can have a name:

```by
def f(fn: (local resource: Resource) -> None): ...
def g(fn: (once cb: (int) -> None) -> None): ...
```

the name is required when the type does not start with a name, as in `cb` above. `(local)` on
its own is a callable type with one parameter of the type `local`

only a block is checked. an ordinary function can still be passed to `use`

## loop variables in a block

a block that is passed to a `local` or `once` parameter runs before the call returns, so it can
use a loop variable. for any other parameter this is an error, because the block may run after
the loop has moved on:

```by
def schedule(fn: () -> None): ...

for i in range(3):
    schedule:
        print(i)  # error: [escaping-loop-variable]
```

## what is not detected

- a `local` value that is captured by a function that is returned, as in `return lambda: fn()`
- a `local` value that is returned through another variable, as in `y = fn` and `return y`
- a `local` value that is passed to a function whose type is not known
- an argument of a `*local` or `**local` parameter that is kept through a loop variable, as in
    `for fn in fns` and `handlers.append(fn)`, through a copy, as in `return list(fns)`, or passed
    on by unpacking a `**kwargs`, as in `schedule(**fns)`
- how often each callback of a `*once` or `**once` parameter is called. only a parameter that is
    never used is reported
