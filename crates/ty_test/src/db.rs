use crate::config::{Analysis, Experimental, Lowering, Rules, ScriptMetadata};
use camino::{Utf8Component, Utf8PathBuf};
use ruff_db::Db as SourceDb;
use ruff_db::diagnostic::{Diagnostic, LintName, Severity};
use ruff_db::files::{File, FilePath, Files, system_path_to_file};
use ruff_db::source::source_text;
use ruff_db::system::{
    DbWithWritableSystem, InMemorySystem, OsSystem, System, SystemPath, SystemPathBuf, WhichResult,
    WritableSystem,
};
use ruff_db::vendored::VendoredFileSystem;
use ruff_notebook::{Notebook, NotebookError};
use salsa::Setter as _;
use std::borrow::Cow;
use std::sync::{Arc, LazyLock};
use tempfile::TempDir;
use ty_module_resolver::ModuleGlobSetBuilder;
use ty_python_core::program::ProgramSettings;
use ty_python_core::{Db as _, ProgramFile, TestProgramDb};
use ty_python_semantic::dependencies::DependencyManifest;
use ty_python_semantic::dependency::DependencyMetadata;
use ty_python_semantic::lint::{LintRegistry, LintRegistryBuilder, LintStatus, RuleSelection};
use ty_python_semantic::{
    AnalysisSettings, Db as SemanticDb, ExperimentalSettings, PythonVersionWithSource,
    SoundTypesImplications, TypeCheckingPreset, check_file_unwrap, declare_lint, django_settings,
    register_lints,
};

/// where a test's files are written unless it gives an absolute path
pub(crate) const PROJECT_ROOT: &str = "/src";

#[salsa::db]
#[derive(Clone)]
pub(crate) struct Db {
    storage: salsa::Storage<Self>,
    files: Arc<Files>,
    system: MdtestSystem,
    vendored: VendoredFileSystem,
    settings: Option<Settings>,
}

impl Db {
    pub(crate) fn setup() -> Self {
        let vendored = ty_vendored::file_system().clone();
        let program_settings = ProgramSettings::empty(&vendored);
        let mut db = Self {
            system: MdtestSystem::in_memory(),
            storage: salsa::Storage::new(Some(Box::new({
                move |event| {
                    tracing::trace!("event: {:?}", event);
                }
            }))),
            vendored,
            files: Arc::default(),
            settings: None,
        };

        db.settings = Some(Settings::new(&db, program_settings));
        db
    }

    fn settings(&self) -> Settings {
        self.settings.unwrap()
    }

    /// Records the files the test defines, which is what the settings module a
    /// django test names is looked for among.
    ///
    /// A Salsa input, because the tests of one markdown file share a database:
    /// a type inferred from the settings module of one test must not be handed
    /// to the next, whose files are different.
    pub(crate) fn set_project_files(&mut self, files: Vec<File>) {
        let settings = self.settings();
        if settings.project_files(self) != &files {
            settings.set_project_files(self).to(files);
        }
    }

    pub(crate) fn update_program(&mut self, settings: ProgramSettings) {
        let db_settings = self.settings();
        if db_settings.program(self) != &settings {
            settings.search_paths.try_register_static_roots(self);
            db_settings.set_program(self).to(settings);
        }
    }

    pub(crate) fn set_verbosity(&mut self, verbose: bool) {
        self.settings().set_verbose(self).to(verbose);
    }

    pub(crate) fn update_analysis_options(
        &mut self,
        preset: TypeCheckingPreset,
        options: Option<&Analysis>,
        lowering: Option<&Lowering>,
    ) {
        let analysis = AnalysisSettings {
            compatibility: lowering
                .and_then(|lowering| lowering.compatibility)
                .unwrap_or(false),
            ..mdtest_analysis_settings(preset, options)
        };

        let settings = self.settings();
        if settings.analysis(self) != &analysis {
            settings.set_analysis(self).to(analysis);
        }
    }

    pub(crate) fn update_experimental_options(&mut self, options: Option<&Experimental>) {
        let experimental = ExperimentalSettings {
            module_api: options
                .and_then(|options| options.module_api)
                .unwrap_or_default(),
            build_stamps: options
                .and_then(|options| options.build_stamps)
                .unwrap_or_default(),
        };

        let settings = self.settings();
        if settings.experimental(self) != &experimental {
            settings.set_experimental(self).to(experimental);
        }
    }

    pub(crate) fn update_dependency_manifest(&mut self, manifest: Option<DependencyManifest>) {
        let settings = self.settings();
        if settings.dependency_manifest(self) != &manifest {
            settings.set_dependency_manifest(self).to(manifest);
        }
    }

    pub(crate) fn update_dependency_metadata(&mut self, metadata: Option<&DependencyMetadata>) {
        let settings = self.settings();
        if settings.dependency_metadata(self).as_ref() != metadata {
            settings.set_dependency_metadata(self).to(metadata.cloned());
        }
    }

    pub(crate) fn update_mdtest_rule_selection(
        &mut self,
        preset: TypeCheckingPreset,
        rules: Option<&Rules>,
        required_rule: Option<&str>,
    ) {
        let rule_selection = mdtest_rule_selection(preset, rules, required_rule);

        let settings = self.settings();
        if settings.rule_selection(self) != &rule_selection {
            settings
                .set_rule_selection(self)
                .to(MdtestRuleSelection(rule_selection));
        }
    }

    pub(crate) fn use_os_system_with_temp_dir(&mut self, cwd: SystemPathBuf, temp_dir: TempDir) {
        self.system.with_os(cwd, temp_dir);
        Files::sync_all(self);
    }

    pub(crate) fn use_in_memory_system(&mut self) {
        self.system.with_in_memory();
        Files::sync_all(self);
    }

    pub(crate) fn create_directory_all(&self, path: &SystemPath) -> ruff_db::system::Result<()> {
        self.system.create_directory_all(path)
    }
}

#[salsa::db]
impl SourceDb for Db {
    fn vendored(&self) -> &VendoredFileSystem {
        &self.vendored
    }

    fn system(&self) -> &dyn System {
        &self.system
    }

    fn files(&self) -> &Files {
        &self.files
    }
}

#[salsa::db]
impl ty_module_resolver::Db for Db {}

#[salsa::db]
impl ty_python_core::Db for Db {
    /// the files of the project, as `by check` checks a project: not the environment a test
    /// installs or the search paths it writes outside the project root
    ///
    /// a checked file is inferred along with its checks, which infer far more than its types
    /// need, so checking a dependency's source made a test of it cost many times what
    /// `by check` takes for the same code
    fn should_check_file(&self, file: File) -> bool {
        match file.path(self) {
            FilePath::System(path) => path.starts_with(PROJECT_ROOT),
            FilePath::SystemVirtual(_) => true,
            FilePath::Vendored(_) => false,
        }
    }

    fn project_root(&self) -> Option<&SystemPath> {
        Some(SystemPath::new(PROJECT_ROOT))
    }

    /// as the `project` table of a `pyproject.toml` the test writes at the project root names it
    fn project_distribution(&self) -> Option<String> {
        let file = system_path_to_file(self, "/src/pyproject.toml").ok()?;
        let text = source_text(self, file);
        toml::from_str::<toml::Table>(text.as_str())
            .ok()?
            .get("project")?
            .get("name")?
            .as_str()
            .map(str::to_owned)
    }

    /// as the `build-system` of a `pyproject.toml` the test writes at the project root names it
    fn packaged_as_wheel(&self) -> bool {
        let Ok(file) = system_path_to_file(self, "/src/pyproject.toml") else {
            return false;
        };
        let text = source_text(self, file);
        toml::from_str::<toml::Table>(text.as_str())
            .ok()
            .and_then(|table| {
                table
                    .get("build-system")?
                    .get("build-backend")?
                    .as_str()
                    .map(|backend| backend == "basedpython.build")
            })
            .unwrap_or(false)
    }

    fn block_scoped_declarations(&self, file: File) -> bool {
        file_settings(self, file)
            .analysis(self)
            .block_scoped_declarations
    }

    fn python_exception_tracking(&self, file: File) -> bool {
        file_settings(self, file)
            .analysis(self)
            .python_exception_tracking
    }
}

#[salsa::db]
impl SemanticDb for Db {
    fn check_file(&self, file: File) -> Vec<Diagnostic> {
        if !self.should_check_file(file) {
            return Vec::new();
        }

        check_file_unwrap(self, self.program_file(file))
    }

    fn program_file(&self, file: File) -> ProgramFile<'_> {
        self.program().program_file(self, file)
    }

    fn python_version_with_source(&self, _file: File) -> &PythonVersionWithSource {
        &self.settings().program(self).python_version
    }

    fn rule_selection(&self, file: File) -> &RuleSelection {
        file_settings(self, file).rules(self)
    }

    fn lint_registry(&self) -> &LintRegistry {
        mdtest_lint_registry()
    }

    fn verbose(&self) -> bool {
        self.settings().verbose(self)
    }

    fn is_open_file(&self, _file: File) -> bool {
        false
    }

    fn django_settings_file(&self) -> Option<File> {
        let namings = django_settings::settings_namings(
            self,
            self.settings().project_files(self).iter().copied(),
        );
        django_settings::settings_file(self, &namings)
    }

    fn analysis_settings(&self, file: File) -> &AnalysisSettings {
        file_settings(self, file).analysis(self)
    }

    fn experimental_settings(&self) -> &ExperimentalSettings {
        self.settings().experimental(self)
    }

    fn project_files(&self) -> Option<&[File]> {
        Some(self.settings().project_files(self))
    }

    fn dependency_manifest(&self, _file: File) -> Option<&DependencyManifest> {
        self.settings().dependency_manifest(self).as_ref()
    }

    fn dependency_metadata(&self, file: File) -> Option<&DependencyMetadata> {
        match file_settings(self, file) {
            FileSettings::Global => self.settings().dependency_metadata(self).as_ref(),
            FileSettings::InheritProjectConfig => None,
            FileSettings::File(settings) => settings.dependency_metadata.as_ref(),
        }
    }

    fn dyn_clone(&self) -> Box<dyn SemanticDb> {
        Box::new(self.clone())
    }
}

#[salsa::db]
impl TestProgramDb for Db {
    fn program_settings(&self) -> &ProgramSettings {
        self.settings().program(self)
    }
}

#[salsa::db]
impl salsa::Database for Db {}

impl DbWithWritableSystem for Db {
    fn writable_system(&self) -> ruff_db::system::Result<&dyn WritableSystem> {
        Ok(&self.system)
    }
}

#[salsa::tracked(returns(ref))]
fn file_settings(db: &dyn SemanticDb, file: File) -> FileSettings {
    let source = source_text(db, file);
    if source.is_notebook() {
        return FileSettings::Global;
    }
    let Some(metadata) = ScriptMetadata::from_source(&source) else {
        return FileSettings::Global;
    };
    let Some(options) = metadata.into_options() else {
        return FileSettings::InheritProjectConfig;
    };

    let preset = options.type_checking_preset.unwrap_or_default();

    FileSettings::File(Box::new(InlineSettings {
        rules: MdtestRuleSelection(mdtest_rule_selection(preset, options.rules.as_ref(), None)),
        analysis: mdtest_analysis_settings(preset, options.analysis.as_ref()),
        dependency_metadata: options.dependency_metadata.map(|fixture| fixture.metadata),
    }))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FileSettings {
    Global,
    /// A script without `[tool.ty]` inherits settings but has its own dependency metadata.
    InheritProjectConfig,
    // boxed because the settings dwarf the other variant, and most files use it
    File(Box<InlineSettings>),
}

/// The settings a test's own inline configuration block sets.
#[derive(Clone, Debug, PartialEq, Eq)]
struct InlineSettings {
    rules: MdtestRuleSelection,
    analysis: AnalysisSettings,
    dependency_metadata: Option<DependencyMetadata>,
}

impl FileSettings {
    fn rules<'db>(&'db self, db: &'db Db) -> &'db RuleSelection {
        match self {
            Self::Global | Self::InheritProjectConfig => db.settings().rule_selection(db),
            Self::File(settings) => &settings.rules,
        }
    }

    fn analysis<'db>(&'db self, db: &'db Db) -> &'db AnalysisSettings {
        match self {
            Self::Global | Self::InheritProjectConfig => db.settings().analysis(db),
            Self::File(settings) => &settings.analysis,
        }
    }
}

#[salsa::input(debug)]
struct Settings {
    #[returns(ref)]
    program: ProgramSettings,
    #[default]
    #[returns(ref)]
    analysis: AnalysisSettings,
    #[default]
    #[returns(ref)]
    experimental: ExperimentalSettings,
    #[default]
    #[returns(ref)]
    dependency_metadata: Option<DependencyMetadata>,
    #[default]
    #[returns(deref)]
    rule_selection: MdtestRuleSelection,
    #[default]
    #[returns(copy)]
    verbose: bool,
    #[default]
    #[returns(ref)]
    project_files: Vec<File>,
    /// What the test says the project declares it depends on, standing in for a
    /// `pyproject.toml` mdtest has no way to hand to the type checker.
    #[default]
    #[returns(ref)]
    dependency_manifest: Option<DependencyManifest>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MdtestRuleSelection(RuleSelection);

impl Default for MdtestRuleSelection {
    fn default() -> Self {
        Self(mdtest_rule_selection(
            TypeCheckingPreset::default(),
            None,
            None,
        ))
    }
}

impl std::ops::Deref for MdtestRuleSelection {
    type Target = RuleSelection;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// The settings an mdtest starts from, before its own `[analysis]` table.
///
/// `sound-types` is on under the default preset, but mdtest leaves it off. It changes the answer
/// in a large number of files inherited from ty whose subject is something else entirely, and
/// carrying those edits would conflict on every upstream sync. It has its own mdtest that turns it
/// on, and the shipped default is covered end to end by the CLI tests.
///
/// `checked-operator-operands` is left off for the same reason: the files inherited from ty write
/// operator dunders that use their operand without testing it, to exercise everything else.
///
/// So is `float-literal-types`: the files inherited from ty reveal a float as `float`.
///
/// So is `precise-raising-literal-operations`: the files inherited from ty reveal `1 / 0` as
/// `float`.
///
/// So is `strict-generic-narrowing`: the files inherited from ty spell its answers out
/// with an explicit `[analysis]` table wherever they test it, and assume the gradual answer
/// everywhere else.
///
/// So is `bivariant-unused-type-parameters`: the files inherited from ty write a generic whose
/// type parameter nothing mentions as a stand-in for any generic, and rely on the spec's
/// covariance for it.
///
/// So is `qualified-class-attribute-names`: the files inherited from ty name a `NewType`, a
/// `TypeVar` and the rest in a class body by the variable alone.
fn mdtest_defaults(preset: TypeCheckingPreset) -> AnalysisSettings {
    AnalysisSettings {
        sound_types: false,
        checked_operator_operands: false,
        float_literal_types: false,
        precise_raising_literal_operations: false,
        strict_generic_narrowing: false,
        bivariant_unused_type_parameters: false,
        qualified_class_attribute_names: false,
        // upstream's python tests are about something else, and tracking would move what
        // they see after every `with` statement. a test asks for it in its own section
        python_exception_tracking: false,
        // the same goes for an exit method returning `bool | None`
        truthy_exit_suppression: false,
        ..AnalysisSettings::from_preset(preset)
    }
}

fn mdtest_analysis_settings(
    preset: TypeCheckingPreset,
    options: Option<&Analysis>,
) -> AnalysisSettings {
    let Some(options) = options else {
        return mdtest_defaults(preset);
    };

    let AnalysisSettings {
        return_type_inference: return_type_inference_default,
        strict_generic_narrowing: strict_generic_narrowing_default,
        narrow_unstable: narrow_unstable_default,
        strict_equality_semantics: strict_equality_semantics_default,
        respect_type_ignore_comments: respect_type_ignore_comments_default,
        allowed_unresolved_imports: allowed_unresolved_imports_default,
        replace_imports_with_any: replace_imports_with_any_default,
        block_scoped_declarations: block_scoped_declarations_default,
        strict_float: strict_float_default,
        disable_fluid_specializations: disable_fluid_specializations_default,
        sound_types: sound_types_default,
        explicit_gradual: explicit_gradual_default,
        infer_unannotated_signatures: infer_unannotated_signatures_default,
        bivariant_private_attributes: bivariant_private_attributes_default,
        bivariant_unused_type_parameters: bivariant_unused_type_parameters_default,
        precise_unsolved_typevars: precise_unsolved_typevars_default,
        checked_operator_operands: checked_operator_operands_default,
        float_literal_types: float_literal_types_default,
        precise_raising_literal_operations: precise_raising_literal_operations_default,
        qualified_class_attribute_names: qualified_class_attribute_names_default,
        lexical_return_callable_typevars: lexical_return_callable_typevars_default,
        lexical_return_callable_typevars_in_typeshed:
            lexical_return_callable_typevars_in_typeshed_default,
        python_exception_tracking: python_exception_tracking_default,
        truthy_exit_suppression: truthy_exit_suppression_default,
        overlapping_condition_exempt_types: overlapping_condition_exempt_types_default,
        overlapping_condition_assume_truthy_instances:
            overlapping_condition_assume_truthy_instances_default,
        implicit_object_repr_exempt_types: implicit_object_repr_exempt_types_default,
        implicit_object_repr_report_types: implicit_object_repr_report_types_default,
        ignorable_return_value: ignorable_return_value_default,
        must_use_return_value: must_use_return_value_default,
        dependency_groups: dependency_groups_default,
        shipped_modules: shipped_modules_default,
        exported_dependencies: exported_dependencies_default,
        compatibility: compatibility_default,
    } = mdtest_defaults(preset);

    let SoundTypesImplications {
        return_type_inference,
        infer_unannotated_signatures,
    } = SoundTypesImplications::resolve(
        options.sound_types,
        options.return_type_inference,
        options.infer_unannotated_signatures,
    );

    let allowed_unresolved_imports =
        if let Some(allowed_unresolved_imports) = options.allowed_unresolved_imports.as_deref() {
            let mut builder = ModuleGlobSetBuilder::new();
            for pattern in allowed_unresolved_imports {
                builder
                    .add(pattern)
                    .expect("Invalid `allowed-unresolved-imports` pattern `{pattern}`");
            }
            builder.build().unwrap()
        } else {
            allowed_unresolved_imports_default
        };

    let replace_imports_with_any =
        if let Some(replace_imports_with_any) = options.replace_imports_with_any.as_deref() {
            let mut builder = ModuleGlobSetBuilder::new();
            for pattern in replace_imports_with_any {
                builder
                    .add(pattern)
                    .expect("Invalid `replace-imports-with-any` pattern `{pattern}`");
            }
            builder.build().unwrap()
        } else {
            replace_imports_with_any_default
        };

    AnalysisSettings {
        return_type_inference: return_type_inference.unwrap_or(return_type_inference_default),
        strict_generic_narrowing: options
            .strict_generic_narrowing
            .unwrap_or(strict_generic_narrowing_default),
        narrow_unstable: options.narrow_unstable.unwrap_or(narrow_unstable_default),
        strict_equality_semantics: options
            .strict_equality_semantics
            .unwrap_or(strict_equality_semantics_default),
        respect_type_ignore_comments: options
            .respect_type_ignore_comments
            .unwrap_or(respect_type_ignore_comments_default),
        allowed_unresolved_imports,
        replace_imports_with_any,
        block_scoped_declarations: options
            .block_scoped_declarations
            .unwrap_or(block_scoped_declarations_default),
        strict_float: options.strict_float.unwrap_or(strict_float_default),
        disable_fluid_specializations: options
            .disable_fluid_specializations
            .unwrap_or(disable_fluid_specializations_default),
        sound_types: options.sound_types.unwrap_or(sound_types_default),
        explicit_gradual: options.explicit_gradual.unwrap_or(explicit_gradual_default),
        infer_unannotated_signatures: infer_unannotated_signatures
            .unwrap_or(infer_unannotated_signatures_default),
        bivariant_private_attributes: options
            .bivariant_private_attributes
            .unwrap_or(bivariant_private_attributes_default),
        bivariant_unused_type_parameters: options
            .bivariant_unused_type_parameters
            .unwrap_or(bivariant_unused_type_parameters_default),
        precise_unsolved_typevars: options
            .precise_unsolved_typevars
            .unwrap_or(precise_unsolved_typevars_default),
        checked_operator_operands: options
            .checked_operator_operands
            .unwrap_or(checked_operator_operands_default),
        float_literal_types: options
            .float_literal_types
            .unwrap_or(float_literal_types_default),
        precise_raising_literal_operations: options
            .precise_raising_literal_operations
            .unwrap_or(precise_raising_literal_operations_default),
        qualified_class_attribute_names: options
            .qualified_class_attribute_names
            .unwrap_or(qualified_class_attribute_names_default),
        lexical_return_callable_typevars: options
            .lexical_return_callable_typevars
            .unwrap_or(lexical_return_callable_typevars_default),
        lexical_return_callable_typevars_in_typeshed: options
            .lexical_return_callable_typevars_in_typeshed
            .unwrap_or(lexical_return_callable_typevars_in_typeshed_default),
        python_exception_tracking: options
            .python_exception_tracking
            .unwrap_or(python_exception_tracking_default),
        truthy_exit_suppression: options
            .truthy_exit_suppression
            .unwrap_or(truthy_exit_suppression_default),
        overlapping_condition_exempt_types: options
            .overlapping_condition_exempt_types
            .as_deref()
            .map(|types| types.iter().map(|name| Box::from(&**name)).collect())
            .unwrap_or(overlapping_condition_exempt_types_default),
        overlapping_condition_assume_truthy_instances: options
            .overlapping_condition_assume_truthy_instances
            .unwrap_or(overlapping_condition_assume_truthy_instances_default),
        implicit_object_repr_exempt_types: options
            .implicit_object_repr_exempt_types
            .as_deref()
            .map(|types| types.iter().map(|name| Box::from(&**name)).collect())
            .unwrap_or(implicit_object_repr_exempt_types_default),
        implicit_object_repr_report_types: options
            .implicit_object_repr_report_types
            .as_deref()
            .map(|types| types.iter().map(|name| Box::from(&**name)).collect())
            .unwrap_or(implicit_object_repr_report_types_default),
        ignorable_return_value: options
            .ignorable_return_value
            .as_deref()
            .map(|names| names.iter().map(|name| Box::from(&**name)).collect())
            .unwrap_or(ignorable_return_value_default),
        must_use_return_value: options
            .must_use_return_value
            .as_deref()
            .map(|names| names.iter().map(|name| Box::from(&**name)).collect())
            .unwrap_or(must_use_return_value_default),
        dependency_groups: options
            .dependency_groups
            .as_deref()
            .map(|groups| groups.iter().map(|name| Box::from(&**name)).collect())
            .or(dependency_groups_default),
        shipped_modules: options
            .shipped_modules
            .as_deref()
            .map(|modules| {
                modules
                    .iter()
                    .map(|name| Box::from(&**name))
                    .collect::<Box<[Box<str>]>>()
            })
            .or(shipped_modules_default),
        // nothing about checking a project reads what it exports: it is a
        // statement to the projects that depend on it, and they read it from the
        // `by.typed` the build wrote
        exported_dependencies: exported_dependencies_default,
        compatibility: compatibility_default,
    }
}

/// Includes a no-op rule for testing renamed rules in suppression comments.
fn mdtest_lint_registry() -> &'static LintRegistry {
    declare_lint! {
        /// A rule that never emits a diagnostic.
        static NEW_RULE_NAME = {
            summary: "example of a renamed rule",
            status: LintStatus::stable("0.0.0"),
        }
    }

    static REGISTRY: LazyLock<LintRegistry> = LazyLock::new(|| {
        let mut registry = LintRegistryBuilder::default();
        register_lints(&mut registry);
        registry.register_lint(&NEW_RULE_NAME);
        registry.register_alias(LintName::of("old-rule-name"), &NEW_RULE_NAME);
        registry.build()
    });
    &REGISTRY
}

fn mdtest_rule_selection(
    preset: TypeCheckingPreset,
    rules: Option<&Rules>,
    required_rule: Option<&str>,
) -> RuleSelection {
    // In general (as shown by the initialization of `selection` below), we enable even rules that
    // are ignored by default in mdtests so that their behaviour is covered alongside the default
    // rules. There are a few small exceptions to this, however:
    static DISABLED_IN_MDTESTS: &[&str] = &[
        // `missing-override-decorator` is an exception: because it is extremely pedantic we have
        // chosen to keep it opt-in to minimize churn in unrelated tests.
        "missing-override-decorator",
        // `experimental-syntax` is also an exception: we make use of `&` and `~` for intersection and
        // negation types in our tests for better readability.
        "experimental-syntax",
        // The `unsound-*` rules and `redundant-condition-strict` are also exceptions because they
        // are very strict, would result in lots of additional diagnostics in mdtests, and are not
        // the default behaviour we'll show to our users.
        "unsound-assignment",
        "unsound-return",
        "unsound-yield",
        "redundant-condition-strict",
        // `implicit-declaration` is an exception for the same reason: it asks every
        // `.by` test to write `let` or `var` on assignments whose subject is
        // something else entirely.
        "implicit-declaration",
        // `unused-import` too: a `.by` test imports what its subject needs, and often
        // more than one block reads, so reporting every unused import would bury the
        // tests that are about something else. `basedpython_unused_import.md` turns it
        // back on for the tests that are about it.
        "unused-import",
        // `untyped-fixture-request` too: it asks every test pytest collects away from where it is
        // written to annotate its parameters, which the tests of how such a test is collected
        // leave unannotated. `pytest.md` turns it back on for the tests that are about it.
        "untyped-fixture-request",
        // This opt-in rule would report diagnostics on many unrelated match tests.
        "non-exhaustive-match",
    ];

    let registry = mdtest_lint_registry();
    let mut selection = RuleSelection::all(registry, preset, Severity::Info);

    for rule in DISABLED_IN_MDTESTS {
        let lint = registry
            .get(rule)
            .unwrap_or_else(|error| panic!("Unknown lint rule `{rule}`: {error}"));
        selection.disable(lint);
    }

    // `redundant-return-annotation` is a third exception: the corpus writes `-> None` out
    // thousands of times, and reporting all of them would bury every test that is about
    // something else.
    let redundant_return_annotation = registry
        .get("redundant-return-annotation")
        .expect("redundant-return-annotation is a known lint rule");
    selection.disable(redundant_return_annotation);

    // `unused-return-value` is the same case. a test that checks how a call binds writes the
    // call as a statement of its own and has no use for what it answers with — `Foo(1)` on a
    // line by itself is the *subject* of hundreds of tests here, and reporting the discarded
    // result in each of them would say nothing about what any of those tests are for.
    // `basedpython_unused_return_value.md` turns it back on for the tests that are about it
    let unused_return_value = registry
        .get("unused-return-value")
        .expect("unused-return-value is a known lint rule");
    selection.disable(unused_return_value);

    if let Some(rules) = rules {
        let set_lint_level =
            |selection: &mut RuleSelection, lint, level| match Severity::try_from(level) {
                Ok(severity) => {
                    selection.enable(lint, severity, ty_python_semantic::lint::LintSource::File);
                }
                Err(()) => selection.disable(lint),
            };

        // If "all" key is present, use it's value as the default for all rules.
        if let Some(level) = rules.get("all") {
            for lint in registry.lints() {
                set_lint_level(&mut selection, *lint, *level);
            }
        }

        // Apply overrides for specific (non-"all") rules.
        for (rule_name, level) in rules {
            if rule_name == "all" {
                continue;
            }

            let lint = registry
                .get(rule_name)
                .unwrap_or_else(|error| panic!("Unknown lint rule `{rule_name}`: {error}"));
            set_lint_level(&mut selection, lint, *level);
        }
    }

    if let Some(required_rule) = required_rule {
        let lint = registry
            .get(required_rule)
            .unwrap_or_else(|error| panic!("Unknown lint rule `{required_rule}`: {error}"));
        selection.enable(
            lint,
            Severity::Info,
            ty_python_semantic::lint::LintSource::File,
        );
    }

    selection
}

#[derive(Debug, Clone)]
pub(crate) struct MdtestSystem(Arc<MdtestSystemInner>);

#[derive(Debug)]
enum MdtestSystemInner {
    InMemory(InMemorySystem),
    Os {
        os_system: OsSystem,
        _temp_dir: TempDir,
    },
}

impl MdtestSystem {
    fn in_memory() -> Self {
        Self(Arc::new(MdtestSystemInner::InMemory(
            InMemorySystem::default(),
        )))
    }

    fn as_system(&self) -> &dyn WritableSystem {
        match &*self.0 {
            MdtestSystemInner::InMemory(system) => system,
            MdtestSystemInner::Os { os_system, .. } => os_system,
        }
    }

    fn with_os(&mut self, cwd: SystemPathBuf, temp_dir: TempDir) {
        self.0 = Arc::new(MdtestSystemInner::Os {
            os_system: OsSystem::new(cwd),
            _temp_dir: temp_dir,
        });
    }

    fn with_in_memory(&mut self) {
        if let MdtestSystemInner::InMemory(in_memory) = &*self.0 {
            in_memory.fs().remove_all();
        } else {
            self.0 = Arc::new(MdtestSystemInner::InMemory(InMemorySystem::default()));
        }
    }

    fn normalize_path<'a>(&self, path: &'a SystemPath) -> Cow<'a, SystemPath> {
        match &*self.0 {
            MdtestSystemInner::InMemory(_) => Cow::Borrowed(path),
            MdtestSystemInner::Os { os_system, .. } => {
                // Make all paths relative to the current directory
                // to avoid writing or reading from outside the temp directory.
                let without_root: Utf8PathBuf = path
                    .components()
                    .skip_while(|component| {
                        matches!(
                            component,
                            Utf8Component::RootDir | Utf8Component::Prefix(..)
                        )
                    })
                    .collect();
                Cow::Owned(os_system.current_directory().join(&without_root))
            }
        }
    }
}

impl System for MdtestSystem {
    fn path_metadata(
        &self,
        path: &SystemPath,
    ) -> ruff_db::system::Result<ruff_db::system::Metadata> {
        self.as_system().path_metadata(&self.normalize_path(path))
    }

    fn canonicalize_path(&self, path: &SystemPath) -> ruff_db::system::Result<SystemPathBuf> {
        let canonicalized = self
            .as_system()
            .canonicalize_path(&self.normalize_path(path))?;

        if let MdtestSystemInner::Os { os_system, .. } = &*self.0 {
            // Make the path relative to the current directory
            Ok(canonicalized
                .strip_prefix(os_system.current_directory())
                .unwrap()
                .to_owned())
        } else {
            Ok(canonicalized)
        }
    }

    fn is_same_file(
        &self,
        first: &SystemPath,
        second: &SystemPath,
    ) -> ruff_db::system::Result<bool> {
        self.as_system()
            .is_same_file(&self.normalize_path(first), &self.normalize_path(second))
    }

    fn read_to_string(&self, path: &SystemPath) -> ruff_db::system::Result<String> {
        self.as_system().read_to_string(&self.normalize_path(path))
    }

    fn read_to_notebook(&self, path: &SystemPath) -> Result<Notebook, NotebookError> {
        self.as_system()
            .read_to_notebook(&self.normalize_path(path))
    }

    fn read_virtual_path_to_string(
        &self,
        path: &ruff_db::system::SystemVirtualPath,
    ) -> ruff_db::system::Result<String> {
        self.as_system().read_virtual_path_to_string(path)
    }

    fn read_virtual_path_to_notebook(
        &self,
        path: &ruff_db::system::SystemVirtualPath,
    ) -> Result<Notebook, NotebookError> {
        self.as_system().read_virtual_path_to_notebook(path)
    }

    fn which(&self, name: &str) -> WhichResult {
        self.as_system().which(name)
    }

    fn current_directory(&self) -> &SystemPath {
        self.as_system().current_directory()
    }

    fn user_config_directory(&self) -> Option<SystemPathBuf> {
        self.as_system().user_config_directory()
    }

    fn cache_dir(&self) -> Option<SystemPathBuf> {
        self.as_system().cache_dir()
    }

    fn read_directory<'a>(
        &'a self,
        path: &SystemPath,
    ) -> ruff_db::system::Result<
        Box<dyn Iterator<Item = ruff_db::system::Result<ruff_db::system::DirectoryEntry>> + 'a>,
    > {
        self.as_system().read_directory(&self.normalize_path(path))
    }

    fn walk_directory(
        &self,
        path: &SystemPath,
    ) -> ruff_db::system::walk_directory::WalkDirectoryBuilder {
        self.as_system().walk_directory(&self.normalize_path(path))
    }

    fn as_writable(&self) -> Option<&dyn WritableSystem> {
        Some(self)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn dyn_clone(&self) -> Box<dyn System> {
        Box::new(self.clone())
    }
}

impl WritableSystem for MdtestSystem {
    fn create_new_file(&self, path: &SystemPath) -> ruff_db::system::Result<()> {
        self.as_system().create_new_file(&self.normalize_path(path))
    }

    fn write_file_bytes(&self, path: &SystemPath, content: &[u8]) -> ruff_db::system::Result<()> {
        self.as_system()
            .write_file_bytes(&self.normalize_path(path), content)
    }

    fn remove_file(&self, path: &SystemPath) -> ruff_db::system::Result<()> {
        self.as_system().remove_file(&self.normalize_path(path))
    }

    fn create_directory_all(&self, path: &SystemPath) -> ruff_db::system::Result<()> {
        self.as_system()
            .create_directory_all(&self.normalize_path(path))
    }

    fn dyn_clone(&self) -> Box<dyn WritableSystem> {
        Box::new(self.clone())
    }
}

#[cfg(test)]
mod tests {
    use ruff_db::files::system_path_to_file;
    use ruff_db::system::DbWithWritableSystem as _;
    use ty_python_core::Db as _;

    use super::Db;

    #[test]
    fn checks_only_the_files_of_the_project() -> anyhow::Result<()> {
        let mut db = Db::setup();
        db.write_file("/src/main.py", "import dependency")?;
        db.write_file("/.venv/lib/python3.13/site-packages/dependency.py", "")?;
        db.write_file("/typeshed/stdlib/os.pyi", "")?;

        let main = system_path_to_file(&db, "/src/main.py")?;
        let dependency =
            system_path_to_file(&db, "/.venv/lib/python3.13/site-packages/dependency.py")?;
        let typeshed = system_path_to_file(&db, "/typeshed/stdlib/os.pyi")?;

        assert!(db.should_check_file(main));
        assert!(!db.should_check_file(dependency));
        assert!(!db.should_check_file(typeshed));
        Ok(())
    }
}
