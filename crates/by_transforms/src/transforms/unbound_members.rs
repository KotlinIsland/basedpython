//! have a value stored in a class bind the instance it is read through where the attribute's type
//! says it does, and keep it from binding where the type says a read is the value itself
//!
//! python calls the `__get__` of a class attribute's value when an instance reads it, and a
//! function's makes a method of it. an attribute typed as a callable is read as that callable,
//! so a function in it would be called with the instance as an argument the type says nothing of:
//!
//! ```by
//! class A:
//!     a: (object) -> None = f
//!
//! A.a = g
//! ```
//!
//! ```python
//! @_by_nobind_members("a")
//! class A:
//!     a: Callable[[object], None] = f
//!
//! _by_nobind_class(A).a = g
//! ```
//!
//! a decorated method is typed as binding, and an object its decorator returned may not, so the
//! class is finished with `@_by_bind_members("a")`, or `@_by_bind_class_members("a")` where it is a
//! classmethod that was decorated. a write of a class's method to another class goes through
//! `_by_bind_class(A)`
//!
//! which attributes those are is the checker's to say
//! ([`unbound_members`](ty_python_semantic::types::unbound_members)). a class is finished once
//! its body has run rather than at each binding: the body reads its own names too, where nothing
//! binds, and what reaches the class is the last value whichever statement bound it. its other
//! decorators run first, as one can put values in the class itself, the way `@dataclass` does the
//! defaults of its fields. a write to a class hands its target to the runtime instead of its
//! value, so one assigning through a tuple, a `for` or a `with` is the same as a plain assignment

use std::fmt::Write;

use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, ExprContext, Stmt, StmtClassDef};
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::ast_driver::{Fragment, PassContext, TypeAwarePass};
use super::source_util::{line_indent, line_start, python_string_literal};
use crate::runtime::{
    BIND_CLASS, BIND_CLASS_MEMBERS, BIND_MEMBERS, Helper, NOBIND_CLASS, NOBIND_MEMBERS,
};
use crate::type_info::TypeInfo;
use ty_python_semantic::types::unbound_members::{MemberBinding, WrittenMember};

pub(crate) struct UnboundMembersPass<'src> {
    source: &'src str,
}

impl<'src> UnboundMembersPass<'src> {
    pub(crate) fn new(source: &'src str) -> Self {
        Self { source }
    }
}

impl TypeAwarePass for UnboundMembersPass<'_> {
    // nothing in a stub is read at runtime
    fn runtime_only(&self) -> bool {
        true
    }

    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut finder = Finder {
            source: self.source,
            types,
            ctx,
        };
        finder.visit_body(stmts);
    }
}

struct Finder<'a, 'src> {
    source: &'src str,
    types: &'a dyn TypeInfo,
    ctx: &'a mut PassContext,
}

impl Finder<'_, '_> {
    fn need(&mut self, helper: Helper) -> &'static str {
        self.ctx.runtime.insert(helper);
        helper.name()
    }

    /// put what finishes `class` above its other decorators
    fn finish(&mut self, class: &StmtClassDef) {
        let members = self.types.enforced_class_members(class);
        if members.is_empty() {
            return;
        }
        let names = |wanted: MemberBinding| -> Vec<String> {
            members
                .iter()
                .filter(|(_, binding)| *binding == wanted)
                .map(|(member, _)| {
                    let name = self
                        .types
                        .class_member_spellings(class, member)
                        .map_or_else(|| member.to_string(), |(in_body, _)| in_body);
                    python_string_literal(&bound_name(&class.name, &name))
                })
                .collect()
        };
        let finishers = [
            (BIND_MEMBERS, names(MemberBinding::ToInstance)),
            (BIND_CLASS_MEMBERS, names(MemberBinding::ToClass)),
            (NOBIND_MEMBERS, names(MemberBinding::Unbound)),
        ];
        let top = class
            .decorator_list
            .first()
            .map_or(class.start(), Ranged::start);
        let indent = line_indent(self.source, top);
        let mut lines = String::new();
        for (helper, names) in finishers {
            if !names.is_empty() {
                let helper = self.need(helper);
                let _ = write!(lines, "@{helper}({})\n{indent}", names.join(", "));
            }
        }
        self.ctx.text_edits.push((
            TextRange::empty(line_start(self.source, top) + TextSize::of(indent)),
            lines,
        ));
    }
}

/// the key python binds `name` under in the body of the class named `class`
fn bound_name(class: &str, name: &str) -> String {
    let class = class.trim_start_matches('_');
    if name.starts_with("__") && !name.ends_with("__") && !class.is_empty() {
        format!("_{class}{name}")
    } else {
        name.to_owned()
    }
}

impl<'ast> Visitor<'ast> for Finder<'_, '_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        walk_stmt(self, stmt);
        if let Stmt::ClassDef(class) = stmt {
            self.finish(class);
        }
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        walk_expr(self, expr);
        if let Expr::Attribute(attribute) = expr
            && attribute.ctx == ExprContext::Store
            && let Some(write) = self.types.written_class_member(attribute)
        {
            let helper = self.need(match write {
                WrittenMember::Unbound => NOBIND_CLASS,
                WrittenMember::Method => BIND_CLASS,
            });
            self.ctx.template_edits.push((
                attribute.value.range(),
                vec![
                    Fragment::Lit(format!("{helper}(")),
                    Fragment::Src(attribute.value.range()),
                    Fragment::Lit(")".to_owned()),
                ],
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{Config, PythonVersion, transpile, transpile_analysed_at};
    use indoc::indoc;

    /// what follows the prelude in the output, which holds the runtime's definitions
    fn lowered(body: &str) -> String {
        let source = format!("def g(x: object): ...\ndef f() -> (object) -> None: ...\n{body}");
        let out = transpile(&source, &Config::test_default()).unwrap();
        let start = out.find("def f()").unwrap();
        let line = out[start..].find('\n').unwrap();
        out[start + line + 1..].to_owned()
    }

    #[test]
    fn a_class_is_finished_once_its_body_and_other_decorators_have_run() {
        assert_eq!(
            lowered(indoc! {"
                @deco
                class A:
                    a = f()
                    b = a  # the value itself
                class B: a = f()
            "}),
            indoc! {"
                @_by_nobind_members(\"a\", \"b\")
                @deco
                class A:
                    a = f()
                    b = a  # the value itself
                @_by_nobind_members(\"a\")
                class B: a = f()
            "}
        );
    }

    #[test]
    fn a_modifier_stays_with_its_class() {
        let out = lowered("final class A:\n    a = f()\n");
        assert!(
            out.contains("@_by_nobind_members(\"a\")\n@final\nclass A:"),
            "{out}"
        );
    }

    #[test]
    fn a_partial_is_kept_from_binding_before_it_does() {
        let source = "from functools import partial\ndef g(x: object): ...\nclass A:\n    a = partial(g, 1)\n";
        let on = |version| {
            transpile_analysed_at(source, &Config::test_default(), version)
                .unwrap()
                .contains("@_by_nobind_members(\"a\")\nclass A:")
        };
        assert!(on(PythonVersion::PY313));
        // its type has the `__get__` from here on
        assert!(!on(PythonVersion::PY314));
    }

    #[test]
    fn a_nested_class_with_a_mangled_name() {
        assert_eq!(
            lowered(indoc! {"
                def h(c: bool):
                    class _A:
                        if c:
                            __a = f()
            "}),
            indoc! {"
                def h(c: bool):
                    @_by_nobind_members(\"_A__a\")
                    class _A:
                        if c:
                            __a = f()
            "}
        );
    }

    #[test]
    fn a_body_ending_in_a_declaration_or_an_accessor() {
        for last in [
            "init(let x: int)",
            "abstract def m(self) -> int",
            "class H",
            "let p: int\n        get() = 3",
            "var p: int = 0\n        get() = field\n        set(value):\n            field = value",
        ] {
            let class = if last.starts_with("abstract") {
                "abstract class"
            } else {
                "class"
            };
            let out = lowered(&format!("{class} A:\n    a = f()\n    {last}\n"));
            assert_eq!(out.matches("_by_nobind").count(), 1, "{out}");
            assert!(out.contains("@_by_nobind_members(\"a\")\n"), "{out}");
        }
    }

    #[test]
    fn what_a_decorator_returned_is_made_to_bind_as_the_function_did() {
        let out = lowered(indoc! {"
            def deco(fn: object) -> (object) -> None: ...
            @deco
            def free(x: object): ...
            class A:
                a = f()
                alias = free
                @deco
                def b(self): ...
                @deco
                @classmethod
                def c(cls): ...
                @deco
                @staticmethod
                def d(x: object): ...
        "});
        assert!(
            out.contains(
                "@_by_bind_members(\"alias\", \"b\")\n@_by_bind_class_members(\"c\")\n@_by_nobind_members(\"a\", \"d\")\nclass A:"
            ),
            "{out}"
        );
    }

    #[test]
    fn a_value_written_as_what_binds_needs_nothing() {
        let out = lowered(indoc! {"
            def deco(fn: object) -> (object) -> None: ...
            def dynamic(fn): ...
            class A:
                a = lambda self: 1
                @staticmethod
                @deco
                def b(x: object): ...
                @classmethod
                def c(cls): ...
                @property
                def d(self) -> int: ...
                @dynamic
                def e(self): ...
                def g(self): ...
        "});
        assert!(!out.contains("bind_"), "{out}");
    }

    #[test]
    fn a_write_to_a_class_wraps_its_target() {
        let out = lowered(indoc! {"
            class A:
                a: (object) -> None
            def h(c: type[A], i: A):
                A.a = g
                x = c.a = g
                i.a = g
        "});
        assert!(out.contains("    _by_nobind_class(A).a = g\n"), "{out}");
        assert!(out.contains("    x = _by_nobind_class(c).a = g\n"), "{out}");
        assert!(out.contains("    i.a = g\n"), "{out}");
    }

    #[test]
    fn a_function_over_a_method_binds_already() {
        let out = lowered(indoc! {"
            def g(self) -> str: ...
            class A:
                __repr__ = g
                __str__ = __repr__
        "});
        assert!(!out.contains("bind_"), "{out}");
    }

    #[test]
    fn a_write_of_a_method_has_it_bind() {
        let out = lowered(indoc! {"
            def deco(fn: object) -> (object) -> None: ...
            class A:
                @deco
                def a(self): ...
            class B:
                a = A.a
            B.a = A.a
        "});
        assert!(out.contains("_by_bind_class(B).a = A.a\n"), "{out}");
    }

    #[test]
    fn a_write_of_what_is_no_method_is_left_to_python() {
        let out = lowered(indoc! {"
            from unittest.mock import Mock
            def deco(fn: object) -> (object) -> None: ...
            class A:
                @deco
                def a(self): ...
            A.a = Mock()
        "});
        assert!(out.contains("\nA.a = Mock()\n"), "{out}");
    }

    #[test]
    fn a_callable_of_no_known_parameters_promises_no_binding() {
        let out = lowered(indoc! {"
            from collections.abc import Callable
            def deco(fn: object) -> Callable[dynamic, None]: ...
            def unknown(fn: object) -> (...) -> None: ...
            class A:
                @deco
                def a(self): ...
                @unknown
                def b(self): ...
            class B(A):
                a = A.a
        "});
        assert!(!out.contains("bind_"), "{out}");
    }

    #[test]
    fn an_extension_is_no_class_to_finish() {
        let out = lowered(indoc! {"
            def deco(fn: object) -> (object) -> None: ...
            extension str:
                @deco
                def a(self): ...
        "});
        assert!(!out.contains("bind_"), "{out}");
    }

    #[test]
    fn what_cannot_bind_or_says_it_does_is_left_alone() {
        let out = lowered(indoc! {"
            from typing import Any, NamedTuple
            class Other: ...
            enum class E:
                case Red
            class A:
                number = 1
                other = Other()
                text: str = \"a\"
                alias = g
                anything: object = g
                dynamic: Any = g
                def method(self): ...
                also = method
            class N(NamedTuple):
                a: (object) -> None = g
        "});
        assert!(!out.contains("_by_nobind"), "{out}");
    }
}
