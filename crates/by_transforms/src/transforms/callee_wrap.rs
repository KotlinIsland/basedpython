//! what a lowering writes around the callee of a call, as in `_by_specialized(k.m, int)(x)`
//!
//! the pass that lowers the call writes it, except around a link of an optional chain. the
//! expansion of `k?.m(x)` writes the `k.m` that is called itself, `(None if k is None else
//! k.m(x))`, so [`none_chain`](super::none_chain) also writes what goes around it

use std::collections::BTreeSet;

use ruff_python_ast::{ExprCall, PythonVersion};

use super::ast_driver::Fragment;
use super::repeated_underscore::WrittenNames;
use super::{distributed_call, reified_generic};
use crate::runtime::Helper;
use crate::type_info::TypeInfo;

pub(crate) struct CalleeWrap {
    pub(crate) before: String,
    pub(crate) after: Vec<Fragment>,
    /// the runtime helpers `before` and `after` read
    pub(crate) helpers: BTreeSet<Helper>,
}

impl CalleeWrap {
    pub(crate) fn of(
        call: &ExprCall,
        types: &dyn TypeInfo,
        written: WrittenNames<'_>,
        min_version: PythonVersion,
    ) -> Option<Self> {
        distributed_call::callee_wrap(call, types, written, min_version)
            .or_else(|| reified_generic::callee_wrap(call, types, written, min_version))
    }

    /// `callee` with this written around it
    pub(crate) fn around(self, mut callee: Vec<Fragment>) -> Vec<Fragment> {
        callee.insert(0, Fragment::Lit(self.before));
        callee.extend(self.after);
        callee
    }
}
