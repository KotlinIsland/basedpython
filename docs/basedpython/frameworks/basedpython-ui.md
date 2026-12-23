# basedpython-ui support

basedpython-ui builds a ui from `@composable` functions. a composable runs again when a
state value it read changes. the type checker reports code that would leave the ui out of
date or lose state

```by
from basedpython_ui import composable, state, Button, Text

@composable
def Counter():
    let count = state(0)
    Text(f"{count.value}")
    Button("+"):
        count.value += 1
```

`Counter` reads `count`, so assigning `count.value` runs `Counter` again

## composition and handlers

code in a composable runs at one of two times:

- the body, and the `once` content blocks in it (`Column:`, `Row:`), run while composing
- a handler block, a lambda, a nested `def` or an effect block runs later, after an event

state read while composing is a dependency of the composable. state read in a handler is
not. writing state is allowed in a handler, and is an error while composing

the `root` of `run_app`, `open_window` or `compose_test` starts a composition, so composables
may be called there. it can be a block, a lambda or a function

## values that can be held in state

assigning a state value updates the ui. changing the inside of a value does not, so state
may only hold values that cannot change:

```by
let items = state([1, 2])            # error: mutable-state-value
let items = state((1, 2))            # ok
let todos = state_list([Todo("a")])  # ok, an observable list of frozen records
```

these values can be held in state:

- numbers, strings, bytes, `None` and other immutable builtins
- enum members, type objects and callables
- a `tuple` or `frozenset` of immutable elements
- a `frozen data class` or `NamedTuple` with immutable fields
- basedpython-ui's own observables

## the diagnostics

| lint                             | severity | what it reports                                                                     |
| -------------------------------- | -------- | ----------------------------------------------------------------------------------- |
| `mutable-state-value`            | error    | a value that can change, held in state                                              |
| `silent-mutation`                | error    | a change inside a value, which does not update the ui                               |
| `state-write-in-composition`     | error    | state written while composing                                                       |
| `unobservable-dependency`        | error    | a composable reading a value whose changes are not tracked                          |
| `composable-outside-composition` | error    | a composable or builder called where nothing is composing                           |
| `content-block-control-flow`     | error    | a `return` in a content block inside another block, which only ends the inner block |
| `conditional-slot`               | warning  | a `state`, `derived` or effect created under a condition                            |
| `unstable-parameter`             | warning  | a composable parameter that cannot be compared between runs                         |

all of them are off under the `ty-compatible` [preset](../configuration.md#the-preset)

### unobservable-dependency

reading a mutable parameter, global or captured variable while composing is an error,
because changing it later does not update the ui:

```by
@composable
def Names(items: list[str]):
    Text(str(len(items)))    # error: unobservable-dependency
```

to fix it, use `state_list` or `state_dict`, pass an immutable value such as a `tuple`, or
read the value in a handler. a value the composable creates itself is not reported

### unstable-parameter

a composable is skipped when its parent runs again and every argument equals the previous
one. a `list`, `dict`, `set` or non-frozen class cannot be compared, so a composable that
takes one always runs again:

```by
@composable
def TodoList(items: list[int]): ...       # warning: unstable-parameter

@composable
def Skippable(items: tuple[int, ...]): ...  # ok
```

a read-only list (`list[out int]`) can be compared, so it is not reported here. reading it
while composing is still an `unobservable-dependency`, because other code can change the
list

### conditional-slot

state created under a condition is lost, and an effect is cancelled, when the condition
becomes false:

```by
@composable
def Profile(show: bool):
    if show:
        let clicks = state(0)   # warning: conditional-slot
```

create the state above the condition to keep it. a `finally` block does not count as a
condition

## writing a component library

the checker treats functions with these decorators specially, including when the decorator
is imported under another name:

- `@composable`: the body is a composition of its own
- `@builder`: the function adds to the composition that calls it, so it can only be called
    while composing

use `@composable` for a component made of other widgets. the body of a `@builder` does not count
as composing, so a widget called in it is reported as `composable-outside-composition`

a builder runs again with the composable that called it. what it reads counts as read by
that composable. a helper that adds nothing to the ui needs neither decorator, and can be
called from anywhere

## a `context` parameter with a content block

no positional parameter may follow a
[`context` parameter](../features/context-parameters.md), except a callback marked `once`
or `local`, which a [trailing block](../features/trailing-lambdas.md) fills:

```by
def Card(title: str, context theme: str, once content: () -> None):
    content()

context theme = "dark"
Card("x"):
    pass
```

any other parameter after a `context` parameter must be a `context` parameter too, or
keyword-only, after a bare `*`

## inlay hints

four inlay hints show what a composable depends on. each has a setting under
`ty.inlayHints`:

| setting                 | what it shows                                               |
| ----------------------- | ----------------------------------------------------------- |
| `inferredReads`         | the state a composable reads, on its `def` line             |
| `derivedDependencies`   | the state a `derived(...)` value depends on                 |
| `parameterStability`    | `unstable` before a parameter that cannot be compared       |
| `inferredInvalidations` | what a state write causes to run again, after the statement |

```by
@composable
def Counter(step: int = 1)⟨ reads count, doubled⟩:
    let count = state(0)
    let unread = state(0)
    let doubled = derived(lambda: count.value * 2)⟨ depends on count⟩
    Text(f"{count.value} {doubled.value}")
    Button("+"):
        count.value += step⟨ invalidates Counter, doubled⟩
    Button("reset", on_click=lambda: count.set(0)⟨ invalidates Counter, doubled⟩)
    Button("skip"):
        unread.set(1)⟨ invalidates nothing⟩
```

the hints may name more than what runs, and never less. `…` marks a part that cannot be
followed, such as a call through a `dynamic` value or an unpacked argument (`Child(*cells)`)

### what `invalidates` names

- each composable that reads the state in its body, in a `once` or `local` block, or
    through a function it calls while composing
- a composable that receives the state as an argument and reads it. a parent that only
    passes it on is not named, because it does not run again
- a composable called with a content block, together with its parent. the two always run
    together, so a write that runs one runs the other
- each `derived` value that reads the state, and everything that reads that value
- the `root` of `run_app`, `compose_test` or `Runtime.set_root`

names appear in declaration order, with those of the current file first. a second name for
the same state, such as `let alias = count`, is followed

`nothing` means that no composition reads the state. the list ends with `…` when other
readers are possible:

- the state is a module-level variable or a parameter
- the composable's last parameter is a callable, so that another file can pass it a content
    block. a `private` composable is not affected
- the state is passed through a `dynamic` value or an unpacked argument
- the written name is not a state variable of the composable, such as a loop variable or a
    subscript

`reads` and `invalidates` differ for a parent that only passes state on. its `reads` hint
includes what its children read, but a write to that state names the child alone

for the exact reason a composable ran, use basedpython-ui's runtime trace: see
[why did this rerender](https://github.com/KotlinIsland/basedpython-ui/blob/master/docs/guide/why-did-this-rerender.md)

## limitations

- `silent-mutation` only reports changes made in the file being checked, not those made by
    other modules or `.py` callers
- a package named `basedpython_ui` in your own project is treated as the framework
