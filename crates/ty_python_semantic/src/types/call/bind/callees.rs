//! basedpython: the functions a call may run, with what it solves the type parameters of each to

use itertools::Itertools as _;

use super::{Bindings, CallableItem};
use crate::Db;
use crate::types::ProgramEnvironment;
use crate::types::function::FunctionType;
use crate::types::generics::Specialization;
use crate::types::{Type, reified_infer};

/// one of the callables a call may run: there are several where the callee is a union, as in
/// `(a if c else b)(x)`, or is looked up on one
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub struct CalledFunction<'db> {
    /// the type of the callable itself, or of the instance whose `__call__` it is
    pub(crate) callee: Type<'db>,
    /// the function that runs, or `None` where it is one no specialization could be given to
    pub(crate) function: Option<FunctionType<'db>>,
    /// the function is the `__call__` of the value that is called
    pub(crate) through_instance: bool,
}

impl<'db> CalledFunction<'db> {
    /// a function or a bound method that is called by name
    pub(crate) fn direct(db: &'db dyn Db, callee: Type<'db>) -> Self {
        Self {
            callee,
            function: reified_infer::generic_call_target(db, callee),
            through_instance: false,
        }
    }

    pub(crate) fn is_generic(&self, db: &'db dyn Db) -> bool {
        self.function.is_some_and(|function| {
            function
                .signature(db)
                .overloads
                .first()
                .is_some_and(|overload| overload.generic_context.is_some())
        })
    }
}

/// what a call solved the type parameters of each callable it may run to
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct CalleeSolutions<'db> {
    /// a callable has no solution where it is not generic, or where the solution substitutes
    /// nothing
    #[returns(deref)]
    pub(crate) callees: Box<[(CalledFunction<'db>, Option<Specialization<'db>>)]>,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for CalleeSolutions<'_> {}

impl<'db> Bindings<'db> {
    /// each callable the call may run
    pub(crate) fn called_functions(&self, db: &'db dyn Db) -> Vec<CalledFunction<'db>> {
        self.iter_callable_items()
            .map(|item| item.called_function(db))
            .collect()
    }

    /// what the call solved each callable it may run to, or `None` if none of them is generic
    pub(crate) fn callee_solutions(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<CalleeSolutions<'db>> {
        let callees = self.called_functions(db);
        if !callees.iter().any(|callee| callee.is_generic(db)) {
            return None;
        }
        let solutions = self.iter_callable_items().map(|item| {
            let (_, binding) = item.callable().matching_overloads().exactly_one().ok()?;
            binding
                .merged_specialization(db, env)
                .filter(|specialization| !specialization.substitutes_nothing(db))
        });
        Some(CalleeSolutions::new(
            db,
            callees.into_iter().zip(solutions).collect::<Box<[_]>>(),
        ))
    }
}

impl<'db> CallableItem<'db> {
    fn called_function(&self, db: &'db dyn Db) -> CalledFunction<'db> {
        let callable = self.callable();
        match self {
            CallableItem::Regular(_) => CalledFunction {
                callee: callable.callable_type,
                function: reified_infer::generic_call_target(db, callable.signature_type),
                through_instance: callable.is_implicitly_invoked,
            },
            CallableItem::Constructor(_) => CalledFunction {
                callee: callable.callable_type,
                function: None,
                through_instance: false,
            },
        }
    }
}
