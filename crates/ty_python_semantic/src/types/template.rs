//! basedpython template literal types — an f-string written in a type position.
//!
//! ```by
//! path: f"/{str}"
//! version: f"v{int}.{int}"
//! ```
//!
//! a template type is the set of strings its pattern can produce: the fixed text
//! spelled between the holes, with each hole standing for `str(x)` over the
//! values of the hole's own type. `Literal["/home"]` inhabits `f"/{str}"`;
//! `Literal["home"]` does not.
//!
//! the constructor normalizes, so the variant only ever exists in a form that
//! nothing else can already spell:
//!
//! - a hole spelled as a type alias is the type that alias stands for
//! - a hole whose type renders to one string is folded into the text, so a
//!   template with no holes left is a plain string literal
//! - a union hole distributes, so `f"{Literal[1, 2]}"` is `Literal["1", "2"]`
//! - a lone hole that is itself a set of strings is that type, so `f"{str}"` is
//!   `str`
//!
//! a pattern written in a type expression is a declared type and never widens.
//! one inferred from an f-string *value* is promotable, exactly as a string
//! literal inferred from `"abc"` is: it keeps its precision where the precision
//! is readable and widens to `str` where a `str` is what the context can hold —
//! an element of a mutable list, say, which is invariant in it.
//!
//! two questions are asked of a template, and both are answered structurally:
//! whether a concrete string inhabits it ([`TemplateLiteralType::matches_str`])
//! and whether one template's strings are all contained in another's
//! ([`TemplateLiteralType::contains`]). containment is a sufficient test, not a
//! decision procedure — a template pair it cannot align is reported unrelated
//! rather than guessed at.

use compact_str::CompactString;
use ruff_python_ast::{self as ast, helpers::is_dotted_name};
use ruff_text_size::TextRange;
use rustc_hash::FxHashSet;

use crate::Db;
use crate::types::character::is_single_grapheme;
use crate::types::int_range::IntInterval;
use crate::types::{KnownClass, ProgramEnvironment, Type, UnionType};

/// how many templates one pattern may distribute into before the union holes
/// are left standing instead. a hole left standing is read as "any string",
/// which is wider than the union it came from — the alternative is a type
/// expression that quietly builds tens of thousands of arms
const DISTRIBUTION_LIMIT: usize = 256;

/// how long a string may be before [`TemplateLiteralType::matches_str`] stops
/// looking. the matcher is quadratic in the string length, and a literal longer
/// than this is not something a pattern was written to describe
const MATCH_LENGTH_LIMIT: usize = 4096;

/// whether a pattern widens to `str` where the context cannot hold the pattern.
///
/// a pattern written in a type expression is declared and never widens; one
/// inferred from an f-string value widens exactly where a string literal would
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Promotable {
    /// inferred from a value
    Yes,
    /// written in a type expression
    No,
}

impl Promotable {
    const fn is_yes(self) -> bool {
        matches!(self, Self::Yes)
    }
}

/// one piece of a template pattern.
#[derive(Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum TemplatePart<'db> {
    /// fixed text, spelled literally in the pattern
    Text(CompactString),
    /// a hole, standing for `str(x)` over the values of this type
    Hole(Type<'db>),
}

/// what strings a hole can stand for. derived from the hole's type; a type the
/// reading does not model is [`HoleShape::Anything`], which never rejects
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum HoleShape {
    /// any string at all
    Anything,
    /// the decimal rendering of an `int` — what `str(int)` actually produces,
    /// so no leading zeros and no leading `+`
    Int,
    /// exactly one extended grapheme cluster (`Character`)
    Grapheme,
    /// the decimal rendering of an `int` inside a range, `LiteralRange[0, 10]`
    Range(IntInterval),
}

impl HoleShape {
    pub(crate) fn of<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, hole: Type<'db>) -> Self {
        if let Type::LiteralValue(literal) = hole
            && let Some(range) = literal.as_int_range()
        {
            let interval = range.interval(db);
            // a range open at both ends holds every exact int, so its hole stands for the same
            // strings as an `int` hole, and is given that shape for the two to compare equal
            return if interval.lower().is_none() && interval.upper().is_none() {
                Self::Int
            } else {
                Self::Range(interval)
            };
        }
        let Some(class) = hole.nominal_class(db, env) else {
            return Self::Anything;
        };
        if class.is_known(db, KnownClass::Int) {
            Self::Int
        } else if class.is_known(db, KnownClass::Character) {
            Self::Grapheme
        } else {
            Self::Anything
        }
    }

    /// whether `value` is a string this shape can stand for
    fn admits(self, value: &str) -> bool {
        match self {
            Self::Anything => true,
            Self::Int => is_int_rendering(value),
            Self::Grapheme => is_single_grapheme(value),
            Self::Range(interval) => is_int_rendering_in(interval, value),
        }
    }

    /// whether every string `other` stands for is also one `self` stands for
    fn contains(self, other: Self) -> bool {
        match (self, other) {
            (Self::Anything, _) | (Self::Int, Self::Range(_)) => true,
            (Self::Range(outer), Self::Range(inner)) => outer.contains(inner),
            _ => self == other,
        }
    }

    /// whether the empty string is one of this shape's strings
    fn admits_empty(self) -> bool {
        self == Self::Anything
    }

    /// the regular expression matching exactly this shape's strings, or `None`
    /// when it has no spelling python's `re` can evaluate.
    ///
    /// A grapheme is a cluster of code points rather than one, and `re` has no
    /// way to say that, so a pattern with a grapheme hole has no runtime test —
    /// which is why the type test rejects one rather than approximating it
    pub(crate) fn regex(self) -> Option<&'static str> {
        match self {
            Self::Anything => Some("(?s:.*)"),
            // exactly the renderings `is_int_rendering` accepts — `str(-0)` is
            // `"0"`, so the sign belongs to the non-zero alternative alone
            Self::Int => Some("(?:0|-?[1-9][0-9]*)"),
            // a regular expression can bound the digits of an int only by spelling out every
            // number in between, so a range hole has no test
            Self::Grapheme | Self::Range(_) => None,
        }
    }
}

/// whether `value` is what `str()` produces for an `int` inside `interval`
fn is_int_rendering_in(interval: IntInterval, value: &str) -> bool {
    if !is_int_rendering(value) {
        return false;
    }
    match value.parse::<i64>() {
        Ok(parsed) => interval.contains_value(parsed),
        // past `i64` only an open end reaches
        Err(_) if value.starts_with('-') => interval.lower().is_none(),
        Err(_) => interval.upper().is_none(),
    }
}

/// whether `value` is what `str()` produces for some `int`
fn is_int_rendering(value: &str) -> bool {
    let digits = value.strip_prefix('-').unwrap_or(value);
    match digits.as_bytes() {
        [] => false,
        // `str(0)` is the only rendering with a leading zero, and `str(-0)` is `"0"`
        [b'0'] => value.as_bytes()[0] != b'-',
        [b'0', ..] => false,
        _ => digits.bytes().all(|byte| byte.is_ascii_digit()),
    }
}

#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub(crate) struct TemplateLiteralType<'db> {
    /// the pattern, alternating however the source spelled it. the constructor
    /// guarantees at least one [`TemplatePart::Hole`], no empty and no adjacent
    /// [`TemplatePart::Text`]
    #[returns(deref)]
    pub(crate) parts: Box<[TemplatePart<'db>]>,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for TemplateLiteralType<'_> {}

impl<'db> TemplateLiteralType<'db> {
    /// build the type a pattern denotes, normalizing it first. the result is a
    /// template only when nothing simpler says the same thing
    pub(crate) fn from_parts(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        parts: Vec<TemplatePart<'db>>,
        promotable: Promotable,
    ) -> Type<'db> {
        // normalization reads a hole's own shape — whether it is a union to
        // distribute, whether it renders to one string — and a type alias
        // answers none of those questions for the type it stands for
        let parts: Vec<TemplatePart<'db>> = parts
            .into_iter()
            .map(|part| match part {
                TemplatePart::Hole(hole) => TemplatePart::Hole(resolved_hole(db, env, hole)),
                text @ TemplatePart::Text(_) => text,
            })
            .collect();

        if parts
            .iter()
            .any(|part| matches!(part, TemplatePart::Hole(Type::Never)))
        {
            return Type::Never;
        }

        let alternatives = distribute(db, env, &parts);
        let arms: Vec<Type<'db>> = alternatives
            .into_iter()
            .map(|alternative| Self::from_folded_parts(db, env, alternative, promotable))
            .collect();

        UnionType::from_elements(db, env, arms)
    }

    /// build the type one distribution branch denotes. every hole here is
    /// already a single type rather than a union
    fn from_folded_parts(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        parts: Vec<TemplatePart<'db>>,
        promotable: Promotable,
    ) -> Type<'db> {
        // a hole that is itself a pattern is that pattern spliced in: the string
        // it stands for is built the same way, one level down. this waits until
        // after distribution, because a hole is only ever a single pattern once
        // the union it may have been written as has been split into branches
        let parts: Vec<TemplatePart<'db>> = parts
            .into_iter()
            .flat_map(|part| match part {
                TemplatePart::Hole(Type::LiteralValue(literal))
                    if let Some(nested) = literal.as_template() =>
                {
                    nested.parts(db).to_vec()
                }
                other => vec![other],
            })
            .collect();

        let mut folded: Vec<TemplatePart<'db>> = Vec::with_capacity(parts.len());
        for part in parts {
            let part = match part {
                TemplatePart::Text(text) => TemplatePart::Text(text),
                TemplatePart::Hole(hole) => match rendered_text(db, env, hole) {
                    Some(text) => TemplatePart::Text(text),
                    None => TemplatePart::Hole(hole),
                },
            };
            match (&part, folded.last_mut()) {
                (TemplatePart::Text(text), Some(TemplatePart::Text(previous))) => {
                    previous.push_str(text);
                }
                (TemplatePart::Text(text), _) if text.is_empty() => {}
                _ => folded.push(part),
            }
        }

        match folded.as_slice() {
            [] => Type::string_literal(db, ""),
            [TemplatePart::Text(text)] => Type::string_literal(db, text.as_str()),
            // a lone hole that is already a set of strings says nothing the hole
            // type does not say by itself
            [TemplatePart::Hole(hole)] if is_string_set(db, env, *hole) => *hole,
            _ => Type::LiteralValue(crate::types::LiteralValueType::new(
                crate::types::LiteralValueTypeKind::Template(Self::new(
                    db,
                    folded.into_boxed_slice(),
                )),
                promotable.is_yes(),
            )),
        }
    }

    /// the type of every hole in this pattern, in source order
    pub(crate) fn holes(self, db: &'db dyn Db) -> impl Iterator<Item = Type<'db>> {
        self.parts(db).iter().filter_map(|part| match part {
            TemplatePart::Hole(hole) => Some(*hole),
            TemplatePart::Text(_) => None,
        })
    }

    /// rebuild this pattern with `map` applied to each hole, renormalizing —
    /// specializing `f"a{T}"` with `T = Literal[1]` is `Literal["a1"]`
    pub(crate) fn map_holes(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        promotable: Promotable,
        mut map: impl FnMut(Type<'db>) -> Type<'db>,
    ) -> Type<'db> {
        let mut mapped = Vec::with_capacity(self.parts(db).len());
        let mut changed = false;
        for part in self.parts(db) {
            mapped.push(match part {
                TemplatePart::Text(text) => TemplatePart::Text(text.clone()),
                TemplatePart::Hole(hole) => {
                    let new = map(*hole);
                    changed |= new != *hole;
                    TemplatePart::Hole(new)
                }
            });
        }
        if changed {
            Self::from_parts(db, env, mapped, promotable)
        } else {
            Type::LiteralValue(crate::types::LiteralValueType::new(
                crate::types::LiteralValueTypeKind::Template(self),
                promotable.is_yes(),
            ))
        }
    }

    /// whether every string this pattern produces is non-empty, which decides
    /// the truthiness of a value it types
    pub(crate) fn is_always_non_empty(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        self.parts(db).iter().any(|part| match part {
            TemplatePart::Text(text) => !text.is_empty(),
            TemplatePart::Hole(hole) => !HoleShape::of(db, env, *hole).admits_empty(),
        })
    }

    /// whether `value` is one of the strings this pattern produces
    pub(crate) fn matches_str(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        value: &str,
    ) -> bool {
        if value.len() > MATCH_LENGTH_LIMIT {
            return true;
        }
        let parts = self.parts(db);
        let shapes: Vec<HoleShape> = parts
            .iter()
            .map(|part| match part {
                TemplatePart::Text(_) => HoleShape::Anything,
                TemplatePart::Hole(hole) => HoleShape::of(db, env, *hole),
            })
            .collect();
        let mut failed = FxHashSet::default();
        match_from(parts, &shapes, 0, value, 0, &mut failed)
    }

    /// whether every string `other` produces is one `self` produces.
    ///
    /// this is a sufficient test, not a decision procedure: it aligns the two
    /// patterns piece by piece, and a pair it cannot align is reported as
    /// unrelated even where the languages happen to nest
    pub(crate) fn contains(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        other: Self,
    ) -> bool {
        if self == other {
            return true;
        }
        let pattern = atoms(db, env, self);
        let candidate = atoms(db, env, other);
        let mut failed = FxHashSet::default();
        contains_from(&pattern, &candidate, 0, 0, &mut failed)
    }

    /// whether no string is produced by both patterns.
    ///
    /// like [`Self::contains`] this is a sufficient test: two patterns are disjoint
    /// when their fixed ends cannot agree, and any pair subtler than that is
    /// reported as overlapping, since claiming disjointness wrongly loses arms from
    /// a union and rules out overloads a call can match
    pub(crate) fn is_disjoint_from(self, db: &'db dyn Db, other: Self) -> bool {
        let ends_conflict = |left: Option<&str>, right: Option<&str>, prefix: bool| {
            let (Some(left), Some(right)) = (left, right) else {
                return false;
            };
            if prefix {
                !left.starts_with(right) && !right.starts_with(left)
            } else {
                !left.ends_with(right) && !right.ends_with(left)
            }
        };
        ends_conflict(self.fixed_prefix(db), other.fixed_prefix(db), true)
            || ends_conflict(self.fixed_suffix(db), other.fixed_suffix(db), false)
    }

    /// the fixed text this pattern must start with, if it starts with any
    fn fixed_prefix(self, db: &'db dyn Db) -> Option<&'db str> {
        match self.parts(db).first() {
            Some(TemplatePart::Text(text)) => Some(text.as_str()),
            _ => None,
        }
    }

    /// the fixed text this pattern must end with, if it ends with any
    fn fixed_suffix(self, db: &'db dyn Db) -> Option<&'db str> {
        match self.parts(db).last() {
            Some(TemplatePart::Text(text)) => Some(text.as_str()),
            _ => None,
        }
    }
}

/// the type a hole really stands for.
///
/// a hole may be written as a type alias, and a union written in a type
/// expression keeps its arms' aliases — [`UnionType::from_elements_leave_aliases`]
/// builds it that way so a union displays the names it was written with. so
/// reaching the union that [`distribute`] has to see, or the pattern that gets
/// spliced in, can take more than the one step [`Type::resolve_type_alias`] takes
fn resolved_hole<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    hole: Type<'db>,
) -> Type<'db> {
    resolve_hole_arms(db, env, hole, &mut FxHashSet::default())
}

/// [`resolved_hole`], carrying the unions already being expanded further up.
///
/// `type Cyc = Cyc | "q"` gives a union holding the very alias that produced it,
/// so following the arms of a union is not on its own a descent — without
/// remembering what is already open, that alias expands forever. the unions are
/// dropped again on the way out, so an arm that appears twice in different
/// branches is still expanded in both
fn resolve_hole_arms<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    hole: Type<'db>,
    open: &mut FxHashSet<Type<'db>>,
) -> Type<'db> {
    let resolved = hole.resolve_type_alias(db);
    let Type::Union(union) = resolved else {
        return resolved;
    };
    if !open.insert(resolved) {
        return resolved;
    }
    let arms: Vec<Type<'db>> = union
        .elements(db)
        .iter()
        .map(|arm| resolve_hole_arms(db, env, *arm, open))
        .collect();
    open.remove(&resolved);
    UnionType::from_elements(db, env, arms)
}

/// whether a hole type is itself a set of strings, so a pattern that is nothing
/// but that hole is that type
fn is_string_set<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, hole: Type<'db>) -> bool {
    if hole.is_literal_string() {
        return true;
    }
    hole.nominal_class(db, env).is_some_and(|class| {
        class.is_known(db, KnownClass::Str) || class.is_known(db, KnownClass::Character)
    })
}

/// the one string a hole type renders to, when it renders to exactly one.
///
/// `Type::str` already answers this for every literal value python can spell —
/// `Literal[5]` renders to `Literal["5"]` — so only `None`, whose `str` falls
/// back to the `str` instance, is read here directly
fn rendered_text<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    hole: Type<'db>,
) -> Option<CompactString> {
    if hole.is_none(db) {
        return Some(CompactString::const_new("None"));
    }
    hole.str(db, env)
        .as_string_literal()
        .map(|literal| CompactString::new(literal.value(db)))
}

/// expand every union hole into its members, one branch per combination.
///
/// returns the pattern unexpanded when the combinations would exceed
/// [`DISTRIBUTION_LIMIT`]
fn distribute<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    parts: &[TemplatePart<'db>],
) -> Vec<Vec<TemplatePart<'db>>> {
    let combinations = parts
        .iter()
        .map(|part| match part {
            TemplatePart::Hole(Type::Union(union)) => union.elements(db).len(),
            _ => 1,
        })
        .try_fold(1usize, usize::checked_mul)
        .unwrap_or(usize::MAX);
    if combinations > DISTRIBUTION_LIMIT {
        return vec![parts.to_vec()];
    }

    let mut branches: Vec<Vec<TemplatePart<'db>>> = vec![Vec::with_capacity(parts.len())];
    for part in parts {
        let arms: Vec<TemplatePart<'db>> = match part {
            TemplatePart::Hole(Type::Union(union)) => union
                .elements(db)
                .iter()
                .map(|element| TemplatePart::Hole(*element))
                .collect(),
            // `bool` is two strings, and its instance type is the only way to
            // spell them without spelling the literals
            TemplatePart::Hole(hole)
                if hole
                    .nominal_class(db, env)
                    .is_some_and(|class| class.is_known(db, KnownClass::Bool)) =>
            {
                vec![
                    TemplatePart::Hole(Type::bool_literal(true)),
                    TemplatePart::Hole(Type::bool_literal(false)),
                ]
            }
            other => vec![other.clone()],
        };
        branches = branches
            .into_iter()
            .flat_map(|branch| {
                arms.iter().map(move |arm| {
                    let mut extended = branch.clone();
                    extended.push(arm.clone());
                    extended
                })
            })
            .collect();
    }
    branches
}

/// whether `value[offset..]` is produced by `parts[part..]`.
///
/// backtracking with a memo of the (part, offset) states already known to fail,
/// which bounds the search at one visit per state. offsets are absolute so that
/// two paths reaching the same state share the memo
fn match_from(
    parts: &[TemplatePart<'_>],
    shapes: &[HoleShape],
    part: usize,
    value: &str,
    offset: usize,
    failed: &mut FxHashSet<(usize, usize)>,
) -> bool {
    let rest = &value[offset..];
    let Some(current) = parts.get(part) else {
        return rest.is_empty();
    };
    if failed.contains(&(part, offset)) {
        return false;
    }

    let matched = match current {
        TemplatePart::Text(text) => {
            rest.starts_with(text.as_str())
                && match_from(parts, shapes, part + 1, value, offset + text.len(), failed)
        }
        TemplatePart::Hole(_) => {
            let shape = shapes[part];
            // the last part of a pattern has nothing left to split against
            if part + 1 == parts.len() {
                shape.admits(rest)
            } else {
                rest.char_indices()
                    .map(|(index, _)| index)
                    .chain(std::iter::once(rest.len()))
                    .any(|split| {
                        shape.admits(&rest[..split])
                            && match_from(parts, shapes, part + 1, value, offset + split, failed)
                    })
            }
        }
    };

    if !matched {
        failed.insert((part, offset));
    }
    matched
}

/// one indivisible piece of a pattern, for aligning two patterns against each
/// other: the fixed text is spread into characters so a hole on the other side
/// can absorb part of it
#[derive(Copy, Clone, PartialEq, Eq)]
enum Atom {
    Char(char),
    Hole(HoleShape),
}

fn atoms<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    template: TemplateLiteralType<'db>,
) -> Vec<Atom> {
    template
        .parts(db)
        .iter()
        .flat_map(|part| match part {
            TemplatePart::Text(text) => text.chars().map(Atom::Char).collect::<Vec<_>>(),
            TemplatePart::Hole(hole) => vec![Atom::Hole(HoleShape::of(db, env, *hole))],
        })
        .collect()
}

/// whether every string `candidate[c..]` produces is one `pattern[p..]` produces.
///
/// each step either matches one atom against one atom, or lets a `Anything` hole
/// in `pattern` absorb one more atom of `candidate`. a narrower hole in
/// `pattern` may take a run of `candidate` characters only when that whole run
/// is a string the hole stands for, so a run that would need the hole to also
/// swallow a `candidate` hole is left unaligned
fn contains_from(
    pattern: &[Atom],
    candidate: &[Atom],
    p: usize,
    c: usize,
    failed: &mut FxHashSet<(usize, usize)>,
) -> bool {
    if c == candidate.len() {
        return pattern[p..]
            .iter()
            .all(|atom| matches!(atom, Atom::Hole(shape) if shape.admits_empty()));
    }
    if p == pattern.len() || failed.contains(&(p, c)) {
        return false;
    }

    let matched = match (pattern[p], candidate[c]) {
        (Atom::Char(left), Atom::Char(right)) => {
            left == right && contains_from(pattern, candidate, p + 1, c + 1, failed)
        }
        (Atom::Hole(HoleShape::Anything), _) => {
            // absorb this atom, or close the hole here and try the next one
            contains_from(pattern, candidate, p, c + 1, failed)
                || contains_from(pattern, candidate, p + 1, c, failed)
        }
        (Atom::Hole(shape), Atom::Hole(other)) => {
            shape.contains(other) && contains_from(pattern, candidate, p + 1, c + 1, failed)
        }
        (Atom::Hole(shape), Atom::Char(_)) => {
            // the hole must take a complete rendering, and can only verify one
            // built entirely out of characters
            let mut run = String::new();
            candidate[c..]
                .iter()
                .take_while(|atom| matches!(atom, Atom::Char(_)))
                .enumerate()
                .any(|(offset, atom)| {
                    let Atom::Char(character) = atom else {
                        return false;
                    };
                    run.push(*character);
                    shape.admits(&run)
                        && contains_from(pattern, candidate, p + 1, c + offset + 1, failed)
                })
        }
        (Atom::Char(_), Atom::Hole(_)) => false,
    };

    if !matched {
        failed.insert((p, c));
    }
    matched
}

/// basedpython: the finite set of strings `ty` denotes, when it denotes one.
///
/// the transpiler asks this of an f-string in a type position. a pattern that
/// folded to literal strings keeps that precision in the emitted python; a
/// pattern that is still a pattern has no python spelling and widens to `str`
pub fn finite_string_set<'db>(db: &'db dyn Db, ty: Type<'db>) -> Option<Vec<String>> {
    let ty = ty.through_type_form(db);
    let arms: Vec<Type<'db>> = match ty {
        Type::Union(union) => union.elements(db).to_vec(),
        other => vec![other],
    };
    arms.into_iter()
        .map(|arm| {
            arm.as_string_literal()
                .map(|literal| literal.value(db).to_string())
        })
        .collect()
}

/// basedpython: whether the transpiler writes the type expression `expr` as the type it folds to
/// rather than as its source: an arithmetic operation (`1 + 1`, `~F`), a single rich comparison
/// (`I < 10`), a positional method call (`S.upper()`), a type function application (`F[bool]`)
/// or an attribute type (`T.a`). `|` and `&` have lowerings of their own, a signed number is a
/// literal rather than an operation, and `not` and the wrapped-optional operators are not
/// arithmetic. `type_of` answers for the type of an expression `expr` holds, or of `expr` itself
pub fn is_symbolic_type_operation<'db>(
    db: &'db dyn Db,
    expr: &ast::Expr,
    type_of: impl Fn(&ast::Expr) -> Option<Type<'db>>,
) -> bool {
    match expr {
        ast::Expr::BinOp(binary) => {
            !matches!(binary.op, ast::Operator::BitOr | ast::Operator::BitAnd)
        }
        ast::Expr::UnaryOp(unary) => {
            matches!(
                unary.op,
                ast::UnaryOp::Invert | ast::UnaryOp::USub | ast::UnaryOp::UAdd
            ) && !matches!(
                (unary.op, unary.operand.as_ref()),
                (
                    ast::UnaryOp::USub | ast::UnaryOp::UAdd,
                    ast::Expr::NumberLiteral(_)
                )
            )
        }
        ast::Expr::Compare(compare) => {
            compare.ops.len() == 1
                && matches!(
                    compare.ops[0],
                    ast::CmpOp::Eq
                        | ast::CmpOp::NotEq
                        | ast::CmpOp::Lt
                        | ast::CmpOp::LtE
                        | ast::CmpOp::Gt
                        | ast::CmpOp::GtE
                )
        }
        ast::Expr::Call(call) => {
            matches!(call.func.as_ref(), ast::Expr::Attribute(_))
                && call.arguments.keywords.is_empty()
                && !call.arguments.args.iter().any(ast::Expr::is_starred_expr)
        }
        ast::Expr::Subscript(subscript) => {
            type_of(&subscript.value).is_some_and(|ty| ty.is_type_fn(db))
        }
        // in a type position, an attribute on a receiver that is not a plain dotted name is an
        // attribute type — `X[A].x` — because nothing else can be written that way. a bare
        // type parameter's (`T.a`) is told by its type, which stays symbolic
        ast::Expr::Attribute(attribute) => {
            !is_dotted_name(&attribute.value)
                || type_of(expr).is_some_and(|ty| ty.is_attribute_type(db))
        }
        _ => false,
    }
}

/// basedpython: a type expression the transpiler writes as the type it means rather than as its
/// source, with what it writes
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(crate) struct WrittenType {
    pub(crate) range: TextRange,
    pub(crate) written: Written,
}

#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(crate) enum Written {
    /// an f-string inferred as a template literal type, written as the `Literal[...]` of its
    /// strings when it folded to a finite set of them, and as `str` otherwise
    TemplateLiteral(Option<Box<[String]>>),
    /// a symbolic operation (`'a' + 'b'`), written as the spelling of the type it folded to
    Fold(Box<str>),
    /// a keyword subscript (`A[R=str]`), written with the type parameters it leaves out as
    /// their defaults, spelled here as a tuple of them
    Defaults(Box<str>),
}

#[cfg(test)]
mod tests {
    use super::{HoleShape, is_int_rendering, is_int_rendering_in};
    use crate::types::int_range::IntInterval;

    #[test]
    fn int_renderings() {
        for value in ["0", "5", "-5", "1234567890123456789012345"] {
            assert!(is_int_rendering(value), "{value} should be an int");
        }
        for value in ["", "-", "-0", "05", "+5", "5.0", "5a", " 5", "1_0"] {
            assert!(!is_int_rendering(value), "{value} should not be an int");
        }
    }

    #[test]
    fn shape_containment() {
        assert!(HoleShape::Anything.contains(HoleShape::Int));
        assert!(HoleShape::Anything.contains(HoleShape::Grapheme));
        assert!(!HoleShape::Int.contains(HoleShape::Anything));
        assert!(!HoleShape::Int.contains(HoleShape::Grapheme));
        assert!(HoleShape::Int.contains(HoleShape::Int));
    }

    #[test]
    fn range_shapes() {
        let small = HoleShape::Range(IntInterval::new(Some(0), Some(9)).unwrap());
        let wide = HoleShape::Range(IntInterval::new(Some(0), None).unwrap());
        assert!(HoleShape::Int.contains(small));
        assert!(!small.contains(HoleShape::Int));
        assert!(wide.contains(small));
        assert!(!small.contains(wide));
        assert!(HoleShape::Anything.contains(small));
        assert_eq!(small.regex(), None);
    }

    #[test]
    fn range_renderings() {
        let small = IntInterval::new(Some(-5), Some(9)).unwrap();
        for value in ["0", "9", "-5"] {
            assert!(
                is_int_rendering_in(small, value),
                "{value} should be in range"
            );
        }
        for value in ["10", "-6", "05", "", "99999999999999999999"] {
            assert!(
                !is_int_rendering_in(small, value),
                "{value} should not be in range"
            );
        }
        let open = IntInterval::new(Some(0), None).unwrap();
        assert!(is_int_rendering_in(open, "99999999999999999999"));
        assert!(!is_int_rendering_in(open, "-99999999999999999999"));
    }
}
