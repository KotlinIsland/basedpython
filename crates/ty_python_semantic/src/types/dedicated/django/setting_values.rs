//! `invalid-setting-value`: a setting the project's settings module gives a value django refuses
//!
//! ```py
//! # mysite/settings.py
//! ALLOWED_HOSTS = "*"
//! ```
//!
//! makes django raise `ImproperlyConfigured` as it loads the settings. a value is checked only
//! where the settings module certainly holds it once it has run, at the assignment that gives it
//! ([`ModuleSettings::assigned`]), and which settings django refuses which values of is read off
//! the installed django where its code states it as data

use compact_str::CompactString;
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ty_module_resolver::ImportingFile;
use ty_python_core::{ProgramFile, global_scope};

use crate::Db;
use crate::django_registry::settings::{
    Assignment, ModuleSettings, SettingRead, Value, module_settings,
};
use crate::django_registry::{GLOBAL_SETTINGS, Settings, qualified_name, resolve_real};
use crate::lint::LintId;
use crate::types::ProgramEnvironment;
use crate::types::context::{InferContext, chosen_python_file};
use crate::types::diagnostic::{INVALID_SETTING_VALUE, TypeCheckDiagnostics};
use crate::types::ide_support::class_attribute_function;

/// the module of the class that loads a settings module
const CONF_MODULE: &str = "django.conf";
/// the class that loads a settings module, in its `__init__`
const SETTINGS_CLASS: &str = "Settings";
/// the local of `Settings.__init__` listing the settings that must be a list or a tuple
const TUPLE_SETTINGS: &str = "tuple_settings";
/// the module of django's system checks of the url settings
const URL_CHECKS_MODULE: &str = "django.core.checks.urls";
/// the system check of the settings that must end with a slash
const URL_SETTINGS_CHECK: &str = "check_url_settings";
/// the setting naming the system checks whose messages django drops
const SILENCED_SYSTEM_CHECKS: &str = "SILENCED_SYSTEM_CHECKS";
/// the setting naming the user model, as `app_label.model_name`
const AUTH_USER_MODEL: &str = "AUTH_USER_MODEL";
/// the method that reads `AUTH_USER_MODEL` as django is set up: `AuthConfig.ready` calls
/// `get_user_model()`, which raises `ImproperlyConfigured` where `apps.get_model` can't split the
/// setting in two at a dot. django states this in code rather than data, so it is named here
const AUTH_CONFIG_READY: &str = "django.contrib.auth.apps.AuthConfig.ready";

/// a setting the settings module gives a value django refuses, with the assignment that gives it
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
struct RefusedSetting {
    name: CompactString,
    assignment: Assignment,
    refusal: Refusal,
}

/// why django refuses a setting's value
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
enum Refusal {
    /// `Settings.__init__` requires a list or a tuple, and the value is of this kind
    NotListOrTuple(Kind),
    /// the system check with this id requires a string that is empty or ends with a slash
    NoTrailingSlash(CompactString),
    /// `django.contrib.auth` is installed, and the user model isn't named `app_label.model_name`
    NotModelLabel,
}

/// a kind of value that is neither a list nor a tuple
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
enum Kind {
    Str,
    /// a `str` or a `pathlib` path, as the interpreter holds a filesystem path
    Path,
    Int,
    None,
    Dict,
}

impl Kind {
    /// the kind of `value`, `None` for a list or a tuple and for a value whose kind can't be told
    fn of(value: &Value) -> Option<Self> {
        match value {
            Value::Str(..) => Some(Self::Str),
            Value::Path(_) => Some(Self::Path),
            Value::Int(_) => Some(Self::Int),
            Value::None => Some(Self::None),
            Value::Dict(_) => Some(Self::Dict),
            Value::Seq(_) | Value::Prefix(_) | Value::Bool(_) | Value::Other | Value::Unknown => {
                None
            }
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Self::Str => "a `str`",
            Self::Path => "a path",
            Self::Int => "an `int`",
            Self::None => "`None`",
            Self::Dict => "a `dict`",
        }
    }
}

/// every setting the settings module `settings` gives a value django refuses, in name order
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn refused_settings(db: &dyn Db, settings: File) -> Box<[RefusedSetting]> {
    let importing =
        ImportingFile::File(settings, db.program_file(settings).resolver_environment(db));
    let tuple_settings = list_or_tuple_settings(db, importing);
    let url_settings = url_settings(db, importing);
    let own: &ModuleSettings = module_settings(db, settings);
    let defaults =
        resolve_real(db, importing, GLOBAL_SETTINGS).map(|defaults| module_settings(db, defaults));
    own.assigned()
        .filter_map(|(name, value, assignment)| {
            let refusal = if tuple_settings.iter().any(|setting| setting == name) {
                Refusal::NotListOrTuple(Kind::of(value)?)
            } else if let Some(urls) = &url_settings
                && urls.names.iter().any(|setting| setting == name)
            {
                // django's check reads `value and not value.endswith("/")`
                let Value::Str(url, _) = value else {
                    return None;
                };
                if url.is_empty()
                    || url.ends_with('/')
                    || silenced(own, defaults, &urls.id) != Some(false)
                {
                    return None;
                }
                Refusal::NoTrailingSlash(urls.id.clone())
            } else if name == AUTH_USER_MODEL {
                // `apps.get_model` reads `app_label, model_name = app_label.split(".")`
                let Value::Str(label, _) = value else {
                    return None;
                };
                if label.split('.').count() == 2
                    || !reads_user_model_on_setup(db, importing, settings)
                {
                    return None;
                }
                Refusal::NotModelLabel
            } else {
                return None;
            };
            Some(RefusedSetting {
                name: name.into(),
                assignment,
                refusal,
            })
        })
        .collect()
}

/// whether an installed app's config is set up by `AuthConfig.ready`, which reads
/// `AUTH_USER_MODEL`, as `django.contrib.auth`'s own config is
fn reads_user_model_on_setup<'db>(
    db: &'db dyn Db,
    importing: ImportingFile<'db>,
    settings: File,
) -> bool {
    Settings::new(db, importing, settings)
        .apps()
        .iter()
        .filter_map(|app| class_attribute_function(db, app.config?, "ready"))
        .any(|ready| qualified_name(db, ready).as_deref() == Some(AUTH_CONFIG_READY))
}

/// whether `SILENCED_SYSTEM_CHECKS` names the check `id`, which makes django drop its messages:
/// django's `CheckMessage.is_silenced` reads `self.id in settings.SILENCED_SYSTEM_CHECKS`.
/// `None` where that can't be told
fn silenced(own: &ModuleSettings, defaults: Option<&ModuleSettings>, id: &str) -> Option<bool> {
    let read = match own.read(SILENCED_SYSTEM_CHECKS) {
        SettingRead::Unbound => defaults?.read(SILENCED_SYSTEM_CHECKS),
        read => read,
    };
    match read {
        SettingRead::Bound(Value::Seq(items)) => {
            let mut named = false;
            for item in items {
                match item {
                    Value::Str(text, _) => named |= text == id,
                    Value::Int(_) | Value::Bool(_) | Value::None => {}
                    _ => return None,
                }
            }
            Some(named)
        }
        // `in` of a string is a substring test
        SettingRead::Bound(Value::Str(text, _)) => Some(text.contains(id)),
        _ => None,
    }
}

/// the settings the installed django's `Settings.__init__` raises `ImproperlyConfigured` for
/// where the settings module gives one a value that is neither a list nor a tuple, as it writes
/// them:
///
/// ```py
/// tuple_settings = ("ALLOWED_HOSTS", "INSTALLED_APPS", ...)
/// ...
///         if setting in tuple_settings and not isinstance(setting_value, (list, tuple)):
///             raise ImproperlyConfigured(...)
/// ```
///
/// empty where django can't be found or its `__init__` doesn't read so
fn list_or_tuple_settings(db: &dyn Db, importing: ImportingFile<'_>) -> Vec<CompactString> {
    let Some(conf) = resolve_real(db, importing, CONF_MODULE) else {
        return Vec::new();
    };
    let parsed = parsed_module(db, chosen_python_file(db, conf)).load(db);
    let Some(init) = parsed
        .suite()
        .iter()
        .filter_map(Stmt::as_class_def_stmt)
        .filter(|class| class.name.as_str() == SETTINGS_CLASS)
        .flat_map(|class| &class.body)
        .filter_map(Stmt::as_function_def_stmt)
        .find(|function| function.name.as_str() == "__init__")
    else {
        return Vec::new();
    };
    let mut reading = TupleSettings::default();
    reading.visit_body(&init.body);
    match (reading.names, reading.raises) {
        (Some(names), true) => names,
        _ => Vec::new(),
    }
}

/// what `Settings.__init__` says of the settings it requires to be a list or a tuple
#[derive(Default)]
struct TupleSettings {
    /// the names `tuple_settings` is assigned, where it is assigned once, a display of strings
    names: Option<Vec<CompactString>>,
    /// whether it raises where a setting it names is neither a list nor a tuple
    raises: bool,
    assignments: usize,
}

impl<'a> StatementVisitor<'a> for TupleSettings {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::Assign(assign) if matches!(assign.targets.as_slice(), [Expr::Name(name)] if name.id == TUPLE_SETTINGS) =>
            {
                self.assignments += 1;
                self.names = (self.assignments == 1)
                    .then(|| string_display(&assign.value))
                    .flatten();
            }
            Stmt::If(branch)
                if refuses_other_than_list_or_tuple(&branch.test)
                    && matches!(branch.body.as_slice(), [Stmt::Raise(_)]) =>
            {
                self.raises = true;
            }
            _ => walk_stmt(self, stmt),
        }
    }
}

/// the strings of a tuple or list display of nothing but string literals
fn string_display(expr: &Expr) -> Option<Vec<CompactString>> {
    let elements = match expr {
        Expr::Tuple(tuple) => &tuple.elts,
        Expr::List(list) => &list.elts,
        _ => return None,
    };
    elements
        .iter()
        .map(|element| {
            element
                .as_string_literal_expr()
                .map(|literal| literal.value.to_str().into())
        })
        .collect()
}

/// whether `test` is `<setting> in tuple_settings and not isinstance(<value>, (list, tuple))`
fn refuses_other_than_list_or_tuple(test: &Expr) -> bool {
    let Expr::BoolOp(ast::ExprBoolOp {
        op: ast::BoolOp::And,
        values,
        ..
    }) = test
    else {
        return false;
    };
    let [Expr::Compare(compare), Expr::UnaryOp(negation)] = values.as_slice() else {
        return false;
    };
    let names_tuple_settings = matches!(
        (&*compare.ops, compare.comparators()),
        ([ast::CmpOp::In], [Expr::Name(name)]) if name.id == TUPLE_SETTINGS
    );
    let Expr::Call(call) = negation.operand.as_ref() else {
        return false;
    };
    let isinstance_of_list_or_tuple = negation.op == ast::UnaryOp::Not
        && matches!(call.func.as_ref(), Expr::Name(name) if name.id == "isinstance")
        && call.arguments.keywords.is_empty()
        && matches!(
            &*call.arguments.args,
            [_, Expr::Tuple(classes)]
                if matches!(
                    classes.elts.as_slice(),
                    [Expr::Name(first), Expr::Name(second)]
                        if first.id == "list" && second.id == "tuple"
                )
        );
    names_tuple_settings && isinstance_of_list_or_tuple
}

/// the settings django's system checks refuse a value of that doesn't end with a slash, and the
/// id of the check
struct UrlSettings {
    names: Vec<CompactString>,
    id: CompactString,
}

/// [`UrlSettings`] of the installed django, as `django.core.checks.urls` writes them:
///
/// ```py
/// @register(Tags.urls)
/// def check_url_settings(app_configs, **kwargs):
///     errors = []
///     for name in ("STATIC_URL", "MEDIA_URL"):
///         value = getattr(settings, name)
///         if value and not value.endswith("/"):
///             errors.append(E006(name))
///     return errors
///
/// def E006(name):
///     return Error("The {} setting must end with a slash.".format(name), id="urls.E006")
/// ```
///
/// `None` where django can't be found or its checks don't read so
fn url_settings(db: &dyn Db, importing: ImportingFile<'_>) -> Option<UrlSettings> {
    let checks = resolve_real(db, importing, URL_CHECKS_MODULE)?;
    let parsed = parsed_module(db, chosen_python_file(db, checks)).load(db);
    let function = |name: &str| {
        parsed
            .suite()
            .iter()
            .filter_map(Stmt::as_function_def_stmt)
            .find(|function| function.name.as_str() == name)
    };
    let check = function(URL_SETTINGS_CHECK)?;
    // `@register` or `@register(Tags.urls)`
    let registers =
        |expression: &Expr| matches!(expression, Expr::Name(name) if name.id == "register");
    if !check
        .decorator_list
        .iter()
        .any(|decorator| match &decorator.expression {
            Expr::Call(call) => registers(&call.func),
            expression => registers(expression),
        })
    {
        return None;
    }
    let (names, error) = check.body.iter().find_map(|statement| {
        let Stmt::For(each) = statement else {
            return None;
        };
        let Expr::Name(setting) = each.target.as_ref() else {
            return None;
        };
        let names = string_display(&each.iter)?;
        let error = each.body.iter().find_map(|statement| {
            let Stmt::If(branch) = statement else {
                return None;
            };
            let [append] = branch.body.as_slice() else {
                return None;
            };
            if !refuses_no_trailing_slash(&branch.test) {
                return None;
            }
            error_function(append, &setting.id)
        })?;
        Some((names, error))
    })?;
    let id = function(error)?.body.iter().find_map(|statement| {
        let Stmt::Return(ast::StmtReturn {
            value: Some(value), ..
        }) = statement
        else {
            return None;
        };
        let Expr::Call(call) = value.as_ref() else {
            return None;
        };
        call.arguments
            .find_keyword("id")?
            .value
            .as_string_literal_expr()
            .map(|literal| CompactString::from(literal.value.to_str()))
    })?;
    Some(UrlSettings { names, id })
}

/// whether `test` is `<value> and not <value>.endswith("/")`
fn refuses_no_trailing_slash(test: &Expr) -> bool {
    let Expr::BoolOp(ast::ExprBoolOp {
        op: ast::BoolOp::And,
        values,
        ..
    }) = test
    else {
        return false;
    };
    let [Expr::Name(value), Expr::UnaryOp(negation)] = values.as_slice() else {
        return false;
    };
    let Expr::Call(call) = negation.operand.as_ref() else {
        return false;
    };
    negation.op == ast::UnaryOp::Not
        && matches!(
            call.func.as_ref(),
            Expr::Attribute(attribute)
                if attribute.attr.as_str() == "endswith"
                    && matches!(attribute.value.as_ref(), Expr::Name(receiver) if receiver.id == value.id)
        )
        && call.arguments.keywords.is_empty()
        && matches!(
            &*call.arguments.args,
            [Expr::StringLiteral(suffix)] if suffix.value.to_str() == "/"
        )
}

/// the function `errors.append(<function>(<setting>))` makes the error with
fn error_function<'a>(statement: &'a Stmt, setting: &str) -> Option<&'a str> {
    let Stmt::Expr(ast::StmtExpr { value, .. }) = statement else {
        return None;
    };
    let Expr::Call(append) = value.as_ref() else {
        return None;
    };
    let Expr::Attribute(method) = append.func.as_ref() else {
        return None;
    };
    let [Expr::Call(error)] = &*append.arguments.args else {
        return None;
    };
    let (Expr::Name(function), [Expr::Name(argument)]) =
        (error.func.as_ref(), &*error.arguments.args)
    else {
        return None;
    };
    (method.attr.as_str() == "append" && argument.id == setting).then_some(function.id.as_str())
}

/// reports each setting the project's settings module gives a value django refuses at the
/// assignment of `file`'s that gives it
pub(in crate::types) fn report_invalid_setting_values(
    db: &dyn Db,
    file: ProgramFile<'_>,
    diagnostics: &mut TypeCheckDiagnostics,
) {
    let source_file = file.file(db);
    if db
        .rule_selection(source_file)
        .get(LintId::of(&INVALID_SETTING_VALUE))
        .is_none()
    {
        return;
    }
    let Some(settings) = db.django_settings_file() else {
        return;
    };
    let refused: Vec<&RefusedSetting> = refused_settings(db, settings)
        .iter()
        .filter(|refused| refused.assignment.file == source_file)
        .collect();
    if refused.is_empty() {
        return;
    }
    let env = ProgramEnvironment::from_file(file);
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let context = InferContext::new(db, &env, global_scope(db, file), source_file, file, &parsed);
    for refused in refused {
        let Some(builder) = context.report_lint(&INVALID_SETTING_VALUE, refused.assignment.value)
        else {
            continue;
        };
        let name = &refused.name;
        match &refused.refusal {
            Refusal::NotListOrTuple(kind) => {
                let mut diagnostic = builder
                    .into_diagnostic(format_args!("Setting `{name}` must be a list or a tuple"));
                diagnostic
                    .set_primary_annotation_message(format_args!("this is {}", kind.describe()));
                diagnostic.info("django raises `ImproperlyConfigured` as it loads the settings");
            }
            Refusal::NoTrailingSlash(id) => {
                let mut diagnostic =
                    builder.into_diagnostic(format_args!("Setting `{name}` must end with a slash"));
                diagnostic.info(format_args!("django's system checks refuse it as `{id}`"));
            }
            Refusal::NotModelLabel => {
                let mut diagnostic = builder.into_diagnostic(format_args!(
                    "Setting `{name}` must be of the form `app_label.model_name`"
                ));
                diagnostic.info(
                    "django raises `ImproperlyConfigured` as it sets up `django.contrib.auth`",
                );
            }
        }
    }
    diagnostics.extend(&context.finish().diagnostics);
}
