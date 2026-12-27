//! where `by lint` and `by format` find their configuration

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use ruff::args::{ConfigArguments, ConfigurationSource};
use ruff_db::system::{OsSystem, SystemPath, SystemPathBuf};
use ruff_workspace::files::HostFiles;
use ruff_workspace::resolver::{DirectoryConfiguration, PyprojectDiscoveryStrategy, RootProject};
use ty_project::linter::LinterConfiguration;

/// where `by lint` and `by format` look for their configuration ahead of ruff's
pub(crate) const SOURCE: ConfigurationSource = ConfigurationSource { root, directory };

/// the project of the file standard input is said to be, or of the current directory, where
/// basedpython's configuration configures it. `None` where ruff's does
fn root(arguments: &ConfigArguments, stdin_filename: Option<&Path>) -> Result<Option<RootProject>> {
    let cwd = current_directory()?;
    let system = OsSystem::new(&cwd);

    let (strategy, configuration) = if let Some(path) = arguments.config_file() {
        let path = absolute(path, &cwd)?;
        (
            PyprojectDiscoveryStrategy::Fixed,
            LinterConfiguration::from_file(&path, &cwd, &system)?,
        )
    } else {
        let directory = match stdin_filename {
            Some(file) => absolute(file, &cwd)?
                .parent()
                .map_or_else(|| cwd.clone(), SystemPath::to_path_buf),
            None => cwd,
        };
        // a file is configured by the project closest above it, from wherever the command is run
        (
            PyprojectDiscoveryStrategy::Hierarchical,
            LinterConfiguration::discover(&directory, &system, &HostFiles)?,
        )
    };

    let metadata = match configuration {
        LinterConfiguration::Ruff => return Ok(None),
        LinterConfiguration::Basedpython(metadata) | LinterConfiguration::User(metadata) => {
            metadata
        }
    };
    Ok(Some(RootProject {
        strategy,
        project: metadata.to_linter_project(&system, &HostFiles, arguments)?,
    }))
}

/// what configures `directory`, a directory with files to lint or one above them
fn directory(arguments: &ConfigArguments, directory: &Path) -> Result<DirectoryConfiguration> {
    let Some(directory) = SystemPath::from_std_path(directory) else {
        return Ok(DirectoryConfiguration::Ruffs);
    };
    let system = OsSystem::new(directory);
    if let Some(metadata) = LinterConfiguration::in_directory(directory, &system)? {
        let project = metadata.to_linter_project(&system, &HostFiles, arguments)?;
        return Ok(DirectoryConfiguration::Own(Box::new(project)));
    }
    if LinterConfiguration::ignores_ruffs(directory, &system, &HostFiles) {
        return Ok(DirectoryConfiguration::Above);
    }
    Ok(DirectoryConfiguration::Ruffs)
}

fn absolute(path: &Path, cwd: &SystemPath) -> Result<SystemPathBuf> {
    let path = SystemPath::from_std_path(path)
        .ok_or_else(|| anyhow!("The path `{}` is not unicode", path.display()))?;
    Ok(SystemPath::absolute(path, cwd))
}

#[expect(
    clippy::disallowed_methods,
    reason = "the system is created from the current directory"
)]
fn current_directory() -> Result<SystemPathBuf> {
    let cwd = std::env::current_dir().context("Failed to get the current working directory")?;
    SystemPathBuf::from_path_buf(cwd).map_err(|path| {
        anyhow!(
            "The current working directory `{}` contains non-Unicode characters. \
            by only supports Unicode paths.",
            path.display()
        )
    })
}
