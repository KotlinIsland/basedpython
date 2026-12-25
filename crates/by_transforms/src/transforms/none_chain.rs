use std::collections::BTreeSet;
use std::fmt::Write as _;

use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, ExprAttribute, ExprCall, ExprName, PythonVersion, Stmt, UnaryOp};
use ruff_python_trivia::{SimpleTokenKind, SimpleTokenizer};
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::callee_wrap::CalleeWrap;
use crate::runtime::Helper;
use crate::transforms::ast_driver::{Fragment, PassContext, TypeAwarePass};
use crate::transforms::extension::{
    backing_function_edit, extension_call_fragments, is_method, lone_generator_edit,
    member_reference_fragments, reaches_extension_method,
};
use crate::transforms::operand::Operand;
use crate::transforms::repeated_underscore::WrittenNames;
use crate::transforms::source_util::{parenthesized_end, temporary_name};
use crate::transforms::walrus_scope::WalrusRegions;
use crate::type_info::TypeInfo;
use ty_python_semantic::ExtensionAttributeInfo;
use ty_python_semantic::types::OptionalWrapperAccess;

/// rewrites `a?.b` to `(None if a is None else a.b)` and chains like `a?.b?.c`
/// to `(None if a is None else None if (__by_t_0__ := a.b) is None else __by_t_0__.c)`.
/// a `?!` is a link of the same chains, `a?!` being `(None if a is None else _force_unwrap(a))`
pub(crate) struct NoneChain<'src> {
    source: &'src str,
    types: &'src dyn TypeInfo,
    regions: &'src WalrusRegions,
    written: WrittenNames<'src>,
    min_version: PythonVersion,
    /// the name the `functools` module is imported under
    functools: String,
    template_edits: Vec<(TextRange, Vec<Fragment>)>,
    errors: Vec<String>,
    /// the imports the extension members a chain reads need
    imports: BTreeSet<String>,
    /// whether an extension member reference needs `functools.partial`
    needs_functools: bool,
    /// the runtime helpers the expansions read
    helpers: BTreeSet<Helper>,
}

/// How many temporaries a single expansion may need before it starts reusing
/// the last one — a chain nests one guard per `?.`, and ten is well past any
/// chain anyone writes
const TEMP_VARS: usize = 10;

/// The name a `?.` or `??` expansion walruses its receiver into.
pub(super) fn temp_var(written: WrittenNames<'_>, index: usize) -> String {
    temporary_name(written, "t", index)
}

fn pick_temp_var(written: WrittenNames<'_>, types: &dyn TypeInfo, anchor: &Expr) -> String {
    (0..TEMP_VARS)
        .map(|index| temp_var(written, index))
        .find(|name| types.is_unbound_at(name, anchor))
        .unwrap_or_else(|| temp_var(written, TEMP_VARS))
}

/// what a link of an optional chain does to the value it is applied to
#[derive(Clone, Copy)]
enum Step<'a> {
    /// `.name`, written `?.name` when the link is guarded
    Attribute(&'a ExprAttribute),
    /// `?!`, which force-unwraps the present value, reading the `.value` of a present value that
    /// is a wrapped optional
    Force { opens_wrapper: bool },
}

/// one link of an optional chain's attribute part
#[derive(Clone, Copy)]
struct Link<'a> {
    /// whether the link short-circuits on a `None` receiver: a `?.` or a `?!`
    guarded: bool,
    /// how a guarded link reaches the present value of its receiver, which for a wrapped
    /// optional (`int??`) is the runtime wrapper's `.value`
    access: OptionalWrapperAccess,
    step: Step<'a>,
}

/// the part of an optional chain the expansion writes: the receiver of its first guarded link,
/// and the links from there on, in source order. the first link is always guarded
struct Chain<'a> {
    base: &'a Expr,
    links: Vec<Link<'a>>,
}

/// the present value of the receiver `receiver` writes, reached the way `access` says
fn present_value(mut receiver: Vec<Fragment>, access: OptionalWrapperAccess) -> Vec<Fragment> {
    if access == OptionalWrapperAccess::Always {
        receiver.push(Fragment::Lit(".value".to_owned()));
    }
    receiver
}

/// the attribute part of the chain `expr` ends, when it has a guarded link: the `.name`, `?.name`
/// and `?!` links back to its first `?.` or `?!`
fn expand_chain<'a>(expr: &'a Expr, types: &dyn TypeInfo) -> Option<Chain<'a>> {
    let (receiver, step, guarded) = match expr {
        Expr::Attribute(attr) => (&*attr.value, Step::Attribute(attr), attr.optional),
        Expr::UnaryOp(unary) if unary.op == UnaryOp::ChainedForce => {
            let opens_wrapper = types.chained_force_opens_wrapper(&unary.operand);
            (&*unary.operand, Step::Force { opens_wrapper }, true)
        }
        _ => return None,
    };
    let access = if guarded {
        types.optional_wrapper_access(receiver)
    } else {
        OptionalWrapperAccess::Never
    };
    let link = Link {
        guarded,
        access,
        step,
    };
    match expand_chain(receiver, types) {
        Some(mut chain) => {
            chain.links.push(link);
            Some(chain)
        }
        None if guarded => Some(Chain {
            base: receiver,
            links: vec![link],
        }),
        None => None,
    }
}

/// the name `fragments` write, when they write nothing but a name
fn written_name(fragments: &[Fragment]) -> Option<&str> {
    match fragments {
        [Fragment::Lit(text)]
            if !text.is_empty() && text.chars().all(|c| c.is_alphanumeric() || c == '_') =>
        {
            Some(text)
        }
        _ => None,
    }
}

/// the trailers between `head` and `expr`, innermost first: the attributes, calls and subscripts
/// applied to the chain's attribute part
fn trailer_layers<'a>(expr: &'a Expr, head: &Expr, layers: &mut Vec<&'a Expr>) {
    if expr.range() == head.range() {
        return;
    }
    match expr {
        Expr::Attribute(attribute) => trailer_layers(&attribute.value, head, layers),
        Expr::Call(call) => trailer_layers(&call.func, head, layers),
        Expr::Subscript(subscript) => trailer_layers(&subscript.value, head, layers),
        _ => return,
    }
    layers.push(expr);
}

/// how many `(` the source writes in `range`
fn left_parentheses(source: &str, range: TextRange) -> usize {
    SimpleTokenizer::new(source, range)
        .filter(|token| token.kind() == SimpleTokenKind::LParen)
        .count()
}

/// writes `count` more `(` in front of `value`
fn open_groups(value: &mut Vec<Fragment>, count: usize) {
    if count > 0 {
        value.insert(0, Fragment::Lit("(".repeat(count)));
    }
}

impl NoneChain<'_> {
    /// builds a `None if ... is None else ...` chain from the chain's links, using walrus
    /// assignment to avoid evaluating compound intermediate expressions twice. the trailers
    /// between `head` and `expr` — the calls, subscripts and attributes applied to the chain's
    /// last access — pass through after the result, with `closing` ends of parentheses opened
    /// ahead of the chain among them
    ///
    /// returns fragments rather than text: a compound chain base is walrus-bound
    /// exactly once, and passing it through as a [`Fragment::Operand`] span lets
    /// sibling lowerings inside it (an extension call, a cast, …) materialize
    /// instead of being clobbered. only the first guard can carry the raw base —
    /// every later guard reads the temporary — and a name-only base
    /// has no interior for an edit to target, so the `Src` is needed exactly there
    ///
    /// where python refuses `:=` (see [`WalrusRegions`]), the guards from the first
    /// compound one on are written as the clauses of a comprehension instead, each
    /// binding the temporary as its variable — `([t.c for t in (a.b,) if t is not None
    /// for t in (t.d,) if t is not None] or [None])[0]` — which evaluates each guard
    /// once and stops at the first `None` the same way
    ///
    /// an extension member the chain reads, which the extension pass leaves to it, is written
    /// as its backing function applied to the receiver the chain has there, and a callee is
    /// written with its [`CalleeWrap`] around it
    fn build_expansion(
        &mut self,
        chain: &Chain<'_>,
        expr: &Expr,
        head: &Expr,
        temp: &str,
        closing: usize,
        walrus: bool,
    ) -> Vec<Fragment> {
        let base = chain.base.range();
        let mut fragments: Vec<Fragment> = Vec::new();
        let mut s = String::new();
        // what writes the value the next link reads
        let mut receiver = vec![Fragment::Lit(
            self.source[base.start().to_usize()..base.end().to_usize()].to_owned(),
        )];
        // the comprehension's clauses, once a compound guard has opened one
        let mut clauses: Vec<Fragment> = Vec::new();
        let mut layers = Vec::new();
        trailer_layers(expr, head, &mut layers);
        let mut layers = layers.as_slice();
        // the trailers the chain's last link takes in, when that is an extension method
        let mut head_taken = None;

        for (position, link) in chain.links.iter().enumerate() {
            if link.guarded {
                if let Some(name) = written_name(&receiver) {
                    let _ = write!(s, "None if {name} is None else ");
                } else if walrus {
                    let _ = write!(s, "None if ({temp} := ");
                    fragments.push(Fragment::Lit(std::mem::take(&mut s)));
                    if position == 0 {
                        fragments.push(Fragment::Operand(Operand::value(&base)));
                    } else {
                        fragments.append(&mut receiver);
                    }
                    s.push_str(") is None else ");
                    receiver = vec![Fragment::Lit(temp.to_owned())];
                } else {
                    if clauses.is_empty() {
                        s.push_str("([");
                    }
                    clauses.push(Fragment::Lit(format!(" for {temp} in (")));
                    if position == 0 {
                        clauses.push(Fragment::Operand(Operand::element(&base)));
                    } else {
                        clauses.append(&mut receiver);
                    }
                    clauses.push(Fragment::Lit(format!(",) if {temp} is not None")));
                    receiver = vec![Fragment::Lit(temp.to_owned())];
                }
                receiver = present_value(receiver, link.access);
            }
            let extension = match link.step {
                Step::Attribute(attribute) => self
                    .types
                    .extension_attribute_info(attribute)
                    .map(|info| (attribute, info)),
                Step::Force { .. } => None,
            };
            // the last link may be an extension method the first trailers specialize and call
            let taken = match &extension {
                Some((attribute, info)) if position + 1 == chain.links.len() => {
                    Taken::of(layers, attribute, info)
                }
                _ => None,
            };
            receiver = match &extension {
                Some((attribute, info)) => {
                    self.extension_access(attribute, info, &receiver, taken.as_ref())
                }
                None => self.apply(link.step, receiver),
            };
            if let Some(taken) = taken {
                layers = &layers[taken.layers..];
                head_taken = Some(taken);
            }
        }

        fragments.push(Fragment::Lit(std::mem::take(&mut s)));
        let mut value = receiver;
        // the parentheses opened ahead of the chain are written in front of the value as the
        // groups they open are reached: an extension trailer wraps its receiver in a call, which
        // takes in the groups around that receiver and leaves the ones around the call outside
        let mut opened = 0;
        // what the trailers write from here on passes through as source: after the call the
        // last link took in, the parentheses written around the callee
        let mut written = head.range().end();
        if let Some(taken) = &head_taken {
            opened += left_parentheses(
                self.source,
                TextRange::new(taken.callee.start(), head.range().start()),
            );
            written = taken.close(self.source, &mut value);
        }
        while let Some((layer, rest)) = layers.split_first() {
            layers = rest;
            if let Expr::Call(call) = layer
                && let Some(wrap) = CalleeWrap::of(call, self.types, self.written, self.min_version)
            {
                let callee_end =
                    parenthesized_end(self.source, &call.func, call.arguments.range().start());
                push_source(&mut value, written, callee_end);
                let around_callee = left_parentheses(
                    self.source,
                    TextRange::new(call.range().start(), head.range().start()),
                );
                open_groups(&mut value, around_callee - opened);
                opened = around_callee;
                self.helpers.extend(&wrap.helpers);
                value = wrap.around(value);
                written = callee_end;
                continue;
            }
            let Expr::Attribute(attribute) = layer else {
                continue;
            };
            let Some(info) = self.types.extension_attribute_info(attribute) else {
                continue;
            };
            push_source(&mut value, written, receiver_end(self.source, attribute));
            let around_receiver = left_parentheses(
                self.source,
                TextRange::new(attribute.range().start(), head.range().start()),
            );
            open_groups(&mut value, around_receiver - opened);
            opened = around_receiver;
            let taken = Taken::of(layers, attribute, &info);
            value = self.extension_access(attribute, &info, &value, taken.as_ref());
            written = match taken {
                Some(taken) => {
                    layers = &layers[taken.layers..];
                    opened += left_parentheses(
                        self.source,
                        TextRange::new(taken.callee.start(), attribute.range().start()),
                    );
                    taken.close(self.source, &mut value)
                }
                None => attribute.range().end(),
            };
        }
        open_groups(&mut value, closing - opened);
        push_source(&mut value, written, expr.range().end());
        fragments.append(&mut value);
        if !clauses.is_empty() {
            fragments.extend(clauses);
            fragments.push(Fragment::Lit("] or [None])[0]".to_owned()));
        }
        fragments
    }

    /// the link `step`, which reads no extension member, applied to the value `receiver` writes
    fn apply(&mut self, step: Step<'_>, mut receiver: Vec<Fragment>) -> Vec<Fragment> {
        match step {
            Step::Force { opens_wrapper } => {
                self.helpers.insert(crate::runtime::FORCE_UNWRAP);
                let mut forced = vec![Fragment::Lit("_force_unwrap(".to_owned())];
                forced.append(&mut receiver);
                forced.push(Fragment::Lit(
                    if opens_wrapper { ").value" } else { ")" }.to_owned(),
                ));
                forced
            }
            Step::Attribute(attribute) => {
                receiver.push(Fragment::Lit(format!(".{}", attribute.attr)));
                receiver
            }
        }
    }

    /// the extension member `info` read off the value `receiver` writes at `attribute`, with the
    /// trailers it takes in
    fn extension_access(
        &mut self,
        attribute: &ExprAttribute,
        info: &ExtensionAttributeInfo,
        receiver: &[Fragment],
        taken: Option<&Taken<'_>>,
    ) -> Vec<Fragment> {
        if let Some(import) = &info.import {
            self.imports.insert(import.statement());
        }
        let function = match taken {
            Some(taken) => {
                self.template_edits
                    .push(backing_function_edit(attribute.range(), info));
                if let Some(call) = taken.call {
                    self.template_edits
                        .extend(lone_generator_edit(&call.arguments));
                    return extension_call_fragments(
                        self.written,
                        info,
                        taken.callee,
                        receiver,
                        call.arguments.range(),
                    );
                }
                Fragment::Callee(taken.callee)
            }
            None => Fragment::Lit(info.function.clone()),
        };
        let (fragments, needs_functools) =
            member_reference_fragments(info, function, receiver, &self.functools, self.written);
        self.needs_functools |= needs_functools;
        fragments
    }
}

/// the trailers written as a part of the extension method they follow: the subscript that names
/// its type arguments, and its call
struct Taken<'a> {
    /// what is called or bound: the access of the method, or the subscript of it
    callee: TextRange,
    call: Option<&'a ExprCall>,
    /// how many trailers there are
    layers: usize,
}

impl<'a> Taken<'a> {
    /// the trailers `attribute`, which reads the extension member `info`, takes from `layers`,
    /// those that follow it
    fn of(
        layers: &[&'a Expr],
        attribute: &ExprAttribute,
        info: &ExtensionAttributeInfo,
    ) -> Option<Self> {
        if !is_method(info) {
            return None;
        }
        let mut callee = attribute.range();
        let mut taken = 0;
        if let Some(Expr::Subscript(subscript)) = layers.first()
            && subscript.value.range() == callee
        {
            callee = subscript.range();
            taken += 1;
        }
        let call = match layers.get(taken) {
            Some(Expr::Call(call)) if call.func.range() == callee => Some(call),
            _ => None,
        };
        taken += usize::from(call.is_some());
        (taken > 0).then_some(Self {
            callee,
            call,
            layers: taken,
        })
    }

    /// writes the ends of the parentheses around the callee of the call after it, whose opening
    /// ones the chain writes in front, and says where the source goes on
    ///
    /// they are written rather than passed through, as what a lowering puts at the end of the
    /// callee belongs to the callee
    fn close(&self, source: &str, value: &mut Vec<Fragment>) -> TextSize {
        let Some(call) = self.call else {
            return self.callee.end();
        };
        let around = TextRange::new(self.callee.end(), call.arguments.range().start());
        let closing = SimpleTokenizer::new(source, around)
            .filter(|token| token.kind() == SimpleTokenKind::RParen)
            .count();
        if closing > 0 {
            value.push(Fragment::Lit(")".repeat(closing)));
        }
        call.range().end()
    }
}

/// where the source `attribute`'s value is written in ends, the parentheses around it included
/// and the trivia before the `.` left out
fn receiver_end(source: &str, attribute: &ExprAttribute) -> TextSize {
    SimpleTokenizer::new(
        source,
        TextRange::new(
            attribute.value.range().end(),
            attribute.attr.range().start(),
        ),
    )
    .take_while(|token| token.kind() != SimpleTokenKind::Dot)
    .filter(|token| token.kind() == SimpleTokenKind::RParen)
    .last()
    .map_or(attribute.value.range().end(), |token| token.end())
}

/// appends the source from `start` to `end` to `value`, through which the edits inside it apply
fn push_source(value: &mut Vec<Fragment>, start: TextSize, end: TextSize) {
    if start < end {
        value.push(Fragment::Src(TextRange::new(start, end)));
    }
}

/// the expression whose attribute part is the chain at the base of `expr`, with that chain,
/// when `expr` is a link of an optional chain.
///
/// a chain runs from its first `?.` or `?!` out through the trailers applied to it — `.attr`,
/// `(...)`, `[...]`. only the attribute part expands; the trailers stay source
fn chain_head<'a>(expr: &'a Expr, types: &dyn TypeInfo) -> Option<(&'a Expr, Chain<'a>)> {
    if let Some(chain) = expand_chain(expr, types) {
        return Some((expr, chain));
    }
    match expr {
        Expr::Attribute(attribute) => chain_head(&attribute.value, types),
        Expr::Call(call) => chain_head(&call.func, types),
        Expr::Subscript(subscript) => chain_head(&subscript.value, types),
        _ => None,
    }
}

/// whether [`NoneChain`] writes what goes around `callee`, a link of an optional chain. an
/// extension method's callee passes through the expansion as source, so the lowering that wraps
/// it does so with an edit of its own
pub(crate) fn chain_writes_callee(callee: &Expr, types: &dyn TypeInfo) -> bool {
    chain_head(callee, types).is_some() && !reaches_extension_method(types, callee)
}

pub(crate) struct NoneChainPass<'src> {
    source: &'src str,
    min_version: PythonVersion,
}

impl<'src> NoneChainPass<'src> {
    pub(crate) fn new(source: &'src str, min_version: PythonVersion) -> Self {
        Self {
            source,
            min_version,
        }
    }
}

impl TypeAwarePass for NoneChainPass<'_> {
    fn lowering(&self) -> Option<super::ast_driver::Lowering> {
        Some(super::ast_driver::Lowering::NoneChain)
    }

    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let written = WrittenNames::new(self.source);
        let mut inner = NoneChain {
            source: self.source,
            types,
            regions: &ctx.walrus_regions,
            written,
            min_version: self.min_version,
            functools: written.imported_module("functools"),
            template_edits: Vec::new(),
            errors: Vec::new(),
            imports: BTreeSet::new(),
            needs_functools: false,
            helpers: BTreeSet::new(),
        };
        for stmt in stmts {
            inner.visit_stmt(stmt);
        }
        ctx.runtime.extend(inner.helpers);
        if inner.needs_functools {
            ctx.required_imports
                .push(written.import_module("functools"));
        }
        ctx.required_imports.extend(inner.imports);
        ctx.template_edits.extend(inner.template_edits);
        ctx.errors.extend(inner.errors);
    }
}

impl NoneChain<'_> {
    /// where python refuses `:=` the trailers move into the comprehension that binds
    /// the chain's temporary. a name they read in a class body's own scope — from a
    /// comprehension's first iterable there — then no longer sees what the class body
    /// bound, and would fail or quietly read a module-level name of the same name.
    /// such a chain is refused rather than lowered
    fn refuse_class_body_names(&mut self, expr: &Expr, head: &Expr) {
        struct Names<'a>(Vec<&'a ExprName>);
        impl<'a> Visitor<'a> for Names<'a> {
            fn visit_expr(&mut self, expr: &'a Expr) {
                if let Expr::Name(name) = expr {
                    self.0.push(name);
                }
                walk_expr(self, expr);
            }
        }
        let mut names = Names(Vec::new());
        trailer_operands(expr, head, &mut |operand| names.visit_expr(operand));
        // a reference ty did not place may be one, so it is refused too
        if let Some(name) = names
            .0
            .into_iter()
            .find(|name| self.types.reads_class_scope_binding(name) != Some(false))
        {
            let line = self.source[..usize::from(expr.range().start())]
                .matches('\n')
                .count()
                + 1;
            self.errors.push(format!(
                "the `?.` chain on line {line} cannot be lowered: it is in a comprehension's \
                 first iterable in a class body, where python refuses `:=`, and the \
                 comprehension that holds its value instead would not see the class body's \
                 `{}`",
                name.id
            ));
        }
    }

    /// visit the sub-expressions of the trailers between `head` and `expr` — the parts that
    /// pass through as source and so can carry chains of their own. `head`'s own links are
    /// rendered from its expansion, not walked
    fn visit_trailers<'a>(&mut self, expr: &'a Expr, head: &'a Expr) {
        trailer_operands(expr, head, &mut |operand| self.visit_expr(operand));
    }
}

/// calls `visit` on each operand of the trailers between `head` and `expr`: the
/// arguments of a call, the index of a subscript
fn trailer_operands<'a>(expr: &'a Expr, head: &'a Expr, visit: &mut impl FnMut(&'a Expr)) {
    if expr.range() == head.range() {
        return;
    }
    match expr {
        Expr::Attribute(attribute) => trailer_operands(&attribute.value, head, visit),
        Expr::Call(call) => {
            trailer_operands(&call.func, head, visit);
            for arg in &*call.arguments.args {
                visit(arg);
            }
            for keyword in &*call.arguments.keywords {
                visit(&keyword.value);
            }
        }
        Expr::Subscript(subscript) => {
            trailer_operands(&subscript.value, head, visit);
            visit(&subscript.slice);
        }
        _ => {}
    }
}

impl<'ast> Visitor<'ast> for NoneChain<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        // top-down, so the first link of a chain we reach is its outermost: the edit spans
        // the whole chain, not just the `?.` access. a conditional binds looser than every
        // operator, so an expansion that stopped at the access would regroup whatever
        // followed into its `else` branch — `not a?.b` would yield `a.b`, and
        // `[i for i in a?.b]` would not even parse. the parentheses keep the emitted tree
        // the one that was parsed
        if let Some((head, chain)) = chain_head(expr, self.types) {
            let temp = pick_temp_var(self.written, self.types, expr);
            // the trailers close the parentheses the source opened ahead of the chain
            let closing = left_parentheses(
                self.source,
                TextRange::new(expr.range().start(), head.range().start()),
            );
            let walrus = self.regions.allows(expr.range());
            if !walrus {
                self.refuse_class_body_names(expr, head);
            }
            let mut fragments = vec![Fragment::Lit("(".to_owned())];
            fragments.extend(self.build_expansion(&chain, expr, head, &temp, closing, walrus));
            fragments.push(Fragment::Lit(")".to_owned()));
            self.template_edits.push((expr.range(), fragments));
            // the base passes through as source, so a chain or a `??` inside it
            // lowers on its own
            self.visit_expr(chain.base);
            self.visit_trailers(expr, head);
            return;
        }
        walk_expr(self, expr);
    }
}

#[cfg(test)]
mod tests {
    use crate::python_passthrough::unchanged;
    use crate::{Config, transpile};

    fn check(input: &str, expected: &str) {
        assert_eq!(
            transpile(input, &Config::test_default()).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    #[test]
    fn wrapped_base_unwraps_value() {
        // `?.` on a wrapped optional reads the present value through the
        // runtime wrapper: the guard tests the wrapper, the access goes
        // through `.value`
        let out = transpile(
            "def g() -> int??:\n    return Some(5)\nw = g()\nx = w?.bit_length\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("x = (None if w is None else w.value.bit_length)\n"),
            "got: {out}"
        );
    }

    #[test]
    fn basic_chain() {
        check("x = a?.b\n", "x = (None if a is None else a.b)\n");
    }

    #[test]
    fn double_chain() {
        check(
            "x = a?.a?.b\n",
            "x = (None if a is None else None if (__by_t_0__ := a.a) is None else __by_t_0__.b)\n",
        );
    }

    #[test]
    fn double_chain_t_taken() {
        check(
            "__by_t_0__ = 1\nx = a?.a?.b\n",
            "__by_t_0__ = 1\nx = (None if a is None else None if (__by_t_0__2 := a.a) is None else __by_t_0__2.b)\n",
        );
    }

    #[test]
    fn triple_chain() {
        check(
            "x = a?.b?.c?.d\n",
            "x = (None if a is None else None if (__by_t_0__ := a.b) is None else None if (__by_t_0__ := __by_t_0__.c) is None else __by_t_0__.d)\n",
        );
    }

    #[test]
    fn mixed_chain() {
        check("x = a?.b.c\n", "x = (None if a is None else a.b.c)\n");
    }

    #[test]
    fn optional_after_plain_attr() {
        check(
            "x = a.b?.c\n",
            "x = (None if (__by_t_0__ := a.b) is None else __by_t_0__.c)\n",
        );
    }

    // the edit spans the whole chain — the `?.` access plus the trailers applied to it — and
    // parenthesizes it, so the emitted tree is the one that was parsed. the trailers pass
    // through as source, so chains nested in them still expand on their own

    #[test]
    fn call_on_chain() {
        check("x = a?.b()\n", "x = (None if a is None else a.b())\n");
    }

    #[test]
    fn call_on_double_chain() {
        check(
            "x = a?.b?.c()\n",
            "x = (None if a is None else None if (__by_t_0__ := a.b) is None else __by_t_0__.c())\n",
        );
    }

    #[test]
    fn call_with_args_on_chain() {
        check(
            "x = a?.b(1, k=2)\n",
            "x = (None if a is None else a.b(1, k=2))\n",
        );
    }

    #[test]
    fn chain_in_call_argument_expands_separately() {
        // the outer edit replaces only `a?.b`, so a chain nested in an argument is a
        // non-overlapping edit of its own rather than text copied verbatim
        check(
            "x = a?.b(c?.d)\n",
            "x = (None if a is None else a.b((None if c is None else c.d)))\n",
        );
    }

    #[test]
    fn trailers_after_call_on_chain() {
        check(
            "x = a?.b().c[0]\n",
            "x = (None if a is None else a.b().c[0])\n",
        );
    }

    #[test]
    fn subscript_on_chain() {
        check("x = a?.b[0]\n", "x = (None if a is None else a.b[0])\n");
    }

    #[test]
    fn call_on_chain_with_coalesce() {
        check(
            "x = a?.b() ?? c\n",
            "x = __by_t_0__ if (__by_t_0__ := (None if a is None else a.b())) is not None else c\n",
        );
    }

    // a conditional binds looser than every operator, so an expansion that stopped at the
    // `?.` access regrouped whatever followed into its `else` branch. each of these was
    // wrong before the chain got its own parentheses — silently, in code ty accepts

    #[test]
    fn operand_of_a_binary_op() {
        // was `None if a is None else a.b + 1` — the `+ 1` moved inside the else
        check("x = a?.b + 1\n", "x = (None if a is None else a.b) + 1\n");
    }

    #[test]
    fn operand_of_a_unary_op() {
        // was `-None if a is None else a.b`, which evaluates `-None` and raises
        check("x = -a?.b\n", "x = -(None if a is None else a.b)\n");
    }

    #[test]
    fn operand_of_not() {
        // was `not None if a is None else a.b`, which yields `a.b` — not `not a.b`
        check("x = not a?.b\n", "x = not (None if a is None else a.b)\n");
    }

    #[test]
    fn operand_of_a_comparison() {
        // was `None if a is None else a.b == z`, yielding `None` rather than `None == z`
        check("x = a?.b == z\n", "x = (None if a is None else a.b) == z\n");
    }

    #[test]
    fn body_of_a_conditional() {
        // was `None if a is None else a.b if z else w`, which ignored `z` entirely
        check(
            "x = a?.b if z else w\n",
            "x = (None if a is None else a.b) if z else w\n",
        );
    }

    #[test]
    fn test_of_a_conditional() {
        // an unparenthesized conditional is not a valid `if` test — this did not parse
        check(
            "x = z if a?.b else w\n",
            "x = z if (None if a is None else a.b) else w\n",
        );
    }

    #[test]
    fn comprehension_iterable() {
        // an unparenthesized conditional is not a valid comprehension iterable — this did
        // not parse
        check(
            "x = [i for i in a?.b]\n",
            "x = [i for i in (None if a is None else a.b)]\n",
        );
    }

    #[test]
    fn delimited_positions_stay_correct() {
        check("x = [a?.b]\n", "x = [(None if a is None else a.b)]\n");
        check("x = z[a?.b]\n", "x = z[(None if a is None else a.b)]\n");
    }

    /// a chain's base passes through as source, so a chain inside it, behind a call,
    /// lowers on its own
    #[test]
    fn chain_through_a_call() {
        check(
            "x = a?.b()?.c\n",
            "x = (None if (__by_t_0__ := (None if a is None else a.b())) is None else __by_t_0__.c)\n",
        );
    }

    /// python refuses `:=` in a comprehension's iterable, so the guards are the clauses
    /// of a comprehension there, binding the temporary as its variable
    #[test]
    fn chain_in_a_comprehension_iterable() {
        check(
            "x = [i for i in f()?.b?.c(1)]\n",
            "x = [i for i in (([__by_t_0__.c(1) for __by_t_0__ in (f(),) if __by_t_0__ is not None for __by_t_0__ in (__by_t_0__.b,) if __by_t_0__ is not None] or [None])[0])]\n",
        );
        check(
            "x = [i for i in a?.b?.c]\n",
            "x = [i for i in (None if a is None else ([__by_t_0__.c for __by_t_0__ in (a.b,) if __by_t_0__ is not None] or [None])[0])]\n",
        );
    }

    /// moving the trailers into that comprehension would take them out of a class
    /// body's scope, so a name the class body binds there is refused
    #[test]
    fn class_body_name_in_a_moved_trailer_is_refused() {
        let err = transpile(
            "class C:\n    k = 1\n    x = [i for i in f()?.g(k)]\n",
            &Config::test_default(),
        )
        .unwrap_err();
        assert!(
            err.contains("the `?.` chain on line 3 cannot be lowered") && err.contains("`k`"),
            "got: {err}"
        );
    }

    /// a builtin, a module-level name and an enclosing function's local resolve the
    /// same from the comprehension, so a chain reading them is lowered
    #[test]
    fn a_name_the_class_body_does_not_bind_is_lowered() {
        for source in [
            "class C:\n    x = [i for i in f()?.g(len)]\n",
            "k = 1\nclass C:\n    x = [i for i in f()?.g(k)]\n",
            "def outer():\n    k = 3\n    class C:\n        x = [i for i in f()?.g(k)]\n    return C\n",
            "class C:\n    x = [i for i in f()?.g(k)]\n    k = 1\n",
        ] {
            transpile(source, &Config::test_default())
                .unwrap_or_else(|err| panic!("refused {source:?}: {err}"));
        }
    }

    /// the lowered body of the single statement `x = ...` of `input`, past the runtime
    /// helpers a `?!` brings in
    fn lowered_assignment(input: &str) -> String {
        let out = transpile(input, &Config::test_default()).unwrap();
        out.lines()
            .find(|line| line.starts_with("x = "))
            .unwrap_or_else(|| panic!("no assignment in: {out}"))
            .to_owned()
    }

    #[test]
    fn chained_force() {
        assert_eq!(
            lowered_assignment("x = a?!\n"),
            "x = (None if a is None else _force_unwrap(a))"
        );
    }

    #[test]
    fn chained_force_runs_to_the_end_of_its_trailers() {
        assert_eq!(
            lowered_assignment("x = a?!.b()[0]\n"),
            "x = (None if a is None else _force_unwrap(a).b()[0])"
        );
    }

    #[test]
    fn chained_force_after_an_optional_attribute() {
        assert_eq!(
            lowered_assignment("x = a?.b?!\n"),
            "x = (None if a is None else None if (__by_t_0__ := a.b) is None else _force_unwrap(__by_t_0__))"
        );
        assert_eq!(
            lowered_assignment("x = f()?!?.b\n"),
            "x = (None if (__by_t_0__ := f()) is None else None if (__by_t_0__ := _force_unwrap(__by_t_0__)) is None else __by_t_0__.b)"
        );
    }

    /// a plain `!` after a chain applies to the whole chain
    #[test]
    fn force_unwrap_of_a_chained_force() {
        assert_eq!(
            lowered_assignment("x = a?!!\n"),
            "x = _force_unwrap((None if a is None else _force_unwrap(a)))"
        );
    }

    #[test]
    fn chained_force_of_a_wrapped_optional_unwraps_value() {
        let out = transpile(
            "def g() -> int??:\n    return Some(5)\nw = g()\nx = w?!\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("x = (None if w is None else _force_unwrap(w.value))\n"),
            "got: {out}"
        );
        assert!(out.contains("def _force_unwrap("), "got: {out}");
    }

    #[test]
    fn chain_over_an_aliased_wrapped_optional_unwraps_value() {
        let out = transpile(
            "type W = int??\ndef f(w: W):\n    return w?.bit_length()\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("return (None if w is None else w.value.bit_length())\n"),
            "got: {out}"
        );
    }

    #[test]
    fn extension_members_through_a_chain() {
        let out = transpile(
            "extension int:\n    def double(self) -> int:\n        return self * 2\n\n\
             def f(s: str?):\n    return (s?.count(\"a\").double(), s?.index(\"a\")?.double())\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains(
                "return ((None if s is None else _by_ext__int__double(s.count(\"a\"))), \
                 (None if (__by_t_0__ := (None if s is None else s.index(\"a\"))) is None \
                 else _by_ext__int__double(__by_t_0__)))\n"
            ),
            "got: {out}"
        );
    }

    #[test]
    fn parentheses_around_extension_trailers_close_where_written() {
        let out = transpile(
            "extension int:\n    def double(self) -> int:\n        return self * 2\n\n\
             def f(n: int?):\n    return ((n?.double()  .  double()).__add__(1)).__neg__()\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains(
                "return (None if n is None else \
                 ((_by_ext__int__double(_by_ext__int__double(n))).__add__(1)).__neg__())\n"
            ),
            "got: {out}"
        );
    }

    #[test]
    fn python_unchanged() {
        unchanged("x = None if a is None else a.b\n");
    }
}
