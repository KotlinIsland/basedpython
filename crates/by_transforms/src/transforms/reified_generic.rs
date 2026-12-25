//! reified type parameters (basedpython).
//!
//! a pep 695 type parameter declared `reified`, or referenced in a value
//! position — anywhere other than a type annotation — becomes a real runtime
//! value. the function is wrapped in the `generic` polyfill and its
//! specialized call sites (`f[int](…)`) route through `generic.__getitem__`
//! instead of being stripped by [`generic_call`](super::generic_call).
//!
//! ```by
//! def f[T](t: object):
//!     return isinstance(t, T)
//!
//! f[int](1)
//! ```
//!
//! →
//!
//! ```python
//! @generic
//! def f[T](t: object):
//!     return isinstance(t, T)
//!
//! f[int](1)
//! ```
//!
//! the wrapper rebuilds the function with a closure in which the cells of the
//! type parameters hold the type arguments (pep 695 already compiles a
//! body-referenced type parameter into the function's `co_freevars`), so the
//! body sees `T is int`. every other cell — captured outer locals, the
//! implicit `__class__` of zero-arg `super()` — is carried over untouched.
//! reification reuses cpython's closure machinery — no bytecode is rewritten —
//! which means the lowered `def` must keep its native `[T]` syntax. that is
//! only available on python 3.12+, so reification is gated on
//! `min_version >= 3.12`; below that the pass reports a hard error rather than
//! emit code that cannot run. pep 696 defaults (`[T = int]`) raise the bar to
//! 3.13 — they are not valid syntax on 3.12, and the erased polyfill can't
//! stand in because it discards the native parameter list reification depends
//! on — so a reified function with a defaulted parameter on a 3.12 target is a
//! hard error too.
//!
//! a parameter that is only *forwarded* — the body hands it to a construction or
//! a call that needs its value, `A(t)` becoming `A[T](t)` — is reified the same
//! way, by ty's answer rather than the syntax. a call may leave one out unless
//! something reads it, so its wrapper is `@generic.declared(optional=("T",))`, and a target
//! that cannot keep the native list leaves the function erased instead of erroring
//!
//! the decorator is inserted *innermost* — directly above the `def` header,
//! below any user decorators — so the wrapper always receives the raw function
//! object whose closure it rebuilds. outer decorators then compose with the
//! wrapper the same way ty types them: `@staticmethod` and identity-typed
//! decorators pass it through, and a decorator that returns a different
//! callable makes the specialization subscript a type error at the use site.
//! the one binding that cannot compose is `classmethod` (it wraps the callable
//! in an opaque bound method with no `__getitem__`), so a reified classmethod
//! is a hard transpile error.

use std::collections::BTreeSet;

use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, ExprCall, PySourceType, PythonVersion, Stmt, StmtFunctionDef};
use ruff_text_size::{Ranged, TextRange};
use ty_python_semantic::CallSpecialization;
use ty_python_semantic::reified::{has_classmethod_binding, reified_type_param_names};

use super::ast_driver::{Fragment, PassContext, TypeAwarePass};
use super::callee_wrap::CalleeWrap;
use super::none_chain::chain_writes_callee;
use super::repeated_underscore::WrittenNames;
use super::source_util::{accessed_end, definition_keyword, line_indent};
use crate::type_info::TypeInfo;

/// marker comment appended to the synthesized `@generic` decorator line. the
/// reverse transpiler keys on it to re-sugar the wrapper back to a bare `def`;
/// a hand-written `@generic` (without the marker) is left untouched. this
/// stands in for the `ReifiedGeneric` `LoweringMap` provenance the design doc
/// describes — the current pipeline carries provenance as an emitted token
pub(crate) const REIFIED_MARKER: &str = "  # basedpython: reified";

struct ReifiedGeneric<'src> {
    source: &'src str,
    types: &'src dyn TypeInfo,
    /// zero-width insertions of the `@generic` decorator line
    edits: Vec<(TextRange, String)>,
    /// at least one function reified — emit the polyfill + its imports
    used: bool,
    /// a reified function was found but the target is below 3.12
    below_312: Vec<String>,
    /// a reified function has a pep 696 default but the target is below 3.13
    defaulted_below_313: Vec<String>,
    /// a function that forwards its type parameters, with the version the target is below
    forwarding_too_old: Vec<(String, &'static str)>,
    /// a reified function is classmethod-decorated — unsupported
    classmethods: Vec<String>,
    supports_native_generics: bool,
    supports_param_defaults: bool,
}

impl<'src> ReifiedGeneric<'src> {
    fn new(source: &'src str, types: &'src dyn TypeInfo, min_version: PythonVersion) -> Self {
        Self {
            source,
            types,
            edits: Vec::new(),
            used: false,
            below_312: Vec::new(),
            defaulted_below_313: Vec::new(),
            forwarding_too_old: Vec::new(),
            classmethods: Vec::new(),
            supports_native_generics: min_version >= PythonVersion::PY312,
            supports_param_defaults: min_version >= PythonVersion::PY313,
        }
    }

    fn wrap(&mut self, function: &StmtFunctionDef) {
        let forwarded = self.types.forwarded_type_params(function);
        if reified_type_param_names(PySourceType::BasedPython, function).is_empty() {
            if forwarded.names.is_empty() {
                return;
            }
            // erased, the function would build a value that records nothing, and a test of it
            // would answer `False` where the checker says `True`
            let has_default = function
                .type_params
                .as_deref()
                .is_some_and(|tp| tp.type_params.iter().any(|p| p.default().is_some()));
            if !self.supports_native_generics {
                self.forwarding_too_old
                    .push((super::describe_function(function), "3.12"));
                return;
            }
            if has_default && !self.supports_param_defaults {
                self.forwarding_too_old
                    .push((super::describe_function(function), "3.13"));
                return;
            }
        }
        if !self.supports_native_generics {
            self.below_312.push(super::describe_function(function));
            return;
        }
        // any default in the list makes the native header 3.13-only syntax,
        // even on parameters that don't themselves reify
        if !self.supports_param_defaults
            && function
                .type_params
                .as_deref()
                .is_some_and(|tp| tp.type_params.iter().any(|p| p.default().is_some()))
        {
            self.defaulted_below_313
                .push(super::describe_function(function));
            return;
        }
        if has_classmethod_binding(function) {
            self.classmethods.push(function.name.id.to_string());
            return;
        }
        // the decorator goes on its own line directly above the `def`/`async`
        // keyword — innermost, below any user decorators and below what a
        // modifier written on the header line (`static def`) is lowered to —
        // sharing the header's indentation. the keyword is the first token after
        // the decorators, modifiers among them
        let name_start = function.name.range().start();
        let indent = line_indent(self.source, name_start);
        let anchor = definition_keyword(self.source, function);
        // what the runtime type-parameter list doesn't say: the parameters a call may leave
        // out, and the ones written after a bare `*`, which a call only gives by name
        let optional: Vec<String> = forwarded.optional().map(ToString::to_string).collect();
        let keyword_only: Vec<String> = function
            .type_params
            .as_deref()
            .and_then(|type_params| {
                let start = usize::try_from(type_params.separators.keyword_only_start?).ok()?;
                Some(
                    type_params
                        .type_params
                        .get(start..)?
                        .iter()
                        .map(|param| param.name().id.to_string())
                        .collect(),
                )
            })
            .unwrap_or_default();
        let declarations: Vec<String> = [("optional", optional), ("keyword_only", keyword_only)]
            .into_iter()
            .filter(|(_, names)| !names.is_empty())
            .map(|(declaration, names)| format!("{declaration}={}", names_tuple(&names)))
            .collect();
        let wrapper = if declarations.is_empty() {
            "@generic".to_owned()
        } else {
            format!("@generic.declared({})", declarations.join(", "))
        };
        self.edits.push((
            TextRange::empty(anchor),
            format!("{wrapper}{REIFIED_MARKER}\n{indent}"),
        ));
        self.used = true;
    }
}

/// whether the python `function` is lowered to keeps its type parameters, for the body to read
/// as values: it reads one itself, or forwards one. a target that can hold none refuses both
pub(super) fn keeps_type_parameters(types: &dyn TypeInfo, function: &StmtFunctionDef) -> bool {
    !reified_type_param_names(PySourceType::BasedPython, function).is_empty()
        || !types.forwarded_type_params(function).names.is_empty()
}

/// `names` as a python tuple of strings
fn names_tuple(names: &[String]) -> String {
    let quoted: Vec<String> = names.iter().map(|name| format!("\"{name}\"")).collect();
    match quoted.as_slice() {
        [one] => format!("({one},)"),
        _ => format!("({})", quoted.join(", ")),
    }
}

impl<'ast> Visitor<'ast> for ReifiedGeneric<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::FunctionDef(function) = stmt {
            self.wrap(function);
        }
        walk_stmt(self, stmt);
    }
}

/// what is written around the callee of `call` where its specialization goes through the
/// `_by_specialized` runtime helper
pub(super) fn callee_wrap(
    call: &ExprCall,
    types: &dyn TypeInfo,
    written: WrittenNames<'_>,
    min_version: PythonVersion,
) -> Option<CalleeWrap> {
    types
        .reified_call_specialization(call, min_version)
        .filter(|specialization| specialization.through_helper)
        .map(|specialization| helper_wrap(&specialization, written))
}

fn helper_wrap(specialization: &CallSpecialization, written: WrittenNames<'_>) -> CalleeWrap {
    CalleeWrap {
        before: "_by_specialized(".to_owned(),
        after: vec![Fragment::Lit(written.spelled(&specialization.suffix))],
        helpers: BTreeSet::from([crate::runtime::SPECIALIZED]),
    }
}

/// inserts the inferred `[...]` specialization at bare reified call sites
struct SpecializationInjector<'ti> {
    source: &'ti str,
    types: &'ti dyn TypeInfo,
    written: WrittenNames<'ti>,
    min_version: PythonVersion,
    edits: Vec<(TextRange, String)>,
    /// the callees written as an argument of the `_by_specialized` runtime helper. each is one
    /// edit passing the callee through, so a wrapper around the whole call stays outside the
    /// helper and a lowering of the receiver stays inside it
    helper_edits: Vec<(TextRange, Vec<Fragment>)>,
}

impl<'ast> Visitor<'ast> for SpecializationInjector<'_> {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Call(call) = expr
            && let Some(specialization) = self
                .types
                .reified_call_specialization(call, self.min_version)
        {
            if specialization.through_helper {
                if !chain_writes_callee(&call.func, self.types) {
                    self.helper_edits.push((
                        call.func.range(),
                        helper_wrap(&specialization, self.written)
                            .around(vec![Fragment::argument(&call.func)]),
                    ));
                }
            } else {
                let suffix = self.written.spelled(&specialization.suffix);
                self.edits.push((
                    TextRange::empty(accessed_end(
                        self.source,
                        &call.func,
                        call.arguments.start(),
                    )),
                    suffix,
                ));
            }
        }
        walk_expr(self, expr);
    }
}

pub(crate) struct ReifiedGenericPass<'src> {
    source: &'src str,
    written: WrittenNames<'src>,
    min_version: PythonVersion,
}

impl<'src> ReifiedGenericPass<'src> {
    pub(crate) fn new(
        source: &'src str,
        written: WrittenNames<'src>,
        min_version: PythonVersion,
    ) -> Self {
        Self {
            source,
            written,
            min_version,
        }
    }
}

impl TypeAwarePass for ReifiedGenericPass<'_> {
    // reification hands a function its type arguments as values when it is
    // called, and a call through the stub's declaration is one it never sees
    fn runtime_only(&self) -> bool {
        true
    }

    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut inner = ReifiedGeneric::new(self.source, types, self.min_version);
        for stmt in stmts {
            inner.visit_stmt(stmt);
        }
        // bare calls of reified generics: inject the specialization ty inferred
        // from the arguments (`f(1)` → `f[int](1)`), so the call routes through
        // `generic.__getitem__` exactly like an explicit one. ty accepts a bare
        // call only when this injection exists, so the two stay in agreement
        let mut injector = SpecializationInjector {
            source: self.source,
            types,
            written: self.written,
            min_version: self.min_version,
            edits: Vec::new(),
            helper_edits: Vec::new(),
        };
        for stmt in stmts {
            injector.visit_stmt(stmt);
        }
        if !injector.helper_edits.is_empty() {
            ctx.runtime.insert(crate::runtime::SPECIALIZED);
        }
        ctx.template_edits.extend(injector.helper_edits);
        ctx.text_edits.extend(injector.edits);
        if let Some(name) = inner.below_312.first() {
            ctx.errors.push(format!(
                "{name} has reified type parameters, so it requires python 3.12 or newer: \
                 reification reuses pep 695 closure cells, which need native \
                 type-parameter syntax in the generated python"
            ));
            return;
        }
        if let Some(name) = inner.defaulted_below_313.first() {
            ctx.errors.push(format!(
                "{name} has reified type parameters and a type-parameter default, \
                 which requires python 3.13 or newer: reification keeps the native \
                 pep 695 parameter list in the generated python, and pep 696 \
                 defaults are not valid syntax before 3.13"
            ));
            return;
        }
        if let Some((name, version)) = inner.forwarding_too_old.first() {
            ctx.errors.push(format!(
                "{name} forwards its type parameters into a specialization, \
                 which requires python {version} or newer: it takes its type arguments as a \
                 reified function does, through the native pep 695 parameter list"
            ));
            return;
        }
        if let Some(name) = inner.classmethods.first() {
            ctx.errors.push(format!(
                "classmethod `{name}` cannot have reified type parameters: the \
                 classmethod binding hides the function whose closure holds the \
                 reified cells"
            ));
            return;
        }
        if inner.used {
            ctx.runtime.insert(crate::runtime::GENERIC);
        }
        ctx.text_edits.extend(inner.edits);
    }
}

#[cfg(test)]
mod tests {
    use crate::python_passthrough::unchanged;
    use crate::{Config, transpile};
    use indoc::indoc;
    use ruff_python_ast::PythonVersion;

    fn check_at(input: &str, expected: &str, version: PythonVersion) {
        assert_eq!(out_at(input, version), expected);
    }

    fn out_at(input: &str, version: PythonVersion) -> String {
        let config = Config {
            min_version: version,
            ..Config::test_default()
        };
        transpile(input, &config).unwrap()
    }

    #[test]
    fn value_position_use_wraps_with_generic() {
        // reading `T` in the body is what makes the function reified. the
        // wrapper's own source is `_by_runtime.py`'s to specify, so the expected
        // preamble is read from there rather than repeated here
        let mut preamble = crate::runtime::inline(
            [crate::runtime::GENERIC],
            &[],
            crate::transforms::repeated_underscore::WrittenNames::new(""),
            crate::transforms::repeated_underscore::WrittenNames::new(""),
        )
        .join("\n");
        preamble.push('\n');
        check_at(
            indoc! {"
                def f[T](t: object):
                    return isinstance(t, T)
                f[int](1)
            "},
            &format!(
                "{preamble}@generic  # basedpython: reified\ndef f[T](t: object):\n    return isinstance(t, T)\nf[int](1)\n"
            ),
            PythonVersion::PY312,
        );
    }

    #[test]
    fn annotation_only_use_is_not_reified() {
        // T appears only in annotations — erased generic, call site stripped,
        // no @generic wrapper
        check_at(
            indoc! {"
                def f[T](x: T) -> T:
                    return x
                f[int](1)
            "},
            indoc! {"
                def f[T](x: T) -> T:
                    return x
                f(1)
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn reified_call_site_not_stripped() {
        // the specialized call must route through generic.__getitem__, so the
        // `[int]` is preserved (not stripped to `f(1)`)
        let out = transpile(
            indoc! {"
                def f[T]():
                    print(T)
                f[int]()
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("f[int]()"),
            "call site should keep [int]: {out}"
        );
        assert!(
            out.contains("@generic  # basedpython: reified"),
            "function should be wrapped: {out}"
        );
    }

    #[test]
    fn print_value_position_wraps() {
        let out = transpile(
            indoc! {"
                def f[T]():
                    print(T)
                f[int]()
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(out.contains("@generic"), "should wrap: {out}");
    }

    const BOX: &str = "class Box[T]:\n    def __init__(self, t: T):\n        self.t: T = t\n";

    #[test]
    fn a_construction_forwards_a_parameter_it_records() {
        let out = out_at(
            &format!("{BOX}def f[T](t: T) -> object:\n    return Box(t)\nf(1)\n"),
            PythonVersion::PY312,
        );
        assert!(
            out.contains(
                "@generic.declared(optional=(\"T\",))  # basedpython: reified\n\
                 def f[T](t: T) -> object:\n    return Box[T](t)\nf[_by_lit(1)](1)\n"
            ),
            "{out}"
        );
    }

    #[test]
    fn a_function_nothing_is_forwarded_from_stays_erased() {
        let out = out_at(
            "def f[T](t: T) -> list[T]:\n    return [t]\nf(1)\n",
            PythonVersion::PY312,
        );
        assert!(!out.contains("generic"), "{out}");
        assert!(out.contains("\nf(1)\n"), "{out}");
    }

    #[test]
    fn a_call_forwards_what_its_callee_forwards() {
        let out = out_at(
            &format!(
                "{BOX}def f[T](t: T) -> object:\n    return Box(t)\n\
                 def g[U](u: U) -> object:\n    return f(u)\ng(1)\n"
            ),
            PythonVersion::PY312,
        );
        assert!(
            out.contains(
                "@generic.declared(optional=(\"U\",))  # basedpython: reified\n\
                 def g[U](u: U) -> object:\n    return f[U](u)\ng[_by_lit(1)](1)\n"
            ),
            "{out}"
        );
    }

    #[test]
    fn a_recursive_call_hands_on_its_own_parameter() {
        let out = out_at(
            &format!(
                "{BOX}def f[T](t: T, n: int) -> object:\n    \
                 if n == 0:\n        return Box(t)\n    return f(t, n - 1)\nf(1, 1)\n"
            ),
            PythonVersion::PY312,
        );
        assert!(out.contains("return Box[T](t)"), "{out}");
        assert!(out.contains("return f[T](t, n - 1)"), "{out}");
    }

    #[test]
    fn a_reified_callee_requires_what_is_forwarded_to_it() {
        // the callee reads the value, so the plain `@generic` wrapper rejects a call without it
        let out = out_at(
            "def f[T](t: T):\n    print(T)\ndef g[U](u: U):\n    f(u)\ng(1)\n",
            PythonVersion::PY312,
        );
        assert!(
            out.contains(
                "@generic  # basedpython: reified\ndef g[U](u: U):\n    f[U](u)\ng[_by_lit(1)](1)\n"
            ),
            "{out}"
        );
    }

    #[test]
    fn a_call_with_no_spelling_for_a_forwarded_parameter_stays_bare() {
        let out = out_at(
            &format!(
                "{BOX}def f[T](t: T) -> object:\n    return Box(t)\n\
                 def g(x):\n    return f(x)\n"
            ),
            PythonVersion::PY312,
        );
        assert!(out.contains("def g(x):\n    return f(x)\n"), "{out}");
    }

    #[test]
    fn a_method_that_forwards_tolerates_an_override_that_does_not() {
        let out = out_at(
            &format!(
                "{BOX}class C:\n    def m[T](self, t: T) -> object:\n        return Box(t)\n\
                 def f(c: C):\n    return c.m(1)\n"
            ),
            PythonVersion::PY312,
        );
        assert!(
            out.contains("return _by_specialized(c.m, _by_lit(1))(1)"),
            "{out}"
        );
    }

    #[test]
    fn a_wrapper_around_a_forwarding_method_call_stays_outside_the_helper() {
        let out = transpile(
            &format!(
                "{BOX}class C:\n    def m[T](self, t: T) -> Box[T]:\n        return Box(t)\n\
                 def f(c: C?):\n    y = c!.m(1)\n    return y\n"
            ),
            &Config {
                min_version: PythonVersion::PY312,
                soundness: crate::config::SoundnessPositions::all(),
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains(
                "y = _soundness_parametric(_by_specialized(_force_unwrap(c).m, int)(1), Box[int], (0,))"
            ),
            "{out}"
        );
    }

    /// erased, the function would build a value that records nothing, and `f(1) is Box[1]`
    /// would answer `False`, so a target without native generics refuses it as it refuses a
    /// function that reads the type argument itself
    #[test]
    fn a_target_without_native_generics_refuses_a_forwarded_parameter() {
        let err = transpile(
            &format!("{BOX}def f[T](t: T) -> object:\n    return Box(t)\nf(1)\n"),
            &Config {
                min_version: PythonVersion::PY311,
                ..Config::test_default()
            },
        )
        .unwrap_err();
        assert!(
            err.contains("`f` forwards its type parameters") && err.contains("python 3.12"),
            "{err}"
        );
    }

    #[test]
    fn a_default_needs_3_13_to_forward() {
        let source = format!("{BOX}def f[T = int](t: T) -> object:\n    return Box(t)\n");
        let err = transpile(
            &source,
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap_err();
        assert!(
            err.contains("`f` forwards its type parameters") && err.contains("python 3.13"),
            "{err}"
        );
        assert!(out_at(&source, PythonVersion::PY313).contains("generic.declared"));
    }

    #[test]
    fn a_classmethod_has_no_function_to_rebuild() {
        let out = out_at(
            &format!(
                "{BOX}class C:\n    @classmethod\n    \
                 def m[T](cls, t: T) -> object:\n        return Box(t)\n"
            ),
            PythonVersion::PY312,
        );
        assert!(!out.contains("generic"), "{out}");
        assert!(out.contains("return Box(t)"), "{out}");
    }

    #[test]
    fn a_classmethod_spelled_through_builtins_has_no_function_to_rebuild() {
        let out = out_at(
            &format!(
                "import builtins\n{BOX}class C:\n    @builtins.classmethod\n    \
                 def m[T](cls, t: T) -> object:\n        return Box(t)\n"
            ),
            PythonVersion::PY312,
        );
        assert!(!out.contains("generic"), "{out}");
        assert!(out.contains("return Box(t)"), "{out}");
    }

    #[test]
    fn a_parameter_that_hides_the_type_parameter_is_not_forwarded() {
        let out = out_at(
            &format!("{BOX}def f[T](T: T) -> object:\n    return Box(T)\n"),
            PythonVersion::PY312,
        );
        assert!(!out.contains("generic.declared"), "{out}");
    }

    #[test]
    fn variadic_type_param_wraps() {
        // a `*Ts` in a value position reifies on its own — the wrapper binds it
        // to the run of type arguments it absorbs, so the call site keeps them
        let out = transpile(
            indoc! {"
                def f[T, *Args]():
                    print(T, Args)
                f[int, str, bool]()
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("@generic  # basedpython: reified"),
            "should wrap: {out}"
        );
        assert!(
            out.contains("f[int, str, bool]()"),
            "every type argument should survive: {out}"
        );
    }

    #[test]
    fn variadic_default_injects_its_whole_run() {
        // the default is a run of arguments, so it spells as that many —
        // `[tuple[int, str]]` would bind the tuple itself as one argument
        let out = transpile(
            indoc! {"
                def f[*Ts = *tuple[int, str]]():
                    print(Ts)
                f()
            "},
            &Config {
                min_version: PythonVersion::PY313,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("\nf[int, str]()"),
            "the default run should inject flattened: {out}"
        );
    }

    #[test]
    fn keyword_pack_specialization_routes_through_getitem() {
        // a subscript takes no keywords, so the pack's fields go through the
        // wrapper's `__getitem__` call form
        let out = transpile(
            indoc! {"
                def f[T, **Kwargs]():
                    print(T, Kwargs)
                f[int, foo=str]()
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("\nf.__getitem__(int, foo=str)()"),
            "the fields should route through __getitem__: {out}"
        );
    }

    #[test]
    fn erased_keyword_pack_specialization_is_stripped() {
        // no value-position use, so nothing is wrapped — the specialization is
        // erased entirely rather than lowered to a `__getitem__` a plain
        // function does not have
        let out = transpile(
            indoc! {"
                def f[**Kwargs]() -> None:
                    pass
                f[foo=int, bar=str]()
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("\nf()"),
            "the specialization should be stripped: {out}"
        );
        assert!(
            !out.contains("__getitem__"),
            "an erased generic has no wrapper to call: {out}"
        );
    }

    #[test]
    fn bare_call_injects_the_inferred_pack() {
        let out = transpile(
            indoc! {"
                def f[**Kwargs](**kwargs: **Kwargs) -> None:
                    print(Kwargs)
                f(a=1, b=\"x\")
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("f.__getitem__(a=int, b=str)(a=1, b=\"x\")"),
            "the solved fields should inject: {out}"
        );
    }

    #[test]
    fn bare_call_injects_the_inferred_variadic() {
        // the run a variadic binds is solved from the arguments, the same way a
        // lone type parameter and a keyword pack are
        let out = transpile(
            indoc! {"
                def f[*Ts](*args: *Ts) -> None:
                    print(Ts)
                f(1, \"a\")
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("f[_by_lit(1), _by_lit(\"a\")](1, \"a\")"),
            "the solved run should inject: {out}"
        );
    }

    #[test]
    fn bare_call_gets_inferred_specialization() {
        let out = transpile(
            indoc! {"
                def f[T](t: T):
                    print(T)
                f(1)
                f(\"x\")
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("f[_by_lit(1)](1)"),
            "int call should inject: {out}"
        );
        assert!(
            out.contains("f[_by_lit(\"x\")](\"x\")"),
            "str call should inject: {out}"
        );
    }

    #[test]
    fn bare_method_call_gets_inferred_specialization() {
        let out = transpile(
            indoc! {"
                class Box:
                    def m[T](self, t: T) -> None:
                        print(T)
                Box().m(1)
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("Box().m[_by_lit(1)](1)"),
            "method call should inject: {out}"
        );
    }

    #[test]
    fn uninferable_bare_call_left_unchanged() {
        // `T` never appears in the signature — nothing to infer. ty reports
        // the call; the transform leaves it for the runtime backstop
        let out = transpile(
            indoc! {"
                def f[T](t: object):
                    print(T)
                f(1)
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("\nf(1)"),
            "uninferable call should stay bare: {out}"
        );
    }

    #[test]
    fn below_312_is_an_error() {
        let err = transpile(
            indoc! {"
                def f[T]():
                    print(T)
            "},
            &Config {
                min_version: PythonVersion::PY311,
                ..Config::test_default()
            },
        )
        .unwrap_err();
        assert!(
            err.contains("3.12"),
            "expected a 3.12 requirement error, got: {err}"
        );
    }

    /// the body reads the parameter `n`, not the type parameter of that name, so nothing is
    /// reified and the function lowers like any other generic one
    #[test]
    fn a_parameter_named_like_the_type_parameter_is_not_a_read_of_it() {
        let output = transpile(
            indoc! {"
                def f[n](n: n) -> n:
                    return n
            "},
            &Config {
                min_version: PythonVersion::PY311,
                ..Config::test_default()
            },
        )
        .expect("transpile failed");
        assert!(
            output.contains("def f(n: _n) -> _n:\n    return n\n"),
            "unexpected output:\n{output}"
        );
    }

    #[test]
    fn default_on_312_is_an_error() {
        // pep 696 defaults are 3.13-only syntax, and a reified function can't
        // fall back to the erased polyfill, so 3.12 targets get a hard error
        let err = transpile(
            indoc! {"
                def f[T = int]():
                    print(T)
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap_err();
        assert!(
            err.contains("3.13"),
            "expected a 3.13 requirement error, got: {err}"
        );
    }

    #[test]
    fn default_on_313_wraps_natively() {
        let out = transpile(
            indoc! {"
                def f[T = int]():
                    print(T)
                f()
            "},
            &Config {
                min_version: PythonVersion::PY313,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("@generic  # basedpython: reified"),
            "should wrap: {out}"
        );
        assert!(
            out.contains("def f[T = int]():"),
            "native defaulted params kept: {out}"
        );
    }

    #[test]
    fn non_generic_function_untouched() {
        unchanged("def f(x):\n    return x\n");
    }

    #[test]
    fn wrapper_goes_innermost_below_user_decorators() {
        // the wrapper must receive the raw function, so it sits directly above
        // the `def`, below any user decorators
        let out = transpile(
            indoc! {"
                class C:
                    @staticmethod
                    def f[T]() -> None:
                        print(T)
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains(
                "    @staticmethod\n    @generic  # basedpython: reified\n    def f[T]() -> None:"
            ),
            "wrapper should be innermost: {out}"
        );
    }

    /// the runtime type-parameter list doesn't say which parameters are keyword-only, so the
    /// wrapper is told
    #[test]
    fn wrapper_declares_its_keyword_only_parameters() {
        let out = transpile(
            "def f[T, *, B, C]() -> None:\n    print(T, B, C)\n",
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains(
                "@generic.declared(keyword_only=(\"B\", \"C\"))  # basedpython: reified\ndef f[T, B, C]() -> None:"
            ),
            "{out}"
        );
    }

    /// a modifier written on the header is lowered to a decorator above the wrapper, as one
    /// written on its own line is
    #[test]
    fn wrapper_goes_innermost_below_header_modifiers() {
        let out = transpile(
            indoc! {"
                class C:
                    static def f[T]() -> None:
                        print(T)

                    static async def g[T]() -> None:
                        print(T)
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        for written in [
            "    @staticmethod\n    @generic  # basedpython: reified\n    def f[T]() -> None:",
            "    @staticmethod\n    @generic  # basedpython: reified\n    async def g[T]() -> None:",
        ] {
            assert!(out.contains(written), "wrapper should be innermost: {out}");
        }
    }

    #[test]
    fn async_wrapper_sits_above_async_keyword() {
        let out = transpile(
            indoc! {"
                async def f[T]() -> None:
                    print(T)
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("@generic  # basedpython: reified\nasync def f[T]() -> None:"),
            "wrapper should precede the async header: {out}"
        );
    }

    #[test]
    fn classmethod_reified_is_an_error() {
        let err = transpile(
            indoc! {"
                class C:
                    @classmethod
                    def f[T](cls) -> None:
                        print(T)
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap_err();
        assert!(
            err.contains("classmethod `f` cannot have reified type parameters"),
            "expected a classmethod reification error, got: {err}"
        );
    }

    #[test]
    fn a_classmethod_spelled_through_builtins_reified_is_an_error() {
        let err = transpile(
            indoc! {"
                import builtins
                class C:
                    @builtins.classmethod
                    def f[T](cls) -> None:
                        print(T)
            "},
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap_err();
        assert!(
            err.contains("classmethod `f` cannot have reified type parameters"),
            "expected a classmethod reification error, got: {err}"
        );
    }

    #[test]
    fn handwritten_generic_decorator_preserved() {
        // a user-written `@generic` (no reified marker) is left as-is — only
        // the synthesized wrapper carries the marker
        let out = transpile(
            "@generic\ndef f(x):\n    return x\n",
            &Config {
                min_version: PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            !out.contains("basedpython: reified"),
            "should not add the marker to a hand-written decorator: {out}"
        );
    }

    #[test]
    fn reified_cell_forwards_to_a_reified_call() {
        // a caller that reifies `T` holds it in a runtime cell, so a bare call
        // that solves the callee's parameter to that same `T` is answerable:
        // the cell forwards as `f[T](…)`. without this the call is an
        // `unspecialized-reified-generic` error and the chain breaks at the
        // first hop that only passes a value along
        let out = transpile(
            indoc! {"
                def f[reified T](data: list[T]): ...

                def middle[reified T](data: list[T]):
                    f(data)
            "},
            &Config {
                min_version: PythonVersion::PY313,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("f[T](data)"),
            "the caller's reified cell forwards as the type argument: {out}"
        );
    }

    #[test]
    fn erased_typevar_does_not_forward() {
        // the mirror of the above: an *erased* type parameter has no runtime
        // cell, so there is nothing to forward and the call must stay bare
        // rather than spelling a name that holds no type at runtime
        let out = transpile(
            indoc! {"
                def f[T](data: list[T]): ...

                def middle[T](data: list[T]):
                    f(data)
            "},
            &Config {
                min_version: PythonVersion::PY313,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("f(data)") && !out.contains("f[T](data)"),
            "an erased type parameter has no cell to forward: {out}"
        );
    }

    /// a stub declares the function. the wrapper that hands it its type
    /// arguments belongs to the implementation, and in a stub it would stand a
    /// runtime class where the signature should be
    #[test]
    fn a_stub_declares_a_reified_function_unwrapped() {
        let config = Config {
            is_stub: true,
            min_version: PythonVersion::PY312,
            ..Config::test_default()
        };
        assert_eq!(
            transpile("def make[reified T]() -> T: ...\n", &config).unwrap(),
            "def make[T]() -> T: ...\n"
        );
    }
}
