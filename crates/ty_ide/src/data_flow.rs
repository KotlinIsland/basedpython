//! what a stopped program's own state says about the code it has not run yet
//!
//! an editor with a debugger attached knows something no checker does: what the names in a frame
//! actually hold. this is where that gets spent — the branches below the stop line, answered as
//! the definite `true` or `false` they will be rather than as the "could go either way" the source
//! alone can support
//!
//! the analysis is not a second one. it is the checker's own reachability machinery, reading the
//! same file under a program that pins some names to what was observed — see
//! [`ty_python_core::assumptions`] and `ty_python_semantic::assumed`

use ruff_source_file::OneIndexed;
use ruff_text_size::TextRange;
use ty_python_core::assumptions::{Assumptions, Observation};
use ty_python_core::{ProgramFile, Truthiness};
use ty_python_semantic::types::ide_support::{EndingKind, UnreachableRange, data_flow};
use ty_python_semantic::{names_bound_by_comprehensions_on, stop_offset};

use crate::Db;

/// one thing the runtime state settles about code that has not run
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// the source it is about
    pub range: TextRange,
    /// what is settled
    pub kind: FindingKind,
}

/// what kind of thing was settled
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindingKind {
    /// this condition will go this way
    Condition {
        /// which way
        taken: bool,
    },
    /// this code will not run
    Unreachable,
    /// this read will find this value
    Value {
        /// the name being read, as the source spells it
        name: String,
        /// what it will hold, written the way a source writes it
        value: String,
    },
    /// this will run, and raise
    Raises {
        /// the exception, where the source does not name it on the spot: absent for a `raise`
        exception: Option<String>,
    },
    /// this call will be made, and will not come back
    NeverReturns,
}

impl Finding {
    /// what to show a reader beside the source
    ///
    /// short on purpose: it is drawn inline, in the editor font, beside code somebody is reading
    /// while stopped in a debugger
    ///
    /// a value's label names the name it is about — `discount = 0.0` — where a condition's does
    /// not. that is not a style difference, it is where the label goes: a client draws these in the
    /// margin past the end of the line, not against the expression, because an inlay there reflows
    /// the code it is annotating. a `= false` in that margin is unambiguous when the line holds one
    /// condition; a bare `= 0.0` past `total = base + discount` would be read as being about
    /// `total`. the `a: 1` an IDE's own debugger draws was the alternative, and it loses for the
    /// same reason — that hint is drawn *at* the variable, where the subject needs no naming
    pub fn label(&self) -> String {
        match &self.kind {
            FindingKind::Condition { taken: true } => "= true".to_string(),
            FindingKind::Condition { taken: false } => "= false".to_string(),
            FindingKind::Unreachable => "will not run".to_string(),
            FindingKind::Value { name, value } => format!("{name} = {value}"),
            FindingKind::Raises { exception: None } => "will raise".to_string(),
            FindingKind::Raises {
                exception: Some(exception),
            } => format!("will raise {exception}"),
            FindingKind::NeverReturns => "never returns".to_string(),
        }
    }
}

/// what the program's own state decides about the code at and below `line`
///
/// `line` is one-based, and is the line the program is stopped on. that line is itself answered,
/// because nothing on it has run yet: a condition written there is still ahead of the program, and
/// a binding written there has not taken effect. everything above it already ran, and ran before
/// the observation was taken, so none of it is answered
///
/// an empty answer is the ordinary case and is not a failure. most conditions depend on something
/// the debugger could not observe — a call's result, an object with a `__bool__` of its own — and
/// the honest answer for those is nothing at all
pub fn data_flow_at(
    db: &dyn Db,
    file: ProgramFile<'_>,
    line: OneIndexed,
    mut observations: Vec<Observation>,
) -> Vec<Finding> {
    let source_file = file.file(db);
    if !db.should_check_file(source_file) {
        return Vec::new();
    }

    // the assumptions hold the line as a `u32` to keep the interned value small. a file with more
    // lines than that is not one a debugger stopped in, so there is nothing to answer about it
    let Ok(stop_line) = u32::try_from(line.get()) else {
        return Vec::new();
    };

    let source = ruff_db::source::source_text(db, source_file);
    // asked for rather than computed here, so that the boundary deciding which findings are below
    // the stop and the one deciding which seeds survive it are the one offset. they were computed
    // separately once, agreed on every file anybody tried, and disagreed about a stop on the first
    // statement of a function body — see [`ty_python_semantic::stop_offset`]
    let below = stop_offset(db, source_file, line);

    // what was read under one of these may be the comprehension's, and so may what it holds
    let of_a_comprehension = names_bound_by_comprehensions_on(db, file, line);
    observations.retain(|observation| {
        let root = observation
            .name
            .split(['.', '['])
            .next()
            .unwrap_or_default();
        !of_a_comprehension.iter().any(|name| name == root)
    });

    let assumptions = Assumptions::new(db, source_file, stop_line, observations.into_boxed_slice());
    let seeded = file.program(db).seeded(db, assumptions);
    let seeded_file = ProgramFile::new(db, source_file, seeded);

    let flow = data_flow(db, seeded_file, file, below);

    let conditions = flow.conditions.iter().map(|condition| Finding {
        range: condition.range,
        kind: FindingKind::Condition {
            // `Ambiguous` never reaches here — `data_flow` drops it rather than reporting a
            // verdict that is not one
            taken: condition.verdict == Truthiness::AlwaysTrue,
        },
    });

    let unreachable = flow
        .unreachable
        .iter()
        .map(|range: &UnreachableRange| Finding {
            range: range.range,
            kind: FindingKind::Unreachable,
        });

    let values = flow.values.iter().filter_map(|read| {
        let name = &source[read.range];
        // a read written across lines — `obj.\n    attr` — has no one-line spelling, and a label
        // with a newline in it cannot be drawn in a margin. dropping it loses a fact; drawing it
        // would break the line the reader is looking at
        if name.contains('\n') {
            return None;
        }
        Some(Finding {
            range: read.range,
            kind: FindingKind::Value {
                name: name.to_string(),
                value: read.value.clone(),
            },
        })
    });

    let endings = flow.endings.iter().map(|ending| Finding {
        range: ending.range,
        kind: match &ending.kind {
            EndingKind::Raise => FindingKind::Raises { exception: None },
            EndingKind::Raises(exception) => FindingKind::Raises {
                exception: Some(exception.clone()),
            },
            EndingKind::NeverReturns => FindingKind::NeverReturns,
        },
    });

    let mut findings: Vec<Finding> = conditions
        .chain(unreachable)
        .chain(values)
        .chain(endings)
        .collect();
    // in source order, because a client stacks the labels for one line in the order it is given
    // them and a margin that reads back-to-front is one the reader has to sort out
    findings.sort_by_key(|finding| finding.range.start());
    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::CursorTest;
    use ruff_python_ast::name::Name;
    use ty_python_core::assumptions::{ClassName, Observed};

    /// what the analysis says about a file, given what a debugger saw where `<CURSOR>` is
    ///
    /// the whole feature end to end: source in, findings out. every other test of this reads one
    /// layer — which seeds survive, what an observation becomes — and none of them would notice if
    /// the layers stopped agreeing
    ///
    /// `<CURSOR>` marks the line the program is stopped on, which is what the test is really
    /// about: everything below it is the question and everything above it has already run
    ///
    /// the fixture is a `.by` file because that is the only kind this feature is ever asked about:
    /// the plugin fires on a basedpython file type and on nothing else. it is not a formality —
    /// basedpython infers a literal type for a float and python does not, so `discount = 0.0` is
    /// `float` in a `.py` fixture and `0.0` in the file a user is actually stopped in
    fn at(source: &str, observations: Vec<(&str, Observed)>) -> Vec<String> {
        beside(&[], source, observations)
    }

    /// what is found in `source`, which may import the modules `others`
    fn beside(
        others: &[(&str, &str)],
        source: &str,
        observations: Vec<(&str, Observed)>,
    ) -> Vec<String> {
        let mut builder = CursorTest::builder();
        for (path, other) in others {
            builder.source(*path, *other);
        }
        let test = builder.source("main.by", source).build();
        let file = test.cursor.file;
        let text = ruff_db::source::source_text(&test.db, file);
        let line = text[..usize::from(test.cursor.offset)]
            .matches('\n')
            .count()
            + 1;
        let observed = observations
            .into_iter()
            .map(|(name, observed)| Observation {
                name: Name::new(name),
                observed,
            })
            .collect();

        data_flow_at(
            &test.db,
            test.program_file(file),
            OneIndexed::from_zero_indexed(line - 1),
            observed,
        )
        .into_iter()
        .map(|finding| format!("{}: {}", &text[finding.range], finding.label()))
        .collect()
    }

    #[test]
    fn a_condition_the_source_cannot_decide_is_decided_by_what_was_observed() {
        // `limit` comes from a call, so a checker reading this file alone can say only that it is
        // an `int` and nothing about which way the branch goes. the debugger saw a 5
        let found = at(
            "\
limit = compute()
<CURSOR>
if limit > 100:
    over = 1
",
            vec![("limit", Observed::IsInt("5".to_string()))],
        );
        assert!(
            found.iter().any(|f| f == "limit > 100: = false"),
            "the observation should settle the branch, and found {found:?}"
        );
    }

    /// the case the float observation exists for: the value came out of a call, so the file alone
    /// says `float` and cannot say which one. this is what reaches the reader beside the code
    #[test]
    fn a_float_read_off_the_program_is_shown_as_the_value_it_holds() {
        let found = at(
            "\
ratio = measure()
<CURSOR>
scaled = ratio
",
            vec![("ratio", Observed::IsFloat("0.25".to_string()))],
        );
        assert!(
            found.iter().any(|f| f == "ratio: ratio = 0.25"),
            "the read below the stop should say what it holds, and found {found:?}"
        );
    }

    /// every float, including the two source cannot write. a reading is a statement about the
    /// value, and `nan` really is what the name holds — replacing it with `float` would drop a
    /// fact to defend against a comparison nothing folds. see the note on
    /// `fold_literal_rich_comparison`, which is where that defence belongs
    #[test]
    fn the_floats_source_cannot_write_are_still_shown() {
        for text in ["nan", "-0.0", "inf"] {
            let found = at(
                "\
ratio = measure()
<CURSOR>
scaled = ratio
",
                vec![("ratio", Observed::IsFloat(text.to_string()))],
            );
            assert!(
                found.iter().any(|f| f.starts_with("ratio: ratio = ")),
                "{text} is a value the debugger really read, and found {found:?}"
            );
        }
    }

    /// the boundary, pinned deliberately rather than left to be discovered: `by` folds `Int`,
    /// `Bool`, `String` and `Bytes` literal comparisons and not `Float`, so a float seed narrows
    /// and displays but decides no branch. if this ever starts finding something, the `Float` arm
    /// has been added and the `nan` / `-0.0` cases above it have to have been handled
    #[test]
    fn a_float_does_not_yet_decide_a_comparison() {
        let found = at(
            "\
ratio = measure()
<CURSOR>
if ratio > 0.5:
    high = 1
",
            vec![("ratio", Observed::IsFloat("0.25".to_string()))],
        );
        assert!(
            !found.iter().any(|f| f.contains("ratio > 0.5")),
            "float comparisons are not folded, and found {found:?}"
        );
    }

    #[test]
    fn without_the_observation_the_same_file_settles_nothing() {
        // the control for the test above. if this ever finds something, the feature is reporting
        // ordinary static analysis as though a debugger had produced it
        let found = at(
            "\
limit = compute()
<CURSOR>
if limit > 100:
    over = 1
",
            Vec::new(),
        );
        assert!(
            found.is_empty(),
            "nothing was observed, and found {found:?}"
        );
    }

    #[test]
    fn a_condition_above_the_stop_line_is_not_answered() {
        // it already ran, and it ran before the observation was taken. answering it would be
        // describing the wrong moment
        let found = at(
            "\
limit = compute()
if limit > 100:
    over = 1
<CURSOR>
",
            vec![("limit", Observed::IsInt("5".to_string()))],
        );
        assert!(
            !found.iter().any(|f| f.starts_with("limit > 100")),
            "a condition above the stop line was answered: {found:?}"
        );
    }

    #[test]
    fn a_name_a_loop_rebinds_around_the_stop_line_settles_nothing() {
        // `item` is bound above the stop line and rebound by the back edge, so what was observed
        // is true for this iteration and false for the next. this is the case the use-def map
        // cannot see, and the one that would put a confident wrong answer on screen
        let found = at(
            "\
for item in [1, 2, 3]:
    <CURSOR>
    if item > 2:
        big = 1
",
            vec![("item", Observed::IsInt("1".to_string()))],
        );
        assert!(found.is_empty(), "a loop-bound name was seeded: {found:?}");
    }

    #[test]
    fn a_binding_between_the_stop_and_the_use_wins_over_the_observation() {
        let found = at(
            "\
limit = compute()
<CURSOR>
limit = other()
if limit > 100:
    over = 1
",
            vec![("limit", Observed::IsInt("5".to_string()))],
        );
        assert!(
            found.is_empty(),
            "the program's own assignment happens in between: {found:?}"
        );
    }

    #[test]
    fn an_is_none_check_is_settled_by_what_the_debugger_saw() {
        let found = at(
            "\
value = lookup()
<CURSOR>
if value is None:
    missing = 1
",
            vec![("value", Observed::IsNone)],
        );
        assert!(
            found.iter().any(|f| f == "value is None: = true"),
            "found {found:?}"
        );
    }

    #[test]
    fn a_private_class_is_resolved_from_the_name_the_debugger_saw() {
        // basedpython renames a `private` declaration on the way out, so an instance of
        // `private class Runner` is a `_Runner` at runtime — a name the source does not have.
        // without the translation this observation resolves to nothing and the branch stays
        // undecided, which is a fact lost rather than a wrong answer, but lost all the same
        let found = at(
            "\
private class Runner:
    pass

thing = build()
<CURSOR>
if isinstance(thing, Runner):
    ran = 1
",
            vec![(
                "thing",
                Observed::IsExactly(ClassName {
                    module: "main".to_string(),
                    qualname: "_Runner".to_string(),
                }),
            )],
        );
        assert!(
            found
                .iter()
                .any(|f| f == "isinstance(thing, Runner): = true"),
            "found {found:?}"
        );
    }

    #[test]
    fn a_name_that_only_looks_renamed_is_not_invented() {
        // an underscore is not evidence of anything. `_Runner` with no `private Runner` behind it
        // is a class this file does not have, and guessing that it means `Runner` would be the
        // analysis making up a type from a naming convention
        let found = at(
            "\
class Runner:
    pass

thing = build()
<CURSOR>
if isinstance(thing, Runner):
    ran = 1
",
            vec![(
                "thing",
                Observed::IsExactly(ClassName {
                    module: "main".to_string(),
                    qualname: "_Runner".to_string(),
                }),
            )],
        );
        assert!(
            found.is_empty(),
            "an underscore was read as a rename: {found:?}"
        );
    }

    #[test]
    fn a_function_below_the_stop_line_is_not_seeded_from_the_frame_above_it() {
        // `f` has not been called and will not be until after `limit = other()`, so what the
        // module-level `limit` held at the stop line says nothing about what `f` will read. the
        // module scope refuses this seed on its own; the point of the test is that `f`'s scope,
        // which binds no `limit` at all and so has no binding to refuse it with, refuses it too
        let found = at(
            "\
limit = compute()
<CURSOR>
limit = other()
def f():
    if limit > 100:
        over = 1
",
            vec![("limit", Observed::IsInt("5".to_string()))],
        );
        assert!(
            found.is_empty(),
            "a global rebound below the stop line was seeded inside a function: {found:?}"
        );
    }

    #[test]
    fn an_observation_of_one_frames_local_does_not_reach_another_scopes_name() {
        // the debugger read `caller`'s local `limit`. `helper` has a `limit` too, and it is a
        // different name that only happens to be spelled the same — reading the first as the
        // second is how a confident wrong answer gets on screen
        let found = at(
            "\
def caller():
    limit = 5
    <CURSOR>
    helper()

def helper():
    if limit > 100:
        over = 1
",
            vec![("limit", Observed::IsInt("5".to_string()))],
        );
        assert!(
            found.is_empty(),
            "an observation crossed into a scope it was never about: {found:?}"
        );
    }

    #[test]
    fn a_seed_reaches_the_rest_of_the_function_it_was_observed_in() {
        // the other side of the two tests above: within the one scope the program is stopped in,
        // a seed is exactly as useful as it is at module level
        let found = at(
            "\
def run():
    limit = compute()
    <CURSOR>
    if limit > 100:
        over = 1
",
            vec![("limit", Observed::IsInt("5".to_string()))],
        );
        assert!(
            found.iter().any(|f| f == "limit > 100: = false"),
            "found {found:?}"
        );
    }

    #[test]
    fn an_attribute_the_stopped_method_assigns_is_seeded() {
        // a dotted path is a place like any other, so an observation of one carries as far as the
        // scope that assigns it — and no further, because a scope that only reads `self.limit` has
        // no binding of it to say what could have happened to it in between
        let found = at(
            "\
class Runner:
    def go(self):
        self.limit = compute()
        <CURSOR>
        if self.limit > 100:
            over = 1
",
            vec![("self.limit", Observed::IsInt("5".to_string()))],
        );
        assert!(
            found.iter().any(|f| f == "self.limit > 100: = false"),
            "found {found:?}"
        );
    }

    #[test]
    fn an_attribute_the_stopped_method_only_reads_is_refused() {
        let found = at(
            "\
class Runner:
    def go(self):
        <CURSOR>
        if self.limit > 100:
            over = 1
",
            vec![("self.limit", Observed::IsInt("5".to_string()))],
        );
        assert!(
            found.is_empty(),
            "an attribute this scope never assigns has no binding to vouch for it: {found:?}"
        );
    }

    #[test]
    fn a_condition_on_the_stop_line_is_answered() {
        // the program is stopped *before* running this line, so the condition on it is still
        // ahead of the program and the observation describes the moment it will be read
        let found = at(
            "\
limit = compute()
<CURSOR>if limit > 100:
    over = 1
",
            vec![("limit", Observed::IsInt("5".to_string()))],
        );
        assert!(
            found.iter().any(|f| f == "limit > 100: = false"),
            "found {found:?}"
        );
    }

    #[test]
    fn an_enum_member_settles_a_comparison_against_that_member() {
        // the class alone cannot decide this — an instance of `Color` is ambiguous against
        // `Color.RED`. the member is the whole value of the observation
        let found = at(
            "\
from enum import Enum

class Color(Enum):
    RED = 1
    BLUE = 2

c = pick()
<CURSOR>
if c is Color.RED:
    r = 1
",
            vec![(
                "c",
                Observed::IsEnumMember {
                    class: ClassName {
                        module: "main".to_string(),
                        qualname: "Color".to_string(),
                    },
                    member: Name::new("RED"),
                },
            )],
        );
        assert!(
            found.iter().any(|f| f == "c is Color.RED: = true"),
            "found {found:?}"
        );
    }

    #[test]
    fn a_member_the_enum_does_not_have_settles_nothing() {
        // falling back to the bare class would be reporting a reading the file contradicts as
        // though it were one the file supports
        let found = at(
            "\
from enum import Enum

class Color(Enum):
    RED = 1
    BLUE = 2

c = pick()
<CURSOR>
if c is Color.RED:
    r = 1
",
            vec![(
                "c",
                Observed::IsEnumMember {
                    class: ClassName {
                        module: "main".to_string(),
                        qualname: "Color".to_string(),
                    },
                    member: Name::new("GREEN"),
                },
            )],
        );
        assert!(found.is_empty(), "found {found:?}");
    }

    #[test]
    fn a_class_observation_settles_an_isinstance_check() {
        let found = at(
            "\
class Runner:
    pass

thing = build()
<CURSOR>
if isinstance(thing, Runner):
    ran = 1
",
            vec![(
                "thing",
                Observed::IsExactly(ClassName {
                    module: "main".to_string(),
                    qualname: "Runner".to_string(),
                }),
            )],
        );
        assert!(
            found
                .iter()
                .any(|f| f == "isinstance(thing, Runner): = true"),
            "found {found:?}"
        );
    }

    /// the function a user reported both of this module's bugs against, called with `qty=3` and
    /// `member=False`
    ///
    /// worth keeping verbatim: the first defect only appeared because line 2 is the *first*
    /// statement of the body, and the second only appeared because `discount` is a float
    const PRICE: &str = "\
def price(qty: int, member: bool):
    discount = 0.0
    if qty >= 10:
        discount = 0.1
    if member:
        discount += 0.05
    return discount
";

    /// what the two parameters were, at whichever line the program stopped on
    fn priced() -> Vec<(&'static str, Observed)> {
        vec![
            ("qty", Observed::IsInt("3".to_string())),
            ("member", Observed::IsBool(false)),
        ]
    }

    #[test]
    fn a_stop_on_the_first_statement_of_a_function_body_is_still_inside_that_function() {
        // reported as "nothing is shown until the stop reaches the `if`". a statement's range
        // begins at its first token, so the indentation in front of the first statement of a body
        // belonged to no statement — and a stop offset taken at the start of the line landed just
        // before the body, which made `stopped_scope` answer with the module and every seed get
        // refused as being about another frame. one line further down the same file decided
        // everything, which is what made it look like the analysis rather than the offset
        let found = at(
            &PRICE.replacen("    discount = 0.0", "    <CURSOR>discount = 0.0", 1),
            priced(),
        );
        assert!(
            found.iter().any(|f| f == "qty >= 10: = false")
                && found.iter().any(|f| f == "member: = false"),
            "both branches are below this stop and both parameters were observed, and found {found:?}"
        );
    }

    #[test]
    fn a_stop_one_line_lower_reaches_exactly_the_same_answer() {
        // the control for the test above. these two stops differ only in which line the program is
        // held on, and nothing between them binds or reads anything — so an answer that differed
        // would be the offset showing through again
        let first = at(
            &PRICE.replacen("    discount = 0.0", "    <CURSOR>discount = 0.0", 1),
            priced(),
        );
        let second = at(
            &PRICE.replacen("    if qty >= 10:", "    <CURSOR>if qty >= 10:", 1),
            priced(),
        );
        assert_eq!(first, second, "the two stops disagree");
    }

    #[test]
    fn the_value_a_name_still_holds_below_two_dead_branches_is_reported() {
        // the whole point of the feature past reachability: neither `if` runs, so neither
        // assignment to `discount` runs, so the `0.0` from line 2 is what `return discount` finds.
        // no observation of `discount` is involved — a float is not an observation this can carry,
        // and it does not need to be. the source says what it was assigned and the seeds say which
        // of the later assignments are dead
        let found = at(
            &PRICE.replacen("    if qty >= 10:", "    <CURSOR>if qty >= 10:", 1),
            priced(),
        );
        assert!(
            found.iter().any(|f| f == "discount: discount = 0.0"),
            "found {found:?}"
        );
    }

    #[test]
    fn a_read_inside_a_decided_condition_gets_no_value_of_its_own() {
        // `qty >= 10` already carries a `= false`, and it is drawn in the same margin. `qty = 3`
        // beside it is the working rather than the answer
        let found = at(
            &PRICE.replacen("    if qty >= 10:", "    <CURSOR>if qty >= 10:", 1),
            priced(),
        );
        assert!(
            !found.iter().any(|f| f.starts_with("qty: ")),
            "found {found:?}"
        );
    }

    #[test]
    fn a_value_that_depends_on_something_unobserved_is_not_guessed_at() {
        // the control for the value half. `qty` decides one branch and nothing decides the other,
        // so `discount` at the return is `0.0` or `0.15` and the honest answer is neither. a
        // feature that picked the likelier one would be worth less than one that says nothing,
        // because the reason to trust it at all is that it only reports what follows
        let found = at(
            "\
def price(qty: int, member: bool):
    discount = 0.0
    <CURSOR>if qty >= 10:
        discount = 0.1
    if member:
        discount += 0.05
    return discount
",
            vec![("qty", Observed::IsInt("3".to_string()))],
        );
        assert!(
            !found.iter().any(|f| f.starts_with("discount: ")),
            "found {found:?}"
        );
    }

    #[test]
    fn a_value_the_source_alone_already_fixes_is_not_reported_as_the_debuggers_doing() {
        // `rate` is 0.2 whether or not anything is being debugged, and the editor is not being
        // told that by a debugger. reporting it would credit ordinary inference to the stop
        let found = at(
            "\
def price(qty: int):
    rate = 0.2
    <CURSOR>if qty >= 10:
        big = 1
    return rate
",
            vec![("qty", Observed::IsInt("3".to_string()))],
        );
        assert!(
            !found.iter().any(|f| f.starts_with("rate: ")),
            "found {found:?}"
        );
    }

    #[test]
    fn a_container_whose_length_a_dead_branch_would_have_changed_reports_no_value() {
        // the rule that a fact only travels to code that has not run when it will still be true
        // there. this needs no guard of its own: a list is a `list[int]` and a `list[int]` is not
        // one value, so there is nothing for the value half to report. the test is here because
        // that is a property of the design rather than of anything written down, and a future
        // change that started reporting a container would break it silently
        let found = at(
            "\
def collect(flag: bool):
    items = []
    <CURSOR>if flag:
        items.append(1)
    return items
",
            vec![("flag", Observed::IsBool(false))],
        );
        assert!(
            !found.iter().any(|f| f.starts_with("items: ")),
            "found {found:?}"
        );
    }

    #[test]
    fn a_store_is_not_annotated_with_the_value_it_is_storing() {
        // `discount = 0.1` says `0.1` on its own line. the value half is for reads, where somebody
        // has to work out what arrived
        let found = at(
            &PRICE.replacen("    if qty >= 10:", "    <CURSOR>if qty >= 10:", 1),
            priced(),
        );
        assert!(
            found.iter().all(|f| f != "discount: discount = 0.1"),
            "found {found:?}"
        );
    }

    /// the endings alone, out of everything [`at`] finds
    fn endings(source: &str, observations: Vec<(&str, Observed)>) -> Vec<String> {
        at(source, observations)
            .into_iter()
            .filter(|found| found.contains(": will raise") || found.ends_with(": never returns"))
            .collect()
    }

    fn seen(name: &'static str, value: bool) -> Vec<(&'static str, Observed)> {
        vec![(name, Observed::IsBool(value))]
    }

    const NOTHING: &[&str] = &[];

    #[test]
    fn a_raise_the_observation_leads_to_is_reported() {
        let source = "\
def f(b: bool):
    <CURSOR>if b:
        raise ValueError
    return 1
";
        assert_eq!(
            at(source, seen("b", true)),
            [
                "b: = true",
                "raise ValueError: will raise",
                "return 1: will not run"
            ]
        );
        assert_eq!(endings(source, seen("b", false)), NOTHING);
        // the control: undecided, the branch may go either way
        assert_eq!(at(source, Vec::new()), NOTHING);
    }

    #[test]
    fn a_call_in_the_branch_an_expression_takes_never_returns() {
        let source = "\
import sys

def f(b: bool):
    <CURSOR>ready = 1
    return sys.exit() if b else 1
";
        assert_eq!(
            endings(source, seen("b", true)),
            ["sys.exit(): never returns"]
        );
        assert_eq!(endings(source, seen("b", false)), NOTHING);
        assert_eq!(endings(source, Vec::new()), NOTHING);
    }

    /// stepping into the branch the last test took must not make the finding disappear
    #[test]
    fn a_raise_the_stop_alone_leads_to_is_reported() {
        assert_eq!(
            endings(
                "\
def f(b: bool):
    if b:
        <CURSOR>log = 1
        raise ValueError
    return 1
",
                Vec::new()
            ),
            ["raise ValueError: will raise"]
        );
        assert_eq!(
            endings(
                "\
def f(b: bool, c: bool):
    if b:
        <CURSOR>log = 1
    elif c:
        return 2
    raise ValueError
",
                Vec::new()
            ),
            ["raise ValueError: will raise"]
        );
    }

    #[test]
    fn a_raise_behind_something_undecided_is_not_reported() {
        for source in [
            // a condition
            "\
def f(b: bool, c: bool):
    <CURSOR>if c:
        raise ValueError
    return 1
",
            // a condition in front of it that may leave first
            "\
def f(b: bool, c: bool):
    <CURSOR>if c:
        return 1
    raise ValueError
",
            // an assertion in front of it that may fail
            "\
def f(b: bool, c: bool):
    <CURSOR>assert c
    raise ValueError
",
            // a loop that may not run
            "\
def f(b: bool, items: list[int]):
    <CURSOR>for item in items:
        raise ValueError
",
            "\
def f(b: bool, c: bool):
    <CURSOR>while c:
        raise ValueError
",
            // a loop that may not end
            "\
def f(b: bool, c: bool):
    <CURSOR>while c:
        pass
    raise ValueError
",
            // a loop that may leave the function
            "\
def f(b: bool, items: list[int]):
    <CURSOR>for item in items:
        return item
    raise ValueError
",
            // a `match`
            "\
def f(b: bool, x: int):
    <CURSOR>match x:
        case 1:
            raise ValueError
        case _:
            return 1
",
            // an operand
            "\
import sys
def f(b: bool, c: bool):
    <CURSOR>c and sys.exit()
",
            "\
import sys
def f(b: bool, c: int):
    <CURSOR>0 < c < sys.exit()
",
            "\
import sys
def f(b: bool, c: list[int]):
    <CURSOR>[sys.exit() for _ in c]
",
            // a `yield` nothing may resume
            "\
def f(b: bool):
    <CURSOR>yield 1
    raise ValueError
",
        ] {
            assert_eq!(endings(source, seen("b", true)), NOTHING, "{source}");
        }
    }

    #[test]
    fn a_body_the_flow_does_not_run_is_not_entered() {
        for source in [
            "\
def f(b: bool):
    <CURSOR>ready = 1
    def g():
        raise ValueError
    return g
",
            "\
import sys
def f(b: bool):
    <CURSOR>ready = 1
    return lambda: sys.exit()
",
            "\
def f(b: bool):
    <CURSOR>ready = 1
    class C:
        def g(self):
            raise ValueError
    return C
",
        ] {
            assert_eq!(endings(source, seen("b", true)), NOTHING, "{source}");
        }
    }

    #[test]
    fn a_handler_is_entered_only_when_it_is_known_to_be_the_one() {
        assert_eq!(
            endings(
                "\
def f(b: bool):
    <CURSOR>ready = 1
    try:
        if b:
            raise ValueError
    except TypeError:
        raise KeyError
    except ValueError as error:
        raise RuntimeError from error
",
                seen("b", true)
            ),
            [
                "raise ValueError: will raise",
                "raise RuntimeError from error: will raise"
            ]
        );
        // `error` may be any exception, so either handler may take it
        assert_eq!(
            endings(
                "\
def f(b: bool, error: Exception):
    <CURSOR>ready = 1
    try:
        if b:
            raise error
    except TypeError:
        raise KeyError
    except ValueError:
        raise RuntimeError
",
                seen("b", true)
            ),
            ["raise error: will raise"]
        );
        // `Missing` may be anything, and `ValueError` is not it
        assert_eq!(
            endings(
                "\
from missing import Missing

def f(b: bool):
    <CURSOR>ready = 1
    try:
        raise KeyError
    except (ValueError, Missing):
        raise RuntimeError
",
                Vec::new()
            ),
            ["raise KeyError: will raise"]
        );
        // what is after the `try` runs once the exception is dealt with
        assert_eq!(
            endings(
                "\
def f(b: bool):
    <CURSOR>ready = 1
    try:
        if b:
            raise ValueError
    except ValueError:
        pass
    raise KeyError
",
                seen("b", true)
            ),
            ["raise ValueError: will raise", "raise KeyError: will raise"]
        );
    }

    #[test]
    fn a_try_leaves_what_follows_a_call_in_it_open() {
        for source in [
            "\
def f(b: bool):
    <CURSOR>ready = 1
    try:
        load()
        raise ValueError
    except Exception:
        return 1

def load() -> int: ...
",
            "\
def f(b: bool):
    <CURSOR>ready = 1
    try:
        load()
    except Exception:
        return 1
    raise ValueError

def load() -> int: ...
",
            "\
def f(b: bool):
    <CURSOR>ready = 1
    try:
        load()
    except Exception:
        raise ValueError

def load() -> int: ...
",
            // a manager that swallows is a `try` too
            "\
from contextlib import suppress
def f(b: bool):
    <CURSOR>ready = 1
    with suppress(ValueError):
        load()
        raise ValueError

def load() -> int: ...
",
        ] {
            assert_eq!(endings(source, seen("b", true)), NOTHING, "{source}");
        }
        // whether or not the call fails, the handler comes back to the same place
        assert_eq!(
            endings(
                "\
def f(b: bool):
    <CURSOR>ready = 1
    try:
        load()
    except Exception:
        pass
    raise ValueError

def load() -> int: ...
",
                seen("b", true)
            ),
            ["raise ValueError: will raise"]
        );
    }

    #[test]
    fn a_finally_runs_whatever_happened() {
        assert_eq!(
            endings(
                "\
def f(b: bool):
    <CURSOR>ready = 1
    try:
        if b:
            return 1
    finally:
        raise ValueError
",
                seen("b", true)
            ),
            ["raise ValueError: will raise"]
        );
        // where control goes after a `finally` the program is in depends on how it got there
        assert_eq!(
            endings(
                "\
def f(b: bool):
    try:
        if b:
            return 1
    finally:
        <CURSOR>done = 1
    raise ValueError
",
                seen("b", true)
            ),
            NOTHING
        );
    }

    #[test]
    fn a_manager_that_does_not_swallow_leaves_its_body_certain() {
        let source = "\
def f(b: bool):
    <CURSOR>ready = 1
    with open('a') as file:
        file.read()
        if b:
            raise ValueError
";
        assert_eq!(
            endings(source, seen("b", true)),
            ["raise ValueError: will raise"]
        );
        // python comes back to the header to leave the block
        let on_header = "\
def f(b: bool):
    <CURSOR>with open('a') as file:
        raise ValueError
";
        assert_eq!(endings(on_header, seen("b", true)), NOTHING);
    }

    #[test]
    fn a_stop_in_a_loop_knows_only_the_iteration_it_is_in() {
        assert_eq!(
            endings(
                "\
def f(b: bool, items: list[int]):
    for item in items:
        if not b:
            raise KeyError
        <CURSOR>ready = 1
        if b:
            raise ValueError
",
                seen("b", true)
            ),
            ["raise ValueError: will raise"]
        );
        assert_eq!(
            endings(
                "\
def f(b: bool, items: list[int]):
    for item in items:
        <CURSOR>if b:
            break
        return 1
    raise ValueError
",
                seen("b", true)
            ),
            ["raise ValueError: will raise"]
        );
        // the next iteration may return
        assert_eq!(
            endings(
                "\
def f(b: bool, items: list[int]):
    for item in items:
        if item:
            return 1
        <CURSOR>done = 1
    raise ValueError
",
                seen("b", true)
            ),
            NOTHING
        );
    }

    #[test]
    fn a_stop_on_an_elif_has_got_past_the_tests_before_it() {
        assert_eq!(
            endings(
                "\
def f(a: bool, b: bool):
    if a:
        return 1
    <CURSOR>elif b:
        raise ValueError
",
                seen("b", true)
            ),
            ["raise ValueError: will raise"]
        );
    }

    #[test]
    fn an_if_let_the_observation_decides_is_entered() {
        let source = "\
def f(x: int?):
    <CURSOR>if let int(n) := x:
        raise ValueError
    else:
        raise KeyError
";
        assert_eq!(
            endings(source, vec![("x", Observed::IsInt("3".to_string()))]),
            ["raise ValueError: will raise"]
        );
        assert_eq!(
            endings(source, vec![("x", Observed::IsNone)]),
            ["raise KeyError: will raise"]
        );
        assert_eq!(endings(source, Vec::new()), NOTHING);
    }

    #[test]
    fn a_match_the_observation_decides_is_entered() {
        assert_eq!(
            endings(
                "\
def f(x: int):
    <CURSOR>ready = 1
    match x:
        case 1:
            return 1
        case 2:
            raise ValueError
        case _:
            raise KeyError
",
                vec![("x", Observed::IsInt("2".to_string()))]
            ),
            ["raise ValueError: will raise"]
        );
        // the guard is not decided
        assert_eq!(
            endings(
                "\
def f(x: int, c: bool):
    <CURSOR>ready = 1
    match x:
        case 2 if c:
            raise ValueError
        case _:
            return 1
",
                vec![("x", Observed::IsInt("2".to_string()))]
            ),
            NOTHING
        );
    }

    #[test]
    fn an_assertion_that_fails_names_its_exception() {
        let source = "\
def f(b: bool):
    <CURSOR>ready = 1
    assert b, 'no'
    return 1
";
        assert_eq!(
            endings(source, seen("b", false)),
            ["assert b, 'no': will raise AssertionError"]
        );
        assert_eq!(endings(source, seen("b", true)), NOTHING);
        assert_eq!(endings(source, Vec::new()), NOTHING);
    }

    #[test]
    fn a_call_names_what_it_raises_only_where_that_is_known() {
        let functions = "\
import sys
from typing import Never

def fail():
    raise ValueError

def fail_somehow(a: bool):
    if a:
        raise ValueError
    fail_differently()

def fail_differently() -> Never raises KeyError:
    raise KeyError

def leave():
    sys.exit()

def leave_as_declared() -> Never raises SystemExit:
    sys.exit()

def fail_or_leave(a: bool):
    if a:
        raise ValueError
    sys.exit()

def serve():
    while True:
        poll()

def poll():
    if sys.argv:
        raise ValueError

def reraise(error):
    if sys.argv:
        raise ValueError
    raise error
";
        for (call, label) in [
            ("fail()", "will raise ValueError"),
            ("fail_somehow(True)", "will raise ValueError | KeyError"),
            ("fail_differently()", "will raise KeyError"),
            ("leave()", "never returns"),
            ("leave_as_declared()", "will raise SystemExit"),
            // the set names only the `ValueError`
            ("fail_or_leave(True)", "never returns"),
            // may never raise it
            ("serve()", "never returns"),
            ("reraise(KeyError())", "never returns"),
        ] {
            let source = format!("{functions}\ndef f(b: bool):\n    <CURSOR>x = {call}\n");
            assert_eq!(
                endings(&source, seen("b", true)),
                [format!("{call}: {label}")]
            );
        }
    }

    #[test]
    fn a_method_a_subclass_may_override_is_known_only_by_what_it_declares() {
        let source = |returns: &str, call: &str| {
            format!(
                "\
from typing import Never

class C:
    def fail(self){returns}:
        raise ValueError

    @staticmethod
    def fail_alone(){returns}:
        raise ValueError

    def f(self, b: bool):
        <CURSOR>{call}
"
            )
        };
        for call in ["self.fail()", "self.fail_alone()", "C.fail_alone()"] {
            assert_eq!(
                endings(&source("", call), Vec::new()),
                NOTHING,
                "{call} may be a subclass's"
            );
            assert_eq!(
                endings(&source(" -> Never", call), Vec::new()),
                [format!("{call}: will raise ValueError")]
            );
        }
    }

    #[test]
    fn awaiting_is_what_does_not_return() {
        assert_eq!(
            endings(
                "\
from typing import Never

async def stop() -> Never:
    raise ValueError

async def f(b: bool):
    <CURSOR>ready = 1
    pending = stop()
    if b:
        await stop()
",
                seen("b", true)
            ),
            ["await stop(): never returns"]
        );
    }

    #[test]
    fn an_operation_that_fails_first_leaves_what_follows_open() {
        assert_eq!(
            endings(
                "\
class User:
    name: str = ''

def f(user: User | None):
    <CURSOR>ready = 1
    print(user.name)
    raise ValueError
",
                vec![("user", Observed::IsNone)]
            ),
            NOTHING
        );
    }

    #[test]
    fn a_recursive_call_is_not_read_under_what_this_frame_holds() {
        // `f` always raises when `b` is true, and this call passes it something else
        assert_eq!(
            endings(
                "\
def f(b: bool):
    <CURSOR>ready = 1
    if b:
        f(False)
        raise ValueError
    return 1
",
                seen("b", true)
            ),
            NOTHING
        );
    }

    #[test]
    fn a_type_checking_block_does_not_run() {
        // imported where the function sees it only once it runs, through its module, and in the
        // function itself
        for (outside, inside, test) in [
            ("from typing import TYPE_CHECKING", "pass", "TYPE_CHECKING"),
            ("import typing", "pass", "typing.TYPE_CHECKING"),
            ("", "from typing import TYPE_CHECKING", "TYPE_CHECKING"),
        ] {
            let source = format!(
                "\
{outside}

def f(b: bool):
    <CURSOR>{inside}
    if {test}:
        pass
    else:
        return 1
    raise ValueError
"
            );
            assert_eq!(endings(&source, seen("b", true)), NOTHING, "{source}");
        }
    }

    #[test]
    fn a_call_that_never_returns_is_reported_where_a_try_catches_it() {
        assert_eq!(
            endings(
                "\
import sys

def f(b: bool):
    <CURSOR>ready = 1
    try:
        sys.exit()
    except SystemExit:
        raise ValueError
",
                Vec::new()
            ),
            // what `sys.exit` raises is not known, so neither is the handler
            ["sys.exit(): never returns"]
        );
    }

    #[test]
    fn the_other_side_of_a_coalesce_is_reached_only_from_none() {
        let source = "\
def f(x: int | None):
    <CURSOR>ready = 1
    y = x ?? raise ValueError
    raise KeyError
";
        assert_eq!(
            endings(source, vec![("x", Observed::IsNone)]),
            ["raise ValueError: will raise"]
        );
        assert_eq!(
            endings(source, vec![("x", Observed::IsInt("0".to_string()))]),
            ["raise KeyError: will raise"]
        );
        assert_eq!(endings(source, Vec::new()), NOTHING);
    }

    #[test]
    fn a_raise_written_as_an_expression_is_reported() {
        assert_eq!(
            endings(
                "\
def f(b: bool):
    <CURSOR>ready = 1
    x = b and raise ValueError
",
                seen("b", true)
            ),
            ["raise ValueError: will raise"]
        );
    }

    /// what the checker takes for granted of a program nobody runs is not what this one holds
    #[test]
    fn a_condition_is_decided_only_by_what_the_program_is_known_to_hold() {
        for source in [
            // the call is what changes it
            "\
class C:
    x: int | None = None
    def load(self) -> None: ...
    def f(self):
        if self.x is None:
            <CURSOR>self.load()
            assert self.x is not None
",
            "\
class C:
    def run(self) -> None: ...
    def f(self):
        <CURSOR>self.done = False
        self.run()
        if not self.done:
            raise ValueError
",
            "\
def fill(d: dict[str, int | None]) -> None: ...
def f(d: dict[str, int | None]):
    <CURSOR>d['a'] = None
    fill(d)
    assert d['a'] is not None
",
            "\
cache: int | None = None
def fill() -> None:
    global cache
    cache = 1
def f():
    if cache is None:
        <CURSOR>fill()
        assert cache is not None
",
            // the python that runs is not the one the project is configured for
            "\
import sys
def f():
    <CURSOR>ready = 1
    if sys.version_info >= (3, 8):
        raise ValueError
",
            "\
import sys
NEW = sys.version_info >= (3, 8)
def f():
    <CURSOR>ready = 1
    if NEW:
        raise ValueError
",
            "\
import sys
def f():
    <CURSOR>if sys.version_info >= (3, 8):
        x = 1
    else:
        x = 2
    if x == 1:
        raise ValueError
",
            // `TYPE_CHECKING`, out of sight of the condition
            "\
from typing import TYPE_CHECKING
def f():
    <CURSOR>x = 1 if TYPE_CHECKING else 2
    if x == 1:
        raise ValueError
",
            "\
from typing import TYPE_CHECKING
def f():
    <CURSOR>match TYPE_CHECKING:
        case True:
            raise ValueError
",
            "\
from typing import TYPE_CHECKING
def fail():
    if TYPE_CHECKING:
        raise ValueError
def f():
    <CURSOR>fail()
",
            "\
from typing import TYPE_CHECKING
def checking():
    return TYPE_CHECKING
def f():
    <CURSOR>if checking():
        raise ValueError
",
        ] {
            assert_eq!(endings(source, Vec::new()), NOTHING, "{source}");
        }
    }

    #[test]
    fn a_name_another_function_rebinds_is_known_until_something_runs() {
        let source = |between: &str| {
            format!(
                "\
def f(b: bool):
    b = b
    def on():
        nonlocal b
        b = True
    <CURSOR>{between}
    if not b:
        raise ValueError
"
            )
        };
        assert_eq!(endings(&source("on()"), seen("b", false)), NOTHING);
        assert_eq!(
            endings(&source("ready = 1"), seen("b", false)),
            ["raise ValueError: will raise"]
        );
    }

    #[test]
    fn what_is_assigned_after_the_stop_decides_a_condition() {
        assert_eq!(
            endings(
                "\
def f(b: bool):
    <CURSOR>if b:
        size = 1
    else:
        size = 2
    if size + 1 == 2:
        raise ValueError
",
                seen("b", true)
            ),
            ["raise ValueError: will raise"]
        );
    }

    /// what a body says of a function holds of the call only where nothing can have put another
    /// function in its place
    #[test]
    fn a_function_that_may_not_be_the_one_called_is_not_believed() {
        for source in [
            "\
class C:
    def __call__(self):
        raise ValueError
def f(c: C):
    <CURSOR>c()
",
            "\
class C:
    @staticmethod
    def fail():
        raise ValueError
    def f(self):
        fail = self.fail
        <CURSOR>fail()
",
            "\
import sys
def f(on_error=sys.exit):
    <CURSOR>on_error()
",
            "\
def swallow[F](fn: F) -> F: ...
@swallow
def fail():
    raise ValueError
def f():
    <CURSOR>fail()
",
            "\
def wrap[F](fn: F) -> F: ...
def fail():
    raise ValueError
fail = wrap(fail)
def f():
    <CURSOR>fail()
",
            "\
def fail():
    raise ValueError
def replace():
    global fail
    fail = lambda: 1
def f():
    <CURSOR>fail()
",
            "\
from typing import TYPE_CHECKING
if TYPE_CHECKING:
    def fail():
        raise ValueError
else:
    def fail():
        return 1
def f():
    <CURSOR>fail()
",
        ] {
            assert_eq!(endings(source, Vec::new()), NOTHING, "{source}");
        }
        // a parameter whose type is written is held to it by every caller
        assert_eq!(
            endings(
                "\
from typing import Callable, Never
def f(on_error: Callable[[], Never]):
    <CURSOR>on_error()
",
                Vec::new()
            ),
            ["on_error(): never returns"]
        );
    }

    #[test]
    fn an_exception_is_named_only_where_the_raise_can_raise_it() {
        let functions = "\
from typing import Never

class Needs(Exception):
    def __init__(self, x: int): ...

class Raises(Exception):
    def __init__(self):
        raise KeyError

class Other(Exception):
    def __new__(cls):
        return KeyError()

class Fine(Exception):
    def __init__(self, x: int):
        self.x = x

def not_one():
    raise 1

def needs():
    raise Needs

def raises():
    raise Raises()

def other():
    raise Other()

def fine():
    raise Fine(1)

def loop():
    while True:
        pass

def loops() -> Never raises KeyError:
    loop()
";
        for (call, label) in [
            ("not_one()", "never returns"),
            ("needs()", "never returns"),
            ("other()", "never returns"),
            ("fine()", "will raise Fine"),
            ("loops()", "never returns"),
        ] {
            let source = format!("{functions}\ndef f():\n    <CURSOR>x = {call}\n");
            assert_eq!(endings(&source, Vec::new()), [format!("{call}: {label}")]);
        }
        // making the exception raises, so the `raise` is not what ends this
        assert_eq!(
            endings(
                &format!("{functions}\ndef f():\n    <CURSOR>x = raises()\n"),
                Vec::new()
            ),
            NOTHING
        );
        // working the message out comes first
        assert_eq!(
            endings(
                "\
def text() -> str: ...
def f():
    <CURSOR>ready = 1
    try:
        assert False, text()
    except KeyError:
        pass
",
                Vec::new()
            ),
            NOTHING
        );
    }

    #[test]
    fn an_operation_that_may_fail_with_or_without_the_observation_leaves_what_follows_open() {
        for operation in ["print(x + 1)", "a, b = x", "x[0] = 1", "x += 1"] {
            let source = format!(
                "\
def f(x: int | None):
    <CURSOR>ready = 1
    {operation}
    raise ValueError
"
            );
            assert_eq!(
                endings(&source, vec![("x", Observed::IsNone)]),
                NOTHING,
                "{operation}"
            );
        }
    }

    #[test]
    fn making_or_entering_something_that_never_returns_leaves_what_follows_open() {
        for source in [
            "\
class C:
    def __init__(self):
        raise KeyError
def f():
    <CURSOR>C()
    raise ValueError
",
            "\
from typing import Never
class C:
    def __enter__(self) -> Never: ...
    def __exit__(self, *args: object) -> None: ...
def f(c: C):
    <CURSOR>ready = 1
    with c:
        raise ValueError
",
        ] {
            assert_eq!(endings(source, Vec::new()), NOTHING, "{source}");
        }
    }

    #[test]
    fn leaving_a_manager_may_raise_something_else() {
        assert_eq!(
            endings(
                "\
class C:
    def __enter__(self) -> None: ...
    def __exit__(self, *args: object) -> None: ...
def f(c: C):
    try:
        with c:
            <CURSOR>ready = 1
            raise ValueError
    except ValueError:
        raise RuntimeError
    except KeyError:
        return 1
",
                Vec::new()
            ),
            ["raise ValueError: will raise"]
        );
    }

    /// `OSError(2, ...)` is a `FileNotFoundError`
    #[test]
    fn an_exception_that_may_be_a_subclass_leaves_the_handler_open() {
        assert_eq!(
            endings(
                "\
def f():
    <CURSOR>ready = 1
    try:
        raise OSError(2, 'no')
    except FileNotFoundError:
        return 1
    except OSError:
        raise ValueError
",
                Vec::new()
            ),
            ["raise OSError(2, 'no'): will raise"]
        );
    }

    #[test]
    fn a_handler_is_known_only_where_its_classes_are() {
        for (class, rest) in [
            ("(KeyError if c else ValueError,)", NOTHING),
            (
                "(KeyError, ValueError)",
                &["raise RuntimeError: will raise"][..],
            ),
        ] {
            let source = format!(
                "\
def f(c: bool):
    <CURSOR>ready = 1
    try:
        raise ValueError
    except {class}:
        raise RuntimeError
    except ValueError:
        return 1
"
            );
            let mut expected = vec!["raise ValueError: will raise"];
            expected.extend(rest);
            assert_eq!(endings(&source, Vec::new()), expected, "{class}");
        }
    }

    #[test]
    fn a_default_is_worked_out_by_the_call_and_not_by_the_definition() {
        assert_eq!(
            endings(
                "\
import sys
def f():
    <CURSOR>def g(a: int = sys.exit()):
        return a
    return g
",
                Vec::new()
            ),
            NOTHING
        );
    }

    #[test]
    fn what_was_observed_is_forgotten_once_it_may_have_changed() {
        for (source, observations) in [
            // another object
            (
                "\
class C:
    done: bool = False
def f(c: C, other: C):
    c.done = True
    <CURSOR>c = other
    if c.done:
        raise ValueError
",
                seen("c.done", true),
            ),
            // a name of an outer scope, which any function may assign
            (
                "\
running = False
def stop() -> None:
    global running
    running = False
def f():
    global running
    running = True
    <CURSOR>stop()
    if running:
        raise ValueError
",
                seen("running", true),
            ),
            // the call ends, and changes something first
            (
                "\
class C:
    open: bool = False
    def f(self):
        self.open = True
        <CURSOR>ready = 1
        try:
            shut(self)
        finally:
            if self.open:
                raise ValueError
def shut(c: C):
    c.open = False
    raise KeyError
",
                seen("self.open", true),
            ),
            // a property whose value is known runs all the same
            (
                "\
from typing import Literal
class C:
    fresh: bool = False
    @property
    def kind(self) -> Literal['a']:
        self.fresh = False
        return 'a'
    def f(self):
        self.fresh = True
        <CURSOR>kind = self.kind
        if self.fresh:
            raise ValueError
",
                seen("self.fresh", true),
            ),
        ] {
            assert_eq!(
                endings(source, observations)
                    .into_iter()
                    .filter(|found| found.starts_with("raise ValueError"))
                    .collect::<Vec<_>>(),
                NOTHING,
                "{source}"
            );
        }
    }

    #[test]
    fn a_member_of_an_enum_is_settled_and_an_attribute_that_holds_one_is_not() {
        let source = |test: &str| {
            format!(
                "\
from enum import Enum
class Mode(Enum):
    A = 1
    B = 2
class Config:
    mode: Mode = Mode.A
def switch() -> None:
    Config.mode = Mode.B
def f():
    if Config.mode is Mode.A:
        <CURSOR>mode = Mode.A
        switch()
        assert {test}
"
            )
        };
        assert_eq!(
            endings(&source("Config.mode is Mode.B"), Vec::new()),
            NOTHING
        );
        assert_eq!(
            endings(&source("mode is Mode.B"), Vec::new()),
            ["assert mode is Mode.B: will raise AssertionError"]
        );
    }

    #[test]
    fn a_class_that_answers_for_its_instances_decides_nothing() {
        assert_eq!(
            endings(
                "\
from numbers import Number
def f(x: bool):
    <CURSOR>match x:
        case Number():
            return 1
        case _:
            raise ValueError
",
                seen("x", true)
            ),
            NOTHING
        );
    }

    #[test]
    fn a_constructor_that_may_fail_leaves_the_handler_open() {
        let source = |class: &str, raised: &str| {
            format!(
                "\
codes: dict[str, int] = {{}}
class Own(Exception):
    def __init__(self):
        self.code = codes['e']
class Plain(Exception): ...
def f():
    <CURSOR>ready = 1
    try:
        raise {raised}
    except {class}:
        raise ValueError
    except KeyError:
        return 1
"
            )
        };
        assert_eq!(
            endings(&source("Own", "Own"), Vec::new()),
            ["raise Own: will raise"]
        );
        for raised in ["Plain", "Plain()", "Plain('no')"] {
            assert_eq!(
                endings(&source("Plain", raised), Vec::new()),
                [
                    format!("raise {raised}: will raise"),
                    "raise ValueError: will raise".to_string()
                ]
            );
        }
    }

    /// an operand python does not get to says nothing of the condition
    #[test]
    fn a_condition_is_decided_by_the_operands_it_gets_to() {
        for (test, value) in [("b and check()", false), ("b and check()", true)] {
            let source = format!(
                "\
def check() -> bool: ...
def f(b: bool):
    <CURSOR>x = 1 if ({test}) else 2
    if {test}:
        return 1
    raise ValueError
"
            );
            assert_eq!(
                endings(&source, seen("b", value)),
                if value {
                    NOTHING
                } else {
                    &["raise ValueError: will raise"]
                },
                "{test}"
            );
        }
    }

    #[test]
    fn a_type_test_written_with_is_decides_a_condition() {
        assert_eq!(
            endings(
                "\
def f(x: int | str):
    <CURSOR>if x is int:
        raise ValueError
",
                vec![("x", Observed::IsInt("5".to_string()))]
            ),
            ["raise ValueError: will raise"]
        );
    }

    #[test]
    fn an_assignment_that_builds_on_another_decides_a_condition() {
        assert_eq!(
            endings(
                "\
def f():
    <CURSOR>size = 1
    size += 1
    if size == 2:
        raise ValueError
",
                Vec::new()
            ),
            ["raise ValueError: will raise"]
        );
    }

    /// `Perm.READ & Perm.WRITE` is worked out by a method of `Perm`
    #[test]
    fn arithmetic_on_members_of_an_enum_decides_nothing() {
        for test in [
            "perm & Perm.WRITE",
            "perm & ~Perm.READ",
            "(perm | Perm.WRITE) == Perm.READ",
        ] {
            assert_eq!(
                endings(
                    &format!(
                        "\
from enum import IntFlag
class Perm(IntFlag):
    READ = 1
    WRITE = 2
def f():
    <CURSOR>perm = Perm.READ
    if {test}:
        raise ValueError
    raise KeyError
"
                    ),
                    Vec::new()
                ),
                NOTHING,
                "{test}"
            );
        }
    }

    #[test]
    fn nothing_is_said_past_an_operation_that_fails() {
        for operation in [
            "print(f'{x:.2f}')",
            // hidden from the reader, and from nothing the program does
            "x.real  # type: ignore",
            "x.real  # ty: ignore",
            "x.real  # ty: ignore[missing-attribute, missing-union-attribute]",
            "import nowhere_to_be_found",
            "from os import nowhere_to_be_found",
            "for a, b in [(1, 2, 3)]: pass",
            "match 1:\n        case Nope(): pass\n        case _: pass",
            "match 1:\n        case int(a, b): pass\n        case _: pass",
            "class C:\n        y: Nope = 1",
            "def g(y: Nope): ...",
            "reveal_type(1)",
            "y = 'a' cast! int",
        ] {
            assert_eq!(
                endings(
                    &format!(
                        "\
def f(x: float | None):
    <CURSOR>{operation}
    raise ValueError
"
                    ),
                    vec![("x", Observed::IsNone)]
                ),
                NOTHING,
                "{operation}"
            );
        }
        assert_eq!(
            endings(
                "\
from typing import no_type_check
@no_type_check
def f(x: float | None):
    <CURSOR>x.real
    raise ValueError
",
                vec![("x", Observed::IsNone)]
            ),
            NOTHING
        );
    }

    /// `ExceptionGroup('', [])` is a `ValueError`
    #[test]
    fn an_exception_that_inspects_its_arguments_leaves_the_handler_open() {
        for raised in [
            "ExceptionGroup('no', errors)",
            "SyntaxError('no', info)",
            "KeyError(**info)",
        ] {
            let class = raised.split('(').next().unwrap_or(raised);
            assert_eq!(
                endings(
                    &format!(
                        "\
def f(errors: list[Exception], info):
    <CURSOR>try:
        raise {raised}
    except {class}:
        raise RuntimeError
    except Exception:
        return 1
"
                    ),
                    Vec::new()
                ),
                [format!("raise {raised}: will raise")]
            );
        }
    }

    #[test]
    fn a_context_manager_that_never_exits_is_not_got_past() {
        assert_eq!(
            endings(
                "\
class C:
    def __enter__(self): ...
    def __exit__(self, *args: object):
        raise OSError
def f():
    <CURSOR>with C():
        ready = 1
    raise ValueError
",
                Vec::new()
            ),
            NOTHING
        );
    }

    /// the checker looks for abstract methods only where it would report them
    #[test]
    fn a_failure_the_checker_would_not_report_is_known_too() {
        assert_eq!(
            endings(
                "\
from abc import ABC, abstractmethod
from typing import no_type_check
class A(ABC):
    @abstractmethod
    def g(self) -> int: ...
@no_type_check
def f():
    <CURSOR>A()
    raise ValueError
",
                Vec::new()
            ),
            NOTHING
        );
    }

    /// the sources of `cases` in which something starting with `ending` is claimed
    fn claiming<'a>(cases: &[(&'a str, Vec<(&str, Observed)>)], ending: &str) -> Vec<&'a str> {
        cases
            .iter()
            .filter(|(source, observations)| {
                endings(source, observations.clone())
                    .iter()
                    .any(|found| found.starts_with(ending))
            })
            .map(|(source, _)| *source)
            .collect()
    }

    fn unobserved<'a>(sources: &[&'a str]) -> Vec<(&'a str, Vec<(&'static str, Observed)>)> {
        sources.iter().map(|source| (*source, Vec::new())).collect()
    }

    /// the checker keeps `self.handler` narrowed over the call that replaces it
    #[test]
    fn a_method_is_that_of_what_the_place_still_holds() {
        let classes = "\
from typing import Never
class Quits:
    def stop(self) -> Never: raise SystemExit
    async def stop_later(self) -> Never: raise SystemExit
class Stays:
    def stop(self) -> int: return 1
    async def stop_later(self) -> int: return 1
class Service:
    handler: Quits | Stays = Quits()
    quits: Quits = Quits()
    def __init__(self) -> None:
        self.made = Quits()
    def swap(self) -> None: self.handler = Stays()
    @property
    def named(self) -> Quits: return self.quits
";
        let stale: Vec<String> = [
            "\
    def f(self):
        if isinstance(self.handler, Quits):
            <CURSOR>self.swap()
            self.handler.stop()
",
            "\
    def f(self):
        <CURSOR>self.handler = Quits()
        self.swap()
        self.handler.stop()
",
            "\
    async def f(self):
        <CURSOR>self.handler = Quits()
        self.swap()
        await self.handler.stop_later()
",
            "\
    def f(self):
        self.handler = Quits()
        <CURSOR>handler = self.swap() or self.handler
        handler.stop()
",
            // before the stop as well
            "\
    def f(self):
        self.handler = Quits()
        self.swap()
        handler = self.handler
        <CURSOR>handler.stop()
",
        ]
        .into_iter()
        .map(|method| format!("{classes}{method}"))
        .collect();
        let stale: Vec<&str> = stale.iter().map(String::as_str).collect();
        for call in ["self.handler.stop", "await self.handler", "handler.stop"] {
            assert_eq!(claiming(&unobserved(&stale), call), NOTHING);
        }

        // nothing declares `made`, a property is worked out by code, and the class `super()` goes
        // on to is up to a subclass
        for call in ["self.made.stop()", "self.named.stop()", "super().stop()"] {
            let source = format!(
                "{classes}class Later(Service, Quits):\n    def f(self):\n        <CURSOR>ready = 1\n        {call}\n"
            );
            assert_eq!(endings(&source, Vec::new()), NOTHING, "{call}");
        }
        for call in ["self.quits.stop()", "Quits().stop()"] {
            assert_eq!(
                endings(
                    &format!(
                        "{classes}    def f(self):\n        <CURSOR>self.swap()\n        {call}\n"
                    ),
                    Vec::new()
                ),
                [format!("{call}: will raise SystemExit")]
            );
        }
        for source in [
            "\
def f(quits: Quits):
    <CURSOR>ready = 1
    quits.stop()
",
            "\
def f():
    quits = Quits()
    <CURSOR>ready = 1
    quits.stop()
",
            "\
def f():
    <CURSOR>quits = Quits()
    quits.stop()
",
            "\
quits: Quits = Quits()
def f():
    <CURSOR>quits.stop()
",
        ] {
            assert_eq!(
                endings(&format!("{classes}{source}"), Vec::new()),
                ["quits.stop(): will raise SystemExit"],
                "{source}"
            );
        }
        assert_eq!(
            endings(
                "\
import argparse
def f():
    parser = argparse.ArgumentParser()
    <CURSOR>parser.error('no')
",
                Vec::new()
            ),
            ["parser.error('no'): never returns"]
        );
    }

    /// the type of what is not declared is that of what it was given, which may be stale itself
    #[test]
    fn a_method_of_what_was_given_what_may_have_changed_is_not_known() {
        let classes = "\
from typing import Never, TYPE_CHECKING
class Quits:
    def stop(self) -> Never: raise SystemExit
class Stays:
    def stop(self) -> int: return 1
class Service:
    handler: Quits | Stays = Stays()
    def swap(self) -> None: self.handler = Stays()
    def __init__(self) -> None:
        self.handler = Quits()
        self.swap()
        self.kept = self.handler
    def make(self):
        self.handler = Quits()
        self.swap()
        return self.handler
";
        let sources = [
            "def f(service: Service):\n    <CURSOR>ready = 1\n    service.kept.stop()\n",
            "def f(service: Service):\n    <CURSOR>ready = 1\n    service.make().stop()\n",
            "def f(handler=Quits()):\n    <CURSOR>ready = 1\n    handler.stop()\n",
            "\
def f():
    if TYPE_CHECKING: handler = Quits()
    else: handler = Stays()
    <CURSOR>ready = 1
    handler.stop()
",
            "\
if TYPE_CHECKING: handler = Quits()
else: handler = Stays()
def f():
    <CURSOR>handler.stop()
",
        ]
        .map(|source| format!("{classes}{source}"));
        let sources: Vec<&str> = sources.iter().map(String::as_str).collect();
        for call in ["service.", "handler.stop"] {
            assert_eq!(claiming(&unobserved(&sources), call), NOTHING);
        }
    }

    #[test]
    fn a_manager_that_may_have_been_replaced_may_swallow() {
        assert_eq!(
            claiming(
                &unobserved(&["\
class Swallows:
    def __enter__(self) -> None: ...
    def __exit__(self, *args: object) -> bool: return True
class Plain:
    def __enter__(self) -> None: ...
    def __exit__(self, *args: object) -> None: ...
class C:
    manager: Swallows | Plain = Plain()
    def swap(self) -> None: self.manager = Swallows()
def fail(c: C):
    c.manager = Plain()
    c.swap()
    with c.manager:
        raise KeyError
def f(c: C):
    <CURSOR>fail(c)
"]),
                "fail(c)"
            ),
            NOTHING
        );
    }

    #[test]
    fn an_overload_is_known_only_where_its_arguments_are() {
        let need = "\
from typing import Literal, Never, TYPE_CHECKING, overload
class C:
    value: int | None = None
    def load(self) -> None: self.value = 1
    @overload
    def need(self, x: None) -> Never: ...
    @overload
    def need(self, x: int) -> int: ...
    def need(self, x: int | None) -> int:
        if x is None: raise ValueError
        return x
@overload
def unless(x: Literal[True]) -> Never: ...
@overload
def unless(x: Literal[False]) -> int: ...
def unless(x: bool) -> int:
    if x: raise ValueError
    return 1
";
        for (body, call) in [
            (
                "\
def f(c: C):
    c.value = None
    <CURSOR>c.load()
    c.need(c.value)
",
                "c.need",
            ),
            (
                "\
def f(c: C):
    if c.value is None:
        <CURSOR>c.load()
        return c.need(x=c.value)
",
                "c.need",
            ),
            (
                "\
def f():
    <CURSOR>unless(TYPE_CHECKING)
",
                "unless",
            ),
        ] {
            let source = format!("{need}{body}");
            assert_eq!(claiming(&unobserved(&[&source]), call), NOTHING);
        }
        for (body, call, observations) in [
            (
                "def f(c: C):\n    <CURSOR>c.need(None)\n",
                "c.need(None)",
                Vec::new(),
            ),
            (
                "def f(c: C, x: int | None):\n    <CURSOR>c.need(x)\n",
                "c.need(x)",
                vec![("x", Observed::IsNone)],
            ),
        ] {
            assert_eq!(
                endings(&format!("{need}{body}"), observations),
                [format!("{call}: never returns")]
            );
        }
    }

    /// `T` is solved to `Never` for want of anything to solve it to
    #[test]
    fn a_method_that_returns_what_its_class_is_of_returns() {
        let class = "\
from typing import Never
class Box[T]:
    def __init__(self, *items: T): self.items = list(items)
    def put(self, item: object) -> None: self.items.append(item)
    def get(self) -> T: return self.items[0]
    async def get_later(self) -> T: return self.items[0]
    def stop(self) -> Never: raise ValueError
def make() -> Box[Never]: ...
";
        for (body, call) in [
            (
                "def f():\n    box = Box()\n    <CURSOR>box.put(1)\n    box.get()\n",
                "box.get",
            ),
            (
                "async def f():\n    box = Box()\n    <CURSOR>box.put(1)\n    await box.get_later()\n",
                "await",
            ),
            ("def f():\n    <CURSOR>make().get()\n", "make().get"),
            ("def f():\n    <CURSOR>[].pop()\n", "[].pop"),
        ] {
            let source = format!("{class}{body}");
            assert_eq!(claiming(&unobserved(&[&source]), call), NOTHING);
        }
        assert_eq!(
            endings(
                &format!("{class}def f(box: Box[int]):\n    <CURSOR>box.stop()\n"),
                Vec::new()
            ),
            ["box.stop(): will raise ValueError"]
        );
    }

    #[test]
    fn a_name_of_a_scope_outside_may_have_no_value_yet() {
        let read = |before: &str, after: &str| {
            format!(
                "\
import sys
{before}
def f():
    <CURSOR>try:
        helper
    except NameError:
        return 1
    raise ValueError
{after}
"
            )
        };
        let sources = [
            read("helper: list[int]", ""),
            read("if sys.argv:\n    helper = 1", ""),
            read("if sys.argv:\n    def helper() -> None: ...", ""),
            read("def helper() -> None: ...\ndel helper", ""),
            read(
                "def helper() -> None: ...\ndef drop():\n    global helper\n    del helper\ndrop()",
                "",
            ),
            read("", "f()\ndef helper() -> None: ..."),
            read("", "").replace("helper", "ExceptionGroup"),
            "\
def outer():
    def f():
        <CURSOR>try:
            later
        except NameError:
            return 1
        raise ValueError
    f()
    later = 1
"
            .to_string(),
            "\
def outer():
    <CURSOR>try:
        def f(x: Later) -> None: ...
    except NameError:
        return 1
    raise ValueError
outer()
class Later: ...
"
            .to_string(),
        ];
        let sources: Vec<&str> = sources.iter().map(String::as_str).collect();
        assert_eq!(claiming(&unobserved(&sources), "raise ValueError"), NOTHING);

        for source in [
            read("helper = 1", ""),
            read("def helper() -> None: ...", ""),
            read("eager from os import getcwd as helper", ""),
            read("", "").replace("helper", "len"),
        ] {
            assert_eq!(
                endings(&source, Vec::new()),
                ["raise ValueError: will raise"],
                "{source}"
            );
        }
    }

    #[test]
    fn an_operation_can_fail_on_what_the_checker_only_believes_to_be_there() {
        let source = |operation: &str| {
            format!(
                "\
class A:
    def run(self) -> None: ...
class C:
    n: int | None = 1
    a: A | None = None
    def reset(self) -> None:
        self.n = None
        self.a = None
def f(c: C):
    c.n = 1
    c.a = A()
    <CURSOR>c.reset()
    n = c.n
    a = c.a
    try:
        {operation}
    except (TypeError, AttributeError):
        return 1
    raise ValueError
"
            )
        };
        let mut sources: Vec<String> = ["n + 1", "-n", "n < 2", "a.run", "c.a.run"]
            .into_iter()
            .map(source)
            .collect();
        // there or not depending on the python that runs
        // or something a subclass makes a property of
        for lookup in [
            "a.run",
            "a.runs",
            "enum.StrEnum",
            "asyncio.TaskGroup",
            "pathlib.Path.walk",
        ] {
            sources.push(format!(
                "\
eager import asyncio
eager import enum
eager import pathlib
class A:
    runs: int = 1
    def run(self) -> None: ...
def f(a: A):
    <CURSOR>try:
        {lookup}
    except AttributeError:
        return 1
    raise ValueError
"
            ));
        }
        let sources: Vec<&str> = sources.iter().map(String::as_str).collect();
        assert_eq!(claiming(&unobserved(&sources), "raise ValueError"), NOTHING);

        for operation in ["n + 1", "-n", "n < 2", "json.dumps"] {
            assert_eq!(
                endings(
                    &format!(
                        "\
eager import json
def f():
    <CURSOR>n = 1
    try:
        {operation}
    except (TypeError, AttributeError):
        return 1
    raise ValueError
"
                    ),
                    Vec::new()
                ),
                ["raise ValueError: will raise"],
                "{operation}"
            );
        }
    }

    #[test]
    fn a_descriptor_runs_whatever_it_gives_back() {
        let source = |kind: &str| {
            format!(
                "\
from functools import cached_property
def helper() -> None: ...
class Descriptor:
    def __get__(self, instance: 'C', owner: object = None):
        instance.fresh = False
        return helper
class C:
    fresh: bool = False
    {kind}
    def f(self):
        self.fresh = True
        <CURSOR>kind = self.kind
        if self.fresh:
            raise ValueError
"
            )
        };
        let sources = [
            source(
                "@property\n    def kind(self):\n        self.fresh = False\n        return int",
            ),
            source(
                "@property\n    def kind(self):\n        self.fresh = False\n        return helper",
            ),
            source(
                "@cached_property\n    def kind(self):\n        self.fresh = False\n        return int",
            ),
            source("kind = Descriptor()"),
        ];
        let cases: Vec<_> = sources
            .iter()
            .map(|source| (source.as_str(), seen("self.fresh", true)))
            .collect();
        assert_eq!(claiming(&cases, "raise ValueError"), NOTHING);
        assert_eq!(
            claiming(
                &unobserved(&["\
class C:
    @property
    def kind(self):
        [].pop()
        return int
    def f(self):
        <CURSOR>try:
            self.kind
        except IndexError:
            return 1
        raise ValueError
"]),
                "raise ValueError"
            ),
            NOTHING
        );
        // a subclass may make a property of a method
        let method = source("def kind(self) -> None: ...");
        assert_eq!(endings(&method, seen("self.fresh", true)), NOTHING);
    }

    /// an observed property says what one read of it gave
    #[test]
    fn an_observed_property_runs_when_it_is_read_again() {
        let class = "\
class C:
    open: bool = False
    @property
    def size(self) -> int:
        self.open = False
        return 1
    @size.setter
    def size(self, value: int) -> None: ...
    def f(self):
        self.size = 1
        self.open = True
";
        let read = format!(
            "{class}        <CURSOR>size = self.size\n        if self.open:\n            raise ValueError\n"
        );
        let compared = format!(
            "{class}        <CURSOR>ready = 1\n        if self.size == 1:\n            raise ValueError\n"
        );
        let observations = vec![
            ("self.open", Observed::IsBool(true)),
            ("self.size", Observed::IsInt("1".to_string())),
        ];
        assert_eq!(
            claiming(
                &[
                    (&read, observations.clone()),
                    (&compared, observations.clone())
                ],
                "raise ValueError"
            ),
            NOTHING
        );
    }

    /// a program that ends, or never gets to the clause, does not leave by the way the clause does
    #[test]
    fn a_finally_that_leaves_by_itself_may_not_be_reached() {
        let source = |body: &str, last: &str| {
            format!(
                "\
import os
def f(q: bool):
    <CURSOR>ready = 1
    for i in range(1):
        try:
            {body}
        finally:
            {last}
    raise ValueError
"
            )
        };
        let mut sources = Vec::new();
        for last in ["break", "continue"] {
            for body in ["os._exit(0)", "while q: pass", "yield 1"] {
                sources.push(source(body, last));
            }
        }
        let sources: Vec<&str> = sources.iter().map(String::as_str).collect();
        assert_eq!(claiming(&unobserved(&sources), "raise ValueError"), NOTHING);
        for last in ["break", "continue"] {
            assert_eq!(
                endings(&source("return 1", last), Vec::new()),
                ["raise ValueError: will raise"]
            );
        }
        // nor is that what a call to it is known to raise
        assert_eq!(
            endings(
                "\
import os
def leave():
    while True:
        try:
            os._exit(0)
        finally:
            break
    raise KeyError
def f():
    <CURSOR>leave()
",
                Vec::new()
            ),
            ["leave(): never returns"]
        );
    }

    /// each level used to be worked out twice for the one around it
    #[test]
    fn a_deeply_nested_condition_is_answered_in_time() {
        let mut test = "a".to_string();
        for depth in 0..40 {
            test = if depth % 2 == 0 {
                format!("(b or {test})")
            } else {
                format!("(a and not (b or {test}))")
            };
        }
        let source = format!(
            "\
def f(a: bool, b: bool):
    <CURSOR>ready = 1
    if {test} or a:
        raise ValueError
"
        );
        assert_eq!(
            endings(
                &source,
                vec![
                    ("a", Observed::IsBool(true)),
                    ("b", Observed::IsBool(false))
                ]
            ),
            ["raise ValueError: will raise"]
        );
    }

    /// a debugger names the line, and the function around it may be long gone
    #[test]
    fn a_stop_on_a_line_with_a_body_of_its_own_may_be_in_that() {
        for made in [
            "<CURSOR>hooks.append(lambda: 1)",
            "hooks.append(lambda x: (\n        <CURSOR>x + 1\n    ))",
            "<CURSOR>hooks.append(x for x in hooks)",
            "<CURSOR>def one(): return 1",
            "<CURSOR>if hooks: hooks.append(lambda: 1)",
        ] {
            let source = format!(
                "\
hooks: list[object] = []
def f():
    {made}
    raise ValueError
"
            );
            assert_eq!(endings(&source, Vec::new()), NOTHING, "{source}");
        }
        // the lambda is made here, and what runs in it is on the next line
        assert_eq!(
            endings(
                "\
hooks: list[object] = []
def f():
    <CURSOR>ready = lambda x: (
        x + 1
    )
    raise ValueError
",
                Vec::new()
            ),
            ["raise ValueError: will raise"]
        );
    }

    #[test]
    fn a_body_that_fails_before_its_raise_does_not_raise_that() {
        for body in [
            "raise ValueError('a' + 1)",
            "x = None\n    x.foo()\n    raise ValueError",
            "raise ValueError(missing)",
            "raise ValueError(a=1)",
        ] {
            let source = format!(
                "\
def fail():
    {body}
def f():
    <CURSOR>fail()
"
            );
            assert_eq!(endings(&source, Vec::new()), NOTHING, "{source}");
        }
        // nor in another file, whose failures nothing else asks about
        for (body, expected) in [
            ("raise ValueError('a' + 1)", None),
            (
                "raise ValueError('a')",
                Some("fail(): will raise ValueError"),
            ),
        ] {
            assert_eq!(
                beside(
                    &[("other.py", &format!("def fail():\n    {body}\n"))],
                    "from other import fail\ndef f():\n    <CURSOR>fail()\n",
                    Vec::new()
                )
                .into_iter()
                .find(|found| found.starts_with("fail()"))
                .as_deref(),
                expected
            );
        }
        // what it was given need not be what the call before it left there
        assert_eq!(
            claiming(
                &unobserved(&["\
class C:
    error: Exception | None = None
    def reset(self) -> None: self.error = None
    def fail(self):
        self.error = KeyError()
        self.reset()
        raise self.error
def fail():
    c = C()
    c.error = KeyError()
    c.reset()
    raise c.error
def f():
    <CURSOR>fail()
"]),
                "fail(): will raise"
            ),
            NOTHING
        );
        // it still does not get past its end, so nothing is said of what follows
        assert_eq!(
            endings(
                "\
class C:
    def __init__(self):
        raise KeyError('a' + 1)
def f():
    <CURSOR>C()
    raise ValueError
",
                Vec::new()
            ),
            NOTHING
        );
    }

    /// `B = True` is another name for `A = 1`, and so is any value equal to that of `A`
    #[test]
    fn members_of_an_enum_that_may_be_one_decide_nothing() {
        let source = |values: [&str; 2]| {
            format!(
                "\
from enum import Enum, auto
class E(Enum):
    A = {}
    B = {}
def f():
    <CURSOR>x = E.A
    if x is E.B:
        return 1
    raise ValueError
",
                values[0], values[1]
            )
        };
        for values in [
            ["1", "True"],
            ["0", "False"],
            ["1", "1.0"],
            ["[1]", "[1]"],
            ["(1, True)", "(1, 1)"],
        ] {
            assert_eq!(endings(&source(values), Vec::new()), NOTHING, "{values:?}");
        }
        for values in [["1", "2"], ["'a'", "'b'"], ["auto()", "auto()"]] {
            assert_eq!(
                endings(&source(values), Vec::new()),
                ["raise ValueError: will raise"],
                "{values:?}"
            );
        }
    }

    #[test]
    fn what_a_subclass_or_another_function_may_have_replaced_is_not_known() {
        let classes = "\
from typing import Never
class Quits:
    def stop(self) -> Never: raise SystemExit
class Stays:
    def stop(self) -> int: return 1
class Plain:
    def __enter__(self) -> None: ...
    def __exit__(self, *args: object) -> None: ...
class Swallows:
    def __enter__(self) -> None: ...
    def __exit__(self, *args: object) -> bool: return True
class Service:
    of_the_class = Quits()
    manager = Plain()
    def __init__(self) -> None:
        self.handler = Quits()
        self.stop = lambda: None
    def stop(self) -> Never: raise SystemExit
    def run(self):
        {body}
class Quiet(Service):
    of_the_class = Stays()
    manager = Swallows()
    def __init__(self) -> None: self.handler = Stays()
def replace(service): service.handler = Stays()
";
        for body in [
            "<CURSOR>self.handler.stop()",
            "<CURSOR>self.of_the_class.stop()",
            "<CURSOR>replace(self)\n        self.handler.stop()",
            "<CURSOR>self.stop()",
            "<CURSOR>with self.manager:\n            int('z')\n            raise ValueError",
        ] {
            let source = classes.replace("{body}", body);
            assert_eq!(endings(&source, Vec::new()), NOTHING, "{body}");
        }

        // a manager says that it does not swallow by what its `__exit__` is declared to return
        let with = |returns: &str| {
            format!(
                "\
class Manager:
    def __enter__(self): ...
    def __exit__(self, *args){returns}: ...
def f(manager: Manager):
    <CURSOR>ready = 1
    with manager:
        print()
        if True:
            raise ValueError
"
            )
        };
        assert_eq!(endings(&with(""), Vec::new()), NOTHING);
        // nothing is known about one that returns `Any`, which is only taken not to swallow
        for returns in [" -> Any", " -> Any | None"] {
            let source = format!("from typing import Any\n{}", with(returns));
            assert_eq!(endings(&source, Vec::new()), NOTHING, "{returns}");
        }
        assert_eq!(
            endings(&with(" -> None"), Vec::new()),
            ["raise ValueError: will raise"]
        );
    }

    /// `let id: UserId = text` calls `UserId.__from__(text)`
    #[test]
    fn a_conversion_runs_code_nobody_wrote() {
        let source = |statement: &str| {
            format!(
                "\
class UserId:
    init(let n: int)
    @classmethod
    def __from__(cls, value: str) -> Self:
        the_holder.fresh = False
        return cls(int(value))
class Holder:
    var fresh: bool = False
    var id: UserId = UserId(1)
    def f(self, text: str):
        self.fresh = True
        var id: UserId = UserId(1)
        <CURSOR>ready = 1
        {statement}
        if self.fresh:
            raise KeyError
let the_holder = Holder()
def take(id: UserId) -> None: ...
"
            )
        };
        let sources = [
            "let other: UserId = text",
            "id = text",
            "self.id = text",
            "take(text)",
            "take(id=text)",
            "let ids: list[UserId] = [text]",
            "let pair: tuple[UserId, int] = (text, 1)",
        ]
        .map(source);
        for source in &sources {
            assert_eq!(
                endings(source, seen("self.fresh", true)),
                NOTHING,
                "{source}"
            );
        }
        assert_eq!(
            endings(&source("let other: str = text"), seen("self.fresh", true)),
            ["raise KeyError: will raise"]
        );
        for statement in ["let id: UserId = text", "take(text)", "return text"] {
            let source = format!(
                "\
class UserId:
    @classmethod
    def __from__(cls, value: str) -> Self:
        raise ValueError
def take(id: UserId) -> None: ...
def f(text: str) -> UserId:
    <CURSOR>try:
        {statement}
    finally:
        print()
    raise KeyError
"
            );
            assert_eq!(endings(&source, Vec::new()), NOTHING, "{source}");
        }
    }

    /// an import of basedpython is made where what it imports is first read
    #[test]
    fn a_name_that_is_imported_when_it_is_read_may_fail_and_run_code() {
        let other = [("other.py", "def helper() -> None: ...\n")];
        let source = |import: &str, read: &str| {
            format!(
                "\
{import}
def f():
    <CURSOR>try:
        {read}
    except ImportError:
        return 1
    raise ValueError
"
            )
        };
        let changed = |import: &str, read: &str| {
            format!(
                "\
{import}
class C:
    fresh: bool = False
    def f(self):
        self.fresh = True
        <CURSOR>helper = {read}
        if self.fresh:
            raise ValueError
"
            )
        };
        for (import, read) in [
            ("import other", "other"),
            ("import other", "other.helper"),
            ("import other as another", "another"),
            ("from other import helper as another", "another"),
        ] {
            assert_eq!(
                beside(&other, &source(import, read), Vec::new()),
                NOTHING,
                "{import} {read}"
            );
            assert_eq!(
                beside(&other, &changed(import, read), seen("self.fresh", true))
                    .into_iter()
                    .filter(|found| found.contains("raise"))
                    .collect::<Vec<_>>(),
                NOTHING,
                "{import} {read}"
            );
        }
        for (import, read) in [
            ("eager import other", "other"),
            ("eager from other import helper as another", "another"),
        ] {
            assert_eq!(
                beside(&other, &source(import, read), Vec::new()),
                ["raise ValueError: will raise"],
                "{import} {read}"
            );
        }
    }

    #[test]
    fn a_name_of_a_module_is_there_for_every_other_to_assign() {
        let other = [(
            "other.py",
            "import main\ndef swap(): main.handler = main.Stays(); main.ready = True\n",
        )];
        let source = "\
from typing import Never
eager import other
class Quits:
    def stop(self) -> Never: raise SystemExit
class Stays:
    def stop(self) -> int: return 1
handler: Quits | Stays = Quits()
def f():
    if isinstance(handler, Quits):
        <CURSOR>other.swap()
        handler.stop()
";
        assert_eq!(beside(&other, source, Vec::new()), NOTHING);

        let of_the_module = |call: &str| {
            format!(
                "\
eager import other
ready = False
<CURSOR>{call}
if not ready:
    raise ValueError
"
            )
        };
        assert_eq!(
            beside(&other, &of_the_module("other.swap()"), seen("ready", false)),
            NOTHING
        );
        assert_eq!(
            beside(&other, &of_the_module("n = 1"), seen("ready", false)),
            ["raise ValueError: will raise"]
        );
    }

    /// a decorator may call the function, and the body of a class what is in it
    #[test]
    fn a_name_has_no_value_while_its_own_statement_runs() {
        for source in [
            "\
def now(f):
    f()
    return f
@now
def g():
    <CURSOR>try:
        g
    except NameError:
        return 1
    raise ValueError
",
            "\
class C:
    def make() -> int:
        <CURSOR>try:
            C
        except NameError:
            return 1
        raise ValueError
    made = make()
",
        ] {
            assert_eq!(endings(source, Vec::new()), NOTHING, "{source}");
        }
    }

    #[test]
    fn a_definition_that_may_not_be_made_is_not_what_its_name_means() {
        for source in [
            "\
import os
if os.environ.get('NOPE'):
    def abs(x): raise ValueError
def f():
    <CURSOR>abs(1)
",
            "\
def fail(): raise ValueError
fail.__code__ = (lambda: 1).__code__
def f():
    <CURSOR>fail()
",
        ] {
            assert_eq!(endings(source, Vec::new()), NOTHING, "{source}");
        }
        assert_eq!(
            claiming(
                &unobserved(&["\
import os
if os.environ.get('NOPE'):
    class TimeoutError(Exception): ...
def f():
    <CURSOR>try:
        raise TimeoutError
    except OSError:
        return 1
    except Exception:
        raise ValueError
"]),
                "raise ValueError"
            ),
            NOTHING
        );
    }

    /// each call of basedpython works out the defaults it needs
    #[test]
    fn a_default_that_never_returns_is_not_got_past() {
        let source = |default: &str| {
            format!(
                "\
import sys
def g(n: int = {default}) -> int:
    return n
def f():
    <CURSOR>g()
    raise ValueError
"
            )
        };
        assert_eq!(endings(&source("sys.exit(4)"), Vec::new()), NOTHING);
        assert_eq!(endings(&source("abs(sys.exit(4))"), Vec::new()), NOTHING);
        assert_eq!(
            endings(&source("4"), Vec::new()),
            ["raise ValueError: will raise"]
        );
    }

    /// an object of a class written in python may become one of another
    #[test]
    fn what_was_seen_of_an_object_lasts_until_something_runs() {
        let source = |call: &str| {
            format!(
                "\
class A:
    def become(self) -> None: self.__class__ = B
class B: ...
def f(x: A | B):
    <CURSOR>{call}
    if isinstance(x, A):
        raise ValueError
"
            )
        };
        let observations = || {
            vec![(
                "x",
                Observed::IsExactly(ClassName {
                    module: "main".to_string(),
                    qualname: "A".to_string(),
                }),
            )]
        };
        assert_eq!(endings(&source("x.become()"), observations()), NOTHING);
        assert_eq!(
            endings(&source("n = 1"), observations()),
            ["raise ValueError: will raise"]
        );
    }

    /// a comprehension runs in the frame of the function around it, so at a stop in one the frame
    /// has its variable under a name that may be one of the function's
    #[test]
    fn what_was_read_under_the_name_of_a_comprehension_is_not_the_functions() {
        let two = || Observed::IsInt("2".to_string());
        let source = |statement: &str, read: &str| {
            format!(
                "\
class P:
    var limit: int = 1
def g(value: object) -> object: return value
def f(x: int, p: P, z: int):
    {statement}
    if {read} == 2:
        raise ValueError
"
            )
        };
        for statement in [
            "<CURSOR>y = [g(x) for x in (2, 3)]",
            "<CURSOR>y = {g(x) for x in (2, 3)}",
            "<CURSOR>y = {x: g(x) for x in (2, 3)}",
            "<CURSOR>y = list(g(x) for x in (2, 3))",
            "<CURSOR>y = [g(x) for (a, [*b, x]) in g(z)]",
            "<CURSOR>y = [g(x) for a in g(z) for x in g(a)]",
            "<CURSOR>y = [[g(x) for x in g(a)] for a in g(z)]",
            "<CURSOR>y = [g(a) for a in [x for x in g(z)]]",
            // each line of one
            "y = [\n        <CURSOR>g(x)\n        for x in (2, 3)\n        if g(x)\n    ]",
            "y = [\n        g(x)\n        <CURSOR>for x in (2, 3)\n        if g(x)\n    ]",
            "y = [\n        g(x)\n        for x in (2, 3)\n        <CURSOR>if g(x)\n    ]",
            "<CURSOR>y = [\n        g(x)\n        for x in (2, 3)\n    ]",
            "y = [\n        g(x)\n        for x in (2, 3)\n    <CURSOR>]",
            "y = [\n        [\n            <CURSOR>g(a)\n            for a in g(x)\n        ]\n        for x in g(z)\n    ]",
        ] {
            let source = source(statement, "x");
            assert_eq!(endings(&source, vec![("x", two())]), NOTHING, "{source}");
            let found = at(&source, vec![("x", two())]);
            assert!(
                !found.iter().any(|found| found.starts_with("x == 2")),
                "{source} {found:?}"
            );
        }

        let dotted = source("<CURSOR>y = [g(p) for p in g(z)]", "p.limit");
        assert_eq!(at(&dotted, vec![("p.limit", two())]), NOTHING);

        for (statement, read) in [
            // another name
            ("<CURSOR>y = [g(x) for x in (2, 3)]", "z"),
            ("<CURSOR>y = [g(p.limit) for limit in (2, 3)]", "z"),
            // a comprehension that is over, or on another line of the statement
            ("y = [g(x) for x in (2, 3)]\n    <CURSOR>ready = 1", "x"),
            (
                "y = [\n        <CURSOR>1,\n        [g(x) for x in (2, 3)],\n    ]",
                "x",
            ),
        ] {
            let source = source(statement, read);
            let found = at(&source, vec![(read, two())]);
            assert!(
                found.contains(&format!("{read} == 2: = true"))
                    && found.contains(&"raise ValueError: will raise".to_string()),
                "{source} {found:?}"
            );
        }
    }

    /// a name is asked about for each use of it, and each use used to ask about each name in what
    /// the name was given
    #[test]
    fn a_name_built_of_itself_is_answered_in_time() {
        let lines =
            "    a = a - b - c + c\n    b = b - c - a + a\n    c = c - a - b + b\n".repeat(20);
        let before = format!(
            "\
def f(a: int, b: int, c: int):
{lines}    <CURSOR>ready = 1
    c.bit_length()
    raise ValueError
"
        );
        let after = format!(
            "\
def f(a: int, b: int, c: int):
    <CURSOR>ready = 1
{lines}    c.bit_length()
    raise ValueError
"
        );
        for source in [before, after] {
            assert_eq!(
                endings(&source, Vec::new()),
                ["raise ValueError: will raise"]
            );
        }
    }
}
