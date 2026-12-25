//! Abstraction over type/binding information consumed by transforms.

use crate::transforms::repeated_underscore::WrittenNames;
use crate::transforms::trailing_lambda::RECEIVER_PARAMETER;
use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use ruff_python_ast::helpers::is_dotted_name;
use ruff_python_ast::{
    Expr, ExprCall, ExprName, ExprRef, ExprTuple, ParameterWithDefault, Stmt, StmtClassDef,
    StmtFunctionDef,
};
use ruff_python_parser::parse_expression;
use ruff_text_size::{Ranged, TextRange};
use ty_python_core::generated_dunder_all::{
    self, GeneratedDunderAll, StarExport, StarExportTarget,
};
use ty_python_core::scope::ScopeKind;
use ty_python_core::{global_scope, place_table, semantic_index, use_def_map};
use ty_python_semantic::RuntimeSpelling;
use ty_python_semantic::types::call_type_forms::CallTypeForm;
use ty_python_semantic::types::context_params::ImplicitContextValue;
use ty_python_semantic::types::exceptions::RaisesRuntimeTarget;
use ty_python_semantic::types::ide_support::BaseTypeArgument;
use ty_python_semantic::types::ide_support::SealedListing;
use ty_python_semantic::types::repeated_underscore::{
    RepeatedUnderscoreRead, UnderscoreLowering, UnderscoreRefusal,
};
use ty_python_semantic::types::type_arguments::{TypeParameterShape, fixed_default};
use ty_python_semantic::types::{
    DisplaySettings, DynamicType, KnownClass, KnownInstanceType, NameResolution,
    OptionalWrapperAccess, SpecialFormType, Type, UnpackedKwargs, character,
};
use ty_python_semantic::{
    AnonNamedTupleClass, AnonNamedTupleId, Db, HasDefinition, HasType, ImplicitReceiverReference,
    LoweringModel, ProgramEnvironment, ReferencePaths, SemanticModel,
};

/// How the postfix `^` / `!` operators test the "absent" arm of an operand's
/// wrapped type. `T?` lowers to `T | None`, so its absent arm is `None`; a
/// result-like `T | E` (e.g. `int | TypeError`) signals absence with an error
/// value, so the guard tests against `BaseException` instead
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum AbsentTest {
    /// optional form — guard tests `x is None` and returns the `None`
    Optional,
    /// wrapped-optional form — guard tests `x is None` like the optional
    /// form, but the present value is the wrapper's `.value`
    WrappedOptional,
    /// result form — guard tests `isinstance(x, BaseException)` and returns
    /// the error value
    Result,
}

/// a reading every path that reaches a read agrees on, or why the paths disagree, said for the
/// refusal a pass writing the read reports
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Reading<T> {
    Agreed(T),
    Conflict(String),
}

impl<T> Reading<T> {
    /// the reading the paths agree on, if they do
    pub(crate) fn agreed(self) -> Option<T> {
        match self {
            Self::Agreed(reading) => Some(reading),
            Self::Conflict(_) => None,
        }
    }
}

/// How a callable arrow's bare `**X` lowers to python. Mirrors ty's
/// [`UnpackedKwargs`] with the member types already rendered as source text.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum UnpackedKwargsLowering {
    /// `Callable[X, R]` — the pack is the whole parameter list. Also the reading for a name
    /// ty could not resolve at all: a bare `**Name` is overwhelmingly a `ParamSpec`, and the
    /// file has an unresolved-reference error to fix either way
    ParameterPack,
    /// `**kwargs: Unpack[X]`
    TypedDict,
    /// keyword-only `(name, rendered type)` parameters; python cannot spell the protocol
    /// itself in the `**` position
    Protocol(Vec<(String, String)>),
}

/// basedpython: one type parameter a subscript binds a type argument to
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SubscriptTypeParam {
    pub(crate) name: String,
    pub(crate) kind: TypeParameterShape,
    /// whether a `/` or bare `*` restricts it to position or to name
    pub(crate) given: ruff_python_ast::TypeParamKind,
    pub(crate) has_default: bool,
    /// the declared default, spelled for the emitted file, for a class, whose specialization
    /// writes it out. `None` too for a default that names another type parameter, which has no
    /// spelling of its own
    pub(crate) spelled_default: Option<String>,
}

/// basedpython: one inferred argument of a base's subscript, spelled for the emitted file
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SpelledBaseArgument {
    /// an ordinary type argument
    Type(SynthesizedType),
    /// the argument of a `*Ts` that is no fixed number of types, written unpacked
    Unpacked(SynthesizedType),
}

/// A type spelled as source for the *emitted* file, with the imports that spelling needs.
/// Produced by [`spell_for_python`], which never returns one whose text names something the
/// output cannot resolve
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SynthesizedType {
    /// the type expression
    pub(crate) text: String,
    /// modules a qualified class name needs — `decimal` for `decimal.Decimal`
    pub(crate) modules: Vec<String>,
    /// `typing` names the file does not already bind
    pub(crate) typing_names: Vec<&'static str>,
    /// whether the text names something not yet bound where it is written: a class the module
    /// binds further down, or the class being defined, or one nested in it. evaluated there it
    /// raises, so it is written as a string
    pub(crate) forward: bool,
    /// whether the text subscripts a class that the runtime refuses to subscript. evaluated it
    /// raises, so it is written as a string
    pub(crate) refuses_subscript: bool,
    /// the module-level `private` classes the text names, each written bare and read
    /// nowhere in the text but as that class
    pub(crate) module_private: Vec<String>,
    /// the module's own type parameters the text names, each by its name there and the range of
    /// the list declaring it
    pub(crate) type_parameters: Vec<(String, TextRange)>,
    /// the classes the text reads as a `.by` file's implicit names, `Character` and `CallSite`,
    /// which the lowering defines in the module that reads them
    pub(crate) implicit_classes: Vec<String>,
}

impl SynthesizedType {
    /// the type as the module `written` is of writes it, each of [`Self::typing_names`] under
    /// the name the lowering imports it by, and each of [`Self::module_private`] and
    /// [`Self::type_parameters`] under the name it is emitted as
    pub(crate) fn text_in(&self, written: WrittenNames) -> String {
        self.text_naming(written, |list, name| written.type_parameter(list, name))
    }

    /// [`Self::text_in`], in a class hoisted to module scope, which reads a type parameter by a
    /// name of its own
    pub(crate) fn hoisted_text_in(&self, written: WrittenNames) -> String {
        self.text_naming(written, |list, name| {
            written.hoisted_type_parameter(list, name)
        })
    }

    /// [`Self::text_in`], with `type_parameter` saying what each type parameter is written as
    fn text_naming<'src>(
        &self,
        written: WrittenNames<'src>,
        type_parameter: impl Fn(TextRange, &str) -> Option<&'src str>,
    ) -> String {
        struct Roots<'a> {
            typing_names: &'a [&'static str],
            module_private: &'a [String],
            /// each type parameter the text names that is written under another name, with it
            type_parameters: Vec<(&'a str, &'a str)>,
            written: WrittenNames<'a>,
            edits: Vec<(TextRange, String)>,
        }
        impl Roots<'_> {
            /// the name the module writes `name`, a root the text reads, under
            fn local(&self, name: &str) -> Option<String> {
                match name {
                    _ if self.typing_names.contains(&name) => {
                        Some(self.written.imported("typing", name))
                    }
                    _ if self.module_private.iter().any(|class| class == name) => {
                        Some(self.written.module_private(name))
                    }
                    _ => self
                        .type_parameters
                        .iter()
                        .find(|(parameter, _)| *parameter == name)
                        .map(|(_, written)| (*written).to_owned()),
                }
            }
        }
        impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for Roots<'_> {
            fn visit_expr(&mut self, expr: &'ast Expr) {
                if let Expr::Name(name) = expr
                    && let Some(local) = self.local(name.id.as_str())
                    && local != name.id.as_str()
                {
                    self.edits.push((name.range, local));
                }
                ruff_python_ast::visitor::walk_expr(self, expr);
            }
        }
        let Ok(parsed) = parse_expression(&self.text) else {
            return self.text.clone();
        };
        let mut roots = Roots {
            typing_names: &self.typing_names,
            module_private: &self.module_private,
            type_parameters: self
                .type_parameters
                .iter()
                .filter_map(|(name, list)| Some((name.as_str(), type_parameter(*list, name)?)))
                .collect(),
            written,
            edits: Vec::new(),
        };
        ruff_python_ast::visitor::Visitor::visit_expr(&mut roots, parsed.expr());
        roots
            .edits
            .sort_by_key(|(range, _)| std::cmp::Reverse(range.start()));
        let mut text = self.text.clone();
        for (range, local) in roots.edits {
            text.replace_range(std::ops::Range::<usize>::from(range), &local);
        }
        text
    }

    /// the type written as an annotation, as the module `written` is of writes it.
    /// `evaluated` is whether python evaluates the annotation as its definition runs
    /// ([`PassContext::annotations_evaluated`])
    ///
    /// a module it qualifies a class with may be one the source never imports as it runs, only
    /// for a checker, and evaluated as the definition runs the annotation would import that
    /// module there, into whatever cycle the source kept it out of. such an annotation is
    /// written as a string, so only `typing.get_type_hints` evaluates it
    ///
    /// [`PassContext::annotations_evaluated`]: crate::transforms::ast_driver::PassContext::annotations_evaluated
    pub(crate) fn annotation_in(&self, written: WrittenNames, evaluated: bool) -> String {
        let text = self.text_in(written);
        if evaluated && (!self.modules.is_empty() || self.forward || self.refuses_subscript) {
            crate::transforms::source_util::string_repr(&text)
        } else {
            text
        }
    }

    /// the imports of each `typing` name [`Self::text_in`] reads
    pub(crate) fn typing_imports_in(&self, written: WrittenNames) -> Vec<String> {
        self.typing_names
            .iter()
            .map(|name| written.import_from("typing", &[name]))
            .collect()
    }

    /// the imports [`Self::text_in`] reads: each module it qualifies a class with, and each
    /// `typing` name
    pub(crate) fn imports_in(&self, written: WrittenNames) -> Vec<String> {
        self.modules
            .iter()
            .map(|module| {
                written.record_import(module);
                format!("import {module}")
            })
            .chain(
                self.typing_names
                    .iter()
                    .map(|name| written.import_from("typing", &[name])),
            )
            .collect()
    }
}

/// the anonymous named tuple class the checker reads a plain tuple literal as, which the
/// emitted python constructs around it
#[derive(Clone, Debug)]
pub(crate) struct AnonNamedTupleConstruction {
    /// the checker's identity of the class, shared with every type form it reads as the
    /// same type
    pub(crate) id: AnonNamedTupleId,
    /// each field's name and type, for a module that has no type form of the class to
    /// emit it from
    pub(crate) fields: Vec<(String, AnonNamedTupleField)>,
}

/// the type of one field of an [`AnonNamedTupleConstruction`]
#[derive(Clone, Debug)]
pub(crate) enum AnonNamedTupleField {
    /// a type the emitted python can name
    Spelled(SynthesizedType),
    /// another anonymous named tuple, emitted as a class of its own
    NamedTuple(AnonNamedTupleConstruction),
    /// a type the emitted python cannot name
    Unspellable,
}

/// How an assignment inside a trailing-lambda block reaches an enclosing scope,
/// so the block writes through instead of shadowing with a fresh local.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CaptureKind {
    /// the name is bound at module scope — declare `global`
    Global,
    /// the name is bound in an enclosing function — declare `nonlocal`
    Nonlocal,
}

/// a `context` argument a call is given implicitly
pub(crate) struct ImplicitContextArgument {
    /// the keyword python binds the parameter it fills by
    keyword: String,
    variable: ContextVariable,
}

/// the variable that fills an implicit `context` argument
enum ContextVariable {
    /// a variable the lowered module spells as ty names it
    Named(String),
    /// a module-level `private` variable, which the lowering emits under another name
    ModulePrivate(String),
    /// the site of the expression at `call`, a call or the callee of a trailing block, which
    /// the module binds as a constant. inside a function with a `CallSite` parameter of its own,
    /// the one whose name is at `parent`, the call passes that parameter's child for the site
    CallSite {
        call: TextRange,
        parent: Option<TextRange>,
    },
}

impl ImplicitContextArgument {
    /// the `keyword=variable` argument, the variable spelled as the lowered module binds it, and
    /// a site as the constant `sites` names for it, or the child of the site of the function
    /// around the call, read from the name `sites` says the function binds it to
    pub(crate) fn keyword(
        &self,
        written: crate::WrittenNames,
        sites: &crate::transforms::call_site::CallSites,
    ) -> String {
        let variable = match &self.variable {
            ContextVariable::Named(variable) => variable.clone(),
            ContextVariable::ModulePrivate(variable) => written.module_private(variable),
            ContextVariable::CallSite { call, parent } => {
                let constant = sites.constant(*call);
                match parent {
                    Some(parent) => format!("{}.at({constant})", sites.parent(*parent)),
                    None => constant,
                }
            }
        };
        format!("{}={variable}", self.keyword)
    }

    /// the expression this argument is the site of and the name of the `CallSite` parameter
    /// whose child it is, for an argument that is a site
    pub(crate) fn call_site(&self) -> Option<(TextRange, Option<TextRange>)> {
        match self.variable {
            ContextVariable::CallSite { call, parent } => Some((call, parent)),
            ContextVariable::Named(_) | ContextVariable::ModulePrivate(_) => None,
        }
    }
}

pub(crate) trait TypeInfo {
    /// whether `X[…]` treats the slice as type arguments, where `X` is whatever
    /// is being subscripted — a bare name (`list[int]`) or a dotted one
    /// (`typing.List[int]`). returns `true` for unresolved / unknown values
    /// (covers builtins like `list`, unimported sugar like `Union`)
    ///
    /// the question is asked of `X` itself rather than of its base. asking the
    /// base "is this a module?" answers a different and much weaker question:
    /// `typing.List` and `sys.modules` are both attributes of a module, but only
    /// the first is a type — and reading `sys.modules[key]` as a type
    /// application rewrote the key to the type it inferred for it
    fn subscript_is_type_context(&self, value: &Expr) -> bool;

    /// whether subscripting `value` specializes it, so the checker infers its slice as type
    /// expressions — see [`SemanticModel::subscript_specializes`]
    fn subscript_specializes(&self, value: &Expr) -> bool;

    /// whether subscripting `value` gives a function type arguments it keeps as runtime values
    fn subscript_specializes_reified_function(&self, value: &Expr) -> bool;

    /// whether subscripting the class `value` at runtime runs a method of its own that may hand
    /// back other than a specialization, so a type read from it is built without asking it
    fn subscript_calls_the_class(&self, value: &Expr) -> bool;

    /// what the runtime has to be told of the classes `expr`, read as a type, names, as a row of
    /// python data for each class by the path that names it
    fn told_classes(&self, expr: &Expr) -> std::collections::BTreeMap<String, String>;

    /// [`Self::told_classes`], of `expr`, a base of a class
    fn told_classes_of_base(&self, expr: &Expr) -> std::collections::BTreeMap<String, String>;

    /// whether `expr` reads `typing.Self`
    fn reads_typing_self(&self, expr: &Expr) -> bool;

    /// whether `func`, called, is `typing.cast`, whose first argument is a type. a name nothing
    /// resolves counts when it is spelled `cast`: there is nothing else to go on
    fn is_typing_cast(&self, func: &Expr) -> bool;

    /// whether `value` is a generic function that erases its type arguments at
    /// `min_version`, so that a subscript of it has nothing to evaluate at runtime
    fn subscript_erases_type_arguments(
        &self,
        value: &Expr,
        min_version: ruff_python_ast::PythonVersion,
    ) -> bool;

    /// whether the slice `()` of a subscript of `value` is one type argument, the empty tuple,
    /// rather than an empty list of them
    fn empty_slice_is_the_empty_tuple(&self, value: &Expr) -> bool;

    /// what `expr`, written bare as a type argument, is read as when what it evaluates to says
    /// less: a generic class whose parameters are solved by their defaults is the specialization
    /// the checker reads, while the class itself is every specialization of it
    fn bare_type_argument_spelling(
        &self,
        expr: &Expr,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<RuntimeSpelling>;

    /// [`Self::class_variances`], read past whatever decorates the class
    fn declared_class_variances(
        &self,
        class: &StmtClassDef,
    ) -> Option<Box<[ty_python_semantic::ArgVariance]>>;

    /// the variance of each type parameter of the class `class` defines, when one of them varies
    fn class_variances(
        &self,
        class: &StmtClassDef,
    ) -> Option<Box<[ty_python_semantic::ArgVariance]>>;

    /// whether `annotation` declares a PEP 613 type alias, whose value is a type expression
    fn is_type_alias_annotation(&self, annotation: &Expr) -> bool;

    /// whether `expr` is `typing.Callable` or `collections.abc.Callable`, however it is spelled
    /// — see [`SemanticModel::is_callable_form`]
    fn is_callable_form(&self, expr: &Expr) -> bool;

    /// the typing form a subscript of `value` is, however it is spelled, whose subscript is
    /// written apart from any other's: `typing.Annotated`, `typing.Literal` or
    /// `basedpython_extensions.LiteralRange`, or none of them, as
    /// every path that reaches `value` reads it — see [`SemanticModel::typing_form_paths`]. a
    /// pass that writes the subscript reports a conflict, which no one spelling is right for
    fn subscript_reading(&self, value: &Expr) -> Reading<Option<SpecialFormType>>;

    /// the arguments of `call` that are type expressions, because the call is one of the
    /// typing constructs that spells a type through a call — `NewType("D", int)`,
    /// `TypeVar("T", bound=int)`, the functional `NamedTuple` and `TypedDict`
    ///
    /// the type checker decides this, from the same [`CallTypeForm`] it uses to check
    /// those arguments as types. a form ty checks as a type and the transpiler
    /// leaves alone is a silent miscompilation: the surface syntax survives into the
    /// output as ordinary python, where `A & B` is a runtime `__and__` call and
    /// `A and B or C` evaluates to `C`
    fn call_type_expression_arguments<'ast>(&self, call: &'ast ExprCall) -> Vec<&'ast Expr>;

    /// whether a subscript of `value` specializes a function: a function, or a method bound to
    /// its receiver
    fn subscripts_a_function(&self, value: &Expr) -> bool;

    /// basedpython: how many entries the class pattern's class lists in
    /// `__match_args__`, which is what places the subpatterns written after a
    /// `*_` — the last of them names the last entry. `None` when the class or
    /// the count is not statically known; ty reports that as
    /// `invalid-match-pattern`
    fn class_pattern_positional_count(&self, cls: &Expr) -> Option<usize>;

    /// basedpython: the runtime test for `function`'s declared `raises` clause —
    /// an `isinstance` target (`(TypeError, ValueError)`, `()` for `raises Never`)
    /// and, for a clause naming a reified type parameter, how to build the exact
    /// one at the call — or `None` when the clause has no faithful runtime test:
    /// a gradual `raises ...`, or a set with no runtime spelling
    fn declared_raises_runtime_target(
        &self,
        function: &ruff_python_ast::StmtFunctionDef,
    ) -> Option<RaisesRuntimeTarget>;

    /// the return type of a `def` that wrote no return annotation, spelled for the
    /// emitted file — what its body returns, which is what ty reads there.
    ///
    /// `None` when the source wrote an annotation (the annotation itself is what to
    /// re-emit, and it may carry a lowering of its own), when the type carries a
    /// dynamic part, when it has no python type-expression spelling, or when that
    /// spelling reads a name the emitted file would not resolve — `Literal[1]` is
    /// ty's exact answer for `return 1` and `Literal` is not a name basedpython binds
    /// implicitly, so there is no import to write for it
    fn inferred_return_annotation(
        &self,
        function: &ruff_python_ast::StmtFunctionDef,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<SynthesizedType>;

    /// whether `name` resolves to a basedpython checker marker — the return-value
    /// markers `ignorable_return_value` and `must_use_return_value`, or
    /// `required_init`. each is a pure declaration about what a caller or a subclass
    /// is held to, with nothing behind it at runtime, so a decorator naming one is
    /// erased
    fn is_checker_marker(&self, name: &ExprName) -> bool;

    /// whether `name` resolves to the `required_init` checker marker, from
    /// `basedpython_extensions` or the bundled core, whatever it is bound as
    fn is_required_init_marker(&self, name: &ExprName) -> bool;

    /// whether a subscript of `value` specializes a basedpython *reified* generic function (a
    /// pep 695 type parameter referenced in a value position), or a method bound to one. these
    /// are wrapped in the `generic` polyfill, so their specialized call sites (`f[int](…)`) must
    /// NOT have their `[…]` stripped — they route through `generic.__getitem__`
    fn subscript_takes_type_arguments(
        &self,
        value: &Expr,
        min_version: ruff_python_ast::PythonVersion,
    ) -> bool;

    /// the specialization step to splice in after the callee of a bare call of
    /// a reified generic (`f(1)` → `"[int]"`, or a `".__getitem__(foo=int)"`
    /// call form when a keyword-variadic pack contributes fields), or `None`
    /// when the call needs no injection or none is possible (ty reports the
    /// latter)
    fn reified_call_specialization(
        &self,
        call: &ruff_python_ast::ExprCall,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<ty_python_semantic::CallSpecialization>;

    /// the alternatives a call runs by, when it was solved once for each alternative of a
    /// union argument or names the specializations to choose from, `(A[int] & A[str])(x)`.
    /// `None` for any other call, and for one whose callee needs no type arguments
    fn distributed_call(
        &self,
        call: &ruff_python_ast::ExprCall,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<Vec<ty_python_semantic::DistributedRow>>;

    /// the type parameters `function`'s body forwards into a specialization without its
    /// source reifying them: the function takes a specialization, as a reified one does,
    /// but a call need not supply the ones it does not require
    fn forwarded_type_params(
        &self,
        function: &ruff_python_ast::StmtFunctionDef,
    ) -> ty_python_semantic::ForwardedTypeParams;

    /// what python binds the first parameter of the method `function` to
    fn method_receiver(
        &self,
        function: &ruff_python_ast::StmtFunctionDef,
    ) -> Option<ty_python_semantic::MethodReceiver>;

    /// whether `value` is a generic class that nothing in view attests the runtime can
    /// subscript at `min_version`, so that a subscript of it may raise where the checker
    /// accepts it
    fn class_subscript_is_unattested(
        &self,
        value: &Expr,
        min_version: ruff_python_ast::PythonVersion,
    ) -> bool;

    /// whether the runtime refuses to subscript `value`, as far as can be told. stricter than
    /// [`Self::class_subscript_is_unattested`], whose lowering asks the runtime as it runs
    fn class_subscript_is_refused(&self, value: &Expr) -> bool;

    /// whether `subscript`, read as a type, is a specialization every instance holds of a class
    /// the runtime refuses to subscript, as `range[int]` is, so that it is written as the class
    fn subscript_is_its_class(&self, subscript: &ruff_python_ast::ExprSubscript) -> bool;

    /// the comma-joined type arguments to inject at a bare constructor call
    /// of a generic class (`A(1)` → `"int"`), or `None` when the callee is
    /// not a generic class literal or the solved specialization has no
    /// runtime spelling — reification of constructors is best-effort, a
    /// missing spelling is never an error
    fn constructor_specialization(
        &self,
        call: &ruff_python_ast::ExprCall,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<RuntimeSpelling>;

    /// when the parameter annotation `annotation` denotes a union of
    /// specializations of one erased origin (`list[int] | list[str]`), how the
    /// arms differ. `None` for every other annotation — the parameter then
    /// needs no reified type parameter to stand for the difference
    fn erased_union(
        &self,
        function: &StmtFunctionDef,
        annotation: &Expr,
    ) -> Option<ty_python_semantic::ErasedUnion>;

    /// how the keyword-form parametric type test `lhs is rhs` resolves
    /// (rust-style: statically folded, reified-cell token equality, witness
    /// probe, or an unchecked runtime probe). `rhs` may spell the target
    /// specialization directly (`list[int]`) or through an alias (`X =
    /// list[int]`, `type X = list[int]`). `None` when `rhs` does not resolve to
    /// a specialization — the pair is then an ordinary isinstance lowering
    fn parametric_is_plan(
        &self,
        lhs: &Expr,
        rhs: &Expr,
    ) -> Option<ty_python_semantic::ParametricIsPlan>;

    /// whether the *value* `expr` evaluates to is a plain value rather than a
    /// class — an enum member, a literal, an instance of a concrete non-type
    /// class. `isinstance` would reject such a value as its classinfo argument,
    /// so the runtime test for it is identity.
    ///
    /// Only consulted for a target the checker could not read as a type at all.
    /// The enum lowering rewrites a unit variant into a singleton instance
    /// before this pass runs, so `s is Shape.Point` reaches here naming
    /// something that is a type in the source and a value in what is emitted
    fn is_plain_value(&self, expr: &Expr) -> bool;

    /// whether `expr` is a PEP 604 union standing where the runtime will
    /// evaluate it — `isinstance(x, int | str)`, a `cast` target, an alias
    /// assigned at module level. `type.__or__` only arrived in python 3.10, so
    /// below that the union has to be spelled another way; an annotation is not
    /// one of these, since the lowering defers every annotation for such a
    /// target and nothing ever evaluates it
    fn is_runtime_union(&self, expr: &Expr) -> bool;

    /// the argument a call to the builtin `isinstance` or `issubclass` reads as classes, when
    /// `call` is one, whatever the name the callee is reached by — ty's answer, the one it
    /// exempts a union the lowering spells there by
    fn classinfo_argument<'a>(&self, call: &'a ExprCall) -> Option<&'a Expr>;

    /// when `attribute` resolves to a basedpython `extension` member, the
    /// backing-function rewrite to apply (`xs.second()` →
    /// `_by_ext__list__second(xs)`). `None` for ordinary attributes —
    /// extensions never shadow declared members
    fn extension_attribute_info(
        &self,
        attribute: &ruff_python_ast::ExprAttribute,
    ) -> Option<ty_python_semantic::ExtensionAttributeInfo>;

    /// how a conversion dunder the prelude declares was reached, when an
    /// attribute access resolves to one. the prelude spells such a conversion as
    /// construction, so `frozenset.__of__(x)` written by hand lowers to
    /// `frozenset(x)` — the same call the conversion site emits
    fn prelude_conversion_dunder(
        &self,
        attribute: &ruff_python_ast::ExprAttribute,
    ) -> Option<ty_python_semantic::PreludeDunderReceiver>;

    /// when an operator's dunder is supplied by a basedpython `extension`, the
    /// backing-function rewrite to apply (`+text` →
    /// `_by_ext__str____pos__(text)`). `None` for every operator the operand's
    /// own type already supports
    fn extension_operator_info(
        &self,
        expr: &Expr,
    ) -> Option<ty_python_semantic::ExtensionOperatorRewrite>;

    /// the runtime registrations a conformance extension (`extension str(A):`)
    /// emits — one per interface in its header, mapping each requirement an
    /// extension supplies to the backing function that answers it
    fn conformance_registrations(
        &self,
        class_def: &StmtClassDef,
    ) -> Vec<ty_python_semantic::ConformanceRegistration>;

    /// when `attribute` reads a protocol *requirement* off an interface-typed
    /// receiver, how it dispatches through the witness table. `None` for
    /// everything else, which resolves statically
    fn witness_dispatch(
        &self,
        attribute: &ruff_python_ast::ExprAttribute,
    ) -> Option<ty_python_semantic::WitnessDispatch>;

    /// the conversions a statement's value needs: an annotated assignment, an
    /// attribute assignment, or a `return`. one wrap for a value that converts
    /// whole, or one per element for a collection literal
    fn statement_conversions(
        &self,
        stmt: &Stmt,
    ) -> Vec<(TextRange, ty_python_semantic::ConversionInfo)>;

    /// the conversions a call's arguments need, as `(argument range, conversion)`
    /// pairs: a conformance in scope, a `__from__` / `__of__` on the parameter
    /// type or an `__into__` on the argument's own type all make an argument
    /// acceptable where it otherwise is not
    fn call_conversions(
        &self,
        call: &ruff_python_ast::ExprCall,
    ) -> Vec<(TextRange, ty_python_semantic::ConversionInfo)>;

    /// whether `attribute` resolves through a basedpython *implicit receiver* —
    /// `x.fn` where `fn` names a receiver callable (`int.() -> str`) in scope
    /// rather than a member of `x`. lowered to `fn(x)`
    fn is_implicit_receiver_attribute(&self, attribute: &ruff_python_ast::ExprAttribute) -> bool;

    /// basedpython: the mangled name a `private` method is reached by in the
    /// emitted python, for an attribute access that resolves to one
    fn restricted_member_name(&self, attribute: &ruff_python_ast::ExprAttribute) -> Option<String>;

    /// the module-level names this file declares `private` — the set
    /// `private-import` reads, and the one whose references the lowering renames
    fn private_module_symbols(&self) -> Vec<String>;

    /// whether the name `reference` reads or writes resolves to the module
    /// scope: no scope between it and the module binds it, or one declares it
    /// `global`. `None` when ty did not index the reference and cannot place it
    fn resolves_to_module_scope(&self, reference: &ExprName) -> Option<bool>;

    /// whether the name `reference` reads is read in a class body's own scope and may
    /// find a binding the class body made, which the same read moved into a scope
    /// nested in the class body would not. `None` when ty did not index the reference
    fn reads_class_scope_binding(&self, reference: &ExprName) -> Option<bool>;

    /// where python finds the binding of the name `reference` reads or writes: a type-parameter
    /// list, a `global` declaration, the module, a scope of its own, or nowhere. `None` when ty
    /// did not index the reference
    fn name_resolution(&self, reference: &ExprName) -> Option<NameResolution>;

    /// the class whose body binds the name `reference` reads, by the range of the class's name, or
    /// `None` when anything else binds it
    fn binding_class(&self, reference: &ExprName) -> Option<TextRange>;

    /// the type-parameter list that binds the name `reference` reads, by its range, or `None`
    /// when anything else binds it
    fn type_parameter_list(&self, reference: &ExprName) -> Option<TextRange>;

    /// whether `name`, read in an annotation, is a forward reference: a name the
    /// program binds, but not by the point python evaluates the annotation where
    /// it is written, as it does before 3.14 without `from __future__ import
    /// annotations`. `None` when ty did not index the name
    fn is_forward_reference(&self, name: &ExprName) -> Option<bool>;

    /// whether the checker reads the type expression `expr` as deferred though python evaluates
    /// it where it stands, so that a name in it may be a forward reference — see
    /// [`SemanticModel::is_read_deferred`]
    fn is_read_deferred(&self, expr: &Expr) -> bool;

    /// whether the checker reads `expr`, written where a value goes, as a type expression,
    /// because the type it is expected to have is a `TypeForm` — see
    /// [`SemanticModel::is_read_as_type_form`]
    fn is_read_as_type_form(&self, expr: &Expr) -> bool;

    /// how a bare name in a class body is emitted, when it names a member the
    /// class declares with a visibility keyword — `y = x + 1` after `private x =
    /// 1`. `None` for any other name
    fn class_body_member_name(&self, name: &ExprName) -> Option<String>;

    /// how `class`'s own member `name`, declared with a visibility keyword, is
    /// spelled in the class body and anywhere else. `None` when it is not renamed
    fn class_member_spellings(
        &self,
        class: &ruff_python_ast::StmtClassDef,
        name: &str,
    ) -> Option<(String, String)>;

    /// the name a class pattern's keyword (`case A(x=...)`) is emitted under
    fn class_pattern_keyword_name(
        &self,
        pattern: &ruff_python_ast::PatternMatchClass,
        keyword: &str,
    ) -> Option<String>;

    /// how `name` resolves through the enclosing trailing lambda block's
    /// receiver: `self` is the receiver itself, any other name is a member of
    /// it used unqualified. both lower to the block's receiver parameter
    fn implicit_receiver_name(&self, name: &ExprName) -> Option<ImplicitReceiverReference>;

    /// how each positional argument of a django lookup method that spells a
    /// `__` lookup as an expression lowers to a keyword —
    /// `filter(author.name == "x")` → `filter(author__name="x")`. empty for
    /// every other call, and for any argument the checker did not read as a
    /// lookup, which must then be left exactly as written
    fn django_lookup_arguments(
        &self,
        call: &ruff_python_ast::ExprCall,
    ) -> Vec<ty_python_semantic::DjangoLookupArgument>;

    /// the enum a *context-sensitively* resolved name must be qualified with —
    /// `Red` in a `Color` context lowers to `Color.Red`. `None` for every name
    /// that resolves the ordinary way
    fn context_sensitive_qualifier(&self, name: &ExprName) -> Option<String>;

    /// the enum a bare `case A:` must be qualified with — `case Color.Red:`.
    /// `None` for a name that is the capture python spells it as
    fn case_name_qualifier(&self, identifier: &ruff_python_ast::Identifier) -> Option<String>;

    /// whether `expr` resolves to `typing.Any` (the explicitly-annotated
    /// dynamic type). distinguishes the special form from a shadowing binding
    /// or the `Unknown` that an unresolved / invalid type expression yields,
    /// both of which are also dynamic types
    fn is_any(&self, expr: &Expr) -> bool;

    /// whether `expr` resolves to `LiteralString`. `literal str` reduces to that
    /// very type on construction, so this answers for both spellings — which is
    /// what lets the forward lowering emit the stdlib name and the reverse
    /// transform read it back
    fn is_literal_string(&self, expr: &Expr) -> bool;

    /// whether `expr` resolves to a `TypeVarTuple`. a callable's parameter list spells an
    /// unpacked variadic and an anonymous variadic identically — `(*Ts)` and `(*: T)` both
    /// parse to `Starred(_)` — so the lowering resolves them the way ty does: a
    /// `TypeVarTuple` is never a valid annotation for the individual arguments of a
    /// `*args`, so a starred one can only be an unpack
    fn is_typevartuple(&self, expr: &Expr) -> bool;

    /// whether `expr` is a type alias — a `type` statement's, or a `TypeAliasType` — which below
    /// 3.12 is the `typing_extensions` backport, and cannot be unpacked by a star
    fn is_type_alias(&self, expr: &Expr) -> bool;

    /// whether `name` is unbound at the scope enclosing `anchor`
    /// (used to pick a fresh temp-variable name)
    fn is_unbound_at(&self, name: &str, anchor: &Expr) -> bool;

    /// whether `name` is bound at module level (used to avoid duplicate imports)
    fn is_bound_globally(&self, name: &str) -> bool;

    /// the `__all__` the module is given, `None` for one that binds `__all__` itself
    fn generated_dunder_all(&self) -> Option<GeneratedDunderAll>;

    /// the module `star`, a `from x export *` of this module, imports, `None` for one that
    /// can't be resolved
    fn star_export_target(&self, star: &StarExport) -> Option<StarExportTarget<'_>>;

    /// For a name assigned inside a trailing-lambda block anchored at `anchor`
    /// (an expression in the block), the declaration needed for the write to
    /// reach an enclosing binding — `global` (module scope) or `nonlocal` (an
    /// enclosing function) — or `None` for a genuinely new local.
    fn trailing_block_capture(&self, name: &str, anchor: &ExprName) -> Option<CaptureKind>;

    /// the capture kind a *fresh* block binding (one bound in no enclosing scope)
    /// takes to survive the boundary: `Global` at module scope, `Nonlocal` inside
    /// a function — the nearest such enclosing scope of the block at `anchor`
    fn trailing_block_fresh_capture(&self, anchor: &ExprName) -> Option<CaptureKind>;

    /// how `reference` reaches the binding `anchor`'s scope holds, when it
    /// reaches it at all: the name has to resolve outward, past every scope the
    /// reference sits in, to `anchor`'s scope. `Nonlocal` means that scope is a
    /// function or lambda, so the read goes through a closure cell; `Global`
    /// means it is the module, where python compiles the read as a global
    /// instead. `None` when the two share a scope (no closure is involved) or
    /// when a scope in between binds the name itself
    fn reads_binding_of(&self, reference: &ExprName, anchor: &Expr) -> Option<CaptureKind>;

    /// whether `reference` is written in `anchor`'s own scope, and that scope
    /// is one python compiles its bindings as closure cells — so the same read
    /// relocated into a nested function would reach the binding through a cell
    /// rather than as a global
    fn shares_a_cell_scope(&self, reference: &ExprName, anchor: &Expr) -> bool;

    /// the checker's identity of the anonymous named tuple class a type form
    /// `(name: T, ...)` declares
    fn anon_named_tuple_id(&self, tuple: &ExprTuple) -> Option<AnonNamedTupleId>;

    /// the anonymous named tuple a plain tuple literal is built as: the checker reads
    /// one standing where an anonymous named tuple is expected as an instance of it.
    /// `None` for a literal that stays a tuple
    fn anon_named_tuple_construction(
        &self,
        tuple: &ExprTuple,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<AnonNamedTupleConstruction>;

    /// rendered inferred (literal-promoted) type of `expr`, or `None` when ty
    /// cannot resolve a type (unresolved import, parse error, etc.) or the type
    /// it resolves to has no python type-expression spelling the emitted file
    /// can resolve.
    /// example: a literal `20` inferred as `Literal[20]` is promoted to
    /// `"int"` here so two value-forms with structurally compatible fields
    /// hash to the same class shape.
    fn promoted_type_display(
        &self,
        expr: &Expr,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<SynthesizedType>;

    /// whether `expr` is an application of a `type def` — `F[bool]` where `F` is
    /// a type function. such an application lowers to the type the type function
    /// returned, read back through
    /// [`symbolic_type_fold`](TypeInfo::symbolic_type_fold)
    fn is_type_fn_application(&self, expr: &Expr) -> bool;

    /// whether `expr` is a type expression written as the type it folds to rather than as its
    /// source — see [`ty_python_semantic::is_symbolic_type_operation`]
    fn is_symbolic_type_operation(&self, expr: &Expr) -> bool;

    /// whether `expr` is an attribute type — `T.a`, the type of member `a` on a type
    /// parameter. python cannot express the dependency on `T`, so such an annotation
    /// lowers to the member's type on the parameter's bound, read back through
    /// [`symbolic_type_fold`](TypeInfo::symbolic_type_fold)
    fn is_attribute_type(&self, expr: &Expr) -> bool;

    /// rendered exact (non-promoted) type of `expr` in a type position. used to
    /// fold symbolic operations such as `1 + 1` → `Literal[2]` or `A + B` →
    /// `Literal[3]`: ty already evaluates these in `infer_type_expression`, so
    /// this just reads the resolved type back as source text. unlike
    /// [`promoted_type_display`](TypeInfo::promoted_type_display) literals are
    /// kept precise. returns `None` when ty resolves no concrete type — e.g. an
    /// unsupported operation inferred as `Unknown` — so the caller leaves the
    /// source unchanged and ty's own diagnostic stands
    fn symbolic_type_fold(
        &self,
        expr: &Expr,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<SynthesizedType>;

    /// basedpython: the finite set of strings an f-string in a type position
    /// denotes, when it denotes one — `f"a{1 | 2}b"` is `["a1b", "a2b"]`.
    /// `None` when the pattern is still a pattern, or when ty resolved no type
    /// at all; either way the annotation widens to `str`
    fn template_literal_strings(&self, expr: &Expr) -> Option<Vec<String>>;

    /// the type parameters `subscript` binds its type arguments to, in declaration order, as the
    /// checker reads them: a generic class's, a type alias's, a function's, or a bound method's.
    /// `None` when `subscript` specializes none of those
    fn subscript_type_params(
        &self,
        subscript: &ruff_python_ast::ExprSubscript,
    ) -> Option<Vec<SubscriptTypeParam>>;

    /// whether subscripting `expr` is a runtime `__getitem__` call rather than
    /// a type specialization, which decides what a keyword subscript on it
    /// lowers to. `false` for a value ty could not resolve — the specialization
    /// reading is the one it also checks
    fn subscript_is_getitem_call(&self, expr: &Expr) -> bool;

    /// the type arguments of `subscript` that write a parameter list as a tuple: each
    /// parenthesized tuple given to a `ParamSpec`, `(int, str)` in `C[(int, str), R]` with
    /// `class C[P: (*: *, **: *), R]`. python writes each as a list, `C[[int, str], R]`
    fn parameter_list_arguments<'a>(
        &self,
        subscript: &'a ruff_python_ast::ExprSubscript,
    ) -> Vec<&'a ExprTuple>;

    /// the `dynamic` or `*` that gives a `ParamSpec` standing alone any parameter list, which
    /// python writes `...` — see [`SemanticModel::unspecified_parameter_list`]
    fn unspecified_parameter_list<'a>(
        &self,
        subscript: &'a ruff_python_ast::ExprSubscript,
    ) -> Option<&'a Expr>;

    /// how the bare `**X` of a callable arrow expands, resolved by the same classifier the
    /// type checker uses so the lowering can't disagree with it, as every path that reaches `X`
    /// reads it. `None` when `X` is an ordinary type, which makes the `**` an untyped-keyword
    /// catch-all. a pass that writes the callable type reports a conflict
    fn unpacked_kwargs(&self, expr: &Expr) -> Reading<Option<UnpackedKwargsLowering>>;

    /// classify the "absent" arm of `expr`'s type for `^` / `!` propagation.
    /// returns [`AbsentTest::Result`] when any arm of the (possibly union)
    /// type is a `BaseException` subtype — a result-like `T | E` — else
    /// [`AbsentTest::Optional`] when the type admits `None`. `None` when ty
    /// resolves no type, or the type is neither optional nor result-like
    fn propagate_absent_test(&self, expr: &Expr) -> Option<AbsentTest>;

    /// whether `expr`'s inferred type is a wrapped optional (`int??`, a
    /// generic `T?`) or its present case alone (`Some(1)`, an `int??` known
    /// not to be `None`) — its runtime values are `None` or the injected
    /// `Optional` wrapper, so consumers unwrap with `.value`
    fn wrapped_optional(&self, expr: &Expr) -> bool;

    /// how an optional-chain link (`expr?.b`, `expr?!`, `expr ?? b`) reads the
    /// present value of `expr`, its receiver: as it is, or through the runtime
    /// `Optional` wrapper of a wrapped optional (`int??`), whose `.value` it is
    fn optional_wrapper_access(&self, expr: &Expr) -> OptionalWrapperAccess;

    /// whether the value `expr?!` force-unwraps, `expr`'s present value, is a
    /// wrapped optional, whose `.value` the force-unwrap reads as `!` does
    fn chained_force_opens_wrapper(&self, expr: &Expr) -> bool;

    /// whether writing `?` after the type expression `expr` would produce the
    /// *wrapped* optional rather than the plain union `expr | None`.
    ///
    /// that is the reading for a bare type variable: specializing a plain
    /// `T | None` with an optional `T` would flatten the two layers into one,
    /// so `T?` keeps them apart with a wrapper. `Self` is the exception — it
    /// stands for the enclosing class and can never bind to an optional
    fn optional_wraps(&self, expr: &Expr) -> bool;

    /// the operand parameter of the operator dunder `function`, and the test it makes of it
    /// where its body begins, handing back an operand the test fails as `NotImplemented`. `None`
    /// for a method that makes no test
    fn operand_guard<'ast>(
        &self,
        function: &'ast ruff_python_ast::StmtFunctionDef,
    ) -> Option<(
        &'ast ruff_python_ast::Parameter,
        ty_python_semantic::ParametricIsPlan,
    )>;

    /// the names `class`'s body binds whose value must be kept from binding the instance it is
    /// read through
    fn unbound_class_members(&self, class: &StmtClassDef) -> Vec<ruff_python_ast::name::Name>;

    /// whether writing `target` puts a value in a class where it must be kept from binding
    fn writes_unbound_class_member(&self, target: &ruff_python_ast::ExprAttribute) -> bool;

    /// every runtime soundness check `suite` makes under `positions` — the checker's one
    /// answer, which the native backend reads as well
    fn soundness_sites<'ast>(
        &self,
        suite: &'ast [ruff_python_ast::Stmt],
        positions: crate::SoundnessPositions,
    ) -> Vec<ty_python_semantic::types::soundness_sites::SoundnessSite<'ast>>;

    /// the runtime check for a type expression used as a checked cast target,
    /// or `None` when the type has no faithful runtime test. a user generic
    /// whose instances carry `__orig_class__` yields a deep
    /// [`CastCheck::Kind`]`(`[`SoundnessCheck::Parametric`]`)` (`A[int]`); a
    /// protocol target yields [`CastCheck::Protocol`] (checkable structurally);
    /// anything else collapses to a shallow
    /// [`SoundnessCheck::Isinstance`] (`list[object]` → `list`,
    /// `int | str` → `(int, str)`), since `isinstance(x, list[object])` is
    /// itself a runtime error
    fn cast_check_plan(&self, type_expr: &Expr) -> Option<CastCheck>;

    /// whether a `cast`'s value is already statically the target type, so its
    /// runtime check is redundant and the value passes through unchecked. this
    /// covers upcasts a runtime probe cannot even express — a value whose
    /// static type subclasses a subscripted protocol (`A[int]() cast
    /// Sequence[object]`) or a subscripted builtin (`B[int]() cast list[int]`)
    fn cast_is_redundant(&self, value: &Expr, target: &Expr) -> bool;

    /// whether a checked cast to this target has no faithful runtime residue —
    /// a protocol with a method member — so it must degrade to its value alone
    /// rather than an `isinstance` against the protocol, which
    /// raises at runtime. a data-member protocol is checkable and returns `false`
    fn cast_target_is_unverifiable(&self, type_expr: &Expr) -> bool;

    /// the keyword a trailing lambda block is passed with — the name of the
    /// callee's last declared parameter. `None` means the lambda is appended
    /// as a positional argument instead (unknown callee signature, or a
    /// variadic / positional-only last parameter)
    fn trailing_lambda_keyword(&self, callee: &Expr) -> Option<String>;

    /// whether the trailing-lambda callee's callback declares an implicit
    /// receiver, which the block binds as a leading parameter — the body reads
    /// the receiver's members off it unqualified, and spells it `self`
    fn trailing_lambda_callback_has_receiver(&self, block: &StmtFunctionDef) -> bool;

    /// whether the trailing-lambda callee's callback parameter is `once` — the
    /// block runs exactly once, so its `return` propagates to the enclosing
    /// function rather than to the block. `false` when the marker is unreadable
    fn trailing_lambda_callee_is_once(&self, callee: &Expr) -> bool;

    /// the implicit context arguments the lowering must append to `call`:
    /// `(parameter name, variable name)` pairs for each `context` parameter
    /// that no explicit argument matches, resolved from the `context`
    /// declarations in scope at the call site — and from the names a trailing
    /// lambda block binds implicitly, when the call is inside one. the variable
    /// name is already the *emitted* one, so a block receiver comes back as the
    /// lowering's receiver parameter rather than as `self`. empty when the
    /// callee has no context parameters or nothing resolves. an error, naming the
    /// parameter, when a value that would fill one is a repeated `_` parameter:
    /// which of those a read of `_` means is not decided, so no argument can be
    /// written for it. an error too when a parameter to fill is a `_` the callee
    /// repeats, since which of those a keyword `_` names is not decided either
    fn implicit_context_arguments(
        &self,
        call: &ExprCall,
    ) -> Result<Vec<ImplicitContextArgument>, String>;

    /// the implicit context arguments of the call a trailing block makes when its callee
    /// `callee` is written without parentheses (`each:`), whose only argument is the block.
    /// as [`TypeInfo::implicit_context_arguments`]
    fn implicit_block_context_arguments(
        &self,
        callee: &Expr,
    ) -> Result<Vec<ImplicitContextArgument>, String>;

    /// whether `expr`'s inferred type is a string — a `str` / `Character` /
    /// `LiteralString` / string-literal / `str`-subclass instance. dynamic
    /// types (`Any`, `Unknown`) are excluded. used by the grapheme string-surface
    /// lowerings, which must only fire on string receivers
    fn is_string_like(&self, expr: &Expr) -> bool;

    /// whether the type expression `annotation` denotes exactly the
    /// `Character` type (an annotation `x: Character`). a union / optional /
    /// subclass or a shadowed local `Character` does not qualify. used by the
    /// annotated-assignment lowering, which materialises a real `Character`
    /// instance for the annotated value
    fn annotation_is_character(&self, annotation: &Expr) -> bool;

    /// whether `expr`'s inferred type is already a `Character` instance — its
    /// class is `Character`. such values are left alone by the annotated-
    /// assignment lowering (they are already the right runtime type, so
    /// wrapping them in `Character(...)` again would be redundant)
    fn is_character_instance(&self, expr: &Expr) -> bool;

    /// the framework role of the class `class_def` defines — `Some` when ty
    /// resolves it to a class a supported framework transforms at runtime
    /// (a pydantic model today; sqlalchemy/django as their sessions land).
    /// lowering passes consult this to gate constructs that would be
    /// runtime-broken inside such a class; see
    /// `docs/basedpython/frameworks/index.md`
    fn framework_class_role(&self, class_def: &StmtClassDef) -> Option<FrameworkRole>;

    /// basedpython: the `sealed` classes `class_def` is a direct subclass of, and so a member of,
    /// which ty types `__sealed_members__` from
    fn sealed_classes_listing(&self, class_def: &StmtClassDef) -> SealedListing;

    /// the inferred annotation to synthesize for a bare class-body assignment
    /// `<name> = <value>` — the promoted display of `value`'s type (`1` →
    /// `"int"`, `[1]` → `"list[int]"`, `int` → `"type[int]"`), with the modules
    /// that spelling needs imported. `None` when ty resolves no concrete type,
    /// the promoted type carries a dynamic part (`Unknown` / `Any`), or it has
    /// no python type-expression spelling (a module, a callable in arrow form,
    /// a class local to a function)
    fn inferred_annotation(
        &self,
        expr: &Expr,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<SynthesizedType>;

    /// basedpython: the default this parameter takes from the method its `def` overrides,
    /// written the way a signature writes it — `1`, `"a"`, `None`.
    ///
    /// A method's defaults are part of what it declares, so a parameter an override re-declares
    /// without one keeps the base's, and the lowering writes it into the override's own
    /// signature. `None` when the parameter writes a default of its own, when nothing it
    /// overrides declares one, or when the base's default is an expression rather than a value
    fn inherited_parameter_default(&self, parameter: &ParameterWithDefault) -> Option<String>;

    /// basedpython: how the lowering writes `function`'s parameters when they repeat `_`: the
    /// names and kinds ty's signature of the definition is built from, or why there are none.
    /// `None` when they do not repeat it
    fn repeated_underscore_lowering(
        &self,
        function: &StmtFunctionDef,
    ) -> Option<Result<UnderscoreLowering, UnderscoreRefusal>>;

    /// whether `name` reads `_` where one of a parameter list's repeated `_`s may be the
    /// binding it reads — ty's answer, which it reports and the lowering refuses
    fn repeated_underscore_read(&self, name: &ExprName) -> Option<RepeatedUnderscoreRead>;

    /// basedpython: whether the body of `function` refers to the `_` its parameters bind —
    /// reads or deletes it, or holds a scope that reads it from the function or declares it
    /// `nonlocal`. the bindings ty sees answer it, so a binding the python needs is never left
    /// out
    fn refers_to_own_underscore(&self, function: &StmtFunctionDef) -> bool;

    /// whether adding a type annotation to a bare `name = value` assignment in
    /// `class_def`'s body would change the class's runtime semantics — true for
    /// dataclass-like classes, framework models, `NamedTuple`s, `TypedDict`s
    /// (annotated assignment becomes a field) and enums (bare assignment is a
    /// member). the inferred-annotation transform must leave these alone
    fn class_body_annotation_is_semantic(&self, class_def: &StmtClassDef) -> bool;

    /// basedpython: the type arguments each generic base `class_def` writes without them is
    /// inherited at, solved from the members the class body overrides — `class B(A): x = 1`
    /// inherits `A[int]`. each entry is the base expression's range and one spelling per
    /// argument, or `None` when python cannot spell one of them where the base is written
    fn inferred_base_type_arguments(
        &self,
        class_def: &StmtClassDef,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Vec<(TextRange, Option<Vec<SpelledBaseArgument>>)>;

    /// basedpython: the name of the backing function `member` of the extension `class_def`
    /// declares lowers to, the name every call of it is rewritten to call. `None` when
    /// `class_def` is not an extension
    fn extension_backing_function(&self, class_def: &StmtClassDef, member: &str) -> Option<String>;

    /// basedpython: what kind of member `member` of the extension `class_def` declares is — the
    /// kind every call of it is resolved as. `None` when `class_def` is not an extension
    fn extension_member_kind(
        &self,
        class_def: &StmtClassDef,
        member: &str,
    ) -> Option<ty_python_semantic::ExtensionMemberKind>;

    /// whether `decorator` is `classmethod`, `staticmethod` or `property` — one that decides how a
    /// member binds its receiver rather than wrapping what it does, under whatever name it is
    /// written
    fn decides_receiver_binding(&self, decorator: &ruff_python_ast::Decorator) -> bool;

    /// basedpython: the python a static resource import lowers to, bound to
    /// `binding` — the document at `path` written out as classes, tuples and
    /// `Final` literals — or why the document cannot be read.
    ///
    /// the rendering is the one the checker infers the import's type from, so
    /// asking here is asking the same question the type answered
    fn static_resource(&self, path: &str, binding: &str) -> Result<String, String>;
}

/// re-export of the ty-side check plan so transforms name a single type
pub(crate) use ty_python_semantic::types::soundness::CheckKind as SoundnessCheck;

/// re-export of the ty-side check a soundness site makes, with the names it waits on
pub(crate) use ty_python_semantic::types::soundness_sites::SiteCheck;

/// re-export of the ty-side checked-cast plan (a superset of [`SoundnessCheck`]
/// that also carries protocol-structural and unchecked cases)
pub(crate) use ty_python_semantic::types::soundness::CastCheck;

/// re-export of the ty-side framework role so transforms name a single type
pub(crate) use ty_python_semantic::types::FrameworkRole;

impl TypeInfo for LoweringModel<'_> {
    fn is_symbolic_type_operation(&self, expr: &Expr) -> bool {
        ty_python_semantic::is_symbolic_type_operation(self.db(), expr, |inner| {
            inner.inferred_type(self)
        })
    }

    fn is_type_fn_application(&self, expr: &Expr) -> bool {
        let Expr::Subscript(subscript) = expr else {
            return false;
        };
        subscript
            .value
            .inferred_type(self)
            .is_some_and(|ty| ty.is_type_fn(self.db()))
    }

    fn is_attribute_type(&self, expr: &Expr) -> bool {
        let Expr::Attribute(attribute) = expr else {
            return false;
        };
        // mirrors ty's rule: in a type position, an attribute on a receiver that is
        // not a plain dotted name is an attribute type — `X[A].x` — because nothing
        // else can be written that way. the type-driven test below covers the bare
        // type-parameter form (`T.a`), whose receiver *is* a dotted name and which
        // therefore always stays symbolic; a specialized receiver folds in ty the
        // moment it is ground, so by then there is no `Deferred` left to recognise
        if !is_dotted_name(&attribute.value) {
            return true;
        }
        expr.inferred_type(self)
            .is_some_and(|ty| ty.is_attribute_type(self.db()))
    }

    fn subscript_is_type_context(&self, value: &Expr) -> bool {
        if self.subscripts_are_values() {
            return false;
        }
        if SemanticModel::subscript_specializes_reified_function(self, value) {
            return true;
        }
        match value.inferred_type(self) {
            Some(ty) => ty.is_subscript_type_context(self.db()),
            // unresolved → assume type context (covers builtins like `list`,
            // unknown imports, basedpython sugar contexts)
            None => true,
        }
    }

    fn subscript_specializes(&self, value: &Expr) -> bool {
        !self.subscripts_are_values()
            && (SemanticModel::subscript_specializes(self, value)
                || SemanticModel::subscript_specializes_reified_function(self, value))
    }

    fn subscript_specializes_reified_function(&self, value: &Expr) -> bool {
        !self.subscripts_are_values()
            && SemanticModel::subscript_specializes_reified_function(self, value)
    }

    fn subscript_calls_the_class(&self, value: &Expr) -> bool {
        SemanticModel::subscript_calls_the_class(self, value)
    }

    fn told_classes(&self, expr: &Expr) -> std::collections::BTreeMap<String, String> {
        SemanticModel::told_classes(self, expr)
    }

    fn told_classes_of_base(&self, expr: &Expr) -> std::collections::BTreeMap<String, String> {
        SemanticModel::told_classes_of_base(self, expr)
    }

    fn reads_typing_self(&self, expr: &Expr) -> bool {
        SemanticModel::reads_typing_self(self, expr)
    }

    fn is_typing_cast(&self, func: &Expr) -> bool {
        SemanticModel::is_typing_cast(self, func)
    }

    fn subscript_erases_type_arguments(
        &self,
        value: &Expr,
        min_version: ruff_python_ast::PythonVersion,
    ) -> bool {
        LoweringModel::subscript_erases_type_arguments(self, value, min_version)
    }

    fn empty_slice_is_the_empty_tuple(&self, value: &Expr) -> bool {
        SemanticModel::empty_slice_is_the_empty_tuple(self, value)
    }

    fn bare_type_argument_spelling(
        &self,
        expr: &Expr,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<RuntimeSpelling> {
        LoweringModel::bare_type_argument_spelling(self, expr, min_version)
    }

    fn class_variances(
        &self,
        class: &StmtClassDef,
    ) -> Option<Box<[ty_python_semantic::ArgVariance]>> {
        SemanticModel::class_variances(self, class)
    }

    fn declared_class_variances(
        &self,
        class: &StmtClassDef,
    ) -> Option<Box<[ty_python_semantic::ArgVariance]>> {
        SemanticModel::declared_class_variances(self, class)
    }

    fn is_type_alias_annotation(&self, annotation: &Expr) -> bool {
        SemanticModel::is_type_alias_annotation(self, annotation)
    }

    fn is_callable_form(&self, expr: &Expr) -> bool {
        SemanticModel::is_callable_form(self, expr)
    }

    fn subscript_reading(&self, value: &Expr) -> Reading<Option<SpecialFormType>> {
        let paths = self.typing_form_paths(value);
        let Some(&(first, first_form)) = paths.first() else {
            return Reading::Agreed(None);
        };
        let Some(&(other, other_form)) = paths.iter().find(|(_, form)| *form != first_form) else {
            return Reading::Agreed(first_form);
        };
        let db = self.db();
        let env = self.program_environment();
        let name = &source_text(db, self.file())[value.range()];
        let first = first.display(db, &env);
        let other = other.display(db, &env);
        let whether = |form, not_form| {
            format!(
                "the paths that reach `{name}` disagree on whether it is a typing form: it is \
                 `{form}` on one path and `{not_form}`, which is not a typing form, on another, \
                 and no one spelling of its subscript is right on both"
            )
        };
        // the two readings differ, so where the first is neither form the other is one
        Reading::Conflict(match (first_form, other_form) {
            (Some(_), Some(_)) => format!(
                "the paths that reach `{name}` disagree on which typing form it is: it is \
                 `{first}` on one path and `{other}` on another, and no one spelling of its \
                 subscript is right on both"
            ),
            (Some(_), None) => whether(first, other),
            (None, _) => whether(other, first),
        })
    }

    fn call_type_expression_arguments<'ast>(&self, call: &'ast ExprCall) -> Vec<&'ast Expr> {
        if self.subscripts_are_values() {
            return Vec::new();
        }
        call.func
            .inferred_type(self)
            .and_then(|callee| CallTypeForm::of(self.db(), callee))
            .map(|form| form.type_expressions(&call.arguments))
            .unwrap_or_default()
    }

    fn subscripts_a_function(&self, value: &Expr) -> bool {
        self.subscripted_function(value).is_some()
    }

    fn class_pattern_positional_count(&self, cls: &Expr) -> Option<usize> {
        SemanticModel::class_pattern_positional_count(self, cls)
    }

    fn declared_raises_runtime_target(
        &self,
        function: &ruff_python_ast::StmtFunctionDef,
    ) -> Option<RaisesRuntimeTarget> {
        ty_python_semantic::types::exceptions::declared_raises_runtime_target(
            self.db(),
            &self.program_environment(),
            self.file(),
            function.definition(self),
        )
    }

    fn inferred_return_annotation(
        &self,
        function: &ruff_python_ast::StmtFunctionDef,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<SynthesizedType> {
        if function.returns.is_some() {
            return None;
        }
        let db = self.db();
        let env = self.program_environment();
        let ty =
            ty_python_semantic::types::declared_return_type(db, function.inferred_type(self)?)?;
        // a dynamic part (`Unknown` from an unresolved import, `Any`) has no faithful
        // annotation
        if ty.has_dynamic(db, &env) {
            return None;
        }
        // the promoted form, as for a synthesized assignment annotation: `A()` infers
        // `final A`, which has no python spelling at all, and the annotation a reader
        // would write for it is `A`
        let promoted = ty
            .promote_numbers_in(db, &env, self.file())
            .promote_class_literals(db, &env);
        spell_for_python(
            db,
            &env,
            self,
            promoted,
            min_version,
            LiteralSpelling::None,
            None,
        )
    }

    fn is_checker_marker(&self, name: &ExprName) -> bool {
        name.inferred_type(self)
            .and_then(Type::as_function_literal)
            .is_some_and(|function| function.is_checker_marker(self.db()))
    }

    fn is_required_init_marker(&self, name: &ExprName) -> bool {
        name.inferred_type(self)
            .and_then(Type::as_function_literal)
            .is_some_and(|function| function.is_required_init_marker(self.db()))
    }

    fn subscript_takes_type_arguments(
        &self,
        value: &Expr,
        min_version: ruff_python_ast::PythonVersion,
    ) -> bool {
        LoweringModel::subscript_takes_type_arguments(self, value, min_version)
    }

    fn reified_call_specialization(
        &self,
        call: &ruff_python_ast::ExprCall,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<ty_python_semantic::CallSpecialization> {
        LoweringModel::reified_call_specialization(self, call, min_version)
    }

    fn distributed_call(
        &self,
        call: &ruff_python_ast::ExprCall,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<Vec<ty_python_semantic::DistributedRow>> {
        LoweringModel::distributed_call(self, call, min_version)
    }

    fn forwarded_type_params(
        &self,
        function: &ruff_python_ast::StmtFunctionDef,
    ) -> ty_python_semantic::ForwardedTypeParams {
        SemanticModel::forwarded_type_params(self, function)
    }

    fn method_receiver(
        &self,
        function: &ruff_python_ast::StmtFunctionDef,
    ) -> Option<ty_python_semantic::MethodReceiver> {
        SemanticModel::method_receiver(self, function)
    }

    fn class_subscript_is_unattested(
        &self,
        value: &Expr,
        min_version: ruff_python_ast::PythonVersion,
    ) -> bool {
        SemanticModel::class_subscript_is_unattested(self, value, min_version)
    }

    fn class_subscript_is_refused(&self, value: &Expr) -> bool {
        SemanticModel::class_subscript_is_refused(self, value)
    }

    fn subscript_is_its_class(&self, subscript: &ruff_python_ast::ExprSubscript) -> bool {
        SemanticModel::subscript_is_its_class(self, subscript)
    }

    fn constructor_specialization(
        &self,
        call: &ruff_python_ast::ExprCall,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<RuntimeSpelling> {
        self.reified_constructor_type_arguments(call, min_version)
    }

    fn restricted_member_name(&self, attribute: &ruff_python_ast::ExprAttribute) -> Option<String> {
        SemanticModel::restricted_member_name(self, attribute)
    }

    fn erased_union(
        &self,
        function: &StmtFunctionDef,
        annotation: &Expr,
    ) -> Option<ty_python_semantic::ErasedUnion> {
        SemanticModel::erased_union(self, function, annotation)
    }

    fn parametric_is_plan(
        &self,
        lhs: &Expr,
        rhs: &Expr,
    ) -> Option<ty_python_semantic::ParametricIsPlan> {
        LoweringModel::parametric_is_plan(self, lhs, rhs)
    }

    fn is_plain_value(&self, expr: &Expr) -> bool {
        SemanticModel::denotes_plain_value(self, expr)
    }

    fn classinfo_argument<'a>(&self, call: &'a ExprCall) -> Option<&'a Expr> {
        ty_python_semantic::types::ide_support::classinfo_argument(self, call)
    }

    fn is_runtime_union(&self, expr: &Expr) -> bool {
        // `x = int | str` reads as the `types.UnionType` object it builds. in a
        // position that is *also* a type expression — a `cast` target, an
        // `isinstance` classinfo — the same operator reads as a `TypeForm`: the
        // type it denotes rather than the object it makes. both are evaluated
        // at runtime, so both have to be lowered.
        //
        // every other reading is left alone, which is what keeps an ordinary
        // `a | b` — and a class whose metaclass gives `|` a meaning of its own —
        // out of this
        matches!(
            expr.inferred_type(self),
            Some(Type::KnownInstance(KnownInstanceType::UnionType(_)) | Type::TypeForm(_))
        )
    }

    fn extension_attribute_info(
        &self,
        attribute: &ruff_python_ast::ExprAttribute,
    ) -> Option<ty_python_semantic::ExtensionAttributeInfo> {
        SemanticModel::extension_attribute_info(self, attribute)
    }

    fn prelude_conversion_dunder(
        &self,
        attribute: &ruff_python_ast::ExprAttribute,
    ) -> Option<ty_python_semantic::PreludeDunderReceiver> {
        SemanticModel::prelude_conversion_dunder(self, attribute)
    }

    fn extension_operator_info(
        &self,
        expr: &Expr,
    ) -> Option<ty_python_semantic::ExtensionOperatorRewrite> {
        SemanticModel::extension_operator_info(self, expr)
    }

    fn conformance_registrations(
        &self,
        class_def: &StmtClassDef,
    ) -> Vec<ty_python_semantic::ConformanceRegistration> {
        SemanticModel::conformance_registrations(self, class_def)
    }

    fn witness_dispatch(
        &self,
        attribute: &ruff_python_ast::ExprAttribute,
    ) -> Option<ty_python_semantic::WitnessDispatch> {
        SemanticModel::witness_dispatch(self, attribute)
    }

    fn statement_conversions(
        &self,
        stmt: &Stmt,
    ) -> Vec<(TextRange, ty_python_semantic::ConversionInfo)> {
        SemanticModel::statement_conversions(self, stmt)
    }

    fn call_conversions(
        &self,
        call: &ruff_python_ast::ExprCall,
    ) -> Vec<(TextRange, ty_python_semantic::ConversionInfo)> {
        SemanticModel::call_conversions(self, call)
    }

    fn is_implicit_receiver_attribute(&self, attribute: &ruff_python_ast::ExprAttribute) -> bool {
        SemanticModel::implicit_receiver_attribute(self, attribute)
    }

    fn implicit_receiver_name(&self, name: &ExprName) -> Option<ImplicitReceiverReference> {
        SemanticModel::implicit_receiver_name(self, name)
    }

    fn django_lookup_arguments(
        &self,
        call: &ruff_python_ast::ExprCall,
    ) -> Vec<ty_python_semantic::DjangoLookupArgument> {
        SemanticModel::django_lookup_arguments(self, call)
    }

    fn context_sensitive_qualifier(&self, name: &ExprName) -> Option<String> {
        SemanticModel::context_sensitive_qualifier(self, name)
    }

    fn case_name_qualifier(&self, identifier: &ruff_python_ast::Identifier) -> Option<String> {
        SemanticModel::case_name_qualifier(self, identifier)
    }

    fn is_any(&self, expr: &Expr) -> bool {
        expr.inferred_type(self)
            .is_some_and(|ty| matches!(ty, Type::Dynamic(DynamicType::Any)))
    }

    fn is_literal_string(&self, expr: &Expr) -> bool {
        expr.inferred_type(self)
            .is_some_and(ty_python_semantic::types::Type::is_literal_string)
    }

    fn is_typevartuple(&self, expr: &Expr) -> bool {
        expr.inferred_type(self).is_some_and(
            |ty| matches!(ty, Type::TypeVar(typevar) if typevar.is_typevartuple(self.db())),
        )
    }

    fn is_type_alias(&self, expr: &Expr) -> bool {
        // read as a type expression the alias is the `TypeAlias` it names, and read as a value
        // the `TypeAliasType` object python binds
        expr.inferred_type(self).is_some_and(|ty| {
            matches!(
                ty,
                Type::TypeAlias(_) | Type::KnownInstance(KnownInstanceType::TypeAliasType(_))
            )
        })
    }

    fn is_unbound_at(&self, name: &str, anchor: &Expr) -> bool {
        let db = self.db();
        let file = self.program_file();
        let index = semantic_index(db, file);
        let Some(scope_id) = index.try_expression_scope_id(anchor) else {
            return true;
        };
        for (ancestor_id, _) in index.ancestor_scopes(scope_id) {
            let scope = ancestor_id.to_scope_id(db, file);
            let table = place_table(db, scope);
            if table
                .symbol_by_name(name)
                .is_some_and(ty_python_core::symbol::Symbol::is_bound)
            {
                return false;
            }
        }
        true
    }

    fn generated_dunder_all(&self) -> Option<GeneratedDunderAll> {
        generated_dunder_all::generated_dunder_all(self.db(), self.program_file()).cloned()
    }

    fn star_export_target(&self, star: &StarExport) -> Option<StarExportTarget<'_>> {
        generated_dunder_all::star_export_target(self.db(), self.program_file(), star)
    }

    fn is_bound_globally(&self, name: &str) -> bool {
        let global = global_scope(self.db(), self.program_file());
        let table = place_table(self.db(), global);
        table
            .symbol_by_name(name)
            .is_some_and(ty_python_core::symbol::Symbol::is_bound)
    }

    fn trailing_block_capture(&self, name: &str, anchor: &ExprName) -> Option<CaptureKind> {
        let db = self.db();
        let file = self.program_file();
        let index = semantic_index(db, file);
        let block_scope = index.try_expression_scope_id(&ExprRef::Name(anchor))?;
        // walk outward from the block's own scope (skipped) to the nearest scope
        // that already binds the name — it decides the declaration
        for (ancestor_id, scope) in index.ancestor_scopes(block_scope).skip(1) {
            let scope_id = ancestor_id.to_scope_id(db, file);
            if !place_table(db, scope_id)
                .symbol_by_name(name)
                .is_some_and(ty_python_core::symbol::Symbol::is_bound)
            {
                continue;
            }
            match scope.kind() {
                ScopeKind::Module => return Some(CaptureKind::Global),
                ScopeKind::Function | ScopeKind::Lambda => return Some(CaptureKind::Nonlocal),
                // class / type-param / type-alias / comprehension scopes are not
                // `global` / `nonlocal` targets — name resolution skips them
                _ => {}
            }
        }
        None
    }

    fn trailing_block_fresh_capture(&self, anchor: &ExprName) -> Option<CaptureKind> {
        let db = self.db();
        let file = self.program_file();
        let index = semantic_index(db, file);
        let block_scope = index.try_expression_scope_id(&ExprRef::Name(anchor))?;
        // the nearest function / module ancestor — where a fresh binding becomes
        // a local (a `nonlocal` target in a function, `global` at module scope)
        for (_, scope) in index.ancestor_scopes(block_scope).skip(1) {
            match scope.kind() {
                ScopeKind::Module => return Some(CaptureKind::Global),
                ScopeKind::Function | ScopeKind::Lambda => return Some(CaptureKind::Nonlocal),
                _ => {}
            }
        }
        None
    }

    fn reads_binding_of(&self, reference: &ExprName, anchor: &Expr) -> Option<CaptureKind> {
        let db = self.db();
        let file = self.program_file();
        let index = semantic_index(db, file);
        let reference_scope = index.try_expression_scope_id(&ExprRef::from(reference))?;
        let target_scope = index.try_expression_scope_id(&ExprRef::from(anchor))?;
        // a reference in the binding's own scope reads the live binding, not a
        // captured copy of it
        if reference_scope == target_scope {
            return None;
        }
        for (ancestor_id, scope) in index.ancestor_scopes(reference_scope) {
            // a class body is skipped by name resolution from a scope nested in
            // it, so a binding there does not answer this reference
            if scope.kind() == ScopeKind::Class && ancestor_id != reference_scope {
                continue;
            }
            if !place_table(db, ancestor_id.to_scope_id(db, file))
                .symbol_by_name(&reference.id)
                .is_some_and(ty_python_core::symbol::Symbol::is_bound)
            {
                continue;
            }
            if ancestor_id != target_scope {
                return None;
            }
            return match scope.kind() {
                ScopeKind::Module => Some(CaptureKind::Global),
                ScopeKind::Function | ScopeKind::Lambda | ScopeKind::Comprehension => {
                    Some(CaptureKind::Nonlocal)
                }
                _ => None,
            };
        }
        None
    }

    fn private_module_symbols(&self) -> Vec<String> {
        SemanticModel::private_module_symbols(self)
            .into_iter()
            .map(|name| name.to_string())
            .collect()
    }

    fn resolves_to_module_scope(&self, reference: &ExprName) -> Option<bool> {
        SemanticModel::resolves_to_module_scope(self, reference)
    }

    fn reads_class_scope_binding(&self, reference: &ExprName) -> Option<bool> {
        SemanticModel::reads_class_scope_binding(self, reference)
    }

    fn name_resolution(&self, reference: &ExprName) -> Option<NameResolution> {
        SemanticModel::name_resolution(self, reference)
    }

    fn binding_class(&self, reference: &ExprName) -> Option<TextRange> {
        SemanticModel::binding_class(self, reference)
    }

    fn type_parameter_list(&self, reference: &ExprName) -> Option<TextRange> {
        SemanticModel::type_parameter_list(self, reference)
    }

    fn is_forward_reference(&self, name: &ExprName) -> Option<bool> {
        SemanticModel::is_forward_reference(self, name)
    }

    fn is_read_deferred(&self, expr: &Expr) -> bool {
        !self.subscripts_are_values() && SemanticModel::is_read_deferred(self, expr)
    }

    fn is_read_as_type_form(&self, expr: &Expr) -> bool {
        SemanticModel::is_read_as_type_form(self, expr)
    }

    fn class_body_member_name(&self, name: &ExprName) -> Option<String> {
        SemanticModel::class_body_member_name(self, name)
    }

    fn class_member_spellings(
        &self,
        class: &ruff_python_ast::StmtClassDef,
        name: &str,
    ) -> Option<(String, String)> {
        SemanticModel::class_member_spellings(self, class, name)
    }

    fn class_pattern_keyword_name(
        &self,
        pattern: &ruff_python_ast::PatternMatchClass,
        keyword: &str,
    ) -> Option<String> {
        SemanticModel::class_pattern_keyword_name(self, pattern, keyword)
    }

    fn shares_a_cell_scope(&self, reference: &ExprName, anchor: &Expr) -> bool {
        let db = self.db();
        let index = semantic_index(db, self.program_file());
        let Some(reference_scope) = index.try_expression_scope_id(&ExprRef::from(reference)) else {
            return false;
        };
        if index.try_expression_scope_id(&ExprRef::from(anchor)) != Some(reference_scope) {
            return false;
        }
        index
            .ancestor_scopes(reference_scope)
            .next()
            .is_some_and(|(_, scope)| {
                matches!(
                    scope.kind(),
                    ScopeKind::Function | ScopeKind::Lambda | ScopeKind::Comprehension
                )
            })
    }

    fn anon_named_tuple_id(&self, tuple: &ExprTuple) -> Option<AnonNamedTupleId> {
        self.anon_named_tuple_class(tuple).map(|class| class.id)
    }

    fn anon_named_tuple_construction(
        &self,
        tuple: &ExprTuple,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<AnonNamedTupleConstruction> {
        if tuple.is_anon_named_tuple
            || tuple.is_anon_named_tuple_value
            || tuple.has_parameter_shape()
            || !tuple.ctx.is_load()
        {
            return None;
        }
        let class = self.anon_named_tuple_class(tuple)?;
        Some(anon_named_tuple_construction(self, class, min_version))
    }

    fn promoted_type_display(
        &self,
        expr: &Expr,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<SynthesizedType> {
        let db = self.db();
        let env = self.program_environment();
        let ty = expr.inferred_type(self)?;
        let promoted = ty
            .promote_numbers_in(db, &env, self.file())
            .promote_class_literals(db, &env);
        spell_for_python(
            db,
            &env,
            self,
            promoted,
            min_version,
            LiteralSpelling::None,
            None,
        )
    }

    fn template_literal_strings(&self, expr: &Expr) -> Option<Vec<String>> {
        let ty = expr.inferred_type(self)?;
        ty_python_semantic::finite_string_set(self.db(), ty)
    }

    fn symbolic_type_fold(
        &self,
        expr: &Expr,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<SynthesizedType> {
        let ty = expr.inferred_type(self)?.through_type_form(self.db());
        // fold concrete types and explicit `Any` (e.g. `dynamic + 1`, which ty
        // resolves to `Any`), but not the `Unknown` / Todo dynamics an
        // *unsupported* operation (`A + B` between two classes) resolves to —
        // leave those untouched so ty's own diagnostic stands
        if ty.is_dynamic() && !matches!(ty, Type::Dynamic(DynamicType::Any)) {
            return None;
        }
        // the fold is written where `expr` stands, so a name bound there — a type
        // parameter of the definition it annotates — is one the output binds
        spell_for_python(
            self.db(),
            &self.program_environment(),
            self,
            ty,
            min_version,
            LiteralSpelling::Source,
            Some(expr),
        )
    }

    fn subscript_type_params(
        &self,
        subscript: &ruff_python_ast::ExprSubscript,
    ) -> Option<Vec<SubscriptTypeParam>> {
        let db = self.db();
        let context = self.subscript_generic_context(subscript)?;
        let env = self.program_environment();
        let spells_defaults = !self.subscripts_a_function(&subscript.value);
        Some(
            context
                .variables(db)
                .enumerate()
                .map(|(index, typevar)| SubscriptTypeParam {
                    name: typevar.name(db).to_string(),
                    given: context.type_param_kind(db, index),
                    kind: TypeParameterShape::of(db, typevar),
                    has_default: typevar.default_type(db).is_some(),
                    spelled_default: fixed_default(db, &env, typevar)
                        .filter(|_| spells_defaults)
                        .map(|default| display_for_python(db, &env, default)),
                })
                .collect(),
        )
    }

    fn unpacked_kwargs(&self, expr: &Expr) -> Reading<Option<UnpackedKwargsLowering>> {
        let readings = unpacked_kwargs_readings(self, expr);
        let Some((first, first_reading)) = readings.first() else {
            return Reading::Agreed(None);
        };
        let Some((other, other_reading)) = readings
            .iter()
            .find(|(_, reading)| reading != first_reading)
        else {
            return Reading::Agreed(first_reading.clone());
        };
        let db = self.db();
        let env = self.program_environment();
        Reading::Conflict(format!(
            "the paths that reach `**{}` disagree on what it unpacks: it is `{}`, {}, on one path \
             and `{}`, {}, on another, and no one spelling of the callable type is right on both",
            &source_text(db, self.file())[expr.range()],
            first.display(db, &env),
            describe_unpacked_kwargs(first_reading.as_ref()),
            other.display(db, &env),
            describe_unpacked_kwargs(other_reading.as_ref()),
        ))
    }

    fn subscript_is_getitem_call(&self, expr: &Expr) -> bool {
        SemanticModel::subscript_is_getitem_call(self, expr)
    }

    fn parameter_list_arguments<'a>(
        &self,
        subscript: &'a ruff_python_ast::ExprSubscript,
    ) -> Vec<&'a ExprTuple> {
        // python writes a parameter list as a list, and `A[(int, str)]` is `A[int, str]` to it
        if !self.file().source_type(self.db()).is_basedpython() {
            return Vec::new();
        }
        self.subscript_type_arguments(subscript)
            .map(|arguments| arguments.parameter_lists(self.db()))
            .unwrap_or_default()
    }

    fn unspecified_parameter_list<'a>(
        &self,
        subscript: &'a ruff_python_ast::ExprSubscript,
    ) -> Option<&'a Expr> {
        SemanticModel::unspecified_parameter_list(self, subscript)
    }

    fn propagate_absent_test(&self, expr: &Expr) -> Option<AbsentTest> {
        let ty = expr.inferred_type(self)?;
        let db = self.db();
        if ty
            .wrapped_optional_value(db, &self.program_environment())
            .is_some()
        {
            return Some(AbsentTest::WrappedOptional);
        }
        let base_exception = KnownClass::BaseException.to_instance(db, &self.program_environment());
        // a symbolic operation, such as the call `a()` of a `some` parameter, is at runtime
        // whatever the type it reduces to holds, so each arm is judged by that type
        let elements: Vec<Type> = match ty {
            Type::Union(union) => union.elements(db).to_vec(),
            other => vec![other],
        }
        .into_iter()
        .map(|element| element.reduce_deferred(db, &self.program_environment()))
        .collect();
        // an exception arm wins over a `None` arm: a `T | E` (or a decomposed
        // `(T ? E)?` carrying both) propagates the error. `Any`/`Unknown` arms
        // are assignable to anything, so exclude them from the exception probe
        if elements.iter().any(|t| {
            !t.is_dynamic() && t.is_assignable_to(db, &self.program_environment(), base_exception)
        }) {
            Some(AbsentTest::Result)
        } else if elements.iter().any(|t| t.is_none(db)) {
            Some(AbsentTest::Optional)
        } else {
            None
        }
    }

    fn wrapped_optional(&self, expr: &Expr) -> bool {
        expr.inferred_type(self).is_some_and(|ty| {
            ty.wrapped_optional_value(self.db(), &self.program_environment())
                .is_some()
        })
    }

    fn optional_wrapper_access(&self, expr: &Expr) -> OptionalWrapperAccess {
        SemanticModel::optional_chain_wrapper_access(self, expr)
    }

    fn chained_force_opens_wrapper(&self, expr: &Expr) -> bool {
        SemanticModel::chained_force_opens_wrapper(self, expr)
    }

    fn optional_wraps(&self, expr: &Expr) -> bool {
        expr.inferred_type(self).is_some_and(
            |ty| matches!(ty, Type::TypeVar(typevar) if !typevar.is_typing_self(self.db())),
        )
    }

    fn operand_guard<'ast>(
        &self,
        function: &'ast ruff_python_ast::StmtFunctionDef,
    ) -> Option<(
        &'ast ruff_python_ast::Parameter,
        ty_python_semantic::ParametricIsPlan,
    )> {
        SemanticModel::operand_guard(self, function)
    }

    fn unbound_class_members(&self, class: &StmtClassDef) -> Vec<ruff_python_ast::name::Name> {
        ty_python_semantic::types::unbound_members::unbound_class_members(self, class)
    }

    fn writes_unbound_class_member(&self, target: &ruff_python_ast::ExprAttribute) -> bool {
        ty_python_semantic::types::unbound_members::writes_unbound_class_member(self, target)
    }

    fn soundness_sites<'ast>(
        &self,
        suite: &'ast [ruff_python_ast::Stmt],
        positions: crate::SoundnessPositions,
    ) -> Vec<ty_python_semantic::types::soundness_sites::SoundnessSite<'ast>> {
        ty_python_semantic::types::soundness_sites::soundness_sites(self, suite, positions)
    }

    fn inherited_parameter_default(&self, parameter: &ParameterWithDefault) -> Option<String> {
        ty_python_semantic::types::ide_support::inherited_parameter_default(self, parameter)
    }

    fn repeated_underscore_lowering(
        &self,
        function: &StmtFunctionDef,
    ) -> Option<Result<UnderscoreLowering, UnderscoreRefusal>> {
        ty_python_semantic::types::ide_support::repeated_underscore_lowering(self, function)
    }

    fn repeated_underscore_read(&self, name: &ExprName) -> Option<RepeatedUnderscoreRead> {
        ty_python_semantic::types::ide_support::repeated_underscore_read_of(self, name)
    }

    fn refers_to_own_underscore(&self, function: &StmtFunctionDef) -> bool {
        ty_python_semantic::types::ide_support::refers_to_own_underscore(self, function)
    }

    fn cast_check_plan(&self, type_expr: &Expr) -> Option<CastCheck> {
        LoweringModel::checked_cast_plan(self, type_expr)
    }

    fn cast_is_redundant(&self, value: &Expr, target: &Expr) -> bool {
        let (Some(value_ty), Some(target_ty)) =
            (value.inferred_type(self), target.inferred_type(self))
        else {
            return false;
        };
        ty_python_semantic::types::soundness::cast_is_redundant(
            self.db(),
            &self.program_environment(),
            value_ty,
            target_ty,
        )
    }

    fn cast_target_is_unverifiable(&self, type_expr: &Expr) -> bool {
        let Some(ty) = type_expr.inferred_type(self) else {
            return false;
        };
        ty_python_semantic::types::soundness::cast_target_is_unverifiable_protocol(
            self.db(),
            &self.program_environment(),
            self.file(),
            ty,
        )
    }

    fn trailing_lambda_keyword(&self, callee: &Expr) -> Option<String> {
        SemanticModel::trailing_lambda_keyword(self, callee)
    }

    fn trailing_lambda_callback_has_receiver(&self, block: &StmtFunctionDef) -> bool {
        SemanticModel::trailing_lambda_callback_has_receiver(self, block)
    }

    fn trailing_lambda_callee_is_once(&self, callee: &Expr) -> bool {
        SemanticModel::trailing_lambda_callee_is_once(self, callee)
    }

    fn implicit_context_arguments(
        &self,
        call: &ExprCall,
    ) -> Result<Vec<ImplicitContextArgument>, String> {
        // a call through an optional chain (`a?.m()`) calls the callee that is present
        let Some(callee) = self.chain_receiver_type(&call.func) else {
            return Ok(Vec::new());
        };
        implicit_context_arguments_written(
            ty_python_semantic::types::context_params::implicit_context_arguments(
                self.db(),
                &self.program_environment(),
                self.file(),
                callee,
                call,
            ),
        )
    }

    fn implicit_block_context_arguments(
        &self,
        callee_expr: &Expr,
    ) -> Result<Vec<ImplicitContextArgument>, String> {
        let Some(callee) = self.chain_receiver_type(callee_expr) else {
            return Ok(Vec::new());
        };
        implicit_context_arguments_written(
            ty_python_semantic::types::context_params::implicit_block_context_arguments(
                self.db(),
                &self.program_environment(),
                self.file(),
                callee,
                callee_expr,
            ),
        )
    }

    fn is_string_like(&self, expr: &Expr) -> bool {
        let Some(ty) = expr.inferred_type(self) else {
            return false;
        };
        let db = self.db();
        // a gradual *member* is assignable to `str` as readily as the whole type is, so
        // `Unknown & ~int` would answer yes here and have the rewrite applied to a value
        // that is not a string at all
        !ty.is_dynamic()
            && !ty.has_gradual_member(db, &self.program_environment())
            && ty.is_assignable_to(
                db,
                &self.program_environment(),
                KnownClass::Str.to_instance(db, &self.program_environment()),
            )
    }

    fn annotation_is_character(&self, annotation: &Expr) -> bool {
        annotation.inferred_type(self).is_some_and(|ty| {
            character::denotes_character(self.db(), &self.program_environment(), ty)
        })
    }

    fn is_character_instance(&self, expr: &Expr) -> bool {
        expr.inferred_type(self).is_some_and(|ty| {
            character::is_character_instance(self.db(), &self.program_environment(), ty)
        })
    }

    fn framework_class_role(&self, class_def: &StmtClassDef) -> Option<FrameworkRole> {
        let ty = class_def.inferred_type(self)?;
        let class = ty.as_class_literal()?;
        ty_python_semantic::types::class_framework_role(self.db(), class)
    }

    fn sealed_classes_listing(&self, class_def: &StmtClassDef) -> SealedListing {
        ty_python_semantic::types::ide_support::sealed_classes_listing(self, class_def)
    }

    fn inferred_annotation(
        &self,
        expr: &Expr,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Option<SynthesizedType> {
        let db = self.db();
        let env = self.program_environment();
        let ty = expr.inferred_type(self)?;
        // a dynamic part (`Unknown` from an empty `[]`, an unresolved import,
        // `Any`) has no faithful annotation — leave the assignment bare
        if ty.has_dynamic(db, &env) {
            return None;
        }
        // a class object's own type has no annotation form (`int` reads as
        // `<class 'int'>`); `type[int]` is its promoted form, and the type ty
        // itself reads back off the undeclared attribute through an instance
        let promoted = ty
            .promote_numbers_in(db, &env, self.file())
            .promote_class_literals(db, &env);
        spell_for_python(
            db,
            &env,
            self,
            promoted,
            min_version,
            LiteralSpelling::None,
            Some(expr),
        )
    }

    fn class_body_annotation_is_semantic(&self, class_def: &StmtClassDef) -> bool {
        class_def
            .inferred_type(self)
            .and_then(Type::as_class_literal)
            .is_some_and(|class| {
                ty_python_semantic::types::class_body_annotation_is_semantic(self.db(), class)
            })
    }

    fn inferred_base_type_arguments(
        &self,
        class_def: &StmtClassDef,
        min_version: ruff_python_ast::PythonVersion,
    ) -> Vec<(TextRange, Option<Vec<SpelledBaseArgument>>)> {
        let db = self.db();
        let env = self.program_environment();
        ty_python_semantic::types::ide_support::inferred_base_type_arguments(self, class_def)
            .into_iter()
            .map(|(range, arguments)| {
                // a base is evaluated where it is written, so that is where its arguments have
                // to resolve
                let base = class_def.bases().iter().find(|base| base.range() == range);
                let spelled = arguments
                    .into_iter()
                    .map(|argument| {
                        let (ty, unpacked) = match argument {
                            BaseTypeArgument::Type(ty) => (ty, false),
                            BaseTypeArgument::Unpacked(ty) => (ty, true),
                        };
                        let spelled = spell_for_python(
                            db,
                            &env,
                            self,
                            ty,
                            min_version,
                            LiteralSpelling::None,
                            base,
                        )?;
                        Some(if unpacked {
                            SpelledBaseArgument::Unpacked(spelled)
                        } else {
                            SpelledBaseArgument::Type(spelled)
                        })
                    })
                    .collect::<Option<Vec<_>>>();
                (range, spelled)
            })
            .collect()
    }

    fn extension_backing_function(&self, class_def: &StmtClassDef, member: &str) -> Option<String> {
        let class = class_def.inferred_type(self)?.as_class_literal()?;
        ty_python_semantic::extension_backing_function(self.db(), class, member)
    }

    fn extension_member_kind(
        &self,
        class_def: &StmtClassDef,
        member: &str,
    ) -> Option<ty_python_semantic::ExtensionMemberKind> {
        let class = class_def.inferred_type(self)?.as_class_literal()?;
        ty_python_semantic::extension_member_kind(self.db(), class, member)
    }

    fn decides_receiver_binding(&self, decorator: &ruff_python_ast::Decorator) -> bool {
        decorator
            .expression
            .inferred_type(self)
            .is_some_and(|decorator| {
                ty_python_semantic::decides_receiver_binding(self.db(), decorator)
            })
    }

    fn static_resource(&self, path: &str, binding: &str) -> Result<String, String> {
        let file = ty_python_semantic::resolve_static_resource(self.db(), self.file(), path)
            .map_err(|error| error.to_string())?;
        ty_python_semantic::render_as(self.db(), file, binding)
            .map(|rendered| rendered.source)
            .map_err(|error| error.to_string())
    }
}

/// Render a type as python source text. ty's own display is written for the reader of a
/// diagnostic, where a symbolic arithmetic operation is shown as the expression it stands
/// for (`I + 1`); emitting that would evaluate `_I + 1` on a `TypeVar` object at import, so
/// the transpiler asks for the type it reduces to instead
/// the last component of a name or a dotted name — `List` for both `List` and
/// `typing.List`
///
/// every spelling that takes type arguments is written one of those two ways, so
/// a transform looking for one asks for the trailing name and then asks
/// [`TypeInfo::subscript_is_type_context`] whether the whole thing is a type. the
/// two questions are separate on purpose: the name alone cannot tell
/// `typing.List` from an unrelated `mine.List`, and the type alone cannot tell
/// `Callable` from any other generic
pub(crate) fn trailing_name(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Name(name) => Some(name.id.as_str()),
        Expr::Attribute(attribute) => Some(attribute.attr.id.as_str()),
        _ => None,
    }
}

fn display_for_python<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> String {
    ty.display_with(
        db,
        env,
        DisplaySettings::default().with_reduced_symbolic_operations(),
    )
    .to_string()
}

/// `class` with each field's type spelled for the emitted python
fn anon_named_tuple_construction<'db>(
    model: &LoweringModel<'db>,
    class: AnonNamedTupleClass<'db>,
    min_version: ruff_python_ast::PythonVersion,
) -> AnonNamedTupleConstruction {
    let db = model.db();
    let env = model.program_environment();
    let fields = class
        .fields
        .into_iter()
        .map(|(name, ty)| {
            let field = if let Some(nested) = AnonNamedTupleClass::of(db, &env, ty) {
                AnonNamedTupleField::NamedTuple(anon_named_tuple_construction(
                    model,
                    nested,
                    min_version,
                ))
            } else {
                spell_for_python(
                    db,
                    &env,
                    model,
                    ty,
                    min_version,
                    LiteralSpelling::Python,
                    None,
                )
                .map_or(
                    AnonNamedTupleField::Unspellable,
                    AnonNamedTupleField::Spelled,
                )
            };
            (name.to_string(), field)
        })
        .collect();
    AnonNamedTupleConstruction {
        id: class.id,
        fields,
    }
}

/// how [`spell_for_python`] spells a literal type
#[derive(Clone, Copy, PartialEq, Eq)]
enum LiteralSpelling {
    /// as `Literal` — which is not among the names basedpython imports for a synthesized
    /// annotation, so a type holding one has no spelling
    None,
    /// as `Literal[1]`, whose import is asked for
    Python,
    /// as `Literal[1]`, with a float as basedpython writes it, for a caller that lowers that itself
    Source,
}

/// Spell `ty` as a type expression the *emitted* file can resolve, or `None` when it has
/// no such spelling.
///
/// Two things can go wrong with a raw display. It may not be a type expression at all — a
/// module, a callable in arrow form — which the reparse rejects. Or it may parse while
/// naming something the output does not bind: a class the file never imported, a class
/// whose bare name is taken there by the module it lives in (`datetime`), a `typing` name
/// the source never mentions. [`Type::source_spelling_in`] settles the classes by
/// qualifying them and reporting the module to import; the `typing` names ride the same
/// table [`implicit_typing`](super::transforms::implicit_typing) uses for names the source
/// does write, which never sees a synthesized annotation.
///
/// A name it can place neither way is a refusal, not an omission: dropped, it reaches the
/// emitted file unresolved — ty spells a generator's element type `types.GeneratorType[
/// Literal[1], None, None]`, and `Literal` is not one of the names basedpython binds. And
/// the modules reported are only those the spelling actually names, because the reporting
/// is per-type rather than per-name: ty names `types` for the type spelled `None`, which
/// bought an emitted file a `if TYPE_CHECKING: import types` it never read.
///
/// `literal` makes `Literal` a `typing` name like the implicit ones, for a caller that
/// writes the import it needs: a symbolic fold, whose answer is so often a literal type.
/// `written_at` is where the spelling is written, when that is an expression of the source:
/// a name bound in scope there resolves too
fn spell_for_python<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: &LoweringModel<'db>,
    ty: Type<'db>,
    min_version: ruff_python_ast::PythonVersion,
    literals: LiteralSpelling,
    written_at: Option<&Expr>,
) -> Option<SynthesizedType> {
    let settings = DisplaySettings::default().with_reduced_symbolic_operations();
    let spelling = ty.source_spelling_in(
        db,
        env,
        model.program_file(),
        settings.with_nominal_values(literals != LiteralSpelling::Source),
    )?;
    let text = strip_binding_context_suffix(&spelling.text);
    let read = names_read(&text)?;

    let mut modules = spelling.modules;
    modules.retain(|module| read.iter().any(|name| name == module));
    // a name the display writes that is neither a class nor a module is a `typing` special
    // form's, whatever the module binds under it — `Literal` in `Literal[1]` — and is written
    // under the name the lowering imports it by
    let typing_names: Vec<&'static str> = read
        .iter()
        .filter(|name| !spelling.bare_classes.contains(name) && !modules.contains(name))
        .filter_map(|name| typing_name(name, literals != LiteralSpelling::None))
        .collect();

    let forward = spelling.reads_nested_class
        || written_at.is_some_and(|anchor| {
            read.iter().any(|name| {
                !modules.contains(name)
                    && !typing_names.contains(&name.as_str())
                    && reads_module_name_before_bound(model, name, anchor)
            })
        });
    let spelled = SynthesizedType {
        text,
        modules,
        typing_names,
        forward,
        refuses_subscript: spelling.refuses_subscript,
        module_private: spelling.module_private_classes,
        type_parameters: spelling.type_parameters,
        implicit_classes: spelling.implicit_classes,
    };
    resolvable_in_output(
        model,
        min_version,
        &spelled,
        &spelling.bare_classes,
        &read,
        written_at,
    )
    .then_some(spelled)
}

/// whether `name`, read at `anchor`, means a module-level name the module has not bound yet
/// when python evaluates `anchor`: one whose every binding is a statement that ends after it,
/// such as the class whose header `anchor` is part of. a name an enclosing scope binds — the
/// type parameter of a generic class, read in its header — is not the module's
fn reads_module_name_before_bound(model: &SemanticModel<'_>, name: &str, anchor: &Expr) -> bool {
    let db = model.db();
    let file = model.program_file();
    let index = semantic_index(db, file);
    let Some(scope_id) = index.try_expression_scope_id(anchor) else {
        return false;
    };
    let global = global_scope(db, file);
    let bound_in_enclosing = index
        .ancestor_scopes(scope_id)
        .map(|(ancestor, _)| ancestor.to_scope_id(db, file))
        .filter(|scope| *scope != global)
        .any(|scope| {
            place_table(db, scope)
                .symbol_by_name(name)
                .is_some_and(ty_python_core::symbol::Symbol::is_bound)
        });
    if bound_in_enclosing {
        return false;
    }
    let Some(symbol) = place_table(db, global).symbol_id(name) else {
        return false;
    };
    let module = parsed_module(db, file.python_file(db)).load(db);
    !use_def_map(db, global)
        .reachable_symbol_bindings(symbol)
        .filter_map(|binding| binding.binding.definition())
        .any(|definition| definition.full_range(db, &module).range().end() <= anchor.start())
}

/// the `typing` name `name` is, when ty's display writes it for a special form rather than
/// for a class: one basedpython binds implicitly, or, when `literal`, `Literal`
fn typing_name(name: &str, literal: bool) -> Option<&'static str> {
    ruff_python_stdlib::basedpython::implicit_typing_name(name)
        .or_else(|| (literal && name == "Literal").then_some("Literal"))
}

/// Whether every name `spelled` reads will resolve in the emitted file.
///
/// [`spell_for_python`] accounts for two kinds of name it has to import — a qualified
/// class's module, and a `typing` name basedpython binds implicitly. What is left is fine
/// only if the output binds it anyway: a builtin, a name the source's own global scope
/// binds, which the emitted file keeps, or — when the spelling is written in place of a source
/// expression — a name bound in scope there, such as the type parameter of a generic
/// signature it annotates. Anything else would reach the output unresolved, so the spelling
/// is refused rather than written with a name that is not there.
fn resolvable_in_output(
    model: &LoweringModel<'_>,
    min_version: ruff_python_ast::PythonVersion,
    spelled: &SynthesizedType,
    bare_classes: &[String],
    read: &[String],
    written_at: Option<&Expr>,
) -> bool {
    read.iter().all(|name| {
        spelled.modules.iter().any(|module| module == name)
            || spelled.typing_names.contains(&name.as_str())
            || bare_classes.contains(name)
            || model.is_bound_globally(name)
            || written_at.is_some_and(|anchor| !model.is_unbound_at(name, anchor))
            || ruff_python_stdlib::builtins::is_python_builtin(name, min_version.minor, false)
    })
}

/// the root names `text` reads, or `None` when it is not an expression at all
pub(crate) fn names_read(text: &str) -> Option<Vec<String>> {
    let parsed = parse_expression(text).ok()?;
    let mut names = NameCollector(Vec::new());
    ruff_python_ast::visitor::Visitor::visit_expr(&mut names, parsed.expr());
    Some(names.0)
}

/// The names a spelled type reads at its roots — `decimal` in `decimal.Decimal`, `Never`
/// in `Never | None`. An attribute's member is not a `Name`, so only roots are collected
struct NameCollector(Vec<String>);

impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for NameCollector {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Name(name) = expr {
            self.0.push(name.id.to_string());
        }
        ruff_python_ast::visitor::walk_expr(self, expr);
    }
}

/// Strip ty's `@<scope>` binding-context suffix from type variable display
/// (e.g. `T@render` → `T`, `dict[str, T@render]` → `dict[str, T]`). Used
/// when feeding ty's display string back into emitted Python source where
/// the suffix would be invalid syntax
fn strip_binding_context_suffix(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            // skip `@` and any following identifier chars
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

/// how `**expr` unpacks on each path that reaches it, what the name holds where it is read, whether
/// or not the checker inferred it there: it does not infer the types of a callable type written as
/// a value. each path comes with what it binds, and `None` for one that unpacks nothing the
/// lowering can name. a dynamic path constrains nothing, unless every path is one. empty when the
/// name holds nothing
fn unpacked_kwargs_readings<'db>(
    model: &LoweringModel<'db>,
    expr: &Expr,
) -> Vec<(Type<'db>, Option<UnpackedKwargsLowering>)> {
    let db = model.db();
    let env = &model.program_environment();
    let ReferencePaths { paths, dynamic } = model.reference_paths(expr);
    let members = if paths.is_empty() { dynamic } else { paths };
    members
        .into_iter()
        .map(|ty| {
            // an unresolved name (but not an explicit `Any`) tells us nothing, so keep the
            // `ParamSpec` reading rather than committing to a shape from a type we don't have
            if ty.is_dynamic() && !matches!(ty, Type::Dynamic(DynamicType::Any)) {
                return (ty, Some(UnpackedKwargsLowering::ParameterPack));
            }
            let reading = ty.unpacked_kwargs(db, env).map(|unpacked| match unpacked {
                UnpackedKwargs::ParameterPack => UnpackedKwargsLowering::ParameterPack,
                UnpackedKwargs::TypedDict => UnpackedKwargsLowering::TypedDict,
                UnpackedKwargs::Protocol(members) => UnpackedKwargsLowering::Protocol(
                    members
                        .into_iter()
                        .map(|(name, ty)| {
                            (
                                name.to_string(),
                                strip_binding_context_suffix(&display_for_python(db, env, ty)),
                            )
                        })
                        .collect(),
                ),
            });
            (ty, reading)
        })
        .collect()
}

/// what a path unpacks, in words, which two paths a refusal names may display alike
fn describe_unpacked_kwargs(reading: Option<&UnpackedKwargsLowering>) -> String {
    match reading {
        Some(UnpackedKwargsLowering::ParameterPack) => "a `ParamSpec`".to_owned(),
        Some(UnpackedKwargsLowering::TypedDict) => "a `TypedDict`".to_owned(),
        Some(UnpackedKwargsLowering::Protocol(members)) => format!(
            "a protocol of the keyword parameters `{}`",
            members
                .iter()
                .map(|(name, ty)| format!("{name}: {ty}"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        None => "which is nothing a callable type can unpack".to_owned(),
    }
}

/// the implicit context arguments ty resolved for a call, as the lowering writes them, or
/// the error that keeps it from writing them
fn implicit_context_arguments_written(
    implicit: ty_python_semantic::types::context_params::ImplicitContextArguments,
) -> Result<Vec<ImplicitContextArgument>, String> {
    if let Some(parameter) = implicit.from_repeated_underscore.first() {
        return Err(format!(
            "a repeated `_` parameter cannot supply the context argument `{parameter}`"
        ));
    }
    if implicit.for_repeated_underscore {
        return Err(
            "a context argument cannot be supplied implicitly for a repeated `_` parameter"
                .to_string(),
        );
    }
    Ok(implicit
        .arguments
        .into_iter()
        .map(|argument| ImplicitContextArgument {
            keyword: argument.keyword.to_string(),
            variable: match argument.value {
                ImplicitContextValue::Variable(variable) if variable.is_block_receiver => {
                    ContextVariable::Named(RECEIVER_PARAMETER.to_string())
                }
                ImplicitContextValue::Variable(variable) if variable.is_module_private => {
                    ContextVariable::ModulePrivate(variable.variable.to_string())
                }
                ImplicitContextValue::Variable(variable) => {
                    ContextVariable::Named(variable.variable.to_string())
                }
                ImplicitContextValue::CallSite(site) => ContextVariable::CallSite {
                    call: site.call,
                    parent: site.parent.map(|parent| parent.declaration.range()),
                },
            },
        })
        .collect())
}
