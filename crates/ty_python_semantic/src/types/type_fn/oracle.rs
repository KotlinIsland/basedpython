//! Answers what the body of a type function asks about types.
//!
//! The answers come from the queries the checker itself uses, run inside the query that evaluates
//! the application. So an application is evaluated again when something the body asked about
//! changes, and only then.

use ruff_python_ast::name::Name;
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use ty_module_resolver::{KnownModule, ModuleName, file_to_module, resolve_module_confident};
use ty_python_core::scope::ScopeId;
use ty_python_core::{ProgramFile, Truthiness};

use crate::Db;
use crate::place::{ModuleGlobals, builtins_symbol, imported_symbol, known_module_symbol};
use crate::types::anon_named_tuple::anon_named_tuple_of_fields;
use crate::types::call::CallArguments;
use crate::types::callable::CallableType;
use crate::types::class::NamedTupleField;
use crate::types::function::FunctionType;
use crate::types::gradual::GradualReading;
use crate::types::infer::InferenceFlags;
use crate::types::list_members::all_members;
use crate::types::literal::LiteralValueTypeKind;
use crate::types::signatures::{Parameter, Parameters, Signature};
use crate::types::tuple::{Tuple, TuplePart, TupleSpec, TupleSpecBuilder, TupleType};
use crate::types::type_arguments::leaves_type_arguments_out;
use crate::types::type_fn::process::Worker;
use crate::types::type_fn::program::{Named, TypeFnProgram, type_fn_program};
use crate::types::type_fn::{
    TypeArgumentsError, TypeFnOutcome, bind_type_arguments, execution_is_permitted,
};
use crate::types::visitor::any_over_type_including_alias_arguments;
use crate::types::{
    ClassBase, ClassLiteral, IntersectionType, KnownClass, KnownInstanceType, ProgramEnvironment,
    SubclassOfType, Type, TypeContext, UnionType,
};

/// How many applications may be made inside one another.
///
/// The limit applies to one application and what its body makes, whatever has been evaluated
/// before, so whether an application has a type does not depend on which is evaluated first.
const MAX_DEPTH: usize = 100;

type Application<'db> = (FunctionType<'db>, Box<[Type<'db>]>);

/// What a class with no type arguments stands for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BareClass {
    /// `list` is `list[*]`, and a type parameter with a default takes it, as in an annotation.
    Annotated,
    /// `list` is every `list`, as it is in `isinstance`: `X <= list` holds for `list[int]`.
    EverySpecialization,
}

/// One application of a type function, with those its body makes.
pub(super) struct Conversation<'db, 'a> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
    /// The module scope of the type function that was applied first.
    scope: ScopeId<'db>,
    worker: &'a mut Worker,
    /// Everything python holds a reference to, by the number it knows it as.
    known: Vec<Named<'db>>,
    /// The types an operator of a body made, read with [`BareClass::EverySpecialization`], by the
    /// same numbers. `Box | None` takes every `Box` in `X <= (Box | None)`, as `Box` does in
    /// `X <= Box`, which the type it is does not say.
    widest: FxHashMap<usize, Type<'db>>,
    running: Vec<Application<'db>>,
    finished: FxHashMap<Application<'db>, TypeFnOutcome<'db>>,
    /// Whether a body was told of a type that is still being worked out. What it returns is then
    /// not what it will return once the type is known.
    met_divergent: bool,
}

impl<'db, 'a> Conversation<'db, 'a> {
    pub(super) fn new(
        db: &'db dyn Db,
        env: &'a ProgramEnvironment<'db>,
        scope: ScopeId<'db>,
        worker: &'a mut Worker,
    ) -> Self {
        Self {
            db,
            env,
            scope,
            worker,
            known: Vec::new(),
            widest: FxHashMap::default(),
            running: Vec::new(),
            finished: FxHashMap::default(),
            met_divergent: false,
        }
    }

    /// Runs the body of `function` with `arguments`, one for each type parameter.
    ///
    /// An error means that the worker cannot be used again.
    pub(super) fn apply(
        &mut self,
        function: FunctionType<'db>,
        arguments: &[Type<'db>],
    ) -> Result<TypeFnOutcome<'db>, String> {
        let application: Application<'db> = (function, arguments.into());
        if let Some(outcome) = self.finished.get(&application) {
            return Ok(outcome.clone());
        }
        if self.running.contains(&application) {
            return Ok(TypeFnOutcome::Failed(
                "it applies itself to the same type arguments".to_string(),
            ));
        }
        if self.running.len() >= MAX_DEPTH {
            return Ok(TypeFnOutcome::Failed(format!(
                "it makes more than {MAX_DEPTH} applications inside one another"
            )));
        }
        if let Err(refusal) = execution_is_permitted(self.db, function.file(self.db)) {
            return Ok(TypeFnOutcome::Refused(refusal));
        }
        let program = match type_fn_program(self.db, function, self.worker.version()) {
            Ok(program) => program,
            Err(error) => return Ok(TypeFnOutcome::Failed(error.clone())),
        };

        self.running.push(application.clone());
        let outcome = self.run(function, arguments, program);
        self.running.pop();
        let outcome = match outcome? {
            _ if self.met_divergent => super::depends_on_itself(),
            TypeFnOutcome::Type(ty) => self.check_declared_return(function, arguments, ty),
            outcome => outcome,
        };
        self.finished.insert(application, outcome.clone());
        Ok(outcome)
    }

    fn run(
        &mut self,
        function: FunctionType<'db>,
        arguments: &[Type<'db>],
        program: &TypeFnProgram<'db>,
    ) -> Result<TypeFnOutcome<'db>, String> {
        super::process::count_run();
        let names: serde_json::Map<String, Value> = program
            .names
            .iter()
            .map(|(name, named)| (name.to_string(), self.introduce(*named)))
            .collect();
        let arguments: Option<Vec<Value>> = super::type_parameters(self.db, function)
            .zip(arguments)
            .map(|(parameter, argument)| {
                if !parameter.is_typevartuple(self.db) {
                    return Some(self.introduce_type(*argument));
                }
                let elements = argument.exact_tuple_instance_spec(self.db)?;
                let elements: Vec<Type<'db>> =
                    elements.as_fixed_length()?.iter_all_elements().collect();
                Some(self.introduce_types(elements))
            })
            .collect();
        let Some(arguments) = arguments else {
            return Ok(TypeFnOutcome::Failed(
                "how many type arguments it is applied to is not known".to_string(),
            ));
        };
        self.worker.send(&json!({
            "op": "eval",
            "name": function.name(self.db).as_str(),
            "source": program.source,
            "file": function.file(self.db).path(self.db).as_str(),
            "names": names,
            "arguments": arguments,
        }))?;

        loop {
            // the checker may be waiting for this thread to stop so that it can take an edit
            self.db.unwind_if_revision_cancelled();
            let message = self.worker.receive()?;
            match message["op"].as_str() {
                Some("result") => {
                    return Ok(
                        match self.read_type(&message["type"], BareClass::Annotated) {
                            Ok(ty) => TypeFnOutcome::Type(ty),
                            Err(error) => TypeFnOutcome::Failed(error),
                        },
                    );
                }
                Some("rejected") => return Ok(TypeFnOutcome::TypeError(text(&message["message"]))),
                Some("failed") => return Ok(TypeFnOutcome::Failed(text(&message["message"]))),
                _ => {
                    let answer = self.answer(&message)?;
                    self.worker.send(&answer)?;
                }
            }
        }
    }

    /// The declared return type is what the checker takes an application for until its arguments
    /// are known, so a result outside it would make code checked against it wrong.
    fn check_declared_return(
        &self,
        function: FunctionType<'db>,
        arguments: &[Type<'db>],
        ty: Type<'db>,
    ) -> TypeFnOutcome<'db> {
        let (db, env) = (self.db, self.env);
        match super::annotated_return_type(db, function, arguments) {
            Some(declared) if !ty.is_assignable_to(db, env, declared) => {
                TypeFnOutcome::Failed(format!(
                    "it returned `{}`, which is not assignable to its declared return type `{}`",
                    ty.display(db, env),
                    declared.display(db, env)
                ))
            }
            _ => TypeFnOutcome::Type(ty),
        }
    }

    fn answer(&mut self, question: &Value) -> Result<Value, String> {
        let answered = match question["op"].as_str() {
            Some("describe") => self.subject(question).map(|ty| self.describe(ty)),
            Some("args") => self
                .subject(question)
                .and_then(|ty| self.type_arguments(ty)),
            Some("mro") => self.subject(question).map(|ty| {
                let mro = self.mro(ty);
                self.introduce_types(mro)
            }),
            Some("union_members") => self.subject(question).map(|ty| {
                let members = match ty {
                    Type::Union(union) => union.elements(self.db).to_vec(),
                    _ => Vec::new(),
                };
                self.introduce_types(members)
            }),
            Some("member_names") => self.subject(question).map(|ty| {
                let mut names: Vec<String> = all_members(self.db, self.env, ty)
                    .into_iter()
                    .map(|member| member.name.to_string())
                    .collect();
                names.sort_unstable();
                json!(names)
            }),
            Some("member") => self.subject(question).map(|ty| {
                ty.member(self.db, self.env, &text(&question["name"]))
                    .ignore_possibly_undefined()
                    .map_or(Value::Null, |member| self.introduce_type(member))
            }),
            Some("attribute") => self.attribute(question),
            Some("bases") => self.bases(question),
            Some("truth") => self
                .subject(question)
                .map(|ty| match ty.bool(self.db, self.env) {
                    Truthiness::AlwaysTrue => Value::Bool(true),
                    Truthiness::AlwaysFalse => Value::Bool(false),
                    Truthiness::Ambiguous | Truthiness::Uninhabited => Value::Null,
                }),
            Some("value") => self.subject(question).map(|ty| {
                ty.member(self.db, self.env, "value")
                    .ignore_possibly_undefined()
                    .and_then(|value| self.known_value(value))
                    .unwrap_or(Value::Null)
            }),
            Some("accepts") => self.accepts(question).map(Value::from),
            Some("definer") => self
                .subject(question)
                .map(|ty| self.definer(ty, &text(&question["name"])).into()),
            Some("refusal") => Ok(self
                .read_type(&question["type"], BareClass::Annotated)
                .err()
                .into()),
            Some("module_member") => self.module_member(question),
            Some("relation") => self.relation(question).map(Value::from),
            Some("make") => self.make(&question["type"]),
            Some("apply") => match self.nested_application(question)? {
                TypeFnOutcome::Type(ty) => Ok(self.introduce_type(ty)),
                TypeFnOutcome::TypeError(message) => {
                    return Ok(json!({ "op": "rejected", "message": message }));
                }
                TypeFnOutcome::Failed(message) | TypeFnOutcome::Refused(message) => Err(message),
            },
            _ => return Err(format!("it asked something unknown: {question}")),
        };
        Ok(match answered {
            Ok(value) => json!({ "op": "answer", "value": value }),
            Err(message) => json!({ "op": "failed", "message": message }),
        })
    }

    /// Gives a number to a type python wrote, which python then writes it as. A type made out of
    /// another is written with the number of that one, however many went into it.
    fn make(&mut self, written: &Value) -> Result<Value, String> {
        match written["k"].as_str() {
            Some("type") => return Ok(written["v"].clone()),
            // the class itself, which can still be given type arguments
            Some("class")
                if let Type::ClassLiteral(class) =
                    self.named_value(&written["v"][0], &written["v"][1])? =>
            {
                return Ok(self.introduce(Named::Class(class))["id"].take());
            }
            _ => {}
        }
        let ty = self.read_type(written, BareClass::Annotated)?;
        let widest = self.read_type(written, BareClass::EverySpecialization)?;
        let id = self.known.len();
        let number = self.introduce_type(ty);
        self.widest.insert(id, widest);
        Ok(number)
    }

    /// The value of type `ty` as python writes it, if the type has only one.
    fn known_value(&mut self, ty: Type<'db>) -> Option<Value> {
        let db = self.db;
        if let Some(tuple) = ty.exact_tuple_instance_spec(db) {
            let elements = tuple
                .as_fixed_length()?
                .iter_all_elements()
                .map(|element| self.known_value(element))
                .collect::<Option<Vec<_>>>()?;
            return Some(json!({ "k": "tuple", "v": elements }));
        }
        if ty.is_none(db) {
            return Some(json!({ "k": "none", "v": null }));
        }
        let named = match ty {
            Type::LiteralValue(literal) => match literal.kind() {
                LiteralValueTypeKind::Enum(_) => Named::Type(ty),
                kind => return self.literal(kind),
            },
            Type::ClassLiteral(class) => Named::Class(class),
            _ => return None,
        };
        Some(json!({ "k": "named", "v": self.introduce(named) }))
    }

    /// Whether an operator method of a value takes the operands it is given. python's own return
    /// `NotImplemented` for the ones their annotations leave out.
    fn accepts(&self, question: &Value) -> Result<bool, String> {
        let (db, env) = (self.db, self.env);
        let operands = question["operands"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|operand| self.read_type(operand, BareClass::Annotated))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(self
            .subject(question)?
            .try_call_dunder(
                db,
                env,
                &text(&question["name"]),
                CallArguments::positional(operands),
                TypeContext::default(),
            )
            .is_ok())
    }

    /// The module and `__qualname__` of the class an attribute of an instance of `ty` is from.
    fn definer(&self, ty: Type<'db>, name: &str) -> Option<Value> {
        let db = self.db;
        ty.nominal_class(db, self.env)?
            .iter_mro(db)
            .filter_map(ClassBase::into_class)
            .find(|class| {
                !class
                    .own_class_member(db, self.env, None, name)
                    .is_undefined()
            })
            .map(|class| {
                let (_, module, qualname) = self.class_names(class.class_literal(db));
                json!([module, qualname])
            })
    }

    fn nested_application(&mut self, question: &Value) -> Result<TypeFnOutcome<'db>, String> {
        let Some(Named::TypeFunction(function)) = self.lookup(&question["function"]) else {
            return Ok(TypeFnOutcome::Failed(
                "it applied something that is not a type def".to_string(),
            ));
        };
        let arguments = self
            .read_elements(question["arguments"].as_array().into_iter().flatten())
            .map_err(TypeArgumentsError::DoNotFit)
            .and_then(|given| bind_type_arguments(self.db, self.env, function, &given));
        Ok(match arguments {
            Err(TypeArgumentsError::DoNotFit(error)) => TypeFnOutcome::Failed(error),
            Err(TypeArgumentsError::OutOfBounds(error)) => TypeFnOutcome::TypeError(error),
            Ok(arguments) => match self.apply(function, &arguments)? {
                TypeFnOutcome::Failed(error) | TypeFnOutcome::Refused(error) => {
                    TypeFnOutcome::Failed(super::not_evaluated(self.db, function, &error))
                }
                outcome => outcome,
            },
        })
    }

    fn introduce(&mut self, named: Named<'db>) -> Value {
        if let Named::Type(ty) = named {
            self.met_divergent |= super::is_divergent(self.db, self.env, ty);
        }
        let id = self.known.len();
        self.known.push(named);
        match named {
            Named::Type(Type::LiteralValue(literal))
                if let LiteralValueTypeKind::Enum(_) = literal.kind() =>
            {
                let member = self.literal(literal.kind()).unwrap_or_default();
                json!({ "k": "member", "id": id, "v": member["v"] })
            }
            // a body has the class itself, which is the one its arguments are made of
            Named::Class(class) if class.is_known(self.db, KnownClass::TypeInfo) => {
                json!({ "k": "type_info", "id": id })
            }
            Named::Class(class) => {
                let (name, module, qualname) = self.class_names(class);
                json!({
                    "k": "class",
                    "id": id,
                    "doc": class
                        .definition(self.db)
                        .and_then(|definition| definition.docstring(self.db)),
                    "names": {
                        "__name__": name,
                        "__module__": module,
                        "__qualname__": qualname,
                    },
                })
            }
            Named::Alias(alias) => {
                let module = self.module_name(alias.definition(self.db).program_file(self.db));
                json!({
                    "k": "type",
                    "id": id,
                    "names": { "__name__": alias.name(self.db), "__module__": module },
                })
            }
            Named::Type(ty) => {
                let name = match ty {
                    Type::NewTypeInstance(newtype) => Some(newtype.name(self.db).as_str()),
                    _ => None,
                };
                json!({ "k": "type", "id": id, "names": { "__name__": name } })
            }
            Named::TypeFunction(function) => {
                json!({ "k": "function", "id": id, "name": function.name(self.db).as_str() })
            }
            Named::Module(module) => {
                let name = match module {
                    Type::ModuleLiteral(module) => module.module(self.db).name(self.db).to_string(),
                    _ => String::new(),
                };
                json!({ "k": "module", "id": id, "name": name })
            }
        }
    }

    fn introduce_type(&mut self, ty: Type<'db>) -> Value {
        self.introduce(Named::Type(ty.resolve_type_alias(self.db)))["id"].take()
    }

    fn introduce_types(&mut self, types: impl IntoIterator<Item = Type<'db>>) -> Value {
        types
            .into_iter()
            .map(|ty| self.introduce_type(ty))
            .collect::<Vec<_>>()
            .into()
    }

    fn lookup(&self, id: &Value) -> Option<Named<'db>> {
        let id = usize::try_from(id.as_u64()?).ok()?;
        self.known.get(id).copied()
    }

    fn subject(&self, question: &Value) -> Result<Type<'db>, String> {
        self.known_type(&question["type"], BareClass::Annotated)
    }

    fn known_type(&self, id: &Value, bare: BareClass) -> Result<Type<'db>, String> {
        match self.lookup(id) {
            Some(Named::Type(ty)) => Ok(match bare {
                BareClass::Annotated => ty,
                BareClass::EverySpecialization => id
                    .as_u64()
                    .and_then(|id| usize::try_from(id).ok())
                    .and_then(|id| self.widest.get(&id).copied())
                    .unwrap_or(ty),
            }),
            Some(Named::Class(class)) => self.class_type(class, bare),
            Some(Named::Alias(alias)) => {
                self.value_type(Type::KnownInstance(KnownInstanceType::TypeAliasType(alias)))
            }
            Some(Named::TypeFunction(_) | Named::Module(_)) | None => {
                Err("it used something that is not a type as one".to_string())
            }
        }
    }

    fn class_type(&self, class: ClassLiteral<'db>, bare: BareClass) -> Result<Type<'db>, String> {
        let (db, env) = (self.db, self.env);
        if bare == BareClass::EverySpecialization && class.generic_context(db).is_some() {
            return Ok(Type::instance(db, env, class.top_materialization(db)));
        }
        self.value_type(Type::ClassLiteral(class))
    }

    /// The type a value denotes where a type is written.
    fn value_type(&self, value: Type<'db>) -> Result<Type<'db>, String> {
        let (db, env) = (self.db, self.env);
        value
            .in_type_expression(db, self.scope, None, InferenceFlags::empty())
            .map(|ty| {
                let ty = ty.resolve_type_alias(db);
                if leaves_type_arguments_out(db, value) {
                    ty.top_materialization(db, env)
                } else {
                    ty
                }
            })
            .map_err(|_| format!("`{}` is not a type", value.display(db, env)))
    }

    fn relation(&self, question: &Value) -> Result<bool, String> {
        let (db, env) = (self.db, self.env);
        let relation = question["relation"].as_str();
        let bare = if relation == Some("equivalent") {
            BareClass::Annotated
        } else {
            BareClass::EverySpecialization
        };
        let left = self.read_type(&question["left"], bare)?;
        let right = self.read_type(&question["right"], bare)?;
        Ok(match relation {
            Some("subtype") => left.is_subtype_of(db, env, right),
            Some("assignable") => left.is_assignable_to(db, env, right),
            Some("disjoint") => left.is_disjoint_from(db, env, right),
            _ => left.is_equivalent_to(db, env, right),
        })
    }

    fn module_member(&mut self, question: &Value) -> Result<Value, String> {
        let (db, env) = (self.db, self.env);
        let name = text(&question["name"]);
        let Some(Named::Module(module)) = self.lookup(&question["module"]) else {
            return Err("it read an attribute of something that is not a module".to_string());
        };
        let Some(member) = module.member(db, env, &name).ignore_possibly_undefined() else {
            return Err(format!("`{}` has no `{name}`", module.display(db, env)));
        };
        match Named::from_value(db, self.scope, member) {
            Some(named) => Ok(self.introduce(named)),
            None => Err(format!(
                "`{name}` is a value of another module of the project. a type def can use the \
                 classes, type aliases and type defs of one, but not its values"
            )),
        }
    }

    /// What reading an attribute of a type in a body gives: `Color.RED`, `Outer.Inner`,
    /// `Holder.F`.
    fn attribute(&mut self, question: &Value) -> Result<Value, String> {
        let (db, env) = (self.db, self.env);
        let name = text(&question["name"]);
        let class = match self.lookup(&question["type"]) {
            Some(Named::Class(class)) => Some(class),
            _ => self.class_of(self.subject(question)?),
        };
        let Some(member) = class.and_then(|class| {
            Type::ClassLiteral(class)
                .member(db, env, &name)
                .ignore_possibly_undefined()
        }) else {
            return Ok(Value::Null);
        };
        let named = match member {
            Type::LiteralValue(literal) if let LiteralValueTypeKind::Enum(_) = literal.kind() => {
                Some(Named::Type(member))
            }
            _ => Named::from_value(db, self.scope, member),
        };
        named.map(|named| self.introduce(named)).ok_or_else(|| {
            format!(
                "`{name}` is a value of a class. a type def can use the classes, enum members \
                 and type defs in one, but not its other values"
            )
        })
    }

    fn describe(&self, ty: Type<'db>) -> Value {
        let (db, env) = (self.db, self.env);
        let kind = match ty {
            Type::Dynamic(_) | Type::Divergent(_) => "dynamic",
            Type::Never => "never",
            Type::Union(_) => "union",
            Type::Intersection(_) | Type::EnumComplement(_) => "intersection",
            Type::LiteralValue(literal) if self.literal(literal.kind()).is_some() => "literal",
            Type::Callable(_) => "callable",
            Type::SubclassOf(_) | Type::ClassLiteral(_) | Type::GenericAlias(_) => "class_of",
            _ if self.class_of(ty).is_some() => "class",
            Type::ProtocolInstance(_) => "protocol",
            Type::TypedDict(_) => "typed_dict",
            _ => "other",
        };
        let literal = match ty {
            Type::LiteralValue(literal) => self.literal(literal.kind()),
            _ => None,
        };
        let class = match ty {
            Type::NewTypeInstance(_) => None,
            _ => self.class_of(ty),
        };
        let (name, module, qualname) = match class {
            // the class of `None` is in `types`, but is named after nothing a program writes
            Some(class) if class.is_known(db, KnownClass::NoneType) => (
                Some("NoneType".to_string()),
                Some("builtins".to_string()),
                Some("NoneType".to_string()),
            ),
            Some(class) => {
                let (name, module, qualname) = self.class_names(class);
                (Some(name), module, Some(qualname))
            }
            None => match ty {
                Type::NewTypeInstance(newtype) => (Some(newtype.name(db).to_string()), None, None),
                _ => (None, None, None),
            },
        };
        json!({
            "kind": kind,
            "name": name,
            "module": module,
            "qualname": qualname,
            "literal": literal,
            "bare": self.has_no_arguments(ty),
            "structural": matches!(ty, Type::ProtocolInstance(_) | Type::TypedDict(_)),
            // following the arguments of one of these comes back to it, or never ends
            "recursive": any_over_type_including_alias_arguments(db, env, ty, |ty| {
                matches!(ty, Type::TypeAlias(alias) if alias.is_recursive(db))
            }),
            "display": ty.display(db, env).to_string(),
        })
    }

    /// The `__name__`, `__module__` and `__qualname__` of `class`.
    fn class_names(&self, class: ClassLiteral<'db>) -> (String, Option<String>, String) {
        let db = self.db;
        let mut path = class.qualified_name(db).components_within_file();
        path.push(class.name(db).to_string());
        (
            class.name(db).to_string(),
            self.module_name(class.program_file(db)),
            path.join("."),
        )
    }

    fn module_name(&self, file: ProgramFile<'db>) -> Option<String> {
        file_to_module(self.db, file.resolver_file(self.db))
            .map(|module| module.name(self.db).to_string())
    }

    /// The classes a class is written with, which python calls its `__bases__`.
    fn bases(&mut self, question: &Value) -> Result<Value, String> {
        let db = self.db;
        let class = match self.lookup(&question["type"]) {
            Some(Named::Class(class)) => Some(class),
            _ => self.class_of(self.subject(question)?),
        };
        let Some(class) = class else {
            return Err("it asked for the bases of something that is not a class".to_string());
        };
        Ok(class
            .explicit_bases(db)
            .iter()
            .filter_map(|base| match base {
                Type::ClassLiteral(base) => Some(*base),
                Type::GenericAlias(base) => Some(base.origin(db)),
                _ => None,
            })
            .map(|base| self.introduce(Named::Class(base)))
            .collect::<Vec<_>>()
            .into())
    }

    fn class_of(&self, ty: Type<'db>) -> Option<ClassLiteral<'db>> {
        match ty {
            Type::TypedDict(typed_dict) => {
                Some(typed_dict.defining_class()?.class_literal(self.db))
            }
            Type::TypeVar(_) => None,
            _ => Some(ty.nominal_class(self.db, self.env)?.class_literal(self.db)),
        }
    }

    /// The single value of a literal type, or `None` for one that has several.
    fn literal(&self, literal: LiteralValueTypeKind<'db>) -> Option<Value> {
        let db = self.db;
        Some(match literal {
            LiteralValueTypeKind::Int(value) => {
                json!({ "k": "int", "v": value.as_i64().to_string() })
            }
            LiteralValueTypeKind::Bool(value) => json!({ "k": "bool", "v": value }),
            LiteralValueTypeKind::String(value) => json!({ "k": "str", "v": value.value(db) }),
            LiteralValueTypeKind::Bytes(value) => {
                json!({ "k": "bytes", "v": value.value(db) })
            }
            LiteralValueTypeKind::Float(value) => {
                json!({ "k": "float", "v": value.as_f64().to_string() })
            }
            LiteralValueTypeKind::Complex(value) => json!({
                "k": "complex",
                "v": [value.re(db).to_string(), value.im(db).to_string()],
            }),
            LiteralValueTypeKind::Enum(value) => {
                let class = value.enum_class(db);
                let (_, module, qualname) = self.class_names(class);
                json!({ "k": "enum", "v": [module, qualname, value.name(db).as_str()] })
            }
            LiteralValueTypeKind::LiteralString
            | LiteralValueTypeKind::Template(_)
            | LiteralValueTypeKind::IntRange(_) => return None,
        })
    }

    fn type_arguments(&mut self, ty: Type<'db>) -> Result<Value, String> {
        let db = self.db;
        if let Some(tuple) = ty.exact_tuple_instance_spec(db) {
            // python's `tuple[int, ...]` has the arguments `int` and `...`
            return Ok(match &*tuple {
                Tuple::Variable(variable)
                    if variable.prefix_elements().is_empty()
                        && variable.suffix_elements().is_empty()
                        && !tuple.holds_several_runs() =>
                {
                    let element = tuple.homogeneous_element_type(db, self.env);
                    json!([self.introduce_type(element), null])
                }
                _ => self.introduce_elements(&tuple).into(),
            });
        }
        match ty {
            Type::SubclassOf(subclass_of) => {
                let instance = subclass_of.to_instance(db, self.env);
                return Ok(self.introduce_types([instance]));
            }
            Type::Callable(callable) => return self.callable_arguments(callable),
            _ => {}
        }
        let Some((class, specialization)) = ty.class_specialization(db, self.env) else {
            return Ok(json!([]));
        };
        let parameters = class
            .generic_context(db)
            .into_iter()
            .flat_map(|context| context.variables(db));
        let mut arguments = Vec::new();
        for (parameter, argument) in parameters.zip(specialization.types(db)) {
            match argument.exact_tuple_instance_spec(db) {
                Some(pack) if parameter.is_typevartuple(db) => {
                    arguments.extend(self.introduce_elements(&pack));
                }
                _ => arguments.push(self.introduce_type(*argument)),
            }
        }
        Ok(arguments.into())
    }

    /// The elements of a tuple as `tuple[...]` is written with them: `*tuple[str, ...]` for the
    /// ones there are any number of.
    fn introduce_elements(&mut self, tuple: &TupleSpec<'db>) -> Vec<Value> {
        let (db, env) = (self.db, self.env);
        tuple
            .parts(db)
            .into_iter()
            .map(|part| match part {
                TuplePart::Element(element) => self.introduce_type(element),
                TuplePart::Run(run) => {
                    let unpacked = Type::tuple(TupleType::mixed_with_segment(db, env, [], run, []));
                    json!({ "unpack": self.introduce_type(unpacked) })
                }
            })
            .collect()
    }

    /// What `typing.get_args` gives for a `Callable`: the types of the parameters, and the type
    /// returned.
    fn callable_arguments(&mut self, callable: CallableType<'db>) -> Result<Value, String> {
        let (db, env) = (self.db, self.env);
        let ty = Type::Callable(callable);
        let [signature] = callable.signatures(db).overloads.as_slice() else {
            return Err(format!(
                "`{}` has several signatures, so its `args` are not one list of parameters",
                ty.display(db, env)
            ));
        };
        let parameters = if signature.parameters().is_fully_top() {
            Value::Null
        } else if signature.parameters().is_fully_gradual() {
            "dynamic".into()
        } else {
            let mut parameters = Vec::new();
            for parameter in signature.parameters() {
                let annotated = parameter.annotated_type();
                if parameter.is_positional() {
                    parameters.push(self.introduce_type(annotated));
                } else if parameter.is_variadic() {
                    let unpacked = if parameter.has_starred_annotation() {
                        annotated
                    } else {
                        Type::tuple(TupleType::new(
                            db,
                            env.program(db),
                            TupleSpec::run(db, env, annotated),
                        ))
                    };
                    parameters.push(json!({ "unpack": self.introduce_type(unpacked) }));
                } else {
                    return Err(format!(
                        "`{}` has a parameter that is passed by name, which `args` cannot give",
                        ty.display(db, env)
                    ));
                }
            }
            parameters.into()
        };
        let returns = self.introduce_type(signature.return_ty);
        Ok(json!({ "parameters": parameters, "returns": returns }))
    }

    fn mro(&self, ty: Type<'db>) -> Vec<Type<'db>> {
        let (db, env) = (self.db, self.env);
        let class = match ty {
            Type::TypedDict(typed_dict) => typed_dict.defining_class(),
            _ => ty.nominal_class(db, env),
        };
        class
            .into_iter()
            .flat_map(|class| class.iter_mro(db))
            .filter_map(|base| match base {
                ClassBase::Class(class) => Some(Type::instance(db, env, class)),
                _ => None,
            })
            .collect()
    }

    /// Reads a type python wrote, which is a tree of the forms `_encode` in `worker.py` makes.
    fn read_type(&self, written: &Value, bare: BareClass) -> Result<Type<'db>, String> {
        let (db, env) = (self.db, self.env);
        let value = &written["v"];
        let read = |written: &Value| self.read_type(written, BareClass::Annotated);
        let read_all = |written: &Value, bare: BareClass| {
            written
                .as_array()
                .into_iter()
                .flatten()
                .map(|element| self.read_type(element, bare))
                .collect::<Result<Vec<_>, _>>()
        };
        Ok(match written["k"].as_str().unwrap_or_default() {
            "type" => self.known_type(value, bare)?,
            "none" => Type::none(db, env),
            "bool" => Type::bool_literal(value == true),
            // an integer the checker has no literal type for is an `int`
            "int" => text(value)
                .parse::<i64>()
                .map_or_else(|_| KnownClass::Int.to_instance(db, env), Type::int_literal),
            "str" => Type::string_literal(db, text(value).as_str()),
            "bytes" => Type::bytes_literal(db, &bytes(value)),
            "float" => Type::float_literal(float(value)?),
            "complex" => Type::complex_literal(db, float(&value[0])?, float(&value[1])?),
            "enum" => {
                let class = self.named_value(&value[0], &value[1])?;
                class
                    .member(db, env, &text(&value[2]))
                    .ignore_possibly_undefined()
                    .ok_or_else(|| {
                        format!("`{}` has no `{}`", class.display(db, env), text(&value[2]))
                    })?
            }
            "class" => match self.named_value(&value[0], &value[1])? {
                Type::ClassLiteral(class) => self.class_type(class, bare)?,
                other => self.value_type(other)?,
            },
            "form" => {
                let name = text(&value[1]);
                let form = known_module_symbol(db, env, KnownModule::Typing, &name)
                    .place
                    .ignore_possibly_undefined()
                    .ok_or_else(|| format!("`typing.{name}` is not a type"))?;
                self.value_type(form)?
            }
            "union" => UnionType::from_elements(db, env, read_all(value, bare)?),
            "intersection" => IntersectionType::from_elements(db, env, read_all(value, bare)?),
            "not" => self.read_type(value, bare)?.negate(db, env),
            "tuple" => Type::tuple(TupleType::new(
                db,
                env.program(db),
                self.read_elements(value.as_array().into_iter().flatten())?,
            )),
            // `(*: dynamic)` is any number of unchecked elements, where `(*dynamic)` has an
            // unchecked length too
            "tuple_of" => Type::tuple(TupleType::new(
                db,
                env.program(db),
                TupleSpec::run(db, env, read(value)?),
            )),
            "class_of" => {
                let instance = read(value)?;
                SubclassOfType::try_from_instance(db, env, instance)
                    .map_err(|_| format!("`{}` has no class", instance.display(db, env)))?
            }
            "callable" => {
                let parameters = match &written["parameters"] {
                    Value::Null => Parameters::top(),
                    Value::String(_) => Parameters::gradual_form(),
                    parameters => Parameters::from_written(
                        db,
                        env,
                        GradualReading::Explicit,
                        parameters
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|parameter| self.read_parameter(parameter))
                            .collect::<Result<Vec<_>, _>>()?,
                    ),
                };
                let returns = read(&written["returns"])?;
                Type::Callable(CallableType::single(
                    db,
                    Signature::new(parameters, returns),
                ))
            }
            "fields" => {
                let fields = value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|field| {
                        Ok(NamedTupleField {
                            name: text(&field[0]).into(),
                            ty: read(&field[1])?,
                            default: None,
                            definition: None,
                        })
                    })
                    .collect::<Result<Box<[_]>, String>>()?;
                let file = self.scope.program_file(db);
                let class = anon_named_tuple_of_fields(db, env, file, fields);
                self.value_type(Type::ClassLiteral(ClassLiteral::DynamicNamedTuple(class)))?
            }
            "generic" => {
                let Some((origin, arguments)) =
                    value.as_array().and_then(|forms| forms.split_first())
                else {
                    return Err("it returned something that is not a type".to_string());
                };
                self.specialize(origin, self.read_elements(arguments)?)?
            }
            _ => return Err("it returned something that is not a type".to_string()),
        })
    }

    /// Reads the elements of a tuple or the arguments of a subscript, any of which may be unpacked.
    fn read_elements<'v>(
        &self,
        written: impl IntoIterator<Item = &'v Value>,
    ) -> Result<TupleSpec<'db>, String> {
        let (db, env) = (self.db, self.env);
        let mut elements = TupleSpecBuilder::with_capacity(0);
        for element in written {
            if element["k"] != "unpack" {
                elements.push(self.read_type(element, BareClass::Annotated)?);
                continue;
            }
            let unpacked = self.read_unpacked(&element["v"])?;
            let Some(tuple) = unpacked.exact_tuple_instance_spec(db) else {
                return Err(format!(
                    "`{}` is unpacked, but is not a tuple",
                    unpacked.display(db, env)
                ));
            };
            elements = elements.concat(db, env, GradualReading::Explicit, &tuple);
        }
        Ok(elements.build())
    }

    /// Reads the type a `*` unpacks, where `*dynamic` is an unchecked number of unchecked elements.
    fn read_unpacked(&self, written: &Value) -> Result<Type<'db>, String> {
        let (db, env) = (self.db, self.env);
        let unpacked = self.read_type(written, BareClass::Annotated)?;
        Ok(if unpacked.is_dynamic() {
            Type::homogeneous_tuple(db, env, unpacked)
        } else {
            unpacked
        })
    }

    /// Reads the type a variadic `parameter` unpacks: the `*Xs` of `(*args: *Xs) -> R`.
    fn unpacked_parameter(
        &self,
        parameter: Parameter<'db>,
        written: &Value,
    ) -> Result<Parameter<'db>, String> {
        let (db, env) = (self.db, self.env);
        let unpacked = self.read_unpacked(written)?;
        // `*args: *(*: str)` is `*args: str`
        if let Some(tuple) = unpacked.exact_tuple_instance_spec(db)
            && let [TuplePart::Run(run)] = tuple.parts(db).as_slice()
            && !run.has_gradual_length(db, env)
            && let Some(element) = run.homogeneous_type()
        {
            return Ok(parameter.with_annotated_type(element));
        }
        Ok(parameter
            .with_annotated_type(unpacked)
            .with_starred_annotation())
    }

    /// Reads a parameter of a callable: its kind, its name if it has one, and its type.
    ///
    /// The kinds are the ones a basedpython callable type can be written with, see
    /// `infer_parameter_spec_elements`.
    fn read_parameter(&self, written: &Value) -> Result<Parameter<'db>, String> {
        let (db, env) = (self.db, self.env);
        let name = written[1].as_str().map(Name::new);
        let ty = &written[2];
        let read = |ty: &Value| self.read_type(ty, BareClass::Annotated);
        let parameter = match (written[0].as_str().unwrap_or_default(), name) {
            ("variadic", name) => {
                let parameter =
                    Parameter::variadic(name.unwrap_or_else(|| Name::new_static("args")));
                if ty["k"] == "unpack" {
                    return self.unpacked_parameter(parameter, &ty["v"]);
                }
                parameter
            }
            (kind @ ("keywords" | "unpacked_keywords"), name) => {
                let parameter =
                    Parameter::keyword_variadic(name.unwrap_or_else(|| Name::new_static("kwargs")))
                        .with_annotated_type(read(ty)?);
                return Ok(if kind == "unpacked_keywords" {
                    parameter.with_unpacked_kwargs(db, env)
                } else {
                    parameter
                });
            }
            ("keyword", Some(name)) => Parameter::keyword_only(name),
            ("either", Some(name)) => Parameter::positional_or_keyword(name),
            (_, name) => {
                if ty["k"] == "unpack" {
                    let parameter = Parameter::variadic(Name::new_static("args"));
                    return self.unpacked_parameter(parameter, &ty["v"]);
                }
                Parameter::positional_only(name)
            }
        };
        Ok(parameter.with_annotated_type(read(ty)?))
    }

    /// Gives type arguments to a generic class or alias, as a subscript in a type expression does.
    fn specialize(&self, origin: &Value, arguments: TupleSpec<'db>) -> Result<Type<'db>, String> {
        let (db, env) = (self.db, self.env);
        let class = match origin["k"].as_str() {
            Some("type") => match self.lookup(&origin["v"]) {
                Some(Named::Class(class)) => Some(class),
                Some(Named::Alias(alias))
                    if let Some(specialized) =
                        super::specialize_alias(db, env, alias, &arguments) =>
                {
                    return Ok(Type::TypeAlias(specialized?).resolve_type_alias(db));
                }
                // `list` passed as an argument is `list[*]`, which can still be given one
                Some(Named::Type(ty)) if self.has_no_arguments(ty) => self.class_of(ty),
                _ => None,
            },
            Some("class") => match self.named_value(&origin["v"][0], &origin["v"][1])? {
                Type::ClassLiteral(class) => Some(class),
                _ => None,
            },
            _ => None,
        };
        let Some(class) = class else {
            let written = self
                .read_type(origin, BareClass::Annotated)
                .map_or_else(|error| error, |ty| ty.display(db, env).to_string());
            return Err(format!("`{written}` takes no type arguments"));
        };
        if class.is_known(db, KnownClass::Tuple) {
            return Ok(Type::tuple(TupleType::new(db, env.program(db), arguments)));
        }
        super::specialize_class(db, env, class, &arguments)
            .map(|specialized| Type::instance(db, env, specialized))
    }

    /// Whether `ty` is a generic class whose type arguments have not been given.
    fn has_no_arguments(&self, ty: Type<'db>) -> bool {
        let db = self.db;
        // `Sequence` is `Sequence[object]` and `frozenset` is `frozenset[Hashable]`
        if let Some(class) = self.class_of(ty)
            && let class = Type::ClassLiteral(class)
            && leaves_type_arguments_out(db, class)
            && self.value_type(class).is_ok_and(|bare| bare == ty)
        {
            return true;
        }
        // a python file that names no arguments leaves them unchecked
        if let Some(tuple) = ty.exact_tuple_instance_spec(db) {
            return tuple.fixed_elements().len() == 0
                && tuple
                    .variable_element_type(db)
                    .is_some_and(|element| element.is_unknown());
        }
        ty.class_specialization(db, self.env)
            .is_some_and(|(_, specialization)| {
                specialization.types(db).iter().all(Type::is_unknown)
            })
    }

    /// Looks up `qualname` in `module` as python names a class: `Outer.Inner` in `package.module`.
    /// The first of `modules` that has it is the one it is read from.
    fn named_value(&self, modules: &Value, qualname: &Value) -> Result<Type<'db>, String> {
        let qualname = text(qualname);
        let mut found = Err(format!("the checker cannot find `{qualname}`"));
        for module in modules.as_array().into_iter().flatten().rev() {
            found = self.member_of_module(&text(module), &qualname);
            if found.is_ok() {
                break;
            }
        }
        found
    }

    fn member_of_module(&self, module: &str, qualname: &str) -> Result<Type<'db>, String> {
        let (db, env) = (self.db, self.env);
        let missing = || format!("the checker cannot find `{qualname}` in `{module}`");
        let mut path = qualname.split('.');
        let first = path.next().unwrap_or_default();
        let place = if module == "builtins" {
            builtins_symbol(db, env, first).place
        } else {
            let file = ModuleName::new(module)
                .and_then(|name| resolve_module_confident(db, env.resolver_environment(db), &name))
                .and_then(|module| module.file(db))
                .ok_or_else(missing)?;
            let globals = ModuleGlobals::File(ProgramFile::new(db, file, env.program(db)));
            imported_symbol(db, env, globals, first, None).place
        };
        let mut found = place.ignore_possibly_undefined().ok_or_else(missing)?;
        for part in path {
            found = found
                .member(db, env, part)
                .ignore_possibly_undefined()
                .ok_or_else(missing)?;
        }
        Ok(found)
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn float(value: &Value) -> Result<f64, String> {
    let written = text(value);
    written
        .parse()
        .map_err(|_| format!("`{written}` is not a number"))
}

/// Bytes are sent as a list of integers, since json has no form for them.
fn bytes(value: &Value) -> Vec<u8> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|byte| u8::try_from(byte.as_u64()?).ok())
        .collect()
}
