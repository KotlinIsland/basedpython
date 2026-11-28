//! the name a `parametrize` mark passes each value of its parameter sets by, for an editor to show
//! beside the value
//!
//! ```py
//! @pytest.mark.parametrize("base, square", [(2, 4), pytest.param(3, 9, id="three")])
//! ```
//!
//! passes `2` and `3` as `base`, and `4` and `9` as `square`

use ruff_python_ast::{self as ast, name::Name};
use ruff_text_size::TextRange;
use ty_module_resolver::KnownModule;

use crate::types::ProgramEnvironment;
use crate::types::tuple::TupleLength;
use crate::{HasType, SemanticModel};

use super::{is_known_module_symbol, parametrize_call_typed, parametrize_written_names};

/// a call of `pytest.mark.parametrize` whose names are read, wherever it is written: a test's or a
/// class's decorator, a `pytestmark`, or a variable a mark is kept in
pub struct ParametrizeMark<'ast> {
    /// the `argnames` argument
    pub argnames: &'ast ast::Expr,
    /// the `argvalues` argument, when one is passed
    pub argvalues: Option<&'ast ast::Expr>,
    names: Vec<ParametrizedName>,
    /// the parameter sets `argvalues` writes, where each holds one value for each name: empty when
    /// `argvalues` is not a list or tuple display, and when the mark passes each set whole, as it
    /// does a mark of one name written as a string
    parameter_sets: &'ast [ast::Expr],
}

/// a name of a `parametrize` mark, with where its `argnames` writes it
pub struct ParametrizedName {
    pub name: Name,
    pub range: TextRange,
}

/// the `parametrize` mark `call` makes, `None` where it is any other call or the mark's names are
/// not read
pub fn parametrize_mark<'ast>(
    model: &SemanticModel<'_>,
    call: &'ast ast::ExprCall,
) -> Option<ParametrizeMark<'ast>> {
    let db = model.db();
    let env = model.program_environment();
    let marker = parametrize_call_typed(db, &env, call, &|expression| {
        expression.inferred_type(model)
    })?;
    let names: Vec<ParametrizedName> = parametrize_written_names(marker.argnames)?
        .into_iter()
        .map(|(name, range)| ParametrizedName { name, range })
        .collect();
    // pytest passes each parameter set of a mark of one name written as a string whole, as the
    // value of that name, and unpacks the set of any other mark, one value for each name
    // (`ParameterSet._parse_parametrize_args`). a string of one name ending in a comma is unpacked
    // since pytest 9.1 and passed whole before it, so its sets are not read either
    let unpacks_sets = names.len() > 1 || !marker.argnames.is_string_literal_expr();
    let parameter_sets = match marker.argvalues {
        Some(ast::Expr::List(list)) if unpacks_sets => &list.elts[..],
        Some(ast::Expr::Tuple(tuple)) if unpacks_sets => &tuple.elts[..],
        _ => &[],
    };
    Some(ParametrizeMark {
        argnames: marker.argnames,
        argvalues: marker.argvalues,
        names,
        parameter_sets,
    })
}

impl<'ast> ParametrizeMark<'ast> {
    /// the parameter sets whose values [`Self::values`] names
    pub fn parameter_sets(&self) -> &'ast [ast::Expr] {
        self.parameter_sets
    }

    /// each value `set`, one of [`Self::parameter_sets`], writes, with the name the mark passes it
    /// by: the elements of a tuple or list display, and the positional values of a `pytest.param`
    ///
    /// a value is named while the values before it line up with the names: an unpacked value
    /// takes as many names as the checker knows it holds values, and the values after one whose
    /// length is not known are not named, nor are the values past the last name
    pub fn values(
        &self,
        model: &SemanticModel<'_>,
        set: &'ast ast::Expr,
    ) -> Vec<(&'ast ast::Expr, &ParametrizedName)> {
        let db = model.db();
        let env = model.program_environment();
        let elements: &'ast [ast::Expr] = match set {
            ast::Expr::Tuple(tuple) => &tuple.elts,
            ast::Expr::List(list) => &list.elts,
            ast::Expr::Call(call) if is_pytest_param(model, &env, &call.func) => {
                &call.arguments.args
            }
            _ => return Vec::new(),
        };
        let mut names = self.names.iter();
        let mut values = Vec::new();
        for element in elements {
            if let ast::Expr::Starred(starred) = element {
                let length = starred
                    .value
                    .inferred_type(model)
                    .and_then(|ty| ty.try_iterate(db, &env).ok())
                    .and_then(|spec| match spec.len() {
                        TupleLength::Fixed(length) => Some(length),
                        TupleLength::Variable(..) => None,
                    });
                let Some(length) = length else {
                    break;
                };
                if names.by_ref().take(length).count() < length {
                    break;
                }
                continue;
            }
            let Some(name) = names.next() else {
                break;
            };
            values.push((element, name));
        }
        values
    }
}

/// whether `callee` is `pytest.param`
fn is_pytest_param<'db>(
    model: &SemanticModel<'db>,
    env: &ProgramEnvironment<'db>,
    callee: &ast::Expr,
) -> bool {
    callee.inferred_type(model).is_some_and(|callee| {
        is_known_module_symbol(model.db(), env, callee, KnownModule::Pytest, "param")
    })
}
