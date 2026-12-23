//! `by export-environment`: the python environment a project runs in, packed for an editor on
//! another machine to check the project against
//!
//! an editor on one machine can run a project on another: in a container, over ssh, in wsl. what the
//! project imports is installed there, and the editor's `by server` is here. so the `by` there packs
//! the environment `by run` would run the project in, the editor unpacks it here, and names the
//! directory it unpacked it into as `environment.python`
//!
//! the archive is an environment of the kind the checker reads anywhere: a `pyvenv.cfg` beside one
//! directory of installed packages, extending another such environment for each further one, in the
//! order the checker there searches them, whose `home` is a python with its standard library and no
//! interpreter. every path in it is a path of the editor's machine, whose syntax need not be this
//! one's, and so is handled as text, see [`EditorPath`]
//!
//! a `.pth` names directories of this machine, an editable install's source above all, and so does
//! `PYTHONPATH`. each is written as the directory of the editor's machine holding the same files: the
//! project's own, where `--map` says which that is, and one of the archive for every other, see
//! [`Packer::relocate`]. installed packages are packed whole, and of a directory named like that what
//! the checker reads, see [`sources`]

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::{self, BufWriter, Read as _, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Context;
use by_stage::project::run_project_database;
use ruff_db::system::{OsSystem, SystemPath, SystemPathBuf};
use ruff_python_ast::PySourceType;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use sha2::{Digest, Sha256};
use ty_ide::django_app_resource_directories;
use ty_module_resolver::{
    EditableHook, SearchedDirectory, editable_search_paths, is_module_file, is_pth_file,
    pth_line_directory,
};
use ty_project::Db as _;
use ty_site_packages::PythonVersionSource;
use unicode_normalization::UnicodeNormalization;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::ExitStatus;
use crate::by_commands::{ResolvedProject, RunEnvironment};
use sources::Sources;

mod sources;

/// what the environment is, beside the archive of it
const DESCRIPTION: &str = "environment.json";

/// the environment itself
const ARCHIVE: &str = "environment.zip";

/// the directory of the archive its `home` is in: a python with its standard library
const BASE: &str = "python";

/// the directories of the standard library's that hold installed packages. the checker searches
/// them where the environment shows them, which is not where the standard library is
const PACKAGE_DIRECTORIES: &[&str] = &["site-packages", "dist-packages"];

/// why one of two names is left out where a file system can take them for one
const DIFFERS_IN_CASE: &str = "its name differs from another's beside it only in case";

/// how much of a file is read to tell whether it is binary
const BINARY_PROBE: u64 = 8 * 1024;

pub(crate) struct ExportFlags<'a> {
    /// `--out`: the directory of this machine to write to
    pub(crate) out: &'a Path,
    /// `--installed-at`: where the editor unpacks the archive
    pub(crate) installed_at: &'a str,
    /// `--map`: each `FROM=TO`, a directory of this machine and the one of the editor's holding the
    /// same files
    pub(crate) maps: &'a [String],
    /// `--unless`: the fingerprint of the environment the editor has
    pub(crate) unless: Option<&'a str>,
    /// `--python`: the interpreter, or the environment holding it
    pub(crate) python: Option<&'a Path>,
    /// `--source-root`: directories the project's modules resolve from besides its own
    pub(crate) source_roots: &'a [SystemPathBuf],
}

/// `environment.json`
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Description {
    /// changes with anything that changes what the archive holds
    fingerprint: String,
    /// whether the fingerprint is another than the editor's, and so the archive is written
    changed: bool,
    #[serde(flatten)]
    python: PythonDescription,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PythonDescription {
    /// the interpreter, a path of this machine
    python: String,
    /// its `sys.prefix`
    prefix: String,
    /// its version, `3.14`
    python_version: String,
    /// the platform the project is checked for here, as the `python-platform` option takes one
    python_platform: String,
}

pub(crate) fn cmd_export_environment(flags: &ExportFlags<'_>) -> anyhow::Result<ExitStatus> {
    let installed_at = EditorPath::parse(flags.installed_at)
        .with_context(|| format!("`--installed-at` is `{}`", flags.installed_at))?;
    let mapped = flags
        .maps
        .iter()
        .map(|map| {
            mapped_directory(map, installed_at.syntax)
                .with_context(|| format!("`--map` is `{map}`"))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    for (index, (from, to)) in mapped.iter().enumerate() {
        if let Some((_, other)) = mapped[..index]
            .iter()
            .find(|(earlier, other)| earlier == from && other != to)
        {
            anyhow::bail!(
                "`--map` says of `{}` both that `{other}` holds its files and that `{to}` does",
                from.display()
            );
        }
        // no error: what an editor maps is what it has copies of, which need not all be here
        if !from.is_dir() {
            warn_unmapped(from);
        }
    }

    let cwd = std::env::current_dir().context("failed to get current directory")?;
    let project = ResolvedProject::discover(&cwd, flags.source_roots)?;
    let environment = RunEnvironment::discover(&project, flags.python)?;
    let checked_against = environment.checked_against();
    let RunEnvironment { interpreter, probe } = environment;
    let probe = probe.with_context(|| {
        format!(
            "could not ask `{}`, the interpreter from {}, which environment it runs in",
            interpreter.path, interpreter.origin
        )
    })?;

    let db = run_project_database(&project.discovered, checked_against.as_ref())?;
    let settings = db.project().program_settings(&db);
    let checked = match &settings.python_environment {
        Ok(Some(checked)) => checked,
        Ok(None) => anyhow::bail!("the project has no python environment"),
        Err(error) => anyhow::bail!("{error}"),
    };
    let system = OsSystem::new(project.metadata().root());
    let python = PythonDescription {
        python: interpreter_path(&interpreter.path, probe.executable)?,
        prefix: probe.prefix.to_string(),
        python_version: probe.version.to_string(),
        python_platform: settings.python_platform.to_string(),
    };
    // the checker's own answer where it asks the environment: it reads the packages of that
    // version, and has to there too. a version the project sets is set there as well. and where
    // neither says one the checker here falls back on its default, which is no reason for the one
    // there not to know the interpreter's
    let version = match &settings.python_version.source {
        PythonVersionSource::PyvenvCfgFile(_)
        | PythonVersionSource::InstallationDirectoryLayout { .. } => {
            settings.python_version.version.to_string()
        }
        _ => python.python_version.clone(),
    };

    // before the environment is read, which can hold it
    make_private(flags.out).with_context(|| format!("could not make {}", flags.out.display()))?;
    let out = canonical(flags.out);
    let directories = |paths: Vec<&SystemPath>| -> Vec<PathBuf> {
        // `lib64` is a link to `lib` in most environments, which names one directory twice
        let mut searched = FxHashSet::default();
        paths
            .into_iter()
            .map(|path| canonical(path.as_std_path()))
            .filter(|path| searched.insert(path.clone()))
            .collect()
    };
    let resolver = db.project().program(&db).resolver_environment(&db);
    let editable: Vec<&SystemPath> = editable_search_paths(&db, resolver).collect();
    // the templates of an app are below the directory it was found in, which is as a `.pth` or
    // `PYTHONPATH` has it: that can be by way of a link, as an installation that is replaced whole
    // has one
    let templates = django_app_resource_directories(&db)
        .into_iter()
        .map(|template| {
            let searched = editable
                .iter()
                .copied()
                .chain(
                    settings
                        .search_paths
                        .python_path()
                        .iter()
                        .map(|path| &**path),
                )
                .chain([project.metadata().root()])
                .filter_map(|searched| Some((searched, template.strip_prefix(searched).ok()?)))
                .max_by_key(|(searched, _)| searched.as_str().len());
            match searched {
                Some((searched, below)) => {
                    canonical(searched.as_std_path()).join(below.as_std_path())
                }
                None => template.as_std_path().to_path_buf(),
            }
        })
        .collect();
    let environment = Environment {
        packages: directories(settings.search_paths.site_packages_paths().collect()),
        python_path: directories(
            settings
                .search_paths
                .python_path()
                .iter()
                .map(|path| &**path)
                .collect(),
        ),
        standard_library: checked
            .real_stdlib_path(&system)
            .ok()
            .map(|path| canonical(path.as_std_path())),
        version,
        editable: directories(editable),
        project: canonical(project.metadata().root().as_std_path()),
        templates,
    };
    let archive = Packer {
        installed_at,
        mapped,
        written: [ARCHIVE, DESCRIPTION].map(|name| out.join(name)),
        entries: Vec::new(),
        pths: Vec::new(),
        leads_to: Vec::new(),
        carried: FxHashMap::default(),
        followed: FxHashSet::default(),
    }
    .pack(&environment);
    let fingerprint = archive.fingerprint(flags, &python)?;
    let changed = flags.unless != Some(fingerprint.as_str());

    // the archive first: a description that says it changed is one of an archive that is there
    if changed {
        write_whole(flags.out, ARCHIVE, |file| archive.write(file))?;
    }
    let description = Description {
        fingerprint,
        changed,
        python,
    };
    write_whole(flags.out, DESCRIPTION, |file| {
        Ok(serde_json::to_writer(file, &description)?)
    })?;
    Ok(ExitStatus::Success)
}

/// the interpreter `by run` starts as `path`, as a path that names it from any directory
///
/// one named without a directory is found on `PATH`, and only it says where it was
fn interpreter_path(path: &str, executable: Option<PathBuf>) -> anyhow::Result<String> {
    let is_bare = Path::new(path).components().count() == 1;
    let path = match executable {
        Some(executable) if is_bare => executable,
        _ => std::path::absolute(path).with_context(|| format!("could not find `{path}`"))?,
    };
    Ok(path.display().to_string())
}

/// the two directories a `--map` names, the one of this machine canonical
///
/// a directory's name can have a `=` in it, so the one that separates the two is the one an absolute
/// path of the editor's machine follows
fn mapped_directory(map: &str, syntax: Syntax) -> anyhow::Result<(PathBuf, EditorPath)> {
    let read = |separator: usize| (&map[..separator], &map[separator + 1..]);
    let mut separators = map.match_indices('=').map(|(at, _)| at).filter(|at| {
        EditorPath::parse(read(*at).1).is_ok_and(|directory| directory.syntax == syntax)
    });
    let separator = separators.next();
    if let (Some(first), Some(second)) = (separator, separators.next()) {
        let ((from, to), (other_from, other_to)) = (read(first), read(second));
        anyhow::bail!(
            "it says both that `{to}` holds the files of `{from}` and that `{other_to}` holds \
             those of `{other_from}`"
        );
    }
    let (from, to) = separator
        .map(read)
        .or_else(|| map.split_once('='))
        .context("it is not of the form `FROM=TO`")?;
    let from = Path::new(from);
    anyhow::ensure!(
        from.is_absolute(),
        "`{}` is not an absolute path of this machine",
        from.display()
    );
    let to = EditorPath::parse(to)?;
    anyhow::ensure!(
        to.syntax == syntax,
        "`{to}` and the directory `--installed-at` names are paths of different systems"
    );
    Ok((canonical(from), to))
}

/// make the directory at `path`, and each above it that is not there, for its owner alone to enter:
/// what is written there can be read by whoever reaches it, and holds the source of what the
/// project imports. one that is there is left as whoever made it has it
fn make_private(path: &Path) -> io::Result<()> {
    let mut directory = fs::DirBuilder::new();
    directory.recursive(true);
    #[cfg(unix)]
    directory.mode(0o700);
    directory.create(path)
}

/// `path` with its symlinks resolved, or as it is where there is nothing at it
fn canonical(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// write `name` in `directory` with `write`, to be seen there whole or not at all
fn write_whole(
    directory: &Path,
    name: &str,
    write: impl FnOnce(&mut fs::File) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let path = directory.join(name);
    let context = || format!("could not write {}", path.display());
    let builder = &mut tempfile::Builder::new();
    // a temporary file is its owner's alone unless told otherwise, and the editor that fetches this
    // one may be another user, as from a directory a container shares
    #[cfg(unix)]
    builder.permissions(fs::Permissions::from_mode(0o666));
    let mut file = builder.tempfile_in(directory).with_context(context)?;
    write(file.as_file_mut()).with_context(context)?;
    file.persist(&path).with_context(context)?;
    Ok(())
}

/// how a system writes its paths
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Syntax {
    Posix,
    Windows,
}

impl Syntax {
    /// why no file is called `name` where paths are written so, `None` where one can be
    fn refuses(self, name: &str) -> Option<&'static str> {
        // which a line of a `.pth` or a `pyvenv.cfg` cannot hold either
        if name.contains(char::is_control) {
            return Some("its name holds a control character");
        }
        if self == Self::Posix {
            return None;
        }
        if name.contains('\\') {
            return Some("its name holds a backslash");
        }
        if name
            .chars()
            .any(|character| matches!(character, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        {
            return Some("its name holds a character windows allows in none");
        }
        if name.ends_with(['.', ' ']) {
            return Some("windows drops the end of its name");
        }
        let stem = name.split('.').next().unwrap_or(name).trim_end();
        let is_device = ["CON", "PRN", "AUX", "NUL"]
            .iter()
            .any(|device| stem.eq_ignore_ascii_case(device))
            || stem.get(..3).is_some_and(|port| {
                ["COM", "LPT"]
                    .iter()
                    .any(|kind| port.eq_ignore_ascii_case(kind))
            }) && matches!(
                &stem[3..],
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            );
        is_device.then_some("its name is a device's on windows")
    }
}

/// an absolute path of the editor's machine, which this one can be told but not ask about
#[derive(Debug, Clone, PartialEq, Eq)]
struct EditorPath {
    text: String,
    syntax: Syntax,
}

impl EditorPath {
    fn parse(text: &str) -> anyhow::Result<Self> {
        let bytes = text.as_bytes();
        let has_drive =
            matches!(bytes, [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic());
        // `\\server\share`
        let is_share = text
            .strip_prefix(r"\\")
            .is_some_and(|share| !share.is_empty() && !share.starts_with(['/', '\\']));
        let (syntax, text) = if text.starts_with('/') {
            (Syntax::Posix, text.trim_end_matches('/').to_owned())
        } else if has_drive || is_share {
            let text = text.replace('/', r"\");
            (Syntax::Windows, text.trim_end_matches('\\').to_owned())
        } else {
            anyhow::bail!("`{text}` is not an absolute path of the editor's machine");
        };
        // a `.pth` and a `pyvenv.cfg` hold a path as a line, read without the space at its end
        anyhow::ensure!(
            !text.contains(char::is_control) && text.trim_end() == text,
            "`{text}` cannot be written as a line of a file"
        );
        Ok(Self { text, syntax })
    }

    /// the path of `relative`, whose components are separated by `/`, below this one
    fn join(&self, relative: &str) -> Self {
        let mut text = self.text.clone();
        for component in relative
            .split('/')
            .filter(|component| !component.is_empty())
        {
            text.push(match self.syntax {
                Syntax::Posix => '/',
                Syntax::Windows => '\\',
            });
            text.push_str(component);
        }
        Self {
            text,
            syntax: self.syntax,
        }
    }
}

impl fmt::Display for EditorPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.syntax {
            // the root, which `parse` left nothing of
            Syntax::Posix if self.text.is_empty() => f.write_str("/"),
            Syntax::Windows if self.text.ends_with(':') => write!(f, "{}\\", self.text),
            _ => f.write_str(&self.text),
        }
    }
}

/// the path in the archive of `name` in the directory at `directory`
fn child(directory: &str, name: &str) -> String {
    if directory.is_empty() {
        name.to_owned()
    } else {
        format!("{directory}/{name}")
    }
}

/// each directory on the way down from `directory` to `path`, the latter included, by name, `None`
/// where `path` is not at or below it
fn below<'a>(directory: &Path, path: &'a Path) -> Option<Vec<(&'a str, PathBuf)>> {
    let mut at = directory.to_path_buf();
    path.strip_prefix(directory)
        .ok()?
        .components()
        .map(|component| {
            let name = component.as_os_str().to_str()?;
            at.push(name);
            Some((name, at.clone()))
        })
        .collect()
}

/// whether the directory at `path` is a python environment of its own: what says it is one, of a
/// virtual environment and of conda's, and where one has its interpreter
fn is_environment(path: &Path) -> bool {
    (path.join("pyvenv.cfg").is_file() || path.join("conda-meta").is_dir())
        && ["bin", "Scripts"]
            .iter()
            .any(|programs| path.join(programs).is_dir())
}

/// a `.pth` of a directory of installed packages, read
enum Pth {
    /// one that runs the import hook of an editable install of a basedpython project
    Hook {
        module: String,
        build: Named,
    },
    Lines(Vec<PthLine>),
}

enum PthLine {
    /// a line that names no directory
    Other(String),
    Directory(Named),
}

/// a directory a `.pth` names
struct Named {
    /// the line naming it
    line: String,
    /// canonical, or as the line has it where there is no such directory
    path: PathBuf,
    exists: bool,
}

impl Named {
    fn new(line: &str, path: &Path) -> Self {
        Self {
            line: line.to_owned(),
            path: canonical(path),
            exists: path.is_dir(),
        }
    }

    /// the line of a `.pth` that names no directory, for one that is nowhere
    fn commented(&self) -> String {
        format!("# {}", self.line)
    }
}

impl Pth {
    /// the `.pth` called `name` in `directory`, `None` for one the checker does not read
    fn read(directory: &Path, name: &str) -> Option<Self> {
        let text = fs::read_to_string(directory.join(name)).ok()?;
        let hook = EditableHook::of_pth(&text)
            .filter(|hook| directory.join(format!("{}.py", hook.module)).is_file());
        if let Some(EditableHook { module, build }) = hook {
            return Some(Self::Hook {
                module: module.to_owned(),
                build: Named::new(text.trim_end(), build.as_std_path()),
            });
        }
        let directory = SystemPath::from_std_path(directory)?;
        Some(Self::Lines(
            text.lines()
                .map(|line| match pth_line_directory(line, directory) {
                    Some(path) => PthLine::Directory(Named::new(line, path.as_std_path())),
                    None => PthLine::Other(line.to_owned()),
                })
                .collect(),
        ))
    }

    fn directories(&self) -> impl Iterator<Item = &Named> {
        let (hook, lines) = match self {
            Self::Hook { build, .. } => (Some(build), &[][..]),
            Self::Lines(lines) => (None, &lines[..]),
        };
        hook.into_iter()
            .chain(lines.iter().filter_map(|line| match line {
                PthLine::Directory(named) => Some(named),
                PthLine::Other(_) => None,
            }))
    }

    /// the text of the `.pth` on the editor's machine, `relocate` saying where on it a directory
    /// of this one is
    fn relocated(&self, relocate: impl Fn(&Path) -> Option<EditorPath>) -> String {
        match self {
            Self::Hook { module, build } => match relocate(&build.path) {
                Some(path) => EditableHook::pth(module, &path.to_string()),
                None => format!("{}\n", build.commented()),
            },
            Self::Lines(lines) => lines
                .iter()
                .map(|line| match line {
                    PthLine::Other(line) => format!("{line}\n"),
                    PthLine::Directory(named) => match relocate(&named.path) {
                        Some(path) => format!("{path}\n"),
                        None => format!("{}\n", named.commented()),
                    },
                })
                .collect(),
        }
    }
}

/// the environment the project is checked against here, each of its directories canonical
struct Environment {
    /// the directories of installed packages, in the order they are searched
    packages: Vec<PathBuf>,
    /// the directories of `PYTHONPATH`, in its order
    python_path: Vec<PathBuf>,
    standard_library: Option<PathBuf>,
    /// the python version the checker takes it to be of, `3.14`
    version: String,
    /// the directories editable installs have the checker search for modules
    editable: Vec<PathBuf>,
    /// the directory of the project
    project: PathBuf,
    /// the directories of apps django's checks look templates and static files up in, below the canonical
    /// path of the directory that is searched for the app each is of
    templates: Vec<PathBuf>,
}

/// what an archive holds, before any of it is read
struct Archive {
    /// by path, its components separated by `/`, a directory before what it holds
    entries: Vec<(String, Content)>,
    /// see [`Packer::leads_to`]
    leads_to: Vec<(String, PathBuf)>,
}

enum Content {
    Directory,
    Text(String),
    File {
        source: PathBuf,
        /// whether it is packed as it is when it is binary too
        is_whole: bool,
        size: u64,
        modified: Option<SystemTime>,
    },
}

/// makes an [`Archive`] of an [`Environment`]
struct Packer {
    /// where the archive is unpacked
    installed_at: EditorPath,
    /// what `--map` names, canonical
    mapped: Vec<(PathBuf, EditorPath)>,
    /// the files this command writes, which are of no environment
    written: [PathBuf; 2],
    entries: Vec<(String, Content)>,
    /// each `.pth` the checker reads, by the index of its entry, whose text names where everything
    /// is carried to and so is written last
    pths: Vec<(usize, Pth)>,
    /// where each directory that is carried whole is, and each link, canonical, by its path in the
    /// archive: one can come to lead elsewhere, to files of the same sizes and times
    leads_to: Vec<(String, PathBuf)>,
    /// each directory that is carried, canonical
    carried: FxHashMap<PathBuf, Carried>,
    /// each link to a directory that was followed, by where it is, see [`Self::carry`]
    followed: FxHashSet<PathBuf>,
}

/// where the archive has a directory
struct Carried {
    /// its path in the archive
    archived: String,
    /// how many components the directory it is carried with has: [`Packer::relocate`] goes by the
    /// nearest directory above
    depth: usize,
}

/// which directory of this machine is carried whole, as it is in the environment
#[derive(Clone, Copy, PartialEq, Eq)]
enum RootKind {
    /// installed packages, whose `.pth` files are read
    Packages,
    StandardLibrary,
}

/// a directory being carried
struct Directory<'a> {
    /// the one it is carried with, canonical
    root: &'a Path,
    /// as it was reached
    path: PathBuf,
    /// canonical
    real: PathBuf,
    /// its path in the archive
    archived: String,
    /// whether it was reached through a link
    is_linked: bool,
}

impl Packer {
    fn pack(mut self, environment: &Environment) -> Archive {
        let Environment {
            packages,
            python_path,
            standard_library,
            version,
            editable,
            project,
            templates,
        } = environment;
        let (library, home) = match self.installed_at.syntax {
            // the checker takes the prefix of a python from where its interpreter would be, which
            // is beside the standard library on windows
            Syntax::Posix => (format!("lib/python{version}"), format!("{BASE}/bin")),
            Syntax::Windows => ("Lib".to_owned(), BASE.to_owned()),
        };
        // the environment itself, and each it extends
        let environments: Vec<String> = (0..packages.len().max(1))
            .map(|index| match index {
                0 => String::new(),
                _ => format!("extended/{index}"),
            })
            .collect();

        for (directory, environment) in packages.iter().zip(&environments) {
            self.carry_root(
                directory,
                child(environment, &format!("{library}/site-packages")),
                RootKind::Packages,
            );
        }
        if packages.is_empty() {
            self.push(format!("{library}/site-packages"), Content::Directory);
        }
        if let Some(directory) = standard_library {
            self.carry_root(
                directory,
                format!("{BASE}/{library}"),
                RootKind::StandardLibrary,
            );
        }
        self.push(home.clone(), Content::Directory);

        // a directory sorts before those below it, which are then carried with it
        let named: BTreeSet<PathBuf> = self
            .pths
            .iter()
            .flat_map(|(_, pth)| pth.directories())
            .filter(|named| named.exists)
            .map(|named| &named.path)
            .chain(python_path)
            .cloned()
            .collect();
        let named: Vec<PathBuf> = named
            .into_iter()
            .filter(|named| self.relocate(named).is_none())
            .collect();
        let mapped = self.mapped.iter().map(|(from, _)| from);
        let sources = Sources::new(
            named.clone(),
            packages.iter().chain(standard_library).cloned().collect(),
            named.iter().chain(editable).cloned().collect(),
            mapped.chain([project]).cloned().collect(),
            templates.iter().cloned().collect(),
        );
        let mut others = 0;
        for source in named {
            // the one it is in can have been carried by now
            if self.relocate(&source).is_none() {
                self.carry_source(&sources, &source, &format!("editable/{others}"));
                others += 1;
            }
        }

        for (index, pth) in std::mem::take(&mut self.pths) {
            let text = pth.relocated(|path| self.relocate(path));
            self.entries[index].1 = Content::Text(text);
        }
        for (index, environment) in environments.iter().enumerate() {
            let mut lines = vec![
                format!("home = {}", self.installed_at.join(&home)),
                "include-system-site-packages = false".to_owned(),
                format!("version = {version}"),
            ];
            if let Some(extended) = environments.get(index + 1) {
                // `extends-environment` is uv's, and read only of an environment that says it is
                lines.push("uv = true".to_owned());
                lines.push(format!(
                    "extends-environment = {}",
                    self.installed_at.join(extended)
                ));
            }
            if index == 0 {
                lines.extend(
                    python_path
                        .iter()
                        .filter_map(|directory| self.relocate(directory))
                        .map(|directory| format!("python-path = {directory}")),
                );
            }
            self.push(
                child(environment, "pyvenv.cfg"),
                Content::Text(lines.join("\n") + "\n"),
            );
        }
        Archive {
            entries: self.entries,
            leads_to: self.leads_to,
        }
    }

    /// the directory of the editor's machine that holds what `path`, canonical, holds: where the
    /// archive has it, or its counterpart in the nearest directory above it that is mapped, the
    /// nearer of the two directories they are in saying which
    ///
    /// an environment inside a mapped directory is this machine's own, and the editor's copy of the
    /// directory need not hold it. nor does the copy hold a directory with a name there is none of
    /// on the editor's machine
    fn relocate(&self, path: &Path) -> Option<EditorPath> {
        let syntax = self.installed_at.syntax;
        let carried = self
            .carried
            .get(path)
            .map(|carried| (carried.depth, self.installed_at.join(&carried.archived)));
        let mapped = self.mapped.iter().filter_map(|(from, to)| {
            let below = below(from, path)?;
            if below.iter().any(|(name, directory)| {
                syntax.refuses(name).is_some() || is_environment(directory)
            }) {
                return None;
            }
            let to = below.iter().fold(to.clone(), |to, (name, _)| to.join(name));
            Some((from.components().count(), to))
        });
        // the last of equals is kept, and a directory both mapped and carried is the project's. a line
        // of a file that names a directory is read without the space at its end
        carried
            .into_iter()
            .chain(mapped)
            .filter(|(_, to)| to.text.trim_end() == to.text)
            .max_by_key(|(depth, _)| *depth)
            .map(|(_, to)| to)
    }

    fn push(&mut self, name: String, content: Content) {
        self.entries.push((name, content));
    }

    /// carry `directory`, canonical, and all it holds, as `archived`
    fn carry_root(&mut self, directory: &Path, archived: String, kind: RootKind) {
        self.leads_to
            .push((archived.clone(), directory.to_path_buf()));
        self.carry(
            &Directory {
                root: directory,
                path: directory.to_path_buf(),
                real: directory.to_path_buf(),
                archived,
                is_linked: false,
            },
            Some(kind),
        );
    }

    /// carry what the checker reads of `root`, canonical, which a `.pth` or `PYTHONPATH` names, as
    /// `archived`: its files, and the directories they are in
    fn carry_source(&mut self, sources: &Sources, root: &Path, archived: &str) {
        let depth = root.components().count();
        let source = sources.find(root);
        self.leads_to
            .push((archived.to_owned(), root.to_path_buf()));
        self.leads_to.extend(
            source
                .links
                .into_iter()
                .map(|(link, to)| (child(archived, &link), to)),
        );
        self.push(archived.to_owned(), Content::Directory);
        let carried = |archived: String| Carried { archived, depth };
        // over where another directory that holds it has it, by a name no line can have
        self.carried
            .insert(root.to_path_buf(), carried(archived.to_owned()));

        // by the name it would be unpacked as where names are told apart the least, each path that
        // is carried, and each that is not
        let mut taken: FxHashSet<String> = FxHashSet::default();
        let mut placed: FxHashSet<&str> = FxHashSet::default();
        let mut left_out: FxHashSet<&str> = FxHashSet::default();
        let directories = source.directories.keys().map(|relative| (relative, None));
        let files = source.files.iter();
        for (relative, file) in
            directories.chain(files.map(|(relative, path)| (relative, Some(path))))
        {
            if relative.is_empty() {
                continue;
            }
            // the directories it is in, and then itself
            let ends = relative.match_indices('/').map(|(end, _)| end);
            let is_left_out = ends.chain([relative.len()]).any(|end| {
                let part = &relative[..end];
                if placed.contains(part) {
                    return false;
                }
                if left_out.contains(part) {
                    return true;
                }
                let name = part.rsplit('/').next().unwrap_or(part);
                let folded = folded(part);
                let reason = if taken.contains(&folded) {
                    Some(DIFFERS_IN_CASE)
                } else {
                    self.refuses(name)
                };
                if let Some(reason) = reason {
                    warn_left_out(&root.join(part), &reason);
                    left_out.insert(part);
                    return true;
                }
                taken.insert(folded);
                placed.insert(part);
                if file.is_none() || end < relative.len() {
                    let archived = child(archived, part);
                    if let Some(directory) = source.directories.get(part)
                        && !directory.is_linked
                    {
                        self.carried
                            .entry(directory.real.clone())
                            .or_insert_with(|| carried(archived.clone()));
                    }
                    self.push(archived, Content::Directory);
                }
                false
            });
            let Some(path) = file.filter(|_| !is_left_out) else {
                continue;
            };
            let archived = child(archived, relative);
            if path.is_symlink() {
                self.leads_to.push((archived.clone(), canonical(path)));
            }
            let name = relative.rsplit('/').next().unwrap_or(relative);
            match fs::File::open(path).and_then(|file| file.metadata()) {
                Ok(metadata) if metadata.is_file() => self.push(
                    archived,
                    Content::File {
                        source: path.clone(),
                        // any file that is no module is what it holds: an image that is served
                        is_whole: !is_module_file(name) || is_python_source(name),
                        size: metadata.len(),
                        modified: metadata.modified().ok(),
                    },
                ),
                Ok(_) => {}
                Err(error) => warn_left_out(path, &error),
            }
        }
    }

    /// why no file is called `name` in the archive, `None` where one can be
    fn refuses(&self, name: &str) -> Option<&'static str> {
        if name.contains('\\') {
            // a program that unpacks an archive may take one for a separator on any system
            Some("its name holds a backslash")
        } else {
            self.installed_at.syntax.refuses(name)
        }
    }

    /// carry `directory` and all it holds, `root` saying of a directory that is carried whole what
    /// it is
    ///
    /// a link to a directory is carried as what it leads to, since an archive's links are not to be
    /// had on every machine. links that lead to directories holding links would then be carried
    /// once for each way to them, without end where one leads back and of any number where they fan
    /// out. so a link reached through another is followed the first time alone, and one reached
    /// through none is followed always
    fn carry(&mut self, directory: &Directory, root: Option<RootKind>) {
        self.push(directory.archived.clone(), Content::Directory);
        if !directory.is_linked {
            self.carried
                .entry(directory.real.clone())
                .or_insert_with(|| Carried {
                    archived: directory.archived.clone(),
                    depth: directory.root.components().count(),
                });
        }
        let mut taken = FxHashSet::default();
        let Listing {
            entries,
            unread,
            unnamed,
        } = listing(&directory.path);
        for (path, error) in unread {
            warn_left_out(&path, &error);
        }
        for path in unnamed {
            warn_left_out(&path, &"its name is not unicode");
        }
        for Listed {
            name,
            path,
            is_link,
        } in entries
        {
            // through a link. what is not there, or neither a file nor a directory, is nothing to
            // import either
            let metadata = match fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() || metadata.is_dir() => metadata,
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    warn_left_out(&path, &error);
                    continue;
                }
            };
            let real = directory.real.join(&name);
            if metadata.is_dir() {
                // nothing is imported from a hidden directory, and a source tree's are its
                // repository, its caches and its environments
                if name.starts_with('.')
                    || name == "__pycache__"
                    || is_environment(&path)
                    || root == Some(RootKind::StandardLibrary)
                        && PACKAGE_DIRECTORIES.contains(&&*name)
                {
                    continue;
                }
            } else if self.written.contains(&real)
                || Path::new(&name).extension().is_some_and(|x| x == "pyc")
                // a package can be a link into a repository, with what its owner keeps in it
                || (directory.is_linked || is_link)
                    && name.starts_with('.')
                    && !SearchedDirectory::Package.reads(&name)
            {
                continue;
            }
            if let Some(reason) = self.refuses(&name) {
                warn_left_out(&path, &reason);
                continue;
            }
            // said now rather than once it is read, so that the fingerprint is of what is carried
            if metadata.is_file()
                && let Err(error) = fs::File::open(&path)
            {
                warn_left_out(&path, &error);
                continue;
            }
            // one name on a file system that tells neither case nor the composition of a character
            // apart, where the two would be unpacked over each other
            if !taken.insert(folded(&name)) {
                warn_left_out(&path, &DIFFERS_IN_CASE);
                continue;
            }
            let archived = child(&directory.archived, &name);
            if is_link {
                self.leads_to.push((archived.clone(), canonical(&path)));
            }
            if metadata.is_dir() {
                if is_link && !self.followed.insert(real.clone()) && directory.is_linked {
                    warn_left_out(&path, &"it is a link that is packed elsewhere already");
                    continue;
                }
                let real = if is_link { canonical(&path) } else { real };
                // which has no end but that of the file system
                if is_link && real != directory.root && directory.root.starts_with(&real) {
                    warn_left_out(&path, &"it is a link to a directory that holds this one");
                    continue;
                }
                self.carry(
                    &Directory {
                        root: directory.root,
                        real,
                        path,
                        archived,
                        is_linked: directory.is_linked || is_link,
                    },
                    None,
                );
            } else if root == Some(RootKind::Packages)
                && is_pth_file(&name)
                && let Some(pth) = Pth::read(&directory.path, &name)
            {
                self.pths.push((self.entries.len(), pth));
                self.push(archived, Content::Text(String::new()));
            } else {
                self.push(
                    archived,
                    Content::File {
                        source: path,
                        is_whole: is_python_source(&name),
                        size: metadata.len(),
                        modified: metadata.modified().ok(),
                    },
                );
            }
        }
    }
}

impl Archive {
    /// what tells this archive from another without reading what it holds: the size of each file
    /// and when it was last written, with everything else that the archive and its description are
    /// made of
    fn fingerprint(
        &self,
        flags: &ExportFlags<'_>,
        python: &PythonDescription,
    ) -> anyhow::Result<String> {
        let mut hasher = Sha256::new();
        // each part with its length, so that no two lists of parts are one text
        let mut part = |bytes: &[u8]| {
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
        };
        part(by_version::VERSION.as_bytes());
        // the version does not tell two builds of a development version apart
        part(
            by_stage::record::build_identity()
                .unwrap_or_default()
                .as_bytes(),
        );
        part(flags.installed_at.as_bytes());
        for map in flags.maps {
            part(map.as_bytes());
        }
        part(&serde_json::to_vec(python)?);
        for (name, path) in &self.leads_to {
            part(name.as_bytes());
            part(path.as_os_str().as_encoded_bytes());
        }
        for (name, content) in &self.entries {
            part(name.as_bytes());
            match content {
                Content::Directory => part(b"directory"),
                Content::Text(text) => part(text.as_bytes()),
                Content::File { size, modified, .. } => {
                    part(&size.to_le_bytes());
                    let (is_before, from_epoch) = modified.map_or_else(Default::default, |at| {
                        match at.duration_since(SystemTime::UNIX_EPOCH) {
                            Ok(since) => (false, since),
                            Err(error) => (true, error.duration()),
                        }
                    });
                    part(&[u8::from(is_before)]);
                    part(&from_epoch.as_nanos().to_le_bytes());
                }
            }
        }
        Ok(format!("{:x}", hasher.finalize()))
    }

    fn write(&self, file: &mut fs::File) -> anyhow::Result<()> {
        let mut zip = ZipWriter::new(BufWriter::new(file));
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .unix_permissions(0o644);
        for (name, content) in &self.entries {
            match content {
                Content::Directory => {
                    zip.add_directory(&**name, options.unix_permissions(0o755))?;
                }
                Content::Text(text) => {
                    zip.start_file(&**name, options)?;
                    zip.write_all(text.as_bytes())?;
                }
                Content::File {
                    source,
                    is_whole,
                    modified,
                    ..
                } => {
                    let (size, mut text) = match text_of(source, *is_whole) {
                        Ok(text) => text,
                        // deleted since it was listed, as the next fingerprint says
                        Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                        Err(error) => {
                            return Err(error)
                                .with_context(|| format!("could not read {}", source.display()));
                        }
                    };
                    // a file unpacked over another is seen to have changed by when it was written
                    let written = modified
                        .and_then(|modified| jiff::Timestamp::try_from(modified).ok())
                        .and_then(|modified| {
                            let at = jiff::tz::TimeZone::UTC.to_datetime(modified);
                            zip::DateTime::from_date_and_time(
                                u16::try_from(at.year()).ok()?,
                                u8::try_from(at.month()).ok()?,
                                u8::try_from(at.day()).ok()?,
                                u8::try_from(at.hour()).ok()?,
                                u8::try_from(at.minute()).ok()?,
                                u8::try_from(at.second()).ok()?,
                            )
                            .ok()
                        })
                        .unwrap_or_default();
                    zip.start_file(
                        &**name,
                        options
                            .last_modified_time(written)
                            .large_file(u32::try_from(size).is_err()),
                    )?;
                    io::copy(&mut text, &mut zip)
                        .with_context(|| format!("could not pack {}", source.display()))?;
                }
            }
        }
        zip.finish()?.flush()?;
        Ok(())
    }
}

/// what the archive holds of the file at `path`, and how much that is at most: all of it, or nothing
/// of a binary one unless it `is_whole`, whose being there is all that is asked of it
fn text_of(path: &Path, is_whole: bool) -> io::Result<(u64, impl io::Read)> {
    let mut file = fs::File::open(path)?;
    // one that is written to meanwhile is packed as far as it went
    let mut size = file.metadata()?.len();
    let mut start = Vec::new();
    (&mut file).take(BINARY_PROBE).read_to_end(&mut start)?;
    if !is_whole && start.contains(&0) {
        start.clear();
        size = 0;
    }
    Ok((size, io::Cursor::new(start).chain(file).take(size)))
}

/// `name` as a file system that tells neither case nor the composition of a character apart has it
fn folded(name: &str) -> String {
    // one that is lowercase can still be another's: `ß` is `ss` there, and `ς` is `σ`
    let mut folded = String::new();
    for character in name.nfd().flat_map(char::to_lowercase) {
        // which is another letter than the `i` its uppercase is taken for
        if character == 'ı' {
            folded.push(character);
        } else {
            folded.extend(character.to_uppercase().flat_map(char::to_lowercase));
        }
    }
    folded
}

/// whether the checker reads what the module `name` holds, and not only that it is there
fn is_python_source(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .and_then(PySourceType::try_from_extension)
        .is_some()
}

/// one of what a directory holds
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Listed {
    name: String,
    path: PathBuf,
    is_link: bool,
}

/// what a directory holds
#[derive(Default)]
struct Listing {
    /// in the order of the names
    entries: Vec<Listed>,
    /// what could not be read of it, which can be all of it
    unread: Vec<(PathBuf, io::Error)>,
    /// what has a name that is no text
    unnamed: Vec<PathBuf>,
}

fn listing(directory: &Path) -> Listing {
    let mut listing = Listing::default();
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            listing.unread.push((directory.to_path_buf(), error));
            return listing;
        }
    };
    for entry in entries {
        match entry {
            Ok(entry) => match entry.file_name().into_string() {
                Ok(name) => {
                    listing.entries.push(Listed {
                        name,
                        path: entry.path(),
                        is_link: entry.file_type().is_ok_and(|kind| kind.is_symlink()),
                    });
                }
                Err(_) => listing.unnamed.push(entry.path()),
            },
            Err(error) => listing.unread.push((directory.to_path_buf(), error)),
        }
    }
    listing.entries.sort_unstable();
    listing
}

#[expect(clippy::print_stderr)]
fn warn_unmapped(from: &Path) {
    eprintln!(
        "warning: `--map` names `{}`, where this machine has no directory, so nothing is read \
         from the editor's copy of it",
        from.display()
    );
}

#[expect(clippy::print_stderr)]
fn warn_left_out(path: &Path, reason: &dyn fmt::Display) {
    eprintln!(
        "warning: `{}` is left out of the environment: {reason}",
        path.display()
    );
}

#[cfg(test)]
mod tests {
    use super::{EditorPath, Syntax};

    #[test]
    fn a_path_of_the_editor_s_is_written_as_its_system_writes_one() {
        for (text, joined) in [
            ("/home/me/env", "/home/me/env/lib/a b"),
            ("/home/me/env/", "/home/me/env/lib/a b"),
            ("/", "/lib/a b"),
            (r"C:\env", r"C:\env\lib\a b"),
            ("C:/me/env/", r"C:\me\env\lib\a b"),
            (r"C:\", r"C:\lib\a b"),
            (r"\\wsl$\debian\env", r"\\wsl$\debian\env\lib\a b"),
        ] {
            let path = EditorPath::parse(text).unwrap();
            assert_eq!(path.join("lib/a b").to_string(), joined, "{text}");
        }
        assert_eq!(EditorPath::parse("/").unwrap().to_string(), "/");
        assert_eq!(EditorPath::parse("c:/").unwrap().to_string(), r"c:\");
        for text in [
            "", "env", "./env", r"C:env", r"\env", r"\\", r"\\\env", "/env\n", "/env ",
        ] {
            assert!(EditorPath::parse(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn a_name_the_editor_s_system_cannot_hold_is_refused() {
        for name in ["a.py", "console.py", "com.py", "com10", "é.py", "lpt¤"] {
            assert_eq!(Syntax::Windows.refuses(name), None, "{name}");
        }
        for name in [
            "a:b", "a?", "a.", "a ", "nul", "Aux.py", "COM1.txt", "lpt¹", r"..\a",
        ] {
            assert!(Syntax::Windows.refuses(name).is_some(), "{name}");
        }
        for name in ["a:b", "a?", "a.", "nul", r"a\b"] {
            assert_eq!(Syntax::Posix.refuses(name), None, "{name}");
        }
    }
}
