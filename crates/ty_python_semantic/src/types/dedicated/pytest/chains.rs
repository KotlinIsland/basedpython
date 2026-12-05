//! the fixtures a fixture asks for in turn, which pytest sets up while the fixture is still being
//! set up
//!
//! pytest looks a request up against the fixtures it is setting up when the request is made
//! (`FixtureRequest._get_active_fixturedef`): one level of a name is used up for each fixture of
//! that name being set up. so a fixture asked for, directly or through others, by a fixture that
//! overrides another of its name is given the overridden one when it asks for that name, and a
//! fixture asked for by one it asks for in turn takes part in a cycle, which pytest refuses
//!
//! ```py
//! # conftest.py
//! @pytest.fixture
//! def chain(): return 1
//!
//! # test_chain.py
//! @pytest.fixture
//! def helper(chain): return chain  # given the conftest's `chain`, while the module's is set up
//!
//! @pytest.fixture
//! def chain(helper): return "s"
//! ```

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast};
use rustc_hash::FxHashSet;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::{ProgramFile, SemanticIndex, semantic_index};

use super::nodes::CollectionNode;
use super::{FixtureLookup, lookup_in_scopes, overridden_fixture, searched_conftests};
use crate::Db;
use crate::types::ProgramEnvironment;
use crate::types::definition_resolution::visible_definitions_for_name;

/// the names the fixture `fixture` declares may ask pytest for as it is set up: each name its `def`
/// declares a parameter by, and each name it passes `request.getfixturevalue` as a string. `None`
/// where it may ask for any name: it is declared other than by a `def`, or its `request` is used
/// other than to read an attribute of it or to call its `getfixturevalue` with a string
///
/// it is read off the `def` as written: what the function's type says is not asked for, as that
/// may infer the bodies of the fixtures whose requests are being looked up
#[salsa::tracked(returns(as_deref), heap_size = ruff_memory_usage::heap_size)]
pub(super) fn asked_names<'db>(db: &'db dyn Db, fixture: Definition<'db>) -> Option<Box<[Name]>> {
    let DefinitionKind::Function(function) = fixture.kind(db) else {
        return None;
    };
    let file = fixture.program_file(db);
    let module = parsed_module(db, fixture.python_file(db)).load(db);
    let node = function.node(&module);
    let mut names: Vec<Name> = node
        .parameters
        .iter_non_variadic_params()
        .map(|parameter| parameter.parameter.name.id.clone())
        .collect();
    if !names.iter().any(|name| name == "request") {
        return Some(names.into_boxed_slice());
    }
    let index = semantic_index(db, file);
    let parameter = node
        .parameters
        .iter_non_variadic_params()
        .find(|parameter| parameter.parameter.name.as_str() == "request")?;
    let mut uses = RequestUses {
        db,
        index,
        file,
        parameter: index.expect_single_definition(db, &parameter.parameter),
        names: Vec::new(),
        any: false,
    };
    for statement in &node.body {
        uses.visit_stmt(statement);
    }
    if uses.any {
        return None;
    }
    names.extend(uses.names);
    Some(names.into_boxed_slice())
}

/// the uses of a fixture's `request` parameter, in its body and the scopes within it
struct RequestUses<'a, 'db> {
    db: &'db dyn Db,
    index: &'a SemanticIndex<'db>,
    file: ProgramFile<'db>,
    parameter: Definition<'db>,
    /// the names it passes `getfixturevalue` as strings
    names: Vec<Name>,
    /// whether it is used otherwise
    any: bool,
}

impl RequestUses<'_, '_> {
    /// whether `name` may be the `request` parameter
    fn is_parameter(&self, name: &ast::ExprName) -> bool {
        if name.id != "request" {
            return false;
        }
        let Some(scope) = self
            .index
            .try_expression_scope_id(&ast::ExprRef::Name(name))
        else {
            return true;
        };
        visible_definitions_for_name(self.db, scope.to_scope_id(self.db, self.file), "request")
            .contains(&self.parameter)
    }
}

impl<'ast> Visitor<'ast> for RequestUses<'_, '_> {
    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        match expression {
            ast::Expr::Call(call)
                if let ast::Expr::Attribute(attribute) = &*call.func
                    && attribute.attr.as_str() == "getfixturevalue"
                    && let ast::Expr::Name(receiver) = &*attribute.value
                    && self.is_parameter(receiver) =>
            {
                match call
                    .arguments
                    .find_argument_value("argname", 0)
                    .and_then(ast::Expr::as_string_literal_expr)
                {
                    Some(literal) => self.names.push(Name::new(literal.value.to_str())),
                    None => self.any = true,
                }
                for argument in &call.arguments.args {
                    self.visit_expr(argument);
                }
                for keyword in &call.arguments.keywords {
                    self.visit_expr(&keyword.value);
                }
            }
            // reading an attribute of the request sets no fixture up, `getfixturevalue` aside
            ast::Expr::Attribute(attribute)
                if let ast::Expr::Name(receiver) = &*attribute.value
                    && self.is_parameter(receiver) =>
            {
                if attribute.attr.as_str() == "getfixturevalue" {
                    self.any = true;
                }
            }
            ast::Expr::Name(name) if self.is_parameter(name) => self.any = true,
            _ => walk_expr(self, expression),
        }
    }
}

/// whether the fixture `from`, asked for for the tests collected under `node`, may ask, itself or
/// through the fixtures it asks for, for the fixture `target`: each name a fixture may ask for is
/// looked up under `node` at every level an override of it reaches
pub(super) fn may_ask_for<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    from: Definition<'db>,
    target: Definition<'db>,
) -> bool {
    let env = ProgramEnvironment::from_file(node.module);
    let modules: Vec<_> = std::iter::once((node.module, true))
        .chain(searched_conftests(db, node.module).iter().copied())
        .collect();
    let mut seen: FxHashSet<Definition<'db>> = FxHashSet::default();
    let mut fixtures = vec![from];
    while let Some(fixture) = fixtures.pop() {
        if !seen.insert(fixture) {
            continue;
        }
        let Some(names) = asked_names(db, fixture) else {
            return true;
        };
        for name in names {
            let mut lookups = vec![lookup_in_scopes(
                db,
                &env,
                node.module,
                &node.classes,
                &modules,
                0,
                None,
                name,
                None,
            )];
            let mut levels: FxHashSet<Definition<'db>> = FxHashSet::default();
            while let Some(lookup) = lookups.pop() {
                match lookup {
                    FixtureLookup::Undetermined => return true,
                    FixtureLookup::Missing | FixtureLookup::Request => {}
                    FixtureLookup::Found(found) => {
                        for (asked, _) in found {
                            if asked == target {
                                return true;
                            }
                            if !levels.insert(asked) {
                                continue;
                            }
                            fixtures.push(asked);
                            // the one it overrides, which it is given when it asks for its name
                            if let Some(overridden) = overridden_fixture(db, node, asked, name) {
                                lookups.push(overridden);
                            }
                        }
                    }
                }
            }
        }
    }
    false
}
