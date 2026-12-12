# upstream sync, dec 2026

open questions left by the merge of astral-sh/ruff 093cb1419f82

## bundled stubs drop their other version branches

### what upstream #30863 does

`a40be96449ab` ("resolve version and platform guards while indexing bundled stubs") makes the
semantic index builder evaluate `sys.version_info` and `sys.platform` guards in a vendored typeshed
stub against the configured python version and platform while it builds the use-def map. the
bindings of a branch the guard rules out are no longer recorded as flowing anywhere: the end of the
module scope holds only the branch the configured target takes. the definitions themselves still
exist, and their ranges read as unreachable

### why `@functools.wraps` hid marks

the pytest support reads a decorator through `marks::module_definitions`, which takes the runtime
view: every binding of the name that may run, whatever the configured version, because the tests run
on whatever interpreter runs them. as a guard against a binding it can't see, it gives up (`None`)
when `unreachable_runtime_definitions` holds a definition of the name that the end-of-scope bindings
don't

`functools.pyi` defines `wraps` in several version branches. before #30863 the end-of-scope bindings
held all of them, so every unreachable definition was also among the bindings and the read
succeeded. after it, at 3.11 the bindings held only the `else` branch, the unreachable set still held
the 3.12 and 3.14 branches, and the read gave up. a function decorated with `@functools.wraps(...)`
then had unreadable marks, so a fixture it carried was unknown and `unknown-fixture` fired

### what the fix does

`unreachable_runtime_definitions` returns nothing for a vendored path. the bundled stubs are taken to
describe the standard library as the checker configures it, with no other branch that may run, so
`module_definitions` reads the configured branch alone

### open question

whether that is the right model. the runtime view exists because the interpreter running the tests
need not be the configured one, and for the standard library that is as true as for user code: a
stdlib name defined differently on another version is now read from the configured version only. the
alternatives are to have the index keep the pruned branches' bindings for the runtime view (undoing
part of what #30863 saves), or to read the stubs' version branches through a separate path that does
not rely on the use-def map. the fix keeps the pre-merge behaviour for every case the tests cover

## a collection display that doesn't fit its annotation

upstream now infers a list, set or dict display that fails against its type context a second time
without that context, so it takes its own type. two fork expectations changed with it. the user
will investigate this later

### `[1]` as a default against `list[T]`

```py
def first_or[T](value: T, fallback: list[T] = [1]) -> list[T]:
    return fallback

reveal_type(first_or(2))
first_or("a")
```

- before (`21dd479d45db`): `[1]` was inferred against `list[T]` as `list[T | int]`. the definition
  was reported, `invalid-parameter-default`: "Default value of type `list[T@first_or | int]` is not
  assignable to annotated parameter type `list[T@first_or]`". the default initialised nothing, so no
  call was checked against it
- after: `[1]` is `list[int]`. the definition is accepted, the default initialises `T` to `int` like
  any other default, `first_or(2)` reveals `list[int]`, and `first_or("a")` is reported at the call,
  `invalid-argument-type`: "Default value of parameter `fallback` of function `first_or` does not fit
  this call: Expected `list[Literal["a"] | int]`, found `list[int]`"

assessment: not less sound. every call that falls back on the default is still checked, and the one
shared list is only ever seen as a `list[int]` by the calls that accept it. it is less eager: a
definition whose default fits only one `T` is no longer flagged where it is written, only where a
call solves `T` to something else, and not at all if no such call exists. the before message also
named a type, `list[T | int]`, that no value can have, while the after message names the default's
real type

### a non-`str`-keyed namespace passed to `type()`

```py
type("Foo", (Base,), {b"attr": 1})
```

- before (`21dd479d45db`): `invalid-argument-type`, "Expected `dict[str, Any]`, found
  `dict[str | bytes, Any]`"
- after: the same diagnostic, "Expected `dict[str, Any]`, found `dict[bytes, int]`", which is what
  upstream already reported at the merge base

assessment: just different, and more precise. both report the same call. the before type was the
display widened with the expected `str` key and `Any` value, which describes neither the
annotation nor the value. the after type is the display's own

## attribute cycles still depend on which attribute is read first

two attributes that feed each other through a display settle on a different answer depending on
which is read first, the same as before the merge. one of them:

```py
class C:
    def __init__(self):
        self.x = [1]
        self.y = self.x

    def stage(self):
        self.y = [self.x]

    def commit(self):
        self.x = self.y
```

- reading `c.x` first: `c.x` is `list[int] | list[Divergent]`, `c.y` is
  `list[int] | list[list[int] | list[Divergent]]`
- reading `c.y` first: both are `list[int] | list[Divergent]`

the same split shows with a `dict` display in place of the list, with a `Box[T]` constructor call,
with `self.x | {"kids": [self.x]}`, and with two layers, `[[self.x]]`. the fix to the nesting
truncation (it now gives up only the depth a round added beyond the round before) stopped the
panics of the swapped form, `self.x = o.y; self.y = [o.x]`, but changes none of these: the swapped
form still reads `c.x` as `list[int] | list[list[int]] | list[Divergent]` when it is read first and
`list[int] | list[Divergent]` when `c.y` is

## a default isn't checked when the function is passed as a callable

a function whose default initialises a type parameter is accepted where a callable type solves that
parameter to something the default isn't, both when it is assigned to a declared callable type and
when it is passed to a callable-typed parameter:

```py
from collections.abc import Callable

def e[T](v: T, xs: list[T] = [1]) -> list[T]:
    return xs

def call3(f: Callable[[str], list[str]]) -> list[str]:
    return f("a")

call3(e)  # accepted, returns `[1]` typed as `list[str]`
```

this held before the merge too, for `def s[T](v: T, x: T = 1) -> T` passed as
`Callable[[str], str]`. the merge makes it reachable with a display default, since `[1]` against
`list[T]` is no longer an error where it is written. it is a known soundness gap the user may want
to fix: the callable's own call solves `T` and never falls back on the default, so the default is
never checked against that solution. documented as a limitation in
`docs/basedpython/features/parameter-defaults.md`, the checker is unchanged

# second sync, astral-sh/ruff 91da9cefa4ea

open questions left by the merge of astral-sh/ruff 91da9cefa4ea (merge base 093cb1419f82)

## `<name>_id = None` on a relation that isn't nullable

upstream #31632 (`95a029b42c57`) types a to-one relation's attname by the target field's setter,
as the fork already did, and asserts `book.author_id = None  # error: [invalid-assignment]` for a
non-null `ForeignKey` to a model with an automatic key, "even though Django lets us reset an
author's automatic primary key to `None`". the fork's `4092001b4098` had made that assignment
accepted on purpose, since django accepts it and the attname takes what the target key takes,
which for an `AutoField` includes `None`

the merge keeps the fork's write model and rewrote upstream's new assertion to `# ok`. it does take
upstream's read model: a non-null relation's attname reads without `None` even where the target
field is nullable, as the column is `NOT NULL` (`review.book_id` is `str`, not `str | None`)

open question: whether a write of `None` to a non-null attname should be reported. it is accepted
by django at assignment and fails at `save()` with an `IntegrityError`, while `book.author = None`
on the same relation is reported, so the two spellings of the same column disagree

## a model form's `Meta` that doesn't inherit the base form's

upstream #31612 (`ae3f8fa0ceeb`) accepts `class Meta:` in a subclass of a `ModelForm` without a
check against the base form's `Meta`, and #31614 (`6b7425e1ce02`) reports `Meta: int = 0` on a model.
the fork reads `Meta` through what the metaclass does with it: `ModelBase` pops it from a concrete
model, so a model's `Meta` overrides nothing, not even an `int`; a form's metaclass keeps it, so it
is an ordinary attribute and a nested class not inheriting the base's is
`incompatible-attribute-override`. the merge keeps the fork's model and rewrote upstream's three
assertions to it

open question: a plain `class Meta:` in a `ModelForm` subclass is everyday django (django's own
`UserCreationForm` subclasses do it), so the fork reports a lot of real code here. nothing reads a
form's `Meta` through the base form's type, so the nominal unsoundness the error points at is never
reached in practice

## the right operand of `x == y or (x := z) is not None` loses its narrowing

```py
def prefer_match(preferred: Choice, expected: Choice, fallback: Choice | None):
    selected = preferred
    if selected == expected or (selected := fallback) is not None:
        reveal_type(selected)  # fork: `Choice | None`, upstream: `Choice`
```

upstream records the comparison's constraint on `selected` even where it narrows nothing, so the
walrus binding of the other path is intersected with `Choice`. the fork gives `Choice | None`
before and after the merge (also for `selected == expected` with both `Choice`), so the narrowing of
an `==` that keeps the whole type is dropped somewhere in the fork's narrowing. upstream's new
`narrow/conditionals/eq.md` assertion is left failing until a lane finds where

## an overload implementation whose overloads have their own type variables

```py
@overload
def collect[V](key: str, value: V) -> list[V]: ...
@overload
def collect[V](key: bytes, value: V) -> list[V]: ...
def collect(key, value):
    return [value]  # invalid-explicit-return
```

the fork infers an unannotated implementation as the union of its overloads: `value: V1 | V2`,
returning `list[V1] | list[V2]`, which `list[V1 | V2]` isn't assignable to. a false positive of the
union model for any invariant container of an overload-local type variable, held before the merge
too. upstream's new tests in `generics/{legacy,pep695}/functions.md` carry the error

## local environment: `by run` can't find homebrew's interpreter

`the_server_runs_a_management_command_of_a_by_project_through_by_run` fails locally: the test
configures `environment.python` as `sys.prefix` of `$PYTHON`, and homebrew's framework prefix has
`bin/python3.13` but no `bin/python3` or `bin/python`, so `PythonEnvironment::interpreter` finds
nothing. not touched by the merge; ci's setup-python has `bin/python3`

## a range-widened int union kept collecting literals past its hull (fixed in the merge)

upstream's new `binary/unions.md` section (#31448) exposed it: once a union passed the literal limit
and widened to a hull `LiteralRange`, later int literals outside the hull were kept beside it, so the
same values gave a different type in a different order (`low | high` was `LiteralRange[0, 25444]`,
`(99 << 8) - high + low` was `LiteralRange[4608, 25444] | Literal[4352, …]`). the union builder now
widens the hull to take every later int literal and range (`widened_int_set`), pinned in
`range_types.md` "The literal limit"

open: upstream's early stop of a literal operation (#31448) only stops once the result is `int`. a
result that is a range is still computed pair by pair, so upstream's motivating case (48⁴ pairs) stays
slow in the fork. stopping early there needs an interval bound on the results not yet computed, which
`IntervalArithmetic` doesn't give for `|`, `^`, `&` or shifts

open, from review (on the pre-merge binary too): a widened range ignores a gap another member covers.
`Union[Literal[-7], Literal[-100], A, B, Intersection[int, Not[LiteralRange[None, 0]]]]`, with `A` and
`B` 4097-value literal sets that widen together, becomes `LiteralRange[-100, 28194] | …`, so passing it
where `… | Literal[-7, -100]` is expected is a false `invalid-argument-type`. a union widened in one
builder is also a single range to the next, so `w if f else 100000` stays
`LiteralRange[0, 25444] | Literal[100000]` rather than one range

## a call's narrowing ignored a walrus later in the call (fixed in the merge)

`is_int(x, (x := "done"))` narrowed the binding the walrus left (to `Never`), as did `isinstance(x, (x
:= int))` and a basedpython guard or assertion call. the fork's `x == y or (x := z) is not None` fix
(`conjunctive` in `evaluate_bool_op`) made it a hole: `isinstance(x, bytes) or is_int(x, (x :=
"done"))` revealed `bytes` and `x.hex()` checked clean. a call now narrows an argument only if no walrus
later in the call rebinds a name it reads (`WalrusAssignments`, shared with comparisons)

## an implicit many-to-many through model reads as `Unknown`

`author.book_set.through` is django's `Book_authors`, made at runtime (`auto_created`), so
`ManyRelatedManager[Book, Unknown]` names no through model. the stubs bound `_Through` by `Model`, so
`Model` (or a class standing for the made model) would be precise; a model decision, affecting the
forward side too (`django.md` asserts `Unknown` on both sides)
