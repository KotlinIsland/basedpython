//! the errors pytest raises collecting a test module that the checker proves before anything runs
//!
//! an error fails the collector it is raised under, so pytest collects none of its tests:
//!
//! - one raised as the module is imported fails the whole module: a mark applied to a fixture,
//!   which pytest 9 refuses (`store_mark`, `FixtureFunctionMarker.__call__`), and a `pytest.param`
//!   given a `usefixtures` mark, which pytest 8.4 and later refuses (`ParameterSet.param`)
//! - one `Metafunc.parametrize` raises for a `parametrize` mark of a test fails the collector of
//!   the test: its module, or the innermost class it is collected under (`Class.collect`)
//!
//! pytest's own `pytest_generate_tests` parametrizes a test once for each `parametrize` mark it
//! carries, as they are when it runs. so a mark is read only where nothing may change the marks
//! before then: no `pytest_generate_tests` hook that may change them runs before it (see
//! [`hooks_may_change_marks`]), the module or class body gives what it binds the test or its classes
//! by no mark beyond their decorators, nor anything else that may change their marks (see
//! [`super::applied::scope_applied`]), and the mark's arguments are written where it is applied, not
//! in a mark a name holds, which may be changed through that name. a generator test
//! is never parametrized, as pytest refuses it or leaves it out. a mark's error is then proved from
//! its arguments, each read as the ids of the cases are (see [`Reader::evaluates`]): an argument
//! whose value is not read proves nothing. what the test uses, which each name a mark passes is
//! checked against, is read as for the cases (see [`super::may_use_fixture_name`]). an error that
//! depends on the configuration, as a duplicate id does under `strict_parametrization_ids`, is
//! proved only where the options that decide it are read and no hook may give the ids (see
//! [`super::cases::case_options`])
//!
//! what is proved is raised only where pytest certainly collects the test, and the checker and the
//! editor take it from one place, [`certain_failures`]

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::{self as ast};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::FxHashMap;
use ty_python_core::ProgramFile;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::scope::NodeWithScopeRef;
use ty_python_core::{place_table, semantic_index};

use super::applied::{AppliedMarks, scope_applied};
use super::cases::{
    LongStrings, MarkSite, ReadMarks, Reader, SetId, ValueId, case_options, displayed_elements,
    is_hidden_param, parametrize_argnames,
};
use super::collection::is_pytest_test_file;
use super::config::{IdOptions, LongStringIds};
use super::fixtures::{PytestVersion, gives_back_its_argument, installed_pytest_version};
use super::generated::{GENERATE_TESTS_HOOK, HookEffects, class_hook_effects, module_hook_effects};
use super::markers;
use super::marks::{self, MarkArguments, MarkReading};
use super::nodes::{
    CollectionNode, collection_may_be_replaced, module_collection, module_hook_scopes, module_skips,
};
use super::plugins::{PluginScope, SessionPlugins, implements_hook, session_plugins};
use super::{Indirect, decorator_expression_type, is_pytest_param, may_use_fixture_name};
use crate::Db;
use crate::types::function::KnownFunction;
use crate::types::infer::{function_known_decorators, original_class_type};
use crate::types::literal::LiteralValueTypeKind;
use crate::types::{ProgramEnvironment, Type, infer_definition_types, may_exist_at_runtime};

/// how the checker reports an error pytest raises collecting a module
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) enum FailureKind {
    /// an argument the signature of `pytest.mark.parametrize` or `pytest.param` refuses, which the
    /// checker reports as the call's error
    Signature,
    /// any other error of a `parametrize` mark or of a `pytest.param`, which `invalid-parametrize`
    /// reports
    Parametrize,
    /// a mark applied to a fixture, which `marked-fixture` reports
    MarkedFixture,
    /// a mark pytest refuses by its name, which `unknown-mark` reports
    UnknownMark,
}

/// an error pytest raises collecting a module, at what it fails
#[derive(Debug, Clone, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct Failure<'db> {
    pub(super) file: ProgramFile<'db>,
    pub(super) range: TextRange,
    pub(super) message: Box<str>,
    pub(super) kind: FailureKind,
    /// whether it is raised as the module is imported, which fails the whole module
    pub(super) at_import: bool,
    /// what makes it the same error as another of the same range whose message names another
    /// test, where the error is one of each test a mark applies to
    pub(super) group: Option<Box<str>>,
}

/// the errors pytest raises collecting one test
#[derive(Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct TestFailures<'db> {
    /// the function of the test
    pub(super) test: Definition<'db>,
    /// the names of the classes the test is collected under, outermost first, as its node id has
    /// them, empty for a test of the module itself
    pub(super) classes: Box<[Name]>,
    /// the bindings of the node's classes, as [`CollectionNode::bindings`] has them: the collector
    /// an error of the test fails
    bindings: Box<[Definition<'db>]>,
    /// whether pytest certainly collects the test there
    certain: bool,
    /// in the order pytest raises them, so that the first is the one it raises
    pub(super) failures: Box<[Failure<'db>]>,
}

/// the errors pytest raises collecting a module (see the module docs)
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct ModuleFailures<'db> {
    /// the errors of the module's own code as it is imported, in source order, each with whether
    /// importing the module certainly runs the code that raises it
    import: Box<[(Failure<'db>, bool)]>,
    /// the errors raised collecting each test, for the tests that have some, in the order pytest
    /// collects them
    tests: Box<[TestFailures<'db>]>,
}

/// the errors pytest raises collecting `module` (see [`ModuleFailures`])
fn module_failures<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> &'db ModuleFailures<'db> {
    super::project::assert_outside_home("pytest::failures::module_failures");
    module_failures_query(db, module)
}

/// see [`module_failures`]
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn module_failures_query<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> ModuleFailures<'db> {
    let mut import = marked_fixtures(db, module);
    import.extend(refused_parameter_sets(db, module));
    import.extend(refused_marks(db, module));
    import.sort_by_key(|(failure, _)| failure.range.start());
    let mut tests = Vec::new();
    for node_tests in &module_collection(db, module).nodes {
        let node = node_tests.node();
        let Some(classes) = node
            .bindings
            .iter()
            .rev()
            .map(|binding| binding.name(db).map(Name::new))
            .collect::<Option<Box<[Name]>>>()
        else {
            continue;
        };
        for (test, certain) in node_tests.tests_with_certainty() {
            let failures = test_failures(db, module, test, node);
            if !failures.is_empty() {
                tests.push(TestFailures {
                    test,
                    classes: classes.clone(),
                    bindings: node.bindings.clone(),
                    certain,
                    failures: failures.into_boxed_slice(),
                });
            }
        }
    }
    ModuleFailures {
        import: import.into_boxed_slice(),
        tests: tests.into_boxed_slice(),
    }
}

/// whether pytest fails the collector of an item under `node`, and so runs none of its cases:
/// importing the module certainly raises, or collecting a test it certainly collects raises under
/// the node's innermost class, a class around it, or the module itself, failing every test
/// collected there (see the module docs), and no hook or plugin may collect the module in pytest's
/// place
pub(super) fn collection_fails<'db>(db: &'db dyn Db, node: &CollectionNode<'db>) -> bool {
    let module = node.module;
    if collection_may_be_replaced(db, module) {
        return false;
    }
    let failures = module_failures(db, module);
    failures.import.iter().any(|(_, runs)| *runs)
        || failures
            .tests
            .iter()
            .any(|failed| failed.certain && node.bindings.ends_with(&failed.bindings))
}

/// the errors pytest raises collecting the test the function `test` defines from `module`, under
/// `node`, in the order it raises them
fn test_failures<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    test: Definition<'db>,
    node: &CollectionNode<'db>,
) -> Vec<Failure<'db>> {
    let classes = &*node.classes;
    let Some(function) = infer_definition_types(db, test).function_type(test) else {
        return Vec::new();
    };
    if is_generator_test(db, test)
        || marks_may_be_changed(db, node, test)
        || hooks_may_change_marks(db, module, classes)
    {
        return Vec::new();
    }
    let version = installed_pytest_version(db, module.program(db));
    let options = case_options(db, module, classes.first().copied());
    let unread_options = IdOptions::default();
    let reader = Reader {
        db,
        env: ProgramEnvironment::from_file(module),
        file: module,
        function: Some(function),
        options: options.as_ref().unwrap_or(&unread_options),
        long_strings: if version.is_some_and(|version| version.is_at_least(9, 2)) {
            LongStrings::ByOption
        } else {
            LongStrings::Kept
        },
    };
    let checker = MarkChecker {
        reader: &reader,
        test,
        version,
        options: options.as_ref(),
    };
    let mut failures = Vec::new();
    // the names each `parametrize` mark read so far passes, which `CallSpec.setmulti` refuses to
    // be passed again
    let mut parametrized: Vec<Name> = Vec::new();
    reader.each_mark(
        test,
        classes,
        &mut |site, arguments| {
            // a mark a name holds may be changed through it
            written_at(db, site, arguments).then(|| checker.check(arguments))
        },
        &mut |read| {
            let ReadMarks::Read {
                reading: MarkReading::Read,
                marks: 1,
                parametrize,
                ..
            } = read
            else {
                return Some(());
            };
            for checked in parametrize.into_iter().flatten() {
                failures.extend(checked.failures);
                let Some(names) = checked.names else {
                    continue;
                };
                if let Some(name) = names.names.iter().find(|name| parametrized.contains(name)) {
                    failures.push(Failure {
                        file: names.file,
                        range: names.range,
                        message: format!(
                            "`{name}` is parametrized by another `parametrize` mark of `{}` too",
                            function.name(db)
                        )
                        .into_boxed_str(),
                        kind: FailureKind::Parametrize,
                        at_import: false,
                        group: Some(format!("parametrized again {name}").into_boxed_str()),
                    });
                }
                parametrized.extend(names.names);
            }
            Some(())
        },
    );
    failures
}

/// the names a `parametrize` mark passes, and where they are written
struct MarkNames<'db> {
    names: Vec<Name>,
    file: ProgramFile<'db>,
    range: TextRange,
}

/// what is read of one `parametrize` mark
#[derive(Default)]
struct CheckedMark<'db> {
    /// the names it passes, when they are read
    names: Option<MarkNames<'db>>,
    /// the errors pytest raises applying it, in the order it raises them
    failures: Vec<Failure<'db>>,
}

/// how many values pytest finds in a parameter set (`ParameterSet._for_parametrize`)
enum SetLength {
    Known(usize),
    /// the set has no length: it is no sequence
    Unsized,
    Unknown,
}

/// what a parameter set is
enum SetShape<'a> {
    /// a call of `pytest.param`
    Param(&'a ast::ExprCall),
    /// certainly no `ParameterSet`
    Plain,
    Unknown,
}

/// the scopes `Scope.from_user` takes
const SCOPES: [&str; 5] = ["session", "package", "module", "class", "function"];

/// the parameters of `Metafunc.parametrize`, in order
const PARAMETERS: [&str; 5] = ["argnames", "argvalues", "indirect", "ids", "scope"];

/// reads the errors of the `parametrize` marks of one test
struct MarkChecker<'a, 'db> {
    reader: &'a Reader<'a, 'db>,
    /// the definition of the test's function
    test: Definition<'db>,
    version: Option<PytestVersion>,
    /// the options that decide the ids, when they are read and no hook may give the ids
    options: Option<&'a IdOptions>,
}

impl<'db> MarkChecker<'_, 'db> {
    fn db(&self) -> &'db dyn Db {
        self.reader.db
    }

    /// whether the installed pytest is release `major.minor` or a later one, `false` when that is
    /// not known
    fn is_at_least(&self, major: u64, minor: u64) -> bool {
        self.version
            .is_some_and(|version| version.is_at_least(major, minor))
    }

    fn failure(
        &self,
        definition: Definition<'db>,
        range: TextRange,
        kind: FailureKind,
        message: String,
    ) -> Failure<'db> {
        Failure {
            file: definition.program_file(self.db()),
            range,
            message: message.into_boxed_str(),
            kind,
            at_import: false,
            group: None,
        }
    }

    /// whether `expression`, written in the scope of `definition`, is a value the checker
    /// computes (see [`Reader::evaluates`]), with its type when it is
    fn evaluated(&self, definition: Definition<'db>, expression: &ast::Expr) -> Option<Type<'db>> {
        self.reader
            .evaluates(definition, expression, 0)
            .then(|| decorator_expression_type(self.db(), definition, expression))
    }

    /// the errors pytest raises applying the `parametrize` mark given `arguments`, held at `site`
    fn check(&self, arguments: &MarkArguments<'_, 'db>) -> CheckedMark<'db> {
        let db = self.db();
        let mut checked = CheckedMark::default();
        if arguments.is_unreadable() {
            return checked;
        }
        let failures = &mut checked.failures;

        // `indirect`, `ids` and `scope` are keyword-only since pytest 9.2
        let by_position = match self.version {
            Some(version) if version.is_at_least(9, 2) => 2,
            Some(_) => PARAMETERS.len(),
            None if arguments.positional().len() > 2 => return checked,
            None => 2,
        };
        if let Some((definition, extra)) = arguments.positional().get(by_position) {
            failures.push(self.failure(
                *definition,
                extra.range(),
                FailureKind::Signature,
                format!("`parametrize` takes {by_position} arguments by position"),
            ));
            return checked;
        }
        for (definition, keyword) in arguments.keywords() {
            let Some(name) = keyword.arg.as_ref().map(ast::Identifier::as_str) else {
                continue;
            };
            let message = match PARAMETERS.iter().position(|parameter| *parameter == name) {
                None => format!("`parametrize` takes no argument `{name}`"),
                Some(position) if position < arguments.positional().len() => {
                    format!("`parametrize` is given `{name}` by position and by name")
                }
                Some(_) => continue,
            };
            failures.push(self.failure(
                *definition,
                keyword.range(),
                FailureKind::Signature,
                message,
            ));
            return checked;
        }
        let argument = |name: &str| {
            let position = PARAMETERS.iter().position(|parameter| *parameter == name)?;
            arguments.value(name, position)
        };

        let Some((names_definition, argnames)) = argument("argnames") else {
            return checked;
        };
        let Some((names, whole_sets)) = parametrize_argnames(argnames) else {
            return checked;
        };
        // one name written with a comma after it has each set taken as a sequence from pytest 9.1, and
        // whole before
        let whole_sets = if names.len() == 1 && !whole_sets && argnames.is_string_literal_expr() {
            self.version.map(|version| !version.is_at_least(9, 1))
        } else {
            Some(whole_sets)
        };
        let names_failure = |kind: FailureKind, message: String| {
            self.failure(names_definition, argnames.range(), kind, message)
        };
        let sets = argument("argvalues").and_then(|(definition, argvalues)| {
            Some((definition, argvalues, displayed_elements(argvalues)?))
        });

        // `ParameterSet._for_parametrize`
        let mut sets_read = sets.is_some();
        if let Some((definition, argvalues, sets)) = sets {
            for set in sets {
                let message = match self.set_length(definition, set, whole_sets) {
                    SetLength::Known(length) if length == names.len() => continue,
                    SetLength::Known(length) => format!(
                        "parametrize value set has {}, but {} given",
                        counted(length, "value", "values"),
                        given_names(names.len())
                    ),
                    SetLength::Unsized => format!(
                        "parametrize value set is not a sequence, but {} given",
                        given_names(names.len())
                    ),
                    SetLength::Unknown => {
                        sets_read = false;
                        continue;
                    }
                };
                sets_read = false;
                failures.push(self.failure(
                    definition,
                    set.range(),
                    FailureKind::Parametrize,
                    message,
                ));
            }
            if sets.is_empty()
                && self
                    .options
                    .and_then(IdOptions::fails_empty_parametrization)
                    == Some(true)
            {
                failures.push(
                    self.failure(
                        definition,
                        argvalues.range(),
                        FailureKind::Parametrize,
                        "parametrize is given no value sets, which \
                     `empty_parameter_set_mark = fail_at_collect` refuses"
                            .to_owned(),
                    ),
                );
                return checked;
            }
        }

        if names.iter().any(|name| name == "request") {
            failures.push(names_failure(
                FailureKind::Parametrize,
                "`request` is pytest's own fixture, which cannot be parametrized".to_owned(),
            ));
        }

        if let Some((definition, scope)) = argument("scope")
            && let Some(scope_type) = self.evaluated(definition, scope)
            && let Some(written) = scope_type.as_string_literal()
            && !SCOPES.contains(&written.value(db))
        {
            failures.push(self.failure(
                definition,
                scope.range(),
                FailureKind::Signature,
                format!("`{}` is no scope pytest knows", written.value(db)),
            ));
        }

        let indirect = argument("indirect");
        let read_indirect = match indirect {
            None => Indirect::None,
            Some((definition, indirect)) => Indirect::of_value(db, indirect, &|expression| {
                self.evaluated(definition, expression)
            }),
        };

        // `Metafunc._validate_if_using_arg_names`
        if let DefinitionKind::Function(function) = self.test.kind(db) {
            let parsed = parsed_module(db, self.test.python_file(db)).load(db);
            let function_node = function.node(&parsed);
            for name in &names {
                if self
                    .reader
                    .function
                    .is_none_or(|function| may_use_fixture_name(db, function, name))
                {
                    continue;
                }
                let passes_indirectly = match &read_indirect {
                    Indirect::None => Some(false),
                    Indirect::All => Some(true),
                    Indirect::Names(indirect) => Some(indirect.contains(name)),
                    Indirect::Unknown => None,
                };
                let mut failure = names_failure(
                    FailureKind::Parametrize,
                    unused_parametrize_name(function_node, name, passes_indirectly),
                );
                failure.group = Some(format!("unused {name}").into_boxed_str());
                failures.push(failure);
            }
        }

        self.check_ids(
            &names,
            whole_sets,
            sets,
            sets_read,
            argument("ids"),
            failures,
        );

        // `_resolve_args_directness`
        if let Some((definition, indirect)) = indirect {
            match &read_indirect {
                Indirect::Names(indirect_names) => {
                    if let Some(name) = indirect_names.iter().find(|name| !names.contains(name)) {
                        failures.push(self.failure(
                            definition,
                            indirect.range(),
                            FailureKind::Parametrize,
                            format!("`indirect` names `{name}`, which this mark does not pass"),
                        ));
                    }
                }
                Indirect::Unknown => {
                    if self.evaluated(definition, indirect).is_some_and(|ty| {
                        ty.is_none(db)
                            || matches!(
                                ty.as_literal_value_kind(),
                                Some(
                                    LiteralValueTypeKind::Int(_)
                                        | LiteralValueTypeKind::Float(_)
                                        | LiteralValueTypeKind::Complex(_)
                                )
                            )
                    }) {
                        failures.push(self.failure(
                            definition,
                            indirect.range(),
                            FailureKind::Signature,
                            "`indirect` is neither a bool nor a sequence of names".to_owned(),
                        ));
                    }
                }
                Indirect::None | Indirect::All => {}
            }
        }

        // `CallSpec.setmulti`
        if let Some(name) = names
            .iter()
            .enumerate()
            .find_map(|(index, name)| names[..index].contains(name).then_some(name))
        {
            failures.push(names_failure(
                FailureKind::Parametrize,
                format!("`{name}` is given more than once"),
            ));
        }

        checked.names = Some(MarkNames {
            names,
            file: names_definition.program_file(db),
            range: argnames.range(),
        });
        checked
    }

    /// the errors pytest raises making the ids of the parameter sets `sets` of a mark passing
    /// `names`, where those are written as a display, `sets_read` saying whether each has as many
    /// values as there are names, from `ids`, the argument and the definition whose scope it is
    /// written in, where it is given (`Metafunc._validate_ids`, `IdMaker`)
    fn check_ids(
        &self,
        names: &[Name],
        whole_sets: Option<bool>,
        sets: Option<(Definition<'db>, &ast::Expr, &[ast::Expr])>,
        sets_read: bool,
        ids: Option<(Definition<'db>, &ast::Expr)>,
        failures: &mut Vec<Failure<'db>>,
    ) {
        // the elements of `ids`, with the definition whose scope they are written in
        let listed: Option<(Definition<'db>, &[ast::Expr])> = match ids {
            None => None,
            Some((_, ids)) if ids.is_none_literal_expr() => None,
            Some((definition, ids)) => {
                if let Some(listed) = displayed_elements(ids) {
                    Some((definition, listed))
                } else {
                    if self.evaluated(definition, ids).is_some_and(|ty| {
                        matches!(
                            ty.as_literal_value_kind(),
                            Some(
                                LiteralValueTypeKind::Int(_)
                                    | LiteralValueTypeKind::Bool(_)
                                    | LiteralValueTypeKind::Float(_)
                                    | LiteralValueTypeKind::Complex(_)
                            )
                        )
                    }) {
                        failures.push(self.failure(
                            definition,
                            ids.range(),
                            FailureKind::Signature,
                            "`ids` is neither a callable nor an iterable".to_owned(),
                        ));
                    }
                    // ids pytest calls, or holds in what it iterates, which are not read
                    return;
                }
            }
        };
        let Some((sets_definition, _, sets)) = sets else {
            return;
        };
        let listed_at = |index: usize| {
            let (definition, listed) = listed?;
            let id = listed.get(index)?;
            (!id.is_none_literal_expr()).then_some((definition, id))
        };
        // an empty `argvalues` makes one parameter set of its own
        let count = sets.len().max(1);
        if let (Some((definition, elements)), Some((_, ids))) = (listed, ids)
            && !elements.is_empty()
            && elements.len() != count
        {
            failures.push(self.failure(
                definition,
                ids.range(),
                FailureKind::Parametrize,
                format!(
                    "`ids` gives {} for {}",
                    counted(elements.len(), "id", "ids"),
                    counted(count, "value set", "value sets")
                ),
            ));
            return;
        }

        // the id each set is given, `None` for one it is given none or that is not known
        let mut hidden = Vec::new();
        let mut given_ids: Vec<Option<&ast::Expr>> = Vec::with_capacity(sets.len());
        let mut all_known = true;
        for (index, set) in sets.iter().enumerate() {
            let listed_id = listed_at(index);
            let param_id = match self.set_shape(sets_definition, set) {
                SetShape::Param(call) => call
                    .arguments
                    .find_keyword("id")
                    .map(|keyword| &keyword.value)
                    .filter(|id| !id.is_none_literal_expr()),
                SetShape::Plain => None,
                SetShape::Unknown => {
                    all_known = false;
                    given_ids.push(None);
                    continue;
                }
            };
            match (param_id, listed_id) {
                (Some(id), _) => {
                    if self.reader.is_hidden_param(sets_definition, id) {
                        hidden.push((sets_definition, id));
                    }
                    given_ids.push(Some(id));
                }
                (None, Some((definition, id))) => {
                    if self.reader.is_hidden_param(definition, id) {
                        hidden.push((definition, id));
                    } else if matches!(self.reader.value_id(definition, id), Some(ValueId::Unnamed))
                    {
                        failures.push(self.failure(
                            definition,
                            id.range(),
                            FailureKind::Signature,
                            "pytest makes no id of this element of `ids`".to_owned(),
                        ));
                        return;
                    }
                    given_ids.push(Some(id));
                }
                (None, None) => given_ids.push(None),
            }
        }
        if let [_, (hidden_definition, second), ..] = hidden.as_slice() {
            failures.push(self.failure(
                *hidden_definition,
                second.range(),
                FailureKind::Parametrize,
                "`pytest.HIDDEN_PARAM` hides the id of more than one value set".to_owned(),
            ));
            return;
        }

        let Some(options) = self.options else {
            return;
        };
        let Some(whole_sets) = whole_sets.filter(|_| sets_read && all_known) else {
            return;
        };

        // a value too long for an id pytest generates
        if self.is_at_least(9, 2) && options.long_string_ids() == Some(LongStringIds::Disallow) {
            for (index, set) in sets.iter().enumerate() {
                if given_ids[index].is_some() {
                    continue;
                }
                let values = self.set_values(sets_definition, set, whole_sets);
                for (value, name) in values.iter().zip(names) {
                    let length = match self.reader.value_id(sets_definition, value) {
                        Some(ValueId::Text(text)) => text.chars().count(),
                        Some(ValueId::Bytes(bytes)) => bytes.len(),
                        _ => continue,
                    };
                    if length > 100 {
                        failures.push(self.failure(
                            sets_definition,
                            value.range(),
                            FailureKind::Parametrize,
                            format!(
                                "the value of `{name}` in value set {index} is too long for an id, \
                                 which `parametrize_long_str_id_strategy = disallow` refuses"
                            ),
                        ));
                        return;
                    }
                }
            }
        }

        // two sets given one id, which `strict_parametrization_ids` refuses
        if self.is_at_least(9, 0)
            && let Some(option) = options.duplicate_ids_refused_by()
        {
            let mut made: FxHashMap<SetId, usize> = FxHashMap::default();
            for (index, set) in sets.iter().enumerate() {
                let listed_id =
                    listed.and_then(|(definition, listed)| Some((definition, listed.get(index)?)));
                let Some(read) = self.reader.parameter_set(
                    sets_definition,
                    set,
                    names,
                    whole_sets,
                    listed_id,
                    index,
                ) else {
                    return;
                };
                if let SetId::Id(id) = &read.id
                    && let Some(first) = made.get(&read.id).copied()
                {
                    failures.push(self.failure(
                        sets_definition,
                        set.range(),
                        FailureKind::Parametrize,
                        format!(
                            "value sets {first} and {index} are given the same id `{id}`, which \
                             `{option}` refuses"
                        ),
                    ));
                    return;
                }
                made.insert(read.id, index);
            }
        }
    }

    /// what the parameter set `set`, written in the scope of `definition`, is
    fn set_shape<'e>(&self, definition: Definition<'db>, set: &'e ast::Expr) -> SetShape<'e> {
        match set {
            ast::Expr::Call(call) if self.reader.is_pytest_param(definition, &call.func) => {
                SetShape::Param(call)
            }
            set if self.reader.evaluates(definition, set, 0) => SetShape::Plain,
            _ => SetShape::Unknown,
        }
    }

    /// how many values pytest finds in the parameter set `set`, written in the scope of
    /// `definition`, each set being the value of the one name where `whole` says, which is not known
    /// where it is `None`
    fn set_length(
        &self,
        definition: Definition<'db>,
        set: &ast::Expr,
        whole: Option<bool>,
    ) -> SetLength {
        let db = self.db();
        match self.set_shape(definition, set) {
            SetShape::Param(call) => {
                if call.arguments.args.iter().any(ast::Expr::is_starred_expr) {
                    SetLength::Unknown
                } else {
                    SetLength::Known(call.arguments.args.len())
                }
            }
            SetShape::Unknown => SetLength::Unknown,
            SetShape::Plain if whole == Some(true) => SetLength::Known(1),
            SetShape::Plain if whole.is_none() => SetLength::Unknown,
            SetShape::Plain => {
                if let Some(elements) = displayed_elements(set) {
                    return SetLength::Known(elements.len());
                }
                let ty = decorator_expression_type(db, definition, set);
                if ty.is_none(db) {
                    return SetLength::Unsized;
                }
                match ty.as_literal_value_kind() {
                    Some(LiteralValueTypeKind::String(string)) => {
                        SetLength::Known(string.value(db).chars().count())
                    }
                    Some(LiteralValueTypeKind::Bytes(bytes)) => {
                        SetLength::Known(bytes.value(db).len())
                    }
                    Some(
                        LiteralValueTypeKind::Int(_)
                        | LiteralValueTypeKind::IntRange(_)
                        | LiteralValueTypeKind::Bool(_)
                        | LiteralValueTypeKind::Float(_)
                        | LiteralValueTypeKind::Complex(_),
                    ) => SetLength::Unsized,
                    _ => SetLength::Unknown,
                }
            }
        }
    }

    /// the values of the parameter set `set`, written in the scope of `definition`, where they
    /// are written out
    fn set_values<'e>(
        &self,
        definition: Definition<'db>,
        set: &'e ast::Expr,
        whole: bool,
    ) -> Vec<&'e ast::Expr> {
        match self.set_shape(definition, set) {
            SetShape::Param(call) => call.arguments.args.iter().collect(),
            SetShape::Plain if whole => vec![set],
            SetShape::Plain => displayed_elements(set)
                .map(|elements| elements.iter().collect())
                .unwrap_or_default(),
            SetShape::Unknown => Vec::new(),
        }
    }
}

/// the marks applied to a fixture in `module`, which pytest 9 refuses as it applies them, so that
/// importing the module fails (see [`ModuleFailures::import`])
fn marked_fixtures<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> Vec<(Failure<'db>, bool)> {
    if !installed_pytest_version(db, module.program(db))
        .is_some_and(|version| version.is_at_least(9, 0))
    {
        return Vec::new();
    }
    let parsed = parsed_module(db, module.python_file(db)).load(db);
    let mut finder = Defs {
        certain: true,
        found: Vec::new(),
    };
    finder.visit_body(parsed.suite());
    let index = semantic_index(db, module);
    let env = ProgramEnvironment::from_file(module);
    let mut failures = Vec::new();
    for (function, certain) in finder.found {
        if function.decorator_list.len() < 2 {
            continue;
        }
        let definition = index.expect_single_definition(db, function);
        if !may_exist_at_runtime(db, definition) {
            continue;
        }
        if let Some((range, mark)) = fixture_mark(db, &env, definition, function) {
            failures.push((
                Failure {
                    file: module,
                    range,
                    message: format!(
                        "the mark `{mark}` cannot be applied to the fixture `{}`",
                        function.name
                    )
                    .into_boxed_str(),
                    kind: FailureKind::MarkedFixture,
                    at_import: true,
                    group: None,
                },
                certain,
            ));
        }
    }
    failures
}

/// the mark the decorators of `function`, which `definition` defines, apply to a fixture, with its
/// name: the decorator just above `pytest.fixture`, which is applied to the fixture it makes, or
/// else the one just below it when every decorator below it is a mark, so that the marks are
/// applied to the function itself, whose marks `pytest.fixture` refuses. a decorator that gives back
/// what it is given is passed over (see [`gives_back_its_argument`])
fn fixture_mark<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    function: &ast::StmtFunctionDef,
) -> Option<(TextRange, String)> {
    let types = function_known_decorators(db, definition);
    let decorators = &function.decorator_list;
    let fixture = decorators.iter().position(|decorator| {
        let callee = match &decorator.expression {
            ast::Expr::Call(call) => call.func.as_ref(),
            expression => expression,
        };
        matches!(
            types.expression_type(callee),
            Some(Type::FunctionLiteral(function))
                if function.known(db) == Some(KnownFunction::PytestFixture)
        )
    })?;
    let mark = |decorator: &ast::Decorator| {
        // a mark called with one argument alone applies itself to that argument, and returns it,
        // where it is a function or a class, so that it may be no mark at all
        if let ast::Expr::Call(call) = &decorator.expression
            && let ([argument], []) = (&*call.arguments.args, &*call.arguments.keywords)
            && decorator_expression_type(db, definition, argument)
                .as_literal_value_kind()
                .is_none()
        {
            return None;
        }
        let mut names = Vec::new();
        let reading = marks::read_mark(
            db,
            env,
            definition,
            &decorator.expression,
            &mut |name, _| {
                names.push(name.to_owned());
            },
        );
        match (reading, names.as_slice()) {
            (MarkReading::Read, [name]) => Some((decorator.range(), name.clone())),
            _ => None,
        }
    };
    let changes = |decorator: &&ast::Decorator| !gives_back_its_argument(db, definition, decorator);
    if let Some(above) = decorators[..fixture].iter().rev().find(changes)
        && let Some(found) = mark(above)
    {
        return Some(found);
    }
    let mut below = decorators[fixture + 1..].iter().filter(changes);
    let found = below.next().and_then(mark)?;
    below
        .all(|decorator| mark(decorator).is_some())
        .then_some(found)
}

/// finds the `def` statements of a module and of the class bodies in it, each with whether
/// importing the module certainly runs it: whether no compound statement other than a `class`
/// holds it
struct Defs<'a> {
    certain: bool,
    found: Vec<(&'a ast::StmtFunctionDef, bool)>,
}

impl<'a> StatementVisitor<'a> for Defs<'a> {
    fn visit_stmt(&mut self, statement: &'a ast::Stmt) {
        match statement {
            ast::Stmt::FunctionDef(function) => self.found.push((function, self.certain)),
            ast::Stmt::ClassDef(_) => walk_stmt(self, statement),
            _ => {
                let certain = std::mem::replace(&mut self.certain, false);
                walk_stmt(self, statement);
                self.certain = certain;
            }
        }
    }
}

/// the errors pytest certainly raises collecting `module`, or importing it, from what
/// [`module_failures`] proves: none where importing the module may skip it or stop it otherwise,
/// an error raised as it is imported wherever importing it certainly runs the code that raises it,
/// and an error raised collecting a test of a test module only where pytest certainly collects the
/// test, and no hook or plugin may collect the module in place of pytest, or change what is
/// reported of it (see [`collection_may_be_replaced`]). the checker reports these and the editor
/// lists them, so both say the same
pub(super) struct CertainFailures<'a, 'db> {
    /// raised as the module is imported, in source order
    pub(super) import: Vec<&'a Failure<'db>>,
    /// raised collecting each test, in the order pytest collects the tests
    pub(super) tests: Vec<&'a TestFailures<'db>>,
}

pub(super) fn certain_failures<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
) -> CertainFailures<'db, 'db> {
    let mut certain = CertainFailures {
        import: Vec::new(),
        tests: Vec::new(),
    };
    let failures = module_failures(db, module);
    if failures.import.is_empty() && failures.tests.is_empty() {
        return certain;
    }
    if module_skips(db, module) {
        return certain;
    }
    certain.import = failures
        .import
        .iter()
        .filter(|(_, runs)| *runs)
        .map(|(failure, _)| failure)
        .collect();
    if is_pytest_test_file(db, module) && !collection_may_be_replaced(db, module) {
        certain.tests = failures.tests.iter().filter(|test| test.certain).collect();
    }
    certain
}

/// `count` of a thing, by the word for one of it or the word for many
fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// that `count` names were given
fn given_names(count: usize) -> String {
    if count == 1 {
        "1 name was".to_owned()
    } else {
        format!("{count} names were")
    }
}

/// whether the test the function `definition` defines is a generator function, which pytest
/// refuses to collect from 8.4, and before that leaves out with a warning, parametrizing it in
/// neither case
pub(super) fn is_generator_test<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return false;
    };
    let parsed = parsed_module(db, definition.python_file(db)).load(db);
    let node = function.node(&parsed);
    let index = semantic_index(db, definition.program_file(db));
    !node.is_async
        && index
            .node_scope(NodeWithScopeRef::Function(node))
            .is_generator_function(index)
}

/// whether every argument of the mark given `arguments` is written in the expression at `site`, so
/// that no name holds the mark, through which it may be changed
pub(super) fn written_at<'db>(
    db: &'db dyn Db,
    site: MarkSite<'db>,
    arguments: &MarkArguments<'_, 'db>,
) -> bool {
    let file = site.definition.program_file(db);
    let within = |definition: Definition<'db>, expression: &ast::Expr| {
        definition.program_file(db) == file && site.expression.contains_range(expression.range())
    };
    arguments
        .positional()
        .iter()
        .all(|(definition, argument)| within(*definition, argument))
        && arguments
            .keywords()
            .iter()
            .all(|(definition, keyword)| within(*definition, &keyword.value))
}

/// whether code may change the marks of the test `test` collected under `node`, or of the classes
/// it is collected under, beyond their decorators, where the module or class body binds them: a mark
/// applied to them, a `pytestmark` written to them, or a use of them that is not read and may write
/// their attributes (see [`super::applied::scope_applied`])
pub(super) fn marks_may_be_changed<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    test: Definition<'db>,
) -> bool {
    std::iter::once(&test)
        .chain(&node.bindings)
        .chain(&node.classes)
        .any(|binding| {
            let Some(symbol) = binding.place(db).as_symbol() else {
                return true;
            };
            let name = place_table(db, binding.scope(db)).symbol(symbol).name();
            scope_applied(db, binding.scope(db)).of(name) != AppliedMarks::default()
        })
}

/// whether a `pytest_generate_tests` hook that may change the marks of the test collected from
/// `module` under `classes`, innermost first, runs before pytest's own applies them: one of the
/// module, of the innermost class, or of a `conftest.py` or plugin other than pytest's own that may
/// serve the module, that may change the marks of `metafunc.definition` (see
/// [`HookEffects::may_reach_definition`]), or a plugin that is not read for more than the arguments
/// its hook may supply (see [`SessionPlugins::plugins_unread`]). the hook of the pytest-asyncio
/// releases [`super::plugins::AsyncioCases`] describes is not one (see
/// [`SessionPlugins::is_read_asyncio_hook`])
pub(super) fn hooks_may_change_marks<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
    classes: &[Definition<'db>],
) -> bool {
    if session_plugins(db, module)
        .iter()
        .any(SessionPlugins::plugins_unread)
    {
        return true;
    }
    let changes = |file: ProgramFile<'db>| {
        module_hook_effects(db, file)
            .as_ref()
            .is_some_and(HookEffects::may_reach_definition)
    };
    if changes(module) {
        return true;
    }
    let sessions = session_plugins(db, module);
    for scope in module_hook_scopes(db, module) {
        // pytest-asyncio's hook reads the test's marks but changes none it parametrizes by
        if !sessions.is_empty()
            && sessions
                .iter()
                .all(|session| session.is_read_asyncio_hook(scope))
        {
            continue;
        }
        let may_change = match scope {
            PluginScope::Module(file) => changes(file),
            PluginScope::Class(_) => implements_hook(db, scope, GENERATE_TESTS_HOOK),
        };
        if may_change {
            return true;
        }
    }
    let Some(class) = classes.first() else {
        return false;
    };
    let Some(class) = original_class_type(db, *class) else {
        return true;
    };
    class_hook_effects(db, class).is_some_and(|effects| effects.may_reach_definition())
}

/// the errors `pytest.param` raises as `module` is imported, for each call of it that a decorator
/// of a `def` or `class` statement makes, with whether importing the module certainly runs the
/// call: a `usefixtures` mark among its `marks`, which pytest 8.4 and later refuses, an `id` that is
/// neither a string nor `pytest.HIDDEN_PARAM`, or an argument it does not take, which are its
/// signature's to refuse (`ParameterSet.param`)
fn refused_parameter_sets<'db>(
    db: &'db dyn Db,
    module: ProgramFile<'db>,
) -> Vec<(Failure<'db>, bool)> {
    let parsed = parsed_module(db, module.python_file(db)).load(db);
    let mut finder = Decorated {
        certain: true,
        found: Vec::new(),
    };
    finder.visit_body(parsed.suite());
    let index = semantic_index(db, module);
    let env = ProgramEnvironment::from_file(module);
    let refuses_usefixtures = installed_pytest_version(db, module.program(db))
        .is_some_and(|version| version.is_at_least(8, 4));
    let mut failures = Vec::new();
    for (definition_node, decorators, certain) in finder.found {
        let definition = match definition_node {
            DecoratedNode::Function(function) => index.expect_single_definition(db, function),
            DecoratedNode::Class(class) => index.expect_single_definition(db, class),
        };
        let certain = certain && may_exist_at_runtime(db, definition);
        let mut calls = Vec::new();
        for decorator in decorators {
            evaluated_calls(&decorator.expression, &mut calls);
        }
        for call in calls {
            if !is_pytest_param(db, definition, &call.func) {
                continue;
            }
            let failure = |kind: FailureKind, range: TextRange, message: String| {
                (
                    Failure {
                        file: module,
                        range,
                        message: message.into_boxed_str(),
                        kind,
                        at_import: true,
                        group: None,
                    },
                    certain,
                )
            };
            for keyword in &call.arguments.keywords {
                let Some(name) = keyword.arg.as_ref().map(ast::Identifier::as_str) else {
                    continue;
                };
                match name {
                    "marks" if refuses_usefixtures => {
                        let marks = displayed_elements(&keyword.value)
                            .unwrap_or_else(|| std::slice::from_ref(&keyword.value));
                        let refused = marks.iter().find(|mark| {
                            let mut names = Vec::new();
                            let reading =
                                marks::read_mark(db, &env, definition, mark, &mut |name, _| {
                                    names.push(name.to_owned());
                                });
                            reading == MarkReading::Read && names == ["usefixtures"]
                        });
                        if let Some(mark) = refused {
                            failures.push(failure(
                                FailureKind::Parametrize,
                                mark.range(),
                                "`pytest.param` cannot add a `usefixtures` mark".to_owned(),
                            ));
                        }
                    }
                    "marks" => {}
                    "id" => {
                        if is_hidden_param(db, &env, definition, &keyword.value) {
                            continue;
                        }
                        let id = decorator_expression_type(db, definition, &keyword.value);
                        let written = matches!(
                            keyword.value,
                            ast::Expr::NumberLiteral(_)
                                | ast::Expr::BooleanLiteral(_)
                                | ast::Expr::BytesLiteral(_)
                        );
                        if written && !id.is_none(db) && id.as_string_literal().is_none() {
                            failures.push(failure(
                                FailureKind::Signature,
                                keyword.value.range(),
                                "the `id` of `pytest.param` is neither a string nor \
                                 `pytest.HIDDEN_PARAM`"
                                    .to_owned(),
                            ));
                        }
                    }
                    _ => failures.push(failure(
                        FailureKind::Signature,
                        keyword.range(),
                        format!("`pytest.param` takes no argument `{name}`"),
                    )),
                }
            }
        }
    }
    failures
}

/// the errors pytest raises as the test module `module` is imported, of each mark importing it
/// certainly makes that pytest refuses by its name (see [`super::markers`])
fn refused_marks<'db>(db: &'db dyn Db, module: ProgramFile<'db>) -> Vec<(Failure<'db>, bool)> {
    if !is_pytest_test_file(db, module) {
        return Vec::new();
    }
    let mut failures = Vec::new();
    let mut imported_once_configured = None;
    for mark in markers::made_marks(db, module) {
        if !mark.certain {
            continue;
        }
        let Some(message) = markers::refusal(db, module, &mark.name) else {
            continue;
        };
        if !*imported_once_configured
            .get_or_insert_with(|| markers::imported_once_configured(db, module))
        {
            return Vec::new();
        }
        failures.push((
            Failure {
                file: module,
                range: mark.range,
                message: message.into_boxed_str(),
                kind: FailureKind::UnknownMark,
                at_import: true,
                group: None,
            },
            true,
        ));
    }
    failures
}

/// a statement whose decorators run as it does
enum DecoratedNode<'a> {
    Function(&'a ast::StmtFunctionDef),
    Class(&'a ast::StmtClassDef),
}

/// finds the decorated `def` and `class` statements of a module and of the class bodies in it, each
/// with whether importing the module certainly runs it (see [`Defs`])
struct Decorated<'a> {
    certain: bool,
    found: Vec<(DecoratedNode<'a>, &'a [ast::Decorator], bool)>,
}

impl<'a> StatementVisitor<'a> for Decorated<'a> {
    fn visit_stmt(&mut self, statement: &'a ast::Stmt) {
        match statement {
            ast::Stmt::FunctionDef(function) => self.found.push((
                DecoratedNode::Function(function),
                &function.decorator_list,
                self.certain,
            )),
            ast::Stmt::ClassDef(class) => {
                self.found.push((
                    DecoratedNode::Class(class),
                    &class.decorator_list,
                    self.certain,
                ));
                walk_stmt(self, statement);
            }
            _ => {
                let certain = std::mem::replace(&mut self.certain, false);
                walk_stmt(self, statement);
                self.certain = certain;
            }
        }
    }
}

/// the calls evaluating `expression` certainly makes, if it is evaluated at all: those of its
/// parts, but for what a conditional expression, a boolean operator past its first operand, a
/// comprehension past its first iterable or a lambda may not evaluate
fn evaluated_calls<'a>(expression: &'a ast::Expr, calls: &mut Vec<&'a ast::ExprCall>) {
    match expression {
        ast::Expr::Call(call) => {
            calls.push(call);
            evaluated_calls(&call.func, calls);
            for argument in &call.arguments.args {
                evaluated_calls(argument, calls);
            }
            for keyword in &call.arguments.keywords {
                evaluated_calls(&keyword.value, calls);
            }
        }
        ast::Expr::List(ast::ExprList { elts, .. })
        | ast::Expr::Tuple(ast::ExprTuple { elts, .. })
        | ast::Expr::Set(ast::ExprSet { elts, .. }) => {
            for element in elts {
                evaluated_calls(element, calls);
            }
        }
        ast::Expr::Starred(starred) => evaluated_calls(&starred.value, calls),
        ast::Expr::Attribute(attribute) => evaluated_calls(&attribute.value, calls),
        ast::Expr::If(if_expression) => evaluated_calls(&if_expression.test, calls),
        ast::Expr::BoolOp(operation) => {
            if let Some(first) = operation.values.first() {
                evaluated_calls(first, calls);
            }
        }
        _ => {}
    }
}

/// what `invalid-parametrize` says of `name`, which a `parametrize` mark passes to the test
/// `function` defines and the test does not use: as pytest's message does, it names a parameter the
/// test takes with a default, and says what the mark passes the name to, where `passes_indirectly`
/// says
fn unused_parametrize_name(
    function: &ast::StmtFunctionDef,
    name: &Name,
    passes_indirectly: Option<bool>,
) -> String {
    let has_default = function
        .parameters
        .args
        .iter()
        .chain(&function.parameters.kwonlyargs)
        .any(|parameter| parameter.default.is_some() && parameter.name().as_str() == name);
    let function_name = &function.name;
    if has_default {
        format!("`{function_name}` already takes an argument `{name}` with a default value")
    } else {
        let used = match passes_indirectly {
            Some(true) => "fixture",
            Some(false) => "argument",
            None => "argument or fixture",
        };
        format!("`{function_name}` uses no {used} `{name}` to parametrize")
    }
}
