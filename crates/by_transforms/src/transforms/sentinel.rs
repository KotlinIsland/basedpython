//! lowers basedpython `sentinel A` to `A = sentinel("A")`, PEP 661's builtin, on python 3.15
//! and later, and to `A = Sentinel("A")` from `typing_extensions` before it. in a class body
//! the name passed is qualified by the classes, `sentinel("C.A")`, which is what pickle finds
//! the sentinel by
//!
//! the parser emits the surface form as a synthetic
//! `AnnAssign { target: A, annotation: __sentinel__, value: None }`.
//! the annotation's range covers the `sentinel` keyword text

use std::cell::Cell;

use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::transformer::{Transformer, walk_stmt};
use ruff_python_ast::{
    Arguments, AtomicNodeIndex, Expr, ExprCall, ExprContext, ExprName, ExprStringLiteral,
    PythonVersion, Stmt, StmtAssign, StringLiteral, StringLiteralFlags, StringLiteralValue,
};
use ruff_text_size::TextRange;

use super::qualified_name::QualifiedNames;
use super::repeated_underscore::WrittenNames;

pub(crate) struct Sentinel<'a> {
    /// the name the constructor is written under
    constructor: String,
    /// whether the constructor is the builtin, which needs no import. a module that binds
    /// `sentinel` itself reads the builtin under another name, which
    /// [`WrittenNames::builtin_imports`] imports
    builtin: bool,
    written: WrittenNames<'a>,
    /// the name each declaration passes the constructor
    qualified_names: &'a QualifiedNames,
    changed: Cell<bool>,
    ever_changed: Cell<bool>,
}

impl<'a> Sentinel<'a> {
    /// the lowering for a module that runs on `min_version` and later
    pub(crate) fn new(
        written: WrittenNames<'a>,
        qualified_names: &'a QualifiedNames,
        min_version: PythonVersion,
    ) -> Self {
        let builtin = min_version >= PythonVersion::PY315;
        let constructor = if builtin {
            written.builtin("sentinel")
        } else {
            written.imported("typing_extensions", "Sentinel")
        };
        Self {
            constructor,
            builtin,
            written,
            qualified_names,
            changed: Cell::new(false),
            ever_changed: Cell::new(false),
        }
    }

    pub(crate) fn changed_cell(&self) -> &Cell<bool> {
        &self.changed
    }

    /// the import the lowered declarations need, once one has been lowered
    pub(crate) fn import(&self) -> Option<String> {
        (self.ever_changed.get() && !self.builtin)
            .then(|| self.written.import_from("typing_extensions", &["Sentinel"]))
    }
}

impl Transformer for Sentinel<'_> {
    fn visit_stmt(&self, stmt: &mut Stmt) {
        if let Stmt::AnnAssign(node) = stmt
            && node.value.is_none()
            && let Expr::Name(ann) = node.annotation.as_ref()
            && ann.id.as_str() == "__sentinel__"
            && let Expr::Name(target) = node.target.as_ref()
        {
            let name = target.id.as_str().to_owned();
            let name_arg = self.qualified_names.qualify(node.range.start(), &name);
            let target_expr = Expr::Name(ExprName {
                node_index: AtomicNodeIndex::NONE,
                range: TextRange::default(),
                id: Name::from(name.as_str()),
                ctx: ExprContext::Store,
            });
            let call = Expr::Call(ExprCall {
                node_index: AtomicNodeIndex::NONE,
                range_start: ruff_text_size::TextSize::default(),
                func: Box::new(Expr::Name(ExprName {
                    node_index: AtomicNodeIndex::NONE,
                    range: TextRange::default(),
                    id: Name::from(self.constructor.as_str()),
                    ctx: ExprContext::Load,
                })),
                arguments: Arguments {
                    node_index: AtomicNodeIndex::NONE,
                    range: TextRange::default(),
                    args: thin_vec::ThinVec::from([Expr::StringLiteral(ExprStringLiteral {
                        node_index: AtomicNodeIndex::NONE,
                        range: TextRange::default(),
                        value: StringLiteralValue::single(StringLiteral {
                            node_index: AtomicNodeIndex::NONE,
                            range: TextRange::default(),
                            value: name_arg.into_boxed_str(),
                            flags: StringLiteralFlags::empty()
                                .with_quote_style(ruff_python_ast::str::Quote::Double),
                        }),
                    })]),
                    keywords: thin_vec::ThinVec::new(),
                },
                cast_kind: None,
                is_string_tag: false,
            });
            *stmt = Stmt::Assign(StmtAssign {
                node_index: AtomicNodeIndex::NONE,
                range: TextRange::default(),
                targets: vec![target_expr],
                value: Box::new(call),
                decorator_list: ruff_python_ast::DecoratorList::new(),
            });
            self.changed.set(true);
            self.ever_changed.set(true);
            return;
        }
        walk_stmt(self, stmt);
    }
}

#[cfg(test)]
mod tests {
    use crate::python_passthrough::unchanged;
    use crate::{Config, PythonVersion, transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        assert_eq!(transpile(input, &Config::test_default()).unwrap(), expected);
    }

    fn check_at(min_version: PythonVersion, input: &str, expected: &str) {
        let config = Config {
            min_version,
            ..Config::test_default()
        };
        assert_eq!(transpile(input, &config).unwrap(), expected);
    }

    #[test]
    fn simple() {
        check(
            "sentinel A\n",
            indoc! {"
                from typing_extensions import Sentinel
                A = Sentinel(\"A\")
            "},
        );
    }

    #[test]
    fn multiple() {
        check(
            indoc! {"
                sentinel MISSING
                sentinel UNSET
            "},
            indoc! {"
                from typing_extensions import Sentinel
                MISSING = Sentinel(\"MISSING\")
                UNSET = Sentinel(\"UNSET\")
            "},
        );
    }

    #[test]
    fn polyfill_before_3_15() {
        check_at(
            PythonVersion::PY314,
            "sentinel A\n",
            indoc! {"
                from typing_extensions import Sentinel
                A = Sentinel(\"A\")
            "},
        );
    }

    #[test]
    fn builtin_from_3_15() {
        check_at(
            PythonVersion::PY315,
            "sentinel A\n",
            "A = sentinel(\"A\")\n",
        );
    }

    #[test]
    fn builtin_the_module_binds_is_imported_under_another_name() {
        check_at(
            PythonVersion::PY315,
            indoc! {"
                sentinel = 5
                sentinel A
            "},
            indoc! {"
                from builtins import sentinel as _sentinel
                sentinel = 5
                A = _sentinel(\"A\")
            "},
        );
    }

    #[test]
    fn builtin_a_function_binds_is_imported_under_another_name() {
        check_at(
            PythonVersion::PY315,
            indoc! {"
                def f():
                    sentinel = 5
                    sentinel A
                    return A
            "},
            indoc! {"
                from builtins import sentinel as _sentinel
                def f():
                    sentinel = 5
                    A = _sentinel(\"A\")
                    return A
            "},
        );
    }

    #[test]
    fn builtin_the_module_imports_under_another_name_is_read_under_it() {
        check_at(
            PythonVersion::PY315,
            indoc! {"
                from builtins import sentinel as make
                sentinel = 5
                sentinel A
            "},
            indoc! {"
                from builtins import sentinel as make
                sentinel = 5
                A = make(\"A\")
            "},
        );
    }

    /// pickle finds a class attribute by its path from the module, so a sentinel declared in a
    /// class body is named by the classes it stands in
    #[test]
    fn qualified_by_the_classes_it_stands_in() {
        check_at(
            PythonVersion::PY315,
            indoc! {"
                class A:
                    sentinel B
                    class C:
                        sentinel D
                    if True:
                        sentinel E
            "},
            indoc! {"
                class A:
                    B = sentinel(\"A.B\")
                    class C:
                        D = sentinel(\"A.C.D\")
                    if True:
                        E = sentinel(\"A.E\")
            "},
        );
    }

    /// a class is named in the path as the output spells it
    #[test]
    fn a_renamed_class_is_named_as_it_is_written() {
        check_at(
            PythonVersion::PY315,
            indoc! {"
                class A:
                    protected class B:
                        sentinel C
            "},
            indoc! {"
                class A:
                    class _B:
                        C = sentinel(\"A._B.C\")
            "},
        );
    }

    /// nothing finds a function's locals by a path, so a function starts the path over
    #[test]
    fn a_function_starts_the_path_over() {
        check_at(
            PythonVersion::PY315,
            indoc! {"
                class A:
                    def f(self):
                        sentinel B
                        class C:
                            sentinel D
            "},
            indoc! {"
                class A:
                    def f(self):
                        B = sentinel(\"B\")
                        class C:
                            D = sentinel(\"C.D\")
            "},
        );
    }

    #[test]
    fn a_global_or_nonlocal_name_is_not_qualified() {
        check_at(
            PythonVersion::PY315,
            indoc! {"
                B = None
                class A:
                    global B
                    sentinel B
                    sentinel C
                def f():
                    D = None
                    class E:
                        nonlocal D
                        sentinel D
            "},
            indoc! {"
                B = None
                class A:
                    global B
                    B = sentinel(\"B\")
                    C = sentinel(\"A.C\")
                def f():
                    D = None
                    class E:
                        nonlocal D
                        D = sentinel(\"D\")
            "},
        );
    }

    #[test]
    fn qualified_by_the_polyfill_before_3_15() {
        check_at(
            PythonVersion::PY314,
            indoc! {"
                class A:
                    sentinel B
            "},
            indoc! {"
                from typing_extensions import Sentinel
                class A:
                    B = Sentinel(\"A.B\")
            "},
        );
    }

    /// the sentinel as a default, which is re-evaluated per call as every default that is not
    /// a literal is, and tested with `is`, which is identity
    #[test]
    fn a_sentinel_default_and_its_test() {
        let config = Config {
            min_version: PythonVersion::PY315,
            ..Config::test_default()
        };
        let out = transpile(
            indoc! {"
                sentinel MISSING

                def f(x: int | MISSING = MISSING) -> int:
                    if x is MISSING:
                        return 0
                    return x
            "},
            &config,
        )
        .unwrap();
        assert!(
            out.contains(indoc! {"
                MISSING = sentinel(\"MISSING\")

                def f(x: int | MISSING = _MISSING) -> int:
                    if x is _MISSING:
                        x = MISSING
                    if x is MISSING:
                        return 0
                    return x
            "}),
            "the default is re-evaluated and the test is identity: {out}"
        );
    }

    #[test]
    fn sentinel_identifier_is_passthrough_in_python() {
        unchanged("sentinel = 5\n");
    }

    #[test]
    fn sentinel_call_is_passthrough_in_python() {
        unchanged("from typing_extensions import Sentinel\nA = Sentinel(\"A\")\n");
    }
}
