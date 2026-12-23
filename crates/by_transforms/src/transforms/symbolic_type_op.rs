//! AST pass that folds symbolic operations in type positions to the type ty
//! resolves them to.
//!
//! `c: 1 + 1`        → `c: Literal[2]`
//! `c: A + B`        → `c: Literal[3]`   (`A`, `B` literal type aliases)
//! `e: 1 + typeof d` → `e: Literal[3]`
//! `x: list[1 + 1]`  → `x: list[Literal[2]]`
//! `x: list[_] = [1]` → `x: list[int] = [1]`
//!
//! ty already evaluates arithmetic on literal types in a type expression (see
//! `infer_type_expression`); this pass reads that resolved type back via
//! [`TypeInfo::symbolic_type_fold`] and rewrites the source to it.
//!
//! the output is driven by a *text edit* per operation, so it composes with
//! sibling rewrites — e.g. `1 + 1 | 4` folds the `1 + 1` arm while
//! `literal_types` still wraps the `4`. but the pass *also* replaces the node
//! in the working AST without marking the statement changed. that mutation is
//! what lets it run before `typeof` lowering: a `typeof` operand (`1 + typeof
//! d`) disappears from the AST here, so the `typeof` pass never sees it and
//! never claims the operation out from under the text edit. if some *other*
//! pass rewrites a node around it, which is printed from the AST, the AST
//! already carries the resolved type, so the result stays correct either way.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

use ruff_python_ast::visitor::transformer::{Transformer, walk_expr};
use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{Expr, ModModule, Operator, Stmt, UnaryOp};
use ruff_python_parser::parse_expression;
use ruff_text_size::{Ranged, TextRange, TextSize};

use ty_python_semantic::fstring_fields::FStringFields;

use super::ast_driver::{AstPass, PassContext};
use super::literal_types::float_literal_spelling;
use super::repeated_underscore::WrittenNames;
use super::type_expr_walker::{Recurse, TypeExprVisitor, TypePos, walk_type_positions};
use crate::PythonVersion;
use crate::config::FloatLiteralLowering;
use crate::type_info::TypeInfo;

/// One resolved operation: the replacement node (spliced into the working AST)
/// and its rendered text (emitted as the output edit).
struct Fold {
    node: Expr,
    rendered: String,
    /// the type as it is written in a class hoisted to module scope
    hoisted: String,
}

/// The replacements computed for one module, keyed by each operation's original
/// source range.
pub(crate) struct SymbolicFolds {
    folds: HashMap<TextRange, Fold>,
    /// the imports the replacements read: a `typing` name (`Literal`, the `Any` of
    /// `dynamic + 1`), or the module a class is qualified with
    pub(crate) imports: BTreeSet<String>,
    /// each operation whose type holds a string no spelling can write where it stands
    pub(crate) errors: Vec<String>,
}

impl SymbolicFolds {
    /// the source range of every operation this fold replaces. later type-aware
    /// passes skip these ranges so they don't re-process (and emit stale edits
    /// or imports for) an operation that no longer appears in the output
    pub(crate) fn claimed_ranges(&self) -> Vec<TextRange> {
        self.folds.keys().copied().collect()
    }

    /// each fold as a `(range, rendered)` substitution. a pass whose own edit
    /// *subsumes* a folded operation — the `TypeAliasType` polyfill rewrites the
    /// whole `type X = …` statement — would otherwise re-emit the operand from
    /// source and drop the fold, leaving `_T.a` / `_Dim + 1` to be evaluated at
    /// runtime. such a pass splices these in instead
    pub(crate) fn substitutions(&self) -> Vec<(TextRange, String)> {
        self.folds
            .iter()
            .map(|(range, fold)| (*range, fold.rendered.clone()))
            .collect()
    }

    /// [`Self::substitutions`], as each is written in a class hoisted to module scope
    pub(crate) fn hoisted_substitutions(&self) -> Vec<(TextRange, String)> {
        self.folds
            .iter()
            .map(|(range, fold)| (*range, fold.hoisted.clone()))
            .collect()
    }
}

/// Walk every type position and resolve each non-union/non-intersection binary
/// operation to the type ty inferred for it, parsed into a replacement node.
pub(crate) fn collect_symbolic_folds(
    stmts: &[Stmt],
    types: &dyn TypeInfo,
    written: WrittenNames,
    float_literals: FloatLiteralLowering,
    min_version: PythonVersion,
    fields: &FStringFields,
) -> SymbolicFolds {
    let mut collector = FoldCollector {
        types,
        written,
        literal: written.imported("typing", "Literal"),
        any: written.imported("typing", "Any"),
        float_literals,
        min_version,
        fields,
        folds: HashMap::new(),
        imports: BTreeSet::new(),
        errors: Vec::new(),
    };
    walk_type_positions(stmts, Some(types), &mut collector);
    SymbolicFolds {
        folds: collector.folds,
        imports: collector.imports,
        errors: collector.errors,
    }
}

struct FoldCollector<'a> {
    types: &'a dyn TypeInfo,
    written: WrittenNames<'a>,
    /// the names `typing.Literal` and `typing.Any` are written under
    literal: String,
    any: String,
    float_literals: FloatLiteralLowering,
    min_version: PythonVersion,
    /// where a fold written into an f-string's replacement field spells its strings for it
    fields: &'a FStringFields,
    folds: HashMap<TextRange, Fold>,
    imports: BTreeSet<String>,
    errors: Vec<String>,
}

impl TypeExprVisitor for FoldCollector<'_> {
    /// a type one lowering writes whole writes the folds found inside it too: `(str, *(int,
    /// str) * n)`, `((int, str) * 2) -> str`, `{"a": 1 + 1}`
    fn descends_into_wholly_lowered(&self) -> bool {
        true
    }

    fn visit(&mut self, expr: &Expr, _pos: TypePos) -> Recurse {
        // which nodes are symbolic operations to fold is the checker's to say, which reports a
        // folded type whose strings the output cannot hold where it is written
        // a `_` is written as the argument it was given
        let is_hole = matches!(expr, Expr::Name(name) if name.id.as_str() == "_");
        let foldable = is_hole || self.types.is_symbolic_type_operation(expr);
        if !foldable {
            return Recurse::Descend;
        }
        // some forms *must* be replaced, because their source spelling names nothing at
        // runtime: a `type def` application (its declaration is erased, so the name would
        // dangle), an attribute type (`T.a` is an attribute access on a `TypeVar` object)
        // and a call type (`Fn(A)` calls a `TypeVar` object). `Any` is the honest spelling when the resolved type has none the output
        // can resolve — a deferred application, or a member python cannot write down such
        // as a bound method or a callable, which ty renders in arrow form. anything else
        // keeps its source so ty's own diagnostic stands.
        //
        // the widening is deliberately silent: it is the same trade every deferred
        // operation already makes when it lowers to its reduced form (`Array[Dim + 1]` →
        // `Array[int]`), the `.by` file keeps the precise type either way, and the
        // transpiler has no warning channel — only hard errors, which would reject
        // perfectly good source
        let must_replace = self.types.is_type_fn_application(expr)
            || self.types.is_attribute_type(expr)
            || expr.is_call_expr()
            || is_hole;
        let spelled = self
            .types
            .symbolic_type_fold(expr, self.min_version)
            // the special float-literal types render as the bare names `inf` / `-inf` /
            // `nan`, which have no python literal syntax — leave them for `float_const`
            // to erase to `float` rather than folding to an undefined name (only
            // `float.inf` etc. produce these, so this never shadows a real arithmetic
            // fold)
            .filter(|spelled| !matches!(spelled.text.as_str(), "inf" | "-inf" | "nan" | "Unknown"));
        let (rendered, hoisted) = match spelled {
            Some(mut spelled) => {
                // ty spells a float or complex literal type as the bare number, which
                // python reads as no type at all. it is written the way the same literal
                // written in the source is
                if let Ok(parsed) = parse_expression(&spelled.text)
                    && let Some(floats) = spell_float_literals(
                        &spelled.text,
                        parsed.expr(),
                        self.written,
                        &self.literal,
                        self.float_literals,
                    )
                {
                    spelled.text = floats;
                }
                if let Ok(parsed) = parse_expression(&spelled.text) {
                    let text = spell_operators(
                        &spelled.text,
                        parsed.expr(),
                        self.written,
                        &mut self.imports,
                    );
                    spelled.text = text;
                }
                self.imports.extend(spelled.imports_in(self.written));
                (
                    spelled.text_in(self.written),
                    spelled.hoisted_text_in(self.written),
                )
            }
            None if must_replace => (self.any.clone(), self.any.clone()),
            None => return Recurse::Descend,
        };
        // inside an f-string the python keeps, the type is written into a replacement field
        // of it. the checker refuses a string no spelling there can hold by the same rule, so
        // a refusal here is one it has already reported
        let rendered = match self.fields.respell(expr.range(), &rendered, |value, why| {
            Err(format!(
                "the {} `{value}` of the type `{rendered}` cannot be written in an f-string \
                replacement field on python {}: {why}",
                value.kind(),
                self.min_version
            ))
        }) {
            Ok(rendered) => rendered,
            Err(error) => {
                self.errors.push(error);
                return Recurse::Stop;
            }
        };
        let Ok(parsed) = parse_expression(&rendered) else {
            return Recurse::Descend;
        };
        if uses_name(parsed.expr(), &self.literal) {
            self.imports
                .insert(self.written.import_from("typing", &["Literal"]));
        }
        if uses_name(parsed.expr(), &self.any) {
            self.imports
                .insert(self.written.import_from("typing", &["Any"]));
        }
        let mut node = *parsed.into_syntax().body;
        super::rerender::forget_expr_ranges(&mut node);
        self.folds.insert(
            expr.range(),
            Fold {
                node,
                rendered,
                hoisted,
            },
        );
        // the whole operation is replaced; its operands are gone from the output
        Recurse::Stop
    }
}

/// whether `expr` reads `name`
fn uses_name(expr: &Expr, name: &str) -> bool {
    struct Uses<'a> {
        name: &'a str,
        found: bool,
    }
    impl<'b> Visitor<'b> for Uses<'_> {
        fn visit_expr(&mut self, expr: &'b Expr) {
            if matches!(expr, Expr::Name(candidate) if candidate.id.as_str() == self.name) {
                self.found = true;
            }
            visitor::walk_expr(self, expr);
        }
    }
    let mut uses = Uses { name, found: false };
    uses.visit_expr(expr);
    uses.found
}

/// `rendered`, whose parse is `parsed`, with each `A & B` in it as `Intersection[A, B]` and each
/// `~A` as `Not[A]`. python has neither operator for classes
fn spell_operators(
    rendered: &str,
    parsed: &Expr,
    written: WrittenNames,
    imports: &mut BTreeSet<String>,
) -> String {
    struct Outermost<'a>(Vec<&'a Expr>);
    impl<'a> Visitor<'a> for Outermost<'a> {
        fn visit_expr(&mut self, expr: &'a Expr) {
            match expr {
                Expr::BinOp(operation) if operation.op == Operator::BitAnd => self.0.push(expr),
                Expr::UnaryOp(operation) if operation.op == UnaryOp::Invert => self.0.push(expr),
                _ => visitor::walk_expr(self, expr),
            }
        }
    }
    fn arms<'a>(expr: &'a Expr, found: &mut Vec<&'a Expr>) {
        match expr {
            Expr::BinOp(operation) if operation.op == Operator::BitAnd => {
                arms(&operation.left, found);
                arms(&operation.right, found);
            }
            _ => found.push(expr),
        }
    }

    let mut outermost = Outermost(Vec::new());
    outermost.visit_expr(parsed);
    let mut text = String::new();
    let mut copied = parsed.start();
    for expr in outermost.0 {
        let (form, operands) = match expr {
            Expr::UnaryOp(operation) => ("Not", vec![operation.operand.as_ref()]),
            _ => {
                let mut found = Vec::new();
                arms(expr, &mut found);
                ("Intersection", found)
            }
        };
        let operands: Vec<String> = operands
            .into_iter()
            .map(|operand| spell_operators(rendered, operand, written, imports))
            .collect();
        imports.insert(written.import_from("ty_extensions", &[form]));
        text.push_str(&rendered[TextRange::new(copied, expr.start())]);
        text.push_str(&written.imported("ty_extensions", form));
        text.push('[');
        text.push_str(&operands.join(", "));
        text.push(']');
        copied = expr.end();
    }
    text.push_str(&rendered[TextRange::new(copied, parsed.end())]);
    text
}

/// `range` of `rendered` with the parentheses written around it
fn parenthesized(rendered: &str, mut range: TextRange) -> TextRange {
    while rendered[..usize::from(range.start())].ends_with('(')
        && rendered[usize::from(range.end())..].starts_with(')')
    {
        range = TextRange::new(
            range.start() - TextSize::from(1),
            range.end() + TextSize::from(1),
        );
    }
    range
}

/// `rendered` with each float or complex literal type in `parsed` (its parse) spelled as
/// [`float_literal_spelling`] spells a written one, or `None` when it holds none
fn spell_float_literals(
    rendered: &str,
    parsed: &Expr,
    written: WrittenNames,
    literal: &str,
    float_literals: FloatLiteralLowering,
) -> Option<String> {
    struct Spellings<'a> {
        rendered: &'a str,
        written: WrittenNames<'a>,
        literal: &'a str,
        float_literals: FloatLiteralLowering,
        edits: Vec<(TextRange, String)>,
    }
    impl<'a> Visitor<'a> for Spellings<'_> {
        fn visit_expr(&mut self, expr: &'a Expr) {
            // what `Literal[...]` holds is already a python literal
            if let Expr::Subscript(subscript) = expr
                && matches!(subscript.value.as_ref(), Expr::Name(name) if name.id.as_str() == "Literal")
            {
                return;
            }
            // ty spells a complex literal type with both of its parts as the sum python prints,
            // `(1+2j)`, and nothing else in a type is written with these operators
            if let Expr::BinOp(sum) = expr
                && matches!(sum.op, Operator::Add | Operator::Sub)
            {
                let range = parenthesized(self.rendered, expr.range());
                if let Some(spelling) = float_literal_spelling(
                    &sum.right,
                    &self.rendered[range],
                    self.written,
                    self.literal,
                    self.float_literals,
                ) {
                    self.edits.push((range, spelling));
                    return;
                }
            }
            let text = &self.rendered[expr.range()];
            if let Some(spelling) =
                float_literal_spelling(expr, text, self.written, self.literal, self.float_literals)
            {
                self.edits.push((expr.range(), spelling));
                return;
            }
            visitor::walk_expr(self, expr);
        }
    }
    let mut spellings = Spellings {
        rendered,
        written,
        literal,
        float_literals,
        edits: Vec::new(),
    };
    spellings.visit_expr(parsed);
    if spellings.edits.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut cursor = 0;
    for (range, spelling) in spellings.edits {
        out.push_str(&rendered[cursor..usize::from(range.start())]);
        out.push_str(&spelling);
        cursor = usize::from(range.end());
    }
    out.push_str(&rendered[cursor..]);
    Some(out)
}

pub(crate) struct SymbolicTypeOp {
    folds: HashMap<TextRange, Fold>,
    edits: RefCell<Vec<(TextRange, String)>>,
}

impl SymbolicTypeOp {
    pub(crate) fn new(folds: SymbolicFolds) -> Self {
        Self {
            folds: folds.folds,
            edits: RefCell::new(Vec::new()),
        }
    }
}

impl Transformer for SymbolicTypeOp {
    fn visit_expr(&self, expr: &mut Expr) {
        // the module is a fresh parse of the same source the folds were keyed
        // against, so ranges line up exactly. match before descending so a
        // folded operand (e.g. a nested `typeof`) is consumed with its parent
        if let Some(fold) = self.folds.get(&expr.range()) {
            self.edits
                .borrow_mut()
                .push((expr.range(), fold.rendered.clone()));
            *expr = fold.node.clone();
            return;
        }
        walk_expr(self, expr);
    }
}

impl AstPass for SymbolicTypeOp {
    fn lowering(&self) -> Option<super::ast_driver::Lowering> {
        Some(super::ast_driver::Lowering::SymbolicTypeOp)
    }

    /// a fold replaces the operation with the type ty computed for it, which no longer
    /// holds any of the operands' own spelling, a type parameter or a private class the type
    /// is made of written under the name it is emitted as
    fn subsumes(&self) -> &'static [super::ast_driver::Lowering] {
        &[
            super::ast_driver::Lowering::Callable,
            super::ast_driver::Lowering::OptionalType,
            super::ast_driver::Lowering::LiteralType,
            super::ast_driver::Lowering::JustFloat,
            super::ast_driver::Lowering::DynamicKeyword,
            super::ast_driver::Lowering::FloatConst,
            super::ast_driver::Lowering::KwSubscript,
            super::ast_driver::Lowering::LiteralString,
            super::ast_driver::Lowering::TemplateType,
            super::ast_driver::Lowering::TupleLiteralType,
            super::ast_driver::Lowering::TypedDictLiteral,
            super::ast_driver::Lowering::Typeof,
            super::ast_driver::Lowering::TypeParameterName,
            super::ast_driver::Lowering::VisibilityRename,
            super::ast_driver::Lowering::TopStar,
        ]
    }

    fn run(&self, module: &mut ModModule, ctx: &mut PassContext) {
        // mutate the working AST (so `typeof` and other AST passes never see the
        // consumed operands) but drive the output through text edits, leaving the
        // statement off `ctx.changed` so sibling rewrites still apply
        for stmt in &mut module.body {
            self.visit_stmt(stmt);
        }
        ctx.text_edits.extend(self.edits.borrow_mut().drain(..));
    }
}

#[cfg(test)]
mod tests {
    use crate::python_passthrough::unchanged;
    use crate::{Config, PythonVersion, transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        assert_eq!(
            transpile(input, &Config::test_default()).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    fn check_py312(input: &str, expected: &str) {
        let config = Config {
            min_version: PythonVersion::PY312,
            ..Config::test_default()
        };
        assert_eq!(
            transpile(input, &config).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    fn py311() -> Config {
        Config {
            min_version: PythonVersion::PY311,
            ..Config::test_default()
        }
    }

    /// a `_` is written as what the value or the call gives it, and as `Any` where nothing does
    #[test]
    fn holes() {
        check(
            "let x: dict[str, _] = {\"a\": [1]}\n",
            "from typing import Final\nx: Final[dict[str, list[int]]] = {\"a\": [1]}\n",
        );
        // a call gives its callee's holes
        check(
            "x = dict[str, _]({\"a\": 1})\n",
            "x = dict[str, int]({\"a\": 1})\n",
        );
        check(
            "f = dict[str, _]\n",
            "from typing import Any\nf = dict[str, Any]\n",
        );
    }

    /// a fold is written as the type it is, whatever its operands are written as
    #[test]
    fn a_fold_writes_none_of_its_operands() {
        for (operand, written) in [
            ("KW[R=int]", "KW[int, int]"),
            ("literal str", "LiteralString"),
            ("f\"a{int}\"", "str"),
            ("f\"a{1}\"", "Literal[\"a1\"]"),
            ("(int, \"a\")", "tuple[int, Literal[\"a\"]]"),
            ("{\"k\": int}", "dict[str, object]"),
            ("1.5", "float"),
            ("Hidden", "_Hidden"),
        ] {
            let out = transpile(
                &format!(
                    "private class Hidden: ...\nclass KW[T = int, R = str]: ...\na: ({operand},) * 2\nb: list[(str, {operand}) * 2]\n"
                ),
                &Config {
                    min_version: PythonVersion::PY313,
                    ..Config::test_default()
                },
            )
            .unwrap();
            for expected in [
                format!("a: tuple[{written}, {written}]\n"),
                format!("b: list[tuple[str, {written}, str, {written}]]\n"),
            ] {
                assert!(out.contains(&expected), "{operand}: {out}");
            }
        }
    }

    /// before 3.12 a replacement field can't hold its f-string's own quote, so the strings of
    /// a fold written into one take the other quote
    #[test]
    fn a_fold_in_an_f_string_value_takes_the_other_quote() {
        assert_eq!(
            transpile("print(f\"{list['a' + 'b']()}\")\n", &py311()).unwrap(),
            crate::python_passthrough::lazify_expected(indoc! {"
                from typing import Literal
                print(f\"{list[Literal['ab']]()}\")
            "})
        );
    }

    /// `cast`'s first argument is a type expression too, which the checker infers as the form
    /// of the type it names, and folds as one written anywhere else does
    #[test]
    fn a_cast_target_folds() {
        let out = transpile(
            "from typing import cast\ndef f(v: str):\n    return cast('a' + 'b', v), cast(1 + 1, v)\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("return cast(Literal[\"ab\"], v), cast(Literal[2], v)"),
            "{out}"
        );
    }

    #[test]
    fn a_fold_no_replacement_field_can_hold_is_refused() {
        let error = transpile(
            "type S = \"it's\"\nprint(f\"{list[S + 'x']()}\")\n",
            &py311(),
        )
        .unwrap_err();
        assert!(error.contains("\"it'sx\""), "{error}");
    }

    #[test]
    fn plain_int_addition() {
        check(
            "c: 1 + 1\n",
            indoc! {"
                from typing import Literal
                c: Literal[2]
            "},
        );
    }

    /// a class of the module's own named like a `typing` special form is the class where the
    /// fold names it, and `typing`'s `Literal` goes under a name of its own
    #[test]
    fn a_class_named_literal_is_the_class_in_a_fold() {
        check(
            indoc! {"
                class Literal: ...
                class Box:
                    a: Literal
                def f[T: Box](y: T.a) -> T.a:
                    return y
                c: 1 + 1
            "},
            indoc! {"
                from typing import Literal as _Literal, TypeVar
                class Literal: ...
                class Box:
                    a: Literal
                _T = TypeVar(\"_T\", bound=Box)
                def f(y: Literal) -> Literal:
                    return y
                c: _Literal[2]
            "},
        );
    }

    /// a type that names both the class and the special form has no spelling that tells
    /// them apart, so an attribute type, which has to be replaced, is written `Any`
    #[test]
    fn a_fold_naming_a_class_and_a_special_form_alike_is_any() {
        let out = transpile(
            indoc! {"
                import typing
                class Literal: ...
                class Box:
                    a: Literal | typing.Literal[1]
                def f[T: Box](y: T.a) -> T.a:
                    return y
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("def f(y: Any) -> Any:"), "got:\n{out}");
    }

    /// a fold to a float literal type is written as the same literal written in the source
    /// is: `float` by default, since python has no spelling for the literal itself
    #[test]
    fn a_float_fold_is_written_as_a_written_float() {
        check(
            "a: 1.0 + 1.5\nb: 2.5\nc: list[0.5 * 3]\nd: 1 + 1 | 0.5 + 0.5\n",
            indoc! {"
                from typing import Literal
                a: float
                b: float
                c: list[float]
                d: Literal[2] | float
            "},
        );
    }

    /// the project that keeps a float literal's precision keeps a folded one's too
    #[test]
    fn a_float_fold_kept_as_a_literal() {
        let config = Config {
            float_literals: crate::config::FloatLiteralLowering::Literal,
            ..Config::test_default()
        };
        assert_eq!(
            transpile("a: 1.0 + 1.5\nb: -(1.0 + 1.5)\n", &config).unwrap(),
            crate::python_passthrough::lazify_expected(indoc! {"
                from typing import Literal
                a: Literal[2.5]
                b: Literal[-2.5]
            "})
        );
    }

    #[test]
    fn unary_operations() {
        // `~` and a multiply-negated literal are genuine unary operations that
        // ty folds — they must be rewritten like binary ops, not left verbatim
        check(
            "a: ~0\n",
            indoc! {"
                from typing import Literal
                a: Literal[-1]
            "},
        );
        check(
            "a: - - 3\n",
            indoc! {"
                from typing import Literal
                a: Literal[3]
            "},
        );
        check(
            "a: ~~5\n",
            indoc! {"
                from typing import Literal
                a: Literal[5]
            "},
        );
    }

    #[test]
    fn dynamic_operand_folds_to_any() {
        // `dynamic` is `Any`, so `dynamic + 1` resolves to `Any` — fold it (with
        // the import) rather than leaking `dynamic + 1`, which crashes at runtime
        check(
            "a: dynamic + 1\n",
            indoc! {"
                from typing import Any
                a: Any
            "},
        );
    }

    #[test]
    fn bare_negative_literal_left_to_literal_types() {
        // a single signed numeric literal is a literal value, not an operation;
        // it is still promoted, just not by the symbolic-op pass
        check(
            "a: -3\n",
            indoc! {"
                from typing import Literal
                a: Literal[-3]
            "},
        );
    }

    #[test]
    fn type_alias_operands_312() {
        check_py312(
            indoc! {"
                type A = 1
                type B = 2
                c: A + B
            "},
            indoc! {"
                from typing import Literal
                type A = Literal[1]
                type B = Literal[2]
                c: Literal[3]
            "},
        );
    }

    #[test]
    fn typeof_operand() {
        // the `typeof` is consumed by the fold — no `TypeOf` import survives
        check(
            indoc! {"
                d = 2
                e: 1 + typeof d
            "},
            indoc! {"
                from typing import Literal
                d = 2
                e: Literal[3]
            "},
        );
    }

    #[test]
    fn user_example_end_to_end() {
        // the full example from the feature request, at the default version
        // (type aliases polyfilled). both `c` and `e` resolve to `Literal[3]`
        // and no dead `TypeOf` import survives the consumed `typeof`
        check(
            indoc! {"
                type A = 1
                type B = 2

                c: A + B

                let d = 2

                e: 1 + typeof d
            "},
            indoc! {"
                from typing import Final, Literal
                from typing_extensions import TypeAliasType
                A = TypeAliasType(\"A\", Literal[1])
                B = TypeAliasType(\"B\", Literal[2])

                c: Literal[3]

                d: Final = 2

                e: Literal[3]
            "},
        );
    }

    #[test]
    fn let_and_typeof() {
        check(
            indoc! {"
                let d = 2
                e: 1 + typeof d
            "},
            indoc! {"
                from typing import Final, Literal
                d: Final = 2
                e: Literal[3]
            "},
        );
    }

    #[test]
    fn variety_of_operators() {
        check(
            indoc! {"
                a: 5 - 2
                b: 3 * 4
                c: 2 ** 8
            "},
            indoc! {"
                from typing import Literal
                a: Literal[3]
                b: Literal[12]
                c: Literal[256]
            "},
        );
    }

    #[test]
    fn negative_operand() {
        check(
            "x: -3 * 2\n",
            indoc! {"
                from typing import Literal
                x: Literal[-6]
            "},
        );
    }

    #[test]
    fn union_arm_folds_and_sibling_literal_wraps() {
        // the `1 + 1` arm folds while `literal_types` still wraps the `4` —
        // text-edit output composes where node replacement would not
        check(
            "x: 1 + 1 | 4\n",
            indoc! {"
                from typing import Literal
                x: Literal[2] | Literal[4]
            "},
        );
    }

    #[test]
    fn rich_comparison_folds() {
        // a comparison in a type position folds to the type ty gives it, so the
        // annotation is runtime-safe (`I < 10` with a type parameter folds to `bool`;
        // a concrete comparison folds to the literal result)
        check(
            "c: 1 < 2\n",
            indoc! {"
                from typing import Literal
                c: Literal[True]
            "},
        );
    }

    #[test]
    fn method_call_folds() {
        // a method call in a type position folds to the type ty gives it, rather than
        // leaking a call that would crash at runtime
        check(
            "d: \"ab\".startswith(\"a\")\n",
            indoc! {"
                from typing import Literal
                d: Literal[True]
            "},
        );
    }

    #[test]
    fn call_type_folds_to_its_reduced_type() {
        // `Fn(A)` would call a `TypeVar` object at import, so the call type is written as
        // the type it reads as before `Fn` is known
        check_py312(
            indoc! {"
                def apply[A, Fn: (A) -> object](fn: Fn, a: A) -> Fn(A):
                    return fn(a)
            "},
            indoc! {"
                from typing import Callable
                def apply[A, Fn: Callable[[A], object]](fn: Fn, a: A) -> object:
                    return fn(a)
            "},
        );
    }

    #[test]
    fn call_type_with_named_and_unpacked_arguments_folds_to_its_reduced_type() {
        check_py312(
            indoc! {"
                def apply[*Bs, Fn: (*Bs) -> object](fn: Fn, *bs: *Bs) -> Fn(*Bs):
                    return fn(*bs)
                def f(x: int, key: str) -> str:
                    return ''
                y: (typeof f)(int, key=str) = ''
            "},
            indoc! {"
                from typing import Protocol
                class _Callable_020d2c17(Protocol):
                    def __call__(self, *args: \"*apply.__type_params__[0]\") -> \"object\": ...

                def apply[*Bs, Fn: _Callable_020d2c17](fn: Fn, *bs: *Bs) -> object:
                    return fn(*bs)
                def f(x: int, key: str) -> str:
                    return ''
                y: str = ''
            "},
        );
    }

    #[test]
    fn concrete_call_type_folds_to_its_result() {
        check_py312(
            indoc! {"
                def f(x: int) -> str:
                    return ''
                y: (typeof f)(int) = ''
            "},
            indoc! {"
                def f(x: int) -> str:
                    return ''
                y: str = ''
            "},
        );
    }

    #[test]
    fn string_concatenation() {
        check(
            "s: \"foo\" + \"bar\"\n",
            indoc! {"
                from typing import Literal
                s: Literal[\"foobar\"]
            "},
        );
    }

    #[test]
    fn nested_in_subscript() {
        check(
            "x: list[1 + 1]\n",
            indoc! {"
                from typing import Literal
                x: list[Literal[2]]
            "},
        );
    }

    #[test]
    fn tuple_repetition() {
        // python has no spelling for a tuple whose elements repeat in order, so the
        // annotation keeps only which types its elements can be
        check("x: (int, str) * int\n", "x: tuple[int | str, ...]\n");
    }

    #[test]
    fn tuple_repetition_nested_in_subscript() {
        check(
            "x: list[(int, str) * int]\ny: dict[str, (int, str) * 2]\n",
            "x: list[tuple[int | str, ...]]\ny: dict[str, tuple[int, str, int, str]]\n",
        );
    }

    #[test]
    fn tuple_repetition_unpacked_in_tuple_type() {
        check(
            "x: (bytes, *(int, str) * int, bytes)\n",
            indoc! {"
                from typing_extensions import Unpack
                x: tuple[bytes, Unpack[tuple[int | str, ...]], bytes]
            "},
        );
    }

    /// a callable arrow is lowered whole, by one wide edit, and the fold inside it is written
    /// there
    #[test]
    fn a_fold_inside_a_callable_arrow() {
        check(
            "x: ((int, str) * 2) -> 1 + 1\n",
            indoc! {"
                from typing import Callable, Literal
                x: Callable[[tuple[int, str, int, str]], Literal[2]]
            "},
        );
    }

    /// the types a synthesized class declares are written in its body, which no edit of the
    /// annotation reaches, so a fold among them is written there by the class
    #[test]
    fn a_fold_inside_a_synthesized_class() {
        for (source, field) in [
            ("x: (n: int) -> 1 + 1\n", "-> \"Literal[2]\""),
            ("x: protocol(n: 1 + 1)\n", "    n: \"Literal[2]\"\n"),
            ("x: protocol(def m(self) -> 1 + 1)\n", "-> \"Literal[2]\""),
            ("x: {\"n\": 1 + 1}\n", "    n: \"Literal[2]\"\n"),
            ("x: (n: 1 + 1, m: int)\n", "    n: Literal[2]\n"),
        ] {
            let out = transpile(source, &Config::test_default()).unwrap();
            assert!(
                out.contains(field) && !out.contains("1 + 1"),
                "{source}got:\n{out}"
            );
        }
    }

    #[test]
    fn typeof_operand_nested_in_subscript() {
        // the fold consumes the `typeof` operand even inside a subscript slice,
        // so no `TypeOf` survives and the whole operation collapses to its type
        check(
            "let d = 2\nx: list[1 + typeof d]\n",
            indoc! {"
                from typing import Final, Literal
                d: Final = 2
                x: list[Literal[3]]
            "},
        );
    }

    #[test]
    fn chained_addition() {
        check(
            "a: 1 + 2 + 3\n",
            indoc! {"
                from typing import Literal
                a: Literal[6]
            "},
        );
    }

    #[test]
    fn function_parameter_and_return() {
        check(
            indoc! {"
                def f(x: 2 * 3) -> 4 + 4:
                    return 8
            "},
            indoc! {"
                from typing import Literal
                def f(x: Literal[6]) -> Literal[8]:
                    return 8
            "},
        );
    }

    #[test]
    fn unsupported_operation_left_untouched() {
        // `A + B` between two classes is not a meaningful type; ty resolves it
        // to `Unknown`, so the fold leaves the source alone (ty still errors)
        check(
            indoc! {"
                class A: ...
                class B: ...
                bad: A + B
            "},
            indoc! {"
                class A: ...
                class B: ...
                bad: A + B
            "},
        );
    }

    #[test]
    fn value_position_unchanged() {
        // a binary operation in value position is ordinary arithmetic
        check("x = 1 + 1\n", "x = 1 + 1\n");
    }

    #[test]
    fn a_module_attribute_that_is_not_a_type_keeps_its_subscript_key() {
        // `sys.modules` is a dict, so `sys.modules[k]` is a runtime lookup and
        // `k` is a value. asking only whether the *base* (`sys`) is a module
        // said yes here as readily as it does for `typing.List`, and the key
        // was then folded to the type inferred for it — `sys.modules[str]`,
        // which raises at runtime
        check(
            indoc! {"
                import sys


                class Point:
                    x: int


                def main():
                    point = Point()
                    print(sys.modules[type(point).__module__].__name__)
            "},
            indoc! {"
                import sys


                class Point:
                    x: int


                def main():
                    point = Point()
                    print(sys.modules[type(point).__module__].__name__)
                if __name__ == \"__main__\":
                    main()
            "},
        );
    }

    #[test]
    fn a_module_attribute_that_is_a_type_still_takes_type_arguments() {
        // the other side of the same question: `typing.List` *is* a type, so its
        // slice stays a type position and the fold still happens there
        check(
            "import typing\nc: typing.List[1 + 1]\n",
            indoc! {"
                from typing import Literal
                import typing
                c: typing.List[Literal[2]]
            "},
        );
    }

    #[test]
    fn attribute_type_folds_to_the_bound_member() {
        check_py312(
            indoc! {"
                class A:
                    a: int

                class B[T: A]:
                    x: T.a
            "},
            indoc! {"
                class A:
                    a: int

                class B[T: A]:
                    x: int
            "},
        );
    }

    #[test]
    fn attribute_type_in_signature_and_subscript() {
        check_py312(
            indoc! {"
                class A:
                    a: int

                def f[T: A](t: T, v: T.a) -> list[T.a]:
                    return [v]
            "},
            indoc! {"
                class A:
                    a: int

                def f[T: A](t: T, v: int) -> list[int]:
                    return [v]
            "},
        );
    }

    #[test]
    fn ordinary_dotted_annotation_unchanged() {
        // a dotted name that already denotes a type is not an attribute type —
        // folding it would emit a name that is not in scope
        check_py312(
            indoc! {"
                class Outer:
                    class Inner:
                        pass

                x: Outer.Inner
            "},
            indoc! {"
                class Outer:
                    class Inner:
                        pass

                x: Outer.Inner
            "},
        );
    }

    #[test]
    fn attribute_type_at_the_typevar_lowering() {
        // the default target polyfills the type parameter to `_T = TypeVar(...)`;
        // an unfolded `T.a` would emit `_T.a`, an `AttributeError` on the `TypeVar`
        // object when the class body runs
        check(
            indoc! {"
                class A:
                    a: int

                class B[T: A]:
                    x: T.a

                def f[T: A](v: T.a) -> T.a:
                    return v
            "},
            indoc! {"
                from typing import TypeVar, Generic
                class A:
                    a: int

                _T = TypeVar(\"_T\", bound=A)
                class B(Generic[_T]):
                    x: int

                def f(v: int) -> int:
                    return v
            "},
        );
    }

    #[test]
    fn attribute_type_over_a_specialized_receiver() {
        // a ground receiver folds in ty the moment it is written, so there is no
        // `Deferred` left for the type-driven test — the shape is what marks it. an
        // unfolded `X[A].x` is an `AttributeError` on the generic alias at runtime
        check_py312(
            indoc! {"
                class A:
                    a: int

                class X[T: A]:
                    x: T
                    y: T.a

                class Z:
                    plain: X[A].x
                    composed: X[A].y
                    chained: X[A].x.a
                    nested: list[X[A].y]
            "},
            indoc! {"
                class A:
                    a: int

                class X[T: A]:
                    x: T
                    y: int

                class Z:
                    plain: A
                    composed: int
                    chained: int
                    nested: list[int]
            "},
        );
    }

    #[test]
    fn attribute_type_in_a_generic_type_alias() {
        // the `TypeAliasType` polyfill replaces the whole statement, so it has to
        // splice the fold in — otherwise `_T.a` is evaluated at import
        check(
            indoc! {"
                class A:
                    a: int

                type Alias[T: A] = T.a
            "},
            indoc! {"
                from typing import TypeVar
                from typing_extensions import TypeAliasType
                class A:
                    a: int

                _T = TypeVar(\"_T\", bound=A)
                Alias = TypeAliasType(\"Alias\", int, type_params=(_T,))
            "},
        );
    }

    #[test]
    fn type_alias_composes_a_fold_with_a_typevar_rename() {
        // the alias polyfill renames `T` to `_T` *and* splices the `T.a` fold; before
        // these shared one substitution set it could only apply one of the two
        check(
            indoc! {"
                class A:
                    a: int

                type Alias[T: A] = dict[T, T.a]
            "},
            indoc! {"
                from typing import TypeVar
                from typing_extensions import TypeAliasType
                class A:
                    a: int

                _T = TypeVar(\"_T\", bound=A)
                Alias = TypeAliasType(\"Alias\", dict[_T, int], type_params=(_T,))
            "},
        );
    }

    #[test]
    fn arithmetic_type_alias_is_folded_too() {
        // the same subsumption applied to the sibling deferred-operation feature:
        // `_D + 1` would be a `TypeError` at import
        check(
            indoc! {"
                type Arith[D: int] = D + 1
            "},
            indoc! {"
                from typing import TypeVar
                from typing_extensions import TypeAliasType
                _D = TypeVar(\"_D\", bound=int)
                Arith = TypeAliasType(\"Arith\", int, type_params=(_D,))
            "},
        );
    }

    #[test]
    fn attribute_type_without_a_python_spelling_degrades_to_any() {
        // a method member's type is a bound method, which python cannot write
        // down. leaving `T.m` in place would evaluate an attribute access on a
        // `TypeVar` object when the class body runs
        check_py312(
            indoc! {"
                class A:
                    def m(self) -> str:
                        return \"\"

                class B[T: A]:
                    z: T.m
            "},
            indoc! {"
                from typing import Any
                class A:
                    def m(self) -> str:
                        return \"\"

                class B[T: A]:
                    z: Any
            "},
        );
    }

    #[test]
    fn attribute_type_value_position_unchanged() {
        // outside a type position `T.a` is an ordinary attribute access
        check_py312(
            indoc! {"
                class A:
                    a: int

                def f[T: A](t: T):
                    return t.a
            "},
            indoc! {"
                class A:
                    a: int

                def f[T: A](t: T):
                    return t.a
            "},
        );
    }

    #[test]
    fn existing_literal_import_not_duplicated() {
        check(
            indoc! {"
                from typing import Literal
                c: 1 + 1
            "},
            indoc! {"
                from typing import Literal
                c: Literal[2]
            "},
        );
    }

    #[test]
    fn python_passthrough_unchanged() {
        unchanged("c: 1 + 1\n");
    }

    /// ty spells a complex literal type as the sum python prints
    #[test]
    fn a_complex_literal_type_is_written_as_one_type() {
        check("c: 1 + 2j\n", "c: complex\n");
        check("c: 3 - 2j\n", "c: complex\n");
        check("c: list[1 + 2j]\n", "c: list[complex]\n");
    }
}
