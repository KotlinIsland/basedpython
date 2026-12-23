//! shared walker for type-position expressions across transforms
//!
//! many transforms (`not_type`, `intersection`, `literal_types`, `just_float`,
//! `annotation`, ...) all need to visit "every type expression" in a module.
//! historically each one re-implemented the statement traversal + interior
//! descent, with subtle differences:
//!
//! - some handled class bases, others didn't
//! - some descended into `|` arms, others didn't
//! - some recognised `Annotated[T, meta]` first-arg-only semantics, others
//!   blindly rewrote metadata
//! - some walked value-position type applications (`list[T]` outside an
//!   annotation), others stopped at the syntactic annotation slot
//!
//! this module centralises that traversal. transforms implement
//! [`TypeExprVisitor::visit`] and the walker takes care of getting them
//! called on every type-position node. visitor returns [`Recurse::Stop`] to
//! tell the walker not to descend into a subtree it already fully rewrote
//!
//! the walker recognises these type positions:
//!
//! 1. `AnnAssign` annotation
//! 2. function parameter annotations (regular, vararg, kwarg, lambda params)
//! 3. function return annotation
//! 4. `type X = T` RHS / `X: TypeAlias = T` (the value of the `TypeAlias` form,
//!    as ty reads the annotation)
//! 5. `TypeParam` bound (PEP 695 + the basedpython type mapping `T in (…)`)
//! 6. `TypeParam` default
//! 7. value-position type applications (`list[T]`, `dict[K, V]`, `f[T]` outside an
//!    annotation — gated on ty's `is_known_type_subscript`)
//! 8. `cast(T, _)` first arg
//! 9. `Annotated[T, meta…]` only the first arg, whose metadata is a value the walk goes
//!    through as any other
//! 10. `Callable[[P1, P2], R]` parameter list elements + return type
//! 11. a callable type `(int) -> str` or an inline protocol written as a value
//! 12. a class base that names or specializes a class. any other base is a value
//! 13. the type-expression arguments of a typing construct that spells a type through a
//!     call — `NewType("D", int)`, `TypeVar("T", bound=int)`, the functional
//!     `NamedTuple` and `TypedDict`. which arguments those are is the type checker's
//!     answer rather than a list kept here, so a form ty learns to check as a type is
//!     one this lowers without further change
//! 14. the type a narrowing predicate `a is T` written as a type tests for — the `T` of
//!     a return guard `def f(a) -> a is T`
//! 15. a value the checker reads as a type expression because a `TypeForm` is expected
//!     of it — the argument of `g(1 or A)` where `g` takes a `TypeForm[T]`

use ruff_python_ast::helpers::{
    ParameterField, declaration_annotation_type, is_top_parameters_form,
};
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{
    CastKind, CmpOp, Expr, ExprCompare, ExprTuple, Operator, Parameters, Stmt, TypeParam, UnaryOp,
};
use ruff_text_size::{Ranged, TextRange};

use super::callable::{ParameterListElements, unsaid_parameter_lists, written_parameter_lists};
use super::type_is::replaced_guard;
use crate::type_info::{Reading, TypeInfo, trailing_name};
use ty_python_semantic::types::SpecialFormType;

/// `a is T` written as a type, the narrowing predicate of a return guard, with its `T`
pub(crate) fn narrowing_predicate(expr: &Expr) -> Option<(&ExprCompare, &Expr)> {
    let Expr::Compare(compare) = expr else {
        return None;
    };
    match (
        &*compare.ops,
        compare.comparators(),
        compare.first_operand(),
    ) {
        ([CmpOp::Is], [target], Expr::Name(_)) => Some((compare, target)),
        _ => None,
    }
}

/// the kind of type position currently being visited. lets visitors
/// distinguish (e.g.) a syntactic annotation from an interior subtree
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TypePos {
    /// top-level annotation (`a: T`, `-> T`, type-param bound/default,
    /// class base, type-alias RHS, top-level value-position type app)
    Root,
    /// nested type expression (subscript slice, binop arm, Callable return)
    Nested,
    /// first argument of `Annotated[T, meta…]` — only this slot is a type
    /// position; remaining slots are arbitrary metadata
    AnnotatedFirst,
    /// element of a `Callable[[P1, P2], R]` parameter list
    CallableParam,
}

/// whether the walker should descend into a node's sub-positions after the
/// visitor processes it. visitors that fully rewrite a subtree (e.g. wrap
/// the whole thing in `Literal[...]`) return [`Recurse::Stop`]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Recurse {
    Descend,
    Stop,
}

/// whether the runtime evaluates a root type expression where it stands
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RootKind {
    /// a variable, parameter or return annotation, which a target without
    /// `type.__or__` always defers through `from __future__ import annotations`
    Annotation,
    /// a type parameter's bound or default (each a call argument once polyfilled), a class base,
    /// a `cast` target, the type argument of a typing construct: read by whatever reads the
    /// construct, a static reader of the emitted python included
    Evaluated,
    /// the target of a `cast!` or `cast?`, which the lowering reads to write the test it runs
    CheckedCast,
    /// an alias value, which a test or a reified type parameter may hold
    AliasValue,
    /// a type application written as a value, `list[T]` or `f[T]`, whose arguments the program
    /// may read back as they are
    Application,
}

impl RootKind {
    pub(crate) fn is_evaluated(self) -> bool {
        self != Self::Annotation
    }
}

pub(crate) trait TypeExprVisitor {
    fn visit(&mut self, expr: &Expr, pos: TypePos) -> Recurse;

    /// told of each narrowing predicate `a is T` standing where a type is written, the
    /// return guard `def f(a) -> a is T`. its `T` is then visited in the predicate's place,
    /// as the type it is
    fn visit_predicate(&mut self, _predicate: &ExprCompare) {}

    /// told ahead of each root the walk visits what kind of root it is, which holds
    /// for everything nested inside it
    fn enter_root(&mut self, _kind: RootKind) {}

    /// whether the walk descends into a type one lowering writes whole, rather than stopping
    /// at it — see [`wholly_lowered_interior`]
    fn descends_into_wholly_lowered(&self) -> bool {
        false
    }

    /// told of each type expression once everything the walk descended into below it has
    /// been visited, for a visitor that needs the inside of a type before the type itself
    fn leave(&mut self, _expr: &Expr) {}

    /// told of a subscript whose value the paths that reach it read differently, as
    /// `Annotated`, `Literal` or neither, which no one spelling is right for and which the walk
    /// does not descend into. a visitor whose pass writes the type reports it, refusing the
    /// transpile
    fn reading_conflict(&mut self, _conflict: String) {}
}

/// walk every type-position expression in `stmts`. `types` enables detection
/// of value-position type applications; pass `None` to limit traversal to
/// syntactic annotation positions only
pub(crate) fn walk_type_positions(
    stmts: &[Stmt],
    types: Option<&dyn TypeInfo>,
    visitor: &mut dyn TypeExprVisitor,
) {
    walk_type_positions_skipping(stmts, types, &[], visitor);
}

/// like [`walk_type_positions`] but skips any type expression whose range falls
/// within one of `claimed` — subtrees another pass has already resolved
/// wholesale (e.g. `symbolic_type_op` folding `1 + 1` to `Literal[2]`). this
/// keeps later passes from emitting now-stale edits or import requests for an
/// operation that no longer appears in the output
pub(crate) fn walk_type_positions_skipping(
    stmts: &[Stmt],
    types: Option<&dyn TypeInfo>,
    claimed: &[TextRange],
    visitor: &mut dyn TypeExprVisitor,
) {
    let mut walker = TypePosWalker {
        types,
        claimed,
        root: None,
        visitor,
    };
    for stmt in stmts {
        walker.visit_stmt(stmt);
    }
}

/// drive a [`TypeExprVisitor`] over a single root type expression. used by
/// callers that already know the expression is in a type position (e.g.
/// `generics.rs` re-rewriting the body of a polyfilled type alias). `types` tells which value is
/// `Callable`, `Annotated` or `Literal`, which text no checker read is asked by name
pub(crate) fn walk_one_type_expr(
    expr: &Expr,
    types: Option<&dyn TypeInfo>,
    visitor: &mut dyn TypeExprVisitor,
) {
    let mut walker = TypePosWalker {
        types,
        claimed: &[],
        root: None,
        visitor,
    };
    walker.visit_type_expr(expr, TypePos::Root);
}

/// walk every type-position expression in `value`, an expression that is not a type itself
pub(crate) fn walk_value(
    value: &Expr,
    types: Option<&dyn TypeInfo>,
    visitor: &mut dyn TypeExprVisitor,
) {
    let mut walker = TypePosWalker {
        types,
        claimed: &[],
        root: None,
        visitor,
    };
    walker.visit_expr(value);
}

/// every narrowing predicate `a is T` written as a type in `stmts`, wherever the type is,
/// which is no test of `a`
pub(crate) fn predicate_types(stmts: &[Stmt], types: &dyn TypeInfo) -> Vec<TextRange> {
    let mut predicates = PredicateTypes {
        types,
        ranges: Vec::new(),
    };
    walk_type_positions(stmts, Some(types), &mut predicates);
    predicates.ranges
}

/// [`predicate_types`] of `expr`, a type
pub(crate) fn predicate_types_in(expr: &Expr, types: &dyn TypeInfo) -> Vec<TextRange> {
    let mut predicates = PredicateTypes {
        types,
        ranges: Vec::new(),
    };
    walk_one_type_expr(expr, Some(types), &mut predicates);
    predicates.ranges
}

struct PredicateTypes<'a> {
    types: &'a dyn TypeInfo,
    ranges: Vec<TextRange>,
}

impl TypeExprVisitor for PredicateTypes<'_> {
    fn visit(&mut self, expr: &Expr, _pos: TypePos) -> Recurse {
        // the holes of a template are types
        if let Expr::FString(template) = expr {
            for hole in template
                .value
                .elements()
                .filter_map(|element| element.as_interpolation())
            {
                self.ranges
                    .extend(predicate_types_in(&hole.expression, self.types));
            }
        }
        Recurse::Descend
    }

    fn visit_predicate(&mut self, predicate: &ExprCompare) {
        self.ranges.push(predicate.range());
    }

    fn descends_into_wholly_lowered(&self) -> bool {
        true
    }
}

/// the type positions directly inside `expr` when it is a type expression one lowering writes
/// whole — a tuple type or an anonymous named tuple, a callable arrow, an inline protocol, a dict
/// literal type — and `None` for any other expression
///
/// the walk stops at each of these, so that no narrow edit lands inside a span one wide edit
/// replaces. a visitor whose findings that lowering writes itself, wherever they are, reads the
/// positions inside one instead: a symbolic fold, which every such lowering writes in place of
/// the operation
fn wholly_lowered_interior(expr: &Expr) -> Option<Vec<&Expr>> {
    // a field, member or parameter label is a name, not a type
    fn labelled(expr: &Expr) -> &Expr {
        match ParameterField::of(expr) {
            ParameterField::Positional(ty)
            | ParameterField::Named { annotation: ty, .. }
            | ParameterField::Unpack(ty)
            | ParameterField::KeywordUnpack(ty) => ty,
            // `*: *Ts` and `**: **P` unpack the type they annotate
            ParameterField::Variadic { annotation, .. }
            | ParameterField::KeywordVariadic { annotation, .. } => {
                match ParameterField::of(annotation) {
                    ParameterField::Unpack(ty) | ParameterField::KeywordUnpack(ty) => ty,
                    _ => annotation,
                }
            }
        }
    }
    Some(match expr {
        Expr::Tuple(tuple) => tuple.elts.iter().map(labelled).collect(),
        Expr::CallableType(callable) => callable
            .receiver
            .as_deref()
            .into_iter()
            .chain(callable.args.iter().map(labelled))
            .chain(std::iter::once(callable.returns.as_ref()))
            .collect(),
        Expr::ProtocolType(protocol) => protocol
            .members
            .iter()
            .filter_map(|member| match member {
                Expr::Named(named) => Some(named.value.as_ref()),
                Expr::ProtocolMethod(method) => Some(method.signature.as_ref()),
                // a `**Kwargs` pack splices fields in, and is no type of its own
                _ => None,
            })
            .collect(),
        Expr::Dict(dict) => dict.items.iter().map(|item| &item.value).collect(),
        _ => return None,
    })
}

struct TypePosWalker<'a> {
    types: Option<&'a dyn TypeInfo>,
    claimed: &'a [TextRange],
    /// the root the walk is inside, where it is inside one
    root: Option<RootKind>,
    visitor: &'a mut dyn TypeExprVisitor,
}

impl TypePosWalker<'_> {
    fn visit_root(&mut self, expr: &Expr, kind: RootKind) {
        let outer = self.root.replace(kind);
        self.visitor.enter_root(kind);
        self.visit_type_expr(expr, TypePos::Root);
        // a root inside the value a type holds is left for the rest of that type
        self.root = outer;
        if let Some(outer) = outer {
            self.visitor.enter_root(outer);
        }
    }

    fn visit_type_expr(&mut self, expr: &Expr, pos: TypePos) {
        // a claimed subtree has already been resolved by an earlier pass; don't
        // visit or descend into it
        if self.claimed.iter().any(|c| c.contains_range(expr.range())) {
            return;
        }
        if let Some((predicate, target)) = narrowing_predicate(expr) {
            self.visitor.visit_predicate(predicate);
            self.visit_type_expr(target, pos);
            return;
        }
        if self.visitor.visit(expr, pos) == Recurse::Stop {
            return;
        }
        self.descend_into_type_expr(expr);
        self.visitor.leave(expr);
    }

    /// recurse into sub-positions of a type expression. the walker knows the
    /// shape of `BinOp` (`|` / `&`), `UnaryOp` (`not`), and `Subscript`
    /// (generic + special forms `Annotated` / `Callable` / `Literal`)
    fn descend_into_type_expr(&mut self, expr: &Expr) {
        if self.visitor.descends_into_wholly_lowered()
            && let Some(interior) = wholly_lowered_interior(expr)
        {
            for position in interior {
                self.visit_type_expr(position, TypePos::Nested);
            }
            return;
        }
        match expr {
            Expr::BinOp(b) if matches!(b.op, Operator::BitOr | Operator::BitAnd) => {
                self.visit_type_expr(&b.left, TypePos::Nested);
                self.visit_type_expr(&b.right, TypePos::Nested);
            }
            // `A or B` / `A and B` — keyword spellings of union / intersection
            Expr::BoolOp(b) => {
                for value in &b.values {
                    self.visit_type_expr(value, TypePos::Nested);
                }
            }
            // `not T` (negation) and `T?` (optional) both carry a nested type
            // expression in their operand, so descend so sibling transforms
            // (intersection, not, float, …) apply inside `(not A)?`, `(A & B)?`
            Expr::UnaryOp(u) if matches!(u.op, UnaryOp::Not | UnaryOp::Optional) => {
                self.visit_type_expr(&u.operand, TypePos::Nested);
            }
            Expr::Subscript(s) => {
                // the operand of a `typeof` is a value, whatever it is written as
                if s.is_typeof {
                    self.visit_expr(&s.slice);
                    return;
                }
                // a decorated type `@meta T`, whose decorator is a value
                if s.is_type_decoration {
                    self.visit_type_expr(&s.slice, TypePos::Nested);
                    self.visit_expr(&s.value);
                    return;
                }
                let form = match self.subscript_reading(&s.value) {
                    Reading::Agreed(form) => form,
                    Reading::Conflict(conflict) => {
                        self.visitor.reading_conflict(conflict);
                        return;
                    }
                };
                if matches!(
                    form,
                    Some(SpecialFormType::Literal | SpecialFormType::LiteralRange)
                ) {
                    // `Literal[1, "a"]` and `LiteralRange[0, None]` arguments are value tokens, not
                    // type expressions — don't descend
                    return;
                }
                if form == Some(SpecialFormType::Annotated) {
                    // first slice element is a type position; the rest is metadata, values
                    // which may hold types as any value may
                    match s.slice.as_ref() {
                        Expr::Tuple(t) if !t.parenthesized => {
                            if let Some((first, metadata)) = t.elts.split_first() {
                                self.visit_type_expr(first, TypePos::AnnotatedFirst);
                                for value in metadata {
                                    self.visit_expr(value);
                                }
                            }
                        }
                        slice => self.visit_type_expr(slice, TypePos::AnnotatedFirst),
                    }
                    return;
                }
                if self.is_callable(&s.value) {
                    self.descend_callable(&s.slice);
                    return;
                }
                self.descend_type_arguments(s);
            }
            // parenthesized tuple in a type position (`a: (int, str)`) — owned
            // by `annotation` (tuple-literal lowering) and `anon_named_tuple`.
            // we deliberately don't descend so other transforms (not_type,
            // intersection, just_float, …) don't emit narrow edits inside the
            // tuple that would be subsumed by the outer tuple-lowering wide
            // edit (leaving the narrow transform's `needs_import` flag set
            // even though the edit was dropped)
            Expr::Tuple(_) => {}
            // basedpython: the annotation of a variadic parameter, `*args: *(int, str)`, and an
            // unpacked element of a generic argument list, `tuple[*Ts]`. the star itself is
            // lowered by `unpack`, whose edit covers the star alone, so the type inside it is a
            // type position like any other
            Expr::Starred(s) => {
                self.visit_type_expr(&s.value, TypePos::Nested);
            }
            // an inline protocol is hoisted to a synthesized class by
            // `protocol_type`, which renders every member type through its own
            // lowerer. descending would let sibling transforms emit narrow
            // edits inside a span the hoisting edit subsumes — the same reason
            // a parenthesized tuple stops here
            Expr::ProtocolType(_) => {}
            _ => {}
        }
    }

    /// visits the type arguments of a generic. one giving a `ParamSpec` a list of parameters is no
    /// type: a list that says nothing about them is written `...`, and `(int, str)` as `[int, str]`,
    /// each type in it passed through where it stands unless the list has a shape python's hasn't
    fn descend_type_arguments(&mut self, subscript: &ruff_python_ast::ExprSubscript) {
        let unsaid = self
            .types
            .map(|types| unsaid_parameter_lists(subscript, types))
            .unwrap_or_default();
        let lists = self
            .types
            .map(|types| written_parameter_lists(subscript, types))
            .unwrap_or_default();
        if unsaid.is_empty() && lists.is_empty() {
            self.descend_generic_subscript_slice(&subscript.slice);
            return;
        }
        for argument in subscript_arguments(&subscript.slice) {
            let argument = keyword_field_value(argument);
            if let Some(list) = parameter_list_in(argument, &lists) {
                if let Some(types) = self.types {
                    for ty in ParameterListElements::of(list, types)
                        .types
                        .into_iter()
                        .flatten()
                    {
                        self.visit_type_expr(ty, TypePos::Nested);
                    }
                }
            } else if !unsaid
                .iter()
                .any(|unsaid| unsaid.range() == argument.range())
            {
                self.visit_type_expr(argument, TypePos::Nested);
            }
        }
    }

    fn descend_generic_subscript_slice(&mut self, slice: &Expr) {
        if let Expr::Tuple(t) = slice {
            if !t.parenthesized {
                for e in &t.elts {
                    self.visit_type_expr(keyword_field_value(e), TypePos::Nested);
                }
                return;
            }
        }
        self.visit_type_expr(keyword_field_value(slice), TypePos::Nested);
    }

    /// whether `value` is `Callable`: the checker's answer where the walk has one, and the
    /// spelling where it has none
    fn is_callable(&self, value: &Expr) -> bool {
        match self.types {
            Some(types) => types.is_callable_form(value),
            None => name_matches(value, "Callable"),
        }
    }

    /// whether `expr` is `dynamic`, which given in place of a parameter list is python's `...`
    /// rather than a type
    fn is_dynamic(&self, expr: &Expr) -> bool {
        self.types.is_some_and(|types| types.is_any(expr))
    }

    /// whether a subscript of `value` is `Annotated`, `Literal` or neither, as
    /// [`Self::is_callable`] answers
    fn subscript_reading(&self, value: &Expr) -> Reading<Option<SpecialFormType>> {
        match self.types {
            Some(types) => types.subscript_reading(value),
            None if name_matches(value, "Annotated") => {
                Reading::Agreed(Some(SpecialFormType::Annotated))
            }
            None if name_matches(value, "Literal") => {
                Reading::Agreed(Some(SpecialFormType::Literal))
            }
            None => Reading::Agreed(None),
        }
    }

    fn descend_callable(&mut self, slice: &Expr) {
        // `Callable[[P1, P2], R]` — slice is an unparenthesized 2-tuple
        // `(List[P1, P2], R)`. fall back to generic descent for any other
        // shape (e.g. `Callable[..., R]`, `Callable[P, R]` with ParamSpec)
        if let Expr::Tuple(t) = slice {
            if !t.parenthesized && t.elts.len() == 2 {
                match &t.elts[0] {
                    Expr::List(pl) => {
                        for p in &pl.elts {
                            self.visit_type_expr(p, TypePos::CallableParam);
                        }
                    }
                    // basedpython: `Callable[(int, name: str), R]` writes the parameter list
                    // as a tuple, which lowers to python's list. each parameter's type is a
                    // type position of its own; a variadic one has no place in the list
                    Expr::Tuple(pt) if pt.parenthesized => {
                        for p in &pt.elts {
                            if let Some(ty) = callable_parameter_type(p) {
                                self.visit_type_expr(ty, TypePos::CallableParam);
                            }
                        }
                    }
                    // `Callable[dynamic, R]` leaves its parameters unchecked, which is no type
                    params if self.is_dynamic(params) => {}
                    params => self.visit_type_expr(params, TypePos::Nested),
                }
                self.visit_type_expr(&t.elts[1], TypePos::Nested);
                return;
            }
        }
        self.descend_generic_subscript_slice(slice);
    }

    fn visit_parameters(&mut self, params: &Parameters) {
        for p in params.iter_non_variadic_params() {
            if let Some(ann) = &p.parameter.annotation {
                self.visit_root(ann, RootKind::Annotation);
            }
            if let Some(default) = &p.default {
                self.visit_expr(default);
            }
        }
        if let Some(v) = &params.vararg {
            if let Some(ann) = &v.annotation {
                self.visit_root(ann, RootKind::Annotation);
            }
        }
        if let Some(k) = &params.kwarg {
            if let Some(ann) = &k.annotation {
                self.visit_root(ann, RootKind::Annotation);
            }
        }
    }

    fn visit_type_param(&mut self, tp: &TypeParam) {
        match tp {
            TypeParam::TypeVar(tv) => {
                if let Some(b) = &tv.bound {
                    // a type mapping holds a *set* of types, so the parentheses around it
                    // are not a tuple type — each member is a type position of its own
                    match b.as_ref() {
                        Expr::Tuple(t) if tv.is_type_mapping && t.parenthesized => {
                            for member in &t.elts {
                                self.visit_root(member, RootKind::Evaluated);
                            }
                        }
                        _ => self.visit_root(b, RootKind::Evaluated),
                    }
                }
                let is_parameter_list = tv.bound.as_deref().is_some_and(is_top_parameters_form);
                if let Some(d) = &tv.default
                    && !(is_parameter_list && self.is_dynamic(d))
                {
                    self.visit_root(d, RootKind::Evaluated);
                }
            }
            TypeParam::TypeVarTuple(tvt) => {
                if let Some(d) = &tvt.default {
                    self.visit_root(d, RootKind::Evaluated);
                }
            }
            TypeParam::ParamSpec(ps) => {
                if let Some(d) = &ps.default
                    && !self.is_dynamic(d)
                {
                    self.visit_root(d, RootKind::Evaluated);
                }
            }
        }
    }

    fn is_known_type_subscript(&self, value: &Expr) -> bool {
        let Some(types) = self.types else {
            return false;
        };
        (trailing_name(value).is_some() && types.subscript_specializes(value))
            || types.subscript_specializes_reified_function(value)
    }
}

impl<'ast> Visitor<'ast> for TypePosWalker<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        match stmt {
            Stmt::AnnAssign(a) => {
                // basedpython: a declaration modifier wraps the annotation in a
                // synthetic marker whose range spans the whole declaration, with
                // the target name inside it. hand visitors the declared type, or
                // one that re-emits an annotation from its range writes over the
                // name being declared (`var a: str?` → `var [str | None]`)
                let annotation =
                    declaration_annotation_type(&a.annotation).unwrap_or(&a.annotation);
                self.visit_expr(&a.target);
                self.visit_root(annotation, RootKind::Annotation);
                if let Some(v) = &a.value {
                    // the value of `X: TypeAlias = …` is a type expression of its own
                    if self
                        .types
                        .is_some_and(|types| types.is_type_alias_annotation(annotation))
                    {
                        self.visit_root(v, RootKind::AliasValue);
                    } else {
                        self.visit_expr(v);
                    }
                }
            }
            Stmt::TypeAlias(a) => {
                self.visit_root(&a.value, RootKind::AliasValue);
                if let Some(tp) = &a.type_params {
                    for p in &tp.type_params {
                        self.visit_type_param(p);
                    }
                }
            }
            Stmt::FunctionDef(f) => {
                for decorator in &f.decorator_list {
                    self.visit_expr(&decorator.expression);
                }
                self.visit_parameters(&f.parameters);
                // a guard `TypeIs` cannot spell is replaced whole by what the function
                // returns, so nothing of it is a type
                if let Some(ret) = &f.returns
                    && replaced_guard(f).is_none()
                {
                    self.visit_root(ret, RootKind::Annotation);
                }
                if let Some(tp) = &f.type_params {
                    for p in &tp.type_params {
                        self.visit_type_param(p);
                    }
                }
                for s in &f.body {
                    self.visit_stmt(s);
                }
            }
            Stmt::ClassDef(c) => {
                for decorator in &c.decorator_list {
                    self.visit_expr(&decorator.expression);
                }
                if let Some(arguments) = &c.arguments {
                    // a base is a type where it names a class or specializes one, `list[A & B]`.
                    // any other base is a value python evaluates, `show(A and B)` or
                    // `bases[1 and 0]`, holding a type only where the checker reads one, as it
                    // reads the tuple type of `class Row((*: int))`
                    for base in &arguments.args {
                        let is_type = self.types.is_none()
                            || match base {
                                Expr::Name(_) | Expr::Attribute(_) => true,
                                Expr::Subscript(subscript) => {
                                    self.is_known_type_subscript(&subscript.value)
                                }
                                _ => false,
                            };
                        if is_type {
                            self.visit_root(base, RootKind::Evaluated);
                        } else {
                            self.visit_expr(base);
                        }
                    }
                    for kw in &arguments.keywords {
                        // class kwargs (e.g. `metaclass=Meta`) are runtime
                        // values, not type expressions — walk normally
                        self.visit_expr(&kw.value);
                    }
                }
                if let Some(tp) = &c.type_params {
                    for p in &tp.type_params {
                        self.visit_type_param(p);
                    }
                }
                for s in &c.body {
                    self.visit_stmt(s);
                }
            }
            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        // value-position type application: `list[T]` outside annotation
        if let Expr::Subscript(s) = expr {
            if self.is_known_type_subscript(&s.value) {
                self.visit_root(expr, RootKind::Application);
                return;
            }
        }
        // a value the checker reads as a type because a `TypeForm` is expected of it
        if self
            .types
            .is_some_and(|types| types.is_read_as_type_form(expr))
        {
            self.visit_root(expr, RootKind::Evaluated);
            return;
        }
        // a callable type and an inline protocol are types wherever they stand
        if matches!(expr, Expr::CallableType(_) | Expr::ProtocolType(_)) {
            self.visit_root(expr, RootKind::Application);
            return;
        }
        // `cast(T, x)` — first argument is a type position
        if let Expr::Call(c) = expr {
            if c.cast_kind.is_some()
                || self.types.map_or_else(
                    || is_cast_name(&c.func),
                    |types| types.is_typing_cast(&c.func),
                )
            {
                // a cast that checks nothing is its value alone, so its type is never
                // written, and nothing lowers in it
                let writes_its_type = match c.cast_kind {
                    None => true,
                    Some(CastKind::Static) => false,
                    Some(_) => self
                        .types
                        .is_none_or(|types| super::checked_cast::checks_its_value(types, c)),
                };
                let kind = if c.cast_kind.is_some() {
                    RootKind::CheckedCast
                } else {
                    RootKind::Evaluated
                };
                if writes_its_type && let Some(t) = c.arguments.args.first() {
                    self.visit_root(t, kind);
                }
                for arg in c.arguments.args.iter().skip(1) {
                    self.visit_expr(arg);
                }
                for kw in &c.arguments.keywords {
                    self.visit_expr(&kw.value);
                }
                return;
            }

            // a typing construct that spells a type through a call
            if let Some(types) = self.types {
                let type_arguments = types.call_type_expression_arguments(c);
                if !type_arguments.is_empty() {
                    // a form can hold its types inside a literal — a `NamedTuple`'s
                    // field list, a `TypedDict`'s field dict — so an argument counts as
                    // handled once it *contains* one, and is not walked again as a value
                    let holds_type_argument = |expr: &Expr| {
                        type_arguments
                            .iter()
                            .any(|argument| expr.range().contains_range(argument.range()))
                    };
                    for argument in &type_arguments {
                        self.visit_root(argument, RootKind::Evaluated);
                    }
                    // everything else the call holds is an ordinary value
                    for arg in &c.arguments.args {
                        if !holds_type_argument(arg) {
                            self.visit_expr(arg);
                        }
                    }
                    for kw in &c.arguments.keywords {
                        if !holds_type_argument(&kw.value) {
                            self.visit_expr(&kw.value);
                        }
                    }
                    return;
                }
            }
        }
        // lambda parameter annotations (basedpython supports typed lambdas)
        if let Expr::Lambda(l) = expr {
            if let Some(params) = l.parameters.as_deref() {
                self.visit_parameters(params);
            }
            self.visit_expr(l.body.as_ref());
            return;
        }
        walk_expr(self, expr);
    }
}

/// the type written in an argument of a subscript: `int` for `T=int` as for `int`, and the
/// unpacking `*Ts` for `*=*Ts`
pub(crate) fn keyword_field_value(argument: &Expr) -> &Expr {
    match argument {
        Expr::Named(named) if named.label().is_some() || named.target.is_starred_expr() => {
            &named.value
        }
        argument => argument,
    }
}

/// the arguments of a subscript written `[slice]`: the elements of an unparenthesized tuple, or
/// the whole slice
pub(crate) fn subscript_arguments(slice: &Expr) -> &[Expr] {
    match slice {
        Expr::Tuple(arguments) if !arguments.parenthesized => &arguments.elts,
        argument => std::slice::from_ref(argument),
    }
}

/// `argument`, where it is one of the `parameter_lists` of its subscript
/// ([`written_parameter_lists`])
pub(crate) fn parameter_list_in<'a>(
    argument: &Expr,
    parameter_lists: &[&'a ExprTuple],
) -> Option<&'a ExprTuple> {
    parameter_lists
        .iter()
        .copied()
        .find(|list| list.range() == argument.range())
}

/// the type of one parameter of a `Callable` parameter list written as a tuple, or `None` for
/// a variadic one, which python's list form has no place for: `int` for `int` and `name: int`
pub(crate) fn callable_parameter_type(parameter: &Expr) -> Option<&Expr> {
    match ParameterField::of(parameter) {
        ParameterField::Positional(ty) | ParameterField::Named { annotation: ty, .. } => Some(ty),
        ParameterField::Variadic { .. }
        | ParameterField::KeywordVariadic { .. }
        | ParameterField::Unpack(_)
        | ParameterField::KeywordUnpack(_) => None,
    }
}

fn name_matches(expr: &Expr, ident: &str) -> bool {
    match expr {
        Expr::Name(n) => n.id.as_str() == ident,
        Expr::Attribute(a) => a.attr.id.as_str() == ident,
        _ => false,
    }
}

fn is_cast_name(func: &Expr) -> bool {
    match func {
        Expr::Name(n) => n.id.as_str() == "cast",
        Expr::Attribute(a) => a.attr.id.as_str() == "cast",
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruff_python_parser::{Mode, ParseOptions, parse};

    fn collect_positions(source: &str) -> Vec<(String, TypePos)> {
        struct Collector(Vec<(String, TypePos)>);
        impl TypeExprVisitor for Collector {
            fn visit(&mut self, expr: &Expr, pos: TypePos) -> Recurse {
                self.0
                    .push((format!("{expr:?}").chars().take(40).collect(), pos));
                Recurse::Descend
            }
        }

        let parsed = parse(source, ParseOptions::from(Mode::Module)).unwrap();
        let module = parsed.syntax();
        let stmts = match module {
            ruff_python_ast::Mod::Module(m) => &m.body,
            ruff_python_ast::Mod::Expression(_) => return Vec::new(),
        };
        let mut c = Collector(Vec::new());
        walk_type_positions(stmts, None, &mut c);
        c.0
    }

    #[test]
    fn ann_assign_visits_root_then_subscript() {
        let positions = collect_positions("x: list[int]\n");
        assert!(!positions.is_empty(), "expected visits, got none");
        assert_eq!(positions[0].1, TypePos::Root);
    }

    #[test]
    fn function_return_visited_at_root() {
        let positions = collect_positions("def f() -> int: pass\n");
        assert!(positions.iter().any(|(_, p)| *p == TypePos::Root));
    }

    #[test]
    fn parameter_annotation_visited_at_root() {
        let positions = collect_positions("def f(x: int): pass\n");
        assert!(positions.iter().any(|(_, p)| *p == TypePos::Root));
    }

    #[test]
    fn annotated_first_arg_is_special_pos() {
        let positions = collect_positions("x: Annotated[int, meta]\n");
        assert!(positions.iter().any(|(_, p)| *p == TypePos::AnnotatedFirst));
    }

    #[test]
    fn value_assignment_not_a_type_position() {
        let positions = collect_positions("x = 1\n");
        assert!(positions.is_empty(), "non-type stmt should yield no visits");
    }
}
