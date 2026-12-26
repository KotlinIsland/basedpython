//! The output tree itself: what lands where, and what a rebuild takes back.
//!
//! Every file is carried over to the same relative place, `.by` sources being the
//! ones that change on the way (they are transpiled, and, when `build.sources` is
//! on, carried over as well so a downstream basedpython project can read them).
//! A tree laid out as a wheel's rearranges the module roots: a src-layout project's
//! `src/pkg/a.by` is the module `pkg.a`, so it lands at `pkg/a.py`, not `src/pkg/a.py`,
//! and of each root a wheel ships packages from, only the directories the wheel ships and
//! the modules at the top of the root are carried over.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use ruff_db::files::{File, system_path_to_file};
use ruff_db::system::{SystemPath, SystemPathBuf};
use ty_module_resolver::{
    BuildInput, DistributionName, LaidOutTree, MIRROR_IMPORT_RULE, ModuleName, Origin,
    PythonSearch, SCRIPT_IMPORT_RULE, ShadowedModule, ShippedDirectory, Started, WHEEL_IMPORT_RULE,
    WheelTree, imported_names, is_module_file, left_out_by_the_build, packaging_roots,
    program_imports, script_head, shadowed_imports, shadowed_modules, started_either_way,
};
use ty_project::{Db as _, ProjectDatabase};
use ty_python_semantic::suppressed_reports;

use crate::packages::{marked_directories, stage_package_initializers, staged_packages};
use crate::project::{BY_SOURCES, project_sources};
use crate::record::BY_BUILD_FILENAME;
use crate::runtime::RuntimeLayout;
use crate::sourcemap::BY_SOURCEMAP_FILENAME;
use crate::verbatim::stage_verbatim;

/// The name of the file that records what the last build wrote.
///
/// A build that only ever adds files leaves the output tree accumulating modules
/// that were deleted from the source months ago. They keep importing, so nothing
/// locally ever notices — until a wheel built from the same tree ships them, or
/// until one shadows a module that moved. The manifest is what makes the output a
/// mirror rather than a pile: what the previous build wrote and this one did not
/// is deleted.
///
/// Being there is also what marks the tree as a build output: the project the build
/// was made from leaves it out of its own files — see [`ty_project::build_output`].
const MANIFEST_FILENAME: &str = ty_project::build_output::BUILD_MANIFEST;

/// the line a manifest starts with, before the paths it records
const MANIFEST_HEADER: &str = "# written by `by build`; delete it and stale output stays\n";

/// the file of a build tree that lists the files of an extension module an editable install of the
/// project compiled into the tree, one path a line, relative to the tree, `/` between its names
///
/// the packaging backend writes it (`python/basedpython/build.py`, `COMPILED_EXTENSION_RECORD`).
/// the module is compiled from a crate, which no build reads, so a build leaves it as it is: it is
/// not deleted, and another build of it the project keeps in its sources is not laid out beside it,
/// where python could import that one instead
const COMPILED_EXTENSION_RECORD: &str = ".by-extension";

/// how a build lays the project's files out in its tree
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TreeLayout {
    /// the packages of the roots a wheel ships packages from and the modules at their top, laid
    /// out in one directory, each file below the deepest root holding it: any other file, as a
    /// readme or `src/.gitignore`, is read but not laid out ([`WheelContents`])
    Wheel,
    /// every file at its path below the project root, as the project is: a module root is a
    /// directory of the tree, which the program is given on `PYTHONPATH` in the order the checker
    /// reads them
    #[default]
    Mirror,
}

impl TreeLayout {
    /// the layout of a tree whose record names none, which was written before mirrors were
    pub(crate) fn recorded_before_mirrors() -> Self {
        TreeLayout::Wheel
    }
}

/// An output tree being written.
pub struct Staging {
    out: PathBuf,
    /// relative destination -> the source it came from, for collision reporting
    written: BTreeMap<PathBuf, Option<PathBuf>>,
    /// destinations another writer produced -> the source each was produced from, held apart
    /// from `written` so a source that would land on one is reported rather than overwriting it
    recorded: BTreeMap<PathBuf, PathBuf>,
    /// whether the tree is known to carry a manifest already — see [`Self::mark_as_output`]
    marked: bool,
    /// relative destination of each initializer written for a directory package -> the
    /// project directory it is the package of
    initializers: BTreeMap<PathBuf, PathBuf>,
    /// whether what is laid out is written, or only recorded where it lands, see
    /// [`Self::unwritten`]
    writes: bool,
    /// how the files are laid out, which says how python searches the tree, and what of the
    /// project the tree has a place for
    placement: Placement,
    /// how a program run in place out of the tree is started, `None` for a build, whose program
    /// any of its scripts can start
    start: Option<RunStart>,
    /// the project files read that the tree has no place for
    unshipped: BTreeSet<PathBuf>,
    /// the files of the tree an editable install compiled an extension module into, which are not
    /// the build's to write or delete, see [`COMPILED_EXTENSION_RECORD`]
    compiled: BTreeSet<PathBuf>,
}

/// how a program run in place is started, which says what python puts at the head of `sys.path`
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunStart {
    /// a module, as `python -m` run in the project root runs one, with the project root at the
    /// head
    Module,
    /// the project file, as `python path/to/file.py` runs one, with its own directory at the head
    Script(PathBuf),
}

impl RunStart {
    /// the directory python puts at the head of `sys.path` for a program of the project rooted at
    /// `root`
    pub fn head(&self, root: &Path) -> PathBuf {
        match self {
            RunStart::Module => root.to_path_buf(),
            RunStart::Script(file) => file
                .parent()
                .map_or_else(|| root.to_path_buf(), Path::to_path_buf),
        }
    }
}

impl Staging {
    pub(crate) fn new(out: &Path) -> Self {
        Self {
            out: out.to_path_buf(),
            written: BTreeMap::new(),
            recorded: BTreeMap::new(),
            marked: false,
            initializers: BTreeMap::new(),
            writes: true,
            placement: Placement::Mirror,
            start: None,
            unshipped: BTreeSet::new(),
            compiled: BTreeSet::new(),
        }
    }

    /// a tree into `out`, of the project `db` holds rooted at `root`, laid out as `layout` says
    pub fn laid_out_as(out: &Path, layout: TreeLayout, db: &ProjectDatabase, root: &Path) -> Self {
        Self {
            placement: Placement::of(layout, db, root),
            compiled: compiled_extension(out),
            ..Self::new(out)
        }
    }

    /// whether the tree holds a file at `relative`, written from a project file
    pub fn holds(&self, relative: &Path) -> bool {
        self.written.contains_key(relative)
    }

    /// a tree placed as `placement` says that is never written: each file laid out in it is only
    /// recorded where it lands, and refused where a build would refuse it, for a command that
    /// runs the project where it is rather than from a tree, which `start` starts
    /// ([`lay_out_modules`]), or that asks what a build would refuse, `start` being `None`
    fn unwritten(start: Option<&RunStart>, placement: Placement) -> Self {
        Self {
            writes: false,
            start: start.cloned(),
            placement,
            ..Self::new(Path::new(""))
        }
    }

    /// mark the tree as a build output before the first file lands in it
    ///
    /// the manifest [`Self::finish`] writes is also what tells the project this tree is not
    /// part of it. a first build writes into a directory that has none yet, and a language
    /// server watching the project would otherwise see a copy of every source appear, take them
    /// for the project's own, and check each one until the build finished and the manifest
    /// arrived. an empty manifest says the same as a missing one to the next build (nothing
    /// was written here before), and one already there is left for `finish` to read
    ///
    /// writing and copying through the staging mark it themselves, and so does [`Self::record`].
    /// a writer that lays files out itself, as `by compile` does, calls this before it writes
    pub fn mark_as_output(&mut self) -> anyhow::Result<()> {
        if self.marked || !self.writes {
            return Ok(());
        }
        let manifest = self.out.join(MANIFEST_FILENAME);
        create_parent(&manifest)?;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&manifest)
        {
            Ok(mut file) => {
                file.write_all(MANIFEST_HEADER.as_bytes())
                    .with_context(|| format!("could not write {}", manifest.display()))?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("could not write {}", manifest.display()));
            }
        }
        self.marked = true;
        Ok(())
    }

    pub(crate) fn out(&self) -> &Path {
        &self.out
    }

    /// how the files are laid out in the tree
    pub fn layout(&self) -> TreeLayout {
        self.placement.layout()
    }

    /// how the files are laid out, with what of the project the tree has a place for
    pub fn placement(&self) -> &Placement {
        &self.placement
    }

    /// Every file the build read, in sorted order and without duplicates.
    ///
    /// A `.by` appears once even though it produced two outputs — the python it
    /// was transpiled into and the copy of itself carried alongside.
    pub fn inputs(&self) -> BTreeSet<&Path> {
        self.written
            .values()
            .filter_map(|source| source.as_deref())
            .chain(self.unshipped.iter().map(PathBuf::as_path))
            .collect()
    }

    /// Every written path paired with the file it came from.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (&Path, Option<&Path>)> {
        self.written
            .iter()
            .map(|(destination, source)| (destination.as_path(), source.as_deref()))
    }

    /// Every path in the tree produced from a project file, paired with that file: what was
    /// written from a source, and what another writer recorded.
    pub fn laid_out(&self) -> impl Iterator<Item = (&Path, &Path)> {
        self.written
            .iter()
            .filter_map(|(destination, source)| Some((destination.as_path(), source.as_deref()?)))
            .chain(
                self.recorded
                    .iter()
                    .map(|(destination, source)| (destination.as_path(), source.as_path())),
            )
    }

    /// Write `contents` to `relative`, recording it as produced from `source`.
    ///
    /// Two sources landing on one destination is an error rather than a
    /// last-writer-wins overwrite: `a.by` and a hand-written `a.py` are both the
    /// module `a`, and quietly picking one means the build disagrees with what
    /// python will import.
    pub fn write(
        &mut self,
        relative: &Path,
        source: Option<&Path>,
        contents: &str,
    ) -> anyhow::Result<()> {
        if !self.place(relative, source)? || !self.writes {
            return Ok(());
        }
        self.mark_as_output()?;
        let destination = self.out.join(relative);
        create_parent(&destination)?;
        fs::write(&destination, contents)
            .with_context(|| format!("could not write {}", destination.display()))
    }

    /// Write the empty initializer at `relative` of the directory package `directory`.
    ///
    /// It is produced from no file, so it is not one of [`Self::inputs`], but it is a package's
    /// all the same: see [`Self::initializers`].
    pub(crate) fn write_initializer(
        &mut self,
        relative: &Path,
        directory: &Path,
    ) -> anyhow::Result<()> {
        self.write(relative, None, "")?;
        self.initializers
            .insert(relative.to_path_buf(), directory.to_path_buf());
        Ok(())
    }

    /// Every initializer written for a directory package, paired with the project directory it
    /// is the package of.
    pub(crate) fn initializers(&self) -> impl Iterator<Item = (&Path, &Path)> {
        self.initializers
            .iter()
            .map(|(destination, directory)| (destination.as_path(), directory.as_path()))
    }

    /// Record a file another writer put into the tree at `relative`.
    ///
    /// `by compile` writes its extensions through `by_build`, which lays them out
    /// itself rather than through a staging. They still belong in the manifest:
    /// an extension left behind by a module that has since been deleted keeps
    /// importing, and — because python's finder prefers an extension to source —
    /// it goes on shadowing the `.py` a later `by build` writes in its place.
    ///
    /// A recorded path is also claimed, so a file the project keeps where an
    /// artifact lands is reported rather than copied over it. The check runs in
    /// both directions for whichever order the caller happens to use; today
    /// `compile` records every artifact before it stages anything, so in practice
    /// it is the staging side that reports.
    pub fn record(&mut self, relative: &Path, source: &Path) -> anyhow::Result<()> {
        if let Some((previous, source)) = self.written.get_key_value(relative) {
            anyhow::bail!(
                "the compiler wrote an artifact to `{}`, where {} is already staged \
                 — one of them has to be renamed",
                previous.display(),
                claimant(source.as_deref()),
            );
        }
        self.mark_as_output()?;
        self.recorded
            .insert(relative.to_path_buf(), source.to_path_buf());
        Ok(())
    }

    /// Copy `source` to `relative` verbatim.
    pub(crate) fn copy(&mut self, relative: &Path, source: &Path) -> anyhow::Result<()> {
        if !self.place(relative, Some(source))? || !self.writes {
            return Ok(());
        }
        self.mark_as_output()?;
        let destination = self.out.join(relative);
        create_parent(&destination)?;
        fs::copy(source, &destination).with_context(|| {
            format!(
                "could not copy {} to {}",
                source.display(),
                destination.display()
            )
        })?;
        Ok(())
    }

    /// claim `relative` for `source`, or, where the tree has no place for the project file
    /// `source`, record it as read and lay it out nowhere: whether it is laid out
    fn place(&mut self, relative: &Path, source: Option<&Path>) -> anyhow::Result<bool> {
        if let Some(source) = source
            && (!self.placement.lays_out(relative, source) || self.is_compiled(relative))
        {
            self.unshipped.insert(source.to_path_buf());
            return Ok(false);
        }
        self.claim(relative, source)?;
        Ok(true)
    }

    /// whether `relative` is a build of an extension module an editable install compiled into the
    /// tree, under any of the names python imports the module by
    fn is_compiled(&self, relative: &Path) -> bool {
        let Some(module) = extension_module(relative) else {
            return false;
        };
        self.compiled
            .iter()
            .any(|compiled| extension_module(compiled) == Some(module))
    }

    fn claim(&mut self, relative: &Path, source: Option<&Path>) -> anyhow::Result<()> {
        // a project that keeps a file of its own where an artifact lands — a
        // hand-written `main.c` beside `main.by`, say. copying over it would
        // leave a tree whose generated half is somebody else's file, and say
        // nothing about it
        if self.recorded.contains_key(relative) {
            anyhow::bail!(
                "{} would be carried over to `{}`, where the compiler \
                 already wrote an artifact of that name — rename one of them, or \
                 keep the file out of the build with `build.exclude`",
                claimant(source),
                relative.display(),
            );
        }
        if let Some((previous, Some(previous_source))) = self.written.get_key_value(relative)
            && Some(previous_source.as_path()) != source
        {
            let same = if top_level_module(relative).is_some() {
                "module"
            } else {
                "file"
            };
            anyhow::bail!(
                "`{}` and {} both build to `{}` — \
                 they are the same {same}, so one of them has to be renamed",
                previous_source.display(),
                claimant(source),
                previous.display(),
            );
        }
        self.written
            .insert(relative.to_path_buf(), source.map(Path::to_path_buf));
        Ok(())
    }

    /// record the tree, as [`Self::write_manifest`] does, then refuse it where python, importing
    /// from it, would take a module name for another module than `by check` resolves it to in
    /// the project `db` holds, rooted at `root`, or find nothing of one `by check` resolves
    ///
    /// the tree is recorded whatever it holds, so that the next build prunes it, but a tree that
    /// is refused keeps no launcher, so that nothing starts the program it refuses
    pub fn finish(mut self, db: &ProjectDatabase, root: &Path) -> anyhow::Result<()> {
        let shadowed = shadowed_module(db, root, &self);
        if shadowed.is_err() {
            self.withdraw_launcher();
        }
        self.write_manifest()?;
        shadowed
    }

    /// take the launcher out of the tree, of a build that refuses the program, which a tree it
    /// still writes, for a debugger to read, then gives nothing to start it with
    pub fn withdraw_launcher(&mut self) {
        let launcher = Path::new(crate::launch::BY_LAUNCH_FILENAME);
        if self.written.remove(launcher).is_some() && self.writes {
            let _ = fs::remove_file(self.out.join(launcher));
        }
    }

    /// the tree as python sees it: every file laid out from a project file, at its path in the
    /// tree, and every initializer written for a directory package, of the project `db` holds
    fn tree<'db>(&self, db: &'db ProjectDatabase) -> LaidOutTree<'db> {
        let project = db.project();
        let mut tree = LaidOutTree::new(move |path: &SystemPath, input: BuildInput| {
            ty_project::build_output::leaves_out(db, project, path, input)
        });
        let path = |destination: &Path| -> Option<Vec<String>> {
            destination
                .components()
                .map(|component| component.as_os_str().to_str().map(str::to_owned))
                .collect()
        };
        for (destination, source) in self.laid_out() {
            if let (Some(destination), Some(source)) =
                (path(destination), SystemPath::from_std_path(source))
            {
                tree.add(destination, Origin::File(source.to_path_buf()));
            }
        }
        for (destination, directory) in self.initializers() {
            if let (Some(destination), Some(directory)) =
                (path(destination), SystemPath::from_std_path(directory))
            {
                tree.add(destination, Origin::Initializer(directory.to_path_buf()));
            }
        }
        tree
    }

    /// Delete what the previous build wrote and this one did not, then record what this one
    /// wrote.
    ///
    /// what [`Self::finish`] does first, for a tree a build gave up on part of the way, which
    /// says nothing of the modules python would import from a finished one
    pub fn write_manifest(self) -> anyhow::Result<()> {
        let manifest = self.out.join(MANIFEST_FILENAME);
        let previous = read_manifest(&manifest);
        let current: BTreeSet<&Path> = self
            .written
            .keys()
            .chain(self.recorded.keys())
            .map(PathBuf::as_path)
            .collect();

        let mut emptied: BTreeSet<PathBuf> = BTreeSet::new();
        for stale in &previous {
            if current.contains(stale.as_path()) || self.compiled.contains(stale) {
                continue;
            }
            let path = self.out.join(stale);
            // a file the user deleted from the output themselves is already in
            // the state we want, so a missing file is not an error
            let _ = fs::remove_file(&path);
            let mut parent = path.parent();
            while let Some(directory) = parent {
                if directory == self.out {
                    break;
                }
                emptied.insert(directory.to_path_buf());
                parent = directory.parent();
            }
        }
        // deepest first, so a directory whose only content was other now-removed
        // directories is itself removed
        for directory in emptied.iter().rev() {
            let _ = fs::remove_dir(directory);
        }

        create_parent(&manifest)?;
        let mut rendered = String::from(MANIFEST_HEADER);
        for path in current {
            rendered.push_str(&portable(path));
            rendered.push('\n');
        }
        fs::write(&manifest, rendered)
            .with_context(|| format!("could not write {}", manifest.display()))
    }
}

/// the first module name, in name order, that `by check` resolves, in the project `db` holds
/// rooted at `root`, to another module than python imports from the tree `staging` lays out, or
/// that python finds nothing of there, as a refusal, and failing that, the first such name one of
/// the program's modules imports, as a module the build leaves out or lays out under another name
/// ([`shadowed_imports`]), and failing that, the first such name the program of a script imports,
/// with the script's own directory at the head of `sys.path` ([`program_imports`]): of every script
/// of the project for a build, which any of them can start, of none for a run of a module, and of
/// the one it runs for a run of a script
///
/// it is the computation `by check` reports such a name with as `shadowed-first-party-module`,
/// over the tree as a build laid it out, or would lay it out for a run in place
/// ([`lay_out_modules`]). a module, which runs with the project root at the head, is asked about
/// with it there, and a script with its own directory there, as `by check` asks about each
fn shadowed_module(db: &ProjectDatabase, root: &Path, staging: &Staging) -> anyhow::Result<()> {
    let Some(root) = SystemPath::from_std_path(root) else {
        anyhow::bail!(
            "the project root `{}` is no UTF-8 path, so which module python imports from the \
             build cannot be checked against the one `by check` resolves",
            root.display()
        );
    };
    for (destination, source) in staging.laid_out() {
        if let Some(module) = top_level_module(destination)
            && OWN_MODULE_NAMES.contains(&module)
        {
            let part = if destination.components().nth(1).is_some() {
                "is part of the package"
            } else {
                "is the module"
            };
            anyhow::bail!(
                "`{}` {part} `{module}`, which is one of by's own: a program `by run` runs imports \
                 by's by that name, and could never import this one, so it has to be renamed",
                source.display(),
            );
        }
    }
    let environment = db.project().program(db).resolver_environment(db);
    if staging.layout() == TreeLayout::Wheel {
        return unshippable_module(db, root);
    }
    let tree = staging.tree(db);
    let refuse = |module: &ShadowedModule, script: Option<&Path>| -> anyhow::Error {
        let name = module.name();
        let (running, rule) = match script {
            Some(script) => (
                format!(" and `{}` runs", script.display()),
                SCRIPT_IMPORT_RULE,
            ),
            None => (String::new(), MIRROR_IMPORT_RULE),
        };
        anyhow::anyhow!(
            "{}, while once the project is laid out{running}, {} — {}, so the program would not \
             run the module that was checked: {}",
            module.checked().describe(&format!("the module `{name}`")),
            module.imported().describe(name),
            module.rule(rule),
            module.remedy(),
        )
    };
    let reported = Reported::of(db, false);
    // a program started from the project root, as a module or as a script there
    let from_root = |started| PythonSearch::Mirror {
        head: Some(root),
        started,
    };
    if let Some(module) = reported.first_provided(&started_either_way(|started| {
        shadowed_modules(db, environment, Some(root), from_root(started), &tree)
    })) {
        return Err(refuse(module, None));
    }
    let program: Vec<File> = staging
        .laid_out()
        .filter(|(_, source)| {
            matches!(
                source.extension().and_then(std::ffi::OsStr::to_str),
                Some("by" | "py")
            )
        })
        .filter_map(|(_, source)| system_path_to_file(db, SystemPath::from_std_path(source)?).ok())
        .collect();
    let head_of = |file: File| {
        file.path(db)
            .as_system_path()
            .and_then(|path| script_head(db, environment, path))
    };
    // each name a module imports, as python imports it from the tree
    let imported: Vec<_> = program
        .iter()
        .filter(|file| head_of(**file).is_none())
        .flat_map(|file| imported_names(db, environment, *file))
        .map(|(name, _)| name)
        .collect();
    if let Some(module) = reported.first_imported(&started_either_way(|started| {
        shadowed_imports(
            db,
            environment,
            Some(root),
            from_root(started),
            &tree,
            imported.iter().cloned(),
        )
    })) {
        return Err(refuse(module, None));
    }
    let scripts: Vec<(File, &SystemPath)> = match &staging.start {
        None => program
            .iter()
            .filter_map(|file| Some((*file, head_of(*file)?)))
            .collect(),
        Some(RunStart::Module) => Vec::new(),
        Some(RunStart::Script(script)) => {
            let Some(path) = SystemPath::from_std_path(script) else {
                anyhow::bail!(
                    "the script `{}` is no UTF-8 path, so which module python imports from the \
                     project cannot be checked against the one `by check` resolves",
                    script.display()
                );
            };
            let file = system_path_to_file(db, path)
                .with_context(|| format!("could not read the script `{}`", script.display()))?;
            path.parent().map(|head| (file, head)).into_iter().collect()
        }
    };
    for (script, head) in scripts {
        let imported = program_imports(db, environment, script)
            .into_iter()
            .map(|(name, _)| name);
        let search = PythonSearch::Mirror {
            head: Some(head),
            started: Started::Script,
        };
        if let Some(module) = reported.first_imported(&shadowed_imports(
            db,
            environment,
            Some(root),
            search,
            &tree,
            imported,
        )) {
            let script = script
                .path(db)
                .as_system_path()
                .map(SystemPath::as_std_path);
            return Err(refuse(module, script));
        }
    }
    Ok(())
}

/// the first module name that `by check` resolves, in the project `db` holds rooted at `root`, to
/// another module than python imports once a wheel of the project is installed, or that python finds
/// nothing of there, as a refusal, and failing that, the first such name a module the wheel ships
/// imports, as one the wheel does not ship: what `by check` reports as
/// `unshippable-first-party-module` of a project packaged with `basedpython.build`, asked of the
/// tree it predicts as a wheel would install it, so that packaging refuses what the check reports
fn unshippable_module(db: &ProjectDatabase, root: &SystemPath) -> anyhow::Result<()> {
    with_wheel(db, root, |tree| unshippable_module_of(db, root, tree))
}

/// what `ask` answers of the tree a wheel of the project `db` holds, rooted at `root`, installs
fn with_wheel<T>(
    db: &ProjectDatabase,
    root: &SystemPath,
    ask: impl FnOnce(&WheelTree<'_>) -> T,
) -> T {
    let environment = db.project().program(db).resolver_environment(db);
    let project = db.project();
    let leaves_out = |path: &SystemPath, input: BuildInput| {
        left_out_by_the_build(db, root, path, input)
            || ty_project::build_output::leaves_out(db, project, path, input)
    };
    let roots = wheel_packaging_roots(db, root);
    let distribution = ty_python_core::Db::project_distribution(db)
        .map(|name: String| DistributionName::new(&name));
    ask(&WheelTree::new(
        db,
        environment,
        root,
        &roots,
        distribution.as_ref(),
        &leaves_out,
    ))
}

/// the roots a wheel of the project `db` holds, rooted at `root`, ships packages from
/// ([`packaging_roots`])
fn wheel_packaging_roots(db: &ProjectDatabase, root: &SystemPath) -> Vec<SystemPathBuf> {
    // a source root's modules are the checker's, not the wheel's
    packaging_roots(
        db.project()
            .program(db)
            .resolver_environment(db)
            .search_paths(db)
            .project_first_party_roots()
            .map(SystemPath::to_path_buf),
        root,
    )
}

/// how a tree lays the project out, with what of the project a tree laid out as a wheel's has a
/// place for: the one answer to whether a file of the project is laid out in the tree, which the
/// build, the tree it predicts without writing, a re-stage into a tree and the runtime's copies
/// all read
#[derive(Clone, Debug)]
pub enum Placement {
    /// every file at its path below the project root ([`TreeLayout::Mirror`])
    Mirror,
    /// what a wheel installs, laid out by module ([`TreeLayout::Wheel`])
    Wheel(Arc<WheelContents>),
}

impl Placement {
    /// how a tree laid out as `layout` places the project `db` holds, rooted at `root`
    pub(crate) fn of(layout: TreeLayout, db: &ProjectDatabase, root: &Path) -> Self {
        match layout {
            TreeLayout::Mirror => Placement::Mirror,
            TreeLayout::Wheel => Placement::Wheel(Arc::new(WheelContents::of(db, root))),
        }
    }

    /// how the tree lays the project out
    pub(crate) fn layout(&self) -> TreeLayout {
        match self {
            Placement::Mirror => TreeLayout::Mirror,
            Placement::Wheel(_) => TreeLayout::Wheel,
        }
    }

    /// whether the tree lays `source`, a project file, out at `relative`, rather than having no
    /// place for it
    pub(crate) fn lays_out(&self, relative: &Path, source: &Path) -> bool {
        match self {
            Placement::Mirror => true,
            Placement::Wheel(wheel) => wheel.lays_out(relative, source),
        }
    }
}

/// what of the project's files a tree laid out as a wheel's holds: of each root a wheel ships
/// packages from, every file of a directory the wheel ships, and every module file at the top of
/// the root. any other file, one below no such root, as a readme, or one at the top of a root
/// that is no module, as a `.gitignore`, is nothing python imports from an installed wheel, and
/// two roots holding a `.gitignore` each would otherwise collide
#[derive(Debug)]
pub struct WheelContents {
    /// the roots a wheel of the project ships packages from
    roots: Vec<PathBuf>,
    /// the directories a wheel ships, by the name each is installed as
    shipped: BTreeMap<String, Vec<PathBuf>>,
}

impl WheelContents {
    /// what a tree laid out as a wheel's holds of the project `db` holds, rooted at `root`
    fn of(db: &ProjectDatabase, root: &Path) -> Self {
        let Some(system_root) = SystemPath::from_std_path(root) else {
            // a project root that is no UTF-8 path has no packaging root `by check` can name
            return Self {
                roots: Vec::new(),
                shipped: BTreeMap::new(),
            };
        };
        Self {
            roots: wheel_packaging_roots(db, system_root)
                .into_iter()
                .map(SystemPathBuf::into_std_path_buf)
                .collect(),
            shipped: shipped_directories(db, root)
                .into_iter()
                .map(|(name, shipped)| {
                    let directories = shipped
                        .into_iter()
                        .map(|shipped| shipped.path.into_std_path_buf())
                        .collect();
                    (name, directories)
                })
                .collect(),
        }
    }

    /// whether the tree lays `source`, a project file, out at `relative`
    pub(crate) fn lays_out(&self, relative: &Path, source: &Path) -> bool {
        if !self.roots.iter().any(|root| source.starts_with(root)) {
            return false;
        }
        let mut components = relative.components();
        let Some(top) = components.next().and_then(|top| top.as_os_str().to_str()) else {
            return false;
        };
        if components.next().is_none() {
            return is_module_file(top);
        }
        self.shipped.get(top).is_some_and(|directories| {
            directories
                .iter()
                .any(|directory| source.starts_with(directory))
        })
    }
}

/// the directories of the project `db` holds, rooted at `root`, that a wheel of it ships, by the
/// name each is installed as ([`WheelTree::shipped`])
pub(crate) fn shipped_directories(
    db: &ProjectDatabase,
    root: &Path,
) -> BTreeMap<String, Vec<ShippedDirectory>> {
    SystemPath::from_std_path(root).map_or_else(BTreeMap::new, |root| {
        with_wheel(db, root, |tree| tree.shipped(db).clone())
    })
}

/// those of `sources`, basedpython sources of the project `db` holds, rooted at `root` with the
/// module roots `roots`, that a wheel of it ships: each one the build lays out in a directory the
/// wheel ships
///
/// it asks where the build puts the file rather than [`WheelTree::ships`], which says no of a
/// symlink: a source that is one is transpiled, and what it is transpiled to ships
pub fn shipped_sources(
    db: &ProjectDatabase,
    root: &Path,
    roots: &[PathBuf],
    sources: &[(PathBuf, File)],
) -> HashSet<File> {
    let wheel = WheelContents::of(db, root);
    sources
        .iter()
        .filter(|(source, _)| {
            let relative = laid_out_destination(TreeLayout::Wheel, roots, root, source);
            // a module at the top of the tree is in no package
            relative.components().nth(1).is_some() && wheel.lays_out(&relative, source)
        })
        .map(|(_, file)| *file)
        .collect()
}

fn unshippable_module_of(
    db: &ProjectDatabase,
    root: &SystemPath,
    tree: &WheelTree<'_>,
) -> anyhow::Result<()> {
    let environment = db.project().program(db).resolver_environment(db);
    let reported = Reported::of(db, true);
    let shadowed = shadowed_modules(db, environment, Some(root), tree.search(), tree);
    let mut found = reported.first_provided(&shadowed);
    let imports;
    if found.is_none() {
        // each name the modules the wheel ships import
        let imported: Vec<_> = project_sources(db, &["by", "py"], root.as_std_path(), None)
            .into_iter()
            .filter(|(source, _)| {
                SystemPath::from_std_path(source).is_some_and(|source| tree.ships(db, source))
            })
            .flat_map(|(_, file)| imported_names(db, environment, file))
            .map(|(name, _)| name)
            .collect();
        imports = shadowed_imports(db, environment, Some(root), tree.search(), tree, imported);
        found = reported.first_imported(&imports);
    }
    let Some(module) = found else {
        return Ok(());
    };
    let name = module.name();
    anyhow::bail!(
        "{}, while once a wheel of the project is installed, {} — {}, so the installed program \
         would not run the module that was checked: {}",
        module.checked().describe(&format!("the module `{name}`")),
        module.imported().describe(name),
        module.rule(WHEEL_IMPORT_RULE),
        module.remedy(),
    )
}

/// what `by check` reports of the project `db` holds, as `unshippable-first-party-module` where
/// `wheel` and as `shadowed-first-party-module` otherwise: each name it reports, with whether a
/// suppression comment suppresses every report of it
///
/// the build refuses only what the checker reports, and the checker's verdict leaves a name each
/// report of which is suppressed to the author
struct Reported {
    names: BTreeMap<ModuleName, bool>,
    /// whether the checker asks the question at all: it asks what a wheel of the project installs
    /// only where the project names the backend that packages it
    asks: bool,
}

impl Reported {
    fn of(db: &ProjectDatabase, wheel: bool) -> Self {
        let program = db.project().program(db);
        let mut names: BTreeMap<ModuleName, bool> = BTreeMap::new();
        for file in &db.project().files(db) {
            let file = program.program_file(db, file);
            for (name, suppressed) in suppressed_reports(db, file, wheel) {
                *names.entry(name).or_insert(true) &= suppressed;
            }
        }
        Self {
            names,
            asks: !wheel || ty_python_core::Db::packaged_as_wheel(db),
        }
    }

    /// the first of `provided`, names the project provides whether or not the program imports
    /// them, that the checker reports
    ///
    /// one it has nowhere to report, as where every file either module is made of is one it does
    /// not check, is one of a module that is no part of the project, such as a package an ignore
    /// file hides, or of one the program does not import: one it imports is found at the import
    fn first_provided<'a>(&self, provided: &'a [ShadowedModule]) -> Option<&'a ShadowedModule> {
        if !self.asks {
            return self.first_imported(provided);
        }
        provided
            .iter()
            .find(|module| self.names.get(module.name()) == Some(&false))
    }

    /// the first of `imported`, names the program imports, that the checker does not leave to the
    /// author
    fn first_imported<'a>(&self, imported: &'a [ShadowedModule]) -> Option<&'a ShadowedModule> {
        imported
            .iter()
            .find(|module| self.names.get(module.name()) != Some(&true))
    }
}

/// the top-level modules of by's own: those a build writes at the top of its tree, and those a
/// program `by run` runs imports by name ahead of anything on `sys.path`. a module of the project
/// of one of these names, a file or a package, is refused by `by build` and `by run` alike: the
/// program could never import it, or a build would ship one of by's own under its name
pub const OWN_MODULE_NAMES: [&str; 12] = [
    "_by_launch",
    "_by_runner",
    "_by_sourcemap",
    "_by_project",
    "_by_repl",
    "_by_pytest",
    "_by_django",
    "_by_teamcity",
    "_by_coverage_plugin",
    "_by_collect",
    "_by_boot",
    "_by_runtime",
];

/// Lay the project's modules out as a build lays them out, writing nothing, to refuse what a build
/// refuses: two files of the project that build to one path, as a `.by` beside a `.py` of the same
/// name does, or to a path the build writes a file of its own at, a module name `by check` resolves
/// to another module than python would import from the project the program `start` starts runs
/// from (`shadowed_module`), and a module named as one of by's own ([`OWN_MODULE_NAMES`]).
///
/// `by run` builds no tree, so the build's own staging lays the project out in one that is never
/// written (`Staging::unwritten`): the project's `.by` sources at their transpiles, every file the
/// build carries over, the initializer of each directory package, the runtime's copy in each
/// package, the `by.typed` marker of each package it ships, its launcher, sourcemap and record.
/// the tree is a mirror of the project, so it is asked about as `by build` asks about the one it
/// wrote ([`Staging::finish`]), with the directory the run puts at the head of `sys.path`, the
/// project root for a module and a script's own directory for a script ([`RunStart::head`]): a
/// program run in place is refused where its build would be, and never runs a module the build
/// would not.
///
/// What a program run in place needs of the tree is answered ([`InPlaceLayout`]).
pub fn lay_out_modules(
    db: &ProjectDatabase,
    root: &Path,
    roots: &[PathBuf],
    start: &RunStart,
) -> anyhow::Result<InPlaceLayout> {
    let (layout, runtime) = lay_out_unwritten(
        db,
        root,
        roots,
        Staging::unwritten(Some(start), Placement::Mirror),
    )?;
    let search_path = SystemPath::from_std_path(root).map(|system_root| {
        ty_module_resolver::mirror_search_path(
            db,
            db.project().program(db).resolver_environment(db),
            system_root,
        )
    });
    let extra: Vec<PathBuf> = search_path
        .iter()
        .flat_map(|found| found.extra.iter())
        .map(|path| path.as_std_path().to_path_buf())
        .collect();
    let module_roots: Vec<PathBuf> = search_path
        .iter()
        .flat_map(|found| found.roots.iter())
        .map(|path| path.as_std_path().to_path_buf())
        .collect();
    // the directories a name at the top is looked for in: the head, then the search path
    let head = start.head(root);
    let searched: Vec<&Path> = std::iter::once(head.as_path())
        .chain(extra.iter().map(PathBuf::as_path))
        .chain(module_roots.iter().map(PathBuf::as_path))
        .collect();
    let laid_out: Vec<(PathBuf, PathBuf)> = layout
        .laid_out()
        .map(|(destination, source)| (destination.to_path_buf(), source.to_path_buf()))
        .chain(layout.initializers().map(|(destination, directory)| {
            (destination.to_path_buf(), directory.join("__init__.py"))
        }))
        .collect();
    // every project directory the mirror holds a file below, and every directory between it and
    // the project root
    let mut directories: BTreeSet<PathBuf> = BTreeSet::from([root.to_path_buf()]);
    for (_, source) in &laid_out {
        for directory in source.ancestors().skip(1) {
            if !directory.starts_with(root) || !directories.insert(directory.to_path_buf()) {
                break;
            }
        }
    }
    let top_level: BTreeSet<String> = laid_out
        .iter()
        .flat_map(|(destination, source)| {
            let is_module = top_level_module(destination).is_some();
            searched.iter().filter_map(move |directory| {
                let below = source.strip_prefix(directory).ok()?;
                is_module
                    .then(|| top_level_module(below).map(str::to_owned))
                    .flatten()
            })
        })
        .collect();
    let left_out = left_out(&directories, &laid_out);
    Ok(InPlaceLayout {
        left_out,
        runtime_packages: runtime
            .files()
            .filter_map(|file| Some(root.join(file.parent()?)))
            .collect(),
        directories,
        modules: layout
            .laid_out()
            .filter(|(destination, _)| top_level_module(destination).is_some())
            .map(|(_, source)| source.to_path_buf())
            .collect(),
        top_level,
        extra,
        roots: module_roots,
    })
}

/// what the project directories `directories`, which the build lays out, hold that `laid_out`, the
/// files it lays out with where, has nothing of: see [`InPlaceLayout::left_out`]
fn left_out(directories: &BTreeSet<PathBuf>, laid_out: &[(PathBuf, PathBuf)]) -> BTreeSet<PathBuf> {
    let is_module = |path: &Path| {
        path.extension()
            .is_some_and(|extension| extension == "py" || extension == "by")
    };
    // a directory that cannot be read holds nothing that can be found in it
    let entries = |directory: &Path| {
        fs::read_dir(directory)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
    };
    let sources: HashSet<&Path> = laid_out
        .iter()
        .map(|(_, source)| source.as_path())
        .collect();
    directories
        .iter()
        .flat_map(|directory| entries(directory))
        .filter_map(|entry| {
            let path = entry.path();
            let is_left_out = if entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
                !directories.contains(&path) && entries(&path).any(|held| is_module(&held.path()))
            } else {
                is_module(&path) && !sources.contains(path.as_path())
            };
            is_left_out.then_some(path)
        })
        .collect()
}

/// refuse what a build of the project rooted at `root`, with the module roots `roots`, placed as
/// `placement` says, would refuse, writing nothing: a tree a build wrote, into which a file of the
/// project is staged again, is refused where the build would now refuse the project, any of its
/// scripts starting the program
pub(crate) fn refuse_as_a_build_would(
    db: &ProjectDatabase,
    root: &Path,
    roots: &[PathBuf],
    placement: &Placement,
) -> anyhow::Result<()> {
    lay_out_unwritten(db, root, roots, Staging::unwritten(None, placement.clone())).map(|_| ())
}

/// lay the project out in `layout`, a tree that is never written, as a build lays it out, and
/// refuse it where a build would, with the runtime's copies it records
fn lay_out_unwritten(
    db: &ProjectDatabase,
    root: &Path,
    roots: &[PathBuf],
    mut layout: Staging,
) -> anyhow::Result<(Staging, RuntimeLayout)> {
    // where a build puts the runtime's copies, which it records for each module it transpiles
    let mut runtime = RuntimeLayout::of_tree(layout.placement(), root);
    for (source, _) in project_sources(db, BY_SOURCES, root, None) {
        let relative = laid_out_transpile(layout.layout(), roots, root, &source);
        if !layout.place(&relative, Some(&source))? {
            continue;
        }
        let module = transpiled_module_path(roots, root, &source);
        if let Some(package) = runtime.package_of(&module, &source, db) {
            runtime.record(&package);
        }
    }
    stage_verbatim(db, root, roots, &mut layout)?;
    stage_package_initializers(db, &mut layout)?;
    for relative in runtime.files() {
        layout.write(&relative, None, "")?;
    }
    let packages = staged_packages(db, &layout, roots, root);
    for directory in marked_directories(&layout, &packages) {
        layout.write(&directory.join(ty_module_resolver::BY_TYPED), None, "")?;
    }
    if layout.layout() == TreeLayout::Mirror {
        layout.write(Path::new(crate::launch::BY_LAUNCH_FILENAME), None, "")?;
    }
    layout.write(Path::new(BY_SOURCEMAP_FILENAME), None, "")?;
    layout.write(Path::new(BY_BUILD_FILENAME), None, "")?;
    shadowed_module(db, root, &layout)?;
    Ok((layout, runtime))
}

/// what a program run in place needs of the mirror a build would lay the project out in
pub struct InPlaceLayout {
    /// every project directory the build lays out a file below, every directory between it and
    /// the project root, and the project root: a directory none of these is, one the build leaves
    /// out, is no package of the program run in place
    pub directories: BTreeSet<PathBuf>,
    /// every project file the build lays out as a module, a `.by` source by what it transpiles
    /// to: a file of a laid out directory that is none of these, one the build leaves out, is no
    /// module of the program run in place
    pub modules: BTreeSet<PathBuf>,
    /// what each of those directories holds that the build leaves out, of what a search of the
    /// files would take for python's: each file named as a module, and each directory holding one
    pub left_out: BTreeSet<PathBuf>,
    /// the names python finds at the top: the modules of the head and the search path, a project
    /// module named as one of the standard library's among them, which nothing of by's imports
    /// before the program does
    pub top_level: BTreeSet<String>,
    /// each project directory a build writes its copy of the runtime in, which a program run in
    /// place imports the one copy beside its runner as
    pub runtime_packages: BTreeSet<PathBuf>,
    /// the extra paths of the project's configuration inside it, which the program is given on
    /// `PYTHONPATH` ahead of the entries it was started with
    pub extra: Vec<PathBuf>,
    /// the module roots and editable installs inside the project, which the program is given
    /// behind them
    pub roots: Vec<PathBuf>,
}

/// the top-level module the file the tree holds at `destination` is part of, `None` for a file
/// python never imports as a module: the module of a file at the top, and otherwise the package,
/// or the portion of a namespace package, of the top-level directory holding it
fn top_level_module(destination: &Path) -> Option<&str> {
    let file = destination.file_name()?.to_str()?;
    let module = [".py", ".pyi", ".pyc", ".so", ".pyd"]
        .iter()
        .find_map(|suffix| file.strip_suffix(suffix))?;
    let mut components = destination.components();
    let first = components.next()?.as_os_str().to_str()?;
    if components.next().is_none() {
        // an extension module's name is what comes before its first dot
        module.split('.').next()
    } else {
        Some(first)
    }
}

/// How a collision names the thing that wanted the destination.
fn claimant(source: Option<&Path>) -> String {
    source.map_or_else(
        || "the build".to_owned(),
        |source| format!("`{}`", source.display()),
    )
}

fn create_parent(path: &Path) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    Ok(())
}

fn read_manifest(path: &Path) -> BTreeSet<PathBuf> {
    let Ok(contents) = fs::read_to_string(path) else {
        return BTreeSet::new();
    };
    contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        // the manifest is written with `/` separators so an output tree stays
        // readable on the platform that did not write it; a path built from those
        // components is native either way
        .map(|line| line.split('/').collect::<PathBuf>())
        .collect()
}

/// the files an editable install compiled an extension module into, of the tree at `out`, that are
/// still there, relative to it
fn compiled_extension(out: &Path) -> BTreeSet<PathBuf> {
    let mut compiled = read_manifest(&out.join(COMPILED_EXTENSION_RECORD));
    compiled.retain(|path| out.join(path).is_file());
    compiled
}

/// the directory and name of the extension module python imports from the file `path`, as
/// `pkg` and `_native` for `pkg/_native.cpython-314-darwin.so`
fn extension_module(path: &Path) -> Option<(&Path, &str)> {
    if !matches!(path.extension()?.to_str()?, "so" | "pyd") {
        return None;
    }
    let (module, _) = path.file_name()?.to_str()?.split_once('.')?;
    Some((path.parent()?, module))
}

/// A relative path with `/` separators, whatever the platform.
pub fn portable(path: &Path) -> String {
    path.components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect::<Vec<_>>()
        .join("/")
}

/// Where `source`'s output goes, relative to the output root, in a tree laid out by module
/// ([`TreeLayout::Wheel`]).
///
/// The tree mirrored is the *module* tree, not the directory tree: a src-layout
/// project's `src/pkg/main.by` is the module `pkg.main`, so it has to land at
/// `pkg/main.py`. A file outside every module root keeps its place relative
/// to the project.
fn relative_destination(roots: &[PathBuf], root: &Path, source: &Path) -> PathBuf {
    module_relative_path(roots, root, source)
}

/// Where `source`'s output goes, relative to the output root, in a tree laid out as `layout`
/// says: by module ([`relative_destination`]), or as a mirror ([`TreeLayout::Mirror`]), which
/// keeps every file at its path below the project root, so a module root is a directory of the
/// tree, as it is of the project.
pub(crate) fn laid_out_destination(
    layout: TreeLayout,
    roots: &[PathBuf],
    root: &Path,
    source: &Path,
) -> PathBuf {
    match layout {
        TreeLayout::Mirror if source.starts_with(root) => {
            normal_components(source.strip_prefix(root).unwrap_or(source))
        }
        TreeLayout::Mirror | TreeLayout::Wheel => relative_destination(roots, root, source),
    }
}

/// only the named components of `path`, so that it is relative and climbs out of nothing
fn normal_components(path: &Path) -> PathBuf {
    path.components()
        .filter_map(|component| match component {
            std::path::Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect()
}

/// `source`'s path below the module root holding it ([`placement_base`]), which names the module
/// it is: `src/pkg/main.by` of a src-layout project is `pkg/main.by`, the module `pkg.main`
fn module_relative_path(roots: &[PathBuf], root: &Path, source: &Path) -> PathBuf {
    let relative = placement_base(roots, root, source)
        .and_then(|base| source.strip_prefix(base).ok())
        .unwrap_or(source);
    // whatever happened above, the result has to be *relative*: joined onto the
    // output directory an absolute path replaces it outright, so every emitted
    // file would land outside the output tree. keeping only the named components
    // also drops any `..`, which would climb back out of it
    normal_components(relative)
}

/// The directory [`relative_destination`] places `source` relative to: the deepest module root
/// holding it, else the project root. `None` for a source below neither, whose whole path is kept
fn placement_base<'a>(roots: &'a [PathBuf], root: &'a Path, source: &Path) -> Option<&'a Path> {
    // a nested root shadows the one containing it, whatever order the roots come in
    roots
        .iter()
        .map(PathBuf::as_path)
        .filter(|candidate| source.starts_with(candidate))
        .max_by_key(|candidate| candidate.components().count())
        .or_else(|| source.starts_with(root).then_some(root))
}

/// the directory of the tree, relative to it, that the module root holding `source` is laid out
/// at, in a tree laid out as `layout` says: the top of a tree laid out by module, and the root's
/// own path in a mirror
pub fn laid_out_root(layout: TreeLayout, roots: &[PathBuf], root: &Path, source: &Path) -> PathBuf {
    match (layout, placement_base(roots, root, source)) {
        (TreeLayout::Mirror, Some(base)) => {
            normal_components(base.strip_prefix(root).unwrap_or(Path::new("")))
        }
        _ => PathBuf::new(),
    }
}

/// What a transpiled source is called in a tree laid out as `layout` says
/// (`laid_out_destination`).
///
/// A stub stays a stub: `.byi` transpiles to `.pyi`, not to `.py`. Emitting a
/// stub as a module would put a body-less definition where python expects the
/// implementation, and it would shadow the real module at runtime.
pub fn laid_out_transpile(
    layout: TreeLayout,
    roots: &[PathBuf],
    root: &Path,
    source: &Path,
) -> PathBuf {
    laid_out_destination(layout, roots, root, source).with_extension(transpiled_extension(source))
}

/// the module path of what `source` transpiles to, below the module root holding it
/// ([`module_relative_path`])
pub(crate) fn transpiled_module_path(roots: &[PathBuf], root: &Path, source: &Path) -> PathBuf {
    module_relative_path(roots, root, source).with_extension(transpiled_extension(source))
}

/// the extension of what `source` transpiles to: a stub stays a stub
pub fn transpiled_extension(source: &Path) -> &'static str {
    match source.extension().and_then(std::ffi::OsStr::to_str) {
        Some("byi") => "pyi",
        _ => "py",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn a_module_root_is_stripped() {
        let destination = laid_out_transpile(
            TreeLayout::Wheel,
            &roots(&["/p/src"]),
            Path::new("/p"),
            Path::new("/p/src/pkg/main.by"),
        );
        assert_eq!(destination, PathBuf::from("pkg/main.py"));
    }

    #[test]
    fn the_deepest_root_wins() {
        let destination = laid_out_transpile(
            TreeLayout::Wheel,
            &roots(&["/p/src/inner", "/p/src"]),
            Path::new("/p"),
            Path::new("/p/src/inner/pkg/main.by"),
        );
        assert_eq!(destination, PathBuf::from("pkg/main.py"));
    }

    /// the roots `module_roots` gives come deepest first, and a list from anywhere else need not
    #[test]
    fn the_deepest_root_wins_whatever_the_order() {
        let destination = laid_out_transpile(
            TreeLayout::Wheel,
            &roots(&["/p/src", "/p/src/inner"]),
            Path::new("/p"),
            Path::new("/p/src/inner/pkg/main.by"),
        );
        assert_eq!(destination, PathBuf::from("pkg/main.py"));
    }

    #[test]
    fn a_file_outside_every_root_keeps_its_place() {
        let destination = relative_destination(
            &roots(&["/p/src"]),
            Path::new("/p"),
            Path::new("/p/assets/logo.svg"),
        );
        assert_eq!(destination, PathBuf::from("assets/logo.svg"));
    }

    /// a root that shares no prefix with the file — which is what `canonicalize`
    /// and `current_dir` disagreeing produced on windows — must not leave the
    /// path absolute: joining that onto the output directory discards the output
    /// directory entirely, so every emitted file lands outside it
    #[test]
    fn a_root_that_does_not_match_still_yields_a_relative_path() {
        let destination = laid_out_transpile(
            TreeLayout::Wheel,
            &roots(&["/other/src"]),
            Path::new("/other"),
            Path::new("/p/pkg/main.by"),
        );
        assert!(
            destination.is_relative(),
            "an absolute result escapes the output directory: {}",
            destination.display()
        );
    }

    /// a stub is not a module: transpiling `a.byi` to `a.py` would put a
    /// body-less definition where python imports the implementation
    #[test]
    fn a_stub_transpiles_to_a_stub() {
        let destination = laid_out_transpile(
            TreeLayout::Wheel,
            &roots(&["/p"]),
            Path::new("/p"),
            Path::new("/p/a.byi"),
        );
        assert_eq!(destination, PathBuf::from("a.pyi"));
    }

    #[test]
    fn two_sources_claiming_one_destination_is_an_error() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut staging = Staging::new(directory.path());
        staging
            .write(Path::new("a.py"), Some(Path::new("/p/a.by")), "x = 1\n")
            .expect("the first write succeeds");
        let error = staging
            .write(Path::new("a.py"), Some(Path::new("/p/a.py")), "x = 2\n")
            .expect_err("the second source collides");
        let message = error.to_string();
        assert!(message.contains("a.by"), "{message}");
        assert!(message.contains("a.py"), "{message}");
    }

    /// the same source rewriting its own destination is not a collision — that is
    /// just a rebuild
    #[test]
    fn one_source_may_claim_its_destination_twice() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut staging = Staging::new(directory.path());
        let source = PathBuf::from("/p/a.by");
        staging
            .write(Path::new("a.py"), Some(&source), "x = 1\n")
            .expect("the first write succeeds");
        staging
            .write(Path::new("a.py"), Some(&source), "x = 2\n")
            .expect("rewriting from the same source is fine");
    }

    #[test]
    fn what_the_previous_build_wrote_and_this_one_did_not_is_deleted() {
        let directory = tempfile::tempdir().expect("tempdir");

        let mut first = Staging::new(directory.path());
        first
            .write(Path::new("kept.py"), None, "x = 1\n")
            .expect("write");
        first
            .write(Path::new("pkg/gone.py"), None, "x = 1\n")
            .expect("write");
        first.write_manifest().expect("write the manifest");
        assert!(directory.path().join("pkg/gone.py").exists());

        let mut second = Staging::new(directory.path());
        second
            .write(Path::new("kept.py"), None, "x = 1\n")
            .expect("write");
        second.write_manifest().expect("write the manifest");

        assert!(directory.path().join("kept.py").exists());
        assert!(
            !directory.path().join("pkg/gone.py").exists(),
            "a module the source no longer has must not survive in the output"
        );
        assert!(
            !directory.path().join("pkg").exists(),
            "the directory it was the only content of goes with it"
        );
    }

    /// only what the build itself wrote is ever deleted. anything else in the
    /// output directory was put there by someone, and a build is not entitled to
    /// remove it
    #[test]
    fn a_file_the_build_never_wrote_is_left_alone() {
        let directory = tempfile::tempdir().expect("tempdir");
        fs::write(directory.path().join("theirs.txt"), "hands off").expect("write");

        let mut staging = Staging::new(directory.path());
        staging
            .write(Path::new("mine.py"), None, "x = 1\n")
            .expect("write");
        staging.write_manifest().expect("write the manifest");

        Staging::new(directory.path())
            .write_manifest()
            .expect("write the manifest");

        assert!(directory.path().join("theirs.txt").exists());
        assert!(!directory.path().join("mine.py").exists());
    }

    /// the manifest is what keeps the tree out of the project it was built from, so it is
    /// there before the first file is, not only once the build is done
    #[test]
    fn a_first_build_marks_its_output_before_writing_into_it() {
        let directory = tempfile::tempdir().expect("tempdir");
        let out = directory.path().join("build");
        let mut staging = Staging::new(&out);
        staging
            .write(Path::new("a.py"), None, "x = 1\n")
            .expect("write");
        assert!(
            ty_project::build_output::is_build_output(
                &ruff_db::system::OsSystem::new(
                    ruff_db::system::SystemPath::from_std_path(directory.path()).expect("utf-8")
                ),
                ruff_db::system::SystemPath::from_std_path(&out).expect("utf-8"),
            ),
            "a tree being written is an output before the build finishes"
        );
        staging.write_manifest().expect("write the manifest");
        assert!(read_manifest(&out.join(MANIFEST_FILENAME)).contains(Path::new("a.py")));
    }

    /// a file another writer put into the tree marks it too
    #[test]
    fn recording_an_artifact_marks_the_output() {
        let directory = tempfile::tempdir().expect("tempdir");
        let out = directory.path().join("build");
        let mut staging = Staging::new(&out);
        staging
            .record(Path::new("a.so"), Path::new("a.by"))
            .expect("record");
        assert!(
            ty_project::build_output::is_build_output(
                &ruff_db::system::OsSystem::new(
                    ruff_db::system::SystemPath::from_std_path(directory.path()).expect("utf-8")
                ),
                ruff_db::system::SystemPath::from_std_path(&out).expect("utf-8"),
            ),
            "a tree with an artifact recorded in it is an output before the build finishes"
        );
    }

    /// marking a tree the last build left does not forget what that build wrote
    #[test]
    fn marking_an_output_keeps_the_previous_manifest() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut first = Staging::new(directory.path());
        first
            .write(Path::new("gone.py"), None, "x = 1\n")
            .expect("write");
        first.write_manifest().expect("write the manifest");

        let mut second = Staging::new(directory.path());
        second
            .write(Path::new("kept.py"), None, "x = 1\n")
            .expect("write");
        assert!(
            read_manifest(&directory.path().join(MANIFEST_FILENAME)).contains(Path::new("gone.py")),
            "the previous build's record survives until this one replaces it"
        );
        second.write_manifest().expect("write the manifest");
        assert!(!directory.path().join("gone.py").exists());
    }

    /// the refusal `finish` makes of a tree laid out as a wheel installs a project whose files are
    /// `files`, or `None` where it accepts the project
    fn wheel_refusal(files: &[(&str, &str)]) -> Option<(String, PathBuf)> {
        let project = tempfile::tempdir().expect("tempdir");
        for (path, contents) in files {
            let path = project.path().join(path);
            fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
            fs::write(path, contents).expect("a file");
        }
        let discovered =
            crate::project::DiscoveredProject::discover(project.path()).expect("a project");
        let (db, _, _, root) =
            crate::project::build_project_db(&discovered, crate::project::BY_SOURCES, None)
                .expect("a project db");
        let out = tempfile::tempdir().expect("tempdir");
        Staging {
            placement: Placement::of(TreeLayout::Wheel, &db, &root),
            ..Staging::new(out.path())
        }
        .finish(&db, &root)
        .err()
        .map(|error| (error.to_string(), root))
    }

    /// python imports the package a wheel installs before the module of its name `by check` takes
    /// from the root it searches first, which no package ships
    #[test]
    fn a_module_a_wheel_installs_otherwise_than_check_reads_is_refused() {
        let (message, root) = wheel_refusal(&[
            (
                "pyproject.toml",
                "[project]\nname = \"s\"\nversion = \"0\"\n\
                 [tool.ty.environment]\nroot = [\"lib\", \"vendor\"]\n",
            ),
            ("lib/util.py", "v = 1\n"),
            ("vendor/util/__init__.py", "v = 2\n"),
        ])
        .expect("a refusal");
        assert_eq!(
            message,
            format!(
                "`by check` resolves the module `util` to `{}`, while once a wheel of the project \
                 is installed, python imports `util` from `{}` — {WHEEL_IMPORT_RULE}, so the \
                 installed program would not run the module that was checked: rename, move or \
                 remove one of them",
                root.join("lib").join("util.py").display(),
                root.join("vendor")
                    .join("util")
                    .join("__init__.py")
                    .display(),
            )
        );
    }

    /// an extra search path inside the project is no packaging root, while `by check` searches it
    /// before the module roots
    #[test]
    fn a_module_of_an_extra_search_path_inside_the_project_is_refused_beside_a_shipped_package() {
        let (message, _) = wheel_refusal(&[
            (
                "pyproject.toml",
                "[project]\nname = \"s\"\nversion = \"0\"\n\
                 [tool.ty.environment]\nroot = [\".\"]\nextra-paths = [\"vendor\"]\n",
            ),
            ("vendor/util.py", "v = 1\n"),
            ("util/__init__.py", "v = 2\n"),
        ])
        .expect("a refusal");
        assert!(
            message.starts_with("`by check` resolves the module `util` to `")
                && message.contains("vendor"),
            "{message}"
        );
    }

    /// a module the wheel does not ship is no refusal while no module it ships imports it
    #[test]
    fn a_module_the_wheel_does_not_ship_and_nothing_shipped_imports_is_accepted() {
        assert_eq!(
            wheel_refusal(&[
                (
                    "pyproject.toml",
                    "[project]\nname = \"s\"\nversion = \"0\"\n\
                     [tool.ty.environment]\nroot = [\"lib\", \".\"]\n",
                ),
                ("lib/util.py", "v = 1\n"),
                ("util/__init__.py", "v = 2\n"),
            ]),
            None
        );
    }

    /// a module the wheel ships that imports one it does not ship would fail to, installed
    #[test]
    fn an_import_of_a_module_the_wheel_does_not_ship_is_refused() {
        let (message, _) = wheel_refusal(&[
            (
                "pyproject.toml",
                "[project]\nname = \"s\"\nversion = \"0\"\n\
                 [tool.ty.environment]\nroot = [\"src\", \".\"]\n",
            ),
            ("src/app/__init__.py", "import config\n"),
            ("config.py", "v = 1\n"),
        ])
        .expect("a refusal");
        assert!(
            message.contains("python finds no `config` to import"),
            "{message}"
        );
    }

    /// what a wheel tree lays out of a src-layout project whose `src/` holds the package `pkg`
    fn src_wheel() -> WheelContents {
        WheelContents {
            roots: roots(&["/p/src"]),
            shipped: BTreeMap::from([("pkg".to_owned(), roots(&["/p/src/pkg"]))]),
        }
    }

    /// a file at the top of a packaging root is laid out where it is a module python can import
    /// from an installed wheel, a source, stub, bytecode or extension module, and nowhere otherwise
    #[test]
    fn a_wheel_tree_lays_out_a_module_at_the_top_of_a_root_and_nothing_else_there() {
        let wheel = src_wheel();
        for (file, laid_out) in [
            ("m.py", true),
            ("m.by", true),
            ("m.pyi", true),
            ("m.byi", true),
            ("m.pyc", true),
            ("m.pyd", true),
            ("m.cp313-win_amd64.pyd", true),
            ("m.abi3.so", true),
            ("m.cpython-313-darwin.so", true),
            ("m.so", true),
            ("a.b.so", false),
            ("notes.txt", false),
            (".gitignore", false),
            ("my-module.py", false),
        ] {
            assert_eq!(
                wheel.lays_out(Path::new(file), &Path::new("/p/src").join(file)),
                laid_out,
                "{file}"
            );
        }
    }

    /// a directory at the top of a root is laid out only where the wheel ships it, whatever its
    /// name: a directory named `x.py` is no module
    #[test]
    fn a_wheel_tree_lays_out_a_directory_only_where_the_wheel_ships_it() {
        let wheel = src_wheel();
        for (relative, source, laid_out) in [
            ("pkg/data.json", "/p/src/pkg/data.json", true),
            ("pkg/sub/.gitignore", "/p/src/pkg/sub/.gitignore", true),
            ("x.py/a.py", "/p/src/x.py/a.py", false),
            ("data/a.json", "/p/src/data/a.json", false),
            // a directory of a shipped one's name below another root
            ("pkg/a.py", "/p/lib/pkg/a.py", false),
            // below no packaging root
            ("m.py", "/p/m.py", false),
            ("README.md", "/p/README.md", false),
        ] {
            assert_eq!(
                wheel.lays_out(Path::new(relative), Path::new(source)),
                laid_out,
                "{source}"
            );
        }
    }

    /// an extension module an editable install compiled into the tree outlives a build, whether or
    /// not the build before it carried a file of the same name there, and no other build of the
    /// module is laid out beside it
    #[test]
    fn a_compiled_extension_is_left_as_it_is() {
        let project = tempfile::tempdir().expect("tempdir");
        let out = tempfile::tempdir().expect("tempdir");
        let source = |name: &str| {
            let path = project.path().join(name);
            fs::write(&path, "from the sources").expect("write");
            path
        };
        let compiled = Path::new("pkg").join("_native.abi3.so");
        let other = Path::new("pkg").join("_native.cpython-314-darwin.so");
        let unrelated = Path::new("pkg").join("_other.abi3.so");

        let mut first = Staging::new(out.path());
        for (relative, name) in [(&compiled, "a.so"), (&other, "b.so")] {
            first.copy(relative, &source(name)).expect("copied");
        }
        first.write_manifest().expect("written");

        fs::write(out.path().join(&compiled), "compiled").expect("write");
        fs::write(
            out.path().join(COMPILED_EXTENSION_RECORD),
            "pkg/_native.abi3.so\n",
        )
        .expect("write");
        for _ in 0..2 {
            let mut next = Staging {
                compiled: compiled_extension(out.path()),
                ..Staging::new(out.path())
            };
            for (relative, name) in [(&compiled, "a.so"), (&other, "b.so"), (&unrelated, "c.so")] {
                next.copy(relative, &source(name)).expect("copied");
            }
            next.write_manifest().expect("written");
            let contents = |relative: &Path| fs::read_to_string(out.path().join(relative)).ok();
            assert_eq!(contents(&compiled).as_deref(), Some("compiled"));
            assert_eq!(contents(&other), None);
            assert_eq!(contents(&unrelated).as_deref(), Some("from the sources"));
        }

        // once the compiled file is gone, the project's own is laid out as any other
        fs::remove_file(out.path().join(&compiled)).expect("removed");
        assert!(compiled_extension(out.path()).is_empty());
    }

    #[test]
    fn a_manifest_round_trips_through_its_portable_form() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut staging = Staging::new(directory.path());
        staging
            .write(&PathBuf::from("pkg").join("deep").join("a.py"), None, "")
            .expect("write");
        staging.write_manifest().expect("write the manifest");

        let manifest = read_manifest(&directory.path().join(MANIFEST_FILENAME));
        assert!(manifest.contains(&PathBuf::from("pkg").join("deep").join("a.py")));
        let rendered = fs::read_to_string(directory.path().join(MANIFEST_FILENAME)).expect("read");
        assert!(
            rendered.contains("pkg/deep/a.py"),
            "the manifest is written with `/` separators:\n{rendered}"
        );
    }
}
