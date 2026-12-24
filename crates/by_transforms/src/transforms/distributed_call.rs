//! a call solved once for each alternative of a union argument (basedpython)
//!
//! `f(x)` with `x: int | str` may be a `f[int]` for one value of `x` and a `f[str]` for another,
//! and a callee that is given its type arguments at runtime has to be told which. the argument is
//! tested against each alternative, by the same tests an `is` is lowered to, once every argument
//! has been evaluated:
//!
//! ```by
//! f(x)
//! ```
//!
//! →
//!
//! ```python
//! _by_overloaded(f, lambda _by_f, _by_0, /, **_by_k: _by_f[int] if isinstance(_by_0, int) else …)(x)
//! ```
//!
//! `(A[int] & A[str])(x)`, which spells the specializations out, is lowered the same way, and to
//! the one specialization its arguments fit where that is known

use std::collections::BTreeSet;

use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{Expr, ExprCall, Operator, PythonVersion, Stmt};
use ruff_text_size::{Ranged, TextRange};
use ty_python_semantic::{AlternativeTest, DistributedCallee, DistributedRow, python_str_literal};

use super::ast_driver::{Fragment, PassContext, TypeAwarePass};
use super::extension::passes_receiver_first;
use super::parametric_is::{PredicateNeeds, PredicateRuntime, ProbeStrictness, fragments_for_plan};
use super::repeated_underscore::WrittenNames;
use crate::functions::FunctionRecord;
use crate::type_info::TypeInfo;

/// the parameters of the lambda that picks a row. a test reads only these and names of types
const CALLEE: &str = "_by_f";
const KEYWORDS: &str = "_by_k";
/// what takes the receiver an extension method is passed ahead of the arguments the source writes
const RECEIVER: &str = "_by_r";

pub(crate) struct DistributedCallPass<'src> {
    written: WrittenNames<'src>,
    min_version: PythonVersion,
}

impl<'src> DistributedCallPass<'src> {
    pub(crate) fn new(written: WrittenNames<'src>, min_version: PythonVersion) -> Self {
        Self {
            written,
            min_version,
        }
    }
}

impl TypeAwarePass for DistributedCallPass<'_> {
    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut distributed = DistributedCalls {
            types,
            written: self.written,
            min_version: self.min_version,
            edits: Vec::new(),
            deletions: Vec::new(),
            runtimes: BTreeSet::new(),
            dispatches: false,
            specializes: false,
        };
        distributed.visit_body(stmts);
        if distributed.dispatches {
            ctx.runtime.insert(crate::runtime::OVERLOADED);
        }
        if distributed.specializes {
            ctx.runtime.insert(crate::runtime::SPECIALIZED);
        }
        for runtime in distributed.runtimes {
            ctx.runtime.extend(runtime.helpers().iter().copied());
        }
        ctx.template_edits.extend(distributed.edits);
        ctx.text_edits.extend(distributed.deletions);
    }
}

struct DistributedCalls<'a> {
    types: &'a dyn TypeInfo,
    written: WrittenNames<'a>,
    min_version: PythonVersion,
    edits: Vec<(TextRange, Vec<Fragment>)>,
    deletions: Vec<(TextRange, String)>,
    runtimes: BTreeSet<PredicateRuntime>,
    dispatches: bool,
    specializes: bool,
}

/// the specializations a callee written `A[int] & A[str]` names
fn operands(callee: &Expr) -> Vec<&Expr> {
    match callee {
        Expr::BinOp(binary) if binary.op == Operator::BitAnd => {
            let mut operands = operands(&binary.left);
            operands.push(&binary.right);
            operands
        }
        _ => vec![callee],
    }
}

impl DistributedCalls<'_> {
    fn lower(&mut self, call: &ExprCall, rows: Vec<DistributedRow>) {
        let operands = operands(&call.func);
        let explicit = operands.len() > 1;
        if let [row] = rows.as_slice()
            && row.tests.is_empty()
            && let DistributedCallee::Operand(index) = row.callee
            && let Some(operand) = operands.get(index)
        {
            // the others are deleted rather than left out of a template, which says that nothing
            // lowered inside them is wanted
            let (callee, chosen) = (call.func.range(), operand.range());
            for dropped in [
                TextRange::new(callee.start(), chosen.start()),
                TextRange::new(chosen.end(), callee.end()),
            ] {
                if !dropped.is_empty() {
                    self.deletions.push((dropped, String::new()));
                }
            }
            return;
        }
        self.dispatches = true;

        let mut frags = vec![Fragment::Lit("_by_overloaded(".to_owned())];
        if explicit {
            frags.push(Fragment::Lit("(".to_owned()));
            for (index, operand) in operands.iter().enumerate() {
                if index > 0 {
                    frags.push(Fragment::Lit(", ".to_owned()));
                }
                frags.push(Fragment::argument(operand));
            }
            frags.push(Fragment::Lit(")".to_owned()));
        } else {
            frags.push(Fragment::argument(&call.func));
        }
        frags.push(Fragment::Lit(", ".to_owned()));
        frags.push(Fragment::Function(
            "lambda".to_owned(),
            FunctionRecord::Helper,
        ));
        frags.push(Fragment::Lit(format!(" {CALLEE}, ")));
        if passes_receiver_first(self.types, &call.func) {
            frags.push(Fragment::Lit(format!("{RECEIVER}, ")));
        }
        for index in 0..call.arguments.args.len() {
            frags.push(Fragment::Lit(format!("_by_{index}, ")));
        }
        frags.push(Fragment::Lit(format!("/, **{KEYWORDS}: ")));
        for row in rows {
            match row.callee {
                DistributedCallee::Operand(index) => {
                    frags.push(Fragment::Lit(format!("{CALLEE}[{index}]")));
                }
                // every type argument is the default, which the callee supplies
                DistributedCallee::Specialized(None) => {
                    frags.push(Fragment::Lit(CALLEE.to_owned()));
                }
                DistributedCallee::Specialized(Some(specialization)) => {
                    let suffix = self.written.spelled(&specialization.suffix);
                    if specialization.through_helper {
                        self.specializes = true;
                        frags.push(Fragment::Lit(format!("_by_specialized({CALLEE}")));
                    } else {
                        frags.push(Fragment::Lit(CALLEE.to_owned()));
                    }
                    frags.push(Fragment::Code(suffix));
                }
            }
            frags.push(Fragment::Lit(" if ".to_owned()));
            for (index, (argument, test)) in row.tests.into_iter().enumerate() {
                if index > 0 {
                    frags.push(Fragment::Lit(" and ".to_owned()));
                }
                let plan = match test {
                    AlternativeTest::Value(plan) => plan,
                    AlternativeTest::TypeArgument {
                        parameter,
                        argument,
                    } => {
                        frags.push(Fragment::Lit(format!("{parameter} == ")));
                        frags.push(Fragment::Code(self.written.spelled(&argument)));
                        continue;
                    }
                };
                let value = match argument.checked_sub(call.arguments.args.len()) {
                    None => format!("_by_{argument}"),
                    Some(keyword) => {
                        let name = call
                            .arguments
                            .keywords
                            .get(keyword)
                            .and_then(|keyword| keyword.arg.as_ref())
                            .map_or("", |name| name.as_str());
                        format!("{KEYWORDS}[{}]", python_str_literal(name))
                    }
                };
                let mut needs = PredicateNeeds::default();
                frags.extend(fragments_for_plan(
                    self.types,
                    self.written,
                    plan,
                    &|_| Fragment::Code(value.clone()),
                    &call.func,
                    ProbeStrictness::Strict,
                    &mut needs,
                ));
                self.runtimes.extend(PredicateRuntime::used(&needs));
            }
            frags.push(Fragment::Lit(" else ".to_owned()));
        }
        frags.push(Fragment::Lit("None)".to_owned()));
        self.edits.push((call.func.range(), frags));
    }
}

impl<'ast> Visitor<'ast> for DistributedCalls<'_> {
    fn visit_annotation(&mut self, _expr: &'ast Expr) {}

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Call(call) = expr
            && let Some(rows) = self.types.distributed_call(call, self.min_version)
        {
            self.lower(call, rows);
        }
        walk_expr(self, expr);
    }
}
