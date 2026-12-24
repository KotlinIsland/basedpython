//! Lowering for conversion sites.
//!
//! A conversion site is a position where the checker accepted a value that is
//! not assignable to the type declared there, because some conversion repairs
//! it. There are six, and ty resolves which one applies — this pass only emits
//! the call it was handed:
//!
//! ```text
//! report(celsius)         →  report(Fahrenheit.__from__(celsius))
//! v: Vec3 = [1.0, 2.0]    →  v: Vec3 = Vec3.__of__([1.0, 2.0])
//! report(celsius)         →  report((celsius).__into__())
//! on_click(handler)       →  on_click(_by_discard(handler))
//! self.value = value      →  self.value = Optional(value)
//! ```
//!
//! Which one it is never matters here: a conversion arrives as the text to put
//! on each side of the value, plus the module-level name that text references.
//! Resolving it in the checker is what keeps the emitted call and the type it
//! was accepted for from ever disagreeing (see `TypeInfo::call_conversions`).
//!
//! The pass also lowers a conversion dunder the *prelude* supplies when it is
//! written out by hand. Those members do not exist at runtime — the prelude
//! spells such a conversion as construction — so `frozenset.__of__(x)` becomes
//! `frozenset(x)` by having its `.__of__` deleted, which is the same call the
//! implicit site emits.

use ruff_python_ast::visitor::Visitor;
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::{Ranged, TextRange, TextSize};
use ty_python_semantic::{
    ConversionImport, ConversionInfo, ConversionRuntime, PreludeDunderReceiver,
};

use super::ast_driver::{Fragment, PassContext, TypeAwarePass};
use super::operand::Operand;
use super::source_util::parenthesized_end;
use crate::type_info::TypeInfo;

/// emit the conversion the checker resolved at every conversion site
pub(crate) struct ConversionPass<'a> {
    source: &'a str,
}

impl<'a> ConversionPass<'a> {
    pub(crate) fn new(source: &'a str) -> Self {
        Self { source }
    }
}

/// split `[start, end)` into the span without its final character and that
/// character's text. Used to keep a `Src` fragment from ending on a position
/// where a sibling insertion lives
fn shave_last_char(source: &str, start: TextSize, end: TextSize) -> (TextRange, String) {
    let text = &source[usize::from(start)..usize::from(end)];
    match text.chars().next_back() {
        Some(last) => (
            TextRange::new(start, end - TextSize::of(last)),
            last.to_string(),
        ),
        None => (TextRange::new(start, end), String::new()),
    }
}

/// the first character of `[start, limit)` and the position after it. Used to
/// keep a `Src` fragment from starting on a position where a sibling insertion
/// lives
fn shave_first_char(source: &str, start: TextSize, limit: TextSize) -> (String, TextSize) {
    let text = &source[usize::from(start)..usize::from(limit)];
    match text.chars().next() {
        Some(first) => (first.to_string(), start + TextSize::of(first)),
        None => (String::new(), start),
    }
}

impl TypeAwarePass for ConversionPass<'_> {
    fn lowering(&self) -> Option<super::ast_driver::Lowering> {
        Some(super::ast_driver::Lowering::Conversion)
    }

    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut collector = ConversionCollector {
            source: self.source,
            types,
            sites: Vec::new(),
            prelude_dunders: Vec::new(),
            instance_dunders: Vec::new(),
            function_depth: 0,
        };
        for stmt in stmts {
            collector.visit_stmt(stmt);
        }
        // a conversion dunder the prelude declares is spelled as construction, so
        // dropping the `.__of__` *is* the lowering — the receiver is already the
        // class the call has to reach, exactly as the source wrote it
        ctx.text_edits.extend(
            collector
                .prelude_dunders
                .iter()
                .map(|range| (*range, String::new())),
        );
        // reached through an instance there is no class to construct, and the
        // receiver cannot be evaluated twice to recover one. reported rather than
        // emitted: the member does not exist at runtime, so leaving the call
        // alone would raise `AttributeError` for something the checker accepted
        ctx.errors
            .extend(collector.instance_dunders.iter().map(|range| {
                format!(
                    "a conversion dunder of a builtin container is only reachable through the \
                     class itself; write the constructor, or spell the class (offset {})",
                    u32::from(range.start())
                )
            }));
        if collector.sites.is_empty() {
            return;
        }

        // where each module-level class this file declares is bound, so a
        // conversion that runs at import time can be checked against it
        let declarations: Vec<(String, TextRange)> = stmts
            .iter()
            .filter_map(|stmt| match stmt {
                Stmt::ClassDef(class) => Some((class.name.to_string(), class.range)),
                _ => None,
            })
            .collect();

        for site in collector.sites {
            let mut rejected = false;
            for (value_range, info) in &site.wraps {
                let ConversionInfo::Call {
                    referenced_name,
                    imports,
                    runtime,
                    ..
                } = info
                else {
                    // the checker accepted this site, so saying nothing would emit
                    // python that type-checks and never converts
                    let ConversionInfo::Rejected(reason) = info else {
                        continue;
                    };
                    ctx.errors.push(format!(
                        "{reason} (offset {})",
                        u32::from(value_range.start())
                    ));
                    rejected = true;
                    continue;
                };
                // a definition no module can supply, injected at the top of the
                // file. `required_imports` dedupes, so several sites needing the
                // same adapter still define it once
                match runtime {
                    Some(ConversionRuntime::DiscardReturn) => {
                        ctx.runtime.insert(crate::runtime::DISCARD);
                    }
                    Some(ConversionRuntime::Optional) => {
                        ctx.runtime.insert(crate::runtime::OPTIONAL);
                    }
                    None => {}
                }
                ctx.required_imports
                    .extend(imports.iter().map(ConversionImport::statement));
                // python binds a class name when its statement executes, so a
                // conversion that runs at import time cannot precede the class it
                // converts through. inside a function body the name is resolved at
                // call time, so order does not matter there — and an *imported*
                // name is bound by its own statement above every conversion
                if site.runs_at_import
                    && let Some(name) = referenced_name
                    && !imports.iter().any(|import| &import.alias == name)
                    && let Some((_, declared_at)) =
                        declarations.iter().find(|(declared, _)| declared == name)
                    && value_range.start() < declared_at.start()
                {
                    ctx.errors.push(format!(
                        "the conversion this value needs goes through `{name}`, which is \
                        declared later in the module (offset {}); move it above the \
                        conversion, or convert the value explicitly",
                        u32::from(value_range.start()),
                    ));
                    rejected = true;
                }
            }
            if rejected {
                continue;
            }

            // ONE edit spanning the whole argument list, not one per argument: a
            // peer pass that rewrites an argument outright (`x cast T`) claims
            // exactly the argument's range, and two replacements over the same
            // range collide — the loser is dropped silently. Claiming the enclosing
            // span makes every such edit strictly inside a `Src` fragment, where it
            // is materialized instead. Everything but the inserted calls passes
            // through as source, so comments and formatting survive
            let mut fragments: Vec<Fragment> = Vec::new();
            let mut cursor = site.claim_range.start();
            for (value_range, info) in &site.wraps {
                // No `Src` fragment may *end* exactly where another *begins*, or a
                // sibling zero-width insertion at that position is emitted twice —
                // once as the left span's end, once as the right span's start (see
                // `materialize_fragments`). An operand's boundaries are exactly such
                // positions: `x!` inserts `_force_unwrap(` at the operand's start and
                // its `)` at the end. So the punctuation character on each side of
                // the operand is copied as a literal, moving the `Src` boundary off
                // the insertion point
                let (lead, opening_punctuation) =
                    shave_last_char(self.source, cursor, value_range.start());
                fragments.push(Fragment::Src(lead));
                fragments.push(Fragment::Lit(opening_punctuation));
                let ConversionInfo::Call {
                    prefix,
                    suffix,
                    replaces_value,
                    ..
                } = info
                else {
                    continue;
                };
                fragments.push(Fragment::Lit(prefix.clone()));
                // the value passes through as source, so a peer pass rewriting
                // something inside it still lands — unless the conversion says it
                // replaces the value outright, which only an empty display does,
                // and one that writes nothing leaves the value where it is
                if prefix.is_empty() {
                    fragments.push(Fragment::Src(*value_range));
                } else if !replaces_value {
                    fragments.push(Fragment::Operand(Operand::element(value_range)));
                }
                fragments.push(Fragment::Lit(suffix.clone()));
                let (closing_punctuation, rest) =
                    shave_first_char(self.source, value_range.end(), site.claim_range.end());
                fragments.push(Fragment::Lit(closing_punctuation));
                cursor = rest;
            }
            fragments.push(Fragment::Src(TextRange::new(
                cursor,
                site.claim_range.end(),
            )));
            ctx.template_edits.push((site.claim_range, fragments));
        }
    }
}

/// the conversions one site needs, and whether that site runs at import time
struct SiteConversions {
    /// the span the edit claims: wide enough to strictly contain any peer edit
    /// over one of the wrapped values — a call's argument list from its `(`, or an
    /// annotated assignment's value together with the `=` before it — and ending at
    /// the last of them
    claim_range: TextRange,
    /// `(value range, conversion)` in source order
    wraps: Vec<(TextRange, ConversionInfo)>,
    runs_at_import: bool,
}

struct ConversionCollector<'a> {
    source: &'a str,
    types: &'a dyn TypeInfo,
    sites: Vec<SiteConversions>,
    /// the `.__of__` spans of conversion dunders written out by hand that the
    /// prelude supplies, which lower by being deleted
    prelude_dunders: Vec<TextRange>,
    /// the same reached through an instance, which has no lowering
    instance_dunders: Vec<TextRange>,
    /// how many function bodies enclose the node being visited. a call inside one
    /// resolves its names when the function runs, not when the module loads
    function_depth: usize,
}

impl<'ast> ast::visitor::Visitor<'ast> for ConversionCollector<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        // an annotated assignment, an attribute assignment, or a `return`: the
        // claim starts before the value (so a peer edit over it nests) and runs to
        // the last converted range
        let mut wraps = self.types.statement_conversions(stmt);
        if !wraps.is_empty() {
            wraps.sort_by_key(|(range, _)| range.start());
            let claim_start = match stmt {
                Stmt::AnnAssign(assignment) => assignment.annotation.range().end(),
                Stmt::Assign(assignment) => assignment
                    .targets
                    .last()
                    .map_or(stmt.range().start(), |target| target.range().end()),
                // `return <value>`: start inside the keyword so the span opens
                // before the value without depending on the whitespace between
                _ => stmt.range().start() + TextSize::of("return"),
            };
            let claim_end = wraps
                .last()
                .map_or(stmt.range().end(), |(range, _)| range.end());
            self.sites.push(SiteConversions {
                claim_range: TextRange::new(claim_start, claim_end),
                wraps,
                runs_at_import: self.function_depth == 0,
            });
        }
        if matches!(stmt, Stmt::FunctionDef(_)) {
            // the decorators and signature still run eagerly; only the body defers
            self.function_depth += 1;
            ast::visitor::walk_stmt(self, stmt);
            self.function_depth -= 1;
            return;
        }
        ast::visitor::walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Lambda(_) = expr {
            // a lambda body resolves its names when it is called, like a `def`
            self.function_depth += 1;
            ast::visitor::walk_expr(self, expr);
            self.function_depth -= 1;
            return;
        }
        if let Expr::Attribute(attribute) = expr {
            match self.types.prelude_conversion_dunder(attribute) {
                // from the end of the receiver through the attribute name: the
                // dot and any whitespace around it go with the member
                Some(PreludeDunderReceiver::Class) => self.prelude_dunders.push(TextRange::new(
                    parenthesized_end(self.source, &attribute.value, attribute.range().end()),
                    attribute.range().end(),
                )),
                Some(PreludeDunderReceiver::Instance) => {
                    self.instance_dunders.push(attribute.range());
                }
                None => {}
            }
        }
        if let Expr::Call(call) = expr {
            let mut wraps = self.types.call_conversions(call);
            if !wraps.is_empty() {
                wraps.sort_by_key(|(range, _)| range.start());
                // from the `(` to the last converted argument. what follows it is left
                // out: an argument a lowering adds before the `)` — a filled `context`
                // parameter, a trailing lambda's block — goes after the conversion, not
                // into it, and a rewrite of the call around the argument list still
                // passes the claim through whole
                let claim_end = wraps
                    .last()
                    .map_or(call.arguments.range().end(), |(range, _)| range.end());
                self.sites.push(SiteConversions {
                    claim_range: TextRange::new(call.arguments.range().start(), claim_end),
                    wraps,
                    runs_at_import: self.function_depth == 0,
                });
            }
        }
        ast::visitor::walk_expr(self, expr);
    }
}

#[cfg(test)]
mod tests {
    use indoc::indoc;

    use crate::{Config, transpile};

    fn check(input: &str) -> String {
        transpile(input, &Config::test_default()).unwrap()
    }

    /// a `__from__` on the target, and the three positions that reach it
    const TEMPERATURES: &str = "\
class Celsius:
    init(degrees: float)

class Fahrenheit:
    init(degrees: float)

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return Fahrenheit(value.degrees * 9 / 5 + 32)

";

    #[test]
    fn from_converts_a_call_argument() {
        let out = check(&format!(
            "{TEMPERATURES}def report(t: Fahrenheit) -> None: ...\n\nreport(Celsius(1.0))\n"
        ));
        assert!(
            out.contains("report(Fahrenheit.__from__(Celsius(1.0)))"),
            "got:\n{out}"
        );
    }

    /// a filled `context` parameter is an argument the lowering adds before the `)`, so
    /// it follows the converted argument rather than joining the conversion's call
    #[test]
    fn a_filled_context_argument_follows_a_converted_one() {
        let out = check(&format!(
            "{TEMPERATURES}def report(t: Fahrenheit, context unit: str): ...\n\n\
             context unit = \"F\"\nreport(Celsius(1.0))\n"
        ));
        assert!(
            out.contains("report(Fahrenheit.__from__(Celsius(1.0)), unit=unit)"),
            "got:\n{out}"
        );
    }

    /// a trailing lambda re-writes the call around its arguments to pass the block, and
    /// the arguments it passes through keep their conversions
    #[test]
    fn a_trailing_lambda_call_converts_its_arguments() {
        let out = check(&format!(
            "{TEMPERATURES}def report(t: Fahrenheit, then: () -> None): ...\n\n\
             report(Celsius(1.0)):\n    pass\n"
        ));
        assert!(
            out.contains("report(Fahrenheit.__from__(Celsius(1.0)), then=_trailing_lambda_0)"),
            "got:\n{out}"
        );
    }

    #[test]
    fn from_converts_an_annotated_assignment() {
        let out = check(&format!("{TEMPERATURES}x: Fahrenheit = Celsius(1.0)\n"));
        assert!(
            out.contains("x: Fahrenheit = Fahrenheit.__from__(Celsius(1.0))"),
            "got:\n{out}"
        );
    }

    #[test]
    fn from_converts_a_plain_assignment_to_a_declared_name() {
        let out = check(&format!(
            "{TEMPERATURES}x: Fahrenheit = Fahrenheit(1.0)\nx = Celsius(1.0)\n"
        ));
        assert!(
            out.contains("x = Fahrenheit.__from__(Celsius(1.0))"),
            "got:\n{out}"
        );
    }

    #[test]
    fn several_targets_convert_nothing() {
        // one value reaches both names, so there is no wrap that serves either
        let out = check(&format!(
            "{TEMPERATURES}x: Fahrenheit = Fahrenheit(1.0)\ny: Fahrenheit = Fahrenheit(1.0)\n\
             x = y = Fahrenheit(2.0)\n"
        ));
        assert!(out.contains("x = y = Fahrenheit(2.0)"), "got:\n{out}");
    }

    #[test]
    fn from_converts_a_return() {
        let out = check(&format!(
            "{TEMPERATURES}def make(c: Celsius) -> Fahrenheit:\n    return c\n"
        ));
        assert!(out.contains("return Fahrenheit.__from__(c)"), "got:\n{out}");
    }

    #[test]
    fn into_converts_through_the_source() {
        let out = check(indoc! {"
            class Kelvin:
                init(degrees: float)

            class Celsius:
                init(degrees: float)

                def __into__(self) -> Kelvin:
                    return Kelvin(self.degrees + 273.15)

            def report(k: Kelvin) -> None: ...

            report(Celsius(1.0))
        "});
        assert!(
            out.contains("report((Celsius(1.0)).__into__())"),
            "got:\n{out}"
        );
    }

    const METERS: &str = "\
class Meters:
    init(value: float)

    @classmethod
    def __of__(cls, value: int | float) -> Self:
        return Meters(float(value))

";

    #[test]
    fn of_converts_a_literal() {
        let out = check(&format!("{METERS}d: Meters = 5\n"));
        assert!(out.contains("d: Meters = Meters.__of__(5)"), "got:\n{out}");
    }

    #[test]
    fn of_converts_each_element_of_a_literal_collection() {
        let out = check(&format!("{METERS}xs: list[Meters] = [1, 2, 3]\n"));
        assert!(
            out.contains(
                "xs: list[Meters] = [Meters.__of__(1), Meters.__of__(2), Meters.__of__(3)]"
            ),
            "got:\n{out}"
        );
    }

    #[test]
    fn of_leaves_a_non_literal_alone() {
        // a name holding the same value is not a literal, so nothing converts and
        // the assignment keeps its ordinary error
        let out = transpile(
            &format!("{METERS}n = 5\nd: Meters = n\n"),
            &Config::test_default(),
        );
        assert!(
            out.is_err() || !out.as_ref().unwrap().contains("__of__(n)"),
            "got:\n{out:?}"
        );
    }

    #[test]
    fn a_whole_value_conversion_wins_over_its_elements() {
        // `Vec3.__of__` takes the list itself, so the literal converts once rather
        // than element-wise
        let out = check(indoc! {"
            class Vec3:
                init(x: float, y: float, z: float)

                @classmethod
                def __of__(cls, value: list[float]) -> Self:
                    return Vec3(*value)

            v: Vec3 = [1.0, 2.0, 3.0]
        "});
        assert!(
            out.contains("v: Vec3 = Vec3.__of__([1.0, 2.0, 3.0])"),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_value_that_needs_no_conversion_is_left_alone() {
        let out = check(&format!(
            "{TEMPERATURES}def report(t: Fahrenheit) -> None: ...\n\nreport(Fahrenheit(1.0))\n"
        ));
        assert!(out.contains("report(Fahrenheit(1.0))"), "got:\n{out}");
        assert!(!out.contains("Fahrenheit.__from__("), "got:\n{out}");
    }

    #[test]
    fn several_conversions_in_one_call_keep_the_source_intact() {
        let out = check(&format!(
            "{TEMPERATURES}def report(a: Fahrenheit, b: Fahrenheit) -> None: ...\n\n\
             report(Celsius(1.0), b=Celsius(2.0))\n"
        ));
        assert!(
            out.contains(
                "report(Fahrenheit.__from__(Celsius(1.0)), b=Fahrenheit.__from__(Celsius(2.0)))"
            ),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_conversion_before_its_class_is_rejected() {
        // the class binds its name when its statement runs, so an import-time
        // conversion cannot precede it. only reachable through an automatic
        // forward reference
        let error = transpile(
            indoc! {"
                x: Later = 1

                class Later:
                    @classmethod
                    def __of__(cls, value: int) -> Self: ...
            "},
            &Config::test_default(),
        )
        .expect_err("a use-before-declaration conversion must not be emitted");
        assert!(
            error.contains("declared later in the module"),
            "got:\n{error}"
        );
    }

    #[test]
    fn a_deferred_conversion_before_its_class_is_fine() {
        // inside a function the name resolves when the function runs
        let out = check(indoc! {"
            def f() -> Later:
                return 1

            class Later:
                @classmethod
                def __of__(cls, value: int) -> Self: ...
        "});
        assert!(out.contains("return Later.__of__(1)"), "got:\n{out}");
    }

    #[test]
    fn a_shadowed_target_is_rejected() {
        // the emitted `Fahrenheit.__from__(c)` would resolve `Fahrenheit` to the
        // local `3` and fail at runtime, so it must not be emitted at all
        let error = transpile(
            &format!(
                "{TEMPERATURES}def report(t: Fahrenheit) -> None: ...\n\n\
                 def use(c: Celsius) -> None:\n    Fahrenheit = 3\n    report(c)\n"
            ),
            &Config::test_default(),
        )
        .expect_err("a shadowed conversion target must not be emitted");
        assert!(error.contains("shadowed"), "got:\n{error}");
    }

    #[test]
    fn an_unshadowed_target_still_converts_inside_a_function() {
        // the shadow check must not fire on an ordinary local of another name
        let out = check(&format!(
            "{TEMPERATURES}def report(t: Fahrenheit) -> None: ...\n\n\
             def use(c: Celsius) -> None:\n    scale = 3\n    report(c)\n"
        ));
        assert!(
            out.contains("report(Fahrenheit.__from__(c))"),
            "got:\n{out}"
        );
    }

    #[test]
    fn naming_the_target_in_an_annotation_is_not_shadowing() {
        // a scope's place table holds every name the scope mentions, so the
        // annotation of the very assignment being converted used to read as a
        // shadowing binding — which rejected every function-scope conversion
        // whose target appeared in an annotation
        let out = check(&format!(
            "{TEMPERATURES}def use(c: Celsius) -> None:\n    f: Fahrenheit = c\n"
        ));
        assert!(
            out.contains("f: Fahrenheit = Fahrenheit.__from__(c)"),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_collection_element_conversion_inside_a_function_lowers() {
        let out = check(&format!(
            "{TEMPERATURES}def use(c: Celsius) -> None:\n    fs: list[Fahrenheit] = [c]\n"
        ));
        assert!(
            out.contains("fs: list[Fahrenheit] = [Fahrenheit.__from__(c)]"),
            "got:\n{out}"
        );
    }

    #[test]
    fn an_ambiguous_conversion_is_rejected_rather_than_skipped() {
        // the checker accepts the site, so emitting nothing would leave python
        // that type-checks and never converts
        let error = transpile(
            indoc! {"
                class Fahrenheit:
                    degrees: float = 0.0

                    @classmethod
                    def __from__(cls, value: Celsius) -> Self:
                        return cls()

                class Celsius:
                    degrees: float = 0.0

                    def __into__(self) -> Fahrenheit:
                        return Fahrenheit()

                def report(t: Fahrenheit) -> None: ...

                report(Celsius())
            "},
            &Config::test_default(),
        )
        .expect_err("an ambiguous conversion must not be emitted");
        assert!(error.contains("more than one conversion"), "got:\n{error}");
    }

    #[test]
    fn a_union_callee_converts_to_what_every_member_takes() {
        let out = check(indoc! {"
            from functools import cache

            @cache
            def total(xs: frozenset[int]) -> int:
                return sum(xs)

            def call(f: ((frozenset[int]) -> int) | ((object) -> int)) -> None:
                f({1, 2})

            total({1, 2})
        "});
        assert!(out.contains("f(frozenset({1, 2}))"), "got:\n{out}");
        assert!(out.contains("total(frozenset({1, 2}))"), "got:\n{out}");
    }

    #[test]
    fn into_converts_a_union_source() {
        let out = check(indoc! {"
            class Kelvin:
                init(degrees: float)

            class A:
                def __into__(self) -> Kelvin:
                    return Kelvin(1.0)

            class B:
                def __into__(self) -> Kelvin:
                    return Kelvin(2.0)

            def report(k: Kelvin) -> None: ...

            def use(x: A | B) -> None:
                report(x)
        "});
        assert!(out.contains("report((x).__into__())"), "got:\n{out}");
    }

    #[test]
    fn reverse_transpiling_leaves_a_conversion_call_alone() {
        // an explicit `T.__from__(x)` / `x.__into__()` is valid basedpython that
        // means what it says, so nothing is lost by not re-sugaring it — and
        // unwrapping one would be a guess about whether the site re-inserts it
        let python = r#"class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> "Fahrenheit":
        return cls()

def report(t: Fahrenheit) -> None: ...

report(Fahrenheit.__from__(Celsius()))
"#;
        let back = crate::reverse_transpile(python, &Config::test_default())
            .expect("reverse transpile should succeed");
        assert!(
            back.contains("report(Fahrenheit.__from__(Celsius()))"),
            "the conversion call should survive verbatim, got:\n{back}"
        );
    }

    #[test]
    fn a_set_display_lowers_to_a_frozenset() {
        let out = check("b: frozenset[int] = {1, 2}\n");
        assert!(
            out.contains("b: frozenset[int] = frozenset({1, 2})"),
            "got:\n{out}"
        );
    }

    /// a `let` or `final` declaration closes the `Final[` it is written as just past its
    /// annotation, so the conversion of its value, which writes from there on, keeps it
    #[test]
    fn a_set_display_lowers_to_a_frozenset_in_a_read_only_declaration() {
        let out = check(indoc! {"
            let a: frozenset[int] = {1, 2}
            final b: frozenset[int]={3}
            let c: (frozenset[int]) = {4}
            class K:
                let d: frozenset[int] = {5}
                final e: frozenset[int] = {6}
            def f() -> frozenset[int]:
                let g: frozenset[int] = {7}
                return g
        "});
        for line in [
            "a: Final[frozenset[int]] = frozenset({1, 2})",
            "b: Final[frozenset[int]]=frozenset({3})",
            "c: Final[frozenset[int]] = frozenset({4})",
            "    d: frozenset[int] = frozenset({5})",
            "    e: Final[frozenset[int]] = frozenset({6})",
            "    g: Final[frozenset[int]] = frozenset({7})",
        ] {
            assert!(out.contains(line), "expected `{line}`, got:\n{out}");
        }
    }

    #[test]
    fn an_empty_display_lowers_to_an_empty_set() {
        // no argument at all: construction *is* the conversion here, so the
        // throwaway dict `frozenset({})` would build is never made
        let out = check("d: set[int] = {}\ne: frozenset[int] = {}\n");
        assert!(out.contains("d: set[int] = set()"), "got:\n{out}");
        assert!(
            out.contains("e: frozenset[int] = frozenset()"),
            "got:\n{out}"
        );
    }

    #[test]
    fn an_empty_display_lowers_in_a_return_position() {
        let out = check(indoc! {"
            def f() -> set[int]:
                return {}

            def g() -> frozenset[int]:
                return {}
        "});
        assert!(out.contains("return set()"), "got:\n{out}");
        assert!(out.contains("return frozenset()"), "got:\n{out}");
    }

    #[test]
    fn a_declared_dunder_keeps_its_empty_argument() {
        // only the prelude's construct-route may drop the value; a real
        // `__of__` is a call whose parameter has to be filled
        let out = check(indoc! {"
            class Bag:
                init(count: int)

                @classmethod
                def __of__(cls, value: dict[str, int]) -> Self:
                    return cls(len(value))

            b: Bag = {}
        "});
        assert!(out.contains("b: Bag = Bag.__of__({})"), "got:\n{out}");
    }

    #[test]
    fn a_dict_display_keeps_its_kind_where_a_dict_is_declared() {
        // the prelude only converts what does not already fit
        let out = check("d: dict[str, int] = {\"a\": 1}\n");
        assert!(
            out.contains("d: dict[str, int] = {\"a\": 1}"),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_frozen_display_converts_as_an_element() {
        let out = check("nested: list[frozenset[int]] = [{1}, {2}]\n");
        assert!(
            out.contains("nested: list[frozenset[int]] = [frozenset({1}), frozenset({2})]"),
            "got:\n{out}"
        );
    }

    #[test]
    fn an_extension_supplied_conversion_lowers_to_its_backing_function() {
        // the dunder is not a runtime attribute, so the call is the extension's
        // own lowering — and a `class def` receives the class as its `cls`
        let out = check(indoc! {"
            class Path:
                init(raw: str)

            extension Path:
                class def __of__(cls, value: str) -> Path:
                    return Path(value)

            p: Path = \"/tmp/y\"
        "});
        assert!(
            out.contains("p: Path = _by_ext__Path____of__(Path, \"/tmp/y\")"),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_prelude_dunder_written_by_hand_lowers_too() {
        // the member does not exist at runtime, so leaving the call verbatim
        // would emit an `AttributeError` for something the checker accepted
        let out = check("b = frozenset.__of__({1, 2})\nc = set.__of__({})\n");
        assert!(out.contains("b = frozenset({1, 2})"), "got:\n{out}");
        assert!(out.contains("c = set({})"), "got:\n{out}");
    }

    #[test]
    fn a_prelude_dunder_through_an_instance_is_rejected() {
        // there is no class written here to construct, and the receiver cannot be
        // evaluated twice to recover one — so this is reported rather than
        // lowered into `fs({2})`
        let err = transpile(
            "fs: frozenset[int] = {1}\nb = fs.__of__({2})\n",
            &Config::test_default(),
        )
        .expect_err("an unlowerable receiver should be reported");
        assert!(
            format!("{err:?}").contains("only reachable through the class itself"),
            "got:\n{err:?}"
        );
    }

    #[test]
    fn a_value_is_wrapped_where_a_wrapped_optional_is_declared() {
        let out = check(indoc! {"
            def present[T](t: T) -> T?:
                return t

            def take[T](t: T?) -> T?:
                return t

            def forward[U](u: U) -> U?:
                return take(t=u)

            y: int?? = 5
        "});
        assert!(out.contains("    return Optional(t)"), "got:\n{out}");
        assert!(
            out.contains("    return take(t=Optional(u))"),
            "got:\n{out}"
        );
        assert!(
            out.contains("y: Optional[int | None] = Optional(5)"),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_wrapped_or_absent_value_is_not_wrapped_again() {
        let out = check(indoc! {"
            def take[T](t: T?) -> T?:
                return t

            a = take(Some(1))
            b = take(None)
        "});
        assert!(out.contains("a = take(Optional(1))"), "got:\n{out}");
        assert!(out.contains("b = take(None)"), "got:\n{out}");
    }

    #[test]
    fn element_wise_conversion_declines_where_the_display_kind_does_not_fit() {
        // the elements would convert, but `{1, 2}` is still a `set` afterwards —
        // wrapping them would emit a `set` where a `frozenset` was declared
        let out = check(indoc! {"
            class Meters:
                init(value: float)

                @classmethod
                def __of__(cls, value: int) -> Self:
                    return Meters(float(value))

            fm: frozenset[Meters] = {1, 2}
        "});
        assert!(
            out.contains("fm: frozenset[Meters] = {1, 2}"),
            "got:\n{out}"
        );
    }
}
