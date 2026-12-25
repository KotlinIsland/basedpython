use std::sync::OnceLock;

use compact_str::CompactString;
use ruff_db::PythonFile;
use ruff_db::files::{File, FilePath};
use ruff_db::parsed::{parsed_module, parsed_string_annotation};
use ruff_db::source::{line_index, source_text};
use ruff_python_ast::find_node::CoveringNode;
use ruff_python_ast::helpers::{is_optional_chain_link, is_top_star_marker};
use ruff_python_ast::{self as ast, ExprStringLiteral, ModExpression, PythonVersion};
use ruff_python_ast::{Expr, ExprRef, name::Name};
use ruff_python_parser::Parsed;
use ruff_source_file::LineIndex;
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{
    ImportingFile, KnownModule, Module, ModuleName, list_modules, resolve_module,
    resolve_module_for_import_from,
};

use crate::Db;
use crate::RuntimeSpelling;
use crate::place::definitions::{DefinitionResolution, definitions_for_module_global};
use crate::place::implicit_globals::all_implicit_module_globals;
use crate::place::{
    ModuleGlobals, builtins_module_scope, implicit_builtins_symbol_scope, imported_symbol,
};
use crate::place_load::{PlaceLoadMode, PlaceLoadResolver};
use crate::types::AnonNamedTupleClass;
use crate::types::GenericContext;
use crate::types::TypeExpressionFlags;
use crate::types::check_order::{InferredInCheckOrder, infer_file_in_check_order};
use crate::types::ide_support::{
    ImportAliasResolution, definition_for_name, type_params_named_from, type_params_named_in,
};
use crate::types::implicit_names::implicit_name;
use crate::types::list_members::{
    MemberNames, NameFilter, all_members, members_matching, reachable_members,
};
use crate::types::place_stability::{narrows_place, unnarrowed_name_type};
use crate::types::reified_infer::{
    ArgVariance, BareGenericCall, CallSpecialization, DistributedRow, ForwardedTypeParams,
    TypeParamCells, WrittenTarget, distributed_call_rows,
};
use crate::types::runtime_spelling::RuntimeSite;
use crate::types::soundness::CastCheck;
use crate::types::type_arguments::{
    EmptySlice, TypeArgumentBinding, TypeArgumentParameter, TypeArgumentSlot, bind_type_arguments,
    empty_slice_reading, type_argument_nodes,
};
use crate::types::{
    BoundMethodType, BoundTypeVarInstance, ClassLiteral, ClassPatternPositionalResult,
    ClassPatternPositionalSource, ClassType, CycleDetector, KnownClass, KnownInstanceType,
    OptionalWrapperAccess, ProgramEnvironment, SpecialFormType, Type, TypeAliasType,
    TypeQualifiers, binding_type, class_pattern_positional_result,
    class_pattern_positional_sources, infer_complete_scope_types, infer_definition_types,
    inferred_declaration, is_discarded_dict_key_assignment, optional_chain_present,
};
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::node_key::NodeKey;
use ty_python_core::place::PlaceExpr;
use ty_python_core::place_table;
use ty_python_core::scope::{FileScopeId, NodeWithScopeRef, Scope};
use ty_python_core::semantic_index;
use ty_python_core::symbol::Symbol;
use ty_python_core::{Program, ProgramFile};

/// each of `names` a star import in the module scope of `file` binds, with the import. what a star
/// import binds is what the module it imports exports, which takes the checker to say
pub fn star_imported_names<'a>(
    db: &dyn crate::Db,
    file: ty_python_core::ProgramFile,
    names: impl Iterator<Item = &'a str>,
) -> Vec<(String, ruff_text_size::TextRange)> {
    let scope = ty_python_core::global_scope(db, file);
    let table = ty_python_core::place_table(db, scope);
    let use_def = ty_python_core::use_def_map(db, scope);
    let module = ruff_db::parsed::parsed_module(db, file.python_file(db)).load(db);
    names
        .filter_map(|name| {
            let bindings = use_def.reachable_symbol_bindings(table.symbol_id(name)?);
            bindings
                .filter_map(|binding| binding.binding.definition())
                .find_map(|definition| match definition.kind(db) {
                    ty_python_core::definition::DefinitionKind::StarImport(import) => {
                        Some((name.to_owned(), import.import(&module).range()))
                    }
                    _ => None,
                })
        })
        .collect()
}

/// what python binds the first parameter of a method to
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MethodReceiver {
    /// the instance it is called through
    Instance,
    /// the class it is called through, as a `classmethod` and `__new__` are given it
    Class,
}

/// basedpython: what a name binds on each path that reaches it, apart from the dynamic paths, which
/// constrain nothing, as gradual typing reads them — see [`SemanticModel::reference_paths`]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReferencePaths<'db> {
    /// what each path that is not dynamic binds
    pub paths: Vec<Type<'db>>,
    /// the dynamic paths
    pub dynamic: Vec<Type<'db>>,
}

/// The primary interface the LSP should use for querying semantic information about a [`File`].
///
/// Although you can in principle freely construct this type given a `db` and `file`, you should
/// try to construct this at the start of your analysis and thread the same instance through
/// the full analysis.
///
/// The primary reason for this is that it manages traversing into the sub-ASTs of string
/// annotations (see [`Self::enter_string_annotation`]). When you do this you will be handling
/// AST nodes that don't belong to the file's AST (or *any* file's AST). These kinds of nodes
/// will result in panics and confusing results if handed to the wrong subsystem. `SemanticModel`
/// methods will automatically handle using the string literal's AST node when necessary.
pub struct SemanticModel<'db> {
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    /// If `Some` then this `SemanticModel` is for analyzing the sub-AST of a string annotation.
    /// This expression will be used as a witness to the scope/location we're analyzing.
    in_string_annotation_expr: Option<Box<Expr>>,
}

impl<'db> SemanticModel<'db> {
    pub fn new(db: &'db dyn Db, file: ProgramFile<'db>) -> Self {
        Self {
            db,
            file,
            in_string_annotation_expr: None,
        }
    }

    /// basedpython: what inference solved the callee's own type parameters to at `call`
    pub(crate) fn call_solution(
        &self,
        call: &ast::ExprCall,
    ) -> Option<crate::types::exceptions::CallSolution<'db>> {
        let file = self.program_file();
        let file_scope =
            semantic_index(self.db, file).try_expression_scope_id(&ExprRef::from(call))?;
        infer_complete_scope_types(self.db, file_scope.to_scope_id(self.db, file))
            .call_solution(call)
    }

    /// basedpython: the variance of each type parameter of the class `class` defines, when one
    /// of them varies, which only the checker can say: python records none for a pep 695
    /// parameter
    pub fn class_variances(&self, class: &ast::StmtClassDef) -> Option<Box<[ArgVariance]>> {
        let literal = basedpython_class_type(self, class)?.as_class_literal()?;
        crate::types::reified_infer::class_variances(self.db, literal)
    }

    /// basedpython: [`Self::class_variances`], read past whatever decorates the class
    pub fn declared_class_variances(
        &self,
        class: &ast::StmtClassDef,
    ) -> Option<Box<[ArgVariance]>> {
        let index = semantic_index(self.db, self.program_file());
        let literal =
            crate::types::original_class_type(self.db, index.try_definition(self.db, class)?)?;
        crate::types::reified_infer::class_variances(self.db, literal)
    }

    /// basedpython: what the runtime has to be told of the classes `expr`, read as a type, names,
    /// because what the checker read of them is in no object the runtime holds, as a row of python
    /// data by the path that names what it describes
    pub fn told_classes(&self, expr: &ast::Expr) -> std::collections::BTreeMap<String, String> {
        use crate::types::told_classes::{told_classes_of_class_read, told_classes_of_type};
        let env = self.program_environment();
        expr.inferred_type(self)
            .map_or_else(Default::default, |ty| match expr {
                // a name reads the class it names, however a type argument reads it
                ast::Expr::Name(_) | ast::Expr::Attribute(_) => {
                    (*told_classes_of_class_read(self.db, &env, ty)).clone()
                }
                _ => (*told_classes_of_type(self.db, &env, ty)).clone(),
            })
    }

    /// basedpython: [`Self::told_classes`], of `expr`, a base of a class
    pub fn told_classes_of_base(
        &self,
        expr: &ast::Expr,
    ) -> std::collections::BTreeMap<String, String> {
        expr.inferred_type(self)
            .map_or_else(Default::default, |ty| {
                (*crate::types::told_classes::told_classes_of_class_read(
                    self.db,
                    &self.program_environment(),
                    ty,
                ))
                .clone()
            })
    }

    /// basedpython: whether `expr` reads `typing.Self`
    pub fn reads_typing_self(&self, expr: &ast::Expr) -> bool {
        expr.inferred_type(self)
            .is_some_and(|ty| crate::types::told_classes::is_typing_self(self.db, ty))
    }

    /// basedpython: whether subscripting `value` gives a function type arguments it keeps as
    /// runtime values
    pub fn subscript_specializes_reified_function(&self, value: &ast::Expr) -> bool {
        value.inferred_type(self).is_some_and(|ty| {
            crate::types::subscript::specializes_reified_function_on_subscript(self.db, ty)
        })
    }

    /// basedpython: whether `value` is a generic class that nothing in view attests the runtime
    /// can subscript at `min_version`
    pub fn class_subscript_is_unattested(
        &self,
        value: &ast::Expr,
        min_version: PythonVersion,
    ) -> bool {
        value.inferred_type(self).is_some_and(|ty| {
            crate::types::reified_infer::class_subscript_is_unattested(
                self.db,
                &self.program_environment(),
                ty,
                min_version,
            )
        })
    }

    /// basedpython: whether `subscript`, read as a type, is a specialization every instance holds
    /// of a class the runtime refuses to subscript, as `range[int]` is, which the lowering writes
    /// as the class (see `types::reified_infer::is_its_unsubscriptable_class`)
    pub fn subscript_is_its_class(&self, subscript: &ast::ExprSubscript) -> bool {
        let env = &self.program_environment();
        // a type argument records the type it spells, the instance type, where a subscript
        // read as a value records the class it evaluates to
        let alias = match subscript.inferred_type(self) {
            Some(Type::GenericAlias(alias)) => alias,
            Some(Type::NominalInstance(instance)) => match instance.class(self.db, env) {
                ClassType::Generic(alias) => alias,
                ClassType::NonGeneric(_) => return false,
            },
            _ => return false,
        };
        crate::types::reified_infer::is_its_unsubscriptable_class(self.db, env, alias)
    }

    /// basedpython: whether the runtime refuses to subscript `value`, to the best of what the
    /// checker knows
    pub fn class_subscript_is_refused(&self, value: &ast::Expr) -> bool {
        value.inferred_type(self).is_some_and(|ty| {
            crate::types::reified_infer::class_subscript_is_refused(
                self.db,
                &self.program_environment(),
                ty,
            )
        })
    }

    /// basedpython: the operand parameter of the `.by` operator dunder `function`, and the test
    /// it makes of it where its body begins, handing back an operand the test fails as
    /// `NotImplemented`. `None` for a method that makes no test, and for one whose operand the
    /// runtime can't test, which the checker reports
    pub fn operand_guard<'ast>(
        &self,
        function: &'ast ast::StmtFunctionDef,
    ) -> Option<(
        &'ast ast::Parameter,
        crate::types::reified_infer::ParametricIsPlan,
    )> {
        if !ty_python_core::operator_dunders::hands_back_operands(function.name.as_str()) {
            return None;
        }
        let parameters = &function.parameters;
        let operand = parameters
            .posonlyargs
            .iter()
            .chain(&parameters.args)
            .nth(1)?;
        let definition =
            semantic_index(self.db, self.program_file()).try_definition(self.db, function)?;
        let (_, in_check_order) = crate::types::check_order::infer_scope_in_check_order(
            self.db,
            definition.scope(self.db),
        );
        match crate::types::operand_guard(
            self.db,
            &self.program_environment(),
            function,
            in_check_order,
        )? {
            crate::types::OperandGuard::Test(plan) => Some((&operand.parameter, plan)),
            crate::types::OperandGuard::Untestable(_) => None,
        }
    }

    /// basedpython: what python binds the first parameter of the method `function` to, which is
    /// none of its business if it is a `staticmethod`
    pub fn method_receiver(&self, function: &ast::StmtFunctionDef) -> Option<MethodReceiver> {
        let definition =
            semantic_index(self.db, self.program_file()).try_definition(self.db, function)?;
        let inference = crate::types::infer_definition_types(self.db, definition);
        let function_type = inference
            .undecorated_type()
            .unwrap_or_else(|| inference.binding_type(definition))
            .as_function_literal()?;
        if function_type.is_classmethod(self.db)
            || crate::types::function::is_implicit_staticmethod(function.name.as_str())
        {
            Some(MethodReceiver::Class)
        } else if function_type.is_staticmethod(self.db) {
            None
        } else {
            Some(MethodReceiver::Instance)
        }
    }

    /// basedpython: the type parameters of `function` its body forwards into a specialization
    /// without its source reifying them. see [`ForwardedTypeParams`]
    pub fn forwarded_type_params(&self, function: &ast::StmtFunctionDef) -> ForwardedTypeParams {
        let file = self.program_file();
        semantic_index(self.db, file)
            .try_node_scope(NodeWithScopeRef::Function(function))
            .map_or_else(ForwardedTypeParams::default, |scope| {
                crate::types::reified_infer::forwarded_type_params(
                    self.db,
                    scope.to_scope_id(self.db, file),
                )
                .clone()
            })
    }

    pub fn db(&self) -> &'db dyn Db {
        self.db
    }

    /// basedpython: the type a subscript of `value` is looked up against: `value`'s own, less
    /// the `None` an optional chain it is a link of short-circuits with, since the chain never
    /// reaches the subscript then (`d?.m` in `d?.m[int]`)
    fn subscripted_type(&self, value: &ast::Expr) -> Option<Type<'db>> {
        self.chain_receiver_type(value)
    }

    /// basedpython: the generic `subscript` specializes, with the type parameters
    /// [`Self::subscript_generic_context`] gives
    fn subscript_generic(
        &self,
        subscript: &ast::ExprSubscript,
    ) -> Option<(SubscriptedGeneric<'db>, GenericContext<'db>)> {
        if subscript.is_type_decoration || subscript.is_typeof {
            return None;
        }
        self.subscripted_generic(&subscript.value)
    }

    /// basedpython: the generic a specializing subscript of `value` specializes
    fn subscripted_generic(
        &self,
        value: &ast::Expr,
    ) -> Option<(SubscriptedGeneric<'db>, GenericContext<'db>)> {
        let db = self.db;
        match self.subscripted_type(value)? {
            Type::ClassLiteral(class)
                if !class.is_tuple(db)
                    && !class.is_known(db, KnownClass::Type)
                    && class.as_static().is_some() =>
            {
                Some((SubscriptedGeneric::Class(class), class.generic_context(db)?))
            }
            Type::KnownInstance(KnownInstanceType::TypeAliasType(alias))
                if alias.specialization(db).is_none() =>
            {
                Some((
                    SubscriptedGeneric::TypeAlias(alias),
                    alias.generic_context(db)?,
                ))
            }
            Type::FunctionLiteral(function) => Some((
                SubscriptedGeneric::Function(function),
                function.explicit_specialization_context(db)?,
            )),
            Type::BoundMethod(method) => Some((
                SubscriptedGeneric::Method(method),
                method.explicit_specialization_context(db)?,
            )),
            _ => None,
        }
    }

    /// basedpython: the type parameters the checker binds the type arguments of `subscript` to:
    /// a generic class's, a type alias's that has not been specialized yet, a function's, or the
    /// ones a bound method has left once its receiver gave `Self` its argument. `None` for every
    /// other subscript, among them those the checker reads as a special form rather than a
    /// specialization: `tuple[int, str]`, `type[int]`, a type decoration `@meta int` and a
    /// `typeof x`
    pub fn subscript_generic_context(
        &self,
        subscript: &ast::ExprSubscript,
    ) -> Option<GenericContext<'db>> {
        self.subscript_generic(subscript)
            .map(|(_, context)| context)
    }

    /// basedpython: how a `.py` file writes the parameter list `subscript` gives a generic whose
    /// only type parameter is a `ParamSpec`. `None` for every other subscript
    pub fn python_parameter_list(
        &self,
        subscript: &ast::ExprSubscript,
    ) -> Option<PythonParameterList> {
        if self.file().source_type(self.db).is_basedpython()
            || !self
                .subscript_generic_context(subscript)?
                .exactly_one_paramspec(self.db)
        {
            return None;
        }
        // python reads `A[Q,]` as `A[Q]`, and `A[int,]` as `A[int]`
        let argument = match subscript.slice.as_ref() {
            ast::Expr::Tuple(tuple) if !tuple.parenthesized => match tuple.elts.as_slice() {
                [only] => only,
                _ => subscript.slice.as_ref(),
            },
            argument => argument,
        };
        let is_bare = match argument {
            // `*T` in basedpython's list is any number of `T`, so parentheses around an unpacked
            // tuple would write another list
            ast::Expr::Tuple(tuple) => {
                !tuple.parenthesized
                    && !tuple.elts.is_empty()
                    && !tuple.elts.iter().any(ast::Expr::is_starred_expr)
            }
            ast::Expr::List(_) | ast::Expr::EllipsisLiteral(_) | ast::Expr::StringLiteral(_) => {
                false
            }
            // `Concatenate[int, P]` is given whole, as a generic nothing is known of may be it
            ast::Expr::Subscript(argument) => {
                argument.value.inferred_type(self).is_some_and(|generic| {
                    !generic.is_unknown()
                        && generic != Type::SpecialForm(SpecialFormType::Concatenate)
                })
            }
            // and so is another `ParamSpec`
            argument @ (ast::Expr::Name(_) | ast::Expr::Attribute(_)) => {
                match argument.inferred_type(self) {
                    Some(Type::TypeVar(typevar)) => !typevar.is_paramspec(self.db),
                    Some(Type::KnownInstance(KnownInstanceType::TypeVar(typevar))) => {
                        !typevar.is_paramspec(self.db)
                    }
                    Some(ty) => !ty.is_unknown(),
                    None => false,
                }
            }
            ast::Expr::Starred(_) => false,
            _ => true,
        };
        Some(if is_bare {
            PythonParameterList::Bare
        } else {
            PythonParameterList::Whole
        })
    }

    /// basedpython: the `dynamic` or `*` a `.by` file gives a generic whose only type parameter is
    /// a `ParamSpec`, where it stands for the whole parameter list. python reads `A[Any]` there as
    /// the list `[Any]`, and writes any parameter list as `A[...]`
    pub fn unspecified_parameter_list<'a>(
        &self,
        subscript: &'a ast::ExprSubscript,
    ) -> Option<&'a ast::Expr> {
        if !self.file().source_type(self.db).is_basedpython() {
            return None;
        }
        let arguments = self.subscript_type_arguments(subscript)?;
        if !arguments.context.exactly_one_paramspec(self.db) {
            return None;
        }
        let [TypeArgumentSlot::Given(argument)] = arguments.binding.slots.as_slice() else {
            return None;
        };
        (is_top_star_marker(argument)
            || argument
                .inferred_type(self)
                .is_some_and(|ty| ty.resolve_type_alias(self.db) == Type::any()))
        .then_some(*argument)
    }

    /// basedpython: the type arguments of `subscript`, bound to the type parameters it
    /// specializes the way the checker binds them, with the elements of the slice they are read
    /// from. `None` when `subscript` specializes no generic
    pub fn subscript_type_arguments<'a>(
        &self,
        subscript: &'a ast::ExprSubscript,
    ) -> Option<SubscriptTypeArguments<'a, 'db>> {
        let (generic, context) = self.subscript_generic(subscript)?;
        let (arguments, is_list) = type_argument_nodes(
            self.db,
            &subscript.slice,
            Some(context),
            self.file().source_type(self.db).is_basedpython(),
        );
        let parameters = TypeArgumentParameter::of_context(self.db, context);
        Some(SubscriptTypeArguments {
            generic,
            context,
            binding: bind_type_arguments(&parameters, arguments),
            parameters,
            arguments,
            is_list,
        })
    }

    pub fn file(&self) -> File {
        self.file.file(self.db)
    }

    pub fn python_file(&self) -> PythonFile<'db> {
        self.file.python_file(self.db)
    }

    pub fn program_file(&self) -> ProgramFile<'db> {
        self.file
    }

    pub fn program(&self) -> Program<'db> {
        self.file.program(self.db)
    }

    pub fn program_environment(&self) -> ProgramEnvironment<'db> {
        ProgramEnvironment::from_file(self.program_file())
    }

    pub fn file_path(&self) -> &FilePath {
        self.file().path(self.db)
    }

    /// basedpython: the name a `private` method is reached by in the emitted
    /// python, for an attribute access that resolves to one.
    ///
    /// The definition is lowered to `__helper`, which python name-mangles to
    /// `_A__helper` in class `A`'s body. A call site must reach the same
    /// attribute, and python's mangling is lexical — it would spell `__helper`
    /// as `_B__helper` in a subclass's body, and leave it alone outside a class
    /// altogether — so the mangled name is written out in full instead, which
    /// reads the same from everywhere.
    ///
    /// `None` when the attribute is not a member a visibility keyword renamed.
    pub fn restricted_member_name(&self, attribute: &ast::ExprAttribute) -> Option<String> {
        crate::types::visibility::restricted_member_name(
            self.db,
            &self.program_environment(),
            attribute.value.inferred_type(self)?,
            attribute.attr.as_str(),
        )
    }

    /// basedpython: see `crate::types::visibility::class_member_spellings`
    pub fn class_member_spellings(
        &self,
        class: &ast::StmtClassDef,
        name: &str,
    ) -> Option<(String, String)> {
        crate::types::visibility::class_member_spellings(self.db, self.file, class, name)
    }

    /// basedpython: the name a class pattern's keyword (`case A(x=...)`) is emitted
    /// under — the attribute it reads, spelled so it is reached from anywhere
    pub fn class_pattern_keyword_name(
        &self,
        pattern: &ast::PatternMatchClass,
        keyword: &str,
    ) -> Option<String> {
        crate::types::visibility::restricted_member_name(
            self.db,
            &self.program_environment(),
            pattern.cls.inferred_type(self)?,
            keyword,
        )
    }

    /// basedpython: see `crate::types::visibility::class_body_member_name`
    pub fn class_body_member_name(&self, name: &ast::ExprName) -> Option<String> {
        crate::types::visibility::class_body_member_name(self.db, self.file, name)
    }

    /// basedpython: see `crate::types::visibility::resolves_to_module_scope`
    pub fn resolves_to_module_scope(&self, reference: &ast::ExprName) -> Option<bool> {
        crate::types::visibility::resolves_to_module_scope(self.db, self.file, reference)
    }

    /// basedpython: see `crate::types::visibility::reads_class_scope_binding`
    pub fn reads_class_scope_binding(&self, reference: &ast::ExprName) -> Option<bool> {
        crate::types::visibility::reads_class_scope_binding(self.db, self.file, reference)
    }

    /// basedpython: see `crate::types::visibility::name_resolution`
    pub fn name_resolution(
        &self,
        reference: &ast::ExprName,
    ) -> Option<crate::types::visibility::NameResolution> {
        crate::types::visibility::name_resolution(self.db, self.file, reference)
    }

    /// basedpython: see `crate::types::visibility::type_parameter_list`
    pub fn type_parameter_list(&self, reference: &ast::ExprName) -> Option<TextRange> {
        crate::types::visibility::type_parameter_list(self.db, self.file, reference)
    }

    /// basedpython: see `crate::types::visibility::binding_class`
    pub fn binding_class(&self, reference: &ast::ExprName) -> Option<TextRange> {
        crate::types::visibility::binding_class(self.db, self.file, reference)
    }

    /// basedpython: the module-level names this file declares `private` — the
    /// set `private-import` reads, and whose references the lowering renames
    pub fn private_module_symbols(&self) -> Vec<ruff_python_ast::name::Name> {
        let mut names: Vec<ruff_python_ast::name::Name> =
            crate::types::visibility::private_symbols(self.db, self.file.file(self.db))
                .iter()
                .cloned()
                .collect();
        names.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        names
    }

    /// basedpython: how many entries `cls`'s `__match_args__` has, which is what
    /// places the subpatterns a class pattern writes after its `*_` — the last of
    /// them names the last entry, whatever the count turns out to be.
    ///
    /// `None` when `cls` is not a class or the count is not statically known; the
    /// checker reports a `*_` that needs the count and cannot have it as
    /// `invalid-match-pattern`
    pub fn class_pattern_positional_count(&self, cls: &ast::Expr) -> Option<usize> {
        let class = cls.inferred_type(self)?.as_class_literal()?;
        match class_pattern_positional_result(self.db, &self.program_environment(), class)? {
            ClassPatternPositionalResult::Limit(limit) => Some(limit),
            ClassPatternPositionalResult::InvalidType(_) => None,
        }
    }

    /// basedpython: the subject attribute each positional subpattern of a class pattern
    /// reads, resolved through `cls`'s `__match_args__`.
    ///
    /// One entry per subpattern, in the order they are written. `None` where the position
    /// names no attribute: python's match-self classes hand the subject over whole, and a
    /// `__match_args__` that is not a fixed tuple of string literals settles nothing.
    ///
    /// `from_end` is how many of the subpatterns stand after a basedpython `*_`, and so
    /// count back from the last entry rather than forward from the first.
    ///
    /// The native backend reads this to turn `case Point(a, b)` over a class it emitted
    /// into two field loads at compile-time offsets.
    pub fn class_pattern_positional_attributes(
        &self,
        cls: &ast::Expr,
        count: usize,
        from_end: usize,
    ) -> Vec<Option<Name>> {
        let Some(class) = cls.inferred_type(self).and_then(Type::as_class_literal) else {
            return vec![None; count];
        };
        class_pattern_positional_sources(
            self.db,
            &self.program_environment(),
            class,
            count,
            from_end,
        )
        .into_iter()
        .map(|source| match source {
            ClassPatternPositionalSource::Attribute(name) => Some(name),
            ClassPatternPositionalSource::MatchSelf | ClassPatternPositionalSource::Unknown => None,
        })
        .collect()
    }

    /// basedpython: the instance type a class pattern's class stands for — what a subject
    /// that passes the pattern's `isinstance` test is.
    ///
    /// `None` where the pattern's class is not a class at all.
    pub fn class_pattern_instance_type(&self, cls: &ast::Expr) -> Option<Type<'db>> {
        cls.inferred_type(self)?
            .to_instance_approximation(self.db, &self.program_environment())
    }

    /// basedpython: the runtime registrations a conformance extension
    /// (`extension str(A):`) emits — one per interface in its header.
    ///
    /// A registration maps each requirement an extension supplies to the backing
    /// function that answers it, so a call through an interface-typed receiver
    /// reaches the conformance's own member rather than an attribute the value
    /// does not have. A requirement the conforming type already carries is
    /// deliberately absent: the dispatcher falls back to the attribute
    pub fn conformance_registrations(
        &self,
        class_def: &ast::StmtClassDef,
    ) -> Vec<crate::types::conformance::ConformanceRegistration> {
        use crate::types::conformance;
        let env = &self.program_environment();

        let db = self.db;
        let Some(crate::types::ClassLiteral::Static(extension)) = class_def
            .inferred_type(self)
            .and_then(super::types::Type::as_class_literal)
        else {
            return Vec::new();
        };
        let mut registrations = Vec::new();
        // resolved per base, not by indexing a filtered list: a base that does
        // not resolve to a class is dropped from `declared_conformances`, which
        // would slide every later interface onto the wrong anchor
        for anchor in class_def.bases() {
            let Some(interface) = anchor
                .inferred_type(self)
                .and_then(|ty| ty.to_class_type(db))
            else {
                continue;
            };
            let Ok((spelling, import)) = crate::types::conversions::class_reference(
                db,
                env,
                self.file.file(db),
                self,
                anchor,
                interface,
            ) else {
                continue;
            };
            let table = conformance::witness_table(db, self.file.file(db), extension, interface);
            let mut imports = Vec::new();
            let mut entries = Vec::new();
            for entry in table {
                if let Some(import) = &entry.import {
                    imports.push(import.statement());
                }
                entries.push((entry.member, entry.function));
            }
            registrations.push(conformance::ConformanceRegistration {
                interface: spelling,
                import,
                entries,
                imports,
            });
        }
        registrations
    }

    /// basedpython: the modules this file imports that must be imported
    /// *eagerly*, because they (or something they reach) declare a conformance.
    ///
    /// A conformance exists at runtime only because the declaring module's
    /// registration ran, so deferring that module's execution defers the
    /// conformance out of existence
    pub fn eagerly_imported_modules(&self) -> Vec<String> {
        let db = self.db;
        crate::types::conformance::eagerly_imported_modules(self.db, self.file.file(db))
    }

    /// basedpython: the names this file imports that the lazy-import polyfill binds where the
    /// import is written rather than deferring — the exception classes and the special forms
    ///
    /// A deferred name is resolved where it is first read, and for an exception class that is
    /// a handler: an import that fails there would surface while another exception is being
    /// handled, and replace it. So an exception class is imported where the import is written,
    /// where a failure surfaces as it does without the polyfill
    ///
    /// A special form is the other. What reads one tells it apart by identity:
    /// `dataclasses` decides that a bare `ClassVar` annotation is not a field by
    /// asking whether it *is* `typing.ClassVar`, and a checker reading the emitted
    /// python rejects `ClassVar[int]` once `ClassVar` is anything else
    pub fn eagerly_imported_names(&self) -> Vec<String> {
        let db = self.db;
        let env = self.program_environment();
        let module = parsed_module(db, self.file.python_file(db)).load(db);
        let mut names = Vec::new();
        let mut collect = |import: &ast::StmtImportFrom| {
            for alias in &import.names {
                let eager = match alias.inferred_type(self) {
                    Some(Type::SpecialForm(_)) => true,
                    Some(Type::ClassLiteral(class)) => {
                        Type::instance(db, &env, class.default_specialization(db)).is_assignable_to(
                            db,
                            &env,
                            crate::types::KnownClass::BaseException.to_instance(db, &env),
                        )
                    }
                    _ => false,
                };
                if eager {
                    let bound = alias.asname.as_ref().unwrap_or(&alias.name);
                    names.push(bound.id.to_string());
                }
            }
        };
        for statement in module.suite() {
            if let ast::Stmt::ImportFrom(import) = statement {
                collect(import);
            }
        }
        names
    }

    /// basedpython: the module-level `from` imports whose binding is the only thing that ever
    /// binds its name in this file, each with every read of it — the imports the lazy-import
    /// polyfill can defer by rewriting those reads. see `types::deferred_imports`
    pub fn deferrable_from_imports(&self) -> Vec<crate::DeferrableImport> {
        crate::types::deferred_imports::deferrable_from_imports(self.db, self.file)
    }

    /// basedpython: when an attribute access reads a *requirement* off an
    /// interface-typed receiver, how it dispatches through the witness table.
    ///
    /// Only a requirement needs this, and only while some conformance is
    /// visible: everything else on an interface-typed value is either an
    /// inherent extension member (statically resolved like any other) or an
    /// attribute the value provably carries
    pub fn witness_dispatch(
        &self,
        attribute: &ast::ExprAttribute,
    ) -> Option<crate::types::conformance::WitnessDispatch> {
        use crate::types::conformance;
        let env = self.program_environment();

        let db = self.db;
        if !self.file.file(db).source_type(db).is_basedpython() {
            return None;
        }
        // without the chain's present receiver the whole lookup fails on a `Show?` receiver,
        // and the transpiler's "not through an optional chain" guard could never fire: it would
        // emit a plain attribute access instead of the error it promises
        let receiver_ty = self.attribute_receiver_type(attribute)?;
        let interface = receiver_ty.erase_restriction(db).nominal_class(db, &env)?;
        let member = attribute.attr.as_str();
        if !conformance::requires_witness_dispatch(db, interface, member) {
            return None;
        }
        let (spelling, import) = crate::types::conversions::class_reference(
            db,
            &env,
            self.file.file(db),
            self,
            &attribute.value,
            interface,
        )
        .ok()?;
        // how the receiver reaches the witness: a `class def` takes the class,
        // a data member is read, anything else is fetched and called by the
        // parentheses that already follow the access
        let member_ty = Type::instance(db, &env, interface)
            .member(db, &env, member)
            .place
            .ignore_possibly_undefined();
        let kind = match member_ty {
            Some(Type::FunctionLiteral(function)) if function.is_classmethod(db) => {
                conformance::WitnessKind::ClassMethod
            }
            Some(Type::BoundMethod(method)) if method.binds_classmethod(db) => {
                conformance::WitnessKind::ClassMethod
            }
            Some(Type::BoundMethod(_) | Type::FunctionLiteral(_) | Type::Callable(_)) => {
                conformance::WitnessKind::Method
            }
            _ => conformance::WitnessKind::Property,
        };
        Some(conformance::WitnessDispatch {
            interface: spelling,
            import,
            member: member.to_owned(),
            kind,
        })
    }

    /// basedpython: when an attribute access resolves to an `extension`
    /// member (this module's, or one from a module imported with a plain
    /// `import mod`), the backing-function rewrite the transpiler applies.
    /// `None` for ordinary attributes — extensions never shadow declared
    /// members, so this only answers when normal member lookup finds nothing
    pub fn extension_attribute_info(
        &self,
        attribute: &ast::ExprAttribute,
    ) -> Option<crate::types::extensions::ExtensionAttributeInfo> {
        let env = self.program_environment();
        let db = self.db;
        let receiver_ty = self.attribute_receiver_type(attribute)?;
        if !receiver_ty
            .member(db, &env, attribute.attr.as_str())
            .place
            .is_undefined()
        {
            return None;
        }
        let resolution = crate::types::extensions::resolve_extension_member(
            db,
            &env,
            self.file(),
            receiver_ty,
            attribute.attr.as_str(),
        )?;
        // a use-site modifier does not turn an instance into a class object:
        // `A()` is a `final A`, still a receiver a `class def` has to widen
        let receiver_is_class = receiver_ty
            .erase_restriction(db)
            .nominal_class(db, &env)
            .is_none();
        self.extension_rewrite(&resolution, attribute.attr.as_str(), receiver_is_class)
    }

    /// basedpython: whether this attribute access is answered by an `extension`
    /// rather than by the receiver's own class.
    ///
    /// [`extension_attribute_info`](Self::extension_attribute_info) answers only
    /// where there is a backing function to call, which leaves out the prelude's
    /// own extensions — the grapheme string surface among them. a consumer that
    /// has to know whether the member exists at runtime at all wants every
    /// extension, because none of them is a real attribute: reading one off the
    /// receiver raises `AttributeError`
    pub fn resolves_through_extension(&self, attribute: &ast::ExprAttribute) -> bool {
        let db = self.db;
        let file = self.file();
        // the cheapest question first, because a caller may ask this of every attribute
        // it sees: a file with no extensions in scope — every python file, for one —
        // can answer without inferring or looking anything up
        if crate::types::extensions::applicable_extensions(db, self.file).is_empty() {
            return false;
        }
        let env = self.program_environment();
        let Some(receiver_ty) = self.attribute_receiver_type(attribute) else {
            return false;
        };
        let Some(_) = crate::types::extensions::resolve_extension_member(
            db,
            &env,
            file,
            receiver_ty,
            attribute.attr.as_str(),
        ) else {
            return false;
        };
        // an extension never shadows a declared member, so one the receiver's own class
        // supplies is an ordinary attribute however many extensions also name it
        receiver_ty
            .member(db, &env, attribute.attr.as_str())
            .place
            .is_undefined()
    }

    /// basedpython: when this attribute access resolves to a conversion dunder
    /// the *prelude* declares, how it was reached.
    ///
    /// A prelude member is type-only, and the prelude spells a conversion as
    /// construction — so `frozenset.__of__(x)` written out by hand means
    /// `frozenset(x)`, exactly what the conversion site emits. Without this the
    /// call would survive verbatim into the output and raise `AttributeError`,
    /// which is the one thing a member that does not exist at runtime must not
    /// be allowed to do
    pub fn prelude_conversion_dunder(
        &self,
        attribute: &ast::ExprAttribute,
    ) -> Option<PreludeDunderReceiver> {
        let env = self.program_environment();
        let db = self.db;
        let name = attribute.attr.as_str();
        if !crate::types::conversions::CONVERSION_DUNDERS.contains(&name) {
            return None;
        }
        let receiver_ty = attribute.value.inferred_type(self)?;
        if !receiver_ty.member(db, &env, name).place.is_undefined() {
            return None;
        }
        let resolution = crate::types::extensions::resolve_extension_member(
            db,
            &env,
            self.file(),
            receiver_ty,
            name,
        )?;
        if !crate::types::extensions::is_prelude_extension(
            db,
            self.file.file(db),
            resolution.extension,
        ) {
            return None;
        }
        // a use-site modifier does not turn an instance into a class object:
        // `A()` is a `final A`, still an instance
        Some(
            if receiver_ty
                .erase_restriction(db)
                .nominal_class(db, &env)
                .is_none()
            {
                PreludeDunderReceiver::Class
            } else {
                PreludeDunderReceiver::Instance
            },
        )
    }

    /// basedpython: how the transpiler rewrites an *operator* that resolved to
    /// an extension member — `+text` → `_by_ext__str____pos__(text)`. `None`
    /// for every operator the operand's own type supports, which is all of
    /// them outside a file that declares such an extension
    pub fn extension_operator_info(&self, expr: &Expr) -> Option<ExtensionOperatorRewrite> {
        let env = &self.program_environment();
        let db = self.db;
        let operator = match expr {
            Expr::UnaryOp(unary) => {
                let operand = unary.operand.inferred_type(self)?;
                crate::types::extensions::unary_extension_operator(
                    db,
                    env,
                    self.file(),
                    unary.op,
                    operand,
                )?
            }
            Expr::BinOp(binary) => {
                let left = binary.left.inferred_type(self)?;
                let right = binary.right.inferred_type(self)?;
                crate::types::extensions::binary_extension_operator(
                    db,
                    env,
                    self.file(),
                    left,
                    binary.op,
                    right,
                )?
            }
            // only a single comparison lowers: a chain (`a < b < c`) is two
            // calls joined by a short-circuit, which is a different rewrite
            Expr::Compare(compare) => {
                let (left_expr, op, right_expr) = compare.as_single()?;
                let left = left_expr.inferred_type(self)?;
                let right = right_expr.inferred_type(self)?;
                crate::types::extensions::comparison_extension_operator(
                    db,
                    env,
                    self.file(),
                    left,
                    *op,
                    right,
                )?
            }
            _ => return None,
        };
        Some(ExtensionOperatorRewrite {
            info: self.extension_rewrite(&operator.resolution, operator.member, false)?,
            reflected: operator.reflected,
        })
    }

    /// the transpiler's rewrite for a resolved extension member. `None` for a
    /// prelude member — the grapheme string surface has no backing function,
    /// and its own lowering handles it — or for one whose declaring module this
    /// file has no import spelling for
    fn extension_rewrite(
        &self,
        resolution: &crate::types::extensions::ExtensionMemberResolution<'db>,
        member: &str,
        receiver_is_class: bool,
    ) -> Option<crate::types::extensions::ExtensionAttributeInfo> {
        let db = self.db;
        if crate::types::extensions::is_prelude_extension(
            db,
            self.file.file(db),
            resolution.extension,
        ) || resolution.ambiguous_with.is_some_and(|other| {
            crate::types::extensions::is_prelude_extension(db, self.file.file(db), other)
        }) {
            return None;
        }
        let (function, import) = crate::types::extensions::backing_function_reference(
            db,
            self.file.file(db),
            resolution.extension,
            member,
        )?;
        Some(crate::types::extensions::ExtensionAttributeInfo {
            function,
            kind: resolution.kind,
            import,
            receiver_is_class,
        })
    }

    /// basedpython: the conversions a call's arguments need, as
    /// `(argument range, conversion)` pairs.
    ///
    /// A conformance in scope, a `__from__` / `__of__` on the parameter type or
    /// an `__into__` on the argument's own type all make an argument acceptable
    /// where it otherwise is not; the transpiler wraps it in
    /// the call the checker resolved. The checker accepts exactly the same set —
    /// both sides ask `repair_conversion` with the argument's type and the type
    /// `Bindings::conversion_targets` gives, and both decline where it gives none,
    /// as for an overloaded callee.
    ///
    /// Unlike a conformance, a conversion dunder travels with the type rather
    /// than with imports, so there is no registry of applicable ones to check
    /// first — that is the cost of the dunders being a property of the type they
    /// convert to. `call_may_convert` is what keeps it off the hot path instead.
    /// Measured on a synthetic file of 3000 calls and nothing else, the cost over
    /// skipping this entirely is ~9% of transpile time, against ~13% ungated.
    pub fn call_conversions(
        &self,
        call: &ast::ExprCall,
    ) -> Vec<(
        ruff_text_size::TextRange,
        crate::types::conversions::ConversionInfo,
    )> {
        let env = &self.program_environment();
        let db = self.db;
        if !self.file.file(db).source_type(db).is_basedpython() {
            return Vec::new();
        }
        let Some(callable_ty) = self.chain_receiver_type(&call.func) else {
            return Vec::new();
        };
        if !self.call_may_convert(call, callable_ty) {
            return Vec::new();
        }
        let arguments: Vec<ast::ArgOrKeyword> = call.arguments.iter_source_order().collect();
        let Some(parameter_types) =
            crate::types::conversions::call_parameter_types(self, callable_ty, call)
        else {
            return Vec::new();
        };
        let mut conversions = Vec::new();
        for (argument, parameter_type) in arguments.iter().zip(parameter_types) {
            let Some(parameter_type) = parameter_type else {
                continue;
            };
            let value = argument.value();
            let Some(argument_type) = value.inferred_type(self) else {
                continue;
            };
            let Some(repair) = crate::types::conversions::repair_conversion(
                db,
                env,
                self.file.file(db),
                argument_type,
                parameter_type,
                Some(value),
            ) else {
                continue;
            };
            conversions.push((
                value.range(),
                crate::types::conversions::conversion_info(
                    db,
                    env,
                    self.file.file(db),
                    self,
                    value,
                    &repair,
                ),
            ));
        }
        conversions
    }

    /// basedpython: the anonymous named tuple class the checker read `tuple` as —
    /// the one a type form or a value form declares, or the one a plain tuple
    /// literal is built as where one was expected. `None` for any other tuple
    pub fn anon_named_tuple_class(
        &self,
        tuple: &ast::ExprTuple,
    ) -> Option<AnonNamedTupleClass<'db>> {
        let ty = tuple.inferred_type(self)?;
        AnonNamedTupleClass::of(self.db, &self.program_environment(), ty)
    }

    /// could any conversion apply at this call at all?
    ///
    /// Binding the call a second time to find out is the expensive part, and
    /// almost no call in almost any file converts anything. This answers off
    /// cached signatures instead: a conversion needs a parameter type that
    /// declares `__from__` / `__of__`, returns only `None` or is a wrapped
    /// optional, an argument whose own type declares `__into__`, or a
    /// conformance in scope. Anything it cannot read
    /// falls through to the full check, so the gate can only save work — it can
    /// never change an answer.
    fn call_may_convert(&self, call: &ast::ExprCall, callable_ty: Type<'db>) -> bool {
        let env = &self.program_environment();
        let db = self.db;
        if !crate::types::conformance::visible_conformances(db, self.file).is_empty() {
            return true;
        }
        for argument in call.arguments.iter_source_order() {
            match argument.value().inferred_type(self) {
                Some(ty)
                    if crate::types::conversions::may_convert(db, env, self.file.file(db), ty) =>
                {
                    return true;
                }
                // an argument whose type is unknown here could be anything
                None => return true,
                Some(_) => {}
            }
        }
        let signature = match callable_ty {
            Type::FunctionLiteral(function) => function.signature(db),
            Type::BoundMethod(method) => match method.function(db) {
                Some(function) => function.signature(db),
                None => return true,
            },
            // a class, a callable instance, a union: the parameter types are not
            // one cached signature away, so do the full check
            _ => return true,
        };
        signature.iter().any(|overload| {
            overload.parameters().iter().any(|parameter| {
                let parameter_type = parameter.annotated_type();
                crate::types::conversions::may_convert(db, env, self.file.file(db), parameter_type)
                    // a callable that returns something the parameter does not
                    // want is repaired by an adapter rather than by a dunder, so
                    // there is no class for `may_convert` to read it off. asked
                    // of the parameter and not of the argument because only the
                    // *declared* side decides whether a return may be dropped
                    || crate::types::conversions::target_discards_return(db, env, parameter_type)
                    // the same holds for a value promoted to a wrapped optional's
                    // present case: only the parameter declares the wrapper
                    || crate::types::conversions::target_wraps_present(db, parameter_type)
            })
        })
    }

    /// basedpython: the conversions a statement's value needs, as
    /// `(range to wrap, conversion)` pairs.
    ///
    /// Covers every non-call conversion site: an annotated or plain assignment
    /// (including to an attribute) and a `return`. For a collection literal the
    /// wraps are per element. This is the same `value_conversions` answer the
    /// checker used to accept the statement, so the emitted code converts exactly
    /// where the checker said it would.
    pub fn statement_conversions(
        &self,
        stmt: &ast::Stmt,
    ) -> Vec<(
        ruff_text_size::TextRange,
        crate::types::conversions::ConversionInfo,
    )> {
        let env = &self.program_environment();
        let db = self.db;
        if !self.file.file(db).source_type(db).is_basedpython() {
            return Vec::new();
        }
        let Some((value, declared)) = self.conversion_site_of(stmt) else {
            return Vec::new();
        };
        crate::types::conversions::value_conversions(
            db,
            env,
            self.file.file(db),
            value,
            declared,
            |expression| expression.inferred_type(self),
        )
        .into_iter()
        .map(|(range, repair)| {
            // the anchor is the value being wrapped, which decides what the
            // emitted names have to resolve to — for an element-wise
            // conversion that is the element, not the whole literal
            let anchor = crate::types::conversions::expression_at(value, range).unwrap_or(value);
            let info = crate::types::conversions::conversion_info(
                db,
                env,
                self.file.file(db),
                self,
                anchor,
                &repair,
            );
            (range, info)
        })
        .collect()
    }

    /// the value expression and the type it is checked against, for a statement
    /// that is a conversion site
    fn conversion_site_of<'ast>(
        &self,
        stmt: &'ast ast::Stmt,
    ) -> Option<(&'ast ast::Expr, Type<'db>)> {
        let env = self.program_environment();
        let db = self.db;
        match stmt {
            ast::Stmt::AnnAssign(assignment) => {
                let value = assignment.value.as_deref()?;
                let definition =
                    semantic_index(db, self.file).expect_single_definition(db, assignment);
                let declared = crate::types::inferred_declaration(db, definition)
                    .declared()?
                    .inner_type()?;
                Some((value, declared))
            }
            ast::Stmt::Assign(assignment) => {
                // one target only: with several, each could declare a different type
                // and there would be no single answer for the one value. the checker
                // declines the same shapes — see `is_conversion_site`
                match assignment.targets.as_slice() {
                    [ast::Expr::Attribute(attribute)] => {
                        let object_ty = attribute.value.inferred_type(self)?;
                        let declared = crate::types::conversions::attribute_write_type(
                            db,
                            &env,
                            object_ty,
                            attribute.attr.as_str(),
                        )?;
                        Some((&assignment.value, declared))
                    }
                    // a plain name's declaration lives in another statement: the one
                    // the binding was checked against, which is what reaches it here
                    [ast::Expr::Name(name)] => {
                        let index = semantic_index(db, self.file);
                        let binding = index.try_definition(db, name)?;
                        let scope = binding.file_scope(db);
                        // a `global` or `nonlocal` name is declared by the scope that owns
                        // it, as the checker reads it: `g = 1` after `global g` checks
                        // against the module's `g: int??`
                        let owner = binding
                            .place(db)
                            .as_symbol()
                            .and_then(|symbol| index.forwarded_assignment_owner(scope, symbol));
                        let declared = match owner {
                            Some((owner_scope, symbol)) => crate::place::place_from_declarations(
                                db,
                                &env,
                                index
                                    .use_def_map(db, owner_scope)
                                    .end_of_scope_symbol_declarations(symbol),
                            ),
                            None => crate::place::place_from_declarations(
                                db,
                                &env,
                                index
                                    .use_def_map(db, scope)
                                    .declarations_at_binding(binding),
                            ),
                        }
                        .ignore_conflicting_declarations()
                        .place
                        .ignore_possibly_undefined()?;
                        Some((&assignment.value, declared))
                    }
                    _ => None,
                }
            }
            ast::Stmt::Return(ret) => {
                let value = ret.value.as_deref()?;
                // the scope has to be found from the *value*: `scope()` falls back to
                // the global scope for a statement, which names no function
                let declared = self.declared_return_type(ast::AnyNodeRef::from(value))?;
                Some((value, declared))
            }
            _ => None,
        }
    }

    /// the declared return type of the function enclosing `node`
    fn declared_return_type(&self, node: ast::AnyNodeRef) -> Option<Type<'db>> {
        let db = self.db;
        let index = semantic_index(db, self.file);
        let file_scope = self.scope(node)?;
        let function_ref = index.scope(file_scope).node().as_function()?;
        let module = parsed_module(db, self.file.python_file(db)).load(db);
        let function = function_ref.node(&module);
        // a generator's declared type describes the generator, not the returned
        // value; the checker checks those against the yield type instead
        if function.is_async || file_scope.is_generator_function(index) {
            return None;
        }
        crate::types::conversions::function_declared_return_type(db, self.file, function)
    }

    /// basedpython: whether subscripting `value` is a runtime `__getitem__`
    /// call rather than a type specialization, which decides what a keyword
    /// subscript on it lowers to. `false` for a value the checker could not
    /// resolve — the specialization reading is the one it also checks
    pub fn subscript_is_getitem_call(&self, value: &Expr) -> bool {
        let env = &self.program_environment();
        value
            .inferred_type(self)
            .is_some_and(|ty| crate::types::subscript::is_runtime_subscript(self.db, env, ty))
    }

    /// basedpython: whether subscripting `value` specializes it, so that the checker infers
    /// the slice as type expressions — the same answer inference acts on (see
    /// `types::subscript::specializes_on_subscript`). `false` for a value the checker could
    /// not resolve
    pub fn subscript_specializes(&self, value: &Expr) -> bool {
        value
            .inferred_type(self)
            .is_some_and(|ty| crate::types::subscript::specializes_on_subscript(self.db, ty))
    }

    /// basedpython: whether subscripting the class `value` at runtime runs a method of its own
    /// that may hand back other than a specialization (see
    /// `types::subscript::subscript_calls_the_class`)
    pub fn subscript_calls_the_class(&self, value: &Expr) -> bool {
        let env = &self.program_environment();
        value
            .inferred_type(self)
            .is_some_and(|ty| crate::types::subscript::subscript_calls_the_class(self.db, env, ty))
    }

    /// basedpython: whether the slice `()` of a subscript of `value` is one type argument, the
    /// empty tuple, rather than an empty list of them, as it is for a parameter that takes a
    /// run of them
    pub fn empty_slice_is_the_empty_tuple(&self, value: &Expr) -> bool {
        let db = self.db;
        let context = match value.inferred_type(self) {
            Some(Type::ClassLiteral(class)) if !class.is_tuple(db) => class.generic_context(db),
            Some(Type::FunctionLiteral(function)) => function
                .signature(db)
                .overloads
                .first()
                .and_then(|signature| signature.generic_context),
            Some(Type::BoundMethod(method)) => method.function(db).and_then(|function| {
                function
                    .signature(db)
                    .overloads
                    .first()
                    .and_then(|signature| signature.generic_context)
            }),
            Some(Type::KnownInstance(crate::types::KnownInstanceType::TypeAliasType(alias))) => {
                alias.generic_context(db)
            }
            _ => None,
        };
        context.is_some_and(|context| empty_slice_reading(db, context) == EmptySlice::EmptyTuple)
    }

    /// basedpython: whether `func`, called, is `typing.cast`, whose first argument is a type. a
    /// name nothing resolves counts when it is spelled `cast`: there is nothing else to go on
    pub fn is_typing_cast(&self, func: &Expr) -> bool {
        match func.inferred_type(self) {
            Some(Type::FunctionLiteral(function)) => {
                function.is_known(self.db, crate::types::function::KnownFunction::Cast)
            }
            Some(Type::Dynamic(_)) | None => {
                matches!(func, Expr::Name(name) if name.id.as_str() == "cast")
            }
            Some(_) => false,
        }
    }

    /// basedpython: whether `expr` is `typing.Callable` or `collections.abc.Callable`, whatever
    /// name it is reached by — an alias (`from typing import Callable as Fn`), an assignment
    /// (`C = typing.Callable`) — and not a class of the program's own that is named `Callable`
    pub fn is_callable_form(&self, expr: &Expr) -> bool {
        matches!(
            expr.inferred_type(self),
            Some(Type::SpecialForm(
                SpecialFormType::TypingCallable | SpecialFormType::CollectionsAbcCallable
            ))
        )
    }

    /// basedpython: what `expr` binds on each path that reaches it, as
    /// `type_of_reference` answers, with the dynamic paths apart
    pub fn reference_paths(&self, expr: &Expr) -> ReferencePaths<'db> {
        self.type_of_reference(expr)
            .map(|ty| self.paths_of(ty))
            .unwrap_or_default()
    }

    /// basedpython: what `expr` binds on each path that reaches it where a subscript of it can
    /// succeed, with the typing form whose subscript is written apart from any other's,
    /// `typing.Annotated`, `typing.Literal` or `basedpython_extensions.LiteralRange`, it is on
    /// that path, if any. a type variable with a bound binds what the bound does (an unannotated parameter holds
    /// one, bound by its default). a dynamic path is left out, as it constrains nothing, and so is
    /// a path no runtime value of which can be subscripted
    pub fn typing_form_paths(&self, expr: &Expr) -> Vec<(Type<'db>, Option<SpecialFormType>)> {
        let env = self.program_environment();
        self.reference_paths(expr)
            .paths
            .into_iter()
            .flat_map(|path| match path {
                Type::TypeVar(typevar) => typevar
                    .typevar(self.db)
                    .upper_bound(self.db, &env)
                    .map_or_else(|| vec![path], |bound| self.paths_of(bound).paths),
                path => vec![path],
            })
            .filter(|path| !path.is_never_subscriptable(self.db, &env))
            .map(|path| {
                let form = match path {
                    Type::SpecialForm(
                        form @ (SpecialFormType::Annotated
                        | SpecialFormType::Literal
                        | SpecialFormType::LiteralRange),
                    ) => Some(form),
                    _ => None,
                };
                (path, form)
            })
            .collect()
    }

    /// the members of `ty`, with the dynamic ones apart
    fn paths_of(&self, ty: Type<'db>) -> ReferencePaths<'db> {
        let members = match ty {
            Type::Union(union) => union.elements(self.db).to_vec(),
            ty => vec![ty],
        };
        let (dynamic, paths) = members.into_iter().partition(Type::is_dynamic);
        ReferencePaths { paths, dynamic }
    }

    /// basedpython: the type of `expr`, a name, or an attribute whose base is one: the one the
    /// checker inferred, or, where it inferred none (inside a callable type written as a value),
    /// what the name holds where it is read and the attribute of that
    fn type_of_reference(&self, expr: &Expr) -> Option<Type<'db>> {
        if let Some(ty) = expr.inferred_type(self) {
            return Some(ty);
        }
        match expr {
            Expr::Name(name) => self.type_of_name_load(name),
            Expr::Attribute(attribute) => {
                let value = self.type_of_reference(&attribute.value)?;
                value
                    .member(self.db, &self.program_environment(), &attribute.attr.id)
                    .place
                    .ignore_possibly_undefined()
            }
            _ => None,
        }
    }

    /// basedpython: what the name `name` holds where it is read, by the semantic index's record
    /// of the read rather than by inferring it: the place the checker would load there, before
    /// any test narrows it. it stores no type and reports nothing, so it answers for a name the
    /// checker does not infer. `None` when the read is not indexed or the name is unbound there
    fn type_of_name_load(&self, name: &ast::ExprName) -> Option<Type<'db>> {
        let db = self.db;
        let file = self.program_file();
        let index = semantic_index(db, file);
        let expr = ast::ExprRef::from(name);
        index.try_expression_use_id(expr)?;
        let scope = index.try_expression_scope_id(&expr)?.to_scope_id(db, file);
        let env = self.program_environment();
        let place_expr = PlaceExpr::from_expr_name(name);
        // a name `analysis.narrow-unstable` keeps from narrowing reads past the flow here too,
        // as the checker reads it
        let unnarrowed_type = (!narrows_place(db, &env, scope, (&place_expr).into()))
            .then(|| unnarrowed_name_type(db, scope, &name.id))
            .flatten();
        let resolver = PlaceLoadResolver::new(
            db,
            &env,
            index,
            scope,
            &place_expr,
            PlaceLoadMode::AtExpression(expr),
            None,
        );
        // the resolver ends at the first source that binds the name definitely, and a name has
        // no prefix to condition its resolution on
        let place = resolver
            .resolve(|source| {
                if let Some(unnarrowed_type) = unnarrowed_type {
                    source.read_past_flow(unnarrowed_type);
                }
            })
            .place;
        place.place.ignore_possibly_undefined()
    }

    /// basedpython: whether inference reads the type expression `expr` as deferred, as it
    /// does an annotation, though python evaluates it where it stands — the slice of a
    /// specialization written as a value (`list[F]()`), or a type-expression argument of a
    /// typing construct assigned to a name (`TypeVar("T", bound=F)`). a name in one may be
    /// bound only further on, and the transpiler writes it as the forward reference python
    /// reads lazily
    pub fn is_read_deferred(&self, expr: &Expr) -> bool {
        let file = self.program_file();
        let index = semantic_index(self.db, file);
        let Some(file_scope) = index.try_expression_scope_id(&ast::ExprRef::from(expr)) else {
            return false;
        };
        infer_complete_scope_types(self.db, file_scope.to_scope_id(self.db, file))
            .type_expression_flags(expr)
            .contains(TypeExpressionFlags::READ_DEFERRED)
    }

    /// basedpython: whether inference reads `expr`, written where a value goes, as a type
    /// expression, because the type it is expected to have is a `TypeForm`: the argument of
    /// `g(1 or A)` where `g` takes a `TypeForm[T]`
    pub fn is_read_as_type_form(&self, expr: &Expr) -> bool {
        let file = self.program_file();
        let index = semantic_index(self.db, file);
        let Some(file_scope) = index.try_expression_scope_id(&ast::ExprRef::from(expr)) else {
            return false;
        };
        infer_complete_scope_types(self.db, file_scope.to_scope_id(self.db, file))
            .type_expression_flags(expr)
            .contains(TypeExpressionFlags::READ_AS_TYPE_FORM)
    }

    /// basedpython: whether an attribute access resolves through an *implicit
    /// receiver* — `x.fn` where `fn` names a receiver callable (`int.() -> str`)
    /// in scope rather than a member of `x`. The transpiler rewrites those to
    /// `fn(x)`. Like extensions, a receiver callable never shadows a declared
    /// member, and an extension member wins over it
    pub fn implicit_receiver_attribute(&self, attribute: &ast::ExprAttribute) -> bool {
        let env = &self.program_environment();
        let db = self.db;
        let Some(receiver_ty) = self.attribute_receiver_type(attribute) else {
            return false;
        };
        let Some(scope) = self.scope(ast::AnyNodeRef::from(attribute)) else {
            return false;
        };
        crate::types::receivers::is_implicit_receiver_attribute(
            db,
            env,
            self.file(),
            scope.to_scope_id(db, self.file),
            attribute,
            receiver_ty,
        )
    }

    /// basedpython: how a bare name resolves through the enclosing trailing
    /// lambda block's receiver, which the transpiler rewrites to the block's
    /// receiver parameter. `None` for every name that resolves any other way —
    /// the receiver and its members are the last fallback
    pub fn implicit_receiver_name(
        &self,
        name: &ast::ExprName,
    ) -> Option<ImplicitReceiverReference> {
        let env = &self.program_environment();
        let scope = self.scope(ast::AnyNodeRef::from(name))?;
        let resolved = crate::types::receivers::implicit_receiver_name(
            self.db,
            env,
            self.file(),
            scope.to_scope_id(self.db, self.file),
            name.id.as_str(),
            Some(name),
        )?;
        Some(match resolved {
            crate::types::receivers::ImplicitReceiverName::Receiver(_) => {
                ImplicitReceiverReference::Receiver
            }
            crate::types::receivers::ImplicitReceiverName::Member(_) => {
                ImplicitReceiverReference::Member
            }
            crate::types::receivers::ImplicitReceiverName::ExtensionMember {
                resolution, ..
            } => ImplicitReceiverReference::ExtensionMember(self.extension_rewrite(
                &resolution,
                name.id.as_str(),
                false,
            )?),
        })
    }

    /// basedpython: how each positional argument of a django lookup method that
    /// spells a `__` lookup as an expression lowers to a keyword —
    /// `filter(author.name == "x")` → `filter(author__name="x")`. Empty for
    /// every other call, and for any argument the checker did not read as a
    /// lookup, which the transpiler must then leave exactly as written
    pub fn django_lookup_arguments(&self, call: &ast::ExprCall) -> Vec<DjangoLookupArgument> {
        let env = &self.program_environment();
        let db = self.db;
        let Some(callee) = call.func.inferred_type(self) else {
            return Vec::new();
        };
        let Some(scope) = self.scope(ast::AnyNodeRef::from(call)) else {
            return Vec::new();
        };
        crate::types::dedicated::django::lookup_call_lowering(
            db,
            env,
            self.file(),
            scope.to_scope_id(db, self.file),
            callee,
            call,
        )
        .into_iter()
        .map(|lowering| DjangoLookupArgument {
            argument: lowering.argument,
            key: lowering.key,
            value: lowering.value,
        })
        .collect()
    }

    /// basedpython: the enum a *context-sensitively* resolved name must be
    /// qualified with in the emitted python — `Red` in a `Color` context lowers
    /// to `Color.Red`. `None` for every name that resolves the ordinary way
    pub fn context_sensitive_qualifier(&self, name: &ast::ExprName) -> Option<String> {
        let scope = self.scope(ast::AnyNodeRef::from(name))?;
        crate::types::context_sensitive::qualifier_for_unbound_name(
            self.db,
            &self.program_environment(),
            self.file.file(self.db),
            scope.to_scope_id(self.db, self.file),
            name.id.as_str(),
            || name.inferred_type(self),
        )
        .map(Name::to_string)
    }

    /// basedpython: the enum a bare `case A:` must be qualified with in the
    /// emitted python — `case Color.Red:`. `None` for a name that is the capture
    /// python spells it as, and for every pattern that is not a bare name
    pub fn case_name_qualifier(&self, identifier: &ast::Identifier) -> Option<String> {
        let index = semantic_index(self.db, self.file);
        let case_name = index.case_name(NodeKey::from_node(identifier))?;
        crate::types::context_sensitive::resolve_case_name(
            self.db,
            &self.program_environment(),
            case_name,
        )
        .map(|member| member.qualifier(self.db).to_string())
    }

    /// basedpython: the keyword the transpiler passes a trailing lambda block
    /// with — the name of the callee's last declared parameter. `None` means
    /// the lambda is appended as a positional argument instead (unknown
    /// callee signature, or a variadic / positional-only last parameter)
    pub fn trailing_lambda_keyword(&self, callee: &ast::Expr) -> Option<String> {
        let callee_ty = callee.inferred_type(self)?;
        crate::types::trailing_lambda::trailing_lambda_keyword(self.db, callee_ty)
            .map(|name| name.to_string())
    }

    /// basedpython: whether the trailing-lambda callee's callback declares an
    /// implicit receiver — the block then binds it as a leading parameter, which
    /// its body reads members off unqualified and spells `self`
    pub fn trailing_lambda_callback_has_receiver(&self, block: &ast::StmtFunctionDef) -> bool {
        let index = semantic_index(self.db, self.file);
        crate::types::trailing_lambda::block_callee(self.db, index, block).is_some_and(|callee| {
            crate::types::trailing_lambda::trailing_lambda_receiver_type(self.db, callee).is_some()
        })
    }

    /// basedpython: whether the trailing-lambda callee's callback parameter is
    /// marked `once` — the block then runs exactly once (`with`-semantics), so
    /// its `return` may target the enclosing scope. `false` for anything the
    /// marker can't be read from (a non-function-literal callee).
    pub fn trailing_lambda_callee_is_once(&self, callee: &ast::Expr) -> bool {
        callee
            .inferred_type(self)
            .is_some_and(|ty| crate::types::trailing_lambda::callee_callback_is_once(self.db, ty))
    }

    /// basedpython: whether `target`, read as a *value*, denotes a plain value
    /// rather than a class — an enum member, a literal, an instance of a
    /// concrete non-type class.
    ///
    /// A type test's target is a type expression, so its inferred type is the
    /// type it names and the value it evaluates to is not recorded. That is
    /// almost always the same thing, and where it is not, the type reading is
    /// the one that matters. The exception is a target the type reading cannot
    /// make sense of at all: the enum lowering rewrites a unit variant into a
    /// singleton instance before the transpiler's passes run, so `s is
    /// Shape.Point` reaches them naming a type in the source and a value in
    /// what is emitted — and the test for a value is identity.
    ///
    /// Resolved here rather than read from the inference store, which holds the
    /// type reading. Only a name or a dotted name is resolved; anything else
    /// answers `false`, which leaves the ordinary instance check in place.
    pub fn denotes_plain_value(&self, target: &ast::Expr) -> bool {
        let env = self.program_environment();
        self.value_of(target, &env)
            .is_some_and(|ty| crate::types::basedpython_is_plain_value(self.db, &env, ty))
    }

    /// the type of the value `expr` evaluates to, for a name or a dotted name
    fn value_of(
        &self,
        expr: &ast::Expr,
        env: &crate::types::context::ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        match expr {
            ast::Expr::Name(name) => crate::place::global_symbol(
                self.db,
                env.program_file_of(self.db, self.file()),
                name.id.as_str(),
            )
            .place
            .ignore_possibly_undefined(),
            ast::Expr::Attribute(attribute) => {
                let base = self.value_of(&attribute.value, env)?;
                base.member(self.db, env, attribute.attr.id.as_str())
                    .place
                    .ignore_possibly_undefined()
            }
            _ => None,
        }
    }

    /// basedpython: when `annotation`, of a parameter of `function`, denotes a union of
    /// specializations of one erased origin (`list[int] | list[str]`), how the
    /// arms differ. the transpiler uses this to give the parameter a reified
    /// type parameter, so the specialization travels with the call instead of
    /// being asked of a value that cannot answer. `None` where a call has no way
    /// to give `function` a type argument
    pub fn erased_union(
        &self,
        function: &ast::StmtFunctionDef,
        annotation: &ast::Expr,
    ) -> Option<crate::types::reified_infer::ErasedUnion> {
        let env = &self.program_environment();
        let index = semantic_index(self.db, self.program_file());
        if !crate::types::reified_infer::calls_give_type_arguments(
            self.db,
            index.expect_single_definition(self.db, function),
        ) {
            return None;
        }
        crate::types::reified_infer::erased_union(
            self.db,
            env,
            self.file(),
            annotation.inferred_type(self)?,
        )
    }

    pub fn line_index(&self) -> LineIndex {
        line_index(self.db, self.file())
    }

    /// Returns whether `name` refers to a standard builtin in the scope containing `node`.
    ///
    /// This method uses a simplified implementation of name resolution: any binding or declaration
    /// in a visible scope shadows the builtin, even if it does not reach `node`. As a result, it
    /// can return `false` when the builtin is actually available. That is acceptable when deciding
    /// whether to offer an autofix: we can safely omit the fix in edge cases where resolving the
    /// name precisely would require more complex analysis.
    ///
    /// Definitions in a project-level `__builtins__.pyi` also shadow standard builtins.
    pub(crate) fn definitely_has_builtin_binding(
        &self,
        name: &str,
        node: ast::AnyNodeRef<'_>,
    ) -> bool {
        let index = semantic_index(self.db, self.program_file());
        let Some(scope) = self.scope(node) else {
            return false;
        };

        if index.visible_ancestor_scopes(scope).any(|(scope, _)| {
            index
                .place_table(scope)
                .symbol_by_name(name)
                .is_some_and(|symbol| symbol.is_bound() || symbol.is_declared())
        }) {
            return false;
        }

        let env = self.program_environment();
        implicit_builtins_symbol_scope(self.db, &env, name)
            .is_some_and(|scope| Some(scope) == builtins_module_scope(self.db, &env))
    }

    /// Returns the type and definition site of each requested name visible at `node`.
    pub fn members_in_scope_at(
        &self,
        node: ast::AnyNodeRef<'_>,
        names: MemberNames<'_>,
    ) -> FxHashMap<Name, MemberDefinition<'db>> {
        let db = self.db;
        let mut members = FxHashMap::default();
        let program_file = self.program_file();
        let index = semantic_index(self.db, program_file);
        let Some(file_scope) = self.scope(node) else {
            return members;
        };
        for (file_scope, _) in index
            .visible_ancestor_scopes(file_scope)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            let scope_id = file_scope.to_scope_id(db, program_file);
            for memberdef in reachable_members(db, scope_id, names) {
                members.insert(
                    memberdef.member.name,
                    MemberDefinition {
                        ty: memberdef.member.ty,
                        first_reachable_definition: memberdef.first_reachable_definition,
                    },
                );
            }
        }
        members
    }

    /// Resolve the given import made in this file to a Type
    pub fn resolve_module_type(&self, module: Option<&str>, level: u32) -> Option<Type<'db>> {
        let module = self.resolve_module(module, level)?;
        Some(Type::module_literal(self.db, self.program_file(), module))
    }

    /// Resolve the given import made in this file to a Module
    pub fn resolve_module(&self, module: Option<&str>, level: u32) -> Option<Module<'db>> {
        let importing_file = self.file.as_importing_file(self.db);
        let module_name =
            ModuleName::from_identifier_parts(self.db, importing_file, module, level).ok()?;
        resolve_module(self.db, importing_file, &module_name)
    }

    /// Returns completions for symbols available in a `import <CURSOR>` context.
    pub fn import_completions(&self) -> Vec<Completion<'db>> {
        let resolver_environment = self.program_environment().resolver_environment(self.db);
        list_modules(self.db, resolver_environment)
            .iter()
            .copied()
            .map(|module| {
                let builtin = module.is_known(self.db, KnownModule::Builtins);
                let ty = Type::module_literal(self.db, self.program_file(), module);
                Completion {
                    name: CompactString::new(module.name(self.db).as_str()),
                    ty: Some(ty),
                    builtin,
                    is_type_check_only: false,
                }
            })
            .collect()
    }

    /// Returns completions for symbols available in a `from module import <CURSOR>` context.
    pub fn from_import_completions(&self, import: &ast::StmtImportFrom) -> Vec<Completion<'db>> {
        let module_name = match ModuleName::from_import_statement(
            self.db,
            self.file.as_importing_file(self.db),
            import,
        ) {
            Ok(module_name) => module_name,
            Err(err) => {
                tracing::debug!(
                    "Could not extract module name from `{module:?}` with level {level}: {err:?}",
                    module = import.module,
                    level = import.level,
                );
                return vec![];
            }
        };
        self.module_completions(&module_name)
    }

    /// Returns submodule-only completions for the given module.
    pub fn import_submodule_completions_for_name(
        &self,
        module_name: &ModuleName,
    ) -> Vec<Completion<'db>> {
        let Some(module) =
            resolve_module(self.db, self.file.as_importing_file(self.db), module_name)
        else {
            tracing::debug!("Could not resolve module from `{module_name:?}`");
            return vec![];
        };
        self.submodule_completions(&module)
    }

    /// Resolves `module_name` as if it were imported by this model's `File`.
    pub fn resolve_module_name(&self, module_name: &ModuleName) -> Option<Module<'db>> {
        resolve_module(self.db, self.file.as_importing_file(self.db), module_name)
    }

    /// Returns completions for symbols available in the given module as if
    /// it were imported by this model's `File`.
    pub fn module_completions(&self, module_name: &ModuleName) -> Vec<Completion<'db>> {
        let db = self.db;
        let Some(module) = self.resolve_module_name(module_name) else {
            tracing::debug!("Could not resolve module from `{module_name:?}`");
            return vec![];
        };
        let ty = Type::module_literal(self.db, self.program_file(), module);
        let builtin = module.is_known(self.db, KnownModule::Builtins);
        let private = self.foreign_private_symbols(ty);

        let mut completions = vec![];
        #[expect(
            clippy::iter_over_hash_type,
            reason = "completion order is determined later by relevance ranking"
        )]
        for member in all_members(db, &self.program_environment(), ty) {
            if private.is_some_and(|names| names.contains(&member.name)) {
                continue;
            }
            completions.push(Completion {
                name: CompactString::new(member.name),
                ty: Some(member.ty),
                builtin,
                is_type_check_only: member.is_type_check_only,
            });
        }
        completions.extend(self.submodule_completions(&module));
        completions
    }

    /// Returns completions for submodules of the given module.
    fn submodule_completions(&self, module: &Module<'db>) -> Vec<Completion<'db>> {
        let builtin = module.is_known(self.db, KnownModule::Builtins);

        let mut completions = vec![];
        for submodule in module.all_submodules(self.db) {
            let ty = Type::module_literal(self.db, self.program_file(), *submodule);
            let base = submodule.name(self.db).last_component();
            completions.push(Completion {
                name: CompactString::new(base),
                ty: Some(ty),
                builtin,
                is_type_check_only: false,
            });
        }
        completions
    }

    /// basedpython: the `private` symbols of `ty`, when `ty` is another file's
    /// module. they are the module's implementation, not its interface, so an
    /// IDE must not offer them here.
    fn foreign_private_symbols(&self, ty: Type<'db>) -> Option<&'db FxHashSet<Name>> {
        let db = self.db;
        let Type::ModuleLiteral(module) = ty else {
            return None;
        };
        let file = module.module(self.db).file(self.db)?;
        if file == self.file.file(db) {
            return None;
        }
        Some(crate::types::visibility::private_symbols(self.db, file))
    }

    /// Returns all attribute completions for `object.<CURSOR>`.
    pub fn attribute_completions(&self, node: &ast::ExprAttribute) -> Vec<Completion<'db>> {
        self.attribute_completions_with_filter(node, NameFilter::All)
    }

    /// Returns attribute completions whose names match `predicate`.
    ///
    /// Where possible, we check names before resolving members. The predicate
    /// should give the same answer for every occurrence of a name.
    pub fn attribute_completions_matching(
        &self,
        node: &ast::ExprAttribute,
        predicate: impl Fn(&str) -> bool,
    ) -> Vec<Completion<'db>> {
        self.attribute_completions_with_filter(node, NameFilter::Matching(&predicate))
    }

    fn attribute_completions_with_filter(
        &self,
        node: &ast::ExprAttribute,
        filter: NameFilter<'_>,
    ) -> Vec<Completion<'db>> {
        let Some(ty) = self.attribute_receiver_type(node) else {
            return Vec::new();
        };
        self.member_completions(ty, filter)
    }

    /// Returns the type `node` looks its attribute up on.
    ///
    /// That is the type of `node.value`, except in a basedpython optional chain. `a?.b` looks
    /// `b` up on the `a` that is present: `a`'s type without `None`, or a wrapped optional's
    /// inner type. A link of a chain, `a?.b` in `a?.b.c`, is looked up on as the chain has it
    /// where every receiver in it is present, since the chain never reaches `.c` otherwise.
    pub fn attribute_receiver_type(&self, node: &ast::ExprAttribute) -> Option<Type<'db>> {
        let ty = self.chain_receiver_type(&node.value)?;
        if node.optional
            && let Some(present) = optional_chain_present(self.db, &self.program_environment(), ty)
        {
            return Some(present.ty);
        }
        Some(ty)
    }

    /// Returns the type the next link of an expression reads off `receiver`.
    ///
    /// That is `receiver`'s type, except where `receiver` is a link of a basedpython optional
    /// chain (`a?.b` in `a?.b.c`), whose type carries the `None` the chain short-circuits with.
    /// The next link is only reached where the chain did not short-circuit, so it reads the type
    /// the link has then.
    pub fn chain_receiver_type(&self, receiver: &ast::Expr) -> Option<Type<'db>> {
        if self.file().source_type(self.db).is_basedpython()
            && is_optional_chain_link(receiver)
            && let Some(present) = self.chain_present_type(receiver)
        {
            return Some(present);
        }
        receiver.inferred_type(self)
    }

    /// Returns how a basedpython optional-chain link reads the present value of `receiver`, its
    /// receiver: the link of `receiver?.b`, `receiver?!`, or `receiver ?? b`. Where each of
    /// `receiver`'s arms besides `None` is a wrapped optional's present case, the present value
    /// is the runtime wrapper's `.value`.
    pub fn optional_chain_wrapper_access(&self, receiver: &ast::Expr) -> OptionalWrapperAccess {
        self.chain_receiver_type(receiver)
            .and_then(|ty| optional_chain_present(self.db, &self.program_environment(), ty))
            .map_or(OptionalWrapperAccess::Never, |present| present.wrapper)
    }

    /// Returns whether the value `receiver?!` force-unwraps, `receiver`'s present value, is a
    /// wrapped optional, whose runtime wrapper the force-unwrap reads the `.value` of, as `!`
    /// does: `a?!` on an `a: int???`.
    pub fn chained_force_opens_wrapper(&self, receiver: &ast::Expr) -> bool {
        let env = self.program_environment();
        self.chain_receiver_type(receiver).is_some_and(|ty| {
            optional_chain_present(self.db, &env, ty)
                .map_or(ty, |present| present.ty)
                .wrapped_optional_value(self.db, &env)
                .is_some()
        })
    }

    /// the type the optional-chain link `link` has where every receiver in its chain is present,
    /// as inference recorded it. `None` for an expression that is not a link of a chain that can
    /// short-circuit
    fn chain_present_type(&self, link: &ast::Expr) -> Option<Type<'db>> {
        let file = self.program_file();
        let index = semantic_index(self.db, file);
        let link = ast::ExprRef::from(link);
        let file_scope = index.try_expression_scope_id(&self.expr_ref_in_ast(link))?;
        let scope = file_scope.to_scope_id(self.db, file);
        infer_complete_scope_types(self.db, scope).basedpython_chain_present(link)
    }

    /// Returns completions for the members of `ty`.
    fn member_completions(&self, ty: Type<'db>, filter: NameFilter<'_>) -> Vec<Completion<'db>> {
        let db = self.db;
        let private = self.foreign_private_symbols(ty);

        members_matching(db, &self.program_environment(), ty, filter)
            .into_iter()
            .filter(|member| !private.is_some_and(|names| names.contains(&member.name)))
            .map(|member| Completion {
                name: CompactString::new(member.name),
                ty: Some(member.ty),
                builtin: false,
                is_type_check_only: member.is_type_check_only,
            })
            .collect()
    }

    /// Returns the type of what `path` reaches from `module`.
    ///
    /// This answers the question an unimported `Asdf.<CURSOR>` asks: the file
    /// never bound `Asdf`, so there is no expression here whose type could be
    /// inferred, and the type has to come from the module an import would
    /// reach instead. `path` names each step from that module, so `["Asdf"]`
    /// is the `Asdf` a `from mod import Asdf` would bind, and an empty `path`
    /// is the module itself.
    pub fn path_type(&self, module: Module<'db>, path: &[&str]) -> Option<Type<'db>> {
        let env = self.program_environment();
        let mut ty = Type::module_literal(self.db, self.program_file(), module);
        for name in path {
            if self
                .foreign_private_symbols(ty)
                .is_some_and(|names| names.contains(*name))
            {
                return None;
            }
            ty = ty
                .member(self.db, &env, name)
                .ignore_possibly_undefined()
                .or_else(|| self.submodule_type(ty, name))?;
        }
        Some(ty)
    }

    /// The type of `module.name`, when `module` is a module that has `name` as
    /// a submodule.
    ///
    /// A submodule is not a member of the package until something imports it,
    /// so this is the step `Type::member` cannot take on its own. Completing
    /// `pkg.sub.` in a file that imported neither still has to reach `sub`.
    fn submodule_type(&self, module: Type<'db>, name: &str) -> Option<Type<'db>> {
        let Type::ModuleLiteral(module) = module else {
            return None;
        };
        let mut submodule_name = module.module(self.db).name(self.db).clone();
        submodule_name.extend(&ModuleName::new(name)?);
        let submodule = self.resolve_module_name(&submodule_name)?;
        Some(Type::module_literal(
            self.db,
            self.program_file(),
            submodule,
        ))
    }

    /// Returns completions for what can be written after a `ty.` in the source.
    ///
    /// A module's submodules are among them, which is the difference between
    /// this and [`SemanticModel::attribute_completions`]: that one describes an
    /// expression the file already wrote, and a file that reaches a module has
    /// already imported whichever submodules it can see.
    pub fn type_completions(&self, ty: Type<'db>) -> Vec<Completion<'db>> {
        let mut completions = self.member_completions(ty, NameFilter::All);
        if let Type::ModuleLiteral(module) = ty {
            completions.extend(self.submodule_completions(&module.module(self.db)));
        }
        completions
    }

    /// Returns completions for symbols available in the scope containing the
    /// given expression.
    ///
    /// If a scope could not be determined, then completions for the global
    /// scope of this model's `File` are returned.
    pub fn scoped_completions(&self, node: ast::AnyNodeRef<'_>) -> Vec<Completion<'db>> {
        let db = self.db;
        let program_file = self.program_file();
        let index = semantic_index(self.db, program_file);
        let Some(file_scope) = self.scope(node) else {
            return vec![];
        };
        let mut completions = vec![];
        for (file_scope, _) in index.ancestor_scopes(file_scope) {
            let scope_id = file_scope.to_scope_id(db, program_file);
            completions.extend(reachable_members(db, scope_id, MemberNames::All).map(
                |memberdef| Completion {
                    name: CompactString::new(memberdef.member.name),
                    ty: Some(memberdef.member.ty),
                    builtin: false,
                    is_type_check_only: memberdef.member.is_type_check_only,
                },
            ));
        }

        // Add implicit module globals (like `__file__`, `__name__`, etc.) with their
        // correct types. These are added before builtins so that the deduplication
        // keeps the correct types (e.g., `__file__` is `str` for the current module,
        // not `str | None`).
        completions.extend(
            all_implicit_module_globals(self.db, self.file).map(|(name, ty)| Completion {
                name: CompactString::new(name),
                ty: Some(ty),
                builtin: true,
                is_type_check_only: false,
            }),
        );

        // Project-level builtins take precedence over the standard builtins.
        let project_builtins = ModuleName::new_static("__builtins__").unwrap();
        let importing_file = self.file.as_importing_file(self.db);
        if resolve_module(self.db, importing_file, &project_builtins).is_some() {
            completions.extend(
                self.module_completions(&project_builtins)
                    .into_iter()
                    .filter(|completion| !completion.is_type_check_only)
                    .map(|mut completion| {
                        completion.builtin = true;
                        completion
                    }),
            );
        }

        // Builtins are available in all scopes.
        let builtins = KnownModule::Builtins.name();
        completions.extend(
            self.module_completions(&builtins)
                .into_iter()
                .filter(|completion| !completion.is_type_check_only),
        );

        // The above can sometimes result in duplicates. Get rid of them.
        completions.sort_by(|c1, c2| c1.name.cmp(&c2.name));
        completions.dedup_by(|c1, c2| c1.name == c2.name);

        completions
    }

    /// basedpython: the type the bare `name` has where it means a module member
    /// the file never imported — `Mapping` is `typing.Mapping` — or `None` when
    /// it means no such thing.
    ///
    /// `in_type_expression` says whether a type is being written at the
    /// position asked about, since some of these names only carry their implicit
    /// meaning there: a value-position `Character` is an ordinary identifier.
    ///
    /// A keyword spelling — `dynamic` for `Any` — is not one of these names. It
    /// is a word of the language, offered and highlighted as one, and this
    /// answers about what a *name* means.
    pub fn implicit_name_type(&self, name: &str, in_type_expression: bool) -> Option<Type<'db>> {
        if !self.file().source_type(self.db).is_basedpython() {
            return None;
        }
        let implicit = implicit_name(name).filter(|implicit| !implicit.is_keyword)?;
        if !implicit.position.admits(in_type_expression) {
            return None;
        }
        implicit
            .resolve(self.db, &self.program_environment())
            .ignore_possibly_undefined()
    }

    /// basedpython: whether importing `name` from `file` would bind exactly what
    /// the bare `name` already means here.
    ///
    /// An IDE offering to write that import is offering a second spelling of
    /// something the file has already: `Mapping` names `typing.Mapping` with no
    /// import, and `collections.abc` re-exports that very class.
    ///
    /// `in_type_expression` is as in [`SemanticModel::implicit_name_type`] — a
    /// name that means nothing where the import would be used is a name the
    /// import is the only way to reach.
    pub fn import_is_implicitly_available(
        &self,
        name: &str,
        file: File,
        in_type_expression: bool,
    ) -> bool {
        let db = self.db;
        let Some(implicit) = self.implicit_name_type(name, in_type_expression) else {
            return false;
        };
        let program_file = ProgramFile::new(db, file, self.program_environment().program(db));
        imported_symbol(
            db,
            &self.program_environment(),
            ModuleGlobals::File(program_file),
            name,
            None,
        )
        .ignore_possibly_undefined()
            == Some(implicit)
    }

    /// basedpython: the type a *read* of `name` on an instance of `class_def` answers
    /// with, where the lookup finds anything at all.
    ///
    /// The native compiler asks this to decide what a class's storage for an attribute
    /// has to be able to hold. One assignment's type is not that answer: `self.parent =
    /// None` in `__init__` says the attribute holds `None` on the way out of the
    /// constructor, and says nothing about what is written into it afterwards. The
    /// attribute's own type is the union over every assignment the checker can see, and
    /// where it cannot see them all — an implicit attribute whose only assignment is
    /// `None`, which is a partial inference rather than a settled one — it carries
    /// `Unknown` beside them to say so.
    ///
    /// The name is the one the class body writes, not the one python mangles a private
    /// attribute to: member lookup answers under the written name.
    pub fn instance_attribute_type(
        &self,
        class_def: &ast::StmtClassDef,
        name: &str,
    ) -> Option<Type<'db>> {
        let env = self.program_environment();
        let db = self.db;
        let instance = class_def
            .inferred_type(self)?
            .to_instance_approximation(db, &env)?;
        instance
            .member(db, &env, name)
            .place
            .ignore_possibly_undefined()
    }

    /// Returns `true` if the given class definition's name was previously
    /// bound in the same scope (i.e., the class definition is a re-assignment).
    pub fn is_class_name_reassigned(&self, class_def: &ast::StmtClassDef) -> bool {
        let index = semantic_index(self.db, self.program_file());
        let definition = index.expect_single_definition(self.db, class_def);
        let scope = definition.scope(self.db);
        let table = place_table(self.db, scope);
        let place = table.place(definition.place(self.db));
        place.as_symbol().is_some_and(Symbol::is_reassigned)
    }

    /// The type the place `expr` loads was declared with, when the load reads something narrower
    /// than the declaration allows.
    ///
    /// `loaded_ty` is the type the load itself produced. Returns `None` unless a declaration
    /// bounds the place with a wider type than that. The resolution itself is
    /// `crate::place::declared_type_at_load`, which is not public.
    pub fn declared_type_at_load(
        &self,
        expr: ast::ExprRef<'_>,
        loaded_ty: Type<'db>,
    ) -> Option<Type<'db>> {
        crate::place::declared_type_at_load(
            self.db,
            &self.program_environment(),
            self.program_file(),
            expr,
            loaded_ty,
        )
    }

    /// basedpython: whether `name`, read in an annotation, is a forward reference: a name the
    /// program binds, but not by the point python evaluates the annotation where it is written,
    /// as it does before 3.14. a binding made only under `if TYPE_CHECKING:` does not count.
    /// `None` when ty did not index the name
    pub fn is_forward_reference(&self, name: &ast::ExprName) -> Option<bool> {
        crate::place::is_forward_reference(
            self.db,
            &self.program_environment(),
            self.program_file(),
            ast::ExprRef::from(name),
        )
    }

    /// Returns the scope in which `node` is defined (handles string annotations).
    pub fn scope(&self, node: ast::AnyNodeRef<'_>) -> Option<FileScopeId> {
        let index = semantic_index(self.db, self.program_file());
        match self.node_in_ast(node) {
            ast::AnyNodeRef::Identifier(identifier) => index.try_expression_scope_id(identifier),

            // Nodes implementing `HasDefinition`
            ast::AnyNodeRef::StmtFunctionDef(function) => Some(
                function
                    .definition(self)
                    .scope(self.db)
                    .file_scope_id(self.db),
            ),
            ast::AnyNodeRef::StmtClassDef(class) => {
                Some(class.definition(self).scope(self.db).file_scope_id(self.db))
            }
            ast::AnyNodeRef::Parameter(parameter) => Some(
                parameter
                    .definition(self)
                    .scope(self.db)
                    .file_scope_id(self.db),
            ),
            ast::AnyNodeRef::ParameterWithDefault(parameter) => Some(
                parameter
                    .definition(self)
                    .scope(self.db)
                    .file_scope_id(self.db),
            ),
            ast::AnyNodeRef::ExceptHandlerExceptHandler(handler) => handler
                .optional_definition(self)
                .map(|definition| definition.scope(self.db).file_scope_id(self.db))
                .or_else(|| index.try_expression_scope_id(handler.type_.as_deref()?))
                .or(Some(FileScopeId::global())),
            ast::AnyNodeRef::TypeParamTypeVar(var) => {
                Some(var.definition(self).scope(self.db).file_scope_id(self.db))
            }

            // Fallback
            node => match node.as_expr_ref() {
                // If we couldn't identify a specific
                // expression that we're in, then just
                // fall back to the global scope.
                None => Some(FileScopeId::global()),
                Some(expr) => index.try_expression_scope_id(&expr),
            },
        }
    }

    /// Returns the scopes enclosing `node`, starting with the scope containing
    /// the node itself.
    ///
    /// Like [`Self::scope`], this handles nodes inside string annotations.
    pub fn ancestor_scopes(
        &self,
        node: ast::AnyNodeRef<'_>,
    ) -> impl Iterator<Item = (FileScopeId, &Scope)> + '_ {
        let index = semantic_index(self.db, self.program_file());
        self.scope(node)
            .into_iter()
            .flat_map(move |scope| index.ancestor_scopes(scope))
    }

    /// the type parameters an annotation written at `node` names by their bare names, each with
    /// that name
    ///
    /// a type parameter whose name means something else there is left out, as `f`'s `T` is
    /// inside `g`:
    ///
    /// ```py
    /// def f[T](t: T):
    ///     def g[T](u: T): ...
    /// ```
    pub fn type_params_in_scope(
        &self,
        node: ast::AnyNodeRef<'_>,
    ) -> Vec<(BoundTypeVarInstance<'db>, Name)> {
        self.scope(node)
            .map(|scope| type_params_named_in(self.db, self.file, scope))
            .unwrap_or_default()
    }

    /// [`Self::type_params_in_scope`] for an annotation in `function`'s signature, which names
    /// the function's own type parameters too
    pub fn type_params_in_signature(
        &self,
        function: &ast::StmtFunctionDef,
    ) -> Vec<(BoundTypeVarInstance<'db>, Name)> {
        let index = semantic_index(self.db, self.file);
        let body = index.node_scope(NodeWithScopeRef::Function(function));
        // a signature is evaluated outside the body, in the scope that holds the type
        // parameters, or the one the function is defined in when it declares none
        let Some(signature) = index.scope(body).parent() else {
            return Vec::new();
        };
        type_params_named_from(
            self.db,
            self.file,
            body,
            signature,
            Some(function.definition(self)),
        )
    }

    /// Returns the definitions that may supply the value read by this use of a name.
    ///
    /// An unbound name and a name supplied by a builtin can both have an empty list of
    /// definitions. [`DefinitionResolution::identifies_all_bindings()`] distinguishes these cases.
    ///
    /// Returns `None` if the scope is unavailable, the name is a plain assignment or deletion
    /// target, or inference skipped the name inside a string annotation.
    pub fn reaching_definitions(&self, name: &ast::ExprName) -> Option<DefinitionResolution<'db>> {
        if name.ctx.is_del() {
            return None;
        }

        let index = semantic_index(self.db, self.file);
        let expression = ast::ExprRef::Name(name);

        // Require an expression use ID to exclude plain stores. Names in parsed string annotations
        // have no use IDs, so check them after inference instead.
        if self.in_string_annotation_expr.is_none() {
            index.try_expression_use_id(expression)?;
        }

        let env = self.program_environment();
        let scope = self.scope(name.into())?.to_scope_id(self.db, self.file);
        let place_expr = PlaceExpr::from_expr_name(name);
        let scope_inference = infer_complete_scope_types(self.db, scope);

        // Exclude names in scopes that inference skipped, such as lambda bodies.
        if self.in_string_annotation_expr.is_some() {
            scope_inference.try_expression_type(expression)?;
        }

        let mode = if self.in_string_annotation_expr.is_some() {
            PlaceLoadMode::StringAnnotation
        } else if scope_inference.is_deferred_name_load(name) {
            PlaceLoadMode::Deferred
        } else {
            PlaceLoadMode::AtExpression(expression)
        };
        let resolver = PlaceLoadResolver::new(self.db, &env, index, scope, &place_expr, mode, None);

        Some(DefinitionResolution::from_resolver(self.db, resolver))
    }

    /// Returns the definitions that may supply a module global at the end of its scope.
    ///
    /// Returns `None` if the module has no file or the name has no symbol-table entry.
    pub fn definitions_for_module_global(
        &self,
        module: Module<'db>,
        name: &str,
    ) -> Option<DefinitionResolution<'db>> {
        let file = ProgramFile::new(self.db(), module.file(self.db())?, self.program());
        definitions_for_module_global(self.db(), file, name)
    }

    /// Returns the first local definition created by `covering_node`, if any.
    ///
    /// A local definition is a user-visible definition associated with `covering_node` itself, or
    /// one of its ancestors, whose focus range covers the queried node. This returns only the first
    /// match because one syntax node can represent multiple semantic definitions, for example
    /// `from module import *`. This helper is intended for classifying the local occurrence, such as
    /// deciding whether it is a binding or declaration, not for enumerating every symbol introduced
    /// by the syntax.
    pub fn first_local_definition(
        &self,
        covering_node: &CoveringNode<'_>,
    ) -> Option<Definition<'db>> {
        let index = semantic_index(self.db, self.program_file());
        let parsed = parsed_module(self.db, self.python_file()).load(self.db);
        let target_range = covering_node.node().range();

        for node in covering_node.ancestors() {
            let Some(definitions) = index.try_definitions(self.db, node) else {
                continue;
            };

            if let Some(definition) = definitions.iter().copied().find(|definition| {
                let kind = definition.kind(self.db);
                kind.is_user_visible()
                    && definition
                        .focus_range(self.db, &parsed)
                        .range()
                        .contains_range(target_range)
            }) {
                return Some(definition);
            }
        }

        None
    }

    /// Get a "safe" [`ast::AnyNodeRef`] to use for referring to the given (sub-)AST node.
    ///
    /// If we're analyzing a string annotation, it will return the string literal's node.
    /// Otherwise it will return the input.
    fn node_in_ast<'a>(&'a self, node: ast::AnyNodeRef<'a>) -> ast::AnyNodeRef<'a> {
        if let Some(string_annotation) = &self.in_string_annotation_expr {
            (&**string_annotation).into()
        } else {
            node
        }
    }

    /// Get a "safe" [`Expr`] to use for referring to the given (sub-)expression.
    ///
    /// If we're analyzing a string annotation, it will return the string literal's expression.
    /// Otherwise it will return the input.
    fn expr_in_ast<'a>(&'a self, expr: &'a Expr) -> &'a Expr {
        if let Some(string_annotation) = &self.in_string_annotation_expr {
            string_annotation
        } else {
            expr
        }
    }

    /// Get a "safe" [`ExprRef`] to use for referring to the given (sub-)expression.
    ///
    /// If we're analyzing a string annotation, it will return the string literal's expression.
    /// Otherwise it will return the input.
    fn expr_ref_in_ast<'a>(&'a self, expr: ExprRef<'a>) -> ExprRef<'a> {
        if let Some(string_annotation) = &self.in_string_annotation_expr {
            ExprRef::from(string_annotation)
        } else {
            expr
        }
    }

    /// Given a string expression, determine if it's a string annotation, and if it is,
    /// yield the parsed sub-AST and a sub-model that knows it's analyzing a sub-AST.
    ///
    /// Analysis of the sub-AST should only be done with the sub-model, or else things
    /// may return nonsense results or even panic!
    pub fn enter_string_annotation(
        &self,
        string_expr: &ExprStringLiteral,
    ) -> Option<(Parsed<ModExpression>, Self)> {
        // Ask the inference engine whether this is actually a string annotation
        let expr = ExprRef::StringLiteral(string_expr);
        let index = semantic_index(self.db, self.program_file());
        // When looking up scopes, use the expr in the top-level AST
        // (we might be trying to enter a sub-sub-AST, so this isn't silly)
        let file_scope = index.expression_scope_id(&self.expr_ref_in_ast(expr));
        let scope = file_scope.to_scope_id(self.db, self.program_file());
        // When querying whether the expr is a string annotation, we do however use the actual expr
        // (the inference engine should record this information even for sub-nodes)
        if !infer_complete_scope_types(self.db, scope).is_string_annotation(expr) {
            return None;
        }

        // Parse the sub-AST and create a semantic model that knows it's in a sub-AST
        //
        // The string_annotation will be used as the expr/node for any query that needs
        // to look up a node in the AST to prevent panics, because these sub-AST nodes
        // are not in the File's AST!
        let source = source_text(self.db, self.file());
        let string_literal = string_expr.as_single_part_string()?;
        let ast = parsed_string_annotation(source.as_str(), string_literal).ok()?;
        let model = Self {
            db: self.db,
            file: self.file,
            // Use expr_in_ast here because we might be entering a sub-sub-AST
            in_string_annotation_expr: Some(Box::new(
                self.expr_in_ast(&Expr::StringLiteral(string_expr.clone()))
                    .clone(),
            )),
        };
        Some((ast, model))
    }

    /// Returns whether `annotation` declares a PEP 613 type alias.
    pub fn is_type_alias_annotation(&self, annotation: &Expr) -> bool {
        matches!(
            annotation.inferred_type(self),
            Some(Type::SpecialForm(SpecialFormType::TypeAlias))
        )
    }

    /// Returns whether `definition` defines a PEP 613 or PEP 695 type alias.
    pub fn is_type_alias_definition(&self, definition: Definition<'db>) -> bool {
        match definition.kind(self.db) {
            DefinitionKind::TypeAlias(_) => true,
            DefinitionKind::AnnotatedAssignment(assignment) => {
                let parsed = parsed_module(self.db, definition.python_file(self.db));
                let model = Self::new(self.db, definition.program_file(self.db));
                model.is_type_alias_annotation(assignment.annotation(&parsed.load(self.db)))
            }
            _ => false,
        }
    }

    /// Returns the type qualifiers (e.g. `Final`, `ClassVar`) for a given expression,
    /// if the expression refers to a name or attribute with declared qualifiers.
    pub fn type_qualifiers(&self, expr: ExprRef<'_>) -> TypeQualifiers {
        let db = self.db;
        match expr {
            ExprRef::Name(name) => {
                let Some(definition) =
                    definition_for_name(self, name, ImportAliasResolution::ResolveAliases)
                else {
                    return TypeQualifiers::empty();
                };
                let definition_file = definition.file(self.db);
                let module = parsed_module(self.db, definition.python_file(self.db)).load(self.db);
                if !definition
                    .kind(self.db)
                    .category(definition_file.is_stub(self.db), &module)
                    .is_declaration()
                {
                    return TypeQualifiers::empty();
                }
                let Some(declared) = inferred_declaration(self.db(), definition).declared() else {
                    return TypeQualifiers::empty();
                };
                declared.qualifiers()
            }
            ExprRef::Attribute(attr) => {
                let Some(value_ty) = attr.value.inferred_type(self) else {
                    return TypeQualifiers::empty();
                };
                value_ty
                    .member_lookup_with_policy(
                        db,
                        &self.program_environment(),
                        &attr.attr.id,
                        crate::types::MemberLookupPolicy::default(),
                    )
                    .qualifiers
            }
            _ => TypeQualifiers::empty(),
        }
    }

    /// Returns completion candidates from a string's expected type and dictionary initializer.
    ///
    /// If provided, `subscript` must have `string_expr` as its complete slice.
    /// Initializer keys are suggestions, not a guarantee that a mutable dictionary still contains
    /// them or that it contains no other keys.
    pub fn expected_string_literal_completions(
        &self,
        string_expr: &ast::ExprStringLiteral,
        subscript: Option<&ast::ExprSubscript>,
    ) -> Vec<ExpectedStringLiteralCompletion<'db>> {
        struct StringLiteralCandidates;
        type StringLiteralCandidatesVisitor<'db> = CycleDetector<
            'db,
            StringLiteralCandidates,
            Type<'db>,
            Vec<ExpectedStringLiteralCompletion<'db>>,
            3,
        >;

        fn collect<'db>(
            db: &'db dyn Db,
            ty: Type<'db>,
            visitor: &StringLiteralCandidatesVisitor<'db>,
        ) -> Vec<ExpectedStringLiteralCompletion<'db>> {
            match ty {
                Type::LiteralValue(literal) => {
                    literal.as_string().map_or_default(|string_literal| {
                        let value = string_literal.value(db).to_string();
                        vec![ExpectedStringLiteralCompletion {
                            ty: Type::string_literal(db, &*value),
                            value,
                        }]
                    })
                }
                Type::Union(union) => union
                    .elements(db)
                    .iter()
                    .flat_map(|element| collect(db, *element, visitor))
                    .collect(),
                Type::Intersection(intersection) => intersection
                    .positive(db)
                    .iter()
                    .flat_map(|element| collect(db, *element, visitor))
                    .collect(),
                Type::TypeAlias(alias) => {
                    visitor.visit(db, ty, || collect(db, alias.value_type(db), visitor))
                }
                Type::Recursive(recursive) => visitor.visit(db, ty, || {
                    recursive
                        .unfold(db, &recursive.environment(db))
                        .map(|unfolded| collect(db, unfolded, visitor))
                        .unwrap_or_else(Vec::new)
                }),
                _ => Vec::new(),
            }
        }
        let db = self.db;

        let expected_ty = self.string_literal_completion_expected_type(string_expr);
        let mut candidates = expected_ty.map_or_default(|expected_ty| {
            collect(db, expected_ty, &StringLiteralCandidatesVisitor::default())
        });
        // Finite choices from the expected type take precedence. A string used as the complete
        // subscript key can fall back to initializer keys that fit any known expected type.
        if candidates.is_empty()
            && self.in_string_annotation_expr.is_none()
            && let Some(subscript) = subscript
        {
            self.dictionary_initializer_keys(
                &subscript.value,
                &mut FxHashSet::default(),
                &mut candidates,
            );
            if let Some(expected_ty) = expected_ty {
                candidates.retain(|candidate| {
                    candidate
                        .ty
                        .is_assignable_to(db, &self.program_environment(), expected_ty)
                });
            }
        }
        candidates.sort_unstable_by(|left, right| left.value.cmp(&right.value));
        candidates.dedup_by(|left, right| left.value == right.value);
        candidates
    }

    /// Appends literal string keys from dictionary initializers that can reach `receiver`.
    ///
    /// Follows reaching definitions, aliases, `from` imports, and nested dictionary lookups,
    /// ignoring unreachable or discarded assignments. The caller's `visited` set breaks
    /// definition cycles. The caller filters candidates against the expected type, sorts them,
    /// and removes duplicates.
    fn dictionary_initializer_keys(
        &self,
        receiver: &ast::Expr,
        visited: &mut FxHashSet<Definition<'db>>,
        candidates: &mut Vec<ExpectedStringLiteralCompletion<'db>>,
    ) {
        if let ast::Expr::Dict(dict) = receiver {
            candidates.extend(dict.items.iter().filter_map(|item| {
                let ast::Expr::StringLiteral(key) = item.key.as_ref()? else {
                    return None;
                };
                let value = key.value.to_string();
                Some(ExpectedStringLiteralCompletion {
                    ty: Type::string_literal(self.db, value.as_str()),
                    value,
                })
            }));
            return;
        }

        let mut definitions = self.definitions_for_dictionary_key_completion(receiver);
        while let Some(definition) = definitions.pop() {
            if !visited.insert(definition) {
                continue;
            }
            let kind = definition.kind(self.db);
            if kind.is_import() {
                self.extend_imported_definitions(definition, &mut definitions);
                continue;
            }
            let file = definition.program_file(self.db);
            let module = parsed_module(self.db, file.python_file(self.db)).load(self.db);
            let value = match kind {
                DefinitionKind::Assignment(assignment) => assignment
                    .unpack()
                    .is_none()
                    .then(|| assignment.value(&module)),
                DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(&module),
                DefinitionKind::DictKeyAssignment(assignment) => Some(assignment.value(&module)),
                _ => None,
            };
            if let Some(value) = value
                && !infer_definition_types(self.db, definition).discards_dict_key_assignments()
                && !is_discarded_dict_key_assignment(self.db, definition)
            {
                Self::new(self.db, file).dictionary_initializer_keys(value, visited, candidates);
            }
        }
    }

    /// Returns definitions that may supply `receiver`'s value for dictionary key completion.
    ///
    /// Names use [`Self::reaching_definitions()`], including any definitions it finds when
    /// resolution is incomplete.
    /// Other tracked places use the bindings recorded at their use site.
    fn definitions_for_dictionary_key_completion(
        &self,
        receiver: &ast::Expr,
    ) -> Vec<Definition<'db>> {
        if let ast::Expr::Name(name) = receiver {
            return self
                .reaching_definitions(name)
                .map_or_default(|resolution| resolution.definitions().to_vec());
        }

        let index = semantic_index(self.db, self.file);
        let Some(scope) = index.try_expression_scope_id(receiver) else {
            return Vec::new();
        };
        let Some(use_id) = index.try_expression_use_id(receiver.into()) else {
            return Vec::new();
        };
        DefinitionResolution::from_bindings(
            self.db,
            index.use_def_map(self.db, scope).bindings_at_use(use_id),
        )
        .definitions()
        .to_vec()
    }

    /// Appends the reachable bindings of a `from` import's symbol in its target module.
    ///
    /// Follows one import at a time so an overwritten re-export cannot contribute keys.
    fn extend_imported_definitions(
        &self,
        definition: Definition<'db>,
        definitions: &mut Vec<Definition<'db>>,
    ) {
        let file = definition.program_file(self.db);
        let kind = definition.kind(self.db);
        let module = parsed_module(self.db, file.python_file(self.db)).load(self.db);
        let (import, name) = match &kind {
            DefinitionKind::ImportFrom(import) => {
                (import.import(&module), import.alias(&module).name.as_str())
            }
            DefinitionKind::StarImport(import) => {
                let Some(symbol) = semantic_index(self.db, file)
                    .place_table(definition.file_scope(self.db))
                    .place(definition.place(self.db))
                    .as_symbol()
                else {
                    return;
                };
                (import.import(&module), symbol.name().as_str())
            }
            _ => return,
        };
        let env = ProgramEnvironment::from_file(file);
        let importing_file =
            ImportingFile::File(file.file(self.db), env.resolver_environment(self.db));
        let Some(target_file) = resolve_module_for_import_from(self.db, importing_file, import)
            .and_then(|module| module.file(self.db))
        else {
            return;
        };
        let target_file = ProgramFile::new(self.db, target_file, env.program(self.db));
        let index = semantic_index(self.db, target_file);
        let Some(id) = index.place_table(FileScopeId::global()).symbol_id(name) else {
            return;
        };
        let resolution = DefinitionResolution::from_bindings(
            self.db,
            index
                .use_def_map(self.db, FileScopeId::global())
                .end_of_scope_symbol_bindings(id),
        );
        definitions.extend_from_slice(resolution.definitions());
    }

    fn string_literal_completion_expected_type(
        &self,
        string_expr: &ast::ExprStringLiteral,
    ) -> Option<Type<'db>> {
        let expr = ast::ExprRef::from(string_expr);
        let index = semantic_index(self.db, self.program_file());
        let file_scope = index.try_expression_scope_id(&self.expr_ref_in_ast(expr))?;
        let scope = file_scope.to_scope_id(self.db, self.program_file());

        infer_complete_scope_types(self.db, scope).try_expected_type(expr)
    }
}

/// basedpython: what a subscript specializes the type parameters of, see
/// [`SemanticModel::subscript_generic`]
#[derive(Clone, Copy, Debug)]
pub(crate) enum SubscriptedGeneric<'db> {
    Class(ClassLiteral<'db>),
    TypeAlias(TypeAliasType<'db>),
    Function(crate::types::function::FunctionType<'db>),
    Method(BoundMethodType<'db>),
}

/// basedpython: how a `.py` file writes the parameter list it gives a generic whose only type
/// parameter is a `ParamSpec`, see [`SemanticModel::python_parameter_list`]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PythonParameterList {
    /// without the brackets python lets it leave out: `A[int, str]` for `A[[int, str]]`, and
    /// `A[int]` for `A[[int]]`
    Bare,
    /// as one type argument, a list, a parenthesized tuple, `...`, `Concatenate[int, P]` or
    /// another `ParamSpec`, or as arguments that parentheses would not make the same list,
    /// `A[*tuple[int, str]]`
    Whole,
}

/// basedpython: the type arguments of a subscript, bound to the type parameters of the generic it
/// specializes, see [`SemanticModel::subscript_type_arguments`]
pub struct SubscriptTypeArguments<'a, 'db> {
    pub(crate) generic: SubscriptedGeneric<'db>,
    /// the type parameters the subscript specializes
    pub(crate) context: GenericContext<'db>,
    /// the type parameters, as the type arguments bind to them
    pub parameters: Vec<TypeArgumentParameter<'db>>,
    /// the type arguments, in source order
    pub arguments: &'a [ast::Expr],
    /// whether the type arguments are the elements of the slice, rather than the whole slice read
    /// as one
    is_list: bool,
    pub(crate) binding: TypeArgumentBinding<'a>,
}

impl<'a> SubscriptTypeArguments<'a, '_> {
    /// the parenthesized tuples given to a `ParamSpec`, each of which writes a parameter list
    pub fn parameter_lists(&self, db: &dyn Db) -> Vec<&'a ast::ExprTuple> {
        self.context
            .variables(db)
            .zip(&self.binding.slots)
            .filter_map(|(typevar, slot)| match slot {
                TypeArgumentSlot::Given(ast::Expr::Tuple(tuple))
                    if tuple.parenthesized && typevar.is_paramspec(db) =>
                {
                    Some(tuple)
                }
                _ => None,
            })
            .collect()
    }

    /// the index of the type argument `offset` is in, or of the one written there next: the
    /// first that doesn't end before it. a slice read as one type argument is that argument
    /// wherever `offset` is in it, a trailing comma's place included
    pub fn argument_at(&self, offset: TextSize) -> usize {
        if !self.is_list {
            return 0;
        }
        self.arguments
            .iter()
            .position(|argument| offset <= argument.end())
            .unwrap_or(self.arguments.len())
    }
}

/// basedpython: a [`SemanticModel`] for code that writes the checked program out — the
/// transpiler, the native backend, and what the checker reads once a file is checked. it can
/// also ask what a name holds when the program runs, which reads the inference of every scope
/// around the name, those after it included, so it infers the file in the order checking does
/// before the first such question. inference builds plain [`SemanticModel`]s, which cannot ask
/// it: asked from inside inference, the scopes it reads would be inferred inside the scope
/// being inferred
pub struct LoweringModel<'db> {
    model: SemanticModel<'db>,
    in_check_order: OnceLock<InferredInCheckOrder<'db>>,
    subscripts_are_values: bool,
}

impl<'db> std::ops::Deref for LoweringModel<'db> {
    type Target = SemanticModel<'db>;

    fn deref(&self) -> &Self::Target {
        &self.model
    }
}

impl<'db> LoweringModel<'db> {
    pub fn new(db: &'db dyn Db, file: ProgramFile<'db>) -> Self {
        Self {
            model: SemanticModel::new(db, file),
            in_check_order: OnceLock::new(),
            subscripts_are_values: false,
        }
    }

    /// Sets whether a subscript written as a value is one, even of a class. The code of a type
    /// function computes its types, so the slice of the `list[kinds[name]]` it runs is an
    /// expression to evaluate.
    #[must_use]
    pub fn with_subscripts_as_values(mut self, subscripts_are_values: bool) -> Self {
        self.subscripts_are_values = subscripts_are_values;
        self
    }

    pub fn subscripts_are_values(&self) -> bool {
        self.subscripts_are_values
    }

    /// infers every scope of the file, each before the scopes inside it, as checking the file
    /// does. a reader about to ask for the types of most of the file asks this first: a scope
    /// inferred before the scope around it reads that scope's names before that scope has
    /// inferred the conditions deciding whether they are bound there, and each of those
    /// conditions is then inferred inside the inference of the next
    pub fn infer_in_check_order(&self) {
        self.inferred_in_check_order();
    }

    /// [`Self::infer_in_check_order`], run once, with the proof it hands out
    pub(crate) fn inferred_in_check_order(&self) -> InferredInCheckOrder<'db> {
        *self
            .in_check_order
            .get_or_init(|| infer_file_in_check_order(self.db, self.file, |_, _| {}))
    }

    /// basedpython: what `expr`, a name or attribute standing as a type argument, is read as
    /// when what it evaluates to says less (see `reified_infer::bare_type_argument_spelling`)
    pub fn bare_type_argument_spelling(
        &self,
        expr: &Expr,
        min_version: PythonVersion,
    ) -> Option<RuntimeSpelling> {
        if !matches!(expr, Expr::Name(_) | Expr::Attribute(_)) {
            return None;
        }
        let env = &self.program_environment();
        let file = self.program_file();
        let scope = semantic_index(self.db, file).try_expression_scope_id(&ExprRef::from(expr))?;
        let written_class =
            crate::types::reified_infer::written_class_at(self.db, env, file, scope, expr);
        crate::types::reified_infer::bare_type_argument_spelling(
            self.db,
            env,
            self.file(),
            expr.inferred_type(self)?,
            written_class,
            expr,
            RuntimeSite::at(self.db, expr, self.inferred_in_check_order()),
            (file, scope),
            min_version,
        )
    }

    /// basedpython: the specialization step the transpiler splices in after the
    /// callee of a bare reified-generic call (`f(1)` → `"[int]"`). `None` when
    /// the call is not a bare reified-generic call or no injectable spelling
    /// exists — the checker reports the latter as `unspecialized-reified-generic`
    pub fn reified_call_specialization(
        &self,
        call: &ast::ExprCall,
        min_version: PythonVersion,
    ) -> Option<CallSpecialization> {
        let bare_call = BareGenericCall::of(self.db, self, call)?;
        crate::types::reified_infer::injectable_call_specialization(
            self.db,
            &self.program_environment(),
            self.file(),
            &bare_call,
            Some(RuntimeSite::at(
                self.db,
                &ruff_python_ast::ExprRef::from(call),
                self.inferred_in_check_order(),
            )),
            min_version,
        )
    }

    /// basedpython: the alternatives the transpiler lowers a distributed call to, or a call
    /// whose callee is written `A[int] & A[str]`. `None` for any other call, and where nothing
    /// at runtime depends on the alternative or tells which it is: the checker reports the
    /// latter where the callee needs to know
    pub fn distributed_call(
        &self,
        call: &ast::ExprCall,
        min_version: PythonVersion,
    ) -> Option<Vec<DistributedRow>> {
        distributed_call_rows(
            self.db,
            &self.program_environment(),
            self,
            call,
            Some(RuntimeSite::at(
                self.db,
                &ruff_python_ast::ExprRef::from(call),
                self.inferred_in_check_order(),
            )),
            TypeParamCells::Lowered(Some(min_version)),
        )?
        .ok()
    }

    /// basedpython: whether a function called `function` here is given its type arguments at
    /// `min_version`, rather than having them erased: it reifies them, or its body forwards
    /// them and the target can hold them
    fn takes_type_arguments_at(
        &self,
        function: crate::types::function::FunctionType<'db>,
        min_version: PythonVersion,
    ) -> bool {
        function.is_reified(self.db)
            || (!function.forwarded_type_params(self.db).names.is_empty()
                && function.can_forward_at(self.db, min_version))
    }

    /// basedpython: the function a subscript of `value` specializes: a function, or a method
    /// bound to its receiver
    pub fn subscripted_function(
        &self,
        value: &ast::Expr,
    ) -> Option<crate::types::function::FunctionType<'db>> {
        match self.subscripted_type(value)? {
            Type::FunctionLiteral(function) => Some(function),
            Type::BoundMethod(method) => method.function(self.db),
            _ => None,
        }
    }

    /// basedpython: whether a subscript of `value` specializes a function that is given its
    /// type arguments at `min_version`, rather than having them erased: it reifies them, or its
    /// body forwards them and the target can hold them
    pub fn subscript_takes_type_arguments(
        &self,
        value: &ast::Expr,
        min_version: PythonVersion,
    ) -> bool {
        self.subscripted_function(value)
            .is_some_and(|function| self.takes_type_arguments_at(function, min_version))
    }

    /// basedpython: whether `value` is a generic function that erases its type arguments at
    /// `min_version`, so that a subscript of it has nothing to evaluate at runtime
    pub fn subscript_erases_type_arguments(
        &self,
        value: &ast::Expr,
        min_version: PythonVersion,
    ) -> bool {
        self.subscripted_function(value).is_some_and(|function| {
            self.subscripted_generic(value).is_some()
                && !self.takes_type_arguments_at(function, min_version)
        })
    }

    /// basedpython: the runtime check a checked cast to `type_expr` applies where it is
    /// written, or `None` when the cast cannot check its value there
    pub fn checked_cast_plan(&self, type_expr: &ast::Expr) -> Option<CastCheck> {
        crate::types::soundness::cast_check_plan(
            self.db,
            &self.program_environment(),
            self.file(),
            type_expr.inferred_type(self)?,
            Some(RuntimeSite::at(
                self.db,
                type_expr,
                self.inferred_in_check_order(),
            )),
        )
    }

    /// basedpython: the bracketed type-argument spelling the transpiler
    /// injects at a bare constructor call of a generic class (`A(1)` →
    /// `"int"`), read from the inferred type of the constructed instance.
    /// `None` when the callee is not a generic class literal or no runtime
    /// spelling exists — reification of constructors is best-effort, never
    /// an error
    pub fn reified_constructor_type_arguments(
        &self,
        call: &ast::ExprCall,
        min_version: PythonVersion,
    ) -> Option<RuntimeSpelling> {
        let env = &self.program_environment();
        let class_literal = self.chain_receiver_type(&call.func)?.as_class_literal()?;
        let constructed = call.inferred_type(self)?;
        crate::types::reified_infer::constructor_specialization_display(
            self.db,
            env,
            self.file(),
            class_literal,
            constructed,
            Some(RuntimeSite::at(
                self.db,
                &ruff_python_ast::ExprRef::from(call),
                self.inferred_in_check_order(),
            )),
            min_version,
        )
    }

    /// basedpython: how the type test `lhs is rhs` resolves, from the value's
    /// inferred type and the type its right-hand side names.
    ///
    /// The right-hand side is a type expression, so `rhs` may name its target
    /// however a type expression can: directly (`list[int]`), through an
    /// implicit alias (`X = list[int]`), or through a PEP 695 `type` alias.
    /// `None` only when inference has no type for one of the operands.
    pub fn parametric_is_plan(
        &self,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
    ) -> Option<crate::types::reified_infer::ParametricIsPlan> {
        let env = &self.program_environment();
        Some(crate::types::reified_infer::type_test_plan(
            self.db,
            env,
            self.file(),
            lhs.inferred_type(self)?,
            rhs.inferred_type(self)?,
            Some(WrittenTarget::checked(rhs, self.inferred_in_check_order())),
        ))
    }
}

/// The type and definition of a symbol.
#[derive(Clone, Debug)]
pub struct MemberDefinition<'db> {
    pub ty: Type<'db>,
    pub first_reachable_definition: Definition<'db>,
}

/// basedpython: how the transpiler rewrites an operator whose dunder an
/// `extension` supplies
#[derive(Clone, Debug)]
pub struct ExtensionOperatorRewrite {
    /// the backing function and the import that reaches it
    pub info: crate::types::extensions::ExtensionAttributeInfo,
    /// whether the *right* operand is the receiver — a reflected binary
    /// operator (`__radd__`), or a membership test (`a in b` calls
    /// `b.__contains__(a)`)
    pub reflected: bool,
}

/// basedpython: how a hand-written conversion dunder the prelude supplies was
/// reached, which decides whether it can be lowered
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreludeDunderReceiver {
    /// `frozenset.__of__(x)` — the receiver already names the class the call has
    /// to reach, so dropping the `.__of__` is the whole lowering
    Class,
    /// `fs.__of__(x)` — python reaches a classmethod through an instance too,
    /// but the class it would construct is not written anywhere here, and
    /// recovering it would mean evaluating the receiver a second time
    Instance,
}

/// basedpython: one positional argument of a django lookup method that spells a
/// `__` lookup as an expression, and the keyword it lowers to
#[derive(Clone, Debug)]
pub struct DjangoLookupArgument {
    /// the argument to replace
    pub argument: TextRange,
    /// the keyword's name (`author__name`, `published__gt`)
    pub key: String,
    /// the value, re-emitted from source so lowerings inside it still apply
    pub value: TextRange,
}

/// basedpython: what a bare name inside a trailing lambda block resolves to
/// through the block's callback receiver
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ImplicitReceiverReference {
    /// `self` — the receiver itself
    Receiver,
    /// a member read off the receiver
    Member,
    /// a member an applicable `extension` supplies for the receiver, which
    /// lowers to its backing function bound to the receiver rather than to an
    /// attribute read
    ExtensionMember(crate::types::extensions::ExtensionAttributeInfo),
}

/// A classification of symbol names.
///
/// The ordering here is used for sorting completions.
///
/// This sorts "normal" names first, then dunder names and finally
/// single-underscore names. This matches the order of the variants defined for
/// this enum, which is in turn picked up by the derived trait implementation
/// for `Ord`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord)]
pub enum NameKind {
    Normal,
    Dunder,
    Sunder,
}

impl NameKind {
    pub fn classify(name: &str) -> NameKind {
        // Dunder needs a prefix and suffix double underscore.
        // When there's only a prefix double underscore, this
        // results in explicit name mangling. We let that be
        // classified as-if they were single underscore names.
        //
        // Ref: <https://docs.python.org/3/reference/lexical_analysis.html#reserved-classes-of-identifiers>
        if name.starts_with("__") && name.ends_with("__") {
            NameKind::Dunder
        } else if name.starts_with('_') {
            NameKind::Sunder
        } else {
            NameKind::Normal
        }
    }
}

/// A suggestion for code completion.
#[derive(Clone, Debug)]
pub struct Completion<'db> {
    /// The label shown to the user for this suggestion.
    pub name: CompactString,
    /// The type of this completion, if available.
    ///
    /// Generally speaking, this is always available
    /// *unless* this was a completion corresponding to
    /// an unimported symbol. In that case, computing the
    /// type of all such symbols could be quite expensive.
    pub ty: Option<Type<'db>>,
    /// Whether this suggestion came from builtins or not.
    ///
    /// At time of writing (2025-06-26), this information
    /// doesn't make it into the LSP response. Instead, we
    /// use it mainly in tests so that we can write less
    /// noisy tests.
    pub builtin: bool,
    /// Whether this symbol is known to exist only for type checking and should
    /// be ranked below runtime values.
    pub is_type_check_only: bool,
}

#[derive(Clone, Debug)]
pub struct ExpectedStringLiteralCompletion<'db> {
    pub value: String,
    pub ty: Type<'db>,
}

pub trait HasType {
    /// Returns the inferred type of `self`.
    ///
    /// ## Panics
    /// May panic if `self` is from another file than `model`.
    fn inferred_type<'db>(&self, model: &SemanticModel<'db>) -> Option<Type<'db>>;
}

pub trait HasDefinition {
    /// Returns the definition of `self`.
    ///
    /// ## Panics
    /// May panic if `self` is from another file than `model`.
    fn definition<'db>(&self, model: &SemanticModel<'db>) -> Definition<'db>;
}

trait HasOptionalDefinition {
    /// Returns the definition of `self`, if it has one.
    ///
    /// ## Panics
    /// May panic if `self` is from another file than `model`.
    fn optional_definition<'db>(&self, model: &SemanticModel<'db>) -> Option<Definition<'db>>;
}

impl HasType for ast::ExprRef<'_> {
    fn inferred_type<'db>(&self, model: &SemanticModel<'db>) -> Option<Type<'db>> {
        let file = model.program_file();
        let index = semantic_index(model.db, file);
        // TODO(#1637): semantic tokens is making this crash even with
        // `try_expr_ref_in_ast` guarding this, for now just use `try_expression_scope_id`.
        // The problematic input is `x: "float` (with a dangling quote). I imagine the issue
        // is we're too eagerly setting `is_string_annotation` in inference.
        let file_scope = index.try_expression_scope_id(&model.expr_ref_in_ast(*self))?;
        let scope = file_scope.to_scope_id(model.db, file);

        infer_complete_scope_types(model.db, scope).try_expression_type(*self)
    }
}

macro_rules! impl_expression_has_type {
    ($ty: ty) => {
        impl HasType for $ty {
            #[inline]
            fn inferred_type<'db>(&self, model: &SemanticModel<'db>) -> Option<Type<'db>> {
                let expression_ref = ExprRef::from(self);
                expression_ref.inferred_type(model)
            }
        }
    };
}

impl_expression_has_type!(ast::Expr);
impl_expression_has_type!(ast::ExprBoolOp);
impl_expression_has_type!(ast::ExprNamed);
impl_expression_has_type!(ast::ExprBinOp);
impl_expression_has_type!(ast::ExprUnaryOp);
impl_expression_has_type!(ast::ExprLambda);
impl_expression_has_type!(ast::ExprIf);
impl_expression_has_type!(ast::ExprDict);
impl_expression_has_type!(ast::ExprSet);
impl_expression_has_type!(ast::ExprListComp);
impl_expression_has_type!(ast::ExprSetComp);
impl_expression_has_type!(ast::ExprDictComp);
impl_expression_has_type!(ast::ExprGenerator);
impl_expression_has_type!(ast::ExprAwait);
impl_expression_has_type!(ast::ExprYield);
impl_expression_has_type!(ast::ExprYieldFrom);
impl_expression_has_type!(ast::ExprCompare);
impl_expression_has_type!(ast::ExprCall);
impl_expression_has_type!(ast::ExprFString);
impl_expression_has_type!(ast::ExprTString);
impl_expression_has_type!(ast::ExprStringLiteral);
impl_expression_has_type!(ast::ExprBytesLiteral);
impl_expression_has_type!(ast::ExprNumberLiteral);
impl_expression_has_type!(ast::ExprBooleanLiteral);
impl_expression_has_type!(ast::ExprNoneLiteral);
impl_expression_has_type!(ast::ExprEllipsisLiteral);
impl_expression_has_type!(ast::ExprAttribute);
impl_expression_has_type!(ast::ExprSubscript);
impl_expression_has_type!(ast::ExprStarred);
impl_expression_has_type!(ast::ExprName);
impl_expression_has_type!(ast::ExprList);
impl_expression_has_type!(ast::ExprTuple);
impl_expression_has_type!(ast::ExprSlice);
impl_expression_has_type!(ast::ExprIpyEscapeCommand);
impl_expression_has_type!(ast::ExprCallableType);
impl_expression_has_type!(ast::ExprProtocolType);
impl_expression_has_type!(ast::ExprProtocolMethod);
impl_expression_has_type!(ast::ExprPredicateElse);
impl_expression_has_type!(ast::ExprStatement);

/// basedpython: the class object a `class` statement binds, or `None` where the
/// semantic index holds no single definition for it.
///
/// [`HasType`] answers the same question for a `StmtClassDef`, but by way of
/// `expect_single_definition`, which stops the run where the index holds none. The
/// native compiler asks this of every class a module writes — including ones written
/// inside a module-level block — so it needs the answer that says "not known" instead.
pub fn basedpython_class_type<'db>(
    model: &SemanticModel<'db>,
    class: &ast::StmtClassDef,
) -> Option<Type<'db>> {
    let index = semantic_index(model.db, model.program_file());
    Some(binding_type(
        model.db,
        index.try_definition(model.db, class)?,
    ))
}

/// basedpython: the type an augmented assignment to a name binds it to — the result of the
/// operation, which may be wider than either operand — or `None` where the index holds no
/// single definition for it.
///
/// the target expression of `x += y` is typed as the value it held before, so this is the
/// only place the bound value's type can be read. the native compiler needs it to choose a
/// representation that holds every value a local is given
pub fn basedpython_augmented_assignment_type<'db>(
    model: &SemanticModel<'db>,
    assignment: &ast::StmtAugAssign,
) -> Option<Type<'db>> {
    let index = semantic_index(model.db, model.program_file());
    Some(binding_type(
        model.db,
        index.try_definition(model.db, assignment)?,
    ))
}

macro_rules! impl_binding_has_ty_def {
    ($ty: ty) => {
        impl HasDefinition for $ty {
            #[inline]
            fn definition<'db>(&self, model: &SemanticModel<'db>) -> Definition<'db> {
                let index = semantic_index(model.db, model.program_file());
                index.expect_single_definition(model.db, self)
            }
        }

        impl HasType for $ty {
            #[inline]
            fn inferred_type<'db>(&self, model: &SemanticModel<'db>) -> Option<Type<'db>> {
                let binding = HasDefinition::definition(self, model);
                Some(binding_type(model.db(), binding))
            }
        }
    };
    // basedpython: a parameter the parser synthesized may be left undeclared —
    // a trailing lambda block's `it`, when its callback passes none — and then
    // has no type of its own, rather than a missing definition to panic on
    ($ty: ty, optional) => {
        impl HasDefinition for $ty {
            #[inline]
            fn definition<'db>(&self, model: &SemanticModel<'db>) -> Definition<'db> {
                let index = semantic_index(model.db, model.file);
                index.expect_single_definition(model.db, self)
            }
        }

        impl HasType for $ty {
            #[inline]
            fn inferred_type<'db>(&self, model: &SemanticModel<'db>) -> Option<Type<'db>> {
                let index = semantic_index(model.db, model.file);
                Some(binding_type(
                    model.db,
                    index.try_definition(model.db, self)?,
                ))
            }
        }
    };
}

impl_binding_has_ty_def!(ast::StmtFunctionDef);
impl_binding_has_ty_def!(ast::StmtClassDef);
impl_binding_has_ty_def!(ast::Parameter, optional);
impl_binding_has_ty_def!(ast::ParameterWithDefault, optional);
impl_binding_has_ty_def!(ast::TypeParamTypeVar);
impl_binding_has_ty_def!(ast::TypeParamParamSpec);
impl_binding_has_ty_def!(ast::TypeParamTypeVarTuple);
impl_binding_has_ty_def!(ast::StmtTypeAlias);

impl HasType for ast::Alias {
    fn inferred_type<'db>(&self, model: &SemanticModel<'db>) -> Option<Type<'db>> {
        if &self.name == "*" {
            return Some(Type::Never);
        }
        let index = semantic_index(model.db, model.program_file());
        Some(binding_type(
            model.db(),
            index.expect_single_definition(model.db, self),
        ))
    }
}

impl HasOptionalDefinition for ast::ExceptHandlerExceptHandler {
    fn optional_definition<'db>(&self, model: &SemanticModel<'db>) -> Option<Definition<'db>> {
        self.name.as_ref()?;

        let index = semantic_index(model.db, model.program_file());
        Some(index.expect_single_definition(model.db, self))
    }
}

impl HasType for ast::ExceptHandlerExceptHandler {
    fn inferred_type<'db>(&self, model: &SemanticModel<'db>) -> Option<Type<'db>> {
        let definition = self.optional_definition(model)?;
        Some(binding_type(model.db(), definition))
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use crate::db::tests::TestDbBuilder;
    use crate::{DefinitionResolution, HasType, SemanticModel};
    use insta::assert_snapshot;
    use ruff_db::files::system_path_to_file;
    use ruff_db::parsed::parsed_module;
    use ruff_python_ast as ast;
    use ruff_python_ast::visitor::{Visitor, walk_expr};
    use ruff_python_trivia::textwrap::dedent;
    use ruff_source_file::LineIndex;
    use ruff_text_size::{Ranged, TextRange};
    use ty_python_core::ProgramFile;

    #[test]
    fn function_type() -> anyhow::Result<()> {
        let db = TestDbBuilder::new()
            .with_file("/src/foo.py", "def test(): pass")
            .build()?;

        let foo = system_path_to_file(&db, "/src/foo.py").unwrap();

        let foo = ProgramFile::new(&db, foo, db.program_environment().program(&db));
        let ast = parsed_module(&db, foo.python_file(&db)).load(&db);

        let function = ast.suite()[0].as_function_def_stmt().unwrap();
        let model = SemanticModel::new(&db, foo);
        let ty = function.inferred_type(&model).unwrap();

        assert!(ty.is_function_literal());

        Ok(())
    }

    #[test]
    fn class_type() -> anyhow::Result<()> {
        let db = TestDbBuilder::new()
            .with_file("/src/foo.py", "class Test: pass")
            .build()?;

        let foo = system_path_to_file(&db, "/src/foo.py").unwrap();

        let foo = ProgramFile::new(&db, foo, db.program_environment().program(&db));
        let ast = parsed_module(&db, foo.python_file(&db)).load(&db);

        let class = ast.suite()[0].as_class_def_stmt().unwrap();
        let model = SemanticModel::new(&db, foo);
        let ty = class.inferred_type(&model).unwrap();

        assert!(ty.is_class_literal());

        Ok(())
    }

    #[test]
    fn alias_type() -> anyhow::Result<()> {
        let db = TestDbBuilder::new()
            .with_file("/src/foo.py", "class Test: pass")
            .with_file("/src/bar.py", "from foo import Test")
            .build()?;

        let bar = system_path_to_file(&db, "/src/bar.py").unwrap();

        let bar = ProgramFile::new(&db, bar, db.program_environment().program(&db));
        let ast = parsed_module(&db, bar.python_file(&db)).load(&db);

        let import = ast.suite()[0].as_import_from_stmt().unwrap();
        let alias = &import.names[0];
        let model = SemanticModel::new(&db, bar);
        let ty = alias.inferred_type(&model).unwrap();

        assert!(ty.is_class_literal());

        Ok(())
    }

    /// basedpython: what `type_of_name_load` answers for a name is what the checker infers for it,
    /// wherever the checker does infer it and nothing narrows it
    #[test]
    fn a_name_load_is_typed_as_the_checker_infers_it() -> anyhow::Result<()> {
        use ruff_python_ast::visitor::{Visitor, walk_expr};

        #[derive(Default)]
        struct Loads<'a>(Vec<&'a ruff_python_ast::ExprName>);

        impl<'a> Visitor<'a> for Loads<'a> {
            fn visit_expr(&mut self, expr: &'a ruff_python_ast::Expr) {
                if let ruff_python_ast::Expr::Name(name) = expr
                    && name.ctx.is_load()
                {
                    self.0.push(name);
                }
                walk_expr(self, expr);
            }
        }

        let source = "\
import typing
from typing import Annotated as Renamed
x = 1
print(x)
x = \"s\"
print(x, Renamed, typing.Literal)

def outer():
    y = 1
    def inner():
        return y, x, len
    y = 2.0
    return inner

class C:
    z = 1
    print(z, x)
    def m(self):
        return x

def g():
    global x
    x = 3
    return x

def h():
    w = 1
    def k():
        nonlocal w
        w = 2
        return w
    return k, w

v = [x for _ in range(1)]
";
        let db = TestDbBuilder::new()
            .with_file("/src/foo.py", source)
            .build()?;
        let foo = system_path_to_file(&db, "/src/foo.py").unwrap();
        let foo = ProgramFile::new(&db, foo, db.program_environment().program(&db));
        let ast = parsed_module(&db, foo.python_file(&db)).load(&db);
        let model = SemanticModel::new(&db, foo);
        let mut loads = Loads::default();
        loads.visit_body(ast.suite());
        assert!(loads.0.len() > 15, "{}", loads.0.len());
        let mut typed = 0;
        for name in loads.0 {
            let inferred = name.inferred_type(&model);
            typed += usize::from(inferred.is_some());
            assert_eq!(
                model.type_of_name_load(name),
                inferred,
                "`{}` at {:?}",
                name.id,
                name.range
            );
        }
        assert!(typed > 15, "{typed}");
        Ok(())
    }

    /// basedpython: in a callable type written as a value, which the checker does not infer, a
    /// name bound on two paths holds what the checker infers for it read just before
    #[test]
    fn a_conditionally_bound_name_in_a_callable_value_holds_every_path() -> anyhow::Result<()> {
        use ruff_python_ast::visitor::{Visitor, walk_expr};

        #[derive(Default)]
        struct Named<'a>(Vec<&'a ruff_python_ast::ExprName>);

        impl<'a> Visitor<'a> for Named<'a> {
            fn visit_expr(&mut self, expr: &'a ruff_python_ast::Expr) {
                if let ruff_python_ast::Expr::Name(name) = expr
                    && name.id == "Annotated"
                    && name.ctx.is_load()
                {
                    self.0.push(name);
                }
                walk_expr(self, expr);
            }
        }

        let source = "\
try:
    from typing import Annotated
except ImportError:
    Annotated = None
print(Annotated)
x = (Annotated[int, (1, 2)]) -> int
";
        let db = TestDbBuilder::new()
            .with_file("/src/foo.by", source)
            .build()?;
        let foo = system_path_to_file(&db, "/src/foo.by").unwrap();
        let foo = ProgramFile::new(&db, foo, db.program_environment().program(&db));
        let ast = parsed_module(&db, foo.python_file(&db)).load(&db);
        let model = SemanticModel::new(&db, foo);
        let mut named = Named::default();
        named.visit_body(ast.suite());
        let [printed, in_arrow] = named.0[..] else {
            panic!("two reads of `Annotated`, found {}", named.0.len());
        };
        let inferred = printed
            .inferred_type(&model)
            .expect("the checker infers a call argument");
        assert!(
            matches!(inferred, crate::types::Type::Union(_)),
            "{}",
            inferred.display(&db, &model.program_environment())
        );
        assert_eq!(in_arrow.inferred_type(&model), None);
        assert_eq!(model.type_of_name_load(in_arrow), Some(inferred));
        Ok(())
    }

    #[test]
    fn reaching_definitions_follow_statement_order() {
        let source = "
            value = 0
            def function(condition):
                value
                if condition:
                    value = 1
                value
                value = 2
                value
            ";

        assert_snapshot!(render_reaching_definitions(source, "value", "/src/test.py", None), @"
        1 | value = 0
        2 | def function(condition):
        3 |     value
          |     ^^^^^ -> <none>
        4 |     if condition:
        5 |         value = 1
        6 |     value
          |     ^^^^^ -> value = 1 (line 5)
        7 |     value = 2
        8 |     value
          |     ^^^^^ -> value = 2 (line 7)
        ");
    }

    #[test]
    fn reaching_definitions_distinguish_reads_from_deletion_targets() {
        let source = "
            value = 1
            value += 1
            del value
            ";

        assert_snapshot!(render_name_resolutions(source, "/src/test.py", None, |name| name.id == "value"), @"
        1 | value = 1
          | ^^^^^ -> <no resolution>
        2 | value += 1
          | ^^^^^ -> value = 1 (line 1)
        3 | del value
          |     ^^^^^ -> <no resolution>
        ");
    }

    #[test]
    fn reaching_definitions_distinguish_eager_and_deferred_uses() {
        let source = "
            from __future__ import annotations
            from typing import Annotated

            def tagged(tag):
                return lambda function: function

            label = 'first'

            @tagged(label)
            def function(argument: Annotated[str, label] = label):
                return [label for label in (label,)]
            label = 'second'
            ";

        assert_snapshot!(render_reaching_definitions(source, "label", "/src/test.py", None), @"
         1 | from __future__ import annotations
         2 | from typing import Annotated
         3 |
         4 | def tagged(tag):
         5 |     return lambda function: function
         6 |
         7 | label = 'first'
         8 |
         9 | @tagged(label)
           |         ^^^^^ -> label = 'first' (line 7)
        10 | def function(argument: Annotated[str, label] = label):
           |                                       ^^^^^ -> label = 'first' (line 7), label = 'second' (line 12)
           |                                                ^^^^^ -> label = 'first' (line 7)
        11 |     return [label for label in (label,)]
           |             ^^^^^ -> label (line 11)
           |                                 ^^^^^ -> label = 'first' (line 7), label = 'second' (line 12)
        12 | label = 'second'
        ");
    }

    #[test]
    fn reaching_definitions_preserve_deferred_uses_in_function_decorators() {
        let source = "
            def register(cls): ...

            @register(list[Item])
            def handle_items(items): ...

            class Item: ...
            ";

        assert_snapshot!(render_reaching_definitions(source, "Item", "/src/test.pyi", None), @"
        1 | def register(cls): ...
        2 |
        3 | @register(list[Item])
          |                ^^^^ -> class Item: ... (line 6)
        4 | def handle_items(items): ...
        5 |
        6 | class Item: ...
        ");
    }

    #[test]
    fn reaching_definitions_follow_type_dependent_deferredness() {
        let source = "
            from builtins import list as Marker

            Marker[Later]

            class Later: ...
            ";

        assert_snapshot!(render_reaching_definitions(source, "Later", "/src/test.pyi", None), @"
        1 | from builtins import list as Marker
        2 |
        3 | Marker[Later]
          |        ^^^^^ -> class Later: ... (line 5)
        4 |
        5 | class Later: ...
        ");

        let source = "
            Marker: dict[object, object]

            Marker[Later]

            class Later: ...
            ";

        assert_snapshot!(render_reaching_definitions(source, "Later", "/src/test.pyi", None), @"
        1 | Marker: dict[object, object]
        2 |
        3 | Marker[Later]
          |        ^^^^^ -> <none>
        4 |
        5 | class Later: ...
        ");
    }

    #[test]
    fn string_annotations_resolve_forward_references() {
        let source = "
            item: \"Value\"
            class Value: ...
            ";

        assert_snapshot!(render_reaching_definitions(source, "Value", "/src/test.py", None), @r#"
        1 | item: "Value"
          |        ^^^^^ -> class Value: ... (line 2)
        2 | class Value: ...
        "#);
    }

    #[test]
    fn reaching_definitions_skip_unsupported_scopes_in_string_annotations() {
        // Lambdas and comprehensions inside string annotations have no indexed scopes. Resolving
        // names in their bodies against the enclosing scope could return unrelated bindings.
        let source = "
            from typing import Annotated

            tag = 'module'
            plain: \"Annotated[int, tag]\"
            function: \"Annotated[int, lambda tag=tag: tag]\"
            items: \"Annotated[int, [tag for tag in (tag,)]]\"
            ";

        assert_snapshot!(render_reaching_definitions(source, "tag", "/src/test.py", None), @r#"
        1 | from typing import Annotated
        2 |
        3 | tag = 'module'
        4 | plain: "Annotated[int, tag]"
          |                        ^^^ -> tag = 'module' (line 3)
        5 | function: "Annotated[int, lambda tag=tag: tag]"
          |                                      ^^^ -> tag = 'module' (line 3)
          |                                           ^^^ -> <no resolution>
        6 | items: "Annotated[int, [tag for tag in (tag,)]]"
          |                         ^^^ -> <no resolution>
          |                                         ^^^ -> tag = 'module' (line 3)
        "#);
    }

    #[test]
    fn class_scope_loads_resolve_local_and_enclosing_definitions() {
        let source = "
            value = 1
            class C:
                if condition:
                    value = 2
                result = value
                value = 3
                definite = value
            ";

        assert_snapshot!(render_reaching_definitions(source, "value", "/src/test.py", None), @"
        1 | value = 1
        2 | class C:
        3 |     if condition:
        4 |         value = 2
        5 |     result = value
          |              ^^^^^ -> value = 2 (line 4), value = 1 (line 1)
        6 |     value = 3
        7 |     definite = value
          |                ^^^^^ -> value = 3 (line 6)
        ");
    }

    #[test]
    fn scope_declarations_are_reported_when_crossed() {
        let source = "
            value = 1
            def with_global():
                global value
                return value
            value = 2

            def outer():
                value = 3
                def with_nonlocal():
                    nonlocal value
                    return value
                def without_nonlocal():
                    return value

            def eager_outer():
                value = 4
                def intermediate():
                    nonlocal value
                    value = 5
                    class Eager:
                        result = value
            ";

        let detail = Some(ResolutionDetail::CrossesScopeDeclaration);
        assert_snapshot!(render_reaching_definitions(source, "value", "/src/test.py", detail), @"
         1 | value = 1
         2 | def with_global():
         3 |     global value
         4 |     return value
           |            ^^^^^ -> value = 1 (line 1), value = 2 (line 5)
           | crosses_scope_declaration: true
         5 | value = 2
         6 |
         7 | def outer():
         8 |     value = 3
         9 |     def with_nonlocal():
        10 |         nonlocal value
        11 |         return value
           |                ^^^^^ -> value = 3 (line 8)
           | crosses_scope_declaration: true
        12 |     def without_nonlocal():
        13 |         return value
           |                ^^^^^ -> value = 3 (line 8)
           | crosses_scope_declaration: false
        14 |
        15 | def eager_outer():
        16 |     value = 4
        17 |     def intermediate():
        18 |         nonlocal value
        19 |         value = 5
        20 |         class Eager:
        21 |             result = value
           |                      ^^^^^ -> value = 5 (line 19)
           | crosses_scope_declaration: true
        ");
    }

    #[test]
    fn annotation_only_values_prevent_identifying_all_bindings() {
        let source = "
            widget: int

            def read():
                return widget
            ";

        let detail = Some(ResolutionDetail::IdentifiesAllBindings);
        assert_snapshot!(render_reaching_definitions(source, "widget", "/src/test.py", detail), @"
        1 | widget: int
        2 |
        3 | def read():
        4 |     return widget
          |            ^^^^^^ -> <none>
          | identifies_all_bindings: false
        ");
    }

    #[test]
    fn unreachable_reads_identify_all_bindings() {
        let source = "
            def unreachable():
                widget = 1
                return
                widget
            ";

        let detail = Some(ResolutionDetail::IdentifiesAllBindings);
        assert_snapshot!(render_reaching_definitions(source, "widget", "/src/test.py", detail), @"
        1 | def unreachable():
        2 |     widget = 1
        3 |     return
        4 |     widget
          |     ^^^^^^ -> <none>
          | identifies_all_bindings: true
        ");
    }

    #[test]
    fn comprehension_forwarding_preserves_written_scope_declarations() {
        let source = "
            [seen for item in [1] if (seen := item)]

            def local():
                return [seen for item in [1] if (seen := item)]

            def explicit_global():
                global seen
                return [seen for item in [1] if (seen := item)]
            ";

        let detail = Some(ResolutionDetail::CrossesScopeDeclaration);
        assert_snapshot!(render_reaching_definitions(source, "seen", "/src/test.py", detail), @"
        1 | [seen for item in [1] if (seen := item)]
          |  ^^^^ -> seen := item (line 1)
          | crosses_scope_declaration: false
        2 |
        3 | def local():
        4 |     return [seen for item in [1] if (seen := item)]
          |             ^^^^ -> seen := item (line 4)
          | crosses_scope_declaration: false
        5 |
        6 | def explicit_global():
        7 |     global seen
        8 |     return [seen for item in [1] if (seen := item)]
          |             ^^^^ -> seen := item (line 8)
          | crosses_scope_declaration: true
        ");
    }

    #[test]
    fn builtin_fallbacks_prevent_identifying_all_bindings() {
        let source = "
            len
            if condition:
                len = 1
            len
            len = 2
            len
            ";

        let detail = Some(ResolutionDetail::IdentifiesAllBindings);
        assert_snapshot!(render_reaching_definitions(source, "len", "/src/test.py", detail), @"
        1 | len
          | ^^^ -> <none>
          | identifies_all_bindings: false
        2 | if condition:
        3 |     len = 1
        4 | len
          | ^^^ -> len = 1 (line 3)
          | identifies_all_bindings: false
        5 | len = 2
        6 | len
          | ^^^ -> len = 2 (line 5)
          | identifies_all_bindings: true
        ");
    }

    #[test]
    fn reaching_definitions_expand_loop_headers() {
        let source = "
            value = 1
            while outer():
                value
                while inner():
                    value = 2
            ";

        let detail = Some(ResolutionDetail::IdentifiesAllBindings);
        assert_snapshot!(render_reaching_definitions(source, "value", "/src/test.py", detail), @"
        1 | value = 1
        2 | while outer():
        3 |     value
          |     ^^^^^ -> value = 1 (line 1), value = 2 (line 5)
          | identifies_all_bindings: true
        4 |     while inner():
        5 |         value = 2
        ");
    }

    #[test]
    fn loop_deletions_preserve_builtin_fallbacks() {
        let source = "
            len = 1
            while condition:
                len
                len = 2
                if condition:
                    del len
            ";

        let detail = Some(ResolutionDetail::IdentifiesAllBindings);
        assert_snapshot!(render_reaching_definitions(source, "len", "/src/test.py", detail), @"
        1 | len = 1
        2 | while condition:
        3 |     len
          |     ^^^ -> len = 1 (line 1), len = 2 (line 4)
          | identifies_all_bindings: false
        4 |     len = 2
        5 |     if condition:
        6 |         del len
        ");
    }

    #[derive(Clone, Copy)]
    enum ResolutionDetail {
        CrossesScopeDeclaration,
        IdentifiesAllBindings,
    }

    /// Annotates reads of `name`, including those in parsed string annotations.
    #[track_caller]
    fn render_reaching_definitions(
        source: &str,
        name: &str,
        path: &str,
        detail: Option<ResolutionDetail>,
    ) -> String {
        render_name_resolutions(source, path, detail, |node| {
            node.id == name && node.ctx.is_load()
        })
    }

    /// Annotates matching names, including those in parsed string annotations.
    #[track_caller]
    fn render_name_resolutions(
        source: &str,
        path: &str,
        detail: Option<ResolutionDetail>,
        include_name: impl Fn(&ast::ExprName) -> bool,
    ) -> String {
        let source = dedent(source);
        let source = source.trim();
        let db = TestDbBuilder::new()
            .with_file(path, source)
            .build()
            .expect("valid semantic model test database");
        let file = system_path_to_file(&db, path).expect("test file exists");
        let file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let module = parsed_module(&db, file.python_file(&db)).load(&db);
        let mut names = NameResolutions {
            model: SemanticModel::new(&db, file),
            include_name: &include_name,
            resolutions: Vec::new(),
        };
        names.visit_body(module.suite());
        names.resolutions.sort_by_key(|(range, _)| range.start());
        let line_index = LineIndex::from_source_text(source);

        // Formatting into a String cannot fail.
        let mut output = String::new();
        for (line_number, line) in source.lines().enumerate() {
            let space = if line.is_empty() { "" } else { " " };
            let _ = writeln!(output, "{:>2} |{space}{line}", line_number + 1);
            for (range, resolution) in &names.resolutions {
                if line_index.line_index(range.start()).get() != line_number + 1 {
                    continue;
                }

                let start = line_index.line_column(range.start(), source).column;
                let end = line_index.line_column(range.end(), source).column;
                let indent = " ".repeat(start.to_zero_indexed());
                let marker = "^".repeat(end.get() - start.get());
                let _ = write!(output, "   | {indent}{marker} -> ");
                let Some(resolution) = resolution else {
                    output.push_str("<no resolution>\n");
                    continue;
                };

                if resolution.definitions().is_empty() {
                    output.push_str("<none>");
                }
                for (index, definition) in resolution.definitions().iter().enumerate() {
                    if index > 0 {
                        output.push_str(", ");
                    }
                    let definition = definition.full_range(&db, &module).range();
                    // Keep multiline definitions on one line.
                    let first_line = source[definition].lines().next().unwrap_or_default();
                    let _ = write!(
                        output,
                        "{} (line {})",
                        first_line,
                        line_index.line_index(definition.start())
                    );
                }
                output.push('\n');
                if let Some(detail) = detail {
                    let (label, value) = match detail {
                        ResolutionDetail::CrossesScopeDeclaration => (
                            "crosses_scope_declaration",
                            resolution.crosses_scope_declaration(),
                        ),
                        ResolutionDetail::IdentifiesAllBindings => (
                            "identifies_all_bindings",
                            resolution.identifies_all_bindings(),
                        ),
                    };
                    let _ = writeln!(output, "   | {label}: {value}");
                }
            }
        }

        output
    }

    struct NameResolutions<'db, 'filter> {
        model: SemanticModel<'db>,
        include_name: &'filter dyn Fn(&ast::ExprName) -> bool,
        resolutions: Vec<(TextRange, Option<DefinitionResolution<'db>>)>,
    }

    impl<'ast> Visitor<'ast> for NameResolutions<'_, '_> {
        fn visit_expr(&mut self, expression: &'ast ast::Expr) {
            if let ast::Expr::Name(name) = expression
                && (self.include_name)(name)
            {
                self.resolutions
                    .push((name.range(), self.model.reaching_definitions(name)));
            } else if let ast::Expr::StringLiteral(string) = expression
                && let Some((parsed, model)) = self.model.enter_string_annotation(string)
            {
                let mut nested = NameResolutions {
                    model,
                    include_name: self.include_name,
                    resolutions: Vec::new(),
                };
                nested.visit_expr(parsed.expr());
                self.resolutions.extend(nested.resolutions);
            }
            walk_expr(self, expression);
        }
    }
}
