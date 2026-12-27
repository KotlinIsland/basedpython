use crate::metadata::configuration_file::CONFIG_FILE_NAMES;
use crate::metadata::options::Options;
use crate::metadata::python_version::SupportedPythonVersion;
use pep440_rs::{Version, VersionSpecifiers, release_specifiers_to_ranges};
use pep508_rs::{Requirement, VerbatimUrl};
use ruff_python_ast::PythonVersion;
use ruff_ranged_value::{RangedValue, ValueSource, ValueSourceGuard};
use rustc_hash::FxHashSet;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, Bound};
use std::fmt;
use std::ops::Deref;
use std::str::FromStr;
use strum::IntoEnumIterator;
use thiserror::Error;
use ty_module_resolver::DistributionName;
use ty_python_semantic::dependencies::{DependencyGroup, DependencyManifest, GroupName};

/// A `pyproject.toml` as specified in PEP 517.
#[derive(Deserialize, Serialize, Debug, Default, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct PyProject {
    /// PEP 518 build system: the backend that packages the project.
    pub build_system: Option<BuildSystem>,
    /// PEP 621-compliant project metadata.
    pub project: Option<Project>,
    /// Tool-specific metadata.
    pub tool: Option<Tool>,
    /// PEP 735 dependency groups.
    pub dependency_groups: Option<BTreeMap<String, Vec<DependencyGroupEntry>>>,
    /// A PEP 723 script's requirements.
    ///
    /// A `pyproject.toml` has no top-level `dependencies` key. This is only ever
    /// set when the file being read is a script's inline metadata block, which
    /// this type doubles as — see `metadata::script::script_metadata`.
    pub dependencies: Option<Vec<String>>,
    /// The tables of options that are not read because another takes precedence.
    #[serde(skip)]
    pub ignored_tables: Vec<OptionsTable>,
}

/// a table of a `pyproject.toml` the options are read from
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionsTable {
    Basedpython,
    Ty,
}

impl OptionsTable {
    /// every table, in precedence order: the first one a file has is read, and the others are
    /// ignored as a whole
    pub const PRECEDENCE: [Self; 2] = [Self::Basedpython, Self::Ty];

    /// its dotted name, `tool.basedpython`
    pub const fn name(self) -> &'static str {
        match self {
            Self::Basedpython => "tool.basedpython",
            Self::Ty => "tool.ty",
        }
    }

    /// its name below `tool`
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Basedpython => "basedpython",
            Self::Ty => "ty",
        }
    }
}

/// whose configuration is read: which tables of a `pyproject.toml`, and which files
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, get_size2::GetSize)]
#[cfg_attr(test, derive(Serialize))]
pub enum ConfigurationNames {
    /// basedpython's, or ty's where a project has none of basedpython's
    #[default]
    Basedpython,
    /// ty's alone, for a command that behaves as ty
    Ty,
}

impl ConfigurationNames {
    /// the tables read, in precedence order
    const fn tables(self) -> &'static [OptionsTable] {
        match self {
            Self::Basedpython => &OptionsTable::PRECEDENCE,
            Self::Ty => &[OptionsTable::Ty],
        }
    }

    /// the names of the configuration files read, in precedence order
    pub(crate) fn files(self) -> &'static [&'static str] {
        match self {
            Self::Basedpython => &CONFIG_FILE_NAMES,
            Self::Ty => &["ty.toml"],
        }
    }
}

/// `content` read as a `T`, a document with a `tool` table, without the tables of options that
/// `names` does not read. they are not looked at, so a mistake in one is no error
///
/// answers the tables left out because another takes precedence too
pub(crate) fn deserialize_with_options<T: DeserializeOwned>(
    content: &str,
    names: ConfigurationNames,
) -> Result<(T, Vec<OptionsTable>), toml::de::Error> {
    let mut root = toml::de::DeTable::parse(content)?;
    let mut ignored = Vec::new();
    if let Some(tool) = root.get_mut().get_mut("tool")
        && let toml::de::DeValue::Table(tool) = tool.get_mut()
    {
        let read = names
            .tables()
            .iter()
            .copied()
            .find(|table| tool.contains_key(table.key()));
        for table in OptionsTable::PRECEDENCE {
            if Some(table) != read
                && tool.remove(table.key()).is_some()
                && names.tables().contains(&table)
            {
                ignored.push(table);
            }
        }
    }
    let value = T::deserialize(toml::de::Deserializer::from(root)).map_err(|mut error| {
        // the deserializer has no access to the text its errors quote
        error.set_input(Some(content));
        error
    })?;
    Ok((value, ignored))
}

impl PyProject {
    /// The table of options that is read, and its options. `None` if the file has none.
    fn options_table(&self) -> Option<(OptionsTable, &Options)> {
        self.tool.as_ref()?.options()
    }

    /// The options configured in the table that is read.
    pub(crate) fn options(&self) -> Option<&Options> {
        self.options_table().map(|(_, options)| options)
    }

    /// Whether the file configures basedpython or ty at all.
    pub(crate) fn has_options(&self) -> bool {
        self.options_table().is_some()
    }

    /// The name of the table of options that is read, if there is one.
    pub(crate) fn options_table_name(&self) -> Option<&'static str> {
        self.options_table().map(|(table, _)| table.name())
    }

    /// The names of the tables of options that are not read because another is.
    pub(crate) fn ignored_tables(&self) -> impl Iterator<Item = &'static str> {
        self.ignored_tables.iter().map(|table| table.name())
    }

    /// What this file declares the project depends on, or `None` if it declares
    /// nothing at all.
    ///
    /// A file with neither a `[project]` table nor a `[dependency-groups]` table
    /// is not a manifest: it says nothing about dependencies, which is different
    /// from saying there are none.
    pub(crate) fn dependency_manifest(&self) -> Option<DependencyManifest> {
        let uv_dev = self
            .tool
            .as_ref()
            .and_then(|tool| tool.uv.as_ref())
            .and_then(|uv| uv.dev_dependencies.as_deref());

        if self.project.is_none()
            && self.dependency_groups.is_none()
            && self.dependencies.is_none()
            && uv_dev.is_none()
        {
            return None;
        }

        let mut groups = Vec::new();

        // a script's own requirements and `[project].dependencies` are the same
        // thing — what has to be installed for the code to run — so they are one
        // group, and only one of the two is ever present
        let runtime = self
            .project
            .as_ref()
            .and_then(|project| project.dependencies.as_deref())
            .or(self.dependencies.as_deref());

        if self.project.is_some() || runtime.is_some() {
            groups.push(DependencyGroup {
                name: GroupName::Project,
                requirements: distribution_names(runtime.unwrap_or(&[])),
            });
        }

        if let Some(project) = &self.project {
            for (extra, requirements) in project.optional_dependencies.iter().flatten() {
                groups.push(DependencyGroup {
                    name: GroupName::Extra(Box::from(&**extra)),
                    requirements: distribution_names(requirements),
                });
            }
        }

        if let Some(declared) = &self.dependency_groups {
            for name in declared.keys() {
                groups.push(DependencyGroup {
                    name: GroupName::Group(Box::from(&**name)),
                    requirements: resolve_group(declared, name),
                });
            }
        }

        if let Some(dev) = uv_dev {
            // uv merges `[tool.uv].dev-dependencies` into the `dev` group rather
            // than keeping a second group beside it
            let requirements = distribution_names(dev);
            match groups
                .iter_mut()
                .find(|group| group.name == GroupName::Group(Box::from("dev")))
            {
                Some(group) => {
                    let mut merged = group.requirements.to_vec();
                    merged.extend(requirements);
                    merged.sort_unstable();
                    merged.dedup();
                    group.requirements = merged.into_boxed_slice();
                }
                None => groups.push(DependencyGroup {
                    name: GroupName::Group(Box::from("dev")),
                    requirements,
                }),
            }
        }

        let project_name = self
            .project
            .as_ref()
            .and_then(|project| project.name.as_ref())
            .map(|name| DistributionName::new(name.as_str()));

        Some(DependencyManifest::new(project_name, groups))
    }
}

/// The distributions a list of PEP 508 requirement strings names.
///
/// An entry that does not parse is dropped rather than guessed at: a requirement
/// ty cannot read is one it knows nothing about, and inventing a name for it
/// would make an import look declared when it is not.
fn distribution_names(requirements: &[String]) -> Box<[DistributionName]> {
    let mut names: Vec<_> = requirements
        .iter()
        .filter_map(|requirement| {
            Requirement::<VerbatimUrl>::from_str(requirement)
                .inspect_err(|error| {
                    tracing::debug!("Ignoring unreadable requirement `{requirement}`: {error}");
                })
                .ok()
        })
        .map(|requirement| DistributionName::new(requirement.name.as_ref()))
        .collect();

    names.sort_unstable();
    names.dedup();
    names.into_boxed_slice()
}

/// The requirements of `group`, with every `include-group` followed.
///
/// PEP 735 forbids a cycle between groups, but a `pyproject.toml` is not
/// validated before it gets here, so the walk tracks what it has seen instead of
/// trusting that.
fn resolve_group(
    groups: &BTreeMap<String, Vec<DependencyGroupEntry>>,
    group: &str,
) -> Box<[DistributionName]> {
    let mut requirements = Vec::new();
    let mut seen = FxHashSet::from_iter([group]);
    let mut queue = vec![group];

    while let Some(name) = queue.pop() {
        let Some(entries) = groups.get(name) else {
            continue;
        };

        for entry in entries {
            match entry {
                DependencyGroupEntry::Requirement(requirement) => {
                    requirements.push(requirement.clone());
                }
                DependencyGroupEntry::Include { include_group } => {
                    if seen.insert(include_group) {
                        queue.push(include_group);
                    }
                }
            }
        }
    }

    distribution_names(&requirements)
}

#[derive(Error, Debug)]
pub enum PyProjectError {
    #[error(transparent)]
    TomlSyntax(#[from] toml::de::Error),
}

impl PyProject {
    pub(crate) fn from_toml_str(
        content: &str,
        source: ValueSource,
        names: ConfigurationNames,
    ) -> Result<Self, PyProjectError> {
        let _guard = ValueSourceGuard::new(source, true);
        Self::deserialize_toml(content, names)
    }

    /// Parses without retaining source spans, for a caller that only reads values.
    pub(crate) fn from_toml_str_without_spans(
        content: &str,
        source: ValueSource,
    ) -> Result<Self, PyProjectError> {
        let _guard = ValueSourceGuard::new(source, false);
        Self::deserialize_toml(content, ConfigurationNames::default())
    }

    fn deserialize_toml(content: &str, names: ConfigurationNames) -> Result<Self, PyProjectError> {
        let (mut pyproject, ignored_tables): (Self, _) = deserialize_with_options(content, names)?;
        pyproject.ignored_tables = ignored_tables;
        if let Some(options) = pyproject.tool.as_mut().and_then(Tool::options_mut) {
            options.order_rule_selectors(ty_python_semantic::default_lint_registry());
        }
        Ok(pyproject)
    }
}

/// PEP 518 and PEP 517 build system (`build-system`).
#[derive(Deserialize, Serialize, Debug, Default, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct BuildSystem {
    /// the module that packages the project, `basedpython.build` for one basedpython packages
    pub(crate) build_backend: Option<String>,
}

/// PEP 621 project metadata (`project`).
///
/// See <https://packaging.python.org/en/latest/specifications/pyproject-toml>.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct Project {
    /// The name of the project
    ///
    /// Note: Intentionally option to be more permissive during deserialization.
    /// `PackageMetadata::from_pyproject` reports missing names.
    pub(crate) name: Option<RangedValue<PackageName>>,
    /// The version of the project
    version: Option<RangedValue<Version>>,
    /// The Python versions this project is compatible with.
    pub(crate) requires_python: Option<RangedValue<VersionSpecifiers>>,
    /// The requirements installed alongside the project.
    ///
    /// Kept as written rather than as parsed requirements: one entry ty cannot
    /// make sense of must not cost it the whole file, and a `[project]` table it
    /// fails to deserialize is a project it fails to load.
    dependencies: Option<Vec<String>>,
    /// The requirements of each extra, installed only when the extra is asked for.
    optional_dependencies: Option<BTreeMap<String, Vec<String>>>,
}

pub(super) fn resolve_requires_python_lower_bound(
    requires_python: &RangedValue<VersionSpecifiers>,
) -> Result<Option<RangedValue<SupportedPythonVersion>>, ResolveRequiresPythonError> {
    tracing::debug!("Resolving requires-python constraint: `{requires_python}`");

    let ranges = release_specifiers_to_ranges((**requires_python).clone());
    let Some((lower, _)) = ranges.bounding_range() else {
        return Ok(None);
    };

    let version = match lower {
        // Ex) `>=3.10.1` -> `>=3.10`
        Bound::Included(version) => version,

        // Ex) `>3.10.1` -> `>=3.10` or `>3.10` -> `>=3.10`
        // The second example looks obscure at first but it is required because
        // `3.10.1 > 3.10` is true but we only have two digits here. So including 3.10 is the
        // right move. Overall, using `>` without a patch release is most likely bogus.
        Bound::Excluded(version) => version,

        // Ex) `<3.10` or ``
        Bound::Unbounded => {
            return Err(ResolveRequiresPythonError::NoLowerBound(
                requires_python.to_string(),
            ));
        }
    };

    // Take the major and minor version
    let mut versions = version.release().iter().take(2);

    let Some(major) = versions.next().copied() else {
        return Ok(None);
    };

    let minor = versions.next().copied().unwrap_or_default();

    tracing::debug!("Resolved requires-python constraint to: {major}.{minor}");

    let major =
        u8::try_from(major).map_err(|_| ResolveRequiresPythonError::TooLargeMajor(major))?;
    let minor =
        u8::try_from(minor).map_err(|_| ResolveRequiresPythonError::TooLargeMinor(minor))?;

    let lower_bound = PythonVersion::from((major, minor));
    let supported_version = SupportedPythonVersion::iter()
        .find(|supported_version| supported_version.to_python_version() >= lower_bound);

    let Some(supported_version) = supported_version else {
        return Err(ResolveRequiresPythonError::NoSupportedVersion(
            requires_python.to_string(),
        ));
    };

    Ok(Some(
        requires_python.clone().map_value(|_| supported_version),
    ))
}

#[derive(Debug)]
pub enum ResolveRequiresPythonError {
    TooLargeMajor(u64),
    TooLargeMinor(u64),
    NoLowerBound(String),
    NoSupportedVersion(String),
}

impl ResolveRequiresPythonError {
    /// Returns the error without its optional recovery guidance.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::TooLargeMajor(version) => {
                format!(
                    "The major version `{version}` is larger than the maximum supported value 255"
                )
            }
            Self::TooLargeMinor(version) => {
                format!(
                    "The minor version `{version}` is larger than the maximum supported value 255"
                )
            }
            Self::NoLowerBound(version) => {
                format!("value `{version}` does not contain a lower bound")
            }
            Self::NoSupportedVersion(version) => {
                format!("value `{version}` does not include any Python version supported by ty")
            }
        }
    }

    /// Returns guidance for fixing the invalid Python requirement, when available.
    pub(crate) fn hint(&self) -> Option<&'static str> {
        match self {
            Self::NoLowerBound(_) => Some(
                "Add a lower bound to indicate the minimum compatible Python version (e.g., `>=3.13`) or specify a version in `environment.python-version`.",
            ),
            Self::NoSupportedVersion(_) => Some(
                "Adjust `requires-python` to include a supported Python 3 version or specify `environment.python-version` explicitly.",
            ),
            Self::TooLargeMajor(_) | Self::TooLargeMinor(_) => None,
        }
    }
}

impl fmt::Display for ResolveRequiresPythonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())?;
        if let Some(hint) = self.hint() {
            write!(f, ". {hint}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ResolveRequiresPythonError {}

#[derive(Deserialize, Serialize, Debug, Clone, Default, PartialEq, Eq, get_size2::GetSize)]
#[serde(rename_all = "kebab-case")]
pub struct Tool {
    pub ty: Option<Options>,
    pub basedpython: Option<Options>,
    pub uv: Option<Uv>,
}

impl Tool {
    /// the table of options that is read, the only one [`deserialize_with_options`] leaves
    pub(crate) fn options(&self) -> Option<(OptionsTable, &Options)> {
        let basedpython = self.basedpython.as_ref();
        basedpython
            .map(|options| (OptionsTable::Basedpython, options))
            .or_else(|| Some((OptionsTable::Ty, self.ty.as_ref()?)))
    }

    pub(crate) fn options_mut(&mut self) -> Option<&mut Options> {
        self.basedpython.as_mut().or(self.ty.as_mut())
    }
}

/// The parts of `[tool.uv]` that say what the project depends on.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq, Default, get_size2::GetSize)]
#[serde(rename_all = "kebab-case")]
pub struct Uv {
    /// uv's own development dependencies, which predate PEP 735 and are still
    /// widely written. uv treats them as the `dev` group, and so does this.
    dev_dependencies: Option<Vec<String>>,
}

/// One entry of a PEP 735 dependency group: a requirement, or another group.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq)]
#[serde(untagged)]
pub enum DependencyGroupEntry {
    /// A PEP 508 requirement string.
    Requirement(String),
    /// `{include-group = "..."}`, which pulls in another group's requirements.
    #[serde(rename_all = "kebab-case")]
    Include { include_group: String },
}

/// The normalized name of a package.
///
/// Converts the name to lowercase and collapses runs of `-`, `_`, and `.` down to a single `-`.
/// For example, `---`, `.`, and `__` are all converted to a single `-`.
///
/// See: <https://packaging.python.org/en/latest/specifications/name-normalization/>
#[derive(Debug, Default, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct PackageName(String);

impl PackageName {
    /// Create a validated, normalized package name.
    fn new(name: String) -> Result<Self, InvalidPackageNameError> {
        if name.is_empty() {
            return Err(InvalidPackageNameError::Empty);
        }

        if name.starts_with(['-', '_', '.']) {
            return Err(InvalidPackageNameError::NonAlphanumericStart(
                name.chars().next().unwrap(),
            ));
        }

        if name.ends_with(['-', '_', '.']) {
            return Err(InvalidPackageNameError::NonAlphanumericEnd(
                name.chars().last().unwrap(),
            ));
        }

        let Some(start) = name.find(|c: char| {
            !c.is_ascii() || c.is_ascii_uppercase() || matches!(c, '-' | '_' | '.')
        }) else {
            return Ok(Self(name));
        };

        let (already_normalized, maybe_normalized) = name.split_at(start);

        let mut normalized = String::with_capacity(name.len());
        normalized.push_str(already_normalized);
        let mut last = None;

        for c in maybe_normalized.chars() {
            if !c.is_ascii() {
                return Err(InvalidPackageNameError::InvalidCharacter(c));
            }

            if c.is_ascii_uppercase() {
                normalized.push(c.to_ascii_lowercase());
            } else if matches!(c, '-' | '_' | '.') {
                if matches!(last, Some('-' | '_' | '.')) {
                    // Only keep a single instance of `-`, `_` and `.`
                } else {
                    normalized.push('-');
                }
            } else {
                normalized.push(c);
            }

            last = Some(c);
        }

        Ok(Self(normalized))
    }

    /// Returns the underlying package name.
    fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<PackageName> for String {
    fn from(value: PackageName) -> Self {
        value.0
    }
}

impl<'de> Deserialize<'de> for PackageName {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        Self::new(s).map_err(serde::de::Error::custom)
    }
}

impl std::fmt::Display for PackageName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl Deref for PackageName {
    type Target = str;
    fn deref(&self) -> &Self::Target {
        self.as_str()
    }
}

#[derive(Error, Debug)]
pub(crate) enum InvalidPackageNameError {
    #[error("name must start with letter or number but it starts with '{0}'")]
    NonAlphanumericStart(char),
    #[error("name must end with letter or number but it ends with '{0}'")]
    NonAlphanumericEnd(char),
    #[error(
        "valid name consists only of ASCII letters and numbers, period, underscore and hyphen but name contains '{0}'"
    )]
    InvalidCharacter(char),
    #[error("name must not be empty")]
    Empty,
}

#[cfg(test)]
mod manifest_tests {
    use super::*;
    use ruff_ranged_value::ValueSource;

    fn manifest(source: &str) -> Option<DependencyManifest> {
        PyProject::from_toml_str_without_spans(source, ValueSource::Cli)
            .expect("should parse")
            .dependency_manifest()
    }

    /// The groups a manifest declares, as `(group, [distribution])` pairs.
    fn groups(source: &str) -> Vec<(String, Vec<String>)> {
        manifest(source)
            .expect("should be a manifest")
            .groups()
            .iter()
            .map(|group| {
                (
                    group.name.as_str().to_string(),
                    group
                        .requirements
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>(),
                )
            })
            .collect()
    }

    #[test]
    fn a_file_that_says_nothing_about_dependencies_is_not_a_manifest() {
        assert!(manifest("").is_none());
        assert!(manifest("[tool.ty]\n").is_none());
    }

    #[test]
    fn a_project_that_depends_on_nothing_is_still_a_manifest() {
        assert_eq!(
            groups("[project]\nname = \"mine\"\n"),
            [("project".to_string(), vec![])]
        );
    }

    #[test]
    fn requirement_strings_are_read_down_to_their_names() {
        assert_eq!(
            groups(
                r#"
[project]
name = "mine"
dependencies = [
    "numpy",
    "requests>=2.31",
    "httpx[http2] == 0.27.*",
    "typing-extensions; python_version < '3.12'",
    "mine @ git+https://example.invalid/mine.git",
]
"#,
            ),
            [(
                "project".to_string(),
                vec![
                    "httpx".to_string(),
                    "mine".to_string(),
                    "numpy".to_string(),
                    "requests".to_string(),
                    "typing-extensions".to_string(),
                ],
            )]
        );
    }

    #[test]
    fn an_unreadable_requirement_is_dropped_rather_than_guessed_at() {
        assert_eq!(
            groups(
                r#"
[project]
name = "mine"
dependencies = ["numpy", "!!not a requirement!!"]
"#,
            ),
            [("project".to_string(), vec!["numpy".to_string()])]
        );
    }

    #[test]
    fn extras_and_dependency_groups_are_their_own_groups() {
        assert_eq!(
            groups(
                r#"
[project]
name = "mine"
dependencies = ["numpy"]

[project.optional-dependencies]
cli = ["click"]

[dependency-groups]
dev = ["pytest"]
"#,
            ),
            [
                ("project".to_string(), vec!["numpy".to_string()]),
                ("cli".to_string(), vec!["click".to_string()]),
                ("dev".to_string(), vec!["pytest".to_string()]),
            ]
        );
    }

    #[test]
    fn include_group_is_followed() {
        assert_eq!(
            groups(
                r#"
[dependency-groups]
test = ["pytest"]
lint = ["ruff"]
dev = [{ include-group = "test" }, { include-group = "lint" }, "ipython"]
"#,
            ),
            [
                (
                    "dev".to_string(),
                    vec![
                        "ipython".to_string(),
                        "pytest".to_string(),
                        "ruff".to_string()
                    ]
                ),
                ("lint".to_string(), vec!["ruff".to_string()]),
                ("test".to_string(), vec!["pytest".to_string()]),
            ]
        );
    }

    #[test]
    fn a_cycle_between_groups_terminates() {
        assert_eq!(
            groups(
                r#"
[dependency-groups]
a = ["one", { include-group = "b" }]
b = ["two", { include-group = "a" }]
"#,
            ),
            [
                ("a".to_string(), vec!["one".to_string(), "two".to_string()]),
                ("b".to_string(), vec!["one".to_string(), "two".to_string()]),
            ]
        );
    }

    #[test]
    fn uv_dev_dependencies_are_the_dev_group() {
        assert_eq!(
            groups("[tool.uv]\ndev-dependencies = [\"pytest\"]\n"),
            [("dev".to_string(), vec!["pytest".to_string()])]
        );
    }

    #[test]
    fn uv_dev_dependencies_merge_into_a_declared_dev_group() {
        assert_eq!(
            groups(
                r#"
[dependency-groups]
dev = ["pytest"]

[tool.uv]
dev-dependencies = ["ruff"]
"#,
            ),
            [(
                "dev".to_string(),
                vec!["pytest".to_string(), "ruff".to_string()]
            )]
        );
    }

    #[test]
    fn a_script_declares_its_requirements_as_the_project_group() {
        // PEP 723 writes `dependencies` at the top level, not under `[project]`
        assert_eq!(
            groups("dependencies = [\"numpy\"]\nrequires-python = \">=3.11\"\n"),
            [("project".to_string(), vec!["numpy".to_string()])]
        );
    }

    #[test]
    fn the_project_name_identifies_what_it_ships() {
        let manifest = manifest("[project]\nname = \"My.Lib\"\n").unwrap();
        assert_eq!(
            manifest.project_name().map(ToString::to_string).as_deref(),
            Some("my-lib")
        );
    }
}

#[cfg(test)]
mod options_tables_tests {
    use super::{OptionsTable, PyProject};
    use crate::metadata::options::Options;
    use ruff_python_ast::PythonVersion;
    use ruff_ranged_value::ValueSource;

    fn options(source: &str) -> Option<Options> {
        PyProject::from_toml_str_without_spans(source, ValueSource::Cli)
            .expect("should parse")
            .options()
            .cloned()
    }

    fn python_version(source: &str) -> Option<PythonVersion> {
        let version = options(source)?.environment?.python_version?;
        Some(PythonVersion::from(version.into_inner()))
    }

    #[test]
    fn options_are_read_from_each_table() {
        for table in OptionsTable::PRECEDENCE.map(OptionsTable::name) {
            assert_eq!(
                python_version(&format!(
                    "[{table}.environment]\npython-version = \"3.12\"\n"
                )),
                Some(PythonVersion::PY312),
                "{table}"
            );
        }
    }

    #[test]
    fn the_second_table_is_ignored_beside_the_first() {
        let [first, second] = OptionsTable::PRECEDENCE.map(OptionsTable::name);
        let ignored = format!(
            "[{second}.rules]\nunresolved-reference = \"ignore\"\n\
             [{second}.environment]\npython-version = \"3.10\"\nextra-paths = [\"second\"]\n"
        );
        let read = format!("[{first}.environment]\nextra-paths = [\"first\"]\n");
        assert_eq!(options(&format!("{ignored}{read}")), options(&read));
        assert_eq!(
            options(&format!("{ignored}[{first}]\n")),
            Some(Options::default()),
            "an empty table is one too"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::PackageName;

    #[test]
    fn normalize() {
        let inputs = [
            "friendly-bard",
            "Friendly-Bard",
            "FRIENDLY-BARD",
            "friendly.bard",
            "friendly_bard",
            "friendly--bard",
            "friendly-.bard",
            "FrIeNdLy-._.-bArD",
        ];

        for input in inputs {
            assert_eq!(
                PackageName::new(input.to_string()).unwrap(),
                PackageName::new("friendly-bard".to_string()).unwrap(),
            );
        }
    }
}
