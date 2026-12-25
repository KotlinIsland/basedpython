//! Type-aware pass: basedpython `init(...)` method shorthand.
//!
//! The parser emits a `FunctionDef` already named `__init__` and carrying a
//! synthetic `__init_method__` decorator over the keyword text whenever it
//! sees `init(...)` inside a class body. This transform rewrites the source
//! `init` keyword to `def __init__` and promotes any parameter prefixed with a
//! binding modifier (`let` / `var`) to a `self.<name>: <ann> = <name>` line in
//! the method body — the parser also synthesises those assignments into the AST
//! so ty sees the instance attributes without re-parsing the transpiled source.
//!
//! - bodyless `init(self, let a: int, b: str)` becomes a full method with a
//!   synthetic colon and indented body containing the self-assignments
//! - `init(self, ...):` with an existing body has self-assignments prepended
//! - a `private` modifier name-mangles the attribute to `self.__name`
//! - `self` may be omitted; the parser injects a synthetic one into the AST and
//!   this transform emits the matching source-level `self`
//!
//! It is type-aware because the synthesized `self.<name>: <ann> = <name>` line
//! re-emits the annotation into fresh output, so it must reproduce whatever
//! type lowering the parameter's own annotation receives (a callable arrow, a
//! `T?`, a bare `float`).

use std::cell::RefCell;

use ruff_python_ast::helpers::{MemberVisibility, word_token_ranges};
use ruff_python_ast::visitor::{Visitor, walk_stmt};
use ruff_python_ast::{Expr, Parameter, Stmt, StmtFunctionDef};
use ruff_python_stdlib::basedpython::visibility_rename;
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::ast_driver::{Fragment, PassContext, TextFunction, TypeAwarePass};
use super::callable::lower_type_expr_full;
use super::mutable_defaults::{
    DefaultMarkers, define_markers, parameter_guards, undeclarable_error,
};
use super::properties::bodyless_init_with_initial_values;
use super::quotes::WrittenQuotes;
use super::repeated_underscore::WrittenNames;
use super::source_util::{
    PrologueStatement, body_prologue, expression_text_on_one_line, first_body_statement,
};
use super::type_expr_walker::RootKind;
use crate::config::Config;
use crate::functions::FunctionRecord;
use crate::type_info::TypeInfo;

pub(crate) struct InitMethod<'src> {
    source: &'src str,
    written: WrittenNames<'src>,
    quotes: &'src WrittenQuotes,
    markers: &'src DefaultMarkers,
    config: Config,
}

impl<'src> InitMethod<'src> {
    pub(crate) fn new(
        source: &'src str,
        written: WrittenNames<'src>,
        quotes: &'src WrittenQuotes,
        markers: &'src DefaultMarkers,
        config: Config,
    ) -> Self {
        Self {
            source,
            written,
            quotes,
            markers,
            config,
        }
    }
}

impl TypeAwarePass for InitMethod<'_> {
    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut state = State {
            source: self.source,
            written: self.written,
            quotes: self.quotes,
            types,
            type_substitutions: ctx.type_substitutions.clone(),
            config: &self.config,
            edits: RefCell::new(Vec::new()),
            functions: RefCell::new(Vec::new()),
            templates: RefCell::new(Vec::new()),
            relocating: RefCell::new(Vec::new()),
            errors: RefCell::new(Vec::new()),
            markers: self.markers,
            definitions: RefCell::new(Vec::new()),
            holds_initial_values: Vec::new(),
        };
        for stmt in stmts {
            state.visit_stmt(stmt);
        }
        define_markers(self.written, state.definitions.into_inner(), ctx);
        ctx.text_edits.extend(state.edits.into_inner());
        ctx.text_functions.extend(state.functions.into_inner());
        ctx.template_edits.extend(state.templates.into_inner());
        ctx.relocating_edits.extend(state.relocating.into_inner());
        ctx.errors.extend(state.errors.into_inner());
    }
}

/// whether `word` is a binding / visibility modifier this transform owns (as
/// opposed to a `local` / `once` lifetime modifier, which the `local_once` pass
/// strips). a prefix carrying none of these is not this transform's to rewrite
fn is_init_owned_modifier(word: &str) -> bool {
    matches!(word, "let" | "var" | "private" | "protected" | "public")
}

/// One `self.<name>: <ann> = <name>` line a declaring parameter stands for. The
/// line is written in full here and never continues onto a second one, so it
/// re-establishes no indentation of its own
struct SelfAssignment(String);

impl PrologueStatement for SelfAssignment {
    fn push(&self, frags: &mut Vec<Fragment>, _indent: &str) {
        frags.push(Fragment::Lit(self.0.clone()));
    }
}

/// The text of fragments that pass no source through. A self-assignment is
/// written in full, so the insertion it sits in is plain text: a template would
/// absorb the zero-width insertions a sibling lowering left at the same offset,
/// and those belong to the statement the assignments precede
fn literal_text(frags: &[Fragment]) -> String {
    Fragment::text_outside_fields(frags)
}

struct State<'src> {
    source: &'src str,
    written: WrittenNames<'src>,
    /// where a synthesized protocol's member types are written as strings
    quotes: &'src WrittenQuotes,
    types: &'src dyn TypeInfo,
    /// `(range, rendered)` for every type expression already lowered to a fixed spelling: a
    /// symbolic fold, a synthesized type's class. the `__init__` line is fresh output, so one
    /// inside a parameter annotation is dropped unless it is spliced in here
    type_substitutions: Vec<(TextRange, String)>,
    config: &'src Config,
    edits: RefCell<Vec<(TextRange, String)>>,
    /// the edits of `edits` that write the name of the `__init__` an `init(...)` is
    functions: RefCell<Vec<TextFunction>>,
    templates: RefCell<Vec<(TextRange, Vec<Fragment>)>>,
    /// the `_MISSING` substitutions, whose defaults the guards re-evaluate
    relocating: RefCell<Vec<(TextRange, Vec<Fragment>)>>,
    errors: RefCell<Vec<String>>,
    markers: &'src DefaultMarkers,
    /// the lines binding the `_MISSING` markers the generated signatures name
    definitions: RefCell<Vec<String>>,
    /// each `init(...)` without a body that the properties of its class write their initial
    /// values in
    holds_initial_values: Vec<TextRange>,
}

impl State<'_> {
    fn line_indent(&self, pos: TextSize) -> &str {
        super::source_util::line_indent(self.source, pos)
    }

    /// The modifier prefix on a parameter: the source span from the parameter
    /// node start to its name, together with the whitespace-separated modifier
    /// keywords the parser consumed there. `None` for an ordinary parameter
    /// (empty prefix). The parser reports a keyword that says nothing on an `init`
    /// parameter, so the words are only ever ones that do.
    ///
    /// A variadic parameter's span opens on its `*` / `**`, which is syntax rather than a
    /// modifier — the stars are excluded from both the words and the strippable range
    fn modifier_prefix(&self, param: &Parameter) -> Option<(TextRange, Vec<&str>)> {
        let start = param.range.start();
        let full = &self.source[usize::from(start)..usize::from(param.name.range.start())];
        let stars = full.len() - full.trim_start_matches('*').len();
        let range = TextRange::new(
            start + TextSize::try_from(stars).ok()?,
            param.name.range.start(),
        );
        let words: Vec<&str> = word_token_ranges(self.source, range)
            .map(|word| &self.source[word])
            .collect();
        (!words.is_empty()).then_some((range, words))
    }

    fn push(&self, range: TextRange, repl: String) {
        self.edits.borrow_mut().push((range, repl));
    }

    /// The annotation text for the synthesized `self.<name>: <ann> = <name>`
    /// line. That line is fresh output, so any type-position lowering the
    /// parameter's own annotation gets — a callable arrow `() -> None`, a `T?`
    /// optional, a bare `float` — has to be re-applied here rather than copied
    /// verbatim, or the invalid basedpython surface leaks into the `.py` output.
    /// the required imports and any hoisted `Protocol` class come from the
    /// sibling passes' visit of the same parameter annotation, so this only
    /// needs to reproduce the lowered text. falls back to the source verbatim when
    /// nothing lowers
    fn lower_annotation(&self, ann: &Expr) -> String {
        let substitutions: Vec<(TextRange, String)> = self
            .type_substitutions
            .iter()
            .filter(|(range, _)| ann.range().contains_range(*range))
            .cloned()
            .collect();
        lower_type_expr_full(
            self.source,
            self.written,
            self.quotes,
            self.types,
            ann,
            &substitutions,
            &[],
            self.config,
            RootKind::Annotation,
        )
        .unwrap_or_else(|| {
            self.source[usize::from(ann.range().start())..usize::from(ann.range().end())].to_owned()
        })
    }

    fn process_function(&mut self, func: &StmtFunctionDef) {
        let Some(dec) = func
            .decorator_list
            .iter()
            .find(|d| matches!(&d.expression, Expr::Name(n) if n.id.as_str() == "__init_method__"))
        else {
            return;
        };

        // 1. rewrite `init` keyword to `def __init__`
        let header = "def __init__".to_owned();
        self.functions.borrow_mut().push(TextFunction {
            range: dec.range(),
            name: "def ".len()..header.len(),
            text: header.clone(),
            record: FunctionRecord::Renamed { name: dec.range() },
        });
        self.push(dec.range(), header);

        // `init(...)` implies `self` as the first parameter. when the author
        // omitted it, the parser injected a zero-width synthetic `self` into the
        // AST (so ty resolves `self`); the *source* still lacks it, so emit it
        // here. a synthetic param has an empty range — ignore those when deciding
        // whether the source already has `self` and whether real params follow
        let first_real = func
            .parameters
            .posonlyargs
            .iter()
            .map(|p| &p.parameter)
            .chain(func.parameters.args.iter().map(|p| &p.parameter))
            .find(|p| !p.range.is_empty());
        let source_has_self = first_real.is_some_and(|p| p.name.as_str() == "self");
        if !source_has_self {
            let params_start = func.parameters.range.start();
            let after_paren = params_start + TextSize::from(1u32);
            let has_real_param = func
                .parameters
                .posonlyargs
                .iter()
                .chain(func.parameters.args.iter())
                .any(|p| !p.parameter.range.is_empty())
                || func.parameters.vararg.is_some()
                || func.parameters.kwarg.is_some()
                || !func.parameters.kwonlyargs.is_empty();
            let insert = if has_real_param { "self, " } else { "self" };
            self.push(TextRange::new(after_paren, after_paren), insert.to_owned());
        }

        // 2. collect attribute-declaring parameters (`let` / `var`, optionally
        //    `private` / `public`) from every slot, and strip the modifier prefix
        //    from the source
        let mut let_assignments: Vec<SelfAssignment> = Vec::new();
        let mut handle = |param: &Parameter, declared: Option<&Expr>| {
            let Some((prefix_range, words)) = self.modifier_prefix(param) else {
                return;
            };
            let name = param.name.as_str();
            let declares = words.iter().any(|w| matches!(*w, "let" | "var"));
            let visibility = if words.contains(&"private") {
                MemberVisibility::Private
            } else if words.contains(&"protected") {
                MemberVisibility::Protected
            } else {
                MemberVisibility::Public
            };
            // a prefix carrying only `local` / `once` belongs to the `local_once`
            // pass — leave the source untouched here. otherwise strip the whole
            // prefix (any `local` / `once` inside it composes with that pass's
            // own overlapping deletion)
            if !words.iter().any(|w| is_init_owned_modifier(w)) {
                return;
            }
            self.push(prefix_range, String::new());
            if !declares {
                return;
            }

            // the attribute's visibility is spelled in its name — `self.__name`
            // for `private`, which python name-mangles, `self._name` for
            // `protected`. the parameter itself keeps its declared name
            let attr = visibility_rename(name, visibility.name_prefix())
                .unwrap_or_else(|| name.to_owned());
            let value = crate::python_parameter_name(&func.parameters, param, self.written);
            let line = if let Some(ann) = declared {
                let ann_src = self.lower_annotation(ann);
                // the parameter list lets its annotation run over several lines, and a
                // statement does not
                let ann_src = expression_text_on_one_line(&ann_src);
                format!("self.{attr}: {ann_src} = {value}")
            } else {
                format!("self.{attr} = {value}")
            };
            let_assignments.push(SelfAssignment(line));
        };
        for p in &func.parameters.posonlyargs {
            handle(&p.parameter, p.parameter.annotation());
        }
        for p in &func.parameters.args {
            handle(&p.parameter, p.parameter.annotation());
        }
        // the annotation of a variadic is the type of each argument it collects, not of the
        // tuple or dict that the attribute holds, so the attribute is written without one
        if let Some(v) = &func.parameters.vararg {
            handle(v, None);
        }
        for p in &func.parameters.kwonlyargs {
            handle(&p.parameter, p.parameter.annotation());
        }
        if let Some(k) = &func.parameters.kwarg {
            handle(k, None);
        }

        // 3. insert the self-assignments. whether there is a body at all is the
        // question `mutable_defaults` asks too, so the two never disagree about
        // which of them writes the guards a default needs
        if first_body_statement(func).is_some() {
            // the same anchor `mutable_defaults` hangs its guards off, so the two
            // agree about where the top of the body is: after a docstring, and on
            // a line of its own when the source wrote the suite on the clause's
            // line, where the class body's indentation would put the statements
            // outside the method
            if !let_assignments.is_empty()
                && let Some(anchored) = body_prologue(self.source, func, &let_assignments)
            {
                for (at, frags) in anchored {
                    self.push(TextRange::new(at, at), literal_text(&frags));
                }
            }
        } else {
            // the whole body is written here, so the guards a defaulted or
            // relaxed-order parameter needs are written here too — `mutable_
            // defaults` has no source statement to anchor them before
            let super::mutable_defaults::ParameterGuards {
                sentinels,
                written,
                guards,
                definitions,
                undeclarable,
            } = parameter_guards(
                self.source,
                func,
                self.written,
                self.markers,
                self.types,
                self.config.is_stub,
            );
            if let Some(parameter) = undeclarable.first() {
                self.errors
                    .borrow_mut()
                    .push(undeclarable_error(func.name.as_str(), parameter));
                return;
            }
            let header_indent = self.line_indent(func.range.start()).to_owned();
            let body_indent = format!("{header_indent}    ");
            let mut frags = vec![Fragment::Lit(":".to_owned())];
            // the initial values of the class's properties are written under this body
            if let_assignments.is_empty()
                && guards.is_empty()
                && !self.holds_initial_values.contains(&func.range())
            {
                frags.push(Fragment::Lit(" ...".to_owned()));
            } else {
                for guard in &guards {
                    frags.push(Fragment::Lit(format!("\n{body_indent}")));
                    guard.push(&mut frags, &body_indent);
                }
                for line in &let_assignments {
                    frags.push(Fragment::Lit(format!("\n{body_indent}")));
                    line.push(&mut frags, &body_indent);
                }
            }
            // an inherited default is a signature edit that needs no guard, so the sentinels
            // are written whether or not the body gains anything
            self.relocating.borrow_mut().extend(sentinels);
            self.templates.borrow_mut().extend(written);
            self.definitions.borrow_mut().extend(definitions);
            let pos = func.range.end();
            if guards.is_empty() {
                // no passthrough to carry, so emit plain text: a template
                // absorbs the zero-width insertions a sibling lowering left at
                // this offset, and here they belong to the signature
                self.push(TextRange::new(pos, pos), literal_text(&frags));
                return;
            }
            self.templates
                .borrow_mut()
                .push((TextRange::new(pos, pos), frags));
        }
    }
}

impl<'ast> Visitor<'ast> for State<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        match stmt {
            Stmt::FunctionDef(f) => self.process_function(f),
            Stmt::ClassDef(class) if !self.config.is_stub => self
                .holds_initial_values
                .extend(bodyless_init_with_initial_values(class).map(Ranged::range)),
            _ => {}
        }
        walk_stmt(self, stmt);
    }
}

#[cfg(test)]
mod tests {
    use crate::{Config, transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        assert_eq!(transpile(input, &Config::test_default()).unwrap(), expected);
    }

    /// the runtime imported from a module written beside the output, as a build writes it,
    /// so an expectation names the helpers it uses rather than spelling out their definitions
    fn check_beside_runtime(input: &str, expected: &str) {
        let config = Config {
            runtime_module: Some("_by_runtime".to_owned()),
            ..Config::test_default()
        };
        assert_eq!(transpile(input, &config).unwrap(), expected);
    }

    #[test]
    fn a_declaring_parameter_lowers_its_annotation_once() {
        // the parser synthesizes `self.a: T = a` from the parameter, with the
        // parameter's own ranges — so a type-position pass that walked it would
        // land a second copy of its edit on the annotation in the header
        let out = transpile(
            indoc! {"
                class L:
                    init(let a: int?, var b: int?)
            "},
            &Config {
                min_version: crate::PythonVersion::PY39,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("def __init__(self, a: Union[int, None], b: Union[int, None]):"),
            "got:\n{out}"
        );
    }

    /// a variadic parameter's span opens on its `*` / `**`, which is syntax and not a modifier
    #[test]
    fn variadic_params_are_not_modifiers() {
        check(
            indoc! {"
                class A:
                    init(*args: int, **kwargs: str)
            "},
            indoc! {"
                class A:
                    def __init__(self, *args: int, **kwargs: str): ...
            "},
        );
    }

    /// the attribute's annotation names a `private` class the way the parameter's does: by
    /// the name the class is emitted under, inside a type form the line lowers too
    #[test]
    fn a_declared_attribute_names_a_private_class_by_its_emitted_name() {
        check(
            indoc! {"
                private class Kept:
                    pass

                class Holder:
                    init(let k: Kept, let ks: list[Kept]?)
            "},
            indoc! {"
                class _Kept:
                    pass

                class Holder:
                    def __init__(self, k: _Kept, ks: list[_Kept] | None):
                        self.k: _Kept = k
                        self.ks: list[_Kept] | None = ks
            "},
        );
    }

    /// a real modifier still applies on the parameters either side of a variadic
    #[test]
    fn modifier_survives_alongside_a_variadic() {
        check(
            indoc! {"
                class A:
                    init(let a: int, *args: str)
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int, *args: str):
                        self.a: int = a
            "},
        );
    }

    /// a declaring parameter assigns its attribute from the parameter python binds, and
    /// a repeated `_` is numbered there: read by its source name, the second assignment
    /// would store the first argument again
    #[test]
    fn a_repeated_underscore_declares_from_its_numbered_name() {
        check(
            indoc! {"
                class A:
                    init(let _: int, let _: int)
            "},
            indoc! {"
                class A:
                    def __init__(self, _: int, _2: int, /):
                        self._: int = _
                        self._: int = _2
            "},
        );
    }

    /// a soft keyword is the name of the parameter its modifiers precede, and of the
    /// attribute it declares
    #[test]
    fn a_soft_keyword_names_a_declaring_parameter() {
        check(
            indoc! {"
                class A:
                    init(let cast: int, var match: int, private let type: int, local lazy: int, let case: int)
            "},
            indoc! {"
                class A:
                    def __init__(self, cast: int, match: int, type: int, lazy: int, case: int):
                        self.cast: int = cast
                        self.match: int = match
                        self.__type: int = type
                        self.case: int = case
            "},
        );
    }

    // `var` is accepted as the mutable counterpart of `let`; for an init
    // parameter it self-assigns identically
    #[test]
    fn var_param_self_assigns() {
        check(
            indoc! {"
                class A:
                    init(self, var a: int)
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int):
                        self.a: int = a
            "},
        );
    }

    // a `private` modifier name-mangles the synthesized attribute to `self.__a`;
    // the parameter itself keeps its declared name
    #[test]
    fn private_var_param_mangles_attribute() {
        check(
            indoc! {"
                class A:
                    init(self, private var a: int)
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int):
                        self.__a: int = a
            "},
        );
    }

    // modifiers compose with self-omission: self is injected and the mangled
    // attribute is still emitted
    #[test]
    fn protected_var_param_prefixes_attribute() {
        check(
            indoc! {"
                class A:
                    init(protected var a: int)
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int):
                        self._a: int = a
            "},
        );
    }

    #[test]
    fn private_var_param_self_omitted() {
        check(
            indoc! {"
                class A:
                    init(private let a: int, public var b: str)
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int, b: str):
                        self.__a: int = a
                        self.b: str = b
            "},
        );
    }

    // `local` / `once` lifetime modifiers (owned by the `local_once` pass) are
    // accepted alongside the init-owned modifiers and compose without error: a
    // `let` / `var` attribute is still synthesized, the lifetime keyword stripped
    #[test]
    fn lifetime_modifiers_compose_with_binding() {
        check(
            indoc! {"
                class A:
                    init(self, private var local a: int)
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int):
                        self.__a: int = a
            "},
        );
    }

    // the annotation of a variadic is the type of one argument, not of the attribute
    #[test]
    fn a_variadic_attribute_is_written_without_an_annotation() {
        check(
            indoc! {"
                class A:
                    init(*let args: int, **private var kw: str)
            "},
            indoc! {"
                class A:
                    def __init__(self, *args: int, **kw: str):
                        self.args = args
                        self.__kw = kw
            "},
        );
    }

    // a comment among the modifiers goes with them, and names none itself
    #[test]
    fn a_comment_among_the_modifiers_is_not_one() {
        check(
            indoc! {"
                class A:
                    init(let # private
                        a: int)
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int):
                        self.a: int = a
            "},
        );
    }

    // a modifier that is meaningless on an init parameter is rejected
    #[test]
    fn invalid_init_param_modifier_errors() {
        let err = transpile(
            "class A:\n    init(final a: int)\n",
            &Config::test_default(),
        )
        .unwrap_err();
        assert!(err.contains("not a valid modifier"), "got: {err}");
    }

    // `private` / `public` are only meaningful alongside `let` / `var`
    #[test]
    fn visibility_without_binding_errors() {
        let err = transpile(
            "class A:\n    init(private a: int)\n",
            &Config::test_default(),
        )
        .unwrap_err();
        assert!(err.contains("requires `let` or `var`"), "got: {err}");
    }

    // a `let` parameter whose annotation is a callable arrow lowers in both
    // the parameter position and the synthesized `self.<name>: <ann> = <name>`
    // — the arrow is invalid python and must not leak into either
    #[test]
    fn let_param_callable_annotation_lowers() {
        check(
            indoc! {"
                class A:
                    init(self, let fn: () -> None)
            "},
            indoc! {"
                from typing import Callable
                class A:
                    def __init__(self, fn: Callable[[], None]):
                        self.fn: Callable[[], None] = fn
            "},
        );
    }

    // same lowering on the with-body path, where the assignment is prepended
    // before the first user statement rather than into a synthesized body
    #[test]
    fn let_param_callable_annotation_lowers_with_body() {
        check(
            indoc! {"
                class A:
                    init(self, let fn: (int) -> str):
                        print(\"hi\")
            "},
            indoc! {"
                from typing import Callable
                class A:
                    def __init__(self, fn: Callable[[int], str]):
                        self.fn: Callable[[int], str] = fn
                        print(\"hi\")
            "},
        );
    }

    #[test]
    fn bodyless_init_with_let_params() {
        check(
            indoc! {"
                class A:
                    init(self, let a: int, b: str)
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int, b: str):
                        self.a: int = a
            "},
        );
    }

    #[test]
    fn init_with_body() {
        check(
            indoc! {"
                class A:
                    init(self, a: int):
                        self.b = str(a)
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int):
                        self.b = str(a)
            "},
        );
    }

    #[test]
    fn init_with_body_and_let_params() {
        check(
            indoc! {"
                class A:
                    init(self, let a: int):
                        print(\"hi\")
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int):
                        self.a: int = a
                        print(\"hi\")
            "},
        );
    }

    /// a body written on the `init` clause's own line has no line of its own for the
    /// attribute declaration to precede it on. written at the body statement's
    /// indentation — which is the *class body's* — the statement fell out of the method
    /// and ran at class creation, where the parameter is not a name at all
    #[test]
    fn an_inline_body_stays_inside_the_method() {
        check(
            indoc! {"
                class A:
                    init(let z: int): print(z)
            "},
            indoc! {"
                class A:
                    def __init__(self, z: int): \n        self.z: int = z
                        print(z)
            "},
        );
    }

    /// the declaration follows a docstring rather than displacing it: written above one,
    /// the string stops being the first statement and the method loses its `__doc__`
    #[test]
    fn a_declaration_follows_the_docstring() {
        check(
            indoc! {"
                class A:
                    init(let a: int):
                        \"\"\"doc\"\"\"
                        print(a)
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int):
                        \"\"\"doc\"\"\"
                        self.a: int = a
                        print(a)
            "},
        );
    }

    /// and it follows the guard that fills its parameter in, which `mutable_defaults`
    /// writes at the same anchor — read before the guard runs, the attribute would be
    /// stored as the sentinel
    #[test]
    fn a_declaration_follows_the_guard_for_its_own_default() {
        check_beside_runtime(
            indoc! {"
                class A:
                    init(let a: list[int] = []):
                        \"\"\"doc\"\"\"
                        print(a)
            "},
            indoc! {"
                from typing import Any
                from _by_runtime import _by_default
                _MISSING: Any = _by_default(\"[]\", __name__, \"_MISSING\")
                class A:
                    def __init__(self, a: list[int] = _MISSING):
                        \"\"\"doc\"\"\"
                        if a is _MISSING:
                            a = []
                        self.a: list[int] = a
                        print(a)
            "},
        );
    }

    /// a docstring written on the clause's line is a body of exactly one statement, and
    /// nothing can follow a statement there. the docstring moves onto a line of its own so
    /// the declaration has somewhere to go — written after it where it was, the emitted
    /// line was indented under a suite that had already closed, and the whole file failed
    /// to parse
    #[test]
    fn a_docstring_on_the_clause_line_is_given_a_line_of_its_own() {
        check(
            indoc! {"
                class A:
                    init(let a: int): \"\"\"doc\"\"\"
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int): \n        \"\"\"doc\"\"\"
                        self.a: int = a
            "},
        );
    }

    /// and the break is one insertion of its own, ahead of the docstring, so a second pass
    /// writing into the same body still composes: `mutable_defaults` and this pass both
    /// write at the offset after the docstring, in the order they run
    #[test]
    fn two_passes_write_under_a_docstring_on_the_clause_line() {
        check_beside_runtime(
            indoc! {"
                class A:
                    init(let a: list[int] = []): \"\"\"doc\"\"\"
            "},
            "from typing import Any\nfrom _by_runtime import _by_default\n_MISSING: Any = _by_default(\"[]\", __name__, \"_MISSING\")\nclass A:\n    def __init__(self, a: list[int] = _MISSING): \n        \n        \"\"\"doc\"\"\"\n        if a is _MISSING:\n            a = []\n        self.a: list[int] = a\n",
        );
    }

    /// and a clause-line body that holds more than the docstring is broken the same way:
    /// the break stays ahead of the docstring, and both passes write ahead of the statement
    /// that follows it
    #[test]
    fn a_docstring_followed_by_statements_on_the_clause_line_is_given_a_line_of_its_own() {
        check_beside_runtime(
            indoc! {"
                class A:
                    init(let a: list[int] = []): \"\"\"doc\"\"\"; print(a)
            "},
            "from typing import Any\nfrom _by_runtime import _by_default\n_MISSING: Any = _by_default(\"[]\", __name__, \"_MISSING\")\nclass A:\n    def __init__(self, a: list[int] = _MISSING): \n        \n        \"\"\"doc\"\"\"; \n        if a is _MISSING:\n            a = []\n        \n        self.a: list[int] = a\n        print(a)\n",
        );
    }

    #[test]
    fn init_no_params_other_than_self() {
        check(
            indoc! {"
                class A:
                    init(self)
            "},
            indoc! {"
                class A:
                    def __init__(self): ...
            "},
        );
    }

    #[test]
    fn multiple_let_params_bodyless() {
        check(
            indoc! {"
                class A:
                    init(self, let a: int, let b: str)
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int, b: str):
                        self.a: int = a
                        self.b: str = b
            "},
        );
    }

    #[test]
    fn let_param_without_annotation() {
        check(
            indoc! {"
                class A:
                    init(self, let a)
            "},
            indoc! {"
                class A:
                    def __init__(self, a):
                        self.a = a
            "},
        );
    }

    #[test]
    fn init_outside_class_unchanged() {
        check("init(5)\n", "init(5)\n");
    }

    #[test]
    fn init_auto_injects_self() {
        check(
            indoc! {"
                class A:
                    init(let a: int, let b: str):
                        self.c = a + str(b)
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int, b: str):
                        self.a: int = a
                        self.b: str = b
                        self.c = a + str(b)
            "},
        );
    }

    #[test]
    fn init_auto_injects_self_bodyless_no_params() {
        check(
            indoc! {"
                class A:
                    init()
            "},
            indoc! {"
                class A:
                    def __init__(self): ...
            "},
        );
    }

    #[test]
    fn a_modifier_chain_lowers_alongside_the_shorthand() {
        // the modifier's decorator line and the `def __init__` rewrite are
        // disjoint edits on the same statement
        check(
            indoc! {"
                class A:
                    final init(let a: int)
            "},
            indoc! {"
                from typing import final
                class A:
                    @final
                    def __init__(self, a: int):
                        self.a: int = a
            "},
        );
    }

    #[test]
    fn a_private_constructor_keeps_its_name() {
        // `private` on a class member name-mangles it, but python calls
        // `__init__` by its exact name — mangling would leave the class with no
        // constructor at all. privacy is checked by ty instead
        check(
            indoc! {"
                class A:
                    private init(let a: int)
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int):
                        self.a: int = a
            "},
        );
    }

    #[test]
    fn a_required_constructor_lowers_to_a_plain_one() {
        // `required` is a promise the checker holds subclasses to, with nothing
        // behind it at runtime
        check(
            indoc! {"
                class A:
                    required init(let a: int)
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int):
                        self.a: int = a
            "},
        );
    }

    #[test]
    fn init_call_inside_method_is_left_alone() {
        // `init(...)` is the method shorthand only *directly* in a class body.
        // a call to a function named `init` inside a method body (as in
        // cpython's `mimetypes.py`) must stay a plain call, not become a nested
        // `def __init__`
        check(
            indoc! {"
                class C:
                    def __init__(self):
                        init()
            "},
            indoc! {"
                class C:
                    def __init__(self):
                        init()
            "},
        );
    }

    /// a stub is never run, so the `__init__` it declares re-evaluates no default
    #[test]
    fn a_stub_declares_a_default_without_a_guard() {
        let out = transpile(
            indoc! {"
                class C:
                    init(self, let xs: list[int] = [])
            "},
            &Config {
                is_stub: true,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert_eq!(
            out,
            indoc! {"
                class C:
                    def __init__(self, xs: list[int] = []):
                        self.xs: list[int] = xs
            "}
        );
    }

    /// a parameter list lets an annotation run over several lines, and the statement that declares
    /// the attribute does not
    #[test]
    fn a_declared_parameter_broken_over_lines_is_declared_on_one() {
        let out = transpile(
            indoc! {"
                class A:
                    init(let a: int  # why
                        | str, let b: (int, str
                        | None)): ...
            "},
            &Config::test_default(),
        )
        .unwrap();
        for line in [
            "        self.a: int | str = a\n",
            "        self.b: tuple[int, str | None] = b\n",
        ] {
            assert!(out.contains(line), "`{line}` is missing from:\n{out}");
        }
    }
}
