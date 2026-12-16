//! the boundary between what pytest support answers at a definition's home and what it reads off
//! the whole project
//!
//! a body is typed from its home alone: its module, its enclosing classes, the conftests above it
//! and the session's plugins. what pytest does with it anywhere else is read by the check pass and
//! the editor, never by inference, so no project-wide read joins the bodies of a project into one
//! salsa cycle. [`HomeComputation`] marks a computation that must stay at home, and every call of
//! a project-wide query asserts, in a build with debug assertions, that none is under way on the
//! thread ([`assert_outside_home`]): each such query is a tracked function reached only through a
//! plain function that asserts first, so a call whose answer salsa already holds is checked too

#[cfg(debug_assertions)]
use std::cell::RefCell;

#[cfg(debug_assertions)]
thread_local! {
    /// the computations under way on this thread that must stay at home, innermost last
    static HOME_COMPUTATIONS: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
}

/// a computation under way that must answer from a definition's home, for as long as it lives
///
/// an inference builder enters one, as does every tracked query of pytest support that inference
/// may reach. a home query counts as well as inference does, because salsa computes a query once:
/// a home query first computed from the check pass, reading the project, would hand its answer to
/// every inference that asks later without running again
///
/// salsa runs a query, the iterations of a cycle included, on the thread that demands it, so what
/// is under way here is the stack of computations of this thread. an answer salsa already holds
/// was computed under the guard of the query that computed it, so reusing it hands on nothing that
/// was not checked when it ran. what this sees is what runs: a route no test or check runs is not
/// seen
#[must_use]
pub(crate) struct HomeComputation {
    _private: (),
}

impl HomeComputation {
    /// enters the computation `name`, which must answer from home
    #[inline]
    pub(crate) fn enter(name: &'static str) -> Self {
        #[cfg(debug_assertions)]
        HOME_COMPUTATIONS.with(|computations| computations.borrow_mut().push(name));
        #[cfg(not(debug_assertions))]
        let _ = name;
        Self { _private: () }
    }
}

impl Drop for HomeComputation {
    #[inline]
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        HOME_COMPUTATIONS.with(|computations| {
            computations.borrow_mut().pop();
        });
    }
}

/// fails, in a build with debug assertions, where the project-wide query `query` is reached while
/// a computation that must stay at home is under way on this thread (see [`HomeComputation`])
#[inline]
pub(super) fn assert_outside_home(query: &'static str) {
    #[cfg(debug_assertions)]
    HOME_COMPUTATIONS.with(|computations| {
        let computations = computations.borrow();
        if computations.is_empty() {
            return;
        }
        panic!(
            "the project-wide pytest query `{query}` was reached from a computation that must stay at home: {}",
            computations.join(" > ")
        );
    });
    #[cfg(not(debug_assertions))]
    let _ = query;
}

#[cfg(test)]
mod tests {
    #[cfg(debug_assertions)]
    use ruff_db::files::system_path_to_file;

    use super::{HomeComputation, assert_outside_home};
    #[cfg(debug_assertions)]
    use crate::Db;
    #[cfg(debug_assertions)]
    use crate::db::tests::TestDbBuilder;
    #[cfg(debug_assertions)]
    use crate::types::dedicated::pytest::nodes::collected_test_modules;

    #[test]
    fn a_project_query_may_run_outside_home() {
        assert_outside_home("collected_test_modules");
        {
            let _home = HomeComputation::enter("type inference");
        }
        assert_outside_home("collected_test_modules");
    }

    /// a project-wide query fails where a home computation reaches it, also when salsa holds its
    /// answer already and runs nothing
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(
        expected = "the project-wide pytest query `collected_test_modules` was reached from a computation that must stay at home: type inference > home_fixture_lookup"
    )]
    fn a_project_query_fails_below_a_home_computation() {
        let db = TestDbBuilder::new()
            .with_project_files()
            .with_file("/src/tests/test_a.py", "def test_a(): ...\n")
            .build()
            .expect("valid test database");
        let file = system_path_to_file(&db, "/src/tests/test_a.py").expect("test module exists");
        let program = db.program_file(file).program(&db);
        assert!(!collected_test_modules(&db, program).is_empty());

        let _inference = HomeComputation::enter("type inference");
        let _lookup = HomeComputation::enter("home_fixture_lookup");
        collected_test_modules(&db, program);
    }
}
