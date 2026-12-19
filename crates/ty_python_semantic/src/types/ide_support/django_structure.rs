//! what a django project's structure view reads from the checker: the models a module makes and
//! what django makes of each, the values a module's globals hold, and the class attributes django
//! reads off an app config or a command
//!
//! everything here is answered from what the checker knows of the code, and says so where it
//! cannot be told rather than answering with a guess

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::{self as ast};
use rustc_hash::FxHashSet;
use ty_module_resolver::{ImportingFile, file_to_module, resolve_module_for_import_from};
use ty_python_core::definition::{Definition, DefinitionKind, DefinitionState};
use ty_python_core::{ProgramFile, Truthiness, global_scope, place_table, use_def_map};

use crate::declaration::declaration;
use crate::place::{Place, place_from_bindings};
use crate::semantic_model::HasType;
use crate::types::dedicated::django::{
    self, ModelStructure, StructureMetaString, StructureRelationKind, StructureRelationTarget,
};
use crate::types::ide_support::{
    ImportAliasResolution, definitions_for_attribute, definitions_for_name,
};
use crate::types::infer::original_class_type;
use crate::types::{ClassBase, ClassLiteral, ProgramEnvironment, StaticClassLiteral, Type};
use crate::{Db, SemanticModel};

/// how a relation field relates its model to the one it points at
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DjangoRelationKind {
    ForeignKey,
    OneToOne,
    ManyToMany,
}

/// what a relation field's `to` argument names
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DjangoRelationTarget<'db> {
    /// the `class` statement of a model
    Model(Definition<'db>),
    /// a string django resolves once every model is registered: `"self"`, `"Model"` or
    /// `"app_label.Model"`
    Lazy(String),
    /// a setting of `django.conf.settings` that names the model as a string does:
    /// `settings.AUTH_USER_MODEL`
    Setting(Name),
    /// something else, or an argument that can't be read
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoRelation<'db> {
    pub kind: DjangoRelationKind,
    pub target: DjangoRelationTarget<'db>,
    /// the reverse accessor django adds to the target. `None` for a hidden relation, one whose
    /// name can't be read, and every relation of a model that may be abstract
    pub accessor: Option<DjangoAccessorName>,
}

/// the name of a reverse accessor, which django formats with the declaring model's app label
/// where the related name holds an `%(app_label)s` the model's `Meta` doesn't give
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoAccessorName {
    /// the literal text, the app label standing between each two of its pieces
    fragments: Box<[Box<str>]>,
}

impl DjangoAccessorName {
    /// the name, for a declaring model of the app labelled `app_label`
    pub fn with_app_label(&self, app_label: &str) -> String {
        self.fragments.join(app_label)
    }
}

/// a field django certainly gives a model as its own
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoModelField<'db> {
    /// the attribute the field is assigned to
    pub name: Name,
    /// the assignment, in the model's body or the abstract model's it is copied from
    pub declaration: Definition<'db>,
    /// the name of the field's class: `CharField`, `ForeignKey`
    pub class_name: Name,
    /// what reading the field off an instance gives, where the field class says: django-stubs
    /// say it, django's own source does not
    pub instance_type: Option<Type<'db>>,
    /// the `class` statement of the abstract model whose body declares the field, when that is
    /// not the model's own
    pub inherited_from: Option<Definition<'db>>,
    pub relation: Option<DjangoRelation<'db>>,
}

/// a string option of a model's `Meta`
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DjangoMetaString {
    Unset,
    Literal(String),
    /// set, to something other than a string the checker knows
    Unreadable,
}

/// what django makes of a model class
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoModelStructure<'db> {
    /// `None` when whether django makes it abstract can't be told
    pub abstract_model: Option<bool>,
    /// `None` when whether it is a proxy can't be told
    pub proxy: Option<bool>,
    /// its `Meta.app_label`
    pub app_label: DjangoMetaString,
    /// its `Meta.swappable`: the setting naming the model that may stand in for it
    pub swappable: DjangoMetaString,
    /// the fields django certainly gives it as its own, in the order they are declared
    pub fields: Vec<DjangoModelField<'db>>,
}

/// the `class` statements of `file` that make a django model as python runs the module: one in
/// a function body makes a model only if the function is called, and is left out
pub(crate) fn django_module_models<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Vec<Definition<'db>> {
    let program = file.program(db);
    django::module_model_classes(db, file)
        .filter_map(|model| django::class_as_read_by(db, model, program))
        .map(|model| model.definition(db))
        .collect()
}

/// what django makes of the model the `class` statement `model` makes. `None` for a statement
/// that makes no model
pub fn django_model_structure<'db>(
    db: &'db dyn Db,
    model: Definition<'db>,
) -> Option<DjangoModelStructure<'db>> {
    let model = static_class(db, model)?;
    let program = model.program_file(db).program(db);
    let twin = django::creation_twin(db, model)?;
    if !django::module_model_classes(db, model.program_file(db)).any(|made| made == twin) {
        return None;
    }
    // the creation readings answer in classes of their own, which are handed out as the
    // reading `model` was asked in reads them
    let ordinary = |class: StaticClassLiteral<'db>| {
        django::class_as_read_by(db, class, program).map(|class| class.definition(db))
    };
    let ModelStructure {
        abstract_model,
        proxy,
        app_label,
        swappable,
        fields,
    } = django::model_structure(db, twin);
    let meta_string = |value: &StructureMetaString| match value {
        StructureMetaString::Unset => DjangoMetaString::Unset,
        StructureMetaString::Literal(label) => DjangoMetaString::Literal(label.to_string()),
        StructureMetaString::Unreadable => DjangoMetaString::Unreadable,
    };
    Some(DjangoModelStructure {
        abstract_model: *abstract_model,
        proxy: *proxy,
        app_label: meta_string(app_label),
        swappable: meta_string(swappable),
        fields: fields
            .iter()
            .map(|field| DjangoModelField {
                name: field.name.clone(),
                declaration: field.declaration,
                class_name: field.field_class.name(db).clone(),
                instance_type: django::field_instance_type(db, model, &field.name),
                inherited_from: field.inherited_from.and_then(ordinary),
                relation: field.relation.as_ref().map(|relation| DjangoRelation {
                    kind: match relation.kind {
                        StructureRelationKind::ForeignKey => DjangoRelationKind::ForeignKey,
                        StructureRelationKind::OneToOne => DjangoRelationKind::OneToOne,
                        StructureRelationKind::ManyToMany => DjangoRelationKind::ManyToMany,
                    },
                    target: match &relation.target {
                        StructureRelationTarget::Model(target) => ordinary(*target)
                            .map_or(DjangoRelationTarget::Unknown, DjangoRelationTarget::Model),
                        StructureRelationTarget::Lazy(target) => {
                            DjangoRelationTarget::Lazy(target.to_string())
                        }
                        StructureRelationTarget::Setting(name) => {
                            DjangoRelationTarget::Setting(name.clone())
                        }
                        StructureRelationTarget::Unknown => DjangoRelationTarget::Unknown,
                    },
                    accessor: relation
                        .accessor
                        .as_ref()
                        .map(|accessor| DjangoAccessorName {
                            fragments: accessor.fragments().into(),
                        }),
                }),
            })
            .collect(),
    })
}

/// what `getattr(cls, name)` gives on the class a `class` statement makes, as the class bodies
/// along its mro bind it
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassAttributeValue {
    /// no class along the mro binds it
    Absent,
    String(String),
    Bool(bool),
    /// something other than a string or a boolean the checker knows exactly, or a binding that
    /// can't be told
    Other,
}

/// [`ClassAttributeValue`] of `name` on the class `class` makes
pub fn class_attribute_value<'db>(
    db: &'db dyn Db,
    class: Definition<'db>,
    name: &str,
) -> ClassAttributeValue {
    let Some(class) = static_class(db, class) else {
        return ClassAttributeValue::Other;
    };
    match django::class_attribute(db, class, name) {
        Ok(None) => ClassAttributeValue::Absent,
        Ok(Some(ty)) => {
            if let Some(literal) = ty.as_string_literal() {
                ClassAttributeValue::String(literal.value(db).to_string())
            } else if let Some(value) = ty.as_bool_literal() {
                ClassAttributeValue::Bool(value)
            } else {
                ClassAttributeValue::Other
            }
        }
        Err(()) => ClassAttributeValue::Other,
    }
}

/// the function `getattr(cls, name)` gives on the class a `class` statement makes, as the class
/// bodies along its mro bind it: the `def` statement of a method. `None` where no class binds
/// it, it is bound to something other than a function, or that can't be told
pub fn class_attribute_function<'db>(
    db: &'db dyn Db,
    class: Definition<'db>,
    name: &str,
) -> Option<Definition<'db>> {
    let class = static_class(db, class)?;
    let function = django::class_attribute(db, class, name)
        .ok()??
        .as_function_literal()?;
    Some(function.definition(db))
}

/// the first of `bases`, by qualified name, that the class a `class` statement makes is or
/// inherits every one of `members` from unchanged, as its index in `bases` (see
/// [`django::inherited_unchanged`])
pub(crate) fn class_inherits_unchanged<'db>(
    db: &'db dyn Db,
    class: Definition<'db>,
    bases: &[&str],
    members: &[&str],
) -> Option<usize> {
    django::inherited_unchanged(db, static_class(db, class)?, bases, members)
}

/// the `class` statement of the class what `expr` is an instance of, where the checker knows it
pub(crate) fn instance_class_definition<'db>(
    model: &SemanticModel<'db>,
    expr: &ast::Expr,
) -> Option<Definition<'db>> {
    let db = model.db();
    let env = &ProgramEnvironment::from_file(model.program_file());
    let class = expr
        .inferred_type(model)?
        .as_nominal_instance()?
        .class(db, env)
        .class_literal(db)
        .as_static()?;
    Some(class.definition(db))
}

/// what `bool(expr)` gives as python runs the code, where the checker knows: `None` where it
/// may be either
///
/// the checker reads `TYPE_CHECKING` as true, which python never does: a test of `typing`'s is
/// false at run time, and its negation true. it reads any other constant of that name as true
/// too, whatever the module binds it to, so a test of one is left undecided
pub(crate) fn runtime_truthiness(model: &SemanticModel<'_>, expr: &ast::Expr) -> Option<bool> {
    let db = model.db();
    if let ast::Expr::UnaryOp(ast::ExprUnaryOp {
        op: ast::UnaryOp::Not,
        operand,
        ..
    }) = expr
    {
        return runtime_truthiness(model, operand).map(|truth| !truth);
    }
    match names_type_checking(model, expr) {
        Some(true) => return Some(false),
        Some(false) => return None,
        None => {}
    }
    let ty = expr.inferred_type(model)?;
    match ty.bool(db, &model.program_environment()) {
        Truthiness::AlwaysTrue => Some(true),
        Truthiness::AlwaysFalse => Some(false),
        Truthiness::Ambiguous | Truthiness::Uninhabited => None,
    }
}

/// whether what `expr` evaluates to may be anything, as far as the checker knows: its type is
/// `Unknown` or `Any`, or a union holding one, as a name a library binds through code the
/// checker can't follow is
pub(crate) fn may_be_anything(model: &SemanticModel<'_>, expr: &ast::Expr) -> bool {
    let db = model.db();
    match expr.inferred_type(model) {
        None => true,
        Some(Type::Union(union)) => union.elements(db).iter().any(Type::is_dynamic),
        Some(ty) => ty.is_dynamic(),
    }
}

/// whether `expr` is the `TYPE_CHECKING` constant of `typing` or `typing_extensions`: `Some(true)`
/// where it is, `Some(false)` where it is another name spelled `TYPE_CHECKING`, and `None` where it
/// is neither
fn names_type_checking(model: &SemanticModel<'_>, expr: &ast::Expr) -> Option<bool> {
    let db = model.db();
    let (definitions, spelled) = match expr {
        ast::Expr::Name(name) => (
            definitions_for_name(
                model,
                &name.id,
                name.into(),
                ImportAliasResolution::ResolveAliases,
            ),
            name.id.as_str(),
        ),
        ast::Expr::Attribute(attribute) => (
            definitions_for_attribute(model, attribute),
            attribute.attr.as_str(),
        ),
        _ => return None,
    };
    let typing = !definitions.is_empty()
        && definitions.iter().all(|definition| {
            declaration(db, definition)
                .and_then(|declaration| declaration.qualified_name)
                .is_some_and(|name| TYPE_CHECKING.contains(&name.as_str()))
        });
    if typing {
        Some(true)
    } else {
        (spelled == TYPE_CHECKING_NAME).then_some(false)
    }
}

const TYPE_CHECKING_NAME: &str = "TYPE_CHECKING";
/// the constants that are `True` to a type checker and `False` at run time
const TYPE_CHECKING: [&str; 2] = ["typing.TYPE_CHECKING", "typing_extensions.TYPE_CHECKING"];

/// the `class` statements of the classes the globals of `file` hold once the module has run,
/// with the global's name: `inspect.getmembers(module, inspect.isclass)` as far as the checker
/// knows it, imported classes included. `None` where a global may or may not hold a class
pub(crate) fn module_global_classes<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Option<Vec<(Name, Definition<'db>)>> {
    let scope = global_scope(db, file);
    let env = ProgramEnvironment::from_scope(scope);
    let table = place_table(db, scope);
    let use_def = use_def_map(db, scope);
    let mut classes = Vec::new();
    for (symbol, bindings) in use_def.all_end_of_scope_symbol_bindings() {
        let ty = match place_from_bindings(db, &env, bindings).place {
            Place::Undefined => continue,
            Place::Defined(defined) if defined.is_definitely_defined() => defined.ty,
            Place::Defined(_) => return None,
        };
        let Type::ClassLiteral(class) = ty else {
            // a union holding a class holds it on some paths only
            if let Type::Union(union) = ty
                && union
                    .elements(db)
                    .iter()
                    .any(|element| matches!(element, Type::ClassLiteral(_)))
            {
                return None;
            }
            continue;
        };
        let ClassLiteral::Static(class) = class else {
            return None;
        };
        classes.push((table.symbol(symbol).name().clone(), class.definition(db)));
    }
    Some(classes)
}

/// whether the module `file` binds no global `name` anywhere: not in its body, and not through
/// any import
pub(crate) fn module_global_is_unbound(db: &dyn Db, file: ProgramFile<'_>, name: &str) -> bool {
    place_table(db, global_scope(db, file))
        .symbol_id(name)
        .is_none()
}

/// the definition the global `name` of `file` holds once the module has run, followed through
/// the imports that bind it: the assignment in `settings/base.py` that a `from .base import *`
/// brings in. `None` where the global may be unbound, may hold one of several bindings, or is
/// bound by an import that can't be followed
pub fn module_global_definition<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &str,
) -> Option<Definition<'db>> {
    global_definition(db, file, name, &mut FxHashSet::default())
}

fn global_definition<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &str,
    visiting: &mut FxHashSet<(ProgramFile<'db>, Name)>,
) -> Option<Definition<'db>> {
    // a module that imports a name from itself, around a loop of star imports, binds nothing new
    if !visiting.insert((file, Name::new(name))) {
        return None;
    }
    let scope = global_scope(db, file);
    let env = ProgramEnvironment::from_scope(scope);
    let symbol = place_table(db, scope).symbol_id(name)?;
    let use_def = use_def_map(db, scope);
    match place_from_bindings(db, &env, use_def.end_of_scope_symbol_bindings(symbol)).place {
        Place::Defined(defined) if defined.is_definitely_defined() => {}
        _ => return None,
    }
    let mut live = use_def
        .end_of_scope_symbol_bindings(symbol)
        .filter_map(|binding| match binding.binding {
            DefinitionState::Defined(definition) => Some(definition),
            DefinitionState::Undefined | DefinitionState::Deleted => None,
        });
    let definition = live.next()?;
    if live.next().is_some() {
        return None;
    }

    let module = parsed_module(db, file.python_file(db)).load(db);
    let (import, imported) = match definition.kind(db) {
        DefinitionKind::ImportFrom(import) => (
            import.import(&module),
            import.alias(&module).name.id.clone(),
        ),
        DefinitionKind::StarImport(import) => (import.import(&module), Name::new(name)),
        _ => return Some(definition),
    };
    let importing = ImportingFile::File(file.file(db), env.resolver_environment(db));
    let target = resolve_module_for_import_from(db, importing, import)?.file(db)?;
    global_definition(
        db,
        ProgramFile::new(db, target, file.program(db)),
        &imported,
        visiting,
    )
}

/// whether python making the class a `class` statement makes hands the class to code that is
/// neither django's nor the standard library's: its metaclass is, and so is the
/// `__init_subclass__` of each class it inherits from, any of which may keep it or register it.
/// `true` where a base can't be told
pub(crate) fn class_creation_hands_over(db: &dyn Db, class: Definition<'_>) -> bool {
    let Some(literal) = original_class_type(db, class) else {
        return true;
    };
    let is_trusted = |class: ClassLiteral<'_>| {
        class.as_static().is_some_and(|class| {
            let definition = class.definition(db);
            crate::django_registry::is_djangos_own(db, definition)
                || file_to_module(db, definition.program_file(db).resolver_file(db))
                    .and_then(|module| module.search_path(db))
                    .is_some_and(ty_module_resolver::SearchPath::is_standard_library)
        })
    };
    let metaclass_trusted = match literal.metaclass(db) {
        Type::ClassLiteral(metaclass) => is_trusted(metaclass),
        _ => false,
    };
    if !metaclass_trusted {
        return true;
    }
    literal
        .default_specialization(db)
        .iter_mro(db)
        .skip(1)
        .any(|base| match base {
            ClassBase::Class(base) => {
                let base = base.class_literal(db);
                !is_trusted(base)
                    && base
                        .as_static()
                        .is_none_or(|base| defines_init_subclass(db, base))
            }
            ClassBase::Generic | ClassBase::Protocol | ClassBase::TypedDict(_) => false,
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => true,
        })
}

/// whether the body of the class statement of `class` binds `__init_subclass__`
fn defines_init_subclass(db: &dyn Db, class: StaticClassLiteral<'_>) -> bool {
    let definition = class.definition(db);
    let DefinitionKind::Class(node) = definition.kind(db) else {
        return true;
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let binds = |target: &ast::Expr| matches!(target, ast::Expr::Name(name) if name.id.as_str() == "__init_subclass__");
    node.node(&module)
        .body
        .iter()
        .any(|statement| match statement {
            ast::Stmt::FunctionDef(function) => function.name.id.as_str() == "__init_subclass__",
            ast::Stmt::Assign(assign) => assign.targets.iter().any(binds),
            ast::Stmt::AnnAssign(assign) => binds(&assign.target),
            _ => false,
        })
}

fn static_class<'db>(db: &'db dyn Db, class: Definition<'db>) -> Option<StaticClassLiteral<'db>> {
    original_class_type(db, class)?.as_static()
}
