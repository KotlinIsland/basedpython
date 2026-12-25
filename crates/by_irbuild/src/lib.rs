//! `.by` and `.py` AST + ty types → BIR
//!
//! the only crate that sees the checker. everything a later pass needs has to be
//! recorded into BIR here, because the optimizer cannot reach back into ty.
//!
//! a construct with no native lowering does not fail the build: the function
//! carrying it is **declined**, recorded with a reason, and left to the
//! interpreted definition. so coverage of the language is total from the first
//! milestone and only the speed varies.

pub mod annotations;
mod closures;
mod comprehension_scopes;
mod derived_elsewhere;
mod evaluated_types;
mod evaluation_order;
mod generators;
pub mod mapper;
mod module_private;
mod rewrites;
pub mod shims;
pub mod single_file;
mod surface;
mod twin;

pub use single_file::{module_from_source, module_from_source_at};
pub use twin::Database;

/// which language a source is written in
///
/// one question, three answers: how the source parses, whether a loop's binding
/// is fresh on each iteration, and where a declined function's interpreted
/// definition comes from. the compiled half has to follow the source language on
/// every one of them, or the two halves of a module disagree
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Language {
    #[default]
    BasedPython,
    Python,
}

/// what a lowering is asked for beyond translating the source
///
/// a [`Language`] converts into one, so every caller with nothing more to say goes on
/// passing the language it always passed
#[derive(Debug, Clone)]
pub struct LowerOptions {
    pub language: Language,
    /// what the module's interpreted definitions are transpiled with, but for the version,
    /// which is the one the module is analysed at. a `.py` source is its own interpreted
    /// definitions
    ///
    /// a compiled frame makes the runtime soundness checks it asks for, so that both builds
    /// check the same values in the same places, and one of a `.py` source makes none
    pub fallback: by_transforms::Config,
    /// have each licensed direct call re-ask, at runtime, the lookup it skips — and
    /// abort where the two disagree. see [`by_ir::ops::Op::LicenceHolds`]
    ///
    /// off by default, because the lookup it re-asks is the whole cost a licence
    /// exists to avoid
    pub recheck_licences: bool,
    /// have a call to a function this module defines go straight to its native entry
    /// without asking whether the name still holds that function — see
    /// [`by_ir::ops::Op::FunctionStands`]
    ///
    /// off by default: a module whose function is rebound, patched or deleted from
    /// outside, or given another `__code__` or other defaults, is then no longer obeyed
    /// by its own compiled callers
    pub bind_functions_early: bool,
}

impl From<Language> for LowerOptions {
    fn from(language: Language) -> Self {
        Self {
            language,
            fallback: by_transforms::Config::default(),
            recheck_licences: false,
            bind_functions_early: false,
        }
    }
}

impl Default for LowerOptions {
    fn default() -> Self {
        Language::default().into()
    }
}

impl Language {
    /// the extension a source of this language is written in
    pub fn extension(self) -> &'static str {
        match self {
            Self::BasedPython => "by",
            Self::Python => "py",
        }
    }

    /// how the parser was asked to read the source, which is what decides whether a
    /// basedpython-only marker can be on the tree at all
    fn source_type(self) -> ast::PySourceType {
        match self {
            Self::BasedPython => ast::PySourceType::BasedPython,
            Self::Python => ast::PySourceType::Python,
        }
    }

    /// whether a parameter default that is not an immediate is evaluated once, where
    /// the `def` stands
    ///
    /// python evaluates it there and hands that one object to every call that omits the
    /// parameter, which is where the mutable-default gotcha comes from. basedpython does
    /// not have the gotcha: `mutable_defaults` rewrites such a default to a sentinel and
    /// a guard that re-evaluates it in the body, so each call gets its own — and the
    /// expression is then read in the *callee's* scope rather than snapshotted at the
    /// `def`
    fn defaults_evaluated_at_the_def(self) -> bool {
        matches!(self, Self::Python)
    }
}

use std::cell::Cell;
use std::fmt::Write;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use by_ir::builder::FunctionBuilder;
use by_ir::function::{
    Binding, CallConvention, ClassBase, ClassKeyword, Declined, Decorator, Function, GradualUse,
    KeywordValue, ModuleIr, ModuleName, SlotAlias, qualify,
};
use by_ir::ops::{
    BinOp, BlockId, CmpOp, Concatenation, Conversion, ExactClass, LicenceKind, Mutation, Op,
    RegisterId, SoundSpelling, SoundTarget, StandardError, Terminator, UnaryOp, Value,
};
use by_ir::rtype::{Primitive, RType};
use evaluated_types::{Arm, TestTarget, TypeTest};
use mapper::{Decline, Layouts, Lowered, map_fixed_tuple, map_type, map_type_with};
use rewrites::Rewrites;
use ruff_python_ast::str::normalize_newlines;
use ruff_python_ast::{
    self as ast, CmpOp as AstCmpOp, Expr, ExprContext, Operator, Stmt, UnaryOp as AstUnaryOp,
    helpers,
};
use ruff_python_stdlib::identifiers::is_identifier;
use ruff_text_size::{Ranged, TextRange, TextSize};
use twin::Twin;
use ty_python_semantic::ProgramEnvironment;
use ty_python_semantic::RuntimeSpelling;
use ty_python_semantic::types::soundness::{CheckKind, CheckTarget};
use ty_python_semantic::types::soundness_sites::SiteCheck;
use ty_python_semantic::types::{
    KnownClass, NameResolution, SpecialFormType, Type, TypeDefinition, TypeQualifier,
};
use ty_python_semantic::{HasType, LoweringModel, SemanticModel};

/// lower every module-level function ty can represent natively
///
/// `module_name` is the **dotted** name python imports the module as, because
/// that is what a class in it has to answer for `__module__` — see
/// [`by_ir::ModuleName`]
///
/// the module holds the python its interpreted definitions come from too, transpiled out of
/// the same database
pub fn build_module<'a>(
    database: impl Into<Database<'a>>,
    env: &ProgramEnvironment<'_>,
    model: &LoweringModel<'_>,
    suite: &[Stmt],
    module_name: impl Into<ModuleName>,
    options: impl Into<LowerOptions>,
) -> ModuleIr {
    let LowerOptions {
        language,
        fallback,
        recheck_licences,
        bind_functions_early,
    } = options.into();
    let database = database.into();
    let db = database.db;
    let target = database.target_version(model);
    let unique_loop_bindings = language == Language::BasedPython && fallback.unique_loop_bindings;
    let mut module = ModuleIr::new(module_name);
    module.basedpython = language == Language::BasedPython;
    let twin = match language {
        Language::BasedPython => match Twin::of(database, model, suite, &fallback, target) {
            Ok(twin) => Some(twin),
            Err(untranspiled) => {
                module.untranspiled = Some(untranspiled);
                None
            }
        },
        Language::Python => None,
    };
    let soundness = match language {
        Language::BasedPython => fallback.soundness,
        Language::Python => by_transforms::SoundnessPositions::none(),
    };
    // where the interpreted build checks a value it cannot trust, decided once for the
    // whole module, so every frame lowered below makes the same checks in the same places
    let source = ruff_db::source::source_text(db, model.file());
    // the names and the `/` a parameter list that repeats `_` is lowered to are ty's answer,
    // the one the interpreted build is transpiled with
    let underscores = by_transforms::repeated_underscore_lowerings(model, suite);
    let written = by_transforms::WrittenNames::new(source.as_str()).with_lowerings(&underscores);
    let soundness = by_transforms::soundness_sites(model, written, suite, soundness);
    let private = module_private::ModulePrivate::of(model, source.as_str(), suite, twin.as_ref());
    let types = evaluated_types::EvaluatedTypes::of(
        model,
        language,
        source.as_str(),
        target,
        twin.as_ref(),
    );
    let rewrites = match (language, &twin) {
        (Language::Python, _) => Rewrites::default(),
        (Language::BasedPython, None) => {
            Rewrites::refusing_all(suite, "the module has no python to run for it")
        }
        (Language::BasedPython, Some(twin)) => Rewrites::of(
            rewrites::Questions {
                db,
                model,
                source: source.as_str(),
                written,
                soundness: &soundness,
                private: &private,
                types: &types,
            },
            suite,
            twin,
        ),
    };

    // a call is only lowered natively when the callee is a module-level function
    // in this same unit, so the set has to be known before any body is lowered
    let native_callees: HashSet<String> = suite
        .iter()
        .filter_map(|stmt| match stmt {
            Stmt::FunctionDef(function) => Some(function.name.to_string()),
            _ => None,
        })
        .collect();
    // …and only when the *name* still holds that function. a decorator replaces what
    // the module namespace binds with whatever it returned, which may be another
    // function, a class, a descriptor, or no callable at all — so a call through the
    // name has to go out through the namespace and find it. classes are in here for
    // the same reason: a construction is written against the name, not against the
    // type this module emitted under it.
    //
    // this is a separate set from `native_callees` because that one answers "does this
    // module declare the name at all", which is what says whether `len`, `range` and
    // `super` are still the builtins — and a decorator does not change that
    //
    // a *modifier* is not a decorator and rebinds nothing, so the question is which
    // decorators survive translation rather than which definitions carry one.
    //
    // a name a frame declares `global` is in here for the third form of the same
    // reason: the frame is going to rebind it, and the definition this module emitted
    // under that name is then not what the name holds. reaching it directly answered
    // with the old function and refused the new class outright
    let rebinds = |decorators: &[ast::Decorator], class: bool| {
        decorators.iter().any(|decorator| {
            let role = if class {
                class_modifier(db, model, decorator)
            } else {
                function_modifier(db, model, decorator)
            };
            // one that declines takes its definition with it, so either answer is safe
            !matches!(role, Ok(Modifier::Erased | Modifier::DataClass))
        })
    };
    let decorated: HashSet<String> = suite
        .iter()
        .filter_map(|stmt| match stmt {
            Stmt::FunctionDef(function) if rebinds(&function.decorator_list, false) => {
                Some(function.name.to_string())
            }
            Stmt::ClassDef(class) if rebinds(&class.decorator_list, true) => {
                Some(class.name.to_string())
            }
            _ => None,
        })
        .chain(declared_global_anywhere(suite))
        .collect();

    // every module-level definition the body goes on running below — see
    // `watched_definitions`
    let watched = watched_definitions(suite);
    // every attribute a `del` anywhere in this module names — see `deleted_attributes`
    let deleted = deleted_attributes(suite);

    let lazily_bound = lazily_bound(suite, target);

    let module_facts = ModuleFacts {
        suite,
        watched: &watched,
        deleted: &deleted,
        lazily_bound: &lazily_bound,
    };

    // pass one: which classes get an emitted layout. a body cannot be lowered
    // until this is known, because whether `self.x` is a field read or a
    // `PyObject_GetAttr` depends on it.
    //
    // the names come first and the field types second, because a field may be
    // typed as another emitted class — including one declared later, or the
    // declaring class itself. mapping a field type only asks whether the class
    // has a layout, never what is in it, so knowing the names is enough
    let mut layouts = Layouts::of(
        model.file(),
        suite.iter().filter_map(|stmt| match stmt {
            Stmt::ClassDef(class) => Some(class.name.to_string()),
            _ => None,
        }),
    );
    // a class that declines has no layout, and dropping it can only ever shrink
    // the set — so re-deriving until nothing more drops out terminates, and
    // leaves no field typed as a class that will not be emitted
    // a subclass's layout is its base's plus its own, so an entry *grows* as well as
    // disappearing. one round per class is enough for any chain; a base cycle would
    // never settle, and is not a class this can compile
    let mut settling = true;
    for _ in 0..=layouts.count() {
        if !settling {
            break;
        }
        settling = false;
        for stmt in suite {
            if let Stmt::ClassDef(class) = stmt
                && layouts.contains_key(class.name.as_str())
            {
                match class_fields(db, env, model, class, &layouts, module_facts) {
                    Ok(fields) => {
                        if layouts.get(class.name.as_str()) != Some(&fields) {
                            layouts.insert(class.name.to_string(), fields);
                            settling = true;
                        }
                    }
                    Err(_) => {
                        layouts.remove(class.name.as_str());
                        settling = true;
                    }
                }
            }
        }
    }
    if settling {
        // still moving after a round per class: the bases form a cycle
        layouts.clear();
    }

    // the signature of every method of every emitted class. a direct call needs
    // the callee's representations *before* the callee is lowered, because a
    // method may call a sibling — or itself
    // a class emitted as a mutable *heap* type gives up the direct method call: python
    // can rebind a method on it, or override it in a subclass, and a direct call would
    // see neither. a plain class is a static type that can be neither modified nor
    // subclassed, which is what licenses the direct call. this set is the whole
    // decision — the emitter reads it back off `ClassIr::mutable` rather than working
    // it out again — so every reason the emitter needs a mutable type is here:
    //
    // - a decorator, which may write onto the class it is handed, and a name a frame
    //   declares `global`, which may be bound to something else — `decorated` holds both
    // - a base, and being one: a subclass may override a method, and a direct call on a
    //   receiver typed as the base would not see it. a subclass in another module of the
    //   project counts, and python cannot build one over a type that is not mutable. so
    //   does a class anywhere in the project whose base the checker cannot name, which
    //   may be any of these
    // - a written `__new__`, which is published by *assigning* it onto the finished
    //   type, the only way to reach the slot fixup a class statement runs and a type
    //   spec does not. an immutable type refuses that assignment
    let declared: Vec<&ast::StmtClassDef> = suite
        .iter()
        .filter_map(|stmt| match stmt {
            Stmt::ClassDef(class) => Some(class),
            _ => None,
        })
        .collect();
    let elsewhere = derived_elsewhere::derived_elsewhere(db, model, suite);
    let unread_base = derived_elsewhere::derived_through_an_unread_base(db, model);
    let mut mutable: HashSet<&str> = HashSet::new();
    for class in &declared {
        if decorated.contains(class.name.as_str())
            || writes_new(class)
            || unread_base
            || elsewhere.contains_key(class.name.as_str())
        {
            mutable.insert(class.name.as_str());
        }
        if let Some(base) = base_class(db, env, model, suite, class, &layouts)
            .ok()
            .flatten()
        {
            mutable.insert(class.name.as_str());
            // a base of ours is made mutable too, whether it stands alone or beside a
            // name from outside: this class may override a method of it, and a direct
            // call on a receiver typed as the base would not see that. one out of this
            // module is somebody else's type and this module does not say how it is built
            for name in base.plain_names() {
                if let Some(owner) = declared
                    .iter()
                    .find(|candidate| candidate.name.as_str() == name)
                {
                    mutable.insert(owner.name.as_str());
                }
            }
        }
    }

    let mut methods: Methods = HashMap::new();
    for stmt in suite {
        if let Stmt::ClassDef(class) = stmt
            && layouts.contains_key(class.name.as_str())
        {
            let receiver = RType::Instance {
                class: class.name.to_string(),
                exact: false,
            };
            let table = class
                .body
                .iter()
                .filter_map(|member| match member {
                    // a method whose decorators only mark it is published compiled, marks
                    // copied on, so a call may reach it as directly as an undecorated one.
                    // one whose name the body binds again is not what the class holds, for
                    // either kind, and a call has to ask the class
                    // a class method takes the class rather than the receiver a direct call
                    // hands over, and python makes these two one however they are written
                    Stmt::FunctionDef(method)
                        if bound_only_by(&class.body, method)
                            && !python_makes_a_class_method(&method.name)
                            && method
                                .decorator_list
                                .iter()
                                .all(|decorator| marks_only(db, model, decorator)) =>
                    {
                        let mut signature = signature(
                            db,
                            env,
                            model,
                            written,
                            method,
                            &layouts,
                            Some(Receiver::Explicit(&receiver)),
                            &[],
                        )
                        .ok()?;
                        resumable_return(method, &mut signature);
                        Some((mangled(Some(&class.name), &method.name), signature))
                    }
                    _ => None,
                })
                .collect();
            methods.insert(class.name.to_string(), table);
        }
    }

    // the bodies standing behind each `@property`, so a read or a write of one can call
    // the half directly instead of going the whole way round the descriptor protocol.
    // only a group `property_groups` accepts is here, and it is asked the *same* question
    // `lower_class` asks it, class keyword and all — a symbol named here is one a direct
    // call may be written to, and a group `lower_class` leaves alone has no body under that
    // symbol for the call to reach
    let mut accessors: Accessors = HashMap::new();
    for stmt in suite {
        if let Stmt::ClassDef(class) = stmt
            && layouts.contains_key(class.name.as_str())
            && let Ok(keywords) = class_keywords(class)
            && let Ok(groups) = property_groups(
                db,
                model,
                class,
                if keywords.is_empty() {
                    LoneGroups::Taken
                } else {
                    LoneGroups::LeftAlone
                },
            )
        {
            let receiver = RType::Instance {
                class: class.name.to_string(),
                exact: false,
            };
            let mut table: HashMap<String, PropertyHalves> = HashMap::new();
            for group in &groups {
                let mut halves = PropertyHalves::default();
                for (half, accessor) in group.halves() {
                    let slot = match half {
                        Half::Get => &mut halves.getter,
                        Half::Set => &mut halves.setter,
                        // `del` keeps the protocol: it is rare, and the half answers
                        // through the same `property` object either way
                        Half::Delete => continue,
                    };
                    let Ok(signature) = signature(
                        db,
                        env,
                        model,
                        written,
                        accessor,
                        &layouts,
                        Some(Receiver::Explicit(&receiver)),
                        &[],
                    ) else {
                        continue;
                    };
                    // the symbol `lower_accessor` writes the body under: the method name
                    // it would have had, with the half's suffix pushed onto it
                    let symbol = format!(
                        "{}{}",
                        mangled(Some(&class.name), &accessor.name),
                        half.suffix()
                    );
                    *slot = Some((symbol, signature));
                }
                table.insert(mangled(Some(&class.name), group.name), halves);
            }
            accessors.insert(class.name.to_string(), table);
        }
    }

    // module-level signatures, so a call can coerce its arguments to what the callee
    // takes. a generator's constructor returns the state object, whatever its
    // annotation says
    let mut signatures: HashMap<String, Signature> = suite
        .iter()
        .filter_map(|stmt| match stmt {
            Stmt::FunctionDef(function) => {
                let mut signature =
                    signature(db, env, model, written, function, &layouts, None, &[]).ok()?;
                resumable_return(function, &mut signature);
                Some((function.name.to_string(), signature))
            }
            _ => None,
        })
        .collect();

    // an unboxed edition, for the functions that can have one. it is registered
    // before any body is lowered, because whether a *caller* keeps its list in a
    // buffer depends on whether the callee it hands it to has this edition
    // handing a name to a callee's edition keeps it in a buffer, which is itself an
    // eligibility this is computing — so it is iterated. eligibility only ever grows,
    // and the positions are bounded by the parameters, so it settles
    let supplied = supplied_arrays(db, env, model, suite, &layouts);
    let mut arrays = ArrayEditions::new();
    loop {
        let next: ArrayEditions = suite
            .iter()
            .filter_map(|stmt| match stmt {
                Stmt::FunctionDef(function) if !generators::is_generator(&function.body) => {
                    let found =
                        array_editions(db, env, model, function, &layouts, &arrays, &supplied);
                    (!found.is_empty()).then(|| (function.name.to_string(), found))
                }
                _ => None,
            })
            .collect();
        let size =
            |editions: &ArrayEditions| -> usize { editions.values().flatten().map(Vec::len).sum() };
        let grew = size(&next) > size(&arrays);
        arrays = next;
        if !grew {
            break;
        }
    }
    let registered: Vec<(String, Signature)> = arrays
        .iter()
        .flat_map(|(name, editions)| editions.iter().map(move |positions| (name, positions)))
        .filter_map(|(name, positions)| {
            let mut edition = signatures.get(name)?.clone();
            for (index, rtype) in positions {
                if let Some((_, slot)) = edition.params.get_mut(*index) {
                    *slot = rtype.clone();
                }
                // a buffer is a representation the boundary cannot establish, and this
                // edition is the one the boundary never reaches
                edition.deferring.retain(|deferring| deferring != index);
            }
            Some((edition_name(name, positions), edition))
        })
        .collect();
    signatures.extend(registered);

    // a plain class's own `__init__`, so constructing one is an allocation and a
    // native call rather than a trip out through the module namespace. keyed the
    // way a method call is, on `Class.__init__` — which no module-level function
    // can be named, so the two share one map
    signatures.extend(
        suite
            .iter()
            .filter_map(|stmt| match stmt {
                Stmt::ClassDef(class) if layouts.contains_key(class.name.as_str()) => Some(class),
                _ => None,
            })
            .filter_map(|class| {
                let init = class.body.iter().find_map(|statement| match statement {
                    Stmt::FunctionDef(function) if function.name.as_str() == "__init__" => {
                        Some(function)
                    }
                    _ => None,
                })?;
                // the receiver is this exact class: `__init__` runs before anything
                // could have subclassed the instance
                let receiver = RType::Instance {
                    class: class.name.to_string(),
                    exact: true,
                };
                let signature = signature(
                    db,
                    env,
                    model,
                    written,
                    init,
                    &layouts,
                    Some(Receiver::Explicit(&receiver)),
                    &[],
                )
                .ok()?;
                Some((qualify(Some(class.name.as_str()), "__init__"), signature))
            }),
    );

    // an `async def` that never suspends gets a second edition holding the same body,
    // which `await` of it calls instead of building a coroutine that one `send` would
    // finish. its return is the body's own rather than the state object, so this is the
    // signature *before* `resumable_return` widened it
    //
    // only a name a call would already have reached natively: a decorator, or a `global`
    // that rebinds the name, means the name does not hold this definition, and the
    // interpreted one has to answer for the `await` the same as for the call
    signatures.extend(
        suite
            .iter()
            .filter_map(|stmt| match stmt {
                Stmt::FunctionDef(function)
                    if generators::never_suspends(function)
                        && !decorated.contains(function.name.as_str())
                        && defined_once(suite, function).is_ok() =>
                {
                    Some(function)
                }
                _ => None,
            })
            .filter_map(|function| {
                let signature =
                    signature(db, env, model, written, function, &layouts, None, &[]).ok()?;
                Some((generators::direct_name(&function.name), signature))
            }),
    );

    // each emitted class's base, so an upcast to it is recognised as free
    let owned_mutable: HashSet<String> = mutable.iter().map(|name| (*name).to_string()).collect();

    let sealed: HashSet<String> = layouts
        .names()
        .filter(|name| !owned_mutable.contains(*name))
        .cloned()
        .collect();

    let slotted: HashSet<String> = declared
        .iter()
        .filter(|class| declares_slots(class))
        .map(|class| class.name.to_string())
        .collect();

    let bases: HashMap<String, String> = suite
        .iter()
        .filter_map(|stmt| match stmt {
            Stmt::ClassDef(class) if layouts.contains_key(class.name.as_str()) => Some(class),
            _ => None,
        })
        .filter_map(|class| {
            // the map is the *layout* chain, which only an in-module base extends
            base_class(db, env, model, suite, class, &layouts)
                .ok()
                .flatten()
                .and_then(|base| base.in_module().map(str::to_owned))
                .map(|base| (class.name.to_string(), base))
        })
        .collect();

    let properties = published_properties(db, model, suite, &layouts);
    let method_names: HashMap<String, HashSet<String>> = suite
        .iter()
        .filter_map(|statement| match statement {
            Stmt::ClassDef(class)
                if layouts.contains_key(class.name.as_str()) && !declares_slots(class) =>
            {
                Some((class.name.to_string(), class_method_names(class)))
            }
            _ => None,
        })
        .collect();

    // read off the source rather than off the lowered methods: a `__new__` python never
    // reaches the method table for — one carrying a decorator, one whose class declined —
    // is still the constructor a `C(...)` in this module has to run
    let constructs: HashSet<String> = declared
        .iter()
        .filter(|class| writes_new(class))
        .map(|class| class.name.to_string())
        .collect();

    let no_directs: HashSet<String> = HashSet::new();
    let unit = Unit {
        mutable: &owned_mutable,
        sealed: &sealed,
        slotted: &slotted,
        constructs: &constructs,
        bases: &bases,
        properties: &properties,
        method_names: &method_names,
        accessors: &accessors,
        language,
        soundness: &soundness,
        private: &private,
        types: &types,
        rewrites: &rewrites,
        unique_loop_bindings,
        written: &written,
        recheck_licences,
        bind_functions_early,
        db,
        env,
        model,
        native_callees: &native_callees,
        decorated: &decorated,
        facts: &module_facts,
        layouts: &layouts,
        methods: &methods,
        signatures: &signatures,
        arrays: &arrays,
        // filled in below: the editions themselves are lowered against a unit where
        // nothing redirects, because a direct edition never contains an `await`
        directs: &no_directs,
        // a module-level frame is in no class body, so nothing it names is mangled
        owner: None,
        frame: None,
        environment_suffix: None,
    };

    // pass one and a half: the direct editions, before any caller, because an `await`
    // only redirects to one that is there. one that declines leaves the `await` on the
    // coroutine path, which is what it had before
    let mut direct_editions: Vec<Function> = Vec::new();
    let mut directs: HashSet<String> = HashSet::new();
    for stmt in suite {
        let Stmt::FunctionDef(function) = stmt else {
            continue;
        };
        if !signatures.contains_key(&generators::direct_name(&function.name)) {
            continue;
        }
        if let Ok(edition) = rewrites
            .allow(function.range)
            .and_then(|()| lower_direct_edition(unit, function))
            .and_then(|mut edition| verify_one(&bases, &private, &mut edition).map(|()| edition))
        {
            directs.insert(function.name.to_string());
            direct_editions.push(edition);
        }
    }
    let unit = Unit {
        directs: &directs,
        ..unit
    };
    module.functions.extend(direct_editions);

    // pass two: bodies, with the layouts available
    for stmt in suite {
        if let Stmt::ClassDef(class) = stmt {
            match lower_class(unit, class)
                .and_then(|lowered| rewrites.allow(class.range).map(|()| lowered))
                .and_then(|lowered| verified_class(&bases, &private, lowered))
            {
                Ok((lowered, environments)) => {
                    module.classes.push(lowered);
                    // an environment a method needed is a sibling class, and the layout
                    // its methods reference has to be emitted too
                    module.classes.extend(environments);
                }
                Err(decline) => module.declined.push(Declined {
                    name: class.name.to_string(),
                    reason: decline.reason,
                    range: Some(span(class.range)),
                }),
            }
        }
        if let Stmt::FunctionDef(function) = stmt {
            module
                .gradual
                .extend(gradual_signature_places(db, env, model, function));
            module
                .promoted
                .extend(promoted_places(db, env, model, function, &layouts));
            match defined_once(suite, function)
                .and_then(|()| lower_function(unit, function))
                .and_then(|lowered| rewrites.allow(function.range).map(|()| lowered))
                .and_then(|lowered| verified(&bases, &private, lowered))
            {
                Ok((lowered, environments)) => {
                    module.functions.push(lowered);
                    // an environment is a real emitted class, just not a named one
                    module.classes.extend(environments);
                    // the unboxed edition is an optimisation: if it declines, the
                    // boxed one still stands and every caller reaches that
                    for positions in arrays.get(function.name.as_str()).into_iter().flatten() {
                        if let Ok(edition) = lower_array_edition(unit, function, positions)
                            .and_then(|mut edition| {
                                verify_one(&bases, &private, &mut edition).map(|()| edition)
                            })
                        {
                            module.functions.push(edition);
                        }
                    }
                }
                Err(decline) => module.declined.push(Declined {
                    name: function.name.to_string(),
                    reason: decline.reason,
                    range: Some(span(function.range)),
                }),
            }
        }
    }

    // a direct edition is emitted for every coroutine that could have one, because
    // whether an `await` reaches it is only known once the callers are lowered. one
    // nothing reached is a second copy of a body under a name the namespace never
    // binds, so it is dropped rather than emitted for nobody
    //
    // an edition holds no `await` of its own, so it can never be the caller here and
    // this settles in one pass
    let called: HashSet<String> = module
        .all_functions()
        .flat_map(|function| function.blocks.iter())
        .flat_map(|block| block.ops.iter())
        .filter_map(|op| match op {
            Op::CallNative { owner, callee, .. } => Some(qualify(owner.as_deref(), callee)),
            _ => None,
        })
        .collect();
    module
        .functions
        .retain(|function| function.coroutine_body.is_none() || called.contains(&function.name));

    // the pruner drops things by name, and a dropped definition still deserves to
    // point at its source
    let ranges: HashMap<String, (u32, u32)> = suite
        .iter()
        .filter_map(|stmt| match stmt {
            Stmt::FunctionDef(function) => Some((function.name.to_string(), span(function.range))),
            Stmt::ClassDef(class) => Some((class.name.to_string(), span(class.range))),
            _ => None,
        })
        .collect();
    // every class the module body writes, and each class of the module's own it derives
    // from — directly or not, through whatever its header writes. what the interpreted
    // definition builds on is whatever its bases evaluate to when the `class` statement runs,
    // which is this module's interpreted definition wherever the module emits a type in its
    // place: module init runs the whole of the python first and installs the emitted types
    // over the names afterwards
    //
    // the whole module body and not only its top level: a `class` under a module-level `if`
    // is written by the same body, in the same namespace, at the same time. `smtplib` writes
    // `class SMTP_SSL(SMTP)` under `if _have_ssl:`. [`walk`] stops at a nested `def` or
    // `class`, which is the boundary that matters: what those write is bound somewhere other
    // than the module namespace
    let derivation = Derivation::of(db, env, model, suite);
    let extends: Vec<(String, Vec<String>)> = walk(suite)
        .into_iter()
        .filter_map(|stmt| match stmt {
            Stmt::ClassDef(class) => {
                Some((class.name.to_string(), derivation.ours_under(class.bases())))
            }
            _ => None,
        })
        .collect();
    // and the classes written *inside* a class body, under the name they are reached by.
    // one of those is never emitted — it is copied off the interpreted definition whole —
    // so the type it stands on is whatever its bases held while that body ran, which is
    // the interpreted definition's own class. an emitted type under that name would leave
    // the copy standing on a second, orphaned copy of a type this module also publishes,
    // and `isinstance` would answer `False` where python answers `True`. it is the same
    // situation a module-level class this module does not emit is in, and it takes the
    // same answer: the base gives up its emission
    let nested_extends: Vec<(String, Vec<String>)> = walk(suite)
        .into_iter()
        .filter_map(|stmt| match stmt {
            Stmt::ClassDef(class) => Some(class),
            _ => None,
        })
        .flat_map(|class| classes_written_in(&derivation, &class.name, &class.body))
        .collect();
    // a definition that keeps its decorator runs it where it stands, so which
    // definitions carry one at all is what says whose window a decline reopens
    let carries_a_written_decorator: HashSet<String> = suite
        .iter()
        .filter_map(|statement| match statement {
            Stmt::FunctionDef(function) => Some((&function.name, &function.decorator_list)),
            Stmt::ClassDef(class) => Some((&class.name, &class.decorator_list)),
            _ => None,
        })
        .filter(|(_, decorators)| {
            decorators
                .iter()
                .any(|decorator| is_written_decorator(db, model, decorator))
        })
        .map(|(name, _)| name.to_string())
        .collect();
    // a base read through anything but the name of one of this module's classes — an alias
    // the module binds in a block, an attribute of something holding it — holds that class's
    // interpreted definition while the emitted classes are built, since only a class's own
    // name is given its emitted type as it is built. a class over one stands on the
    // interpreted definition, and has to be interpreted with it. so does a class another
    // module derives from where that module can run while this one is still being imported —
    // see [`derived_elsewhere`]
    let mut built_on_interpreted: HashMap<String, String> = suite
        .iter()
        .filter_map(|stmt| match stmt {
            Stmt::ClassDef(class) => Some(class),
            _ => None,
        })
        .filter_map(|class| {
            class.bases().iter().find_map(|base| {
                if let Expr::Name(name) = base
                    && base_stands_for(suite, name.id.as_str())
                        .is_ok_and(|stands| class_written(suite, stands).is_some())
                {
                    return None;
                }
                let ours = derivation.ours_under(std::slice::from_ref(base));
                let reached = ours.into_iter().next()?;
                let written = &source.as_str()[base.range()];
                Some((
                    class.name.to_string(),
                    format!(
                        "its base `{written}` holds the interpreted definition of `{reached}` \
                         while the emitted classes are built"
                    ),
                ))
            })
        })
        .collect();
    // and a class whose emitted type the class another module derives from it could not
    // stand on, for the reasons a class written here over it declines for
    for class in &declared {
        let Some(subclasses) = elsewhere.get(class.name.as_str()) else {
            continue;
        };
        let during = subclasses
            .iter()
            .find(|subclass| subclass.during_import)
            .map(|subclass| {
                format!(
                    "`{}` derives from it in a module this one's imports reach, which can be \
                     built on the interpreted definition the name holds while this module is \
                     still being imported",
                    subclass.name
                )
            });
        let unfit = || {
            let fields = layouts.get(class.name.as_str())?;
            subclasses.iter().find_map(|subclass| {
                let refused = match subclass.statement() {
                    Some(statement) => stands_under(fields, statement).err()?.reason,
                    None => "its `class` statement cannot be read back".to_string(),
                };
                Some(format!(
                    "`{}` derives from it in another module, and {refused}",
                    subclass.name
                ))
            })
        };
        if let Some(reason) = during.or_else(unfit) {
            built_on_interpreted
                .entry(class.name.to_string())
                .or_insert(reason);
        }
    }
    prune_unbuildable(
        &mut module,
        &ranges,
        &extends,
        &nested_extends,
        &built_on_interpreted,
        &disturbed_definitions(suite),
        &carries_a_written_decorator,
    );
    module.fallback_source = twin.map(|twin| twin.python);
    module
}

/// what the module body does to its own definitions after making them
struct Disturbed {
    /// every `def` or `class` whose name the body binds again
    rebound: HashSet<String>,
    /// every class the body writes a dunder attribute onto, and one such name
    dunder: HashMap<String, String>,
}

/// every module-level `def` or `class` the module body disturbs after defining it
///
/// module init installs the native definition into the namespace over whatever the
/// fallback source left there, which is the definition it replaces only while nothing
/// rebound the name. `_not_given = _not_given()` leaves an *instance* there, and
/// installing the class over it is a silent wrong answer
///
/// a *second* definition of the same name is a different shape and is not covered:
/// nothing in the stdlib does it, and two emitted functions of one name would
/// collide in the C long before the namespace did
///
/// a binding *before* the definition is the ordinary forward declaration —
/// `Enum = Flag = ReprEnum = None` ahead of the classes themselves — which the
/// definition then overwrites, so the two are compared by position
///
/// a dunder written onto a *class* is the other half, and it is not about the name at
/// all: what an emitted type takes from its twin is the twin's own dict minus the
/// dunders, because a dunder is what a type slot answers and a second answer in the dict
/// would disagree with it. so a dunder the body wrote there has nowhere to land, and
/// where it is compared by position the ordinary forward declaration is
fn disturbed_definitions(suite: &[Stmt]) -> Disturbed {
    let defined: HashMap<&str, TextSize> = suite
        .iter()
        .filter_map(|stmt| match stmt {
            Stmt::FunctionDef(function) => Some((function.name.as_str(), function.range.start())),
            Stmt::ClassDef(class) => Some((class.name.as_str(), class.range.start())),
            _ => None,
        })
        .collect();
    let mut declared = DeclaredGlobals::default();
    ast::visitor::walk_body(&mut declared, suite);
    let mut bindings = ModuleBindings {
        declared_global: declared.names,
        ..ModuleBindings::default()
    };
    ast::visitor::walk_body(&mut bindings, suite);
    let classes: HashSet<&str> = suite
        .iter()
        .filter_map(|stmt| match stmt {
            Stmt::ClassDef(class) => Some(class.name.as_str()),
            _ => None,
        })
        .collect();
    let dunder = bindings
        .dunders
        .into_iter()
        .filter(|(owner, _)| classes.contains(owner))
        .map(|(owner, attribute)| (owner.to_string(), attribute.to_string()))
        .collect();
    // a removal through the namespace object whose key this could not read is a `del`
    // of a name it cannot name, so every definition is treated as the one that went.
    // the ones it *can* read went into `found` where an ordinary `del` goes
    if bindings.unbinds {
        return Disturbed {
            rebound: defined.into_keys().map(str::to_string).collect(),
            dunder,
        };
    }
    Disturbed {
        rebound: bindings
            .found
            .into_iter()
            .filter(|(name, at)| defined.get(name).is_some_and(|defined| at > defined))
            .map(|(name, _)| name.to_string())
            .collect(),
        dunder,
    }
}

/// whether a name is one python spells with two underscores at each end
///
/// the same test `By_IsDunder` makes, which is what decides at runtime whether an
/// attribute is carried from a twin
fn is_a_dunder(name: &str) -> bool {
    name.len() > 4 && name.starts_with("__") && name.ends_with("__")
}

/// whether an expression is the module namespace itself
///
/// only the call, not a name it was stored in first: what a namespace held somewhere else
/// can be made to do is a wider question than this one, and the answer to it is not
/// syntactic
fn module_namespace(expr: &Expr) -> bool {
    matches!(expr, Expr::Call(call)
        if call.arguments.is_empty()
            && matches!(call.func.as_ref(), Expr::Name(name) if name.id.as_str() == "globals"))
}

/// what an expression takes back out of the module namespace
#[derive(Clone, Copy)]
enum NamespaceUnbind<'a> {
    /// a removal of whatever key this expression evaluates to
    Key(&'a Expr),
    /// a removal that names no key at all: `globals().clear()` takes every name, and
    /// `globals().popitem()` takes one it chooses itself
    Unnamed,
}

/// what an expression takes back out of the module namespace, if anything
fn unbinds_through_the_namespace(expr: &Expr) -> Option<NamespaceUnbind<'_>> {
    match expr {
        // `del globals()[name]`, which the store/delete context is the whole of
        Expr::Subscript(subscript)
            if subscript.ctx == ExprContext::Del && module_namespace(&subscript.value) =>
        {
            Some(NamespaceUnbind::Key(&subscript.slice))
        }
        Expr::Call(call) => match call.func.as_ref() {
            Expr::Attribute(attribute) if module_namespace(&attribute.value) => {
                match attribute.attr.as_str() {
                    // `pop` names its key first; a second argument is only the
                    // fallback for a key that was not there. a keyword form is a
                    // `TypeError` at runtime, but reading it as unnamed costs nothing
                    "pop" if call.arguments.keywords.is_empty() => Some(
                        call.arguments
                            .args
                            .first()
                            .map_or(NamespaceUnbind::Unnamed, NamespaceUnbind::Key),
                    ),
                    "pop" | "popitem" | "clear" => Some(NamespaceUnbind::Unnamed),
                    _ => None,
                }
            }
            _ => None,
        },
        _ => None,
    }
}

/// the strings a literal sequence holds, if every element is one this can read
///
/// only the displays, because only a display says its whole contents where it stands:
/// a name holding a sequence can have been changed between the two points
fn literal_strings(expr: &Expr) -> Option<Vec<&str>> {
    let elements = match expr {
        Expr::Tuple(tuple) => &tuple.elts,
        Expr::List(list) => &list.elts,
        Expr::Set(set) => &set.elts,
        _ => return None,
    };
    elements
        .iter()
        .map(|element| match element {
            Expr::StringLiteral(string) => Some(string.value.to_str()),
            _ => None,
        })
        .collect()
}

/// the strings a `for` target takes, when the loop walks a literal sequence of them
///
/// the whole construct is handed over as well, because the target is only readable
/// while the loop is the one thing writing it: in
/// `for name in ("a", "b"): name = pick(); del globals()[name]` the removal names
/// something this cannot read. every binding of the target other than the target
/// itself disqualifies it, which the target's own position is what distinguishes
///
/// a nested scope that declares the target `global` disqualifies it as well, and that
/// one no position can distinguish: the write is in a frame of its own, and the module
/// body only has to call it. `def rename(): global n; n = "Kept"` above
/// `for n in ("Gone",): rename(); del globals()[n]` leaves the removal taking `Kept`
/// while the tuple still says `Gone`
fn literal_iteration<'a>(
    target: &'a Expr,
    iterated: &'a Expr,
    scanned: Scanned<'a>,
    declared_global: &HashSet<&'a str>,
) -> Option<(&'a str, Vec<&'a str>)> {
    let Expr::Name(target) = target else {
        return None;
    };
    if declared_global.contains(target.id.as_str()) {
        return None;
    }
    let strings = literal_strings(iterated)?;
    let mut scan = ModuleBindings::default();
    match scanned {
        Scanned::Body(body) => ast::visitor::walk_body(&mut scan, body),
        Scanned::Expr(expr) => ast::visitor::walk_expr(&mut scan, expr),
    }
    let written_elsewhere = scan
        .found
        .iter()
        .any(|(bound, at)| *bound == target.id.as_str() && *at != target.range.start());
    (!written_elsewhere).then(|| (target.id.as_str(), strings))
}

/// the part of the tree a loop's target has to stay untouched across
#[derive(Clone, Copy)]
enum Scanned<'a> {
    Body(&'a [Stmt]),
    Expr(&'a Expr),
}

/// the `for` clauses of a comprehension, for the four displays that carry them
fn comprehension_generators(expr: &Expr) -> Option<&[ast::Comprehension]> {
    match expr {
        Expr::ListComp(comprehension) => Some(&comprehension.generators),
        Expr::SetComp(comprehension) => Some(&comprehension.generators),
        Expr::DictComp(comprehension) => Some(&comprehension.generators),
        Expr::Generator(comprehension) => Some(&comprehension.generators),
        _ => None,
    }
}

/// every name the module body binds, and where
///
/// the binding forms are asked about rather than enumerated: a store context covers
/// assignment, unpacking, `for`, `with ... as` and the walrus alike, and the three
/// that bind an identifier rather than an expression are the remaining cases
#[derive(Default)]
struct ModuleBindings<'a> {
    found: Vec<(&'a str, TextSize)>,
    /// whether the body took a name back out of its own namespace, without saying which
    unbinds: bool,
    /// the dunder attributes the body writes onto a name, as `(owner, attribute)`
    dunders: Vec<(&'a str, &'a str)>,
    /// the loop targets currently walking a literal sequence of strings, innermost
    /// last, which is what lets a removal spelled `globals().pop(name)` say a name
    iterating: Vec<(&'a str, Vec<&'a str>)>,
    /// every name some nested scope declares `global`, which no loop target may be one
    /// of — see `literal_iteration`. the inner scan leaves it empty because it reads
    /// only `found`, and a nested loop scoped there changes nothing it goes on to ask
    declared_global: HashSet<&'a str>,
}

impl<'a> ModuleBindings<'a> {
    /// the strings a removal's key expression can evaluate to, if this can read them
    fn keys(&self, key: &'a Expr) -> Option<Vec<&'a str>> {
        match key {
            Expr::StringLiteral(string) => Some(vec![string.value.to_str()]),
            Expr::Name(name) => self
                .iterating
                .iter()
                .rev()
                .find(|(bound, _)| *bound == name.id.as_str())
                .map(|(_, strings)| strings.clone()),
            _ => None,
        }
    }

    /// record what a removal takes out of the namespace
    ///
    /// a key this can read is recorded as an ordinary unbinding of that name at that
    /// position, which is the same thing a `del name` there would be. one it cannot
    /// read leaves every definition looking like the one that went
    fn removes(&mut self, unbind: NamespaceUnbind<'a>, at: TextSize) {
        match unbind {
            NamespaceUnbind::Unnamed => self.unbinds = true,
            NamespaceUnbind::Key(key) => match self.keys(key) {
                Some(names) => self.found.extend(names.into_iter().map(|name| (name, at))),
                None => self.unbinds = true,
            },
        }
    }
}

impl<'a> ast::visitor::Visitor<'a> for ModuleBindings<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        // a nested body is a scope of its own: what it binds is a local or a class
        // attribute. a `global` write from one is a rebind module init never races,
        // because nothing has called the function yet
        match stmt {
            Stmt::FunctionDef(_) | Stmt::ClassDef(_) => {}
            // the loop's own header is read where it stands, and only the body runs
            // with the target holding one of the strings. the `else` after it is left
            // out on purpose: it runs once, with whatever the last iteration left
            Stmt::For(loop_) => {
                self.visit_expr(&loop_.iter);
                self.visit_expr(&loop_.target);
                let walked = literal_iteration(
                    &loop_.target,
                    &loop_.iter,
                    Scanned::Body(&loop_.body),
                    &self.declared_global,
                );
                let scoped = walked.is_some();
                self.iterating.extend(walked);
                self.visit_body(&loop_.body);
                if scoped {
                    self.iterating.pop();
                }
                self.visit_body(&loop_.orelse);
            }
            _ => ast::visitor::walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if let Expr::Name(name) = expr
            && matches!(name.ctx, ExprContext::Store | ExprContext::Del)
        {
            self.found.push((name.id.as_str(), name.range.start()));
        }
        if let Expr::Attribute(attribute) = expr
            && matches!(attribute.ctx, ExprContext::Store | ExprContext::Del)
            && let Expr::Name(owner) = attribute.value.as_ref()
            && is_a_dunder(attribute.attr.as_str())
        {
            self.dunders
                .push((owner.id.as_str(), attribute.attr.as_str()));
        }
        if let Some(unbind) = unbinds_through_the_namespace(expr) {
            self.removes(unbind, expr.range().start());
        }
        let scoped = comprehension_generators(expr).map_or(0, |generators| {
            let walked: Vec<_> = generators
                .iter()
                .filter_map(|generator| {
                    literal_iteration(
                        &generator.target,
                        &generator.iter,
                        Scanned::Expr(expr),
                        &self.declared_global,
                    )
                })
                .collect();
            let scoped = walked.len();
            self.iterating.extend(walked);
            scoped
        });
        ast::visitor::walk_expr(self, expr);
        self.iterating.truncate(self.iterating.len() - scoped);
    }

    fn visit_alias(&mut self, alias: &'a ast::Alias) {
        let bound = match &alias.asname {
            Some(asname) => asname.as_str(),
            // `import a.b` binds `a`, which is what a later `a = ...` would replace
            None => alias.name.split('.').next().unwrap_or_default(),
        };
        self.found.push((bound, alias.range.start()));
    }

    fn visit_except_handler(&mut self, handler: &'a ast::ExceptHandler) {
        let ast::ExceptHandler::ExceptHandler(bound) = handler;
        if let Some(name) = &bound.name {
            self.found.push((name.as_str(), name.range.start()));
        }
        ast::visitor::walk_except_handler(self, handler);
    }

    fn visit_pattern(&mut self, pattern: &'a ast::Pattern) {
        let capture = match pattern {
            ast::Pattern::MatchAs(node) => node.name.as_ref(),
            ast::Pattern::MatchStar(node) => node.name.as_ref(),
            ast::Pattern::MatchMapping(node) => node.find_rest(),
            _ => None,
        };
        if let Some(name) = capture {
            self.found.push((name.as_str(), name.range.start()));
        }
        ast::visitor::walk_pattern(self, pattern);
    }
}

/// every name a nested scope in the module declares `global`, at every depth
///
/// the default walk descends into a `def` and a `class` alike, which is the point: a
/// `global` write is the one route a frame other than the module body has to a module
/// name, so this is the walk that has to see the frames `ModuleBindings` skips
#[derive(Default)]
struct DeclaredGlobals<'a> {
    names: HashSet<&'a str>,
}

impl<'a> ast::visitor::Visitor<'a> for DeclaredGlobals<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if let Stmt::Global(node) = stmt {
            self.names
                .extend(node.names.iter().map(ast::Identifier::as_str));
        }
        ast::visitor::walk_stmt(self, stmt);
    }
}

/// the places in `function`'s signature where a gradual type enters
///
/// a gradual type compiles — it lands on `object` — so nothing here stops the
/// build. it is recorded because `--no-any` is a question about types, and after
/// the boxed representation landed it can no longer be answered by looking at
/// the byte offsets of a node, as a plain pair — `by_ir` does not depend on the ast
fn span(range: ruff_text_size::TextRange) -> (u32, u32) {
    (range.start().to_u32(), range.end().to_u32())
}

/// the name python gives the frame `function` runs in: `<lambda>` and `<genexpr>` for the
/// bodies python names that way, and the definition's own name for everything else
fn frame_name(function: &ast::StmtFunctionDef, captures: Option<&closures::Nested>) -> String {
    match captures {
        Some(entry) if entry.lambda.is_some() => "<lambda>".to_string(),
        Some(entry) if entry.generator_expression.is_some() => "<genexpr>".to_string(),
        _ => function.name.to_string(),
    }
}

/// lower a generator: a constructor, and a state class whose `$resume` method is
/// the body as a state machine
fn lower_generator(
    unit: Unit<'_>,
    function: &ast::StmtFunctionDef,
    decorators: Vec<Decorator>,
    receiver: Option<Receiver<'_>>,
    captures: Option<&closures::Nested>,
    qualname: &str,
) -> Lowered<(Function, Vec<by_ir::function::ClassIr>)> {
    let Unit {
        env,
        db,
        model,
        layouts,
        ..
    } = unit;
    generators::check(function)?;

    // two classes may each have a `values` method, and each needs its own state
    // class — so the receiver's class namespaces the name the way it does a method's
    let class = match receiver.and_then(Receiver::owner) {
        Some(owner) => generators::state_name(&format!("{owner}.{}", function.name)),
        None => generators::state_name(&function.name),
    };
    // every parameter and local lives in a field: it has to survive the suspension.
    // a field is a *cell* — `object`, with an unset check on every read — unless the
    // name is definitely assigned, in which case it takes the local's own
    // representation and the read is an infallible `GetField`
    // a declared `global` is not one of them: it lives in the module namespace, which
    // already outlives every suspension
    let declared_global = frame_globals(function, captures);
    let mut representations =
        local_representations(db, env, model, function, layouts, unit.sealed, unit.arrays);
    representations.retain(|(name, _)| !declared_global.contains(name));
    // a capture is copied into the state object where the environment holds it as a
    // value neither frame writes. every other one — a cell some frame writes, or a name
    // an environment further up holds — is reached through the environment itself, which
    // the state object keeps in `$outer`: the frame outlives the call that made it, and a
    // copy of a cell is a second cell the two frames stop agreeing about
    let environment_class = match receiver {
        Some(Receiver::Implicit(RType::Instance { class, .. })) if captures.is_some() => {
            Some(class.clone())
        }
        _ => None,
    };
    let (captured, chained): (Vec<String>, Vec<String>) = captures
        .map(|nested| nested.captures.clone())
        .unwrap_or_default()
        .into_iter()
        .partition(|name| {
            !captures.is_some_and(|nested| nested.shared.contains(name))
                && environment_class
                    .as_ref()
                    .and_then(|class| layouts.get(class))
                    .is_some_and(|fields| {
                        fields
                            .iter()
                            .any(|field| field.name == *name && !field.cell)
                    })
        });
    // a name the generator writes `nonlocal` is not one of its own locals
    representations.retain(|(name, _)| !chained.contains(name));
    let locals: Vec<String> = representations
        .iter()
        .map(|(name, _)| name.clone())
        .collect();
    // the constructor seeds every one of them, so they are as assigned as a parameter
    let mut assigned = generators::definitely_assigned(function, *unit.written);
    // a handler leaves the name it binds unbound where it ends, whatever bound it before
    assigned.retain(|name| !handler_names(&function.body).contains(name.as_str()));
    assigned.extend(captured.iter().cloned());
    let mut signed = signature(
        db,
        env,
        model,
        *unit.written,
        function,
        layouts,
        receiver,
        &[],
    )?;
    takes_the_first_iterator(captures, &mut signed);
    let parameters = signed.params;
    let representation = |name: &str| {
        parameters
            .iter()
            .chain(representations.iter())
            .find(|(candidate, _)| candidate == name)
            .map(|(_, rtype)| rtype.clone())
    };
    let names = {
        let mut names = generators::state_names(function, *unit.written, &locals);
        if captures.is_some_and(|nested| nested.generator_expression.is_some()) {
            assigned.insert(closures::GENERATOR_ITERATOR.to_string());
            names.push(closures::GENERATOR_ITERATOR.to_string());
        }
        let extra: Vec<String> = captured
            .iter()
            .filter(|name| !names.contains(name))
            .cloned()
            .collect();
        names.extend(extra);
        names
    };
    let mut fields: Vec<by_ir::function::FieldDecl> = names
        .into_iter()
        .map(|name| by_ir::function::FieldDecl {
            // a name some path reads before writing starts unset, and every frame reading
            // it — a generator expression the body makes reaches it through `$outer` —
            // reads it with the test
            cell: name != generators::STATE_FIELD && !assigned.contains(&name),
            optional: false,
            defaulted_by: None,
            // the state number is never unset — the constructor writes 0 — and never a
            // python value at all: it is a machine integer the dispatch compares
            // directly, and the runtime reads and writes it the same way
            ty: if name == generators::STATE_FIELD {
                RType::fixed(by_ir::rtype::IntWidth::I64)
            } else if name == generators::KIND_FIELD {
                RType::INT
            } else if assigned.contains(&name) {
                representation(&name).unwrap_or(RType::OBJECT)
            } else {
                // a name some path reads before writing — a loop's target, say — is a
                // cell, which starts unset. it keeps the local's own representation where
                // that has an unset value of its own, as a shared cell does
                representation(&name)
                    .filter(has_an_unset_value)
                    .unwrap_or(RType::OBJECT)
            },
            name,
            default: None,
        })
        .collect();
    // the field a name reached through the environment walks from, named as an
    // environment's own link to the one enclosing it so that the walk is the same one
    if let Some(environment) = environment_class.as_ref().filter(|_| !chained.is_empty()) {
        assigned.insert(closures::OUTER_FIELD.to_string());
        fields.push(by_ir::function::FieldDecl {
            cell: false,
            optional: false,
            defaulted_by: None,
            name: closures::OUTER_FIELD.to_string(),
            ty: RType::Instance {
                class: environment.clone(),
                exact: false,
            },
            default: None,
        });
    }

    // the closures the frame makes — a generator expression, a lambda — are methods of the
    // state object, which holds every local as a field already. a closure reads a local
    // there when it runs rather than when it was made, which is python's answer for a name
    // the frame goes on writing after it made the closure; a name nothing writes is copied
    let state = RType::Instance {
        class: class.clone(),
        exact: false,
    };
    let written: HashSet<String> = representations
        .iter()
        .map(|(name, _)| name.clone())
        .collect();
    let bound: HashSet<String> = parameters
        .iter()
        .map(|(name, _)| name.clone())
        .chain(written.iter().cloned())
        .chain(
            captures
                .into_iter()
                .flat_map(|nested| nested.captures.iter().cloned()),
        )
        .collect();
    let never_written: HashSet<String> = bound.difference(&written).cloned().collect();
    let per_iteration = if unit.unique_loop_bindings {
        closures::loop_targets(&function.body)
    } else {
        HashSet::new()
    };
    let nested = closures::nested_functions(
        &function.body,
        &bound,
        &never_written,
        &per_iteration,
        &declared_global,
    )?;
    if unit.unique_loop_bindings {
        unit.rewrites.same_bindings(&nested, &per_iteration)?;
    }
    for entry in &nested {
        // a loop binding is frozen per closure, which takes an environment allocated at
        // each one — and the state object is allocated once
        if entry
            .captures
            .iter()
            .any(|name| per_iteration.contains(name))
        {
            return Err(Decline::new(
                "a closure inside a generator over a loop binding is not lowered yet",
            ));
        }
        // a name the closure shares with the frame is read as a cell, which needs a
        // representation with an unset value
        if let Some(name) = entry.shared.iter().find(|name| {
            fields
                .iter()
                .any(|field| field.name == **name && !has_an_unset_value(&field.ty))
        }) {
            return Err(Decline::new(format!(
                "a closure inside a generator shares `{name}`, whose representation has no unset value to read a cell with"
            )));
        }
    }
    let mut layouts_with_state = layouts.clone();
    layouts_with_state.insert(class.clone(), fields.clone());
    let mut methods_with_state = unit.methods.clone();
    if !nested.is_empty() {
        let table = nested
            .iter()
            .filter_map(|entry| {
                let mut signature = signature(
                    db,
                    env,
                    model,
                    *unit.written,
                    &entry.def,
                    &layouts_with_state,
                    Some(Receiver::Implicit(&state)),
                    &[],
                )
                .ok()?;
                resumable_return(&entry.def, &mut signature);
                takes_the_first_iterator(Some(entry), &mut signature);
                Some((entry.def.name.to_string(), signature))
            })
            .collect();
        methods_with_state.insert(class.clone(), table);
    }
    let environment = (!nested.is_empty()).then(|| Closures {
        class: class.clone(),
        register: RegisterId(0),
        lambdas: nested
            .iter()
            .filter_map(|entry| {
                entry
                    .lambda
                    .or(entry.generator_expression)
                    .map(|range| (span(range), entry.def.name.to_string()))
            })
            .collect(),
        ready: HashSet::new(),
        settled: closures::bound_only_by_their_def(&function.body),
        outer: None,
        per_closure: None,
    });
    let (resume, parked, delegations, quiet_closes) = lower_resume(
        Unit {
            layouts: &layouts_with_state,
            methods: &methods_with_state,
            ..unit
        },
        function,
        captures,
        &class,
        &fields,
        &assigned,
        environment,
    )?;

    // which registers had to be parked is only known once the body is lowered, so the
    // slots they took join the layout here — before the constructor, which seeds one
    // value per field and would otherwise leave the last of them off
    fields.extend(parked);
    layouts_with_state.insert(class.clone(), fields.clone());
    let constructor = lower_generator_constructor(
        Unit {
            layouts: &layouts_with_state,
            ..unit
        },
        function,
        &class,
        &fields,
        decorators,
        receiver,
        &captured,
        captures,
    )?;

    // the closures' own bodies, with the state object as their receiver
    let mut methods = vec![resume];
    let mut classes = Vec::new();
    for entry in &nested {
        let (mut method, inner) = lower_function_with_receiver(
            Unit {
                layouts: &layouts_with_state,
                methods: &methods_with_state,
                frame: Some(qualname),
                environment_suffix: None,
                ..unit
            },
            &entry.def,
            Some(Receiver::Implicit(&state)),
            Some(entry),
            &[],
            Frame::AsWritten,
        )?;
        method.owner = Some(class.clone());
        method.exported = false;
        methods.push(method);
        classes.extend(inner);
    }

    Ok((
        constructor,
        vec![by_ir::function::ClassIr {
            exported: false,
            slots: None,
            name: class,
            // the machine is the same; only the surface differs. a coroutine answers
            // `__await__` and is deliberately *not* iterable
            resume: Some(by_ir::function::Resumption {
                method: generators::RESUME_METHOD.to_string(),
                surface: match (function.is_async, generators::is_generator(&function.body)) {
                    (true, true) => by_ir::function::Surface::AsyncGenerator,
                    (true, false) => by_ir::function::Surface::Coroutine,
                    _ => by_ir::function::Surface::Generator,
                },
                qualname: qualname.to_string(),
                delegations,
                quiet_closes,
            }),
            fields,
            decorators: Vec::new(),
            constants: Vec::new(),
            slot_aliases: Vec::new(),
            generic: false,
            properties: Vec::new(),
            methods,
            base: None,
            inherited_init: false,
            fields_are_parameters: true,
            dataclass: false,
            immutable: false,
            environment: false,
            mutable: false,
            unchecked_licences: false,
            keywords: Vec::new(),
        }]
        .into_iter()
        .chain(classes)
        .collect(),
    ))
}

/// a nested function has no interpreted twin, so a call only the twin could answer is
/// answered by the environment it carries or not compiled at all: the environment holds
/// its computed defaults and the boundary fills them itself, while a required parameter
/// after a defaulted one is the twin's to refuse a call without. the function the call
/// reaches is the one this is said of, which for a generator is the one that builds its
/// suspended frame
fn defaults_without_a_twin(
    builder: &mut FunctionBuilder,
    receiver: Option<Receiver<'_>>,
    language: Language,
    required_after_a_default: bool,
    computed_defaults: &[usize],
) -> Lowered<()> {
    if !matches!(receiver, Some(Receiver::Implicit(_))) {
        return Ok(());
    }
    if required_after_a_default {
        return Err(Decline::new(
            "a required parameter after a defaulted one is the interpreted definition's to \
             refuse a call without, and a nested function has none",
        ));
    }
    if computed_defaults.is_empty() {
        return Ok(());
    }
    if !language.defaults_evaluated_at_the_def() {
        return Err(Decline::new(
            "a parameter default that is not an immediate is re-evaluated at each \
             call here, which a nested function has no twin to do for it",
        ));
    }
    builder.defaults_held_by_the_receiver();
    Ok(())
}

/// the function the *call* runs: allocate the state object, seed the parameters
#[expect(
    clippy::too_many_arguments,
    reason = "one call site, and every argument is part of what the state object is seeded from"
)]
fn lower_generator_constructor(
    unit: Unit<'_>,
    function: &ast::StmtFunctionDef,
    class: &str,
    fields: &[by_ir::function::FieldDecl],
    decorators: Vec<Decorator>,
    receiver: Option<Receiver<'_>>,
    captured: &[String],
    nested: Option<&closures::Nested>,
) -> Lowered<Function> {
    let Unit {
        env,
        db,
        model,
        layouts,
        language,
        ..
    } = unit;
    let mut signed = signature(
        db,
        env,
        model,
        *unit.written,
        function,
        layouts,
        receiver,
        &[],
    )?;
    takes_the_first_iterator(nested, &mut signed);
    let required_after_a_default = signed.required_after_a_default();
    let Signature {
        params,
        defaults,
        vararg,
        kwarg,
        posonly,
        kwonly,
        deferring,
        computed_defaults,
        ..
    } = signed;

    let mut builder = FunctionBuilder::new(function.name.to_string(), RType::OBJECT);
    builder.frame_name(frame_name(function, nested));
    builder.at(span(function.range));
    builder.decorators(decorators);
    // this is the function the name holds, so it is the one `__doc__` is asked of —
    // the resume body below it is never reached through a name at all
    builder.doc(docstring(&function.body)?);
    builder.defaults(defaults);
    builder.variadic(vararg, kwarg);
    builder.binding_kinds(posonly, kwonly);
    builder.deferring(deferring);
    defaults_without_a_twin(
        &mut builder,
        receiver,
        language,
        required_after_a_default,
        &computed_defaults,
    )?;
    builder.computed_defaults(computed_defaults);
    builder.defaults_are_markers(!language.defaults_evaluated_at_the_def());
    let mut registers: HashMap<String, RegisterId> = HashMap::new();
    for (name, rtype) in &params {
        registers.insert(name.clone(), builder.param(name.clone(), rtype.clone()));
    }

    let state = builder.local(
        "$gen".to_string(),
        RType::Instance {
            class: class.to_string(),
            exact: false,
        },
    );
    // a capture is read out of the environment *here*, in the frame that has one —
    // the resumable frame outlives this call and cannot reach back for it
    let environment = registers.get("$env").copied();
    let env_class = match receiver.map(Receiver::rtype) {
        Some(RType::Instance { class, .. }) => class.clone(),
        _ => String::new(),
    };
    let mut seeded: HashMap<String, RegisterId> = HashMap::new();
    if let Some(env) = environment {
        seeded.insert(closures::OUTER_FIELD.to_string(), env);
    }
    for name in captured {
        let Some(env) = environment else { continue };
        let ty = layouts
            .get(&env_class)
            .and_then(|env_fields| {
                env_fields
                    .iter()
                    .find(|field| field.name == *name)
                    .map(|field| field.ty.clone())
            })
            .unwrap_or(RType::OBJECT);
        let dest = builder.temp(ty);
        builder.push(Op::GetField {
            dest,
            receiver: Value::Register(env),
            class: env_class.clone(),
            field: name.clone(),
        });
        seeded.insert(name.clone(), dest);
    }

    let mut values = Vec::with_capacity(fields.len());
    for field in fields {
        values.push(match field.name.as_str() {
            // the machine starts at resumption point 0, and nothing has been sent
            generators::STATE_FIELD => Some(Value::Fixed(0)),
            generators::KIND_FIELD => Some(Value::Int(0)),
            generators::SENT_FIELD => Some(Value::None),
            name => registers.get(name).or(seeded.get(name)).map(|&id| {
                // the field only needs boxing when it *is* an object — a
                // definitely-assigned parameter keeps its own representation, and
                // boxing into it would be a type error
                let unboxed = builder.register_type(id) != Some(&RType::OBJECT);
                if field.ty != RType::OBJECT || !unboxed {
                    return Value::Register(id);
                }
                let boxed = builder.temp(RType::OBJECT);
                builder.push(Op::Box {
                    dest: boxed,
                    src: Value::Register(id),
                });
                Value::Register(boxed)
            }),
        });
    }
    builder.push(Op::NewInstance {
        dest: state,
        class: class.to_string(),
        fields: values,
    });
    let boxed = builder.temp(RType::OBJECT);
    builder.push(Op::Box {
        dest: boxed,
        src: Value::Register(state),
    });
    builder.terminate(Terminator::Return(Value::Register(boxed)));
    Ok(builder.finish())
}

/// the body, as a method that resumes at `$state` and returns the next yielded value
///
/// also reports the fields the parked registers took, which only the lowered body says
/// what lowering a resumable frame's body hands back: the resume function, the fields its
/// suspensions park registers in, the delegations it waits on, and the closes it can finish
/// without resuming
type ResumeLowering = (
    Function,
    Vec<by_ir::function::FieldDecl>,
    Vec<by_ir::function::Delegation>,
    Vec<by_ir::function::QuietClose>,
);

fn lower_resume(
    unit: Unit<'_>,
    function: &ast::StmtFunctionDef,
    captures: Option<&closures::Nested>,
    class: &str,
    fields: &[by_ir::function::FieldDecl],
    assigned: &HashSet<String>,
    environment: Option<Closures>,
) -> Lowered<ResumeLowering> {
    let Unit {
        db,
        model,
        native_callees,
        layouts,
        methods,
        signatures,
        ..
    } = unit;

    let mut builder = FunctionBuilder::new(generators::RESUME_METHOD.to_string(), RType::OBJECT);
    builder.frame_name(frame_name(function, captures));
    builder.at(span(function.range));
    let receiver = builder.param(
        "$gen".to_string(),
        RType::Instance {
            class: class.to_string(),
            exact: false,
        },
    );
    debug_assert_eq!(receiver, RegisterId(0));

    // block 0 dispatches, so the body starts in its own block and the chain is
    // filled in afterwards — the resumption points are only known once it is lowered
    let entry = builder.new_block();
    let exhausted = builder.new_block();
    builder.switch_to(entry);

    let mut lowering = Lowering {
        lines: model.line_index(),
        arrays: unit.arrays,
        directs: unit.directs,
        in_range: Vec::new(),
        counters: counters(function),
        mutable: unit.mutable,
        sealed: unit.sealed,
        slotted: unit.slotted,
        constructs: unit.constructs,
        bases: unit.bases,
        properties: unit.properties,
        method_names: unit.method_names,
        accessors: unit.accessors,
        db,
        model,
        builder,
        locals: HashMap::new(),
        globals: frame_globals(function, captures),
        native_callees,
        decorated: unit.decorated,
        suite: unit.facts.suite,
        lazily_bound: unit.facts.lazily_bound,
        layouts,
        methods,
        signatures,
        ret: RType::OBJECT,
        loops: Vec::new(),
        handling: Vec::new(),
        owner: unit.owner.map(str::to_string),
        zero_super: Err(
            "a `super()` with no arguments reads slot zero, which a generator's resume frame fills with its state",
        ),
        unwound: Vec::new(),
        comprehensions: 0,
        unnarrowed: None,
        rebound_later: evaluation_order::reads_rebound_later(&function.body),
        language: unit.language,
        soundness: unit.soundness,
        private: unit.private,
        types: unit.types,
        rewrites: unit.rewrites,
        type_arguments: HashSet::new(),
        recheck_licences: unit.recheck_licences,
        bind_functions_early: unit.bind_functions_early,
        environment,
        captures: Some(Captured {
            class: class.to_string(),
            receiver,
            // a definitely-assigned name is a plain field: no unset check, and the
            // local's own representation
            names: fields
                .iter()
                .map(|field| field.name.clone())
                .filter(|name| assigned.contains(name))
                .collect(),
            cells: fields
                .iter()
                .map(|field| field.name.clone())
                .filter(|name| name != generators::STATE_FIELD && !assigned.contains(name))
                .collect(),
            // a generator's state field is the frame's *own* local, parked
            free: false,
        }),
        // a cell the generator shares with the frame around it lives in that frame's
        // environment, reached through `$outer`, and its own state fields are reached as
        // ordinary captures
        owned_cells: None,
        generator: Some(Generator {
            class: class.to_string(),
            resumptions: Vec::new(),
            iterators: 0,
            delegations: Vec::new(),
            records_kinds: generators::records_suspension_kinds(function),
        }),
        delegations: 0,
        contexts: 0,
        cleanups: Vec::new(),
        drained_prelude: None,
    };
    // a generator's body, and the checks at its head, run at the first resumption
    lowering.check_parameters(function)?;
    lowering.block(&function.body)?;

    // falling off the end exhausts the generator
    if !lowering.builder.is_sealed(lowering.builder.current_block()) {
        lowering.builder.terminate(Terminator::Goto(exhausted));
    }

    let (resumptions, delegations) = lowering
        .generator
        .take()
        .map(|generator| (generator.resumptions, generator.delegations))
        .unwrap_or_default();

    // the property a *direct* edition rests on, checked against the machine that was
    // actually built rather than trusted from the syntax it was read off. an `await`
    // has already been lowered to a plain call by the time this runs, so a coroutine
    // that turns out to have a resumption point after all has to take its edition down
    // with it — declining here is what makes the pruner do that
    if generators::never_suspends(function) && !resumptions.is_empty() {
        return Err(Decline::new(format!(
            "`{}` was read as a coroutine that never suspends and lowered to {} suspension point(s)",
            function.name,
            resumptions.len()
        )));
    }

    // the dispatch: `$state` against each resumption point, falling through to
    // exhausted. a chain of branches *is* a jump table, and the C compiler builds it
    lowering.builder.switch_to(Function::entry());
    let narrowed = lowering
        .builder
        .temp(RType::fixed(by_ir::rtype::IntWidth::I64));
    lowering.builder.push(Op::GetField {
        dest: narrowed,
        receiver: Value::Register(receiver),
        class: class.to_string(),
        field: generators::STATE_FIELD.to_string(),
    });
    // from here until the frame suspends or finishes it is running, and every way of
    // resuming it refuses — see `generators::RUNNING_STATE`
    lowering.builder.push(Op::SetField {
        receiver: Value::Register(receiver),
        class: class.to_string(),
        field: generators::STATE_FIELD.to_string(),
        value: Value::Fixed(generators::RUNNING_STATE),
        moves: false,
        present: false,
    });
    let mut targets = vec![(0i64, entry)];
    targets.extend(resumptions.iter().map(|point| (point.state, point.resume)));
    for (index, (value, block)) in targets.iter().enumerate() {
        let matched = lowering.builder.temp(RType::BIT);
        lowering.builder.push(Op::IntCompare {
            dest: matched,
            op: CmpOp::Eq,
            lhs: Value::Register(narrowed),
            rhs: Value::Fixed(*value),
        });
        let next = if index + 1 == targets.len() {
            exhausted
        } else {
            lowering.builder.new_block()
        };
        lowering.builder.terminate(Terminator::Branch {
            cond: Value::Register(matched),
            then_block: *block,
            else_block: next,
        });
        lowering.builder.switch_to(next);
    }

    // exhausted: mark it so, and finish handing back `None`.
    //
    // both ways a frame ends without naming a value arrive here — running off the end
    // of the body, and being resumed again once it already has — and python answers
    // both with `StopIteration(None)`. it is a *finish* rather than a raise, so the
    // send slot can report it without an exception being built at all
    lowering.builder.switch_to(exhausted);
    lowering.builder.push(Op::SetField {
        receiver: Value::Register(receiver),
        class: class.to_string(),
        field: generators::STATE_FIELD.to_string(),
        value: Value::Fixed(-1),
        moves: false,
        present: false,
    });
    let nothing = lowering.builder.temp(RType::OBJECT);
    lowering.builder.push(Op::Box {
        dest: nothing,
        src: Value::None,
    });
    lowering.builder.push(Op::FinishFrame {
        value: Value::Register(nothing),
    });
    lowering.builder.terminate(Terminator::Unreachable);

    let mut lowered = lowering.builder.finish();
    let parked = generators::park_live_registers(&mut lowered, class, &resumptions)?;
    let quiet_closes = generators::quiet_closes(&lowered, &resumptions);
    lowered.owner = Some(class.to_string());
    lowered.exported = false;
    Ok((lowered, parked, delegations, quiet_closes))
}

/// a lowering that does not verify is a *decline*, not a build failure
///
/// codegen is only correct for well-formed BIR, and a frontend bug that produces
/// ill-formed BIR should cost one function's speed rather than the whole module.
/// the optimization passes are held to a stricter standard — a pass bug fails the
/// build, because it is not user code that provoked it
fn verified(
    bases: &HashMap<String, String>,
    private: &module_private::ModulePrivate<'_>,
    lowered: (Function, Vec<by_ir::function::ClassIr>),
) -> Lowered<(Function, Vec<by_ir::function::ClassIr>)> {
    let (mut function, mut environments) = lowered;
    verify_one(bases, private, &mut function)?;
    for method in environments
        .iter_mut()
        .flat_map(|environment| environment.methods.iter_mut())
    {
        verify_one(bases, private, method)?;
    }
    Ok((function, environments))
}

fn verified_class(
    bases: &HashMap<String, String>,
    private: &module_private::ModulePrivate<'_>,
    lowered: (by_ir::function::ClassIr, Vec<by_ir::function::ClassIr>),
) -> Lowered<(by_ir::function::ClassIr, Vec<by_ir::function::ClassIr>)> {
    let (mut class, mut environments) = lowered;
    private.verify_class(&class)?;
    for method in class.methods.iter_mut().chain(
        environments
            .iter_mut()
            .flat_map(|environment| environment.methods.iter_mut()),
    ) {
        verify_one(bases, private, method)?;
    }
    Ok((class, environments))
}

fn verify_one(
    bases: &HashMap<String, String>,
    private: &module_private::ModulePrivate<'_>,
    function: &mut Function,
) -> Lowered<()> {
    private.verify(function)?;
    // a local some path reads before writing is compiled with a byte saying whether it
    // was written, so the flag has to be set before the verifier objects to the read
    by_ir::unbound_locals::mark(function);
    by_ir::verify::verify_within(function, bases).map_err(|errors| {
        let detail = errors
            .iter()
            .map(|error| error.message.clone())
            .collect::<Vec<_>>()
            .join("; ");
        // a finding about the *source* is why this function cannot compile, not
        // evidence that the compiler mislowered it — saying "not well-formed" there
        // sends someone looking for a bug that is not theirs and is not ours either
        if errors.iter().all(|error| error.about_the_source) {
            return Decline::new(detail);
        }
        Decline::new(format!("the lowering is not well-formed: {detail}"))
    })
}

/// drop anything that cannot be built, and keep dropping until it settles
///
/// a decline is not local. a function that calls a declined function has no
/// symbol to call, and one whose representations name a declined class has no
/// struct to point at — both are C compile errors, which would take the whole
/// module down. that is exactly what declining exists to prevent, so the decline
/// has to propagate to every dependent instead.
///
/// each round can only shrink the emitted set, so this terminates
///
/// `extends` is every class the module writes and the names its header extends,
/// including the ones nothing here will emit — a class left to the interpreted
/// definition still extends what it says it extends. `disturbed` is what the module body
/// does to its own definitions after making them, from [`disturbed_definitions`]
fn prune_unbuildable(
    module: &mut ModuleIr,
    ranges: &HashMap<String, (u32, u32)>,
    extends: &[(String, Vec<String>)],
    nested_extends: &[(String, Vec<String>)],
    built_on_interpreted: &HashMap<String, String>,
    disturbed: &Disturbed,
    decorated: &HashSet<String>,
) {
    // the name is the whole of what module init has to install under, and only an
    // exported definition is installed at all
    let rebound = |name: &str, exported: bool| {
        (exported && disturbed.rebound.contains(name)).then(|| {
            format!("`{name}` is rebound at module level, so installing this over it would replace what the rebind produced")
        })
    };
    // and what the body hangs on the definition afterwards has to survive the swap too.
    // `ctypes` writes `c_byte.__ctype_le__` there, and the adoption that carries a twin's
    // attributes leaves every dunder behind
    let hung_on = |name: &str, exported: bool| {
        exported
            .then(|| disturbed.dunder.get(name))
            .flatten()
            .map(|attribute| {
                format!(
                    "the module body writes `{attribute}` onto `{name}`, which the emitted type does not carry"
                )
            })
    };
    // the lowest definition that kept its decorator, and so runs it where it stands
    //
    // `watched_definitions` reads a decorated definition below another as evaluating
    // nothing, because a decorator init applies has been taken out of the twin. that
    // holds right up until the definition *declines*: then the decorator is still on the
    // twin's `def`, arbitrary python runs there, and it runs inside the window every
    // decorated definition above it is still in. so a decline here reopens those, and
    // they follow it down
    let reopened_below = |module: &ModuleIr| -> Option<(u32, String)> {
        module
            .declined
            .iter()
            .filter(|declined| decorated.contains(&declined.name))
            .filter_map(|declined| {
                declined
                    .range
                    .map(|(start, _)| (start, declined.name.clone()))
            })
            .max_by_key(|(start, _)| *start)
    };
    loop {
        let reopened = reopened_below(module);
        let reopened = reopened
            .as_ref()
            .map(|(start, name)| (*start, name.as_str()));
        // a definition above one that kept its decorator is back in the window that
        // decorator's own application can see
        let below = |name: &str| -> Option<String> {
            let (start, culprit) = reopened?;
            (decorated.contains(name) && ranges.get(name)?.0 < start).then(|| {
                format!(
                    "`{culprit}` declined below it and kept its decorator, which runs where it stands and can see what this one's has not done yet"
                )
            })
        };
        let classes: HashSet<String> = module
            .classes
            .iter()
            .map(|class| class.name.clone())
            .collect();
        // a target is owner-qualified, so a method and a module-level function of
        // the same name resolve separately
        let targets: HashSet<String> = module
            .all_functions()
            .map(Function::qualified_name)
            .collect();
        // the functions whose warnings are blamed on whoever called them
        //
        // `warnings.warn` above the default stack level names a frame further out than
        // the function that wrote it, and the nearest of those is this caller's. a
        // compiled caller pushes none, so it would be walked straight past and a frame
        // outside this module would carry the blame — which is a wrong answer rather
        // than a slower one. so the *caller* is the one that has to keep its
        // interpreted definition, and the cascade below carries that on outwards for
        // the levels above two.
        //
        // a call through the object protocol names no target, so a definition that is
        // emitted as a method is matched by the name it is written with instead. a
        // nested `def` is one of those — it becomes a method of its environment class —
        // so a function that warns from inside one is reached by name and nothing else.
        // *reading* the name counts as much as calling it, because a call written
        // `Owner.method(self, *args)` reaches the method through a value and the name is
        // the last place it is written down. matching a bare name turns down more frames
        // than reach one of these, which is the direction to err in.
        //
        // a caller that reaches one of these without writing its name — out of a
        // dispatch table, or through `getattr` — or one in another module, is a
        // compiled frame in the way that nothing in this module can see
        let warns_further_out = |function: &Function| {
            function
                .blocks
                .iter()
                .flat_map(|block| &block.ops)
                .any(|op| matches!(op, Op::Warn { stacklevel, .. } if *stacklevel > 1))
        };
        let blamed: HashSet<String> = module
            .all_functions()
            .filter(|function| warns_further_out(function))
            .map(Function::qualified_name)
            .collect();
        let blamed_methods: HashSet<String> = module
            .all_functions()
            .filter(|function| function.owner.is_some() && warns_further_out(function))
            .map(|function| function.name.clone())
            .collect();
        let named_receivers = NamedReceivers {
            classes: &classes,
            extends,
            disturbed,
        };
        let (weak_referencing, weak_referencing_methods) =
            weak_referencing_closure(module, &named_receivers);
        // a class that keeps no list where python's keeps none either — `__slots__`
        // declared throughout, a `data class` — raises the same `TypeError` on both sides,
        // so only a layout taken from outside the module is a difference to decline for
        let weakless: HashSet<String> = module
            .classes
            .iter()
            .filter(|class| {
                !module.keeps_weak_references(class) && module.takes_layout_from_outside(class)
            })
            .map(|class| class.name.clone())
            .collect();
        let anchors = storage_anchors(module);

        let unbuildable = |function: &Function| -> Option<String> {
            // both walk every op the function holds, so they are worked out only where
            // something in this module takes a weak reference at all — which most do not
            let takes_one = !weak_referencing.is_empty();
            let ours = if takes_one {
                instance_registers(function, &weakless)
            } else {
                HashSet::new()
            };
            let one_of_ours =
                |value: &Value| matches!(value, Value::Register(id) if ours.contains(id));
            let handed_one_of_ours = |args: &[Value]| args.iter().any(&one_of_ours);
            let named = if takes_one {
                named_receivers.in_function(function)
            } else {
                HashMap::new()
            };
            let reaches_a_weak_reference = |receiver: &Value, name: &str| {
                named_receivers.reaches(
                    &named,
                    receiver,
                    name,
                    &weak_referencing,
                    &weak_referencing_methods,
                )
            };
            // an edition is only ever reached from a call written against the name its
            // definition is installed under, so it is only the right call while that
            // definition is still what the module holds
            if let Some(coroutine_body) = &function.coroutine_body
                && !targets.contains(coroutine_body)
            {
                return Some(format!(
                    "`{coroutine_body}` declined, so the direct edition of it stands for nothing"
                ));
            }
            let representations = function
                .registers
                .iter()
                .map(|register| &register.ty)
                .chain(std::iter::once(&function.ret));
            for class in representations.flat_map(RType::instance_classes) {
                if !classes.contains(class) {
                    return Some(format!("`{class}` declined, so it has no layout"));
                }
            }
            if let Some(class) = function
                .weak_referents
                .iter()
                .find(|class| weakless.contains(class.as_str()))
            {
                return Some(format!(
                    "a weak reference is taken of an instance of `{class}`, {WEAKLESS}"
                ));
            }
            for op in function.blocks.iter().flat_map(|block| &block.ops) {
                match op {
                    Op::CallNative {
                        owner,
                        callee,
                        args,
                        ..
                    } => {
                        let target = qualify(owner.as_deref(), callee);
                        if !targets.contains(&target) {
                            return Some(format!("`{target}` declined, so a call has no target"));
                        }
                        if blamed.contains(&target) {
                            return Some(format!(
                                "`{target}` warns about whoever called it, and this frame is the one it would name"
                            ));
                        }
                        if weak_referencing.contains(&target) && handed_one_of_ours(args) {
                            return Some(weakly_referenced(&target));
                        }
                    }
                    // a decorated definition is called through the module namespace even
                    // though this unit owns it, which is the one way a call to one of
                    // ours is spelled like a call to something else
                    Op::CallPython { callee, args, .. }
                        if weak_referencing.contains(callee) && handed_one_of_ours(args) =>
                    {
                        return Some(weakly_referenced(callee));
                    }
                    Op::CallMethod { name, .. }
                    | Op::GetAttr { name, .. }
                    | Op::ReadAttribute { name, .. }
                        if blamed_methods.contains(name.as_str()) =>
                    {
                        return Some(format!(
                            "`{name}` warns about whoever called it, and this frame is the one it would name"
                        ));
                    }
                    Op::GetField { class, .. } | Op::SetField { class, .. }
                        if !classes.contains(class.as_str()) =>
                    {
                        return Some(format!("`{class}` declined, so it has no layout"));
                    }
                    _ => {}
                }
            }
            // a call through the object protocol names no target, so a method is matched
            // by the name it is written with. that is a blunt instrument where the name
            // is a dunder every class writes — `Handler.__init__` calls `Filterer.__init__`
            // — so it is asked last, and a call that names its target answers first with
            // the function it actually names
            for op in function.blocks.iter().flat_map(|block| &block.ops) {
                if let Op::CallMethod {
                    receiver,
                    name,
                    args,
                    ..
                } = op
                    && reaches_a_weak_reference(receiver, name)
                    && (one_of_ours(receiver) || handed_one_of_ours(args))
                {
                    return Some(weakly_referenced(name));
                }
            }
            None
        };

        let mut fresh: Vec<Declined> = Vec::new();
        // a class goes as a unit: the native type object replaces the interpreted
        // class whole, so keeping it with one method missing would drop that
        // method from the module's surface
        module.classes.retain_mut(|class| {
            // a base this module meant to emit and did not is not a base at all, and
            // building on nothing in its place would quietly drop everything it brought
            //
            // unless this class brought no storage, and nothing under it did either. what
            // stands under the base's name at import is a class either way — the
            // interpreted definition, where the base declined — and building on the
            // *name* is what every class over a base out of this module already does.
            //
            // a class with fields has no such answer: its struct begins with the base's,
            // at offsets only the emitted base has. neither has one whose *subclass*
            // stores something, because rebuilding this class moves the whole chain's
            // layout outside the module, and that subclass's fields would go from inside
            // an instance to past one — which is a construction it has no answer for
            // either, and one that refuses the whole module at import rather than the
            // class. `urllib.request` lost every compiled definition it had that way
            let declined_base = class
                .base
                .as_ref()
                .and_then(ClassBase::in_module)
                .filter(|base| !classes.contains(*base))
                .map(str::to_owned)
                .and_then(|base| {
                    if class.fields.is_empty() && !anchors.contains(&class.name) {
                        class.base = Some(ClassBase::External(vec![base]));
                        return None;
                    }
                    Some(format!("`{base}` declined, so it is not a base to build on"))
                });
            // and the other way round. a class this module does not emit is still built
            // by the interpreted definition, and *when* it is built is the whole of it:
            // module init runs the entire fallback source first and installs the emitted
            // types over the names afterwards. so that subclass has already been built on
            // the interpreted definition of this class by the time the emitted type takes
            // the name, and it is left standing on a second, orphaned copy — `isinstance`
            // answers False where python answers True, with nothing reported. it is the
            // same situation [`nested_subclass`] below is in, and it takes the same answer
            //
            // it is *not* that a type of ours cannot be a base. a class another emitted
            // class already extends is a mutable heap type carrying `Py_TPFLAGS_BASETYPE`,
            // and python subclasses one perfectly happily: the subclass builds, inherits
            // the fields, and an override of a method is the one the base's own methods
            // reach. relaxing this guard on that ground was tried and measured, and it is
            // the identity that gives it away rather than any behaviour — `webbrowser`'s
            // `MacOSXOSAScript`, written under `if sys.platform == 'darwin':`, answered
            // every call the same and `isinstance(MacOSXOSAScript(), BaseBrowser)` False
            let interpreted_subclass = || {
                extends.iter().find_map(|(name, bases)| {
                    (!classes.contains(name) && bases.contains(&class.name)).then(|| {
                        format!(
                            "`{name}` declined, so it extends the interpreted definition rather than this type"
                        )
                    })
                })
            };
            // and the same again for a class written *inside* a class body. that one is
            // never emitted whatever happens — it is copied off the interpreted
            // definition whole — so it stands on whatever its base name held while that
            // body ran, which is the interpreted definition's class. leaving an emitted
            // type under the name would put a second, orphaned copy of it in the copy's
            // bases, and `isinstance` would answer False where python answers True with
            // nothing reported. `argparse`'s `_SubParsersAction._ChoicesPseudoAction`
            // stands on `Action` this way
            let nested_subclass = || {
                nested_extends.iter().find_map(|(name, bases)| {
                    bases.contains(&class.name).then(|| {
                        format!(
                            "`{name}` is written in a class body, so it stands on the interpreted definition rather than this type"
                        )
                    })
                })
            };
            match rebound(&class.name, class.exported)
                .or_else(|| hung_on(&class.name, class.exported))
                .or_else(|| below(&class.name))
                .or(declined_base)
                .or_else(|| built_on_interpreted.get(&class.name).cloned())
                .or_else(interpreted_subclass)
                .or_else(nested_subclass)
                .or_else(|| class.methods.iter().find_map(&unbuildable))
            {
                Some(reason) => {
                    fresh.push(Declined {
                        name: class.name.clone(),
                        reason,
                        range: ranges.get(&class.name).copied(),
                    });
                    false
                }
                None => true,
            }
        });
        // an edition dropping is not a decline anyone wrote: the definition it is an
        // edition of reports one of its own, and a second entry under a name the source
        // never held would inflate every count taken off this list. it still has to keep
        // the loop going, because a caller of it is now unbuildable too
        let mut dropped_an_edition = false;
        module.functions.retain(|function| {
            match rebound(&function.name, function.exported)
                .or_else(|| below(&function.name))
                .or_else(|| unbuildable(function))
            {
                Some(reason) => {
                    if function.coroutine_body.is_some() {
                        dropped_an_edition = true;
                    } else {
                        fresh.push(Declined {
                            name: function.name.clone(),
                            reason,
                            range: ranges.get(&function.name).copied(),
                        });
                    }
                    false
                }
                None => true,
            }
        });

        if fresh.is_empty() && !dropped_an_edition {
            return;
        }
        module.declined.extend(fresh);
    }
}

/// every function in this module a value handed over may reach a weak reference through,
/// by qualified name and — for the ones emitted as methods — by the bare name a call
/// through the object protocol writes
///
/// an instance of a class [`ModuleIr::keeps_weak_references`] turns away cannot be the
/// target of a weak reference, and a frame writing `weakref.ref(self)` over one records the
/// class it can see. `logging.Handler.__init__` writes none: it
/// calls `_addHandlerRef(self)`, whose body takes the reference, so nothing about
/// `__init__`'s own body says it raises. the frontend marks the frame that writes the
/// call, and this closes those marks over the module's calls — a frame that hands a value
/// on to a marked one is one more function standing between an instance and the
/// reference, so it is marked too. `prune_unbuildable` then declines whoever hands one of
/// these an instance of such a class, which is what keeps that instance's class
/// interpreted, and an interpreted class is one a weak reference *can* be made of.
///
/// what is out of reach stays out of reach: a caller in another module, and one that
/// reaches a frame through a value rather than by a name. a call whose arguments are all
/// immediates is left out because it forwards nothing — an `int` the callee was written
/// with is not the caller's instance
fn weak_referencing_closure(
    module: &ModuleIr,
    named_receivers: &NamedReceivers<'_>,
) -> (HashSet<String>, HashSet<String>) {
    let mut reaching: HashSet<String> = module
        .all_functions()
        .filter(|function| function.takes_a_weak_reference)
        .map(Function::qualified_name)
        .collect();
    // most modules take no weak reference at all, and the walk below is over every op
    // every function holds
    if reaching.is_empty() {
        return (reaching, HashSet::new());
    }
    let forwards = |values: &[Value]| {
        values
            .iter()
            .any(|value| matches!(value, Value::Register(_)))
    };
    // bounded by the function count: a round either adds one of a finite set or stops
    for _ in 0..=module.all_functions().count() {
        let by_bare_name = bare_method_names(module, &reaching);
        let joining: Vec<String> = module
            .all_functions()
            .filter(|function| !reaching.contains(&function.qualified_name()))
            .filter(|function| {
                let named = named_receivers.in_function(function);
                function
                    .blocks
                    .iter()
                    .flat_map(|block| &block.ops)
                    .any(|op| match op {
                        Op::CallNative {
                            owner,
                            callee,
                            args,
                            ..
                        } => {
                            reaching.contains(&qualify(owner.as_deref(), callee)) && forwards(args)
                        }
                        // a decorated definition is called through the module namespace
                        // even though this unit owns it
                        Op::CallPython { callee, args, .. } => {
                            reaching.contains(callee) && forwards(args)
                        }
                        Op::CallMethod {
                            receiver,
                            name,
                            args,
                            ..
                        } => {
                            named_receivers.reaches(
                                &named,
                                receiver,
                                name,
                                &reaching,
                                &by_bare_name,
                            ) && (matches!(receiver, Value::Register(_)) || forwards(args))
                        }
                        _ => false,
                    })
            })
            .map(Function::qualified_name)
            .collect();
        if joining.is_empty() {
            break;
        }
        reaching.extend(joining);
    }
    let by_bare_name = bare_method_names(module, &reaching);
    (reaching, by_bare_name)
}

/// the bare names of the methods in `reaching`, which is all a call through the object
/// protocol writes down
fn bare_method_names(module: &ModuleIr, reaching: &HashSet<String>) -> HashSet<String> {
    module
        .all_functions()
        .filter(|function| {
            function.owner.is_some() && reaching.contains(&function.qualified_name())
        })
        .map(|function| function.name.clone())
        .collect()
}

/// how a call written `receiver.name(...)` is matched against a set of functions
///
/// a receiver that names a class this module writes settles which method the call means:
/// `Base.__init__(self)` is `Base`'s constructor, or the nearest one above it that writes
/// one. that distinction is what keeps the match from being a name alone — one weakly
/// referencing `__init__` in the module would otherwise be matched in every other class's,
/// and `logging.Logger` would decline over `logging.Handler`'s.
///
/// anything else reaches a method through the object protocol, which names no target, so
/// the bare name is all there is to match on
struct NamedReceivers<'a> {
    /// the classes this module still means to emit
    classes: &'a HashSet<String>,
    /// every class the module writes and the names its header extends
    extends: &'a [(String, Vec<String>)],
    disturbed: &'a Disturbed,
}

impl NamedReceivers<'_> {
    /// which class each register in `function` holds the type object of, where the frame
    /// read one by name
    ///
    /// a name the module body rebinds stands for whatever the rebind left there rather
    /// than for the class, so it is left out and the bare-name match answers instead
    fn in_function<'f>(&self, function: &'f Function) -> HashMap<RegisterId, &'f str> {
        function
            .blocks
            .iter()
            .flat_map(|block| &block.ops)
            .filter_map(|op| match op {
                Op::LoadClass { dest, class } => Some((*dest, class.as_str())),
                Op::LoadGlobal { dest, name }
                    if self.classes.contains(name.as_str())
                        && !self.disturbed.rebound.contains(name) =>
                {
                    Some((*dest, name.as_str()))
                }
                _ => None,
            })
            .collect()
    }

    /// whether `receiver.name(...)` may reach one of `reaching`
    fn reaches(
        &self,
        named: &HashMap<RegisterId, &str>,
        receiver: &Value,
        name: &str,
        reaching: &HashSet<String>,
        by_bare_name: &HashSet<String>,
    ) -> bool {
        match receiver {
            Value::Register(id) if let Some(class) = named.get(id) => self
                .ancestry(class)
                .iter()
                .any(|owner| reaching.contains(&qualify(Some(owner), name))),
            _ => by_bare_name.contains(name),
        }
    }

    /// `class` and every class it stands on, through the header names the module wrote
    fn ancestry(&self, class: &str) -> Vec<String> {
        let mut seen = vec![class.to_string()];
        let mut index = 0;
        // `seen` only ever takes a name it does not already hold, and the names come from
        // a finite table, so a base cycle stops rather than spinning
        while index < seen.len() {
            let current = seen[index].clone();
            index += 1;
            for base in self
                .extends
                .iter()
                .filter(|(name, _)| *name == current)
                .flat_map(|(_, bases)| bases)
            {
                if !seen.contains(base) {
                    seen.push(base.clone());
                }
            }
        }
        seen
    }
}

/// what an instance of a class [`ModuleIr::keeps_weak_references`] turns away is missing
const WEAKLESS: &str = "whose emitted type keeps no weak-reference list: its layout is taken from a base outside the module";

/// why a frame that hands an instance of ours to `target` cannot be built
fn weakly_referenced(target: &str) -> String {
    format!(
        "`{target}` takes a weak reference of what it is handed, and it is handed an instance {WEAKLESS}"
    )
}

/// every register in `function` that can be holding an instance of a class this module
/// lays out
///
/// a register's own representation says so wherever the lowering kept one. `Box` is
/// where it stops saying so: widening an instance to `object` to hand it to a function
/// that takes no annotation leaves a register typed `object` holding the very same
/// instance, and that widening stands between `Handler.__init__`'s receiver and the
/// `_addHandlerRef(self)` that would raise over it. so the two ops that only move a
/// value along carry the answer with them
fn instance_registers(function: &Function, weakless: &HashSet<String>) -> HashSet<RegisterId> {
    let mut ours: HashSet<RegisterId> = function
        .registers
        .iter()
        .enumerate()
        .filter(|(_, register)| {
            register
                .ty
                .instance_classes()
                .into_iter()
                .any(|class| weakless.contains(class))
        })
        .map(|(index, _)| RegisterId(index))
        .collect();
    // a move may stand anywhere among the blocks, including before the one that wrote
    // its source, so this runs until it settles. a round can only add registers and
    // there are no more than the function declares, so it settles
    for _ in 0..=function.registers.len() {
        let mut grew = false;
        for op in function.blocks.iter().flat_map(|block| &block.ops) {
            let (dest, src) = match op {
                Op::Box { dest, src } | Op::Assign { dest, src } => (*dest, src),
                _ => continue,
            };
            if matches!(src, Value::Register(id) if ours.contains(id)) && ours.insert(dest) {
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    ours
}

/// every class an emitted one keeps storage inside an instance of
///
/// a class's struct begins with the fields of every class this module writes above it, so
/// where any of those stops being a layout of ours the storage stops being *inside* the
/// instance and starts sitting past one. these are the classes that cannot be moved
fn storage_anchors(module: &ModuleIr) -> HashSet<String> {
    let mut anchors = HashSet::new();
    for class in &module.classes {
        if class.fields.is_empty() {
            continue;
        }
        let mut current = class;
        // bounded by the class count: a base chain cannot visit one twice without being a
        // cycle, and a cycle would otherwise spin here rather than settle
        for _ in 0..=module.classes.len() {
            let Some(base) = current.base.as_ref().and_then(ClassBase::in_module) else {
                break;
            };
            anchors.insert(base.to_string());
            match module.classes.iter().find(|other| other.name == base) {
                Some(next) => current = next,
                None => break,
            }
        }
    }
    anchors
}

/// what declined
/// the places in `function` a representation was available at but for the promotion
///
/// the parameters and the locals: those are where a buffer or a `double` would have
/// been chosen, and where the report can name something a user wrote
fn promoted_places(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    function: &ast::StmtFunctionDef,
    layouts: &Layouts,
) -> Vec<by_ir::function::PromotedPlace> {
    let mut places: Vec<by_ir::function::PromotedPlace> = Vec::new();
    let record = |places: &mut Vec<_>, place: String, ty| {
        if let Some(missed) = mapper::missed_representation(db, env, ty, layouts) {
            places.push(by_ir::function::PromotedPlace {
                function: function.name.to_string(),
                place,
                missed,
            });
        }
    };
    for parameter in function
        .parameters
        .posonlyargs
        .iter()
        .chain(function.parameters.args.iter())
        .chain(function.parameters.kwonlyargs.iter())
    {
        if let Some(ty) = parameter.parameter.inferred_type(model) {
            record(&mut places, parameter.parameter.name.to_string(), ty);
        }
    }
    for stmt in walk(&function.body) {
        let Stmt::Assign(node) = stmt else { continue };
        let [Expr::Name(name)] = node.targets.as_slice() else {
            continue;
        };
        if places.iter().any(|place| place.place == name.id.as_str()) {
            continue;
        }
        if let Some(ty) = name.inferred_type(model) {
            record(&mut places, name.id.to_string(), ty);
        }
    }
    places
}

fn gradual_signature_places(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    function: &ast::StmtFunctionDef,
) -> Vec<GradualUse> {
    // the same "proves nothing" test the mapper decides a representation with: a gradual
    // member answers for the whole type, and so does the gradual bound of the hole an
    // unannotated parameter opens
    let is_gradual =
        |ty: ty_python_semantic::types::Type<'_>| ty.is_dynamic() || ty.has_gradual_member(db, env);
    let mut places = Vec::new();
    for parameter in &function.parameters.args {
        if parameter
            .parameter
            .inferred_type(model)
            .is_some_and(is_gradual)
        {
            places.push(GradualUse {
                function: function.name.to_string(),
                place: parameter.parameter.name.to_string(),
            });
        }
    }
    // the return is gradual when any `return` produces a gradual value
    for stmt in walk(&function.body) {
        if let Stmt::Return(ret) = stmt
            && let Some(value) = &ret.value
            && value.inferred_type(model).is_some_and(is_gradual)
        {
            places.push(GradualUse {
                function: function.name.to_string(),
                place: "return".to_string(),
            });
            break;
        }
    }
    places
}

/// a class with a fixed instance layout
///
/// every attribute is declared in the class body with a type, and the generated
/// `__init__` writes all of them — which is what makes them *always defined*, so
/// no per-read check and no definedness bitfield.
///
/// returns the class *and* the closure environments its methods needed: an environment
/// is a sibling class, not something nested in the one whose method made it, so the
/// module has to collect both or the layout those methods reference is never emitted
fn lower_class<'a>(
    unit: Unit<'a>,
    class: &'a ast::StmtClassDef,
) -> Lowered<(by_ir::function::ClassIr, Vec<by_ir::function::ClassIr>)> {
    surface::gate_class(unit.language.source_type(), class)?;
    let Unit {
        env,
        db,
        model,
        facts,
        layouts,
        ..
    } = unit;
    let suite = facts.suite;
    // every frame written inside this body mangles a private name against this class,
    // including one nested inside a method
    let unit = Unit {
        owner: Some(&class.name),
        ..unit
    };
    // `data class` reaches the AST as a marker decorator, and it is the only
    // class form with a field-initializing constructor — which is exactly what a
    // fixed layout needs. a plain class with bare annotations has no constructor
    // in the interpreted build either, so compiling one would invent behaviour
    // `class_fields` below asks what the decorators cost, so only whether there are any
    // matters here
    let (is_data, applied) = class_modifiers(db, model, class)?;
    let base = base_class(db, env, model, suite, class, layouts)?;

    let fields = class_fields(db, env, model, class, layouts, *facts)?;
    // a class that adds no storage of its own keeps its base's fields in the base's layout
    let inherited = base
        .as_ref()
        .and_then(ClassBase::in_module)
        .and_then(|base| layouts.get(base))
        .map(Vec::as_slice)
        .unwrap_or_default();
    no_field_shadows_a_method(db, env, model, suite, class, layouts, &fields, inherited)?;
    // the `@property` groups, worked out before any method is lowered: the two halves of
    // a pair are both written `def value`, so a pass that took them one at a time would
    // see a name defined twice rather than the single attribute python builds out of them.
    //
    // a group of one is taken wherever the class writes no class keyword. which
    // construction module init reaches for is a runtime answer — a base resolves to
    // whatever the name meant, and a spec can only be built where every base's metaclass
    // is `type` — so the two answers are settled there rather than here:
    // `By_PublishProperty` publishes the compiled halves over a type a spec produced, and
    // leaves the interpreted `property` standing where the metaclass was handed it.
    //
    // a class keyword is the one shape that stays out, and not because publishing it would
    // be wrong. a keyword rules the spec out, so such a class is always built by calling
    // its metaclass and its property always ends up the interpreted one — while a keyword
    // written with no base leaves the class out of `mutable`, which is what licenses a
    // compiled read to call the half outright. the two together are one attribute answering
    // two ways, so the group is left where it stands instead
    let lone_groups = if class_keywords(class)?.is_empty() {
        LoneGroups::Taken
    } else {
        LoneGroups::LeftAlone
    };
    let properties = property_groups(db, model, class, lone_groups)?;
    let immutable = class.decorator_list.iter().any(|decorator| {
        matches!(&decorator.expression, Expr::Name(name) if name.id.as_str() == "frozen_data_class")
    });
    // a `frozen data class` publishes no setter at all, the way `@dataclass(frozen=True)`
    // has none — so a property that writes would be the one way an attribute of one could
    // still change
    if immutable
        && properties
            .iter()
            .any(|group| group.setter.is_some() || group.deleter.is_some())
    {
        return Err(Decline::new(
            "a property that writes stands in a frozen class, which publishes no setters",
        ));
    }
    let mut lowered = Vec::new();
    let mut environments = Vec::new();
    let mut constants = Vec::new();
    let mut slot_aliases = Vec::new();
    let mut published = Vec::new();
    let mut rebound_dunders = Vec::new();
    for group in &properties {
        let mut published_group = by_ir::function::PropertyIr {
            name: mangled(Some(&class.name), group.name),
            getter: None,
            setter: None,
            deleter: None,
        };
        for (half, accessor) in group.halves() {
            let (method, produced) = lower_accessor(unit, accessor, &class.name, half)?;
            *match half {
                Half::Get => &mut published_group.getter,
                Half::Set => &mut published_group.setter,
                Half::Delete => &mut published_group.deleter,
            } = Some(method.name.clone());
            lowered.push(method);
            environments.extend(produced);
        }
        published.push(published_group);
    }
    // an accessor block's storage is written down in the class body, but the twin binds
    // nothing under that name — its initialiser went into `__init__`. so it is not a
    // class-level constant to copy across, and the layout has taken it as a field with a
    // constructor default instead
    let storage = accessor_storage_defaults(db, model, class);
    let is_storage = |target: &Expr| {
        matches!(target, Expr::Name(name)
            if storage.iter().any(|(declared, _)| std::ptr::eq(*declared, name)))
    };
    for statement in &class.body {
        match statement {
            // an annotation is not a binding, but an annotated *assignment* is the
            // same one a plain assignment makes — the annotation only adds an entry
            // to `__annotations__`, and the value lands in the class dict either way.
            // in a `data class` the annotations are the fields instead, and the
            // layout has taken them already
            Stmt::AnnAssign(node)
                if !is_data && node.value.is_some() && !is_storage(node.target.as_ref()) =>
            {
                match (node.target.as_ref(), node.value.as_deref()) {
                    (Expr::Name(name), Some(value)) => {
                        slot_aliases.extend(assigned_slot(name.id.as_str(), value)?);
                        constants.push(mangled(Some(&class.name), name.id.as_str()));
                    }
                    _ => return Err(Decline::new("only a plain class-level name is lowered yet")),
                }
            }
            Stmt::AnnAssign(_) => {}
            // a property's halves were lowered above, as the one attribute they are
            Stmt::FunctionDef(method)
                if properties
                    .iter()
                    .any(|group| group.halves().any(|(_, half)| std::ptr::eq(half, method))) => {}
            Stmt::FunctionDef(method) => {
                // a `data class` has its `__init__` generated from the fields, so a
                // hand-written one would disagree with it. a plain class *is* its
                // `__init__`, and every other dunder fills a type slot the method
                // table does not reach
                let own_init = !is_data && method.name.as_str() == "__init__";
                let slotted = has_a_slot_adapter(method.name.as_str());
                if method.name.as_str() == "__getattr__" {
                    getattr_hook_stands_alone(base.as_ref())?;
                }
                if method.name.as_str() == "__new__" {
                    new_slot_is_adaptable(db, env, model, suite, base.as_ref(), layouts)?;
                }
                if method.name.starts_with("__")
                    && !own_init
                    && !slotted
                    && fills_a_type_slot(method.name.as_str())
                {
                    return Err(Decline::new(format!(
                        "`{}` fills a type slot with no adapter yet",
                        method.name
                    )));
                }
                // every decorator is resolved out of the module namespace at init, so
                // one rooted at a name the *class body* bound is looked up somewhere it
                // does not exist. `@fieldnames.setter` is the shape this turns down, and
                // it turns down the whole class: two `def`s of one name would otherwise
                // become two entries in one method table
                if let Some(rooted) = method.decorator_list.iter().find_map(|decorator| {
                    let path = function_modifier(db, model, decorator).ok()?;
                    let (Modifier::Apply(path) | Modifier::Written(path)) = path else {
                        return None;
                    };
                    class_body_binds(&class.body, path.root()).then(|| path.root().to_string())
                }) {
                    return Err(Decline::new(format!(
                        "`{rooted}` is bound by the class body, and a decorator is resolved out of the module namespace at init"
                    )));
                }
                defined_once(&class.body, method)?;
                let rebound = !bound_only_by(&class.body, method);
                if rebound && method.name.starts_with("__") && method.name.ends_with("__") {
                    rebound_dunders.push(method.name.as_str());
                }
                let (mut method, produced) = lower_method(unit, method, &class.name)?;
                if rebound {
                    for decorator in &mut method.decorators {
                        let Decorator::Path { marks_only, .. } = decorator;
                        *marks_only = false;
                    }
                    // the class holds what the last binding left, and that is taken off
                    // the body as a constant is — which also covers a binding above the
                    // `def`, and a `:=`, neither of which is otherwise one
                    if !constants.contains(&method.name) {
                        constants.push(method.name.clone());
                    }
                }
                if method.name == "__new__" {
                    new_answers_its_own_class(&method, &class.name)?;
                }
                lowered.push(method);
                environments.extend(produced);
            }
            // a class-level constant: whatever it is, the interpreted definition
            // evaluated it already and module init copies it across
            Stmt::Assign(assign) => {
                for target in &assign.targets {
                    if is_storage(target) {
                        continue;
                    }
                    match target {
                        // a dunder that fills a type slot needs one emitted alongside the
                        // copy. the copy writes into `tp_dict`, and a name there does not
                        // fill a slot — so `__repr__ = _repr` on its own leaves `repr(x)`
                        // going to the slot python inherited while `x.__repr__()` answers
                        // the assignment, which is two answers where the interpreted class
                        // has one.
                        //
                        // `a = b = value` writes the one value under both names, so each
                        // is asked the same question the single-target form asks
                        Expr::Name(name) => {
                            slot_aliases.extend(assigned_slot(name.id.as_str(), &assign.value)?);
                            constants.push(mangled(Some(&class.name), name.id.as_str()));
                        }
                        // `dispatch[PROTO[0]] = load_proto` binds no name in the class
                        // namespace — it writes into an object the body already built. the
                        // interpreted definition made that write before module init reads
                        // the body dict, so the object copied across is already finished
                        Expr::Subscript(_) => {}
                        _ => {
                            return Err(Decline::new(
                                "only a plain class-level name is lowered yet",
                            ));
                        }
                    }
                }
            }
            // python runs a class body as an ordinary block, so a conditional or a loop
            // in one is an ordinary statement and what it binds lands in the class
            // namespace like anything else:
            //
            //     class _Pickler:
            //         if _HAVE_PICKLE_BUFFER:
            //             def save_picklebuffer(self, obj): ...
            //
            // nothing here evaluates the condition. the interpreted definition ran the
            // block already — once, where python runs it, with whatever the condition
            // read and whatever it did on the way — and the namespace it left is the
            // answer. so every name the block *could* bind becomes a class-level
            // constant, taken off that namespace by the copy every other constant takes.
            // where the condition was false the body never wrote the name, nothing is
            // copied, and the emitted class has no such attribute either — which is what
            // `hasattr` has to say about it
            Stmt::If(_) | Stmt::For(_) | Stmt::While(_) => {
                let mut names = Vec::new();
                nested_bindings(std::slice::from_ref(statement), &mut names)?;
                for name in names {
                    nested_binding_stands_alone(&class.body, name, BOUND_BY_A_BLOCK)?;
                    let name = mangled(Some(&class.name), name);
                    if !constants.contains(&name) {
                        constants.push(name);
                    }
                }
            }
            // a `class` in a class body is a binding like any other statement's, and the
            // interpreted definition made it already — with the bases read, the decorators
            // applied and the inner body run, all where python runs them:
            //
            //     class IMAP4:
            //         class error(Exception): pass
            //
            // so the class object the body left behind is copied across the way every
            // class-level constant is, and `IMAP4.error` is the very object python built.
            // the inner class keeps its interpreted definition, which is what makes this
            // sound rather than clever: it can still be subclassed, still answers
            // `__qualname__` with `IMAP4.error`, and is identical to what every reference
            // taken before the copy already names. what this buys is the *outer* class —
            // `IMAP4` has 79 methods behind this one statement
            Stmt::ClassDef(nested) => {
                nested_binding_stands_alone(&class.body, &nested.name, WRITTEN_AS_A_CLASS)?;
                nested_class_names_its_bases(nested)?;
                let name = mangled(Some(&class.name), &nested.name);
                if !constants.contains(&name) {
                    constants.push(name);
                }
            }
            Stmt::Pass(_) => {}
            // a docstring
            Stmt::Expr(node) if matches!(node.value.as_ref(), Expr::StringLiteral(_)) => {}
            _ => return Err(Decline::new("only fields and methods are lowered yet")),
        }
    }
    // a `:=` binds a class-level name as an assignment does, and the value is taken off
    // the body the same way
    for name in walrus_bindings(&class.body) {
        if name.starts_with("__") && name.ends_with("__") {
            return Err(Decline::new(format!(
                "`{name}` is bound by `:=` in the class body, and a dunder is settled before one runs"
            )));
        }
        let name = mangled(Some(&class.name), name);
        if !constants.contains(&name) {
            constants.push(name);
        }
    }

    // the two questions a metaclass construction raises are asked while the layouts
    // settle, in `metaclass_carries_the_body`, so that a class they turn down leaves the
    // layout set rather than sitting in it as a base nothing emits
    let keywords = class_keywords(class)?;
    // a constant is copied into the type's dict, and a field's descriptor is already
    // sitting there under its own name — so a name that is both would answer with the
    // class-level value for an instance that has one of its own.
    //
    // where the value is plainly not a descriptor the field carries it as its own
    // fallback instead, and the one descriptor published under the name answers both
    // questions. every other value is turned down here: a `property` assigned beside a
    // `self.x = ...` is not a field at all
    if let Some(clash) = constants.iter().find(|name| {
        fields
            .iter()
            .any(|field| field.name == **name && field.defaulted_by.is_none())
    }) {
        return Err(Decline::new(format!(
            "`{clash}` is both a class-level constant and a field"
        )));
    }
    // the same question the `def` above asks, for a body that assigned the hook instead
    if slot_aliases.iter().any(|alias| alias.name == "__getattr__") {
        getattr_hook_stands_alone(base.as_ref())?;
    }
    // a slot has one filler. a name written both ways would put the assignment's value
    // over the method's descriptor in the type's dict while the slot still called the
    // method, which is the two answers this whole path exists to prevent
    if let Some(clash) = slot_aliases
        .iter()
        .find(|alias| lowered.iter().any(|method| method.name == alias.name))
    {
        return Err(Decline::new(format!(
            "`{}` is both defined and assigned, and its type slot has room for one",
            clash.name
        )));
    }
    // and whatever else binds a dunder's name again, since its type slot is filled from
    // the `def` whatever the body left under the name
    if let Some(name) = rebound_dunders.first() {
        return Err(Decline::new(format!(
            "`{name}` is bound again by the class body, and a dunder is settled from its `def`"
        )));
    }
    // a property is written into the type's dict under its name, and a field's descriptor
    // is already sitting under its own name there — the same collision a class-level
    // constant has with one, and the same answer
    if let Some(clash) = published.iter().find(|property| {
        fields.iter().any(|field| field.name == property.name)
            || constants.contains(&property.name)
            || slot_aliases.iter().any(|alias| alias.name == property.name)
    }) {
        return Err(Decline::new(format!(
            "`{}` is both a property and a name the class body binds directly",
            clash.name
        )));
    }
    let slots = class_slots(class, &fields, inherited)?;
    // module init reads every name the header names out of the namespace the interpreted
    // module bound, which holds a `private` symbol under the name its transpile chose. a
    // decorator this compiler names for a modifier is not one the source wrote, and is
    // looked up as named
    let private = unit.private;
    let base = base.map(|base| match base {
        ClassBase::External(paths) => {
            ClassBase::External(paths.iter().map(|path| private.bound_path(path)).collect())
        }
        in_module @ ClassBase::InModule(_) => in_module,
    });
    let keywords = keywords
        .into_iter()
        .map(|keyword| ClassKeyword {
            value: match keyword.value {
                KeywordValue::Path(path) => KeywordValue::Path(private.bound_path(&path)),
                value => value,
            },
            ..keyword
        })
        .collect();
    let class_decorators = applied
        .into_iter()
        .map(|(decorator, written)| {
            if written {
                private.bound_decorator(decorator)
            } else {
                decorator
            }
        })
        .collect();
    Ok((
        by_ir::function::ClassIr {
            resume: None,
            exported: true,
            name: class.name.to_string(),
            immutable,
            environment: false,
            mutable: unit.mutable.contains(class.name.as_str()),
            unchecked_licences: unit.sealed.contains(class.name.as_str()),
            base,
            // neither written nor generated: a `data class` always gets one, a written
            // `__init__` is a method of its own, and an accessor block's storage is
            // written by a constructor the twin has too — the transpiler injected it
            inherited_init: !is_data
                && storage.is_empty()
                && !class.body.iter().any(|statement| {
                    matches!(statement, Stmt::FunctionDef(method) if method.name.as_str() == "__init__")
                }),
            fields_are_parameters: is_data,
            dataclass: is_data,
            fields,
            decorators: class_decorators,
            generic: class.type_params.is_some(),
            slots,
            constants,
            slot_aliases,
            methods: lowered,
            properties: published,
            keywords,
        },
        environments,
    ))
}

/// `__getattr__` stands *behind* the ordinary lookup rather than replacing it
///
/// the hook runs the ordinary lookup first and falls back to the method only where that
/// raised. what the ordinary one is, is the base's answer — so this is lowered where the
/// base is `object`, whose answer is the generic lookup the adapter runs
fn getattr_hook_stands_alone(base: Option<&ClassBase>) -> Lowered<()> {
    if base.is_some() {
        return Err(Decline::new(
            "`__getattr__` falls back from the lookup a base may have replaced, and this class extends one",
        ));
    }
    Ok(())
}

/// whether the class body writes a `def __new__`
fn writes_new(class: &ast::StmtClassDef) -> bool {
    class.body.iter().any(
        |member| matches!(member, Stmt::FunctionDef(method) if method.name.as_str() == "__new__"),
    )
}

/// whether the emitter can publish this class's written `__new__`
///
/// the method itself needs nothing special: it is bound onto the finished type as the
/// static method python makes of it, and python's own construction runs it and decides
/// from what it answers whether `__init__` runs at all. that is what makes an interning
/// `__new__`, one answering with a different class, and one answering a cached object all
/// come out right without the emitter knowing which it is looking at.
///
/// what it needs is for the class to allocate its own instances. a class standing on a
/// base outside this module has no layout of its own — `str`, `tuple` and `int` each
/// allocate an instance whose size only that base knows — and the written `__new__` reaches
/// that by calling the base's, through a subclass check that reads the emitted type as the
/// allocator it is not
fn new_slot_is_adaptable(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
    base: Option<&ClassBase>,
    layouts: &Layouts,
) -> Lowered<()> {
    let outside = match base {
        None => false,
        Some(ClassBase::External(_)) => true,
        Some(ClassBase::InModule(name)) => {
            laid_out_from_outside(db, env, model, suite, layouts, name)
        }
    };
    if outside {
        return Err(Decline::new(
            "a `__new__` allocates, and this class takes its instance layout from a base outside this module — only that base knows how big one is",
        ));
    }
    Ok(())
}

/// whether a written `__new__` is one whose answer a construction can be compiled against
///
/// python lets `__new__` answer with anything, and the checker does not follow it: every
/// `C(...)` in this module is compiled believing the answer is a `C`. so a `__new__` whose
/// answer is *known* to be some other class of this module's would hand every construction
/// an object of a shape it was compiled not to expect, and the boundary check that catches
/// that raises where the interpreted class simply hands the object over.
///
/// an answer nothing is known about is a different case and stays: it is the ordinary
/// gradual one, and the same boundary check stands behind it
fn new_answers_its_own_class(new: &Function, class: &str) -> Lowered<()> {
    if let RType::Instance {
        class: answered, ..
    } = &new.ret
        && answered != class
    {
        return Err(Decline::new(format!(
            "`__new__` answers a `{answered}`, and a construction of `{class}` is compiled against the `{class}` the checker reports"
        )));
    }
    Ok(())
}

/// the type slot a class-level assignment to `name` has to fill, where it fills one
///
/// python reads `tp_repr` for `repr(x)` and never consults the name, so a class writing
/// `__repr__ = _repr` would otherwise answer twice: the inherited slot for `repr(x)` and
/// the assignment for `x.__repr__()`. `optparse.Option` and `http.cookies.BaseCookie` are
/// the shape, and both were silently answering `object.__repr__`. the emitter fills the
/// slot from the assigned value where it has an adapter, and this declines where it does
/// not — the same question [`has_a_slot_adapter`] settles for a `def`
fn assigned_slot(name: &str, value: &Expr) -> Lowered<Option<SlotAlias>> {
    if !fills_a_type_slot(name) {
        return Ok(None);
    }
    // `__hash__ = None` names nothing to call: it is how python says an instance cannot
    // be hashed at all, and `tp_hash` has a standing value for exactly that. no other
    // slot does, so `None` anywhere else is turning an operation off in a way the
    // emitter cannot reproduce
    if value.is_none_literal_expr() {
        if name == "__hash__" {
            return Ok(Some(SlotAlias {
                name: name.to_string(),
                unsupported: true,
            }));
        }
        return Err(Decline::new(format!(
            "`{name} = None` turns a type slot off, and only `__hash__` has a standing value for that"
        )));
    }
    // a `def __new__` is reached through the slot alone, so the emitter never has to say
    // what its own name is bound to. an *assignment* is the other way round: python wraps
    // whatever was assigned in a `staticmethod` and the class dict keeps it, so the name
    // and the slot have to agree — and the cell a slot alias reads is filled from a dict
    // entry `PyType_Ready` has already replaced with the wrapper around `tp_new`
    if name == "__new__" {
        return Err(Decline::new(
            "`__new__ = ...` binds the name python fills from `tp_new`, so the assignment and the slot would answer differently",
        ));
    }
    if !has_a_slot_adapter(name) {
        return Err(Decline::new(format!(
            "`{name}` fills a type slot with no adapter yet"
        )));
    }
    Ok(Some(SlotAlias {
        name: name.to_string(),
        unsupported: false,
    }))
}

/// the parameter a call leaves in slot zero, which for a method is the receiver
///
/// a `/` makes the receiver positional-only along with everything before it, and
/// python keeps those in a list of their own — so the first *ordinary* parameter is
/// not slot zero, it is whatever the marker was written after
fn slot_zero(parameters: &ast::Parameters) -> Option<&ast::ParameterWithDefault> {
    parameters
        .posonlyargs
        .first()
        .or_else(|| parameters.args.first())
}

/// the instance methods of a class, each with the name it calls its receiver
///
/// `staticmethod` and `classmethod` are left out because slot zero is not an instance
/// for either, and so are the methods python makes class methods however they are
/// written: a `classmethod` writing `cls.x` is giving the *class* an attribute, and
/// recording that as a field would give every instance storage the source never asked
/// for. only a bare name says which convention, exactly as [`method_binding`] reads it —
/// `abc.abstractmethod` is not one however its last segment reads
fn instance_methods(class: &ast::StmtClassDef) -> Vec<(&ast::StmtFunctionDef, &str)> {
    class
        .body
        .iter()
        .filter_map(|statement| {
            let Stmt::FunctionDef(method) = statement else {
                return None;
            };
            let convention = method.decorator_list.iter().any(|decorator| {
                matches!(&decorator.expression, Expr::Name(name)
                    if matches!(name.id.as_str(), "staticmethod" | "classmethod"))
            });
            if convention || python_makes_a_class_method(&method.name) {
                return None;
            }
            Some((
                method,
                slot_zero(&method.parameters)?.parameter.name.as_str(),
            ))
        })
        .collect()
}

/// the attributes of `receiver` one assignment *target* writes, with the sub-expression
/// each is written through
///
/// a target is a tree rather than a name: `self.a, (self.b, *self.rest) = xs` writes
/// three attributes, and every one of them has to reach the layout. an attribute the
/// layout never hears about is not simply missed — the write falls through to the dynamic
/// form, and an emitted instance has no `__dict__` for that to land in, so it raises where
/// the interpreted class stored a value
fn target_attributes<'a>(
    target: &'a Expr,
    receiver: &str,
    owner: Option<&str>,
) -> Lowered<Vec<(String, &'a Expr)>> {
    match target {
        // `self.a[i] = v` and `self.a.b = v` write through the attribute rather than to
        // it, so the layout hears nothing new — but the read they begin with does have to
        // find it, which is the same field the assignment that put it there declared
        Expr::Name(_) | Expr::Subscript(_) => Ok(Vec::new()),
        Expr::Attribute(_) => match attribute_of(target, receiver, owner) {
            Some(name) => Ok(vec![(name, target)]),
            None => Ok(Vec::new()),
        },
        Expr::Starred(starred) => target_attributes(&starred.value, receiver, owner),
        Expr::Tuple(ast::ExprTuple { elts, .. }) | Expr::List(ast::ExprList { elts, .. }) => {
            let mut out = Vec::new();
            for element in elts {
                out.extend(target_attributes(element, receiver, owner)?);
            }
            Ok(out)
        }
        // python has no other target form, so nothing reaches here — and a form that
        // did would be one the layout had not been shown, which is the shape of the
        // bug this whole walk exists to rule out
        other => Err(Decline::new(format!(
            "{other:?} is not an assignment target the layout can read"
        ))),
    }
}

/// the attributes of `receiver` one *statement* writes
///
/// every statement that binds a name binds an attribute the same way, so all six forms
/// are asked here rather than only the two an assignment uses. `for self.item in xs` and
/// `with open(p) as self.file` each give the instance an attribute exactly as
/// `self.item = x` does, and each was silently invisible to the layout
///
/// this does not descend into a nested body of its own: the caller walks those, and
/// which of them are *definite* is a separate question — see [`completing_assignments`]
fn receiver_writes<'a>(
    statement: &'a Stmt,
    receiver: &str,
    owner: Option<&str>,
) -> Lowered<Vec<(String, &'a Expr)>> {
    let mut out = Vec::new();
    match statement {
        // a chained assignment binds every target to the one value
        Stmt::Assign(node) => {
            for target in &node.targets {
                out.extend(target_attributes(target, receiver, owner)?);
            }
        }
        // an annotation with no value declares rather than assigns
        Stmt::AnnAssign(node) if node.value.is_some() => {
            out.extend(target_attributes(&node.target, receiver, owner)?);
        }
        // an augmented assignment reads the attribute and writes it back, so the
        // layout has to hold it for either half to work
        Stmt::AugAssign(node) => out.extend(target_attributes(&node.target, receiver, owner)?),
        Stmt::For(node) => out.extend(target_attributes(&node.target, receiver, owner)?),
        Stmt::With(node) => {
            for item in &node.items {
                if let Some(bound) = &item.optional_vars {
                    out.extend(target_attributes(bound, receiver, owner)?);
                }
            }
        }
        _ => {}
    }
    // an emitted instance *is* its layout: `__dict__` is not a field it could be given,
    // because the namespace it stands for is the thing an emitted class does not have.
    // `__weakref__` is the same answer — a type spec adds neither, which is what
    // `slot_fields` already tells a `__slots__` that asks for one
    if let Some((name, _)) = out
        .iter()
        .find(|(name, _)| matches!(name.as_str(), "__dict__" | "__weakref__"))
    {
        return Err(Decline::new(format!(
            "`{name}` is written on the receiver, and an emitted instance is its layout with nothing behind it"
        )));
    }
    Ok(out)
}

/// every statement a body contains, however deeply — the bodies of nested `def`s and
/// `class`es included
///
/// [`walk`] deliberately stops at a nested definition, because what a nested frame
/// binds is not what this one binds. a question about the *values* a
/// frame reaches has no such boundary: a closure reads the enclosing frame's names, so a
/// write it makes is a write this frame's receiver sees
fn every_statement(body: &[Stmt]) -> Vec<&Stmt> {
    struct Collect<'a>(Vec<&'a Stmt>);
    impl<'a> ruff_python_ast::visitor::Visitor<'a> for Collect<'a> {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            self.0.push(stmt);
            ruff_python_ast::visitor::walk_stmt(self, stmt);
        }
    }
    let mut collect = Collect(Vec::new());
    for stmt in body {
        ruff_python_ast::visitor::Visitor::visit_stmt(&mut collect, stmt);
    }
    collect.0
}

/// a `classmethod` that binds an attribute on the class it is handed
///
/// slot zero of a `classmethod` holds the emitted *type*, and an emitted type is sealed:
/// immutable to `setattr`, so `cls.x = 1` raises `TypeError: cannot set attribute of
/// immutable type` where python binds a class attribute. unsealing it is not the answer —
/// a write into `tp_dict` would replace the descriptor a field publishes there, and every
/// instance would read the class's value instead of its own.
///
/// so the class declines, and declining is enough: a method's decline takes its class
/// with it, and the interpreted class python is then left with takes the write exactly as
/// the source meant it.
///
/// a function nested inside the method counts, because it captures the same class
/// object — so the walk reaches every body, not only this one. a nested `def` that binds
/// the name itself is a name of its own and not the class at all, but declining it too
/// costs a class python could have had rather than giving one an answer it never gives
fn class_object_is_not_written(
    function: &ast::StmtFunctionDef,
    owner: Option<&str>,
) -> Lowered<()> {
    let Some(parameter) = slot_zero(&function.parameters) else {
        return Ok(());
    };
    let receiver = parameter.parameter.name.as_str();
    let refuse = |name: &str| {
        Err(Decline::new(format!(
            "`{receiver}.{name}` binds an attribute on the class, and the type this \
             module emits for it is sealed"
        )))
    };
    for statement in every_statement(&function.body) {
        if let Some((name, _)) = receiver_writes(statement, receiver, owner)?.first() {
            return refuse(name);
        }
        // `del cls.x` reaches the same sealed type, and unbinds a class attribute where
        // python unbinds one
        if let Stmt::Delete(node) = statement {
            for target in &node.targets {
                if let Expr::Attribute(attribute) = target
                    && matches!(attribute.value.as_ref(), Expr::Name(name) if name.id == *receiver)
                {
                    return refuse(&attribute.attr);
                }
            }
        }
    }
    Ok(())
}

/// as [`receiver_writes`], keeping only the writes that are *certain* to have happened
/// once the statement is past
///
/// a `for` target is bound once per iteration, so an empty iterable binds it never. that
/// leaves the loop saying only that the attribute exists somewhere in the class, which is
/// the optional field with a presence byte beside it that the width pass gives it. every
/// other form here runs exactly once — a `with` binds what `__enter__` handed back before
/// its body starts, and the body of a `with` is not a body that may be skipped
fn certain_writes<'a>(
    statement: &'a Stmt,
    receiver: &str,
    owner: Option<&str>,
) -> Lowered<Vec<(String, &'a Expr)>> {
    if matches!(statement, Stmt::For(_)) {
        return Ok(Vec::new());
    }
    receiver_writes(statement, receiver, owner)
}

/// whether an expression a class body binds a name to is one python could not have
/// turned into a descriptor
///
/// it decides whether a name the body binds *and* `__init__` assigns is a field with a
/// class-level fallback or something else entirely. the two are written the same way and
/// behave nothing alike: a `property` sitting in the class dict takes
/// `self.firstweekday = 0` into its own setter and the instance keeps nothing of its own,
/// where a plain value leaves the assignment to land on the instance and shadow it.
/// `calendar.Calendar` is written the first way and `xml.etree.ElementTree.Element` the
/// second.
///
/// telling them apart in general would mean knowing what an arbitrary expression
/// evaluates to. a literal is the case that needs no knowing: none of the types a literal
/// can produce carries `__get__` or `__set__`, whatever it was built out of
fn plainly_not_a_descriptor(value: &Expr) -> bool {
    match value {
        Expr::NoneLiteral(_)
        | Expr::BooleanLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::StringLiteral(_)
        | Expr::BytesLiteral(_)
        | Expr::FString(_)
        | Expr::EllipsisLiteral(_)
        // the brackets fix a display's own type whatever it holds — `x = []` is a list
        // and `x = (a, b)` a tuple, and neither answers `__get__`
        | Expr::List(_)
        | Expr::Set(_)
        | Expr::Dict(_)
        | Expr::Tuple(_) => true,
        // `-1` is one of these, and so is `not x`. what makes it safe is the operand
        // being a literal too: a `-` over anything else runs that object's `__neg__`,
        // which may answer whatever it likes
        Expr::UnaryOp(node) => plainly_not_a_descriptor(&node.operand),
        _ => false,
    }
}

/// the names a class body binds to a class-level value that a field of the same name
/// falls back to
///
/// a dunder is left out as a family. python reaches those through type slots and the type
/// machinery rather than as an instance attribute with a class-level fallback, and each
/// carries its own way of being taken out of the type's dict — a slot's filler is read
/// back out under its own name, so a descriptor there would be held as the filler. none of
/// them is a name a class keeps a fallback for, and the stdlib has no such pair at all, so
/// the whole shape stays where it was rather than each dunder being reasoned about
fn class_level_defaults(class: &ast::StmtClassDef, is_data: bool) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut take = |target: &Expr, value: &Expr| {
        let Expr::Name(name) = target else { return };
        if !plainly_not_a_descriptor(value) {
            return;
        }
        let name = mangled(Some(&class.name), name.id.as_str());
        if !(name.starts_with("__") && name.ends_with("__")) {
            names.insert(name);
        }
    };
    for statement in &class.body {
        match statement {
            Stmt::Assign(node) => {
                for target in &node.targets {
                    take(target, &node.value);
                }
            }
            // in a `data class` an annotated assignment declares the field and gives it
            // the constructor's default, which is a different thing entirely
            Stmt::AnnAssign(node) if !is_data => {
                if let Some(value) = node.value.as_deref() {
                    take(&node.target, value);
                }
            }
            _ => {}
        }
    }
    names
}

/// whether the attribute this write targets holds more than the write itself does
///
/// one assignment says what the attribute holds at that point, and nothing about what is
/// written into it afterwards. the *attribute's* type is the union over every assignment
/// the checker can see, and where it cannot see them all it says so: an implicit
/// attribute whose only assignment is `None` is a partial inference rather than a settled
/// answer, so ty gives it `None | Unknown` and the mapper turns anything gradual into the
/// widest representation.
///
/// ```python
/// class Node:
///     def __init__(self) -> None:
///         self.parent = None
///
///
/// def link(child: Node, parent: Node) -> None:
///     child.parent = parent
/// ```
///
/// sized for the write alone, `parent` is a zero-width slot that only ever holds `None`,
/// and the module's own write into it is refused — `link` cannot be lowered and the
/// interpreted `link` python is left with raises against the field's setter. so the
/// attribute's type is folded in beside the write's, and a slot has to hold both
fn attribute_outgrows(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    class: &ast::StmtClassDef,
    target: &Expr,
    written: &RType,
    layouts: &Layouts,
) -> bool {
    let Expr::Attribute(access) = target else {
        return false;
    };
    let Some(ty) = model.instance_attribute_type(class, access.attr.as_str()) else {
        // an attribute the lookup cannot find is one the write is the only word on,
        // which is what the write already said
        return false;
    };
    !map_type_with(db, env, ty, layouts).is_ok_and(|held| held == *written)
}

/// the fields of a plain class: the attributes its body gives the instance
///
/// a fixed layout needs every field to exist by the time anything can read one,
/// which for a plain class means `__init__` assigns it *unconditionally*. an
/// assignment inside a branch or a loop leaves the question open, so the field takes a
/// presence byte beside it rather than the class inventing an answer — python raises
/// `AttributeError` there, and a struct field has no other way to be absent.
///
/// every write reaches here, whatever statement made it, because the layout is the only
/// place an attribute can go: one it never heard about is lowered as the dynamic form and
/// lands nowhere at all
#[expect(
    clippy::too_many_arguments,
    reason = "one call site, and each set is a separate reason a write is not a field"
)]
fn init_fields(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    class: &ast::StmtClassDef,
    layouts: &Layouts,
    defaults: &HashSet<String>,
    shadowing: &HashSet<String>,
    mut fields: Vec<by_ir::function::FieldDecl>,
) -> Lowered<Vec<by_ir::function::FieldDecl>> {
    let methods = instance_methods(class);
    if class.body.iter().any(|statement| {
        matches!(statement, Stmt::FunctionDef(function)
            if function.name.as_str() == "__init__"
                && slot_zero(&function.parameters).is_none())
    }) {
        return Err(Decline::new("`__init__` takes no receiver"));
    }

    // `self.value = x` where the body binds `value` with `@property` is not a write to
    // the instance at all: it goes through the descriptor, which is what runs the
    // setter's body. a field of that name would sit beside the property, take the write
    // the descriptor was meant to have, and leave the setter never running —
    // `logging.Manager.__init__` writes `self.disable = 0` and that is where `_checkLevel`
    // would have been skipped
    let properties = property_names(db, model, class);

    // the representation a field needs has to cover *every* write to it, not only
    // the one in `__init__`: a method assigning a wider value would otherwise be
    // storing something the struct cannot hold
    let mut widths: Vec<(String, RType)> = Vec::new();
    for (method, receiver) in &methods {
        for statement in walk(&method.body) {
            for (name, target) in receiver_writes(statement, receiver, Some(&class.name))? {
                if properties.contains(&name) || shadowing.contains(&name) {
                    continue;
                }
                let ty = target
                    .inferred_type(model)
                    .ok_or_else(|| Decline::new("an attribute assignment has no inferred type"))?;
                let mut rtype = map_type_with(db, env, ty, layouts)?;
                if attribute_outgrows(db, env, model, class, target, &rtype, layouts) {
                    rtype = RType::OBJECT;
                }
                match widths.iter_mut().find(|(written, _)| *written == name) {
                    Some((_, existing)) => {
                        if *existing != rtype {
                            *existing = RType::OBJECT;
                        }
                    }
                    None => widths.push((name, rtype)),
                }
            }
        }
    }
    // a name the class body binds is another value the field has to be able to hold: a
    // method reading it on an instance with nothing of its own gets the class's value,
    // which is `xml.etree.ElementTree.Element` reading a `tag` of `None` where every
    // assignment writes a `str`. the class-level value is only ever held boxed — it is one
    // object the module keeps, shared by every instance reading through to it — so the
    // field it stands behind has to be able to hold a `PyObject *` too
    for (name, width) in &mut widths {
        if defaults.contains(name) {
            *width = RType::OBJECT;
        }
    }

    // a class with no `__init__` gives the instance nothing at construction, so every
    // attribute it has is one some later method wrote — which is the optional field the
    // last pass below declares. it is not the same as having no *layout*: a class of
    // methods has an empty one, which is as representable as any other
    let Some((init, receiver)) = methods
        .iter()
        .find(|(method, _)| method.name.as_str() == "__init__")
    else {
        for (name, ty) in &widths {
            if fields.iter().any(|field| field.name == *name) {
                continue;
            }
            fields.push(by_ir::function::FieldDecl {
                cell: false,
                name: name.clone(),
                ty: ty.clone(),
                default: None,
                optional: true,
                defaulted_by: None,
            });
        }
        return Ok(fields);
    };

    // an attribute every path through `__init__` assigns is as much a field as one
    // assigned at the top: the layout only needs to know it is always there
    let definite = definitely_assigned_attributes(&init.body, receiver, Some(&class.name));
    for statement in &init.body {
        for (name, _) in certain_writes(statement, receiver, Some(&class.name))? {
            if properties.contains(&name)
                || shadowing.contains(&name)
                || fields.iter().any(|field| field.name == name)
            {
                continue;
            }
            let ty = widths
                .iter()
                .find(|(written, _)| *written == name)
                .map(|(_, rtype)| rtype.clone())
                .ok_or_else(|| Decline::new("an attribute assignment has no representation"))?;
            fields.push(by_ir::function::FieldDecl {
                cell: false,
                name,
                ty,
                default: None,
                optional: false,
                defaulted_by: None,
            });
        }
    }

    // the ones assigned on every path but not at the top come next, in the order the
    // widths found them, so the layout is deterministic
    for (name, ty) in &widths {
        if fields.iter().any(|field| field.name == *name) || !definite.contains(name) {
            continue;
        }
        fields.push(by_ir::function::FieldDecl {
            cell: false,
            name: name.clone(),
            ty: ty.clone(),
            default: None,
            optional: false,
            defaulted_by: None,
        });
    }

    // an attribute only *some* paths through `__init__` assign still has a place in
    // the layout — it just needs one more byte saying whether it was written, because
    // reading it on a path that skipped it is an `AttributeError` rather than a value
    for (name, ty) in &widths {
        if fields.iter().any(|field| field.name == *name) {
            continue;
        }
        fields.push(by_ir::function::FieldDecl {
            cell: false,
            name: name.clone(),
            ty: ty.clone(),
            default: None,
            optional: true,
            defaulted_by: None,
        });
    }
    Ok(fields)
}

/// the value a class body writes `__slots__` as, where it writes one
///
/// an annotated assignment binds the name exactly as a plain one does, so both count.
/// the body is read backwards because the declaration is the *namespace entry* the class
/// statement ends with, which a second binding would have replaced
fn declared_slots(class: &ast::StmtClassDef) -> Option<&Expr> {
    class
        .body
        .iter()
        .rev()
        .find_map(|statement| match statement {
            Stmt::Assign(node) => match node.targets.as_slice() {
                [Expr::Name(name)] if name.id.as_str() == "__slots__" => Some(node.value.as_ref()),
                _ => None,
            },
            Stmt::AnnAssign(node) => match node.target.as_ref() {
                Expr::Name(name) if name.id.as_str() == "__slots__" => node.value.as_deref(),
                _ => None,
            },
            _ => None,
        })
}

/// the names a class's `__slots__` declares — see `ClassIr::slots`
///
/// a `data class` declares one without writing it: `@dataclass(slots=True)` names each
/// field the class adds past those its base already holds
fn class_slots(
    class: &ast::StmtClassDef,
    fields: &[by_ir::function::FieldDecl],
    inherited: &[by_ir::function::FieldDecl],
) -> Lowered<Option<Vec<String>>> {
    if let Some(value) = declared_slots(class) {
        // mangled, for the reason `slot_fields` gives
        return Ok(Some(
            slot_names(value)?
                .into_iter()
                .map(|name| mangled(Some(&class.name), name))
                .collect(),
        ));
    }
    if !carries_the_data_class_marker(class) {
        return Ok(None);
    }
    Ok(Some(
        fields
            .iter()
            .filter(|field| !inherited.iter().any(|held| held.name == field.name))
            .map(|field| field.name.clone())
            .collect(),
    ))
}

/// the attribute names a `__slots__` value declares
///
/// a bare string declares one, and an iterable of strings declares each. python accepts
/// any iterable, including one nothing here can read — a generator, a name from
/// elsewhere — and the names are what the layout is, so anything else declines
fn slot_names(value: &Expr) -> Lowered<Vec<&str>> {
    let entries = match value {
        Expr::StringLiteral(literal) => return Ok(vec![literal.value.to_str()]),
        Expr::Tuple(tuple) => &tuple.elts,
        Expr::List(list) => &list.elts,
        _ => {
            return Err(Decline::new("`__slots__` names its attributes at runtime"));
        }
    };
    entries
        .iter()
        .map(|entry| match entry {
            Expr::StringLiteral(literal) => Ok(literal.value.to_str()),
            _ => Err(Decline::new("a `__slots__` entry is not a literal name")),
        })
        .collect()
}

/// the fields a `__slots__` declares that nothing in the class body assigns
///
/// `__slots__` is copied onto the emitted type like every other class-level constant, so
/// the type advertises storage python would have made descriptors for. what python makes
/// is an attribute the instance always has room for and may not have written yet — which
/// is exactly the field an assignment on only some paths already gets: a byte beside it
/// saying whether it was written, a read that answers `AttributeError` while it says no,
/// and no way to reach any name the declaration left out
fn slot_fields(
    class: &ast::StmtClassDef,
    mut fields: Vec<by_ir::function::FieldDecl>,
) -> Lowered<Vec<by_ir::function::FieldDecl>> {
    let Some(value) = declared_slots(class) else {
        return Ok(fields);
    };
    for name in slot_names(value)? {
        // neither is storage of the instance's own: they ask the *type* for a dict and for
        // a weak-reference list. the list is the word every emitted instance whose layout
        // asks for one already keeps — see `ModuleIr::keeps_weak_references` — and a dict
        // is what a `__slots__` is written to refuse
        if name == "__weakref__" {
            continue;
        }
        if name == "__dict__" {
            return Err(Decline::new(
                "`__slots__` asks for `__dict__`, which a type spec cannot add",
            ));
        }
        if !is_identifier(name) {
            return Err(Decline::new("a `__slots__` entry is not an identifier"));
        }
        // a slot name is mangled against the class body that wrote it, like every other
        // private name — `__x` in `__slots__` is what `self.__x` reaches
        let name = mangled(Some(&class.name), name);
        // an assignment already gave it storage, and one derived from a write knows the
        // representation the value has rather than erasing it
        if fields.iter().any(|field| field.name == name) {
            continue;
        }
        fields.push(by_ir::function::FieldDecl {
            cell: false,
            name,
            ty: RType::OBJECT,
            default: None,
            optional: true,
            defaulted_by: None,
        });
    }
    Ok(fields)
}

/// the name python binds an identifier under, given the class body it was written in
///
/// this is `_Py_Mangle`: an identifier of two leading underscores and not two trailing
/// ones, written anywhere in the body of `class C`, is bound and read as `_C__spam`,
/// with the class's own leading underscores stripped. reading the written name instead
/// publishes an attribute under a name python never uses — `symtable.Function` lost
/// `_Function__params` that way, and every method whose name starts `__` with it.
///
/// `owner` is `None` outside a class body, where nothing is mangled
fn mangled(owner: Option<&str>, written: &str) -> String {
    let Some(owner) = owner else {
        return written.to_string();
    };
    if !written.starts_with("__") || written.ends_with("__") {
        return written.to_string();
    }
    let stripped = owner.trim_start_matches('_');
    if stripped.is_empty() {
        return written.to_string();
    }
    format!("_{stripped}{written}")
}

/// the attribute name in `<receiver>.<name>`, when the target is one, under the name
/// the class body binds it as
fn attribute_of(target: &Expr, receiver: &str, owner: Option<&str>) -> Option<String> {
    let Expr::Attribute(attribute) = target else {
        return None;
    };
    let Expr::Name(name) = attribute.value.as_ref() else {
        return None;
    };
    (name.id.as_str() == receiver).then(|| mangled(owner, attribute.attr.as_str()))
}

/// whether a class carries the `data class` marker, and which decorators it applies, each
/// with whether the source wrote it
///
/// `data_class` and `frozen_data_class` are how the transpiler spells a language
/// *modifier*: they are read here and never applied, which is right for a marker and
/// would be wrong for a decorator. every other modifier in the family had been read as
/// a decorator, which is the bug this split exists for
fn class_modifiers(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    class: &ast::StmtClassDef,
) -> Lowered<(bool, Vec<(Decorator, bool)>)> {
    let mut is_data = false;
    let mut applied = Vec::new();
    for decorator in &class.decorator_list {
        match class_modifier(db, model, decorator)? {
            Modifier::DataClass => is_data = true,
            Modifier::Erased => {}
            Modifier::Apply(decorator) => applied.push((decorator, false)),
            Modifier::Written(decorator) => applied.push((decorator, true)),
        }
    }
    Ok((is_data, applied))
}

/// what a modifier keyword means to the native build
enum Modifier {
    /// the `data class` marker, which is a layout rather than a decorator
    DataClass,
    /// no runtime effect at all: the transpiler erases it, so the interpreted twin
    /// has nothing there either
    Erased,
    /// a real python decorator, applied to the finished definition at module init —
    /// which is what the transpiler emits in a modifier's place
    Apply(Decorator),
    /// the same, for one the source wrote with an `@`
    ///
    /// it is applied exactly as [`Modifier::Apply`] is, and told apart from it for one
    /// reason: a modifier becomes a decorator this compiler *named*, and what those few
    /// do is known — `final`, `override` and `abstractmethod` set a flag on what they
    /// were handed and give it straight back. a written one is arbitrary python, and
    /// [`decorator_effects_stay_unseen`] is what that costs
    Written(Decorator),
}

/// the decorator expression this is, or why it is one the native build cannot evaluate
///
/// python evaluates a decorator where the definition stands. a module-level definition
/// stands in the interpreted twin's body, which has already run by the time module init
/// installs the native one — so init is the only moment left, and the expression has to
/// be one that means the same thing there. a chain of attribute reads off a name does; a
/// call does not, because calling it at init calls it a *second* time and at the end of
/// the module rather than where it was written
fn decorator_path(expression: &Expr) -> Lowered<Decorator> {
    let mut attributes = Vec::new();
    let mut cursor = expression;
    loop {
        match cursor {
            Expr::Name(name) => {
                attributes.reverse();
                return Ok(Decorator::Path {
                    root: name.id.to_string(),
                    attributes,
                    marks_only: false,
                });
            }
            Expr::Attribute(attribute) => {
                attributes.push(attribute.attr.to_string());
                cursor = &attribute.value;
            }
            Expr::Call(_) => {
                return Err(Decline::new(
                    "a decorator that is a call is evaluated where the definition stands, and module-level code is not compiled — calling it at init would run it a second time",
                ));
            }
            _ => {
                return Err(Decline::new(
                    "only a name, or a chain of attributes read off one, is lowered as a decorator",
                ));
            }
        }
    }
}

/// whether a module-level definition can have its decorators moved to module init
///
/// python runs a decorator where the definition stands. the twin's body is what stands
/// there, so init running it again would be one evaluation too many — the decorator comes
/// out of the twin's source to keep it at one, and init applies it at the end of the
/// import instead.
///
/// that moves everything the decorator *does* along with the binding it hands back. from
/// the twin's `def` until init reaches it the module is missing all of it: the name holds
/// a definition nothing has decorated, and whatever else the decorator would have touched
/// is untouched too. a `@enrol` that appends the function to a registry leaves that
/// registry empty for the whole stretch — under a name that is not the function's at all,
/// which is why asking only whether the module reads the definition missed it.
///
/// only the module's own body can be looking, because everything else runs after init. so
/// the move is safe exactly when the rest of that body cannot look, which is what
/// [`watched_definitions`] answers.
///
/// this is asked of a decorator the source **wrote** and not of a modifier, because the
/// two are different amounts of unknown. a modifier becomes one of the handful of
/// decorators this compiler names for itself — `final`, `override`, `abstractmethod`,
/// `staticmethod`, `classmethod` — and each of those marks what it was handed and gives
/// it back, with nothing for the rest of the module to notice either way. see
/// [`Modifier::Written`]
///
/// # what it costs, measured
///
/// this gate is coarse on purpose and it looks expensive, so here is the price with it
/// forced open, over the 42 standard-library modules that carry a decorator decline:
/// **1244 compiled definitions become 1304**, and **three of the sixteen modules it moves
/// stop importing at all** — `pkgutil` with `AttributeError: 'function' object has no
/// attribute 'register'`, `email.policy` and `email._policybase` with `AttributeError:
/// attribute '__doc__' of 'method_descriptor' objects is not writable`. `typing` is the
/// module with the most rows here and it gains five, none of them a `@_SpecialForm`
/// function: sixteen of those are held by the reopening rule in `prune_unbuildable`
/// instead, because `SupportsIndex` declines below them and keeps its own decorator.
///
/// so the whole family is worth about sixty definitions and cannot be bought with a
/// weaker version of this question. the two obvious weakenings were each tried and each
/// fails on a module in that list: asking only whether the body **reads the decorated
/// name** misses `pkgutil`, where what the body reads is an attribute that exists only on
/// the object the decorator handed back, and restricting the move to decorators whose
/// effect is confined to what they decorate still needs a call graph to say whether the
/// body below can reach the object — `tracemalloc.Frame` is named inside
/// `Traceback.__getitem__`, which nothing calls at import and no syntactic rule can say so
fn decorator_effects_stay_unseen(
    watched: &BTreeSet<&str>,
    name: &str,
    wrote_a_decorator: bool,
) -> Lowered<()> {
    if !wrote_a_decorator || !watched.contains(name) {
        return Ok(());
    }
    Err(Decline::new(format!(
        "a decorator moved to module init runs at the end of the import instead of where `{name}` stands, and this module's body goes on running below it"
    )))
}

/// every module-level definition this module's body goes on running below
///
/// a definition is in here when some module-level statement below it evaluates anything
/// at all. that statement runs inside the window a moved decorator leaves — see
/// [`decorator_effects_stay_unseen`] — and can see the module as it stood before the
/// decorator ran.
///
/// the bar is "evaluates anything" rather than "reads the definition", because the name
/// the decorator binds is only one of the things it changed and usually not the
/// interesting one: `@atexit.register`, a route table, any `SEEN.append(fn)` writes
/// somewhere else entirely. a decorator is arbitrary python and there is no reading of it
/// that says where it wrote, so the question that can be answered is the other one —
/// whether anything below is still in a position to look.
///
/// a statement is let past only when running it cannot reach the module at all: `pass`, a
/// docstring, a binding of a literal, and a `def` whose header is literal too. a `def`'s
/// *body* does not run where the `def` stands and is not part of the question; a `class`
/// body does run there, so a class statement never is.
///
/// an annotation counts only where python evaluates one. under
/// `from __future__ import annotations` it never does — `def f(x: Held)` stores the
/// *string* `"Held"` — so a module written that way carries signatures below a definition
/// without ever looking at what the names in them meant
fn watched_definitions(suite: &[Stmt]) -> BTreeSet<&str> {
    /// an expression whose evaluation cannot reach anything this module holds
    fn settled(expr: Option<&Expr>) -> bool {
        let Some(expr) = expr else {
            return true;
        };
        match expr {
            Expr::NumberLiteral(_)
            | Expr::StringLiteral(_)
            | Expr::BytesLiteral(_)
            | Expr::BooleanLiteral(_)
            | Expr::NoneLiteral(_)
            | Expr::EllipsisLiteral(_) => true,
            Expr::Tuple(tuple) => tuple.elts.iter().all(|element| settled(Some(element))),
            Expr::List(list) => list.elts.iter().all(|element| settled(Some(element))),
            Expr::Set(set) => set.elts.iter().all(|element| settled(Some(element))),
            Expr::Dict(dict) => dict
                .items
                .iter()
                .all(|item| settled(item.key.as_ref()) && settled(Some(&item.value))),
            _ => false,
        }
    }
    /// whether running this module-level statement can reach the module at all
    fn inert(statement: &Stmt, evaluated: bool) -> bool {
        match statement {
            Stmt::Pass(_) => true,
            Stmt::Expr(expression) => settled(Some(&expression.value)),
            Stmt::Assign(assign) => settled(Some(&assign.value)),
            Stmt::AnnAssign(assign) => {
                settled(assign.value.as_deref())
                    && (!evaluated || settled(Some(&assign.annotation)))
            }
            // a `def` evaluates its header and nothing else. its decorators are not part
            // of that: one init applies has been taken out of the twin and evaluates
            // nothing here at all. that is only true for as long as the definition below
            // keeps compiling, and `prune_unbuildable` is where a decline takes it back
            Stmt::FunctionDef(function) => {
                function.parameters.iter().all(|parameter| {
                    settled(parameter.default()) && (!evaluated || settled(parameter.annotation()))
                }) && (!evaluated || settled(function.returns.as_deref()))
            }
            // a `class` statement *does* run its body, so it is only settled when
            // everything in that body is. it must also name no base and no keyword:
            // reading a base is reading a module-level name, and a base is asked
            // `__init_subclass__` besides. with neither, `type` builds the class itself
            // and the only other thing that runs is `__set_name__`, asked of every value
            // the body bound — so a nested `class` is out too, because a class is the one
            // settled binding that could answer to that name. a function cannot
            Stmt::ClassDef(class) => {
                class.arguments.is_none()
                    && class.type_params.is_none()
                    && class.body.iter().all(|statement| {
                        !statement.is_class_def_stmt() && inert(statement, evaluated)
                    })
            }
            _ => false,
        }
    }

    let evaluated = annotations_are_evaluated(suite);
    let mut watched = BTreeSet::new();
    // from the bottom, so that "is anything below still running" is a single flag rather
    // than a rescan per definition. a name defined twice is watched if *either* definition
    // has something below it, which is the earlier one — and the earlier one is the one
    // the window would be open longest for
    let mut running_below = false;
    for statement in suite.iter().rev() {
        match statement {
            Stmt::FunctionDef(function) if running_below => {
                watched.insert(function.name.as_str());
            }
            Stmt::ClassDef(class) if running_below => {
                watched.insert(class.name.as_str());
            }
            _ => {}
        }
        if !inert(statement, evaluated) {
            running_below = true;
        }
    }
    watched
}

/// the interpreted twin's source with every decorator module init re-applies blanked out
///
/// a decorator is evaluated once in python, where the definition stands. the twin's `def`
/// is what stands there, and module init evaluates the same decorator a *second* time over
/// the native definition that replaces the twin's — so `@register` puts two entries in its
/// registry and `@count_them` counts one function twice. the binding the namespace ends up
/// with is right either way, which is what makes this a silent one.
///
/// only the decorators [`ModuleIr::decorated_at_init`] names are removed, and each is
/// matched by the path it was written as, so a decorator init does *not* re-apply — the
/// `@dataclass` a `data class` becomes, the `@staticmethod` the method table honours
/// instead, a *method's* which init applies to the finished type — is left where it is
/// and still runs once.
///
/// they are blanked rather than cut, because a traceback through the twin quotes its
/// source by line: taking the line out would move every definition below it.
///
/// this is deliberately keyed off the *twin's* text rather than the original source's,
/// because the twin is what runs. for a `.by` module the two are not the same file — the
/// twin is the transpiler's output, where a modifier has already become the decorator it
/// stands for
pub fn without_init_decorators(source: &str, module: &ModuleIr) -> Result<String, String> {
    let mut wanted: HashMap<&str, Vec<&Decorator>> = HashMap::new();
    for decoration in module.decorated_at_init() {
        wanted
            .entry(decoration.name)
            .or_default()
            .extend(decoration.decorators);
    }
    if wanted.is_empty() {
        return Ok(source.to_string());
    }
    let parsed = ruff_python_parser::parse_module(source)
        .map_err(|error| format!("the interpreted fallback does not parse: {error}"))?;

    let mut blank: Vec<(usize, usize)> = Vec::new();
    let mut mark = |paths: Option<&Vec<&Decorator>>, written: &[ast::Decorator]| {
        let Some(paths) = paths else {
            return;
        };
        let mut taken = vec![false; written.len()];
        for path in paths {
            // the first unclaimed one that was written as this path. a definition may
            // carry the same decorator twice, and then init re-applies it twice too —
            // so each application claims one occurrence rather than all of them
            let found = written.iter().enumerate().position(|(index, decorator)| {
                !taken[index]
                    && decorator_path(&decorator.expression).is_ok_and(|found| found == **path)
            });
            if let Some(index) = found {
                taken[index] = true;
                let range = written[index].range();
                blank.push((range.start().to_usize(), range.end().to_usize()));
            }
        }
    };
    // only a module-level definition is ever named here, so descending further could
    // only blank a decorator on an unrelated definition that happens to share a name
    for statement in parsed.suite() {
        match statement {
            Stmt::FunctionDef(function) => {
                mark(wanted.get(function.name.as_str()), &function.decorator_list);
            }
            Stmt::ClassDef(class) => {
                mark(wanted.get(class.name.as_str()), &class.decorator_list);
            }
            _ => {}
        }
    }

    let mut out = source.as_bytes().to_vec();
    for (start, end) in blank {
        for byte in &mut out[start..end] {
            // a decorator may be written over several lines, and the line breaks inside
            // it are what keep everything below on the line it was on
            if *byte != b'\n' && *byte != b'\r' {
                *byte = b' ';
            }
        }
    }
    String::from_utf8(out)
        .map_err(|error| format!("blanking a decorator split a character: {error}"))
}

/// the interpreted twin's source with the outermost decorator of each class that records
/// what its statement bound written `@__build_class__(...)` around
///
/// module init reads such a class against the class its statement bound, after every
/// decorator — see [`ClassIr::records_what_it_bound`](by_ir::function::ClassIr::records_what_it_bound).
/// nothing runs between the last decorator and the binding, so the statement itself has to
/// hand the class over. while the twin runs, `__build_class__` is module init's capture,
/// and called with the one argument python's own refuses it answers a decorator that
/// applies this one and records what came of it.
///
/// the call is written inside the decorator's own line, so no line of the twin moves
pub fn with_bound_records(source: &str, module: &ModuleIr) -> Result<String, String> {
    let wanted: HashSet<&str> = module
        .classes
        .iter()
        .filter(|class| class.records_what_it_bound())
        .map(|class| class.name.as_str())
        .collect();
    if wanted.is_empty() {
        return Ok(source.to_string());
    }
    let parsed = ruff_python_parser::parse_module(source)
        .map_err(|error| format!("the interpreted fallback does not parse: {error}"))?;
    let mut wrapped: Vec<(usize, usize)> = Vec::new();
    let mut found: HashSet<&str> = HashSet::new();
    for statement in parsed.suite() {
        if let Stmt::ClassDef(class) = statement
            && let Some(name) = wanted.get(class.name.as_str())
            && let Some(outermost) = class.decorator_list.first()
        {
            let range = outermost.expression.range();
            wrapped.push((range.start().to_usize(), range.end().to_usize()));
            found.insert(name);
        }
    }
    if let Some(missing) = wanted.iter().find(|name| !found.contains(*name)) {
        return Err(format!(
            "the interpreted fallback writes no decorated `class {missing}` to record"
        ));
    }
    let mut out = source.to_string();
    wrapped.sort_unstable();
    for (start, end) in wrapped.into_iter().rev() {
        out.insert(end, ')');
        out.insert_str(start, "__build_class__(");
    }
    Ok(out)
}

/// the attributes each emitted class publishes as a `property`
///
/// every one is a *data* descriptor, so a write on an instance reaches it rather than
/// looking for somewhere on the instance to land — which is what makes it the one
/// class-level binding an emitted instance can still be written through. a method or a
/// class-level constant is not: writing over one puts a value in the instance dict an
/// emitted instance does not have.
///
/// a lone `@property` with no setter is here too. the write reaches the descriptor and
/// the descriptor refuses it, in python's own wording — which is the interpreted answer
fn published_properties(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
    layouts: &Layouts,
) -> HashMap<String, HashSet<String>> {
    suite
        .iter()
        .filter_map(|statement| match statement {
            Stmt::ClassDef(class) if layouts.contains_key(class.name.as_str()) => {
                Some((class.name.to_string(), property_names(db, model, class)))
            }
            _ => None,
        })
        .collect()
}

/// the attributes this class body binds with `@property`, under the names the body binds
/// them as
fn property_names(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    class: &ast::StmtClassDef,
) -> HashSet<String> {
    // a class body that binds `property` itself is the nearer scope the decorator is
    // resolved out of, so nothing under it is one of these
    if class_body_binds(&class.body, "property") {
        return HashSet::new();
    }
    class
        .body
        .iter()
        .filter_map(|statement| match statement {
            Stmt::FunctionDef(function) if is_property_getter(db, model, function) => {
                Some(mangled(Some(&class.name), &function.name))
            }
            _ => None,
        })
        .collect()
}

/// which half of a property an accessor is
#[derive(Clone, Copy, PartialEq, Eq)]
enum Half {
    Get,
    Set,
    Delete,
}

impl Half {
    /// the suffix the half's body is held under
    ///
    /// two halves are both written `def value`, and one symbol per name is not enough
    /// for two bodies. `$` cannot appear in a python identifier, so a source name never
    /// arrives here already carrying one
    fn suffix(self) -> &'static str {
        match self {
            Self::Get => "$get",
            Self::Set => "$set",
            Self::Delete => "$del",
        }
    }

    /// how many parameters the half's `def` takes, receiver included
    fn arity(self) -> usize {
        match self {
            Self::Set => 2,
            Self::Get | Self::Delete => 1,
        }
    }

    /// the attribute python's `property` reads this half out of, which is also the word
    /// it uses in the `AttributeError` a missing one raises
    fn written_as(self) -> &'static str {
        match self {
            Self::Get => "getter",
            Self::Set => "setter",
            Self::Delete => "deleter",
        }
    }
}

/// a `@property` getter and the halves written under it
///
/// python folds all of them into one `property` object bound once, under the name every
/// `def` in the group was written as.
///
/// the attribute it becomes is not in the method table a type spec is built from — it is
/// one object written onto the finished type — so a class built by calling its metaclass
/// instead has to be handed the interpreted body's own `property` in the namespace, or the
/// metaclass decides what the class defines without ever seeing the name. that is what
/// `carried_off_the_body` writes in, and `By_PublishProperty` then leaves it standing
/// rather than replacing it. [`metaclass_carries_the_body`] still turns a *pair* on such a
/// class down, which is conservatism rather than a live reason now; a group of one is
/// taken — see [`LoneGroups`]
struct PropertyGroup<'a> {
    /// the name every half was written as, before private mangling
    name: &'a str,
    getter: Option<&'a ast::StmtFunctionDef>,
    setter: Option<&'a ast::StmtFunctionDef>,
    deleter: Option<&'a ast::StmtFunctionDef>,
}

impl<'a> PropertyGroup<'a> {
    fn halves(&self) -> impl Iterator<Item = (Half, &'a ast::StmtFunctionDef)> + use<'a> {
        [
            (Half::Get, self.getter),
            (Half::Set, self.setter),
            (Half::Delete, self.deleter),
        ]
        .into_iter()
        .filter_map(|(half, written)| written.map(|written| (half, written)))
    }
}

/// whether a group of *one* is one of these, or is left where it stands
///
/// a group of one is the one shape that has somewhere to be left. a pair cannot be: two
/// `def value`s in one body are two definitions of one name to everything else, so a pair
/// this cannot read has to turn the class down. a lone getter is a single ordinary `def`
/// carrying a single ordinary decorator, and the path that took it before this construct
/// existed still works — it just runs the interpreted body. so wherever taking one over is
/// not available, it is left alone rather than costing the class.
///
/// two callers ask, and they ask different questions of the same walk. `lower_class` asks
/// whether to *lower* the group, and takes one wherever the class writes no class keyword.
/// [`metaclass_carries_the_body`] asks whether a group is a reason to turn the class down,
/// and a lone one never is — so it asks with them left alone
#[derive(Clone, Copy, PartialEq, Eq)]
enum LoneGroups {
    Taken,
    LeftAlone,
}

/// whether this class is constructed by calling a metaclass rather than from a type spec
///
/// a keyword goes to the metaclass, and so does a base of ours — see
/// [`metaclass_carries_the_body`], which is where what that costs is written down.
///
/// it says nothing about a class on a base from *outside*, and cannot: whether a spec can
/// be built on one depends on the metaclass its bases turn out to have, which only the
/// running interpreter knows. so this is not the question "will the metaclass run", and
/// nothing that has to be right about the metaclass may be settled from it
fn built_through_a_metaclass(
    class: &ast::StmtClassDef,
    base: Option<&ClassBase>,
    layouts: &Layouts,
) -> Lowered<bool> {
    Ok(!class_keywords(class)?.is_empty() || stands_on_an_emitted_base(base, layouts))
}

/// the `@property` groups this class body writes
///
/// the shape is exact, because anything looser would be lowering something else: every
/// `def` of the name carries a single written decorator, the first of them is
/// `@property`, and each of the others is `@<name>.setter` or `@<name>.deleter` on that
/// same name. a different decorator, a rebound root, `property(fget, fset)` called
/// directly — none of those is this construct, and a group that is *nearly* one declines
/// with what stopped it rather than falling through to a message about a name defined
/// twice — except for a group of one, which is left where it stands instead. see
/// [`LoneGroups`]
fn property_groups<'a>(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    class: &'a ast::StmtClassDef,
    lone_groups: LoneGroups,
) -> Lowered<Vec<PropertyGroup<'a>>> {
    // a class body that binds `property` itself is the nearer scope, and the decorator
    // is resolved out of it — so `@property` there is whatever the body bound
    if class_body_binds(&class.body, "property") {
        return Ok(Vec::new());
    }
    let definitions = |name: &str| {
        class
            .body
            .iter()
            .filter_map(|statement| match statement {
                Stmt::FunctionDef(function) if function.name.as_str() == name => Some(function),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let mut groups: Vec<PropertyGroup<'a>> = Vec::new();
    for statement in &class.body {
        let Stmt::FunctionDef(function) = statement else {
            continue;
        };
        let name = function.name.as_str();
        if groups.iter().any(|group| group.name == name) {
            continue;
        }
        let written = definitions(name);
        // a `def` written once under a plain `@property` is a group of *one*: python folds
        // it into a `property` exactly as it folds a pair, and the attribute it becomes is
        // the same construct with two of its three halves absent.
        //
        // it is here rather than left to the ordinary method path because that path cannot
        // make it run compiled. `@property` is a decorator the class body already applied,
        // so `By_DecoratedMethod` takes the object the body left — a `property` holding the
        // *interpreted* function — and writes it over the method table's entry. the native
        // body is emitted and then never reached. lowering the group publishes a `property`
        // over the compiled halves instead, which is what a pair has always done
        let lone = lone_groups == LoneGroups::Taken
            && written.len() == 1
            && is_property_getter(db, model, written[0]);
        if !lone
            && (written.len() < 2
                || !written[1..]
                    .iter()
                    .any(|later| written_half(later).is_some()))
        {
            continue;
        }
        // something below is a half of this name, so this *is* the construct — and what
        // stands above it has to be the plain `@property` python folds them onto. a
        // getter carrying a second decorator is a different object being folded
        if !is_property_getter(db, model, written[0]) {
            return Err(Decline::new(format!(
                "`{name}` has a half written under it, and what stands above them is not a plain `@property`"
            )));
        }
        let mut group = PropertyGroup {
            name,
            getter: Some(written[0]),
            setter: None,
            deleter: None,
        };
        for accessor in &written[1..] {
            let half = accessor_half(accessor)?;
            let slot = match half {
                Half::Get => &mut group.getter,
                Half::Set => &mut group.setter,
                Half::Delete => &mut group.deleter,
            };
            // `@value.getter` replaces the getter above it, and a second `@value.setter`
            // replaces the first — python keeps only the last, so the ones before it are
            // written and never reached. lowering the group as written would keep them
            if half == Half::Get || slot.is_some() {
                return Err(Decline::new(format!(
                    "`{name}` writes a second `{}`, which replaces the one above it rather than adding to it",
                    half.written_as()
                )));
            }
            *slot = Some(accessor);
        }
        // a dunder is read out of the *slot* rather than off the name. the property is
        // written straight into the type's dict, which runs none of the slot fixup a
        // `class` statement does — so `@property def __len__` would answer `x.__len__`
        // and leave `len(x)` going wherever the base's slot went, which is two answers
        let publishable = (|| {
            if fills_a_type_slot(name) {
                return Err(Decline::new(format!(
                    "`{name}` is a property and fills a type slot, which a published property does not"
                )));
            }
            for (half, accessor) in group.halves() {
                accessor_is_plain(accessor, half)?;
            }
            Ok(())
        })();
        // a group of one that cannot be published is left where it stands, which is a
        // working state rather than a decline — `email._header_value_parser` writes a lone
        // getter that suspends, and turning its class down for that cost the module
        // three compiled functions and everything below them
        match publishable {
            Ok(()) => groups.push(group),
            Err(_) if lone => continue,
            Err(decline) => return Err(decline),
        }
    }
    Ok(groups)
}

/// whether this definition is the `@property` a group starts with
///
/// matched by the bare name, the way `@staticmethod` and `@classmethod` are — and with
/// the class body already ruled out as having bound it.
///
/// a basedpython accessor block is the same construct written differently:
///
/// ```text
/// var v: int = 0
///     get() = field
///     set(given):
///         field = given
/// ```
///
/// the parser turns that into the members a hand-written pair has, and the getter it
/// makes carries `__property__` where the hand-written one carries `@property`. the
/// marker is a name no source spelled, which is what [`is_written_decorator`] answers
fn is_property_getter(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    function: &ast::StmtFunctionDef,
) -> bool {
    let [decorator] = function.decorator_list.as_slice() else {
        return false;
    };
    (matches!(&decorator.expression, Expr::Name(name) if name.id.as_str() == "property")
        && is_written_decorator(db, model, decorator))
        || is_accessor_marker(db, model, decorator)
}

/// whether this is the marker the parser leaves on a basedpython accessor block's `get`
///
/// `__static_property__` is deliberately not one of these: a `static let` with a `get`
/// block is a class-level descriptor rather than a `property`, and folding it into one
/// would publish an attribute the twin reaches a different way
fn is_accessor_marker(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    decorator: &ast::Decorator,
) -> bool {
    matches!(&decorator.expression, Expr::Name(name) if name.id.as_str() == "__property__")
        && !is_written_decorator(db, model, decorator)
}

/// the storage declarations an accessor block gave an initialiser, target and value each
///
/// the three members `var v: int = 0` with a suite under it is parsed into include the
/// backing storage, as a class-body declaration under a name no source spelled — which is
/// why its target has no width. the transpiler does not leave the initialiser there: it
/// moves it into `__init__`, so each instance gets storage of its own and a mutable
/// initialiser is not one object every instance shares.
///
/// the emitted class has to write it at construction for the same reason, and a
/// class-level value is the one thing it must not be. that answer is one object every
/// instance reads through to, and it is published on the type — so `Cell._Cell__v` would
/// read back a value the twin's class does not have at all. the storage becomes a field
/// carrying the value as its *constructor* default instead, which the generated
/// constructor writes into every instance it makes.
///
/// a declaration with no initialiser is not this at all. the transpiler leaves that one in
/// the class body exactly as the parser wrote it, and the two bodies say the same thing
fn accessor_storage_defaults<'a>(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    class: &'a ast::StmtClassDef,
) -> Vec<(&'a ast::ExprName, &'a Expr)> {
    let holds_a_block = class.body.iter().any(|statement| {
        matches!(statement, Stmt::FunctionDef(function)
            if function
                .decorator_list
                .iter()
                .any(|decorator| is_accessor_marker(db, model, decorator)))
    });
    if !holds_a_block {
        return Vec::new();
    }
    class
        .body
        .iter()
        .filter_map(|statement| {
            let (target, value) = match statement {
                Stmt::AnnAssign(node) => (node.target.as_ref(), node.value.as_deref()?),
                Stmt::Assign(node) => match node.targets.as_slice() {
                    [target] => (target, node.value.as_ref()),
                    _ => return None,
                },
                _ => return None,
            };
            let Expr::Name(name) = target else {
                return None;
            };
            // a name with no width is one the accessor lowering wrote. a class-level value
            // the source spelled out beside an accessor block is an ordinary one and keeps
            // the ordinary lowering
            name.range.is_empty().then_some((name, value))
        })
        .collect()
}

/// which half `@value.setter` and its siblings name, wherever the decorator stands
///
/// this is what *recognises* the construct, so it looks at the whole decorator list
/// rather than insisting on a list of one. a half written `@value.setter` over
/// `@abc.abstractmethod` is still plainly a half of `value`, and a group holding one has
/// to decline saying so — the lowering turns it down either way, but reading the list
/// strictly here made it fall through to a message about a name written twice.
///
/// an attribute standing here is either a decorator somebody wrote or the marker the
/// parser leaves on a basedpython accessor block's `set`. every other marker the parser
/// makes is a bare name — `function_modifier` reads them all that way — so there is no
/// third thing to tell apart, and the two that are here mean the same half
fn written_half(function: &ast::StmtFunctionDef) -> Option<Half> {
    function.decorator_list.iter().find_map(|decorator| {
        let Expr::Attribute(attribute) = &decorator.expression else {
            return None;
        };
        // the root has to be the name this very `def` binds: `@other.setter` folds this
        // body into a *different* property, which is not the one-attribute construct
        // lowered here
        let Expr::Name(root) = attribute.value.as_ref() else {
            return None;
        };
        if root.id.as_str() != function.name.as_str() {
            return None;
        }
        match attribute.attr.as_str() {
            "getter" => Some(Half::Get),
            "setter" => Some(Half::Set),
            "deleter" => Some(Half::Delete),
            _ => None,
        }
    })
}

/// which half `@value.setter` and its siblings write, where the half is one this lowers
fn accessor_half(function: &ast::StmtFunctionDef) -> Lowered<Half> {
    let Some(half) = written_half(function) else {
        return Err(Decline::new(format!(
            "`{}` is written more than once, and the second is not a half of the property above it",
            function.name
        )));
    };
    // the half decorator has to stand alone, because a second one wraps this body in
    // something else and what `property` would fold in is that wrapper's answer rather
    // than the body here
    if function.decorator_list.len() > 1 {
        return Err(Decline::new(format!(
            "a property `{}` carries a decorator beside `@{}.{}`, and what would be folded in is that decorator's answer",
            half.written_as(),
            function.name,
            half.written_as()
        )));
    }
    Ok(half)
}

/// whether a half is the plain accessor a `property` reaches
///
/// `property` calls a getter with the receiver and nothing else, and a setter with the
/// receiver and the one value — always positionally, never by keyword. so the question is
/// not how many parameters the half was written with but whether that one call *binds*:
/// a half is reached through its wrapper rather than its native entry, which binds
/// arguments exactly as a call through the name would, so `def value(self, given, extra=1)`
/// under `@value.setter` takes `extra` from its default the way python does
fn accessor_is_plain(function: &ast::StmtFunctionDef, half: Half) -> Lowered<()> {
    let parameters = &function.parameters;
    let positional = parameters.posonlyargs.len() + parameters.args.len();
    let required = parameters
        .posonlyargs
        .iter()
        .chain(&parameters.args)
        .filter(|parameter| parameter.default.is_none())
        .count();
    // a keyword-only parameter is never reached by this call at all, so one without a
    // default has no value to take and the call raises
    let unreachable_keyword = parameters
        .kwonlyargs
        .iter()
        .any(|parameter| parameter.default.is_none());
    if required > half.arity()
        || positional < half.arity()
        || unreachable_keyword
        || parameters.vararg.is_some()
        || parameters.kwarg.is_some()
    {
        return Err(Decline::new(format!(
            "a property `{}` is called with exactly {} argument(s), and `{}` does not take that many",
            half.written_as(),
            half.arity(),
            function.name
        )));
    }
    // a suspending accessor hands back a generator rather than running, and the state
    // class it would need is named after the `def` — which both halves share
    if function.is_async || generators::is_generator(&function.body) {
        return Err(Decline::new(format!(
            "a property `{}` that suspends is not lowered yet",
            half.written_as()
        )));
    }
    Ok(())
}

/// one half of a property, as the method holding its body
///
/// the decorator that made it *is* the construct, so it comes off: applying it at init
/// would build a second `property` out of the native function and put it exactly where
/// the one built from both halves has to go
fn lower_accessor<'a>(
    unit: Unit<'a>,
    accessor: &'a ast::StmtFunctionDef,
    class: &str,
    half: Half,
) -> Lowered<(Function, Vec<by_ir::function::ClassIr>)> {
    // an environment is named after the `def` it belongs to, and every half of a
    // property is written `def value` — so each half's is named after the half as well,
    // or two halves that both make closures would ask for one class between them
    let unit = Unit {
        environment_suffix: Some(half.suffix()),
        ..unit
    };
    let (mut method, produced) = lower_method(unit, accessor, class)?;
    method.decorators.clear();
    // a boundary that hands the call on takes the twin off the interpreted class by
    // name, and the name a property is under there holds the `property` object rather
    // than either half of it — so there is nothing for it to call
    if method.defers() {
        return Err(Decline::new(format!(
            "a property `{}` whose boundary can hand the call on would reach the `property` object rather than the half it wants",
            half.written_as()
        )));
    }
    method.name.push_str(half.suffix());
    Ok((method, produced))
}

/// whether this definition is the only one of its name in the scope it stands in
///
/// two `def`s of one name bind whichever one *ran*, so a direct call cannot know which
/// function it is calling — and they mangle to one C symbol besides, which makes the
/// whole module fail to build rather than answer wrongly. `closures::plan` asks this of
/// every nested scope; the module scope had nobody asking, and
/// `importlib/resources/_common.py` has three module-level `def _`s
fn defined_once(scope: &[Stmt], function: &ast::StmtFunctionDef) -> Lowered<()> {
    let named = scope
        .iter()
        .filter(
            |statement| matches!(statement, Stmt::FunctionDef(other) if other.name.as_str() == function.name.as_str()),
        )
        .count();
    if named > 1 {
        return Err(Decline::new(format!(
            "`{}` is defined more than once in this scope, so a call to it has no single target",
            function.name
        )));
    }
    Ok(())
}

/// whether `function` is the only statement of its class body that binds or unbinds its
/// name
///
/// a method whose decorators only mark it is published as the compiled method with the
/// marks copied off whatever the body left under its name, which is the `def`'s own
/// function only where nothing below rebound the name. `m = other` under a marked `def m`
/// leaves `other` there, and publishing the compiled `m` in its place would answer with the
/// body python discarded
fn bound_only_by(body: &[Stmt], function: &ast::StmtFunctionDef) -> bool {
    let name = function.name.as_str();
    body.iter().all(|statement| match statement {
        Stmt::FunctionDef(other) if std::ptr::eq(other, function) => true,
        Stmt::Delete(node) => !node.targets.iter().any(|target| binds_name(target, name)),
        _ => !class_body_binds(std::slice::from_ref(statement), name),
    })
}

/// whether a class body binds this name
///
/// a decorator is resolved out of the *module* namespace at module init, and a class
/// body is not that namespace. `@fieldnames.setter` reads the property the body bound
/// two statements up, which is nowhere init can look — so the method keeps its
/// interpreted definition, and with it the whole class
fn class_body_binds(body: &[Stmt], name: &str) -> bool {
    if walrus_bindings(body).contains(&name) {
        return true;
    }
    body.iter().any(|statement| match statement {
        Stmt::FunctionDef(node) => node.name.as_str() == name,
        Stmt::ClassDef(node) => node.name.as_str() == name,
        Stmt::Assign(node) => node.targets.iter().any(|target| binds_name(target, name)),
        Stmt::AnnAssign(node) => binds_name(&node.target, name),
        Stmt::AugAssign(node) => binds_name(&node.target, name),
        // a block nested in the body is part of the body, and what it binds is bound in
        // the same namespace — so a decorator written below one reads what the block
        // left there rather than the module's. the other block shapes never reach a
        // lowered class at all: the body walk turns them down before this is asked
        Stmt::If(node) => {
            class_body_binds(&node.body, name)
                || node
                    .elif_else_clauses
                    .iter()
                    .any(|clause| class_body_binds(&clause.body, name))
        }
        Stmt::For(node) => {
            binds_name(&node.target, name)
                || class_body_binds(&node.body, name)
                || class_body_binds(&node.orelse, name)
        }
        Stmt::While(node) => {
            class_body_binds(&node.body, name) || class_body_binds(&node.orelse, name)
        }
        _ => false,
    })
}

/// the names a `:=` binds in the class namespace, anywhere in the class body
///
/// a walrus binds in the scope it runs in, and every expression a class body evaluates
/// runs in the class namespace: a value, a method's default or decorator, an annotation
/// python 3.13 evaluates, a subscript in a target, a block's condition. a method's own
/// body is a scope of its own and is not looked into
fn walrus_bindings<'a>(body: &'a [Stmt]) -> Vec<&'a str> {
    let mut names = Vec::new();
    let mut look = |expr: &'a Expr| {
        closures::visit_expressions(expr, &mut |child| {
            if let Expr::Named(node) = child
                && let Expr::Name(name) = node.target.as_ref()
            {
                names.push(name.id.as_str());
            }
        });
    };
    for statement in walk(body) {
        for expr in closures::statement_expressions(statement) {
            look(expr);
        }
        match statement {
            Stmt::Assign(node) => node.targets.iter().for_each(&mut look),
            Stmt::AnnAssign(node) => {
                look(&node.target);
                look(&node.annotation);
            }
            Stmt::For(node) => look(&node.target),
            Stmt::FunctionDef(node) => {
                node.parameters
                    .iter()
                    .filter_map(ast::AnyParameterRef::annotation)
                    .for_each(&mut look);
                node.returns.iter().for_each(|returns| look(returns));
            }
            _ => {}
        }
    }
    names
}

/// the names a block nested in a class body could bind into the class namespace
///
/// this is deliberately an over-approximation, and the direction it errs in is the whole
/// design. a name collected here that the block never reached costs nothing:
/// `By_ConstantValue` reads the interpreted definition's namespace by name and answers
/// "the body did not write that", which is exactly what the emitted class should say
/// about an attribute a false condition never defined. a name *missed* is an attribute
/// the interpreted class has and the emitted one does not — so a statement whose
/// bindings are not modelled here declines rather than being walked past
fn nested_bindings<'a>(body: &'a [Stmt], names: &mut Vec<&'a str>) -> Lowered<()> {
    for statement in body {
        match statement {
            Stmt::FunctionDef(node) => names.push(node.name.as_str()),
            // the same binding the top of a class body makes with a `class`, and taken
            // the same way — the interpreted definition ran the block, so whatever class
            // object it left under this name is what the copy carries across
            Stmt::ClassDef(node) => {
                nested_class_names_its_bases(node)?;
                names.push(node.name.as_str());
            }
            Stmt::Assign(node) => {
                for target in &node.targets {
                    bound_by_a_target(target, names)?;
                }
            }
            // an annotation with no value binds nothing, the same as one written at the
            // top of the body — where a class that is not a `data class` ignores it too
            Stmt::AnnAssign(node) if node.value.is_none() => {}
            Stmt::AnnAssign(node) => bound_by_a_target(&node.target, names)?,
            Stmt::AugAssign(node) => bound_by_a_target(&node.target, names)?,
            // `if let P := subject:` binds the pattern's captures, which are not names
            // written anywhere this can read them off
            Stmt::If(node) if node.pattern.is_some() => {
                return Err(Decline::new(
                    "a pattern's captures in a class body are not lowered yet",
                ));
            }
            Stmt::If(node) => {
                nested_bindings(&node.body, names)?;
                for clause in &node.elif_else_clauses {
                    nested_bindings(&clause.body, names)?;
                }
            }
            // the loop variable is left behind in the namespace when the loop ends, so
            // it is one of the names the block binds
            Stmt::For(node) => {
                bound_by_a_target(&node.target, names)?;
                nested_bindings(&node.body, names)?;
                nested_bindings(&node.orelse, names)?;
            }
            Stmt::While(node) => {
                nested_bindings(&node.body, names)?;
                nested_bindings(&node.orelse, names)?;
            }
            // an expression evaluated for its effect binds no name: whatever it did to
            // whatever it reached, the interpreted definition did it before init reads
            // the namespace
            Stmt::Expr(_) | Stmt::Pass(_) | Stmt::Break(_) | Stmt::Continue(_) => {}
            _ => {
                return Err(Decline::new(format!(
                    "{} nested in a class body is not lowered yet",
                    statement_word(statement)
                )));
            }
        }
    }
    Ok(())
}

/// the names an assignment target binds, for [`nested_bindings`]
fn bound_by_a_target<'a>(target: &'a Expr, names: &mut Vec<&'a str>) -> Lowered<()> {
    match target {
        Expr::Name(name) => names.push(name.id.as_str()),
        // a write into an object rather than a name the namespace takes —
        // `dispatch[PickleBuffer] = save_picklebuffer` is the shape. the interpreted
        // definition made the write before init reads the namespace, so the object
        // copied across is already finished
        Expr::Subscript(_) | Expr::Attribute(_) => {}
        Expr::Tuple(tuple) => {
            for element in tuple {
                bound_by_a_target(element, names)?;
            }
        }
        Expr::List(list) => {
            for element in list {
                bound_by_a_target(element, names)?;
            }
        }
        Expr::Starred(starred) => bound_by_a_target(&starred.value, names)?,
        _ => return Err(Decline::new("only a plain class-level name is lowered yet")),
    }
    Ok(())
}

/// whether the bases of a class written in a class body can be read off its header
///
/// such a class is never emitted: it is copied off the interpreted definition whole, so
/// the type it stands on is whatever its name resolved to while that body ran. where that
/// is a class this module emits, the base has to give up its own emission — an emitted
/// type refuses to be a base, and the copy would otherwise stand on a second, orphaned
/// copy of a type the module publishes, with `isinstance` answering `False` where python
/// answers `True`. `prune_unbuildable` is where that is settled, off the bases collected
/// beside `extends`.
///
/// it can only settle it for a base the header *names*. `class Inner(*bases)` reaches one
/// without naming it, and no collected list would hold it — so the outer class is turned
/// down here instead, which is the answer it had before any of this was lowered
fn nested_class_names_its_bases(nested: &ast::StmtClassDef) -> Lowered<()> {
    if nested.bases().iter().all(is_a_dotted_path) {
        return Ok(());
    }
    Err(Decline::new(format!(
        "a base of `{}` is worked out rather than named, so whether it is a class this module emits cannot be told",
        nested.name
    )))
}

/// every class written inside `body`, at any depth, with the module-level names its
/// header stands on
///
/// the name is qualified with the class it is written in, because it is only ever used in
/// a message — a class written in a class body binds no module-level name, so it can
/// never be one of the classes this module emits.
///
/// a block in the body is walked too: a `class` under an `if` is written by the same body
/// at the same time, the way [`nested_bindings`] takes it. what a nested `def` writes is
/// not, which is [`walk`]'s own boundary and the reason it is used here
fn classes_written_in(
    derivation: &Derivation<'_>,
    owner: &str,
    body: &[Stmt],
) -> Vec<(String, Vec<String>)> {
    walk(body)
        .into_iter()
        .filter_map(|statement| match statement {
            Stmt::ClassDef(nested) => Some(nested),
            _ => None,
        })
        .flat_map(|nested| {
            let qualified = format!("{owner}.{}", nested.name);
            let bases = derivation.ours_under(nested.bases());
            let mut found = classes_written_in(derivation, &qualified, &nested.body);
            found.push((qualified, bases));
            found
        })
        .collect()
}

/// which of the classes a module body writes a class statement derives from
///
/// two answers are taken together, and either is enough. the checker's: the class each base
/// is, and every class in its method resolution order, which follows an alias, a dotted
/// name, a subscript of a generic class, and a class of another module that derives from
/// one of these. and the module's own text, for what the checker does not answer: every
/// class of the module a name in the base can be bound to, by any binding of that name
/// anywhere in the module, followed through what those bindings read. where the checker
/// reads the base as a class, the text is followed only through the bindings the checker
/// takes to be unreachable, which python may run all the same — a base bound under
/// `if TYPE_CHECKING:` — and not through the type arguments of a subscript. where it does
/// not, as for `*bases`, a call or a union, every binding is followed
struct Derivation<'a> {
    db: &'a dyn ty_python_semantic::Db,
    env: &'a ProgramEnvironment<'a>,
    model: &'a SemanticModel<'a>,
    /// the classes the module may emit: those its body writes at its top level
    classes: Vec<&'a ast::StmtClassDef>,
    /// what each name the module binds anywhere is bound to
    bound: HashMap<&'a str, Vec<BoundTo<'a>>>,
}

/// what a binding of a name reads
#[derive(Clone, Copy)]
enum BoundTo<'a> {
    Expr(&'a Expr),
    Body(&'a [Stmt]),
}

impl<'a> Derivation<'a> {
    fn of(
        db: &'a dyn ty_python_semantic::Db,
        env: &'a ProgramEnvironment<'a>,
        model: &'a SemanticModel<'a>,
        suite: &'a [Stmt],
    ) -> Self {
        let classes = suite
            .iter()
            .filter_map(|statement| match statement {
                Stmt::ClassDef(class) => Some(class),
                _ => None,
            })
            .collect();
        let mut bindings = NameBindings::default();
        ast::visitor::walk_body(&mut bindings, suite);
        Self {
            db,
            env,
            model,
            classes,
            bound: bindings.bound,
        }
    }

    /// the classes of the module's own that a class written with `bases` derives from
    fn ours_under(&self, bases: &'a [Expr]) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        let mut push = |name: &str| {
            if !found.iter().any(|known| known == name) {
                found.push(name.to_string());
            }
        };
        for base in bases {
            let ty = match base {
                Expr::Starred(_) => None,
                base => base.inferred_type(self.model),
            };
            let class =
                ty.and_then(|ty| ty_python_semantic::type_hierarchy_prepare(self.db, self.env, ty));
            let resolved = class.is_some();
            let mro = ty
                .map(|ty| ty_python_semantic::type_hierarchy_mro(self.db, self.env, ty))
                .unwrap_or_default();
            for entry in class.into_iter().chain(mro) {
                if entry.file.file(self.db) != self.model.file() {
                    continue;
                }
                if let Some(class) = self
                    .classes
                    .iter()
                    .find(|class| class.name.range() == entry.selection_range)
                {
                    push(class.name.as_str());
                }
            }
            for name in self.named_in(base, resolved) {
                push(name);
            }
        }
        found
    }

    /// every class of the module's own a name in `base` can be bound to, leaving out the type
    /// arguments of a subscript where `class` says the base is a class
    ///
    /// a class of the module's that is called makes an instance of it, which python asks for
    /// the bases it stands for, so what it reaches is what the class reads
    fn named_in(&self, base: &'a Expr, class: bool) -> Vec<&'a str> {
        let mut found = Vec::new();
        // each name with whether it is read only to be called, and whether the checker's
        // answer covers what it is bound to: a binding the checker reads is in that answer
        // already, and one it does not read — code it takes to be unreachable — is followed
        let mut pending: Vec<(&str, bool, bool)> = NamesRead::of(BoundTo::Expr(base), class)
            .into_iter()
            .map(|(name, called)| (name, called, class))
            .collect();
        let mut seen: HashSet<(&str, bool, bool)> = HashSet::new();
        while let Some((name, called, checked)) = pending.pop() {
            if !seen.insert((name, called, checked)) {
                continue;
            }
            let unchecked = |read: BoundTo<'a>| {
                NamesRead::of(read, false)
                    .into_iter()
                    .map(|(name, called)| (name, called, false))
            };
            let ours = self
                .classes
                .iter()
                .find(|class| class.name.as_str() == name);
            match ours {
                Some(_) if !called => found.push(name),
                Some(ours) if !checked => {
                    pending.extend(unchecked(BoundTo::Body(&ours.body)));
                    for header in ours.arguments.iter().flat_map(|arguments| {
                        arguments
                            .args
                            .iter()
                            .chain(arguments.keywords.iter().map(|keyword| &keyword.value))
                    }) {
                        pending.extend(unchecked(BoundTo::Expr(header)));
                    }
                }
                _ => {}
            }
            for bound in self.bound.get(name).into_iter().flatten() {
                let read = match bound {
                    BoundTo::Expr(value) if checked => value
                        .inferred_type(self.model)
                        .is_none_or(|ty| ty.is_never()),
                    BoundTo::Body(_) if checked => false,
                    _ => true,
                };
                if read {
                    pending.extend(unchecked(*bound));
                }
            }
        }
        found
    }
}

/// every name read in what is visited, each with whether it is read only to be called, and
/// the type arguments of a subscript left out where asked
struct NamesRead<'a> {
    skip_slices: bool,
    names: Vec<(&'a str, bool)>,
}

impl<'a> NamesRead<'a> {
    fn of(read: BoundTo<'a>, skip_slices: bool) -> Vec<(&'a str, bool)> {
        let mut names = Self {
            skip_slices,
            names: Vec::new(),
        };
        match read {
            BoundTo::Expr(expr) => ast::visitor::Visitor::visit_expr(&mut names, expr),
            BoundTo::Body(body) => ast::visitor::Visitor::visit_body(&mut names, body),
        }
        names.names
    }
}

impl<'a> ast::visitor::Visitor<'a> for NamesRead<'a> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(name) => self.names.push((name.id.as_str(), false)),
            Expr::Call(call) if let Expr::Name(callee) = call.func.as_ref() => {
                self.names.push((callee.id.as_str(), true));
                ast::visitor::Visitor::visit_arguments(self, &call.arguments);
            }
            Expr::Subscript(subscript) if self.skip_slices => {
                self.skip_slices = false;
                ast::visitor::Visitor::visit_expr(self, &subscript.value);
                self.skip_slices = true;
            }
            _ => ast::visitor::walk_expr(self, expr),
        }
    }
}

/// what every binding of a name in the module namespace reads: one the module body makes, and
/// one a function or a class body makes of a name it declares `global`
#[derive(Default)]
struct NameBindings<'a> {
    bound: HashMap<&'a str, Vec<BoundTo<'a>>>,
    /// the names the scope being walked declares `global`, or `None` at the module's own
    scope: Option<HashSet<&'a str>>,
}

impl<'a> NameBindings<'a> {
    /// whether the scope being walked binds `name` in the module namespace
    fn reaches_the_module(&self, name: &str) -> bool {
        self.scope
            .as_ref()
            .is_none_or(|globals| globals.contains(name))
    }

    fn bind_name(&mut self, name: &'a str, to: BoundTo<'a>) {
        if self.reaches_the_module(name) {
            self.bound.entry(name).or_default().push(to);
        }
    }

    fn bind(&mut self, target: &'a Expr, to: BoundTo<'a>) {
        for (name, _) in NamesRead::of(BoundTo::Expr(target), false) {
            self.bind_name(name, to);
        }
    }

    /// walk `body`, a scope of its own that declares `global` what it says it does
    fn scope(&mut self, body: &'a [Stmt]) {
        let globals = walk(body)
            .into_iter()
            .filter_map(|statement| match statement {
                Stmt::Global(node) => Some(node.names.iter().map(ast::Identifier::as_str)),
                _ => None,
            })
            .flatten()
            .collect();
        let enclosing = self.scope.replace(globals);
        ast::visitor::Visitor::visit_body(self, body);
        self.scope = enclosing;
    }
}

/// every name a pattern binds
#[derive(Default)]
struct PatternNames<'a> {
    names: Vec<&'a str>,
}

impl<'a> ast::visitor::Visitor<'a> for PatternNames<'a> {
    fn visit_pattern(&mut self, pattern: &'a ast::Pattern) {
        let captured = match pattern {
            ast::Pattern::MatchAs(ast::PatternMatchAs { name, .. })
            | ast::Pattern::MatchStar(ast::PatternMatchStar { name, .. }) => name.as_ref(),
            ast::Pattern::MatchMapping(mapping) => mapping.find_rest(),
            _ => None,
        };
        if let Some(name) = captured {
            self.names.push(name.as_str());
        }
        ast::visitor::walk_pattern(self, pattern);
    }
}

impl<'a> ast::visitor::Visitor<'a> for NameBindings<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            // what a `def` or `class` statement evaluates where it stands is walked here, and
            // its body as a scope of its own
            Stmt::FunctionDef(function) => {
                self.bind_name(function.name.as_str(), BoundTo::Body(&function.body));
                for decorator in &function.decorator_list {
                    self.visit_expr(&decorator.expression);
                }
                for parameter in function.parameters.iter_non_variadic_params() {
                    if let Some(default) = &parameter.default {
                        self.visit_expr(default);
                    }
                }
                self.scope(&function.body);
                return;
            }
            Stmt::ClassDef(class) => {
                for base in class.bases() {
                    self.bind_name(class.name.as_str(), BoundTo::Expr(base));
                }
                for decorator in &class.decorator_list {
                    self.visit_expr(&decorator.expression);
                }
                if let Some(arguments) = &class.arguments {
                    self.visit_arguments(arguments);
                }
                self.scope(&class.body);
                return;
            }
            Stmt::Assign(assign) => {
                for target in &assign.targets {
                    self.bind(target, BoundTo::Expr(&assign.value));
                }
            }
            Stmt::AnnAssign(assign) => {
                if let Some(value) = &assign.value {
                    self.bind(&assign.target, BoundTo::Expr(value));
                }
            }
            Stmt::AugAssign(assign) => self.bind(&assign.target, BoundTo::Expr(&assign.value)),
            Stmt::For(node) => self.bind(&node.target, BoundTo::Expr(&node.iter)),
            Stmt::Match(node) => {
                for case in &node.cases {
                    let mut names = PatternNames::default();
                    ast::visitor::Visitor::visit_pattern(&mut names, &case.pattern);
                    for name in names.names {
                        self.bind_name(name, BoundTo::Expr(&node.subject));
                    }
                }
            }
            Stmt::Try(node) => {
                for handler in &node.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    if let (Some(name), Some(class)) = (&handler.name, &handler.type_) {
                        self.bind_name(name.as_str(), BoundTo::Expr(class));
                    }
                }
            }
            Stmt::With(node) => {
                for item in &node.items {
                    if let Some(target) = &item.optional_vars {
                        self.bind(target, BoundTo::Expr(&item.context_expr));
                    }
                }
            }
            _ => {}
        }
        ast::visitor::walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            // a walrus binds in the scope it stands in, a comprehension's included
            Expr::Named(named) => self.bind(&named.target, BoundTo::Expr(&named.value)),
            // and a lambda's body is a scope of its own, which declares nothing `global`
            Expr::Lambda(lambda) => {
                if let Some(parameters) = &lambda.parameters {
                    for parameter in parameters.iter_non_variadic_params() {
                        if let Some(default) = &parameter.default {
                            self.visit_expr(default);
                        }
                    }
                }
                return;
            }
            _ => {}
        }
        ast::visitor::walk_expr(self, expr);
    }
}

/// whether an expression is a plain name or a dotted path rooted at one
fn is_a_dotted_path(expr: &Expr) -> bool {
    match expr {
        Expr::Name(_) => true,
        Expr::Attribute(attribute) => is_a_dotted_path(&attribute.value),
        _ => false,
    }
}

/// how a name reached the class namespace without a `def` of its own, for
/// [`nested_binding_stands_alone`]'s wording
const BOUND_BY_A_BLOCK: &str = "bound by a block nested in";
const WRITTEN_AS_A_CLASS: &str = "written as a class in";

/// whether a name the class body binds without a `def` is the only definition of that
/// attribute
///
/// two ways it is not. a dunder decides a type slot, an instance layout, or what the
/// class publishes about itself, and all three are settled from the body text while such
/// a binding is only known once the interpreter has run the body — so `__slots__` or
/// `__init__` under a conditional would have the emitted class laid out for one answer
/// and carrying the other.
///
/// and a `def` in the same body binds the same attribute twice: the `def` is lowered
/// into the method table while the other binding is copied off the interpreted
/// definition, so the type would answer with whichever landed in its dict last while a
/// compiled call site still reached the method
fn nested_binding_stands_alone(body: &[Stmt], name: &str, bound_by: &str) -> Lowered<()> {
    if name.starts_with("__") && name.ends_with("__") {
        return Err(Decline::new(format!(
            "`{name}` is {bound_by} the class body, and a dunder is settled before one runs"
        )));
    }
    if body
        .iter()
        .any(|statement| matches!(statement, Stmt::FunctionDef(node) if node.name.as_str() == name))
    {
        return Err(Decline::new(format!(
            "`{name}` is both defined by this class body and {bound_by} it"
        )));
    }
    Ok(())
}

/// what to call a statement in a decline, in the word python spells it with
///
/// exhaustive, and deliberately so: this was two tables that had drifted apart, and
/// the one the body lowering read had no entry for `let` — so a `let` the backend
/// could not lower declined as "`this statement`", which is a decline nothing can
/// count. with no `_` arm a statement kind added to the ast cannot reach a decline
/// without being named here first
///
/// the backticks belong to the entry rather than to the caller, because only half of
/// these are a word python spells: "`for`" is the keyword, "an import" is not
fn statement_word(statement: &Stmt) -> &'static str {
    match statement {
        Stmt::FunctionDef(_) => "a nested function",
        Stmt::ClassDef(_) => "a nested class",
        Stmt::Return(_) => "`return`",
        Stmt::Delete(_) => "`del`",
        Stmt::TypeAlias(_) => "a type alias",
        Stmt::Assign(_) | Stmt::AugAssign(_) | Stmt::AnnAssign(_) => "an assignment",
        Stmt::For(_) => "`for`",
        Stmt::While(_) => "`while`",
        Stmt::If(_) => "`if`",
        Stmt::Let(_) => "`let`",
        Stmt::With(_) => "`with`",
        Stmt::Match(_) => "`match`",
        Stmt::Raise(_) => "`raise`",
        Stmt::Try(_) => "`try`",
        Stmt::Assert(_) => "`assert`",
        Stmt::Import(_) | Stmt::ImportFrom(_) => "an import",
        Stmt::Global(_) => "`global`",
        Stmt::Nonlocal(_) => "`nonlocal`",
        Stmt::Expr(_) => "an expression statement",
        Stmt::Pass(_) => "`pass`",
        Stmt::Break(_) => "`break`",
        Stmt::Continue(_) => "`continue`",
        Stmt::IpyEscapeCommand(_) => "an ipython escape",
    }
}

/// whether this module evaluates the annotations it writes
///
/// `from __future__ import annotations` makes every one of them a string that nothing
/// evaluates until something asks — so naming a class in a signature is not a *read* of
/// it, and a module written that way keeps compiling classes a module without it would
/// have to turn down
fn annotations_are_evaluated(suite: &[Stmt]) -> bool {
    !suite.iter().any(|statement| {
        matches!(statement, Stmt::ImportFrom(import)
            if import.module.as_ref().is_some_and(|module| module.as_str() == "__future__")
                && import.names.iter().any(|alias| alias.name.as_str() == "annotations"))
    })
}

/// whether this decorator was written with an `@`
///
/// basedpython's class and function *modifiers* — `sealed`, `static`, `data class` and
/// the rest — reach the ast as decorators with no `@` in front of them, which is the
/// only thing that tells the two apart. the transpiler settles them by the same test.
///
/// this matters more here than anywhere: a decorator becomes a **name looked up in the
/// module namespace at init**, and a modifier has no such name. `static def m` compiled
/// to `By_ApplyDecorator(dict, "m", "static")` and the whole extension then failed to
/// import with `NameError: name 'static' is not defined`
fn is_written_decorator(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    decorator: &ast::Decorator,
) -> bool {
    let source = ruff_db::source::source_text(db, model.file());
    source
        .as_bytes()
        .get(usize::from(decorator.range().start()))
        .copied()
        == Some(b'@')
}

/// what a class decorator means to the native build
///
/// a written `@` decorator is applied to the *namespace entry* after the type is
/// installed, exactly as the class statement would have; [`decorator_path`] says which
/// expressions still mean there what they meant where the `class` stood. a *modifier* is
/// a bare name and never anything else, which is why the two questions are asked in this
/// order
fn class_modifier(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    decorator: &ast::Decorator,
) -> Lowered<Modifier> {
    if is_written_decorator(db, model, decorator) {
        return decorator_path(&decorator.expression).map(Modifier::Written);
    }
    let Expr::Name(name) = &decorator.expression else {
        return Err(Decline::new(
            "only a plain-name class modifier is lowered yet",
        ));
    };
    match name.id.as_str() {
        "data_class" | "frozen_data_class" => Ok(Modifier::DataClass),
        // erased by the transpiler, so the interpreted twin carries nothing either.
        // `sealed` grows a `__sealed_members__` tuple, but the module body the
        // fallback runs is what writes it
        "abstract" | "open" | "sealed" | "public" => Ok(Modifier::Erased),
        // `final` becomes `@final` from `typing`, which returns its argument — the
        // one class decorator whose result is provably the class it was handed
        "final" => Ok(Modifier::Apply(Decorator::name("final"))),
        // not a modifier at all: the parser leaves a construct marker in the same place,
        // and the class statement carrying it is only what that construct desugars to.
        // the rest of the construct is built around the class — an enum's variant types
        // and the names on the enum that reach them, an extension's members on a type
        // that is not this one — and an emitted type stands in for the class alone. it
        // replaces the twin's namespace entry, so everything the twin built around the
        // twin's class is left pointing at a class nothing reaches any more. measured on
        // `enum class`: the payload form raises `AttributeError` at the first variant
        // construction, and the all-unit form answers with bare objects carrying neither
        // `name` nor `value` and no error anywhere
        marker if let Some(keyword) = helpers::synthetic_class_marker_keyword(marker) => {
            Err(Decline::new(format!(
                "`{keyword}` is a construct this class statement only stands for, and an emitted type standing in for the class alone would not carry the rest of it"
            )))
        }
        // `private` renames the class: that is a rename rather than a decorator, and the
        // emitted type would answer to the wrong name
        _ => Err(Decline::new(
            "this class modifier changes what the class is, which an emitted type cannot follow",
        )),
    }
}

/// the standard-library decorators that hand back the very function they were given,
/// having done nothing to it but write one attribute, each paired with the module it is
/// written in
///
/// `typing.override` and `typing.final` set `__override__` and `__final__`, swallowing
/// the error an object that takes no attributes raises; `abc.abstractmethod` sets
/// `__isabstractmethod__`. the `typing_extensions` spellings are the `typing` functions
/// themselves on every version this compiler targets, and the same body where they are
/// not. so everything one of these did to a function is in that function's `__dict__`,
/// and a class can publish its compiled method with the dict copied across — see
/// [`Decorator::marks_only`]
///
/// the module is half of the entry for the reason [`FRAME_WALKERS`] gives: `final` and
/// `override` are names a module may bind to something of its own
const MARKING_DECORATORS: &[(&str, &str)] = &[
    ("typing", "override"),
    ("typing_extensions", "override"),
    ("typing", "final"),
    ("typing_extensions", "final"),
    ("abc", "abstractmethod"),
];

/// whether `decorator` resolves to one of [`MARKING_DECORATORS`]
///
/// resolved rather than read: `@override` is only the stdlib's where the name is bound to
/// it, and `@typing.override` names it under a spelling of its own. a *modifier* is a
/// language keyword the transpiler writes out as one of these under its own import, and is
/// asked the same question of what it resolves to
fn marks_only(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    decorator: &ast::Decorator,
) -> bool {
    if forwards_to_an_implementation(db, model, decorator) {
        return false;
    }
    let env = &model.program_environment();
    let Some(resolved) = decorator.expression.inferred_type(model) else {
        return false;
    };
    MARKING_DECORATORS.iter().any(|(module, name)| {
        ty_python_semantic::basedpython_module_symbol(db, env, module, name) == Some(resolved)
    })
}

/// whether `decorator` is the `abstract` keyword of a non-stub `.by` module, which on a method
/// the transpiler writes as `_by_abstract` over `abstractmethod`: the class holds a wrapper that
/// reads the member through to an implementation later in the mro, not the function it marked
fn forwards_to_an_implementation(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    decorator: &ast::Decorator,
) -> bool {
    let file = model.file();
    !is_written_decorator(db, model, decorator)
        && matches!(&decorator.expression, Expr::Name(name) if name.id.as_str() == "abstract")
        && file.source_type(db).is_basedpython()
        && !file.is_stub(db)
}

/// the same for a function or a method
///
/// the modifier mapping is the transpiler's: each of these becomes the named python
/// decorator in the interpreted twin, and the fallback preamble is what binds the name —
/// so looking it up in the module namespace at init finds exactly what the twin used
fn function_modifier(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    decorator: &ast::Decorator,
) -> Lowered<Modifier> {
    // an attribute standing here that no source wrote is the marker the parser leaves on
    // a basedpython accessor block's `set`, and it stands for what the twin has there: a
    // `@value.setter` rooted at the name the class body bound. so it is read as the
    // written one, and the same check turns it down where the group it belongs to was not
    // folded — every other marker the parser makes is a bare name
    if is_written_decorator(db, model, decorator) || decorator.expression.is_attribute_expr() {
        return decorator_path(&decorator.expression).map(Modifier::Written);
    }
    let Expr::Name(name) = &decorator.expression else {
        return Err(Decline::new("only a plain-name modifier is lowered yet"));
    };
    match name.id.as_str() {
        "static" => Ok(Modifier::Apply(Decorator::name("staticmethod"))),
        "classmethod" => Ok(Modifier::Apply(Decorator::name("classmethod"))),
        "abstract" => Ok(Modifier::Apply(Decorator::name("abstractmethod"))),
        "final" => Ok(Modifier::Apply(Decorator::name("final"))),
        "override" => Ok(Modifier::Apply(Decorator::name("override"))),
        // the marker on an accessor block's `get`, which the transpiler writes out as
        // the `@property` it means. a group `property_groups` folded has its halves'
        // decorators taken off before this ever matters; one it left standing — a class
        // written with a keyword — is then decorated at init exactly as a hand-written
        // `@property` under the same keyword is
        "__property__" => Ok(Modifier::Apply(Decorator::name("property"))),
        // none reaches the interpreted twin as a decorator
        "open" | "public" | "required" => Ok(Modifier::Erased),
        // `private` mangles the name the definition is bound under, which is a
        // rename rather than a decorator
        _ => Err(Decline::new(
            "this modifier changes what the definition is bound as, not what it is",
        )),
    }
}

/// the class a class extends
///
/// a name this module does not emit is still lowerable, however many of them: the type
/// is built on whatever they resolve to at module init, python works out the mro and
/// which of them owns the layout, and this class declares none of its own.
///
/// two things are not lowerable. a base that is not a name at all — a subscript like
/// `Generic[T]` is not a value to look up. and one of *ours* that lays out fields
/// standing beside one that is not, because the layout would have to be inherited from
/// the outside and laid out here at the same time
fn base_class(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
    class: &ast::StmtClassDef,
    layouts: &Layouts,
) -> Lowered<Option<ClassBase>> {
    let Some(arguments) = &class.arguments else {
        return Ok(None);
    };
    // a keyword goes to the metaclass, which only the construction *through* one can
    // reach — and that construction takes a base tuple however short. so a keyword makes
    // the bases external even when none were written: python supplies `(object,)` for an
    // empty one itself, the same as `type("C", (), ns)` does
    let keyed = !arguments.keywords.is_empty();
    // what each base written as a plain name stands for — see `base_stands_for`
    let named: Vec<Option<&str>> = arguments
        .args
        .iter()
        .map(|base| match base {
            Expr::Name(name) => base_stands_for(suite, name.id.as_str()).map(Some),
            _ => Ok(None),
        })
        .collect::<Lowered<Vec<_>>>()?;
    match (arguments.args.as_ref(), named.as_slice()) {
        ([], _) if keyed => Ok(Some(ClassBase::External(Vec::new()))),
        ([], _) => Ok(None),
        // `class C(object)` is what `class C:` already is — the base adds no storage
        // and no members, so there is nothing to lay out and nothing to inherit.
        // resolved rather than matched by name, because a module may bind `object`
        // to something else entirely
        ([base], _) if !keyed && is_builtin_object(db, env, model, base, layouts) => Ok(None),
        // a keyword is no reason to turn such a base down. only a class placing storage
        // of its own needs the spec a keyword has nowhere to sit in, and that is asked
        // where the fields are known — see `spec_built_where_needed`. one that places
        // none is built by calling its metaclass on this very base, which is what the
        // keyword names
        ([Expr::Name(_)], [Some(name)]) if layouts.contains_key(name) => {
            Ok(Some(ClassBase::InModule((*name).to_string())))
        }
        // more than one base: python works out the mro and which of them owns the
        // layout, and this class declares none of its own. one of *ours* may stand
        // among them so long as it lays nothing out — it is in the module namespace by
        // the time this class is built, so it resolves like any other name, and having
        // no fields it asks for no room this class does not control
        (bases, named) => {
            let mut paths = Vec::with_capacity(bases.len());
            for (base, name) in bases.iter().zip(named) {
                if let Some(name) = name
                    && let Some(fields) = layouts.get(name)
                {
                    laid_out_beside_another(fields)?;
                }
                let path = match name {
                    Some(name) => (*name).to_string(),
                    None => match dotted_path(base) {
                        Some(path) => path,
                        None => {
                            return Err(Decline::new(
                                "only a name or a dotted name is lowered as a base class yet",
                            ));
                        }
                    },
                };
                if !external_base_resolves(model, base) {
                    return Err(Decline::new(
                        "a base out of this module needs to resolve to a class",
                    ));
                }
                if base_is_special_form(model, base) {
                    return Err(Decline::new(
                        "a typing special form builds the class itself, and what it builds is not a layout",
                    ));
                }
                paths.push(path);
            }
            Ok(Some(ClassBase::External(paths)))
        }
    }
}

/// refuse a base this module lays out with `fields`, standing among several bases
///
/// the layout would have to be inherited from the outside and laid out here at the same
/// time. asked of a class this module writes and of one another module derives from it,
/// which is built on this module's emitted type either way
fn laid_out_beside_another(fields: &[by_ir::function::FieldDecl]) -> Lowered<()> {
    if fields.is_empty() {
        return Ok(());
    }
    Err(Decline::new(
        "a base this module lays out cannot stand beside one it does not",
    ))
}

/// refuse a class this module lays out with `fields` where `subclass`, a class another
/// module writes over it, is one its emitted type cannot stand under
///
/// that class is built on the emitted type wherever it is built, so the questions are the
/// ones a class written over it in this module is asked about the base it stands on: that
/// it stands beside no other base, and that its body binds nothing under a field's name. a
/// value, a method, a `property` or a slot of that name stands in the subclass ahead of
/// the descriptor the field publishes. this class's compiled code asks the instance's type
/// before it reaches a field at its offset, and reads and writes an instance whose type
/// answers the name with anything else through the attribute, so such a name is honoured
/// however it got there: one put on the subclass after its statement, or by a decorator, a
/// metaclass or an `__init_subclass__`, is left to that. one the subclass's body binds is
/// read here, and the class is left interpreted for it rather than reached through the
/// attribute for every instance of the subclass:
///
/// ```python
/// class Prop(Base):          # in another module, over `Base`, which assigns `self.x`
///     @property
///     def x(self) -> int:    # python runs the setter from `Base.__init__`
///         return 10
/// ```
fn stands_under(
    fields: &[by_ir::function::FieldDecl],
    subclass: &ast::StmtClassDef,
) -> Lowered<()> {
    if subclass.bases().len() > 1 || subclass.bases().iter().any(Expr::is_starred_expr) {
        laid_out_beside_another(fields)?;
    }
    if fields.is_empty() {
        return Ok(());
    }
    let mut names = Vec::new();
    nested_bindings(&subclass.body, &mut names).map_err(|_| {
        Decline::new("its body binds what cannot be read off it, and one may be a field's name")
    })?;
    names.extend(walrus_bindings(&subclass.body));
    if let Some(value) = declared_slots(subclass) {
        names.extend(slot_names(value)?);
    }
    for name in names {
        if fields
            .iter()
            .any(|field| field.name == mangled(Some(&subclass.name), name))
        {
            return Err(Decline::new(format!(
                "its body binds `{name}`, which stands ahead of the field of that name this class lays out"
            )));
        }
    }
    Ok(())
}

/// the name a base written as a plain name stands for in this module's own namespace
///
/// every question asked about a base is asked of the *name*: whether this module lays it
/// out, whether it stands beside one that does, and what the emitted module looks up at
/// import. a module-level alias answers all three about a name that is not the class.
///
/// an emitted type is put in the namespace under the class's **own** name as it is
/// built, and an alias is carried over to it only once every class has been built — so
/// `Alias = Root` left `class C(Alias)` built on the interpreted definition while
/// `m.Root` was the emitted type, and `isinstance(C(), Root)` answered `False` where the
/// interpreter says `True`. the layout gates missed it for the same reason:
/// `class C(Alias, ABC)` compiled where `class C(Root, ABC)` is refused.
///
/// only a name the module body binds exactly once, to another plain name, is followed,
/// and only as far as a class this module writes. a chain that leaves the module is left
/// where it was written: swapping one name the body may rebind for another buys nothing,
/// and both stand for the same object at import.
///
/// a name bound twice stands for whichever binding ran last rather than the one the
/// class statement saw, which is a question about order that a name cannot answer — so
/// where any of those bindings is a class this module writes, the class declines
fn base_stands_for<'a>(suite: &'a [Stmt], written: &'a str) -> Lowered<&'a str> {
    let mut current = written;
    // bounded the way the base walks are: an alias chain cannot reach a name twice
    // without being a cycle, and a cycle would otherwise spin here rather than settle
    for _ in 0..=suite.len() {
        if class_written(suite, current).is_some() {
            return Ok(current);
        }
        match module_binding(suite, current) {
            Bound::Loose => return Ok(written),
            Bound::Alias(next) => current = next,
            Bound::Contested => {
                return Err(Decline::new(
                    "a base the module binds more than once stands for the class bound last, not the one it was built on",
                ));
            }
        }
    }
    Ok(written)
}

/// what this module's own body binds a base name to
enum Bound<'a> {
    /// nothing here says, so the name stands for itself — an import, or a value no
    /// class of this module's is behind
    Loose,
    /// the one module-level `name = other`
    Alias(&'a str),
    /// bound more than once, and a class this module writes is one of them
    Contested,
}

fn module_binding<'a>(suite: &'a [Stmt], name: &str) -> Bound<'a> {
    let mut aliases = Vec::new();
    let mut bindings = 0usize;
    for statement in suite {
        let value = match statement {
            Stmt::Assign(assign) => match assign.targets.as_slice() {
                [Expr::Name(target)] if target.id.as_str() == name => Some(assign.value.as_ref()),
                // a name among several targets is bound here too, so it counts as a
                // binding even though this one does not say what to
                targets if targets.iter().any(|target| binds_name(target, name)) => None,
                _ => continue,
            },
            // an annotation with no value binds nothing at all
            Stmt::AnnAssign(assign) => match assign.target.as_ref() {
                Expr::Name(target) if target.id.as_str() == name => match &assign.value {
                    Some(value) => Some(value.as_ref()),
                    None => continue,
                },
                _ => continue,
            },
            _ => continue,
        };
        bindings += 1;
        if let Some(Expr::Name(value)) = value {
            aliases.push(value.id.as_str());
        }
    }
    match (bindings, aliases.as_slice()) {
        (1, [alias]) => Bound::Alias(alias),
        _ if aliases
            .iter()
            .any(|alias| class_written(suite, alias).is_some()) =>
        {
            Bound::Contested
        }
        _ => Bound::Loose,
    }
}

/// whether an assignment target binds this name anywhere inside it
fn binds_name(target: &Expr, name: &str) -> bool {
    match target {
        Expr::Name(target) => target.id.as_str() == name,
        Expr::Tuple(tuple) => tuple.iter().any(|element| binds_name(element, name)),
        Expr::List(list) => list.iter().any(|element| binds_name(element, name)),
        Expr::Starred(starred) => binds_name(&starred.value, name),
        _ => false,
    }
}

/// the keyword arguments a class header carries, as the emitter needs them
///
/// the values are evaluated in the module scope at class-definition time, which at
/// import is what the module namespace holds — so a name, or a chain of attributes on
/// one, is resolved exactly the way a base is. a literal is emitted where it stands.
/// anything else would need the expression itself lowered into module init
fn class_keywords(class: &ast::StmtClassDef) -> Lowered<Vec<ClassKeyword>> {
    let Some(arguments) = &class.arguments else {
        return Ok(Vec::new());
    };
    let mut keywords = Vec::with_capacity(arguments.keywords.len());
    for keyword in &arguments.keywords {
        let Some(name) = &keyword.arg else {
            return Err(Decline::new("`**` in a class header is not lowered yet"));
        };
        let value = match &keyword.value {
            Expr::BooleanLiteral(literal) => KeywordValue::Bool(literal.value),
            Expr::NoneLiteral(_) => KeywordValue::None,
            Expr::StringLiteral(literal) => KeywordValue::Str(literal.value.to_string()),
            Expr::NumberLiteral(literal) => match &literal.value {
                ast::Number::Int(value) => match value.as_i64() {
                    Some(value) => KeywordValue::Int(value),
                    None => {
                        return Err(Decline::new(
                            "only a machine integer class keyword is lowered yet",
                        ));
                    }
                },
                _ => {
                    return Err(Decline::new(
                        "only an integer number class keyword is lowered yet",
                    ));
                }
            },
            value => match dotted_path(value) {
                Some(path) => KeywordValue::Path(path),
                None => {
                    return Err(Decline::new(
                        "only a name, a dotted name or a literal is lowered as a class keyword yet",
                    ));
                }
            },
        };
        keywords.push(ClassKeyword {
            name: name.to_string(),
            value,
        });
    }
    Ok(keywords)
}

/// whether this base expression is the builtin `object`
///
/// the name has to be resolved rather than matched, because a module may bind
/// `object` to a class of its own — and taking that for the builtin would give the
/// subclass the wrong base entirely
fn is_builtin_object(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    base: &Expr,
    layouts: &Layouts,
) -> bool {
    let Expr::Name(name) = base else {
        return false;
    };
    if name.id.as_str() != "object" || layouts.contains_key("object") {
        return false;
    }
    // and it has to *be* a class: an unresolved name is gradual, and a gradual base
    // says nothing about what it brings
    base.inferred_type(model)
        .is_some_and(|ty| !ty.is_dynamic() && mapper::map_type(db, env, ty).is_ok())
}

/// whether `expr` is the builtin function called `name`
///
/// python resolves a name local → enclosing → global → builtins, and only the last of
/// those steps reaches a builtin. so the name is *resolved* rather than matched: a
/// module that writes its own `def globals()` has bound the name itself, and
/// `from builtins import len as globals` binds a builtins function under a name that
/// is not its own. what settles both is the definition — the file it is written in,
/// and the identifier it is written under — so both are asked
fn is_builtin_function(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    expr: &Expr,
    name: &str,
) -> bool {
    defined_as(db, env, model, expr, name).is_some_and(|file| builtins_file(db, env) == Some(file))
}

/// whether `expr` is a function written under the identifier `name`, and the file it
/// is written in
///
/// resolving rather than matching is the whole point: what a *call site* spells says
/// nothing, because `from sys import _getframe as f` reaches the same function under
/// another name and a module of one's own can bind `globals` to anything. the
/// definition's own identifier is what the question is really about, so that is what
/// is read
fn defined_as(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    expr: &Expr,
    name: &str,
) -> Option<ruff_db::files::File> {
    let definition = expr
        .inferred_type(model)
        .and_then(|ty| ty.definition(db, env))?;
    if !matches!(definition, TypeDefinition::Function(_)) {
        return None;
    }
    // the *focus* range, which is the identifier a `def` was written under
    let defined = definition.focus_range(db)?;
    let source = ruff_db::source::source_text(db, defined.file());
    let range = defined.range();
    (source
        .as_str()
        .get(usize::from(range.start())..usize::from(range.end()))
        == Some(name))
    .then(|| defined.file())
}

/// the file `builtins` is written in
///
/// asked for through `object` rather than by path, because a path would have to know
/// which extension the stub carries and which typeshed it came from, while `object`
/// is a builtin whose home ty already resolves
fn builtins_file(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
) -> Option<ruff_db::files::File> {
    Some(
        KnownClass::Object
            .to_instance(db, env)
            .definition(db, env)?
            .focus_range(db)?
            .file(),
    )
}

/// the standard-library functions whose answer is about the frame of whoever called
/// them, each paired with the module it is written in — see [`Lowering::a_frame_walk`]
///
/// the module is half of the entry because a name on its own is not an identity:
/// `stack` and `currentframe` are short names any module may bind to something of its
/// own, and refusing one of those would cost a compiled function for nothing.
///
/// `warnings.warn` is not here. it walks frames too, but it is filled in rather than
/// refused — see [`Lowering::a_warning`]. neither is a function that only ever walks a
/// frame it was *handed*, such as `inspect.getouterframes`: the frame it is given came
/// from a walk of its own, and that walk is what this refuses.
///
/// the `traceback` entries all take an optional frame to start from, and a call that
/// passes one has no need of a frame of its own. they are refused anyway, because a
/// frame to pass has to have been obtained somewhere and every way of obtaining one is
/// already on this list
const FRAME_WALKERS: &[(&str, &str)] = &[
    ("sys", "_getframe"),
    ("sys", "_getframemodulename"),
    ("inspect", "currentframe"),
    ("inspect", "stack"),
    ("traceback", "extract_stack"),
    ("traceback", "format_stack"),
    ("traceback", "print_stack"),
    ("traceback", "walk_stack"),
];

/// the file `warnings.warn` is written in
///
/// asked for through the `warnings` namespace rather than by path, for the reason
/// [`builtins_file`] gives — and the answer is *not* the file `warnings` itself is,
/// because `warnings` re-exports `warn` from `_warnings`, the C accelerator. what a
/// call site resolves to is that definition, so that is what has to be compared
fn warnings_warn_file(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
) -> Option<ruff_db::files::File> {
    Some(
        ty_python_semantic::basedpython_warnings_symbol(db, env, "warn")?
            .definition(db, env)?
            .focus_range(db)?
            .file(),
    )
}

/// a base written as a name, or as a chain of attributes on one, as a dotted path
///
/// `Exception` and `os.PathLike` are both reachable from the module namespace at
/// import; a subscript like `Generic[T]` is not a value to look up at all
fn dotted_path(base: &Expr) -> Option<String> {
    match base {
        Expr::Name(name) => Some(name.id.to_string()),
        Expr::Attribute(attribute) => Some(format!(
            "{}.{}",
            dotted_path(&attribute.value)?,
            attribute.attr
        )),
        _ => None,
    }
}

/// whether a base this module does not emit resolves to a class at all
///
/// a gradual base says nothing about what it brings — not its layout and not its
/// metaclass — so a type cannot be built on one
fn external_base_resolves(model: &SemanticModel<'_>, base: &Expr) -> bool {
    base.inferred_type(model).is_some_and(|ty| !ty.is_dynamic())
}

/// whether a base is one of typing's special forms rather than a class
///
/// `class Point(NamedTuple)` does not mean "a class deriving from `NamedTuple`". the
/// special form is machinery: python reads the annotations in the body and builds a
/// `tuple` subclass with `_fields`, a generated `__new__` and a fixed arity, none of which
/// a layout can describe. and the result is an ordinary `type` over `tuple`, so nothing
/// downstream refuses it the way a `TypedDict`'s own metaclass is refused — it was emitted
/// as a class with **no fields at all**, which built, imported, and answered
/// `Point(1, "x")` with a `TypeError` while `Point()` succeeded
fn base_is_special_form(model: &SemanticModel<'_>, base: &Expr) -> bool {
    matches!(
        base.inferred_type(model),
        Some(ty_python_semantic::types::Type::SpecialForm(_))
    )
}

/// the first base whose metaclass is not `type`, said as the tail of a decline —
/// which base it is and what it has instead
///
/// a class built from a type spec gets `type` as its own metaclass, so a base with
/// another one is a conflict python rejects. only a class **appending storage** to its
/// base needs the spec — one that adds no fields is built through its metaclass
/// instead — so this is what decides whether such a class can be compiled at all.
/// typeshed does not always record a metaclass, and an unrecorded one reads as `type`
/// here; the emitted module tests the bases again at import for that reason
///
/// what it found is named rather than only what it wanted, because the two are not the
/// same question and the answer decides what to do next. `abc.ABCMeta` is nearly the
/// whole of this over the standard library — an `io` abstract base under a class that
/// keeps a buffer of its own — and cpython refuses that outright from 3.14, where
/// `PyType_FromSpecWithBases` over such a base raises `TypeError: Metaclasses with
/// custom tp_new are not supported`. so a report saying `ABCMeta` is a report saying
/// "not without a construction other than a type spec", which the fixed wording was not
///
/// the answer is the *stub's*, and for the `io` family the stub and the interpreter
/// disagree: typeshed writes `TextIOWrapper(TextIOBase, ...)`, so its metaclass reads
/// as `ABCMeta`, while `io.py` only calls `TextIOBase.register(TextIOWrapper)` and the
/// runtime type keeps plain `type`. naming the metaclass is what makes that visible in
/// the report at all
///
/// a base that is not a class gets said so rather than given a metaclass it never had.
/// a module ending its own import on the platforms it does not serve — `raise
/// ImportError('win32 only')` — leaves everything below unreachable, and a base named
/// there settles on nothing; `asyncio`'s windows modules are the whole of that here
fn base_with_another_metaclass(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    class: &ast::StmtClassDef,
) -> Option<String> {
    class
        .arguments
        .iter()
        .flat_map(|arguments| arguments.args.iter())
        .find_map(|base| {
            let named =
                dotted_path(base).map_or_else(|| "a base".to_string(), |path| format!("`{path}`"));
            let Some(ty) = base.inferred_type(model) else {
                return Some(format!("{named} has no inferred type to read one off"));
            };
            if ty.has_default_metaclass(db) {
                return None;
            }
            if !ty.is_class_object(db) {
                return Some(format!("{named} is not a class the types settle on"));
            }
            Some(match ty.metaclass_name(db) {
                Some(metaclass) => format!("{named} has `{metaclass}`"),
                None => format!("{named} has one that does not settle on a class"),
            })
        })
}

/// whether a method of `class` stores an attribute on its own receiver through
/// `setattr`
///
/// the layout is the whole of an emitted instance — there is no `__dict__` behind it —
/// so an attribute has to be one of the fields, and the fields are the attributes the
/// body is seen to assign. `setattr` names its attribute as a *value*, which no layout
/// can record, so a class doing it would be emitted without somewhere to put what it
/// stores. leaving the class interpreted is the only answer that keeps the invariant.
///
/// the name is matched rather than resolved because the answer is a decline either way:
/// a module that binds `setattr` to something else loses a layout it might have had,
/// and never gains an instance that cannot hold its own attributes
fn stores_through_setattr(class: &ast::StmtClassDef) -> bool {
    struct Scan<'a> {
        receiver: &'a str,
        found: bool,
    }

    impl<'a> ast::visitor::Visitor<'a> for Scan<'_> {
        fn visit_expr(&mut self, expr: &'a Expr) {
            if let Expr::Call(call) = expr
                && let Expr::Name(callee) = call.func.as_ref()
                && callee.id.as_str() == "setattr"
                && let Some(Expr::Name(target)) = call.arguments.args.first()
                && target.id.as_str() == self.receiver
            {
                self.found = true;
            }
            ast::visitor::walk_expr(self, expr);
        }
    }

    class.body.iter().any(|statement| {
        let Stmt::FunctionDef(method) = statement else {
            return false;
        };
        let Some(receiver) = slot_zero(&method.parameters) else {
            return false;
        };
        let mut scan = Scan {
            receiver: receiver.parameter.name.as_str(),
            found: false,
        };
        ast::visitor::walk_body(&mut scan, &method.body);
        scan.found
    })
}

/// what a class's layout is decided against beyond its own `class` statement
///
/// module-wide readings, all of them about what the *rest* of the module does: the
/// body a base is resolved in, the definitions that body goes on running below, the
/// attributes a `del` anywhere in it names, and the names whose first read can import a
/// module
#[derive(Clone, Copy)]
struct ModuleFacts<'a> {
    suite: &'a [Stmt],
    watched: &'a BTreeSet<&'a str>,
    deleted: &'a HashSet<String>,
    lazily_bound: &'a HashSet<String>,
}

/// the declared fields of a class, or a decline explaining why it has no layout
fn class_fields(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    class: &ast::StmtClassDef,
    layouts: &Layouts,
    module: ModuleFacts<'_>,
) -> Lowered<Vec<by_ir::function::FieldDecl>> {
    let ModuleFacts {
        suite,
        watched,
        deleted,
        ..
    } = module;
    if stores_through_setattr(class) {
        return Err(Decline::new(
            "a `setattr` on the receiver names its attribute at runtime",
        ));
    }
    let (is_data, applied) = class_modifiers(db, model, class)?;
    let wrote_a_decorator = applied.iter().any(|(_, written)| *written);
    // an accessor block's storage is the one class-body declaration whose initialiser the
    // twin writes in `__init__` rather than binding to the class, so it is lowered as a
    // field default further down. two shapes have no way to reach that: a `data class`
    // takes a constructor parameter per annotation, and storage is a name no source
    // spelled; and a class with a written `__init__` is initialised by running that one,
    // which is not where the twin's injected write went
    let storage = accessor_storage_defaults(db, model, class);
    if let Some((target, _)) = storage.first() {
        let written = target.id.as_str().trim_start_matches('_');
        if is_data {
            return Err(Decline::new(format!(
                "the accessor block for `{written}` gives its storage an initialiser, which a data class would take as a constructor parameter"
            )));
        }
        if class.body.iter().any(|statement| {
            matches!(statement, Stmt::FunctionDef(method) if method.name.as_str() == "__init__")
        }) {
            return Err(Decline::new(format!(
                "the accessor block for `{written}` gives its storage an initialiser, which the twin writes at the top of an `__init__` this class runs as it stands"
            )));
        }
    }
    // this class's own decorators are applied at init and taken out of the twin's source,
    // so the module body must not reach the class in the window between the twin's
    // `class` statement and init — everything it bound in that window keeps the
    // definition nothing had decorated yet.
    //
    // it is asked *here*, where a layout is decided, rather than where the class is
    // lowered. a class that keeps its layout and then declines is one every other class
    // has already been lowered against — `Trace` holds a `Traceback`, so `Trace` declines
    // for a layout that is no longer there, and so does everything holding a `Trace`.
    // refusing the layout instead leaves the class an ordinary object to the rest of the
    // module, which is what a declining class is
    decorator_effects_stay_unseen(watched, class.name.as_str(), wrote_a_decorator)?;
    let base = base_class(db, env, model, suite, class, layouts)?;

    // a subclass's struct *begins* with its base's fields, in the same order and
    // unchanged, so a pointer to one is a valid pointer to the other — which is what
    // python's own single-inheritance layout rule requires. an inherited field keeps
    // whether it is optional along with its representation, because the presence byte
    // that answers it is part of what the base laid out
    let inherited: Vec<by_ir::function::FieldDecl> = base
        .as_ref()
        .and_then(ClassBase::in_module)
        .and_then(|base| layouts.get(base))
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    // the inherited ones come first and nothing after that removes or reorders one, so
    // what this class adds of its own is whatever the field passes left past them
    let taken = inherited.len();
    let mut defaults = class_level_defaults(class, is_data);
    // storage is not one of those: the twin binds nothing under this name, so a field
    // standing behind a class-level value would answer a read the twin's class refuses
    for (target, _) in &storage {
        defaults.remove(&mangled(Some(&class.name), target.id.as_str()));
    }
    let mut fields = if is_data {
        // `@dataclass` takes a base's fields from the base's *own* `__dataclass_fields__`,
        // so a base that is not itself one contributes none — while the layout inherited
        // above carries everything the base's `__init__` assigns. the two disagree by
        // exactly those attributes, and the generated constructor would then take a
        // parameter python's does not:
        //
        //     class Plain:
        //         def __init__(self): self.p = 1
        //     data class OnPlain(Plain):     # `OnPlain(1)` interpreted, `OnPlain(p, b)` here
        //         b: int
        if !inherited.is_empty()
            && !base
                .as_ref()
                .and_then(ClassBase::in_module)
                .is_some_and(|name| is_a_data_class(suite, name))
        {
            return Err(Decline::new(
                "a data class takes its base's fields from a base that is one too, and this base is not",
            ));
        }
        data_fields(db, env, model, class, layouts, inherited)?
    } else {
        // a plain class *is* its `__init__`: the fields are the attributes it gives
        // the instance, in the order it gives them, and a `__slots__` declares the
        // ones no assignment reached
        // a class declaring `__slots__` has no dict to keep a shadowing attribute in, and
        // python refuses a slot named for a method outright
        let shadowing = if declared_slots(class).is_none() {
            methods_through_bases(db, env, model, suite, class, layouts)?
        } else {
            HashSet::new()
        };
        slot_fields(
            class,
            init_fields(
                db, env, model, class, layouts, &defaults, &shadowing, inherited,
            )?,
        )?
    };
    // a name the body binds *and* `__init__` assigns is a field whose class-level value
    // is what a read answers with until the instance has one of its own. the presence
    // byte is what tells those apart, so such a field is always optional — and a `del`
    // then means the instance goes back to answering the class's value, which is what
    // python does with the entry it removes from the instance's own dict
    for (at, field) in fields.iter_mut().enumerate() {
        if !defaults.contains(&field.name) {
            continue;
        }
        // an inherited field is laid out by the class that declared it, and a subclass
        // cannot add a byte to a struct its base already fixed. so a body giving an
        // inherited field a class-level value is lowered only where the base laid that
        // byte down already — otherwise the base's own constructor would write the field
        // without ever recording that it had, and every such instance would read as
        // having nothing of its own
        if at < taken && !field.optional {
            return Err(Decline::new(format!(
                "`{}` is a class-level value for a field its base laid out with no absent state",
                field.name
            )));
        }
        field.optional = true;
        field.defaulted_by = Some(class.name.to_string());
    }
    // an accessor block's storage carries its initialiser as the field's constructor
    // default, which is what the twin's injected `self.__v = 0` amounts to. only an
    // immediate: a `[]` written there is a fresh list per instance in the twin, and one
    // value written into every instance would be the one list they all share
    for (target, value) in &storage {
        let name = mangled(Some(&class.name), target.id.as_str());
        let default = literal_value(value).ok_or_else(|| {
            Decline::new(format!(
                "the accessor block for `{}` gives its storage an initialiser that is not an immediate, and the twin evaluates that one per instance",
                target.id.as_str().trim_start_matches('_')
            ))
        })?;
        match fields.iter().position(|field| field.name == name) {
            // a base laid the field out and its own constructor fills it. writing this
            // class's value over the top would need a constructor that runs after the
            // base's, which a class with no `__init__` of its own does not have
            Some(at) if at < taken => {
                return Err(Decline::new(format!(
                    "`{name}` is an accessor block's storage over a field its base laid out"
                )));
            }
            Some(at) => {
                let field = &mut fields[at];
                field_default_stands(&name, Some(&default), &field.ty)?;
                field.default = Some(default);
                field.optional = false;
            }
            // a `let` whose getter only reads the storage has no write to it anywhere, so
            // nothing has declared the field yet
            None => {
                let ty = target.inferred_type(model).ok_or_else(|| {
                    Decline::new("an accessor block's storage has no inferred type")
                })?;
                let ty = map_type_with(db, env, ty, layouts)?;
                field_default_stands(&name, Some(&default), &ty)?;
                fields.push(by_ir::function::FieldDecl {
                    cell: false,
                    name,
                    ty,
                    default: Some(default),
                    optional: false,
                    defaulted_by: None,
                });
            }
        }
    }
    // a class that adds no field of its own keeps what its base keeps, at the offsets
    // the base laid them out, reached through the descriptors the base published — so
    // there is no region past the base's instance for it to own, and none of the three
    // slots that would reach one. it is built the way any other class with no storage of
    // its own is, and what it declares here is the same nothing.
    //
    // a body that rebinds an inherited field's class-level value is the exception: the
    // value is published by whichever class declares the field, so a class overriding one
    // has to declare it too or the base's value would be the only one there is
    let rebinds_a_default = fields
        .iter()
        .any(|field| field.defaulted_by.as_deref() == Some(class.name.as_str()));
    let fields = if fields.len() == taken
        && !rebinds_a_default
        && appends_past_a_base_of_ours(db, env, model, suite, base.as_ref(), layouts)
    {
        Vec::new()
    } else {
        spec_built_where_needed(db, env, model, suite, class, base.as_ref(), layouts, fields)?
    };
    // an instance of a class over `type` is itself a class, and what a method assigns on it
    // goes through `type`'s own `__setattr__` into that class's namespace, where every
    // instance of it reads the value: `cls.tag = "meta"` in a metaclass's `__init__`. python
    // gives such a class no `__slots__` either, so there is no layout to keep it in
    if let Some(field) = fields.first()
        && derives_from_type(db, model, class)
    {
        return Err(Decline::new(format!(
            "`{}` is assigned on an instance of a class over `type`, which keeps it in the namespace of the class that instance is",
            field.name
        )));
    }
    metaclass_carries_the_body(db, model, class, base.as_ref(), layouts)?;
    runs_no_written_init_subclass(suite, class, base.as_ref(), layouts)?;
    leaves_subclasses_to_generic(class)?;
    finalizer_reaches_a_dealloc_of_ours(class, base.as_ref())?;
    let mut fields =
        presence_where_a_finalizer_reads(db, env, model, suite, layouts, class, fields);
    for field in &mut fields {
        if deleted.contains(&field.name) {
            field.optional = true;
        }
    }
    Ok(fields)
}

/// whether `class` has `type` in its MRO, read off the class its statement binds and, for a
/// decorated one whose name holds whatever the decorator handed back, off each base
fn derives_from_type(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    class: &ast::StmtClassDef,
) -> bool {
    ty_python_semantic::basedpython_class_type(model, class)
        .is_some_and(|ty| ty.is_subclass_of_type(db))
        || class.bases().iter().any(|base| {
            base.inferred_type(model)
                .is_some_and(|ty| ty.is_subclass_of_type(db))
        })
}

/// refuse a class where a field and a method of the class, or of a base of ours, share a
/// name
///
/// python answers an attribute the instance holds before a function its class holds
/// under the same name, and the function where the instance holds none:
///
/// ```python
/// class Encoder:
///     def __init__(self, default=None):
///         if default is not None:
///             self.default = default
///
///     def default(self, o): ...
///
///     def encode(self, o):
///         return self.default(o)   # the one it was handed, or the method
/// ```
///
/// a layout field's descriptor and the method table's entry would both be published under
/// the name, and a method call reaches the method by its class alone — so the call would
/// answer the method for an encoder handed a `default`, and a read the field's absence for
/// one handed nothing. a `property` is not among these: an assignment to one runs its
/// setter, and a field beside one is refused where properties are gathered
#[expect(
    clippy::too_many_arguments,
    reason = "one call site, and the base chain is resolved the way the layout resolves it"
)]
fn no_field_shadows_a_method(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
    class: &ast::StmtClassDef,
    layouts: &Layouts,
    fields: &[by_ir::function::FieldDecl],
    inherited: &[by_ir::function::FieldDecl],
) -> Lowered<()> {
    let mut current = Some(class);
    // a chain of classes is finite, and a cycle among them is not a program python runs
    let mut visited: HashSet<&str> = HashSet::new();
    while let Some(owner) = current
        && visited.insert(owner.name.as_str())
    {
        for statement in &owner.body {
            let Stmt::FunctionDef(method) = statement else {
                continue;
            };
            if method
                .decorator_list
                .iter()
                .any(|decorator| is_property_decorator(&decorator.expression))
            {
                continue;
            }
            let name = mangled(Some(&owner.name), method.name.as_str());
            if fields
                .iter()
                .chain(inherited)
                .any(|field| field.name == name)
            {
                return Err(Decline::new(format!(
                    "`{}` is both a method and an attribute the instance is given, and python answers the attribute where the instance holds one",
                    method.name
                )));
            }
        }
        current = match base_class(db, env, model, suite, owner, layouts)? {
            Some(ClassBase::InModule(name)) => suite.iter().find_map(|statement| match statement {
                Stmt::ClassDef(candidate) if candidate.name.as_str() == name => Some(candidate),
                _ => None,
            }),
            _ => None,
        };
    }
    Ok(())
}

/// the names this class body binds with a `def` that is not part of a `property`
///
/// each is a non-data descriptor on the class, so an instance's own attribute of the same
/// name answers before it — see [`methods_through_bases`]
fn class_method_names(class: &ast::StmtClassDef) -> HashSet<String> {
    class
        .body
        .iter()
        .filter_map(|statement| match statement {
            Stmt::FunctionDef(method)
                if !method
                    .decorator_list
                    .iter()
                    .any(|decorator| is_property_decorator(&decorator.expression)) =>
            {
                Some(mangled(Some(&class.name), method.name.as_str()))
            }
            _ => None,
        })
        .collect()
}

/// the method names of `class` and of every base of it this module lays out
///
/// an instance attribute under one of these names is kept in the instance's dict rather
/// than in a field. python answers an instance's own attribute before a function its class
/// holds, and the dict is where both the lookup and a compiled call's shadow probe look for
/// it first — a field's descriptor would stand in the class's dict under the method's name
fn methods_through_bases(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
    class: &ast::StmtClassDef,
    layouts: &Layouts,
) -> Lowered<HashSet<String>> {
    let mut names = HashSet::new();
    let mut current = Some(class);
    // a chain of classes is finite, and a cycle among them is not a program python runs
    let mut visited: HashSet<&str> = HashSet::new();
    while let Some(owner) = current
        && visited.insert(owner.name.as_str())
    {
        names.extend(class_method_names(owner));
        current = match base_class(db, env, model, suite, owner, layouts)? {
            Some(ClassBase::InModule(name)) => suite.iter().find_map(|statement| match statement {
                Stmt::ClassDef(candidate) if candidate.name.as_str() == name => Some(candidate),
                _ => None,
            }),
            _ => None,
        };
    }
    Ok(names)
}

/// whether a decorator makes a `property`, or one of the halves added to one
fn is_property_decorator(expression: &Expr) -> bool {
    match expression {
        Expr::Name(name) => name.id.as_str() == "property",
        Expr::Attribute(attribute) => {
            matches!(attribute.attr.as_str(), "setter" | "getter" | "deleter")
        }
        _ => false,
    }
}

/// whether a `__del__` this class writes is one the deallocation would ever reach
///
/// `tp_finalize` is reached from `tp_dealloc`, and the dealloc that would reach it
/// belongs to whichever class owns the instance layout. a class that extends a base is
/// freed through *that* base's, which may or may not call a finalizer at all — so the
/// cleanups would run by accident.
///
/// asked while the layouts are still settling, for the reason `metaclass_carries_the_body`
/// gives: a class turned down here leaves the layout set, so a subclass of one takes the
/// external base every declining class's subclass takes rather than being laid out on a
/// base that is never emitted and cascading behind it. `asyncio.selector_events` lost
/// every compiled definition it had that way — `_SelectorTransport` writes a `__del__`,
/// and the transport built on it dragged the event loop and ten of its generators down
fn finalizer_reaches_a_dealloc_of_ours(
    class: &ast::StmtClassDef,
    base: Option<&ClassBase>,
) -> Lowered<()> {
    if base.is_none() {
        return Ok(());
    }
    let finalizes = class.body.iter().any(|statement| {
        matches!(statement, Stmt::FunctionDef(method) if method.name.as_str() == "__del__")
    });
    if finalizes {
        return Err(Decline::new(
            "`__del__` is reached from the dealloc of the class that owns the layout, and this one extends a base",
        ));
    }
    Ok(())
}

/// whether a class only its metaclass can build carries what only the finished type
/// takes
///
/// a keyword can only reach the metaclass, and a base of ours beside one from outside
/// leaves nothing but the metaclass either. the metaclass decides what the class defines
/// from the *namespace* it is handed, so everything the class defines has to be in that
/// namespace before the call — a `@classmethod` an `EnumType` reads, an `abstractmethod`
/// mark an `ABCMeta` collects `__abstractmethods__` out of.
///
/// three kinds of member reach it, and each by its own route:
///
/// - a plain method goes in as the descriptor the method table builds
/// - a `@classmethod` or `@staticmethod` is not a decorator by the time the table is
///   built at all: [`method_binding`] takes it off the list and the entry carries
///   `METH_CLASS` or `METH_STATIC`, so `By_MethodDescriptor` puts exactly the kind of
///   descriptor an interpreted class body would have put there
/// - anything else a method still carries is taken from the *body* the interpreted
///   definition ran, the way a class-level constant is — see `By_ConstantsHeldUp`. the
///   decorator is never applied a second time, and what the body produced is by
///   definition what a `class` statement would have handed the metaclass. the price is
///   that such a method is the interpreted one
///
/// a `@property` pair is what is left. `carried_off_the_body` now writes the body's own
/// `property` into the namespace with the rest, so the metaclass does see the name — this
/// is conservatism rather than a live reason, and lifting it wants its own re-costing
/// against the sweeps.
///
/// this is asked while the layouts are still settling rather than while the body is
/// lowered, and where it turns a class down that class leaves the layout set — so a
/// subclass of one takes the same external base every other declining class's subclass
/// takes, rather than being laid out on a base that is never emitted and cascading behind
/// it. what it asks does not depend on the fields, so it sits at the end of the settling
/// where the more specific reasons the field passes give are reported first
fn metaclass_carries_the_body(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    class: &ast::StmtClassDef,
    base: Option<&ClassBase>,
    layouts: &Layouts,
) -> Lowered<()> {
    if !built_through_a_metaclass(class, base, layouts)? {
        return Ok(());
    }
    // a group `property_groups` cannot read is one `lower_class` turns the class down for
    // on its own, with a reason of its own — so the question here is only about a pair it
    // *can* read, and the error is left to the place that reports it.
    //
    // a group of *one* is asked for as left alone, because it is never a reason to turn a
    // class down: `lower_class` lowers one here too, and what the class answers with is
    // settled at import — the compiled halves where a spec built the type, and the
    // interpreted `property` the namespace carried where the metaclass built it
    if let Ok(groups) = property_groups(db, model, class, LoneGroups::LeftAlone)
        && !groups.is_empty()
    {
        return Err(Decline::new(
            "a property on a class built through its metaclass is not lowered yet",
        ));
    }
    Ok(())
}

/// whether a generic class leaves the classes python derives from it to `Generic`'s
/// `__init_subclass__`
///
/// that hook gives such a class its type parameters, and an emitted class, which `Generic` is
/// no base of, publishes one in its place. one the class wrote is handed the class instead,
/// and whether it goes on to `Generic`'s is known only as it runs:
///
/// ```python
/// class Registered[T]:
///     def __init_subclass__(cls) -> None:
///         REGISTRY.append(cls)
///
/// class Own(Registered): ...
///
/// Own[int]  # `Registered`'s type parameter, which nothing gave `Own` its own in place of
/// ```
fn leaves_subclasses_to_generic(class: &ast::StmtClassDef) -> Lowered<()> {
    if class.type_params.is_some() && class_body_binds(&class.body, "__init_subclass__") {
        return Err(Decline::new(
            "`__init_subclass__` of a generic class stands ahead of `Generic`'s, which is what gives a class derived from it its type parameters",
        ));
    }
    Ok(())
}

/// whether a class is handed to an `__init_subclass__` this module writes
///
/// the module body makes every class once, and `type.__new__` hands it to the first
/// `__init_subclass__` up its mro as it does. so the class that hook's one run was handed is
/// the one the body made, and neither construction module init has can stand in for it. a
/// type spec runs no hook at all, so a hook that kept the class it was handed — in a
/// registry, a `weakref.WeakSet`, a closure or by its `id` — holds a class the module no
/// longer publishes. calling the metaclass makes the class a second time and runs that hook
/// a second time, on a second class — so a hook keeping a registry holds both. either way
/// this one is turned down and the class the body made stands.
///
/// a hook from outside the module is only known at import, where `By_TypeThroughMetaclass`
/// asks the same question of what the bases turned out to be. this is the half the build
/// can see, and seeing it here turns the class down alone rather than the whole module at
/// import
fn runs_no_written_init_subclass(
    suite: &[Stmt],
    class: &ast::StmtClassDef,
    base: Option<&ClassBase>,
    layouts: &Layouts,
) -> Lowered<()> {
    let mut pending: Vec<&str> = base.into_iter().flat_map(ClassBase::plain_names).collect();
    let mut seen: Vec<&str> = Vec::new();
    while let Some(name) = pending.pop() {
        if seen.contains(&name) {
            continue;
        }
        seen.push(name);
        let Some(written) = class_written(suite, name) else {
            continue;
        };
        if class_body_binds(&written.body, "__init_subclass__") {
            return Err(Decline::new(
                if built_through_a_metaclass(class, base, layouts)? {
                    format!(
                        "`{name}.__init_subclass__` already ran for the class the module body made, and the metaclass would run it again on a second one"
                    )
                } else {
                    format!(
                        "`{name}.__init_subclass__` already ran for the class the module body made, and a class built from a type spec is handed to no hook"
                    )
                },
            ));
        }
        pending.extend(written.bases().iter().filter_map(|base| match base {
            Expr::Name(base) => Some(base.id.as_str()),
            _ => None,
        }));
    }
    Ok(())
}

/// whether the class written under `name` in this module carries the `data class` marker
fn is_a_data_class(suite: &[Stmt], name: &str) -> bool {
    suite.iter().any(|statement| {
        matches!(statement, Stmt::ClassDef(candidate)
        if candidate.name.as_str() == name && carries_the_data_class_marker(candidate))
    })
}

/// whether `class` carries the `data class` marker
fn carries_the_data_class_marker(class: &ast::StmtClassDef) -> bool {
    class.decorator_list.iter().any(|decorator| {
        matches!(&decorator.expression, Expr::Name(marker)
            if matches!(marker.id.as_str(), "data_class" | "frozen_data_class"))
    })
}

/// whether `class` declares `__slots__` — see `ClassIr::slots`
///
/// a `data class` does so without writing one: its twin is `@dataclass(slots=True)`
fn declares_slots(class: &ast::StmtClassDef) -> bool {
    declared_slots(class).is_some() || carries_the_data_class_marker(class)
}

/// an annotation in a `data class` body that declares something other than a field
///
/// `@dataclass` reads three annotations as instructions rather than as storage, and each
/// leaves the class with a different set of fields than the annotations alone say:
///
/// ```python
/// @dataclass
/// class C:
///     kind: ClassVar[str] = "k"   # a class attribute; not a parameter, not stored
///     seed: InitVar[int]          # handed to `__post_init__`; not stored
///     _: KW_ONLY                  # a marker; every field below it becomes keyword-only
/// ```
///
/// laying any of them out as a field is a wrong answer rather than a slow one — the
/// constructor takes an argument python does not, and `c.seed` answers where the
/// interpreted instance raises. so each is declined
fn pseudo_field_declines(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    node: &ast::StmtAnnAssign,
) -> Lowered<()> {
    // a qualifier is the head of the annotation: `ClassVar[str]` subscripts it, and a
    // bare `ClassVar` is the whole of it
    let head = match node.annotation.as_ref() {
        Expr::Subscript(subscript) => subscript.value.as_ref(),
        other => other,
    };
    if let Some(Type::SpecialForm(SpecialFormType::TypeQualifier(qualifier))) =
        head.inferred_type(model)
    {
        match qualifier {
            TypeQualifier::ClassVar => {
                return Err(Decline::new(
                    "a `ClassVar` is a class attribute rather than a field, which a fixed layout has nowhere to put",
                ));
            }
            TypeQualifier::InitVar => {
                return Err(Decline::new(
                    "an `InitVar` is handed to `__post_init__` rather than stored, and a fixed layout would keep it",
                ));
            }
            TypeQualifier::Final
            | TypeQualifier::ReadOnly
            | TypeQualifier::Required
            | TypeQualifier::NotRequired => {}
        }
    }
    if node.target.inferred_type(model) == Some(KnownClass::KwOnly.to_instance(db, env)) {
        return Err(Decline::new(
            "a `KW_ONLY` marker makes every field below it keyword-only, which a generated constructor does not model",
        ));
    }
    Ok(())
}

/// the fields of a `data class`: the annotations its body writes, after its base's
fn data_fields(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    class: &ast::StmtClassDef,
    layouts: &Layouts,
    mut fields: Vec<by_ir::function::FieldDecl>,
) -> Lowered<Vec<by_ir::function::FieldDecl>> {
    for statement in &class.body {
        match statement {
            Stmt::AnnAssign(node) => {
                let Expr::Name(name) = node.target.as_ref() else {
                    return Err(Decline::new("only a plain attribute name is lowered yet"));
                };
                pseudo_field_declines(db, env, model, node)?;
                // the annotation key a class body writes is mangled like any other
                // private name, and a `data class` takes its fields from those keys
                let name = mangled(Some(&class.name), name.id.as_str());
                // only a *literal* default, for the reason a parameter default is:
                // it is evaluated once at class definition time and cannot change.
                // a mutable one is an error in a dataclass anyway
                let default = match &node.value {
                    None => None,
                    Some(value) => Some(literal_value(value).ok_or_else(|| {
                        Decline::new("only a literal field default is lowered yet")
                    })?),
                };
                let ty = node
                    .target
                    .inferred_type(model)
                    .ok_or_else(|| Decline::new("a field has no inferred type"))?;
                let ty = map_type_with(db, env, ty, layouts)?;
                field_default_stands(&name, default.as_ref(), &ty)?;
                fields.push(by_ir::function::FieldDecl {
                    cell: false,
                    name,
                    ty,
                    default,
                    optional: false,
                    defaulted_by: None,
                });
            }
            Stmt::FunctionDef(method) if method.name.starts_with("__") => {
                return Err(Decline::new(format!(
                    "`{}` on a data class is not lowered yet",
                    method.name
                )));
            }
            Stmt::FunctionDef(_) | Stmt::Pass(_) => {}
            Stmt::Expr(node) if matches!(node.value.as_ref(), Expr::StringLiteral(_)) => {}
            _ => return Err(Decline::new("only fields and methods are lowered yet")),
        }
    }
    Ok(fields)
}

/// the fields, unless the class needs a construction that cannot carry them or a
/// deallocation that cannot reach them
///
/// a class with fields of its own appends storage past its base's instance, and a type
/// spec is the only construction that can say where — so such a class needs `type` for
/// every base's metaclass and no class keyword to place. one that adds no fields is
/// built through its metaclass instead, and neither restriction reaches it
#[expect(clippy::too_many_arguments)]
fn spec_built_where_needed(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
    class: &ast::StmtClassDef,
    base: Option<&ClassBase>,
    layouts: &Layouts,
    fields: Vec<by_ir::function::FieldDecl>,
) -> Lowered<Vec<by_ir::function::FieldDecl>> {
    if fields.is_empty() {
        return Ok(fields);
    }
    if base.and_then(ClassBase::external).is_some() && stands_on_an_emitted_base(base, layouts) {
        return Err(Decline::new(
            "a class with fields of its own cannot have a base this module emits beside one it does not",
        ));
    }
    if appends_past_a_base_of_ours(db, env, model, suite, base, layouts) {
        // the one base of ours this class *can* keep its storage past is one this module
        // builds from a spec of its own: such a base carries the three slots we emitted,
        // each reading the base to chain to from the type that declared it, so the chain
        // walks down to the outside base and stops. every other base of ours is a `class`
        // statement's type at import — the interpreted definition where the class
        // declined, or the one its metaclass built — and python's own three resolve from
        // `Py_TYPE(self)`, find this class's back, and recur until the stack runs out
        if !stands_on_a_spec_built_base(db, env, model, suite, class, base, layouts) {
            return Err(Decline::new(
                "a class whose fields sit past a base's instance needs a base python frees itself, and one this module builds from a spec is the only one of ours that is",
            ));
        }
        return keyword_free(class, fields);
    }
    if base.and_then(ClassBase::external).is_none() {
        return keyword_free(class, fields);
    }
    let fields = keyword_free(class, fields)?;
    if let Some(found) = base_with_another_metaclass(db, model, class) {
        return Err(Decline::new(format!(
            "a class with fields of its own needs `type` for every base's metaclass, and {found}"
        )));
    }
    if let Some(written) = bases_written_in_source(db, env, model, class) {
        return Err(Decline::new(format!(
            "a class whose fields sit past a base's instance needs a base python frees itself, and {written} is a `class` statement's type"
        )));
    }
    Ok(fields)
}

/// the first of a class's bases, where every one of them is a class a `class` statement in
/// python source makes wherever python runs
///
/// such a class is a heap type whichever definition stands under its name at import: the
/// interpreted one, or the type the module writing it emits, which is a heap type wherever
/// a class derives from it. so the base python lays the class out over is one, and it frees
/// an instance through `Py_TYPE(self)`, which finds the appending class's deallocator and
/// calls it back. `By_SpecClass` refuses it at import for that reason, and asking here says
/// so in the build's report, and leaves the rest of the module compiled where a refusal at
/// import could take it all. a base read from a stub may be a type python allocates and
/// frees, and so may a name bound anywhere to anything besides the `class` statement — see
/// [`derived_elsewhere::names_only_its_class_statement`] — and either is left to that
/// refusal
fn bases_written_in_source(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    class: &ast::StmtClassDef,
) -> Option<String> {
    let bases = class.bases();
    for base in bases {
        let ty = base.inferred_type(model)?;
        let written = ty_python_semantic::type_hierarchy_prepare(db, env, ty)?;
        let file = written.file.file(db);
        if file.is_stub(db)
            || !derived_elsewhere::names_only_its_class_statement(
                db,
                model,
                base,
                (file, written.selection_range),
            )
        {
            return None;
        }
    }
    let first = bases.first()?;
    Some(dotted_path(first).map_or_else(|| "the base".to_string(), |path| format!("`{path}`")))
}

/// the fields, unless a class keyword stands between them and the only construction that
/// can place them
///
/// this is reached once the class is known to place storage of its own, which is what
/// leaves the type spec as its one construction — and a spec takes no keywords and gives
/// what it builds `type` for a metaclass. it is asked at each of the three ways out of
/// [`spec_built_where_needed`] rather than at its head so that the layout reasons, which
/// say something more specific about the class, are the ones reported where they apply
fn keyword_free(
    class: &ast::StmtClassDef,
    fields: Vec<by_ir::function::FieldDecl>,
) -> Lowered<Vec<by_ir::function::FieldDecl>> {
    if class_keywords(class)?.is_empty() {
        return Ok(fields);
    }
    Err(Decline::new(
        "a class keyword on a class with fields of its own is not lowered yet",
    ))
}

/// whether a class with storage of its own would keep it past an instance of a base this
/// module writes
///
/// reaching such storage takes three type slots of this class's own that call the base's.
/// python's own three resolve which base to chain to from the instance's type rather than
/// from the type that declared them, so they find this class's back and call it — a
/// recursion that ends as a stack overflow. a class this module *writes* carries exactly
/// those whichever way it is built: emitted from a spec, or left to the interpreted
/// definition where it declined.
///
/// a class that adds no field of its own asks nothing of this: there is no region past
/// the base's instance for it to own, so none of the three slots is its to supply
fn appends_past_a_base_of_ours(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
    base: Option<&ClassBase>,
    layouts: &Layouts,
) -> bool {
    let appended = match base {
        None => false,
        Some(ClassBase::External(_)) => true,
        Some(ClassBase::InModule(name)) => {
            laid_out_from_outside(db, env, model, suite, layouts, name)
        }
    };
    appended
        && base.is_some_and(|base| {
            base.plain_names()
                .any(|name| class_written(suite, name).is_some())
        })
}

/// whether the base this class appends its storage to is one this module builds from a
/// type spec of its own — the one base of ours a spec can stand on
///
/// what makes that base different from every other class of ours is that its
/// `tp_dealloc`, `tp_traverse` and `tp_clear` are ones we emitted. each of the three
/// reads the base to chain to from the type that *declared* it, so a chain of them walks
/// down to the outside base and stops. `subtype_dealloc` — which is what a `class`
/// statement's type carries — reads it from `Py_TYPE(self)` instead, finds this class's
/// own deallocator, and calls it back until the stack runs out.
///
/// what the base *holds* is beside the point: a base with no fields of its own is no
/// safer, because a type spec that asks for none of the three slots is handed
/// `subtype_dealloc` just the same. so the backend gives such a base the three with
/// nothing in them, and the whole chain under this class has to be asked about rather
/// than only the rung immediately below
fn stands_on_a_spec_built_base(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
    class: &ast::StmtClassDef,
    base: Option<&ClassBase>,
    layouts: &Layouts,
) -> bool {
    let Some(name) = base.and_then(ClassBase::in_module) else {
        // a base from outside is python's own to free, and this class's storage sits past
        // an instance it allocated — which is the shape a spec was made for
        return false;
    };
    frees_its_instances(
        db,
        env,
        model,
        suite,
        layouts,
        name,
        position_of(suite, class.name.as_str()),
    )
}

/// whether module init builds the class written under `name` from a type spec that frees
/// its own instances, and does so before the class written at `before`
///
/// the questions are exactly the ones the backend asks before it builds a base from a
/// spec, because the two have to name the same set: a class lowered here whose base the
/// backend then builds some other way has no construction left at all. so the base must
/// be one of ours, take its layout from outside, carry no class keyword, stand on no base
/// of ours beside one from outside, and be one a spec can be built on at all — which a
/// base whose metaclass is not `type` is not.
///
/// and it has to be written *before* the class standing on it, because module init builds
/// them in that order and that class's spec stands on the finished type.
///
/// then the same of the rung below, all the way down: each rung frees an instance by
/// calling the one under it, so a rung python built instead is where the walk turns back
fn frees_its_instances(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
    layouts: &Layouts,
    name: &str,
    before: usize,
) -> bool {
    let mut wanted = name.to_string();
    let mut before = before;
    // bounded the way [`laid_out_from_outside`] is: a chain that visits a class twice is
    // a cycle, and a cycle would otherwise spin here rather than settle
    for _ in 0..=suite.len() {
        let Some(written) = class_written(suite, &wanted) else {
            return false;
        };
        let at = position_of(suite, &wanted);
        if at >= before {
            return false;
        }
        // a class that declines has no layout, and its type is its interpreted
        // definition's — a `class` statement's, with `subtype_dealloc` on it
        if !layouts.contains_key(wanted.as_str()) {
            return false;
        }
        if !laid_out_from_outside(db, env, model, suite, layouts, &wanted) {
            return false;
        }
        // an empty list that was read, rather than one that could not be: a keyword this
        // module cannot lower is a keyword all the same, and it has nowhere to go in a
        // spec either way
        if !class_keywords(written).is_ok_and(|keywords| keywords.is_empty()) {
            return false;
        }
        if base_with_another_metaclass(db, model, written).is_some() {
            return false;
        }
        let under = base_class(db, env, model, suite, written, layouts)
            .ok()
            .flatten();
        // a class with no base at all owns its layout, which the walk above already
        // turned down — but saying so here rather than leaning on that keeps the two
        // answers from having to agree at a distance
        let Some(under) = under else {
            return false;
        };
        // a base list that reads as external but names a class this module *writes* is a
        // `class` statement's type at import whichever way that class went — the type we
        // built, or its interpreted definition where it declined. either is a heap type,
        // and a spec cannot be built on one: `By_SpecClass` reads the twin's own base and
        // turns a heap type down, which would leave the whole module interpreted. asked
        // of the source for the reason [`class_written`] gives
        if under.external().is_some()
            && under
                .plain_names()
                .any(|name| class_written(suite, name).is_some())
        {
            return false;
        }
        // a base from outside is one python allocates and frees, which is where the
        // chain of deallocators was walking to
        let Some(next) = under.in_module() else {
            return true;
        };
        before = at;
        wanted = next.to_string();
    }
    false
}

/// where in the module body the class statement under a name is written
///
/// a base written after the class that names it cannot be built first, and module init
/// builds the two in the order the source declares them
fn position_of(suite: &[Stmt], name: &str) -> usize {
    suite
        .iter()
        .position(
            |statement| matches!(statement, Stmt::ClassDef(class) if class.name.as_str() == name),
        )
        .unwrap_or(usize::MAX)
}

/// the class statement this module writes under a name, where it writes one
///
/// asked of the *source* rather than of the emitted set, because what a base name stands
/// for at import is a class either way — the type this module built, or the one its
/// interpreted definition did where the class declined
fn class_written<'a>(suite: &'a [Stmt], name: &str) -> Option<&'a ast::StmtClassDef> {
    suite.iter().find_map(|statement| match statement {
        Stmt::ClassDef(class) if class.name.as_str() == name => Some(class),
        _ => None,
    })
}

/// every field written down as one that may be absent, where a finalizer can read it
/// before `__init__` wrote it
///
/// a field is read as always written because `__init__` writes it, and `__del__` is the
/// one thing that runs on an instance whose `__init__` did not finish: python releases
/// the half-built object when the constructor raises, and releasing it is what calls the
/// finalizer. the fields it reaches are then the zeroes `tp_alloc` left, which a read of
/// ours handed straight on — `wave` and `tarfile` segfaulted there. saying they may be
/// absent costs a byte and a branch and answers the `AttributeError` python answers.
///
/// it is the whole *layout tree* that is marked, not the one class: a subclass's fields
/// begin with its base's, so a base marked one way and a subclass the other would put
/// the shared ones at two different offsets
fn presence_where_a_finalizer_reads(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
    layouts: &Layouts,
    class: &ast::StmtClassDef,
    mut fields: Vec<by_ir::function::FieldDecl>,
) -> Vec<by_ir::function::FieldDecl> {
    if fields.is_empty() || !layout_tree_finalizes(db, env, model, suite, layouts, class) {
        return fields;
    }
    for field in &mut fields {
        field.optional = true;
    }
    fields
}

/// every field a `del` in this module names, written down as one that may be absent
///
/// `del self.buffer` clears the presence byte an optional field carries, a read while it
/// is clear raises `AttributeError` the way python does, and a later write sets it again.
/// a field without the byte is deleted too, into the state an instance `__init__` never
/// ran on is in — see the emitter's `delete_field` — which is how a delete from another
/// module reaches a field this one never deletes.
///
/// the byte is still what a delete written here needs, because of what the module body
/// builds: an instance it built is moved onto the emitted type once it has run, and a move
/// carries a field over absent only where the layout has a byte for it — see
/// `By_MovedInstance`. without one, `c = C(); del c.x` at module level left `c` an instance
/// of the interpreted class, which `C` no longer names.
///
/// the names are collected module-wide rather than per class, for two reasons. a
/// delete need not be written in a method at all — `del handle.buffer` in a plain
/// function reaches the same field — and a subclass's layout begins with its base's,
/// so marking on the *name* keeps a base and a subclass agreeing about what the shared
/// fields cost without either having to work the other out
fn deleted_attributes(suite: &[Stmt]) -> HashSet<String> {
    /// the walk, carrying the class body each name is written in so that a private
    /// one is mangled the way python mangles it — `del self.__held` in `class C`
    /// names the field `_C__held`
    struct Deleted<'a> {
        owner: Option<&'a str>,
        names: HashSet<String>,
    }
    impl<'a> ruff_python_ast::visitor::Visitor<'a> for Deleted<'a> {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            match stmt {
                Stmt::ClassDef(class) => {
                    let outer = self.owner.replace(class.name.as_str());
                    ruff_python_ast::visitor::walk_stmt(self, stmt);
                    self.owner = outer;
                }
                Stmt::Delete(node) => {
                    for target in &node.targets {
                        if let Expr::Attribute(attribute) = target {
                            self.names.insert(mangled(self.owner, &attribute.attr));
                        }
                    }
                    ruff_python_ast::visitor::walk_stmt(self, stmt);
                }
                _ => ruff_python_ast::visitor::walk_stmt(self, stmt),
            }
        }
    }
    let mut deleted = Deleted {
        owner: None,
        names: HashSet::new(),
    };
    for stmt in suite {
        ruff_python_ast::visitor::Visitor::visit_stmt(&mut deleted, stmt);
    }
    deleted.names
}

/// whether any class sharing this one's layout writes a `__del__`
///
/// the finalizers are collected first because most modules write none at all, and
/// working a layout out is a walk up the base chain through ty
fn layout_tree_finalizes(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
    layouts: &Layouts,
    class: &ast::StmtClassDef,
) -> bool {
    let finalizers: Vec<&ast::StmtClassDef> = suite
        .iter()
        .filter_map(|statement| {
            match statement {
            Stmt::ClassDef(candidate) => candidate
                .body
                .iter()
                .any(|member| {
                    matches!(member, Stmt::FunctionDef(method) if method.name.as_str() == "__del__")
                })
                .then_some(candidate),
            _ => None,
        }
        })
        .collect();
    if finalizers.is_empty() {
        return false;
    }
    let root = layout_root(db, env, model, suite, layouts, class);
    finalizers
        .into_iter()
        .any(|candidate| layout_root(db, env, model, suite, layouts, candidate) == root)
}

/// the topmost class of this module's own that this one's layout extends
///
/// two classes share a layout — one's struct beginning with the other's — exactly when
/// they share this
fn layout_root(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
    layouts: &Layouts,
    class: &ast::StmtClassDef,
) -> String {
    let mut current = class;
    // bounded the way [`laid_out_from_outside`] is
    for _ in 0..=suite.len() {
        let next = base_class(db, env, model, suite, current, layouts)
            .ok()
            .flatten()
            .and_then(|base| base.in_module().map(str::to_owned))
            .and_then(|name| class_written(suite, &name));
        match next {
            Some(next) => current = next,
            None => break,
        }
    }
    current.name.to_string()
}

/// whether the instances of the class written under this name are laid out by something
/// outside this module
///
/// the base chain, through the classes this module emits: where it ends on a name that is
/// not one of ours, that name owns the instance and every class under it keeps its own
/// fields past one rather than inside it. a chain that ends on `object` instead is laid
/// out here, and a subclass on it extends a struct rather than appending to one
fn laid_out_from_outside(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
    layouts: &Layouts,
    name: &str,
) -> bool {
    let Some(mut current) = class_written(suite, name) else {
        // not a class this module writes at all, so nothing here lays it out
        return true;
    };
    // bounded by the class count: a base chain cannot visit one twice without being a
    // cycle, and a cycle would otherwise spin here rather than settle
    for _ in 0..=suite.len() {
        match base_class(db, env, model, suite, current, layouts)
            .ok()
            .flatten()
        {
            None => return false,
            Some(ClassBase::External(_)) => return true,
            Some(ClassBase::InModule(base)) => match class_written(suite, &base) {
                Some(next) => current = next,
                None => return true,
            },
        }
    }
    true
}

/// whether a base this module emits stands in this class's list beside one it does not
///
/// such a class is built by calling its metaclass, and nothing else. a type spec takes
/// its whole instance shape from the one base python picks out of the list, so where
/// that is one of ours the `__dict__` an outside base needs is simply dropped — the type
/// then claims a managed dict it has no room for, and the first attribute read on an
/// instance walks off the object. `type` works the shape out from every base at once
fn stands_on_an_emitted_base(base: Option<&ClassBase>, layouts: &Layouts) -> bool {
    base.is_some_and(|base| {
        base.external().is_some() && base.plain_names().any(|name| layouts.contains_key(name))
    })
}

/// a resumable frame's *call* hands back the state object, whatever the annotation
/// says the body produces — the `await`, or the iteration, is what turns it back
///
/// there are three signature maps (module-level, methods, nested) and this has to be
/// true of all of them: a caller that believes the annotation instead assigns a
/// `PyObject *` into whatever representation that annotation had
fn resumable_return(function: &ast::StmtFunctionDef, signature: &mut Signature) {
    if generators::is_generator(&function.body) || function.is_async {
        signature.ret = RType::OBJECT;
    }
}

/// the parameter a generator expression's function takes its first iterator in, which
/// no source wrote and so no signature read off the ast has
///
/// see [`closures::GENERATOR_ITERATOR`]
fn takes_the_first_iterator(nested: Option<&closures::Nested>, signature: &mut Signature) {
    if nested.is_some_and(|nested| nested.generator_expression.is_some()) {
        signature
            .params
            .push((closures::GENERATOR_ITERATOR.to_string(), RType::OBJECT));
        signature.defaults.push(None);
    }
}

/// what the guard of a `while` loop proves of the reads in its body
struct InRange {
    /// the counter the guard bounds
    index: String,
    /// the array whose length bounds it
    array: String,
    /// where the body first moves the counter, or the start of the loop inside it that
    /// does — from there on the guard says nothing, until it is tested again
    until: TextSize,
}

/// the array a `while` loop counts over, when it counts over one
///
/// the guard has to be exactly `i < len(A)`, `i` has to be one of `counters` — which is
/// what keeps it from going below zero, where python reads from the end — and `A` has to
/// be left alone, since a rebind or an `append` could move what the guard measured
fn counted_over(node: &ast::StmtWhile, counters: &HashSet<String>) -> Option<InRange> {
    let Expr::Compare(guard) = node.test.as_ref() else {
        return None;
    };
    let ([by_ir::ops::CmpOp::Lt], [bound]) = (
        guard
            .ops
            .iter()
            .map(|op| match op {
                ast::CmpOp::Lt => by_ir::ops::CmpOp::Lt,
                _ => by_ir::ops::CmpOp::Ne,
            })
            .collect::<Vec<_>>()
            .as_slice(),
        guard.comparators(),
    ) else {
        return None;
    };
    let Expr::Name(index) = guard.first_operand() else {
        return None;
    };
    let Expr::Call(call) = bound else { return None };
    let Expr::Name(callee) = call.func.as_ref() else {
        return None;
    };
    if callee.id.as_str() != "len" || !call.arguments.keywords.is_empty() {
        return None;
    }
    let [Expr::Name(array)] = call.arguments.args.as_ref() else {
        return None;
    };
    if !counters.contains(index.id.as_str()) || !leaves_alone(&node.body, array.id.as_str()) {
        return None;
    }
    Some(InRange {
        index: index.id.to_string(),
        array: array.id.to_string(),
        until: moved_from(&node.body, index.id.as_str()).unwrap_or_else(|| node.end()),
    })
}

/// the locals of `function` that start at a literal no less than zero, and only ever grow:
/// nothing binds one but a plain assignment of such a literal, `i = i + 1` or `i += 1`
fn counters(function: &ast::StmtFunctionDef) -> HashSet<String> {
    let mut bindings: HashMap<&str, usize> = HashMap::new();
    for name in closures::written_names(&function.body) {
        *bindings.entry(name).or_default() += 1;
    }
    for statement in walk(&function.body) {
        let counts = match statement {
            Stmt::Assign(node) => match node.targets.as_slice() {
                [Expr::Name(name)] => (literal_int(&node.value).is_some_and(|value| value >= 0)
                    || advances(&node.value, name.id.as_str()))
                .then_some(name),
                _ => None,
            },
            Stmt::AnnAssign(node) => match (node.target.as_ref(), &node.value) {
                (Expr::Name(name), Some(value)) => literal_int(value)
                    .is_some_and(|value| value >= 0)
                    .then_some(name),
                _ => None,
            },
            Stmt::AugAssign(node) => match node.target.as_ref() {
                Expr::Name(name)
                    if matches!(node.op, ast::Operator::Add) && positive_literal(&node.value) =>
                {
                    Some(name)
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(name) = counts
            && let Some(left) = bindings.get_mut(name.id.as_str())
        {
            *left -= 1;
        }
    }
    let elsewhere: HashSet<&str> = function
        .parameters
        .iter()
        .map(|parameter| parameter.name().as_str())
        .chain(closures::nonlocal_names(function))
        .collect();
    let global = declared_globals(&function.body);
    bindings
        .into_iter()
        .filter(|(name, left)| *left == 0 && !elsewhere.contains(name) && !global.contains(*name))
        .map(|(name, _)| name.to_string())
        .collect()
}

/// where `body` first binds `index`, or the start of the first loop in it that does: what a
/// trip round that loop left is read by the trip after it
fn moved_from(body: &[Stmt], index: &str) -> Option<TextSize> {
    body.iter()
        .filter(|statement| {
            closures::written_names(std::slice::from_ref(statement)).contains(&index)
        })
        .map(|statement| match statement {
            Stmt::If(node) => std::iter::once(&node.body)
                .chain(node.elif_else_clauses.iter().map(|clause| &clause.body))
                .filter_map(|body| moved_from(body, index))
                .min()
                .unwrap_or_else(|| statement.start()),
            _ => statement.start(),
        })
        .min()
}

/// whether nothing in `body` can change which array `array` is, or how long it is
fn leaves_alone(body: &[Stmt], array: &str) -> bool {
    if closures::written_names(body).contains(&array) {
        return false;
    }
    // an `append` grows the array, and anything else it is handed could move it
    !walk(body).into_iter().any(|statement| {
        crate::closures::statement_expressions(statement)
            .into_iter()
            .any(|expr| escapes(expr, array))
    })
}

/// whether `value` is `<index> + <positive literal>`
fn advances(value: &Expr, index: &str) -> bool {
    let Expr::BinOp(node) = value else {
        return false;
    };
    matches!(node.op, ast::Operator::Add)
        && matches!(node.left.as_ref(), Expr::Name(name) if name.id.as_str() == index)
        && positive_literal(&node.right)
}

fn positive_literal(value: &Expr) -> bool {
    matches!(value, Expr::NumberLiteral(node)
        if matches!(&node.value, ast::Number::Int(int)
            if int.as_u64().is_some_and(|value| value > 0)))
}

/// whether `expr` hands `array` somewhere its length could change
///
/// deliberately blunt: anything but `len(A)` and `A[i]` is treated as reaching it,
/// because proving otherwise means proving what every callee does
fn escapes(expr: &Expr, array: &str) -> bool {
    let is_array =
        |candidate: &Expr| matches!(candidate, Expr::Name(name) if name.id.as_str() == array);
    let mut out = false;
    crate::closures::visit_expressions(expr, &mut |child| match child {
        Expr::Call(call) => {
            let bare_len =
                matches!(call.func.as_ref(), Expr::Name(name) if name.id.as_str() == "len");
            if !bare_len && call.arguments.args.iter().any(&is_array) {
                out = true;
            }
            if let Expr::Attribute(attribute) = call.func.as_ref()
                && is_array(&attribute.value)
            {
                out = true;
            }
        }
        // `A` handed to anything that builds a container keeps a reference to it
        Expr::List(node) => out = out || node.elts.iter().any(&is_array),
        Expr::Tuple(node) => out = out || node.elts.iter().any(&is_array),
        _ => {}
    });
    out
}

/// the attributes every path through `__init__` assigns
///
/// a field is always present, where python raises `AttributeError` for one that was
/// never written — so a layout may only hold what *every* path fills. an `if` with no
/// `else` contributes nothing, and neither does a loop or a `try` body: each has a
/// path through it that assigns nothing
fn definitely_assigned_attributes(
    body: &[Stmt],
    receiver: &str,
    owner: Option<&str>,
) -> HashSet<String> {
    completing_assignments(body, receiver, owner).unwrap_or_default()
}

/// as [`definitely_assigned_attributes`], with `None` where the path never completes
///
/// a branch that *raises* produces no object at all, so it cannot leave a field
/// unfilled and has nothing to say about the layout — which is what makes the
/// validate-or-raise shape compile. a `return` is different: it completes, with
/// whatever was assigned by then
fn completing_assignments(
    body: &[Stmt],
    receiver: &str,
    owner: Option<&str>,
) -> Option<HashSet<String>> {
    let mut out = HashSet::new();
    for statement in body {
        // the writes this statement makes in its own right, whatever form it is. a
        // declining shape is not reported here: the width pass walks the same statements
        // and has already turned the class down over it
        out.extend(
            certain_writes(statement, receiver, owner)
                .unwrap_or_default()
                .into_iter()
                .map(|(name, _)| name),
        );
        match statement {
            // the body runs, so what it assigns is assigned — and if it never
            // completes, neither does this
            Stmt::With(node) => {
                out.extend(completing_assignments(&node.body, receiver, owner)?);
            }
            Stmt::If(node) => {
                // only a chain that ends in `else` covers every case; without one
                // there is a path through it that assigns nothing
                let covered = node
                    .elif_else_clauses
                    .last()
                    .is_some_and(|last| last.test.is_none());
                let branches = std::iter::once(completing_assignments(&node.body, receiver, owner))
                    .chain(
                        node.elif_else_clauses
                            .iter()
                            .map(|clause| completing_assignments(&clause.body, receiver, owner)),
                    );
                // a branch that never completes has nothing to say about the layout
                let mut completing = branches.flatten();
                let Some(mut shared) = completing.next() else {
                    // every branch raised, so this `if` never completes either — but
                    // only when it covered every case
                    if covered {
                        return None;
                    }
                    continue;
                };
                for branch in completing {
                    shared.retain(|name| branch.contains(name));
                }
                if covered {
                    out.extend(shared);
                }
            }
            // `return` completes, with what was assigned by now; `raise` does not
            Stmt::Return(_) => break,
            Stmt::Raise(_) => return None,
            _ => {}
        }
    }
    Some(out)
}

/// what a zero-argument `super()` written in this method stands for, if anything
///
/// python's compiler fills the two arguments in from the frame: `__class__` is the
/// class the `def` is written in, and the receiver is whatever is in slot zero — the
/// *slot*, not the argument, so a method that assigns to its own receiver moves what
/// `super()` sees.
///
/// so the method has to have a slot zero at all: `def m(*args)` and `def m(*, k)`
/// both leave `co_argcount` at nought and python raises there. and what is in it has
/// to be the receiver, which `classmethod` and `staticmethod` both say it is not —
/// as do the dunders python makes implicitly static or class methods
fn zero_argument_super(
    function: &ast::StmtFunctionDef,
    receiver: Option<Receiver<'_>>,
) -> Result<ZeroSuper, &'static str> {
    let owner = match receiver {
        Some(Receiver::Explicit(RType::Instance { class, .. })) => class,
        // the environment a nested function or a lambda reads through. python gives
        // one a frame of its own, whose slot zero is its own first argument — and it
        // raises outright where the nested function takes none
        Some(Receiver::Implicit(_)) => {
            return Err(
                "a `super()` with no arguments reads the nested function's own slot zero, not the method's receiver",
            );
        }
        _ => {
            return Err(
                "a `super()` with no arguments is sugar for the method it is written in, and this is not one",
            );
        }
    };
    if matches!(
        function.name.as_str(),
        "__new__" | "__init_subclass__" | "__class_getitem__"
    ) {
        return Err(
            "python makes this method implicitly static or class, so slot zero holds the class rather than a receiver",
        );
    }
    // `static` and `classmethod` are how basedpython spells the first two, so the
    // marker forms have to be read here as well as the `@` forms
    let rebinds_slot_zero = function.decorator_list.iter().any(|decorator| {
        matches!(&decorator.expression, Expr::Name(name)
            if matches!(name.id.as_str(), "classmethod" | "staticmethod" | "static"))
    });
    if rebinds_slot_zero {
        return Err(
            "`classmethod` and `staticmethod` both leave something other than the receiver in slot zero",
        );
    }
    let receiver = slot_zero(&function.parameters).ok_or(
        "a `super()` with no arguments reads slot zero, and this method has no positional parameter to fill one",
    )?;
    Ok(ZeroSuper {
        owner: owner.clone(),
        receiver: receiver.parameter.name.to_string(),
    })
}

/// which of python's three method conventions this definition asks for, with the
/// decorator that asked for it taken off the list
///
/// `staticmethod` and `classmethod` are not applied at module init like every other
/// decorator: the method table entry carries `METH_STATIC` or `METH_CLASS`, and the
/// type builds the descriptor python would have built. so honouring one means dropping
/// it, and the two must not both happen.
///
/// that only holds where it is the **only** decorator. the runtime folds the rest onto
/// the attribute it reads back off the finished type — and reading a static method back
/// hands over the plain function, which would then be written back as an ordinary
/// method. a second decorator keeps the decline
fn method_binding(
    function: &ast::StmtFunctionDef,
    receiver: Option<Receiver<'_>>,
    decorators: &mut Vec<Decorator>,
) -> Lowered<Binding> {
    if !matches!(receiver, Some(Receiver::Explicit(_))) {
        return Ok(Binding::Instance);
    }
    // only a bare name says which convention: `abc.abstractmethod` is not one however
    // its last segment reads, and neither is any other attribute off something else
    let convention = |decorator: &Decorator| match decorator.as_name()? {
        "staticmethod" => Some(Binding::Static),
        "classmethod" => Some(Binding::Class),
        _ => None,
    };
    // python makes `__new__` a static method however it is written, and hands it the
    // *class* as its first argument rather than as a receiver — so this is one of the three
    // methods whose convention the source does not choose. writing `@staticmethod` over it says
    // the same thing a second time, so it comes off the list; anything else would be
    // applied at init to a name that is bound by the assignment publishing the method,
    // and the decorated value would be the one that assignment then overwrote
    if function.name.as_str() == "__new__" {
        decorators.retain(|decorator| decorator.as_name() != Some("staticmethod"));
        if !decorators.is_empty() {
            return Err(Decline::new(
                "a decorator over `__new__` is applied at init to the name the published method binds, so the construction would not reach the decorated value",
            ));
        }
        // a `__new__` that suspends hands back a generator rather than an instance, and
        // its state object would be namespaced by a receiver this convention has none of
        if generators::is_generator(&function.body) || function.is_async {
            return Err(Decline::new("a `__new__` that suspends is not lowered yet"));
        }
        return Ok(Binding::Static);
    }
    // python makes a plain function under either of these names a class method as the class
    // is made, so slot zero holds the class whether the method is asked of the class or
    // reached by a subscript or a class statement. one `@classmethod` says the same thing a
    // second time. anything else is applied to the function *before* python wraps it, and
    // only where the result is still a function — where the runtime would fold it onto the
    // class method it reads back off the type. a second `@classmethod` is one of those: it
    // wraps a class method rather than a function, which is no longer callable from 3.13
    if python_makes_a_class_method(&function.name) {
        if let Some(at) = decorators
            .iter()
            .position(|decorator| decorator.as_name() == Some("classmethod"))
        {
            decorators.remove(at);
        }
        if !decorators.is_empty() {
            return Err(Decline::new(
                "a decorator over a method python makes a class method is applied before python wraps it, and folding it onto the class method would apply it to something else",
            ));
        }
        if generators::is_generator(&function.body) || function.is_async {
            return Err(Decline::new(
                "a `classmethod` or `staticmethod` that suspends is not lowered yet",
            ));
        }
        return Ok(Binding::Class);
    }
    let Some(binding) = decorators.iter().find_map(convention) else {
        return Ok(Binding::Instance);
    };
    if decorators.len() > 1 {
        return Err(Decline::new(
            "a second decorator over `classmethod` or `staticmethod` is folded onto the attribute read back off the type, which is no longer the one it was",
        ));
    }
    // a generator's state object is namespaced by the receiver's class, and neither of
    // these has one — so two classes with a static `values` would want one state class
    // between them
    if generators::is_generator(&function.body) || function.is_async {
        return Err(Decline::new(
            "a `classmethod` or `staticmethod` that suspends is not lowered yet",
        ));
    }
    // python reaches one of these through the descriptor the name holds, so it hands a class
    // method the class and a static method no receiver at all, where a slot this emits hands
    // every method the instance
    if fills_a_type_slot(&function.name) {
        return Err(Decline::new(format!(
            "`{}` as a `classmethod` or `staticmethod` is called through what the name binds, \
             and the type slot it fills hands every method the instance",
            function.name
        )));
    }
    decorators.clear();
    Ok(binding)
}

/// whether python makes a plain function bound under this name in a class body a class
/// method as the class is made
fn python_makes_a_class_method(name: &str) -> bool {
    matches!(name, "__init_subclass__" | "__class_getitem__")
}

/// a method: an ordinary function whose exported name is namespaced by the class
fn lower_method(
    unit: Unit<'_>,
    method: &ast::StmtFunctionDef,
    class: &str,
) -> Lowered<(Function, Vec<by_ir::function::ClassIr>)> {
    let receiver = RType::Instance {
        class: class.to_string(),
        exact: false,
    };
    let (mut lowered, environments) = lower_function_with_receiver(
        unit,
        method,
        Some(Receiver::Explicit(&receiver)),
        None,
        &[],
        Frame::AsWritten,
    )?;
    // a `def __helper` in a class body is bound as `_C__helper`, in the method table
    // as everywhere else
    lowered.name = mangled(Some(class), &lowered.name);
    // the symbol is class-qualified so a method and a module-level function may
    // share a python-visible name
    lowered.owner = Some(class.to_string());
    // a method is reached through the type object, not the module namespace
    lowered.exported = false;
    Ok((lowered, environments))
}

fn lower_function(
    unit: Unit<'_>,
    function: &ast::StmtFunctionDef,
) -> Lowered<(Function, Vec<by_ir::function::ClassIr>)> {
    lower_function_with_receiver(unit, function, None, None, &[], Frame::AsWritten)
}

/// the string python would answer `__doc__` with, where the body opens with one
///
/// only a `str` literal, and only the first statement: `b"..."` first is not a docstring
/// and neither is an f-string, which is a *format* rather than a constant. implicit
/// concatenation is one literal already, so `"a" "b"` arrives here joined.
///
/// a docstring holding a NUL declines the definition. the method table spells `ml_doc` as
/// a `const char *`, which python reads with `PyUnicode_FromString` and so reads no
/// further than the first NUL — there is no entry that means this string, and both of the
/// entries that could be written (the truncation, and the `NULL` that means "no
/// docstring") would have the compiled definition quietly answer `__doc__` with something
/// its interpreted twin does not
fn docstring(body: &[Stmt]) -> Lowered<Option<String>> {
    let Some(Stmt::Expr(node)) = body.first() else {
        return Ok(None);
    };
    let Expr::StringLiteral(literal) = node.value.as_ref() else {
        return Ok(None);
    };
    let text = literal.value.to_str();
    if text.contains('\0') {
        return Err(Decline::new(
            "a docstring containing a NUL has no faithful spelling in a method table",
        ));
    }
    Ok(Some(text.to_string()))
}

/// which frame a body is being given
#[derive(Clone, Copy, PartialEq, Eq)]
enum Frame {
    /// the one the `def` asks for: a generator or an `async def` gets a state class,
    /// and the call allocates it rather than running anything
    AsWritten,
    /// no state class at all — the body runs straight through, which is what a
    /// coroutine that [never suspends](generators::never_suspends) does on its only
    /// `send`
    Straight,
}

/// the same body as the ordinary call an `await` of it makes
///
/// a coroutine that never suspends has one entry and one exit, so the object it builds
/// carries nothing between them. this is that body with no object at all: an `await` of
/// the name reaches it directly, and everything else still gets the real coroutine
fn lower_direct_edition(unit: Unit<'_>, function: &ast::StmtFunctionDef) -> Lowered<Function> {
    let (mut lowered, environments) =
        lower_function_with_receiver(unit, function, None, None, &[], Frame::Straight)?;
    if !environments.is_empty() {
        return Err(Decline::new(
            "a direct edition of a coroutine that makes closures is not lowered yet",
        ));
    }
    lowered.name = generators::direct_name(&function.name);
    lowered.exported = false;
    // the decorators belong to the name, which this edition does not hold — and
    // applying them at init would rebind a name the namespace never had
    lowered.decorators = Vec::new();
    lowered.coroutine_body = Some(function.name.to_string());
    Ok(lowered)
}

/// the same source lowered a second time, with its buffer-shaped parameters taken
/// unboxed
///
/// one body cannot have two representations, so an in-unit caller holding a buffer
/// and a caller from python holding a list need two — this is the one the boundary
/// never reaches
fn lower_array_edition(
    unit: Unit<'_>,
    function: &ast::StmtFunctionDef,
    arrays: &[(usize, RType)],
) -> Lowered<Function> {
    let (mut lowered, environments) =
        lower_function_with_receiver(unit, function, None, None, arrays, Frame::AsWritten)?;
    if !environments.is_empty() {
        return Err(Decline::new(
            "an unboxed edition of a function that makes closures is not lowered yet",
        ));
    }
    lowered.name = edition_name(&function.name, arrays);
    lowered.exported = false;
    Ok(lowered)
}

/// as [`lower_function`], with the first parameter's representation forced
///
/// a method's `self` *is* an instance of its class, which ty may spell as `Self`
/// — a type whose class name the mapper cannot read. forcing it here is what turns
/// `self.x` into a field read
fn lower_function_with_receiver(
    unit: Unit<'_>,
    function: &ast::StmtFunctionDef,
    receiver: Option<Receiver<'_>>,
    captures: Option<&closures::Nested>,
    arrays: &[(usize, RType)],
    frame: Frame,
) -> Lowered<(Function, Vec<by_ir::function::ClassIr>)> {
    // a *nested* function's decorators belong to the frame the `def` stands in, which
    // applies them to the closure it just made — see `nested_def`. carrying them here
    // as well would apply them a second time, to the environment class's method
    let nested = matches!(receiver, Some(Receiver::Implicit(_)));
    surface::gate_function(
        unit.language.source_type(),
        unit.model,
        unit.private,
        function,
        !nested,
    )?;
    let function = &comprehension_scopes::scoped(function)?;
    let Unit {
        env,
        db,
        model,
        native_callees,
        layouts,
        methods,
        signatures,
        ..
    } = unit;
    // a name this frame declares `global` gets no register and no environment field:
    // both halves of it are the module namespace, reached through `Place::Global`.
    // keeping it out of the locals here is what makes that true — a register declared
    // for it would be what a nested function captured, and the two would disagree
    let declared_global = frame_globals(function, captures);
    // a decorator is applied at module init to the installed native function, so the
    // body still compiles. `decorator_path` says which expressions mean the same thing
    // evaluated there as they did where the `def` stood.
    //
    // a *modifier* is not a name at all — it is spelled without an `@` and the
    // transpiler rewrites it — so it is translated to whatever the interpreted twin
    // ended up with, or dropped where the twin has nothing
    // what python calls this frame: a nested function after the frames it is written
    // in, and anything else after its class and its own name
    let python_name = frame_name(function, captures);
    let qualname = match (unit.frame, unit.owner) {
        (Some(enclosing), _) if nested => format!("{enclosing}.<locals>.{python_name}"),
        (_, Some(class)) => format!("{class}.{python_name}"),
        (_, None) => python_name.clone(),
    };
    let named_by_its_frame = nested;
    let mut decorators = Vec::with_capacity(function.decorator_list.len());
    let mut wrote_a_decorator = false;
    for decorator in function.decorator_list.iter().filter(|_| !nested) {
        let marking = |name: Decorator| {
            if marks_only(db, model, decorator) {
                name.marking()
            } else {
                name
            }
        };
        match function_modifier(db, model, decorator)? {
            Modifier::Apply(name) => decorators.push(marking(name)),
            // init looks a decorator the source wrote up in the namespace the interpreted
            // module bound, which holds a `private` symbol under the name its transpile chose
            Modifier::Written(name) => {
                wrote_a_decorator = true;
                decorators.push(marking(unit.private.bound_decorator(name)));
            }
            Modifier::Erased | Modifier::DataClass => {}
        }
    }
    if matches!(receiver, Some(Receiver::Explicit(_)))
        && function
            .decorator_list
            .iter()
            .any(|decorator| forwards_to_an_implementation(db, model, decorator))
    {
        decorators.insert(
            0,
            Decorator::name(by_transforms::runtime::abstract_member_wrapper()),
        );
    }
    // a method's first parameter is forced to the receiver, because that is what python
    // puts in slot zero — and `staticmethod` and `classmethod` are exactly the two that
    // say it is not. the method table entry says which, so the decorator is honoured by
    // the emitted type rather than applied to it, and comes off the list here
    let binding = method_binding(function, receiver, &mut decorators)?;
    if receiver.is_none() {
        decorator_effects_stay_unseen(
            unit.facts.watched,
            function.name.as_str(),
            wrote_a_decorator,
        )?;
    }
    // a class method's slot zero holds the *class*: an ordinary object, and pointedly
    // not an instance of the layout, so nothing reads a field off it. a static method
    // has no slot zero at all, and its first written parameter keeps its own type
    let class_object = RType::OBJECT;
    // what the `def` was *written* as a method of, which a zero-argument `super()` is
    // asked about — it has its own account of why neither of these fills slot zero with
    // a receiver, and the effective one no longer says which class the method is on
    let declared_receiver = receiver;
    // `__new__` binds every parameter out of the argument vector the way any other static
    // method does — the dispatcher python installs for it puts the class in front — while
    // that first parameter is still the *class*, so it is typed as the plain object a
    // class is. reading a field off it would otherwise treat a type as an instance
    let takes_the_class = binding == Binding::Class || function.name.as_str() == "__new__";
    let receiver = match binding {
        Binding::Instance => receiver,
        Binding::Static if takes_the_class => Some(Receiver::Explicit(&class_object)),
        Binding::Static => None,
        Binding::Class => Some(Receiver::Explicit(&class_object)),
    };
    if takes_the_class {
        class_object_is_not_written(function, unit.owner)?;
    }

    // a generator and a coroutine do not run their body when called: they allocate a
    // state object and hand it back. the body becomes a method of that object
    if frame == Frame::AsWritten && (generators::is_generator(&function.body) || function.is_async)
    {
        let (mut constructor, classes) =
            lower_generator(unit, function, decorators, receiver, captures, &qualname)?;
        if named_by_its_frame {
            constructor.nested = Some(by_ir::function::NestedName {
                name: python_name,
                qualname,
                annotations: nested_annotations(captures),
            });
        }
        return Ok((constructor, classes));
    }

    let written_signature = signature(
        db,
        env,
        model,
        *unit.written,
        function,
        layouts,
        receiver,
        arrays,
    )?;
    let required_after_a_default = written_signature.required_after_a_default();
    let Signature {
        params,
        defaults,
        vararg,
        kwarg,
        posonly,
        kwonly,
        ret,
        deferring,
        computed_defaults,
    } = written_signature;

    // a boundary that hands the call on takes the twin off the interpreted class, and
    // for a class method that is already *bound* — to the interpreted class, not to the
    // one in slot zero. handing it the class as well would give the body two of them
    if binding == Binding::Class && (!computed_defaults.is_empty() || required_after_a_default) {
        return Err(Decline::new(
            "a `classmethod` whose default is not an immediate would reach a twin already bound to the interpreted class",
        ));
    }

    // a nested function lives on a generated environment class, whose fields are
    // the captures. it has to exist before the body is lowered, because the `def`
    // statement allocates it
    let mut locals_here =
        local_representations(db, env, model, function, layouts, unit.sealed, unit.arrays);
    // a name this frame declares `nonlocal` is a local of a frame further up, and what
    // nests here reaches it there as well
    let declared_nonlocal = closures::nonlocal_names(function);
    locals_here.retain(|(name, _)| {
        !declared_global.contains(name) && !declared_nonlocal.contains(&name.as_str())
    });
    // an override's `_`s take the names of the method it overrides, and the python binds
    // `_` to the first of them at the top of the body, so `_` is a local holding that
    // parameter's value as well as whatever the body writes to it
    let underscore_at_entry = underscore_bound_at_entry(&function.parameters, *unit.written)
        .filter(|_| !declared_global.contains("_"))
        .and_then(|parameter| {
            let (_, rtype) = params.iter().find(|(name, _)| *name == parameter)?;
            Some((parameter, rtype.clone()))
        });
    if let Some((_, rtype)) = &underscore_at_entry {
        match locals_here.iter_mut().find(|(name, _)| name == "_") {
            Some((_, written)) => *written = covering(written, rtype),
            None => locals_here.push(("_".to_string(), rtype.clone())),
        }
    }
    let bound: HashSet<String> = params
        .iter()
        .map(|(name, _)| name.clone())
        .chain(locals_here.iter().map(|(name, _)| name.clone()))
        .collect();
    // a name this frame *captures* is bound here too, as far as anything nested inside
    // is concerned — otherwise a function two deep would resolve it as a global
    let bound: HashSet<String> = bound
        .into_iter()
        .chain(
            captures
                .into_iter()
                .flat_map(|captured| captured.captures.iter().cloned()),
        )
        .collect();
    // only a name *this* frame never writes may be captured by copy. a capture is never
    // written here by definition — whether the frame it came from writes it is a
    // separate question, answered where the environment is seeded
    let written: HashSet<String> = locals_here.iter().map(|(name, _)| name.clone()).collect();
    let never_written: HashSet<String> = bound.difference(&written).cloned().collect();
    // with per-iteration bindings a captured loop target is a *copy* rather than a
    // shared cell, and the environment holding it is re-allocated at each closure
    let per_iteration = if unit.unique_loop_bindings {
        closures::loop_targets(&function.body)
    } else {
        HashSet::new()
    };
    let nested = closures::nested_functions(
        &function.body,
        &bound,
        &never_written,
        &per_iteration,
        &declared_global,
    )?;
    if unit.unique_loop_bindings {
        unit.rewrites.same_bindings(&nested, &per_iteration)?;
    }
    // a *captured* name has no register here, so its representation comes from the
    // layout of the environment this frame reads it out of
    let outer_layout = receiver
        .and_then(|receiver| match receiver.rtype() {
            RType::Instance { class, .. } => layouts.get(class),
            _ => None,
        })
        .map(Vec::as_slice)
        .unwrap_or_default();
    let representation = |name: &str| {
        params
            .iter()
            .chain(locals_here.iter())
            .map(|(candidate, rtype)| (candidate, rtype))
            .chain(outer_layout.iter().map(|field| (&field.name, &field.ty)))
            .find(|(candidate, _)| *candidate == name)
            .map(|(_, rtype)| rtype.clone())
    };
    let enclosing = receiver.and_then(|receiver| match receiver.rtype() {
        RType::Instance { class, .. } => Some(class.as_str()),
        _ => None,
    });
    let owned: HashSet<String> = params
        .iter()
        .map(|(name, _)| name.clone())
        .chain(locals_here.iter().map(|(name, _)| name.clone()))
        .collect();
    // a cell has to outlive every closure that shares it; a loop binding has to be
    // fresh for each one. when a frame needs both, they live in *two* environments —
    // the closure's holds the bindings and reaches the cells through `$outer`, which
    // is the same chain a function nested two deep already walks
    let cells_here: HashSet<&str> = nested
        .iter()
        .flat_map(|entry| entry.shared.iter().map(String::as_str))
        .collect();
    let bindings_here: HashSet<String> = nested
        .iter()
        .flat_map(|entry| entry.captures.iter())
        .filter(|name| per_iteration.contains(name.as_str()))
        .cloned()
        .collect();
    let split = !cells_here.is_empty() && !bindings_here.is_empty();

    // the *name* is qualified by the class the `def` was written in even where the
    // frame has no receiver of that class, or a static `parse` and a module-level
    // `parse` would ask for one environment class between them. the chain is not:
    // `enclosing` is what says whether there is an outer frame to reach through, and
    // neither of these has one
    let frame_name = closures::environment_name(
        enclosing.or_else(|| unit.owner.filter(|_| binding != Binding::Instance)),
        &format!(
            "{}{}",
            function.name,
            unit.environment_suffix.unwrap_or_default()
        ),
    );
    // the environment holds the frame's receiver only for a name some nested function
    // reads from further up. python's closure holds a cell for each name it reads and
    // nothing more, so a method's `self` is not held unless a body reads it — and the
    // receiver of a method is an instance, whose fields are not names at all
    let reads_further_up = nested
        .iter()
        .flat_map(|entry| entry.captures.iter())
        .any(|name| !owned.contains(name));
    let frame_owned: HashSet<String> = if split {
        owned.difference(&bindings_here).cloned().collect()
    } else {
        owned
    };
    // a shared cell holds what every frame writing it stores: this one, and each nested
    // function at any depth that writes it through `nonlocal`. where they all store one
    // representation with an unset value of its own — a tagged `int`'s error value, or a
    // pointer's NULL — the cell is held that way, and anything else is an `object`
    let cell = |name: &str| {
        let mut stored = representation(name);
        for writer in closures::nonlocal_writers(&function.body, name) {
            let written =
                local_representations(db, env, model, writer, layouts, unit.sealed, unit.arrays)
                    .into_iter()
                    .find(|(candidate, _)| candidate == name)
                    .map(|(_, rtype)| rtype);
            stored = stored
                .zip(written)
                .map(|(left, right)| covering(&left, &right));
        }
        stored.filter(has_an_unset_value).unwrap_or(RType::OBJECT)
    };
    let outer_environment = closures::environment(
        &frame_name,
        enclosing.filter(|_| reads_further_up),
        &nested,
        &representation,
        &cell,
        &frame_owned,
    )?;
    let (environment, outer_environment) = if split {
        let closure = closures::environment(
            &format!("{frame_name}$closure"),
            Some(&frame_name),
            &nested,
            &representation,
            &cell,
            &bindings_here,
        )?;
        (closure, outer_environment)
    } else {
        (outer_environment, None)
    };
    // a nested function's computed default is kept on the environment that *is* its
    // receiver, which is the closure environment where the frame split its two. it is
    // written where the `def` stands and read back by the boundary, so it belongs to
    // the closure rather than to the frame
    let mut environment = environment;
    if let Some(environment) = &mut environment {
        for entry in &nested {
            for parameter in computed_default_names(&entry.def) {
                environment.fields.push(by_ir::function::FieldDecl {
                    cell: false,
                    name: by_ir::function::receiver_default_field(
                        entry.def.name.as_str(),
                        &parameter,
                    ),
                    ty: RType::OBJECT,
                    default: None,
                    optional: false,
                    defaulted_by: None,
                });
            }
        }
    }

    // the environment's own layout and method signatures, so the enclosing body can
    // both allocate it and call straight into its methods
    let mut layouts_with_env = layouts.clone();
    let mut methods_with_env = methods.clone();
    if let Some(outer) = &outer_environment {
        layouts_with_env.insert(outer.name.clone(), outer.fields.clone());
    }
    if let Some(environment) = &environment {
        layouts_with_env.insert(environment.name.clone(), environment.fields.clone());
        let receiver = RType::Instance {
            class: environment.name.clone(),
            exact: false,
        };
        let table = nested
            .iter()
            .filter_map(|entry| {
                let mut signature = signature(
                    db,
                    env,
                    model,
                    *unit.written,
                    &entry.def,
                    &layouts_with_env,
                    Some(Receiver::Implicit(&receiver)),
                    &[],
                )
                .ok()?;
                resumable_return(&entry.def, &mut signature);
                takes_the_first_iterator(Some(entry), &mut signature);
                Some((entry.def.name.to_string(), signature))
            })
            .collect();
        methods_with_env.insert(environment.name.clone(), table);
    }
    let layouts = &layouts_with_env;
    let methods = &methods_with_env;

    let mut builder = FunctionBuilder::new(function.name.to_string(), ret.clone());
    builder.frame_name(python_name.clone());
    builder.at(span(function.range));
    builder.decorators(decorators);
    builder.doc(docstring(&function.body)?);
    builder.defaults(defaults);
    builder.variadic(vararg, kwarg);
    builder.binding_kinds(posonly, kwonly);
    builder.deferring(deferring);
    defaults_without_a_twin(
        &mut builder,
        receiver,
        unit.language,
        required_after_a_default,
        &computed_defaults,
    )?;
    builder.computed_defaults(computed_defaults);
    builder.defaults_are_markers(!unit.language.defaults_evaluated_at_the_def());
    let mut locals: HashMap<String, RegisterId> = HashMap::new();

    for (name, rtype) in &params {
        let id = builder.param(name.clone(), rtype.clone());
        locals.insert(name.clone(), id);
    }

    // a local's representation has to cover *every* value assigned to it, not
    // just the first. `acc = 0` followed by `acc = acc + <object>` makes `acc` an
    // object, and deciding that from the first assignment alone would decline the
    // function
    // a name either frame writes is one cell, so neither frame gives it a register:
    // this frame reads and writes the *field*, and so does the nested one
    let shared: HashSet<String> = nested
        .iter()
        .flat_map(|entry| entry.shared.iter().cloned())
        .chain(
            captures
                .into_iter()
                .flat_map(|captured| captured.shared.iter().cloned()),
        )
        .collect();

    for (name, rtype) in &locals_here {
        if shared.contains(name) {
            continue;
        }
        // a parameter of the same name is already declared and wins
        if let std::collections::hash_map::Entry::Vacant(slot) = locals.entry(name.clone()) {
            slot.insert(builder.local(name.clone(), rtype.clone()));
        }
    }

    // the frame environment's register, when the cells live in one of their own
    let outer_register = outer_environment.as_ref().map(|outer| {
        builder.local(
            format!("${}", outer.name),
            RType::Instance {
                class: outer.name.clone(),
                exact: false,
            },
        )
    });
    // the environment register, if this function makes closures
    let env_register = environment.as_ref().map(|environment| {
        builder.local(
            format!("${}", environment.name),
            RType::Instance {
                class: environment.name.clone(),
                exact: false,
            },
        )
    });

    // the frame's own environment holds the cells, and is allocated once — that is
    // what makes a cell shared. the closures reach it through `$outer`
    if let Some((outer, register)) = outer_environment.as_ref().zip(outer_register) {
        let mut values = Vec::with_capacity(outer.fields.len());
        for field in &outer.fields {
            if field.name == closures::OUTER_FIELD {
                values.push(Some(Value::Register(RegisterId(0))));
                continue;
            }
            let is_parameter = locals
                .get(&field.name)
                .is_some_and(|id| id.index() < params.len());
            values.push(match locals.get(&field.name) {
                Some(&id) if is_parameter && shared.contains(&field.name) => {
                    Some(seeded_cell(&mut builder, id, &field.ty))
                }
                Some(&id) if !shared.contains(&field.name) => Some(Value::Register(id)),
                _ => None,
            });
        }
        builder.push(Op::NewInstance {
            dest: register,
            class: outer.name.clone(),
            fields: values,
        });
    }

    // the environment is allocated *before the body*, not at the first `def`: a
    // shared cell can be read or written before the `def` that closes over it
    let mut per_closure: Option<PerClosure> = None;
    if let Some((environment, register)) = environment.as_ref().zip(env_register) {
        let mut values = Vec::with_capacity(environment.fields.len());
        for field in &environment.fields {
            // the chain: a nested environment holds this frame's own receiver, so a
            // name further up is reached by walking rather than copying — which is the
            // only way a shared cell up there stays one cell
            if field.name == closures::OUTER_FIELD {
                values.push(Some(Value::Register(RegisterId(0))));
                continue;
            }
            let is_parameter = locals
                .get(&field.name)
                .is_some_and(|id| id.index() < params.len());
            values.push(match locals.get(&field.name) {
                // only a *parameter* seeds its cell — it is assigned on entry. every
                // other cell starts unset, so reading it before a write is
                // `UnboundLocalError`, exactly as python reports it
                Some(&id) if is_parameter && shared.contains(&field.name) => {
                    Some(seeded_cell(&mut builder, id, &field.ty))
                }
                Some(&id) if !shared.contains(&field.name) => Some(Value::Register(id)),
                _ => None,
            });
        }
        // an environment with no cells *of its own* is re-allocated at each closure
        // instead, so a loop's values are the ones the closure was written with
        if (cells_here.is_empty() || split) && !per_iteration.is_empty() {
            per_closure = Some(PerClosure {
                fields: environment
                    .fields
                    .iter()
                    .map(|field| field.name.clone())
                    .collect(),
                seeds: nested
                    .iter()
                    .map(|entry| {
                        // a reader of the names its annotations mention is made over the
                        // environment of the `def` they are written on
                        let reader = entry
                            .annotations
                            .as_ref()
                            .and_then(|annotations| annotations.reader.as_deref())
                            .and_then(|reader| {
                                nested.iter().find(|entry| entry.def.name == *reader)
                            });
                        let seeds = std::iter::once(entry)
                            .chain(reader)
                            .flat_map(|entry| entry.captures.iter().cloned())
                            .collect();
                        (entry.def.name.to_string(), seeds)
                    })
                    .collect(),
            });
        } else {
            builder.push(Op::NewInstance {
                dest: register,
                class: environment.name.clone(),
                fields: values,
            });
        }
    }

    // a *parameter* that is a shared cell seeded the field above; from here on the
    // name resolves to the cell, so the register goes
    locals.retain(|name, _| !shared.contains(name));

    // the fields the receiver actually has. a capture the receiver does *not* hold
    // lives further up, and resolving it to a field here would read an unset one
    let held: HashSet<&str> = enclosing
        .and_then(|class| layouts.get(class))
        .into_iter()
        .flatten()
        .map(|field| field.name.as_str())
        .collect();

    // what this frame reads as a *nested* function: the captures held by the
    // environment its own receiver points at
    let own_captures = captures.map(|captured| Captured {
        class: receiver
            .and_then(|receiver| match receiver.rtype() {
                RType::Instance { class, .. } => Some(class.clone()),
                _ => None,
            })
            .unwrap_or_default(),
        // the receiver of a nested function is its own first parameter
        receiver: RegisterId(0),
        names: captured
            .captures
            .iter()
            .filter(|name| !captured.shared.contains(name))
            .filter(|name| held.contains(name.as_str()))
            .cloned()
            .collect(),
        cells: captured
            .shared
            .iter()
            .filter(|name| held.contains(name.as_str()))
            .cloned()
            .collect(),
        free: true,
    });

    // and the cells this frame *owns*: the ones its own nested functions share, which
    // live in the environment it allocated rather than in the one above it.
    //
    // a frame in the middle of a chain has both, and they are different objects. giving
    // one name the other's home is what made
    //
    // ```python
    // def outer(a):
    //     def middle():
    //         acc = 0
    //         def step():
    //             nonlocal acc
    //             acc = acc + a
    //         step()
    //         return acc
    //     return middle
    // ```
    //
    // read `acc` back as an unset cell: `middle` resolved its own captures against the
    // environment `outer` made, found no `acc` there, and gave itself a register beside
    // the cell `step` was writing
    let owned_cells = environment.as_ref().and_then(|environment| {
        // when the frame splits its environments the cells are in the outer one; the
        // closure environment holds the per-iteration bindings instead
        let holder = outer_environment.as_ref().unwrap_or(environment);
        let cells: HashSet<String> = nested
            .iter()
            .flat_map(|entry| entry.shared.iter().cloned())
            .filter(|name| holder.fields.iter().any(|field| field.name == *name))
            .collect();
        let register = outer_register.or(env_register)?;
        (!cells.is_empty()).then(|| Captured {
            class: holder.name.clone(),
            receiver: register,
            names: HashSet::new(),
            cells,
            free: false,
        })
    });

    let zero_super = zero_argument_super(function, declared_receiver);

    let mut lowering = Lowering {
        lines: model.line_index(),
        arrays: unit.arrays,
        directs: unit.directs,
        in_range: Vec::new(),
        counters: counters(function),
        mutable: unit.mutable,
        sealed: unit.sealed,
        slotted: unit.slotted,
        constructs: unit.constructs,
        bases: unit.bases,
        properties: unit.properties,
        method_names: unit.method_names,
        accessors: unit.accessors,
        db,
        model,
        builder,
        locals,
        globals: declared_global,
        native_callees,
        decorated: unit.decorated,
        suite: unit.facts.suite,
        lazily_bound: unit.facts.lazily_bound,
        layouts,
        methods,
        signatures,
        ret,
        loops: Vec::new(),
        handling: Vec::new(),
        owner: unit.owner.map(str::to_string),
        zero_super,
        language: unit.language,
        soundness: unit.soundness,
        private: unit.private,
        types: unit.types,
        rewrites: unit.rewrites,
        type_arguments: HashSet::new(),
        recheck_licences: unit.recheck_licences,
        bind_functions_early: unit.bind_functions_early,
        unwound: Vec::new(),
        comprehensions: 0,
        unnarrowed: None,
        rebound_later: evaluation_order::reads_rebound_later(&function.body),
        generator: None,
        delegations: 0,
        contexts: 0,
        cleanups: Vec::new(),
        drained_prelude: None,
        captures: own_captures,
        owned_cells,
        environment: environment.as_ref().map(|environment| Closures {
            class: environment.name.clone(),
            register: env_register.unwrap_or(RegisterId(0)),
            lambdas: nested
                .iter()
                .filter_map(|entry| {
                    entry
                        .lambda
                        .or(entry.generator_expression)
                        .map(|range| (span(range), entry.def.name.to_string()))
                })
                .collect(),
            ready: HashSet::new(),
            settled: closures::bound_only_by_their_def(&function.body),
            outer: outer_register,
            per_closure,
        }),
    };
    lowering.check_parameters(function)?;
    if let Some((parameter, _)) = &underscore_at_entry {
        lowering.bind_underscore_at_entry(parameter)?;
    }
    lowering.block(&function.body)?;

    // a body that falls off the end returns `None` — python's implicit return. what it
    // needs is a representation the declared return type can hold: the plain fit for
    // `None`, a widening for `object`. anything narrower is a type error the checker has
    // already reported, and there is genuinely nothing to return there
    if !lowering.builder.is_sealed(lowering.builder.current_block()) {
        let ret = lowering.ret.clone();
        let value = lowering
            .coerce(Value::None, &RType::NONE, &ret)
            .map_err(|_| {
                Decline::new("control reaches the end of a function that must return a value")
            })?;
        lowering.builder.terminate(Terminator::Return(value));
    }

    let mut lowered = lowering.builder.finish();
    lowered.binding = binding;
    if named_by_its_frame {
        lowered.nested = Some(by_ir::function::NestedName {
            name: python_name,
            qualname: qualname.clone(),
            annotations: nested_annotations(captures),
        });
    }
    // the environment's methods are the nested bodies, lowered with the environment
    // as the receiver — so a captured read is a field read like any other
    let environments = match environment {
        None => Vec::new(),
        Some(environment) => {
            let receiver = RType::Instance {
                class: environment.name.clone(),
                exact: false,
            };
            // the environment is a class like any other, and its methods have to be
            // able to see its layout — otherwise a captured read has no field type
            let inner_unit = Unit {
                layouts,
                methods,
                frame: Some(&qualname),
                environment_suffix: None,
                ..unit
            };
            let mut lowered_methods = Vec::with_capacity(nested.len());
            // an environment a *nested* function needed is another sibling: a function
            // two levels deep has one of its own
            let mut inner_environments = Vec::new();
            for entry in &nested {
                let (mut method, inner) = lower_function_with_receiver(
                    inner_unit,
                    &entry.def,
                    Some(Receiver::Implicit(&receiver)),
                    Some(entry),
                    &[],
                    Frame::AsWritten,
                )?;
                inner_environments.extend(inner);
                method.owner = Some(environment.name.clone());
                method.exported = false;
                lowered_methods.push(method);
            }
            // the frame's own environment is a sibling with no methods: it exists to
            // hold the cells the closures reach through `$outer`. it comes *first*
            // because the closure's struct names it
            let mut all: Vec<by_ir::function::ClassIr> = outer_environment
                .into_iter()
                .map(|outer| by_ir::function::ClassIr {
                    resume: None,
                    keywords: Vec::new(),
                    exported: false,
                    slots: None,
                    decorators: Vec::new(),
                    constants: Vec::new(),
                    slot_aliases: Vec::new(),
                    generic: false,
                    properties: Vec::new(),
                    name: outer.name,
                    fields: outer.fields,
                    methods: Vec::new(),
                    base: None,
                    inherited_init: false,
                    fields_are_parameters: true,
                    dataclass: false,
                    immutable: false,
                    environment: true,
                    mutable: false,
                    unchecked_licences: false,
                })
                .collect();
            all.push(by_ir::function::ClassIr {
                resume: None,
                keywords: Vec::new(),
                exported: false,
                slots: None,
                decorators: Vec::new(),
                constants: Vec::new(),
                slot_aliases: Vec::new(),
                generic: false,
                properties: Vec::new(),
                name: environment.name.clone(),
                fields: environment.fields,
                methods: lowered_methods,
                base: None,
                inherited_init: false,
                fields_are_parameters: true,
                dataclass: false,
                immutable: false,
                environment: true,
                mutable: false,
                unchecked_licences: false,
            });
            all.extend(inner_environments);
            all
        }
    };
    Ok((lowered, environments))
}

/// the signature of every method of every emitted class, by class then method
type Methods = HashMap<String, HashMap<String, Signature>>;

/// the `@property` halves every emitted class lowers a body for, by class then attribute
///
/// they are deliberately not in [`Methods`]: the class publishes one `property` under the
/// attribute's name and the two bodies sit beside it under `$get` and `$set`, so a table
/// keyed by method name has nowhere to put a pair that shares one name. a site wanting to
/// call a half directly has nowhere else to find out that it exists or what it takes
type Accessors = HashMap<String, HashMap<String, PropertyHalves>>;

/// the bodies a property's halves lowered to, each with the symbol holding it
///
/// a half is absent where the source wrote none — a read-only property has no setter, and
/// python answers a write to one by raising. leaving it absent is what keeps that answer:
/// the write finds nothing to call directly and takes the descriptor protocol below,
/// where the `property` object refuses it in python's own wording
#[derive(Default)]
struct PropertyHalves {
    getter: Option<(String, Signature)>,
    setter: Option<(String, Signature)>,
}

/// the parts of a module's lowering that do not change from function to function
///
/// they all travel together to every entry point, so they travel as one thing.
/// `layouts` is the exception that has to be *replaced* rather than shared: an
/// environment's methods need to see the environment's own layout
#[derive(Clone, Copy)]
struct Unit<'a> {
    /// the environment the module is being checked in, which every type query needs
    env: &'a ProgramEnvironment<'a>,
    /// the language the source is written in, which says whether a computed parameter default
    /// is snapshotted at the `def`
    language: Language,
    /// the runtime soundness checks the interpreted build makes — see
    /// [`LowerOptions::soundness`]
    soundness: &'a by_transforms::SoundnessSites,
    /// the module's `private` symbols, and the name the module binds each under
    private: &'a module_private::ModulePrivate<'a>,
    /// the module's type expressions, and what each is evaluated as
    types: &'a evaluated_types::EvaluatedTypes<'a>,
    /// what the python written for each definition says of lowering it
    rewrites: &'a Rewrites,
    /// whether each iteration of a loop gets its own binding
    ///
    /// python shares one binding across a whole loop, so a closure made inside it sees the last
    /// value. basedpython gives each iteration its own, unless the project asks for python's
    unique_loop_bindings: bool,
    /// the names the module spells, and how each parameter list in it that repeats `_` is
    /// lowered, which is what every parameter is published under
    written: &'a by_transforms::WrittenNames<'a>,
    /// whether each licensed direct call re-asks the lookup it skips — see
    /// [`LowerOptions::recheck_licences`]
    recheck_licences: bool,
    /// see [`LowerOptions::bind_functions_early`]
    bind_functions_early: bool,
    db: &'a dyn ty_python_semantic::Db,
    model: &'a SemanticModel<'a>,
    native_callees: &'a HashSet<String>,
    /// the module-level functions whose name a decorator rebinds, so a call through
    /// that name has to resolve it rather than reach the native entry
    decorated: &'a HashSet<String>,
    /// the module body, every module-level definition it goes on running below and every
    /// attribute a `del` in it names — see [`ModuleFacts`]. the body is what a class is asked
    /// about a base's base by, which is what says whether its own fields sit inside a base's
    /// instance or past one
    facts: &'a ModuleFacts<'a>,
    layouts: &'a Layouts,
    methods: &'a Methods,
    /// the `@property` halves each emitted class lowers a body for — see [`Accessors`]
    accessors: &'a Accessors,
    /// the signature of each module-level function, so a call can coerce its
    /// arguments to what the callee actually takes
    signatures: &'a HashMap<String, Signature>,
    /// which module-level functions have an unboxed edition, and where
    arrays: &'a ArrayEditions,
    /// the module-level coroutines a *direct* edition was emitted for, so an `await`
    /// of one calls the body instead of building a coroutine — see
    /// [`lower_direct_edition`]
    directs: &'a HashSet<String>,
    /// each emitted class's base, so an upcast can be recognised as free
    bases: &'a HashMap<String, String>,
    /// the classes emitted as *mutable* heap types. python can rebind a method on one
    /// or subclass it, so a call on one goes through a test rather than straight to a
    /// body — see [`Lowering::dispatch_candidates`]
    mutable: &'a HashSet<String>,
    /// the emitted classes that are *not* mutable heap types: a static type python can
    /// neither write to nor derive from, so a value that passes an `isinstance` against
    /// one is exactly that layout. it is what licenses a class pattern to read fields —
    /// see [`class_pattern_reads`]
    sealed: &'a HashSet<String>,
    /// the classes that declare `__slots__`, a `data class` among them, and whose
    /// instances therefore have no dict to hold a value shadowing a method — see
    /// [`Lowering::keeps_instance_dict`]
    slotted: &'a HashSet<String>,
    /// the classes whose body writes a `__new__`, which is what a construction of one
    /// has to reach — see [`Lowering::construct`]
    constructs: &'a HashSet<String>,
    /// the attributes each emitted class publishes as a `property` — see
    /// [`published_properties`]
    properties: &'a HashMap<String, HashSet<String>>,
    /// the method names each emitted class with an instance dict binds, which an attribute
    /// written on an instance is kept in that dict for — see [`methods_through_bases`]
    method_names: &'a HashMap<String, HashSet<String>>,
    /// the class whose body the frame being lowered is written in, which is what
    /// decides how python mangles a private name — see [`mangled`]. a nested frame
    /// inherits it, because the mangling follows the source and not the receiver
    owner: Option<&'a str>,
    /// the `__qualname__` of the frame a nested function is written in, which names the
    /// nested one — see [`by_ir::function::Function::nested`]. only a nested frame has
    /// one: anything else is named by its class and its own name
    frame: Option<&'a str>,
    /// what the environment of the frame being lowered is named after beyond its `def`,
    /// where the `def`'s name is not enough to tell it apart — see [`lower_accessor`]. a
    /// frame nested inside takes its name from this one's environment, so it is never
    /// handed down
    environment_suffix: Option<&'a str>,
}

/// what a nested function reads through its environment
struct Captured {
    class: String,
    /// the register holding the environment
    receiver: RegisterId,
    /// captures read by copy — the value cannot change, so a register is faster
    names: HashSet<String>,
    /// captures that are shared cells: both frames read and write one field
    cells: HashSet<String>,
    /// whether this frame reads these through a *capture* rather than owning them
    free: bool,
}

/// where a name's value lives
///
/// a register is the fast case and the common one. a *field* is what makes a value
/// outlive the frame that wrote it, which is what a closure over a mutable name and
/// a generator's state across a suspension both need — so the two are the same
/// mechanism, reached through the same two methods
#[derive(Clone)]
enum Place {
    Register(RegisterId),
    /// a name this frame declares `global`: it lives in the module namespace, and
    /// neither half of it is a register
    ///
    /// the declaration is not a hint the write can ignore. python's binding is the
    /// module's, so a write is visible at once to every other reader — and *this*
    /// frame's own later reads have to come back out of the namespace too, or the
    /// two halves stop agreeing with each other rather than with the module
    Global {
        name: String,
    },
    /// a field of a receiver register: a capture neither frame writes, copied in
    /// where the `def` runs
    Field {
        receiver: RegisterId,
        class: String,
        name: String,
        ty: RType,
    },
    /// a *shared* cell — a field both frames write, so both see one value.
    ///
    /// it starts unset, and reading it before a write is `UnboundLocalError`. so a cell is
    /// held in a representation with an unset value distinct from every value it could
    /// hold — see [`has_an_unset_value`]
    Cell {
        receiver: RegisterId,
        class: String,
        name: String,
        /// whether this frame *closes over* the name rather than owning it, which
        /// decides whether an unset read is `NameError` or `UnboundLocalError`
        free: bool,
        ty: RType,
    },
    /// a field of an environment further up the chain
    ///
    /// reading it walks `$outer` from this frame's receiver, which is why a place
    /// cannot just be a receiver register: the receiver has to be *derived*
    Chained {
        /// the classes to walk, this frame's receiver first and the one holding the
        /// field last. always at least two long
        path: Vec<String>,
        name: String,
        ty: RType,
    },
}

/// how a function's receiver relates to its written parameters
///
/// a method's `self` is the first parameter in the source; a nested function has no
/// such parameter at all, so its environment has to be *prepended*. getting this
/// wrong silently binds the receiver to the first real argument
#[derive(Clone, Copy)]
enum Receiver<'a> {
    /// the ast's first parameter *is* the receiver
    Explicit(&'a RType),
    /// the receiver is synthetic and comes before every written parameter
    Implicit(&'a RType),
}

impl<'a> Receiver<'a> {
    fn rtype(self) -> &'a RType {
        match self {
            Self::Explicit(rtype) | Self::Implicit(rtype) => rtype,
        }
    }

    /// the class a method's receiver is an instance of, when it is one
    fn owner(self) -> Option<String> {
        match self.rtype() {
            RType::Instance { class, .. } => Some(class.clone()),
            _ => None,
        }
    }
}

/// which of the two things a suspension was
///
/// only an *async generator* distinguishes them, but every generator records it: the
/// field costs one `Py_ssize_t` and having it always written is what lets one resume
/// method serve all three surfaces
#[derive(Clone, Copy)]
enum Suspension {
    /// the frame is waiting on something else, and the wait has to reach whatever is
    /// driving it
    Awaited = 0,
    /// the frame produced an item
    Yielded = 1,
}

/// the delegation a suspension waits inside
///
/// python raises an exception thrown into a frame suspended in `yield from` or `await` at
/// the delegation, where a `StopIteration` is not an error at all: it is the inner
/// iterator finishing, and its value is what the expression evaluates to. that is how an
/// inner iterator's `throw` that ends it hands back a result
#[derive(Clone, Copy)]
struct Delegated<'a> {
    /// the register the expression's value is left in
    result: RegisterId,
    /// where the lowering continues once the delegation has finished
    finished: BlockId,
    /// where the inner iterator is kept across the suspension
    iterator: &'a Place,
}

/// how a `with` block reaches the half of the protocol it calls on its way out
#[derive(Clone)]
enum ContextExit {
    /// straight to the `__exit__` of the class the manager is known to be, which the
    /// compiler emitted as an immutable type — see [`Lowering::protocol_owner`]. nothing
    /// can rebind the method, so where it is reached from does not matter
    Direct(String),
    /// through the `__exit__` or `__aexit__` [`Op::BindExit`] looked up as the block was
    /// entered, kept where it survives the body
    Bound(Place),
}

/// something an early exit has to run before it transfers control
#[derive(Clone)]
enum Cleanup {
    /// a `finally` body, inlined at each exit
    Finally(Vec<Stmt>),
    /// a context manager's `__exit__`, on the normal path.
    ///
    /// a *place* rather than a register, because inside a generator the manager
    /// has to survive every suspension the body makes — and a register does not
    /// come back from one. the flag says which protocol: leaving an `async with`
    /// by `return` still has to *await* the exit
    Context {
        manager: Place,
        is_async: bool,
        exit: ContextExit,
    },
    /// an `except` block's handled exception, put back on the way out
    ///
    /// `exception` is what the block marked as handled and `previous` is what that
    /// displaced. a suspension inside the block gives `previous` back to whoever
    /// resumed the frame and takes `exception` back when it is resumed again
    Handled {
        previous: RegisterId,
        exception: RegisterId,
    },
    /// a generator's parked loop iterator, let go of on the way out of the loop
    Iterator(Place),
    /// the name an `except ... as` binds, unbound on the way out of its handler
    Unbind(Place),
}

/// an assignment target with its location parts already evaluated
///
/// a plain assignment could re-derive them, but an augmented one must not: it reads
/// and writes *one* location, so `xs[f()] += 1` has to call `f` exactly once
#[derive(Clone)]
enum Location {
    Place(Place),
    Attribute {
        receiver: Value,
        receiver_ty: RType,
        name: String,
    },
    Item {
        container: Value,
        index: Value,
    },
    /// one slot of an unboxed array, at its own offset
    Element {
        array: Value,
        index: Value,
        element: RType,
    },
}

/// which display is being built, and how a `*` in it is merged
#[derive(Clone, Copy, PartialEq, Eq)]
enum Display {
    List,
    Set,
    Tuple,
    Dict,
}

impl Display {
    fn rtype(self) -> RType {
        match self {
            Self::List => RType::LIST,
            Self::Set | Self::Tuple | Self::Dict => RType::OBJECT,
        }
    }

    fn build(self, dest: RegisterId, items: Vec<Value>) -> Op {
        match self {
            Self::List => Op::BuildList {
                dest,
                items,
                moves: BTreeSet::new(),
            },
            Self::Set => Op::BuildSet { dest, items },
            Self::Tuple => Op::BuildTuple {
                dest,
                items,
                moves: BTreeSet::new(),
            },
            Self::Dict => Op::BuildDict { dest, pairs: items },
        }
    }
}

/// the state machine a generator's `$resume` method is
struct Generator {
    class: String,
    /// where each `yield` lowered so far leaves the frame and comes back
    resumptions: Vec<generators::Resumption>,
    /// how many `for` loops have taken an iterator field
    iterators: usize,
    /// the suspensions lowered so far that wait inside a delegation
    delegations: Vec<by_ir::function::Delegation>,
    /// whether each suspension writes its kind — see [`generators::KIND_FIELD`]
    records_kinds: bool,
}

/// the closure environment a frame allocates
struct Closures {
    class: String,
    /// the register holding the instance
    register: RegisterId,
    /// `lambda or generator expression range -> generated method name`, so the
    /// *expression* can find the method the closure analysis made for it
    lambdas: HashMap<(u32, u32), String>,
    /// the nested functions whose `def` has been lowered, so the environment is
    /// live and a call to one can go straight to its native entry point
    ready: HashSet<String>,
    /// the nested functions the frame binds nowhere but at their own `def`, which is
    /// what makes the name still hold what that `def` put there — see
    /// [`closures::bound_only_by_their_def`]
    settled: HashSet<String>,
    /// the register holding the environment this one's `$outer` points at, when
    /// that is a *sibling* of this frame rather than the frame's own receiver
    outer: Option<RegisterId>,
    /// what each closure's environment is seeded with, when one is allocated *there*
    /// rather than once per frame.
    ///
    /// that is what makes a loop's binding per-iteration: the closure holds the
    /// values as they were where it was written. only an environment with no cells
    /// can work this way — a cell exists to be shared, and a fresh one is not
    per_closure: Option<PerClosure>,
}

/// how the environment of a frame allocating one at each closure is seeded
#[derive(Clone)]
struct PerClosure {
    /// every field of the environment, in the order the class declares them
    fields: Vec<String>,
    /// nested function name -> the fields it reads
    ///
    /// the other fields are another closure's, and what they hold where this one is made
    /// may not have been bound yet, so they are left unset
    seeds: HashMap<String, HashSet<String>>,
}

/// a function's representations, derived without lowering its body
///
/// the direct-call fast path needs a callee's signature *before* the callee is
/// lowered, because a method may call a sibling — or itself. deriving it here
/// keeps one definition of what a signature is
#[derive(Clone)]
struct Signature {
    params: Vec<(String, RType)>,
    /// the default for each parameter, `None` where it has none
    defaults: Vec<Option<Value>>,
    /// whether the trailing parameters are `*args` and `**kwargs`. both hold a real
    /// python object the wrapper builds, so the body sees a `tuple` and a `dict`
    vararg: bool,
    kwarg: bool,
    /// how many of `params` are positional-only, and how many keyword-only. the two
    /// bound the run a caller may fill positionally
    posonly: usize,
    kwonly: usize,
    ret: RType,
    /// the indices of parameters the boundary can only *sometimes* establish
    ///
    /// see [`by_ir::function::Function::deferring`]
    deferring: Vec<usize>,
    /// the indices of parameters whose default is not an immediate
    ///
    /// see [`by_ir::function::Function::computed_defaults`]
    computed_defaults: Vec<usize>,
}

impl Signature {
    /// whether a parameter python would have be given a default is required here: basedpython
    /// lets one follow a defaulted one, and the interpreted definition declares it a default
    /// that stands for no argument at all
    fn required_after_a_default(&self) -> bool {
        let packed = usize::from(self.vararg) + usize::from(self.kwarg);
        let positional = self
            .params
            .len()
            .saturating_sub(packed)
            .saturating_sub(self.kwonly);
        !by_ir::function::required_after_a_default(positional, |index| {
            self.defaults.get(index).is_some_and(Option::is_some)
                || self.computed_defaults.contains(&index)
        })
        .is_empty()
    }
}

/// the compiled body an operator reaches directly, and the representations it speaks
///
/// see [`Lowering::operator_dunder`], which is the only thing that builds one
struct OperatorCall {
    owner: String,
    callee: String,
    /// the receiver's representation and the operand's, in that order
    params: Vec<RType>,
    ret: RType,
}

/// the chain a call site writes out in place of asking the object protocol
struct Dispatch {
    /// the emitted classes tested, in the order the tests are written
    candidates: Vec<String>,
    /// the representations every candidate takes its arguments in
    params: Vec<RType>,
    /// the representation every candidate's body answers with
    produced: RType,
    /// what the *site* hands on, which the arm the tests fall through to has to meet too
    site: RType,
}

/// how many emitted classes one call site tests before it settles for the protocol
///
/// each candidate costs a compare, and a whole method body the c compiler is then free
/// to inline behind it, so the chain earns its place only while it stays well under what
/// a lookup on the type costs. a hierarchy wider than this still runs — every class of it
/// through the arm the tests fall through to
const DISPATCH_CANDIDATES: usize = 4;

/// the suffix distinguishing a function's unboxed edition from its boxed one
const ARRAY_EDITION: &str = "$arr";

/// which parameters of each module-level function its unboxed edition takes as
/// buffers, keyed by the function's name
/// which parameters one edition takes as buffers, and of what, in index order
type ArraySignature = Vec<(usize, RType)>;

/// the editions each module-level function has, keyed by its name
type ArrayEditions = BTreeMap<String, Vec<ArraySignature>>;

/// the buffer signatures each function's parameters are handed by calls in this
/// unit — see [`supplied_arrays`]
type SuppliedArrays = HashMap<String, BTreeSet<ArraySignature>>;

/// the symbol one edition is emitted under
///
/// the element types are in the name because a callee handed a `list[float]` by one
/// caller and a `list[int]` by another needs one edition each — one body cannot have
/// two representations, and neither can one symbol
fn edition_name(function: &str, signature: &[(usize, RType)]) -> String {
    let mut out = format!("{function}{ARRAY_EDITION}");
    for (index, rtype) in signature {
        let _ = write!(
            out,
            "{index}{}",
            by_ir::rtype::tuple_mangle(std::slice::from_ref(rtype))
        );
    }
    out
}

/// which parameters a second, unboxed edition of this function would take as buffers
///
/// a `list[T]` of unboxed elements *can* be a buffer; whether it may be is the same
/// question [`buffer_safe`] asks of a list built here, asked of one handed in. the
/// answer depends only on this function, so it is settled before any body is lowered
fn array_editions(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    function: &ast::StmtFunctionDef,
    layouts: &Layouts,
    arrays: &ArrayEditions,
    supplied: &SuppliedArrays,
) -> Vec<ArraySignature> {
    if generators::holds_no_buffers(function) {
        return Vec::new();
    }
    // a variadic parameter holds a tuple or a dict the boundary built, never a buffer
    let named = || {
        function
            .parameters
            .posonlyargs
            .iter()
            .chain(function.parameters.args.iter())
            .chain(function.parameters.kwonlyargs.iter())
    };
    // a parameter whose *annotation* pins an element representation gives one edition
    // on its own; a generic `list[T]` pins none, so the unit's own call sites are what
    // say which to build
    let declared: ArraySignature = named()
        .enumerate()
        .filter_map(|(index, parameter)| {
            let rtype = parameter
                .parameter
                .inferred_type(model)
                .and_then(|ty| mapper::map_local_type(db, env, ty, layouts).ok())
                .filter(|rtype| matches!(rtype, RType::Array(_)))?;
            Some((index, rtype))
        })
        .collect();

    let mut found: BTreeSet<ArraySignature> = BTreeSet::new();
    if !declared.is_empty() {
        found.insert(declared);
    }
    if let Some(signatures) = supplied.get(function.name.as_str()) {
        found.extend(signatures.iter().cloned());
    }
    let names: Vec<&str> = named()
        .map(|parameter| parameter.parameter.name.as_str())
        .collect();
    let int_index = |index: &Expr| {
        index
            .inferred_type(model)
            .and_then(|ty| map_type_with(db, env, ty, layouts).ok())
            .is_some_and(|rtype| indexes_a_buffer(&rtype))
    };
    found
        .into_iter()
        .filter(|signature| {
            signature.iter().all(|(index, _)| {
                names
                    .get(*index)
                    .is_some_and(|name| buffer_safe(&function.body, name, arrays, &int_index))
            })
        })
        .collect()
}

/// the buffer representation each module-level function's parameters are *handed*
/// by calls within this unit
///
/// only where every call agrees: two call sites supplying different element types
/// would need an edition each, and picking between them at a call would need the
/// argument's representation, which is what this is computing
fn supplied_arrays(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    suite: &[Stmt],
    layouts: &Layouts,
) -> SuppliedArrays {
    let mut seen: SuppliedArrays = HashMap::new();
    for stmt in suite {
        let Stmt::FunctionDef(function) = stmt else {
            continue;
        };
        for statement in walk(&function.body) {
            for expr in crate::closures::statement_expressions(statement) {
                crate::closures::visit_expressions(expr, &mut |child| {
                    let Expr::Call(call) = child else { return };
                    let Expr::Name(callee) = call.func.as_ref() else {
                        return;
                    };
                    let signature: ArraySignature = call
                        .arguments
                        .args
                        .iter()
                        .enumerate()
                        .filter_map(|(index, argument)| {
                            let rtype = argument
                                .inferred_type(model)
                                .and_then(|ty| mapper::map_local_type(db, env, ty, layouts).ok())
                                .filter(|rtype| matches!(rtype, RType::Array(_)))?;
                            Some((index, rtype))
                        })
                        .collect();
                    if !signature.is_empty() {
                        seen.entry(callee.id.to_string())
                            .or_default()
                            .insert(signature);
                    }
                });
            }
        }
    }
    seen
}

#[expect(
    clippy::too_many_arguments,
    reason = "a signature is read before any `Unit` exists, from the parts one is made of"
)]
fn signature(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    written: by_transforms::WrittenNames,
    function: &ast::StmtFunctionDef,
    layouts: &Layouts,
    receiver: Option<Receiver<'_>>,
    arrays: &[(usize, RType)],
) -> Lowered<Signature> {
    let parameters = &function.parameters;

    let mut params = Vec::with_capacity(parameters.args.len() + 1);
    let mut defaults: Vec<Option<Value>> = Vec::with_capacity(parameters.args.len() + 1);
    let mut deferring = Vec::new();
    let mut computed_defaults = Vec::new();
    // a synthetic receiver comes before every written parameter, and its name
    // cannot collide with one because `$` is not an identifier character
    if let Some(Receiver::Implicit(rtype)) = receiver {
        params.push(("$env".to_string(), rtype.clone()));
        defaults.push(None);
    }
    // through the shared helper, because the indices this records for a computed
    // default are read back against the same order when the environment is given a
    // field for each — two orders would fill a field nothing reads
    let named = named_parameters(parameters).collect::<Vec<_>>();

    // a parameter's register has to cover every value written into it, and its own
    // body is one of the writers. an *unannotated* parameter is declared by its
    // default — ty reads `def quote_from_bytes(bs, safe='/')` as taking a `str` — and
    // python is perfectly happy for the body to rebind the name, which
    // `safe = safe.encode('ascii', 'ignore')` does. a register shaped for the default
    // then either refuses that store or narrows it with a check, and the check raises
    // on a call the interpreter answers without complaint
    //
    // this lives here rather than where the body is lowered because a parameter's
    // representation is part of the calling convention: a caller coerces its arguments
    // to it and the boundary unboxes to it, so every reader of the signature has to
    // see the same widening the body will
    //
    // the editions are deliberately empty rather than the real ones. which lists live
    // in an unboxed buffer is still being settled when the signature tables are built,
    // so consulting them here would make a signature depend on *when* it was computed.
    // a parameter that already is a buffer is left alone below for the same reason
    //
    // no class counts as sealed here either, so no class pattern narrows a binding. the
    // set that says which classes are sealed is not settled until every layout is, and a
    // name a pattern binds is only asked about here to *widen* the parameter of the same
    // name — which the boxed answer already does
    let rebound: HashMap<String, RType> = local_representations(
        db,
        env,
        model,
        function,
        layouts,
        &HashSet::new(),
        &ArrayEditions::new(),
    )
    .into_iter()
    .collect();

    for (index, parameter) in named.iter().enumerate() {
        // a *literal* default is evaluated once in python and cannot change, so
        // inlining it is the same thing.
        //
        // anything computed is evaluated once too — at definition time, which is
        // before this module's init has finished and is where the mutable-default
        // behaviour comes from. so the one object has to be kept somewhere every
        // call that omits the parameter reaches.
        //
        // a module-level function's twin is in the module dict and a method's is an
        // attribute of the interpreted class the fallback left there; either already
        // holds the object, so such a call is handed to it. a *nested* function was
        // never defined under a name of its own and has no twin — the frame that made
        // the closure evaluates the default where the `def` stands and parks it in the
        // environment instead, which the boundary reaches through slot zero
        let default = match &parameter.default {
            // basedpython carries a method's defaults to its overrides, so a parameter the
            // source leaves without one can still have one
            None => inherited_default(model, parameter)?,
            Some(expr) => match literal_value(expr) {
                Some(value) => Some(value),
                None => {
                    computed_defaults.push(params.len());
                    None
                }
            },
        };
        let rtype = match (index, receiver) {
            (0, Some(Receiver::Explicit(receiver))) => receiver.clone(),
            // the unboxed edition takes the buffer itself. it is never reached from
            // the boundary, so nothing here has to be established at a call
            _ if arrays.iter().any(|(at, _)| *at == index) => arrays
                .iter()
                .find(|(at, _)| *at == index)
                .map(|(_, rtype)| rtype.clone())
                .unwrap_or(RType::OBJECT),
            _ => {
                let ty = parameter
                    .parameter
                    .inferred_type(model)
                    .ok_or_else(|| Decline::new("a parameter has no inferred type"))?;
                // python's `float` annotation admits an `int`, so the body compiles
                // against a `double` and the boundary tests each call rather than
                // assuming one — see [`Function::deferring`].
                //
                // only a module-level function: deferring means calling the
                // interpreted twin, and a method's twin belongs to a *different*
                // class than the compiled receiver, while a nested function has no
                // python-visible name to have been defined under
                if receiver.is_none() && mapper::is_promoted_float(db, env, ty) {
                    deferring.push(params.len());
                    RType::FLOAT
                } else {
                    let rtype = map_type_with(db, env, ty, layouts)?;
                    // where `float` admits no `int` it still admits a subclass of
                    // `float`, which a `double` would strip of its type and its
                    // operators, so the boundary tests the call the same way
                    if receiver.is_none() && rtype == RType::FLOAT {
                        deferring.push(params.len());
                    }
                    rtype
                }
            }
        };
        let name = by_transforms::python_parameter_name(parameters, &parameter.parameter, written);
        let rtype = match rebound.get(name.as_str()) {
            // an unboxed edition's parameter *is* the caller's buffer, and a buffer is
            // not a value that widens: handing one out means copying it, and a copy is
            // a different list. the store in the body declines instead, as it already
            // did before a parameter's writes were counted at all
            Some(_) if matches!(rtype, RType::Array(_)) => rtype,
            Some(written) => {
                let covered = covering(&rtype, written);
                // slot zero is the receiver, which every field read in the body is
                // written against — a frame whose `self` has become an object no
                // longer has one to read a field off
                if covered != rtype && index == 0 && matches!(receiver, Some(Receiver::Explicit(_)))
                {
                    return Err(Decline::new(
                        "a method whose body rebinds its receiver is not lowered yet",
                    ));
                }
                covered
            }
            None => rtype,
        };
        // an immediate the parameter's representation cannot hold as itself is one the
        // boundary cannot write either: `x: float = 1` leaves python holding the `int`,
        // and a double would read it back as `1.0`. whoever holds a computed default
        // holds this one as the object python made — except the environment of a nested
        // function, which parks it only to unbox it into that same representation
        let default = match default {
            Some(value) if !value.stands_as_itself_in(&rtype) => {
                if matches!(receiver, Some(Receiver::Implicit(_))) {
                    return Err(Decline::new(format!(
                        "the default of `{name}` is a literal its `{rtype}` place cannot hold as itself"
                    )));
                }
                computed_defaults.push(params.len());
                None
            }
            default => default,
        };
        defaults.push(default);
        params.push((name.to_string(), rtype));
    }

    // the return type comes from the returns themselves rather than from the
    // annotation: ty has already checked the two agree, and the inferred type is
    // the one that says what representation the value actually has. with no
    // returns at all there is nothing to derive it from, and the annotation is
    // what a caller will read back — see [`return_type`]
    // `*args` and `**kwargs` are ordinary parameters holding an ordinary tuple and
    // dict — packing them is the boundary's job, not the body's
    if let Some(vararg) = &parameters.vararg {
        params.push((
            by_transforms::python_parameter_name(parameters, vararg, written).to_string(),
            RType::OBJECT,
        ));
        defaults.push(None);
    }
    if let Some(kwarg) = &parameters.kwarg {
        params.push((
            by_transforms::python_parameter_name(parameters, kwarg, written).to_string(),
            RType::OBJECT,
        ));
        defaults.push(None);
    }

    if let Some(operand) = operand_tested_by_class(model, written, function, &params)? {
        deferring.push(operand);
    }

    Ok(Signature {
        params,
        defaults,
        vararg: parameters.vararg.is_some(),
        kwarg: parameters.kwarg.is_some(),
        // counted from `params[0]`, which for a synthetic receiver is a slot no
        // keyword can reach either — a boundary reads this against the parameters it
        // has, not against the ones that were written
        posonly: by_transforms::positional_only_count(parameters, written)
            + usize::from(matches!(receiver, Some(Receiver::Implicit(_)))),
        kwonly: parameters.kwonlyargs.len(),
        ret: return_type(db, env, model, function, layouts)?,
        deferring,
        computed_defaults,
    })
}

/// the index of the operand a `.by` operator dunder tests before its body runs, where the
/// boundary is to hand an operand the test fails to the interpreted definition
///
/// the interpreted definition makes the test, and returns `NotImplemented` for an operand outside
/// the parameter's domain, which is how python moves on to the other operand. the compiled body
/// may only see an operand the test passes, so the test has to be the one the parameter's
/// representation already makes at the boundary: `isinstance(other, int)` for an unboxed `int`,
/// or the class of an emitted instance. the boundary then defers whatever it can't establish,
/// and what it establishes passes the test. any other test declines the function
fn operand_tested_by_class(
    model: &SemanticModel<'_>,
    written: by_transforms::WrittenNames,
    function: &ast::StmtFunctionDef,
    params: &[(String, RType)],
) -> Lowered<Option<usize>> {
    let Some((parameter, plan)) = model.operand_guard(function) else {
        return Ok(None);
    };
    let name = by_transforms::python_parameter_name(&function.parameters, parameter, written);
    let Some(index) = params
        .iter()
        .position(|(param, _)| param.as_str() == name.as_str())
    else {
        return Err(Decline::new(format!(
            "the operand `{name}` an operator dunder tests has no place in its signature"
        )));
    };
    let held = match &params[index].1 {
        RType::Primitive(Primitive::Int) => Some("int"),
        RType::Primitive(Primitive::Float) => Some("float"),
        RType::Primitive(Primitive::Bool) => Some("bool"),
        RType::Primitive(Primitive::Str) => Some("str"),
        RType::Primitive(Primitive::List) => Some("list"),
        RType::Instance { class, .. } => Some(class.as_str()),
        _ => None,
    };
    match plan {
        ty_python_semantic::ParametricIsPlan::Isinstance(
            ty_python_semantic::TargetSpelling::Rebuilt(spelling),
        ) if held.is_some_and(|held| spelling.source() == held) => Ok(Some(index)),
        _ => Err(Decline::new(format!(
            "`{}` tests its operand `{name}` against more than the class its representation holds",
            function.name
        ))),
    }
}

/// the name the first of a parameter list's repeated `_`s takes in the python, where that is
/// not `_` itself
///
/// an override's `_`s take the names the method it overrides gives those positions, and the
/// python a body mentioning `_` is transpiled to binds `_` to the first of them on entry:
///
/// ```python
/// class Quiet(Handler):
///     @override
///     def handle(self, event: int, source: str):
///         _ = event
///         del _
/// ```
///
/// every read of `_` that binding reaches is refused, so what it holds is never seen, but
/// whether it is bound is: `del _` succeeds on it. a generator keeps its locals in its
/// state object, where a `del` of one declines, so it has no way to tell and is not given
/// the binding
fn underscore_bound_at_entry(
    parameters: &ast::Parameters,
    written: by_transforms::WrittenNames,
) -> Option<String> {
    let first = parameters
        .iter()
        .find(|parameter| parameter.name() == "_")?;
    let name = by_transforms::python_parameter_name(parameters, first.as_parameter(), written);
    (name != "_").then(|| name.to_string())
}

/// the representation every `return` in a body agrees on
/// whether control can fall off the end of this body
///
/// deliberately shallow: a body ending in `return` or `raise` cannot, an `if` covering
/// every case whose branches all end that way cannot, and anything else is assumed to.
/// assuming wrongly costs a wider representation for the return, never a wrong one
fn reaches_the_end(body: &[Stmt]) -> bool {
    match body.last() {
        None => true,
        Some(Stmt::Return(_) | Stmt::Raise(_)) => false,
        Some(Stmt::If(node)) => {
            let covered = node
                .elif_else_clauses
                .iter()
                .any(|clause| clause.test.is_none());
            !covered
                || reaches_the_end(&node.body)
                || node
                    .elif_else_clauses
                    .iter()
                    .any(|clause| reaches_the_end(&clause.body))
        }
        // a `match` covers everything once an unguarded pattern that matches anything
        // stands in it: nothing below that case can run, and nothing after the statement
        // can either unless one of the bodies falls out of its own end. this is the same
        // question [`Lowering::match_statement`] settles as `fell_through`, and the two
        // have to agree — a `match` read as falling through when the lowering builds no
        // such edge widens the return of a function whose every case returns an `int`
        Some(Stmt::Match(node)) => {
            match node
                .cases
                .iter()
                .position(|case| case.guard.is_none() && irrefutable(&case.pattern))
            {
                None => true,
                Some(covering) => node.cases[..=covering]
                    .iter()
                    .any(|case| reaches_the_end(&case.body)),
            }
        }
        Some(_) => true,
    }
}

/// whether the emitter has a slot adapter for this dunder
///
/// [`fills_a_type_slot`] is the whole of CPython's `slotdefs`; this is the part of
/// it the emitter can write a slot for. a dunder in neither is ordinary and the
/// method table answers it, and one in the first but not this is a decline —
/// whether the class body wrote it as a `def` or as an assignment
fn has_a_slot_adapter(name: &str) -> bool {
    matches!(
        name,
        "__new__"
            | "__repr__"
            | "__str__"
            | "__len__"
            | "__bool__"
            | "__hash__"
            | "__eq__"
            | "__ne__"
            | "__lt__"
            | "__le__"
            | "__gt__"
            | "__ge__"
            | "__add__"
            | "__radd__"
            | "__sub__"
            | "__rsub__"
            | "__mul__"
            | "__rmul__"
            | "__truediv__"
            | "__rtruediv__"
            | "__aiter__"
            | "__anext__"
            | "__await__"
            | "__iter__"
            | "__next__"
            | "__getitem__"
            | "__setitem__"
            | "__delitem__"
            | "__int__"
            | "__float__"
            | "__index__"
            | "__contains__"
            | "__neg__"
            | "__pos__"
            | "__abs__"
            | "__invert__"
            | "__call__"
            | "__get__"
            | "__iadd__"
            | "__isub__"
            | "__imul__"
            | "__itruediv__"
            | "__floordiv__"
            | "__rfloordiv__"
            | "__mod__"
            | "__rmod__"
            | "__divmod__"
            | "__rdivmod__"
            | "__lshift__"
            | "__rlshift__"
            | "__rshift__"
            | "__rrshift__"
            | "__and__"
            | "__rand__"
            | "__xor__"
            | "__rxor__"
            | "__or__"
            | "__ror__"
            | "__matmul__"
            | "__rmatmul__"
            | "__pow__"
            | "__rpow__"
            | "__ifloordiv__"
            | "__imod__"
            | "__ilshift__"
            | "__irshift__"
            | "__iand__"
            | "__ixor__"
            | "__ior__"
            | "__imatmul__"
            | "__del__"
            | "__getattr__"
    )
}

/// whether python reads this name out of a *type slot* rather than looking it up
///
/// that is the whole of what makes a dunder special to the emitter. `repr(x)` reads
/// `tp_repr` and never consults the name, so a method table entry would never be found
/// — such a method needs a slot adapter, and one we cannot write is a decline.
///
/// every *other* dunder is ordinary: `__reduce__`, `__enter__`, `__set_name__`,
/// `__format__` and the rest are found by name, which is exactly what the method table
/// provides. the list is CPython's `slotdefs`, which is finite and does not move
fn fills_a_type_slot(name: &str) -> bool {
    matches!(
        name,
        "__new__"
            | "__init__"
            | "__del__"
            | "__repr__"
            | "__str__"
            | "__hash__"
            | "__call__"
            | "__getattr__"
            | "__getattribute__"
            | "__setattr__"
            | "__delattr__"
            | "__lt__"
            | "__le__"
            | "__eq__"
            | "__ne__"
            | "__gt__"
            | "__ge__"
            | "__iter__"
            | "__next__"
            | "__get__"
            | "__set__"
            | "__delete__"
            | "__len__"
            | "__getitem__"
            | "__setitem__"
            | "__delitem__"
            | "__contains__"
            | "__await__"
            | "__aiter__"
            | "__anext__"
            | "__bool__"
            | "__index__"
            | "__int__"
            | "__float__"
            // `__complex__` is deliberately absent: `PyNumberMethods` has `nb_int`,
            // `nb_float` and `nb_index` but no complex field at all, so `complex(x)`
            // looks the name up on the type — which the method table answers
            | "__neg__"
            | "__pos__"
            | "__abs__"
            | "__invert__"
            | "__add__"
            | "__sub__"
            | "__mul__"
            | "__matmul__"
            | "__truediv__"
            | "__floordiv__"
            | "__mod__"
            | "__divmod__"
            | "__pow__"
            | "__lshift__"
            | "__rshift__"
            | "__and__"
            | "__xor__"
            | "__or__"
    ) || is_reflected_or_augmented_operator(name)
}

/// the `__r*__` and `__i*__` forms, which fill the same numeric slots
fn is_reflected_or_augmented_operator(name: &str) -> bool {
    let Some(stem) = name
        .strip_prefix("__r")
        .or_else(|| name.strip_prefix("__i"))
    else {
        return false;
    };
    let Some(stem) = stem.strip_suffix("__") else {
        return false;
    };
    matches!(
        stem,
        "add"
            | "sub"
            | "mul"
            | "matmul"
            | "truediv"
            | "floordiv"
            | "mod"
            | "divmod"
            | "pow"
            | "lshift"
            | "shift"
            | "and"
            | "xor"
            | "or"
    )
}

/// a register's value in the object representation, boxing only what is not one
///
/// a cell holds objects, and a parameter that is already one is already what the cell
/// wants — boxing it again is ill-formed, and the verifier says so
/// what a parameter that is a shared cell seeds the cell with: its own register where the
/// cell holds the parameter's representation, and its box where the cell is an `object`
fn seeded_cell(
    builder: &mut by_ir::builder::FunctionBuilder,
    id: RegisterId,
    cell: &RType,
) -> Value {
    if builder.register_type(id) == Some(cell) {
        return Value::Register(id);
    }
    boxed_object(builder, id)
}

/// whether a representation has a value of its own that says "unset", distinct from every
/// value it holds, which is what a cell needs before its first write: NULL for a single
/// reference, and the error value for a tagged `int`
fn has_an_unset_value(rtype: &RType) -> bool {
    *rtype == RType::INT || rtype.is_object_reference()
}

fn boxed_object(builder: &mut by_ir::builder::FunctionBuilder, id: RegisterId) -> Value {
    if builder.register_type(id) == Some(&RType::OBJECT) {
        return Value::Register(id);
    }
    let boxed = builder.temp(RType::OBJECT);
    builder.push(Op::Box {
        dest: boxed,
        src: Value::Register(id),
    });
    Value::Register(boxed)
}

/// the representation of a body that hands its pair back in registers, where it does
///
/// python builds a *fresh* tuple at every tuple display, so `f() is f()` is already
/// false for a body whose every `return` is one — which is what licenses handing the
/// elements back and building the object at the boundary instead. a body that passes
/// a tuple *through*,
///
/// ```python
/// def first(pair: tuple[int, int]) -> tuple[int, int]:
///     return pair
/// ```
///
/// is not one of those: `first(p) is p` is true, and a rebuilt tuple would answer
/// false. so the display is the whole gate, and it is syntactic on purpose — the
/// question is where the object came from, not what its type is
fn tuple_return_type(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    function: &ast::StmtFunctionDef,
    layouts: &Layouts,
) -> Option<RType> {
    let body = &function.body;
    // falling off the end hands back `None`, which no tuple representation holds
    if reaches_the_end(body) {
        return None;
    }
    let mut found: Option<RType> = None;
    // every `return` has to be seen, a `case` body's included — one this missed would
    // be lowered against a representation nothing proved it had
    for stmt in walk(body) {
        let Stmt::Return(node) = stmt else { continue };
        // a bare `return` is `None`, and so is a body with no `return` at all
        let value = node.value.as_deref()?;
        let Expr::Tuple(display) = value else {
            return None;
        };
        // `return *rest, x` has no length until it runs
        if display
            .elts
            .iter()
            .any(|elt| matches!(elt, Expr::Starred(_)))
        {
            return None;
        }
        let rtype = map_fixed_tuple(db, env, value.inferred_type(model)?, layouts)?;
        // the checker's length is what the struct is laid out from and the display's
        // is what fills it, so a body only compiles this way where they agree
        let RType::Tuple(slots) = &rtype else {
            return None;
        };
        if slots.len() != display.elts.len() {
            return None;
        }
        match &found {
            Some(existing) if *existing != rtype => return None,
            _ => found = Some(rtype),
        }
    }
    found
}

fn return_type(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    function: &ast::StmtFunctionDef,
    layouts: &Layouts,
) -> Lowered<RType> {
    if let Some(tuple) = tuple_return_type(db, env, model, function, layouts) {
        return Ok(tuple);
    }
    let body = &function.body;
    let mut found: Option<RType> = None;
    for stmt in walk(body) {
        let Stmt::Return(ret) = stmt else { continue };
        let rtype = match ret.value.as_deref() {
            None => RType::NONE,
            // a display the lowering wrote itself was never seen by the checker, and a list
            // display is a `list` whatever it holds — see `closures::ANNOTATION_READER`
            Some(Expr::List(display)) if display.node_index.load().as_u32().is_none() => {
                RType::LIST
            }
            Some(value) => {
                let ty = value
                    .inferred_type(model)
                    .ok_or_else(|| Decline::new("a returned expression has no inferred type"))?;
                map_type_with(db, env, ty, layouts)?
            }
        };
        found = Some(match found {
            Some(existing) if existing == rtype => rtype,
            // a `bit` and a `bool` are the same byte
            Some(RType::Primitive(Primitive::Bit | Primitive::Bool))
                if matches!(rtype, RType::Primitive(Primitive::Bit | Primitive::Bool)) =>
            {
                RType::BOOL
            }
            // anything else unifies at the widest representation rather than
            // declining: `object` holds either of them
            Some(_) => RType::OBJECT,
            None => rtype,
        });
    }
    // falling off the end returns `None` too, and it is as much a return as a written
    // one — a function whose only `return` is inside an `if` hands a caller back `None`
    // on the other path
    if let Some(existing) = found.clone()
        && existing != RType::NONE
        && reaches_the_end(body)
    {
        found = Some(RType::OBJECT);
    }
    if let Some(found) = found {
        return Ok(found);
    }
    // no `return` at all: either the body falls off the end, which is `None`, or it
    // always raises — and then the annotation is the only thing that says what a
    // caller reads back. getting this wrong is not a decline: the caller would take
    // the C function's error sentinel for a value
    match &function.returns {
        Some(annotation) => {
            let ty = annotation
                .inferred_type(model)
                .ok_or_else(|| Decline::new("a return annotation has no inferred type"))?;
            map_type_with(db, env, ty, layouts)
        }
        None => Ok(RType::NONE),
    }
}

/// the one representation that covers two writes to the same place
///
/// there is no union representation, so two that do not already agree meet at the
/// object at the top of the lattice. a `bit` and a `bool` are the same byte, and so
/// meet at `bool` rather than falling all the way up
fn covering(left: &RType, right: &RType) -> RType {
    if left == right {
        return left.clone();
    }
    if matches!(left, RType::Primitive(Primitive::Bit | Primitive::Bool))
        && matches!(right, RType::Primitive(Primitive::Bit | Primitive::Bool))
    {
        return RType::BOOL;
    }
    RType::OBJECT
}

/// the field a class pattern's subpattern reads, one entry per subpattern in the order
/// [`Lowering::pattern_branch`] reads them: the positional ones first, then the keywords
///
/// `Some((class, field, representation))` says the read is a load at a compile-time
/// offset into an emitted layout rather than an attribute lookup, and that what comes
/// out is held in the field's own representation — which is what lets
/// `case Point(a, b)` bind two machine integers instead of two boxed objects.
///
/// four things have to hold for that, and any one of them missing leaves the position
/// reading a boxed attribute like every other pattern:
///
/// - the pattern names a class **this module emits**, as the checker sees it. that is
///   the same identity [`Lowering::attribute`] reads a field on. the `isinstance` the
///   pattern runs is python's and believes `__class__`, so the offsets are only read
///   where the subject's type holds the layout, and a subject it does not reads every
///   position by lookup
/// - the class is not a mutable heap type. python can write to one of those, and
///   `__match_args__` is a name it could rebind — so which attribute a *position* names
///   is only settled for a class that is sealed
/// - the position resolves to a field the layout always has. an optional field may be
///   absent, and python answers an absent attribute in a class pattern by moving to the
///   next case rather than by raising, which a field read has no way to say
/// - the field is held in a representation a looked-up object narrows to, since the
///   lookup binds the same names the load does
fn class_pattern_reads(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    layouts: &Layouts,
    sealed: &HashSet<String>,
    node: &ast::PatternMatchClass,
) -> Vec<Option<(String, String, RType)>> {
    let env = &model.program_environment();
    let positional = node
        .arguments
        .iter_positionals()
        .filter(|pattern| !pattern.is_match_star())
        .count();
    let total = positional + node.arguments.iter_keywords().count();
    let unresolved = || vec![None; total];

    let Some(instance) = model.class_pattern_instance_type(&node.cls) else {
        return unresolved();
    };
    let Ok(RType::Instance { class, .. }) = map_type_with(db, env, instance, layouts) else {
        return unresolved();
    };
    if !sealed.contains(&class) {
        return unresolved();
    }
    let Some(fields) = layouts.get(&class) else {
        return unresolved();
    };
    // by the written name rather than the mangled one: a private name a class body
    // writes is stored under `_Owner__name`, and matching the raw name exactly is what
    // says no mangling stands between the pattern and the field
    //
    // a subject `isinstance` accepts without the layout is read by lookup instead, into
    // whatever the field's reads bind, so a field is only read at its offset where a
    // looked-up object can be narrowed to the representation it is held in
    let read = |name: &str| {
        fields
            .iter()
            .find(|field| {
                field.name == name
                    && !field.optional
                    && match &field.ty {
                        RType::Instance { class, .. } => layouts.contains_key(class),
                        other => *other == RType::OBJECT || narrowable(other),
                    }
            })
            .map(|field| (class.clone(), field.name.clone(), field.ty.clone()))
    };

    // the subpatterns after a basedpython `*_` name the *last* entries of
    // `__match_args__`, which is the count the checker resolves them against
    let star = node
        .arguments
        .iter_positionals()
        .position(ast::Pattern::is_match_star);
    let from_end = star.map_or(0, |at| {
        node.arguments
            .iter_positionals()
            .skip(at + 1)
            .filter(|pattern| !pattern.is_match_star())
            .count()
    });

    model
        .class_pattern_positional_attributes(&node.cls, positional, from_end)
        .iter()
        .map(|attribute| attribute.as_ref().and_then(|name| read(name.as_str())))
        .chain(
            node.arguments
                .iter_keywords()
                .map(|keyword| read(keyword.attr.as_str())),
        )
        .collect()
}

/// the representation each name a `case` pattern binds is held in
///
/// almost every binding holds a boxed object: a sequence element, a mapping value and
/// the subject itself all arrive as one. the exception is a class pattern over a class
/// this module emits, whose subpatterns read fields — see [`class_pattern_reads`].
///
/// [`local_representations`] and [`Lowering::pattern_branch`] both walk a pattern
/// through here, and they have to agree. a local declared narrower than the value the
/// lowering binds into it narrows with a check, and that check raises where python
/// simply binds
fn pattern_bindings<'a>(
    db: &dyn ty_python_semantic::Db,
    model: &SemanticModel<'_>,
    layouts: &Layouts,
    sealed: &HashSet<String>,
    pattern: &'a ast::Pattern,
    subject: &RType,
    out: &mut Vec<(&'a str, RType)>,
) {
    let recurse = |pattern: &'a ast::Pattern, subject: &RType, out: &mut _| {
        pattern_bindings(db, model, layouts, sealed, pattern, subject, out);
    };
    match pattern {
        // `case P as x:` binds the same value `P` was tested against
        ast::Pattern::MatchAs(node) => {
            if let Some(inner) = &node.pattern {
                recurse(inner, subject, out);
            }
            if let Some(name) = &node.name {
                out.push((name.as_str(), subject.clone()));
            }
        }
        ast::Pattern::MatchClass(node) => {
            let reads = class_pattern_reads(db, model, layouts, sealed, node);
            let subpatterns = node
                .arguments
                .iter_positionals()
                .filter(|pattern| !pattern.is_match_star())
                .chain(
                    node.arguments
                        .iter_keywords()
                        .map(|keyword| &keyword.pattern),
                );
            for (subpattern, read) in subpatterns.zip(reads) {
                let held = read.map_or(RType::OBJECT, |(_, _, rtype)| rtype);
                recurse(subpattern, &held, out);
            }
        }
        // every alternative of `P | Q` is tested against the same value, and so is every
        // conjunct of `P and Q`
        ast::Pattern::MatchOr(ast::PatternMatchOr { patterns, .. })
        | ast::Pattern::MatchAnd(ast::PatternMatchAnd { patterns, .. }) => {
            for alternative in patterns {
                recurse(alternative, subject, out);
            }
        }
        ast::Pattern::MatchSequence(node) => {
            for element in &node.patterns {
                recurse(element, &RType::OBJECT, out);
            }
        }
        ast::Pattern::MatchMapping(node) => {
            for (_, value) in node.key_pattern_pairs() {
                recurse(value, &RType::OBJECT, out);
            }
            if let Some(rest) = node.find_rest() {
                out.push((rest.as_str(), RType::OBJECT));
            }
        }
        // `*rest` binds a fresh `list`, whatever the sequence it came out of was
        ast::Pattern::MatchStar(node) => {
            if let Some(name) = &node.name {
                out.push((name.as_str(), RType::OBJECT));
            }
        }
        ast::Pattern::MatchValue(_) | ast::Pattern::MatchSingleton(_) => {}
    }
}

/// the representation each local needs, covering every value assigned to it
///
/// computed before any lowering, because a register is declared once and every
/// write to it has to fit
fn local_representations(
    db: &dyn ty_python_semantic::Db,
    env: &ProgramEnvironment<'_>,
    model: &SemanticModel<'_>,
    function: &ast::StmtFunctionDef,
    layouts: &Layouts,
    sealed: &HashSet<String>,
    arrays: &ArrayEditions,
) -> Vec<(String, RType)> {
    let body = &function.body;
    let mut order: Vec<String> = Vec::new();
    let mut found: HashMap<String, RType> = HashMap::new();

    let mut record =
        |name: &str, rtype: RType, found: &mut HashMap<String, RType>| match found.get(name) {
            None => {
                order.push(name.to_string());
                found.insert(name.to_string(), rtype);
            }
            Some(existing) => {
                let covered = covering(existing, &rtype);
                if covered != *existing {
                    found.insert(name.to_string(), covered);
                }
            }
        };

    // deliberately *not* `map_local_type`: that one may answer with an unboxed
    // array, and the array decision belongs to the two sites below that ask
    // `buffer_safe` first. a buffer handed out ungated is a list that escapes
    let peek = |expr: &Expr| -> RType {
        expr.inferred_type(model)
            .and_then(|ty| map_type_with(db, env, ty, layouts).ok())
            .unwrap_or(RType::OBJECT)
    };

    let int_index = |index: &Expr| indexes_a_buffer(&peek(index));

    // every plain name a target *list* binds, each with its own checker type: a
    // slot holds an object, and the name narrows back to what it is declared as
    let target_names = |target: &Expr| -> Vec<(String, RType)> {
        // only the names an assignment *binds*. `xs[i] = v` and `o.a = v` mutate
        // something that already exists — walking into them records the base as though
        // it had been assigned, which merges its representation with the plain one and
        // costs a buffer its whole reason for existing
        fn bound<'a>(target: &'a Expr, out: &mut Vec<&'a Expr>) {
            match target {
                Expr::Name(_) => out.push(target),
                Expr::Tuple(tuple) => tuple.elts.iter().for_each(|item| bound(item, out)),
                Expr::List(list) => list.elts.iter().for_each(|item| bound(item, out)),
                Expr::Starred(starred) => bound(&starred.value, out),
                _ => {}
            }
        }
        let mut names = Vec::new();
        bound(target, &mut names);
        names
            .into_iter()
            .filter_map(|child| match child {
                Expr::Name(name) => Some((name.id.to_string(), peek(child))),
                _ => None,
            })
            .collect()
    };

    // a `list` display whose elements all own nothing can live in a buffer of its
    // own. the *elements* decide it rather than the list's inferred type: a display
    // is where the representation is chosen, and the elements are right there —
    // *and* the name must never escape, or the function would decline where it used
    // to compile
    let no_buffers = generators::holds_no_buffers(function);
    let display_array = |expr: &Expr| -> Option<RType> {
        if no_buffers {
            return None;
        }
        // a comprehension is the usual way one of these is built, and its element
        // expression says the representation as directly as a display's items do
        if let Expr::ListComp(comprehension) = expr {
            let ty = peek(&comprehension.elt);
            return (ty.is_unboxed() && !ty.is_refcounted()).then(|| RType::Array(Box::new(ty)));
        }
        let Expr::List(display) = expr else {
            return None;
        };
        if display.elts.iter().any(Expr::is_starred_expr) {
            return None;
        }
        // an empty display says nothing about its elements, so the *checker* does:
        // a list built by appending is the usual way one of these is made
        if display.elts.is_empty() {
            return expr
                .inferred_type(model)
                .and_then(|ty| mapper::map_local_type(db, env, ty, layouts).ok())
                .filter(|rtype| matches!(rtype, RType::Array(_)));
        }
        let mut element: Option<RType> = None;
        for item in &display.elts {
            let ty = peek(item);
            if !ty.is_unboxed() || ty.is_refcounted() {
                return None;
            }
            match &element {
                Some(seen) if *seen != ty => return None,
                _ => element = Some(ty),
            }
        }
        element.map(|element| RType::Array(Box::new(element)))
    };

    for stmt in walk(body) {
        // a comprehension's target is a local of this frame — the comprehension is
        // desugared into it, under a spelling of its own (see `comprehension_scopes`) —
        // so a closure inside one captures it like any other
        let mut targets: Vec<(String, RType)> = Vec::new();
        for expr in crate::closures::statement_expressions(stmt)
            .into_iter()
            .chain(crate::closures::target_reads(stmt))
        {
            // what a lambda's body binds is the lambda's own
            crate::closures::visit_frame_expressions(expr, &mut |child| {
                // `x := v` binds wherever it stands, so it is a write like any other —
                // and one that hides inside an expression rather than standing as a
                // statement, which is why it is looked for here
                if let Expr::Named(node) = child
                    && let Expr::Name(name) = node.target.as_ref()
                {
                    targets.push((name.id.to_string(), peek(&node.value)));
                    return;
                }
                let generators = match child {
                    Expr::ListComp(node) => &node.generators[..],
                    Expr::SetComp(node) => &node.generators[..],
                    Expr::DictComp(node) => &node.generators[..],
                    Expr::Generator(node) => &node.generators[..],
                    _ => return,
                };
                for generator in generators {
                    targets.extend(target_names(&generator.target));
                }
            });
        }
        for (name, rtype) in targets {
            record(&name, rtype, &mut found);
        }
        match stmt {
            Stmt::Assign(node) => match node.targets.as_slice() {
                // the *name's* type where that earns an unboxed array: the display's
                // own type may be narrower than what the binding is declared as
                [Expr::Name(name)] => {
                    let rtype = display_array(&node.value)
                        .filter(|_| buffer_safe(body, name.id.as_str(), arrays, &int_index))
                        .unwrap_or_else(|| peek(&node.value));
                    record(name.id.as_str(), rtype, &mut found);
                }
                targets => {
                    for (name, rtype) in targets.iter().flat_map(&target_names) {
                        record(&name, rtype, &mut found);
                    }
                }
            },
            Stmt::AnnAssign(node) => {
                if let (Expr::Name(name), Some(value)) = (node.target.as_ref(), &node.value) {
                    let rtype = display_array(value)
                        .filter(|_| buffer_safe(body, name.id.as_str(), arrays, &int_index))
                        .unwrap_or_else(|| peek(value));
                    record(name.id.as_str(), rtype, &mut found);
                }
            }
            // `with a() as x:` binds `x` — and inside a generator that has to be a
            // field, because the body suspends while the block is still open
            Stmt::With(node) => {
                for item in &node.items {
                    let Some(target) = &item.optional_vars else {
                        continue;
                    };
                    for (name, rtype) in target_names(target) {
                        record(&name, rtype, &mut found);
                    }
                }
            }
            // what the name is given is the operation's result, which the right-hand operand
            // alone does not say: `x **= 0.5` on a float can be complex, `x /= 2` on an int is
            // a float
            Stmt::AugAssign(node) => {
                if let Expr::Name(name) = node.target.as_ref() {
                    let rtype =
                        ty_python_semantic::basedpython_augmented_assignment_type(model, node)
                            .and_then(|ty| map_type_with(db, env, ty, layouts).ok())
                            .unwrap_or(RType::OBJECT);
                    record(name.id.as_str(), rtype, &mut found);
                }
            }
            Stmt::For(node) => {
                // iterating a buffer binds the *element*, not a boxed copy of it —
                // and the binding has to say so, or the body does object arithmetic
                // on values that were already unboxed
                if let (Expr::Name(target), Expr::Name(source)) =
                    (node.target.as_ref(), node.iter.as_ref())
                    && let Some(RType::Array(element)) = found.get(source.id.as_str())
                {
                    let element = (**element).clone();
                    record(target.id.as_str(), element, &mut found);
                    continue;
                }
                // the checker's type for each name the target binds, which the
                // lowering narrows to with a checked unbox
                for (name, rtype) in target_names(&node.target) {
                    record(&name, rtype, &mut found);
                }
                // `for Rect(w, h) in rects:` binds through a pattern instead, from the
                // element the synthetic target holds
                if let Some(pattern) = node.pattern.as_deref() {
                    let mut bound = Vec::new();
                    pattern_bindings(
                        db,
                        model,
                        layouts,
                        sealed,
                        pattern,
                        &RType::OBJECT,
                        &mut bound,
                    );
                    for (name, rtype) in bound {
                        record(name, rtype, &mut found);
                    }
                }
            }
            // `let (a, b) := pair` binds through a pattern, the same as a `case` does
            Stmt::Let(node) => {
                let mut bound = Vec::new();
                pattern_bindings(
                    db,
                    model,
                    layouts,
                    sealed,
                    &node.pattern,
                    &RType::OBJECT,
                    &mut bound,
                );
                for (name, rtype) in bound {
                    record(name, rtype, &mut found);
                }
            }
            // `except E as e` binds the caught exception, which the lowering fetches
            // as a plain object — so this is the one write whose representation is
            // known without asking the checker anything
            Stmt::Try(node) => {
                for handler in &node.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    if let Some(bound) = &handler.name {
                        record(bound.as_str(), RType::OBJECT, &mut found);
                    }
                }
            }
            // a nested `def` binds its name to a callable
            Stmt::FunctionDef(node) => {
                record(node.name.as_str(), RType::OBJECT, &mut found);
            }
            Stmt::Import(ast::StmtImport { names, .. })
            | Stmt::ImportFrom(ast::StmtImportFrom { names, .. }) => {
                for alias in names {
                    record(closures::bound_by_import(alias), RType::OBJECT, &mut found);
                }
            }
            // a `case` pattern binds the subject, or a piece of it. every name it binds
            // has to be recorded, because this is what says a name is a *local* of the
            // frame: a name bound only by a pattern and left out here was read out of
            // the module namespace by anything nested inside
            Stmt::Match(node) => {
                let mut bound = Vec::new();
                for case in &node.cases {
                    pattern_bindings(
                        db,
                        model,
                        layouts,
                        sealed,
                        &case.pattern,
                        &RType::OBJECT,
                        &mut bound,
                    );
                }
                for (name, rtype) in bound {
                    record(name, rtype, &mut found);
                }
            }
            _ => {}
        }
    }

    // a name is a local of the frame whatever binds it. the forms above say what it holds,
    // and one bound in none of them — by a bare `x: int`, say — holds an object. a `del`
    // alone makes a local that never holds anything
    for name in crate::closures::bound_names(body) {
        if !found.contains_key(name) {
            record(name, RType::OBJECT, &mut found);
        }
    }

    order
        .into_iter()
        .filter_map(|name| found.get(&name).map(|rtype| (name.clone(), rtype.clone())))
        .collect()
}

/// whether `name` is only ever used in ways an unboxed buffer can serve
///
/// the safe uses are the ones with a native form: `name[i]` either way with an `int`
/// index, `len(name)`, and `for x in name`. anything else — a slice, an argument, a
/// return, a container, a capture — needs a real `list`, so the name keeps one.
/// `int_index` says whether an index expression is an `int`, which is the one kind of
/// index the buffer's own read and write take
///
/// every mention counts, the ones inside an assignment target among them: `del name[i]`
/// or `name[1:], y = v` reaches the list as surely as an expression does
///
/// deciding it *here* rather than declining later is the difference between a buffer
/// being an optimization and being a coverage regression
fn buffer_safe(
    body: &[Stmt],
    name: &str,
    arrays: &ArrayEditions,
    int_index: &dyn Fn(&Expr) -> bool,
) -> bool {
    let mut safe: HashSet<(u32, u32)> = HashSet::new();
    let mut mentions: Vec<(u32, u32)> = Vec::new();

    let note = |expr: &Expr, safe: &mut HashSet<(u32, u32)>| {
        if let Expr::Name(candidate) = expr
            && candidate.id.as_str() == name
        {
            safe.insert(span(candidate.range));
        }
    };
    let note_indexed = |subscript: &ast::ExprSubscript, safe: &mut HashSet<(u32, u32)>| {
        if int_index(&subscript.slice) {
            note(&subscript.value, safe);
        }
    };

    for stmt in walk(body) {
        match stmt {
            // `xs[i] = v` writes *into* the buffer, which is as native a form as reading
            // one. a binding of the name itself is not a mention of it at all
            Stmt::Assign(node) => {
                for target in &node.targets {
                    if let Expr::Subscript(subscript) = target {
                        note_indexed(subscript, &mut safe);
                    }
                }
            }
            Stmt::For(node) if node.target.is_name_expr() => note(&node.iter, &mut safe),
            _ => {}
        }
        for expr in crate::closures::statement_expressions(stmt)
            .into_iter()
            .chain(crate::closures::target_reads(stmt))
        {
            crate::closures::visit_expressions(expr, &mut |child| match child {
                Expr::Subscript(subscript) => note_indexed(subscript, &mut safe),
                // `xs.append(v)` pushes onto the buffer rather than escaping it
                Expr::Call(call)
                    if matches!(call.func.as_ref(), Expr::Attribute(attribute)
                        if attribute.attr.as_str() == "append")
                        && call.arguments.args.len() == 1
                        && call.arguments.keywords.is_empty() =>
                {
                    if let Expr::Attribute(attribute) = call.func.as_ref() {
                        note(&attribute.value, &mut safe);
                    }
                }
                Expr::Call(call)
                    if matches!(call.func.as_ref(), Expr::Name(callee)
                        if callee.id.as_str() == "len")
                        && call.arguments.args.len() == 1 =>
                {
                    note(&call.arguments.args[0], &mut safe);
                }
                // a name handed to a callee's unboxed edition has not escaped: that
                // edition exists only because the callee's own body keeps it
                Expr::Call(call) => {
                    if let Expr::Name(callee) = call.func.as_ref()
                        && let Some(editions) = arrays.get(callee.id.as_str())
                    {
                        for (index, _) in editions.iter().flatten() {
                            if let Some(argument) = call.arguments.args.get(*index) {
                                note(argument, &mut safe);
                            }
                        }
                    }
                }
                Expr::Name(candidate) if candidate.id.as_str() == name => {
                    mentions.push(span(candidate.range));
                }
                _ => {}
            });
        }
    }
    mentions.iter().all(|mention| safe.contains(mention))
}

/// whether an index of this representation is one an unboxed buffer's read and write take
/// as they are, an `int`, which [`Lowering::array_index`] asks for
fn indexes_a_buffer(rtype: &RType) -> bool {
    matches!(
        rtype,
        RType::Primitive(Primitive::Int | Primitive::Fixed(_))
    )
}

/// how a nested function answers for its annotations, where it wrote any — the factory
/// that evaluates them is written once the interpreted twin exists
fn nested_annotations(
    captures: Option<&closures::Nested>,
) -> Option<by_ir::function::NestedAnnotations> {
    let annotations = captures?.annotations.as_ref()?;
    Some(by_ir::function::NestedAnnotations {
        names: annotations.names.clone(),
        reader: annotations.reader.clone(),
        factory: None,
        refused: false,
    })
}

/// every name any frame in this module declares `global`, at any depth
///
/// a `global` declaration is written in order to rebind: the name stops holding what
/// the module bound at import, and a call or a construction through it has to find
/// what is really there. that is exactly what a decorator does to a name, so the two
/// share a set — see `decorated` in [`build_module`].
///
/// a declaration with nothing assigned under it would be harmless, and is also
/// pointless, so this does not try to tell the two apart: naming one name too many
/// costs the direct call and nothing else, where naming one too few is a call that
/// reaches a definition the namespace no longer holds
fn declared_global_anywhere(body: &[Stmt]) -> HashSet<String> {
    let mut out = declared_globals(body);
    for stmt in walk(body) {
        match stmt {
            Stmt::FunctionDef(node) => out.extend(declared_global_anywhere(&node.body)),
            Stmt::ClassDef(node) => out.extend(declared_global_anywhere(&node.body)),
            _ => {}
        }
    }
    out
}

/// the names an import in the module body binds, where the first read of one can be what
/// imports it: python 3.15 has lazy imports, and none before it does
fn lazily_bound(suite: &[Stmt], target: ast::PythonVersion) -> HashSet<String> {
    if target < ast::PythonVersion::PY315 {
        return HashSet::new();
    }
    walk(suite)
        .into_iter()
        .filter_map(|stmt| match stmt {
            Stmt::Import(ast::StmtImport { names, .. })
            | Stmt::ImportFrom(ast::StmtImportFrom { names, .. }) => Some(names),
            _ => None,
        })
        .flatten()
        .map(|alias| closures::bound_by_import(alias).to_string())
        .collect()
}

/// the names global in `function`'s frame: the ones it declares, and the ones it is handed
/// as a nested function — see [`closures::Nested::globals`]
fn frame_globals(
    function: &ast::StmtFunctionDef,
    captures: Option<&closures::Nested>,
) -> HashSet<String> {
    let mut out = declared_globals(&function.body);
    out.extend(
        captures
            .into_iter()
            .flat_map(|nested| nested.globals.iter().cloned()),
    );
    out
}

/// the names a frame declares `global`
///
/// [`walk`] stops at a nested `def` or `class`, which is what makes this per-scope:
/// a declaration inside one is that scope's, and python does not pass it outwards
fn declared_globals(body: &[Stmt]) -> HashSet<String> {
    walk(body)
        .into_iter()
        .filter_map(|stmt| match stmt {
            Stmt::Global(node) => Some(node.names.iter().map(ast::Identifier::to_string)),
            _ => None,
        })
        .flatten()
        .collect()
}

/// every statement in `body`, including nested ones — the body of every `match` case
/// among them
///
/// a `case` body is a body like any other: what it binds, what it declares `global`, and
/// what it reads all belong to the frame the `match` stands in. this walk once stopped at
/// a `match`, and every pass built on it inherited that blindness silently: a name bound
/// only in a case never reached the closure analysis, so a nested function captured
/// nothing and read the name out of the module namespace, and a `global` declared in a
/// case was not treated as a declaration at all, so the write stayed in a register the
/// module never saw
///
/// the walk still stops at a nested `def` or `class`, which is a boundary that is real:
/// what those bind is bound in a frame that is not this one
fn walk(body: &[Stmt]) -> Vec<&Stmt> {
    let mut out = Vec::new();
    for stmt in body {
        out.push(stmt);
        match stmt {
            Stmt::If(node) => {
                out.extend(walk(&node.body));
                for clause in &node.elif_else_clauses {
                    out.extend(walk(&clause.body));
                }
            }
            Stmt::While(node) => {
                out.extend(walk(&node.body));
                out.extend(walk(&node.orelse));
            }
            Stmt::For(node) => {
                out.extend(walk(&node.body));
                out.extend(walk(&node.orelse));
            }
            Stmt::Try(node) => {
                out.extend(walk(&node.body));
                for handler in &node.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    out.extend(walk(&handler.body));
                }
                out.extend(walk(&node.orelse));
                out.extend(walk(&node.finalbody));
            }
            Stmt::With(node) => out.extend(walk(&node.body)),
            // a `let`'s `else` block is a suite like any other: it binds names, and it
            // can hold a `def`
            Stmt::Let(node) => out.extend(walk(&node.orelse)),
            Stmt::Match(node) => {
                for case in &node.cases {
                    out.extend(walk(&case.body));
                }
            }
            _ => {}
        }
    }
    out
}

/// the parameters of `def` whose default is not an immediate, in binding order
///
/// python evaluates such a default once, where the `def` runs, and hands the one object
/// to every call that omits the parameter. a nested function keeps it on the environment
/// it carries — see [`by_ir::function::DefaultsHeldBy::Receiver`] — so this is
/// asked twice: once to give the environment a field, and once at the `def` to fill it
fn computed_default_names(def: &ast::StmtFunctionDef) -> Vec<String> {
    named_parameters(&def.parameters)
        .filter(|parameter| {
            parameter
                .default
                .as_ref()
                .is_some_and(|expr| literal_value(expr).is_none())
        })
        .map(|parameter| parameter.parameter.name.to_string())
        .collect()
}

/// the names the `except ... as` clauses of a frame's body bind
fn handler_names(body: &[Stmt]) -> HashSet<&str> {
    walk(body)
        .into_iter()
        .filter_map(|statement| match statement {
            Stmt::Try(node) => Some(&node.handlers),
            _ => None,
        })
        .flatten()
        .filter_map(|handler| {
            let ast::ExceptHandler::ExceptHandler(handler) = handler;
            handler.name.as_ref().map(ast::Identifier::as_str)
        })
        .collect()
}

/// the parameters a caller may name, in the order the binding takes them
///
/// positional-only, then ordinary, then keyword-only. `*args` and `**kwargs` are left
/// out: nothing binds them by name, and they can carry no default at all — the wrapper
/// builds them out of what is left over
fn named_parameters(
    parameters: &ast::Parameters,
) -> impl Iterator<Item = &ast::ParameterWithDefault> {
    parameters
        .posonlyargs
        .iter()
        .chain(parameters.args.iter())
        .chain(parameters.kwonlyargs.iter())
}

struct Lowering<'a, 'db> {
    db: &'db dyn ty_python_semantic::Db,
    model: &'a SemanticModel<'db>,
    /// the source's lines, which say what line each op was lowered from
    lines: ruff_source_file::LineIndex,
    builder: FunctionBuilder,
    locals: HashMap<String, RegisterId>,
    /// the names this frame declares `global`, which live in the module namespace
    /// rather than in any register of this frame
    globals: HashSet<String>,
    native_callees: &'a HashSet<String>,
    /// the module-level functions whose name a decorator rebinds
    decorated: &'a HashSet<String>,
    /// see [`lazily_bound`]
    lazily_bound: &'a HashSet<String>,
    /// the module body, so a value's type can be asked whether one of the classes
    /// this module writes could be standing behind it — see
    /// [`Lowering::could_be_one_of_ours`]
    suite: &'a [Stmt],
    layouts: &'a Layouts,
    methods: &'a Methods,
    /// the signature of each module-level function, so a call coerces its arguments
    signatures: &'a HashMap<String, Signature>,
    /// which module-level functions have an unboxed edition, and where
    arrays: &'a ArrayEditions,
    /// the module-level coroutines a *direct* edition was emitted for
    directs: &'a HashSet<String>,
    bases: &'a HashMap<String, String>,
    mutable: &'a HashSet<String>,
    /// the emitted classes a class pattern may read fields off — see [`Unit::sealed`]
    sealed: &'a HashSet<String>,
    slotted: &'a HashSet<String>,
    /// the classes whose body writes a `__new__` — see [`Lowering::construct`]
    constructs: &'a HashSet<String>,
    /// the attributes each emitted class publishes as a `property` — see
    /// [`published_properties`]
    properties: &'a HashMap<String, HashSet<String>>,
    /// the method names an instance attribute is kept in the dict for — see
    /// [`Unit::method_names`]
    method_names: &'a HashMap<String, HashSet<String>>,
    /// the `@property` halves each emitted class lowers a body for — see [`Accessors`]
    accessors: &'a Accessors,
    /// the closure environment this frame allocates, when it makes closures
    environment: Option<Closures>,
    /// what the counting loops around this point have proved in range, innermost last
    in_range: Vec<InRange>,
    /// the frame's locals that only ever count up from zero — see [`counters`]
    counters: HashSet<String>,
    /// the state machine this frame *is*, when it is a generator's `$resume`
    generator: Option<Generator>,
    /// how many delegations this frame has lowered, so each gets its own result local
    delegations: usize,
    /// how many `with` blocks, so each manager gets its own register
    contexts: usize,
    /// the cleanups an early exit has to run, outermost first.
    ///
    /// a `return` inside `try` / `finally` or inside a `with` has to run the handler
    /// before it leaves — python does, and skipping it is a silent wrong answer rather
    /// than a missing optimization
    cleanups: Vec<Cleanup>,
    /// the error target and generator-expression flag the *caller* of a drained generator
    /// expression runs under, handed to the first clause of its comprehension — see
    /// [`Lowering::drained_generator_expression`]
    drained_prelude: Option<(Option<BlockId>, bool)>,
    /// the captures this frame reads through its receiver, when it *is* a closure
    captures: Option<Captured>,
    /// the shared cells this frame *owns*, in the environment it allocated itself
    ///
    /// separate from [`Self::captures`] because a frame in the middle of a chain has
    /// both, in two different objects
    owned_cells: Option<Captured>,
    /// the language the body is written in, for the lowerings whose answer it decides
    language: Language,
    /// the runtime soundness checks the interpreted build makes — see
    /// [`LowerOptions::soundness`]
    soundness: &'a by_transforms::SoundnessSites,
    /// the module's `private` symbols, and the name the module binds each under
    private: &'a module_private::ModulePrivate<'a>,
    /// the module's type expressions, and what each is evaluated as
    types: &'a evaluated_types::EvaluatedTypes<'a>,
    /// what the python written for each definition says of lowering it
    rewrites: &'a Rewrites,
    /// the arguments the checker reads as type expressions, of the calls lowered so far
    type_arguments: HashSet<TextRange>,
    /// whether each licensed direct call re-asks the lookup it skips — see
    /// [`LowerOptions::recheck_licences`]
    recheck_licences: bool,
    /// see [`LowerOptions::bind_functions_early`]
    bind_functions_early: bool,
    ret: RType,
    /// `(continue target, break target, cleanup depth)` for each enclosing loop,
    /// innermost last. the depth is what `break` unwinds to
    loops: Vec<(BlockId, BlockId, usize)>,
    /// the exception each enclosing `except` block caught, innermost last — which is
    /// what a bare `raise` re-raises
    handling: Vec<RegisterId>,
    /// the stretches of [`Self::cleanups`] an early exit being lowered has already run
    ///
    /// they stay on the stack, because the path that falls through has to run them too,
    /// so this is what says a handled exception among them has been put back already
    unwound: Vec<std::ops::Range<usize>>,
    /// what a zero-argument `super()` in this frame stands for — the class the `def`
    /// is written in and the parameter python reads out of slot zero — or why this
    /// frame stands for nothing. see [`zero_argument_super`]
    zero_super: Result<ZeroSuper, &'static str>,
    /// the class whose body this frame is written in — see [`Unit::owner`]
    owner: Option<String>,
    /// how many comprehensions enclose the expression being lowered.
    ///
    /// all four forms are lowered inline, into this frame. python gives each a frame
    /// of its own whose slot zero is the iterator — except that 3.12 folds the three
    /// container forms back into the method's. so only the depth being zero says
    /// slot zero is the receiver whatever the interpreter turns out to be
    comprehensions: usize,
    /// the expression whose value python asks nothing of, so a call's answer is handed
    /// on as it is rather than narrowed to what the checker declared
    ///
    /// an expression statement throws its value away: `cb()` alone on a line, with `cb`
    /// declared to answer an `int`, is not narrowed to one. `raise` asks only that the
    /// value be an exception, which raising it checks: `raise Refused(...)` raises
    /// whatever the name answered, a class rebound after import included. named by its
    /// range, which no expression inside it shares
    unnarrowed: Option<TextRange>,
    /// the reads of a local a binding later in the same statement may overwrite before the
    /// read is taken, which are copied out of the register as they are evaluated — see
    /// [`evaluation_order`]
    rebound_later: HashSet<TextRange>,
}

/// the builtins that run whatever they are handed to its end before they answer, so a
/// generator expression handed to one alone can be built at once — see
/// [`Lowering::drained_generator_expression`]
const DRAINING_BUILTINS: &[&str] = &["list", "tuple", "set", "frozenset", "sorted", "dict"];

/// what a call reaching a native entry is for, which decides what the call made in its
/// place does with the function object's answer
#[derive(Clone, Copy, PartialEq, Eq)]
enum Delivery {
    /// the call's own result
    Called,
    /// the value a coroutine's body returns, awaited in the same expression
    Awaited,
}

/// where [`Lowering::resolve_builtin`] reads the object a builtin's name resolves to
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wanted {
    /// on every path, for a use that calls it whether or not it is the builtin
    Always,
    /// only where it is not the builtin, which is the only place the use calls it
    WhereRebound,
}

/// a `range(...)` a loop may count over, as it stood before anything was counted
struct CountedRange {
    /// what the name `range` resolved to
    callee: Value,
    /// whether that is the interpreter's own `range`
    genuine: RegisterId,
    start: Option<(Value, RType)>,
    stop: (Value, RType),
}

/// the two halves of the `super(C, self)` a zero-argument `super()` is sugar for
struct ZeroSuper {
    /// the class the method is written in — python's `__class__` cell
    owner: String,
    /// the parameter python reads out of slot zero, by name because it reads the
    /// *slot*: a method that assigns to its own receiver moves what `super()` sees
    receiver: String,
}

impl Lowering<'_, '_> {
    /// the name an attribute written `receiver.<written>` in this frame is bound and
    /// read under — mangled where this frame sits in a class body, see [`mangled`].
    ///
    /// every attribute name the lowering takes off the ast goes through here, so a
    /// field's published name, a `GetAttr` and the method table all agree on one
    /// spelling
    fn attribute_name(&self, written: &str) -> String {
        mangled(self.owner.as_deref(), written)
    }

    /// the class whose storage keeps `name` for an instance of `class`, and what it keeps
    /// there
    ///
    /// nearly every class carries its base's fields at the head of its own layout, so the
    /// first rung answers and this is the lookup that was always done. the exception is a
    /// class that adds no field of its own: it is laid out with *none at all*, because its
    /// instances are its base's at the base's own offsets and there is no region past them
    /// for it to own. an attribute such a class reaches has to be named against the base,
    /// which is the same thing the base's own methods do — `logging.handlers` writes
    /// `self.closeOnError` in both `SocketHandler.__init__` and the `DatagramHandler`
    /// below it, and only the second has an empty layout to look in.
    ///
    /// answering `None` is not a decline: the caller has a property to try and the dynamic
    /// form behind that, and [`holds_attribute`](Self::holds_attribute) is what decides
    /// whether the attribute has anywhere to go at all
    /// raise `AttributeError` where the instance lacks the field about to be read
    ///
    /// an optional field's own read asks for itself, and answers with a class-level value
    /// where there is one
    fn require_field(&mut self, receiver: &Value, owner: &str, held: &by_ir::function::FieldDecl) {
        if held.optional || !held.tracks_absence() {
            return;
        }
        self.builder.push(Op::RequireField {
            receiver: receiver.clone(),
            class: owner.to_string(),
            field: held.name.clone(),
        });
    }

    /// `receiver.name` read out of the layout, where `name` is a field `owner` holds
    ///
    /// a class something extends or changes can have the name answered by something other
    /// than the field: a property or a `__getattribute__` on an interpreted subclass, or a
    /// descriptor put on the class after import. so a receiver of such a class is read at
    /// the offset only while [`Op::FieldStands`] says none of those has happened, and
    /// through the attribute otherwise
    fn field_read(
        &mut self,
        receiver: Value,
        receiver_ty: &RType,
        class: &str,
        owner: String,
        held: &by_ir::function::FieldDecl,
    ) -> (Value, RType) {
        let field_ty = held.ty.clone();
        let dest = self.builder.temp(field_ty.clone());
        let join = self.mutable.contains(class).then(|| {
            let (hit, miss, join) = self.field_guard(&receiver, class, &held.name);
            self.builder.switch_to(miss);
            // what the checker says the attribute is, asked of whatever answered for it
            self.attribute_read(receiver.clone(), receiver_ty, &held.name, dest, &field_ty);
            self.builder.terminate(Terminator::Goto(join));
            self.builder.switch_to(hit);
            self.licence_holds(
                &receiver,
                class,
                &held.name,
                LicenceKind::Field { write: false },
            );
            join
        });
        self.require_field(&receiver, &owner, held);
        self.builder.push(Op::GetField {
            dest,
            receiver,
            class: owner,
            field: held.name.clone(),
        });
        if let Some(join) = join {
            self.builder.terminate(Terminator::Goto(join));
            self.builder.switch_to(join);
        }
        (Value::Register(dest), field_ty)
    }

    /// `receiver.name = value` into the layout, where `name` is a field `owner` holds —
    /// behind the test [`Self::field_read`] makes, for the same reasons
    #[expect(
        clippy::too_many_arguments,
        reason = "the write and everything it is written through"
    )]
    fn field_write(
        &mut self,
        receiver: &Value,
        receiver_ty: &RType,
        class: &str,
        owner: String,
        held: &by_ir::function::FieldDecl,
        value: Value,
        ty: &RType,
    ) -> Lowered<()> {
        let join = if self.mutable.contains(class) {
            let (hit, miss, join) = self.field_guard(receiver, class, &held.name);
            self.builder.switch_to(miss);
            // the value as it was handed over: whatever answers for the name decides
            // what it accepts
            self.attribute_write(receiver.clone(), receiver_ty, &held.name, value.clone(), ty);
            self.builder.terminate(Terminator::Goto(join));
            self.builder.switch_to(hit);
            self.licence_holds(
                receiver,
                class,
                &held.name,
                LicenceKind::Field { write: true },
            );
            Some(join)
        } else {
            None
        };
        let value = self.coerce(value, ty, &held.ty)?;
        self.builder.push(Op::SetField {
            receiver: receiver.clone(),
            class: owner,
            field: held.name.clone(),
            value,
            moves: false,
            present: false,
        });
        if let Some(join) = join {
            self.builder.terminate(Terminator::Goto(join));
            self.builder.switch_to(join);
        }
        Ok(())
    }

    /// `receiver.name` through the object protocol into `dest`, narrowed to `ty` — the arm
    /// a licensed access takes where its licence does not stand
    ///
    /// one [`Op::ReadAttribute`] where it narrows to `ty`, which keeps the whole arm to one
    /// call; a lookup and an unbox otherwise
    fn attribute_read(
        &mut self,
        receiver: Value,
        receiver_ty: &RType,
        name: &str,
        dest: RegisterId,
        ty: &RType,
    ) {
        if by_ir::verify::attribute_representation(ty)
            && (matches!(receiver_ty, RType::Instance { .. }) || *receiver_ty == RType::OBJECT)
        {
            self.builder.push(Op::ReadAttribute {
                dest,
                receiver,
                name: name.to_string(),
            });
            return;
        }
        let object = self.widen_to_object(receiver, receiver_ty);
        let answer = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::GetAttr {
            dest: answer,
            receiver: object,
            name: name.to_string(),
        });
        if *ty == RType::OBJECT {
            self.builder.assign(dest, Value::Register(answer));
        } else {
            self.builder.push(Op::Unbox {
                dest,
                src: Value::Register(answer),
                to: ty.clone(),
                proved: false,
                check: None,
            });
        }
    }

    /// `receiver.name = value` through the object protocol, `value` held as `ty` — the write
    /// [`Self::attribute_read`] is the read of
    fn attribute_write(
        &mut self,
        receiver: Value,
        receiver_ty: &RType,
        name: &str,
        value: Value,
        ty: &RType,
    ) {
        let refused = self.builder.temp(RType::BIT);
        if by_ir::verify::attribute_representation(ty)
            && (matches!(receiver_ty, RType::Instance { .. }) || *receiver_ty == RType::OBJECT)
        {
            self.builder.push(Op::WriteAttribute {
                dest: refused,
                receiver,
                name: name.to_string(),
                value,
            });
            return;
        }
        let object = self.widen_to_object(receiver, receiver_ty);
        let boxed = self.widen_to_object(value, ty);
        self.builder.push(Op::SetAttr {
            dest: refused,
            receiver: object,
            name: name.to_string(),
            value: boxed,
        });
    }

    /// the test in front of a field access on a receiver typed `class`, answering with the
    /// block it goes to when the field stands, the one it goes to otherwise, and the one
    /// both arms end in
    fn field_guard(
        &mut self,
        receiver: &Value,
        class: &str,
        field: &str,
    ) -> (BlockId, BlockId, BlockId) {
        let hit = self.builder.new_block();
        let miss = self.builder.new_block();
        let join = self.builder.new_block();
        let stands = self.builder.temp(RType::BIT);
        self.builder.push(Op::FieldStands {
            dest: stands,
            src: receiver.clone(),
            class: class.to_string(),
            field: field.to_string(),
        });
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(stands),
            then_block: hit,
            else_block: miss,
        });
        (hit, miss, join)
    }

    fn field_home(&self, class: &str, name: &str) -> Option<(String, by_ir::function::FieldDecl)> {
        let mut current = class;
        // bounded by the class count, the way every base walk here is: a chain that
        // visits a class twice is a cycle, and the layouts never settle on one
        for _ in 0..=self.bases.len() {
            if let Some(held) = self
                .layouts
                .get(current)
                .and_then(|fields| fields.iter().find(|field| field.name == name))
            {
                return Some((current.to_string(), held.clone()));
            }
            current = self.bases.get(current).map(String::as_str)?;
        }
        None
    }

    /// whether an instance whose type is `class` — or, where the receiver is not exact,
    /// any emitted class under it — has somewhere to keep an attribute called `name`
    ///
    /// an emitted instance **is** its layout: there is no `__dict__` behind it, so a name
    /// nothing declares cannot be stored at all. two things widen what counts as declaring
    /// it, and missing either turns a working write into a decline:
    ///
    /// - a class that adds no field of its own declares an *empty* layout even though its
    ///   instances carry every one of its base's, reached through the descriptors the base
    ///   published. so the answer is the chain's, not this one class's
    /// - a receiver typed as a base may hold a subclass this module also emitted, and the
    ///   descriptor the dynamic form finds is then that subclass's
    fn holds_attribute(&self, class: &str, exact: bool, name: &str) -> bool {
        let declares = |candidate: &str| {
            self.layouts
                .get(candidate)
                .is_some_and(|fields| fields.iter().any(|field| field.name == name))
                // a `property` is a *data* descriptor, so the write reaches it rather
                // than looking for somewhere on the instance to land — and one with no
                // setter raises there, which is what python does too
                || self
                    .properties
                    .get(candidate)
                    .is_some_and(|published| published.contains(name))
                // a name a method is bound under is kept in the instance dict, where the
                // write lands the way python's does
                || self
                    .method_names
                    .get(candidate)
                    .is_some_and(|bound| bound.contains(name))
        };
        let mut current = class;
        // bounded by the class count, the way every base walk here is: a chain that
        // visits a class twice is a cycle, and the layouts never settle on one
        for _ in 0..=self.bases.len() {
            if declares(current) {
                return true;
            }
            match self.bases.get(current) {
                Some(base) => current = base,
                None => break,
            }
        }
        if exact {
            return false;
        }
        self.layouts
            .names()
            .any(|candidate| declares(candidate) && self.descends_from(candidate, class))
    }

    /// whether `candidate` stands on `ancestor` through this module's own layout chain
    fn descends_from(&self, candidate: &str, ancestor: &str) -> bool {
        let mut current = candidate;
        for _ in 0..=self.bases.len() {
            match self.bases.get(current) {
                Some(base) if base == ancestor => return true,
                Some(base) => current = base,
                None => return false,
            }
        }
        false
    }

    fn block(&mut self, body: &[Stmt]) -> Lowered<()> {
        // what the statement around a body goes on to do once the body has run — a
        // `with`'s exit, a loop's next step — was written on that statement's own line
        let around = self.builder.location();
        let lowered = body.iter().try_for_each(|stmt| self.statement(stmt));
        self.builder.relocate(around);
        lowered
    }

    /// say that what is lowered from here on was written where `node` starts
    fn locate(&mut self, node: ruff_text_size::TextRange) -> Option<(u32, u32)> {
        let line = self.lines.line_index(node.start()).get();
        self.builder.locate(
            node.start().to_u32(),
            u32::try_from(line).unwrap_or(u32::MAX),
        )
    }

    fn statement(&mut self, stmt: &Stmt) -> Lowered<()> {
        // the first statement lowered into a block decides that block's `#line`
        self.builder.block_at(span(stmt.range()));
        self.locate(stmt.range());
        match stmt {
            Stmt::Pass(_) => Ok(()),
            // a declaration, not an action: the capture analysis already read it, and
            // the name resolves to the shared cell from here on
            // a declaration binds nothing: it says where a name lives, and the
            // lowering already knows
            Stmt::Nonlocal(_) | Stmt::Global(_) => Ok(()),
            // `import x` inside a body binds the module to a local, exactly as the
            // statement does — the interpreter's own import machinery does the work
            Stmt::Import(node) => {
                for alias in &node.names {
                    let bound = closures::bound_by_import(alias);
                    let module = self.builder.temp(RType::OBJECT);
                    self.builder.push(Op::CallPython {
                        dest: module,
                        callee: "__import__".to_string(),
                        args: vec![Value::Str(alias.name.to_string())],
                    });
                    // `__import__("a.b")` hands back `a`, which is what a plain
                    // `import a.b` binds; an `as` name wants the submodule instead
                    let value = match &alias.asname {
                        None => Value::Register(module),
                        Some(_) => {
                            let mut current = Value::Register(module);
                            for part in alias.name.split('.').skip(1) {
                                let dest = self.builder.temp(RType::OBJECT);
                                self.builder.push(Op::GetAttr {
                                    dest,
                                    receiver: current,
                                    name: part.to_string(),
                                });
                                current = Value::Register(dest);
                            }
                            current
                        }
                    };
                    let place = self.binding(bound, &RType::OBJECT);
                    self.write_place(&place, value, &RType::OBJECT)?;
                }
                Ok(())
            }
            // `from x import a, b`: one import of the module, then a name off it per
            // alias. the fromlist carries every name, because that is what makes the
            // importer resolve a submodule rather than only an attribute
            Stmt::ImportFrom(node) => {
                // python rejects a star import in a body outright, so this is only
                // reachable through a recovered parse — where binding a place called
                // `*` would emit C nobody could compile
                if node.names.iter().any(|alias| alias.name.as_str() == "*") {
                    return Err(Decline::new(
                        "`from x import *` binds names this frame does not know",
                    ));
                }
                let fromlist: Box<[String]> = node
                    .names
                    .iter()
                    .map(|alias| alias.name.to_string())
                    .collect();
                let module = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::ImportModule {
                    dest: module,
                    name: node
                        .module
                        .as_ref()
                        .map(ToString::to_string)
                        .unwrap_or_default(),
                    fromlist,
                    level: node.level,
                });
                for alias in &node.names {
                    let dest = self.builder.temp(RType::OBJECT);
                    self.builder.push(Op::ImportFrom {
                        dest,
                        module: Value::Register(module),
                        name: alias.name.to_string(),
                    });
                    let bound = alias.asname.as_ref().unwrap_or(&alias.name);
                    let place = self.binding(bound.as_str(), &RType::OBJECT);
                    self.write_place(&place, Value::Register(dest), &RType::OBJECT)?;
                }
                Ok(())
            }
            // `del` on a subscript or an attribute is the protocol's own operation; on a
            // plain name it unbinds, which a register expresses with the same byte a
            // local some path may read before writing already carries
            Stmt::Delete(node) => {
                for target in &node.targets {
                    self.delete_target(target)?;
                }
                Ok(())
            }
            // a nested `def` binds its name to a method of the environment, bound to
            // the environment instance. the instance is allocated on first use, from
            // the captures' *current* values — which is only sound because a capture
            // that could still change was declined
            Stmt::FunctionDef(node) => self.nested_def(node),
            // `return` in a generator is exhaustion, not a value: the iterator protocol
            // reports it as `StopIteration`
            Stmt::Return(node) if self.generator.is_some() => {
                let value = match &node.value {
                    None => None,
                    Some(expr) => {
                        let (value, ty) = self.expression(expr)?;
                        let value = self.widen_to_object(value, &ty);
                        // the cleanups run before the frame ends and may reassign
                        // whatever the value came from, exactly as in a plain
                        // function — and an async one suspends, so it goes to a field
                        Some(self.hold_across_cleanups(value)?)
                    }
                };
                self.unwind(0)?;
                let class = self
                    .generator
                    .as_ref()
                    .map(|generator| generator.class.clone())
                    .unwrap_or_default();
                // the exception *is* the return, so it must leave without meeting the
                // cleanups it has already run — which it would if it were raised
                // under their error target
                let leaving = self.builder.new_block();
                self.builder.terminate(Terminator::Goto(leaving));
                self.builder.switch_to(leaving);
                let previous = self.builder.set_error_target(None);
                self.builder.push(Op::SetField {
                    receiver: Value::Register(RegisterId(0)),
                    class,
                    field: generators::STATE_FIELD.to_string(),
                    value: Value::Fixed(-1),
                    moves: false,
                    present: false,
                });
                // the frame is finished, and the value goes with the finish — which is
                // how it reaches whatever was driving the iteration, and how `await`
                // gets a result. a bare `return` finishes with `None`, exactly as a
                // bare `return` from a plain function does
                let value = match value {
                    Some(place) => self.read_place(&place)?.0,
                    None => {
                        let nothing = self.builder.temp(RType::OBJECT);
                        self.builder.push(Op::Box {
                            dest: nothing,
                            src: Value::None,
                        });
                        Value::Register(nothing)
                    }
                };
                self.builder.push(Op::FinishFrame { value });
                self.builder.terminate(Terminator::Unreachable);
                self.builder.set_error_target(previous);
                Ok(())
            }
            Stmt::Return(node) => {
                let value = match &node.value {
                    // a bare `return` returns `None`, and the declared return type may
                    // be wider — a caller of an `object`-returning function gets the
                    // *object* `None` back, not the unboxed byte
                    None => {
                        let ret = self.ret.clone();
                        self.coerce(Value::None, &RType::NONE, &ret)?
                    }
                    // the elements go straight into the struct the caller reads back:
                    // the real `tuple` is built once, at the boundary a python caller
                    // comes through, rather than on every call
                    Some(expr) if let RType::Tuple(slots) = self.ret.clone() => {
                        self.return_tuple_display(expr, &slots)?
                    }
                    Some(expr) => {
                        let (value, ty) = self.expression(expr)?;
                        let ret = self.ret.clone();
                        self.coerce(value, &ty, &ret)?
                    }
                };
                // the value is captured *before* the cleanups run, because python
                // evaluates the return expression first and a `finally` may reassign
                // whatever it came from
                let value = self.hold(value)?;
                self.unwind(0)?;
                self.builder.terminate(Terminator::Return(value));
                Ok(())
            }
            Stmt::Assign(node) => {
                if let [target] = node.targets.as_slice()
                    && self.build_buffer(target, &node.value)?
                {
                    return Ok(());
                }
                // the value is evaluated first, then each target in turn — which is
                // python's order, and what makes a chained assignment bind them all
                // to *one* value
                let (value, ty) = self.expression(&node.value)?;
                for target in &node.targets {
                    self.assign_to(target, value.clone(), &ty)?;
                }
                Ok(())
            }
            Stmt::AnnAssign(node) => {
                // a declaration with no value binds nothing at all: it is an
                // annotation, and the name stays unbound until something assigns it
                let Some(value) = &node.value else {
                    return Ok(());
                };
                // the value of `X: TypeAlias = T` is the type `X` names
                if self.model.is_type_alias_annotation(&node.annotation) {
                    self.type_arguments.insert(value.range());
                }
                if self.build_buffer(&node.target, value)? {
                    return Ok(());
                }
                let (value, ty) = self.expression(value)?;
                self.assign_to(&node.target, value, &ty)
            }
            Stmt::AugAssign(node) => {
                if let Expr::Name(name) = node.target.as_ref()
                    && self.place(name.id.as_str()).is_none()
                {
                    return Err(Decline::new(format!(
                        "`{}` is augmented before it is assigned",
                        name.id
                    )));
                }
                let location = self.location(&node.target)?;
                let read = self.read_location(&location)?;
                let (target, target_ty) = match &location {
                    Location::Place(place) => self.taken_now(node.target.range(), place, read),
                    _ => read,
                };
                let (rhs, rhs_ty) = self.expression(&node.value)?;
                let op = binary_op(node.op)?;
                match &location {
                    // a register destination is also an operand, and codegen already
                    // computes into a temporary before releasing it
                    Location::Place(Place::Register(dest)) => {
                        let dest = *dest;
                        let declared = self.register_type(dest)?;
                        let result_ty = binary_result(op, (&target, &target_ty), (&rhs, &rhs_ty));
                        // writing the result straight back is only sound when the
                        // operation produces what the register holds. `s += "%s" % x`
                        // on a `str` does not: `%` goes through the object protocol, so
                        // the sum is an `object` and the register is a `str`
                        if result_ty == declared {
                            self.emit_binary(
                                dest,
                                op,
                                (target, &target_ty),
                                (rhs, &rhs_ty),
                                Mutation::InPlace,
                            );
                            return Ok(());
                        }
                        let temp = self.builder.temp(result_ty.clone());
                        self.emit_binary(
                            temp,
                            op,
                            (target, &target_ty),
                            (rhs, &rhs_ty),
                            Mutation::InPlace,
                        );
                        self.store(dest, Value::Register(temp), &result_ty)
                    }
                    // anything else is read, then written: a temporary keeps the read
                    // from being released by the write
                    other => {
                        let result_ty = binary_result(op, (&target, &target_ty), (&rhs, &rhs_ty));
                        let temp = self.builder.temp(result_ty.clone());
                        self.emit_binary(
                            temp,
                            op,
                            (target, &target_ty),
                            (rhs, &rhs_ty),
                            Mutation::InPlace,
                        );
                        let other = other.clone();
                        self.write_location(&other, Value::Register(temp), &result_ty)
                    }
                }
            }
            Stmt::If(node) => self.if_statement(node),
            Stmt::Let(node) => self.let_statement(node),
            Stmt::Match(node) => self.match_statement(node),
            Stmt::While(node) => self.while_statement(node),
            Stmt::For(node) => self.for_statement(node),
            // a jump out of a loop runs the cleanups *inside* it, and no more
            Stmt::Break(_) => match self.loops.last().copied() {
                Some((_, break_target, depth)) => {
                    self.unwind(depth)?;
                    self.builder.terminate(Terminator::Goto(break_target));
                    Ok(())
                }
                None => Err(Decline::new("`break` outside a loop")),
            },
            Stmt::Continue(_) => match self.loops.last().copied() {
                Some((continue_target, _, depth)) => {
                    self.unwind(depth)?;
                    self.builder.terminate(Terminator::Goto(continue_target));
                    Ok(())
                }
                None => Err(Decline::new("`continue` outside a loop")),
            },
            Stmt::With(node) => self.with_statement(node),
            Stmt::Try(node) => self.try_statement(node),
            Stmt::Assert(node) => self.assert_statement(node),
            Stmt::Raise(node) => self.raise_statement(node),
            Stmt::Expr(node) => {
                // an expression statement is only worth lowering for its effect
                let enclosing = self.unnarrowed.replace(node.value.range());
                let lowered = self.expression(&node.value).map(|_| ());
                self.unnarrowed = enclosing;
                lowered
            }
            other => Err(Decline::new(format!(
                "{} is not lowered yet",
                statement_word(other)
            ))),
        }
    }

    /// one target of a `del`
    ///
    /// the statement stops where it raises, so the targets are lowered in source
    /// order and each one's failure edge leaves the rest of them alone: after
    /// `del a, b` raises on `a`, python has not touched `b`
    fn delete_target(&mut self, target: &Expr) -> Lowered<()> {
        match target {
            Expr::Subscript(subscript) => {
                let (container, container_ty) = self.expression(&subscript.value)?;
                let container = self.widen_to_object(container, &container_ty);
                let (index, index_ty) = self.expression(&subscript.slice)?;
                let index = self.widen_to_object(index, &index_ty);
                let status = self.builder.temp(RType::BIT);
                self.builder.push(Op::DeleteItem {
                    dest: status,
                    container,
                    index,
                });
                Ok(())
            }
            Expr::Attribute(attribute) => {
                let (receiver, receiver_ty) = self.expression(&attribute.value)?;
                let receiver = self.widen_to_object(receiver, &receiver_ty);
                let status = self.builder.temp(RType::BIT);
                self.builder.push(Op::DeleteAttr {
                    dest: status,
                    receiver,
                    name: self.attribute_name(&attribute.attr),
                });
                Ok(())
            }
            // `del (a, b)` is `del a, b` written with brackets: python flattens a
            // display target into its elements rather than deleting a tuple
            Expr::Tuple(ast::ExprTuple { elts, .. }) | Expr::List(ast::ExprList { elts, .. }) => {
                for element in elts {
                    self.delete_target(element)?;
                }
                Ok(())
            }
            Expr::Name(name) => match self.place(name.id.as_str()) {
                // a name in the module namespace unbinds by leaving the dict, and an
                // unbound read there is `NameError` rather than `UnboundLocalError` —
                // which is why it is its own operation
                Some(Place::Global { name }) => {
                    let status = self.builder.temp(RType::BIT);
                    self.builder.push(Op::DeleteGlobal { dest: status, name });
                    Ok(())
                }
                // a local unbinds by clearing the byte that says whether it was
                // written — the one the unbound-locals pass gives it — so a later read
                // raises `UnboundLocalError`, a second `del` raises the same, and a
                // later write binds the name again
                Some(Place::Register(id)) => {
                    self.builder.push(Op::DeleteLocal { dest: id });
                    Ok(())
                }
                // a name that lives in an environment object belongs to a frame this
                // one does not own: unbinding it means clearing the field, and every
                // *reader* of it — here and in every frame that shares it — would then
                // have to test for NULL where today it just reads
                Some(Place::Cell { .. } | Place::Field { .. } | Place::Chained { .. }) => {
                    Err(Decline::new(format!(
                        "`del {}` unbinds a name another frame shares, which is a \
                         cell rather than a register",
                        name.id
                    )))
                }
                // python makes a name local for the whole function as soon as anything
                // in it binds or deletes the name, and `del` alone is such a statement.
                // this lowering decides what is local from the *writes*, so a name only
                // ever deleted resolved as a global everywhere else in the body — and
                // the reads would have gone to the wrong place
                None => Err(Decline::new(format!(
                    "`del {}` is the only statement binding `{}` in this function, and a \
                     name deleted but never assigned is local for the whole of it",
                    name.id, name.id
                ))),
            },
            other => Err(Decline::new(format!(
                "`del` on {} is not lowered yet",
                expression_kind(other)
            ))),
        }
    }

    /// basedpython `let <pattern> := <subject>`, with its optional `else` block
    ///
    /// the transpiler writes this as `match <subject>: case <pattern>: pass`, so
    /// a pattern that does not match binds nothing and the statement is over —
    /// `let (a, b) := triple` leaves both names unbound and whatever reads them
    /// next is what raises. an `else` block runs on that edge and then falls
    /// through to the statement after, which is not rust's `let else`
    fn let_statement(&mut self, node: &ast::StmtLet) -> Lowered<()> {
        let (subject, subject_ty) = self.expression(&node.value)?;
        self.destructure(&node.pattern, subject, &subject_ty, &node.orelse)
    }

    /// bind a pattern's captures from a value, which is what every basedpython
    /// destructuring binder comes down to
    ///
    /// the captures land in the enclosing scope, as a `case` body's do, so they
    /// outlive the statement exactly as the source says. `orelse` is the block
    /// that runs when the pattern did not match; every binder but `let` has none,
    /// and then the unmatched edge simply carries on
    fn destructure(
        &mut self,
        pattern: &ast::Pattern,
        subject: Value,
        subject_ty: &RType,
        orelse: &[Stmt],
    ) -> Lowered<()> {
        // boxed and held, which is what `match` does with its own subject. the two
        // have to agree: [`local_representations`] reads a pattern's captures against
        // an object subject to decide their representations, and a binding lowered
        // against a narrower one would be a different type for the same local
        let subject = self.widen_to_object(subject, subject_ty);
        let held = self.builder.temp(RType::OBJECT);
        self.builder.assign(held, subject);
        let subject = Value::Register(held);

        let matched = self.builder.new_block();
        let unmatched = self.builder.new_block();
        let after = self.builder.new_block();
        self.pattern_branch(pattern, &subject, &RType::OBJECT, matched, unmatched)?;

        self.builder.switch_to(unmatched);
        self.block(orelse)?;
        self.builder.terminate(Terminator::Goto(after));

        // the matched edge always reaches the statement after, so `after` is live
        // whatever the `else` block did
        self.builder.switch_to(matched);
        self.builder.terminate(Terminator::Goto(after));

        self.builder.switch_to(after);
        Ok(())
    }

    /// bind a `for` target's pattern from the element the loop just bound
    ///
    /// `for Rect(w, h) in rects:` reaches the ast as a loop over a synthetic name
    /// with the pattern beside it, so every loop shape binds the element the way it
    /// always did and this runs once at the top of the body, per trip. the synthetic
    /// name is not one the source can spell, so nothing after this reads it
    fn for_pattern(&mut self, node: &ast::StmtFor) -> Lowered<()> {
        let Some(pattern) = node.pattern.as_deref() else {
            return Ok(());
        };
        let (element, element_ty) = self.expression(&node.target)?;
        self.destructure(pattern, element, &element_ty, &[])
    }

    /// `match` — the subject once, then each case in order
    ///
    /// a case is a *test* and a set of *bindings*, and the two are separate
    /// because python binds before it evaluates a guard, and leaves the binding
    /// behind when the guard then fails
    fn match_statement(&mut self, node: &ast::StmtMatch) -> Lowered<()> {
        let (subject, subject_ty) = self.expression(&node.subject)?;
        let subject = self.widen_to_object(subject, &subject_ty);
        // held in a register, because every case reads the same value and the
        // subject expression is evaluated once
        let held = self.builder.temp(RType::OBJECT);
        self.builder.assign(held, subject);
        let subject = Value::Register(held);

        let join = self.builder.new_block();
        let mut join_reachable = false;
        let mut fell_through = true;

        for case in &node.cases {
            let body_block = self.builder.new_block();
            let next_block = self.builder.new_block();
            self.pattern_branch(
                &case.pattern,
                &subject,
                &RType::OBJECT,
                body_block,
                next_block,
            )?;

            self.builder.switch_to(body_block);
            if let Some(guard) = &case.guard {
                let cond = self.condition(guard)?;
                let guarded = self.builder.new_block();
                self.builder.terminate(Terminator::Branch {
                    cond,
                    then_block: guarded,
                    else_block: next_block,
                });
                self.builder.switch_to(guarded);
            }
            self.block(&case.body)?;
            join_reachable |= !self.builder.is_sealed(self.builder.current_block());
            self.builder.terminate(Terminator::Goto(join));

            self.builder.switch_to(next_block);
            // an unguarded pattern that matches everything is the last one that can
            // run: nothing reaches the block after it, and saying so is what lets a
            // function whose every case returns not look like it falls off the end
            if case.guard.is_none() && irrefutable(&case.pattern) {
                self.builder.terminate(Terminator::Unreachable);
                fell_through = false;
                break;
            }
        }

        // no case matched, which python treats as no statement at all
        if fell_through {
            join_reachable = true;
            self.builder.terminate(Terminator::Goto(join));
        }
        self.builder.switch_to(join);
        if !join_reachable {
            self.builder.terminate(Terminator::Unreachable);
        }
        Ok(())
    }

    /// emit `pattern`'s test against `subject`, branching to one block or the other
    ///
    /// the branch rather than a value, because alternatives in `P | Q` have to
    /// short-circuit: a `__eq__` that ran for `Q` after `P` already matched would
    /// be a call python never makes.
    ///
    /// bindings happen *here*, as the test goes, rather than in a pass of their
    /// own — a sequence element has to be read once, and reading it again to bind
    /// it would run `__getitem__` twice. a pattern that fails partway leaves what
    /// it had already bound, which is what the interpreter does too
    fn pattern_branch(
        &mut self,
        pattern: &ast::Pattern,
        subject: &Value,
        subject_ty: &RType,
        matched: by_ir::ops::BlockId,
        unmatched: by_ir::ops::BlockId,
    ) -> Lowered<()> {
        // every test below asks the object protocol something, so it wants the subject
        // boxed. only the two lowerings that can answer without it — the binding a
        // capture makes, and a comparison against a literal — read `subject_ty`
        let boxed = |lowering: &mut Self| lowering.widen_to_object(subject.clone(), subject_ty);
        match pattern {
            // `case P as x:` — `P`'s test, then the binding on the way through
            ast::Pattern::MatchAs(node) => {
                let bound = match &node.pattern {
                    Some(inner) => {
                        let inner_matched = self.builder.new_block();
                        self.pattern_branch(inner, subject, subject_ty, inner_matched, unmatched)?;
                        self.builder.switch_to(inner_matched);
                        inner_matched
                    }
                    None => self.builder.current_block(),
                };
                let _ = bound;
                self.bind_pattern_name(node.name.as_ref(), subject, subject_ty)?;
                self.builder.terminate(Terminator::Goto(matched));
                Ok(())
            }
            ast::Pattern::MatchValue(node) => {
                let (value, value_ty) = self.expression(&node.value)?;
                let cond = self.emit_compare(
                    AstCmpOp::Eq,
                    (subject.clone(), subject_ty.clone()),
                    (value, value_ty),
                )?;
                self.builder.terminate(Terminator::Branch {
                    cond,
                    then_block: matched,
                    else_block: unmatched,
                });
                Ok(())
            }
            // `case None:` / `case True:` / `case False:` are identity tests, so a
            // type with its own `__eq__` cannot answer for them
            ast::Pattern::MatchSingleton(node) => {
                let literal = match node.value {
                    ast::Singleton::None => Value::None,
                    ast::Singleton::True => Value::Bool(true),
                    ast::Singleton::False => Value::Bool(false),
                };
                let rtype = match node.value {
                    ast::Singleton::None => RType::NONE,
                    _ => RType::BOOL,
                };
                let literal = self.widen_to_object(literal, &rtype);
                let lhs = boxed(self);
                let dest = self.builder.temp(RType::BIT);
                self.builder.push(Op::Identity {
                    dest,
                    lhs,
                    rhs: literal,
                    negated: false,
                });
                self.builder.terminate(Terminator::Branch {
                    cond: Value::Register(dest),
                    then_block: matched,
                    else_block: unmatched,
                });
                Ok(())
            }
            // `case [a, b]:` — the shape the interpreter's own `MATCH_SEQUENCE`
            // accepts, which `str` and `bytes` are deliberately not part of
            ast::Pattern::MatchSequence(node) => {
                // a star swallows whatever is left over, so the fixed patterns
                // *after* it are counted from the end rather than the front
                let star = node
                    .patterns
                    .iter()
                    .position(|p| matches!(p, ast::Pattern::MatchStar(_)));
                if node
                    .patterns
                    .iter()
                    .skip(star.map_or(0, |index| index + 1))
                    .any(|p| matches!(p, ast::Pattern::MatchStar(_)))
                {
                    return Err(Decline::new("a sequence pattern with two stars"));
                }
                let subject = &boxed(self);
                let shaped = self.builder.temp(RType::BIT);
                self.builder.push(Op::IsSequence {
                    dest: shaped,
                    src: subject.clone(),
                });
                let sized = self.builder.new_block();
                self.builder.terminate(Terminator::Branch {
                    cond: Value::Register(shaped),
                    then_block: sized,
                    else_block: unmatched,
                });
                self.builder.switch_to(sized);

                let length = self.builder.temp(RType::INT);
                self.builder.push(Op::Len {
                    dest: length,
                    src: subject.clone(),
                });
                let fixed = node.patterns.len() - usize::from(star.is_some());
                let count = i64::try_from(fixed)
                    .map_err(|_| Decline::new("a sequence pattern with too many elements"))?;
                let right_length = self.builder.temp(RType::BIT);
                // a star makes the length a minimum rather than an exact count
                self.builder.push(Op::IntCompare {
                    dest: right_length,
                    op: if star.is_some() { CmpOp::Ge } else { CmpOp::Eq },
                    lhs: Value::Register(length),
                    rhs: Value::Int(count),
                });
                let elements = self.builder.new_block();
                self.builder.terminate(Terminator::Branch {
                    cond: Value::Register(right_length),
                    then_block: elements,
                    else_block: unmatched,
                });
                self.builder.switch_to(elements);

                let total = node.patterns.len();
                for (index, element) in node.patterns.iter().enumerate() {
                    let read = self.builder.temp(RType::OBJECT);
                    // before the star an element has a fixed index; after it, only
                    // a fixed distance from the end
                    let after = i64::try_from(total - index - 1)
                        .map_err(|_| Decline::new("a sequence pattern with too many elements"))?;
                    let position = i64::try_from(index)
                        .map_err(|_| Decline::new("a sequence pattern with too many elements"))?;
                    match star {
                        Some(at) if index == at => self.builder.push(Op::MatchSlice {
                            dest: read,
                            sequence: subject.clone(),
                            start: position,
                            after,
                            rest: true,
                        }),
                        Some(at) if index > at => self.builder.push(Op::MatchSlice {
                            dest: read,
                            sequence: subject.clone(),
                            start: position,
                            after: after + 1,
                            rest: false,
                        }),
                        _ => self.builder.push(Op::GetItem {
                            dest: read,
                            container: subject.clone(),
                            index: Value::Int(position),
                        }),
                    }
                    let next = if index + 1 == total {
                        matched
                    } else {
                        self.builder.new_block()
                    };
                    // a star's own pattern is the name it binds, if it has one
                    match element {
                        ast::Pattern::MatchStar(starred) => {
                            self.bind_pattern_name(
                                starred.name.as_ref(),
                                &Value::Register(read),
                                &RType::OBJECT,
                            )?;
                            self.builder.terminate(Terminator::Goto(next));
                        }
                        _ => {
                            self.pattern_branch(
                                element,
                                &Value::Register(read),
                                &RType::OBJECT,
                                next,
                                unmatched,
                            )?;
                        }
                    }
                    if next != matched {
                        self.builder.switch_to(next);
                    }
                }
                if node.patterns.is_empty() {
                    self.builder.terminate(Terminator::Goto(matched));
                }
                Ok(())
            }
            // `case {'k': v, **rest}:` — the shape, then each key it names
            ast::Pattern::MatchMapping(node) => {
                // a key is a value, so two of them are only known to be equal once
                // evaluated — which is why python's duplicate check is a runtime
                // `ValueError`. declining hands that to the definition that raises it
                let pairs: Vec<_> = node.key_pattern_pairs().collect();
                let mut literals = Vec::with_capacity(pairs.len());
                for (key, _) in &pairs {
                    let literal = literal_value(key).ok_or_else(|| {
                        Decline::new("only a literal mapping-pattern key is lowered yet")
                    })?;
                    if literals.contains(&literal) {
                        return Err(Decline::new(
                            "a mapping pattern with a duplicate key is a runtime error",
                        ));
                    }
                    literals.push(literal);
                }

                let subject = &boxed(self);
                let shaped = self.builder.temp(RType::BIT);
                self.builder.push(Op::IsMapping {
                    dest: shaped,
                    src: subject.clone(),
                });
                let keyed = self.builder.new_block();
                self.builder.terminate(Terminator::Branch {
                    cond: Value::Register(shaped),
                    then_block: keyed,
                    else_block: unmatched,
                });
                self.builder.switch_to(keyed);

                let mut keys = Vec::with_capacity(pairs.len());
                let steps = pairs.len() + usize::from(node.rest().is_some());
                for (index, &(key, value)) in pairs.iter().enumerate() {
                    let (key, key_ty) = self.expression(key)?;
                    let key = self.widen_to_object(key, &key_ty);
                    keys.push(key.clone());
                    let read = self.builder.temp(RType::OBJECT);
                    self.builder.push(Op::MatchKey {
                        dest: read,
                        map: subject.clone(),
                        key,
                    });
                    let missing = self.builder.temp(RType::BIT);
                    self.builder.push(Op::IsMissing {
                        dest: missing,
                        src: Value::Register(read),
                    });
                    let present = self.builder.new_block();
                    self.builder.terminate(Terminator::Branch {
                        cond: Value::Register(missing),
                        then_block: unmatched,
                        else_block: present,
                    });
                    self.builder.switch_to(present);

                    let next = if index + 1 == steps {
                        matched
                    } else {
                        self.builder.new_block()
                    };
                    self.pattern_branch(
                        value,
                        &Value::Register(read),
                        &RType::OBJECT,
                        next,
                        unmatched,
                    )?;
                    if next != matched {
                        self.builder.switch_to(next);
                    }
                }
                // `**rest` is everything the pattern did not name, as a plain dict
                if let Some(rest) = node.rest() {
                    let named = self.builder.temp(RType::OBJECT);
                    self.builder.push(Op::BuildTuple {
                        dest: named,
                        items: keys,
                        moves: BTreeSet::new(),
                    });
                    let read = self.builder.temp(RType::OBJECT);
                    self.builder.push(Op::MatchRest {
                        dest: read,
                        map: subject.clone(),
                        keys: Value::Register(named),
                    });
                    self.bind_pattern_name(Some(rest), &Value::Register(read), &RType::OBJECT)?;
                    self.builder.terminate(Terminator::Goto(matched));
                } else if pairs.is_empty() {
                    self.builder.terminate(Terminator::Goto(matched));
                }
                Ok(())
            }
            // `case Point(x=1):` — the class, then each attribute it names
            ast::Pattern::MatchClass(node) => {
                let subject = &boxed(self);
                let (class, class_ty) = self.expression(&node.cls)?;
                let class = self.widen_to_object(class, &class_ty);
                let is_instance = self.builder.temp(RType::BIT);
                self.builder.push(Op::IsInstance {
                    dest: is_instance,
                    src: subject.clone(),
                    class: class.clone(),
                });
                let attributes = self.builder.new_block();
                self.builder.terminate(Terminator::Branch {
                    cond: Value::Register(is_instance),
                    then_block: attributes,
                    else_block: unmatched,
                });
                self.builder.switch_to(attributes);

                // which of the reads below are loads into an emitted layout rather than
                // attribute lookups. asked once, before any of them is emitted, because
                // taking the layout means holding the subject as that layout — see
                // [`class_pattern_reads`]
                let reads =
                    class_pattern_reads(self.db, self.model, self.layouts, self.sealed, node);
                let Some(layout) = reads
                    .iter()
                    .flatten()
                    .next()
                    .map(|(layout, _, _)| layout.clone())
                else {
                    return self.class_pattern_attributes(
                        node, subject, &class, &reads, None, matched, unmatched,
                    );
                };
                // `isinstance` believes an object's `__class__`, and an abstract base's
                // `register` besides, so what it said yes to need not be laid out as the
                // class is. the offsets are read only where the type itself says so, and
                // everything else takes the lookups python makes
                let holds = self.builder.temp(RType::BIT);
                self.builder.push(Op::HoldsLayout {
                    dest: holds,
                    src: subject.clone(),
                    class: layout.clone(),
                });
                let native = self.builder.new_block();
                let generic = self.builder.new_block();
                self.builder.terminate(Terminator::Branch {
                    cond: Value::Register(holds),
                    then_block: native,
                    else_block: generic,
                });
                self.builder.switch_to(native);
                let held = self.coerce(
                    subject.clone(),
                    &RType::OBJECT,
                    &RType::Instance {
                        class: layout,
                        exact: false,
                    },
                )?;
                self.class_pattern_attributes(
                    node,
                    subject,
                    &class,
                    &reads,
                    Some(&held),
                    matched,
                    unmatched,
                )?;
                self.builder.switch_to(generic);
                self.class_pattern_attributes(
                    node, subject, &class, &reads, None, matched, unmatched,
                )
            }
            // basedpython: `case P and Q:` — every one has to match the *same*
            // subject, which is the mirror of `P | Q` and needs no restriction on
            // what they bind, because they all run
            ast::Pattern::MatchAnd(node) => {
                let Some((last, rest)) = node.patterns.split_last() else {
                    return Err(Decline::new("a conjunction pattern with no patterns"));
                };
                for pattern in rest {
                    let next = self.builder.new_block();
                    self.pattern_branch(pattern, subject, subject_ty, next, unmatched)?;
                    self.builder.switch_to(next);
                }
                self.pattern_branch(last, subject, subject_ty, matched, unmatched)
            }
            ast::Pattern::MatchOr(node) => {
                let Some((last, rest)) = node.patterns.split_last() else {
                    return Err(Decline::new("an alternative pattern with no alternatives"));
                };
                for alternative in rest {
                    // an alternative that binds would have to agree with every
                    // other on what it bound, which is a analysis of its own
                    if binds_a_name(alternative) {
                        return Err(Decline::new(
                            "an alternative pattern that binds a name is not lowered yet",
                        ));
                    }
                    let try_next = self.builder.new_block();
                    self.pattern_branch(alternative, subject, subject_ty, matched, try_next)?;
                    self.builder.switch_to(try_next);
                }
                if binds_a_name(last) {
                    return Err(Decline::new(
                        "an alternative pattern that binds a name is not lowered yet",
                    ));
                }
                self.pattern_branch(last, subject, subject_ty, matched, unmatched)
            }
            ast::Pattern::MatchStar(_) => {
                Err(Decline::new("a star pattern outside a sequence pattern"))
            }
        }
    }

    /// the attributes a class pattern names, each tested against its sub-pattern
    ///
    /// with `held`, the subject as the layout [`class_pattern_reads`] resolved, and an
    /// attribute a field always holds is read at its offset. without it every attribute
    /// is looked up, which is what python does for all of them
    #[expect(clippy::too_many_arguments)]
    fn class_pattern_attributes(
        &mut self,
        node: &ast::PatternMatchClass,
        subject: &Value,
        class: &Value,
        reads: &[Option<(String, String, RType)>],
        held: Option<&Value>,
        matched: by_ir::ops::BlockId,
        unmatched: by_ir::ops::BlockId,
    ) -> Lowered<()> {
        // a positional sub-pattern names its attribute through the
        // class's `__match_args__`, which only exists at runtime
        //
        // basedpython's `case Cls(a, *_, b)` leaves the star out of the
        // count — it names no attribute of its own — and reads what
        // follows it from the end of `__match_args__` instead, which is
        // the negative index `By_MatchPositional` resolves
        let star = node
            .arguments
            .iter_positionals()
            .position(ast::Pattern::is_match_star);
        let positional: Vec<&ast::Pattern> = node
            .arguments
            .iter_positionals()
            .filter(|pattern| !pattern.is_match_star())
            .collect();
        let keywords: Vec<_> = node.arguments.iter_keywords().collect();
        let count = i64::try_from(positional.len())
            .map_err(|_| Decline::new("a class pattern with too many sub-patterns"))?;
        let before_star = star.unwrap_or(positional.len());
        let total = positional.len() + keywords.len();
        let mut done = 0;
        let branch_to_sub = |lowering: &mut Self,
                             read: Value,
                             read_ty: &RType,
                             sub: &ast::Pattern,
                             done: &mut usize| {
            *done += 1;
            let next = if *done == total {
                matched
            } else {
                lowering.builder.new_block()
            };
            lowering.pattern_branch(sub, &read, read_ty, next, unmatched)?;
            if next != matched {
                lowering.builder.switch_to(next);
            }
            Ok::<(), Decline>(())
        };
        // a field the layout always has is read at a compile-time offset, in the
        // representation the field holds it in. an attribute the pattern names
        // any other way still goes out through the lookup, where *absent* is an
        // answer rather than an error
        // an instance without the field does not match, the way python's lookup
        // failing with `AttributeError` does not
        //
        // a read at an offset skips two lookups python makes: the attribute itself, and
        // for a positional sub-pattern the entry of `__match_args__` that names it. both
        // are re-asked under the re-check mode, `position` being the entry's index
        let pattern_class = class;
        let field_read = |lowering: &mut Self, index: usize, position: Option<i64>| {
            let receiver = held.cloned()?;
            let (class, field, rtype) = reads.get(index)?.clone()?;
            if let Some(index) = position {
                lowering.licence_holds(
                    pattern_class,
                    &class,
                    &field,
                    LicenceKind::MatchPosition { index, count },
                );
            }
            lowering.licence_holds(
                &receiver,
                &class,
                &field,
                LicenceKind::Field { write: false },
            );
            let has = lowering.builder.temp(RType::BIT);
            lowering.builder.push(Op::FieldIsSet {
                dest: has,
                receiver: receiver.clone(),
                class: class.clone(),
                field: field.clone(),
            });
            let present = lowering.builder.new_block();
            lowering.builder.terminate(Terminator::Branch {
                cond: Value::Register(has),
                then_block: present,
                else_block: unmatched,
            });
            lowering.builder.switch_to(present);
            let dest = lowering.builder.temp(rtype.clone());
            lowering.builder.push(Op::GetField {
                dest,
                receiver,
                class,
                field,
            });
            Some((Value::Register(dest), rtype))
        };
        for (index, sub) in positional.iter().enumerate() {
            let position = i64::try_from(index).unwrap_or(0);
            let position = if index < before_star {
                position
            } else {
                position - count
            };
            let (read, read_ty) = match field_read(self, index, Some(position)) {
                Some(field) => field,
                None => {
                    let read = self.read_match_attr(
                        subject,
                        None,
                        Some(class.clone()),
                        position,
                        count,
                        unmatched,
                    );
                    (Value::Register(read), RType::OBJECT)
                }
            };
            branch_to_sub(self, read, &read_ty, sub, &mut done)?;
        }
        for (index, keyword) in keywords.iter().enumerate() {
            let (read, read_ty) = match field_read(self, positional.len() + index, None) {
                Some(field) => field,
                None => {
                    let read = self.read_match_attr(
                        subject,
                        Some(self.attribute_name(&keyword.attr)),
                        None,
                        0,
                        0,
                        unmatched,
                    );
                    (Value::Register(read), RType::OBJECT)
                }
            };
            branch_to_sub(self, read, &read_ty, &keyword.pattern, &mut done)?;
        }
        if total == 0 {
            self.builder.terminate(Terminator::Goto(matched));
        }
        Ok(())
    }

    /// read the attribute a class pattern names, jumping to `unmatched` when the
    /// subject simply does not have it
    ///
    /// absent is an answer rather than a failure: `case Point(z=1):` against a
    /// point with no `z` falls through to the next case rather than raising
    fn read_match_attr(
        &mut self,
        subject: &Value,
        name: Option<String>,
        class: Option<Value>,
        index: i64,
        count: i64,
        unmatched: by_ir::ops::BlockId,
    ) -> RegisterId {
        let read = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::MatchAttr {
            dest: read,
            subject: subject.clone(),
            name,
            class,
            index,
            count,
        });
        let missing = self.builder.temp(RType::BIT);
        self.builder.push(Op::IsMissing {
            dest: missing,
            src: Value::Register(read),
        });
        let present = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(missing),
            then_block: unmatched,
            else_block: present,
        });
        self.builder.switch_to(present);
        read
    }

    /// bind a capture's name to what it matched, when it has one
    fn bind_pattern_name(
        &mut self,
        name: Option<&ast::Identifier>,
        subject: &Value,
        subject_ty: &RType,
    ) -> Lowered<()> {
        let Some(name) = name else { return Ok(()) };
        let place = self.binding(name.as_str(), subject_ty);
        self.write_place(&place, subject.clone(), subject_ty)
    }

    fn if_statement(&mut self, node: &ast::StmtIf) -> Lowered<()> {
        let cond = self.condition(&node.test)?;

        let then_block = self.builder.new_block();
        let else_block = self.builder.new_block();
        let join = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond,
            then_block,
            else_block,
        });

        // a join nothing reaches — every arm returned — must close as
        // unreachable, or the function looks like it falls off the end
        let mut join_reachable = false;

        self.builder.switch_to(then_block);
        self.block(&node.body)?;
        join_reachable |= !self.builder.is_sealed(self.builder.current_block());
        self.builder.terminate(Terminator::Goto(join));

        self.builder.switch_to(else_block);
        let mut has_else = false;
        for clause in &node.elif_else_clauses {
            match &clause.test {
                // `else:` — the last clause, lowered in the current else block
                None => {
                    has_else = true;
                    self.block(&clause.body)?;
                }
                // `elif:` — a fresh branch inside the else block
                Some(test) => {
                    let cond = self.condition(test)?;
                    let elif_then = self.builder.new_block();
                    let elif_else = self.builder.new_block();
                    self.builder.terminate(Terminator::Branch {
                        cond,
                        then_block: elif_then,
                        else_block: elif_else,
                    });
                    self.builder.switch_to(elif_then);
                    self.block(&clause.body)?;
                    join_reachable |= !self.builder.is_sealed(self.builder.current_block());
                    self.builder.terminate(Terminator::Goto(join));
                    self.builder.switch_to(elif_else);
                }
            }
        }
        // with no `else`, the implicit empty one always falls through
        join_reachable |= !has_else || !self.builder.is_sealed(self.builder.current_block());
        self.builder.terminate(Terminator::Goto(join));

        self.builder.switch_to(join);
        if !join_reachable {
            self.builder.terminate(Terminator::Unreachable);
        }
        Ok(())
    }

    /// whether this exact `A[i]` is a pair an enclosing counting loop proved
    fn proven_in_range(&self, array: &Expr, index: &Expr) -> bool {
        let (Expr::Name(array), Expr::Name(index)) = (array, index) else {
            return false;
        };
        self.in_range.iter().any(|proven| {
            proven.index == index.id.as_str()
                && proven.array == array.id.as_str()
                && index.end() <= proven.until
        })
    }

    fn while_statement(&mut self, node: &ast::StmtWhile) -> Lowered<()> {
        // `while i < len(A)` with a counting `i` and an `A` the body leaves alone puts
        // every `A[i]` inside it in range, which is the one thing the checked read tests.
        // that is the builtin `len`'s answer: a name bound to something else is not
        // asked here, and a `len` rebound at runtime refuses a buffer before the body
        // can run — see [`Self::len_call`]
        let proven = counted_over(node, &self.counters)
            .filter(|_| !self.native_callees.contains("len") && !self.binds("len"))
            // a name a nested function writes is a cell, and no register says so
            .filter(|proven| {
                matches!(self.place(&proven.index), Some(Place::Register(_)))
                    && matches!(self.place(&proven.array), Some(Place::Register(_)))
            });
        let header = self.builder.new_block();
        let body = self.builder.new_block();
        // the natural exit and the `break` exit are different blocks: `else` runs
        // only on the first, which is the whole meaning of a loop `else`
        let natural_exit = self.builder.new_block();
        let after = self.builder.new_block();

        self.builder.terminate(Terminator::Goto(header));

        self.builder.switch_to(header);
        let cond = self.condition(&node.test)?;
        self.builder.terminate(Terminator::Branch {
            cond,
            then_block: body,
            else_block: natural_exit,
        });

        self.builder.switch_to(body);
        self.loops.push((header, after, self.cleanups.len()));
        let outside = self.in_range.len();
        self.in_range.extend(proven);
        let result = self.block(&node.body);
        self.in_range.truncate(outside);
        self.loops.pop();
        result?;
        self.builder.terminate(Terminator::Goto(header));

        self.builder.switch_to(natural_exit);
        self.block(&node.orelse)?;
        self.builder.terminate(Terminator::Goto(after));

        self.builder.switch_to(after);
        Ok(())
    }

    /// `try` / `except` / `else` / `finally`
    ///
    /// the handler is a real block, and every failing operation in the body has
    /// its `error_target` pointing at it — so an exception edge is a CFG edge
    /// rather than an implicit jump to one place.
    ///
    /// `finally` is *duplicated* along each exit path rather than run through a
    /// saved-state trampoline, which is what lets the C compiler optimize the
    /// normal path without the exceptional one weighing on it
    /// copy a value into a temporary, so a later cleanup cannot change it
    ///
    /// only where there *is* a cleanup: with nothing to run, nothing can change it,
    /// and the copy would be noise in the IR
    fn hold(&mut self, value: Value) -> Lowered<Value> {
        if self.cleanups.is_empty() {
            return Ok(value);
        }
        let ty = match &value {
            Value::Register(id) => self.register_type(*id)?,
            other => match other.immediate_type() {
                Some(ty) => ty,
                None => return Ok(value),
            },
        };
        let held = self.builder.temp(ty);
        self.builder.assign(held, value);
        Ok(Value::Register(held))
    }

    /// keep a value alive across the cleanups that are about to run
    ///
    /// awaiting `__aexit__` suspends the frame, and a register does not survive a
    /// suspension — so when a cleanup can suspend the value goes into a field
    fn hold_across_cleanups(&mut self, value: Value) -> Lowered<Place> {
        let suspends = self
            .cleanups
            .iter()
            .any(|cleanup| matches!(cleanup, Cleanup::Context { is_async: true, .. }));
        let held = self.builder.temp(RType::OBJECT);
        self.builder.assign(held, value);
        if suspends {
            self.park_iterator(held)
        } else {
            Ok(Place::Register(held))
        }
    }

    /// run every cleanup above `depth`, innermost first, without popping them
    ///
    /// the stack stays intact because the *fall-through* path still has to run them
    /// too — an early exit is an extra path, not a replacement for the normal one
    fn unwind(&mut self, depth: usize) -> Lowered<()> {
        let end = self.cleanups.len();
        for at in (depth..end).rev() {
            let Some(cleanup) = self.cleanups.get(at).cloned() else {
                continue;
            };
            self.unwound.push(at..end);
            let ran = self.run_cleanup(cleanup);
            self.unwound.pop();
            ran?;
        }
        Ok(())
    }

    /// one cleanup of an early exit, the ones above it having already run
    fn run_cleanup(&mut self, cleanup: Cleanup) -> Lowered<()> {
        match cleanup {
            Cleanup::Finally(body) => self.block(&body)?,
            Cleanup::Handled { previous, .. } => self.builder.push(Op::PopHandled {
                value: Value::Register(previous),
            }),
            Cleanup::Iterator(parked) => self.clear_parked(&parked),
            Cleanup::Unbind(place) => self.unbind_handled(&place)?,
            Cleanup::Context {
                manager,
                is_async,
                exit,
            } => {
                let (manager, _) = self.read_place(&manager)?;
                let ignored = self.builder.temp(RType::BIT);
                if is_async {
                    let none = self.widen_to_object(Value::None, &RType::NONE);
                    self.await_exit(manager, &exit, none, ignored)?;
                } else {
                    self.leave_context(manager, ignored, &exit)?;
                }
            }
        }
        Ok(())
    }

    /// the emitted class a `with` block reaches `name` on directly, where there is one
    ///
    /// this is the licence [`Self::method_call`] already relies on for `o.m()`, and it
    /// rests on the same two facts: an emitted class does not set `Py_TPFLAGS_BASETYPE`,
    /// so no override of the method can exist, and it is an immutable type, so `C.m = f`
    /// raises rather than rebinding it. what makes the licence *simpler* here is that
    /// python reaches `__enter__` and `__exit__` on the type and never on the instance,
    /// so a value stored on the instance under either name is not what a `with` block
    /// calls — and there is nothing for an instance-dict test to guard against
    ///
    /// `arity` counts the receiver, so `__exit__`'s is four. every parameter but the
    /// receiver has to be an `object`: the arguments are the three python hands a
    /// `__exit__`, and a body wanting them in some narrower representation is one this
    /// cannot fill without a conversion the protocol call does not make either
    fn protocol_owner(&self, manager: &RType, name: &str, arity: usize) -> Option<String> {
        let RType::Instance { class, .. } = manager else {
            return None;
        };
        if self.mutable.contains(class) {
            return None;
        }
        let mut current = Some(class.clone());
        while let Some(candidate) = current {
            if let Some(signature) = self
                .methods
                .get(&candidate)
                .and_then(|table| table.get(name))
            {
                let fits = signature.params.len() == arity
                    && signature
                        .params
                        .iter()
                        .skip(1)
                        .all(|(_, rtype)| *rtype == RType::OBJECT);
                return fits.then_some(candidate);
            }
            current = self.bases.get(&candidate).cloned();
        }
        None
    }

    /// the manager as the class it is known to be, for a call that takes it directly
    ///
    /// the narrowing is checked, as every narrowing is. it cannot fail here — the
    /// manager was widened out of exactly this class a few instructions ago — but the
    /// register it was parked in is an `object`, and this is what reads it back
    fn narrow_manager(&mut self, manager: Value, class: &str) -> Value {
        let ty = RType::Instance {
            class: class.to_string(),
            exact: false,
        };
        // a manager held in its own class's register is already what the call takes
        if let Value::Register(id) = &manager
            && self.builder.register_type(*id) == Some(&ty)
        {
            return manager;
        }
        let narrowed = self.builder.temp(ty.clone());
        self.builder.push(Op::Unbox {
            dest: narrowed,
            src: manager,
            to: ty,
            proved: false,
            check: None,
        });
        Value::Register(narrowed)
    }

    /// the manager as the object the protocol takes, whichever register holds it
    fn manager_object(&mut self, manager: Value) -> Value {
        let ty = match &manager {
            Value::Register(id) => self.builder.register_type(*id).cloned(),
            other => other.immediate_type(),
        };
        match ty {
            Some(ty) => self.widen_to_object(manager, &ty),
            None => manager,
        }
    }

    /// `__enter__`, reached directly where the class licenses it
    fn enter_context(&mut self, manager: Value, dest: RegisterId, direct: Option<&str>) {
        let Some(class) = direct else {
            let manager = self.manager_object(manager);
            self.builder.push(Op::Enter { dest, manager });
            return;
        };
        let Some(owner) = self.protocol_owner(
            &RType::Instance {
                class: class.to_string(),
                exact: false,
            },
            "__enter__",
            1,
        ) else {
            let manager = self.manager_object(manager);
            self.builder.push(Op::Enter { dest, manager });
            return;
        };
        let ret = self
            .methods
            .get(&owner)
            .and_then(|table| table.get("__enter__"))
            .map_or(RType::OBJECT, |signature| signature.ret.clone());
        let receiver = self.narrow_manager(manager, class);
        let answered = self.builder.temp(ret.clone());
        self.builder.push(Op::CallNative {
            dest: Some(answered),
            owner: Some(owner),
            callee: "__enter__".to_string(),
            args: vec![receiver],
        });
        let widened = self.widen_to_object(Value::Register(answered), &ret);
        self.builder.assign(dest, widened);
    }

    /// `__exit__(None, None, None)` — the exit that is not unwinding an exception
    ///
    /// the answer is deliberately dropped rather than tested. python only lets
    /// `__exit__` suppress an exception that is *there*, so on this path a truthy
    /// answer suppresses nothing, and `dest` is the "not suppressed" bit either way.
    /// that is what [`by_rt`]'s `By_ExitContext` does with it too
    fn leave_context(
        &mut self,
        manager: Value,
        dest: RegisterId,
        exit: &ContextExit,
    ) -> Lowered<()> {
        let direct = match exit {
            ContextExit::Direct(class) => self
                .protocol_owner(
                    &RType::Instance {
                        class: class.clone(),
                        exact: false,
                    },
                    "__exit__",
                    4,
                )
                .map(|owner| (class.clone(), owner)),
            ContextExit::Bound(_) => None,
        };
        let Some((class, owner)) = direct else {
            let no_exception = self.widen_to_object(Value::None, &RType::NONE);
            return self.exit_through_protocol(manager, dest, exit, no_exception);
        };
        let class = class.as_str();
        let ret = self
            .methods
            .get(&owner)
            .and_then(|table| table.get("__exit__"))
            .map_or(RType::OBJECT, |signature| signature.ret.clone());
        let receiver = self.narrow_manager(manager, class);
        let mut args = vec![receiver];
        for _ in 0..3 {
            args.push(self.widen_to_object(Value::None, &RType::NONE));
        }
        let answered = self.builder.temp(ret);
        self.builder.push(Op::CallNative {
            dest: Some(answered),
            owner: Some(owner),
            callee: "__exit__".to_string(),
            args,
        });
        self.builder.assign(dest, Value::Bit(false));
        Ok(())
    }

    /// `__exit__` called through the object protocol with `exception`, or `None` on the
    /// normal path, answering in `dest` whether it suppressed the exception
    fn exit_through_protocol(
        &mut self,
        manager: Value,
        dest: RegisterId,
        exit: &ContextExit,
        exception: Value,
    ) -> Lowered<()> {
        let manager = self.manager_object(manager);
        let bound = match exit {
            ContextExit::Bound(place) => self.read_place(place)?.0,
            // an immutable class, so the method bound here is the one binding it at the
            // entry would have found
            ContextExit::Direct(_) => {
                let bound = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::BindExit {
                    dest: bound,
                    manager: manager.clone(),
                    is_async: false,
                });
                Value::Register(bound)
            }
        };
        self.builder.push(Op::ExitContext {
            dest,
            manager,
            exit: bound,
            exception,
        });
        Ok(())
    }

    /// `with EXPR as VAR: BLOCK`
    ///
    /// the exceptional path is the whole point: `__exit__` runs either way, and it
    /// decides whether the exception continues. so the body gets an error target the
    /// way a `try` body does, and the handler asks `__exit__` before re-raising
    fn with_statement(&mut self, node: &ast::StmtWith) -> Lowered<()> {
        // `with a() as x, b() as y:` is `with a() as x:` around `with b() as y:`,
        // which is what python's own desugaring says it is
        let Some((item, rest)) = node.items.split_first() else {
            return Ok(());
        };

        let (manager, manager_ty) = self.expression(&item.context_expr)?;
        // a manager whose class the compiler emitted reaches both halves of the
        // protocol without asking the object protocol for either. the two names are
        // asked about together so that a class answering one and not the other takes
        // the ordinary path for both, and the block has one shape rather than two
        let direct = if node.is_async {
            None
        } else {
            self.protocol_owner(&manager_ty, "__enter__", 1)
                .and(self.protocol_owner(&manager_ty, "__exit__", 4))
                .and(match &manager_ty {
                    RType::Instance { class, .. } => Some(class.clone()),
                    _ => None,
                })
        };
        // the manager is read again on both exits, so it lives in a register of its
        // own rather than being re-evaluated. where both halves are reached directly
        // that register is the class's own, so neither half narrows back to it — but
        // inside a generator it is parked in a field every suspension goes through, and
        // a field there is an `object`
        let (manager, held_ty) = if direct.is_some() && self.generator.is_none() {
            (manager, manager_ty.clone())
        } else {
            (self.widen_to_object(manager, &manager_ty), RType::OBJECT)
        };
        let held = self
            .builder
            .local(format!("$manager{}", self.contexts), held_ty);
        self.contexts += 1;
        self.builder.assign(held, manager);
        // inside a generator the manager outlives the frame: the body suspends and
        // `__exit__` still has to run, whether the resumption returns or raises
        let held = self.park_iterator(held)?;
        // python binds the exit as the block is entered, before `__enter__` runs, so a
        // class rebinding it while the block runs does not change which one is called
        let exit = match &direct {
            Some(class) => ContextExit::Direct(class.clone()),
            None => {
                let (live, _) = self.read_place(&held)?;
                let manager = self.manager_object(live);
                let bound = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::BindExit {
                    dest: bound,
                    manager,
                    is_async: node.is_async,
                });
                ContextExit::Bound(self.park_iterator(bound)?)
            }
        };

        let entered = self.builder.temp(RType::OBJECT);
        let (live, _) = self.read_place(&held)?;
        if node.is_async {
            // `__aenter__` hands back an awaitable, so the value the block binds is
            // what awaiting *that* produced
            let awaitable = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::AsyncContext {
                dest: awaitable,
                manager: live,
                exit: None,
                exception: None,
            });
            let (value, ty) = self.delegate_value(Value::Register(awaitable), true)?;
            let value = self.widen_to_object(value, &ty);
            self.builder.assign(entered, value);
        } else {
            self.enter_context(live, entered, direct.as_deref());
        }
        if let Some(target) = &item.optional_vars {
            match target.as_ref() {
                Expr::Name(name) => {
                    let ty = self.peek_type(target)?;
                    let value = self.coerce(Value::Register(entered), &RType::OBJECT, &ty)?;
                    let place = self.binding(name.id.as_str(), &ty);
                    self.write_place(&place, value, &ty)?;
                }
                other => self.assign_to(other, Value::Register(entered), &RType::OBJECT)?,
            }
        }

        let handler = self.builder.new_block();
        let body_block = self.builder.new_block();
        let success = self.builder.new_block();
        let after = self.builder.new_block();

        self.builder.terminate(Terminator::Goto(body_block));
        self.builder.switch_to(body_block);
        let previous = self.builder.set_error_target(Some(handler));
        self.cleanups.push(Cleanup::Context {
            manager: held.clone(),
            is_async: node.is_async,
            exit: exit.clone(),
        });
        let body_result = if rest.is_empty() {
            self.block(&node.body)
        } else {
            let inner = ast::StmtWith {
                items: rest.to_vec(),
                ..node.clone()
            };
            self.with_statement(&inner)
        };
        self.cleanups.pop();
        let mut success_reached = false;
        if body_result.is_ok() && !self.builder.is_sealed(self.builder.current_block()) {
            success_reached = true;
            self.builder.terminate(Terminator::Goto(success));
        }
        self.builder.set_error_target(previous);
        body_result?;

        // the normal exit: `__exit__(None, None, None)`, and its answer is ignored
        self.builder.switch_to(success);
        let ignored = self.builder.temp(RType::BIT);
        let (live, _) = self.read_place(&held)?;
        if node.is_async {
            let no_exception = self.widen_to_object(Value::None, &RType::NONE);
            self.await_exit(live, &exit, no_exception, ignored)?;
        } else {
            self.leave_context(live, ignored, &exit)?;
        }
        self.builder.terminate(Terminator::Goto(after));

        // the exceptional exit: `__exit__` decides whether it continues
        self.builder.switch_to(handler);
        let exception = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::FetchException { dest: exception });
        let suppressed = self.builder.temp(RType::BIT);
        // its own read: this block is reached after a suspension the other never
        // saw, and the register the normal exit used is stale by then
        let (raising, _) = self.read_place(&held)?;
        let raising = self.manager_object(raising);
        // awaiting the exit suspends, and the reraise below still needs the
        // exception afterwards — so it goes into a field too
        let parked_exception = if node.is_async {
            Some(self.park_iterator(exception)?)
        } else {
            None
        };
        // while `__exit__` decides, the block's exception is the one being handled:
        // it is what `sys.exception()` answers inside `__exit__`, and what anything
        // raised there chains onto. the exit gets a block of its own so that leaving
        // it by raising puts the handled exception back first, as an `except` does
        let handled = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::PushHandled {
            dest: handled,
            value: Value::Register(exception),
        });
        let deciding = self.builder.new_block();
        let exit_raised = self.builder.new_block();
        self.builder.terminate(Terminator::Goto(deciding));
        self.builder.switch_to(deciding);
        let outer = self.builder.set_error_target(Some(exit_raised));
        self.cleanups.push(Cleanup::Handled {
            previous: handled,
            exception,
        });
        let decided = if node.is_async {
            self.await_exit(raising, &exit, Value::Register(exception), suppressed)
        } else {
            self.exit_through_protocol(raising, suppressed, &exit, Value::Register(exception))
        };
        self.cleanups.pop();
        decided?;
        self.builder.push(Op::PopHandled {
            value: Value::Register(handled),
        });
        let reraise = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(suppressed),
            then_block: after,
            else_block: reraise,
        });
        self.builder.set_error_target(outer);

        // what `__exit__` raised leaves in place of the block's exception
        self.builder.switch_to(exit_raised);
        let pending = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::FetchException { dest: pending });
        self.builder.push(Op::PopHandled {
            value: Value::Register(handled),
        });
        self.builder.push(Op::Reraise {
            value: Value::Register(pending),
        });
        self.builder.terminate(Terminator::Unreachable);
        self.builder.switch_to(reraise);
        let exception = match &parked_exception {
            Some(parked) => {
                let (live, _) = self.read_place(parked)?;
                match live {
                    Value::Register(id) => id,
                    other => {
                        let dest = self.builder.temp(RType::OBJECT);
                        self.builder.assign(dest, other);
                        dest
                    }
                }
            }
            None => exception,
        };
        self.builder.push(Op::Reraise {
            value: Value::Register(exception),
        });
        self.builder.terminate(Terminator::Unreachable);

        self.builder.switch_to(after);
        if !success_reached {
            // every path through the body raised, so `after` is only reachable from
            // the suppressing handler
        }
        Ok(())
    }

    fn try_statement(&mut self, node: &ast::StmtTry) -> Lowered<()> {
        if node.is_star {
            return Err(Decline::new("`except*` is not lowered yet"));
        }

        let handler_entry = self.builder.new_block();
        let body_block = self.builder.new_block();
        let success = self.builder.new_block();
        let after = self.builder.new_block();

        // the body gets its own block, because a block records its error target
        // when it is *sealed* — leaving the body in the enclosing block would seal
        // it after the target had been restored
        self.builder.terminate(Terminator::Goto(body_block));
        self.builder.switch_to(body_block);

        let previous = self.builder.set_error_target(Some(handler_entry));
        if !node.finalbody.is_empty() {
            self.cleanups
                .push(Cleanup::Finally(node.finalbody.to_vec()));
        }
        let body_result = self.block(&node.body);
        if !node.finalbody.is_empty() {
            self.cleanups.pop();
        }
        // whether the body can fall out of the bottom, rather than every path
        // returning or raising
        let mut success_reached = false;
        if body_result.is_ok() && !self.builder.is_sealed(self.builder.current_block()) {
            success_reached = true;
            self.builder.terminate(Terminator::Goto(success));
        }
        self.builder.set_error_target(previous);
        body_result?;

        // `after` is only reachable if something actually jumps to it. when every
        // path returns it has to close as unreachable, or the function looks like
        // it runs off the end
        let mut after_reached = false;

        // the success path runs `else`, then `finally`
        self.builder.switch_to(success);
        self.block(&node.orelse)?;
        self.block(&node.finalbody)?;
        if success_reached && !self.builder.is_sealed(self.builder.current_block()) {
            after_reached = true;
        }
        self.builder.terminate(Terminator::Goto(after));

        self.builder.switch_to(handler_entry);
        let exception = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::FetchException { dest: exception });
        // the exception is being *handled* from before any clause's class is evaluated,
        // which is what an error raised by that evaluation chains onto and what anything
        // it calls sees in `sys.exception()`. a raise inside the block — or inside
        // anything it calls — chains onto it for the same reason
        let handled = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::PushHandled {
            dest: handled,
            value: Value::Register(exception),
        });
        // the clauses start in a block of their own, whose error edge leaves with the
        // exception handled already
        let clauses = self.builder.new_block();
        self.builder.terminate(Terminator::Goto(clauses));
        self.builder.switch_to(clauses);
        // what evaluating a clause's class raised leaves in place of the exception, once
        // the handled exception is put back and `finally` has run
        let mut class_raised: Option<BlockId> = None;

        for handler in &node.handlers {
            let ast::ExceptHandler::ExceptHandler(handler) = handler;
            let matched = self.builder.new_block();
            let next = self.builder.new_block();

            match &handler.type_ {
                // a bare `except:` catches everything
                None => self.builder.terminate(Terminator::Goto(matched)),
                Some(class) => {
                    // an ordinary expression, so a user-defined class, a tuple of
                    // them and a *shadowed* builtin all take one path
                    let raised = *class_raised.get_or_insert_with(|| self.builder.new_block());
                    let outer = self.builder.set_error_target(Some(raised));
                    let class = self
                        .expression(class)
                        .map(|(value, ty)| self.widen_to_object(value, &ty));
                    let class = match class {
                        Ok(class) => class,
                        Err(decline) => {
                            self.builder.set_error_target(outer);
                            return Err(decline);
                        }
                    };
                    let test = self.builder.temp(RType::BIT);
                    self.builder.push(Op::ExceptionMatches {
                        dest: test,
                        value: Value::Register(exception),
                        class,
                    });
                    self.builder.terminate(Terminator::Branch {
                        cond: Value::Register(test),
                        then_block: matched,
                        else_block: next,
                    });
                    self.builder.set_error_target(outer);
                }
            }

            self.builder.switch_to(matched);
            // python unbinds the name on every way out of the handler, as though the body
            // were wrapped in `try: … finally: e = None; del e`, which is what breaks the
            // cycle through the exception's traceback and the frame holding it
            let unbound = match &handler.name {
                Some(bound) => {
                    let target = self.binding(bound.as_str(), &RType::OBJECT);
                    self.write_place(&target, Value::Register(exception), &RType::OBJECT)?;
                    Some(target)
                }
                None => None,
            };

            // the body gets its own block for the same reason the `try` body does,
            // and its own error target so leaving by raising still unwinds
            let raised = self.builder.new_block();
            let normal = self.builder.new_block();
            let handler_body = self.builder.new_block();
            self.builder.terminate(Terminator::Goto(handler_body));
            self.builder.switch_to(handler_body);
            let outer = self.builder.set_error_target(Some(raised));
            // reversed on the way out, so `finally` runs *after* the handled
            // exception is put back — which is the order python leaves the block in
            if !node.finalbody.is_empty() {
                self.cleanups
                    .push(Cleanup::Finally(node.finalbody.to_vec()));
            }
            self.cleanups.push(Cleanup::Handled {
                previous: handled,
                exception,
            });
            if let Some(place) = &unbound {
                self.cleanups.push(Cleanup::Unbind(place.clone()));
            }
            self.handling.push(exception);
            let body = self.block(&handler.body);
            self.handling.pop();
            if unbound.is_some() {
                self.cleanups.pop();
            }
            self.cleanups.pop();
            if !node.finalbody.is_empty() {
                self.cleanups.pop();
            }
            let fell_through =
                body.is_ok() && !self.builder.is_sealed(self.builder.current_block());
            if fell_through {
                self.builder.terminate(Terminator::Goto(normal));
            }
            self.builder.set_error_target(outer);
            body?;

            // both exits put the handled exception back and run `finally`; they
            // differ only in what happens after
            self.builder.switch_to(normal);
            if let Some(place) = &unbound {
                self.unbind_handled(place)?;
            }
            self.builder.push(Op::PopHandled {
                value: Value::Register(handled),
            });
            self.block(&node.finalbody)?;
            if fell_through && !self.builder.is_sealed(self.builder.current_block()) {
                after_reached = true;
            }
            self.builder.terminate(Terminator::Goto(after));

            self.builder.switch_to(raised);
            let pending = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::FetchException { dest: pending });
            if let Some(place) = &unbound {
                self.unbind_handled(place)?;
            }
            self.builder.push(Op::PopHandled {
                value: Value::Register(handled),
            });
            self.finally_while_raising(&node.finalbody, pending)?;
            self.builder.push(Op::Reraise {
                value: Value::Register(pending),
            });
            self.builder.terminate(Terminator::Unreachable);

            self.builder.switch_to(next);
        }

        // nothing matched: put the handled exception back, run `finally`, then let the
        // exception continue
        self.builder.push(Op::PopHandled {
            value: Value::Register(handled),
        });
        self.finally_while_raising(&node.finalbody, exception)?;
        self.builder.push(Op::Reraise {
            value: Value::Register(exception),
        });
        self.builder.terminate(Terminator::Unreachable);

        if let Some(class_raised) = class_raised {
            self.builder.switch_to(class_raised);
            let pending = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::FetchException { dest: pending });
            self.builder.push(Op::PopHandled {
                value: Value::Register(handled),
            });
            self.finally_while_raising(&node.finalbody, pending)?;
            self.builder.push(Op::Reraise {
                value: Value::Register(pending),
            });
            self.builder.terminate(Terminator::Unreachable);
        }

        self.builder.switch_to(after);
        if !after_reached {
            self.builder.terminate(Terminator::Unreachable);
        }
        Ok(())
    }

    /// unbind the name an `except ... as` bound, as python does where the handler ends:
    /// `e = None; del e`, which never fails, so a body that unbound the name itself leaves
    /// nothing to refuse
    fn unbind_handled(&mut self, place: &Place) -> Lowered<()> {
        match place {
            Place::Register(id) => {
                self.store(*id, Value::None, &RType::NONE)?;
                self.builder.push(Op::DeleteLocal { dest: *id });
            }
            Place::Global { name } => {
                self.write_place(place, Value::None, &RType::NONE)?;
                let status = self.builder.temp(RType::BIT);
                self.builder.push(Op::DeleteGlobal {
                    dest: status,
                    name: name.clone(),
                });
            }
            Place::Cell {
                receiver,
                class,
                name,
                ty,
                ..
            } if *ty == RType::OBJECT => self.builder.push(Op::UnsetCell {
                receiver: Value::Register(*receiver),
                class: class.clone(),
                field: name.clone(),
            }),
            Place::Chained { path, name, ty }
                if *ty == RType::OBJECT
                    && path
                        .last()
                        .is_some_and(|outer| self.field_is_cell(outer, name)) =>
            {
                let (path, name) = (path.clone(), name.clone());
                let class = path.last().cloned().unwrap_or_default();
                let receiver = self.enclosing_environment(&path);
                self.builder.push(Op::UnsetCell {
                    receiver: Value::Register(receiver),
                    class,
                    field: name,
                });
            }
            _ => {
                return Err(Decline::new(
                    "the name an `except ... as` binds is held where it cannot be left \
                     unbound when the handler ends",
                ));
            }
        }
        Ok(())
    }

    /// a `finally` body on the path of an exception that is still propagating
    ///
    /// python runs it with that exception as the one being handled: `sys.exception()`
    /// answers it, a bare `raise` re-raises it, and anything raised in the body chains
    /// onto it. the handled exception is put back on every way out — falling off the end,
    /// an early exit through the cleanups, and a raise, which gets a block of its own for
    /// that. a body that falls off the end leaves the caller in a block that can still
    /// re-raise `pending`
    fn finally_while_raising(&mut self, finalbody: &[Stmt], pending: RegisterId) -> Lowered<()> {
        if finalbody.is_empty() {
            return Ok(());
        }
        let previous = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::PushHandled {
            dest: previous,
            value: Value::Register(pending),
        });
        let body = self.builder.new_block();
        let raised = self.builder.new_block();
        self.builder.terminate(Terminator::Goto(body));
        self.builder.switch_to(body);
        let enclosing = self.builder.set_error_target(Some(raised));
        self.cleanups.push(Cleanup::Handled {
            previous,
            exception: pending,
        });
        self.handling.push(pending);
        let ran = self.block(finalbody);
        self.handling.pop();
        self.cleanups.pop();
        let fell_through = ran.is_ok() && !self.builder.is_sealed(self.builder.current_block());
        let after = self.builder.new_block();
        if fell_through {
            self.builder.push(Op::PopHandled {
                value: Value::Register(previous),
            });
            self.builder.terminate(Terminator::Goto(after));
        }
        self.builder.set_error_target(enclosing);
        ran?;

        self.builder.switch_to(raised);
        let replaced = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::FetchException { dest: replaced });
        self.builder.push(Op::PopHandled {
            value: Value::Register(previous),
        });
        self.builder.push(Op::Reraise {
            value: Value::Register(replaced),
        });
        self.builder.terminate(Terminator::Unreachable);

        self.builder.switch_to(after);
        if !fell_through {
            self.builder.terminate(Terminator::Unreachable);
        }
        Ok(())
    }

    /// `assert cond` / `assert cond, "message"`
    fn assert_statement(&mut self, node: &ast::StmtAssert) -> Lowered<()> {
        let cond = self.condition(&node.test)?;
        let fail = self.builder.new_block();
        let ok = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond,
            then_block: ok,
            else_block: fail,
        });
        // the message is evaluated *inside* the failing block, because python only
        // evaluates it when the assertion fails
        self.builder.switch_to(fail);
        match &node.msg {
            None => self.builder.push(Op::RaiseStandard {
                error: StandardError::AssertionError,
                message: String::new(),
            }),
            Some(expr) => {
                let (value, ty) = self.expression(expr)?;
                let value = self.widen_to_object(value, &ty);
                self.builder.push(Op::RaiseWith {
                    error: StandardError::AssertionError,
                    value,
                });
            }
        }
        self.builder.terminate(Terminator::Unreachable);
        self.builder.switch_to(ok);
        Ok(())
    }

    /// `raise <exception>`, optionally `from <cause>`
    ///
    /// a raise of a builtin with a literal message goes straight to `PyErr_SetString`
    /// and never builds the instance; anything else evaluates the expression and
    /// raises the object, which is what the statement itself does
    fn raise_statement(&mut self, node: &ast::StmtRaise) -> Lowered<()> {
        let Some(exception) = &node.exc else {
            // a bare `raise` re-raises what the enclosing handler caught. outside one
            // it would need the *interpreter's* handled exception, which we never set
            let Some(&active) = self.handling.last() else {
                return Err(Decline::new(
                    "a bare `raise` outside an `except` block is not lowered yet",
                ));
            };
            self.builder.push(Op::Reraise {
                value: Value::Register(active),
            });
            self.builder.terminate(Terminator::Unreachable);
            return Ok(());
        };
        if node.cause.is_none()
            && let Ok(()) = self.raise_standard(exception)
        {
            return Ok(());
        }
        let exception = self.unnarrowed_object(exception)?;
        let cause = match &node.cause {
            Some(cause) => Some(self.unnarrowed_object(cause)?),
            None => None,
        };
        self.builder.push(Op::RaiseObject { exception, cause });
        self.builder.terminate(Terminator::Unreachable);
        Ok(())
    }

    /// the direct form: a builtin error class with at most a literal message
    ///
    /// declining here is not a decline of the statement — [`Self::raise_statement`]
    /// falls back to evaluating the expression
    fn raise_standard(&mut self, exception: &Expr) -> Lowered<()> {
        let (name, message) = match exception {
            Expr::Name(name) => (name.id.as_str(), String::new()),
            Expr::Call(call) => {
                let Expr::Name(name) = call.func.as_ref() else {
                    return Err(Decline::new("only `raise Cls(...)` is lowered yet"));
                };
                if !call.arguments.keywords.is_empty() {
                    return Err(Decline::new(
                        "keyword arguments to `raise` are not lowered yet",
                    ));
                }
                let message = match call.arguments.args.as_ref() {
                    [] => String::new(),
                    [Expr::StringLiteral(literal)] => literal.value.to_str().to_string(),
                    _ => {
                        return Err(Decline::new(
                            "only a literal string argument to `raise` is lowered yet",
                        ));
                    }
                };
                (name.id.as_str(), message)
            }
            _ => return Err(Decline::new("not the direct form")),
        };
        let Some(error) = StandardError::from_name(name) else {
            return Err(Decline::new("not a builtin error class"));
        };
        // a shadowed name is not the builtin, and python raises what the name is
        // bound to
        if self.binds(name) || self.native_callees.contains(name) {
            return Err(Decline::new("the name is shadowed"));
        }
        self.builder.push(Op::RaiseStandard { error, message });
        self.builder.terminate(Terminator::Unreachable);
        Ok(())
    }

    /// `for <name> in range(...)`, desugared to the equivalent counting loop
    ///
    /// only `range` is lowered: every other iterable needs the iteration
    /// protocol, which needs a boxed representation
    fn for_statement(&mut self, node: &ast::StmtFor) -> Lowered<()> {
        if node.is_async {
            return self.async_for(node);
        }
        // `range` gets a counting loop; anything else goes through the iteration
        // protocol, which is what the interpreter would do. a target *list* is
        // always the protocol path: `range` yields ints, which do not unpack
        let range_call = match (node.target.as_ref(), node.iter.as_ref()) {
            (Expr::Name(_), Expr::Call(call)) => match call.func.as_ref() {
                Expr::Name(callee)
                    if callee.id.as_str() == "range"
                        && !self.native_callees.contains("range")
                        && !self.binds("range")
                        && call.arguments.keywords.is_empty() =>
                {
                    Some(call)
                }
                _ => None,
            },
            _ => None,
        };
        // a `for` over an unboxed array is a counting loop over the buffer: no
        // iterator object, no null test per step, an `i64` counter, and no bounds
        // check — the counter is the lowering's own, so it is in range by
        // construction. this is the shape the whole representation exists for
        if let Expr::Name(target) = node.target.as_ref()
            && let Expr::Name(source) = node.iter.as_ref()
            && !self.rebound_later.contains(&source.range)
            // the *register's* representation, not the checker's type: `list[float]`
            // says nothing about whether this local earned a buffer
            && let Some(place) = self.place(source.id.as_str())
            && let Place::Register(id) = place
            && matches!(self.register_type(id)?, RType::Array(_))
        {
            return self.for_over_array(target, node);
        }
        let Some(call) = range_call else {
            return self.for_over_iterable(node);
        };
        let Expr::Name(target) = node.target.as_ref() else {
            return self.for_over_iterable(node);
        };
        // a target held in a cell or a field takes the protocol path — a generator's
        // locals are fields, so `for i in range(n)` inside one is stepped by the iterator
        // `range` makes. slower, and it compiles
        if !matches!(
            self.place(target.id.as_str()),
            None | Some(Place::Register(_))
        ) {
            return self.for_over_iterable(node);
        }

        // the bounds are evaluated once, before the loop, exactly as `range` does.
        // every check from here on falls back to the protocol path rather than
        // declining: the counting loop is an optimisation, and one that cannot
        // apply must not cost the whole function
        let (start, stop, step) = match call.arguments.args.as_ref() {
            [stop] => (None, stop, None),
            [start, stop] => (Some(start), stop, None),
            [start, stop, step] => (Some(start), stop, Some(step)),
            // wrong arity is a `TypeError` `range` itself raises, which the
            // protocol path reaches by calling it
            _ => return self.for_over_iterable(node),
        };

        // a non-literal step would decide the comparison direction at runtime,
        // which needs a second loop shape
        let step_value = match step {
            None => Some(1),
            Some(expr) => match literal_int(expr) {
                // a step of zero is a `ValueError` `range` itself raises
                Some(0) | None => None,
                found => found,
            },
        };
        let Some(step_value) = step_value else {
            return self.for_over_iterable(node);
        };

        // python reads the name before the bounds, and calls whatever it read
        let (callee, genuine) = self.resolve_builtin("range", Wanted::Always);
        // the bounds come first, because whether this is a counting loop at all
        // depends on their representations — and they are evaluated in this order
        // either way, so nothing is computed twice
        let start = match start {
            None => None,
            Some(expr) => Some(self.expression(expr)?),
        };
        let (stop_value, stop_ty) = self.expression(stop)?;
        // the arguments as written, for the call python makes of whatever `range` is
        let written = |lowering: &mut Self| {
            let mut args = Vec::with_capacity(3);
            if let Some((value, ty)) = &start {
                args.push(lowering.widen_to_object(value.clone(), ty));
            }
            args.push(lowering.widen_to_object(stop_value.clone(), &stop_ty));
            if step.is_some() {
                args.push(lowering.widen_to_object(Value::Int(step_value), &RType::INT));
            }
            args
        };
        let (start_value, start_ty) = start.clone().unwrap_or((Value::Int(0), RType::INT));
        if start_ty != RType::INT || stop_ty != RType::INT {
            // the bounds are already evaluated, so the protocol path takes the object
            // the call builds from them rather than the expression again
            let args = written(self);
            let iterable = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::CallValue {
                dest: iterable,
                callee,
                args,
            });
            return self.for_over_value(node, Value::Register(iterable), &RType::OBJECT);
        }

        // what the loop counts in is no name of the program's: the body may rebind the
        // target, or `del` it, and python's loop goes on from the last item the range
        // gave. the target is bound to each item as the body is entered, so a range that
        // gives none leaves it as it was
        let target = self.binding(target.id.as_str(), &RType::INT);
        let index = self.builder.temp(RType::INT);
        // the stop bound is read once into its own register, so a call or a
        // mutated local cannot change the trip count mid-loop
        let limit = self.builder.temp(RType::INT);
        let iterator = self.builder.temp(RType::OBJECT);

        // one body serves both ways of stepping: counting while `range` is the builtin,
        // and the iteration protocol over what the call answered otherwise
        let counting = self.builder.new_block();
        let protocol = self.builder.new_block();
        let header = self.builder.new_block();
        let next = self.builder.new_block();
        let bind = self.builder.new_block();
        let body = self.builder.new_block();
        let step_block = self.builder.new_block();
        let count = self.builder.new_block();
        let natural_exit = self.builder.new_block();
        let after = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(genuine),
            then_block: counting,
            else_block: protocol,
        });

        // each way writes what only the other reads as well, because nothing that checks
        // the function can see the two never cross
        self.builder.switch_to(counting);
        let start_value = self.range_bound(start_value);
        self.builder.assign(index, start_value);
        let stop_bound = self.range_bound(stop_value.clone());
        self.builder.assign(limit, stop_bound);
        self.builder.push(Op::Box {
            dest: iterator,
            src: Value::None,
        });
        self.builder.terminate(Terminator::Goto(header));

        self.builder.switch_to(protocol);
        self.builder.assign(limit, Value::Int(0));
        let args = written(self);
        let iterable = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::CallValue {
            dest: iterable,
            callee,
            args,
        });
        self.builder.push(Op::GetIter {
            dest: iterator,
            src: Value::Register(iterable),
            cursor: None,
        });
        self.builder.terminate(Terminator::Goto(next));

        self.builder.switch_to(header);
        let cond = self.builder.temp(RType::BIT);
        self.builder.push(Op::IntCompare {
            dest: cond,
            op: if step_value > 0 { CmpOp::Lt } else { CmpOp::Gt },
            lhs: Value::Register(index),
            rhs: Value::Register(limit),
        });
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(cond),
            then_block: body,
            else_block: natural_exit,
        });

        self.builder.switch_to(next);
        let raw = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::IterNext {
            dest: raw,
            iter: Value::Register(iterator),
            cursor: None,
        });
        let exhausted = self.builder.temp(RType::BIT);
        self.builder.push(Op::IsNull {
            dest: exhausted,
            src: Value::Register(raw),
        });
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(exhausted),
            then_block: natural_exit,
            else_block: bind,
        });

        self.builder.switch_to(bind);
        let item = self.builder.temp(RType::INT);
        self.builder.push(Op::Unbox {
            dest: item,
            src: Value::Register(raw),
            to: RType::INT,
            proved: false,
            check: None,
        });
        self.builder.assign(index, Value::Register(item));
        self.builder.terminate(Terminator::Goto(body));

        self.builder.switch_to(body);
        self.write_place(&target, Value::Register(index), &RType::INT)?;
        self.for_pattern(node)?;
        // `continue` jumps to the step, not the header, or the index never moves
        self.loops.push((step_block, after, self.cleanups.len()));
        let result = self.block(&node.body);
        self.loops.pop();
        result?;
        self.builder.terminate(Terminator::Goto(step_block));

        self.builder.switch_to(step_block);
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(genuine),
            then_block: count,
            else_block: next,
        });

        self.builder.switch_to(count);
        self.builder.push(Op::IntBinary {
            dest: index,
            op: BinOp::Add,
            lhs: Value::Register(index),
            rhs: Value::Int(step_value),
            mutation: Mutation::Fresh,
        });
        self.builder.terminate(Terminator::Goto(header));

        self.builder.switch_to(natural_exit);
        self.block(&node.orelse)?;
        self.builder.terminate(Terminator::Goto(after));

        self.builder.switch_to(after);
        Ok(())
    }

    /// `for <name> in <iterable>`, through the iteration protocol
    /// `for <name> in <array>`, as a counting loop over the buffer
    fn for_over_array(&mut self, target: &ast::ExprName, node: &ast::StmtFor) -> Lowered<()> {
        let (array, array_ty) = self.expression(&node.iter)?;
        let RType::Array(element) = &array_ty else {
            return Err(Decline::new("a for over an array needs an array"));
        };
        let element = (**element).clone();
        // a buffer's elements were checked on their way in, as the element type they are
        // held in — so a check that representation does not prove has nothing to test
        if self.element_check(&node.iter, &element)?.is_some() {
            return Err(Decline::new(
                "a soundness check an unboxed list's element type does not prove",
            ));
        }
        let width = RType::fixed(by_ir::rtype::IntWidth::I64);

        // the array is read again every trip, so it lives in a register of its own
        let held = self
            .builder
            .local(format!("$array{}", self.contexts), array_ty.clone());
        self.contexts += 1;
        self.builder.assign(held, array);
        let counter = self
            .builder
            .local(format!("$i{}", self.contexts), width.clone());
        self.builder.assign(counter, Value::Fixed(0));

        let item_place = self.binding(target.id.as_str(), &element);
        let header = self.builder.new_block();
        let body = self.builder.new_block();
        // `continue` steps the counter and goes round again — jumping straight to
        // the header would skip the step, and the loop would never end
        let step = self.builder.new_block();
        let natural_exit = self.builder.new_block();
        let after = self.builder.new_block();
        self.builder.terminate(Terminator::Goto(header));

        // python's iterator measures the list at every step, so an append made while the
        // loop runs, through this name or any other holding the list, is iterated too
        self.builder.switch_to(header);
        let length = self.builder.temp(width.clone());
        self.builder.push(Op::ArrayLen {
            dest: length,
            array: Value::Register(held),
        });
        let more = self.builder.temp(RType::BIT);
        self.builder.push(Op::IntCompare {
            dest: more,
            op: by_ir::ops::CmpOp::Lt,
            lhs: Value::Register(counter),
            rhs: Value::Register(length),
        });
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(more),
            then_block: body,
            else_block: natural_exit,
        });

        self.builder.switch_to(body);
        let item = self.builder.temp(element.clone());
        self.builder.push(Op::ArrayRead {
            dest: item,
            array: Value::Register(held),
            index: Value::Register(counter),
        });
        self.write_place(&item_place, Value::Register(item), &element)?;
        self.for_pattern(node)?;
        self.loops.push((step, after, self.cleanups.len()));
        let result = self.block(&node.body);
        self.loops.pop();
        result?;
        if !self.builder.is_sealed(self.builder.current_block()) {
            self.builder.terminate(Terminator::Goto(step));
        }

        self.builder.switch_to(step);
        let stepped = self.builder.temp(width);
        self.builder.push(Op::IntBinary {
            dest: stepped,
            op: BinOp::Add,
            lhs: Value::Register(counter),
            rhs: Value::Fixed(1),
            mutation: Mutation::Fresh,
        });
        self.builder.assign(counter, Value::Register(stepped));
        self.builder.terminate(Terminator::Goto(header));

        self.builder.switch_to(natural_exit);
        self.block(&node.orelse)?;
        self.builder.terminate(Terminator::Goto(after));

        self.builder.switch_to(after);
        Ok(())
    }

    /// `async for x in it:` — the asynchronous iteration protocol
    ///
    /// `__aiter__` hands back the iterator without awaiting, and each step is
    /// `await it.__anext__()`. the loop ends when that raises
    /// `StopAsyncIteration`, which is why the step runs under an error target:
    /// unlike `__next__`, there is no sentinel to test — the end *is* an exception,
    /// and it surfaces after a suspension rather than before one
    fn async_for(&mut self, node: &ast::StmtFor) -> Lowered<()> {
        if self.generator.is_none() {
            return Err(Decline::new("`async for` outside an async function"));
        }
        let (iterable, iterable_ty) = self.expression(&node.iter)?;
        let iterable = self.widen_to_object(iterable, &iterable_ty);
        let narrowed = self.element_narrowing(&node.target)?;
        let checked = self.element_check(&node.iter, &narrowed)?;
        let iterator = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::AsyncIter {
            dest: iterator,
            src: iterable,
            next: false,
        });
        // the iterator has to outlive every suspension the awaits make, and a
        // register does not come back from one
        let parked = self.park_iterator(iterator)?;

        let header = self.builder.new_block();
        let stepping = self.builder.new_block();
        let body = self.builder.new_block();
        let stopped = self.builder.new_block();
        let natural_exit = self.builder.new_block();
        let after = self.builder.new_block();
        self.builder.terminate(Terminator::Goto(header));
        let released = self.release_iterator_on_exit(&parked);

        self.builder.switch_to(header);
        let (live, _) = self.read_place(&parked)?;
        let awaitable = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::AsyncIter {
            dest: awaitable,
            src: live,
            next: true,
        });
        // the step gets a block of its own, because a block records its error
        // target when it is *sealed* — leaving it in the header would seal that one
        // after the target had been restored
        self.builder.terminate(Terminator::Goto(stepping));
        self.builder.switch_to(stepping);
        let previous = self.builder.set_error_target(Some(stopped));
        let stepped = self.delegate_value(Value::Register(awaitable), true);
        self.builder.set_error_target(previous);
        let (stepped, stepped_ty) = stepped?;
        let stepped = self.widen_to_object(stepped, &stepped_ty);
        if let Some(checked) = &checked {
            self.check_sound(&stepped, &RType::OBJECT, checked.clone());
        }

        // the target binds what the await produced, checked against the type the
        // checker gave it — the same narrowing the synchronous loop does
        match node.target.as_ref() {
            Expr::Name(name) => {
                let element_ty = self.peek_type(node.target.as_ref())?;
                let value = self.coerce(stepped, &RType::OBJECT, &element_ty)?;
                if let (Value::Register(register), Some(spelling)) = (
                    &value,
                    self.element_check_by_narrowing(&node.iter, &element_ty),
                ) {
                    self.narrowing_checks(*register, spelling);
                }
                let place = self.binding(name.id.as_str(), &element_ty);
                self.write_place(&place, value, &element_ty)?;
            }
            target => self.assign_to(target, stepped, &RType::OBJECT)?,
        }
        self.builder.terminate(Terminator::Goto(body));

        self.builder.switch_to(body);
        self.for_pattern(node)?;
        self.loops.push((header, after, self.cleanups.len()));
        let result = self.block(&node.body);
        self.loops.pop();
        result?;
        self.builder.terminate(Terminator::Goto(header));
        self.end_iterator_release(released, &parked);

        // the end of the iteration is an exception, and only `StopAsyncIteration`
        // is one: anything else the step raised goes on out
        self.builder.switch_to(stopped);
        let exception = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::FetchException { dest: exception });
        let class = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::LoadGlobal {
            dest: class,
            name: "StopAsyncIteration".to_string(),
        });
        let matched = self.builder.temp(RType::BIT);
        self.builder.push(Op::ExceptionMatches {
            dest: matched,
            value: Value::Register(exception),
            class: Value::Register(class),
        });
        let propagate = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(matched),
            then_block: natural_exit,
            else_block: propagate,
        });

        self.builder.switch_to(propagate);
        self.clear_parked(&parked);
        self.builder.push(Op::Reraise {
            value: Value::Register(exception),
        });
        self.builder.terminate(Terminator::Unreachable);

        self.builder.switch_to(natural_exit);
        self.clear_parked(&parked);
        let orelse = self.block(&node.orelse);
        orelse?;
        self.builder.terminate(Terminator::Goto(after));
        self.builder.switch_to(after);
        self.clear_parked(&parked);
        Ok(())
    }

    /// the register a `for` loop keeps its position in
    ///
    /// with a cursor, an exact list stands in for its own iterator and a step is a
    /// bounds test and a load rather than a call through `tp_iternext`.
    ///
    /// a generator's loop has one too. no register survives a `yield`, so a cursor live
    /// across one is parked in a field of its own and read back at the resumption, as
    /// every other register crossing a suspension is — see
    /// [`generators::park_live_registers`], whose liveness counts the cursor a step reads
    fn loop_cursor(&mut self) -> RegisterId {
        self.builder.temp(RType::fixed(by_ir::rtype::IntWidth::I64))
    }

    fn for_over_iterable(&mut self, node: &ast::StmtFor) -> Lowered<()> {
        let (iterable, iterable_ty) = self.expression(&node.iter)?;
        self.for_over_value(node, iterable, &iterable_ty)
    }

    /// the protocol path over an iterable that is already lowered
    ///
    /// the counting loop evaluates `range`'s bounds before it can tell whether it
    /// applies, so its fallback has an iterable in hand rather than an expression
    fn for_over_value(
        &mut self,
        node: &ast::StmtFor,
        iterable: Value,
        iterable_ty: &RType,
    ) -> Lowered<()> {
        let target = node.target.as_ref();
        let boxed = self.widen_to_object(iterable, iterable_ty);
        let narrowed = self.element_narrowing(target)?;
        let checked = self.element_check(&node.iter, &narrowed)?;
        let iterator = self.builder.temp(RType::OBJECT);
        // the two halves are built together and share one decision, because a `GetIter`
        // that handed back a list to an `IterNext` with no cursor would step it through
        // the protocol — and a list is not its own iterator, so that never ends
        let cursor = Some(self.loop_cursor());
        self.builder.push(Op::GetIter {
            dest: iterator,
            src: boxed,
            cursor,
        });
        // in a generator the iterator has to outlive the frame: a `yield` in the body
        // returns, and a register does not come back. it has no source name, so the
        // state object reserves one field per loop
        let parked = self.park_iterator(iterator)?;

        // the checker knows the element type; the protocol hands back an object,
        // so narrowing to that type is a *checked* unbox. this is the
        // `iterations` soundness position. a target *list* takes the object as it
        // comes and unpacks it, which is where its own element types come from
        let element_ty = match target {
            Expr::Name(_) => self.peek_type(target)?,
            _ => RType::OBJECT,
        };
        // the loop variable is only *assigned* each iteration, never incremented in
        // place — so it can be a cell as well as a register
        let item_place = match target {
            Expr::Name(name) => Some(self.binding(name.id.as_str(), &element_ty)),
            _ => None,
        };
        let item = self.builder.temp(element_ty.clone());
        let raw = self.builder.temp(RType::OBJECT);

        let header = self.builder.new_block();
        let body = self.builder.new_block();
        let natural_exit = self.builder.new_block();
        let after = self.builder.new_block();
        self.builder.terminate(Terminator::Goto(header));
        let released = self.release_iterator_on_exit(&parked);

        self.builder.switch_to(header);
        // read the iterator back from wherever it was parked, every trip
        let (live_iterator, _) = self.read_place(&parked)?;
        self.builder.push(Op::IterNext {
            dest: raw,
            iter: live_iterator,
            cursor,
        });
        let exhausted = self.builder.temp(RType::BIT);
        self.builder.push(Op::IsNull {
            dest: exhausted,
            src: Value::Register(raw),
        });
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(exhausted),
            then_block: natural_exit,
            else_block: body,
        });

        self.builder.switch_to(body);
        if let Some(checked) = &checked {
            self.check_sound(&Value::Register(raw), &RType::OBJECT, checked.clone());
        }
        // the null test has run, so the item is a real object by here. narrowing
        // to the element type is a *checked* unbox even when the target is itself
        // boxed — a `str` element still has to be proven a str
        match &item_place {
            Some(place) => {
                if self.narrowable_here(&element_ty) {
                    let check = self.element_check_by_narrowing(&node.iter, &element_ty);
                    self.builder.push(Op::Unbox {
                        dest: item,
                        src: Value::Register(raw),
                        to: element_ty.clone(),
                        proved: false,
                        check,
                    });
                } else {
                    self.builder.assign(item, Value::Register(raw));
                }
                let place = place.clone();
                self.write_place(&place, Value::Register(item), &element_ty)?;
            }
            None => self.assign_to(target, Value::Register(raw), &RType::OBJECT)?,
        }
        self.for_pattern(node)?;
        self.loops.push((header, after, self.cleanups.len()));
        let result = self.block(&node.body);
        self.loops.pop();
        result?;
        self.builder.terminate(Terminator::Goto(header));
        self.end_iterator_release(released, &parked);

        self.builder.switch_to(natural_exit);
        self.clear_parked(&parked);
        self.block(&node.orelse)?;
        self.builder.terminate(Terminator::Goto(after));

        self.builder.switch_to(after);
        self.clear_parked(&parked);
        Ok(())
    }

    /// where `name` lives, if this frame has it at all
    ///
    /// a register wins over a field: a generator's *parameters* are registers even
    /// where its locals are fields, and a closure's own parameters shadow a capture
    /// whether `class`'s field `name` is a shared cell, which may be unset
    fn field_is_cell(&self, class: &str, name: &str) -> bool {
        self.layouts
            .get(class)
            .and_then(|fields| fields.iter().find(|field| field.name == name))
            .is_some_and(|field| field.cell)
    }

    /// the representation `class` holds its field `name` in, as the layout says
    fn field_type(&self, class: &str, name: &str) -> RType {
        self.layouts
            .get(class)
            .and_then(|fields| fields.iter().find(|field| field.name == name))
            .map_or(RType::OBJECT, |field| field.ty.clone())
    }

    fn place(&self, name: &str) -> Option<Place> {
        // asked first, and it has to be: a `global` declaration says this name is not
        // this frame's to bind, so nothing else may answer for it
        if self.globals.contains(name) {
            return Some(Place::Global {
                name: self.private.bound_as(name).to_string(),
            });
        }
        if let Some(&id) = self.locals.get(name) {
            return Some(Place::Register(id));
        }
        // a cell this frame owns is asked about before one it captures: the two live in
        // different objects, and this frame binds the name, so its own environment is
        // where the value belongs
        if let Some(owned) = &self.owned_cells
            && owned.cells.contains(name)
        {
            return Some(Place::Cell {
                receiver: owned.receiver,
                class: owned.class.clone(),
                name: name.to_string(),
                free: owned.free,
                ty: self.field_type(&owned.class, name),
            });
        }
        let captured = self.captures.as_ref()?;
        if captured.cells.contains(name) {
            return Some(Place::Cell {
                receiver: captured.receiver,
                class: captured.class.clone(),
                name: name.to_string(),
                free: captured.free,
                ty: self.field_type(&captured.class, name),
            });
        }
        if !captured.names.contains(name) {
            // not ours: follow `$outer` until an environment holds it
            let mut path = vec![captured.class.clone()];
            while let Some(fields) = self.layouts.get(path.last()?) {
                if let Some(held) = fields.iter().find(|field| field.name == name)
                    && path.len() > 1
                {
                    return Some(Place::Chained {
                        path,
                        name: name.to_string(),
                        ty: held.ty.clone(),
                    });
                }
                let outer = fields
                    .iter()
                    .find(|field| field.name == closures::OUTER_FIELD)?;
                match &outer.ty {
                    RType::Instance { class, .. } => path.push(class.clone()),
                    _ => return None,
                }
            }
            return None;
        }
        let held = self
            .layouts
            .get(&captured.class)?
            .iter()
            .find(|field| field.name == name)?;
        Some(Place::Field {
            receiver: captured.receiver,
            class: captured.class.clone(),
            name: name.to_string(),
            ty: held.ty.clone(),
        })
    }

    /// walk `$outer` from this frame's receiver to the environment `path` ends at
    fn enclosing_environment(&mut self, path: &[String]) -> RegisterId {
        let mut receiver = RegisterId(0);
        for step in path.windows(2) {
            let [via, outer] = step else { continue };
            let dest = self.builder.temp(RType::Instance {
                class: outer.clone(),
                exact: false,
            });
            self.builder.push(Op::GetField {
                dest,
                receiver: Value::Register(receiver),
                class: via.clone(),
                field: closures::OUTER_FIELD.to_string(),
            });
            receiver = dest;
        }
        receiver
    }

    /// the property half a read or a write of this attribute can call outright
    ///
    /// answers with the class holding the body, the symbol it is under, what it takes
    /// besides the receiver, and what it answers with.
    ///
    /// going straight to the body rests on three things the emitted type already
    /// settles, all of them visible in what it publishes. a `property` is a *data*
    /// descriptor, so `PyObject_GenericGetAttr` reaches it from the type and never
    /// consults the instance dict — which is why this needs none of the shadow test a
    /// method call needs, a method being a non-data descriptor a value on the instance
    /// can sit in front of. the type is immutable, so `C.v = something` raises rather
    /// than putting a different object under the name. and it sets no
    /// `Py_TPFLAGS_BASETYPE`, so nothing can subclass it and override the half. a
    /// *mutable* class has given up the last two, exactly as it has given up the direct
    /// method call, so it is excluded here for the same reason — it takes the tested
    /// call [`Lowering::guarded_property_half`] licenses instead.
    ///
    /// there is no walk up the bases, and there is nothing to inherit: a class with an
    /// in-module base is made *mutable* when the layouts are worked out, and so is the
    /// base — precisely so that an override a receiver typed as the base cannot see is
    /// never called directly. so a class that gets past the test above has no base in
    /// this module, and its own table is the only place its properties can be
    fn property_half(
        &self,
        class: &str,
        name: &str,
        half: Half,
    ) -> Option<(String, String, Vec<RType>, RType)> {
        if self.mutable.contains(class) {
            return None;
        }
        self.property_half_body(class, name, half)
    }

    /// have the licensed call about to be emitted re-ask, at runtime, the lookup it
    /// skips — and abort where the two disagree
    ///
    /// nothing at all unless the re-check mode is on, and a shipping build never turns
    /// it on: the lookup this re-asks is the whole cost the licence exists to avoid.
    /// see [`LowerOptions::recheck_licences`]
    fn licence_holds(&mut self, src: &Value, class: &str, member: &str, kind: LicenceKind) {
        if !self.recheck_licences {
            return;
        }
        self.builder.push(Op::LicenceHolds {
            src: src.clone(),
            class: class.to_string(),
            member: member.to_string(),
            kind,
        });
    }

    /// the property half a read or a write of a *mutable* class's attribute can call
    /// behind a test, answering as [`Lowering::property_half`] does
    ///
    /// the two things the immutable class settles once, a mutable one has to ask on every
    /// access: that the receiver is exactly this class rather than a subclass that
    /// overrode the half, and that the class still answers the name with the pair this
    /// module compiled. `Op::AccessorStands` is both questions, and the protocol arm is
    /// where a receiver that fails either goes — so this changes what a read costs and
    /// never what it answers.
    ///
    /// the class has to hold the property in its *own* table, for the reason
    /// [`Lowering::property_half`] gives: what a class's body binds is not knowable from
    /// a base's entry
    fn guarded_property_half(
        &self,
        class: &str,
        name: &str,
        half: Half,
    ) -> Option<(String, String, Vec<RType>, RType)> {
        if !self.mutable.contains(class) {
            return None;
        }
        self.property_half_body(class, name, half)
    }

    /// `receiver.name` as a test on the getter, with the descriptor protocol left as the
    /// arm the test did not take
    #[expect(
        clippy::too_many_arguments,
        reason = "one call site, all of it the read"
    )]
    fn guarded_property_read(
        &mut self,
        receiver: Value,
        receiver_ty: &RType,
        class: &str,
        owner: String,
        symbol: String,
        name: &str,
        ret: RType,
    ) -> (Value, RType) {
        let dest = self.builder.temp(ret.clone());
        let hit = self.builder.new_block();
        let miss = self.builder.new_block();
        let join = self.builder.new_block();
        let stands = self.builder.temp(RType::BIT);
        self.builder.push(Op::AccessorStands {
            dest: stands,
            src: receiver.clone(),
            class: class.to_string(),
            name: name.to_string(),
        });
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(stands),
            then_block: hit,
            else_block: miss,
        });
        self.builder.switch_to(hit);
        self.licence_holds(&receiver, class, name, LicenceKind::Accessor);
        self.builder.push(Op::CallNative {
            dest: Some(dest),
            owner: Some(owner),
            callee: symbol,
            args: vec![receiver.clone()],
        });
        self.builder.terminate(Terminator::Goto(join));
        self.builder.switch_to(miss);
        // the protocol arm is where an override reached through a base-typed name
        // arrives, and it answers with an object. narrowing it to what the getter this
        // module compiled would have answered is the checked unbox every other call
        // result takes: the checker says the attribute is a `ret`, and a receiver that
        // makes that false is told so rather than read as one
        self.attribute_read(receiver, receiver_ty, name, dest, &ret);
        self.builder.terminate(Terminator::Goto(join));
        self.builder.switch_to(join);
        (Value::Register(dest), ret)
    }

    /// `receiver.name = value` as a test on the setter, with the descriptor protocol left
    /// as the arm the test did not take
    #[expect(
        clippy::too_many_arguments,
        reason = "one call site, all of it the write"
    )]
    fn guarded_property_write(
        &mut self,
        receiver: Value,
        receiver_ty: &RType,
        class: &str,
        owner: String,
        symbol: String,
        name: &str,
        value: Value,
        param: &RType,
    ) {
        let hit = self.builder.new_block();
        let miss = self.builder.new_block();
        let join = self.builder.new_block();
        let stands = self.builder.temp(RType::BIT);
        self.builder.push(Op::AccessorStands {
            dest: stands,
            src: receiver.clone(),
            class: class.to_string(),
            name: name.to_string(),
        });
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(stands),
            then_block: hit,
            else_block: miss,
        });
        self.builder.switch_to(hit);
        self.licence_holds(&receiver, class, name, LicenceKind::Accessor);
        let status = self.builder.temp(RType::BIT);
        self.builder.push(Op::CallNative {
            dest: Some(status),
            owner: Some(owner),
            callee: symbol,
            args: vec![receiver.clone(), value.clone()],
        });
        self.builder.terminate(Terminator::Goto(join));
        self.builder.switch_to(miss);
        self.attribute_write(receiver, receiver_ty, name, value, param);
        self.builder.terminate(Terminator::Goto(join));
        self.builder.switch_to(join);
    }

    /// the compiled body behind one half of `class`'s own `name`, with no question asked
    /// about what licenses reaching it
    fn property_half_body(
        &self,
        class: &str,
        name: &str,
        half: Half,
    ) -> Option<(String, String, Vec<RType>, RType)> {
        let halves = self
            .accessors
            .get(class)
            .and_then(|table| table.get(name))?;
        // how many arguments python hands the half besides the receiver, which is fixed
        // by the protocol rather than by what the body was written to take
        let (body, handed) = match half {
            Half::Get => (halves.getter.as_ref(), 0),
            Half::Set => (halves.setter.as_ref(), 1),
            Half::Delete => (None, 0),
        };
        let (symbol, signature) = body?;
        let params: Vec<RType> = signature
            .params
            .iter()
            .skip(1)
            .map(|(_, rtype)| rtype.clone())
            .collect();
        // a body taking anything else is left to the protocol, and this is not a nicety:
        // an accessor may carry a parameter with a default — `def value(self, given,
        // extra=2)` is a setter python calls with one argument, filling `extra` in on the
        // way — and the emitted body takes all of them. only the wrapper knows how to
        // bind the ones the caller did not pass, so a direct call naming fewer arguments
        // than the body has parameters would not even be the right call to write
        if params.len() != handed || signature.vararg || signature.kwarg || signature.kwonly > 0 {
            return None;
        }
        Some((
            class.to_string(),
            symbol.clone(),
            params,
            signature.ret.clone(),
        ))
    }

    /// read a place, emitting a field load where it is a field
    fn read_place(&mut self, place: &Place) -> Lowered<(Value, RType)> {
        match place {
            Place::Register(id) => {
                let ty = self.register_type(*id)?;
                Ok((Value::Register(*id), ty))
            }
            // resolved out of the namespace exactly as an undeclared name is, which is
            // what keeps a read after a write in the same frame seeing the write
            Place::Global { name } => {
                let dest = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::LoadGlobal {
                    dest,
                    name: name.clone(),
                });
                Ok((Value::Register(dest), RType::OBJECT))
            }
            Place::Field {
                receiver,
                class,
                name,
                ty,
            } => {
                let dest = self.builder.temp(ty.clone());
                self.builder.push(Op::GetField {
                    dest,
                    receiver: Value::Register(*receiver),
                    class: class.clone(),
                    field: name.clone(),
                });
                Ok((Value::Register(dest), ty.clone()))
            }
            Place::Cell {
                receiver,
                class,
                name,
                free,
                ty,
            } => {
                let dest = self.builder.temp(ty.clone());
                self.builder.push(Op::GetCell {
                    dest,
                    receiver: Value::Register(*receiver),
                    class: class.clone(),
                    field: name.clone(),
                    free: *free,
                });
                Ok((Value::Register(dest), ty.clone()))
            }
            Place::Chained { path, name, ty } => {
                let (path, name, ty) = (path.clone(), name.clone(), ty.clone());
                let outer = path.last().cloned().unwrap_or_default();
                let receiver = self.enclosing_environment(&path);
                let dest = self.builder.temp(ty.clone());
                // a cell up the chain is read with the test for unset, and so is any
                // `object` field there, which is sound either way — a field that is never
                // unset simply never fails it
                if ty == RType::OBJECT || self.field_is_cell(&outer, &name) {
                    self.builder.push(Op::GetCell {
                        dest,
                        receiver: Value::Register(receiver),
                        class: outer,
                        field: name,
                        // a chained read is always from a frame that closes over it
                        free: true,
                    });
                } else {
                    self.builder.push(Op::GetField {
                        dest,
                        receiver: Value::Register(receiver),
                        class: outer,
                        field: name,
                    });
                }
                Ok((Value::Register(dest), ty))
            }
        }
    }

    /// write `value` into a place, coercing to the place's representation
    fn write_place(&mut self, place: &Place, value: Value, ty: &RType) -> Lowered<()> {
        match place {
            Place::Register(id) => self.store(*id, value, ty),
            // the namespace holds objects, so an unboxed value is boxed on the way in
            Place::Global { name } => {
                let value = self.widen_to_object(value, ty);
                let status = self.builder.temp(RType::BIT);
                self.builder.push(Op::StoreGlobal {
                    dest: status,
                    name: name.clone(),
                    value,
                });
                Ok(())
            }
            Place::Field {
                receiver,
                class,
                name,
                ty: field_ty,
            } => {
                let value = self.coerce(value, ty, field_ty)?;
                self.builder.push(Op::SetField {
                    receiver: Value::Register(*receiver),
                    class: class.clone(),
                    field: name.clone(),
                    value,
                    moves: false,
                    present: false,
                });
                Ok(())
            }
            Place::Cell {
                receiver,
                class,
                name,
                ty: cell_ty,
                ..
            } => {
                let value = self.coerce(value, ty, cell_ty)?;
                self.builder.push(Op::SetField {
                    receiver: Value::Register(*receiver),
                    class: class.clone(),
                    field: name.clone(),
                    value,
                    moves: false,
                    present: false,
                });
                Ok(())
            }
            Place::Chained {
                path,
                name,
                ty: field_ty,
            } => {
                let (path, name, field_ty) = (path.clone(), name.clone(), field_ty.clone());
                let outer = path.last().cloned().unwrap_or_default();
                let value = self.coerce(value, ty, &field_ty)?;
                let receiver = self.enclosing_environment(&path);
                self.builder.push(Op::SetField {
                    receiver: Value::Register(receiver),
                    class: outer,
                    field: name,
                    value,
                    moves: false,
                    present: false,
                });
                Ok(())
            }
        }
    }

    /// bind `value` to one assignment target
    ///
    /// every target form arrives here — a name, an attribute, a subscript, a nested
    /// target list — so a chained assignment, a loop variable and an unpacking are
    /// one piece of code rather than three
    fn assign_to(&mut self, target: &Expr, value: Value, ty: &RType) -> Lowered<()> {
        match target {
            Expr::Name(name) => {
                let place = self.binding(name.id.as_str(), ty);
                self.write_place(&place, value, ty)
            }
            Expr::Attribute(_) | Expr::Subscript(_) => {
                let location = self.location(target)?;
                self.write_location(&location, value, ty)
            }
            Expr::Tuple(tuple) => self.unpack_into(&tuple.elts, value, ty),
            Expr::List(list) => self.unpack_into(&list.elts, value, ty),
            other => Err(Decline::new(format!(
                "{other:?} is not an assignment target the compiler lowers yet"
            ))),
        }
    }

    /// a target with its location parts already evaluated
    ///
    /// an augmented assignment reads and writes *one* location, so `xs[f()] += 1`
    /// has to call `f` once — which means the parts cannot be evaluated twice
    fn location(&mut self, target: &Expr) -> Lowered<Location> {
        match target {
            Expr::Attribute(attribute) => {
                let (receiver, receiver_ty) = self.expression(&attribute.value)?;
                Ok(Location::Attribute {
                    receiver,
                    receiver_ty,
                    name: self.attribute_name(&attribute.attr),
                })
            }
            Expr::Subscript(subscript) => {
                let (container, container_ty) = self.expression(&subscript.value)?;
                // an unboxed array is written at its own offset, with the same
                // bounds check a `list` index does
                if let RType::Array(element) = &container_ty {
                    let element = (**element).clone();
                    let index = self.array_index(&subscript.slice)?;
                    return Ok(Location::Element {
                        array: container,
                        index,
                        element,
                    });
                }
                let container = self.widen_to_object(container, &container_ty);
                let (index, index_ty) = self.expression(&subscript.slice)?;
                // an integer index is handed over as one — see the read side
                let index = match index_ty {
                    RType::INT => index,
                    _ => self.widen_to_object(index, &index_ty),
                };
                Ok(Location::Item { container, index })
            }
            Expr::Name(name) => match self.place(name.id.as_str()) {
                Some(place) => Ok(Location::Place(place)),
                None => Err(Decline::new(format!(
                    "`{}` is used before it is assigned",
                    name.id
                ))),
            },
            other => Err(Decline::new(format!(
                "{other:?} is not an assignment target the compiler lowers yet"
            ))),
        }
    }

    /// read whatever a location holds
    fn read_location(&mut self, location: &Location) -> Lowered<(Value, RType)> {
        match location {
            Location::Place(place) => self.read_place(place),
            Location::Attribute {
                receiver,
                receiver_ty,
                name,
            } => {
                if let RType::Instance { class, .. } = receiver_ty
                    && let Some((owner, held)) = self.field_home(class, name)
                {
                    return Ok(self.field_read(receiver.clone(), receiver_ty, class, owner, &held));
                }
                // a `@property` whose getter this module lowered is called outright. the
                // protocol would have arrived at this same body, by way of a lookup on
                // the type, a `property` object, and a call through its `fget` — and it
                // would have boxed the answer to get it back through, where the direct
                // call hands it over in the representation the body already has
                if let RType::Instance { class, .. } = receiver_ty
                    && let Some((owner, symbol, _, ret)) =
                        self.property_half(class, name, Half::Get)
                {
                    let class = class.clone();
                    self.licence_holds(receiver, &class, name, LicenceKind::Accessor);
                    let dest = self.builder.temp(ret.clone());
                    self.builder.push(Op::CallNative {
                        dest: Some(dest),
                        owner: Some(owner),
                        callee: symbol,
                        args: vec![receiver.clone()],
                    });
                    return Ok((Value::Register(dest), ret));
                }
                // the same call on a class another one extends, behind the test that
                // says the receiver is not one of those others and the pair still stands
                if let RType::Instance { class, .. } = receiver_ty
                    && let Some((owner, symbol, _, ret)) =
                        self.guarded_property_half(class, name, Half::Get)
                    && (ret == RType::OBJECT || self.narrowable_here(&ret))
                {
                    let class = class.clone();
                    return Ok(self.guarded_property_read(
                        receiver.clone(),
                        receiver_ty,
                        &class,
                        owner,
                        symbol,
                        name,
                        ret,
                    ));
                }
                let receiver = self.widen_to_object(receiver.clone(), receiver_ty);
                let dest = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::GetAttr {
                    dest,
                    receiver,
                    name: name.clone(),
                });
                Ok((Value::Register(dest), RType::OBJECT))
            }
            Location::Element {
                array,
                index,
                element,
            } => {
                let dest = self.builder.temp(element.clone());
                self.builder.push(Op::ArrayGet {
                    dest,
                    array: array.clone(),
                    index: index.clone(),
                });
                Ok((Value::Register(dest), element.clone()))
            }
            Location::Item { container, index } => {
                let dest = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::GetItem {
                    dest,
                    container: container.clone(),
                    index: index.clone(),
                });
                Ok((Value::Register(dest), RType::OBJECT))
            }
        }
    }

    /// write `value` into a location, coercing to whatever it holds
    fn write_location(&mut self, location: &Location, value: Value, ty: &RType) -> Lowered<()> {
        match location {
            Location::Place(place) => self.write_place(place, value, ty),
            Location::Attribute {
                receiver,
                receiver_ty,
                name,
            } => {
                if let RType::Instance { class, .. } = receiver_ty
                    && let Some((owner, held)) = self.field_home(class, name)
                {
                    return self.field_write(receiver, receiver_ty, class, owner, &held, value, ty);
                }
                // the setter half, called outright, for the reason the read above gives.
                // a property with no setter is deliberately not here: it falls through to
                // the protocol, where the `property` refuses the write the way python does
                if let RType::Instance { class, .. } = receiver_ty
                    && let Some((owner, symbol, params, ret)) =
                        self.property_half(class, name, Half::Set)
                    && let Some(param) = params.first()
                {
                    let value = self.coerce(value, ty, param)?;
                    let class = class.clone();
                    self.licence_holds(receiver, &class, name, LicenceKind::Accessor);
                    let dest = self.builder.temp(ret);
                    self.builder.push(Op::CallNative {
                        dest: Some(dest),
                        owner: Some(owner),
                        callee: symbol,
                        args: vec![receiver.clone(), value],
                    });
                    return Ok(());
                }
                // the setter of a class another one extends, behind the same test the
                // read takes
                if let RType::Instance { class, .. } = receiver_ty
                    && let Some((owner, symbol, params, _)) =
                        self.guarded_property_half(class, name, Half::Set)
                    && let Some(param) = params.first().cloned()
                {
                    let class = class.clone();
                    let value = self.coerce(value, ty, &param)?;
                    self.guarded_property_write(
                        receiver.clone(),
                        receiver_ty,
                        &class,
                        owner,
                        symbol,
                        name,
                        value,
                        &param,
                    );
                    return Ok(());
                }
                // the dynamic form is where a write goes when the compiler does not know
                // the receiver's layout. it is the wrong answer when it *does*: an
                // emitted instance is its layout and there is no `__dict__` behind it, so
                // `PyObject_SetAttr` for a name no field holds raises where the
                // interpreted class stored a value. the field passes are meant to have
                // seen every write, and this is the invariant that says so
                if let RType::Instance { class, exact } = receiver_ty
                    && self.layouts.contains_key(class)
                    && !self.holds_attribute(class, *exact, name)
                {
                    return Err(Decline::new(format!(
                        "`{name}` is written on a `{class}`, whose layout has nowhere to keep it"
                    )));
                }
                let receiver = self.widen_to_object(receiver.clone(), receiver_ty);
                let value = self.widen_to_object(value, ty);
                let status = self.builder.temp(RType::BIT);
                self.builder.push(Op::SetAttr {
                    dest: status,
                    receiver,
                    name: name.clone(),
                    value,
                });
                Ok(())
            }
            Location::Element {
                array,
                index,
                element,
            } => {
                let value = self.coerce(value, ty, element)?;
                let status = self.builder.temp(RType::BIT);
                self.builder.push(Op::ArraySet {
                    dest: status,
                    array: array.clone(),
                    index: index.clone(),
                    value,
                });
                Ok(())
            }
            Location::Item { container, index } => {
                let value = self.widen_to_object(value, ty);
                let status = self.builder.temp(RType::BIT);
                self.builder.push(Op::SetItem {
                    dest: status,
                    container: container.clone(),
                    index: index.clone(),
                    value,
                });
                Ok(())
            }
        }
    }

    /// `return a, b` from a body that hands its pair back in registers
    ///
    /// [`tuple_return_type`] has already proved every `return` here is a display of
    /// this arity. it is proved again rather than assumed, because the two walks
    /// disagreeing has to be a decline and not a struct filled from the wrong
    /// expressions
    fn return_tuple_display(&mut self, expr: &Expr, slots: &[RType]) -> Lowered<Value> {
        let Expr::Tuple(display) = expr else {
            return Err(Decline::new(
                "a tuple returned in registers has to be written as a display",
            ));
        };
        if display.elts.len() != slots.len() {
            return Err(Decline::new(
                "a tuple display of a different length from the return it fills",
            ));
        }
        let mut items = Vec::with_capacity(slots.len());
        for (element, slot) in display.elts.iter().zip(slots) {
            let (value, ty) = self.expression(element)?;
            items.push(self.coerce(value, &ty, slot)?);
        }
        let dest = self.builder.temp(RType::Tuple(slots.into()));
        self.builder.push(Op::TupleBuild {
            dest,
            items,
            moves: BTreeSet::new(),
        });
        Ok(Value::Register(dest))
    }

    /// bind `value` to a target *list*, the way `a, b = xs` does
    fn unpack_into(&mut self, targets: &[Expr], value: Value, ty: &RType) -> Lowered<()> {
        let mut starred = None;
        for (index, target) in targets.iter().enumerate() {
            if matches!(target, Expr::Starred(_)) {
                if starred.is_some() {
                    return Err(Decline::new(
                        "two starred targets in one assignment is a syntax error",
                    ));
                }
                starred = Some(index);
            }
        }
        // a value already held as a fixed-length tuple has the slots the targets want
        // right there — `whole, part = split(i)` never builds the object at all. a
        // star collects a *list*, which the runtime unpack is what builds, so it takes
        // the general path
        let (unpacked, slots) = match ty {
            RType::Tuple(slots) if slots.len() == targets.len() && starred.is_none() => {
                (value, slots.clone())
            }
            _ => {
                let src = self.widen_to_object(value, ty);
                let slots: Box<[RType]> = vec![RType::OBJECT; targets.len()].into();
                let unpacked = self.builder.temp(RType::Tuple(slots.clone()));
                self.builder.push(Op::Unpack {
                    dest: unpacked,
                    src,
                    starred,
                });
                (Value::Register(unpacked), slots)
            }
        };
        for (index, target) in targets.iter().enumerate() {
            let Some(slot) = slots.get(index) else {
                return Err(Decline::new("an unpack target with no slot to read"));
            };
            let item = self.builder.temp(slot.clone());
            self.builder.push(Op::TupleGet {
                dest: item,
                src: unpacked.clone(),
                index,
            });
            let target = match target {
                Expr::Starred(starred) => starred.value.as_ref(),
                other => other,
            };
            // a name narrows back to its own representation, with a check. anything
            // else stays whatever the slot holds
            let (value, ty) = match target {
                Expr::Name(_) => match self.peek_type(target) {
                    Ok(want) if want != *slot => {
                        (self.coerce(Value::Register(item), slot, &want)?, want)
                    }
                    _ => (Value::Register(item), slot.clone()),
                },
                _ => (Value::Register(item), slot.clone()),
            };
            self.assign_to(target, value, &ty)?;
        }
        Ok(())
    }

    /// an array index, as the fixed-width integer the buffer is addressed by
    fn array_index(&mut self, index: &Expr) -> Lowered<Value> {
        let (value, ty) = self.expression(index)?;
        self.coerce(value, &ty, &RType::INT)
    }

    /// as [`Self::binding`], for the target of a comprehension clause counting over
    /// `range`. a target that is a shared cell is not lowered there
    fn binding_register(&mut self, name: &str, ty: &RType) -> Lowered<RegisterId> {
        match self.binding(name, ty) {
            Place::Register(id) => Ok(id),
            _ => Err(Decline::new(format!(
                "`{name}` is a shared closure cell, which a counted comprehension cannot bind yet"
            ))),
        }
    }

    /// the place a name binds to, declaring a register on first assignment
    ///
    /// a name that already has a place keeps it — in particular a shared cell, which
    /// must not be shadowed by a fresh register or the two frames stop agreeing
    fn binding(&mut self, name: &str, ty: &RType) -> Place {
        // no guard on the representation: `write_place` coerces, and `coerce` both
        // widens and *narrows* (with a check), so it is the one place that decides
        // whether a write fits and says why when it does not
        if let Some(place) = self.place(name) {
            return place;
        }
        let id = self.builder.local(name.to_string(), ty.clone());
        self.locals.insert(name.to_string(), id);
        Place::Register(id)
    }

    /// write `value` into `dest`, widening to the destination's representation
    fn store(&mut self, dest: RegisterId, value: Value, ty: &RType) -> Lowered<()> {
        let declared = self.register_type(dest)?;
        let value = self.coerce(value, ty, &declared)?;
        self.builder.assign(dest, value);
        Ok(())
    }

    /// build an instance of a class this module emits, when `name` is one
    ///
    /// the interpreted path resolves the class through the module namespace, boxes
    /// every argument into a call, runs the whole `tp_new`/`tp_init` argument
    /// binding and unboxes the result back to an instance pointer. none of that
    /// says anything a direct allocation and a native `__init__` does not.
    ///
    /// a **decorated** class is the one this does not answer for. the decorator is
    /// applied to the namespace entry, and a construction is written against that name
    /// — so allocating the emitted layout skips the decorator entirely, and a decorator
    /// that returns another class had every construction in the module building the
    /// wrong object. that one has to go out through the namespace and find what is
    /// really there.
    ///
    /// a class writing its own `__new__` is the other. python runs that *before* the
    /// allocation and lets it answer with anything at all — an object it had already, an
    /// instance of some other class, one it filled in itself — and only where the answer
    /// is an instance of the class asked for does `__init__` run. allocating here would
    /// skip all of it: a cache would hand back a second object, and an `__init__` written
    /// to be unreachable would run
    ///
    /// only a plain positional call: a default or a keyword needs the binding the
    /// signature describes, and falling back to the interpreted path for those is
    /// correct — just slower
    fn construct(&mut self, name: &str, node: &ast::ExprCall) -> Lowered<Option<(Value, RType)>> {
        if !self.layouts.contains_key(name)
            || self.decorated.contains(name)
            || self.runs_a_written_new(name)
            || !node.arguments.keywords.is_empty()
        {
            return Ok(None);
        }
        let Some(signature) = self.signatures.get(&qualify(Some(name), "__init__")) else {
            return Ok(None);
        };
        // the receiver is not an argument, and every other parameter has to be
        // supplied for this to be the same binding
        let params: Vec<RType> = signature
            .params
            .iter()
            .skip(1)
            .map(|(_, rtype)| rtype.clone())
            .collect();
        if signature.vararg
            || signature.kwarg
            || signature.kwonly > 0
            || params.len() != node.arguments.args.len()
        {
            return Ok(None);
        }

        let returned = signature.ret.clone();
        let mut args = Vec::with_capacity(params.len() + 1);
        args.push(Value::Int(0));
        for (argument, param) in node.arguments.args.iter().zip(&params) {
            let (value, ty) = self.expression(argument)?;
            args.push(self.coerce(value, &ty, param)?);
        }

        let rtype = RType::Instance {
            class: name.to_string(),
            exact: false,
        };
        let instance = self.builder.temp(rtype.clone());
        // every field starts at its undefined value, which is what `tp_new` leaves
        // behind too — `__init__` is what fills them
        let fields = self.layouts.get(name).map_or(0, Vec::len);
        self.builder.push(Op::NewInstance {
            dest: instance,
            class: name.to_string(),
            fields: vec![None; fields],
        });
        args[0] = Value::Register(instance);
        // the result is `None`, but it is also where failure is reported: without a
        // destination there is nothing for the error check to test, and a
        // constructor that raised would return an instance with the exception still set
        let outcome = self.builder.temp(returned);
        self.builder.push(Op::CallNative {
            dest: Some(outcome),
            owner: Some(name.to_string()),
            callee: "__init__".to_string(),
            args,
        });
        Ok(Some((Value::Register(instance), rtype)))
    }

    /// whether a call to `name` has to go through python rather than straight to
    /// the native entry
    ///
    /// a deferring parameter is a `double` the *boundary* proves, one call at a
    /// time. an argument that is not already a float has to reach that boundary to
    /// be proved — or, when it cannot be, to be handed to the interpreted
    /// definition. calling the native entry directly would skip the test and unbox
    /// the argument, which raises where python does not
    fn defers_call(&self, name: &str, node: &ast::ExprCall) -> bool {
        let env = &self.model.program_environment();
        let Some(signature) = self.signatures.get(name) else {
            return false;
        };
        // a parameter whose default only the interpreted definition holds has to
        // reach it, and a direct call would have nothing to fill the gap with
        let omitted = signature.computed_defaults.iter().any(|index| {
            node.arguments.args.get(*index).is_none()
                && signature.params.get(*index).is_some_and(|(parameter, _)| {
                    !node.arguments.keywords.iter().any(|keyword| {
                        keyword
                            .arg
                            .as_ref()
                            .is_some_and(|arg| arg == parameter.as_str())
                    })
                })
        });
        omitted
            || signature.deferring.iter().any(|index| {
                let supplied = node.arguments.args.get(*index).or_else(|| {
                    let (parameter, _) = signature.params.get(*index)?;
                    node.arguments
                        .keywords
                        .iter()
                        .find(|keyword| {
                            keyword
                                .arg
                                .as_ref()
                                .is_some_and(|arg| arg == parameter.as_str())
                        })
                        .map(|keyword| &keyword.value)
                });
                supplied.is_none_or(|argument| {
                    argument
                        .inferred_type(self.model)
                        .and_then(|ty| map_type(self.db, env, ty).ok())
                        != Some(RType::FLOAT)
                })
            })
    }

    /// a bound of a counted `range` as `range` itself reads it: the exact `int` an `int`
    /// subclass stands for, so the loop counts in plain `int`s and never asks the
    /// subclass's own `__add__` or `__lt__`. an immediate is one already
    fn range_bound(&mut self, value: Value) -> Value {
        if !matches!(value, Value::Register(_)) {
            return value;
        }
        let dest = self.builder.temp(RType::INT);
        self.builder.push(Op::Unary {
            dest,
            op: UnaryOp::Index,
            operand: value,
        });
        Value::Register(dest)
    }

    /// convert `value` from `from` to `to`, or decline if there is no free
    /// conversion between the two representations
    fn coerce(&mut self, value: Value, from: &RType, to: &RType) -> Lowered<Value> {
        if from == to {
            return Ok(value);
        }
        // a comparison result is already a valid bool byte
        if matches!(from, RType::Primitive(Primitive::Bit))
            && matches!(to, RType::Primitive(Primitive::Bool))
        {
            return Ok(value);
        }
        // a machine integer is an `int` that has been proven to fit in a register, so
        // it widens to one — and to whatever an `int` widens to, by going through it
        if matches!(from, RType::Primitive(Primitive::Fixed(_))) {
            let boxed = self.builder.temp(RType::INT);
            self.builder.push(Op::Box {
                dest: boxed,
                src: value,
            });
            return self.coerce(Value::Register(boxed), &RType::INT, to);
        }
        // an unboxed array is a local's private buffer. handing one out means
        // building a real `list` from it, which is a *copy* — and a copy is a
        // different list, so a mutation through it would go unseen
        if matches!(from, RType::Array(_)) {
            return Err(Decline::new(
                "an unboxed list cannot leave the function that built it — it would \
                 have to be copied, and a copy is a different list",
            ));
        }
        if *to == RType::OBJECT {
            return Ok(self.widen_to_object(value, from));
        }
        // a subclass's struct begins with its base's, so a pointer to one *is* a
        // pointer to the other: an upcast costs nothing. the other direction goes
        // through the checked unbox below, which tests the type
        if let (
            RType::Instance {
                class: from_class, ..
            },
            RType::Instance {
                class: to_class, ..
            },
        ) = (from, to)
            && self.extends(from_class, to_class)
        {
            return Ok(value);
        }
        // the other direction is a *narrowing*, and a checked one — so it is sound
        // wherever it appears. it comes up because our lowering is coarser than the
        // checker's: `str * int` lands on `object` where ty says `str`
        if *from == RType::OBJECT && self.narrowable_here(to) {
            let dest = self.builder.temp(to.clone());
            self.builder.push(Op::Unbox {
                dest,
                src: value,
                to: to.clone(),
                proved: false,
                check: None,
            });
            return Ok(Value::Register(dest));
        }
        Err(Decline::new(format!(
            "a {from} cannot be stored in a {to} place"
        )))
    }

    /// whether this frame has a value for `name`: a register, or a capture
    ///
    /// the two are the same question for every purpose but *how* the value is read,
    /// and the lowering of a plain name already answers that
    fn binds(&self, name: &str) -> bool {
        self.place(name).is_some()
    }

    /// `await manager.__aexit__(...)`, whose answer decides suppression
    fn await_exit(
        &mut self,
        manager: Value,
        exit: &ContextExit,
        exception: Value,
        suppressed: RegisterId,
    ) -> Lowered<()> {
        let ContextExit::Bound(bound) = exit else {
            return Err(Decline::new(
                "an `async with` whose `__aexit__` was not bound as the block was entered",
            ));
        };
        let (bound, _) = self.read_place(bound)?;
        let awaitable = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::AsyncContext {
            dest: awaitable,
            manager,
            exit: Some(bound),
            exception: Some(exception),
        });
        let (answer, ty) = self.delegate_value(Value::Register(awaitable), true)?;
        let answer = self.widen_to_object(answer, &ty);
        let truth = self.truthy(answer, &RType::OBJECT);
        self.builder.assign(suppressed, truth);
        Ok(())
    }

    /// `yield from x` and `await x`, which are the same machine
    ///
    /// both drive an inner iterator: every value it yields is yielded on, and its
    /// return value is the expression's own. the only difference is how the iterator
    /// is obtained — `iter(x)` versus `x.__await__()` — because awaiting an ordinary
    /// iterable has to be an error rather than silently working
    /// `await f(...)` of a coroutine of ours that never suspends, which is the call
    ///
    /// the coroutine object such an await would build is one nothing else can reach: it
    /// is made by this very expression, awaited once, and dropped. the one `send` the
    /// await makes runs the body from its entry to its end, because there is no
    /// suspension in between — so the value the await produces is the value the body
    /// returns, and calling the body is the same program without the object.
    ///
    /// only the *syntactic* form. `c = f(i)` puts the coroutine in a name, and what a
    /// name can be made to do — handed to `asyncio`, awaited twice, closed, or never
    /// awaited at all so the `RuntimeWarning` fires — is a wider question than this one
    ///
    /// `None` where the shape does not qualify, and the ordinary delegation stands
    fn direct_await(&mut self, node: &ast::ExprAwait) -> Lowered<Option<(Value, RType)>> {
        let Expr::Call(call) = node.value.as_ref() else {
            return Ok(None);
        };
        let Expr::Name(callee) = call.func.as_ref() else {
            return Ok(None);
        };
        let name = callee.id.as_str();
        // a `*` or a `**` in the arguments means python binds them at runtime, against
        // the coroutine's own entry — which is a different signature from this one's
        if call.arguments.args.iter().any(Expr::is_starred_expr)
            || call.arguments.keywords.iter().any(|kw| kw.arg.is_none())
        {
            return Ok(None);
        }
        // the name has to still be the definition. a local, a parameter or a capture
        // holding a callable is a value and not this module's `def` at all, and a call
        // the boundary would have deferred to the interpreted twin has no twin here
        if !self.directs.contains(name)
            || self.binds(name)
            || self.decorated.contains(name)
            || self.defers_call(name, call)
        {
            return Ok(None);
        }
        let direct = generators::direct_name(name);
        self.native_call(call, &direct, Delivery::Awaited).map(Some)
    }

    fn delegate(&mut self, source: &Expr, awaitable: bool) -> Lowered<(Value, RType)> {
        let (value, ty) = self.expression(source)?;
        let boxed = self.widen_to_object(value, &ty);
        self.delegate_value(boxed, awaitable)
    }

    /// as [`Self::delegate`], for a value the caller already has — `async for`
    /// awaits what `__anext__` handed it, which was never an expression
    fn delegate_value(&mut self, boxed: Value, awaitable: bool) -> Lowered<(Value, RType)> {
        if self.generator.is_none() {
            return Err(Decline::new("a delegation outside a generator"));
        }
        let iterator = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::DelegateIter {
            dest: iterator,
            src: boxed,
            awaitable,
        });
        // the inner iterator has to survive every suspension the delegation makes
        let parked = self.park_iterator(iterator)?;

        let header = self.builder.new_block();
        let resumed = self.builder.new_block();
        let forward = self.builder.new_block();
        let returned = self.builder.new_block();
        let finished = self.builder.new_block();
        let unwind = self.builder.new_block();
        let result = self
            .builder
            .local(format!("$delegated{}", self.delegations), RType::OBJECT);
        let sending = self
            .builder
            .local(format!("$delegatesend{}", self.delegations), RType::OBJECT);
        self.delegations += 1;
        // the first trip sends `None`, as python's does: what `$sent` holds before the
        // delegation has suspended answered an earlier suspension of this frame, and an
        // iterator nothing has started yet refuses anything else
        let nothing = self.widen_to_object(Value::None, &RType::NONE);
        self.builder.assign(sending, nothing);
        self.builder.terminate(Terminator::Goto(header));
        // python drops the inner iterator the moment the delegation ends, whichever way it
        // ends, so one abandoned by an exception is finalized before any handler of this
        // frame runs rather than whenever the frame itself goes
        let enclosing = self.builder.set_error_target(Some(unwind));

        // each trip: read the inner iterator back, send in what is to be sent, and either
        // forward a value or take the result
        self.builder.switch_to(header);
        let (inner, _) = self.read_place(&parked)?;
        let outcome = self
            .builder
            .temp(RType::Tuple(Box::from([RType::OBJECT, RType::BIT])));
        self.builder.push(Op::DelegateStep {
            dest: outcome,
            inner,
            sent: Value::Register(sending),
        });
        let step = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::TupleGet {
            dest: step,
            src: Value::Register(outcome),
            index: 0,
        });
        let done = self.builder.temp(RType::BIT);
        self.builder.push(Op::TupleGet {
            dest: done,
            src: Value::Register(outcome),
            index: 1,
        });
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(done),
            then_block: returned,
            else_block: forward,
        });

        self.builder.switch_to(forward);
        self.suspend(
            Value::Register(step),
            Suspension::Awaited,
            Some(Delegated {
                result,
                finished,
                iterator: &parked,
            }),
        )?;
        self.builder.terminate(Terminator::Goto(resumed));

        // after every later suspension, whatever `send` handed the frame goes on in
        self.builder.switch_to(resumed);
        let sent = self.read_sent()?;
        self.builder.assign(sending, sent);
        self.builder.terminate(Terminator::Goto(header));

        self.builder.switch_to(returned);
        self.builder.assign(result, Value::Register(step));
        self.builder.terminate(Terminator::Goto(finished));
        self.builder.set_error_target(enclosing);

        self.builder.switch_to(unwind);
        let pending = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::FetchException { dest: pending });
        self.clear_parked(&parked);
        self.builder.push(Op::Reraise {
            value: Value::Register(pending),
        });
        self.builder.terminate(Terminator::Unreachable);

        self.builder.switch_to(finished);
        self.clear_parked(&parked);
        Ok((Value::Register(result), RType::OBJECT))
    }

    /// let go of a generator's parked loop iterator on every way out of the loop body
    ///
    /// python holds a loop's iterator on the frame's stack and drops it the moment the loop
    /// is left, so an inner generator's `finally` runs before whatever follows a `break`, a
    /// `return` or an exception's handler. an exception leaving the loop goes through a
    /// block that lets go and raises on, and `return` meets the cleanup this pushes. the
    /// two exits into the code after the loop let go where they land. a register-held
    /// iterator needs none of it: it is released at its last use
    ///
    /// hands back the error target to restore and the unwinding block, which
    /// [`Self::end_iterator_release`] takes once the body is lowered
    fn release_iterator_on_exit(&mut self, parked: &Place) -> Option<(Option<BlockId>, BlockId)> {
        if !matches!(parked, Place::Field { .. }) {
            return None;
        }
        let unwind = self.builder.new_block();
        let enclosing = self.builder.set_error_target(Some(unwind));
        self.cleanups.push(Cleanup::Iterator(parked.clone()));
        Some((enclosing, unwind))
    }

    /// close what [`Self::release_iterator_on_exit`] opened
    fn end_iterator_release(
        &mut self,
        released: Option<(Option<BlockId>, BlockId)>,
        parked: &Place,
    ) {
        let Some((enclosing, unwind)) = released else {
            return;
        };
        self.cleanups.pop();
        self.builder.set_error_target(enclosing);
        let current = self.builder.current_block();
        self.builder.switch_to(unwind);
        let pending = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::FetchException { dest: pending });
        self.clear_parked(parked);
        self.builder.push(Op::Reraise {
            value: Value::Register(pending),
        });
        self.builder.terminate(Terminator::Unreachable);
        self.builder.switch_to(current);
    }

    /// let go of what a parked field holds, by writing `None` over it
    fn clear_parked(&mut self, parked: &Place) {
        if let Place::Field {
            receiver,
            class,
            name,
            ..
        } = parked
        {
            let cleared = self.widen_to_object(Value::None, &RType::NONE);
            self.builder.push(Op::SetField {
                receiver: Value::Register(*receiver),
                class: class.clone(),
                field: name.clone(),
                value: cleared,
                moves: false,
                present: false,
            });
        }
    }

    /// what `send` last passed in
    fn read_sent(&mut self) -> Lowered<Value> {
        let Some(generator) = &self.generator else {
            return Err(Decline::new("`$sent` outside a generator"));
        };
        let class = generator.class.clone();
        let dest = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::GetField {
            dest,
            receiver: Value::Register(RegisterId(0)),
            class,
            field: generators::SENT_FIELD.to_string(),
        });
        Ok(Value::Register(dest))
    }

    /// suspend with `value`, and continue in a fresh resumption block
    ///
    /// `delegated` is the delegation a `yield from` or an `await` suspends inside, which
    /// changes what an exception thrown in at the suspension means — see
    /// [`Delegated`]
    fn suspend(
        &mut self,
        value: Value,
        kind: Suspension,
        delegated: Option<Delegated<'_>>,
    ) -> Lowered<()> {
        let Some(generator) = &self.generator else {
            return Err(Decline::new("a suspension outside a generator"));
        };
        let class = generator.class.clone();
        if generator.records_kinds {
            self.builder.push(Op::SetField {
                receiver: Value::Register(RegisterId(0)),
                class: class.clone(),
                field: generators::KIND_FIELD.to_string(),
                value: Value::Int(kind as i64),
                moves: false,
                present: false,
            });
        }
        let state = i64::try_from(generator.resumptions.len()).unwrap_or(i64::MAX - 1) + 1;
        self.builder.push(Op::SetField {
            receiver: Value::Register(RegisterId(0)),
            class: class.clone(),
            field: generators::STATE_FIELD.to_string(),
            value: Value::Fixed(state),
            moves: false,
            present: false,
        });
        // python hands a suspended frame's handled exception back to its caller and
        // takes it again on resumption, so each side sees only its own. the frame may
        // be resumed from somewhere else entirely, which is why what each block
        // displaced is asked again rather than remembered
        let handled: Vec<(RegisterId, RegisterId)> = self
            .cleanups
            .iter()
            .enumerate()
            .filter(|(at, _)| !self.unwound.iter().any(|run| run.contains(at)))
            .filter_map(|(_, cleanup)| match cleanup {
                Cleanup::Handled {
                    previous,
                    exception,
                } => Some((*previous, *exception)),
                _ => None,
            })
            .collect();
        if let Some((outermost, _)) = handled.first() {
            self.builder.push(Op::PopHandled {
                value: Value::Register(*outermost),
            });
        }
        let suspend_at = self.builder.current_block();
        self.builder.terminate(Terminator::Return(value));
        let resume_at = self.builder.new_block();
        self.builder.switch_to(resume_at);
        // before the `throw` below is raised, so an exception thrown in at the
        // suspension chains onto the frame's own. in a block with no error edge: a
        // handler is entered from before its block's first write, and it reads what
        // these write
        if !handled.is_empty() {
            let outer = self.builder.set_error_target(None);
            for (previous, exception) in handled {
                self.builder.push(Op::PushHandled {
                    dest: previous,
                    value: Value::Register(exception),
                });
            }
            let resumed = self.builder.new_block();
            self.builder.terminate(Terminator::Goto(resumed));
            self.builder.set_error_target(outer);
            self.builder.switch_to(resumed);
        }
        if let Some(generator) = &mut self.generator {
            generator.resumptions.push(generators::Resumption {
                state,
                suspend: suspend_at,
                resume: resume_at,
                raising: None,
            });
            if let Some(Place::Field { name, .. }) = delegated.as_ref().map(|d| d.iterator) {
                generator.delegations.push(by_ir::function::Delegation {
                    state,
                    field: name.clone(),
                });
            }
        }

        // `throw` and `close` resume *by raising*, and the raise has to happen here —
        // at the suspension — so a `yield` inside `try` enters its own handler
        let thrown = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::GetField {
            dest: thrown,
            receiver: Value::Register(RegisterId(0)),
            class: class.clone(),
            field: generators::THROWN_FIELD.to_string(),
        });
        let quiet = self.builder.temp(RType::BIT);
        self.builder.push(Op::IsNull {
            dest: quiet,
            src: Value::Register(thrown),
        });
        let settled = self.builder.new_block();
        let raising = self.builder.new_block();
        let continuing = self.builder.new_block();
        if delegated.is_none()
            && let Some(point) = self
                .generator
                .as_mut()
                .and_then(|generator| generator.resumptions.last_mut())
        {
            point.raising = Some(raising);
        }
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(quiet),
            then_block: continuing,
            else_block: settled,
        });

        // the field starts null and is *emptied* by writing `None` into it, because no
        // operation stores a null — so both spell nothing thrown, and a resumption
        // after a handled `throw` reads the second rather than the first
        self.builder.switch_to(settled);
        let cleared = self.widen_to_object(Value::None, &RType::NONE);
        let handled = self.builder.temp(RType::BIT);
        self.builder.push(Op::Identity {
            dest: handled,
            lhs: Value::Register(thrown),
            rhs: cleared.clone(),
            negated: false,
        });
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(handled),
            then_block: continuing,
            else_block: raising,
        });

        self.builder.switch_to(raising);
        // cleared first: the handler may `yield` again, and a stale exception would
        // raise a second time
        self.builder.push(Op::SetField {
            receiver: Value::Register(RegisterId(0)),
            class,
            field: generators::THROWN_FIELD.to_string(),
            value: cleared,
            moves: false,
            present: false,
        });
        if let Some(Delegated {
            result, finished, ..
        }) = delegated
        {
            let value = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::StopIterationValue {
                dest: value,
                src: Value::Register(thrown),
            });
            let other = self.builder.temp(RType::BIT);
            self.builder.push(Op::IsNull {
                dest: other,
                src: Value::Register(value),
            });
            let ended = self.builder.new_block();
            let raised = self.builder.new_block();
            self.builder.terminate(Terminator::Branch {
                cond: Value::Register(other),
                then_block: raised,
                else_block: ended,
            });
            self.builder.switch_to(ended);
            self.builder.assign(result, Value::Register(value));
            self.builder.terminate(Terminator::Goto(finished));
            self.builder.switch_to(raised);
        }
        // the block's error target is the enclosing handler, which is exactly where a
        // `throw` at a suspension has to land. it is *raised* rather than put back:
        // python chains an exception thrown into a frame onto what that frame is
        // handling
        self.builder.push(Op::RaiseObject {
            exception: Value::Register(thrown),
            cause: None,
        });
        self.builder.terminate(Terminator::Unreachable);

        self.builder.switch_to(continuing);
        Ok(())
    }

    /// move a loop iterator into a state field, in a generator
    ///
    /// returns the place to read it from on each trip round the loop — a register
    /// outside a generator, a field inside one
    fn park_iterator(&mut self, iterator: RegisterId) -> Lowered<Place> {
        let Some(generator) = &self.generator else {
            return Ok(Place::Register(iterator));
        };
        let class = generator.class.clone();
        let index = generator.iterators;
        let field = generators::iterator_field(index);
        if !self
            .layouts
            .get(&class)
            .is_some_and(|fields| fields.iter().any(|held| held.name == field))
        {
            return Err(Decline::new(
                "a generator has more `for` loops than reserved iterator fields",
            ));
        }
        if let Some(generator) = &mut self.generator {
            generator.iterators = index + 1;
        }
        self.builder.push(Op::SetField {
            receiver: Value::Register(RegisterId(0)),
            class: class.clone(),
            field: field.clone(),
            value: Value::Register(iterator),
            moves: false,
            present: false,
        });
        Ok(Place::Field {
            receiver: RegisterId(0),
            class,
            name: field,
            ty: RType::OBJECT,
        })
    }

    /// suspend: record where to resume, store the state, and return the value
    ///
    /// the expression's own value is what `send` passed in, read back out of the
    /// state object — which is why `$sent` is a field rather than an argument
    fn yield_expression(&mut self, value: Option<&Expr>) -> Lowered<(Value, RType)> {
        let value = match value {
            // a bare `yield` yields `None` — the *object*, like any other yielded value.
            // the unboxed one is a byte, and what the surface hands a caller back is a
            // `PyObject *`
            None => self.widen_to_object(Value::None, &RType::NONE),
            Some(expr) => {
                let (value, ty) = self.expression(expr)?;
                self.widen_to_object(value, &ty)
            }
        };
        self.suspend(value, Suspension::Yielded, None)?;
        // the expression's own value is what `send` passed in, or `None` for plain
        // iteration
        let sent = self.read_sent()?;
        Ok((sent, RType::OBJECT))
    }

    /// a generator expression: the generator its function makes, handed the iterator of
    /// its first clause's iterable, which is evaluated here
    ///
    /// nothing else runs until the generator is asked for a value — not the element, not
    /// a condition, not a later clause's iterable — and the generator runs only as far as
    /// it is asked. building the values at once instead is a different program wherever
    /// the consumer stops early, as `any` does, or wherever the generator is kept and
    /// resumed later
    fn generator_expression(&mut self, node: &ast::ExprGenerator) -> Lowered<(Value, RType)> {
        if !closures::lowers_as_a_generator(node) {
            return Err(Decline::new(
                "an asynchronous generator expression is not lowered yet",
            ));
        }
        let Some(environment) = &self.environment else {
            return Err(Decline::new(
                "a generator expression is not lowered where the frame has no environment \
                 to make its generator over",
            ));
        };
        let Some(method) = environment.lambdas.get(&span(node.range)).cloned() else {
            return Err(Decline::new(
                "a generator expression with no generated function",
            ));
        };
        let (class, register) = (environment.class.clone(), environment.register);
        let Some(first) = node.generators.first() else {
            return Err(Decline::new("a generator expression with no clause"));
        };
        let (iterable, iterable_ty) = self.expression(&first.iter)?;
        let iterable = self.widen_to_object(iterable, &iterable_ty);
        let iterator = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::GetIter {
            dest: iterator,
            src: iterable,
            cursor: None,
        });
        // the iterable may make a closure of its own, over an environment of its own
        self.refresh_environment(&method)?;
        let dest = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::CallNative {
            dest: Some(dest),
            owner: Some(class),
            callee: method,
            args: vec![Value::Register(register), Value::Register(iterator)],
        });
        Ok((Value::Register(dest), RType::OBJECT))
    }

    /// a lambda: the closure over this frame's environment, by the generated name
    fn lambda(&mut self, node: &ast::ExprLambda) -> Lowered<(Value, RType)> {
        let Some(environment) = &self.environment else {
            return Err(Decline::new("a lambda is not lowered yet"));
        };
        let Some(method) = environment.lambdas.get(&span(node.range)).cloned() else {
            return Err(Decline::new("a lambda with no generated method"));
        };
        let class = environment.class.clone();
        let register = environment.register;
        let defaults = match &node.parameters {
            Some(parameters) => self.computed_defaults(parameters)?,
            None => Vec::new(),
        };
        self.refresh_environment(&method)?;
        self.store_computed_defaults(&method, defaults);
        let dest = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::MakeClosure {
            dest,
            class,
            method,
            env: Value::Register(register),
        });
        Ok((Value::Register(dest), RType::OBJECT))
    }

    /// evaluate the defaults the closure being made here will keep on its environment
    ///
    /// python evaluates a default once, where the `def` runs, and hands that one object
    /// to every call that omits the parameter — which is where the mutable-default
    /// behaviour comes from. so this runs where the `def` stands, and what it answers is
    /// parked in the environment the closure is then made over.
    ///
    /// which means the environment has to be the one *this* `def` makes. a frame
    /// allocates its environment once, so a `def` reached twice would overwrite the
    /// object the first closure was given and the two would share — python gives each
    /// its own. an environment re-allocated at each closure is the one exception, and
    /// is exactly what a captured loop binding already asks for
    fn computed_defaults(&mut self, parameters: &ast::Parameters) -> Lowered<Vec<(String, Value)>> {
        let computed: Vec<&ast::ParameterWithDefault> = named_parameters(parameters)
            .filter(|parameter| {
                parameter
                    .default
                    .as_ref()
                    .is_some_and(|expr| literal_value(expr).is_none())
            })
            .collect();
        if computed.is_empty() {
            return Ok(Vec::new());
        }
        // basedpython has no mutable-default gotcha: such a default is re-evaluated at
        // each call, in the callee's own scope, so there is nothing to snapshot here.
        // the nested function's own lowering says the same and declines
        if !self.language.defaults_evaluated_at_the_def() {
            return Err(Decline::new(
                "a parameter default that is not an immediate is re-evaluated at each \
                 call here, which a nested function has no twin to do for it",
            ));
        }
        let Some(environment) = &self.environment else {
            return Err(Decline::new("a nested function is not lowered yet"));
        };
        if !self.loops.is_empty() && environment.per_closure.is_none() {
            return Err(Decline::new(
                "a `def` in a loop whose default is not an immediate would hand every \
                 closure the one object, where python gives each its own",
            ));
        }
        let mut values = Vec::with_capacity(computed.len());
        for parameter in computed {
            let Some(expr) = &parameter.default else {
                continue;
            };
            let (value, ty) = self.expression(expr)?;
            let value = self.widen_to_object(value, &ty);
            // a later default may rebind the local this one was read from
            let held = self.builder.temp(RType::OBJECT);
            self.builder.assign(held, value);
            values.push((parameter.parameter.name.to_string(), Value::Register(held)));
        }
        Ok(values)
    }

    /// park what [`Self::computed_defaults`] evaluated in the environment the closure is
    /// made over
    ///
    /// apart from evaluating them, because a default may make a closure of its own, and an
    /// environment allocated at each closure is this one's only once that has been done
    fn store_computed_defaults(&mut self, method: &str, defaults: Vec<(String, Value)>) {
        let Some(environment) = &self.environment else {
            return;
        };
        let (class, register) = (environment.class.clone(), environment.register);
        for (parameter, value) in defaults {
            self.builder.push(Op::SetField {
                receiver: Value::Register(register),
                class: class.clone(),
                field: by_ir::function::receiver_default_field(method, &parameter),
                value,
                moves: false,
                present: false,
            });
        }
    }

    /// bind a nested function's name to a closure over this frame's environment
    fn nested_def(&mut self, node: &ast::StmtFunctionDef) -> Lowered<()> {
        let Some(environment) = &self.environment else {
            return Err(Decline::new("a nested function is not lowered yet"));
        };
        let class = environment.class.clone();
        let register = environment.register;
        // python evaluates each decorator where the `def` stands, in this frame and from the
        // top down, before the defaults, and applies them to the function it then makes, the
        // innermost first. `@functools.wraps(func)` reads `func` out of this frame's own
        // registers, at the moment the closure is made
        let mut decorators = Vec::with_capacity(node.decorator_list.len());
        for decorator in &node.decorator_list {
            decorators.push(self.callable(&decorator.expression)?);
        }
        let defaults = self.computed_defaults(&node.parameters)?;
        self.refresh_environment(node.name.as_str())?;
        self.store_computed_defaults(node.name.as_str(), defaults);

        // a `def` binds its name like any other statement, so it goes wherever the name
        // lives. that is a register in the ordinary case and a *shared cell* whenever
        // some nested function reads the name — which is what a recursive nested
        // function, or a pair of them that call each other, makes of it. binding those
        // to a register of their own would leave the closure reading a cell the frame
        // never wrote
        let place = self.binding(node.name.as_str(), &RType::OBJECT);
        let closure = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::MakeClosure {
            dest: closure,
            class,
            method: node.name.to_string(),
            env: Value::Register(register),
        });
        let mut made = Value::Register(closure);
        for callee in decorators.into_iter().rev() {
            let wrapped = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::CallValue {
                dest: wrapped,
                callee,
                args: vec![made],
            });
            made = Value::Register(wrapped);
        }
        self.write_place(&place, made, &RType::OBJECT)?;
        // `ready` means the name holds the closure *this frame made*, which is what
        // licenses calling it at its native entry. a decorator makes that false: the
        // name holds whatever the decorator returned, and the entry point would skip
        // it. so does any later binding of the name, which `settled` is what rules out
        //
        // and so does an environment allocated at each closure, once the frame makes
        // another: the register then holds that one's
        if node.decorator_list.is_empty()
            && let Some(environment) = &mut self.environment
            && environment.settled.contains(node.name.as_str())
            && environment
                .per_closure
                .as_ref()
                .is_none_or(|made| made.seeds.len() == 1)
        {
            environment.ready.insert(node.name.to_string());
        }
        Ok(())
    }

    /// allocate a fresh environment for the closure `method` being made here
    ///
    /// a frame whose environment holds a loop binding re-allocates it at each
    /// closure, seeded from the values as they stand *there* — which is what gives
    /// each iteration its own binding. an environment with cells is allocated once
    /// per frame instead, because a cell exists to be shared
    fn refresh_environment(&mut self, method: &str) -> Lowered<()> {
        let Some(environment) = &self.environment else {
            return Ok(());
        };
        let Some(PerClosure { fields, seeds }) = environment.per_closure.clone() else {
            return Ok(());
        };
        let seeds = seeds.get(method).cloned().unwrap_or_default();
        let (class, register) = (environment.class.clone(), environment.register);
        let outer = environment.outer.unwrap_or(RegisterId(0));
        let mut values = Vec::with_capacity(fields.len());
        for name in &fields {
            if name == closures::OUTER_FIELD {
                values.push(Some(Value::Register(outer)));
                continue;
            }
            values.push(match self.place(name).filter(|_| seeds.contains(name)) {
                Some(place) => Some(self.read_place(&place)?.0),
                None => None,
            });
        }
        self.builder.push(Op::NewInstance {
            dest: register,
            class,
            fields: values,
        });
        Ok(())
    }

    /// whether constructing `class` runs a written `__new__`
    ///
    /// inherited as much as written: a subclass with no `__new__` of its own still
    /// constructs through its base's, and python hands that one the subclass
    fn runs_a_written_new(&self, class: &str) -> bool {
        let mut current = Some(class.to_string());
        // bounded by the base count, because a chain that visits a class twice is a
        // cycle — which would otherwise spin here rather than settle
        for _ in 0..=self.bases.len() {
            let Some(name) = current else { return false };
            if self.constructs.contains(&name) {
                return true;
            }
            current = self.bases.get(&name).cloned();
        }
        false
    }

    /// whether `class` is `base`, or reaches it through its bases
    fn extends(&self, class: &str, base: &str) -> bool {
        let mut current = Some(class.to_string());
        while let Some(name) = current {
            if name == base {
                return true;
            }
            current = self.bases.get(&name).cloned();
        }
        false
    }

    /// whether an instance of `class` has somewhere of its own to hold a value that
    /// shadows a method name
    ///
    /// python gives an instance a `__dict__` unless every class contributing to its
    /// layout declared `__slots__`, and an emitted class follows it. only a class with
    /// no base at all is asked here — one standing on another is a mutable heap type and
    /// never reaches the direct call — so the class's own declaration is the whole of
    /// the chain. `instance_dict` in the C emitter is what actually decides, and asks the
    /// question again for a class this cannot see
    fn keeps_instance_dict(&self, class: &str) -> bool {
        !self.slotted.contains(class)
    }

    /// whether an `object` may be narrowed to `rtype` in this module
    ///
    /// a native class is narrowable exactly when its layout was emitted here: the
    /// narrowing is a `PyObject_TypeCheck` and a pointer cast, so a class with no
    /// struct has nothing to cast to
    fn narrowable_here(&self, rtype: &RType) -> bool {
        match rtype {
            RType::Instance { class, .. } => self.layouts.contains_key(class),
            other => narrowable(other),
        }
    }

    /// widen `value` to `object`, emitting a `Box` unless it is one already
    fn widen_to_object(&mut self, value: Value, ty: &RType) -> Value {
        // what the register was *declared* as wins over what the caller believes it
        // holds. the two disagree wherever a narrower static type was inferred for a
        // value the lowering had already widened, and boxing something already boxed is
        // ill-formed — the verifier says so, and the function declines for it
        let held = match &value {
            Value::Register(id) => self.builder.register_type(*id).cloned(),
            other => other.immediate_type(),
        };
        if *ty == RType::OBJECT || held.as_ref() == Some(&RType::OBJECT) {
            return value;
        }
        // a fixed-length tuple held in registers becomes a real one by building it from
        // its slots, which is a *fresh* object — exactly what the display it came from
        // would have built. so this is only reached where the lowering has already
        // proved the value has no identity of its own to lose
        if let RType::Tuple(slots) = held.as_ref().unwrap_or(ty).clone() {
            let mut items = Vec::with_capacity(slots.len());
            for (index, slot) in slots.iter().enumerate() {
                let item = self.builder.temp(slot.clone());
                self.builder.push(Op::TupleGet {
                    dest: item,
                    src: value.clone(),
                    index,
                });
                items.push(self.widen_to_object(Value::Register(item), slot));
            }
            let dest = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::BuildTuple {
                dest,
                items,
                moves: BTreeSet::new(),
            });
            return Value::Register(dest);
        }
        // a machine integer's *object* representation is the tagged `int`, which is one
        // widening further on. going straight to `object` would declare a register the
        // box does not fill
        if matches!(
            held.as_ref().unwrap_or(ty),
            RType::Primitive(Primitive::Fixed(_))
        ) {
            let tagged = self.builder.temp(RType::INT);
            self.builder.push(Op::Box {
                dest: tagged,
                src: value,
            });
            return self.widen_to_object(Value::Register(tagged), &RType::INT);
        }
        let dest = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::Box { dest, src: value });
        Value::Register(dest)
    }

    fn register_type(&self, id: RegisterId) -> Lowered<RType> {
        self.builder
            .register_type(id)
            .cloned()
            .ok_or_else(|| Decline::new("a register was used before it was declared"))
    }

    /// a value usable as a branch condition. only a `bit` is accepted directly;
    /// a `bool` converts, and anything else would need python truthiness, which
    /// is not lowered yet
    /// a value usable as a branch condition
    ///
    /// every representation has a truthiness: a comparison against zero for the
    /// unboxed numbers, and python's `__bool__` protocol for anything boxed
    fn truthy(&mut self, value: Value, ty: &RType) -> Value {
        match ty {
            RType::Primitive(Primitive::Bit) => value,
            RType::Primitive(Primitive::Bool) => {
                // a bool is already 0 or 1, so `not not x` is the whole conversion
                let flipped = self.builder.temp(RType::BIT);
                let dest = self.builder.temp(RType::BIT);
                self.builder.push(Op::Unary {
                    dest: flipped,
                    op: UnaryOp::Not,
                    operand: value,
                });
                self.builder.push(Op::Unary {
                    dest,
                    op: UnaryOp::Not,
                    operand: Value::Register(flipped),
                });
                Value::Register(dest)
            }
            // not `x != 0`: an `int` subclass answers truthiness with its own `__bool__`
            RType::Primitive(Primitive::Int) => {
                let dest = self.builder.temp(RType::BIT);
                self.builder.push(Op::Truthy { dest, src: value });
                Value::Register(dest)
            }
            RType::Primitive(Primitive::Float) => {
                let dest = self.builder.temp(RType::BIT);
                self.builder.push(Op::FloatCompare {
                    dest,
                    op: CmpOp::Ne,
                    lhs: value,
                    rhs: Value::Float(0.0),
                });
                Value::Register(dest)
            }
            // `None` is always falsy, and nothing else is statically decidable
            RType::Primitive(Primitive::None) => Value::Bit(false),
            other => {
                // anything else goes through python's truthiness protocol
                let boxed = self.widen_to_object(value, other);
                let dest = self.builder.temp(RType::BIT);
                self.builder.push(Op::Truthy { dest, src: boxed });
                Value::Register(dest)
            }
        }
    }

    /// the representation an expression will produce, without lowering it
    fn peek_type(&self, expr: &Expr) -> Lowered<RType> {
        let env = &self.model.program_environment();
        let ty = expr
            .inferred_type(self.model)
            .ok_or_else(|| Decline::new("an expression has no inferred type"))?;
        map_type_with(self.db, env, ty, self.layouts)
    }

    /// the representation lowering `expr` as a value answers in
    ///
    /// the checker's type, except for a comparison: that answers with the object its
    /// method returned wherever the operands could have a method of their own, whatever
    /// the checker was told the method returns
    fn representation_of(&self, expr: &Expr) -> Lowered<RType> {
        if let Expr::Compare(node) = expr {
            let mut left = self.peek_type(node.first_operand())?;
            let mut every_bool = true;
            for (op, right) in node.ops.iter().zip(node.comparators()) {
                let right = self.peek_type(right)?;
                every_bool &= Self::compares_to_a_bool(*op, &left, &right);
                left = right;
            }
            if !every_bool {
                return Ok(RType::OBJECT);
            }
        }
        self.peek_type(expr)
    }

    /// the representation that holds every one of `exprs`
    fn unified_type(&self, exprs: &[&Expr]) -> Lowered<RType> {
        let mut found: Option<RType> = None;
        for expr in exprs {
            let ty = self.representation_of(expr)?;
            found = Some(match found {
                Some(existing) if existing != ty => RType::OBJECT,
                _ => ty,
            });
        }
        found.ok_or_else(|| Decline::new("an empty operand list"))
    }

    /// `a and b`, `a or b` — n-ary and short-circuiting, and the result is one of
    /// the operands rather than a bool
    fn bool_op(&mut self, node: &ast::ExprBoolOp) -> Lowered<(Value, RType)> {
        let operands: Vec<&Expr> = node.values.iter().collect();
        let result_ty = self.unified_type(&operands)?;
        let result = self.builder.temp(result_ty.clone());

        let (first, ty) = self.expression(operands[0])?;
        self.store(result, first, &ty)?;

        let join = self.builder.new_block();
        for operand in &operands[1..] {
            let cond = self.truthy(Value::Register(result), &result_ty);
            let next = self.builder.new_block();
            let (then_block, else_block) = match node.op {
                // `and` continues while the accumulated value is truthy
                ast::BoolOp::And => (next, join),
                ast::BoolOp::Or => (join, next),
            };
            self.builder.terminate(Terminator::Branch {
                cond,
                then_block,
                else_block,
            });
            self.builder.switch_to(next);
            let (value, ty) = self.expression(operand)?;
            self.store(result, value, &ty)?;
        }
        self.builder.terminate(Terminator::Goto(join));
        self.builder.switch_to(join);
        Ok((Value::Register(result), result_ty))
    }

    /// `a if c else b`
    fn conditional(&mut self, node: &ast::ExprIf) -> Lowered<(Value, RType)> {
        let result_ty = self.unified_type(&[&node.body, &node.orelse])?;
        let result = self.builder.temp(result_ty.clone());

        let cond = self.condition(&node.test)?;
        let then_block = self.builder.new_block();
        let else_block = self.builder.new_block();
        let join = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond,
            then_block,
            else_block,
        });

        for (block, arm) in [(then_block, &node.body), (else_block, &node.orelse)] {
            self.builder.switch_to(block);
            let (value, ty) = self.expression(arm)?;
            self.store(result, value, &ty)?;
            self.builder.terminate(Terminator::Goto(join));
        }

        self.builder.switch_to(join);
        Ok((Value::Register(result), result_ty))
    }

    /// lower an expression, returning its operand and representation
    /// lower `expr`, marking what it lowers to with the line it was written on
    ///
    /// the line is put back afterwards, so what the enclosing expression goes on to do
    /// with the value is marked with the enclosing expression's own line — python names
    /// the line of the instruction that raised, and a call spread over several lines
    /// raises on the line the call starts on, not the line its last argument was on
    fn expression(&mut self, expr: &Expr) -> Lowered<(Value, RType)> {
        let enclosing = self.locate(expr.range());
        let sites = self.soundness;
        let lowered = self.expression_here(expr).and_then(|(value, ty)| {
            // the interpreted build checks this value where it is produced, before
            // anything evaluated after it runs
            let noted = self.rewrites.values();
            if let Some(plan) = sites.value(expr)
                && !noted.leaves_out(expr.range())
            {
                self.make_sound_check(&value, &ty, plan)?;
            }
            if let Some(classes) = noted.made_at(expr.range()) {
                let target = self.solved_classes(classes)?;
                self.check_sound(&value, &ty, target);
            }
            Ok((value, ty))
        });
        self.builder.relocate(enclosing);
        lowered
    }

    /// the class test a soundness check makes, or `None` where the representation `ty`
    /// already proves the answer
    ///
    /// a representation proves it where holding it took a check `isinstance` agrees
    /// with: an unboxed `int` came through `PyLong_Check`, and an emitted class's
    /// instance through a type test. the narrowing that made the value raised the
    /// check's own `TypeError` if it failed, so nothing is left to ask
    fn sound_plan<'c>(&self, ty: &RType, check: &'c SiteCheck) -> Lowered<Option<&'c CheckTarget>> {
        let CheckKind::Isinstance(target) = &check.plan else {
            return Err(Decline::new(
                "a soundness check against a generic class's type arguments is not lowered",
            ));
        };
        Ok((!self.proves(ty, target)).then_some(target))
    }

    /// the classes a soundness check on each element a loop draws names, read where the
    /// loop begins, or `None` where the representation `ty` already proves the answer
    fn sound_target(&mut self, ty: &RType, check: &SiteCheck) -> Lowered<Option<SoundTarget>> {
        // the interpreted build decides once, where the loop begins, whether every name is
        // bound, and draws every element unchecked where one is not. asked before whether the
        // representation proves the check: an element narrowed to an emitted class was tested
        // against it as it was drawn, which raises where the unchecked element passes
        if !check.once_bound.is_empty() {
            return Err(Decline::new(
                "a soundness check on the elements a loop draws, against a class the module \
                 may not have bound yet when it runs, is not lowered",
            ));
        }
        let Some(target) = self.sound_plan(ty, check)? else {
            return Ok(None);
        };
        self.resolve_sound_target(target).map(Some)
    }

    /// make the soundness check `check` on `value`, held as `ty`, handing nothing on
    ///
    /// a check on a class the module may not have bound yet is made only once every name it
    /// reads is bound, and the value passes unchecked before, as the interpreted build's
    /// `_soundness_once_bound` makes it. that is what a function the module calls before it
    /// reaches a class declared further down meets, and a `__new__` returning its own class
    /// that a class decorator calls
    fn make_sound_check(&mut self, value: &Value, ty: &RType, check: &SiteCheck) -> Lowered<()> {
        let Some(target) = self.sound_plan(ty, check)? else {
            self.check_by_narrowing(value, check);
            return Ok(());
        };
        if check.once_bound.is_empty() {
            let target = self.resolve_sound_target(target)?;
            self.check_sound(value, ty, target);
            return Ok(());
        }
        let names = check
            .once_bound
            .iter()
            .map(|name| self.runtime_name(name))
            .collect::<Lowered<_>>()?;
        let bound = self.builder.temp(RType::BIT);
        self.builder.push(Op::OnceBound { dest: bound, names });
        let then_block = self.builder.new_block();
        let join = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(bound),
            then_block,
            else_block: join,
        });
        self.builder.switch_to(then_block);
        let target = self.resolve_sound_target(target)?;
        self.check_sound(value, ty, target);
        self.builder.terminate(Terminator::Goto(join));
        self.builder.switch_to(join);
        Ok(())
    }

    /// mark the narrowing that made `value` as the soundness check `check`, which the
    /// representation it narrowed to proves: the narrowing's own test is the check, so its
    /// refusal is to be the one `_soundness_check` makes
    ///
    /// only a narrowing that is the one operation writing `value` is the check: a value
    /// written on several paths, or by an operation that is no narrowing, has nothing that
    /// tested it alone. nor is a check python makes only once its classes are bound, which
    /// the narrowing does not wait for
    fn check_by_narrowing(&mut self, value: &Value, check: &SiteCheck) {
        let (Value::Register(register), CheckKind::Isinstance(target)) = (value, &check.plan)
        else {
            return;
        };
        if check.once_bound.is_empty()
            && let Some(spelling) = self.sound_spelling(target)
        {
            self.narrowing_checks(*register, spelling);
        }
    }

    /// mark the narrowing that is the one operation writing `register` as the soundness
    /// check whose target `spelling` spells
    fn narrowing_checks(&mut self, register: RegisterId, spelling: SoundSpelling) {
        if let Some(Op::Unbox {
            proved: false,
            check: slot @ None,
            ..
        }) = self.builder.sole_writer_mut(register)
        {
            *slot = Some(spelling);
        }
    }

    /// the check on each element drawn from `iterable` that narrowing it to `narrowed` makes,
    /// as [`Self::sound_spelling`] spells its target, or `None` where no such check is made
    fn element_check_by_narrowing(
        &self,
        iterable: &Expr,
        narrowed: &RType,
    ) -> Option<SoundSpelling> {
        let noted = self.rewrites.elements();
        if noted.made_at(iterable.range()).is_some() || noted.leaves_out(iterable.range()) {
            return None;
        }
        let check = self.soundness.elements(iterable)?;
        let CheckKind::Isinstance(target) = &check.plan else {
            return None;
        };
        if !check.once_bound.is_empty() || !self.proves(narrowed, target) {
            return None;
        }
        self.sound_spelling(target)
    }

    /// the target of a soundness check spelled as the transpiled build reads it, from the
    /// module's namespace: `None` where a name it reads is one this frame binds, which the
    /// namespace does not hold
    fn sound_spelling(&self, target: &CheckTarget) -> Option<SoundSpelling> {
        Some(match target {
            CheckTarget::Class(name) => {
                let name = self.runtime_name(name).ok()?;
                let root = name.split('.').next().unwrap_or(&name);
                if !matches!(self.place(root), Some(Place::Global { .. }) | None) {
                    return None;
                }
                SoundSpelling::Class(name)
            }
            CheckTarget::NoneType => SoundSpelling::NoneType,
            // a range is checked by its values, which no class test spells
            CheckTarget::ClassValue | CheckTarget::IntRange { .. } => return None,
            CheckTarget::AnyOf(parts) => SoundSpelling::AnyOf(
                parts
                    .iter()
                    .map(|part| self.sound_spelling(part))
                    .collect::<Option<_>>()?,
            ),
        })
    }

    /// whether a value held as `ty` is always an instance of `target`
    fn proves(&self, ty: &RType, target: &CheckTarget) -> bool {
        match target {
            CheckTarget::AnyOf(parts) => parts.iter().any(|part| self.proves(ty, part)),
            CheckTarget::NoneType => *ty == RType::NONE,
            CheckTarget::ClassValue | CheckTarget::IntRange { .. } => false,
            CheckTarget::Class(name) => {
                // a `private` class is never one the lowering emits, nor a builtin
                if name.reads_module_private() {
                    return false;
                }
                let name = name.source();
                match ty {
                    RType::Primitive(primitive) => {
                        let builtin = match primitive {
                            Primitive::Int | Primitive::Fixed(_) => "int",
                            Primitive::Float => "float",
                            Primitive::Bool | Primitive::Bit => "bool",
                            Primitive::Str => "str",
                            Primitive::List => "list",
                            Primitive::None
                            | Primitive::Object
                            | Primitive::Bytes
                            | Primitive::Dict
                            | Primitive::Tuple => return false,
                        };
                        name == builtin
                    }
                    RType::Instance { class, .. } => self.extends(class, &name),
                    RType::Tuple(_) => name == "tuple",
                    RType::Array(_) => false,
                }
            }
        }
    }

    /// each class `target` names, read as the check's own spelling of it reads: a
    /// name this frame binds, or a global
    fn resolve_sound_target(&mut self, target: &CheckTarget) -> Lowered<SoundTarget> {
        Ok(match target {
            CheckTarget::Class(name) => {
                let name = self.runtime_name(name)?;
                let class = match self.place(&name) {
                    Some(Place::Global { .. }) | None => {
                        let dest = self.builder.temp(RType::OBJECT);
                        self.builder.push(Op::LoadGlobal { dest, name });
                        Value::Register(dest)
                    }
                    Some(place) => {
                        let (value, ty) = self.read_place(&place)?;
                        self.widen_to_object(value, &ty)
                    }
                };
                SoundTarget::Class(class)
            }
            CheckTarget::NoneType => SoundTarget::NoneType,
            CheckTarget::ClassValue => {
                return Err(Decline::new(
                    "a soundness check on a value read as a class, which may be a specialization \
                     of one, is not lowered",
                ));
            }
            CheckTarget::IntRange { .. } => {
                return Err(Decline::new(
                    "a soundness check on a value read as a range of ints is not lowered",
                ));
            }
            CheckTarget::AnyOf(parts) => SoundTarget::AnyOf(
                parts
                    .iter()
                    .map(|part| self.resolve_sound_target(part))
                    .collect::<Lowered<_>>()?,
            ),
        })
    }

    /// the name a soundness check's spelling of a class reads, with each module-level `private`
    /// symbol in it under the name the module binds it under
    fn runtime_name(&self, spelling: &RuntimeSpelling) -> Lowered<String> {
        if !spelling.reads_module_private() {
            return Ok(spelling.source());
        }
        let unsaid = Cell::new(false);
        let name = spelling.spelled(
            |symbol| {
                unsaid.set(unsaid.get() || !self.private.decided(symbol));
                self.private.bound_as(symbol).to_owned()
            },
            |_| String::new(),
            ToOwned::to_owned,
        );
        if unsaid.get() {
            return Err(Decline::new(
                "a soundness check on a `private` class, where the python the module runs does \
                 not say what name it binds the class under, is not lowered",
            ));
        }
        Ok(name)
    }

    /// make a resolved soundness check on `value`, held as `ty`, handing nothing on:
    /// the value itself is what the program goes on with
    fn check_sound(&mut self, value: &Value, ty: &RType, target: SoundTarget) {
        let src = self.widen_to_object(value.clone(), ty);
        self.builder.push(Op::CheckSound { src, target });
    }

    /// the check the interpreted build makes on each element drawn from `iterable`,
    /// with the classes it names read once, where the loop begins — `_soundness_iter`
    /// is handed them before the first element is drawn. `None` where no check is made,
    /// or where `narrowed`, what each element goes on to be narrowed to, proves it
    fn element_check(&mut self, iterable: &Expr, narrowed: &RType) -> Lowered<Option<SoundTarget>> {
        let noted = self.rewrites.elements();
        if let Some(classes) = noted.made_at(iterable.range()) {
            return self.solved_classes(classes).map(Some);
        }
        match self.soundness.elements(iterable) {
            Some(plan) if !noted.leaves_out(iterable.range()) => self.sound_target(narrowed, plan),
            _ => Ok(None),
        }
    }

    /// the classes the python checks a value against, as a soundness check reads them
    fn solved_classes(&mut self, classes: &Expr) -> Lowered<SoundTarget> {
        Ok(match classes {
            Expr::Tuple(node) => SoundTarget::AnyOf(
                node.elts
                    .iter()
                    .map(|class| self.solved_classes(class))
                    .collect::<Lowered<_>>()?,
            ),
            none if rewrites::is_none_type(none) => SoundTarget::NoneType,
            class => SoundTarget::Class(self.solved_type(class)?),
        })
    }

    /// what an element drawn as an object is narrowed to on its way to `target`: a
    /// checked narrowing where there is one, and the object itself otherwise
    fn element_narrowing(&mut self, target: &Expr) -> Lowered<RType> {
        let Expr::Name(_) = target else {
            return Ok(RType::OBJECT);
        };
        let element_ty = self.peek_type(target)?;
        Ok(if self.narrowable_here(&element_ty) {
            element_ty
        } else {
            RType::OBJECT
        })
    }

    /// bind `_` to `parameter`, the name the first of an override's repeated `_`s takes in
    /// the python, as the python does at the top of the body
    fn bind_underscore_at_entry(&mut self, parameter: &str) -> Lowered<()> {
        let (Some(source), Some(target)) = (self.place(parameter), self.place("_")) else {
            return Err(Decline::new(format!(
                "the `_` an override binds to `{parameter}` on entry has no place in the frame"
            )));
        };
        let (value, ty) = self.read_place(&source)?;
        self.write_place(&target, value, &ty)
    }

    /// the entry checks the interpreted build makes on `function`'s own parameters,
    /// where its body begins
    fn check_parameters(&mut self, function: &ast::StmtFunctionDef) -> Lowered<()> {
        let sites = self.soundness;
        for (name, plan) in sites.parameters(function) {
            let Some(place) = self.place(name) else {
                return Err(Decline::new(format!(
                    "the parameter `{name}` a soundness check names has no place in the frame"
                )));
            };
            let (value, ty) = self.read_place(&place)?;
            self.make_sound_check(&value, &ty, plan)?;
        }
        Ok(())
    }

    fn expression_here(&mut self, expr: &Expr) -> Lowered<(Value, RType)> {
        if self.type_arguments.contains(&expr.range()) || self.types.is_type_form(expr) {
            self.types.refuse_rewritten(expr)?;
            let value = self.type_expression(expr)?;
            return Ok((value, RType::OBJECT));
        }
        self.value_expression(expr)
    }

    /// a type expression the frame evaluates, as the object python makes of it
    ///
    /// the checker's type for each node in one is the type it denotes, so a lowering that asks
    /// for a node's type is never reached from here — see [`evaluated_types`]
    fn type_expression(&mut self, expr: &Expr) -> Lowered<Value> {
        let enclosing = self.locate(expr.range());
        let lowered = self.type_expression_here(expr);
        self.builder.relocate(enclosing);
        lowered
    }

    fn type_expression_here(&mut self, expr: &Expr) -> Lowered<Value> {
        match expr {
            Expr::Name(node) => {
                // the parameter is bound by the scope the parameter list makes, which no
                // compiled frame has
                if self.model.name_resolution(node) == Some(NameResolution::TypeParameter) {
                    return Err(Decline::new(format!(
                        "`{}` is a type parameter, which a compiled frame has no binding for",
                        node.id
                    )));
                }
                let enclosing = self.unnarrowed.replace(expr.range());
                let lowered = self.value_of_type_expression(expr);
                self.unnarrowed = enclosing;
                lowered
            }
            Expr::StringLiteral(_)
            | Expr::BytesLiteral(_)
            | Expr::NumberLiteral(_)
            | Expr::BooleanLiteral(_)
            | Expr::NoneLiteral(_)
            | Expr::EllipsisLiteral(_) => self.value_of_type_expression(expr),
            // `Literal[-1]`
            Expr::UnaryOp(node)
                if node.op == AstUnaryOp::USub && node.operand.is_number_literal_expr() =>
            {
                self.value_of_type_expression(expr)
            }
            Expr::Attribute(node) => {
                self.refuse_extension_member(node)?;
                let receiver = self.type_expression(&node.value)?;
                let dest = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::GetAttr {
                    dest,
                    receiver,
                    name: self.attribute_name(&node.attr),
                });
                Ok(Value::Register(dest))
            }
            Expr::Subscript(node) => {
                let container = self.type_expression(&node.value)?;
                self.specialization(container, node)
            }
            Expr::BinOp(node) if node.op == Operator::BitOr => {
                let lhs = self.type_expression(&node.left)?;
                let rhs = self.type_expression(&node.right)?;
                let dest = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::ObjectBinary {
                    dest,
                    op: BinOp::BitOr,
                    lhs,
                    rhs,
                    mutation: Mutation::Fresh,
                });
                Ok(Value::Register(dest))
            }
            Expr::Tuple(node) => {
                let (value, ty) =
                    self.display_of(&node.elts, Display::Tuple, Self::type_expression)?;
                Ok(self.widen_to_object(value, &ty))
            }
            Expr::List(node) => {
                let (value, ty) =
                    self.display_of(&node.elts, Display::List, Self::type_expression)?;
                Ok(self.widen_to_object(value, &ty))
            }
            // no type expression in a python module, and so read by the checker as the value it is
            Expr::Call(_)
            | Expr::Lambda(_)
            | Expr::If(_)
            | Expr::BoolOp(_)
            | Expr::Compare(_)
            | Expr::FString(_)
            | Expr::Dict(_)
            | Expr::Set(_)
            | Expr::ListComp(_)
            | Expr::SetComp(_)
            | Expr::DictComp(_)
            | Expr::Generator(_)
            | Expr::Named(_)
            | Expr::Slice(_)
                if self.language == Language::Python =>
            {
                self.value_of_type_expression(expr)
            }
            Expr::BinOp(node)
                if self.language == Language::Python && node.op != Operator::BitAnd =>
            {
                self.value_of_type_expression(expr)
            }
            Expr::UnaryOp(ast::ExprUnaryOp {
                op: AstUnaryOp::Not | AstUnaryOp::USub | AstUnaryOp::UAdd,
                ..
            }) if self.language == Language::Python => self.value_of_type_expression(expr),
            other => Err(Decline::new(format!(
                "`{}` in a type expression is not lowered yet",
                expression_kind(other)
            ))),
        }
    }

    /// `expr`, a name or a literal written in a type expression, as the object it evaluates to
    ///
    /// the value lowering is reached past [`Self::expression`], which asks whether `expr` is a
    /// type expression and would answer this one by coming back here
    fn value_of_type_expression(&mut self, expr: &Expr) -> Lowered<Value> {
        let (value, ty) = self.value_expression(expr)?;
        Ok(self.widen_to_object(value, &ty))
    }

    /// `expr`, evaluated as a value, as an object
    fn written_value(&mut self, expr: &Expr) -> Lowered<Value> {
        let (value, ty) = self.expression(expr)?;
        Ok(self.widen_to_object(value, &ty))
    }

    /// `container` subscripted by the type arguments `node` writes
    fn specialization(&mut self, container: Value, node: &ast::ExprSubscript) -> Lowered<Value> {
        let index = match node.slice.as_ref() {
            // only the first argument of `Annotated` is a type, and the rest are whatever
            // values the program annotates it with
            Expr::Tuple(arguments)
                if self.types.annotates(&node.value)
                    && let [annotated, metadata @ ..] = arguments.elts.as_slice() =>
            {
                let mut items = vec![self.type_expression(annotated)?];
                items.extend(self.boxed_elements(metadata)?);
                let dest = self.builder.temp(Display::Tuple.rtype());
                self.builder.push(Display::Tuple.build(dest, items));
                Value::Register(dest)
            }
            arguments => self.type_expression(arguments)?,
        };
        let dest = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::GetItem {
            dest,
            container,
            index,
        });
        Ok(Value::Register(dest))
    }

    fn value_expression(&mut self, expr: &Expr) -> Lowered<(Value, RType)> {
        match expr {
            Expr::NumberLiteral(node) => match &node.value {
                ast::Number::Int(value) => {
                    let value = value
                        .as_i64()
                        .ok_or_else(|| Decline::new("an integer literal is too large to inline"))?;
                    Ok((Value::Int(value), RType::INT))
                }
                ast::Number::Float(value) => Ok((Value::Float(*value), RType::FLOAT)),
                ast::Number::Complex { .. } => {
                    Err(Decline::new("complex literals are not lowered yet"))
                }
            },
            Expr::BooleanLiteral(node) => Ok((Value::Bool(node.value), RType::BOOL)),
            Expr::NoneLiteral(_) => Ok((Value::None, RType::NONE)),
            // a slice is an ordinary `slice` object, and subscripting with one is
            // the same `GetItem` as any other index. it is built rather than looked
            // up: `a[i:j]` is punctuation, not a name, so a module binding `slice`
            // for itself does not change what it means
            Expr::Slice(node) => {
                // an absent bound is `None` the *object*, which the call wants
                // boxed like every other argument
                let mut part = |bound: &Option<Box<Expr>>| -> Lowered<Value> {
                    let (value, ty) = match bound {
                        None => (Value::None, RType::NONE),
                        Some(expr) => self.expression(expr)?,
                    };
                    Ok(self.widen_to_object(value, &ty))
                };
                let lower = part(&node.lower)?;
                let upper = part(&node.upper)?;
                let step = part(&node.step)?;
                let dest = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::MakeSlice {
                    dest,
                    lower,
                    upper,
                    step,
                });
                Ok((Value::Register(dest), RType::OBJECT))
            }
            // `x := v` binds and evaluates to the value it bound
            Expr::Named(node) => {
                let (value, ty) = self.expression(&node.value)?;
                let Expr::Name(name) = node.target.as_ref() else {
                    return Err(Decline::new("a walrus binds a plain name"));
                };
                let place = self.binding(name.id.as_str(), &ty);
                self.write_place(&place, value, &ty)?;
                let read = self.read_place(&place)?;
                Ok(self.taken_now(node.range, &place, read))
            }
            Expr::EllipsisLiteral(_) => {
                let dest = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::LoadEllipsis { dest });
                Ok((Value::Register(dest), RType::OBJECT))
            }
            Expr::StringLiteral(node) => {
                Ok((Value::Str(node.value.to_str().to_string()), RType::STR))
            }
            Expr::BytesLiteral(node) => {
                Ok((Value::Bytes(node.value.bytes().collect()), RType::OBJECT))
            }
            // the keyword is the builtin, and a module that binds the name is written another call
            Expr::Name(node)
                if self.rewrites.is_super(node.range)
                    && !self.native_callees.contains("super")
                    && !self.binds("super") =>
            {
                self.zero_argument_super()
            }
            Expr::Name(node) => {
                let name = node.id.as_str();
                match self.place(name) {
                    None if name == "__class__"
                        && let Some(owner) = self.owner.clone() =>
                    {
                        self.class_cell(owner)
                    }
                    Some(Place::Global { .. }) | None => {
                        // a name this frame does not have is a global, resolved the way
                        // `LOAD_GLOBAL` resolves it — and a name it *declares* `global`
                        // is the same read, which is what makes the declaration mean
                        // anything. the result is an `object`, so the checker's type for
                        // the expression decides any narrowing
                        let dest = self.builder.temp(RType::OBJECT);
                        self.builder.push(Op::LoadGlobal {
                            dest,
                            name: self.private.bound_as(name).to_string(),
                        });
                        self.narrow_global_read(dest, expr)
                    }
                    Some(place) => {
                        let read = self.read_place(&place)?;
                        Ok(self.taken_now(node.range, &place, read))
                    }
                }
            }
            // a `yield` is a field write and a return. the code after it becomes a new
            // resumption point, which the dispatch chain picks up
            Expr::Yield(node) => self.yield_expression(node.value.as_deref()),
            // delegation: drive the inner iterator, forwarding every value it yields
            // and taking its return value as this expression's own
            Expr::YieldFrom(node) => self.delegate(&node.value, false),
            Expr::Await(node) => match self.direct_await(node)? {
                Some(direct) => Ok(direct),
                None => self.delegate(&node.value, true),
            },
            // the closure analysis already made a method for this lambda; the expression
            // is just the binding of it
            Expr::Lambda(node) => self.lambda(node),
            Expr::UnaryOp(node) => self.unary(node),
            Expr::BinOp(node) => self.binary(node),
            Expr::Compare(node) => self.compare(node),
            Expr::Call(node) => {
                let types = self.types.arguments(node);
                self.type_arguments
                    .extend(types.into_iter().map(Ranged::range));
                self.call(node)
            }
            Expr::BoolOp(node) => self.bool_op(node),
            Expr::Attribute(node) => self.attribute(node),
            Expr::List(node) => self.display(&node.elts, Display::List),
            Expr::Set(node) => self.display(&node.elts, Display::Set),
            // the checker reads a plain tuple standing where an anonymous named tuple is
            // expected as an instance of that class, which the interpreted twin constructs.
            // a tuple built here would have none of its fields
            Expr::Tuple(node)
                if !node.is_anon_named_tuple
                    && !node.is_anon_named_tuple_value
                    && self.model.anon_named_tuple_class(node).is_some() =>
            {
                Err(Decline::new(
                    "a tuple literal standing where an anonymous named tuple is expected is \
                     constructed as that class",
                ))
            }
            Expr::Tuple(node) => self.display(&node.elts, Display::Tuple),
            Expr::Dict(node) => self.dict_display(&node.items),
            // a function that keeps no type arguments is the same function specialized, and the
            // transpiler writes it alone
            Expr::Subscript(node) if self.types.erases(&node.value) => self.expression(&node.value),
            Expr::Subscript(node) if self.types.specializes(&node.value) => {
                self.types.refuse_rewritten(expr)?;
                let container = self.written_value(&node.value)?;
                let specialized = self.specialization(container, node)?;
                Ok((specialized, RType::OBJECT))
            }
            Expr::Subscript(node) => {
                let (container, container_ty) = self.expression(&node.value)?;
                // an unboxed array is indexed directly: no boxed index, no protocol,
                // and the element comes back in its own representation
                if let RType::Array(element) = &container_ty {
                    let element = (**element).clone();
                    let index = self.array_index(&node.slice)?;
                    let dest = self.builder.temp(element.clone());
                    // a proven counter is in range by the loop's own guard, so the
                    // read needs no test — the same op a `for` over an array emits
                    let op = if self.proven_in_range(&node.value, &node.slice) {
                        Op::ArrayRead {
                            dest,
                            array: container,
                            index,
                        }
                    } else {
                        Op::ArrayGet {
                            dest,
                            array: container,
                            index,
                        }
                    };
                    self.builder.push(op);
                    return Ok((Value::Register(dest), element));
                }
                let (index, index_ty) = self.expression(&node.slice)?;
                // a character of a `str` is a `str`, so the read writes its own
                // representation rather than an object the frontend then has to
                // check. a slice is a subscript too, and is not this one — the
                // index's type is what tells them apart
                if container_ty == RType::STR && index_ty == RType::INT {
                    let dest = self.builder.temp(RType::STR);
                    self.builder.push(Op::StrGetItem {
                        dest,
                        container,
                        index,
                    });
                    return Ok((Value::Register(dest), RType::STR));
                }
                let container = self.widen_to_object(container, &container_ty);
                // an integer index is handed over as one: boxing it to look up a
                // list element allocates a `PyLongObject` nothing ever sees
                let index = match index_ty {
                    RType::INT => index,
                    _ => self.widen_to_object(index, &index_ty),
                };
                let dest = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::GetItem {
                    dest,
                    container,
                    index,
                });
                self.narrow_call_result(dest, &Expr::Subscript(node.clone()))
            }
            Expr::FString(node) => self.fstring(node),
            Expr::ListComp(node) => {
                self.comprehension(&node.generators, &Comprehension::List(&node.elt))
            }
            Expr::Generator(node) => self.generator_expression(node),
            Expr::SetComp(node) => {
                self.comprehension(&node.generators, &Comprehension::Set(&node.elt))
            }
            Expr::DictComp(node) => {
                // a `None` key is basedpython's set-like dict comprehension form
                let Some(key) = &node.key else {
                    return Err(Decline::new(
                        "a dict comprehension with no key is not lowered yet",
                    ));
                };
                self.comprehension(&node.generators, &Comprehension::Dict(key, &node.value))
            }
            Expr::If(node) => self.conditional(node),
            other => Err(Decline::new(format!(
                "`{}` is not lowered yet",
                expression_kind(other)
            ))),
        }
    }

    /// a `list` display or comprehension bound to a local whose representation is an unboxed
    /// array builds the buffer directly, and the elements never become `PyObject *` at all.
    /// answers whether it did
    fn build_buffer(&mut self, target: &Expr, value: &Expr) -> Lowered<bool> {
        let Expr::Name(name) = target else {
            return Ok(false);
        };
        let Some(Place::Register(dest)) = self.place(name.id.as_str()) else {
            return Ok(false);
        };
        let RType::Array(element) = self.register_type(dest)? else {
            return Ok(false);
        };
        match value {
            Expr::List(display) if !display.elts.iter().any(Expr::is_starred_expr) => {
                let mut items = Vec::with_capacity(display.elts.len());
                for item in &display.elts {
                    let (value, ty) = self.expression(item)?;
                    items.push(self.coerce(value, &ty, &element)?);
                }
                self.builder.push(Op::ArrayNew { dest, items });
                Ok(true)
            }
            Expr::ListComp(comprehension) => {
                let (value, ty) = self.comprehension(
                    &comprehension.generators,
                    &Comprehension::Array(&comprehension.elt, (*element).clone()),
                )?;
                self.write_place(&Place::Register(dest), value, &ty)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// `read`, the value the expression at `range` read out of `place`, copied out of the
    /// local's register where a binding later in the statement may overwrite it first. every
    /// other place is read into a register of the read's own
    ///
    /// a local's register is read here as well, for the test of whether it is bound, which
    /// python makes before it evaluates anything further on
    fn taken_now(
        &mut self,
        range: TextRange,
        place: &Place,
        read: (Value, RType),
    ) -> (Value, RType) {
        if let (Place::Register(_), (value @ Value::Register(_), _)) = (place, &read) {
            self.builder.push(Op::RequireBound { src: value.clone() });
        }
        match read {
            (Value::Register(id), ty)
                if matches!(place, Place::Register(_)) && self.rebound_later.contains(&range) =>
            {
                let held = self.builder.temp(ty.clone());
                self.builder.assign(held, Value::Register(id));
                (Value::Register(held), ty)
            }
            read => read,
        }
    }

    fn unary(&mut self, node: &ast::ExprUnaryOp) -> Lowered<(Value, RType)> {
        let (operand, ty) = self.expression(&node.operand)?;
        match node.op {
            AstUnaryOp::USub => {
                // anything the direct form does not cover goes through the
                // protocol, which is what the interpreter would do anyway
                if !matches!(
                    ty,
                    RType::Primitive(Primitive::Int | Primitive::Float | Primitive::Object)
                ) {
                    let operand = self.widen_to_object(operand, &ty);
                    let dest = self.builder.temp(RType::OBJECT);
                    self.builder.push(Op::Unary {
                        dest,
                        op: UnaryOp::Neg,
                        operand,
                    });
                    return Ok((Value::Register(dest), RType::OBJECT));
                }
                let dest = self.builder.temp(ty.clone());
                self.builder.push(Op::Unary {
                    dest,
                    op: UnaryOp::Neg,
                    operand,
                });
                Ok((Value::Register(dest), ty))
            }
            AstUnaryOp::Not => {
                let operand = self.truthy(operand, &ty);
                let dest = self.builder.temp(RType::BIT);
                self.builder.push(Op::Unary {
                    dest,
                    op: UnaryOp::Not,
                    operand,
                });
                Ok((Value::Register(dest), RType::BIT))
            }
            AstUnaryOp::Invert => {
                if !matches!(ty, RType::Primitive(Primitive::Int | Primitive::Object)) {
                    let operand = self.widen_to_object(operand, &ty);
                    let dest = self.builder.temp(RType::OBJECT);
                    self.builder.push(Op::Unary {
                        dest,
                        op: UnaryOp::Invert,
                        operand,
                    });
                    return Ok((Value::Register(dest), RType::OBJECT));
                }
                let dest = self.builder.temp(ty.clone());
                self.builder.push(Op::Unary {
                    dest,
                    op: UnaryOp::Invert,
                    operand,
                });
                Ok((Value::Register(dest), ty))
            }
            // an exact `float` is its own `+`, and a double holds nothing else
            AstUnaryOp::UAdd if ty == RType::FLOAT => Ok((operand, ty)),
            AstUnaryOp::UAdd => {
                if !matches!(ty, RType::Primitive(Primitive::Int | Primitive::Object)) {
                    let operand = self.widen_to_object(operand, &ty);
                    let dest = self.builder.temp(RType::OBJECT);
                    self.builder.push(Op::Unary {
                        dest,
                        op: UnaryOp::Pos,
                        operand,
                    });
                    return Ok((Value::Register(dest), RType::OBJECT));
                }
                let dest = self.builder.temp(ty.clone());
                self.builder.push(Op::Unary {
                    dest,
                    op: UnaryOp::Pos,
                    operand,
                });
                Ok((Value::Register(dest), ty))
            }
            // `~`, and the basedpython postfix operators `?` / `^` / `!` / `?!`
            other => Err(Decline::new(format!(
                "unary `{}` is not lowered yet",
                other.as_str()
            ))),
        }
    }

    /// the compiled body that answers an operator between two operands of one emitted
    /// class, where python's protocol has nothing else it could reach
    ///
    /// an operator is not a call by name, and the two differ in both directions. python
    /// looks an operator's method up on the *type*, never on the instance, so the test a
    /// call by name has to write — has something been stored on this object under that
    /// name — has no operator counterpart and is not emitted here. what an operator adds
    /// instead is the *other* operand: a body may answer `NotImplemented` to send python
    /// to the reflected method, and a subclass of the right-hand type gets its reflected
    /// method tried before the left one at all
    ///
    /// a pair sharing one class settles both. cpython hands such a pair to the left
    /// type's slot alone — `binary_op1` drops the right slot when it is the same
    /// function, and `do_richcompare` skips the reflected try when the types are
    /// identical — so `a + b` is `C.__add__(a, b)` and there is no second call to model.
    /// the one escape left is that body answering `NotImplemented`, and a return
    /// representation other than `object` has no room to express one
    ///
    /// the class also has to be one nothing can subclass or rebind a method on, which is
    /// the same static-type license the direct call by name runs on. that is what makes
    /// "both operands are `C`" a statement about the runtime types and not just the
    /// declared ones
    fn operator_dunder(&self, lhs: &RType, rhs: &RType, name: &str) -> Option<OperatorCall> {
        let (
            RType::Instance { class, .. },
            RType::Instance {
                class: other_class, ..
            },
        ) = (lhs, rhs)
        else {
            return None;
        };
        if class != other_class || self.mutable.contains(class) {
            return None;
        }
        let signature = self.methods.get(class)?.get(name)?;
        if signature.params.len() != 2
            || signature.vararg
            || signature.kwarg
            || signature.kwonly != 0
            || signature.ret == RType::OBJECT
        {
            return None;
        }
        // only the two coercions that cannot fail: the operand as it stands, or widened
        // to `object`. anything else would have to emit before it could find out, and a
        // failure there would turn a function that compiles today into a decline
        let takes = |param: &RType| {
            *param == RType::OBJECT
                || matches!(param, RType::Instance { class: want, .. } if want == class)
        };
        let (Some(receiver), Some(operand)) = (signature.params.first(), signature.params.get(1))
        else {
            return None;
        };
        (takes(&receiver.1) && takes(&operand.1)).then(|| OperatorCall {
            owner: class.clone(),
            callee: name.to_string(),
            params: vec![receiver.1.clone(), operand.1.clone()],
            ret: signature.ret.clone(),
        })
    }

    /// the two operands handed straight to the class's own body
    fn direct_operator(
        &mut self,
        call: OperatorCall,
        lhs: (Value, &RType),
        rhs: (Value, &RType),
    ) -> Lowered<(Value, RType)> {
        let ((lhs, lhs_ty), (rhs, rhs_ty)) = (lhs, rhs);
        let args = vec![
            self.coerce(lhs, lhs_ty, &call.params[0])?,
            self.coerce(rhs, rhs_ty, &call.params[1])?,
        ];
        // both operands, because the licence rests on both: cpython hands a pair sharing
        // one class to the left type's slot alone, and a right-hand operand of some
        // other class would have had a second body to try
        for operand in &args {
            self.licence_holds(operand, &call.owner, &call.callee, LicenceKind::Operator);
        }
        let dest = self.builder.temp(call.ret.clone());
        self.builder.push(Op::CallNative {
            dest: Some(dest),
            owner: Some(call.owner),
            callee: call.callee,
            args,
        });
        Ok((Value::Register(dest), call.ret))
    }

    fn binary(&mut self, node: &ast::ExprBinOp) -> Lowered<(Value, RType)> {
        let (lhs, lhs_ty) = self.expression(&node.left)?;
        let (rhs, rhs_ty) = self.expression(&node.right)?;
        let op = binary_op(node.op)?;
        if let Some(call) = self.operator_dunder(&lhs_ty, &rhs_ty, binary_dunder(op)) {
            return self.direct_operator(call, (lhs, &lhs_ty), (rhs, &rhs_ty));
        }
        let mut result_ty = binary_result(op, (&lhs, &lhs_ty), (&rhs, &rhs_ty));
        // a double meeting an object is an `object` result as far as the
        // representations go, but the pair may still be provably a float — and
        // then the object can be tested rather than the double boxed to reach it
        if result_ty == RType::OBJECT
            && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::TrueDiv)
            && self.float_by_proof(&node.left, &lhs_ty, &node.right, &rhs_ty)
        {
            result_ty = RType::FLOAT;
        }
        let dest = self.builder.temp(result_ty.clone());
        self.emit_binary(dest, op, (lhs, &lhs_ty), (rhs, &rhs_ty), Mutation::Fresh);
        Ok((Value::Register(dest), result_ty))
    }

    /// `mutation` reaches whatever may hold an object that has in-place methods: the
    /// object protocol, a `str` concatenation, and the slow path of an `int` operation,
    /// where a subclass stands behind the pointer. a double has no method to offer, so
    /// `x += 1.0` on a `float` register *is* `x = x + 1.0`
    fn emit_binary(
        &mut self,
        dest: RegisterId,
        op: BinOp,
        lhs: (Value, &RType),
        rhs: (Value, &RType),
        mutation: Mutation,
    ) {
        let ((lhs, lhs_ty), (rhs, rhs_ty)) = (lhs, rhs);
        match (lhs_ty, rhs_ty) {
            (RType::Primitive(Primitive::Int), RType::Primitive(Primitive::Int))
                if !power_may_be_fractional(op, (&lhs, lhs_ty), (&rhs, rhs_ty)) =>
            {
                self.builder.push(Op::IntBinary {
                    dest,
                    op,
                    lhs,
                    rhs,
                    mutation,
                });
            }
            (RType::Primitive(Primitive::Str), RType::Primitive(Primitive::Str))
                if matches!(op, BinOp::Add) =>
            {
                self.builder.push(Op::StrConcat {
                    dest,
                    lhs,
                    rhs,
                    consumes_lhs: false,
                    concatenation: Concatenation::Operator(mutation),
                });
            }
            (RType::Primitive(Primitive::Float), RType::Primitive(Primitive::Float))
                if !matches!(
                    op,
                    BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr
                ) && !power_may_be_complex(op, (&lhs, lhs_ty), (&rhs, rhs_ty)) =>
            {
                self.builder.push(Op::FloatBinary { dest, op, lhs, rhs });
            }
            // python's numeric tower converts the `int` side of a mixed pair to a
            // float and then operates — `float.__add__` calls the same rounding
            // conversion this emits. so the double operation *is* the operation,
            // not an approximation of one, right down to the `OverflowError` an
            // integer with no float at all raises
            //
            // an `int` on the *left* is asked first, though, and an `int` subclass may
            // answer with a method of its own. so that side stays tagged, and the
            // operation converts it only once it knows it holds an exact `int`
            (RType::Primitive(Primitive::Float), RType::Primitive(Primitive::Int))
            | (RType::Primitive(Primitive::Int), RType::Primitive(Primitive::Float))
                if !matches!(
                    op,
                    BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr
                ) && !power_may_be_complex(op, (&lhs, lhs_ty), (&rhs, rhs_ty)) =>
            {
                let rhs = self.widen_to_float(rhs, rhs_ty);
                self.builder.push(Op::FloatBinary { dest, op, lhs, rhs });
            }
            // a double meeting an object: the *object* is tested rather than the
            // double boxed to reach it. the checker has said the result is a
            // float, so the only question is the object's runtime type — and an
            // exact float is the one whose value the register already holds
            (RType::Primitive(Primitive::Float), RType::Primitive(Primitive::Object))
            | (RType::Primitive(Primitive::Object), RType::Primitive(Primitive::Float))
                if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::TrueDiv)
                    && self.register_type(dest).ok() == Some(RType::FLOAT) =>
            {
                self.builder
                    .push(Op::FloatObjectBinary { dest, op, lhs, rhs });
            }
            // anything else goes through the abstract object protocol, widening
            // whichever side is not already an object
            _ => {
                let lhs = self.widen_to_object(lhs, lhs_ty);
                let rhs = self.widen_to_object(rhs, rhs_ty);
                self.builder.push(Op::ObjectBinary {
                    dest,
                    op,
                    lhs,
                    rhs,
                    mutation,
                });
            }
        }
    }

    /// whether this pair operates as doubles because one side is *proven* to be one
    ///
    /// python's tower makes `int op float` a float, so a proven double on either
    /// side forces a float result. the checker cannot always say so itself: a
    /// parameter written `float` in a `.py` file keeps the type `int | float`
    /// throughout the body, even where the boundary has established that its
    /// register holds a double — so the representation knows more than the
    /// annotation, and this is the one place that matters
    fn float_by_proof(&self, left: &Expr, lhs_ty: &RType, right: &Expr, rhs_ty: &RType) -> bool {
        let env = &self.model.program_environment();
        if *lhs_ty != RType::FLOAT && *rhs_ty != RType::FLOAT {
            return false;
        }
        let numeric = |expr: &Expr, rtype: &RType| {
            if *rtype == RType::FLOAT {
                return true;
            }
            *rtype == RType::OBJECT
                && expr
                    .inferred_type(self.model)
                    .is_some_and(|ty| mapper::is_promoted_float(self.db, env, ty))
        };
        numeric(left, lhs_ty) && numeric(right, rhs_ty)
    }

    /// the float a mixed numeric pair operates on, converting an `int` operand
    fn widen_to_float(&mut self, value: Value, ty: &RType) -> Value {
        if *ty != RType::INT {
            return value;
        }
        let dest = self.builder.temp(RType::FLOAT);
        self.builder.push(Op::IntToFloat { dest, src: value });
        Value::Register(dest)
    }

    /// a comparison whose answer is used as a value
    ///
    /// that answer is whatever the comparison method returned, which only an `int`, a
    /// `float` or a `str` pair — and `is` and `in`, which are no method's — can be relied
    /// on to make a `bool`. every other pair answers with the object
    fn compare(&mut self, node: &ast::ExprCompare) -> Lowered<(Value, RType)> {
        if node.ops.len() > 1 {
            return self.chained_compare(node);
        }
        let Some((left, op, right)) = node.as_single() else {
            return Err(Decline::new("a comparison with no operator"));
        };
        if let Some(answer) = self.type_test(node)? {
            return Ok((answer, RType::BIT));
        }
        let left_value = self.expression(left)?;
        let right_value = self.expression(right)?;
        self.compare_value_of(*op, left_value, right_value, Some(left), Some(right))
    }

    /// `x is T`, where the language reads it as a type test — `None` where it is an ordinary
    /// comparison
    fn type_test(&mut self, node: &ast::ExprCompare) -> Lowered<Option<Value>> {
        let Some(test) = self.types.type_test(node)? else {
            return Ok(None);
        };
        let Some((left, op, right)) = node.as_single() else {
            return Err(Decline::new("a chained type test is not lowered"));
        };
        let negated = matches!(op, AstCmpOp::IsNot);
        // the python evaluates the value for its effects alone where the types settle the test
        if !(matches!(test, TypeTest::Settled(_))
            && (left.is_name_expr() || left.is_literal_expr()))
        {
            let value = self.written_value(left)?;
            return self.tested(&test, &value, right, negated).map(Some);
        }
        self.tested(&test, &Value::None, right, negated).map(Some)
    }

    /// whether `value` passes `test`, whose target `right` writes
    fn tested(
        &mut self,
        test: &TypeTest,
        value: &Value,
        right: &Expr,
        negated: bool,
    ) -> Lowered<Value> {
        let held = match test {
            TypeTest::Settled(holds) => {
                return Ok(self.truthy(Value::Bool(*holds != negated), &RType::BOOL));
            }
            TypeTest::None => {
                let none = self.widen_to_object(Value::None, &RType::NONE);
                return Ok(self.identity(value.clone(), none, negated));
            }
            TypeTest::Bool(literal) => {
                let literal = self.widen_to_object(Value::Bool(*literal), &RType::BOOL);
                return Ok(self.identity(value.clone(), literal, negated));
            }
            TypeTest::Identity(target) => {
                let target = self.test_target(target, right)?;
                return Ok(self.identity(value.clone(), target, negated));
            }
            TypeTest::Instance(target) => {
                let class = self.test_target(target, right)?;
                let dest = self.builder.temp(RType::BIT);
                self.builder.push(Op::IsInstance {
                    dest,
                    src: value.clone(),
                    class,
                });
                dest
            }
            TypeTest::Equal(class, literal) => self.equals_one_of(value, *class, &[literal])?,
            TypeTest::Any(arms) => {
                let held = self.builder.temp(RType::BIT);
                let join = self.builder.new_block();
                self.builder.assign(held, Value::Bit(false));
                for arm in Arm::gathered(arms) {
                    let passed = match arm {
                        Arm::Alone(test) => self.tested(test, value, right, false)?,
                        Arm::Equal(class, literals) => {
                            Value::Register(self.equals_one_of(value, class, &literals)?)
                        }
                    };
                    self.builder.assign(held, passed);
                    let next = self.builder.new_block();
                    self.builder.terminate(Terminator::Branch {
                        cond: Value::Register(held),
                        then_block: join,
                        else_block: next,
                    });
                    self.builder.switch_to(next);
                }
                self.builder.terminate(Terminator::Goto(join));
                self.builder.switch_to(join);
                held
            }
        };
        if !negated {
            return Ok(Value::Register(held));
        }
        let dest = self.builder.temp(RType::BIT);
        self.builder.push(Op::Unary {
            dest,
            op: UnaryOp::Not,
            operand: Value::Register(held),
        });
        Ok(Value::Register(dest))
    }

    /// the object a type test compares against, which is where the test reads it
    fn test_target(&mut self, target: &TestTarget, right: &Expr) -> Lowered<Value> {
        let path = match target {
            TestTarget::Written => return self.type_expression(right),
            TestTarget::Named(path) => path,
        };
        let Some((root, attributes)) = path.split_first() else {
            return Err(Decline::new("a type test names what it tests against"));
        };
        // the test reads the name as python reads it where the test stands
        let mut named = match self.place(root) {
            Some(Place::Global { .. }) | None => {
                let dest = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::LoadGlobal {
                    dest,
                    name: self.private.bound_as(root).to_string(),
                });
                Value::Register(dest)
            }
            Some(place) => {
                let (value, ty) = self.read_place(&place)?;
                self.widen_to_object(value, &ty)
            }
        };
        for attribute in attributes {
            let dest = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::GetAttr {
                dest,
                receiver: named,
                name: attribute.clone(),
            });
            named = Value::Register(dest);
        }
        Ok(named)
    }

    /// `type(value) is class`, and `value` equals one of `literals`
    fn equals_one_of(
        &mut self,
        value: &Value,
        class: ExactClass,
        literals: &[&Expr],
    ) -> Lowered<RegisterId> {
        let held = self.builder.temp(RType::BIT);
        let compared = self.builder.new_block();
        let join = self.builder.new_block();
        self.builder.push(Op::IsExactly {
            dest: held,
            src: value.clone(),
            class,
        });
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(held),
            then_block: compared,
            else_block: join,
        });
        self.builder.switch_to(compared);
        for (at, literal) in literals.iter().enumerate() {
            let (literal, ty) = match literal {
                Expr::StringLiteral(node) => {
                    (Value::Str(node.value.to_str().to_string()), RType::STR)
                }
                Expr::BytesLiteral(node) => {
                    (Value::Bytes(node.value.bytes().collect()), RType::OBJECT)
                }
                number => {
                    let number = literal_int(number)
                        .ok_or_else(|| Decline::new("an integer literal is too large to inline"))?;
                    (Value::Int(number), RType::INT)
                }
            };
            let rhs = self.widen_to_object(literal, &ty);
            let equal = self.builder.temp(RType::BIT);
            self.builder.push(Op::ObjectCompare {
                dest: equal,
                op: CmpOp::Eq,
                lhs: value.clone(),
                rhs,
            });
            self.builder.assign(held, Value::Register(equal));
            if at + 1 < literals.len() {
                let next = self.builder.new_block();
                self.builder.terminate(Terminator::Branch {
                    cond: Value::Register(held),
                    then_block: join,
                    else_block: next,
                });
                self.builder.switch_to(next);
            }
        }
        self.builder.terminate(Terminator::Goto(join));
        self.builder.switch_to(join);
        Ok(held)
    }

    /// whether two objects are the one object
    fn identity(&mut self, lhs: Value, rhs: Value, negated: bool) -> Value {
        let dest = self.builder.temp(RType::BIT);
        self.builder.push(Op::Identity {
            dest,
            lhs,
            rhs,
            negated,
        });
        Value::Register(dest)
    }

    /// a condition: the truth of a value, which for a comparison is asked of the
    /// comparison directly rather than of an object built to hold its answer
    fn condition(&mut self, expr: &Expr) -> Lowered<Value> {
        if let Expr::Compare(node) = expr {
            if node.ops.len() > 1 {
                return self.chained_condition(node);
            }
            if let Some((left, op, right)) = node.as_single() {
                if let Some(answer) = self.type_test(node)? {
                    return Ok(answer);
                }
                let left_value = self.expression(left)?;
                let right_value = self.expression(right)?;
                return self.emit_compare_of(*op, left_value, right_value, Some(left), Some(right));
            }
        }
        let (value, ty) = self.expression(expr)?;
        Ok(self.truthy(value, &ty))
    }

    /// whether a comparison of this pair answers with a `bool` whatever the operands are
    fn compares_to_a_bool(op: AstCmpOp, lhs_ty: &RType, rhs_ty: &RType) -> bool {
        matches!(
            op,
            AstCmpOp::In | AstCmpOp::NotIn | AstCmpOp::Is | AstCmpOp::IsNot
        ) || matches!(
            (lhs_ty, rhs_ty),
            (
                RType::Primitive(Primitive::Int),
                RType::Primitive(Primitive::Int)
            ) | (
                RType::Primitive(Primitive::Float),
                RType::Primitive(Primitive::Float)
            ) | (
                RType::Primitive(Primitive::Str),
                RType::Primitive(Primitive::Str)
            )
        )
    }

    /// one comparison as a value — see [`Self::compare`]
    fn compare_value_of(
        &mut self,
        op: AstCmpOp,
        (lhs, lhs_ty): (Value, RType),
        (rhs, rhs_ty): (Value, RType),
        left: Option<&Expr>,
        right: Option<&Expr>,
    ) -> Lowered<(Value, RType)> {
        if Self::compares_to_a_bool(op, &lhs_ty, &rhs_ty) {
            let bit = self.emit_compare_of(op, (lhs, lhs_ty), (rhs, rhs_ty), left, right)?;
            return Ok((bit, RType::BIT));
        }
        // the class's own comparison, where the pair licenses reaching it directly and it
        // is declared to answer a `bool`: its answer is that value as it stands
        if let Some(call) = comparison_dunder(op).and_then(|name| {
            self.operator_dunder(&lhs_ty, &rhs_ty, name).filter(|call| {
                matches!(call.ret, RType::Primitive(Primitive::Bool | Primitive::Bit))
            })
        }) {
            return self.direct_operator(call, (lhs, &lhs_ty), (rhs, &rhs_ty));
        }
        let op = compare_op(op)?;
        let lhs = self.widen_to_object(lhs, &lhs_ty);
        let rhs = self.widen_to_object(rhs, &rhs_ty);
        let dest = self.builder.temp(RType::OBJECT);
        self.builder
            .push(Op::ObjectRichCompare { dest, op, lhs, rhs });
        Ok((Value::Register(dest), RType::OBJECT))
    }

    /// one comparison, choosing the representation from the operand pair
    fn emit_compare(
        &mut self,
        op: AstCmpOp,
        (lhs, lhs_ty): (Value, RType),
        (rhs, rhs_ty): (Value, RType),
    ) -> Lowered<Value> {
        self.emit_compare_of(op, (lhs, lhs_ty), (rhs, rhs_ty), None, None)
    }

    /// as [`Self::emit_compare`], with the operand expressions when the caller has
    /// them — which is what lets a proven double be recognised
    fn emit_compare_of(
        &mut self,
        op: AstCmpOp,
        (lhs, lhs_ty): (Value, RType),
        (rhs, rhs_ty): (Value, RType),
        left: Option<&Expr>,
        right: Option<&Expr>,
    ) -> Lowered<Value> {
        // containment is the container's own protocol rather than a comparison:
        // `__contains__` where the type has one, and a scan of the iterator
        // otherwise. so it reads the operands in the opposite order to everything
        // else here — `value in container`
        if let AstCmpOp::In | AstCmpOp::NotIn = op {
            let negated = matches!(op, AstCmpOp::NotIn);
            let value = self.widen_to_object(lhs, &lhs_ty);
            let container = self.widen_to_object(rhs, &rhs_ty);
            let dest = self.builder.temp(RType::BIT);
            self.builder.push(Op::Contains {
                dest,
                value,
                container,
                negated,
            });
            return Ok(Value::Register(dest));
        }
        // identity asks nothing of either object, so it needs no representation
        // agreement between the two sides — only that both are objects to compare
        if let AstCmpOp::Is | AstCmpOp::IsNot = op {
            let negated = matches!(op, AstCmpOp::IsNot);
            let lhs = self.widen_to_object(lhs, &lhs_ty);
            let rhs = self.widen_to_object(rhs, &rhs_ty);
            return Ok(self.identity(lhs, rhs, negated));
        }
        // the class's own comparison, where the pair licenses reaching it directly. a
        // body answering anything but a `bool` is left to the protocol: the value this
        // produces is a bit, and collapsing something else to one is a decision the
        // protocol path already makes for itself, with `PyObject_IsTrue`
        if let Some(call) = comparison_dunder(op).and_then(|name| {
            self.operator_dunder(&lhs_ty, &rhs_ty, name).filter(|call| {
                matches!(call.ret, RType::Primitive(Primitive::Bool | Primitive::Bit))
            })
        }) {
            let (value, ret) = self.direct_operator(call, (lhs, &lhs_ty), (rhs, &rhs_ty))?;
            return Ok(self.truthy(value, &ret));
        }
        let op = compare_op(op)?;
        let dest = self.builder.temp(RType::BIT);
        // a proven double against an int-or-float object: the object is tested
        // rather than the double boxed to reach it
        if let (Some(left), Some(right)) = (left, right)
            && lhs_ty != rhs_ty
            && self.float_by_proof(left, &lhs_ty, right, &rhs_ty)
        {
            self.builder
                .push(Op::FloatObjectCompare { dest, op, lhs, rhs });
            return Ok(Value::Register(dest));
        }
        match (&lhs_ty, &rhs_ty) {
            (RType::Primitive(Primitive::Int), RType::Primitive(Primitive::Int)) => {
                self.builder.push(Op::IntCompare { dest, op, lhs, rhs });
            }
            (RType::Primitive(Primitive::Float), RType::Primitive(Primitive::Float)) => {
                self.builder.push(Op::FloatCompare { dest, op, lhs, rhs });
            }
            (RType::Primitive(Primitive::Str), RType::Primitive(Primitive::Str)) => {
                self.builder.push(Op::StrCompare { dest, op, lhs, rhs });
            }
            _ => {
                let lhs = self.widen_to_object(lhs, &lhs_ty);
                let rhs = self.widen_to_object(rhs, &rhs_ty);
                self.builder.push(Op::ObjectCompare { dest, op, lhs, rhs });
            }
        }
        Ok(Value::Register(dest))
    }

    /// `receiver.name(args)` through the object protocol
    fn method_call(
        &mut self,
        node: &ast::ExprCall,
        attribute: &ast::ExprAttribute,
    ) -> Lowered<(Value, RType)> {
        self.refuse_extension_member(attribute)?;
        let (receiver, receiver_ty) = self.expression(&attribute.value)?;
        let name = self.attribute_name(&attribute.attr);

        // a receiver whose class the compiler emitted is called directly. an
        // emitted class cannot be subclassed — the static type object does not
        // set `Py_TPFLAGS_BASETYPE`, and a base class declines — so no override
        // can exist and there is nothing for a vtable to dispatch on. it is also an
        // immutable type, so `C.m = f` raises rather than rebinding the method
        //
        // what neither of those rules out is a value on the *instance*: a method is a
        // non-data descriptor, so `o.m = f` stored in the instance's own dict wins over
        // the class's entry, and `o.m()` then calls it. an emitted class keeps a dict
        // beside its layout so that `o.extra = 3` works the way the interpreted twin
        // does, and that dict is exactly where such a value goes. so the call asks
        // first, and the protocol call is the arm the answer sends it to
        //
        // the method may be declared on a *base*: the symbol lives there, and the
        // receiver's struct begins with the base's, so the pointer is already valid
        let owner_of = |class: &str| {
            let mut current = Some(class.to_string());
            while let Some(candidate) = current {
                if self
                    .methods
                    .get(&candidate)
                    .is_some_and(|table| table.contains_key(name.as_str()))
                {
                    return Some(candidate);
                }
                current = self.bases.get(&candidate).cloned();
            }
            None
        };
        if let RType::Instance { class, .. } = &receiver_ty
            && !self.mutable.contains(class)
            && let Some(owner) = owner_of(class)
            && let Some(signature) = self
                .methods
                .get(&owner)
                .and_then(|table| table.get(name.as_str()))
            && signature.params.len() == node.arguments.args.len() + 1
            // the shadow answers with whatever was stored, which reaches the same
            // register as the compiled body's answer. a return the protocol call
            // cannot be narrowed to has nowhere to land, and the whole site takes
            // the ordinary protocol call below instead
            && (!self.keeps_instance_dict(class)
                || signature.ret == RType::OBJECT
                || self.narrowable_here(&signature.ret))
        {
            let shadowable = self.keeps_instance_dict(class);
            let class = class.clone();
            let params: Vec<RType> = signature
                .params
                .iter()
                .skip(1)
                .map(|(_, rtype)| rtype.clone())
                .collect();
            let ret = signature.ret.clone();
            // once, before the test, where the ordinary call would have evaluated them
            let mut args = Vec::with_capacity(params.len());
            for (argument, param) in node.arguments.args.iter().zip(&params) {
                let (value, ty) = self.expression(argument)?;
                args.push(self.coerce(value, &ty, param)?);
            }
            let mut direct = Vec::with_capacity(args.len() + 1);
            direct.push(receiver.clone());
            direct.extend(args.iter().cloned());
            if !shadowable {
                self.licence_holds(&receiver, &class, &name, LicenceKind::Method);
                let dest = self.builder.temp(ret.clone());
                self.builder.push(Op::CallNative {
                    dest: Some(dest),
                    owner: Some(owner),
                    callee: name,
                    args: direct,
                });
                return Ok((Value::Register(dest), ret));
            }

            // the test takes the receiver as it stands: it reads the instance and stores
            // nothing, so widening it — which is a reference taken and released again —
            // would be the fast path paying for the slow one
            let shadowed = self.builder.temp(RType::BIT);
            self.builder.push(Op::DictShadows {
                dest: shadowed,
                src: receiver.clone(),
                class: class.clone(),
                method: name.clone(),
            });
            // what the two arms join in: the body's own answer, unless the statement
            // throws it away, when the shadow's answer is not asked to be one
            let site = if self.leaves_unnarrowed(&Expr::Call(node.clone())) {
                RType::OBJECT
            } else {
                ret.clone()
            };
            let dest = self.builder.temp(site.clone());
            let stored = self.builder.new_block();
            let compiled = self.builder.new_block();
            let join = self.builder.new_block();
            self.builder.terminate(Terminator::Branch {
                cond: Value::Register(shadowed),
                then_block: stored,
                else_block: compiled,
            });

            self.builder.switch_to(compiled);
            self.licence_holds(&receiver, &class, &name, LicenceKind::Method);
            let answered = if site == ret {
                dest
            } else {
                self.builder.temp(ret.clone())
            };
            self.builder.push(Op::CallNative {
                dest: Some(answered),
                owner: Some(owner),
                callee: name.clone(),
                args: direct,
            });
            if answered != dest {
                let widened = self.widen_to_object(Value::Register(answered), &ret);
                self.builder.assign(dest, widened);
            }
            self.builder.terminate(Terminator::Goto(join));

            self.builder.switch_to(stored);
            let object = self.widen_to_object(receiver, &receiver_ty);
            let mut boxed = Vec::with_capacity(args.len());
            for (value, ty) in args.into_iter().zip(&params) {
                boxed.push(self.widen_to_object(value, ty));
            }
            let answer = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::CallMethod {
                dest: answer,
                receiver: object,
                name,
                args: boxed,
            });
            let narrowed = self.coerce(Value::Register(answer), &RType::OBJECT, &site)?;
            self.builder.assign(dest, narrowed);
            self.builder.terminate(Terminator::Goto(join));

            self.builder.switch_to(join);
            return Ok((Value::Register(dest), site));
        }

        // an override reached through a base-typed name — `shapes[i].area()`, where the
        // element is declared a `Shape` and may be a `Square`. the call site cannot name
        // one body, so it asks the object protocol, and asking is most of what the call
        // costs: a lookup on the type, then a boxed round trip through the python-facing
        // entry point for what the compiled bodies would have passed in registers
        //
        // so the question is asked here instead, where the emitted classes under the
        // receiver's static class are all known. each gets a test of its own and its body
        // called directly; the protocol call stays as the last arm, and is what a
        // receiver none of them describe still takes — a subclass written in the
        // interpreter, or the method rebound on the class after import
        if let RType::Instance { class, .. } = &receiver_ty
            && node.arguments.keywords.is_empty()
            && let Ok(site) = self.call_result_type(&Expr::Call(node.clone()))
            && let Some(dispatch) =
                self.dispatch_candidates(class, name.as_str(), node.arguments.args.len(), &site)
        {
            return self.dispatched_call(node, &receiver, &receiver_ty, name, &dispatch);
        }

        // `xs.append(v)` on an unboxed buffer pushes the element itself. this is the
        // *statement* form; the comprehension has always built one directly, and
        // without this a list built by appending could never earn a buffer at all
        if let RType::Array(element) = &receiver_ty
            && attribute.attr.as_str() == "append"
            && node.arguments.args.len() == 1
            && node.arguments.keywords.is_empty()
        {
            let element = (**element).clone();
            let (value, value_ty) = self.expression(&node.arguments.args[0])?;
            let value = self.coerce(value, &value_ty, &element)?;
            let status = self.builder.temp(RType::BIT);
            self.builder.push(Op::ArrayPush {
                dest: status,
                array: receiver,
                value,
                length: None,
            });
            // `list.append` answers `None`, and a statement discards it
            return Ok((Value::None, RType::NONE));
        }

        let receiver = self.widen_to_object(receiver, &receiver_ty);
        let mut args = Vec::with_capacity(node.arguments.args.len());
        for argument in &node.arguments.args {
            let (value, ty) = self.expression(argument)?;
            args.push(self.widen_to_object(value, &ty));
        }
        let dest = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::CallMethod {
            dest,
            receiver,
            name,
            args,
        });
        self.narrow_call_result(dest, &Expr::Call(node.clone()))
    }

    /// the emitted classes a call on a receiver statically typed `class` can reach
    /// directly, and the signature every one of them answers with
    ///
    /// a candidate has to *declare* the method itself. one that only inherits it is left
    /// to the protocol, because what a class's body binds is not knowable from the method
    /// table alone — a `property` and a decorated override are both absent from it for
    /// reasons that have nothing to do with inheritance — and reading past such a class
    /// to a base's entry would call a body its instances do not have
    ///
    /// they also have to agree on everything the call site depends on: what it coerces
    /// its arguments to, and what representation it takes back. one that differs is
    /// dropped on its own rather than sinking the whole site, since a dropped candidate
    /// still resolves through the protocol arm
    fn dispatch_candidates(
        &self,
        class: &str,
        name: &str,
        argc: usize,
        site: &RType,
    ) -> Option<Dispatch> {
        // the direct call is already licensed for these, and takes no test to reach
        if !self.mutable.contains(class) {
            return None;
        }
        let answered = |candidate: &str| -> Option<&Signature> {
            let signature = self.methods.get(candidate)?.get(name)?;
            (signature.params.len() == argc + 1
                && !signature.vararg
                && !signature.kwarg
                && signature.kwonly == 0)
                .then_some(signature)
        };
        let dispatched = answered(class)?.clone();
        // what the site hands back is what the *call* was typed as, and that is not always
        // what one body produces. a receiver whose mro takes the name somewhere else
        // entirely — a base outside this module, listed first — answers with something a
        // compiled body's representation has no room for, and only the site's own type
        // has ever described both. so a body narrower than the site is widened to it, and
        // anything else declines
        if dispatched.ret != *site && *site != RType::OBJECT {
            return None;
        }
        // sorted, because the chain is emitted in this order and two runs of the compiler
        // over one source have to write the same C
        let mut under: Vec<&String> = self
            .layouts
            .names()
            .filter(|other| other.as_str() != class && self.descends_from(other, class))
            .collect();
        under.sort();
        let mut candidates = vec![class.to_string()];
        for other in under {
            if candidates.len() == DISPATCH_CANDIDATES {
                break;
            }
            if let Some(signature) = answered(other)
                && signature.ret == dispatched.ret
                && signature
                    .params
                    .iter()
                    .skip(1)
                    .map(|(_, ty)| ty)
                    .eq(dispatched.params.iter().skip(1).map(|(_, ty)| ty))
            {
                candidates.push(other.clone());
            }
        }
        Some(Dispatch {
            candidates,
            params: dispatched
                .params
                .iter()
                .skip(1)
                .map(|(_, ty)| ty.clone())
                .collect(),
            produced: dispatched.ret,
            site: site.clone(),
        })
    }

    /// `receiver.name(args)` as a test per candidate, with the protocol call left as the
    /// arm nothing else took
    fn dispatched_call(
        &mut self,
        node: &ast::ExprCall,
        receiver: &Value,
        receiver_ty: &RType,
        name: String,
        dispatch: &Dispatch,
    ) -> Lowered<(Value, RType)> {
        let Dispatch {
            candidates,
            params,
            produced,
            site,
        } = dispatch;
        let produced = produced.clone();
        let ret = site.clone();
        // `shapes[i].area()` narrows the element to its declared `Shape` before the
        // dispatch ever sees it, and that narrowing is the one thing here that walks
        // an mro: `PyObject_TypeCheck` against a *base* is `PyType_IsSubtype`, paid on
        // every trip the element is a `Square`. no arm needs it — each one proves its
        // own candidate exactly — so the dispatch runs on the object instead and the
        // narrowing moves down to the arm no candidate matched, which is the only
        // place a receiver can still reach that needs to be told it is not a `Shape`.
        //
        // taking it back is only offered while it is still the last op emitted, and
        // only for a call with no arguments, so that moving it cannot reorder it
        // against anything: an argument with a side effect must not start running
        // because a check that used to precede it now follows it
        let deferred_narrowing = match receiver {
            Value::Register(id) if node.arguments.args.is_empty() => {
                self.builder.take_last_narrowing(*id)
            }
            _ => None,
        };
        // once, before any test, where the ordinary call would have evaluated them
        let mut args = Vec::with_capacity(params.len());
        for (argument, param) in node.arguments.args.iter().zip(params) {
            let (value, ty) = self.expression(argument)?;
            args.push(self.coerce(value, &ty, param)?);
        }
        let (held, object) = match &deferred_narrowing {
            // an `Unbox` leaves source and destination holding the same pointer, so
            // the source *is* the widened receiver, with no reference of its own —
            // and the receiver's own register holds nothing until the arm below
            // re-narrows into it, so no arm may reuse it and every one narrows for
            // itself
            Some((_, source)) => (None, source.clone()),
            None => {
                let held = match receiver {
                    Value::Register(id) => self.builder.register_type(*id).cloned(),
                    other => other.immediate_type(),
                };
                (held, self.widen_to_object(receiver.clone(), receiver_ty))
            }
        };
        let dest = self.builder.temp(ret.clone());
        let join = self.builder.new_block();
        for candidate in candidates {
            let hit = self.builder.new_block();
            let next = self.builder.new_block();
            let stands = self.builder.temp(RType::BIT);
            self.builder.push(Op::MethodStands {
                dest: stands,
                src: object.clone(),
                class: candidate.clone(),
                method: name.clone(),
            });
            self.builder.terminate(Terminator::Branch {
                cond: Value::Register(stands),
                then_block: hit,
                else_block: next,
            });
            self.builder.switch_to(hit);
            self.licence_holds(&object, candidate, &name, LicenceKind::Method);
            // the receiver reaches a *subclass*'s body, which is a narrowing the test has
            // just proved and nothing downstream can see it prove. so it is written out
            // as the ordinary checked one — the pointer arithmetic differs between a
            // class that owns its layout and one that appends to a base, and this is what
            // knows which
            let mut direct = Vec::with_capacity(args.len() + 1);
            direct.push(match &held {
                Some(RType::Instance { class, .. })
                    if class == candidate || self.descends_from(class, candidate) =>
                {
                    receiver.clone()
                }
                _ => {
                    let narrowed = self.builder.temp(RType::Instance {
                        class: candidate.clone(),
                        exact: false,
                    });
                    self.builder.push(Op::Unbox {
                        dest: narrowed,
                        src: object.clone(),
                        to: RType::Instance {
                            class: candidate.clone(),
                            exact: false,
                        },
                        proved: false,
                        check: None,
                    });
                    Value::Register(narrowed)
                }
            });
            direct.extend(args.iter().cloned());
            // the body may answer with something narrower than the site was typed as,
            // which is a widening rather than a different value
            let answered = if produced == ret {
                dest
            } else {
                self.builder.temp(produced.clone())
            };
            self.builder.push(Op::CallNative {
                dest: Some(answered),
                owner: Some(candidate.clone()),
                callee: name.clone(),
                args: direct,
            });
            if answered != dest {
                let widened = self.widen_to_object(Value::Register(answered), &produced);
                self.builder.assign(dest, widened);
            }
            self.builder.terminate(Terminator::Goto(join));
            self.builder.switch_to(next);
        }
        // no candidate matched, so this is where a receiver that is not of its
        // declared class arrives — and the check taken back above is emitted here,
        // unchanged, so that it raises exactly what it would have raised before. a
        // receiver that *did* match an arm never reaches this block and never needed
        // it: its type was proved exactly
        if let Some((narrowing, _)) = deferred_narrowing {
            self.builder.push(narrowing);
        }
        let mut boxed = Vec::with_capacity(args.len());
        for (value, ty) in args.iter().zip(params) {
            let value = value.clone();
            boxed.push(self.widen_to_object(value, ty));
        }
        let answer = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::CallMethod {
            dest: answer,
            receiver: object,
            name,
            args: boxed,
        });
        if ret == RType::OBJECT {
            self.builder.assign(dest, Value::Register(answer));
        } else {
            self.builder.push(Op::Unbox {
                dest,
                src: Value::Register(answer),
                to: ret.clone(),
                proved: false,
                check: None,
            });
        }
        self.builder.terminate(Terminator::Goto(join));
        self.builder.switch_to(join);
        Ok((Value::Register(dest), ret))
    }

    /// the representation a call site hands on, whatever the callee turns out to be
    ///
    /// the checker's type for the call, where an object can be narrowed to it, and
    /// `object` otherwise — or where nothing is asked of the value, see [`Self::unnarrowed`]
    fn call_result_type(&mut self, call: &Expr) -> Lowered<RType> {
        if self.leaves_unnarrowed(call) {
            return Ok(RType::OBJECT);
        }
        let declared = self.peek_type(call)?;
        Ok(if self.narrowable_here(&declared) {
            declared
        } else {
            RType::OBJECT
        })
    }

    /// whether `expr` is a value nothing is asked of — see [`Self::unnarrowed`]
    fn leaves_unnarrowed(&self, expr: &Expr) -> bool {
        self.unnarrowed == Some(expr.range())
    }

    /// `expr` as an object, with nothing asked of what it answers
    fn unnarrowed_object(&mut self, expr: &Expr) -> Lowered<Value> {
        let enclosing = self.unnarrowed.replace(expr.range());
        let lowered = self.expression(expr);
        self.unnarrowed = enclosing;
        let (value, ty) = lowered?;
        Ok(self.widen_to_object(value, &ty))
    }

    /// narrow a boxed call result to the representation the checker says it has
    ///
    /// the call proves nothing, so this is a *checked* unbox — the `arguments`
    /// soundness position, arriving for free
    fn narrow_call_result(&mut self, boxed: RegisterId, call: &Expr) -> Lowered<(Value, RType)> {
        let declared = self.call_result_type(call)?;
        if declared != RType::OBJECT {
            let narrowed = self.builder.temp(declared.clone());
            self.builder.push(Op::Unbox {
                dest: narrowed,
                src: Value::Register(boxed),
                to: declared.clone(),
                proved: false,
                check: None,
            });
            return Ok((Value::Register(narrowed), declared));
        }
        Ok((Value::Register(boxed), RType::OBJECT))
    }

    /// a module global read, narrowed only where the namespace can be trusted to hold the
    /// representation the checker names
    ///
    /// the interpreted definitions run before anything of this module's own is installed,
    /// and the whole module body binds its globals against them — so a name holding an
    /// object of one of this module's own classes holds an instance of the *interpreted*
    /// definition until the module init moves it onto the emitted type. that move is not
    /// always available: a class taking its layout from a base outside the module has no
    /// field table to move through, and one that does can still refuse a particular
    /// instance. either way the name goes on holding an object the emitted type does not
    /// recognise, for the life of the module
    ///
    /// narrowing such a read is then a check that refuses a value the program legitimately
    /// has, and it refuses it under a name that prints the same on both sides:
    /// `typing.Annotated` is one of these, and `annotation_origin is Annotated` inside
    /// `_get_typeddict_qualifiers` raised
    /// `TypeError: expected _TypedCacheSpecialForm, got _TypedCacheSpecialForm`, which is
    /// every `TypedDict(...)` call broken
    ///
    /// so a global whose checker type names one of this module's classes is left an
    /// object, and every use of it takes the path that answers the same for the
    /// interpreted definition's instance and for the emitted type's. no other
    /// representation is affected: `int`, `str`, `list` and the rest are python's own
    /// types, which have no second definition to be confused with
    fn narrow_global_read(&mut self, boxed: RegisterId, name: &Expr) -> Lowered<(Value, RType)> {
        if !self.call_result_type(name)?.instance_classes().is_empty() {
            return Ok((Value::Register(boxed), RType::OBJECT));
        }
        self.narrow_call_result(boxed, name)
    }

    /// a call with a `*` or a `**` in its arguments
    ///
    /// the argument list *is* a tuple display and the keywords *are* a dict display,
    /// so both reuse what the display lowering already does
    fn call_unpacked(&mut self, node: &ast::ExprCall) -> Lowered<(Value, RType)> {
        let callee = self.callable(&node.func)?;
        let (args, args_ty) = self.display(&node.arguments.args, Display::Tuple)?;
        let args = self.widen_to_object(args, &args_ty);
        let kwargs = self.keyword_dict(&node.arguments.keywords, &callee)?;
        let dest = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::CallUnpacked {
            dest,
            callee,
            args,
            kwargs,
        });
        self.narrow_call_result(dest, &Expr::Call(node.clone()))
    }

    /// a call of what `node` calls, subscripted by the type arguments the checker solved
    fn specialized_call(
        &mut self,
        node: &ast::ExprCall,
        arguments: &Expr,
    ) -> Lowered<(Value, RType)> {
        let container = self.callable(&node.func)?;
        let index = self.solved_type(arguments)?;
        let callee = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::GetItem {
            dest: callee,
            container,
            index,
        });
        let callee = Value::Register(callee);
        let dest = self.builder.temp(RType::OBJECT);
        if node.arguments.keywords.is_empty()
            && !node.arguments.args.iter().any(Expr::is_starred_expr)
        {
            let args = node
                .arguments
                .args
                .iter()
                .map(|argument| self.written_value(argument))
                .collect::<Lowered<_>>()?;
            self.builder.push(Op::CallValue { dest, callee, args });
        } else {
            let (args, args_ty) = self.display(&node.arguments.args, Display::Tuple)?;
            let args = self.widen_to_object(args, &args_ty);
            let kwargs = self.keyword_dict(&node.arguments.keywords, &callee)?;
            self.builder.push(Op::CallUnpacked {
                dest,
                callee,
                args,
                kwargs,
            });
        }
        self.narrow_call_result(dest, &Expr::Call(node.clone()))
    }

    /// `expr`, a type expression of the python rather than of the source, as the object it
    /// evaluates to. the checker has no type for any node in it
    fn solved_type(&mut self, expr: &Expr) -> Lowered<Value> {
        let dest = match expr {
            Expr::Name(node) => {
                let name = node.id.to_string();
                if !matches!(self.place(&name), Some(Place::Global { .. }) | None) {
                    return Err(Decline::new(format!(
                        "`{name}`, a type argument the checker solved, is bound by the frame"
                    )));
                }
                let dest = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::LoadGlobal { dest, name });
                dest
            }
            Expr::Attribute(node) => {
                let receiver = self.solved_type(&node.value)?;
                let dest = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::GetAttr {
                    dest,
                    receiver,
                    name: node.attr.to_string(),
                });
                dest
            }
            Expr::Subscript(node) => {
                let container = self.solved_type(&node.value)?;
                let index = self.solved_type(&node.slice)?;
                let dest = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::GetItem {
                    dest,
                    container,
                    index,
                });
                dest
            }
            Expr::Tuple(node) => {
                let items = node
                    .elts
                    .iter()
                    .map(|element| self.solved_type(element))
                    .collect::<Lowered<_>>()?;
                let dest = self.builder.temp(Display::Tuple.rtype());
                self.builder.push(Display::Tuple.build(dest, items));
                dest
            }
            Expr::BinOp(node) if node.op == Operator::BitOr => {
                let lhs = self.solved_type(&node.left)?;
                let rhs = self.solved_type(&node.right)?;
                let dest = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::ObjectBinary {
                    dest,
                    op: BinOp::BitOr,
                    lhs,
                    rhs,
                    mutation: Mutation::Fresh,
                });
                dest
            }
            // a helper that makes the type argument
            Expr::Call(node) if node.arguments.keywords.is_empty() => {
                let callee = self.solved_type(&node.func)?;
                let args = node
                    .arguments
                    .args
                    .iter()
                    .map(|argument| self.solved_type(argument))
                    .collect::<Lowered<_>>()?;
                let dest = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::CallValue { dest, callee, args });
                dest
            }
            literal if literal.is_literal_expr() => {
                let (value, ty) = self.value_expression(literal)?;
                return Ok(self.widen_to_object(value, &ty));
            }
            other => {
                return Err(Decline::new(format!(
                    "`{}` in a type argument the checker solved is not lowered",
                    expression_kind(other)
                )));
            }
        };
        Ok(Value::Register(dest))
    }

    /// the callable a call names, as a value
    ///
    /// a name this frame does not bind is resolved through the module namespace on
    /// every call, which is where a native function's own wrapper lives
    fn callable(&mut self, func: &Expr) -> Lowered<Value> {
        if let Expr::Name(name) = func
            && !self.binds(name.id.as_str())
        {
            let dest = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::LoadGlobal {
                dest,
                name: self.private.bound_as(name.id.as_str()).to_string(),
            });
            return Ok(Value::Register(dest));
        }
        let (value, ty) = self.expression(func)?;
        Ok(self.widen_to_object(value, &ty))
    }

    /// a call's keywords as a dict, with `**` merging another mapping in
    ///
    /// every merge is the call's own rather than a display's, because a call refuses a
    /// keyword it is given twice — whether the first came from a name or an earlier `**`
    fn keyword_dict(
        &mut self,
        keywords: &[ast::Keyword],
        callee: &Value,
    ) -> Lowered<Option<Value>> {
        if keywords.is_empty() {
            return Ok(None);
        }
        let accumulator = self.builder.temp(RType::OBJECT);
        let mut pairs: Vec<Value> = Vec::new();
        let mut started = false;
        for keyword in keywords {
            match &keyword.arg {
                Some(name) => {
                    pairs.push(Value::Str(name.to_string()));
                    let (value, ty) = self.expression(&keyword.value)?;
                    pairs.push(self.widen_to_object(value, &ty));
                }
                None => {
                    let target = if started {
                        self.builder.temp(RType::OBJECT)
                    } else {
                        accumulator
                    };
                    self.builder.push(Op::BuildDict {
                        dest: target,
                        pairs: std::mem::take(&mut pairs),
                    });
                    if started {
                        self.merge_keywords(accumulator, Value::Register(target), callee);
                    }
                    started = true;
                    let (value, ty) = self.expression(&keyword.value)?;
                    let source = self.widen_to_object(value, &ty);
                    self.merge_keywords(accumulator, source, callee);
                }
            }
        }
        if started {
            if !pairs.is_empty() {
                let tail = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::BuildDict { dest: tail, pairs });
                self.merge_keywords(accumulator, Value::Register(tail), callee);
            }
        } else {
            self.builder.push(Op::BuildDict {
                dest: accumulator,
                pairs,
            });
        }
        Ok(Some(Value::Register(accumulator)))
    }

    fn merge_keywords(&mut self, container: RegisterId, source: Value, callee: &Value) {
        let status = self.builder.temp(RType::BIT);
        self.builder.push(Op::MergeKeywords {
            dest: status,
            container: Value::Register(container),
            source,
            callee: callee.clone(),
        });
    }

    /// a comprehension, desugared to an empty container plus a loop that fills it
    ///
    /// the accumulator's method is called through the object protocol, which is
    /// what the interpreter does — so the shape is right and only the speed is
    /// left on the table
    fn comprehension(
        &mut self,
        generators: &[ast::Comprehension],
        kind: &Comprehension<'_>,
    ) -> Lowered<(Value, RType)> {
        // the one place all four forms pass through, which is what makes it the one
        // place that has to record python giving each a frame this does not
        self.comprehensions += 1;
        let lowered = self.comprehension_inner(generators, kind);
        self.comprehensions -= 1;
        lowered
    }

    fn comprehension_inner(
        &mut self,
        generators: &[ast::Comprehension],
        kind: &Comprehension<'_>,
    ) -> Lowered<(Value, RType)> {
        // the accumulator starts empty, with the representation its builder
        // produces
        let accumulator_ty = match kind {
            Comprehension::List(_) => RType::LIST,
            Comprehension::Array(_, element) => RType::Array(Box::new(element.clone())),
            Comprehension::Set(_) | Comprehension::Dict(..) => RType::OBJECT,
        };
        let accumulator = self.builder.temp(accumulator_ty.clone());
        match kind {
            Comprehension::List(_) => self.builder.push(Op::BuildList {
                dest: accumulator,
                items: Vec::new(),
                moves: BTreeSet::new(),
            }),
            Comprehension::Set(_) => self.builder.push(Op::BuildSet {
                dest: accumulator,
                items: Vec::new(),
            }),
            Comprehension::Dict(..) => self.builder.push(Op::BuildDict {
                dest: accumulator,
                pairs: Vec::new(),
            }),
            Comprehension::Array(..) => self.builder.push(Op::ArrayNew {
                dest: accumulator,
                items: Vec::new(),
            }),
        }

        self.comprehension_loop(generators, kind, accumulator, &accumulator_ty)?;
        Ok((Value::Register(accumulator), accumulator_ty))
    }

    /// one `for` of a comprehension, and everything nested inside it
    ///
    /// each level gets its own header, so an `if` guard skips to the *next value of
    /// its own loop* rather than to the outermost one
    /// one generator of an `async for` comprehension clause
    ///
    /// the same machine [`Self::async_for`] is, driving the rest of the
    /// comprehension where the statement form drives a body — including the
    /// parked iterator, because every step of this loop suspends
    fn comprehension_loop_async(
        &mut self,
        generator: &ast::Comprehension,
        rest: &[ast::Comprehension],
        kind: &Comprehension<'_>,
        accumulator: RegisterId,
        accumulator_ty: &RType,
    ) -> Lowered<()> {
        if self.generator.is_none() {
            return Err(Decline::new(
                "an async comprehension outside an async function",
            ));
        }
        // the accumulator has to survive every suspension, which means a field —
        // and a field hands back an `object`, so the register is narrowed back from
        // one on the way out. an unboxed array has no object form at all
        if matches!(accumulator_ty, RType::Array(_)) {
            return Err(Decline::new(
                "an async comprehension cannot build an unboxed array — the accumulator has to \
                 live in a field, and a buffer has no object form",
            ));
        }
        let target = &generator.target;
        let (iterable, iterable_ty) = self.expression(&generator.iter)?;
        let iterable = self.widen_to_object(iterable, &iterable_ty);
        let narrowed = self.element_narrowing(target)?;
        let checked = self.element_check(&generator.iter, &narrowed)?;
        let iterator = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::AsyncIter {
            dest: iterator,
            src: iterable,
            next: false,
        });
        let parked = self.park_iterator(iterator)?;
        // the accumulator is a register, and every step of this loop suspends — so
        // it goes into a field too. `append` mutates in place, so the field keeps
        // pointing at the same object and only the *register* has to be re-read
        let parked_accumulator = self.park_iterator(accumulator)?;

        let header = self.builder.new_block();
        let stepping = self.builder.new_block();
        let stopped = self.builder.new_block();
        let exit = self.builder.new_block();
        self.builder.terminate(Terminator::Goto(header));

        self.builder.switch_to(header);
        let (live, _) = self.read_place(&parked)?;
        let awaitable = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::AsyncIter {
            dest: awaitable,
            src: live,
            next: true,
        });
        self.builder.terminate(Terminator::Goto(stepping));
        self.builder.switch_to(stepping);
        let previous = self.builder.set_error_target(Some(stopped));
        let stepped = self.delegate_value(Value::Register(awaitable), true);
        self.builder.set_error_target(previous);
        let (stepped, stepped_ty) = stepped?;
        let stepped = self.widen_to_object(stepped, &stepped_ty);
        self.restore_accumulator(&parked_accumulator, accumulator, accumulator_ty)?;
        if let Some(checked) = &checked {
            self.check_sound(&stepped, &RType::OBJECT, checked.clone());
        }

        match target {
            Expr::Name(name) => {
                let element_ty = self.peek_type(target)?;
                let value = self.coerce(stepped, &RType::OBJECT, &element_ty)?;
                if let (Value::Register(register), Some(spelling)) = (
                    &value,
                    self.element_check_by_narrowing(&generator.iter, &element_ty),
                ) {
                    self.narrowing_checks(*register, spelling);
                }
                let place = self.binding(name.id.as_str(), &element_ty);
                self.write_place(&place, value, &element_ty)?;
            }
            target => self.assign_to(target, stepped, &RType::OBJECT)?,
        }

        // each `if` guard skips straight back to this loop's header
        for condition in &generator.ifs {
            let cond = self.condition(condition)?;
            let kept = self.builder.new_block();
            self.builder.terminate(Terminator::Branch {
                cond,
                then_block: kept,
                else_block: header,
            });
            self.builder.switch_to(kept);
        }

        self.comprehension_loop(rest, kind, accumulator, accumulator_ty)?;
        self.builder.terminate(Terminator::Goto(header));

        self.builder.switch_to(stopped);
        let exception = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::FetchException { dest: exception });
        let class = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::LoadGlobal {
            dest: class,
            name: "StopAsyncIteration".to_string(),
        });
        let matched = self.builder.temp(RType::BIT);
        self.builder.push(Op::ExceptionMatches {
            dest: matched,
            value: Value::Register(exception),
            class: Value::Register(class),
        });
        let propagate = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(matched),
            then_block: exit,
            else_block: propagate,
        });

        self.builder.switch_to(propagate);
        self.builder.push(Op::Reraise {
            value: Value::Register(exception),
        });
        self.builder.terminate(Terminator::Unreachable);

        self.builder.switch_to(exit);
        self.restore_accumulator(&parked_accumulator, accumulator, accumulator_ty)?;
        Ok(())
    }

    /// read a parked accumulator back into its register, which a suspension left
    /// holding nothing
    fn restore_accumulator(
        &mut self,
        parked: &Place,
        accumulator: RegisterId,
        accumulator_ty: &RType,
    ) -> Lowered<()> {
        let (live, live_ty) = self.read_place(parked)?;
        let value = self.coerce(live, &live_ty, accumulator_ty)?;
        self.builder.assign(accumulator, value);
        Ok(())
    }

    fn comprehension_loop(
        &mut self,
        generators: &[ast::Comprehension],
        kind: &Comprehension<'_>,
        accumulator: RegisterId,
        accumulator_ty: &RType,
    ) -> Lowered<()> {
        let prelude = self.drained_prelude.take();
        let Some((generator, rest)) = generators.split_first() else {
            return self.comprehension_emit(kind, accumulator, accumulator_ty);
        };
        // the caller's context for everything up to the first trip round the loop, and
        // the generator expression's own from there — see `drained_prelude`
        let restore = prelude.map(|(target, inside)| {
            (
                self.builder.set_error_target(target),
                self.builder.in_generator_expression(inside),
            )
        });
        if generator.is_async {
            if let Some((target, inside)) = restore {
                self.builder.set_error_target(target);
                self.builder.in_generator_expression(inside);
            }
            return self.comprehension_loop_async(
                generator,
                rest,
                kind,
                accumulator,
                accumulator_ty,
            );
        }
        let target = &generator.target;

        // `for i in range(n)` gets the same counting loop the statement form gets.
        // driving the iteration protocol here cost a `range` object, an iterator, a
        // `next` and an unbox *per element* — for a loop whose bounds are right there
        if let Expr::Name(name) = target
            && let Some(range) = self.counting_range(&generator.iter)?
        {
            return self.comprehension_counted(
                name,
                range,
                generator,
                rest,
                kind,
                accumulator,
                accumulator_ty,
                restore,
            );
        }

        let (iterable, iterable_ty) = self.expression(&generator.iter)?;
        let boxed = self.widen_to_object(iterable, &iterable_ty);
        let narrowed = self.element_narrowing(target)?;
        let checked = self.element_check(&generator.iter, &narrowed)?;
        let iterator = self.builder.temp(RType::OBJECT);
        let cursor = Some(self.loop_cursor());
        self.builder.push(Op::GetIter {
            dest: iterator,
            src: boxed,
            cursor,
        });

        let element_ty = match target {
            Expr::Name(_) => self.peek_type(target)?,
            _ => RType::OBJECT,
        };
        // the loop variable is only *assigned* each iteration, never incremented in
        // place — so it can be a cell as well as a register
        let item_place = match target {
            Expr::Name(name) => Some(self.binding(name.id.as_str(), &element_ty)),
            _ => None,
        };
        let item = self.builder.temp(element_ty.clone());
        let raw = self.builder.temp(RType::OBJECT);

        let header = self.builder.new_block();
        let body = self.builder.new_block();
        let exit = self.builder.new_block();
        self.builder.terminate(Terminator::Goto(header));
        if let Some((target, inside)) = restore {
            self.builder.set_error_target(target);
            self.builder.in_generator_expression(inside);
        }

        self.builder.switch_to(header);
        self.builder.push(Op::IterNext {
            dest: raw,
            iter: Value::Register(iterator),
            cursor,
        });
        let exhausted = self.builder.temp(RType::BIT);
        self.builder.push(Op::IsNull {
            dest: exhausted,
            src: Value::Register(raw),
        });
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(exhausted),
            then_block: exit,
            else_block: body,
        });

        self.builder.switch_to(body);
        if let Some(checked) = &checked {
            self.check_sound(&Value::Register(raw), &RType::OBJECT, checked.clone());
        }
        match &item_place {
            Some(place) => {
                if self.narrowable_here(&element_ty) {
                    let check = self.element_check_by_narrowing(&generator.iter, &element_ty);
                    self.builder.push(Op::Unbox {
                        dest: item,
                        src: Value::Register(raw),
                        to: element_ty.clone(),
                        proved: false,
                        check,
                    });
                } else {
                    self.builder.assign(item, Value::Register(raw));
                }
                let place = place.clone();
                self.write_place(&place, Value::Register(item), &element_ty)?;
            }
            None => self.assign_to(target, Value::Register(raw), &RType::OBJECT)?,
        }

        // each `if` guard skips straight back to this loop's header
        for condition in &generator.ifs {
            let cond = self.condition(condition)?;
            let kept = self.builder.new_block();
            self.builder.terminate(Terminator::Branch {
                cond,
                then_block: kept,
                else_block: header,
            });
            self.builder.switch_to(kept);
        }

        self.comprehension_loop(rest, kind, accumulator, accumulator_ty)?;
        self.builder.terminate(Terminator::Goto(header));

        self.builder.switch_to(exit);
        Ok(())
    }

    /// a `range` call this frame can count over, when the expression is one — a
    /// computed step is left to the protocol
    fn counting_range(&mut self, iter: &Expr) -> Lowered<Option<CountedRange>> {
        let Expr::Call(call) = iter else {
            return Ok(None);
        };
        let Expr::Name(callee) = call.func.as_ref() else {
            return Ok(None);
        };
        if callee.id.as_str() != "range"
            || self.binds("range")
            || self.native_callees.contains("range")
            || !call.arguments.keywords.is_empty()
        {
            return Ok(None);
        }
        let (start, stop) = match call.arguments.args.as_ref() {
            [stop] => (None, stop),
            [start, stop] => (Some(start), stop),
            _ => return Ok(None),
        };
        // python reads the name before the bounds, and calls whatever it read
        let (callee, genuine) = self.resolve_builtin("range", Wanted::WhereRebound);
        let start = match start {
            None => None,
            Some(start) => Some(self.expression(start)?),
        };
        let stop = self.expression(stop)?;
        Ok(Some(CountedRange {
            callee,
            genuine,
            start,
            stop,
        }))
    }

    /// a comprehension clause over `range`, as a counting loop while `range` is the
    /// builtin and the iteration protocol over what the call answered otherwise
    #[expect(
        clippy::too_many_arguments,
        reason = "one clause of a comprehension needs all of its context"
    )]
    fn comprehension_counted(
        &mut self,
        name: &ast::ExprName,
        range: CountedRange,
        generator: &ast::Comprehension,
        rest: &[ast::Comprehension],
        kind: &Comprehension<'_>,
        accumulator: RegisterId,
        accumulator_ty: &RType,
        restore: Option<(Option<BlockId>, bool)>,
    ) -> Lowered<()> {
        let CountedRange {
            callee,
            genuine,
            start,
            stop,
        } = range;
        let target = self.binding_register(name.id.as_str(), &RType::INT)?;
        // a later clause may bind the same name, so the counter is no name of the
        // program's — see [`Self::for_statement`]
        let counter = self.builder.temp(RType::INT);
        let bound = self
            .builder
            .local(format!("$stop{}", self.contexts), RType::INT);
        self.contexts += 1;
        let iterator = self.builder.temp(RType::OBJECT);

        let counting = self.builder.new_block();
        let protocol = self.builder.new_block();
        let header = self.builder.new_block();
        let next = self.builder.new_block();
        let bind = self.builder.new_block();
        let body = self.builder.new_block();
        let step = self.builder.new_block();
        let count = self.builder.new_block();
        let exit = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(genuine),
            then_block: counting,
            else_block: protocol,
        });

        self.builder.switch_to(counting);
        let first = match &start {
            None => Value::Int(0),
            Some((value, ty)) => self.coerce(value.clone(), ty, &RType::INT)?,
        };
        let first = self.range_bound(first);
        let last = self.coerce(stop.0.clone(), &stop.1, &RType::INT)?;
        let last = self.range_bound(last);
        self.store(counter, first, &RType::INT)?;
        self.store(bound, last, &RType::INT)?;
        // each way writes what only the other reads as well, because nothing that checks
        // the function can see the two never cross
        self.builder.push(Op::Box {
            dest: iterator,
            src: Value::None,
        });
        self.builder.terminate(Terminator::Goto(header));

        self.builder.switch_to(protocol);
        self.store(bound, Value::Int(0), &RType::INT)?;
        let mut args = Vec::with_capacity(2);
        if let Some((value, ty)) = start {
            args.push(self.widen_to_object(value, &ty));
        }
        args.push(self.widen_to_object(stop.0, &stop.1));
        let iterable = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::CallValue {
            dest: iterable,
            callee,
            args,
        });
        self.builder.push(Op::GetIter {
            dest: iterator,
            src: Value::Register(iterable),
            cursor: None,
        });
        self.builder.terminate(Terminator::Goto(next));
        if let Some((target, inside)) = restore {
            self.builder.set_error_target(target);
            self.builder.in_generator_expression(inside);
        }

        self.builder.switch_to(header);
        let more = self.builder.temp(RType::BIT);
        self.builder.push(Op::IntCompare {
            dest: more,
            op: by_ir::ops::CmpOp::Lt,
            lhs: Value::Register(counter),
            rhs: Value::Register(bound),
        });
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(more),
            then_block: body,
            else_block: exit,
        });

        self.builder.switch_to(next);
        let raw = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::IterNext {
            dest: raw,
            iter: Value::Register(iterator),
            cursor: None,
        });
        let exhausted = self.builder.temp(RType::BIT);
        self.builder.push(Op::IsNull {
            dest: exhausted,
            src: Value::Register(raw),
        });
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(exhausted),
            then_block: exit,
            else_block: bind,
        });

        self.builder.switch_to(bind);
        let item = self.builder.temp(RType::INT);
        self.builder.push(Op::Unbox {
            dest: item,
            src: Value::Register(raw),
            to: RType::INT,
            proved: false,
            check: None,
        });
        self.store(counter, Value::Register(item), &RType::INT)?;
        self.builder.terminate(Terminator::Goto(body));

        self.builder.switch_to(body);
        self.store(target, Value::Register(counter), &RType::INT)?;
        for condition in &generator.ifs {
            let cond = self.condition(condition)?;
            let kept = self.builder.new_block();
            self.builder.terminate(Terminator::Branch {
                cond,
                then_block: kept,
                else_block: step,
            });
            self.builder.switch_to(kept);
        }
        self.comprehension_loop(rest, kind, accumulator, accumulator_ty)?;
        self.builder.terminate(Terminator::Goto(step));

        self.builder.switch_to(step);
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(genuine),
            then_block: count,
            else_block: next,
        });

        self.builder.switch_to(count);
        self.builder.push(Op::IntBinary {
            dest: counter,
            op: BinOp::Add,
            lhs: Value::Register(counter),
            rhs: Value::Int(1),
            mutation: Mutation::Fresh,
        });
        self.builder.terminate(Terminator::Goto(header));

        self.builder.switch_to(exit);
        Ok(())
    }

    /// the innermost body of a comprehension: one element into the accumulator
    fn comprehension_emit(
        &mut self,
        kind: &Comprehension<'_>,
        accumulator: RegisterId,
        accumulator_ty: &RType,
    ) -> Lowered<()> {
        match kind {
            Comprehension::Array(element, wanted) => {
                let (value, ty) = self.expression(element)?;
                let value = self.coerce(value, &ty, wanted)?;
                let status = self.builder.temp(RType::BIT);
                self.builder.push(Op::ArrayPush {
                    dest: status,
                    array: Value::Register(accumulator),
                    value,
                    length: None,
                });
            }
            Comprehension::List(element) | Comprehension::Set(element) => {
                let (value, ty) = self.expression(element)?;
                let value = self.widen_to_object(value, &ty);
                let receiver = self.widen_to_object(Value::Register(accumulator), accumulator_ty);
                let discard = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::CallMethod {
                    dest: discard,
                    receiver,
                    name: match kind {
                        Comprehension::Set(_) => "add".to_string(),
                        _ => "append".to_string(),
                    },
                    args: vec![value],
                });
            }
            Comprehension::Dict(key, element) => {
                let (key, key_ty) = self.expression(key)?;
                let key = self.widen_to_object(key, &key_ty);
                let (value, value_ty) = self.expression(element)?;
                let value = self.widen_to_object(value, &value_ty);
                let discard = self.builder.temp(RType::BIT);
                self.builder.push(Op::SetItem {
                    dest: discard,
                    container: Value::Register(accumulator),
                    index: key,
                    value,
                });
            }
        }
        Ok(())
    }

    /// every element of a display, boxed
    fn boxed_elements(&mut self, elements: &[Expr]) -> Lowered<Vec<Value>> {
        let mut items = Vec::with_capacity(elements.len());
        for element in elements {
            let (value, ty) = self.expression(element)?;
            items.push(self.widen_to_object(value, &ty));
        }
        Ok(items)
    }

    /// a list, set or tuple display
    ///
    /// with no `*` this is one build op. with one, the display is built in runs and
    /// each star *extends* it — which is the method the container already has, so
    /// nothing here needs an op of its own
    fn display(&mut self, elements: &[Expr], kind: Display) -> Lowered<(Value, RType)> {
        self.display_of(elements, kind, Self::written_value)
    }

    /// [`Self::display`], with each element lowered by `element`
    fn display_of(
        &mut self,
        elements: &[Expr],
        kind: Display,
        element: fn(&mut Self, &Expr) -> Lowered<Value>,
    ) -> Lowered<(Value, RType)> {
        if !elements.iter().any(Expr::is_starred_expr) {
            let items = elements
                .iter()
                .map(|expr| element(self, expr))
                .collect::<Lowered<Vec<Value>>>()?;
            let dest = self.builder.temp(kind.rtype());
            self.builder.push(kind.build(dest, items));
            return Ok((Value::Register(dest), kind.rtype()));
        }

        // a tuple is built as a list and converted, because a tuple cannot be
        // extended in place
        let building = match kind {
            Display::Tuple => Display::List,
            other => other,
        };
        let accumulator = self.builder.temp(building.rtype());
        let mut run: Vec<&Expr> = Vec::new();
        let mut started = false;
        for written in elements {
            match written {
                Expr::Starred(starred) => {
                    self.flush_run(accumulator, &run, building, &mut started, element)?;
                    run.clear();
                    let source = element(self, &starred.value)?;
                    if started {
                        self.extend(accumulator, source, building);
                    } else {
                        // the first piece *is* the accumulator, once it is a fresh
                        // container of the right kind rather than the source itself
                        self.builder.push(building.build(accumulator, Vec::new()));
                        started = true;
                        self.extend(accumulator, source, building);
                    }
                }
                other => run.push(other),
            }
        }
        self.flush_run(accumulator, &run, building, &mut started, element)?;

        if matches!(kind, Display::Tuple) {
            let dest = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::ToTuple {
                dest,
                src: Value::Register(accumulator),
            });
            return Ok((Value::Register(dest), RType::OBJECT));
        }
        Ok((Value::Register(accumulator), kind.rtype()))
    }

    /// a run of plain elements between two stars, appended in one go
    fn flush_run(
        &mut self,
        accumulator: RegisterId,
        run: &[&Expr],
        kind: Display,
        started: &mut bool,
        element: fn(&mut Self, &Expr) -> Lowered<Value>,
    ) -> Lowered<()> {
        if !*started {
            let items = run
                .iter()
                .map(|written| element(self, written))
                .collect::<Lowered<Vec<Value>>>()?;
            self.builder.push(kind.build(accumulator, items));
            *started = true;
            return Ok(());
        }
        if run.is_empty() {
            return Ok(());
        }
        let items = run
            .iter()
            .map(|written| element(self, written))
            .collect::<Lowered<Vec<Value>>>()?;
        let piece = self.builder.temp(kind.rtype());
        self.builder.push(kind.build(piece, items));
        self.extend(accumulator, Value::Register(piece), kind);
        Ok(())
    }

    /// merge `source` into a display under construction
    fn extend(&mut self, container: RegisterId, source: Value, kind: Display) {
        let status = self.builder.temp(RType::BIT);
        let container = self.widen_to_object(Value::Register(container), &kind.rtype());
        self.builder.push(Op::Extend {
            dest: status,
            container,
            source,
            mapping: matches!(kind, Display::Dict),
        });
    }

    /// a dict display, where `**` merges another mapping in
    fn dict_display(&mut self, items: &[ast::DictItem]) -> Lowered<(Value, RType)> {
        let accumulator = self.builder.temp(RType::OBJECT);
        let mut pairs: Vec<Value> = Vec::new();
        let mut started = false;
        for item in items {
            match &item.key {
                Some(key) => {
                    let (key, key_ty) = self.expression(key)?;
                    pairs.push(self.widen_to_object(key, &key_ty));
                    let (value, value_ty) = self.expression(&item.value)?;
                    pairs.push(self.widen_to_object(value, &value_ty));
                }
                None => {
                    let target = if started {
                        self.builder.temp(RType::OBJECT)
                    } else {
                        accumulator
                    };
                    self.builder.push(Op::BuildDict {
                        dest: target,
                        pairs: std::mem::take(&mut pairs),
                    });
                    if started {
                        self.extend(accumulator, Value::Register(target), Display::Dict);
                    }
                    started = true;
                    let (value, ty) = self.expression(&item.value)?;
                    let source = self.widen_to_object(value, &ty);
                    self.extend(accumulator, source, Display::Dict);
                }
            }
        }
        if started {
            if !pairs.is_empty() {
                let tail = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::BuildDict { dest: tail, pairs });
                self.extend(accumulator, Value::Register(tail), Display::Dict);
            }
        } else {
            self.builder.push(Op::BuildDict {
                dest: accumulator,
                pairs,
            });
        }
        Ok((Value::Register(accumulator), RType::OBJECT))
    }

    /// an f-string: each literal part and each interpolation, concatenated
    fn fstring(&mut self, node: &ast::ExprFString) -> Lowered<(Value, RType)> {
        let mut accumulated: Option<Value> = None;

        let append = |lowering: &mut Self, part: Value, acc: &mut Option<Value>| {
            *acc = Some(match acc.take() {
                None => part,
                Some(previous) => {
                    let dest = lowering.builder.temp(RType::STR);
                    lowering.builder.push(Op::StrConcat {
                        dest,
                        lhs: previous,
                        rhs: part,
                        consumes_lhs: false,
                        concatenation: Concatenation::Join,
                    });
                    Value::Register(dest)
                }
            });
        };

        for part in &node.value {
            match part {
                ast::FStringPartRef::Literal(literal) => {
                    let text = Value::Str(literal.value.to_string());
                    append(self, text, &mut accumulated);
                }
                ast::FStringPartRef::FString(fstring) => {
                    for element in &fstring.elements {
                        match element {
                            ast::InterpolatedStringElement::Literal(literal) => {
                                let text = Value::Str(literal.value.to_string());
                                append(self, text, &mut accumulated);
                            }
                            ast::InterpolatedStringElement::Interpolation(interpolation) => {
                                let rendered = self.interpolation(interpolation)?;
                                append(self, rendered, &mut accumulated);
                            }
                        }
                    }
                }
            }
        }

        // an empty f-string is the empty string
        let value = accumulated.unwrap_or_else(|| Value::Str(String::new()));
        // the result must be a register, because the caller may store it
        match value {
            Value::Register(_) => Ok((value, RType::STR)),
            immediate => {
                let dest = self.builder.temp(RType::STR);
                self.builder.assign(dest, immediate);
                Ok((Value::Register(dest), RType::STR))
            }
        }
    }

    /// one `{...}` inside an f-string
    fn interpolation(&mut self, node: &ast::InterpolatedElement) -> Lowered<Value> {
        let (value, ty) = self.expression(&node.expression)?;
        let value = self.widen_to_object(value, &ty);

        // a spec is itself an f-string, so a `{width}` inside one is an ordinary
        // interpolation — the same lowering, one level down
        let spec = match &node.format_spec {
            None => None,
            Some(spec) => {
                let mut accumulated: Option<Value> = None;
                for element in &spec.elements {
                    let piece = match element {
                        ast::InterpolatedStringElement::Literal(literal) => {
                            Value::Str(literal.value.to_string())
                        }
                        ast::InterpolatedStringElement::Interpolation(inner) => {
                            self.interpolation(inner)?
                        }
                    };
                    accumulated = Some(match accumulated {
                        None => piece,
                        Some(prefix) => {
                            let dest = self.builder.temp(RType::STR);
                            self.builder.push(Op::StrConcat {
                                dest,
                                lhs: prefix,
                                rhs: piece,
                                consumes_lhs: false,
                                concatenation: Concatenation::Join,
                            });
                            Value::Register(dest)
                        }
                    });
                }
                Some(accumulated.unwrap_or_else(|| Value::Str(String::new())))
            }
        };
        let conversion = match node.conversion {
            // `{x=}` renders the *repr*, unless a conversion or a format spec says
            // otherwise — which is what makes it a debugging form
            ast::ConversionFlag::None if node.debug_text.is_some() && spec.is_none() => {
                Conversion::Repr
            }
            ast::ConversionFlag::None => Conversion::None,
            ast::ConversionFlag::Str => Conversion::Str,
            ast::ConversionFlag::Repr => Conversion::Repr,
            ast::ConversionFlag::Ascii => Conversion::Ascii,
        };

        let dest = self.builder.temp(RType::STR);
        self.builder.push(Op::Format {
            dest,
            value,
            spec,
            conversion,
        });
        // `{x=}` emits the source text before the value, spacing and all
        let Some(debug) = &node.debug_text else {
            return Ok(Value::Register(dest));
        };
        let joined = self.builder.temp(RType::STR);
        self.builder.push(Op::StrConcat {
            dest: joined,
            lhs: Value::Str(normalize_newlines(debug.as_str()).into_owned()),
            rhs: Value::Register(dest),
            consumes_lhs: false,
            concatenation: Concatenation::Join,
        });
        Ok(Value::Register(joined))
    }

    /// `receiver.name`
    /// an attribute an `extension` supplies is not on the receiver at runtime
    ///
    /// an extension member — the user's own, or one of the prelude's, which is where
    /// the grapheme string surface lives — is rewritten by the transpiler into a call
    /// to a module-level backing function. nothing rewrites it here, so the attribute
    /// read stands as written and finds nothing: `values.second()` raises
    /// `AttributeError` off a plain `list`
    fn refuse_extension_member(&self, node: &ast::ExprAttribute) -> Lowered<()> {
        if self.model.resolves_through_extension(node) {
            return Err(Decline::new(format!(
                "`{}` is supplied by an `extension`, and the receiver does not carry it at runtime",
                node.attr
            )));
        }
        Ok(())
    }

    fn attribute(&mut self, node: &ast::ExprAttribute) -> Lowered<(Value, RType)> {
        self.refuse_extension_member(node)?;
        let (receiver, receiver_ty) = self.expression(&node.value)?;

        // a receiver whose class the compiler emitted reads the field directly:
        // one load at a compile-time offset, no hash lookup and no descriptor
        let name = self.attribute_name(&node.attr);
        if let RType::Instance { class, .. } = &receiver_ty
            && let Some((owner, held)) = self.field_home(class, &name)
        {
            let class = class.clone();
            return Ok(self.field_read(receiver, &receiver_ty, &class, owner, &held));
        }

        // a `@property` this module lowered a getter for is called outright. the
        // descriptor protocol arrives at this very body — by way of a lookup on the type,
        // a `property` object and a call through its `fget` — and it boxes the answer on
        // the way back, where the direct call hands it over in the representation the
        // body already holds it in. see [`Lowering::property_half`] for what licenses it
        if let RType::Instance { class, .. } = &receiver_ty
            && let Some((owner, symbol, _, ret)) = self.property_half(class, &name, Half::Get)
        {
            let class = class.clone();
            self.licence_holds(&receiver, &class, &name, LicenceKind::Accessor);
            let dest = self.builder.temp(ret.clone());
            self.builder.push(Op::CallNative {
                dest: Some(dest),
                owner: Some(owner),
                callee: symbol,
                args: vec![receiver],
            });
            return Ok((Value::Register(dest), ret));
        }

        // the same call on a class another one extends, behind the test that says the
        // receiver is not one of those others and the pair still stands
        if let RType::Instance { class, .. } = &receiver_ty
            && let Some((owner, symbol, _, ret)) =
                self.guarded_property_half(class, &name, Half::Get)
            && (ret == RType::OBJECT || self.narrowable_here(&ret))
        {
            let class = class.clone();
            return Ok(self.guarded_property_read(
                receiver,
                &receiver_ty,
                &class,
                owner,
                symbol,
                &name,
                ret,
            ));
        }

        // every other name on an emitted instance still goes out through the dynamic
        // form, because the type is where a method and a class-level constant live and
        // the lookup finds them there. these two are the exception: `__dict__` stands for
        // a namespace an emitted instance does not have, and `__weakref__` for support a
        // type spec does not add, so neither is anywhere to be found — the read raises
        // where the interpreted class answered. `multiprocessing.dummy.Namespace` reads
        // its own `__dict__`, and `tkinter.Event` reads one in `__repr__`
        if let RType::Instance { class, .. } = &receiver_ty
            && self.layouts.contains_key(class)
            && matches!(name.as_str(), "__dict__" | "__weakref__")
        {
            return Err(Decline::new(format!(
                "`{name}` is read off a `{class}`, and an emitted instance is its layout with nothing behind it"
            )));
        }

        let receiver = self.widen_to_object(receiver, &receiver_ty);
        let dest = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::GetAttr {
            dest,
            receiver,
            name,
        });
        self.narrow_call_result(dest, &Expr::Attribute(node.clone()))
    }

    /// `__class__` read in a frame written inside the body of `owner`, which python
    /// answers out of a cell holding the class the `def` is written in — the class the
    /// `class` statement made, whatever the receiver's own class is and however the
    /// function is bound. a nested function and a comprehension close over the same cell
    fn class_cell(&mut self, owner: String) -> Lowered<(Value, RType)> {
        if !self.layouts.contains_key(&owner) {
            return Err(Decline::new(format!(
                "`__class__` names `{owner}`, which this module does not emit a type for"
            )));
        }
        let dest = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::LoadClass { dest, class: owner });
        Ok((Value::Register(dest), RType::OBJECT))
    }

    /// `super()`, as the `super(__class__, <slot zero>)` python's compiler writes
    ///
    /// the class is named by identity rather than through the namespace: a class
    /// decorator replaces the namespace entry, and python's `__class__` cell holds
    /// the class the `class` statement made either way
    fn zero_argument_super(&mut self) -> Lowered<(Value, RType)> {
        if self.comprehensions > 0 {
            return Err(Decline::new(
                "a `super()` in a comprehension reads that comprehension's own frame, which only python 3.12 and later fold into the method's",
            ));
        }
        let zero = match &self.zero_super {
            Ok(zero) => zero,
            Err(reason) => return Err(Decline::new(*reason)),
        };
        let owner = zero.owner.clone();
        let Some(place) = self.place(&zero.receiver) else {
            return Err(Decline::new(
                "a `super()` with no arguments needs a receiver this frame still holds",
            ));
        };
        // python fills the two arguments in only for the builtin `super`, and calls
        // anything else the name resolves to with none
        let (callee, genuine) = self.resolve_builtin("super", Wanted::Always);
        let dest = self.builder.temp(RType::OBJECT);
        let filled = self.builder.new_block();
        let bare = self.builder.new_block();
        let join = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(genuine),
            then_block: filled,
            else_block: bare,
        });

        self.builder.switch_to(filled);
        let (receiver, receiver_ty) = self.read_place(&place)?;
        let receiver = self.widen_to_object(receiver, &receiver_ty);
        let class = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::LoadClass {
            dest: class,
            class: owner,
        });
        let answer = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::CallValue {
            dest: answer,
            callee: callee.clone(),
            args: vec![Value::Register(class), receiver],
        });
        self.builder.assign(dest, Value::Register(answer));
        self.builder.terminate(Terminator::Goto(join));

        self.builder.switch_to(bare);
        let answer = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::CallValue {
            dest: answer,
            callee,
            args: Vec::new(),
        });
        self.builder.assign(dest, Value::Register(answer));
        self.builder.terminate(Terminator::Goto(join));

        self.builder.switch_to(join);
        Ok((Value::Register(dest), RType::OBJECT))
    }

    /// `a < b < c` — each operand evaluated once, and short-circuiting
    fn chained_condition(&mut self, node: &ast::ExprCompare) -> Lowered<Value> {
        self.types.type_test(node)?;
        let result = self.builder.temp(RType::BIT);
        let join = self.builder.new_block();

        let mut left = self.expression(node.first_operand())?;
        for (index, (op, right)) in node.ops.iter().zip(node.comparators()).enumerate() {
            let right = self.expression(right)?;
            let bit = self.emit_compare(*op, left.clone(), right.clone())?;
            self.builder.assign(result, bit);

            // every link but the last short-circuits on a false result
            if index + 1 < node.ops.len() {
                let next = self.builder.new_block();
                self.builder.terminate(Terminator::Branch {
                    cond: Value::Register(result),
                    then_block: next,
                    else_block: join,
                });
                self.builder.switch_to(next);
            }
            left = right;
        }
        self.builder.terminate(Terminator::Goto(join));
        self.builder.switch_to(join);
        Ok(Value::Register(result))
    }

    /// `a < b < c` as a value: `a < b and b < c`, with `b` evaluated once — so the answer
    /// is the first link's answer that is false, or the last link's
    fn chained_compare(&mut self, node: &ast::ExprCompare) -> Lowered<(Value, RType)> {
        self.types.type_test(node)?;
        let result_ty = self.representation_of(&Expr::Compare(node.clone()))?;
        let result = self.builder.temp(result_ty.clone());
        let join = self.builder.new_block();

        let mut left = self.expression(node.first_operand())?;
        for (index, (op, right)) in node.ops.iter().zip(node.comparators()).enumerate() {
            let right = self.expression(right)?;
            let (answer, answer_ty) =
                self.compare_value_of(*op, left.clone(), right.clone(), None, None)?;
            let stored = self.coerce(answer.clone(), &answer_ty, &result_ty)?;
            self.builder.assign(result, stored);

            // every link but the last short-circuits on a false result
            if index + 1 < node.ops.len() {
                let truth = self.truthy(answer, &answer_ty);
                let next = self.builder.new_block();
                self.builder.terminate(Terminator::Branch {
                    cond: truth,
                    then_block: next,
                    else_block: join,
                });
                self.builder.switch_to(next);
            }
            left = right;
        }
        self.builder.terminate(Terminator::Goto(join));
        self.builder.switch_to(join);
        Ok((Value::Register(result), result_ty))
    }

    /// the builtins whose answer is about the frame that called them
    ///
    /// a compiled function pushes no python frame, so each of these reads whatever
    /// frame happens to be underneath — which is the caller's, in another module
    /// entirely. left as ordinary calls they are silent wrong answers rather than
    /// errors: `globals().get("marker")` answered `None` for a name the module plainly
    /// binds, `globals()["x"] = 1` bound `x` in the caller instead, and `locals()`
    /// handed back the caller's whole namespace.
    ///
    /// `globals()` is the one with a compiled answer, because the namespace it asks
    /// for is this module's own and the extension already holds it — see
    /// [`Op::ModuleDict`]. the rest have none: a compiled frame's locals are
    /// registers, several of them not even objects, so there is no dict to build and
    /// the function is left to its interpreted definition.
    ///
    /// `Ok(None)` where the call is an ordinary one after all, and the lowering below
    /// carries on with it
    fn frame_reading(
        &mut self,
        node: &ast::ExprCall,
        name: &str,
    ) -> Lowered<Option<(Value, RType)>> {
        if !matches!(
            name,
            "globals" | "locals" | "vars" | "dir" | "eval" | "exec"
        ) {
            return Ok(None);
        }
        // a name this frame binds is a value of its own and never a builtin. that is
        // the cheap half of the question, so it is asked before the resolution
        if self.binds(name) {
            return Ok(None);
        }
        let env = &self.model.program_environment();
        if !is_builtin_function(self.db, env, self.model, &node.func, name) {
            return Ok(None);
        }
        match name {
            // `globals()` and `locals()` take nothing at all, so a call carrying
            // arguments is a `TypeError` python has to raise rather than a namespace
            // question — and the interpreted definition raises it with python's wording
            "globals" if node.arguments.is_empty() => {
                let (callee, genuine) = self.resolve_builtin("globals", Wanted::WhereRebound);
                let dest = self.builder.temp(RType::OBJECT);
                let native = self.builder.new_block();
                let called = self.builder.new_block();
                let join = self.builder.new_block();
                self.builder.terminate(Terminator::Branch {
                    cond: Value::Register(genuine),
                    then_block: native,
                    else_block: called,
                });
                self.builder.switch_to(native);
                let namespace = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::ModuleDict { dest: namespace });
                self.builder.assign(dest, Value::Register(namespace));
                self.builder.terminate(Terminator::Goto(join));
                self.builder.switch_to(called);
                let answer = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::CallValue {
                    dest: answer,
                    callee,
                    args: Vec::new(),
                });
                self.builder.assign(dest, Value::Register(answer));
                self.builder.terminate(Terminator::Goto(join));
                self.builder.switch_to(join);
                Ok(Some((Value::Register(dest), RType::OBJECT)))
            }
            // `vars(x)` is `x.__dict__` and `dir(x)` is that object's names; only the
            // argumentless spellings are about a frame
            "vars" | "dir" if !node.arguments.is_empty() => Ok(None),
            "eval" | "exec" if self.given_a_namespace(node) => Ok(None),
            "eval" | "exec" => Err(Decline::new(format!(
                "`{name}` with no namespace of its own runs in the calling frame's, and a compiled function pushes none"
            ))),
            _ => Err(Decline::new(format!(
                "`{name}()` answers about the calling frame, and a compiled function pushes none"
            ))),
        }
    }

    /// whether `eval`/`exec` was handed a namespace to run the code in
    ///
    /// python defaults the `globals` argument to the *calling* frame's namespace, and
    /// writing `None` there means the same thing — so nothing short of a value that
    /// cannot be `None` settles it, and a `dict` is what the checker proves
    fn given_a_namespace(&self, node: &ast::ExprCall) -> bool {
        // a `*` earlier in the call moves every position after it, so which argument
        // fills `globals` is not knowable here and the answer has to be no
        if node.arguments.args.iter().any(Expr::is_starred_expr) {
            return false;
        }
        let env = &self.model.program_environment();
        node.arguments
            .find_argument_value("globals", 1)
            .and_then(|argument| argument.inferred_type(self.model))
            .and_then(|ty| ty.nominal_class_name(self.db, env))
            == Some("dict")
    }

    /// a call to a standard-library function whose answer is about the frame of
    /// whoever called it
    ///
    /// the same defect [`Self::frame_reading`] covers, one step further out. a compiled
    /// function pushes no python frame, so each of these starts its walk one frame
    /// beyond where the source meant, and the answer is about some other module's stack
    /// while looking exactly like it was about this one's. measured on 3.13, with the
    /// walking call in a compiled function and its caller interpreted:
    ///
    /// | written                     | compiled            | interpreted                    |
    /// | --------------------------- | ------------------- | ------------------------------ |
    /// | `sys._getframe().f_code`    | the caller's        | this function's                |
    /// | `inspect.stack()`           | 2 entries           | 3 entries, this function first |
    /// | `inspect.currentframe()`    | the caller's        | this function's                |
    /// | `traceback.extract_stack()` | 2 entries           | 3 entries                      |
    /// | `traceback.format_stack()`  | 2 entries           | 3 entries                      |
    /// | `sys._getframemodulename()` | the caller's module | this module                    |
    ///
    /// nothing is raised and nothing is printed for any of them, which puts them on the
    /// worst rung there is: a decline costs a compiled function, and this costs a wrong
    /// answer that nothing marks as one.
    ///
    /// `warnings.warn` walks frames on this one's behalf and is the exception. the frame
    /// it blames is counted back from its own caller, so the count starts one frame
    /// further out than the source meant and lands somewhere else entirely: what a
    /// warning names as its origin decides both the `file:line` it prints and, through
    /// that frame's `__name__`, whether the filters show it at all.
    /// `urllib.request.URLopener.__init__` warns with `stacklevel=3` and the compiled
    /// leg printed nothing, because the frame three back was no longer python's. that
    /// one missing frame is filled in rather than refused, at every stack level — see
    /// [`Self::a_warning`], which is where the shapes that are still refused are listed.
    ///
    /// what is still uncovered is the walk a *callee* does on this frame's behalf
    /// without saying so. `logging` is the one that is measured: `log.warning('…')`
    /// reaches `Logger.findCaller`, and the record it builds carries the caller's
    /// `funcName` and `lineno` rather than this function's. declining every call to a
    /// logging method to reach it would cost a great deal of the corpus for a defect
    /// confined to a record's metadata, so it is left. `collections.namedtuple` reads
    /// `__module__` off its caller in the same way, and diverges only where the compiled
    /// function's own caller is in another module.
    ///
    /// `Ok(None)` where the call is an ordinary one after all, and the lowering below
    /// carries on with it
    fn a_frame_walk(&mut self, node: &ast::ExprCall) -> Lowered<Option<(Value, RType)>> {
        let env = &self.model.program_environment();
        // identity, not spelling. what the call *writes* settles nothing:
        // `from sys import _getframe as grab` reaches the very same function, and so
        // does a local that was assigned it. the written-name filter this used to open
        // with let both of those through and compiled them. asking the type instead
        // sees every route to the function, and costs no parse of its own — each
        // module lookup it makes is memoized
        if let Some(called) = node.func.inferred_type(self.model)
            && let Some((module, name)) = FRAME_WALKERS.iter().find(|(module, name)| {
                ty_python_semantic::basedpython_module_symbol(self.db, env, module, name)
                    == Some(called)
            })
        {
            return Err(Decline::new(format!(
                "`{module}.{name}()` answers about the frame that called it, and a compiled function pushes none"
            )));
        }
        let written = match node.func.as_ref() {
            Expr::Attribute(attribute) => attribute.attr.as_str(),
            Expr::Name(name) => name.id.as_str(),
            _ => return Ok(None),
        };
        // `warn` keeps a syntactic filter of its own: telling the real one apart reads
        // the file its definition is written in, which parses that module, and that is
        // not worth doing for every call in the unit
        if written != "warn" {
            return Ok(None);
        }
        let Some(defined) = defined_as(self.db, env, self.model, &node.func, written) else {
            return Ok(None);
        };
        // `warn` is a name a great many modules bind to something of their own, so the
        // one that walks frames is told apart by where it is written rather than by how
        // the call spells it
        if Some(defined) != warnings_warn_file(self.db, env) {
            return Ok(None);
        }
        self.a_warning(node).map(Some)
    }

    /// record a weak reference taken of what may be an instance this module lays out
    ///
    /// most emitted classes keep a weak-reference list, as python's do, and a weak
    /// reference of one of their instances is simply made. the ones that cannot where python
    /// can — a layout standing on a base from outside the module, see
    /// [`ModuleIr::keeps_weak_references`] — raise `TypeError` where python hands back a
    /// reference, and which classes those are is only settled once the module is built. so
    /// this answers nothing: it records what [`prune_unbuildable`] asks.
    ///
    /// an argument this frame can already see as an emitted instance — an
    /// `RType::Instance` is exactly that, because a class from outside the module maps
    /// to a plain object — is recorded by its class.
    ///
    /// where it cannot see one, the value still reached this frame from somewhere, and
    /// the frame that sent it is where the answer is. `logging` is the shape:
    /// `Handler.__init__` calls `_addHandlerRef(self)`, whose body writes the
    /// `weakref.ref` a whole function away from the receiver it would raise over. so the
    /// frame is marked instead, and [`prune_unbuildable`] carries the refusal back to
    /// every caller in this module that hands it an instance of such a class.
    ///
    /// a caller in *another* module is out of that reach, and so is one that reaches
    /// this frame through a value rather than by its name
    ///
    /// and where the value's own type says no instance of ours can be standing behind
    /// it, there is nothing for a caller to be blamed for and the frame is left alone.
    /// `multiprocessing.queues` is the shape: `Queue._start_thread` writes
    /// `weakref.ref(self._thread)`, and a `threading.Thread` is not a `Queue`
    fn a_weak_reference(&mut self, node: &ast::ExprCall) {
        let written = match node.func.as_ref() {
            Expr::Attribute(attribute) => attribute.attr.as_str(),
            Expr::Name(name) => name.id.as_str(),
            _ => return,
        };
        // a syntactic filter first, for the reason [`Self::a_frame_walk`] gives: the
        // namespace lookup below parses the module it answers out of
        if !matches!(written, "ref" | "proxy") {
            return;
        }
        // and identity, not spelling: `ref` is a name a great many modules bind to
        // something of their own
        let env = &self.model.program_environment();
        if node.func.inferred_type(self.model)
            != ty_python_semantic::basedpython_weakref_symbol(self.db, env, written)
        {
            return;
        }
        let Some(referent) = node.arguments.args.first() else {
            return;
        };
        let held = match referent {
            Expr::Name(name) => match self.place(name.id.as_str()) {
                Some(Place::Register(id)) => self.register_type(id).ok(),
                _ => None,
            },
            _ => None,
        };
        let emitted = match held {
            Some(RType::Instance { class, .. }) => Some(class),
            _ => match self.peek_type(referent) {
                Ok(RType::Instance { class, .. }) => Some(class),
                _ => None,
            },
        };
        if let Some(class) = emitted {
            self.builder.weakly_references(&class);
            return;
        }
        if !self.could_be_one_of_ours(referent) {
            return;
        }
        self.builder.takes_a_weak_reference();
    }

    /// whether an instance of a class this module lays out could be standing where
    /// `expr` is read
    ///
    /// this is a question about the *place*, not about what happens to be in it: the
    /// mapper answers [`RType::Instance`] only where the type names one of these
    /// classes outright, and a value of one reaches a place typed as anything it is
    /// assignable to. so every class the module writes is asked whether an instance of
    /// it fits here, and a `self._thread` declared `threading.Thread | None` answers no
    /// for all of them while a parameter with no annotation at all answers yes for
    /// every one — gradual is assignable to everything.
    ///
    /// anything the question cannot be put to answers yes, because refusing is the safe
    /// direction: an expression with no inferred type, a `class` statement with no class
    /// type behind it, and a layout whose `class` statement this walk never reached
    fn could_be_one_of_ours(&self, expr: &Expr) -> bool {
        let env = &self.model.program_environment();
        let Some(place) = expr.inferred_type(self.model) else {
            return true;
        };
        let mut asked = 0usize;
        for stmt in walk(self.suite) {
            let Stmt::ClassDef(class) = stmt else {
                continue;
            };
            if !self.layouts.contains_key(class.name.as_str()) {
                continue;
            }
            asked += 1;
            let Some(instance) = ty_python_semantic::basedpython_class_type(self.model, class)
                .and_then(|ty| ty.basedpython_instance_of(self.db, env))
            else {
                return true;
            };
            if instance.is_assignable_to(self.db, env, place) {
                return true;
            }
        }
        asked != self.layouts.count()
    }

    /// `warnings.warn(...)` lowered into the call it would have made once it had
    /// counted the frames
    ///
    /// `warn`'s whole use for a frame is to fill in four things: the file and line the
    /// warning is reported at, the `__name__` of the module to blame, and that module's
    /// `__warningregistry__`. the count starts at this function's own frame, which is
    /// the one frame a compiled function does not have — so at a stack level of one all
    /// four are known here, the first two when the module is built and the other two
    /// from the module namespace at the call, and above one the runtime counts the rest
    /// from the frame this function would have stood on. `warn_explicit` takes exactly
    /// those four either way. see `By_Warn` in the runtime for both walks and for the
    /// argument handling that has to match `warn`'s own.
    ///
    /// a compiled function further down the stack is a frame python would have counted
    /// and this walk cannot see. a caller in this module is turned down for that in
    /// `prune_unbuildable`, which is the same reach the decline of this call used to
    /// have; one that reaches this function through a value, or from another module, is
    /// a frame nothing here can see — and declining this call never answered that
    /// either, because the interpreted definition it would fall back to loses the same
    /// frames below it. `inspect.stack` and `namedtuple` reading `__module__` off their
    /// caller land short in the same way.
    ///
    /// a stack level above one written in a *class body* used to be refused as well,
    /// and for a reason that was not about frames: a method's decline is what keeps its
    /// class interpreted, so lowering one puts a whole class under the compiler for the
    /// first time. what that first re-costing turned up was `logging.Handler()` raising
    /// over a weak reference taken through a helper and `fileinput.FileInput()` raising
    /// over `sys.flags` — two defects of their own, both since fixed, and neither a
    /// warning defect. so the refusal is gone and what a class body writes is lowered
    /// like anything else.
    ///
    /// what is refused is refused for its own reason:
    ///
    ///   - a computed `stacklevel` decides how far the walk goes, and the runtime
    ///     helper takes a written one
    ///   - `skip_file_prefixes` walks past files by name, which is a second rule on top
    ///     of the one the helper reproduces
    ///   - `source` is what `warn` hands `warn_explicit` for `tracemalloc` to hang a
    ///     traceback off, and the public `warn_explicit` entry point takes none
    ///   - a `*` or `**` in the call, or an argument this does not know the name of,
    ///     leaves which value is which unsettled
    fn a_warning(&mut self, node: &ast::ExprCall) -> Lowered<(Value, RType)> {
        // a `*` or a `**` moves every argument after it, so which one fills which
        // parameter is not knowable here
        if node.arguments.args.iter().any(Expr::is_starred_expr)
            || node.arguments.keywords.iter().any(|kw| kw.arg.is_none())
        {
            return Err(Decline::new(
                "`warnings.warn` with a spread argument does not say which value is its `stacklevel`",
            ));
        }
        // `warn` takes four positionally and `skip_file_prefixes` by keyword only. a
        // call outside that shape is one python raises for, which its interpreted
        // definition does with python's own wording
        if node.arguments.args.len() > 4 {
            return Err(Decline::new(
                "`warnings.warn` takes at most four positional arguments",
            ));
        }
        for keyword in &node.arguments.keywords {
            let named = keyword.arg.as_ref().map(ast::Identifier::as_str);
            if !matches!(
                named,
                Some("message" | "category" | "stacklevel" | "source" | "skip_file_prefixes")
            ) {
                return Err(Decline::new(
                    "`warnings.warn` was given an argument it does not take",
                ));
            }
        }
        // zero and negatives are held at one, which is what `warn`'s own walk does with
        // them: it steps back `stacklevel - 1` frames and never fewer than none
        //
        // a level beyond `i32` is held at the largest one the runtime helper takes,
        // which walks off the end of the stack exactly as the written one would
        let stacklevel = match node.arguments.find_argument_value("stacklevel", 2) {
            Some(written) => match literal_int(written) {
                Some(level) => u32::try_from(level.clamp(1, i64::from(i32::MAX))).unwrap_or(1),
                None => {
                    return Err(Decline::new(
                        "`warnings.warn` needs its `stacklevel` written out to say how far the walk goes",
                    ));
                }
            },
            None => 1,
        };
        // even an *empty* one, and even though an empty one changes nothing about the
        // walk: the keyword was added in 3.12, so on 3.11 writing it at all is a
        // `TypeError` — and a lowering that quietly accepted it would answer where
        // python raised
        if node.arguments.find_keyword("skip_file_prefixes").is_some() {
            return Err(Decline::new(
                "`warnings.warn` with `skip_file_prefixes` walks past files by name, which the written-out walk does not do",
            ));
        }
        if let Some(source) = node.arguments.find_argument_value("source", 3)
            && !source.is_none_literal_expr()
        {
            return Err(Decline::new(
                "`warnings.warn` with a `source` needs the private `warn_explicit`, which takes one",
            ));
        }
        let Some(message) = node.arguments.find_argument_value("message", 0) else {
            return Err(Decline::new("`warnings.warn` was given no message"));
        };

        let (message, message_ty) = self.expression(message)?;
        let message = self.widen_to_object(message, &message_ty);
        let category = match node.arguments.find_argument_value("category", 1) {
            Some(written) => {
                let (value, ty) = self.expression(written)?;
                Some(self.widen_to_object(value, &ty))
            }
            None => None,
        };
        let dest = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::Warn {
            dest,
            message,
            category,
            stacklevel,
            offset: node.range().start().to_u32(),
        });
        Ok((Value::Register(dest), RType::OBJECT))
    }

    fn call(&mut self, node: &ast::ExprCall) -> Lowered<(Value, RType)> {
        // `super()` with no arguments is not an ordinary call: python's own compiler
        // fills the two arguments in from the frame. a compiled method has no frame,
        // but the compiler knows both — so it fills them in here instead. a shadowed
        // `super` is left alone, because python resolves the name like any other and
        // whatever it finds is called with the nought arguments written
        if let Expr::Name(callee) = node.func.as_ref()
            && callee.id.as_str() == "super"
            && node.arguments.is_empty()
            && !self.native_callees.contains("super")
            && !self.binds("super")
        {
            return self.zero_argument_super();
        }
        if let Some(arguments) = self.rewrites.specialized(node.func.range()) {
            return self.specialized_call(node, arguments);
        }
        // the builtins that answer about the *calling* frame, asked ahead of every
        // path below so that `exec(*argv)` reaches it too — see [`Self::frame_reading`]
        if let Expr::Name(callee) = node.func.as_ref()
            && let Some(handled) = self.frame_reading(node, callee.id.as_str())?
        {
            return Ok(handled);
        }
        if let Some(handled) = self.a_frame_walk(node)? {
            return Ok(handled);
        }
        self.a_weak_reference(node);
        // a `*` or a `**` in the arguments means the binding happens at runtime, so
        // the arguments become a tuple and a dict and python does the binding
        if node.arguments.args.iter().any(Expr::is_starred_expr)
            || node.arguments.keywords.iter().any(|kw| kw.arg.is_none())
        {
            return self.call_unpacked(node);
        }
        // keywords the compiler cannot bind here — a method, a name the unit does not
        // own, or one a decorator rebound to a signature this unit never saw — are
        // bound by python, from a tuple and a dict
        if !node.arguments.keywords.is_empty()
            && !matches!(node.func.as_ref(), Expr::Name(name)
                if self.native_callees.contains(name.id.as_str())
                    && !self.decorated.contains(name.id.as_str()))
        {
            return self.call_unpacked(node);
        }
        if let Expr::Attribute(attribute) = node.func.as_ref() {
            return self.method_call(node, attribute);
        }
        // a callee that is not a name is just a value: evaluate it and call through it
        let Expr::Name(callee) = node.func.as_ref() else {
            let (callee, callee_ty) = self.expression(&node.func)?;
            let callee = self.widen_to_object(callee, &callee_ty);
            let mut args = Vec::with_capacity(node.arguments.args.len());
            for argument in &node.arguments.args {
                let (value, ty) = self.expression(argument)?;
                args.push(self.widen_to_object(value, &ty));
            }
            let dest = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::CallValue { dest, callee, args });
            return self.narrow_call_result(dest, &Expr::Call(node.clone()));
        };
        let name = callee.id.as_str();

        // `len` has a direct lowering, so it is not a call at all — unless the name
        // is shadowed, by a module-level definition *or* by anything this frame
        // binds. a parameter called `len` is not the builtin
        if name == "len"
            && !self.native_callees.contains("len")
            && !self.binds("len")
            && node.arguments.keywords.is_empty()
        {
            return self.len_call(node);
        }

        if DRAINING_BUILTINS.contains(&name)
            && !self.native_callees.contains(name)
            && !self.binds(name)
            && node.arguments.keywords.is_empty()
            && let [Expr::Generator(generator)] = node.arguments.args.as_ref()
            && closures::lowers_as_a_generator(generator)
        {
            return self.drained_generator_expression(node, name, generator);
        }

        // a closure this frame made itself is called at its native entry point: the
        // environment is in a register right here, so there is nothing to look up
        // and nothing to box
        if let Some(environment) = &self.environment
            && environment.ready.contains(name)
            && let Some(signature) = self
                .methods
                .get(&environment.class)
                .and_then(|table| table.get(name))
            && signature.params.len() == node.arguments.args.len() + 1
        {
            let owner = environment.class.clone();
            let env = environment.register;
            let params: Vec<RType> = signature
                .params
                .iter()
                .skip(1)
                .map(|(_, rtype)| rtype.clone())
                .collect();
            let ret = signature.ret.clone();
            let mut args = Vec::with_capacity(params.len() + 1);
            args.push(Value::Register(env));
            for (argument, param) in node.arguments.args.iter().zip(&params) {
                let (value, ty) = self.expression(argument)?;
                args.push(self.coerce(value, &ty, param)?);
            }
            let dest = self.builder.temp(ret.clone());
            self.builder.push(Op::CallNative {
                dest: Some(dest),
                owner: Some(owner),
                callee: name.to_string(),
                args,
            });
            return Ok((Value::Register(dest), ret));
        }

        // a name this frame *has* — a parameter, a local, or a capture — is a value,
        // and calling it must read that value. resolving it as a global instead
        // raised `NameError` for every callable held in one
        if self.binds(name) {
            let (callee, callee_ty) = self.expression(&node.func)?;
            let callee = self.widen_to_object(callee, &callee_ty);
            let mut args = Vec::with_capacity(node.arguments.args.len());
            for argument in &node.arguments.args {
                let (value, ty) = self.expression(argument)?;
                args.push(self.widen_to_object(value, &ty));
            }
            let dest = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::CallValue { dest, callee, args });
            return self.narrow_call_result(dest, &Expr::Call(node.clone()));
        }

        // constructing a class this module emits is an allocation and a call to its
        // own `__init__`, not a trip out through the module namespace
        if let Some(constructed) = self.construct(name, node)? {
            return Ok(constructed);
        }

        // a name the unit does not own is resolved and called the way the
        // interpreter would, with everything boxed on both sides. a call the native
        // entry cannot take goes the same way, and reaches the deferring boundary.
        //
        // a *decorated* one goes the same way for a different reason: the name holds
        // what the decorator returned, and the native entry is what it was handed.
        // reaching it directly would skip the decorator entirely — which is a wrong
        // answer rather than a missed optimization
        if !self.native_callees.contains(name)
            || self.decorated.contains(name)
            || self.defers_call(name, node)
        {
            // whatever the call names by keyword has to go with it. a keyword call to
            // anything *but* a native callee was sent to python's own binding further
            // up, so the only one that arrives here is a native callee this defers —
            // and the positional-only call below would drop the keywords silently,
            // leaving the callee to fall back on its own defaults. `ast.literal_eval`
            // calls `parse(source, mode='eval')`, and `parse` has a computed default,
            // so the deferred call reached `parse` in `exec` mode and every literal
            // came back a `Module` the converter refused
            if !node.arguments.keywords.is_empty() {
                return self.call_unpacked(node);
            }
            // python reads what it calls before the arguments, which is a difference
            // where the read is what imports it
            let imported = if !node.arguments.args.is_empty() && self.lazily_bound.contains(name) {
                Some(self.callable(&node.func)?)
            } else {
                None
            };
            let mut args = Vec::with_capacity(node.arguments.args.len());
            for argument in &node.arguments.args {
                let (value, ty) = self.expression(argument)?;
                args.push(self.widen_to_object(value, &ty));
            }
            let dest = self.builder.temp(RType::OBJECT);
            if let Some(callee) = imported {
                self.builder.push(Op::CallValue { dest, callee, args });
                return self.narrow_call_result(dest, &Expr::Call(node.clone()));
            }
            self.builder.push(Op::CallPython {
                dest,
                callee: self.private.bound_as(name).to_string(),
                args,
            });

            return self.narrow_call_result(dest, &Expr::Call(node.clone()));
        }

        self.native_call(node, name, Delivery::Called)
    }

    /// `list(x for x in xs)`, or the same handed to one of the other builtins that drain
    /// what they are given before they answer
    ///
    /// while the name is the builtin the generator would be run to its end at once, so
    /// the loop its frame would run is run here instead and the builtin is handed the
    /// list — which for `list` is the answer itself. two things keep that the same
    /// program: the name is read before anything else, as python reads it, and a
    /// `StopIteration` leaving the loop becomes the `RuntimeError` a generator's frame
    /// makes of one. where the name holds anything else it is handed the generator
    fn drained_generator_expression(
        &mut self,
        node: &ast::ExprCall,
        name: &str,
        generator: &ast::ExprGenerator,
    ) -> Lowered<(Value, RType)> {
        let builds_the_answer = name == "list";
        let (callee, genuine) = self.resolve_builtin(
            name,
            if builds_the_answer {
                Wanted::WhereRebound
            } else {
                Wanted::Always
            },
        );
        let dest = self.builder.temp(RType::OBJECT);
        let at_once = self.builder.new_block();
        let handed_over = self.builder.new_block();
        let join = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(genuine),
            then_block: at_once,
            else_block: handed_over,
        });

        self.builder.switch_to(at_once);
        let leaving = self.builder.new_block();
        let drained = self.builder.new_block();
        let previous = self.builder.set_error_target(Some(leaving));
        let around = self.builder.in_generator_expression(true);
        // python evaluates the first iterable and takes its iterator where the generator
        // expression is written, before the generator's frame exists, so what that raises
        // is raised in this frame: no `<genexpr>` entry in its traceback, and a
        // `StopIteration` not made into a `RuntimeError`
        self.drained_prelude = Some((previous, around));
        let built = self.comprehension(&generator.generators, &Comprehension::List(&generator.elt));
        self.drained_prelude = None;
        if built.is_ok() {
            self.builder.terminate(Terminator::Goto(drained));
        }
        self.builder.in_generator_expression(around);
        self.builder.set_error_target(previous);
        let (list, list_ty) = built?;
        self.builder.switch_to(leaving);
        let exception = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::FetchException { dest: exception });
        self.builder.push(Op::LeaveGenerator {
            value: Value::Register(exception),
        });
        self.builder.terminate(Terminator::Unreachable);
        self.builder.switch_to(drained);
        let list = self.widen_to_object(list, &list_ty);
        if builds_the_answer {
            self.builder.assign(dest, list);
        } else {
            self.builder.push(Op::CallValue {
                dest,
                callee: callee.clone(),
                args: vec![list],
            });
        }
        self.builder.terminate(Terminator::Goto(join));

        self.builder.switch_to(handed_over);
        let (made, _) = self.generator_expression(generator)?;
        self.builder.push(Op::CallValue {
            dest,
            callee,
            args: vec![made],
        });
        self.builder.terminate(Terminator::Goto(join));

        self.builder.switch_to(join);
        self.narrow_call_result(dest, &Expr::Call(node.clone()))
    }

    /// whether `name` still resolves to the interpreter's own builtin, and what it
    /// resolves to
    ///
    /// python reads the name before it evaluates anything the call is handed, so this
    /// comes first. `wanted` says where the object itself is read: a use in a loop that
    /// only calls it where it is not the builtin reads it only there, so the native
    /// path pays for the test and nothing else, and holds `None` in its place
    fn resolve_builtin(&mut self, name: &str, wanted: Wanted) -> (Value, RegisterId) {
        let callee = self.builder.temp(RType::OBJECT);
        if wanted == Wanted::Always {
            self.builder.push(Op::LoadGlobal {
                dest: callee,
                name: name.to_string(),
            });
        }
        let genuine = self.builder.temp(RType::BIT);
        self.builder.push(Op::BuiltinStands {
            dest: genuine,
            name: name.to_string(),
        });
        if wanted == Wanted::Always {
            return (Value::Register(callee), genuine);
        }
        let builtin = self.builder.new_block();
        let rebound = self.builder.new_block();
        let resolved = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(genuine),
            then_block: builtin,
            else_block: rebound,
        });
        self.builder.switch_to(builtin);
        self.builder.push(Op::Box {
            dest: callee,
            src: Value::None,
        });
        self.builder.terminate(Terminator::Goto(resolved));
        self.builder.switch_to(rebound);
        self.builder.push(Op::LoadGlobal {
            dest: callee,
            name: name.to_string(),
        });
        self.builder.terminate(Terminator::Goto(resolved));
        self.builder.switch_to(resolved);
        (Value::Register(callee), genuine)
    }

    /// `len(x)` on a name that resolves to a builtin statically: read directly while
    /// it still is the builtin, and called otherwise
    fn len_call(&mut self, node: &ast::ExprCall) -> Lowered<(Value, RType)> {
        let [argument] = node.arguments.args.as_ref() else {
            return Err(Decline::new("`len` takes exactly one argument"));
        };
        // python reads `len` before the argument, and calls what it read even if the
        // argument rebinds the name. reading a name this frame binds runs nothing, so
        // there the object can be read where it is called, and the builtin's path is
        // left with the test alone — which is what a loop guard pays every trip
        let inert = matches!(argument, Expr::Name(name) if self.binds(name.id.as_str()));
        let (early, genuine) = if inert {
            let genuine = self.builder.temp(RType::BIT);
            self.builder.push(Op::BuiltinStands {
                dest: genuine,
                name: "len".to_string(),
            });
            (None, genuine)
        } else {
            let (callee, genuine) = self.resolve_builtin("len", Wanted::WhereRebound);
            (Some(callee), genuine)
        };
        let (value, ty) = self.expression(argument)?;
        let call = Expr::Call(node.clone());
        let site = self.call_result_type(&call)?;
        let dest = self.builder.temp(site.clone());
        let native = self.builder.new_block();
        let called = self.builder.new_block();
        let join = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(genuine),
            then_block: native,
            else_block: called,
        });

        self.builder.switch_to(native);
        let length = self.builder.temp(RType::INT);
        // an array knows its own length, and it is a field read rather than a call
        // into the object protocol
        if matches!(ty, RType::Array(_)) {
            self.builder.push(Op::ArrayLen {
                dest: length,
                array: value.clone(),
            });
        } else {
            let boxed = self.widen_to_object(value.clone(), &ty);
            self.builder.push(Op::Len {
                dest: length,
                src: boxed,
            });
        }
        let answer = self.coerce(Value::Register(length), &RType::INT, &site)?;
        self.builder.assign(dest, answer);
        self.builder.terminate(Terminator::Goto(join));

        self.builder.switch_to(called);
        // a list held as a buffer has no list object to hand over, and building one
        // would be a copy, which a `len` of its own could tell apart — so this refuses,
        // loudly, rather than calling it with a different list
        if matches!(ty, RType::Array(_)) {
            self.builder.push(Op::RaiseStandard {
                error: StandardError::RuntimeError,
                message: "`len` no longer names the builtin, and this compiled function holds \
                          the list as an unboxed buffer it cannot hand to anything else"
                    .to_string(),
            });
            self.builder.terminate(Terminator::Unreachable);
            self.builder.switch_to(join);
            return Ok((Value::Register(dest), site));
        }
        let callee = match early {
            Some(callee) => callee,
            None => {
                let callee = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::LoadGlobal {
                    dest: callee,
                    name: "len".to_string(),
                });
                Value::Register(callee)
            }
        };
        let boxed = self.widen_to_object(value, &ty);
        let result = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::CallValue {
            dest: result,
            callee,
            args: vec![boxed],
        });
        let (answer, _) = self.narrow_call_result(result, &call)?;
        self.builder.assign(dest, answer);
        self.builder.terminate(Terminator::Goto(join));

        self.builder.switch_to(join);
        Ok((Value::Register(dest), site))
    }

    /// a call that reaches a definition in this same unit at its native entry point
    ///
    /// the arguments are bound here rather than at runtime: the callee's signature says
    /// which parameter each one fills, what representation it has to arrive in, and
    /// which of the ones left over have a default to stand in.
    ///
    /// `name` is the entry to reach, which is not always the name that was written —
    /// an [unboxed edition](lower_array_edition) and the [direct edition](
    /// lower_direct_edition) of a coroutine are both other spellings of the same
    /// definition
    fn native_call(
        &mut self,
        node: &ast::ExprCall,
        name: &str,
        delivery: Delivery,
    ) -> Lowered<(Value, RType)> {
        let env = &self.model.program_environment();
        // a caller already holding buffers reaches the callee's unboxed edition, which
        // takes them as they are. anything else — a list from python, a name that is
        // not a buffer here — goes to the boxed one, where the coercion below would
        // otherwise have to build a buffer per call
        // the widest edition every one of whose buffers this caller already holds. by
        // width, because a callee may have an edition per element type and one whose
        // signature is a subset would leave a buffer boxed for no reason
        let holds = |signature: &ArraySignature| -> bool {
            signature.iter().all(|(index, rtype)| {
                node.arguments.args.get(*index).is_some_and(|argument| {
                    matches!(argument, Expr::Name(argument)
                    if self.locals.get(argument.id.as_str()).is_some_and(|id| {
                        self.builder.register_type(*id) == Some(rtype)
                    }))
                })
            })
        };
        let chosen = self
            .arrays
            .get(name)
            .into_iter()
            .flatten()
            .filter(|signature| holds(signature))
            .max_by_key(|signature| signature.len())
            .map(|signature| edition_name(name, signature))
            .filter(|edition| self.signatures.contains_key(edition));
        let name = chosen.as_deref().unwrap_or(name);

        let ty = node
            .inferred_type(self.model)
            .ok_or_else(|| Decline::new("a call has no inferred type"))?;
        // the *callee's* return representation, not the checker's type of the call:
        // a native call reads back exactly what the C function returns, and the two
        // part company for a function that never returns at all
        let result_ty = match self.signatures.get(name) {
            Some(signature) => signature.ret.clone(),
            None => map_type(self.db, env, ty)?,
        };

        // the callee's parameter representations, so each argument is coerced rather
        // than assumed to match — a cell read hands back an `object` where the callee
        // may want an unboxed int
        let params: Vec<RType> = self
            .signatures
            .get(name)
            .map(|signature| {
                signature
                    .params
                    .iter()
                    .map(|(_, rtype)| rtype.clone())
                    .collect()
            })
            .unwrap_or_default();
        // a keyword argument goes to the position its *name* has in the callee's
        // signature, and an unsupplied parameter takes its default. the signature is
        // right here, so this is a lookup rather than a runtime bind
        let (names, defaults) = match self.signatures.get(name) {
            Some(signature) => (
                signature
                    .params
                    .iter()
                    .map(|(name, _)| name.clone())
                    .collect::<Vec<_>>(),
                signature.defaults.clone(),
            ),
            None => (Vec::new(), Vec::new()),
        };

        // a variadic callee takes its extra positionals as a tuple and its unmatched
        // keywords as a dict, both built here — so its body sees the same ordinary
        // objects it sees when python calls it
        let (vararg, kwarg) = self
            .signatures
            .get(name)
            .map_or((false, false), |signature| {
                (signature.vararg, signature.kwarg)
            });
        let (posonly, kwonly) = self
            .signatures
            .get(name)
            .map_or((0, 0), |signature| (signature.posonly, signature.kwonly));
        let packed_count = usize::from(vararg) + usize::from(kwarg);
        let named = names.len().saturating_sub(packed_count);
        // a keyword-only parameter is one nothing positional reaches
        let positional_limit = named.saturating_sub(kwonly);

        // a callee whose signature is unknown *declined*, and the pruner will decline
        // this caller too — with a reason that names the callee, which is more use
        // than an arity complaint about a signature nobody has
        if self.signatures.get(name).is_none() {
            let mut args = Vec::with_capacity(node.arguments.args.len());
            for arg in &node.arguments.args {
                let (value, _) = self.expression(arg)?;
                args.push(value);
            }
            let dest = self.builder.temp(result_ty.clone());
            self.builder.push(Op::CallNative {
                dest: Some(dest),
                owner: None,
                callee: name.to_string(),
                args,
            });
            return Ok((Value::Register(dest), result_ty));
        }

        // python reads the name before it evaluates anything the call is handed, and
        // calls what it read even where an argument rebinds the name. so the question of
        // whether the native entry may stand in for the function object comes first, and
        // the object itself is read only where it may not — see [`Op::FunctionStands`]
        let guarded = match node.func.as_ref() {
            Expr::Name(written)
                if !self.bind_functions_early
                    && self.native_callees.contains(written.id.as_str()) =>
            {
                let resolved = self.builder.temp(RType::OBJECT);
                self.builder.push(Op::ResolveFunction {
                    dest: resolved,
                    name: written.id.to_string(),
                });
                Some((resolved, written.id.to_string()))
            }
            _ => None,
        };

        // every argument once, in the order python evaluates them, before either arm
        // decides what to make of it
        let mut positional: Vec<(Value, RType)> = Vec::with_capacity(node.arguments.args.len());
        for arg in &node.arguments.args {
            positional.push(self.expression(arg)?);
        }
        let mut keyworded: Vec<(String, Value, RType)> = Vec::new();
        for keyword in &node.arguments.keywords {
            // a `**` keyword never reaches here: the whole call goes through
            // [`Self::call_unpacked`] instead
            let Some(keyword_name) = &keyword.arg else {
                continue;
            };
            let (value, ty) = self.expression(&keyword.value)?;
            keyworded.push((keyword_name.to_string(), value, ty));
        }

        let dest = self.builder.temp(result_ty.clone());
        let Some((resolved, written)) = guarded else {
            let args = self.bind_native_arguments(
                name,
                &params,
                &names,
                &defaults,
                (vararg, kwarg),
                (posonly, positional_limit),
                &positional,
                &keyworded,
            )?;
            self.builder.push(Op::CallNative {
                dest: Some(dest),
                owner: None,
                callee: name.to_string(),
                args,
            });
            return Ok((Value::Register(dest), result_ty));
        };

        let stands = self.builder.temp(RType::BIT);
        self.builder.push(Op::FunctionStands {
            dest: stands,
            src: Value::Register(resolved),
            name: written.clone(),
        });
        let native = self.builder.new_block();
        let called = self.builder.new_block();
        let join = self.builder.new_block();
        self.builder.terminate(Terminator::Branch {
            cond: Value::Register(stands),
            then_block: native,
            else_block: called,
        });

        self.builder.switch_to(native);
        let args = self.bind_native_arguments(
            name,
            &params,
            &names,
            &defaults,
            (vararg, kwarg),
            (posonly, positional_limit),
            &positional,
            &keyworded,
        )?;
        let answer = self.builder.temp(result_ty.clone());
        self.builder.push(Op::CallNative {
            dest: Some(answer),
            owner: None,
            callee: name.to_string(),
            args,
        });
        self.builder.assign(dest, Value::Register(answer));
        self.builder.terminate(Terminator::Goto(join));

        self.builder.switch_to(called);
        // a list held as a buffer has no list object to hand over, and building one
        // would be a copy the function under the name could tell apart from the list
        // python would have passed — so this refuses, loudly, as a rebound `len` does
        if positional
            .iter()
            .map(|(_, ty)| ty)
            .chain(keyworded.iter().map(|(_, _, ty)| ty))
            .any(|ty| matches!(ty, RType::Array(_)))
        {
            self.builder.push(Op::RaiseStandard {
                error: StandardError::RuntimeError,
                message: format!(
                    "`{written}` no longer names the function this module compiled, and this \
                     compiled function holds a list it passes as an unboxed buffer it \
                     cannot hand to anything else"
                ),
            });
            self.builder.terminate(Terminator::Unreachable);
            self.builder.switch_to(join);
            return Ok((Value::Register(dest), result_ty));
        }
        let callee = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::FunctionCallee {
            dest: callee,
            src: Value::Register(resolved),
            name: written,
        });
        let mut boxed: Vec<Value> = positional
            .iter()
            .map(|(value, ty)| self.widen_to_object(value.clone(), ty))
            .collect();
        let mut keywords = Vec::with_capacity(keyworded.len());
        for (keyword_name, value, ty) in &keyworded {
            keywords.push(keyword_name.clone());
            boxed.push(self.widen_to_object(value.clone(), ty));
        }
        let result = self.builder.temp(RType::OBJECT);
        self.builder.push(Op::CallThrough {
            dest: result,
            callee: Value::Register(callee),
            args: boxed,
            keywords,
        });
        // the entry a direct `await` reaches runs the coroutine's body to its end, so
        // what the function under the name hands back has to be awaited in its place
        let (answer, answer_ty) = match delivery {
            Delivery::Called => (Value::Register(result), RType::OBJECT),
            Delivery::Awaited => self.delegate_value(Value::Register(result), true)?,
        };
        let answer = self.widen_to_object(answer, &answer_ty);
        let answer = self.narrow_answer(answer, &result_ty)?;
        self.builder.assign(dest, answer);
        self.builder.terminate(Terminator::Goto(join));

        self.builder.switch_to(join);
        Ok((Value::Register(dest), result_ty))
    }

    /// what a function object answered, in the representation its native entry would
    /// have answered in
    ///
    /// the checked narrowing a call's result gets anywhere else, and for a tuple held in
    /// registers the unpacking an assignment to a target list makes, each slot narrowed
    /// the same way
    fn narrow_answer(&mut self, answer: Value, to: &RType) -> Lowered<Value> {
        let RType::Tuple(slots) = to else {
            return self.coerce(answer, &RType::OBJECT, to);
        };
        let objects: Box<[RType]> = vec![RType::OBJECT; slots.len()].into();
        let unpacked = self.builder.temp(RType::Tuple(objects));
        self.builder.push(Op::Unpack {
            dest: unpacked,
            src: answer,
            starred: None,
        });
        let mut items = Vec::with_capacity(slots.len());
        for (index, slot) in slots.iter().enumerate() {
            let item = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::TupleGet {
                dest: item,
                src: Value::Register(unpacked),
                index,
            });
            items.push(self.narrow_answer(Value::Register(item), slot)?);
        }
        let built = self.builder.temp(to.clone());
        self.builder.push(Op::TupleBuild {
            dest: built,
            items,
            moves: BTreeSet::new(),
        });
        Ok(Value::Register(built))
    }

    /// the argument list a native entry takes, from arguments already evaluated
    ///
    /// a keyword goes to the position its name has in the callee's signature, an
    /// unsupplied parameter takes its default, and whatever a variadic callee takes as
    /// extra is packed into the tuple and the dict its body expects
    #[expect(
        clippy::too_many_arguments,
        reason = "the halves of one signature, taken apart once by the caller"
    )]
    fn bind_native_arguments(
        &mut self,
        name: &str,
        params: &[RType],
        names: &[String],
        defaults: &[Option<Value>],
        (vararg, kwarg): (bool, bool),
        (posonly, positional_limit): (usize, usize),
        positional: &[(Value, RType)],
        keyworded: &[(String, Value, RType)],
    ) -> Lowered<Vec<Value>> {
        let packed_count = usize::from(vararg) + usize::from(kwarg);
        let named = names.len().saturating_sub(packed_count);
        let mut slots: Vec<Option<Value>> = vec![None; params.len().max(names.len())];
        let mut extra_positional: Vec<Value> = Vec::new();
        let mut extra_keywords: Vec<Value> = Vec::new();
        for (index, (value, ty)) in positional.iter().enumerate() {
            if index >= positional_limit {
                if !vararg {
                    return Err(Decline::new("too many arguments for the callee"));
                }
                extra_positional.push(self.widen_to_object(value.clone(), ty));
                continue;
            }
            let value = match params.get(index) {
                Some(param) => self.coerce(value.clone(), ty, param)?,
                None => value.clone(),
            };
            match slots.get_mut(index) {
                Some(slot) => *slot = Some(value),
                None => return Err(Decline::new("too many arguments for the callee")),
            }
        }
        for (keyword_name, value, ty) in keyworded {
            // a positional-only parameter is not reachable by name
            let position = names
                .iter()
                .take(named)
                .position(|param| param == keyword_name)
                .filter(|index| *index >= posonly);
            let Some(index) = position else {
                // a `**kwargs` parameter takes it; without one it is an error
                if !kwarg {
                    return Err(Decline::new(format!(
                        "`{name}` has no parameter `{keyword_name}`"
                    )));
                }
                let value = self.widen_to_object(value.clone(), ty);
                // the name goes into the dict as the literal it is. a register
                // holding it would be filled from the module's interned string on
                // every call, so a keyword passed in a loop retained and released
                // one object per trip for the sake of a name that never changes
                extra_keywords.push(Value::Str(keyword_name.clone()));
                extra_keywords.push(value);
                continue;
            };
            if slots.get(index).is_some_and(Option::is_some) {
                return Err(Decline::new(format!(
                    "`{name}` got two values for `{keyword_name}`"
                )));
            }
            let value = match params.get(index) {
                Some(param) => self.coerce(value.clone(), ty, param)?,
                None => value.clone(),
            };
            slots[index] = Some(value);
        }

        let mut args = Vec::with_capacity(slots.len());
        for (index, slot) in slots.into_iter().enumerate().take(named) {
            match slot.or_else(|| defaults.get(index).cloned().flatten()) {
                Some(value) => {
                    // a supplied argument is coerced above; an *unsupplied* one is the
                    // same argument, and the parameter's representation is the callee's
                    // either way. a bare `length=0` reaching an unannotated parameter is
                    // a tagged integer arriving where a `PyObject *` is declared
                    let from = match &value {
                        Value::Register(id) => Some(self.register_type(*id)?),
                        other => other.immediate_type(),
                    };
                    let value = match (params.get(index), from) {
                        (Some(param), Some(ty)) => self.coerce(value, &ty, param)?,
                        _ => value,
                    };
                    args.push(value);
                }
                None => {
                    let missing = names.get(index).cloned().unwrap_or_default();
                    return Err(Decline::new(format!(
                        "`{name}` needs an argument for `{missing}`"
                    )));
                }
            }
        }
        if vararg {
            let dest = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::BuildTuple {
                dest,
                items: extra_positional,
                moves: BTreeSet::new(),
            });
            args.push(Value::Register(dest));
        }
        if kwarg {
            let dest = self.builder.temp(RType::OBJECT);
            self.builder.push(Op::BuildDict {
                dest,
                pairs: extra_keywords,
            });
            args.push(Value::Register(dest));
        }
        Ok(args)
    }
}

fn binary_op(op: Operator) -> Lowered<BinOp> {
    Ok(match op {
        Operator::Add => BinOp::Add,
        Operator::Sub => BinOp::Sub,
        Operator::Mult => BinOp::Mul,
        Operator::FloorDiv => BinOp::FloorDiv,
        Operator::Mod => BinOp::Mod,
        Operator::Div => BinOp::TrueDiv,
        Operator::Pow => BinOp::Pow,
        Operator::BitAnd => BinOp::BitAnd,
        Operator::BitOr => BinOp::BitOr,
        Operator::BitXor => BinOp::BitXor,
        Operator::LShift => BinOp::Shl,
        Operator::RShift => BinOp::Shr,
        other => return Err(Decline::new(format!("`{other:?}` is not lowered yet"))),
    })
}

/// the method a class defines to answer this operator on its left-hand operand
///
/// `__pow__` is here with the rest even though its slot is ternary: `a ** b` passes
/// `None` for the modulus, and the emitted adapter sends that to the two-parameter
/// `__pow__`. a class writing the three-parameter form is turned away by the arity
/// check in [`Lowering::operator_dunder`] rather than here
fn binary_dunder(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "__add__",
        BinOp::Sub => "__sub__",
        BinOp::Mul => "__mul__",
        BinOp::FloorDiv => "__floordiv__",
        BinOp::Mod => "__mod__",
        BinOp::TrueDiv => "__truediv__",
        BinOp::Pow => "__pow__",
        BinOp::BitAnd => "__and__",
        BinOp::BitOr => "__or__",
        BinOp::BitXor => "__xor__",
        BinOp::Shl => "__lshift__",
        BinOp::Shr => "__rshift__",
    }
}

/// the method `tp_richcompare` dispatches this comparison to
///
/// `in`, `not in`, `is` and `is not` are not comparisons in this sense — python answers
/// them through the container protocol and through identity — and they are handled
/// before this is reached
fn comparison_dunder(op: AstCmpOp) -> Option<&'static str> {
    Some(match op {
        AstCmpOp::Eq => "__eq__",
        AstCmpOp::NotEq => "__ne__",
        AstCmpOp::Lt => "__lt__",
        AstCmpOp::LtE => "__le__",
        AstCmpOp::Gt => "__gt__",
        AstCmpOp::GtE => "__ge__",
        AstCmpOp::In | AstCmpOp::NotIn | AstCmpOp::Is | AstCmpOp::IsNot => return None,
    })
}

/// which flavour of comprehension is being built
#[derive(Clone)]
enum Comprehension<'a> {
    List(&'a Expr),
    Set(&'a Expr),
    Dict(&'a Expr, &'a Expr),
    /// filling an unboxed buffer rather than a `list` — the element never becomes a
    /// `PyObject *` at all
    Array(&'a Expr, RType),
}

/// whether the compiler can narrow a boxed value to this representation
///
/// exactly the set `Op::Unbox` has a checked conversion for. `list` and friends
/// are boxed too, but nothing yet reads their elements, so narrowing to them
/// would buy nothing
/// an integer written as a literal, negative ones included
///
/// `None` for anything computed, too large to inline, or not an integer. a `range` step
/// turns on one, which settles the comparison direction at compile time, as do a
/// `stacklevel`, which settles whether a warning's context is this frame's or a caller's,
/// and a type test of a literal
fn literal_int(expr: &Expr) -> Option<i64> {
    match expr {
        Expr::NumberLiteral(literal) => match &literal.value {
            ast::Number::Int(value) => value.as_i64(),
            _ => None,
        },
        Expr::UnaryOp(unary) if matches!(unary.op, AstUnaryOp::USub) => {
            match unary.operand.as_ref() {
                Expr::NumberLiteral(literal) => match &literal.value {
                    ast::Number::Int(value) => value.as_i64().map(|value| -value),
                    _ => None,
                },
                _ => None,
            }
        }
        _ => None,
    }
}

/// an expression that is a literal, as an immediate
/// the default a parameter takes from the method its `def` overrides, where the `def` writes
/// none of its own
///
/// `Ok(None)` means nothing is inherited. what is inherited is always a value, so anything that
/// is not an immediate declines: unlike a written default there is no expression in this source
/// to evaluate at the `def` instead.
///
/// what ty answers with is the spelling the transpiler writes into the interpreted twin's
/// signature, so reading it the same way a written default is read keeps the two halves saying
/// the same thing
fn inherited_default(
    model: &SemanticModel<'_>,
    parameter: &ast::ParameterWithDefault,
) -> Lowered<Option<Value>> {
    let Some(spelling) =
        ty_python_semantic::types::ide_support::inherited_parameter_default(model, parameter)
    else {
        return Ok(None);
    };
    ruff_python_parser::parse_expression(&spelling)
        .ok()
        .and_then(|parsed| literal_value(parsed.expr()))
        .map(Some)
        .ok_or_else(|| Decline::new("a parameter inherits a default that is not an immediate"))
}

/// refuse a field whose literal default its representation cannot hold as itself — see
/// [`Value::stands_as_itself_in`]. a constructor writes the default straight into the
/// field, and there is no interpreted definition to hand the object to instead
fn field_default_stands(name: &str, default: Option<&Value>, ty: &RType) -> Lowered<()> {
    match default {
        Some(value) if !value.stands_as_itself_in(ty) => Err(Decline::new(format!(
            "the default of field `{name}` is a literal its `{ty}` place cannot hold as itself"
        ))),
        _ => Ok(()),
    }
}

fn literal_value(expr: &Expr) -> Option<Value> {
    Some(match expr {
        Expr::NumberLiteral(node) => match &node.value {
            ast::Number::Int(value) => Value::Int(value.as_i64()?),
            ast::Number::Float(value) => Value::Float(*value),
            ast::Number::Complex { .. } => return None,
        },
        Expr::BooleanLiteral(node) => Value::Bool(node.value),
        Expr::NoneLiteral(_) => Value::None,
        Expr::StringLiteral(node) => Value::Str(node.value.to_str().to_string()),
        Expr::BytesLiteral(node) => Value::Bytes(node.value.bytes().collect()),
        _ => return None,
    })
}

fn narrowable(rtype: &RType) -> bool {
    matches!(
        rtype,
        RType::Primitive(
            Primitive::Int
                | Primitive::Float
                | Primitive::Bool
                | Primitive::None
                | Primitive::Str
                | Primitive::List
        )
    )
}

/// the representation a binary operation produces
///
/// `/` between two ints is a float, and anything that is not a matched pair of
/// unboxed numbers goes through the object protocol and yields an object
fn binary_result(op: BinOp, lhs: (&Value, &RType), rhs: (&Value, &RType)) -> RType {
    if power_may_be_complex(op, lhs, rhs) || power_may_be_fractional(op, lhs, rhs) {
        return RType::OBJECT;
    }
    let ((_, lhs), (_, rhs)) = (lhs, rhs);
    let bitwise = matches!(
        op,
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr
    );
    // concatenating two strings is still a string
    if lhs == rhs && matches!(lhs, RType::Primitive(Primitive::Str)) && matches!(op, BinOp::Add) {
        return RType::STR;
    }
    let int = |ty: &RType| matches!(ty, RType::Primitive(Primitive::Int));
    let float = |ty: &RType| matches!(ty, RType::Primitive(Primitive::Float));
    if int(lhs) && int(rhs) {
        // `/` is python's one operator that leaves the integers behind
        return if matches!(op, BinOp::TrueDiv) {
            RType::FLOAT
        } else {
            RType::INT
        };
    }
    // python's numeric tower converts the `int` side of a mixed pair to a float
    // and operates on doubles. there is no bitwise operation on one
    if !bitwise
        && (float(lhs) || float(rhs))
        && (int(lhs) || float(lhs))
        && (int(rhs) || float(rhs))
    {
        return RType::FLOAT;
    }
    RType::OBJECT
}

/// whether `**` over a pair a double operation would take could answer with a complex
/// number, which a double cannot hold
///
/// python gives one for a negative base to a finite, fractional power. an `int` exponent
/// is integral whatever its value, and so is a literal one that is integral, infinite or a
/// nan; a base that is a literal and not negative never reaches the question
fn power_may_be_complex(op: BinOp, lhs: (&Value, &RType), rhs: (&Value, &RType)) -> bool {
    let ((lhs, lhs_ty), (rhs, rhs_ty)) = (lhs, rhs);
    if op != BinOp::Pow || !(*lhs_ty == RType::FLOAT || *rhs_ty == RType::FLOAT) {
        return false;
    }
    let integral_exponent = *rhs_ty == RType::INT
        || matches!(rhs, Value::Float(exponent) if !exponent.is_finite() || exponent.fract() == 0.0);
    let real_base = match lhs {
        Value::Float(base) => base.is_nan() || *base >= 0.0,
        Value::Int(base) => *base >= 0,
        _ => false,
    };
    !(integral_exponent || real_base)
}

/// whether `**` over two ints could answer with a float, which an `int` cannot hold
///
/// python gives one for any negative exponent, so only an exponent written as a literal
/// that is not negative is known to leave the integers alone
fn power_may_be_fractional(op: BinOp, lhs: (&Value, &RType), rhs: (&Value, &RType)) -> bool {
    let ((_, lhs_ty), (rhs, rhs_ty)) = (lhs, rhs);
    op == BinOp::Pow
        && *lhs_ty == RType::INT
        && *rhs_ty == RType::INT
        && !matches!(rhs, Value::Int(exponent) if *exponent >= 0)
}

fn compare_op(op: AstCmpOp) -> Lowered<CmpOp> {
    Ok(match op {
        AstCmpOp::Eq => CmpOp::Eq,
        AstCmpOp::NotEq => CmpOp::Ne,
        AstCmpOp::Lt => CmpOp::Lt,
        AstCmpOp::LtE => CmpOp::Le,
        AstCmpOp::Gt => CmpOp::Gt,
        AstCmpOp::GtE => CmpOp::Ge,
        other => return Err(Decline::new(format!("`{other:?}` is not lowered yet"))),
    })
}

/// whether a pattern matches every subject, so nothing after it can run
fn irrefutable(pattern: &ast::Pattern) -> bool {
    match pattern {
        ast::Pattern::MatchAs(node) => node.pattern.as_deref().is_none_or(irrefutable),
        ast::Pattern::MatchOr(node) => node.patterns.iter().any(irrefutable),
        // every one has to match, so the conjunction is only irrefutable if all are
        ast::Pattern::MatchAnd(node) => node.patterns.iter().all(irrefutable),
        _ => false,
    }
}

/// whether a pattern captures any name, which decides if it may stand as an
/// alternative in `P | Q`
fn binds_a_name(pattern: &ast::Pattern) -> bool {
    match pattern {
        ast::Pattern::MatchAs(node) => {
            node.name.is_some() || node.pattern.as_deref().is_some_and(binds_a_name)
        }
        ast::Pattern::MatchOr(node) => node.patterns.iter().any(binds_a_name),
        ast::Pattern::MatchValue(_) | ast::Pattern::MatchSingleton(_) => false,
        // anything else binds by construction, or is declined before this is asked
        _ => true,
    }
}

/// what to call an expression in a decline
///
/// a decline that does not name what declined cannot be counted, so every kind the
/// dispatch can fall through to has a name here
fn expression_kind(expr: &Expr) -> &'static str {
    match expr {
        Expr::Subscript(_) => "subscript",
        Expr::Dict(_) => "a dict display",
        Expr::Set(_) => "a set display",
        Expr::Tuple(_) => "a tuple display",
        Expr::Generator(_) => "a generator expression",
        Expr::Lambda(_) => "a lambda",
        Expr::Await(_) => "await",
        Expr::TString(_) => "a template string",
        Expr::Starred(_) => "a starred expression here",
        Expr::IpyEscapeCommand(_) => "an ipython escape",
        Expr::CallableType(_)
        | Expr::ProtocolType(_)
        | Expr::ProtocolMethod(_)
        | Expr::PredicateElse(_) => "a type expression here",
        Expr::Statement(_) => "a statement expression",
        _ => "this expression",
    }
}

/// unused today, kept because a function with an empty exception set is what
/// selects the infallible convention once the `raises` analysis is wired in
pub fn infallible(function: &mut Function) {
    function.convention = CallConvention::NativeInfallible;
}

/// the entry block, exposed for tests that assert on block structure
pub const ENTRY: BlockId = BlockId(0);

#[cfg(test)]
mod tests;
