use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use crate::db::Db;

use anyhow::{Context, Result, anyhow, bail};
use camino::{Utf8Path, Utf8PathBuf};
use ruff_db::files::File;
use ruff_db::system::{DbWithWritableSystem as _, OsSystem, SystemPath, SystemPathBuf};
use ruff_python_ast::PythonVersion;
use ty_python_core::platform::PythonPlatform;
use ty_python_semantic::{PythonEnvironment, SysPrefixPathOrigin};

/// the python sources of an environment `uv sync` installed, read once for every test of the
/// process that asks for the same environment: a file of tests shares one configuration across
/// its sections, and installing and reading it again for each section dominated their run time
struct Installed {
    /// the site-packages directory, relative to the environment's root
    site_packages: SystemPathBuf,
    /// every directory below site-packages, relative to it, each after the one holding it
    directories: Vec<SystemPathBuf>,
    /// every python source below site-packages, relative to it, with its text
    files: Vec<(SystemPathBuf, String)>,
}

/// what an environment is installed from: its dependencies, python version, uv platform and
/// lockfile
type InstallKey = (Vec<String>, PythonVersion, String, Utf8PathBuf);

type Installs = Mutex<HashMap<InstallKey, Arc<OnceLock<Result<Arc<Installed>, String>>>>>;

static INSTALLED: LazyLock<Installs> = LazyLock::new(Installs::default);

/// Setup a virtual environment in the in-memory filesystem of `db` with
/// the specified dependencies installed.
pub(crate) fn setup_venv(
    db: &mut Db,
    dependencies: &[String],
    python_version: PythonVersion,
    python_platform: &PythonPlatform,
    dest_venv_path: &SystemPath,
    lockfile_path: &Utf8Path,
) -> Result<()> {
    // Convert PythonPlatform to uv's platform format
    let uv_platform = match python_platform {
        PythonPlatform::Identifier(id) => match id.as_str() {
            "win32" => "windows",
            "darwin" => "macos",
            "linux" => "linux",
            other => other,
        },
        PythonPlatform::All => {
            bail!("For an mdtest with external dependencies, a Python platform must be specified");
        }
    };
    let key = (
        dependencies.to_vec(),
        python_version,
        uv_platform.to_owned(),
        lockfile_path.to_owned(),
    );
    let once = INSTALLED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(key)
        .or_default()
        .clone();
    let installed = once
        .get_or_init(|| {
            install(dependencies, python_version, uv_platform, lockfile_path)
                .map(Arc::new)
                .map_err(|error| format!("{error:#}"))
        })
        .clone()
        .map_err(|error| anyhow!(error))?;

    let dest_site_packages = dest_venv_path.join(&installed.site_packages);
    db.create_directory_all(&dest_site_packages)
        .context("Failed to create site-packages directory in database")?;
    for directory in &installed.directories {
        let dest_path = dest_site_packages.join(directory);
        db.create_directory_all(&dest_path)
            .with_context(|| format!("Failed to create directory {dest_path}"))?;
    }
    for (file, contents) in &installed.files {
        let dest_path = dest_site_packages.join(file);
        db.write_file(&dest_path, contents.clone())
            .with_context(|| format!("Failed to write file {dest_path}"))?;
    }
    File::sync_path(db, &dest_site_packages);
    Ok(())
}

/// install `dependencies` with `uv sync` into an environment of its own, and read its python
/// sources
fn install(
    dependencies: &[String],
    python_version: PythonVersion,
    uv_platform: &str,
    lockfile_path: &Utf8Path,
) -> Result<Installed> {
    // Create a temporary directory for the project
    let temp_dir = tempfile::Builder::new()
        .prefix("mdtest-venv-")
        .tempdir()
        .context("Failed to create temporary directory for mdtest virtual environment")?;

    // Canonicalize here to fix problems with `.strip_prefix()` later on Windows
    let temp_dir_path = dunce::canonicalize(temp_dir.path())
        .context("Failed to canonicalize temporary directory path")?;

    let temp_path = SystemPath::from_std_path(&temp_dir_path)
        .ok_or_else(|| {
            anyhow!(
                "Temporary directory path is not valid UTF-8: {}",
                temp_dir_path.display()
            )
        })?
        .to_path_buf();

    // Generate a minimal pyproject.toml
    let pyproject_toml = format!(
        r#"[project]
name = "mdtest-deps"
version = "0.1.0"
requires-python = "~={python_version}.0"
dependencies = [
{deps}
]
"#,
        python_version = python_version,
        deps = dependencies
            .iter()
            .map(|dep| format!("    \"{dep}\","))
            .collect::<Vec<_>>()
            .join("\n")
    );

    std::fs::write(
        temp_path.join("pyproject.toml").as_std_path(),
        pyproject_toml,
    )
    .context("Failed to write pyproject.toml")?;

    let upgrade_lockfile = std::env::var("MDTEST_UPGRADE_LOCKFILES").is_ok_and(|v| v == "1");
    let use_locked = if upgrade_lockfile {
        // In upgrade mode, we'll generate a new lockfile
        false
    } else if lockfile_path.exists() {
        // Copy existing lockfile to temp directory
        let temp_lockfile = temp_path.join("uv.lock");
        std::fs::copy(lockfile_path, temp_lockfile.as_std_path())
            .with_context(|| format!("Failed to copy lockfile from '{lockfile_path}'"))?;
        true
    } else {
        // No existing lockfile - error in normal mode
        bail!(
            "Lockfile not found at '{lockfile_path}'. Run with `MDTEST_UPGRADE_LOCKFILES=1` to generate it.",
        );
    };

    // Run `uv sync` to install dependencies
    let mut uv_sync = std::process::Command::new("uv");
    uv_sync
        .args(["sync", "--python-platform", uv_platform])
        .current_dir(temp_path.as_std_path());
    if use_locked {
        uv_sync.arg("--locked");
    }

    let uv_sync_output = uv_sync
        .output()
        .context("Failed to run `uv sync`. Is `uv` installed?")?;

    if !uv_sync_output.status.success() {
        let stderr = String::from_utf8_lossy(&uv_sync_output.stderr);

        if use_locked
            && stderr.contains("`uv.lock` needs to be updated, but `--locked` was provided.")
        {
            bail!(
                "Lockfile is out of date. Use one of these commands to regenerate it:\n\
                 \n\
                 uv run crates/ty_python_semantic/mdtest.py -e external/\n\
                 \n\
                 Or using cargo:\n\
                 \n\
                 MDTEST_EXTERNAL=1 MDTEST_UPGRADE_LOCKFILES=1 cargo test -p ty_python_semantic --test mdtest mdtest__external"
            );
        }

        bail!(
            "`uv sync` failed with exit code {:?}:\n{}",
            uv_sync_output.status.code(),
            stderr
        );
    }

    // In upgrade mode, copy the generated lockfile back to the source location
    if upgrade_lockfile {
        let temp_lockfile = temp_path.join("uv.lock");
        let temp_lockfile = temp_lockfile.as_std_path();
        if temp_lockfile.exists() {
            std::fs::copy(temp_lockfile, lockfile_path)
                .with_context(|| format!("Failed to write lockfile to '{lockfile_path}'"))?;
        } else {
            bail!(
                "Expected uv to create a lockfile at '{}'",
                temp_lockfile.display()
            );
        }
    }

    let venv_path = temp_path.join(".venv");

    read_site_packages(&venv_path)
}

/// the python sources of the site-packages directory of the environment at `venv_path`
fn read_site_packages(venv_path: &SystemPath) -> Result<Installed> {
    // Discover the site-packages directory in the virtual environment
    let system = OsSystem::new(venv_path);
    let env = PythonEnvironment::new(venv_path, SysPrefixPathOrigin::LocalVenv, &system)
        .context("Failed to create Python environment for temporary virtual environment")?;

    let site_packages_paths = env
        .site_packages_paths(&system)
        .context(format!("Failed to discover site-packages in '{venv_path}'"))?;

    let site_packages_path = site_packages_paths
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("No site-packages directory found in '{venv_path}'"))?;

    let relative_site_packages = site_packages_path.strip_prefix(venv_path).map_err(|_| {
        anyhow!("site-packages path '{site_packages_path}' is not under venv path '{venv_path}'")
    })?;
    let mut installed = Installed {
        site_packages: relative_site_packages.to_path_buf(),
        directories: Vec::new(),
        files: Vec::new(),
    };
    read_directory_recursive(&site_packages_path, SystemPath::new(""), &mut installed)?;
    Ok(installed)
}

/// read every python source below `src`, which is `relative` below site-packages, into
/// `installed`
fn read_directory_recursive(
    src: &SystemPath,
    relative: &SystemPath,
    installed: &mut Installed,
) -> Result<()> {
    use std::fs;

    for entry in fs::read_dir(src.as_std_path())
        .with_context(|| format!("Failed to read directory {src}"))?
    {
        let entry = entry.with_context(|| format!("Failed to read directory entry in {src}"))?;
        let entry_path = entry.path();
        let file_type = entry
            .file_type()
            .with_context(|| format!("Failed to get file type for {}", entry_path.display()))?;

        let src_path = SystemPath::from_std_path(&entry_path)
            .ok_or_else(|| anyhow!("Path {} is not valid UTF-8", entry_path.display()))?;

        let file_name = entry.file_name();
        let file_name_str = file_name.to_str().ok_or_else(|| {
            anyhow!(
                "File name {} is not valid UTF-8",
                file_name.to_string_lossy()
            )
        })?;

        let relative_path = relative.join(file_name_str);

        if file_type.is_dir() {
            // Skip __pycache__ directories and other unnecessary directories
            if file_name_str == "__pycache__" || file_name_str.ends_with(".dist-info") {
                continue;
            }

            installed.directories.push(relative_path.clone());
            read_directory_recursive(src_path, &relative_path, installed)?;
        } else if file_type.is_file() {
            let is_python_source = entry_path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("py")
                    || ext.eq_ignore_ascii_case("pyi")
                    || ext.eq_ignore_ascii_case("by")
                    || ext.eq_ignore_ascii_case("byi")
            });

            if !is_python_source {
                // Skip all non-Python files (binaries, data files, etc.)
                continue;
            }

            let contents = fs::read_to_string(src_path.as_std_path())
                .with_context(|| format!("Failed to read file {src_path}"))?;

            installed.files.push((relative_path, contents));
        }
    }

    Ok(())
}
