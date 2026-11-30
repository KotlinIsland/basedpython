//! Shared fixtures for ty CLI integration tests.
//!
//! The only place a test names the `by` under test: [`by_command`] starts it reading no
//! user-level configuration, and [`by_executable`] hands its path to a test whose `by` another
//! program starts. `by_e2e`'s `only_the_common_module_names_the_by_under_test` holds every test
//! to it, so a configuration on the machine running the tests reaches none of them

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::Context as _;
use insta::Settings;
use insta::internals::SettingsBindDropGuard;
use tempfile::TempDir;
use ty_static::EnvVars;

pub struct CliTest {
    _temp_dir: TempDir,
    settings: Settings,
    settings_scope: Option<SettingsBindDropGuard>,
    pub(crate) project_dir: PathBuf,
    pub(crate) ty_binary_path: PathBuf,
}

impl CliTest {
    pub fn new() -> anyhow::Result<Self> {
        let temp_dir = TempDir::new()?;

        // Canonicalize the tempdir path because macos uses symlinks for tempdirs
        // and that doesn't play well with our snapshot filtering.
        // Simplify with dunce because otherwise we get UNC paths on Windows.
        let temp_dir_path = dunce::simplified(
            &temp_dir
                .path()
                .canonicalize()
                .context("Failed to canonicalize temporary directory path")?,
        )
        .to_path_buf();
        let project_dir = temp_dir_path.join("project");
        std::fs::create_dir_all(&project_dir)
            .with_context(|| format!("Failed to create directory `{}`", project_dir.display()))?;

        let mut settings = insta::Settings::clone_current();
        settings.add_filter(&tempdir_filter(&project_dir), "<temp_dir>/");
        settings.add_filter(r"\bty\.exe\b", "ty");
        settings.add_filter(r"\bby\.exe\b", "by");
        // a separator before a name of two letters or more, of one letter with an extension, as
        // `src\x.by`, or before a space, a dot or a quote
        settings.add_filter(r#"\\(\w\w|\w\.|\s|\.|")"#, "/$1");
        // 0.003s
        settings.add_filter(r"\d.\d\d\ds", "0.000s");
        settings.add_filter(
            "INFO Checking file `[^`]+` took more than 100ms \\([^)]+\\)\n",
            "",
        );
        settings.add_filter("INFO Defaulting to python-platform `[^`]+`\n", "");
        settings.add_filter("INFO Python version: [^,]+, platform: [a-z0-9_]+\n", "");
        settings.add_filter(
            r#"The system cannot find the file specified."#,
            "No such file or directory",
        );
        // an api lockfile's header names the `by` that wrote it, which moves with every release
        settings.add_filter(
            &regex::escape(&format!("#tool:by={}", by_version::VERSION)),
            "#tool:by=[VERSION]",
        );

        let settings_scope = settings.bind_to_scope();

        Ok(Self {
            project_dir,
            _temp_dir: temp_dir,
            settings,
            settings_scope: Some(settings_scope),
            ty_binary_path: PathBuf::from(by_executable()),
        })
    }

    pub fn with_files<'a>(
        files: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> anyhow::Result<Self> {
        let case = Self::new()?;
        case.write_files(files)?;
        Ok(case)
    }

    pub fn with_file(path: impl AsRef<Path>, content: &str) -> anyhow::Result<Self> {
        let case = Self::new()?;
        case.write_file(path, content)?;
        Ok(case)
    }

    pub fn write_files<'a>(
        &self,
        files: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> anyhow::Result<()> {
        for (path, content) in files {
            self.write_file(path, content)?;
        }

        Ok(())
    }

    /// Add a filter to the settings and rebind them.
    #[must_use]
    pub fn with_filter(mut self, pattern: &str, replacement: &str) -> Self {
        self.settings.add_filter(pattern, replacement);
        // Drop the old scope before binding a new one, otherwise the old scope is dropped _after_
        // binding and assigning the new one, restoring the settings to their state before the old
        // scope was bound.
        drop(self.settings_scope.take());
        self.settings_scope = Some(self.settings.bind_to_scope());
        self
    }

    pub(crate) fn ensure_parent_directory(path: &Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create directory `{}`", parent.display()))?;
        }
        Ok(())
    }

    pub fn write_file(&self, path: impl AsRef<Path>, content: &str) -> anyhow::Result<()> {
        let path = path.as_ref();
        let path = self.project_dir.join(path);

        Self::ensure_parent_directory(&path)?;

        std::fs::write(&path, &*ruff_python_trivia::textwrap::dedent(content))
            .with_context(|| format!("Failed to write file `{path}`", path = path.display()))?;

        Ok(())
    }

    #[cfg(unix)]
    pub fn write_symlink(
        &self,
        original: impl AsRef<Path>,
        link: impl AsRef<Path>,
    ) -> anyhow::Result<()> {
        let link = link.as_ref();
        let link = self.project_dir.join(link);

        let original = original.as_ref();
        let original = self.project_dir.join(original);

        Self::ensure_parent_directory(&link)?;

        std::os::unix::fs::symlink(original, &link)
            .with_context(|| format!("Failed to write symlink `{link}`", link = link.display()))?;

        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.project_dir
    }

    pub fn command(&self) -> Command {
        self.command_with_subcommand("check")
    }

    pub fn command_with_subcommand(&self, subcommand: &str) -> Command {
        let mut command = Command::new(&self.ty_binary_path);
        command.current_dir(&self.project_dir).arg(subcommand);

        // Unset all environment variables because they can affect test behavior.
        command.env_clear();
        // Point user config discovery at a test-local directory to avoid picking up host config.
        command.env(
            user_config_directory_env_var(),
            self.user_config_directory(),
        );
        // These tests assert on exact output, and a language server running on this machine
        // for a directory above the test's own would otherwise be entitled to answer them.
        command.env(EnvVars::BY_NO_PROJECT_SERVER, "1");

        command
    }

    pub fn user_config_directory(&self) -> PathBuf {
        self.project_dir
            .parent()
            .expect("project directory always has a parent")
            .join("home/.config")
    }
}

fn tempdir_filter(path: &Path) -> String {
    format!(r"{}\\?/?", regex::escape(path.to_str().unwrap()))
}

/// the variable naming the directory a user-level configuration is read from
pub(crate) fn user_config_directory_env_var() -> &'static str {
    if cfg!(windows) {
        "APPDATA"
    } else {
        "XDG_CONFIG_HOME"
    }
}

/// the `by` under test, reading no user-level configuration
///
/// clearing its environment afterwards clears that too, so a test that clears it passes the
/// command through [`without_user_configuration`] again
pub fn by_command() -> Command {
    let mut command = Command::new(by_executable());
    without_user_configuration(&mut command);
    command
}

/// `command` reading its user-level configuration from a directory that holds none, as
/// `CliTest`'s commands do. a `by` started by another program, as a merge driver is by `git`,
/// inherits it from the command that started that program
///
/// it inherits nothing of git's environment either: under `git rebase --exec` the tests run with
/// `GIT_DIR` and its kin naming the repository the rebase is in, which the `git` and `by init` of
/// a test would otherwise write to in place of the repository it made
pub fn without_user_configuration(command: &mut Command) -> &mut Command {
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(|name| name.starts_with("GIT_")) {
            command.env_remove(&name);
        }
    }
    command.env(
        user_config_directory_env_var(),
        Path::new(env!("CARGO_TARGET_TMPDIR")).join("no_user_configuration"),
    )
}

/// the path of the `by` under test, for a test whose `by` another program starts (a shell,
/// `git` running a merge driver, python), or that compares a path with it
///
/// the command starting that program goes through [`without_user_configuration`]. a test that
/// starts `by` itself takes [`by_command`]
pub fn by_executable() -> &'static str {
    // cargo sets `CARGO_BIN_EXE_<name>` for integration tests, pointing to the binary built in
    // the same package, so the tests never depend on a `by` being on `PATH`
    env!("CARGO_BIN_EXE_by")
}
