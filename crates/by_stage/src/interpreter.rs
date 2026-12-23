//! the interpreter `by run` runs a program on
//!
//! here rather than in `by` because the language server starts programs too: a `manage.py` lens
//! runs on python when `by run` would refuse its project, and it has to be the python `by run`
//! would have picked, found the same way

use std::path::{Path, PathBuf};

use ruff_db::system::{OsSystem, SystemPath};
use ty_project::ProjectMetadata;
use ty_python_semantic::{NoInterpreter, PythonEnvironment, SysPrefixPathOrigin};
use ty_static::EnvVars;

/// The interpreter `by run` executes on, and how it was chosen.
#[derive(Clone)]
pub struct Interpreter {
    pub path: String,
    pub origin: String,
    /// whether the checker does not find this python for the project itself, and so has to be
    /// handed it: one named for the run alone, by `--python` or `$PYTHON`, or one on `PATH`, whose
    /// place the checker goes by, where a link's or a shim's is not that of the environment it runs
    /// in
    pub is_unknown_to_checker: bool,
    /// whether this is the bare `python3` off `PATH` — the last resort, and the
    /// only origin that says nothing about what the project targets
    pub is_from_path: bool,
}

/// Find the interpreter to run the program on.
///
/// The project environment comes first, because that is the environment the
/// project *is*: `by check` resolved this project's imports against it, so
/// running against a different python answers a question nobody asked. That has
/// to mean the same environment the checker used, resolved the same way — the
/// `environment.python` the project configures, then an activated virtual
/// environment, a conda environment, or a `.venv` beside the project's
/// `pyproject.toml`.
///
/// The project root is what all of that is relative to, not the working
/// directory: `by run` from a subdirectory is still this project, and its `.venv`
/// is still the one at the top.
///
/// Where the project has none of them it is the python on `PATH`, which is asked
/// what environment it runs in: `by check` only looks at where it is, so the two
/// differ for a link or a shim that leads to another environment.
///
/// `--python` overrides everything, for one run. `$PYTHON` is below discovery
/// because it names an interpreter rather than an environment, so it stands in
/// only where there is no project environment to prefer — but it still beats the
/// bare `python3` that discovery falls back to.
pub fn discover_interpreter(
    flag: Option<&Path>,
    project: &ProjectMetadata,
) -> anyhow::Result<Interpreter> {
    let named = |path: String, origin: &str| Interpreter {
        path,
        origin: origin.to_owned(),
        is_unknown_to_checker: false,
        is_from_path: false,
    };
    let named_for_run = |path: String, origin: &str| Interpreter {
        is_unknown_to_checker: true,
        ..named(path, origin)
    };

    if let Some(flag) = flag {
        // a `--python` may name the interpreter itself or the environment it
        // lives in, the same way `by check --python` does. failing both, it is
        // run as it is written, which finds a bare name like `python3.14` on
        // `PATH`, as `$PYTHON` and the `python3` fallback are found
        if flag.is_file() {
            return Ok(named_for_run(flag.display().to_string(), "`--python`"));
        }
        let why = match interpreter_in_environment(flag, SysPrefixPathOrigin::PythonCliFlag) {
            Ok(interpreter) => return Ok(named_for_run(interpreter, "`--python`")),
            Err(why) => why,
        };
        // a directory is never run, and naming one says which environment is meant, so nothing
        // else stands in for the interpreter it does not hold. a bare name is looked for on
        // `PATH`, whatever a directory beside it is called, unless that is an environment or a
        // prefix of several pythons, which the checker reads for the name
        let is_bare = !flag.to_string_lossy().contains(std::path::is_separator);
        if flag.is_dir()
            && (!is_bare
                || flag.join("pyvenv.cfg").is_file()
                || matches!(why, NoInterpreter::Several(_)))
        {
            anyhow::bail!(
                "`--python` is `{}`, a directory that {why}, so nothing can run on it",
                flag.display()
            );
        }
        return Ok(named_for_run(flag.display().to_string(), "`--python`"));
    }

    // what the project says its environment is, which is what the checker used.
    // a configured environment that cannot be resolved is an error rather than
    // something to fall past: `by check` refuses it outright, and running on a
    // different python than the one just type-checked against — reporting it as
    // a version mismatch, which names the wrong cause — is how the two commands
    // came to disagree in the first place
    if let Some(configured) = configured_environment(project) {
        return match interpreter_in_environment(&configured, SysPrefixPathOrigin::PythonCliFlag) {
            Ok(interpreter) => Ok(named(interpreter, "`environment.python`")),
            Err(NoInterpreter::Missing) => Err(anyhow::anyhow!(
                "`environment.python` is `{}`, which is not a python environment with an \
                 interpreter to run on",
                configured.display()
            )),
            Err(why @ NoInterpreter::Several(_)) => Err(anyhow::anyhow!(
                "`environment.python` is `{}`, which {why}",
                configured.display()
            )),
        };
    }

    let discovered = discovered_environment(project.root().as_std_path())?;
    if let Some(found) = &discovered
        && !found.is_from_path
    {
        return Ok(found.clone());
    }

    if let Ok(python) = std::env::var(EnvVars::PYTHON) {
        return Ok(named_for_run(python, "`PYTHON`"));
    }

    Ok(discovered.unwrap_or_else(|| Interpreter {
        is_unknown_to_checker: true,
        ..python_on_path()
    }))
}

/// the bare `python3`, which is run as it is written
fn python_on_path() -> Interpreter {
    Interpreter {
        path: "python3".to_owned(),
        origin: "`PATH`".to_owned(),
        is_unknown_to_checker: false,
        is_from_path: true,
    }
}

/// The environment the project configures, as an absolute path: the project's own setting,
/// else the user-level one, as `by check` combines them.
fn configured_environment(project: &ProjectMetadata) -> Option<PathBuf> {
    let root = project.root();
    let system = OsSystem::new(root);
    let options = project.to_merged_options();
    let configured = options.options().environment.as_ref()?.python.as_ref()?;
    Some(PathBuf::from(configured.absolute(root, &system).as_str()))
}

/// The environment discovery finds for this project: an activated virtual
/// environment, a conda environment, or a `.venv` at the project root — and,
/// failing all of those, whatever python is on `PATH`.
///
/// an environment that holds no interpreter is still the one the project's imports are resolved
/// against, so it is refused rather than passed over for another python, which would run the
/// program without them
fn discovered_environment(root: &Path) -> anyhow::Result<Option<Interpreter>> {
    let Some(sys_root) = SystemPath::from_std_path(root) else {
        return Ok(None);
    };
    let system = OsSystem::new(sys_root);
    let environment = match PythonEnvironment::discover(Some(sys_root), &system) {
        Ok(Some(environment)) => environment,
        Ok(None) => return Ok(None),
        // the environment that was named is none, which the checker says as it finds it too
        Err(_) => return Ok(Some(python_on_path())),
    };
    // discovery ends by falling back to whatever python is on `PATH`, which is
    // an interpreter but not a *project* environment — the difference is what
    // decides whether it outranks `$PYTHON`, and what a new project targets
    let is_from_path = matches!(
        environment.origin(),
        SysPrefixPathOrigin::PythonBinary | SysPrefixPathOrigin::SelfEnvironment
    );
    let interpreter = match environment.interpreter(&system) {
        Ok(interpreter) => interpreter,
        Err(_) if is_from_path => return Ok(None),
        Err(why) => anyhow::bail!(
            "the project's python environment is `{}`, from {}, which {why}, so nothing can run \
             on it",
            &**environment.sys_prefix(),
            environment.origin()
        ),
    };
    Ok(Some(Interpreter {
        path: interpreter.to_string(),
        origin: environment.origin().to_string(),
        is_unknown_to_checker: is_from_path,
        is_from_path,
    }))
}

/// The interpreter inside the environment rooted at `path`. a relative `path` is taken from the
/// working directory, and what is no environment has none
fn interpreter_in_environment(
    path: &Path,
    origin: SysPrefixPathOrigin,
) -> Result<String, NoInterpreter> {
    let path = std::path::absolute(path).map_err(|_| NoInterpreter::Missing)?;
    let sys_path = SystemPath::from_std_path(&path).ok_or(NoInterpreter::Missing)?;
    let system = OsSystem::new(sys_path);
    PythonEnvironment::new(sys_path, origin, &system)
        .map_err(|_| NoInterpreter::Missing)?
        .interpreter(&system)
        .map(|interpreter| interpreter.to_string())
}
