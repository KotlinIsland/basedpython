# integer range types

a type for a set of consecutive `int` values, so that ty can carry what a
program knows about an integer's bounds through iteration, arithmetic and
comparisons

```py
from basedpython_extensions import LiteralRange

for i in range(3, 10):
    reveal_type(i)      # LiteralRange[3, 10]
    reveal_type(i + 1)  # LiteralRange[4, 11]

reveal_type(11 in range(11))  # Literal[False]

def f(x: LiteralRange[0, 100]):
    if x > 9:
        reveal_type(x)  # LiteralRange[10, 100]
```

## the type

`LiteralRange[start, stop]` is the set of exact `int` values `v` with
`start <= v < stop`. the bounds read as `range()`'s own arguments, half-open, so
the elements of `range(3, 10)` are `LiteralRange[3, 10]`

- an end written `None` is open: `LiteralRange[10, None]` is every exact int from 10
    up, `LiteralRange[None, 0]` every negative one
- the values are exact `int`s, as a `Literal[1]` is: an instance of a subclass of
    `int` is not in a range, and neither is `True` or `False`. this matches
    `Literal`, where `Literal[1]` and `Literal[True]` are distinct, disjoint types
- a range is a subtype of `int`, and is accepted where `final int` is
- the bounds are `i64`, like int literals. an open end is unbounded, so
    `LiteralRange[0, None]` also holds the ints past `i64::MAX` that no literal can
    name

there is no step. `range(0, 10, 2)` yields `LiteralRange[0, 9]`, the interval its
elements span. this is sound and loses only the gaps; see [a step](#a-step)
for why it is left out of the first version

### canonical form

the constructor reduces what it is handed, so each set has one spelling where
it can:

- an empty range is `Never`: `LiteralRange[5, 5]`, `LiteralRange[5, 3]`
- a range of one value is that literal: `LiteralRange[5, 6]` is `Literal[5]`
- otherwise it is a range type of at least two values. `LiteralRange[None, None]`,
    every exact int, is a range type too. it is a subtype of `final int` and not
    the same type: `final int` admits any value whose class is `int`, including
    a value typed `int` (see `restriction_admits` in `types/restricted.rs`), so
    it cannot stand for a set of exact values

a union of int literals is *not* rewritten into a range: `Literal[0, 1]` and
`LiteralRange[0, 2]` are the same set written two ways, and the relations below treat
them as equivalent. turning every literal union into a range would change the
display of `Literal[...]` unions everywhere, including in `.py` files

### the special form

`LiteralRange` is a `basedpython_extensions` special form, beside `UnsafeUnion`, and like
`ty_extensions`'s `Not` and `Intersection`. it takes exactly two arguments, each an int literal (a
`-` before it is allowed) or `None`

- `start` must fit in `i64`. `stop` may be one past it, up to `2**63`, so that
    every range has a spelling, including one whose last value is `i64::MAX`.
    `-2**63` reaches the special form as a unary minus on a number past `i64`,
    and is read as `i64::MIN`
- `LiteralRange[None, -2**63]` is non-empty but its last value is below `i64::MIN`,
    so it has no representation and is an `invalid-type-form`
- anything else is an `invalid-type-form`: one argument (`LiteralRange[10]` would read
    as "the value 10"), three arguments, a bool, a float, a name
- an empty range (`LiteralRange[5, 5]`) is an `invalid-type-form` too. it would mean
    `Never`, which has its own spelling, so writing it is a mistake

the arguments are values, as they are in `Literal[...]`, so in a `.by` file the
literal-type promotion must not rewrite `LiteralRange[3, 10]` into
`LiteralRange[Literal[3], Literal[10]]`. `transforms/literal_types.rs` already
exempts `Literal` and `Annotated` this way, and `LiteralRange` joins them. at runtime
the import binds `LiteralRange = _ByLiteralRange`, not the `_TyExtMarker` most other
extension names are bound to: see [the runtime record](#the-runtime-record)

### display

`LiteralRange[3, 10]`, `LiteralRange[10, None]`, `LiteralRange[None, 10]`, the same in `.py` and
`.by` files. a union shows each member: `LiteralRange[0, 5] | Literal[7]`.
promotability is not part of the display, so the union's int members are shown
as the canonical intervals of all their values together, whichever set (see
[unions](#unions)) each value sits in

## representation

a new literal kind, `LiteralValueTypeKind::IntRange(IntRangeType<'db>)`, next to
`Template`, the existing literal kind that holds more than one value. being a
literal value means promotion, the literal flags and the fallback to `int`
apply without a new `Type` variant, whose footprint is around 50 match sites
in 20 files

`IntRangeType` is salsa-interned so `Type` does not grow. it holds
`lower: Option<i64>` and `upper: Option<i64>` as *inclusive* bounds, which is
the natural form for the arithmetic; the half-open form is only the spelling.
the only constructor returns a `Type` and enforces the canonical form above

being a literal kind is not free: code that assumes a literal value is one
value must learn otherwise. every `match` on `LiteralValueTypeKind` gets an
explicit `IntRange` arm, with no wildcard hiding it. the ones known to need
real work:

- `LiteralValueTypeKind::is_disjoint_from` (`literal.rs`), whose last arm is
    `left != right`, and which `relation.rs` sends every literal pair to. a range
    overlaps the int literals inside it and the ranges it intersects
- `splits_literals` (`set_theoretic/builder.rs`), which lets `reduce_literals`
    judge a whole literal group by its first member: a range against the int
    group must split, or adding `LiteralRange[0, 10]` to `Literal[5, 100]` drops `100`
- `comparison_class` / `WideLiteralComparison` (`literal.rs`), which match
    values by key: a range has no single key, so `comparison_class` is `None`
- `HoleShape::of` (`template.rs`), which reads a template hole's class: a
    `LiteralRange[0, 10]` hole must not be shape `Int`, or `f"{int}"` is a subtype of
    `f"{LiteralRange[0, 10]}"`. a range hole has its own shape carrying the bounds:
    a range shape is contained in the `Int` shape and in a wider range shape,
    never the reverse, and a string matches it when it is the decimal spelling of
    an int inside the bounds. its `regex()` is `None`, as for a hole no regex can
    test, so a checked cast to `f"v{LiteralRange[0, 10]}"` is not given the `Int` regex
    that would accept `"v50"`
- `literal_members` (`soundness.rs`), the runtime target for checked casts and
    soundness checks, which otherwise falls back to `isinstance(v, int)`: a range
    target is `type(v) is int and lo <= v <= hi`, with an open end left out
- `ide_support::folds_to_a_literal`, which lists the one-value kinds by name:
    `IntRange` stays off the list, so a range is never read as proof that an
    expression was evaluated

### promotion

a range carries `LiteralFlags::PROMOTABLE` exactly where an int literal would,
and promotes to `int` wherever an int literal promotes. without this,
`[i for i in range(10)]` would infer `list[LiteralRange[0, 10]]`, and appending `-1`
to it would be an error

## relations

with the other literal arms in `relation.rs`:

- range ≤ range: containment of the intervals
- literal int ≤ range: the value lies inside
- range ≤ literal int: never
- range ≤ `final int`, `int`, `object`, a protocol `int` satisfies: through the
    `int` fallback and exactness, as for an int literal
- range ≤ union: take the union's int literal and range members, and remove
    them from the range (interval subtraction, at most one piece per member, so
    this is a sweep over the members sorted by lower bound). if nothing is left
    the range is covered. otherwise each remaining piece is checked against the
    union's other members through the ordinary union arm, so a type variable, an
    `int` or a protocol in the union still gets its say. this is what makes
    `LiteralRange[0, 2]` and `Literal[0, 1]` equivalent, and
    `LiteralRange[0, 10] ≤ LiteralRange[0, 5] | LiteralRange[5, 10]`
- disjointness: a range is disjoint from an int literal outside it, from a
    range it does not overlap, from every bool literal, and from any class `int`
    is disjoint from
- equivalence is redundancy both ways, as for every other type, so it follows
    from the rules above
- `Redundancy { pure: false }` compares promotability as it does for literals:
    a member is redundant with another only when their promotability allows it

## unions

the union builder's `UnionElement::IntLiterals` group becomes the int set
element: the literals it holds today plus ranges, kept as a set of disjoint,
non-adjacent intervals, each with its promotability. the rules are pure
arithmetic, so they hold during cycle recovery, which skips relation queries:

the element keeps two interval sets, the unpromotable values and the
promotable ones, and these rules apply within each set:

- a literal or range inside another member of the same set is dropped
- members that overlap or touch merge: `LiteralRange[0, 5] | LiteralRange[5, 9]` is
    `LiteralRange[0, 9]`, `LiteralRange[0, 5] | Literal[5]` is `LiteralRange[0, 6]`
- two literals do not merge with each other, only with a range: `Literal[0, 1]`
    stays as written

across the two sets, promotability follows `Redundancy { pure: false }` and
today's literal group, where a promotable value that is also unpromotable is
unpromotable: every value the unpromotable set holds is cut out of the
promotable set, and an unpromotable value is never dropped into a promotable
member. so an unpromotable `Literal[3]` next to a promotable `LiteralRange[0, 10]`
gives an unpromotable `Literal[3]` and a promotable `LiteralRange[0, 3] | LiteralRange[4, 10]`, and promoting the union still gives `int`

- below the literal limit the members are a function of the set of values and
    flags added, not of the order they came in, because each set is canonical
    and the cut is applied when the members are read, never to the stored
    promotable set (cutting it on every addition would depend on the order:
    a promotable range added after the unpromotable values it overlaps would
    lose the values that later join it). at the limit, which members are
    present decides the hull, as it decides today which literals widen
- `int` absorbs the whole element, as it absorbs int literals today, and so
    does `final int`
- two intersections with the same positive part whose negative parts differ
    only in their int sets join into one, negating the overlap of those sets:
    `int & ~LiteralRange[None, 10] | int & ~LiteralRange[10, None]` is `int`. this is how the
    two branches of an ordering narrowing of `int` join back up when the
    narrowing formula itself does not reduce (a branch holding a call keeps a
    reachability atom)

the literal limits count the element's members, and where today the group
widens to `int`, it widens to its hull, the one range spanning every member.
that is a subset of `int` holding every value the group held, so it is sound,
and loop widening (below) takes it from there. the hull is promotable only when
no member is unpromotable, so every member is redundant with it under
`Redundancy { pure: false }`

## intersections and negation

- range & range: the overlap, through the constructor (possibly a literal or
    `Never`)
- range & literal int: the literal if it lies inside, else `Never`
- range & `int`, range & `final int`: the range
- range & bool literal: `Never`
- range & `~literal`, range & `~range`: the range with that part cut out, at
    most two pieces, each through the constructor
- literal & `~range`: the literal or `Never`
- range & `AlwaysTruthy`: the range without 0; range & `AlwaysFalsy`:
    `Literal[0]` or `Never`
- `int & ~range` stays as written: it is the exact ints outside the range plus
    every instance of a subclass, and no range speaks about the subclass
    instances

### truthiness

a range is always truthy when 0 is outside it, else ambiguous

## operations

an operand here is an int literal, a bool literal (as its int value, as the
literal folds already do), or a range. an operation with at least one range
operand folds as below; every other operation on a range goes through its `int`
fallback, as it does today

the arithmetic folds sit with the int literal folds in `literal_binary_op` /
`literal_unary_op` (`infer/builder/binary_expressions.rs`). the comparison
folds sit both in `infer_binary_type_comparison_inner` and in
`fold_literal_rich_comparison` (`infer/comparisons.rs`), the second copy that
type expressions use. so they apply in value expressions and, through
[symbolic type ops](../basedpython/features/symbolic-type-ops.md), in type expressions too:
`x: LiteralRange[0, 10] + 1` is `LiteralRange[1, 11]`

### arithmetic

each result is computed on the interval's ends. an end that overflows `i64`
becomes open, which is sound because the true value is past anything `i64` can
bound. an open end is ±∞, with the limits these rules state

- `+`, `-`: end-wise
- `*`: the smallest and largest of the four end products, with `0 × ±∞ = 0`
- `//` by a divisor that excludes 0: the floor-divided ends, computed
    separately for the divisor's negative and positive parts and joined. dividing
    a finite `x` by `+∞` is `0` for `x >= 0` and `-1` for `x < 0`; by `-∞` it is
    `-1` for `x > 0` and `0` for `x <= 0`. a divisor that may be 0 gives `int`,
    as `x // 0` does on literals
- `%` by a divisor that excludes 0: python's result has the divisor's sign and
    is smaller in magnitude. for a positive divisor whose largest value is `m`,
    the result is `LiteralRange[0, m]`; if the divisor is one literal `m` and the
    dividend lies inside one period `[k*m, (k+1)*m)`, the result is the dividend
    shifted down by `k*m`. a negative divisor mirrors this. a divisor that may be
    0 gives `int`
- unary `-`, `+`, `~` (`~x == -x - 1`): end-wise, swapping the ends where the
    operation reverses order
- `**`, the bitwise operators and the shifts: not folded in the first version

### comparisons

`<`, `<=`, `>`, `>=`, `==`, `!=` between these operands give `Literal[True]`
when every pair of values compares true, `Literal[False]` when none does, else
`bool`. a bool operand counts as its value, so `LiteralRange[0, 5] == True` is
`bool`. a comparison with anything else (a float literal, `int`) keeps today's
dunder dispatch

## `range` objects

`range(...)` already infers `KnownInstanceType::Range { is_non_empty }`, used
for reachability, and only when every argument is a literal. it is replaced by
a payload carrying what the call knew about each argument:

- `start`, `stop` and `step`: each an int set (the int literals, bool literals
    and ranges of the argument's type) or unknown. `range(n)` has `start`
    `Literal[0]` and `step` `Literal[1]`. `step` never holds 0: a call with a
    step of 0 raises, so the values a successful call can have excluded it

non-emptiness is computed from the payload and is three-valued (empty,
non-empty, unknown); the reachability use reads the first two exactly as it
does today, and maps unknown to ambiguous, as it does a plain `range`. the
instance is built for every `range(...)` call that binds, with positional
arguments only and no starred argument, and whose step is not the literal 0, so
`range(x)` with `x: int` is a range instance with an unknown `stop`. any other
call is a plain `range`, as today

an instance whose argument set is empty (`Never`) is itself `Never`, as a
template with a `Never` hole is: no call produced it. so replacing an argument
set by `Never` makes the instance smaller, never larger, which loop widening
relies on

range instances, and `RangeContains` bound methods, get relation arms of their
own, ahead of the generic arm that calls two different known instances or
known bound methods disjoint whenever they are not equal. with payloads, two
different instances can describe the same `range` object
(`r2 = r1 if c else range(5)`), so the generic arm would fold `r1 is r2` to
`Literal[False]`:

- subtyping: every argument set of the source is contained in the target's
    matching set. an instance is a subtype of `range`, as today
- an unknown argument set holds every value: it overlaps every set and is
    contained in no known one
- disjointness: some pair of matching argument sets is disjoint. otherwise they
    overlap
- equivalence follows from subtyping both ways

non-emptiness needs no clause of its own in either rule. it is read from the
argument sets, so every range a source with contained sets stands for is one
the target stands for, empty or not. an instance known empty and one known
non-empty share no choice of arguments, and since each argument is chosen
from its own set, some pair of their argument sets is disjoint

when two range instances meet in a union, they merge into one whose argument
sets are the joins of theirs. a merged instance describes a superset of each
range, so iteration, `in` and `len` stay sound, and the argument sets are int
sets that loop widening reaches. this replaces the builder's current rule,
which merges only an empty and a non-empty instance

from the payload the type answers three questions exactly:

- **iteration**: the values some choice of the arguments can yield. a positive
    step yields values in `[start, stop - 1]`, a negative one in
    `[stop + 1, start]`; the element type is the hull of these over every
    allowed `start`, `stop` and step sign. so for a positive step it is
    `LiteralRange[min(start), max(stop))`, for a negative step
    `LiteralRange[min(stop) + 1, max(start) + 1)`, and for a step of either sign the
    hull of both. an unknown argument opens only the end it bounds, since a
    range iterator yields exact ints whatever its arguments were:
    `range(len(xs))` iterates as `LiteralRange[0, None]`. a range known to be empty
    iterates as `Never`. the hook is a new `KnownInstance` arm in `try_iterate`
    (`types/iteration.rs`)
- **`in`**: `x in r` with an int literal, bool literal or range `x` is
    `Literal[True]` if `x` is in every range the payload allows, `Literal[False]`
    if it is in none, else `bool`. when `start` and `step` are literals this
    includes the step: `3 in range(0, 10, 2)` is `Literal[False]`. any other `x`
    goes through
    `range.__contains__` as today. the hook is a known bound method,
    `KnownBoundMethodType::RangeContains`, produced by member lookup on the
    instance as `str.startswith` is, so `in` goes through the existing
    `__contains__` path in `infer_membership_test_comparison`
- **`len`**: the interval of possible lengths, a literal when there is one. a
    literal is given only for a length below `2**31`, the smallest
    `sys.maxsize` of any platform, so the fold never names a value whose `len`
    raises `OverflowError`

CPython's `range.__contains__` answers by arithmetic only for an exact `int`
or `bool`, and compares against each element with `==` for anything else, so
`1.0 in range(3)` is `True`. the fold covers only exact ints and bools

## narrowing

### ordering comparisons

`x < y`, `x <= y`, `x > y`, `x >= y` narrow `x` (and `y`, symmetrically), when
the other side's type is an int literal, bool literal or range. against a set
rather than one value, a branch keeps what is true for *some* value of it: in
`x > y`, the true branch has `x > min(y)` and the false branch `x <= max(y)`.
call the values a branch admits its *allowed* set, an interval; its
complement is the *excluded* set

each member of `x`'s type narrows on its own:

- an int literal or range is exact, and becomes its intersection with the
    allowed set
- a bool literal is kept when its value is allowed and dropped otherwise:
    `x: bool` under `x > 0` is `Literal[True]`
- `int`, `final int`, or a type variable bound or constrained to `int`, may
    hold a value that is not an exact int: an instance of a subclass, which may
    override the comparison, or `True`, or an `IntEnum` member (`final int`
    admits a value typed `int`). it becomes its intersection with the negated
    excluded set: `x: int` under `x > 9` is `int & ~LiteralRange[None, 10]`. this is
    sound whatever the subclass does, and it is the same in both branches, so
    the join after the `if` is `int` again
- any other member is left alone

today `evaluate_expr_compare_op` returns `None` for these operators
(`narrow.rs`), apart from the `len(x) < N` case. chained comparisons need
nothing new: `0 <= x < 10` narrows by both comparisons

### equality

`==`, `!=` and `in` narrow through `types/equality.rs`, and that is where
ranges join in:

- `known_literal_equality` gains range arms: a range against an int literal,
    bool literal or range compares by value overlap (true when both sides are one
    shared value, false when they share none, else unknown), and against a float
    or complex literal is unknown
- `builtin_literals_equal_to` of a range is the range plus the bool literals
    whose value it holds, as for an int literal today
- `is_builtin_literal_type` includes ranges
- the branch where an equality is false excludes the values equal to the right
    side, in `builtin_literal_constraint`, `equality_exclusion_constraint` and
    `compare_literal_to_other`. that is only right when the right side is one
    value, so these produce a negative constraint only from a literal that
    `holds_one_value()`. a range gives none: in the else branch of `x == y` with
    `y: LiteralRange[0, 10]`, `x` may still be 3, when `y` was 5. the same holds for
    `not in`

so `x == 3` with `x: LiteralRange[0, 10]` narrows to `Literal[3]`, and `x != 3` to
`LiteralRange[0, 3] | LiteralRange[4, 10]`

### `in range(...)`

`containment_behavior` (`narrow/containment.rs`) gains an arm for the range
instance, giving its iteration type as the elements. membership then narrows
through equality with those elements, as it does for every container, so
`x: bool` under `x in range(2)` keeps both bools, and `x: LiteralRange[0, 100]` under
`x in range(11)` is `LiteralRange[0, 11]`. the `int` member follows the equality
rules, as it does for `x in (1, 2)` today

## loops

a loop that grows an int must still reach a fixed point. a range is one union
member that can grow without bound (`LiteralRange[0, 3]`, `LiteralRange[0, 4]`, …), so no
member-counting limit ever stops it, and it can sit anywhere in a type: nested
in a tuple, in a range instance's arguments

the rule, in `Type::cycle_normalized`: after the first `TAINTED_CYCLES`
iterations, where ty already joins each iteration with the previous one to
force monotonic growth, the joined type's ranges are compared with the previous
iteration's type. it runs right after `widen_growing_tuples`, before
`without_growing_tuple_lengths`, `without_growing_self_nesting` and the
recursive normaliser, for the reason given there: the normaliser must see the
widened type

a range end is *stable* if a range of the previous type has that same end on
that side. an int literal of the previous type counts as a range of one value,
but only for a range that holds no range of the previous type, as one formed
out of literals at the union limit does: `i = 0; while c: i += 1` gives
`Literal[0, 1, 2, 3, 4]`, then `LiteralRange[0, 6]`, whose lower end 0 stays. a range
that holds a previous range grew out of it, and only previous range ends keep
its ends: otherwise a loop that puts a new literal just past a range every round
(`LiteralRange[None, 8] | Literal[9]`, then `LiteralRange[None, 10] | Literal[11]`, ...)
would keep that range's end alive with a literal that was itself new. what is
done with a range that has an unstable end depends on where it sits, since
widening must make the whole type larger:

- in a covariant position (a union member, a positive intersection part, a
    range instance's argument sets, a template hole, a covariant type argument),
    each unstable end opens. this is the standard widening operator for
    intervals
- in a contravariant position (under a negation, a callable's parameter, a
    contravariant type argument), opening an end would make the type smaller.
    the range is replaced by `Never` there, which makes the enclosing type
    larger: `int & ~LiteralRange[i, None]` becomes `int`
- in an invariant position, the type argument holding the range is replaced in
    the same pass by the marked `Unknown` that `widen_growing_inference` uses, so
    a growing `Box[LiteralRange[0, k]]` stops in one round rather than waiting for that
    widening's own depth or width triggers

position composes along the path from the root: a range under a negation
inside a callable's parameter is in a covariant position and opens. the
widening is a `TypeMapping` whose `flip()` swaps opening an end with replacing
by `Never`, so `apply_type_mapping` carries it through negation, contravariant
type arguments and parameters as it already flips other mappings. the range
instance arm of `apply_type_mapping` (`known_instance.rs`), which returns the
instance unchanged for every mapping but promotion, maps the payload's
argument sets. it terminates: after widening, a range that grew out of a previous
range has only closed ends that previous ranges had, so the set of closed range
ends never grows, a range formed from literals alone is bounded with them by the
union limit, and nested structure by the existing width and depth limits

- an end that stays put (`for i in range(3)` inside the loop) is kept
- before `TAINTED_CYCLES`, previous iterations are still incomplete and are
    not compared, so `x = 0; while c: for i in range(3): x = i` keeps
    `LiteralRange[0, 3]` (the `Literal[0]` lies inside it)

literals are not touched by it, so a loop that toggles `i = 1 - i` still
infers `Literal[0, 1]`. a counting loop

```py
i = 0
while cond():
    i += 1
reveal_type(i)  # LiteralRange[0, None]
```

grows literals until the union limit, which now widens to the hull
`LiteralRange[0, 5]`. its lower end, 0, is a literal in the previous type and stays;
its upper end is not and opens: `LiteralRange[0, None]`, where it inferred `int`. widening has no
narrowing pass after it, so `while i < 10: i += 1` ends with `LiteralRange[10, None]`,
not `Literal[10]`. and a loop cycling through more values than the union limit,
like `i = (i + 1) % 6`, reaches the hull before every value has appeared, so
its upper end is unstable and opens. the intermediate `i + 1` is widened on its
own too, and its lower end moves between rounds, so the result is
`LiteralRange[None, None]`, not `LiteralRange[0, 6]`: sound, with both bounds lost

## scope across `.py` and `.by`

nothing here depends on the file kind. ranges are sound everywhere, and the
fork's practice is to keep the more accurate model when it diverges from
upstream. visible changes in `.py` code: `for` over `range(...)` reveals a
range rather than `int`, a counting loop reveals `LiteralRange[0, None]`, and ordering
comparisons narrow. existing mdtests that reveal those types will be updated

## other consumers

- **reified type arguments**: a type parameter solved to a range records the
    range itself, `_by_int_range(start, stop)`. see
    [the runtime record](#the-runtime-record)
- **checked casts and soundness checks**: the range target above
- **transpiler**: the `literal_types.rs` exemption, the `_ByLiteralRange`
    binding, and the reverse transform below
- **formatter, linter, semantic tokens**: no new syntax, nothing to do
- **inlay hints**: `for i in range(3)` shows `LiteralRange[0, 3]`, through the existing
    type display
- **docs**: a feature page, `features/range-types.md`, linked from the features
    index and the nav

### the runtime record

a range has one runtime object, the class `_by_int_range(start, stop)` makes, with
`None` for an open end. the same range is the same object, so `A[LiteralRange[0, 3]]`
is one alias wherever it is made. the class's metaclass answers `isinstance` with
`type(v) is int` and the two comparisons, so a `bool` or an instance of an `int`
subclass is not in it, as it is not to the checker. that one object is:

- the target of a soundness check or a checked cast of a value declared as a range
- the record of a type argument solved to a range. `spell_type` writes a range as
    `_by_int_range(start, stop)`, where it writes `_by_lit(value)` for an int literal,
    so with `r() -> LiteralRange[0, 3]`, `A(r())` builds `A[_by_int_range(0, 3)](...)`,
    and a test or a cast against `A[LiteralRange[0, 3]]` refuses a value recording
    `A[int]`. the checker relies on that when it narrows to the specialization and
    folds `x.v is LiteralRange[0, 3]`
- the value of a written `LiteralRange[start, stop]`, which the
    `basedpython-extensions` distribution defines. its subscript returns the range,
    or `Literal[start]` for a range of one value, which the checker reads as that
    literal. the distribution's ranges are not the runtime's own, so the runtime
    tells a range by its `__by_int_range__` marker and its `start` and `stop`. `get_type_hints` reads an annotation as the range it names, a string
    annotation included, and a type argument written as a range records it

the relation the runtime asks of type arguments (`_by_is_sub`, under
`_parametric_is`) is the checker's: a range is under a range holding its ends,
under whatever an exact int is under, and under a union whose ranges and int
literals cover it between them. an int literal is under a range holding its value,
and `True` is under none. so a covariant `A[LiteralRange[0, 10]]` accepts a value
recording `A[LiteralRange[2, 5]]` or `A[1]`, and refuses `A[LiteralRange[0, 99]]`,
`A[int]` and `A[True]`, and an invariant one treats `LiteralRange[0, 2]` and
`Literal[0, 1]` as the same argument

a class pickles as a name its module holds, which a range is not, so a value
recording one would not pickle. the runtime registers a `copyreg` reducer for the
metaclass that pickles a range as the call that makes it: pickle consults
`copyreg` before it pickles an instance of a metaclass by name

the reverse transform turns `_by_int_range(start, stop)` in a type position, a type
argument or the right side of a type test, back into `LiteralRange[start, stop]`,
and `X = _ByLiteralRange` back into `from basedpython_extensions import LiteralRange as X`.
a module that binds no such name, and nothing else called `LiteralRange`, is given
the import. as a value, in a soundness check, the call stays

the native backend declines a check against a range, as it declines every check
it has no lowering for

## later

### a step

`LiteralRange[start, stop, step]` would keep the gaps of `range(0, 10, 2)`. it stays
out of the first version because a step does not stay within interval
arithmetic: intersecting two stepped ranges needs the chinese remainder
theorem, a union of stepped ranges (evens with odds) can be one range, and
checking that a range is covered by ranges of different steps has no
sweep-line answer. the special form rejects a third argument, which leaves
room to add it

### more producers

`len(x)` as `LiteralRange[0, None]`, `int(...)` as `LiteralRange[None, None]` (it returns an
exact int), `enumerate`'s index, `abs`, the bitwise operators
with a non-negative mask, and `LiteralRange[0, N]` with a type parameter `N` (through
`Type::Deferred`)

### strings and floats

ordered, but infinite between any two bounds: `"a"` to `"b"` holds every string
starting with `"a"`. they need open-or-closed ends, and floats bring `nan`,
which fails every comparison
