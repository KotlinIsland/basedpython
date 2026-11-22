//! which files `manage.py test` looks for tests in
//!
//! django's runner discovers tests with unittest's loader, which imports the files
//! whose names match a pattern. the pattern is `test*.py` unless `manage.py test` is
//! given another, or the runner the settings name sets one of its own

use compact_str::{CompactString, ToCompactString};
use glob::Pattern;
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ty_module_resolver::{ImportingFile, ModuleName, file_to_module, resolve_real_module};
use ty_project::Db;
use ty_python_semantic::{HasDefinition, SemanticModel, class_definition_mro};

use super::project::enclosing_settings_file;

/// the setting that names the class `manage.py test` runs the tests with
const TEST_RUNNER_SETTING: &str = "TEST_RUNNER";

/// the pattern `manage.py test` hands its runner when it is given none
const DEFAULT_PATTERN: &str = "test*.py";

/// the module of django's own runner, and its class, which a project's own extends
const RUNNER_MODULE: &str = "django.test.runner";
const RUNNER_CLASS: &str = "DiscoverRunner";

/// the attribute the runner discovers by, and the keyword it is constructed with
const PATTERN: &str = "pattern";

/// whether unittest's loader, as django's runner calls it, imports `file` to look for
/// tests in, by its name
pub(super) fn is_test_module(db: &dyn Db, file: File) -> bool {
    let Some(path) = file.path(db).as_system_path() else {
        return false;
    };
    let (Some(stem), Some("py" | "by")) = (path.file_stem(), path.extension()) else {
        return false;
    };
    // the loader takes a file for a module by its name alone, before it matches it
    let mut characters = stem.chars();
    if !characters
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        || !characters.all(|character| character == '_' || character.is_alphanumeric())
    {
        return false;
    }

    // a `.by` module is discovered as the `.py` it is built to
    Pattern::new(pattern(db, file)).is_ok_and(|pattern| pattern.matches(&format!("{stem}.py")))
}

/// the pattern the runner of the django project `file` is in discovers by
///
/// a runner's own pattern is only read where it is written out: see
/// [`InitializerReader`]. any other is discovered by the default
fn pattern(db: &dyn Db, file: File) -> &str {
    enclosing_settings_file(db, db.project(), file)
        .and_then(|settings| runner_pattern(db, settings).as_deref())
        .unwrap_or(DEFAULT_PATTERN)
}

/// the class the settings module `settings` names as `TEST_RUNNER`, the last it names at
/// its top level, by its dotted name
fn test_runner_setting(db: &dyn Db, settings: File) -> Option<CompactString> {
    let parsed = parsed_module(db, db.program_file(settings).python_file(db)).load(db);

    parsed.suite().iter().rev().find_map(|statement| {
        let (target, value) = match statement {
            Stmt::Assign(assign) => match assign.targets.as_slice() {
                [target] => (target, &*assign.value),
                _ => return None,
            },
            Stmt::AnnAssign(assign) => (&*assign.target, assign.value.as_deref()?),
            _ => return None,
        };
        let is_setting =
            matches!(target, Expr::Name(name) if name.id.as_str() == TEST_RUNNER_SETTING);
        is_setting.then(|| written_out(value))
    })?
}

/// the pattern the runner the settings module `settings` names sets, if it extends
/// django's and sets one
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn runner_pattern(db: &dyn Db, settings: File) -> Option<CompactString> {
    let setting = test_runner_setting(db, settings)?;
    let (module, name) = setting.rsplit_once('.')?;
    let importing = settings;
    let program_file = db.program_file(importing);
    let file = resolve_real_module(
        db,
        ImportingFile::File(importing, program_file.resolver_environment(db)),
        &ModuleName::new(module)?,
    )?
    .file(db)?;

    let model = SemanticModel::new(db, db.program_file(file));
    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
    let class = class_named(parsed.suite(), |class| class.name.as_str() == name)?;

    let own = (file, class.name.range);
    let inherited = class_definition_mro(db, class.definition(&model));
    let mut pattern = None;
    let ancestors = inherited
        .iter()
        .take_while(|ancestor| {
            let is_django_runner = ancestor.name.as_str() == RUNNER_CLASS
                && file_to_module(db, ancestor.file)
                    .is_some_and(|module| module.name(db) == RUNNER_MODULE);
            !is_django_runner
        })
        .collect::<Vec<_>>();
    if ancestors.len() == inherited.len() {
        // a runner that does not extend django's discovers tests its own way
        return None;
    }

    for (file, range) in std::iter::once(own).chain(
        ancestors
            .iter()
            .map(|ancestor| (ancestor.file.file(db), ancestor.selection_range)),
    ) {
        let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
        let class = class_named(parsed.suite(), |class| class.name.range == range)?;
        let Some(initializer) = class.body.iter().find_map(|statement| match statement {
            Stmt::FunctionDef(function) if function.name.as_str() == "__init__" => Some(function),
            _ => None,
        }) else {
            continue;
        };
        match InitializerReader::read(initializer) {
            Initialized::Set(set) => return Some(set),
            // the next class's can set over what it is handed
            Initialized::Passed(passed) => pattern = Some(passed),
            Initialized::Inherited => {}
            Initialized::Unknown => return None,
        }
    }

    pattern
}

/// the class at the top of a module that `is_class` picks, the last one written
fn class_named(
    suite: &[Stmt],
    is_class: impl Fn(&ast::StmtClassDef) -> bool,
) -> Option<&ast::StmtClassDef> {
    suite.iter().rev().find_map(|statement| match statement {
        Stmt::ClassDef(class) if is_class(class) => Some(class),
        _ => None,
    })
}

/// what a runner's `__init__` does to the pattern it is constructed with
#[derive(Debug, PartialEq, Eq)]
enum Initialized {
    /// it discovers by this one
    Set(CompactString),
    /// it hands this one to the next class's `__init__`
    Passed(CompactString),
    /// it is what the next class's `__init__` makes it
    Inherited,
    /// it is not written out
    Unknown,
}

/// reads a runner's `__init__`, which says which pattern it discovers by in one of two
/// ways: it calls the next class's with the pattern as a keyword, or sets its own
/// attribute once it has called it
///
/// ```py
/// class Runner(DiscoverRunner):
///     def __init__(self, **kwargs):
///         super().__init__(**kwargs)
///         self.pattern = "check_*.py"
/// ```
struct InitializerReader<'ast> {
    /// the name of the runner, its first parameter
    receiver: &'ast str,
    /// how many times the attribute is assigned, anywhere
    assignments: usize,
}

impl<'ast> InitializerReader<'ast> {
    fn read(initializer: &'ast ast::StmtFunctionDef) -> Initialized {
        let Some(receiver) = initializer.parameters.iter_non_variadic_params().next() else {
            return Initialized::Unknown;
        };
        let mut reader = Self {
            receiver: receiver.parameter.name.as_str(),
            assignments: 0,
        };
        reader.visit_body(&initializer.body);

        let mut initialized = None;
        let mut read = 0;
        for statement in &initializer.body {
            match statement {
                Stmt::Expr(statement) => {
                    if let Some(call) = next_initializer_call(&statement.value) {
                        initialized = Some(match call.arguments.find_keyword(PATTERN) {
                            None => Initialized::Inherited,
                            Some(keyword) => written_out(&keyword.value)
                                .map_or(Initialized::Unknown, Initialized::Passed),
                        });
                    }
                }
                Stmt::Assign(assign)
                    if let [target] = assign.targets.as_slice()
                        && reader.is_pattern(target) =>
                {
                    read += 1;
                    // the next class's `__init__` sets it over
                    if initialized.is_some() {
                        initialized = Some(
                            written_out(&assign.value)
                                .map_or(Initialized::Unknown, Initialized::Set),
                        );
                    }
                }
                _ => {}
            }
        }

        match initialized {
            // an assignment that is made only sometimes, or in a call of its own
            Some(initialized) if read == reader.assignments => initialized,
            _ => Initialized::Unknown,
        }
    }

    fn is_pattern(&self, expr: &Expr) -> bool {
        matches!(
            expr,
            Expr::Attribute(attribute)
                if attribute.attr.as_str() == PATTERN
                    && matches!(&*attribute.value, Expr::Name(name) if name.id.as_str() == self.receiver)
        )
    }
}

impl<'ast> Visitor<'ast> for InitializerReader<'ast> {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if self.is_pattern(expr)
            && matches!(expr, Expr::Attribute(attribute) if attribute.ctx.is_store())
        {
            self.assignments += 1;
        }
        walk_expr(self, expr);
    }
}

/// the call of the next class's `__init__` that `expr` is
fn next_initializer_call(expr: &Expr) -> Option<&ast::ExprCall> {
    let Expr::Call(call) = expr else {
        return None;
    };
    let Expr::Attribute(attribute) = &*call.func else {
        return None;
    };
    let Expr::Call(next) = &*attribute.value else {
        return None;
    };
    (attribute.attr.as_str() == "__init__"
        && matches!(&*next.func, Expr::Name(name) if name.id.as_str() == "super"))
    .then_some(call)
}

/// the string `expr` is when it is written out
fn written_out(expr: &Expr) -> Option<CompactString> {
    match expr {
        Expr::StringLiteral(literal) => Some(literal.value.to_str().to_compact_string()),
        _ => None,
    }
}
