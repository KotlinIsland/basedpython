use std::sync::Arc;

use ruff_db::system::{System, SystemPath, SystemPathBuf};
use thiserror::Error;

use ruff_ranged_value::ValueSource;

use super::options::{Options, TyTomlError};
use super::pyproject::ConfigurationNames;

/// The names of the standalone configuration files, in decreasing precedence.
///
/// Each holds the same options; a `basedpython.toml` is what a `[tool.basedpython]` section
/// contains, a `ty.toml` what a `[tool.ty]` section contains.
pub(crate) const CONFIG_FILE_NAMES: [&str; 2] = ["basedpython.toml", "ty.toml"];

/// A `basedpython.toml` or `ty.toml` configuration file with the options it contains.
pub(crate) struct ConfigurationFile {
    path: SystemPathBuf,
    options: Options,
}

impl ConfigurationFile {
    pub(crate) fn from_path(
        path: SystemPathBuf,
        system: &dyn System,
    ) -> Result<Self, ConfigurationFileError> {
        let config_str = system.read_to_string(&path).map_err(|source| {
            ConfigurationFileError::FileReadError {
                source,
                path: path.clone(),
            }
        })?;

        match Options::from_toml_str(&config_str, ValueSource::File(Arc::new(path.clone()))) {
            Ok(options) => Ok(Self { path, options }),
            Err(error) => Err(ConfigurationFileError::InvalidConfigFile {
                source: Box::new(error),
                path,
            }),
        }
    }

    /// Loads the user-level configuration file if it exists.
    ///
    /// Returns `None` if the file does not exist or if the concept of user-level configurations
    /// doesn't exist on `system`.
    pub(crate) fn user(
        system: &dyn System,
        names: ConfigurationNames,
    ) -> Result<Option<Self>, ConfigurationFileError> {
        for path in user_configuration_files(system, names) {
            tracing::debug!("Searching for a user-level configuration at `{path}`");

            let Ok(config_str) = system.read_to_string(&path) else {
                continue;
            };

            return match Options::from_toml_str(
                &config_str,
                ValueSource::File(Arc::new(path.clone())),
            ) {
                Ok(options) => Ok(Some(Self { path, options })),
                Err(error) => Err(ConfigurationFileError::InvalidConfigFile {
                    source: Box::new(error),
                    path,
                }),
            };
        }

        Ok(None)
    }

    /// whether it is a `basedpython.toml`, rather than a `ty.toml`
    pub(crate) fn is_basedpythons(&self) -> bool {
        self.path.file_name() == Some("basedpython.toml")
    }

    /// Returns the path to the configuration file.
    pub(crate) fn path(&self) -> &SystemPath {
        &self.path
    }

    pub(crate) fn into_options(self) -> Options {
        self.options
    }
}

#[derive(Debug, Error)]
pub enum ConfigurationFileError {
    #[error("{path} is not a valid configuration file")]
    InvalidConfigFile {
        source: Box<TyTomlError>,
        path: SystemPathBuf,
    },
    #[error("Failed to read `{path}`")]
    FileReadError {
        #[source]
        source: std::io::Error,
        path: SystemPathBuf,
    },
}

/// the files a user-level configuration is looked for in, in order, as `system` answers where its
/// user's configuration directory is: each in the directory named after it, `ty/ty.toml` and
/// `basedpython/basedpython.toml` among them, none without such a directory
pub fn user_configuration_candidates(system: &dyn System) -> Vec<SystemPathBuf> {
    user_configuration_files(system, ConfigurationNames::default())
}

/// [`user_configuration_candidates`], for the configuration `names` says is read
fn user_configuration_files(system: &dyn System, names: ConfigurationNames) -> Vec<SystemPathBuf> {
    let Some(configuration_directory) = system.user_config_directory() else {
        return Vec::new();
    };
    names
        .files()
        .iter()
        .map(|name| {
            let directory = SystemPath::new(name).file_stem().unwrap_or(name);
            configuration_directory.join(directory).join(name)
        })
        .collect()
}

/// the files of a project's directories uv reads, beside each `pyproject.toml`, as it works out the
/// workspace of a project it manages: its settings, its lock file and the python version it pins.
/// what else uv reads, its user-level settings, its environment variables and the
/// `pyproject.toml` of a workspace member that is no directory above the project, is not among
/// them
pub(crate) const UV_WORKSPACE_FILE_NAMES: [&str; 3] = ["uv.toml", "uv.lock", ".python-version"];

/// every file the project of the directory `directory` may be configured by, as discovering it
/// reads them: the `pyproject.toml` and each configuration file of `directory` and of every
/// directory above it, and, where uv manages the project (`uses_uv`), the `uv.toml`, `uv.lock` and
/// `.python-version` uv reads beside them
pub fn project_configuration_candidates(
    directory: &SystemPath,
    uses_uv: bool,
) -> Vec<SystemPathBuf> {
    let uv: &[&str] = if uses_uv {
        &UV_WORKSPACE_FILE_NAMES
    } else {
        &[]
    };
    directory
        .ancestors()
        .flat_map(|ancestor| {
            std::iter::once("pyproject.toml")
                .chain(CONFIG_FILE_NAMES)
                .chain(uv.iter().copied())
                .map(move |name| ancestor.join(name))
        })
        .collect()
}
