//! Lowers a template literal type — an f-string in a type position — to the
//! nearest python spelling.
//!
//! ```by
//! path: f"/{str}"
//! kind: f"a{1 | 2}b"
//! ```
//!
//! →
//!
//! ```python
//! path: str
//! kind: Literal["a1b", "a2b"]
//! ```
//!
//! python has no template literal types, so a pattern that is still a pattern
//! widens to `str` — every string it produces is one. a pattern whose holes all
//! folded to literal text is a finite set of strings, and that precision is
//! worth keeping: it is spelled as the `Literal[…]` the checker already resolved
//! it to.
//!
//! the type is read back from ty rather than recomputed here, so the emitted
//! annotation cannot disagree with what the checker decided. an f-string ty
//! could not resolve still lowers to `str`: an f-string annotation is not valid
//! python whatever it meant, so leaving it alone is not an option.
//!
//! there is no reverse transform. the lowering is lossy in the direction that
//! matters — a `str` annotation carries no evidence that it was ever a pattern,
//! and a `Literal[…]` of several strings has many patterns that produce it and
//! no reason to prefer one. reading a pattern back out would be a guess, so the
//! python → basedpython direction leaves both spellings alone.

use ruff_python_ast::{Expr, PythonVersion, Stmt};
use ruff_text_size::{Ranged, TextRange};
use ty_python_semantic::fstring_fields::{FStringFields, str_literal_in_fields};

use crate::transforms::ast_driver::{PassContext, TypeAwarePass};
use crate::transforms::repeated_underscore::WrittenNames;
use crate::transforms::type_expr_walker::{
    Recurse, TypeExprVisitor, TypePos, walk_type_positions_skipping,
};
use crate::type_info::TypeInfo;

/// every template literal type of the module, each with the python spelling it lowers to
///
/// they are found before any pass runs, from the parse the checker answered about, because a
/// lowering that writes a type whole — a callable arrow, a tuple type, a polyfilled alias —
/// prints the source of what it holds. each spelling is therefore also a
/// [type substitution](super::ast_driver::PassContext::type_substitutions), which such a
/// lowering writes in the template's place
#[derive(Default)]
pub(crate) struct TemplateTypes {
    edits: Vec<(TextRange, String)>,
    errors: Vec<String>,
    needs_literal_import: bool,
}

impl TemplateTypes {
    /// the same rewrites, as the substitutions a lowering that writes a type whole applies
    pub(crate) fn substitutions(&self) -> impl Iterator<Item = (TextRange, String)> + '_ {
        self.edits.iter().cloned()
    }
}

/// collect every template literal type in `stmts`, which must come from the parse `types`
/// answers for. `claimed` are the operations a symbolic fold already replaced
pub(crate) fn collect(
    stmts: &[Stmt],
    types: &dyn TypeInfo,
    claimed: &[TextRange],
    written: WrittenNames,
    fields: &FStringFields,
    min_version: PythonVersion,
) -> TemplateTypes {
    let mut collector = Collector {
        types,
        literal: written.imported("typing", "Literal"),
        str_: written.builtin("str"),
        fields,
        min_version,
        found: TemplateTypes::default(),
    };
    walk_type_positions_skipping(stmts, Some(types), claimed, &mut collector);
    collector.found
}

pub(crate) struct TemplateTypePass<'src> {
    pub(crate) found: &'src TemplateTypes,
    pub(crate) written: WrittenNames<'src>,
}

impl TypeAwarePass for TemplateTypePass<'_> {
    fn lowering(&self) -> Option<super::ast_driver::Lowering> {
        Some(super::ast_driver::Lowering::TemplateType)
    }

    /// a template is written as the strings the checker reads it as, or as `str`, and as none
    /// of the types in its holes
    fn subsumes(&self) -> &'static [super::ast_driver::Lowering] {
        &[
            super::ast_driver::Lowering::AnonNamedTuple,
            super::ast_driver::Lowering::Callable,
            super::ast_driver::Lowering::ClassSubscript,
            super::ast_driver::Lowering::KwSubscript,
            super::ast_driver::Lowering::OptionalType,
            super::ast_driver::Lowering::ProtocolType,
            super::ast_driver::Lowering::TypeParameterName,
            super::ast_driver::Lowering::Typeof,
            super::ast_driver::Lowering::VisibilityRename,
        ]
    }

    fn run(&self, _stmts: &[Stmt], _types: &dyn TypeInfo, ctx: &mut PassContext) {
        if self.found.needs_literal_import {
            ctx.required_imports
                .push(self.written.import_from("typing", &["Literal"]));
        }
        ctx.text_edits.extend(self.found.edits.iter().cloned());
        ctx.errors.extend(self.found.errors.iter().cloned());
    }
}

struct Collector<'src> {
    types: &'src dyn TypeInfo,
    /// the name `typing.Literal` is written under
    literal: String,
    /// the name the builtin `str` is written under
    str_: String,
    fields: &'src FStringFields,
    min_version: PythonVersion,
    found: TemplateTypes,
}

impl TypeExprVisitor for Collector<'_> {
    /// a type one lowering writes whole writes the templates found inside it too:
    /// `(f"a{int}") -> None`, `(f"a{int}", str)`
    fn descends_into_wholly_lowered(&self) -> bool {
        true
    }

    fn visit(&mut self, expr: &Expr, _pos: TypePos) -> Recurse {
        let Expr::FString(_) = expr else {
            return Recurse::Descend;
        };
        let replacement = match self.types.template_literal_strings(expr) {
            Some(strings) if !strings.is_empty() => {
                // inside an f-string the python keeps, each string is written into a
                // replacement field of it. the checker refuses one no spelling there can hold
                // by the same rule, so a refusal here is one it has already reported
                let around = self.fields.quotes_around(expr.range());
                let arms = strings
                    .iter()
                    .map(|value| {
                        str_literal_in_fields(value, &around, self.min_version).map_err(|why| {
                            format!(
                                "the string {value:?} of the template literal type cannot be \
                                written in an f-string replacement field on python {}: {why}",
                                self.min_version
                            )
                        })
                    })
                    .collect::<Result<Vec<_>, _>>();
                match arms {
                    Ok(arms) => {
                        self.found.needs_literal_import = true;
                        format!("{}[{}]", self.literal, arms.join(", "))
                    }
                    Err(error) => {
                        self.found.errors.push(error);
                        return Recurse::Stop;
                    }
                }
            }
            _ => self.str_.clone(),
        };
        self.found.edits.push((expr.range(), replacement));
        // the holes are type expressions of their own, but they are gone from
        // the output — descending would let another pass emit an edit inside a
        // span this one has already replaced
        Recurse::Stop
    }
}

#[cfg(test)]
mod tests {
    use crate::{Config, PythonVersion, transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        assert_eq!(
            transpile(input, &Config::test_default()).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    fn at(min_version: PythonVersion) -> Config {
        Config {
            min_version,
            ..Config::test_default()
        }
    }

    fn check_at(min_version: PythonVersion, input: &str, expected: &str) {
        assert_eq!(
            transpile(input, &at(min_version)).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    /// a template is written as none of the types in its holes, whatever lowers in them
    #[test]
    fn a_hole_is_written_as_no_type() {
        for hole in [
            "int?",
            "KW[R=int]",
            "(n: int, m: str)",
            "protocol(a: int)",
            "typeof 1.0",
            "(x is int)",
            "(int) -> str",
            "(a: int) -> str",
            "map[int]",
            "Pv",
            "list[(int) -> map[int]]",
            "(n: f'b{int}', m: f'c{1 | 2}')",
            "list[protocol(a: f'b{int}')]",
        ] {
            let template = format!("f\"a{{{hole}}}\"");
            for (stmt, written) in [
                (format!("y: {template}"), "y: str\n"),
                (
                    format!("y: (({template}) -> str) -> str"),
                    "y: Callable[[Callable[[str], str]], str]\n",
                ),
                (format!("y = list[{template}]"), "y = list[str]\n"),
                (format!("def f[T: {template}](t: T): ..."), "bound=str)\n"),
            ] {
                let out = transpile(
                    &format!("class KW[T = int, R = str]: ...\nprivate class Pv: ...\n{stmt}\n"),
                    &Config::test_default(),
                )
                .unwrap();
                // an annotation holding a subscript python refuses is written as a string
                let out = out.replace('"', "");
                assert!(out.contains(written), "{stmt}: {out}");
                // a type no one writes declares no class
                assert!(
                    !out.contains("NamedTuple") && !out.contains("Protocol"),
                    "{stmt}: {out}"
                );
            }
        }
        // a type parameter the polyfill renames
        let out = transpile(
            "class Generic[X]:\n    y: f\"a{X}\"\n    z: (f\"a{X}\") -> str\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("y: str\n") && out.contains("z: Callable[[str], str]\n"),
            "{out}"
        );
    }

    /// before 3.12 a replacement field can't hold its f-string's own quote, so the strings
    /// take the other one
    #[test]
    fn in_an_f_string_value_the_strings_take_the_other_quote() {
        check_at(
            PythonVersion::PY311,
            "print(f\"{list[f'a{1 | 2}b']()}\")\n",
            indoc! {"
                from typing import Literal
                print(f\"{list[Literal['a1b', 'a2b']]()}\")
            "},
        );
        check_at(
            PythonVersion::PY311,
            "print(f'{list[f\"a{1 | 2}b\"]()}')\n",
            indoc! {"
                from typing import Literal
                print(f'{list[Literal[\"a1b\", \"a2b\"]]()}')
            "},
        );
    }

    #[test]
    fn from_312_a_replacement_field_takes_the_usual_quote() {
        check_at(
            PythonVersion::PY312,
            "print(f\"{list[f'a{1 | 2}b']()}\")\n",
            indoc! {"
                from typing import Literal
                print(f\"{list[Literal[\"a1b\", \"a2b\"]]()}\")
            "},
        );
    }

    #[test]
    fn a_string_no_replacement_field_can_hold_is_refused() {
        let error = transpile(
            "print(f\"{list[f'{\"it's\" | \"a\"}b']()}\")\n",
            &at(PythonVersion::PY311),
        )
        .unwrap_err();
        assert!(error.contains("\"it'sb\""), "{error}");
    }

    /// the type a `cast` names is inferred as the form of that type, which is the same set
    /// of strings an annotation holds
    #[test]
    fn a_cast_keeps_its_strings() {
        check(
            "from typing import cast\ncast(f\"a{1 | 2}b\", 0)\n",
            indoc! {"
                from typing import cast, Literal
                cast(Literal[\"a1b\", \"a2b\"], 0)
            "},
        );
    }

    #[test]
    fn pattern_widens_to_str() {
        check("a: f\"asdf{int}fdsa\"\n", "a: str\n");
    }

    #[test]
    fn folded_pattern_keeps_its_strings() {
        check(
            "a: f\"a{1 | 2}b\"\n",
            indoc! {"
                from typing import Literal
                a: Literal[\"a1b\", \"a2b\"]
            "},
        );
    }

    #[test]
    fn lone_string_hole_is_str() {
        check("a: f\"{str}\"\n", "a: str\n");
    }

    #[test]
    fn nested_in_a_subscript() {
        check("a: list[f\"v{int}\"]\n", "a: list[str]\n");
    }

    #[test]
    fn union_arm() {
        check("a: f\"v{int}\" | None\n", "a: str | None\n");
    }

    #[test]
    fn parameter_and_return() {
        check(
            "def f(p: f\"/{str}\") -> f\"v{int}\": ...\n",
            "def f(p: str) -> str: ...\n",
        );
    }

    #[test]
    fn value_position_fstring_is_untouched() {
        check("a = f\"v{1}\"\n", "a = f\"v{1}\"\n");
    }

    #[test]
    fn quotes_in_the_folded_text_are_escaped() {
        check(
            "a: f'{\"q\"}\"x\"'\n",
            "from typing import Literal\na: Literal[\"q\\\"x\\\"\"]\n",
        );
    }

    #[test]
    fn type_alias_rhs() {
        check(
            "type X = f\"v{int}\"\n",
            indoc! {"
                from typing_extensions import TypeAliasType
                X = TypeAliasType(\"X\", str)
            "},
        );
    }

    #[test]
    fn a_type_alias_hole_folds() {
        check(
            "type Name = \"foo\" | \"bar\"\ntype Title = f\"the {Name}\"\n",
            indoc! {"
                from typing import Literal
                from typing_extensions import TypeAliasType
                Name = TypeAliasType(\"Name\", Literal[\"foo\", \"bar\"])
                Title = TypeAliasType(\"Title\", Literal[\"the foo\", \"the bar\"])
            "},
        );
    }

    #[test]
    fn an_alias_of_an_alias_hole_folds() {
        check(
            "type Inner = \"foo\" | \"bar\"\ntype Outer = Inner | \"baz\"\ntype Title = f\"the {Outer}\"\n",
            indoc! {"
                from typing import Literal
                from typing_extensions import TypeAliasType
                Inner = TypeAliasType(\"Inner\", Literal[\"foo\", \"bar\"])
                Outer = TypeAliasType(\"Outer\", Inner | Literal[\"baz\"])
                Title = TypeAliasType(\"Title\", Literal[\"the foo\", \"the bar\", \"the baz\"])
            "},
        );
    }
}
