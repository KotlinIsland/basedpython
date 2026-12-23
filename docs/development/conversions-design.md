# conversions design

design notes for [conversions](../basedpython/features/conversions.md)

## why not plain assignability

a conversion is a *call*, not a subtype relation. if `Celsius` were assignable to
`Fahrenheit`, then `list[Celsius]` would be a `list[Fahrenheit]`, and reading an
element back would hand out a value no one converted. so the relation stays out
of the type lattice entirely, and lives only at the positions where the
transpiler can materialize the call — the same rule
[conformances](../basedpython/features/extensions.md#conformance) are built on:

> a conversion site is any expression that the type checker checks against a
> declared type context

this is one rule over machinery the checker already has, and it is what makes the
inserted call always visible in the output.

## why a discarded return is a conversion and not assignability

kotlin has this feature, and it is worth being precise about what it does. `f(::foo)`
passes an `Int`-returning function to a `() -> Unit` parameter, but the function
type itself is not a subtype:

```kotlin
val g: () -> Int = ::foo
f(g)                          // error: type mismatch
```

the same holds here: `() -> int` is not a `() -> None`. the adapter is a
different object from the callable it wraps, so a relation built on it could not
survive being carried inside a generic:

```by
handlers: list[() -> int] = [...]
callbacks: list[() -> None] = handlers   # error
```

there is nowhere inside the list to write an adapter, and an element read back
out would be a callable nobody wrapped. so the rule lives where the other
conversions live — at sites the transpiler can write the adapter into.

## rejected alternatives

**putting the relation in the lattice.** make `Celsius` assignable to
`Fahrenheit` outright. rejected for the reason at the top: it silently promises
`list[Celsius]` is a `list[Fahrenheit]`, and the element read is unconverted. the
conversion-site rule is the same one implementations already run on, so there is
one concept to learn rather than two.

**deriving `__into__` from `__from__`, as rust does.** rust can, because `Into`
is a blanket impl over `From` and dispatch is static. here `x.__into__()` would
have to find the target at runtime with nothing to find it from. so the two are
independent declarations, and declaring both for one pair is an error rather than
a silent preference.

**a single `__convert__` with the literal case folded in.** one dunder, with the
"is it a literal" question answered by the parameter annotation (`Literal[...]`).
rejected because a `Literal[1] | Literal[2] | ...` annotation cannot say "any
list display", and because the two cases want different overload sets: `__of__`
describes syntax you may write, `__from__` describes types you may hold.

**implicit conversion at every assignment, including plain `x = c` against an
earlier `x: Fahrenheit`.** rejected on the same ground the implementations
feature rejects it: the declared type lives in another statement, and the
transpiler cannot recover the same answer, so the checker would accept code the
lowering leaves unconverted.

**a `converts` clause on the class header** instead of dunders. it reads better,
but it needs parser work, a new AST field, formatter support and a round-trip
story, to express something three method names already express — and a method
body is where the conversion has to live either way.

## implementation plan

1. **ty: `types/conversions.rs`** — one `Route` enum over the four ways a value
    can be repaired (witness, `__from__`, `__of__`, `__into__`), with
    `repair_conversion` as the single entry point every site asks. the dunder
    routes resolve by `try_call_dunder`, so overloads, generics and
    descriptor binding all come from the ordinary call machinery
1. **ty: the literal gate** — a shared `is_literal_expression` used by the
    checker and the transpiler, so the two cannot disagree about what `__of__`
    accepts
1. **ty: validation** — `validate_conversion_dunders`, run from the
    post-inference static-class checks beside
    `validate_implementation_declaration`
1. **ty: rewire the four hooks** — argument (`call/bind.rs`), return
    (`infer/builder/function.rs`), attribute assignment, annotated assignment
    (`diagnostic.rs`) — from `repair_with_implementation` to `repair_conversion`
1. **transpiler bridge** — the existing `implementation_*_conversions` become
    `*_conversions` returning a prefix/suffix pair instead of a witness name
1. **transpiler: forward** — `ImplementationConversionPass` becomes
    `ConversionPass`, emitting the same single template edit per site
1. **tests** — `basedpython_conversions.md` for the checker (including the
    cross-module and ambiguity cases), transform unit tests, and a
    `conversion_runtime.rs` integration test proving the emitted python runs

## open questions

- **comprehensions as literals.** `[f(x) for x in xs]` has the brackets in the
    source too, and excluding it means `xs: Vec3 = [...]` works while the
    comprehension spelling does not. included would make `__of__` fire on
    something whose contents come from another collection, which is the line
    element-wise conversion is drawn on
- **conversions declared in `.py` modules.** the registry gate that keeps this
    off the hot path scans imported modules for the three names; whether a plain
    python class should be able to offer a conversion to basedpython callers is
    a policy question, not a technical one
- **`__from__` on a generic target** (`Wrapper[T].__from__(value: T)`), where the
    specialization has to be solved from the argument rather than read off the
    annotation
- whether a failed assignment should carry a subdiagnostic naming a dunder that
    *nearly* applied, the way implementations point at an out-of-reach witness
