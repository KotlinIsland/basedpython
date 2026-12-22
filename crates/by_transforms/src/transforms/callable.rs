//! rewrites callable type syntax in annotation positions
//!
//! denotable callable types lower to `typing.Callable`:
//!
//! `(int) -> int`             → `Callable[[int], int]`
//! `(int, str) -> bool`       → `Callable[[int, str], bool]`
//! `() -> None`               → `Callable[[], None]`
//! `(int) -> (str) -> bool`   → `Callable[[int], Callable[[str], bool]]`
//!
//! non-denotable callable types — those with named parameters, `/` /
//! `*` markers, variadic `*args: T`, or kwargs `**kwargs: T` — synthesize
//! a `typing.Protocol` subclass with a `__call__` method. The protocol
//! class is hoisted to module scope and the annotation site is replaced
//! with the protocol's name. its annotations are forward-reference strings,
//! since the hoisted class precedes any user definition they mention:
//!
//! `(a: int) -> str`          → `class _Callable_<hash>(Protocol):
//!                                  def __call__(self, a: "int") -> "str": ...`
//!                              and the annotation becomes `_Callable_<hash>`
//!
//! a generic callable type, `[T](t: T) -> T`, is always written as a protocol, since only
//! a `__call__` can be generic over a list of its own. from python 3.12 the list is written
//! on the `__call__`; below it the generics polyfill declares each parameter as a `TypeVar`
//! and its reads name that

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::Hash;

use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::helpers::{
    ReturnGuardForm, UseSiteVariance, any_over_expr, callable_parameter_label,
    callable_raises_clause_spans, is_classvar_marker_id, is_final_marker_id, is_let_marker_id,
    is_top_parameters_form, is_top_star_marker, predicate_guard, type_modifier_marker,
    use_site_variance_marker,
};
use ruff_python_ast::{
    Expr, ExprCallableType, ExprSubscript, ExprTuple, Operator, PythonVersion, Stmt, TypeParam,
    UnaryOp,
};
use ruff_text_size::{Ranged, TextRange};
use ty_python_semantic::RuntimeSpelling;
use ty_python_semantic::types::SpecialFormType;

use super::annotation::{callable_tuple_parameters, is_tuple_type, is_unpacked_variadic};
use super::ast_driver::{Lowering, PassContext, TypeAwarePass};
use super::intersection::{collect_intersect, collect_union, is_intersection_node};
use super::just_float::leaf_rewrites;
use super::kw_subscript;
use super::quotes::WrittenQuotes;
use super::repeated_underscore::{WrittenNames, lowered_callable_parameters};
use super::type_expr_walker::{
    ListedParameter, Recurse, RootKind, TypeExprVisitor, TypePos, callable_parameter_type,
    listed_parameter, narrowing_predicate, parameter_list_in, walk_value,
};
use super::unpack::ITERABLE_TYPE_ALIASES;
use crate::config::{Config, FloatLiteralLowering};
use crate::type_info::{Reading, TypeInfo, UnpackedKwargsLowering};

/// the lowerings [`CallableSyntax::lower_type_expr`] writes itself, wherever it prints a type
/// expression, a symbolic fold and a synthesized type's class among them when it is handed the
/// [`type_substitutions`](super::ast_driver::PassContext::type_substitutions). a pass that
/// prints one through it in place of the source writes these too
pub(crate) const TYPE_EXPRESSION: &[Lowering] = &[
    Lowering::Callable,
    Lowering::OptionalType,
    Lowering::LiteralType,
    Lowering::JustFloat,
    Lowering::DynamicKeyword,
    Lowering::FloatConst,
    Lowering::SymbolicTypeOp,
    Lowering::LiteralString,
    Lowering::TemplateType,
    Lowering::AnonNamedTuple,
    Lowering::ProtocolType,
    Lowering::TypedDictLiteral,
    Lowering::KwSubscript,
    Lowering::TypeIs,
    Lowering::TupleLiteralType,
    Lowering::TypeParameterName,
    Lowering::VisibilityRename,
    Lowering::Unpack,
    Lowering::TopStar,
];

#[expect(
    clippy::struct_excessive_bools,
    reason = "transform flags toggled across visit"
)]
pub(crate) struct CallableSyntax<'src> {
    source: &'src str,
    /// the module as written, whose names a repeated `_` is numbered around
    written: WrittenNames<'src>,
    /// where the synthesized protocols' member types are written as strings
    quotes: &'src WrittenQuotes,
    types: Option<&'src (dyn TypeInfo + 'src)>,
    /// ranges already folded by `symbolic_type_op` (e.g. `1 + typeof d` →
    /// `Literal[3]`). a claimed sub-expression is opaque here: descending into
    /// it would re-render its `typeof`/operator surface and the wider edit
    /// would clobber the fold, so `rewrite` leaves it for the fold's own edit
    claimed_ranges: &'src [TextRange],
    /// the `typeof` nodes a type position may hold that this lowerer owns, when the
    /// `typeof` fold lowers the rest in the syntax tree. `None` owns every one
    owned_typeof: Option<&'src [TextRange]>,
    float_literals: FloatLiteralLowering,
    /// whether a union the runtime evaluates can be written `A | B`: from 3.10, where
    /// `type.__or__` arrived, and in a stub, which nothing evaluates
    union_operator_runs: bool,
    /// whether the runtime evaluates the type expression being lowered where it
    /// stands. an annotation it does not: below 3.10, the only targets where the
    /// spelling matters, annotations are always deferred, so a union the author
    /// wrote with the operator can stay as written there
    evaluated: bool,
    /// whether every union is written as one flat run of arms, whatever the source groups, as
    /// they are in the body of a class the type's shape names, so two spellings of one union
    /// name one class
    flat_unions: bool,
    /// whether what is written moves to module scope, which reads a type parameter by a name of
    /// its own
    hoists: bool,
    edits: Vec<Fix>,
    needs_import: bool,
    needs_union_import: bool,
    needs_concatenate_import: bool,
    needs_protocol_import: bool,
    /// what the class a non-denotable callable type is hoisted to lowers onto
    protocol_base: super::protocol_base::ProtocolBase,
    needs_intersection_import: bool,
    needs_typeof_import: bool,
    needs_not_import: bool,
    needs_class_subscript_runtime: bool,
    needs_specialization_runtime: bool,
    /// what an evaluated subscript has to run on
    min_version: ruff_python_ast::PythonVersion,
    needs_annotated_import: bool,
    needs_type_is_import: bool,
    needs_unpack_import: bool,
    needs_top_import: bool,
    needs_optional_runtime: bool,
    /// the other runtime helpers what was written calls
    helpers: Vec<crate::runtime::Helper>,
    /// shape → synthesized class name. used to dedupe identical
    /// non-denotable callable shapes
    protocol_shapes: HashMap<ProtocolShape, String>,
    /// emitted class definitions in declaration order
    protocol_class_defs: String,
    /// import lines the per-leaf lowerings ([`lower_leaf`]) folded into this
    /// pass's wide replacements require (`JustFloat`, `Literal`, …). the
    /// sibling per-leaf passes' own edits are dropped inside our wide edit, so
    /// we re-request the imports here to keep the lowered names defined
    ///
    /// [`lower_leaf`]: CallableSyntax::lower_leaf
    extra_imports: Vec<String>,
    /// source ranges another transform has already resolved to a name — an
    /// inline `protocol(...)` hoisted to a synthesized class. consulted before
    /// any structural rewrite AND when rendering a verbatim leaf, so the
    /// substitution reaches every depth of the recursion below rather than only
    /// a subtree whose range matches exactly
    substitutions: Vec<(TextRange, String)>,
    /// the edits other passes made of what this lowerer writes itself in a type. they are applied
    /// to a value it copies from the source, the metadata of an `Annotated` say, where it writes
    /// no type
    copied: Vec<(TextRange, String)>,
    /// set while a leaf holding a use-site variance keyword or a type modifier is written out,
    /// so each one is written as the type it marks. see [`Self::lower_leaf`]
    writing_markers: bool,
    /// the `X[*]` whose `Top[…]` is being written around it, so the subscript inside is
    /// written as the subscript it is
    writing_top_star: Option<TextRange>,
    /// whether the type is written where it writes what the runtime is told about variance,
    /// which [`RuntimeVariancePass`](super::runtime_variance::RuntimeVariancePass) would have
    /// written were this lowerer not writing it instead
    telling_variance: bool,
    /// why the reads the paths that reach them read differently have no spelling right on every
    /// path, one each, which the pass refuses the transpile over. asked while writing, which
    /// borrows the lowerer as it is
    conflicts: RefCell<Vec<String>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ProtocolShape {
    /// the type-parameter list `__call__` is generic over, `[T]`, or nothing for a callable
    /// that declares none or whose list is declared as `TypeVar`s
    type_params: String,
    /// rendered `def __call__(self, ...) -> R:` parameter list (everything
    /// between the surrounding `(self, ` and `) -> R:`)
    params: String,
    returns: String,
}

/// the hash names the protocol class, so a shape with no list hashes as it did before lists
/// existed, and the classes already written keep their names
impl Hash for ProtocolShape {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.params.hash(state);
        self.returns.hash(state);
        if !self.type_params.is_empty() {
            self.type_params.hash(state);
        }
    }
}

impl<'src> CallableSyntax<'src> {
    pub(crate) fn new(
        source: &'src str,
        written: WrittenNames<'src>,
        quotes: &'src WrittenQuotes,
        config: &Config,
    ) -> Self {
        Self {
            source,
            written,
            quotes,
            types: None,
            claimed_ranges: &[],
            owned_typeof: None,
            float_literals: config.float_literals,
            union_operator_runs: config.is_stub || config.min_version >= PythonVersion::PY310,
            evaluated: false,
            flat_unions: false,
            hoists: false,
            edits: Vec::new(),
            needs_import: false,
            needs_union_import: false,
            needs_concatenate_import: false,
            needs_protocol_import: false,
            protocol_base: super::protocol_base::ProtocolBase::of(config),
            needs_intersection_import: false,
            needs_typeof_import: false,
            needs_not_import: false,
            needs_class_subscript_runtime: false,
            needs_specialization_runtime: false,
            min_version: config.min_version,
            needs_annotated_import: false,
            needs_type_is_import: false,
            needs_unpack_import: false,
            needs_top_import: false,
            needs_optional_runtime: false,
            helpers: Vec::new(),
            protocol_shapes: HashMap::new(),
            protocol_class_defs: String::new(),
            extra_imports: Vec::new(),
            substitutions: Vec::new(),
            copied: Vec::new(),
            writing_markers: false,
            writing_top_star: None,
            telling_variance: false,
            conflicts: RefCell::new(Vec::new()),
        }
    }

    /// Record that `range` has already been lowered to `name` by another
    /// transform, so every rendering path below emits the name instead of the
    /// original source.
    pub(crate) fn add_substitution(&mut self, range: TextRange, name: String) {
        self.substitutions.push((range, name));
    }

    /// The name a substitution assigned to exactly `range`, if any.
    pub(crate) fn substitution_for(&self, range: TextRange) -> Option<&str> {
        self.substitutions
            .iter()
            .find(|(candidate, _)| *candidate == range)
            .map(|(_, name)| name.as_str())
    }

    /// say whether the runtime evaluates the type expressions lowered from here on
    /// where they stand, which decides whether a union written with the operator has
    /// to be spelled out
    pub(crate) fn set_root(&mut self, root: RootKind) {
        self.evaluated = root.is_evaluated();
        self.telling_variance = matches!(root, RootKind::AliasValue | RootKind::Application);
    }

    /// a union of the rendered `arms`, which is `Union[A, B]` below 3.10, since
    /// `A | B` calls `type.__or__`. a union this lowerer spells for a `?` or an `or`
    /// is written so wherever it stands, as the optional lowering writes a bare `T?`:
    /// even a deferred annotation is evaluated by whatever reads it with
    /// `get_type_hints`
    fn spell_union(&mut self, arms: &[String]) -> String {
        if self.union_operator_runs {
            arms.join(" | ")
        } else {
            self.needs_union_import = true;
            format!(
                "{}[{}]",
                self.written.imported("typing", "Union"),
                arms.join(", ")
            )
        }
    }

    pub(crate) fn with_types(mut self, types: &'src dyn TypeInfo) -> Self {
        self.types = Some(types);
        self
    }

    pub(crate) fn with_claimed_ranges(mut self, claimed: &'src [TextRange]) -> Self {
        self.claimed_ranges = claimed;
        self
    }

    /// write types as the body of a class hoisted to module scope holds them
    pub(crate) fn hoisting(mut self) -> Self {
        self.flat_unions = true;
        self.hoists = true;
        self
    }

    /// leave to the `typeof` fold every `typeof` a type position holds outside `owned`
    fn with_owned_typeof(mut self, owned: &'src [TextRange]) -> Self {
        self.owned_typeof = Some(owned);
        self
    }

    pub(crate) fn class_defs(&self) -> &str {
        &self.protocol_class_defs
    }

    /// What everything this lowerer emitted needs: import lines, and the names
    /// of any runtime helpers, including for the per-leaf rewrites it folded
    /// into its own wide replacements.
    ///
    /// the two come back together because they are one answer: a caller that
    /// took the imports and dropped the helpers would emit code calling a name
    /// nothing defines
    pub(crate) fn take_requirements(&mut self) -> (Vec<String>, Vec<crate::runtime::Helper>) {
        let mut lines = Vec::new();
        for (needed, module, name) in [
            (self.needs_import, "typing", "Callable"),
            (self.needs_concatenate_import, "typing", "Concatenate"),
            (
                self.needs_protocol_import
                    && self.protocol_base == super::protocol_base::ProtocolBase::Typing,
                "typing",
                "Protocol",
            ),
            (
                self.needs_intersection_import,
                "ty_extensions",
                "Intersection",
            ),
            (self.needs_typeof_import, "ty_extensions", "TypeOf"),
            (self.needs_not_import, "ty_extensions", "Not"),
            (self.needs_annotated_import, "typing", "Annotated"),
            (self.needs_type_is_import, "typing", "TypeIs"),
            (self.needs_union_import, "typing", "Union"),
            (self.needs_unpack_import, "typing", "Unpack"),
            (self.needs_top_import, "ty_extensions", "Top"),
        ] {
            if needed {
                lines.push(self.written.import_from(module, &[name]));
            }
        }
        lines.append(&mut self.extra_imports);
        let mut helpers = std::mem::take(&mut self.helpers);
        if self.needs_protocol_import
            && let Some(helper) = self.protocol_base.helper()
        {
            helpers.push(helper);
        }
        if self.needs_optional_runtime {
            helpers.push(crate::runtime::OPTIONAL);
        }
        if self.needs_class_subscript_runtime {
            helpers.push(crate::runtime::SUBSCRIPT);
        }
        if self.needs_specialization_runtime {
            helpers.push(crate::runtime::SPECIALIZATION);
        }
        // reset so a second call is a no-op rather than re-emitting every line
        self.needs_import = false;
        self.needs_concatenate_import = false;
        self.needs_protocol_import = false;
        self.needs_intersection_import = false;
        self.needs_typeof_import = false;
        self.needs_not_import = false;
        self.needs_class_subscript_runtime = false;
        self.needs_specialization_runtime = false;
        self.needs_annotated_import = false;
        self.needs_type_is_import = false;
        self.needs_union_import = false;
        self.needs_unpack_import = false;
        self.needs_top_import = false;
        self.needs_optional_runtime = false;
        (lines, helpers)
    }

    /// Lower a single type expression to python source: the structural forms
    /// this lowerer owns (`&` / `not` / `?` / callable arrows / subscripts) plus
    /// the per-leaf rewrites. Public so a transform that re-emits a lowered type
    /// into synthesized output can drive one lowerer for a whole run and then
    /// collect its imports and class definitions.
    pub(crate) fn lower_type_expr(&mut self, expr: &Expr) -> String {
        self.rewrite_or_leaf(expr)
    }

    fn src(&self, range: TextRange) -> &str {
        &self.source[usize::from(range.start())..usize::from(range.end())]
    }

    /// what each name inside `range` that a lowering of the name renames is written as here
    fn renamed_within(&self, range: TextRange) -> &'src [(TextRange, String)] {
        if self.hoists {
            self.written.hoisted_within(range)
        } else {
            self.written.renamed_within(range)
        }
    }

    /// the source of `range`, with every name a lowering of the name renames written so
    fn renamed_source(&self, range: TextRange) -> String {
        sweep_substitutions(self.source, range, self.renamed_within(range))
    }

    /// Lower a type-expression leaf that `rewrite` itself does not transform
    /// (a bare `float` / `complex`, a literal, `dynamic`, `float.inf`) through
    /// the shared per-leaf composer, recording any import it needs. Our wide
    /// replacement would otherwise re-emit the leaf verbatim and drop the
    /// dedicated pass's edit, leaving e.g. `float` unlowered with an orphan
    /// `JustFloat` import. Falls back to verbatim source when no leaf rewrite
    /// applies (or no type info is available).
    fn lower_leaf(&mut self, expr: &Expr) -> String {
        // a claimed fold this lowerer was handed, inside a wider edit it makes
        if let Some(name) = self.substitution_for(expr.range()) {
            return name.to_owned();
        }
        // a use-site variance keyword or a type modifier has no python spelling, and is written
        // as the type it marks — `literal str`, which has one, is a substitution. the driver
        // collapses the blanks a keyword was replaced with in the source it keeps, but a leaf
        // copied from the source here would keep them, and a string annotation cannot start with
        // them. the markers are written out only here, in text this lowerer is writing anyway:
        // asked whether a type needs rewriting at all, a marker alone answers no, so a type
        // with nothing else to lower keeps its source and its own collapsed keyword. so does one
        // whose only lowering is a narrowing predicate's, which `type_is` writes where it stands
        if !self.writing_markers && (contains_keyword_marker(expr) || contains_predicate(expr)) {
            self.writing_markers = true;
            let written = self.rewrite(expr);
            self.writing_markers = false;
            if let Some(written) = written {
                return written;
            }
        }
        // what stands in the leaf's place — a fold, a class a synthesized type is named as — is
        // written beside the per-leaf lowerings of the rest of it
        let mut lowered = Vec::new();
        if let Some(types) = self.types {
            let (edits, imports) =
                leaf_rewrites(self.source, self.written, types, expr, self.float_literals);
            self.extra_imports.extend(imports);
            lowered.extend(edits.into_iter().filter(|(edit, _)| {
                !self
                    .substitutions
                    .iter()
                    .any(|(range, _)| range.contains_range(*edit))
            }));
        }
        let holds_substitution = self
            .substitutions
            .iter()
            .any(|(range, _)| expr.range().contains_range(*range) && *range != expr.range());
        if holds_substitution || is_value(expr) {
            return self.sweep(expr.range(), &lowered);
        }
        self.add_renames(expr.range(), &mut lowered);
        sweep_substitutions(self.source, expr.range(), &lowered)
    }

    /// add to `edits` the renames of the names inside `range` that none of them replaces
    fn add_renames(&self, range: TextRange, edits: &mut Vec<(TextRange, String)>) {
        let renames: Vec<(TextRange, String)> = self
            .renamed_within(range)
            .iter()
            .filter(|(name, _)| !edits.iter().any(|(edit, _)| edit.contains_range(*name)))
            .cloned()
            .collect();
        edits.extend(renames);
    }

    /// `range`'s source with every substitution inside it applied, and the edits of other passes
    /// to what it copies
    fn sweep_substitutions(&self, range: TextRange) -> String {
        self.sweep(range, &[])
    }

    /// [`Self::sweep_substitutions`], with each of `lowered` written in place of its source
    fn sweep(&self, range: TextRange, lowered: &[(TextRange, String)]) -> String {
        let mut edits: Vec<(TextRange, String)> =
            lowered.iter().chain(&self.substitutions).cloned().collect();
        self.add_renames(range, &mut edits);
        for (copied, text) in &self.copied {
            // an insertion ahead of a substitution is made beside it
            let replaced = lowered
                .iter()
                .any(|(range, _)| range.contains_range(*copied))
                || self.substitutions.iter().any(|(range, _)| {
                    range.contains_range(*copied)
                        && !(copied.is_empty() && copied.start() == range.start())
                });
            if !replaced {
                edits.push((*copied, text.clone()));
            }
        }
        sweep_substitutions(self.source, range, &edits)
    }

    /// `expr`, a value written inside a type, with each type written inside it lowered
    fn value(&mut self, expr: &Expr) -> String {
        struct TypesInValue<'a, 'src> {
            lowerer: &'a mut CallableSyntax<'src>,
            lowered: Vec<(TextRange, String)>,
        }
        impl TypeExprVisitor for TypesInValue<'_, '_> {
            fn visit(&mut self, expr: &Expr, _pos: TypePos) -> Recurse {
                let lowered = self.lowerer.rewrite_or_leaf(expr);
                self.lowered.push((expr.range(), lowered));
                Recurse::Stop
            }

            fn enter_root(&mut self, kind: RootKind) {
                self.lowerer.set_root(kind);
            }
        }
        let (evaluated, telling_variance, writing_markers) = (
            self.evaluated,
            self.telling_variance,
            std::mem::take(&mut self.writing_markers),
        );
        let types = self.types;
        let mut inside = TypesInValue {
            lowerer: self,
            lowered: Vec::new(),
        };
        walk_value(expr, types, &mut inside);
        let lowered = inside.lowered;
        self.evaluated = evaluated;
        self.telling_variance = telling_variance;
        self.writing_markers = writing_markers;
        self.sweep(expr.range(), &lowered)
    }

    /// the return type of `ct` as python spells it. a narrowing predicate,
    /// `(x: object) -> (x is int)`, is `TypeIs[int]` where it names one of the callable's
    /// labelled parameters, and otherwise the `bool` the callable returns, as it is for a
    /// `def`: `TypeIs` has no spelling for a member or for a place outside the parameters
    pub(crate) fn render_return(&mut self, ct: &ExprCallableType) -> String {
        let Some(guard) = predicate_guard(&ct.returns) else {
            return self.rewrite_or_leaf(&ct.returns);
        };
        let ReturnGuardForm::Predicate { ty } = guard.form else {
            return self.rewrite_or_leaf(&ct.returns);
        };
        let (name, members) = guard.place_parts();
        let names_a_parameter = members.is_empty()
            && ct
                .args
                .iter()
                .any(|argument| callable_parameter_label(argument) == Some(name));
        if !names_a_parameter {
            return self.written.builtin("bool");
        }
        self.needs_type_is_import = true;
        format!(
            "{}[{}]",
            self.written.imported("typing", "TypeIs"),
            self.rewrite_or_leaf(ty)
        )
    }

    /// basedpython: the type-parameter list of a generic callable type, `[T](t: T) -> T`, as the
    /// list its protocol's `__call__` is generic over, or nothing where the list is declared as
    /// `TypeVar`s below python 3.12, which its reads name instead. a lower bound has no python
    /// spelling and is left out, as a function's is
    ///
    /// each bound and default is quoted, as every other type in the protocol is: the class is
    /// written at module scope, where a type parameter of an alias or function around the
    /// callable type is not bound, and python evaluates a bound when it is read. a constraint
    /// list is not, since python reads a parenthesised list of strings as one tuple bound
    fn render_native_type_params(&mut self, ct: &ExprCallableType) -> String {
        let Some(tp) = ct.type_params() else {
            return String::new();
        };
        // the list is lowered even where it is declared as `TypeVar`s: a bound that is itself
        // written as a class, `[F: (x: int) -> int]`, names that class in the `TypeVar`
        // declaration, and lowering it here is what writes the class
        let params = self.render_type_params(&tp.type_params);
        if !super::generics::is_native_at(self.min_version, &tp.type_params) {
            return String::new();
        }
        params
    }

    /// the list `type_params` as native syntax, each bound and default quoted
    fn render_type_params(&mut self, type_params: &[TypeParam]) -> String {
        let params: Vec<String> = type_params
            .iter()
            .map(|param| {
                let (prefix, bound, default) = match param {
                    TypeParam::TypeVar(type_var) => match type_var.bound.as_deref() {
                        Some(bound) if is_top_parameters_form(bound) => ("**", None, None),
                        bound => ("", bound, type_var.default.as_deref()),
                    },
                    TypeParam::ParamSpec(param_spec) => ("**", None, param_spec.default.as_deref()),
                    TypeParam::TypeVarTuple(pack) => ("*", None, pack.default.as_deref()),
                };
                let is_type_mapping =
                    matches!(param, TypeParam::TypeVar(type_var) if type_var.is_type_mapping);
                let mut rendered = format!("{prefix}{}", param.name());
                match bound {
                    // the type mapping `T in (int, str)` is python's constraint list. its members
                    // stay unquoted: python reads a tuple of strings as one constant, a bound
                    Some(bound) if is_type_mapping => {
                        let members: Vec<String> = match bound {
                            Expr::Tuple(tuple) if tuple.parenthesized => tuple
                                .elts
                                .iter()
                                .map(|member| self.rewrite_or_leaf(member))
                                .collect(),
                            member => vec![self.rewrite_or_leaf(member)],
                        };
                        let _ = write!(rendered, ": ({})", members.join(", "));
                    }
                    // anything else is a bound, `T: (int, str)` a tuple one
                    Some(bound) => {
                        let bound = self.quotes.quote(&self.rewrite_or_leaf(bound));
                        let _ = write!(rendered, ": {bound}");
                    }
                    None => {}
                }
                if let Some(default) = default {
                    let default = self.quotes.quote(&self.rewrite_or_leaf(default));
                    let _ = write!(rendered, " = {default}");
                }
                rendered
            })
            .collect();
        format!("[{}]", params.join(", "))
    }

    /// `rewrite` the expression if it is a callable structural form this pass
    /// owns (callable arrow, `&` / `not` / `?`, subscript, …); otherwise lower
    /// it as a leaf so per-leaf rewrites inside it still apply.
    fn rewrite_or_leaf(&mut self, expr: &Expr) -> String {
        if let Some(rewritten) = self.rewrite(expr) {
            rewritten
        } else {
            self.lower_leaf(expr)
        }
    }

    /// Whether a starred parameter-list element unpacks a variadic type (`(*Ts) -> R`)
    /// rather than declaring an anonymous variadic (`(*: T) -> R`). The two spell
    /// identically, so this resolves them the way ty does — on whether the operand is a
    /// `TypeVarTuple`
    fn is_unpacked_variadic(&self, expr: &Expr) -> bool {
        self.types.is_some_and(|types| types.is_typevartuple(expr))
    }

    /// How the operand of a bare `**X` expands, per ty's classifier.
    fn unpacked_kwargs(&self, expr: &Expr) -> Option<UnpackedKwargsLowering> {
        self.types
            .and_then(|types| self.agreed(types.unpacked_kwargs(expr)))
            .flatten()
    }

    /// `(prefix, paramspec_name)` if the last arrow parameter is a bare `**P` naming an
    /// actual parameter pack — the `ParamSpec` (empty prefix) or `Concatenate` form. A `**X`
    /// naming anything else unpacks into an explicit parameter list instead, so it is left to
    /// the `Protocol.__call__` synthesis
    fn paramspec_tail<'ct>(&self, ct: &'ct ExprCallableType) -> Option<(&'ct [Expr], &'ct Expr)> {
        paramspec_tail(ct, self.types)
    }

    /// Render a callable's parameter list as a `def` parameter string, after a
    /// leading `receiver`. Markers and variadic forms map to the corresponding
    /// Python parameter syntax. Every annotation is emitted as a
    /// forward-reference string: the synthesized class is hoisted to module
    /// top, ahead of any user class its annotations mention, and an unquoted
    /// annotation would be evaluated at class-body time and `NameError`
    ///
    /// `method` says `ct` is the signature of a protocol method member, whose
    /// first argument is its receiver: a name rather than a type, emitted as
    /// `receiver`. a plain callable type is given the synthesized `receiver`.
    ///
    /// `implicit_receiver` is the rendered leading parameter of a basedpython
    /// implicit receiver (`int.() -> str`), which is a type rather than a name and
    /// so is spelled by a synthesized parameter.
    ///
    /// a labelled parameter is declared under the name the lowering gives it,
    /// and a repeated `_` makes the parameters up to the last of them
    /// positional-only, as it does in a `def` — both ty's answer too
    pub(crate) fn render_protocol_params(
        &mut self,
        ct: &ExprCallableType,
        method: bool,
        receiver: &str,
        implicit_receiver: Option<String>,
    ) -> String {
        let lowered = lowered_callable_parameters(ct, method, self.written);
        let offset = ct.args.len() - lowered.names.len();
        let args = &ct.args[offset..];
        let shift = |index: Option<u32>| index.map(|i| (i as usize).saturating_sub(offset));
        let explicit_slash = shift(ct.parameter_slash());
        let star = shift(ct.parameter_star());
        let mut parts: Vec<String> = vec![receiver.to_owned()];
        // implicit `/` after the last bare positional (no label) when followed
        // by a named/labelled parameter. bare positionals are positional-only
        let implicit_slash: Option<usize> = if explicit_slash.is_some() {
            None
        } else {
            let last_bare = args.iter().enumerate().rev().find_map(|(i, a)| {
                let is_bare = !matches!(a, Expr::Named(_) | Expr::Starred(_));
                is_bare.then_some(i)
            });
            last_bare.and_then(|li| {
                if args.get(li + 1).is_some_and(
                    |a| matches!(a, Expr::Named(n) if matches!(n.target.as_ref(), Expr::Name(_))),
                ) {
                    Some(li + 1)
                } else {
                    None
                }
            })
        };
        let slash = [explicit_slash.or(implicit_slash), lowered.slash]
            .into_iter()
            .flatten()
            .max();
        // an implicit receiver leads the parameter list, positional-only. any `/`
        // the arguments themselves emit comes after the receiver and so already
        // closes it off — a second one is a `SyntaxError`
        if let Some(implicit_receiver) = implicit_receiver {
            parts.push(implicit_receiver);
            if slash.is_none() {
                parts.push("/".to_owned());
            }
        }
        let names = lowered.names;
        let mut star_emitted = false;
        let mut trailing_kwargs: Option<String> = None;
        for (i, arg) in args.iter().enumerate() {
            if Some(i) == slash {
                parts.push("/".to_owned());
            }
            if Some(i) == star && !star_emitted {
                let consumed = matches!(arg, Expr::Starred(_))
                    || matches!(arg, Expr::Named(n) if matches!(n.target.as_ref(), Expr::Starred(_)));
                if !consumed {
                    parts.push("*".to_owned());
                    star_emitted = true;
                }
            }
            match arg {
                Expr::Named(named) => {
                    let name = &names[i];
                    let name = match named.target.as_ref() {
                        Expr::Starred(s) => match s.value.as_ref() {
                            Expr::Starred(_) => format!("**{name}"),
                            _ => {
                                star_emitted = true;
                                format!("*{name}")
                            }
                        },
                        _ => name.to_string(),
                    };
                    let ty = self.quotes.quote(&self.rewrite_or_leaf(&named.value));
                    parts.push(format!("{name}: {ty}"));
                }
                Expr::Starred(s) => match s.value.as_ref() {
                    Expr::Starred(inner) => {
                        // `(**TD)` / `(**P)` unpack into keyword parameters. python spells the
                        // `TypedDict` case `Unpack[TD]`, but has nothing for a protocol, so its
                        // members are emitted one by one
                        match self.unpacked_kwargs(&inner.value) {
                            Some(UnpackedKwargsLowering::TypedDict) => {
                                let ty = self.quotes.quote(&format!(
                                    "{}[{}]",
                                    self.written.imported("typing", "Unpack"),
                                    self.rewrite_or_leaf(&inner.value)
                                ));
                                self.extra_imports.push(format!(
                                    "{}\n",
                                    self.written.import_from("typing", &["Unpack"])
                                ));
                                parts.push(format!("**kwargs: {ty}"));
                            }
                            Some(UnpackedKwargsLowering::Protocol(members)) => {
                                if !star_emitted {
                                    parts.push("*".to_owned());
                                    star_emitted = true;
                                }
                                for (name, member_ty) in members {
                                    parts
                                        .push(format!("{name}: {}", self.quotes.quote(&member_ty)));
                                }
                            }
                            // what follows a parameter pack is keyword-only, `(**P, k: K)`,
                            // which python spells between the pack's two halves
                            Some(UnpackedKwargsLowering::ParameterPack)
                                if i + 1 < args.len() && trailing_kwargs.is_none() =>
                            {
                                let pack = self.rewrite_or_leaf(&inner.value);
                                parts.push(format!(
                                    "*args: {}",
                                    self.quotes.quote(&format!("{pack}.args"))
                                ));
                                star_emitted = true;
                                trailing_kwargs = Some(format!(
                                    "**kwargs: {}",
                                    self.quotes.quote(&format!("{pack}.kwargs"))
                                ));
                            }
                            Some(UnpackedKwargsLowering::ParameterPack) | None => {
                                let ty = self.quotes.quote(&self.rewrite_or_leaf(&inner.value));
                                parts.push(format!("**kwargs: {ty}"));
                            }
                        }
                    }
                    _ => {
                        star_emitted = true;
                        // `(*Ts)` unpacks the variadic type — the star belongs to the
                        // annotation, unlike the anonymous variadic `(*: T)`, whose
                        // annotation types each individual argument
                        let unpacks = self.is_unpacked_variadic(&s.value);
                        let inner = self.rewrite_or_leaf(&s.value);
                        let ty =
                            self.quotes
                                .quote(&if unpacks { format!("*{inner}") } else { inner });
                        parts.push(format!("*args: {ty}"));
                    }
                },
                _ => {
                    let ty = self.quotes.quote(&self.rewrite_or_leaf(arg));
                    parts.push(format!("{}: {ty}", names[i]));
                }
            }
        }
        // markers at the very end (slash/star at args.len)
        let after_last = args.len();
        if Some(after_last) == slash {
            parts.push("/".to_owned());
        }
        if Some(after_last) == star && !star_emitted {
            parts.push("*".to_owned());
        }
        parts.extend(trailing_kwargs);
        parts.join(", ")
    }

    /// whether the star unpacking `operand` is written as a star, see [`Self::unpack`]
    fn keeps_star(&self, operand: Option<&Expr>) -> bool {
        self.min_version >= PythonVersion::PY311
            && (self.min_version >= ITERABLE_TYPE_ALIASES
                || !operand.is_some_and(|operand| {
                    self.types.is_some_and(|types| types.is_type_alias(operand))
                }))
    }

    /// how an unpacked element of a tuple type is spelled for the target. the
    /// star form is PEP 646, python 3.11; below that it is a *syntax* error
    /// rather than something the `__future__` import could defer, so a tuple
    /// type has to say `Unpack[...]` instead
    ///
    /// `operand` is the type the element unpacks, where the source names one.
    /// python carries out a star by iterating its operand, which a type alias
    /// cannot be until 3.14, so a starred alias says `Unpack[...]` until then
    fn unpack(&mut self, inner: &str, operand: Option<&Expr>) -> String {
        if self.keeps_star(operand) {
            format!("*{inner}")
        } else {
            self.needs_unpack_import = true;
            format!("{}[{inner}]", self.written.imported("typing", "Unpack"))
        }
    }

    /// the type a tuple type (`(int, str)`) is: `tuple[int, str]`, and
    /// `tuple[()]`, the only python form for the empty tuple type, for `()`
    ///
    /// an element may also be written as a parameter is. `*: T` and a bare
    /// unpack `*A` share one AST shape, so which one a `Starred` element is
    /// comes from the tuple: only the parameter-shape parser produces `*: T`
    fn tuple_type(&mut self, tuple: &ExprTuple) -> String {
        let name = self.written.builtin("tuple");
        let parameter_shape = tuple.has_parameter_shape();
        let mut elements: Vec<String> = Vec::new();
        // where each run of one type stands among them
        let mut runs: Vec<usize> = Vec::new();
        for element in &tuple.elts {
            let any_number_of = match element {
                // a `**` catch-all has no tuple equivalent, and is dropped
                Expr::Named(named) if is_doubly_starred(&named.target) => continue,
                Expr::Starred(starred) if starred.value.is_starred_expr() => continue,
                // `*: *Args` and a bare `*Args` name the whole run of elements
                Expr::Named(named)
                    if is_unpacked_variadic(element)
                        && let Expr::Starred(unpacked) = named.value.as_ref() =>
                {
                    let inner = self.rewrite_or_leaf(&unpacked.value);
                    elements.push(self.unpack(&inner, Some(&unpacked.value)));
                    continue;
                }
                Expr::Starred(starred) if !parameter_shape => {
                    let inner = self.rewrite_or_leaf(&starred.value);
                    elements.push(self.unpack(&inner, Some(&starred.value)));
                    continue;
                }
                // `*: T` and `*name: T`
                Expr::Named(named) if named.target.is_starred_expr() => &named.value,
                Expr::Starred(starred) => &starred.value,
                // the name of a `name: T` field is dropped
                Expr::Named(named) => {
                    elements.push(self.rewrite_or_leaf(&named.value));
                    continue;
                }
                element => {
                    elements.push(self.rewrite_or_leaf(element));
                    continue;
                }
            };
            let run = format!("{name}[{}, ...]", self.rewrite_or_leaf(any_number_of));
            runs.push(elements.len());
            elements.push(run);
        }
        match (elements.as_slice(), runs.as_slice()) {
            ([], _) => format!("{name}[()]"),
            // a tuple of one run alone is that run
            ([run], [_]) => run.clone(),
            _ => {
                for run in runs {
                    elements[run] = self.unpack(&elements[run], None);
                }
                format!("{name}[{}]", elements.join(", "))
            }
        }
    }

    /// the arguments of a subscript as written, each lowered where it needs to be, or `None`
    /// where none does
    fn type_arguments(&mut self, subscript: &ExprSubscript) -> Option<String> {
        let arguments = match subscript.slice.as_ref() {
            Expr::Tuple(arguments) if !arguments.parenthesized => arguments.elts.as_slice(),
            // `X[()]` is no arguments at all to python, which is what it means for `tuple[()]`
            // and for a parameter that takes a run of them, and anywhere else it is one
            // argument, the empty tuple
            Expr::Tuple(empty) if empty.elts.is_empty() => {
                if !self.parameter_lists(subscript).is_empty() {
                    return Some(self.parameter_spec_list(empty));
                }
                return self
                    .types
                    .is_some_and(|types| types.empty_slice_is_the_empty_tuple(&subscript.value))
                    .then(|| self.tuple_type(empty));
            }
            argument => std::slice::from_ref(argument),
        };
        if self
            .types
            .is_some_and(|types| types.unspecified_parameter_list(subscript).is_some())
        {
            return Some("...".to_owned());
        }
        let parameter_lists = self.parameter_lists(subscript);
        let lowered: Vec<Option<String>> = arguments
            .iter()
            .enumerate()
            .map(
                |(index, argument)| match parameter_list_in(argument, &parameter_lists) {
                    Some(parameters) => Some(self.parameter_spec_list(parameters)),
                    None => self.type_argument(subscript, index, argument),
                },
            )
            .collect();
        if lowered.iter().all(Option::is_none) {
            return None;
        }
        let written: Vec<String> = lowered
            .into_iter()
            .zip(arguments)
            .enumerate()
            .map(|(index, (lowered, argument))| match lowered {
                Some(text) => text,
                None if self.is_metadata(subscript, index) => self.renamed_source(argument.range()),
                None => self.lower_leaf(argument),
            })
            .collect();
        Some(written.join(", "))
    }

    /// see [`TypeInfo::parameter_list_arguments`]
    fn parameter_lists<'a>(&self, subscript: &'a ExprSubscript) -> Vec<&'a ExprTuple> {
        self.types
            .map(|types| types.parameter_list_arguments(subscript))
            .unwrap_or_default()
    }

    /// a parameter list given to a `ParamSpec`, `(int, name: str)`, as the list python gives it,
    /// `[int, Any]`
    fn parameter_spec_list(&mut self, parameters: &ExprTuple) -> String {
        let mut listed = Vec::with_capacity(parameters.elts.len());
        for parameter in parameters.elts.iter().filter_map(listed_parameter) {
            listed.push(match parameter {
                ListedParameter::Type(ty) => self.rewrite_or_leaf(ty),
                ListedParameter::Any => {
                    self.extra_imports
                        .push(self.written.import_from("typing", &["Any"]));
                    self.written.imported("typing", "Any")
                }
            });
        }
        format!("[{}]", listed.join(", "))
    }

    /// whether the argument at `index` of `subscript` is metadata of an `Annotated`, which is a
    /// value
    fn is_metadata(&self, subscript: &ExprSubscript, index: usize) -> bool {
        index > 0
            && self.types.is_some_and(|types| {
                self.agreed(types.subscript_reading(&subscript.value))
                    == Some(Some(SpecialFormType::Annotated))
            })
    }

    /// the reading the paths that reach a read agree on, keeping why they do not where they
    /// don't
    fn agreed<T>(&self, reading: Reading<T>) -> Option<T> {
        match reading {
            Reading::Agreed(reading) => Some(reading),
            Reading::Conflict(conflict) => {
                self.conflicts.borrow_mut().push(conflict);
                None
            }
        }
    }

    /// why the reads the paths that reach them read differently have no spelling right on every
    /// path, one each
    fn take_conflicts(&mut self) -> Vec<String> {
        self.conflicts.take()
    }

    /// the argument at `index` of `subscript`, where it needs to be lowered
    fn type_argument(
        &mut self,
        subscript: &ExprSubscript,
        index: usize,
        argument: &Expr,
    ) -> Option<String> {
        // `Annotated[T, meta…]` — only the first argument is a type. the rest is arbitrary
        // metadata, and only the types written in it are lowered
        if self.is_metadata(subscript, index) {
            let metadata = self.value(argument);
            return (metadata != self.renamed_source(argument.range())).then_some(metadata);
        }
        self.rewrite(argument)
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "shape ownership stays at call site for clarity"
    )]
    fn class_name_for(&mut self, shape: ProtocolShape) -> String {
        if let Some(name) = self.protocol_shapes.get(&shape) {
            return name.clone();
        }
        let name = self.written.synthesized_class("_Callable_", &shape);
        self.protocol_shapes.insert(shape.clone(), name.clone());
        let _ = writeln!(
            self.protocol_class_defs,
            "class {name}({protocol}):\n    def __call__{type_params}({params}) -> {ret}: ...\n",
            protocol = self.protocol_base.name(self.written),
            type_params = shape.type_params,
            params = shape.params,
            ret = shape.returns,
        );
        name
    }

    fn rewrite(&mut self, expr: &Expr) -> Option<String> {
        // a symbolic-fold-claimed sub-expression is opaque: the fold emits its
        // own edit over this exact range, so re-rendering here (and clobbering
        // it with a wider edit) must not happen. a wider edit this lowerer makes
        // anyway still writes it as the fold, through `lower_leaf`
        if self.claimed_ranges.contains(&expr.range()) {
            return None;
        }
        if let Some(name) = self.substitution_for(expr.range()) {
            return Some(name.to_owned());
        }
        // a name standing for a specialization the program may read back, which the class it
        // evaluates to says less than: `chk[O]` for a `class O[T = int]` is `chk[O[int]]`
        if self.evaluated
            && let Some(spelling) = self
                .types
                .and_then(|types| types.bare_type_argument_spelling(expr, self.min_version))
        {
            return Some(self.written.spelled(&spelling));
        }
        // `X[*]` is `Top[X[Any]]`, around whatever the subscript itself is written as
        if self.writing_top_star != Some(expr.range())
            && super::top_star::top_star_markers(expr).is_some()
        {
            self.needs_top_import = true;
            let outer = self.writing_top_star.replace(expr.range());
            let inner = self.rewrite(expr).unwrap_or_else(|| self.lower_leaf(expr));
            self.writing_top_star = outer;
            return Some(format!(
                "{}[{inner}]",
                self.written.imported("ty_extensions", "Top")
            ));
        }
        match expr {
            // basedpython ParamSpec/Concatenate: `(**P) -> R` is `Callable[P, R]`
            // and `(T1, …, **P) -> R` is `Callable[Concatenate[T1, …, P], R]`
            Expr::CallableType(ct)
                if ct.type_params().is_none() && self.paramspec_tail(ct).is_some() =>
            {
                self.needs_import = true;
                let (prefix, paramspec) = self.paramspec_tail(ct)?;
                let ret_str = self.render_return(ct);
                let ps = self.rewrite_or_leaf(paramspec);
                // an implicit receiver is the callable's leading positional
                // parameter, so it joins the `Concatenate` prefix
                let mut prefix_str: Vec<String> = ct
                    .receiver
                    .iter()
                    .map(|receiver| self.rewrite_or_leaf(receiver))
                    .collect();
                prefix_str.extend(prefix.iter().map(|a| self.rewrite_or_leaf(a)));
                let callable = self.written.imported("typing", "Callable");
                if prefix_str.is_empty() {
                    Some(format!("{callable}[{ps}, {ret_str}]"))
                } else {
                    self.needs_concatenate_import = true;
                    Some(format!(
                        "{callable}[{}[{}, {ps}], {ret_str}]",
                        self.written.imported("typing", "Concatenate"),
                        prefix_str.join(", ")
                    ))
                }
            }
            Expr::CallableType(ct) if is_hoisted(ct, self.types) => {
                self.needs_protocol_import = true;
                // the class lands at module scope
                let (flat_unions, hoists) = (self.flat_unions, self.hoists);
                (self.flat_unions, self.hoists) = (true, true);
                let implicit_receiver = ct.receiver.as_ref().map(|receiver| {
                    let rendered = self.rewrite_or_leaf(receiver);
                    format!(
                        "{}: {}",
                        receiver_parameter_name(ct),
                        self.quotes.quote(&rendered)
                    )
                });
                let type_params = self.render_native_type_params(ct);
                let params = self.render_protocol_params(ct, false, "self", implicit_receiver);
                let returns = self.quotes.quote(&self.render_return(ct));
                (self.flat_unions, self.hoists) = (flat_unions, hoists);
                let shape = ProtocolShape {
                    type_params,
                    params,
                    returns,
                };
                Some(self.class_name_for(shape))
            }
            // `(...) -> R` — a single bare ellipsis parameter list is python's
            // "any arguments" callable: `Callable[..., R]`, not the
            // single-`...`-argument `Callable[[...], R]`
            // a receiver in front of a gradual parameter list is absorbed by it:
            // `Callable[..., R]` already accepts the receiver-first call, and
            // `Concatenate[T, ...]` is not spellable on every supported version
            Expr::CallableType(ct) if matches!(&*ct.args, [Expr::EllipsisLiteral(_)]) => {
                self.needs_import = true;
                let ret_str = self.render_return(ct);
                Some(format!(
                    "{}[..., {ret_str}]",
                    self.written.imported("typing", "Callable")
                ))
            }

            Expr::CallableType(ct) => {
                self.needs_import = true;
                let mut rendered: Vec<String> = ct
                    .receiver
                    .iter()
                    .map(|receiver| self.rewrite_or_leaf(receiver))
                    .collect();
                rendered.extend(ct.args.iter().map(|a| self.rewrite_or_leaf(a)));
                let args_str = rendered.join(", ");
                let ret_str = self.render_return(ct);
                Some(format!(
                    "{}[[{args_str}], {ret_str}]",
                    self.written.imported("typing", "Callable")
                ))
            }

            // intersection: `A & B`, `A and B`, `A & B and C` → `Intersection[…]`.
            // `&` and `and` flatten into one chain; each arm recurses so nested
            // callable arrows / typeof / leaves inside it are lowered too
            _ if is_intersection_node(expr) => {
                self.needs_intersection_import = true;
                let mut parts: Vec<Expr> = Vec::new();
                collect_intersect(expr, &mut parts);
                let rendered: Vec<String> = parts.iter().map(|p| self.rewrite_or_leaf(p)).collect();
                Some(format!(
                    "{}[{}]",
                    self.written.imported("ty_extensions", "Intersection"),
                    rendered.join(", ")
                ))
            }
            // keyword union: `A or B` → `A | B`. `|` and `or` flatten into one
            // chain so the rendered output carries no redundant parentheses
            Expr::BoolOp(_) => {
                let mut parts: Vec<Expr> = Vec::new();
                collect_union(expr, &mut parts);
                let rendered: Vec<String> = parts.iter().map(|p| self.rewrite_or_leaf(p)).collect();
                Some(self.spell_union(&rendered))
            }

            // a union written with the operator is kept as written, unless the runtime
            // evaluates it on a target without the operator, or its arms are to be written flat
            Expr::BinOp(b)
                if b.op == Operator::BitOr
                    && (self.flat_unions || self.evaluated && !self.union_operator_runs)
                    && !super::literal_types::is_one_literal_type(expr, self.float_literals) =>
            {
                let mut parts: Vec<Expr> = Vec::new();
                collect_union(expr, &mut parts);
                let rendered: Vec<String> = parts.iter().map(|p| self.rewrite_or_leaf(p)).collect();
                Some(self.spell_union(&rendered))
            }

            // a narrowing predicate written as a type. see `lower_leaf`
            _ if let Some((_, target)) = narrowing_predicate(expr) => {
                let rewritten = self.rewrite(target);
                if rewritten.is_none() && !self.writing_markers {
                    return None;
                }
                self.needs_type_is_import = true;
                let target = rewritten.unwrap_or_else(|| self.lower_leaf(target));
                Some(format!(
                    "{}[{target}]",
                    self.written.imported("typing", "TypeIs")
                ))
            }

            // `not T` → `Not[T]`
            Expr::UnaryOp(u) if matches!(u.op, UnaryOp::Not) => {
                self.needs_not_import = true;
                let inner = self.rewrite_or_leaf(&u.operand);
                Some(format!(
                    "{}[{inner}]",
                    self.written.imported("ty_extensions", "Not")
                ))
            }

            // `T?` → `T | None` (and nested `T??` → `Optional[T | None]`), so the
            // optional composes when it sits inside a callable-arrow arg/return
            Expr::UnaryOp(u) if matches!(u.op, UnaryOp::Optional) => {
                let mut depth: usize = 1;
                let mut inner: &Expr = u.operand.as_ref();
                while let Expr::UnaryOp(u2) = inner {
                    if u2.op != UnaryOp::Optional {
                        break;
                    }
                    depth += 1;
                    inner = u2.operand.as_ref();
                }
                let inner_str = self.rewrite_or_leaf(inner);
                if depth >= 2 {
                    self.needs_optional_runtime = true;
                }
                let union = self.spell_union(&[inner_str, "None".to_owned()]);
                Some(format!(
                    "{}{union}{}",
                    "Optional[".repeat(depth - 1),
                    "]".repeat(depth - 1)
                ))
            }

            Expr::BinOp(b) => {
                let l = self.rewrite(&b.left);
                let r = self.rewrite(&b.right);
                if l.is_some() || r.is_some() {
                    let op = b.op.as_str();
                    let ls = l.unwrap_or_else(|| self.lower_leaf(&b.left));
                    let rs = r.unwrap_or_else(|| self.lower_leaf(&b.right));
                    Some(format!("{ls} {op} {rs}"))
                } else {
                    None
                }
            }

            // a decorated type `@meta T` → `Annotated[T, meta]`. A chain of them
            // collapses into one `Annotated`, whose metadata reads in the order
            // the decorators apply — bottom-up, as on a decorated `def`, so
            // `@a @b int` is `Annotated[int, b, a]`. Each decorator is a value
            // expression, and only the types written in it are lowered
            Expr::Subscript(s) if s.is_type_decoration => {
                self.needs_annotated_import = true;
                let mut metadata = vec![self.value(&s.value)];
                let mut inner: &Expr = s.slice.as_ref();
                while let Expr::Subscript(nested) = inner
                    && nested.is_type_decoration
                {
                    metadata.push(self.value(&nested.value));
                    inner = nested.slice.as_ref();
                }
                metadata.reverse();
                let inner = self.rewrite_or_leaf(inner);
                Some(format!(
                    "{}[{inner}, {}]",
                    self.written.imported("typing", "Annotated"),
                    metadata.join(", ")
                ))
            }

            // `typeof X` → `TypeOf[X]` (parser tags such subscripts with `is_typeof`)
            Expr::Subscript(s) if s.is_typeof => {
                self.needs_typeof_import = true;
                let inner = self.value(&s.slice);
                Some(format!(
                    "{}[{inner}]",
                    self.written.imported("ty_extensions", "TypeOf")
                ))
            }

            Expr::Subscript(_)
                if self.telling_variance
                    && let Some((variance, inner)) = use_site_variance_marker(expr)
                    && variance != UseSiteVariance::InOut =>
            {
                let inner = self.rewrite_or_leaf(inner);
                Some(self.written.spelled(&RuntimeSpelling::projected(
                    RuntimeSpelling::text(inner),
                    variance,
                )))
            }

            // see `lower_leaf`
            Expr::Subscript(_) if let Some(inner) = keyword_marker_inner(expr) => {
                match self.rewrite(inner) {
                    None if self.writing_markers => Some(self.lower_leaf(inner)),
                    rewritten => rewritten,
                }
            }

            Expr::Subscript(s)
                if let Some(pieces) = self
                    .types
                    .and_then(|types| kw_subscript::lowered(s, types, self.min_version)) =>
            {
                let parameter_lists = self.parameter_lists(s);
                let unspecified = self
                    .types
                    .and_then(|types| types.unspecified_parameter_list(s))
                    .map(Ranged::range);
                let mut text = self.rewrite_or_leaf(&s.value);
                for piece in pieces {
                    match piece {
                        kw_subscript::Piece::Text(written) | kw_subscript::Piece::Type(written) => {
                            text.push_str(&written);
                        }
                        kw_subscript::Piece::Value(value)
                            if let Some(parameters) =
                                parameter_list_in(value, &parameter_lists) =>
                        {
                            text.push_str(&self.parameter_spec_list(parameters));
                        }
                        kw_subscript::Piece::Value(value) if unspecified == Some(value.range()) => {
                            text.push_str("...");
                        }
                        kw_subscript::Piece::Value(value) => {
                            text.push_str(&self.rewrite_or_leaf(value));
                        }
                        kw_subscript::Piece::Helper(helper) => {
                            self.helpers.push(helper);
                            text.push_str(helper.name());
                        }
                    }
                }
                Some(text)
            }

            // `Callable[(int, name: str), R]` writes the parameter list as a tuple, which is
            // python's list
            Expr::Subscript(s)
                if let Some((parameters, returns)) = self
                    .types
                    .and_then(|types| callable_tuple_parameters(types, s)) =>
            {
                let parameters: Vec<String> = parameters
                    .elts
                    .iter()
                    .filter_map(callable_parameter_type)
                    .map(|ty| self.rewrite_or_leaf(ty))
                    .collect();
                let returns = self.rewrite_or_leaf(returns);
                let callable = self.sweep_substitutions(s.value.range());
                Some(format!(
                    "{callable}[[{}], {returns}]",
                    parameters.join(", ")
                ))
            }

            Expr::Subscript(s) => {
                let slice_rewrite = self.type_arguments(s);
                // an evaluated subscript has to survive being run. an annotation stays a type
                // expression for whoever reads it, and is quoted instead
                if self.evaluated
                    && !s.slice.is_slice_expr()
                    && self.types.is_some_and(|types| {
                        types.class_subscript_is_unattested(&s.value, self.min_version)
                    })
                {
                    self.needs_class_subscript_runtime = true;
                    let slice = slice_rewrite.unwrap_or_else(|| self.lower_leaf(&s.slice));
                    let value = self.sweep_substitutions(s.value.range());
                    return Some(format!("_by_subscript({value}, {slice})"));
                }
                // read as a type, this is the specialization, whatever the class would answer
                // the subscript with
                if self.evaluated
                    && !s.slice.is_slice_expr()
                    && self.types.is_some_and(|types| {
                        types.subscript_specializes(&s.value)
                            && types.subscript_calls_the_class(&s.value)
                    })
                {
                    self.needs_specialization_runtime = true;
                    let slice = slice_rewrite.unwrap_or_else(|| self.lower_leaf(&s.slice));
                    let value = self.sweep_substitutions(s.value.range());
                    return Some(format!(
                        "{}({value}, {slice})",
                        self.written.helper(crate::runtime::SPECIALIZATION)
                    ));
                }
                let slice = slice_rewrite?;
                let value = self.sweep_substitutions(s.value.range());
                Some(format!("{value}[{slice}]"))
            }

            // list literal inside a subscript slice (e.g. `Callable[[A, B], R]`'s
            // parameter list). recurse into elts so intersections / nested
            // callable arrows inside the list are lowered by the same wide edit
            // the outer Subscript emits — otherwise intersection.rs's narrow
            // edits would be dropped by ast_driver's first-wins overlap rule
            Expr::List(l) => {
                let rewrites: Vec<Option<String>> =
                    l.elts.iter().map(|e| self.rewrite(e)).collect();
                if rewrites.iter().any(std::option::Option::is_some) {
                    let parts: Vec<String> = rewrites
                        .into_iter()
                        .zip(l.elts.iter())
                        .map(|(r, e)| r.unwrap_or_else(|| self.lower_leaf(e)))
                        .collect();
                    Some(format!("[{}]", parts.join(", ")))
                } else {
                    None
                }
            }

            // an anonymous named tuple is owned by `anon_named_tuple`, whose class is a
            // substitution
            Expr::Tuple(t) if is_tuple_type(t) => Some(self.tuple_type(t)),

            // an unpacked argument of a generic, `Pack[int, *(str, bool)]`. the `*` of `list[*]`
            // unpacks nothing
            Expr::Starred(starred) if !is_top_star_marker(expr) => {
                let inner = self.rewrite(&starred.value);
                if inner.is_none() && self.keeps_star(Some(&starred.value)) {
                    return None;
                }
                let inner = inner.unwrap_or_else(|| self.lower_leaf(&starred.value));
                Some(self.unpack(&inner, Some(&starred.value)))
            }

            Expr::Starred(_) => None,

            // a type that holds no other: a name, a literal, or a template, a named tuple, an
            // inline protocol or a dict literal type, which a substitution stands for. what else
            // is written here is a value. a form that does hold a type is given an arm, rather
            // than left to be copied from the source
            Expr::Name(_)
            | Expr::Attribute(_)
            | Expr::StringLiteral(_)
            | Expr::BytesLiteral(_)
            | Expr::NumberLiteral(_)
            | Expr::BooleanLiteral(_)
            | Expr::NoneLiteral(_)
            | Expr::EllipsisLiteral(_)
            | Expr::UnaryOp(_)
            | Expr::FString(_)
            | Expr::TString(_)
            | Expr::Tuple(_)
            | Expr::ProtocolType(_)
            | Expr::ProtocolMethod(_)
            | Expr::Dict(_)
            | Expr::Named(_)
            | Expr::Lambda(_)
            | Expr::If(_)
            | Expr::Set(_)
            | Expr::ListComp(_)
            | Expr::SetComp(_)
            | Expr::DictComp(_)
            | Expr::Generator(_)
            | Expr::Await(_)
            | Expr::Yield(_)
            | Expr::YieldFrom(_)
            | Expr::Compare(_)
            | Expr::PredicateElse(_)
            | Expr::Call(_)
            | Expr::Slice(_)
            | Expr::IpyEscapeCommand(_)
            | Expr::Statement(_) => None,
        }
    }
}

/// The synthesized name of a receiver parameter in a protocol `__call__`. The
/// receiver is unnamed in the surface syntax, so any name works — but a callable
/// may itself declare a parameter called `_receiver`, and two parameters of the
/// same name is a `SyntaxError` in the emitted class rather than a parse error
/// the final verification would catch. Widen until it is free.
fn receiver_parameter_name(ct: &ExprCallableType) -> String {
    let mut name = "_receiver".to_owned();
    while declared_parameter_names(ct).any(|declared| declared == name) {
        name.push('_');
    }
    name
}

/// The parameter names a callable's arguments spell, in any of the named forms
/// (`name: T`, `*args: T`, `**kwargs: T`)
fn declared_parameter_names(ct: &ExprCallableType) -> impl Iterator<Item = &str> {
    ct.args.iter().filter_map(|arg| {
        let Expr::Named(named) = arg else {
            return None;
        };
        let target = match named.target.as_ref() {
            Expr::Starred(starred) => match starred.value.as_ref() {
                Expr::Starred(inner) => inner.value.as_ref(),
                value => value,
            },
            target => target,
        };
        target.as_name_expr().map(|name| name.id.as_str())
    })
}

/// whether `target` names a `**` catch-all
fn is_doubly_starred(target: &Expr) -> bool {
    matches!(target, Expr::Starred(starred) if starred.value.is_starred_expr())
}

/// Fully lower a single type expression to text — the complete lowering
/// (`&` / `and` / `or` / `not`, callable arrows, typeof, subscripts, and the
/// per-leaf rewrites). For a caller that re-emits a lowered type into
/// synthesized output whose wide edit subsumes the in-place type-aware edits —
/// `generics`' `TypeAliasType("X", …)` / `TypeVar(bound=…)` polyfills replace
/// the whole statement, so they must splice the lowered payload themselves
/// rather than rely on `callable`/leaf passes editing in place.
///
/// Returns `Some(text)` if anything lowered, else `None` (use the original
/// source). The imports the result needs (`Intersection`, `Callable`, …) and
/// any synthesized `Protocol` class are emitted by the `callable` pass's own
/// visit of the same expression — keyed by the same shape hash, so a callable
/// arrow here resolves to the same hoisted class name — and so are not returned.
///
/// `substitutions` are ranges another transform has already lowered — a symbolic
/// fold (`T.a` → `int`), a typevar rename (`T` → `_T`). They are honoured on every
/// rendering path, which is what lets one wide edit carry rewrites it subsumes.
///
/// `copied` are the edits of passes whose lowering is written here, for the values in `expr` this
/// copies.
///
/// `root` says where the text is written, which decides how a union in it is spelled
#[expect(clippy::too_many_arguments)]
pub(crate) fn lower_type_expr_full(
    source: &str,
    written: WrittenNames,
    quotes: &WrittenQuotes,
    types: &dyn TypeInfo,
    expr: &Expr,
    substitutions: &[(TextRange, String)],
    copied: &[(TextRange, String)],
    config: &Config,
    root: RootKind,
) -> Option<String> {
    let mut inner = CallableSyntax::new(source, written, quotes, config).with_types(types);
    inner.set_root(root);
    inner.copied = copied.to_vec();
    for (range, name) in substitutions {
        inner.add_substitution(*range, name.clone());
    }
    let lowered = inner.lower_type_expr(expr);
    (lowered != inner.src(expr.range())).then_some(lowered)
}

/// `(prefix, paramspec_name)` if the last arrow parameter of `ct` is a bare `**P` naming an
/// actual parameter pack — the `ParamSpec` (empty prefix) or `Concatenate` form. A `**X` naming
/// anything else unpacks into an explicit parameter list instead, so it is left to the
/// `Protocol.__call__` synthesis
fn paramspec_tail<'ct>(
    ct: &'ct ExprCallableType,
    types: Option<&dyn TypeInfo>,
) -> Option<(&'ct [Expr], &'ct Expr)> {
    ct.parameter_pack_tail().filter(|(_, pack)| {
        types.and_then(|types| types.unpacked_kwargs(pack).agreed())
            == Some(Some(UnpackedKwargsLowering::ParameterPack))
    })
}

/// whether `ct` is written as a protocol class of its own, which is hoisted to module scope with
/// its annotations written as strings
pub(crate) fn is_hoisted(ct: &ExprCallableType, types: Option<&dyn TypeInfo>) -> bool {
    // a generic callable type is generic over its own list, which only a protocol's `__call__`
    // can be
    ct.type_params().is_some() || ct.needs_a_protocol() && paramspec_tail(ct, types).is_none()
}

/// `range`'s source with every one of `substitutions` inside it applied
pub(crate) fn sweep_substitutions(
    source: &str,
    range: TextRange,
    substitutions: &[(TextRange, String)],
) -> String {
    let mut subs: Vec<(TextRange, &str)> = substitutions
        .iter()
        .filter(|(candidate, _)| range.contains_range(*candidate))
        .map(|(candidate, name)| (*candidate, name.as_str()))
        .collect();
    // an insertion at an offset goes ahead of a replacement starting there
    subs.sort_by_key(|(candidate, _)| (candidate.start(), candidate.end()));

    let mut out = String::new();
    let mut cursor = range.start();
    for (sub_range, name) in subs {
        // an outer substitution swallows any nested one; the cursor has
        // already passed those
        if sub_range.start() < cursor {
            continue;
        }
        out.push_str(&source[usize::from(cursor)..usize::from(sub_range.start())]);
        out.push_str(name);
        cursor = sub_range.end();
    }
    out.push_str(&source[usize::from(cursor)..usize::from(range.end())]);
    out
}

/// the type a use-site variance keyword or a type modifier marks, when `expr` is one
fn keyword_marker_inner(expr: &Expr) -> Option<&Expr> {
    use_site_variance_marker(expr)
        .map(|(_, inner)| inner)
        .or_else(|| type_modifier_marker(expr).map(|(_, inner)| inner))
}

/// whether `expr`, written in a type, is a value whatever it holds
fn is_value(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Attribute(_)
            | Expr::Await(_)
            | Expr::Call(_)
            | Expr::DictComp(_)
            | Expr::Generator(_)
            | Expr::If(_)
            | Expr::Lambda(_)
            | Expr::ListComp(_)
            | Expr::Set(_)
            | Expr::SetComp(_)
            | Expr::Yield(_)
            | Expr::YieldFrom(_)
    )
}

/// whether `expr` holds a use-site variance keyword or a type modifier anywhere
fn contains_keyword_marker(expr: &Expr) -> bool {
    any_over_expr(expr, |node| keyword_marker_inner(node).is_some())
}

/// whether `expr`, a type, holds a narrowing predicate anywhere
fn contains_predicate(expr: &Expr) -> bool {
    any_over_expr(expr, |node| narrowing_predicate(node).is_some())
}

/// if `expr` is `Subscript(Name("__let__"|"__classvar__"|"__final__"), slice)`,
/// returns the slice
fn synthetic_let_slice(expr: &Expr) -> Option<&Expr> {
    if let Expr::Subscript(s) = expr {
        if let Expr::Name(n) = s.value.as_ref() {
            if is_let_marker_id(n.id.as_str())
                || is_final_marker_id(n.id.as_str())
                || is_classvar_marker_id(n.id.as_str())
            {
                return Some(s.slice.as_ref());
            }
        }
    }
    None
}

impl TypeExprVisitor for CallableSyntax<'_> {
    fn reading_conflict(&mut self, conflict: String) {
        self.conflicts.get_mut().push(conflict);
    }

    fn visit(&mut self, expr: &Expr, pos: TypePos) -> Recurse {
        // the type a name stands for is a question for what reads it as a type argument or
        // through an alias. a base or a bound that is a name is the thing itself
        if pos == TypePos::Root
            && !self.telling_variance
            && matches!(expr, Expr::Name(_) | Expr::Attribute(_))
        {
            return Recurse::Stop;
        }
        // `__let__[T]` / `__classvar__[T]` are modifier markers wrapping a
        // type expression. `modifiers` owns the outer wrapper; we only want
        // to rewrite the inner T. tell the walker to descend so it visits T
        // at the next level
        if synthetic_let_slice(expr).is_some() {
            return Recurse::Descend;
        }
        // a bare top-level optional (`int?`, `int??`) is owned by
        // `optional_type`, which emits narrow edits (a zero-width `Optional[`
        // insertion for nested layers). our whole-range rewrite would collide
        // with that insertion at the shared start offset. descend instead so a
        // callable nested inside the operand is still lowered, while the `?`
        // layers stay with their dedicated pass. (an optional *inside* a
        // callable arg/return is handled by `rewrite`'s recursion, where the
        // callable's wider edit cleanly subsumes the optional's narrow ones.)
        if matches!(expr, Expr::UnaryOp(u) if u.op == UnaryOp::Optional) {
            return Recurse::Descend;
        }
        // an unpacked type keeps its star, `*args: *(int, str)`, which `unpack` lowers on its own
        if matches!(expr, Expr::Starred(_)) {
            return Recurse::Descend;
        }
        // a `typeof` the fold rewrites in the syntax tree is re-emitted from there, and
        // an edit of our own at the same node would be a second lowering of it that
        // nothing emits
        if let Expr::Subscript(s) = expr
            && s.is_typeof
            && self
                .owned_typeof
                .is_some_and(|owned| !owned.contains(&s.range))
        {
            return Recurse::Stop;
        }
        // a type another lowering replaces whole — a fold, a synthesized type's class — is
        // that lowering's own edit, which a wider edit of ours writes where it covers it
        if self.substitution_for(expr.range()).is_some() {
            return Recurse::Stop;
        }
        // the empty slice `X[()]`, where it is an argument at all, is written by the tuple type
        // lowering
        if let Expr::Subscript(s) = expr
            && !s.is_typeof
            && !s.is_type_decoration
            && matches!(s.slice.as_ref(), Expr::Tuple(t) if t.parenthesized && t.elts.is_empty())
        {
            return Recurse::Stop;
        }
        // a generic's type arguments are lowered one by one, each where it stands, so a
        // pass that writes one of them whole, a forward reference quoted where python reads
        // it lazily, wraps that argument's lowering rather than landing inside a rewrite of
        // the whole subscript. a `typeof` and a decorated type are syntax of their own
        if let Expr::Subscript(s) = expr
            && !s.is_typeof
            && !s.is_type_decoration
        {
            return Recurse::Descend;
        }
        // `rewrite` is the single type-expression lowerer — it owns every
        // structural type-form (callable arrows, `&` / `and`, `or`, `not`,
        // `typeof`, subscripts) and composes leaves through `lower_leaf`. it
        // produces one replacement for the whole expression; emit and stop
        if let Some(rewrite) = self.rewrite(expr) {
            self.edits.push(Fix::safe_edit(Edit::range_replacement(
                rewrite,
                expr.range(),
            )));
        }
        Recurse::Stop
    }

    fn enter_root(&mut self, kind: RootKind) {
        self.set_root(kind);
    }
}

pub(crate) struct CallableSyntaxPass<'src> {
    source: &'src str,
    written: WrittenNames<'src>,
    quotes: &'src WrittenQuotes,
    config: Config,
}

impl<'src> CallableSyntaxPass<'src> {
    pub(crate) fn new(
        source: &'src str,
        written: WrittenNames<'src>,
        quotes: &'src WrittenQuotes,
        config: Config,
    ) -> Self {
        Self {
            source,
            written,
            quotes,
            config,
        }
    }
}

/// The source of every callable type's `raises` clause, keyword and the space
/// before it included.
struct RaisesClauses<'src> {
    source: &'src str,
    ranges: Vec<TextRange>,
}

impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for RaisesClauses<'_> {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::CallableType(callable) = expr
            && let Some(spans) = callable_raises_clause_spans(self.source, callable)
        {
            self.ranges
                .push(TextRange::new(callable.returns.end(), spans.clause.end()));
        }
        ruff_python_ast::visitor::walk_expr(self, expr);
    }
}

impl TypeAwarePass for CallableSyntaxPass<'_> {
    fn lowering(&self) -> Option<Lowering> {
        Some(Lowering::Callable)
    }

    /// a type expression it replaces is printed by the shared lowerer, which writes every
    /// leaf inside it too, a synthesized type as the name of the class it hoists to, a
    /// union the runtime evaluates in the spelling the target can run, and an operation
    /// `symbolic_type_op` folded as the fold
    fn subsumes(&self) -> &'static [Lowering] {
        &[
            Lowering::Callable,
            Lowering::OptionalType,
            Lowering::LiteralType,
            Lowering::JustFloat,
            Lowering::DynamicKeyword,
            Lowering::FloatConst,
            Lowering::ProtocolType,
            Lowering::AnonNamedTuple,
            Lowering::TypedDictLiteral,
            Lowering::RuntimeUnion,
            Lowering::SymbolicTypeOp,
            Lowering::LiteralString,
            Lowering::TemplateType,
            Lowering::ClassSubscript,
            Lowering::RuntimeVariance,
            Lowering::Unpack,
            Lowering::TypeParameterName,
            Lowering::VisibilityRename,
            Lowering::KwSubscript,
            Lowering::TypeIs,
            Lowering::TupleLiteralType,
            Lowering::TopStar,
        ]
    }

    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        // owned copy so `inner`'s borrow doesn't pin `ctx` against the mutable
        // `required_imports` / `edits` uses below
        let claimed = ctx.claimed_type_op_ranges.clone();
        let structural_typeof = ctx.structural_typeof_ranges.clone();
        let mut inner = CallableSyntax::new(self.source, self.written, self.quotes, &self.config)
            .with_types(types)
            .with_claimed_ranges(&claimed)
            .with_owned_typeof(&structural_typeof);
        // a fold or a synthesized type inside a callable type this pass replaces is written as
        // the fold or the class; one it does not replace keeps its own edit
        for (range, rendered) in &ctx.type_substitutions {
            inner.add_substitution(*range, rendered.clone());
        }
        crate::transforms::type_expr_walker::walk_type_positions_skipping(
            stmts,
            Some(types),
            &ctx.claimed_type_op_ranges,
            &mut inner,
        );
        // includes the imports for per-leaf rewrites folded into our wide
        // replacements (e.g. a `float` arm lowered to `JustFloat` inside a
        // callable type) — the dedicated leaf passes' own import requests are
        // dropped along with their edits when our edit wins the overlap, so
        // they are re-requested here
        ctx.errors.append(&mut inner.take_conflicts());
        let (imports, helpers) = inner.take_requirements();
        ctx.required_imports.extend(imports);
        ctx.runtime.extend(helpers);
        // a callable type's `raises` clause has no python spelling, so its lowering leaves the
        // clause out. saying so with a deletion of its own is what lets another pass's edit
        // inside the clause — a keyword subscript in `raises Yield[Suppresses=E]` — be dropped
        // with it rather than reported as lost
        let mut clauses = RaisesClauses {
            source: self.source,
            ranges: Vec::new(),
        };
        for stmt in stmts {
            ruff_python_ast::visitor::Visitor::visit_stmt(&mut clauses, stmt);
        }
        ctx.text_edits.extend(
            clauses
                .ranges
                .into_iter()
                .map(|range| (range, String::new())),
        );
        let defs = inner.class_defs().to_owned();
        // inside an f-string the python keeps, a type this pass writes is written into a
        // replacement field of it, and the strings it holds are spelled for that field. the
        // checker refuses one no spelling there can hold, where it knows the type is written
        for fix in inner.edits {
            for edit in fix.edits() {
                let range = edit.range();
                let repl = edit.content().unwrap_or_default();
                let spelled = ctx.fstring_fields.respell(range, repl, |value, why| {
                    Err(format!(
                        "the {} `{value}` of the type `{repl}` cannot be written in an \
                        f-string replacement field on python {}: {why}",
                        value.kind(),
                        self.config.min_version
                    ))
                });
                match spelled {
                    Ok(spelled) => ctx.text_edits.push((range, spelled)),
                    Err(error) => ctx.errors.push(error),
                }
            }
        }
        if !defs.is_empty() {
            // preserve one trailing newline so the blank line between the
            // synthesized class defs and the rest of the file survives
            // (driver's required_imports loop appends one `\n` per entry)
            let trimmed = defs.trim_end_matches('\n');
            ctx.required_imports.push(format!("{trimmed}\n"));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{Config, transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        assert_eq!(
            transpile(input, &Config::test_default()).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    /// transpile for python 3.9, which has no `type.__or__`
    fn check_py39(input: &str, expected: &str) {
        let config = Config {
            min_version: crate::PythonVersion::PY39,
            ..Config::test_default()
        };
        assert_eq!(transpile(input, &config).unwrap(), expected);
    }

    /// a callable type returns a narrowing predicate as a `def` does: `TypeIs` where it names
    /// one of the callable's parameters, and the `bool` the callable returns where it names a
    /// place `TypeIs` has no spelling for. neither is a type test of its own
    #[test]
    fn a_predicate_a_callable_type_returns_is_its_return_type() {
        let out = transpile(
            indoc! {"
                def f(check: (first: object, second: object) -> (second is int)): ...
                def g(check: (object) -> (a is int)): ...
            "},
            &Config::test_default(),
        )
        .unwrap();
        for expected in [
            "from typing_extensions import TypeIs\n",
            "def __call__(self, first: \"object\", second: \"object\") -> \"TypeIs[int]\": ...",
            "def g(check: Callable[[object], bool]): ...",
        ] {
            assert!(out.contains(expected), "expected `{expected}` in:\n{out}");
        }
        assert!(!out.contains("isinstance"), "got:\n{out}");
    }

    /// a callable type's `raises` clause has no python spelling, and is erased with the
    /// rest of the arrow, whatever the clause itself names
    #[test]
    fn a_callable_types_raises_clause_is_erased() {
        let out = transpile(
            indoc! {"
                from collections.abc import Iterator
                from _basedpython_extensions import Yield
                def f(callback: (int) -> str raises ValueError): ...
                def g(callback: (int) -> str raises (ValueError | KeyError)): ...
                def h(callback: () -> Iterator[None] raises Yield[Suppresses=TypeError]): ...
                def i(callback: (a: int) -> str raises ValueError): ...
                def j() -> ((int) -> str raises ValueError): ...
            "},
            &Config::test_default(),
        )
        .unwrap();
        for expected in [
            "def f(callback: Callable[[int], str]): ...",
            "def g(callback: Callable[[int], str]): ...",
            "def h(callback: Callable[[], Iterator[None]]): ...",
            "def j() -> (Callable[[int], str]): ...",
        ] {
            assert!(out.contains(expected), "expected `{expected}` in:\n{out}");
        }
        assert!(!out.contains("raises"), "got:\n{out}");
    }

    /// a type written where the runtime evaluates it is spelled with `Union` below 3.10,
    /// at any depth, whether the union was written with `|`, `or` or `?`
    #[test]
    fn an_evaluated_union_is_spelled_out_below_310() {
        check_py39(
            indoc! {"
                Optionals = list[int?]
                Values = dict[str, int | None]
                Either = list[int or str]
                Pairs = list[(int, str | None)]
                Handlers = list[(int | None) -> str]
                class Items(list[int | str]): ...
            "},
            indoc! {"
                from __future__ import annotations
                from typing import Callable, Union
                Optionals = list[Union[int, None]]
                Values = dict[str, Union[int, None]]
                Either = list[Union[int, str]]
                Pairs = list[tuple[int, Union[str, None]]]
                Handlers = list[Callable[[Union[int, None]], str]]
                class Items(list[Union[int, str]]): ...
            "},
        );
    }

    /// a `cast` target and a type argument of a typing construct are evaluated by the
    /// call. a union at the top of a `cast` target is also a value the runtime-union
    /// lowering reads, and this pass writes it in its place
    #[test]
    fn a_cast_target_and_a_typevar_bound_are_spelled_out_below_310() {
        check_py39(
            indoc! {"
                from typing import TypeVar, cast
                Bound = TypeVar(\"Bound\", bound=int | str)
                def f(v: object):
                    return cast(int | str, v), cast(list[int?], v)
            "},
            indoc! {"
                from __future__ import annotations
                from typing import TypeVar, cast, Union
                Bound = TypeVar(\"Bound\", bound=Union[int, str])
                def f(v: object):
                    return cast(Union[int, str], v), cast(list[Union[int, None]], v)
            "},
        );
    }

    /// a bound, a default and an alias value are call arguments once polyfilled, so the
    /// union the author wrote with `|` is spelled out there too
    #[test]
    fn a_polyfilled_bound_default_and_alias_are_spelled_out_below_310() {
        check_py39(
            indoc! {"
                def f[T: int | str](x: T) -> T:
                    return x
                def g[T = int | None]():
                    pass
                type A = list[int?] | str
            "},
            indoc! {"
                from __future__ import annotations
                from typing import Union
                from typing_extensions import TypeVar, TypeAliasType
                _T = TypeVar(\"_T\", bound=Union[int, str])
                def f(x: _T) -> _T:
                    return x
                _T_1 = TypeVar(\"_T_1\", default=Union[int, None])
                def g():
                    pass
                A = TypeAliasType(\"A\", Union[list[Union[int, None]], str])
            "},
        );
    }

    /// an annotation is deferred, so a union the author wrote with `|` keeps its spelling.
    /// one this lowerer spells for a `?` or an `or` is written as the optional lowering
    /// writes a bare `T?`, which `get_type_hints` can evaluate
    #[test]
    fn an_annotation_keeps_a_written_operator_below_310() {
        check_py39(
            "def f(a: list[int?], b: int | str, c: int or str, d: (int | str) -> str) -> list[int] | None: ...\n",
            indoc! {"
                from __future__ import annotations
                from typing import Callable, Union
                def f(a: list[Union[int, None]], b: int | str, c: Union[int, str], d: Callable[[int | str], str]) -> list[int] | None: ...
            "},
        );
    }

    /// nothing in a stub is evaluated, so a written union keeps its spelling whatever the
    /// target
    #[test]
    fn a_stub_keeps_a_written_operator_below_310() {
        let config = Config {
            min_version: crate::PythonVersion::PY39,
            is_stub: true,
            ..Config::test_default()
        };
        assert_eq!(
            transpile("Values = dict[str, int | None]\n", &config).unwrap(),
            "Values = dict[str, int | None]\n"
        );
    }

    /// a callable type naming its parameters is declared as a `__call__` in the
    /// synthesized protocol, where a repeated `_` is numbered and made positional-only as
    /// it is in any `def`
    #[test]
    fn a_repeated_underscore_is_numbered_in_the_synthesized_call() {
        let out = transpile(
            "a: (_: int, _: str, name: bytes) -> None\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains(
                "def __call__(self, _: \"int\", _2: \"str\", /, name: \"bytes\") -> \"None\": ..."
            ),
            "got:\n{out}"
        );
    }

    /// the name a bare positional is given is taken, and numbering skips it
    #[test]
    fn a_numbered_underscore_skips_a_bare_positional_name() {
        let out = transpile(
            "a: (int, int, int, _: int, _: str) -> None\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains(
                "def __call__(self, _0: \"int\", _1: \"int\", _2: \"int\", _: \"int\", _3: \"str\", /) -> \"None\": ..."
            ),
            "got:\n{out}"
        );
    }

    /// a numbered `_` after the `*` would be reachable by its number alone, a name the
    /// author never wrote, so the callable type is refused as a `def` would be
    #[test]
    fn a_keyword_only_repeated_underscore_is_refused() {
        let error = transpile(
            "a: (int, /, _: int, *args: int, _: str) -> None\n",
            &Config::test_default(),
        )
        .unwrap_err();
        assert!(
            error.contains("a repeated `_` parameter cannot be keyword-only in a callable type"),
            "got:\n{error}"
        );
    }

    #[test]
    fn simple_callable() {
        check(
            "a: (int) -> int\n",
            indoc! {"
                from typing import Callable
                a: Callable[[int], int]
            "},
        );
    }

    #[test]
    fn no_args() {
        check(
            "a: () -> None\n",
            indoc! {"
                from typing import Callable
                a: Callable[[], None]
            "},
        );
    }

    #[test]
    fn paramspec_callable() {
        // `(**P) -> R` is `Callable[P, R]`
        check(
            "a: (**P) -> int\n",
            indoc! {"
                from typing import Callable
                a: Callable[P, int]
            "},
        );
    }

    #[test]
    fn concatenate_callable() {
        // `(T1, …, **P) -> R` is `Callable[Concatenate[T1, …, P], R]`
        check(
            "a: (int, str, **P) -> bool\n",
            indoc! {"
                from typing import Callable, Concatenate
                a: Callable[Concatenate[int, str, P], bool]
            "},
        );
    }

    #[test]
    fn ellipsis_args() {
        // `(...) -> R` is the "any arguments" callable: `Callable[..., R]`,
        // not the single-`...`-argument `Callable[[...], R]`
        check(
            "a: (...) -> int\n",
            indoc! {"
                from typing import Callable
                a: Callable[..., int]
            "},
        );
    }

    #[test]
    fn ellipsis_args_nested_return() {
        check(
            "a: (...) -> (int) -> str\n",
            indoc! {"
                from typing import Callable
                a: Callable[..., Callable[[int], str]]
            "},
        );
    }

    #[test]
    fn multi_args() {
        check(
            "a: (int, str) -> bool\n",
            indoc! {"
                from typing import Callable
                a: Callable[[int, str], bool]
            "},
        );
    }

    #[test]
    fn callable_in_union() {
        check(
            "a: (int) -> int | None\n",
            indoc! {"
                from typing import Callable
                a: Callable[[int], int] | None
            "},
        );
    }

    /// an optional `?` on a callable arg lowers inside the `Callable[...]`
    /// rendering — the callable's whole-range edit subsumes `optional_type`'s
    #[test]
    fn callable_arg_optional() {
        check(
            "a: (int?) -> int\n",
            indoc! {"
                from typing import Callable
                a: Callable[[int | None], int]
            "},
        );
    }

    #[test]
    fn callable_as_return_type() {
        check(
            indoc! {"
                def f(x: (int) -> bool) -> (str) -> None:
                    pass
            "},
            indoc! {"
                from typing import Callable
                def f(x: Callable[[int], bool]) -> Callable[[str], None]:
                    pass
            "},
        );
    }

    #[test]
    fn nested_callable() {
        check(
            "a: (int) -> (str) -> bool\n",
            indoc! {"
                from typing import Callable
                a: Callable[[int], Callable[[str], bool]]
            "},
        );
    }

    #[test]
    fn callable_inside_subscript() {
        check(
            "a: list[(int) -> int]\n",
            indoc! {"
                from typing import Callable
                a: list[Callable[[int], int]]
            "},
        );
    }

    #[test]
    fn value_context_not_rewritten() {
        check("x = (int)\n", "x = (int)\n");
    }

    #[test]
    fn non_denotable_named_param() {
        // annotations are forward-ref strings: the class is hoisted to module
        // top, ahead of any user definition they mention
        check(
            "a: (a: int) -> str\n",
            indoc! {"
                from typing import Protocol
                class _Callable_db356498(Protocol):
                    def __call__(self, a: \"int\") -> \"str\": ...

                a: _Callable_db356498
            "},
        );
    }

    #[test]
    fn non_denotable_full_param_form() {
        // `(int, /, a: str, *args: int, **kwargs: str) -> None`
        let out = transpile(
            "f: (int, /, a: str, *args: int, **kwargs: str) -> None\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("class _Callable_"), "got: {out}");
        assert!(
            out.contains(
                "def __call__(self, _0: \"int\", /, a: \"str\", *args: \"int\", **kwargs: \"str\") -> \"None\": ..."
            ),
            "got: {out}"
        );
        assert!(
            out.starts_with("from typing import Protocol\n"),
            "got: {out}"
        );
    }

    #[test]
    fn non_denotable_unpacked_typevartuple() {
        // `(*Args)` unpacks the pack, so the star belongs to the annotation — unlike the
        // anonymous variadic `(*: int)`, whose annotation types each argument
        let out = transpile(
            "def f[*Args](fn: (*Args) -> object): ...\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("def __call__(self, *args: \"*_Args\") -> \"object\": ..."),
            "got: {out}"
        );
    }

    #[test]
    fn non_denotable_unpacked_typevartuple_after_prefix() {
        let out = transpile(
            "def f[*Args](fn: (int, *Args) -> object): ...\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("def __call__(self, _0: \"int\", *args: \"*_Args\") -> \"object\": ..."),
            "got: {out}"
        );
    }

    #[test]
    fn keyword_parameters_after_a_paramspec_sit_between_its_halves() {
        // python has no spelling for keywords added to a `ParamSpec`: PEP 612 allows no
        // parameter between `*args: P.args` and `**kwargs: P.kwargs`. they are written there
        // all the same, the one place python's syntax takes them, which a python type checker
        // reports
        let out = transpile(
            "def f[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, context trace: str) -> R: ...\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains(
                "def __call__(self, *args: \"_P.args\", trace: \"str\", \
                 **kwargs: \"_P.kwargs\") -> \"_R\": ..."
            ),
            "got: {out}"
        );
    }

    #[test]
    fn a_context_parameter_of_a_callable_type_lowers_to_a_positional_or_keyword_one() {
        // the call through the value passes it by keyword, which such a parameter takes
        let out = transpile(
            "f: (int, context level: str) -> str\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("def __call__(self, _0: \"int\", /, level: \"str\") -> \"str\": ..."),
            "got: {out}"
        );
    }

    #[test]
    fn non_denotable_anonymous_variadic_keeps_bare_annotation() {
        let out = transpile("f: (*: int) -> None\n", &Config::test_default()).unwrap();
        assert!(
            out.contains("def __call__(self, *args: \"int\") -> \"None\": ..."),
            "got: {out}"
        );
    }

    #[test]
    fn non_denotable_unpacked_typed_dict_kwargs() {
        // `(**TD)` unpacks the `TypedDict`'s keys; python spells that `Unpack[TD]`
        let out = transpile(
            "type TD = {\"a\": int}\n\ndef f(fn: (**TD) -> None): ...\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("def __call__(self, **kwargs: \"Unpack[TD]\") -> \"None\": ..."),
            "got: {out}"
        );
    }

    #[test]
    fn non_denotable_unpacked_protocol_kwargs() {
        // python cannot spell "the keywords of protocol `P`", so the members are emitted
        let out = transpile(
            "protocol P:\n    b: str\n\ndef f(fn: (**P) -> None): ...\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("def __call__(self, *, b: \"str\") -> \"None\": ..."),
            "got: {out}"
        );
    }

    #[test]
    fn labelled_kwargs_of_unpackable_type_stays_a_catch_all() {
        // only the bare spelling unpacks — `**kwargs: TD` types every keyword's value
        let out = transpile(
            "type TD = {\"a\": int}\n\ndef f(fn: (**kwargs: TD) -> None): ...\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("def __call__(self, **kwargs: \"TD\") -> \"None\": ..."),
            "got: {out}"
        );
    }

    #[test]
    fn non_denotable_user_class_param_is_forward_ref() {
        // the synthesized class is hoisted above `class A`; quoting is what
        // keeps its annotations from evaluating `A` before it exists
        let out = transpile("class A: ...\nf: (a: A) -> A\n", &Config::test_default()).unwrap();
        assert!(
            out.contains("def __call__(self, a: \"A\") -> \"A\": ..."),
            "got: {out}"
        );
    }

    #[test]
    fn duplicate_non_denotable_dedupes() {
        // identical shapes share a single Protocol class
        let out = transpile(
            "a: (n: int) -> str\nb: (n: int) -> str\n",
            &Config::test_default(),
        )
        .unwrap();
        let count = out.matches("class _Callable_").count();
        assert_eq!(count, 1, "got: {out}");
    }

    #[test]
    fn callable_in_call_argument() {
        // value position: a bare callable type passed as an argument
        check(
            "print(() -> int)\n",
            indoc! {"
                from typing import Callable
                print(Callable[[], int])
            "},
        );
    }

    #[test]
    fn callable_in_assignment_value() {
        check(
            "x = (int, str) -> bool\n",
            indoc! {"
                from typing import Callable
                x = Callable[[int, str], bool]
            "},
        );
    }

    #[test]
    fn nested_callable_in_value_position() {
        check(
            "y = (int) -> (str) -> None\n",
            indoc! {"
                from typing import Callable
                y = Callable[[int], Callable[[str], None]]
            "},
        );
    }

    #[test]
    fn non_denotable_callable_in_value_position() {
        // named-param callable in value position synthesizes a Protocol class
        let out = transpile("x = (n: int) -> str\n", &Config::test_default()).unwrap();
        assert!(out.contains("class _Callable_"), "got: {out}");
        assert!(
            out.contains("x = _Callable_"),
            "value site should reference the protocol name, got: {out}"
        );
    }

    // a per-leaf lowering (`float` → `JustFloat`, a literal → `Literal[…]`)
    // inside a callable type must still fire — our wide edit renders the whole
    // type, so it has to compose those leaves itself rather than re-emit them
    // verbatim and orphan the dedicated pass's import
    #[test]
    fn callable_arg_float_composes() {
        check(
            "a: (float) -> int\n",
            indoc! {"
                from ty_extensions import JustFloat
                from typing import Callable
                a: Callable[[JustFloat], int]
            "},
        );
    }

    #[test]
    fn callable_intersection_arg_float_composes() {
        check(
            "a: (A & float) -> R\n",
            indoc! {"
                from ty_extensions import Intersection, JustFloat
                from typing import Callable
                a: Callable[[Intersection[A, JustFloat]], R]
            "},
        );
    }

    #[test]
    fn callable_not_arg_float_composes() {
        check(
            "a: (not float) -> R\n",
            indoc! {"
                from ty_extensions import JustFloat, Not
                from typing import Callable
                a: Callable[[Not[JustFloat]], R]
            "},
        );
    }

    #[test]
    fn callable_literal_arg_composes() {
        check(
            "a: (A & 1) -> R\n",
            indoc! {"
                from ty_extensions import Intersection
                from typing import Callable, Literal
                a: Callable[[Intersection[A, Literal[1]]], R]
            "},
        );
    }

    #[test]
    fn callable_subscript_intersection_float_composes() {
        check(
            "from typing import Callable\nf: Callable[[A & float], C]\n",
            indoc! {"
                from ty_extensions import Intersection, JustFloat
                from typing import Callable
                f: Callable[[Intersection[A, JustFloat]], C]
            "},
        );
    }

    #[test]
    fn protocol_param_float_composes() {
        // a `float` param of a non-denotable callable lowers to `JustFloat`
        // inside the synthesized Protocol body, with the import requested
        let out = transpile("a: (n: float) -> str\n", &Config::test_default()).unwrap();
        assert!(
            out.contains("n: \"JustFloat\""),
            "protocol param should lower float, got: {out}"
        );
        assert!(
            out.contains("from ty_extensions import JustFloat"),
            "JustFloat import must be present, got: {out}"
        );
    }

    /// the metadata of an `Annotated`, whatever it is reached as, and of a decorated type is
    /// values, whose types alone are lowered
    #[test]
    fn metadata_is_lowered_as_a_value() {
        let out = check_str(indoc! {"
            from typing import Annotated, Annotated as Renamed
            def meta(x: object): ...
            class Own[A, B, C]: ...
            def f(
                a: Annotated[int, list[(int, 1)], \"a\", (1, 2)],
                b: (Renamed[int, list[(int, 1)], \"a\", (1, 2)], str),
                c: (@meta(list[(int, 1)]) int, str),
                d: Own[int, (int, 1), \"a\"],
                e: Renamed[int, (int) -> 1],
            ): ...
        "});
        let metadata = "list[tuple[int, Literal[1]]], \"a\", (1, 2)]";
        for written in [
            format!("a: Annotated[int, {metadata}"),
            format!("b: tuple[Renamed[int, {metadata}, str]"),
            "c: tuple[Annotated[int, meta(list[tuple[int, Literal[1]]])], str]".to_owned(),
            "d: Own[int, tuple[int, Literal[1]], Literal[\"a\"]]".to_owned(),
            "e: Renamed[int, Callable[[int], Literal[1]]]".to_owned(),
        ] {
            assert!(
                out.contains(&written),
                "`{written}` is missing from:\n{out}"
            );
        }
    }

    /// a fold beside another lowered type, in a type printed whole
    #[test]
    fn a_fold_is_written_beside_what_the_other_leaves_lower_to() {
        let out = check_str(
            "class KW[T = int, R = str]: ...\n\
             def f(a: (dict[1 + 1, dynamic]) -> dict[1 + 1, \"q\"], b: (dict[1 + 1, 1.5], KW[R=dict[\"a\", 1 + 1]])): ...\n",
        );
        for written in [
            "a: Callable[[dict[Literal[2], Any]], dict[Literal[2], Literal[\"q\"]]]",
            "b: tuple[dict[Literal[2], float], KW[int, dict[Literal[\"a\"], Literal[2]]]]",
        ] {
            assert!(out.contains(written), "`{written}` is missing from:\n{out}");
        }
    }

    /// a type written in a value is lowered wherever the value stands, a decorator's among them
    #[test]
    fn a_type_in_a_decorator_or_a_callable_value_is_lowered() {
        let out = check_str(indoc! {"
            def deco(x: object): ...
            @deco(list[(int, 1)])
            def f(): ...
            @deco((int, list[(int, 1)]) -> int)
            class A: ...
        "});
        for written in [
            "@deco(list[tuple[int, Literal[1]]])",
            "@deco(Callable[[int, list[tuple[int, Literal[1]]]], int])",
        ] {
            assert!(out.contains(written), "`{written}` is missing from:\n{out}");
        }
    }

    /// in a callable type written as a value, where the checker infers nothing, `Annotated`,
    /// `Literal` and a parameter pack are told by what their names hold where they are read
    #[test]
    fn a_callable_value_reads_its_typing_names_by_their_bindings() {
        let out = check_str(indoc! {"
            from typing import Annotated, Annotated as A, Literal, ParamSpec
            P = ParamSpec(\"P\")
            x = (Annotated[int, (1, 2)], A[int, 3]) -> Literal[1]
            y = (**P) -> int
        "});
        for written in [
            "x = Callable[[Annotated[int, (1, 2)], A[int, 3]], Literal[1]]",
            "y = Callable[P, int]",
        ] {
            assert!(out.contains(written), "`{written}` is missing from:\n{out}");
        }
    }

    /// a name bound to the form on one path is the form, where the checker says no subscript of
    /// what the other paths bind can succeed, and refused where another path binds a class whose
    /// subscript is written otherwise
    #[test]
    fn a_typing_form_on_one_path_is_read_on_every_path() {
        let out = check_str(indoc! {"
            try:
                from typing import Annotated
            except ImportError:
                Annotated = None
            x = (Annotated[int, (1, 2)]) -> int
        "});
        assert!(
            out.contains("x = Callable[[Annotated[int, (1, 2)]], int]"),
            "{out}"
        );
        let refused = transpile(
            indoc! {"
                import typing
                class Other:
                    def __class_getitem__(cls, item): return item
                def pick() -> bool: ...
                A = typing.Annotated if pick() else Other
                x = (A[int, (1, 2)]) -> int
            "},
            &Config::test_default(),
        )
        .unwrap_err();
        assert!(
            refused.contains(
                "the paths that reach `A` disagree on whether it is a typing form: it is \
                 `<special-form 'typing.Annotated'>` on one path and `<class 'Other'>`, which is \
                 not a typing form, on another"
            ),
            "{refused}"
        );
    }

    /// a dynamic path constrains nothing, so the name reads as the form the other paths bind
    #[test]
    fn a_dynamic_path_leaves_the_name_the_form() {
        let out = check_str(indoc! {"
            import typing
            from typing import Any
            def get() -> Any: ...
            def pick() -> bool: ...
            A = typing.Annotated if pick() else get()
            x = (A[int, (1, 2)]) -> int
        "});
        assert!(out.contains("x = Callable[[A[int, (1, 2)]], int]"), "{out}");
    }

    /// an unannotated parameter holds a type variable bound by its default, and reads as the bound
    #[test]
    fn an_unannotated_parameter_reads_as_its_default() {
        let out = check_str(indoc! {"
            import typing
            def f(A=typing.Annotated): return (A[int, (1, 2)]) -> int
        "});
        assert!(
            out.contains("return Callable[[A[int, (1, 2)]], int]"),
            "{out}"
        );
    }

    /// a read inside another subscript is refused as any read is, whatever the subscript
    /// around it reads as
    #[test]
    fn a_read_inside_a_subscript_is_refused() {
        for read in ["A[int, A[int, (1, 2)]]", "list[A[int, (1, 2)]]"] {
            let refused = transpile(
                &format!(
                    "import typing\n\
                     class C:\n    def __getitem__(self, k: object) -> object: ...\n\
                     def pick() -> bool: ...\n\
                     A = typing.Annotated if pick() else C()\n\
                     x = ({read}) -> int\n"
                ),
                &Config::test_default(),
            )
            .unwrap_err();
            assert!(
                refused
                    .contains("the paths that reach `A` disagree on whether it is a typing form"),
                "{read}: {refused}"
            );
        }
    }

    /// a value of a class that is not final may be of a subclass that can be subscripted, so the
    /// path that binds it reads as neither form
    #[test]
    fn a_path_of_a_class_that_is_not_final_reads_as_neither_form() {
        let refused = transpile(
            indoc! {"
                import typing
                class Base: ...
                def make() -> Base: ...
                def pick() -> bool: ...
                A = typing.Annotated if pick() else make()
                x = (A[int, (1, 2)]) -> int
            "},
            &Config::test_default(),
        )
        .unwrap_err();
        assert!(
            refused.contains(
                "the paths that reach `A` disagree on whether it is a typing form: it is \
                 `<special-form 'typing.Annotated'>` on one path and `Base`, which is not a \
                 typing form, on another"
            ),
            "{refused}"
        );
    }

    /// paths that bind `typing.Annotated` and `typing.Literal` disagree on which form the name is
    #[test]
    fn paths_that_bind_two_forms_are_refused() {
        let refused = transpile(
            indoc! {"
                import typing
                def pick() -> bool: ...
                A = typing.Annotated if pick() else typing.Literal
                x = (A[int, 1]) -> int
            "},
            &Config::test_default(),
        )
        .unwrap_err();
        assert!(
            refused.contains(
                "the paths that reach `A` disagree on which typing form it is: it is \
                 `<special-form 'typing.Annotated'>` on one path and \
                 `<special-form 'typing.Literal'>` on another"
            ),
            "{refused}"
        );
    }

    /// paths that unpack a name differently are refused, saying what each unpacks where the two
    /// display alike
    #[test]
    fn paths_that_unpack_a_name_differently_are_refused() {
        let refused = transpile(
            indoc! {"
                from typing import TypedDict, Protocol
                def pick() -> bool: ...
                if pick():
                    class K(TypedDict):
                        a: int
                else:
                    class K(Protocol):
                        b: str
                def f(c: (**K) -> int): ...
            "},
            &Config::test_default(),
        )
        .unwrap_err();
        assert!(
            refused.contains(
                "the paths that reach `**K` disagree on what it unpacks: it is `K`, a `TypedDict`, \
                 on one path and `K`, a protocol of the keyword parameters `b: str`, on another"
            ),
            "{refused}"
        );
    }

    /// the class a callable type python has no spelling for is hoisted to reads a type parameter
    /// kept as native syntax from module scope
    #[test]
    fn a_hoisted_callable_reads_a_native_type_parameter_off_its_generic() {
        let out = transpile(
            "class A[T]:\n    def f(self, g: (x: T) -> T): ...\n",
            &Config {
                min_version: crate::PythonVersion::PY313,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains(
                "def __call__(self, x: \"A.__type_params__[0]\") -> \"A.__type_params__[0]\": ..."
            ),
            "{out}"
        );
    }

    fn check_str(source: &str) -> String {
        transpile(source, &Config::test_default()).unwrap()
    }
}
