//! type-aware pass: synthesize a declared type for a bare class-body
//! assignment from ty's inferred type.
//!
//! ```by
//! class A:
//!     a = 1
//! ```
//!
//! lowers to `a: int = 1` — the attribute's inferred type is promoted
//! (`Literal[1]` → `int`) and spliced in as an annotation, so the class's
//! implicit attribute types become declared.
//!
//! only a bare `<name> = <value>` directly in a class body is rewritten, and a
//! declaration that states no type, `var <name> = <value>`, which is the same
//! assignment.
//! multi-target (`a = b = 1`) and unpacking (`a, b = ...`) assignments are
//! left alone, as are assignments whose value has no faithful annotation: one
//! with an `Unknown` / `Any` part, and one whose type python cannot spell in a
//! type expression, such as a module or a callable. classes where an annotation
//! would change runtime semantics — dataclasses, framework models,
//! `NamedTuple`s, `TypedDict`s, enums — are skipped entirely: in those a bare
//! assignment is a class variable or member, and annotating it would turn it
//! into a field.

use std::collections::BTreeSet;

use ruff_python_ast::helpers::{DeclarationMarker, DeclarationMarkerKind};
use ruff_python_ast::visitor::{Visitor, walk_stmt};
use ruff_python_ast::{Expr, ExprName, Stmt, StmtClassDef};
use ruff_text_size::{Ranged, TextRange};

use crate::transforms::ast_driver::{PassContext, TypeAwarePass};
use crate::transforms::repeated_underscore::WrittenNames;
use crate::type_info::TypeInfo;

pub(crate) struct InferredAnnotationPass<'src> {
    written: WrittenNames<'src>,
    min_version: ruff_python_ast::PythonVersion,
}

impl<'src> InferredAnnotationPass<'src> {
    pub(crate) fn new(
        written: WrittenNames<'src>,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Self {
        Self {
            written,
            min_version,
        }
    }
}

impl TypeAwarePass for InferredAnnotationPass<'_> {
    fn lowering(&self) -> Option<super::ast_driver::Lowering> {
        Some(super::ast_driver::Lowering::InferredAnnotation)
    }

    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut state = State {
            types,
            written: self.written,
            min_version: self.min_version,
            evaluated: ctx.annotations_evaluated,
            edits: Vec::new(),
            modules: BTreeSet::new(),
            imports: BTreeSet::new(),
        };
        for stmt in stmts {
            state.visit_stmt(stmt);
        }
        ctx.text_edits.extend(state.edits);
        ctx.type_only_imports.extend(state.modules);
        ctx.required_imports.extend(state.imports);
    }
}

struct State<'a> {
    types: &'a dyn TypeInfo,
    written: WrittenNames<'a>,
    min_version: ruff_python_ast::PythonVersion,
    /// whether python evaluates a class body's annotations as the class is made
    evaluated: bool,
    edits: Vec<(TextRange, String)>,
    /// the modules a synthesized annotation qualifies a class with that the source never
    /// imported under their own names
    modules: BTreeSet<String>,
    /// the imports of the `typing` names a synthesized annotation reads
    imports: BTreeSet<String>,
}

impl State<'_> {
    fn process_class(&mut self, class: &StmtClassDef) {
        if self.types.class_body_annotation_is_semantic(class) {
            return;
        }
        for stmt in &class.body {
            match stmt {
                Stmt::Assign(assign) => {
                    // only a single `<name> = <value>` — chained (`a = b = 1`) and
                    // unpacking (`a, b = ...`) targets have no single declared type
                    if let [Expr::Name(name)] = assign.targets.as_slice() {
                        self.process_assign(name, &assign.value);
                    }
                }
                Stmt::AnnAssign(declaration)
                    if let Expr::Name(name) = declaration.target.as_ref()
                        && let Some(value) = &declaration.value
                        && states_no_type(&declaration.annotation) =>
                {
                    self.process_assign(name, value);
                }
                _ => {}
            }
        }
    }

    fn process_assign(&mut self, name: &ExprName, value: &Expr) {
        // dunders (`__slots__`, `__match_args__`, ...) are class machinery, not
        // typed attributes — annotating them is noise (and `__slots__ = ()` is
        // exactly what the enum lowering re-feeds through this pipeline)
        if is_dunder(name.id.as_str()) {
            return;
        }
        let Some(annotation) = self.types.inferred_annotation(value, self.min_version) else {
            return;
        };
        let pos = name.range().end();
        self.edits.push((
            TextRange::new(pos, pos),
            format!(
                ": {}",
                annotation.annotation_in(self.written, self.evaluated)
            ),
        ));
        self.modules.extend(annotation.modules.iter().cloned());
        self.imports
            .extend(annotation.typing_imports_in(self.written));
        // the lowering defines the class an implicit name reads in place of this import
        self.imports.extend(
            annotation
                .implicit_classes
                .iter()
                .map(|class| format!("from _basedpython_extensions import {class}")),
        );
    }
}

/// whether a declaration's annotation is the marker of `[modifiers] <name> = <value>`,
/// which declares no type of its own
fn states_no_type(annotation: &Expr) -> bool {
    matches!(annotation, Expr::Name(marker) if DeclarationMarker::from_id(marker.id.as_str())
        .is_some_and(|marker| marker.kind == DeclarationMarkerKind::Assign))
}

fn is_dunder(name: &str) -> bool {
    name.len() > 4 && name.starts_with("__") && name.ends_with("__")
}

impl<'ast> Visitor<'ast> for State<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::ClassDef(class) = stmt {
            self.process_class(class);
        }
        walk_stmt(self, stmt);
    }
}

#[cfg(test)]
mod tests {
    use crate::python_passthrough::unchanged;
    use crate::{Config, transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        assert_eq!(
            transpile(input, &Config::test_default()).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    #[test]
    fn int_attribute() {
        check(
            indoc! {"
                class A:
                    a = 1
            "},
            indoc! {"
                class A:
                    a: int = 1
            "},
        );
    }

    /// a class nested in another class of the same module is reached through the outer one,
    /// which is still being made where a class-body annotation is evaluated, so the annotation
    /// is a string rather than an import of the module it is written in
    #[test]
    fn a_nested_class_is_reached_through_its_outer_class() {
        check(
            indoc! {"
                class D:
                    class Inner: ...

                    x = Inner()
            "},
            indoc! {r#"
                class D:
                    class Inner: ...

                    x: "D.Inner" = Inner()
            "#},
        );
    }

    /// `var` and a modifier chain declare no type, so the member is the bare assignment
    /// it lowers to and gets the same annotation
    #[test]
    fn a_declaration_stating_no_type_is_annotated() {
        check(
            indoc! {"
                class A:
                    var a = 0
                    b = 0
                    var c = 1.5
                    private var d = \"x\"
                    protected e = [1]
            "},
            indoc! {"
                class A:
                    a: int = 0
                    b: int = 0
                    c: float = 1.5
                    __d: str = \"x\"
                    _e: list[int] = [1]
            "},
        );
    }

    /// outside a class body a declaration is left as the assignment it lowers to, as a
    /// bare one is
    #[test]
    fn a_declaration_outside_a_class_is_left_bare() {
        check(
            indoc! {"
                var a = 0
                b = 0
                def f():
                    var c = 0
                    return c
            "},
            indoc! {"
                a = 0
                b = 0
                def f():
                    c = 0
                    return c
            "},
        );
    }

    #[test]
    fn str_and_bool_attributes() {
        check(
            indoc! {"
                class A:
                    name = \"x\"
                    flag = True
            "},
            indoc! {"
                class A:
                    name: str = \"x\"
                    flag: bool = True
            "},
        );
    }

    #[test]
    fn list_literal_attribute() {
        check(
            indoc! {"
                class A:
                    xs = [1, 2]
            "},
            indoc! {"
                class A:
                    xs: list[int] = [1, 2]
            "},
        );
    }

    #[test]
    fn instance_attribute() {
        check(
            indoc! {"
                class B: ...
                class A:
                    b = B()
            "},
            indoc! {"
                class B: ...
                class A:
                    b: B = B()
            "},
        );
    }

    #[test]
    fn class_object_attribute() {
        // the class object's own type has no annotation form; `type[int]` is
        // what ty reads back off the undeclared attribute
        check(
            indoc! {"
                class A:
                    x = int
            "},
            indoc! {"
                class A:
                    x: type[int] = int
            "},
        );
    }

    #[test]
    fn nested_class_object_attribute() {
        check(
            indoc! {"
                class A:
                    x = (int, 1)
            "},
            indoc! {"
                class A:
                    x: tuple[type[int], int] = (int, 1)
            "},
        );
    }

    #[test]
    fn class_object_in_invariant_position_left_bare() {
        // `list` is invariant, so ty keeps the class object precise
        // (`list[<class 'int'>]`) — a type with no python spelling
        unchanged(indoc! {"
            class A:
                xs = [int]
        "});
    }

    #[test]
    fn a_class_the_file_does_not_bind_is_qualified() {
        // `Decimal` is bound here as `Dec`, so the bare name ty displays would
        // be unresolved in the output — the spelling names the module instead.
        // the module may be one the source imports only for a checker, so the
        // annotation is a string the class body does not evaluate, and with
        // imports not deferred the module is imported for a checker alone
        check(
            indoc! {"
                from decimal import Decimal as Dec
                class A:
                    d = Dec(1)
            "},
            indoc! {"
                from typing import TYPE_CHECKING
                if TYPE_CHECKING:
                    import decimal
                from decimal import Decimal as Dec
                class A:
                    d: \"decimal.Decimal\" = Dec(1)
            "},
        );
    }

    /// where imports are deferred, the module is imported with the others, so it runs only
    /// when `typing.get_type_hints` reads the annotation
    #[test]
    fn a_module_a_synthesized_annotation_names_is_deferred_with_the_other_imports() {
        let out = transpile(
            indoc! {"
                from decimal import Decimal as Dec
                class A:
                    d = Dec(1)
            "},
            &Config::default(),
        )
        .unwrap();
        assert!(out.contains("decimal = _lazy_module(\"decimal\")"), "{out}");
        assert!(
            out.contains("d: \"decimal.Decimal\" = _by_lazy.Dec(1)"),
            "{out}"
        );
        assert!(!out.contains("TYPE_CHECKING"), "{out}");
    }

    /// below 3.10 the output defers every annotation, and from 3.14 python does, so the
    /// annotation is written as it is
    #[test]
    fn a_deferred_synthesized_annotation_is_not_a_string() {
        for min_version in [crate::PythonVersion::PY39, crate::PythonVersion::PY314] {
            let out = transpile(
                indoc! {"
                    from decimal import Decimal as Dec
                    class A:
                        d = Dec(1)
                "},
                &Config {
                    min_version,
                    ..Config::test_default()
                },
            )
            .unwrap();
            assert!(out.contains("d: decimal.Decimal = Dec(1)"), "{out}");
        }
    }

    /// and the block stays a block. it opens with a `from typing import TYPE_CHECKING`,
    /// and merging the imports by module treated the whole thing as one such line — every
    /// `typing` name that sorts after `TYPE_CHECKING` was then appended to the block's last
    /// line, inside the block: `if TYPE_CHECKING:\n    import decimal, final`
    #[test]
    fn a_typing_import_is_not_merged_into_the_type_checking_block() {
        check(
            indoc! {"
                from decimal import Decimal as Dec

                final class A:
                    d = Dec(1)
            "},
            indoc! {"
                from typing import final
                from typing import TYPE_CHECKING
                if TYPE_CHECKING:
                    import decimal
                from decimal import Decimal as Dec

                @final
                class A:
                    d: \"decimal.Decimal\" = Dec(1)
            "},
        );
    }

    #[test]
    fn a_class_shadowed_by_its_own_module_is_qualified() {
        // `datetime` names the *module* in the output, so the bare display would
        // read as a module in a type expression. no import is added: the source
        // already reaches the module under that name
        check(
            indoc! {"
                import datetime
                class A:
                    d = datetime.datetime.now()
            "},
            indoc! {"
                import datetime
                class A:
                    d: datetime.datetime = datetime.datetime.now()
            "},
        );
    }

    #[test]
    fn a_typing_name_the_source_never_wrote_is_imported() {
        // the implicit-typing pass only sees names written in the source, and a
        // synthesized annotation is not in it
        check(
            indoc! {"
                def boom():
                    raise ValueError
                class A:
                    n = boom()
            "},
            // the import redirect retargets `Never` for the 3.10 default
            indoc! {"
                from typing_extensions import Never
                def boom():
                    raise ValueError
                class A:
                    n: Never = boom()
            "},
        );
    }

    /// a module that binds a `typing` name to something of its own keeps it, and the
    /// annotation reads `typing`'s under a name of its own
    #[test]
    fn a_typing_name_the_module_binds_otherwise_is_imported_fresh() {
        check(
            indoc! {"
                Never = 4
                def boom():
                    raise ValueError
                class A:
                    n = boom()
            "},
            indoc! {"
                from typing_extensions import Never as _Never
                Never = 4
                def boom():
                    raise ValueError
                class A:
                    n: _Never = boom()
            "},
        );
    }

    /// ty reports the modules a *type* lives in, which is not the same question as which
    /// ones its spelling names: the type spelled `None` is reported as living in `types`,
    /// and importing it bought the emitted file an `import types` that nothing in it read
    #[test]
    fn a_module_the_spelling_does_not_name_is_not_imported() {
        check(
            indoc! {"
                class A:
                    a = None
            "},
            indoc! {"
                class A:
                    a: None = None
            "},
        );
    }

    /// a `typing` name basedpython does not bind implicitly has no import to write, so the
    /// annotation is refused rather than written. `Literal` is such a name, and a generator
    /// keeps one inside its element type where promotion cannot reach it — written out, the
    /// emitted file read a `Literal` it never imported
    #[test]
    fn an_annotation_naming_an_unimportable_typing_name_is_refused() {
        let source = "class A:\n    g = (x for x in [1])\n";
        let config = Config {
            min_version: ruff_python_ast::PythonVersion::PY313,
            ..Config::test_default()
        };
        assert_eq!(transpile(source, &config).unwrap(), source);
    }

    #[test]
    fn a_class_local_to_a_function_is_left_bare() {
        // its qualified name is not a dotted path, so it has no spelling at all
        unchanged(indoc! {"
            def outer():
                class Local: ...
                return Local()
            class A:
                l = outer()
        "});
    }

    #[test]
    fn module_attribute_left_bare() {
        unchanged(indoc! {"
            import os
            class A:
                m = os
        "});
    }

    #[test]
    fn function_attribute_left_bare() {
        // a function's promoted type renders in arrow form, which is not a
        // python type expression
        unchanged(indoc! {"
            def g(a: int) -> str:
                return \"\"
            class A:
                f = g
        "});
    }

    #[test]
    fn empty_list_left_bare() {
        // `[]` infers `list[Unknown]` — a dynamic part with no faithful
        // annotation, so the assignment stays as-is
        unchanged(indoc! {"
            class A:
                xs = []
        "});
    }

    #[test]
    fn already_annotated_unchanged() {
        unchanged(indoc! {"
            class A:
                a: int = 1
        "});
    }

    #[test]
    fn chained_target_unchanged() {
        unchanged(indoc! {"
            class A:
                a = b = 1
        "});
    }

    #[test]
    fn tuple_target_unchanged() {
        unchanged(indoc! {"
            class A:
                a, b = 1, 2
        "});
    }

    #[test]
    fn module_level_assignment_unchanged() {
        // the feature is scoped to class attributes; a module-level binding
        // may be reassigned with a different type, so it stays inferred
        unchanged("a = 1\n");
    }

    #[test]
    fn method_local_unchanged() {
        unchanged(indoc! {"
            class A:
                def f(self):
                    x = 1
                    return x
        "});
    }

    #[test]
    fn nested_class_attribute() {
        check(
            indoc! {"
                class Outer:
                    class Inner:
                        a = 1
            "},
            indoc! {"
                class Outer:
                    class Inner:
                        a: int = 1
            "},
        );
    }

    #[test]
    fn dunder_slots_left_bare() {
        unchanged(indoc! {"
            class A:
                __slots__ = (\"x\",)
        "});
    }

    #[test]
    fn dataclass_field_left_bare() {
        // in a dataclass a bare assignment is a plain class variable, not a
        // field; annotating it would turn it into a constructor parameter
        unchanged(indoc! {"
            from dataclasses import dataclass
            @dataclass
            class A:
                a = 1
        "});
    }

    #[test]
    fn enum_member_left_bare() {
        // a bare assignment in an enum is a member, not a typed attribute
        unchanged(indoc! {"
            from enum import Enum
            class Color(Enum):
                RED = 1
                GREEN = 2
        "});
    }
}
