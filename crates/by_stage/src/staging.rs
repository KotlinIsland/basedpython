//! The output tree itself: what lands where, and what a rebuild takes back.
//!
//! Every file is carried over to the same relative place, `.by` sources being the
//! ones that change on the way (they are transpiled, and, when `build.sources` is
//! on, carried over as well so a downstream basedpython project can read them).
//! The one rearrangement is the module roots: a src-layout project's `src/pkg/a.by`
//! is the module `pkg.a`, so it lands at `pkg/a.py`, not `src/pkg/a.py`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::Context;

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

/// An output tree being written.
pub struct Staging {
    out: PathBuf,
    /// relative destination -> the source it came from, for collision reporting
    written: BTreeMap<PathBuf, Option<PathBuf>>,
    /// destinations another writer produced -> the source each was produced from, held apart
    /// from `written` so a source that would land on one is reported rather than overwriting it
    recorded: BTreeMap<PathBuf, PathBuf>,
    /// the destinations in `written` that are copies of their source rather than something
    /// made from it
    copied: BTreeSet<PathBuf>,
    /// whether the tree is known to carry a manifest already — see [`Self::mark_as_output`]
    marked: bool,
    /// relative destination of each initializer written for a directory package -> the
    /// project directory it is the package of
    initializers: BTreeMap<PathBuf, PathBuf>,
}

impl Staging {
    pub fn new(out: &Path) -> Self {
        Self {
            out: out.to_path_buf(),
            written: BTreeMap::new(),
            recorded: BTreeMap::new(),
            copied: BTreeSet::new(),
            marked: false,
            initializers: BTreeMap::new(),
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
        if self.marked {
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

    /// Every file the build read, in sorted order and without duplicates.
    ///
    /// A `.by` appears once even though it produced two outputs — the python it
    /// was transpiled into and the copy of itself carried alongside.
    pub fn inputs(&self) -> BTreeSet<&Path> {
        self.written
            .values()
            .filter_map(|source| source.as_deref())
            .collect()
    }

    /// Every written path paired with the file it came from.
    pub fn entries(&self) -> impl Iterator<Item = (&Path, Option<&Path>)> {
        self.written
            .iter()
            .map(|(destination, source)| (destination.as_path(), source.as_deref()))
    }

    /// Whether the file at `relative` is a copy of its source, made by [`Self::copy`], rather
    /// than something written from it.
    pub(crate) fn is_copy(&self, relative: &Path) -> bool {
        self.copied.contains(relative)
    }

    /// Every path in the tree produced from a project file, paired with that file: what was
    /// written from a source, and what another writer recorded.
    pub(crate) fn laid_out(&self) -> impl Iterator<Item = (&Path, &Path)> {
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
        self.claim(relative, source)?;
        self.copied.remove(relative);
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
    pub fn initializers(&self) -> impl Iterator<Item = (&Path, &Path)> {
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
        self.claim(relative, Some(source))?;
        self.copied.insert(relative.to_path_buf());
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
            anyhow::bail!(
                "`{}` and {} both build to `{}` — \
                 they are the same module, so one of them has to be renamed",
                previous_source.display(),
                claimant(source),
                previous.display(),
            );
        }
        self.written
            .insert(relative.to_path_buf(), source.map(Path::to_path_buf));
        Ok(())
    }

    /// Delete what the previous build wrote and this one did not, then record
    /// what this one wrote, which was placed by the module roots `roots` of the project
    /// rooted at `root`.
    ///
    /// The tree is recorded whatever it holds, so that the next build prunes it, and then
    /// refused where two places it was laid out from provide one module ([`shadowed_module`]).
    pub fn finish(self, roots: &[PathBuf], root: &Path) -> anyhow::Result<()> {
        let shadowed = shadowed_module(&self.provided_modules(roots, root));
        self.write_manifest()?;
        match shadowed {
            Some(shadowed) => Err(anyhow::anyhow!("{shadowed}")),
            None => Ok(()),
        }
    }

    /// every module file in the tree that a project file or directory produced, with the
    /// directory it was placed relative to ([`placement_base`]) and the project path that
    /// produced it: a written or recorded file's source, and an initializer's package
    /// directory. what the build writes of its own accord comes from no place in the project
    fn provided_modules<'a>(
        &'a self,
        roots: &'a [PathBuf],
        root: &'a Path,
    ) -> Vec<ProvidedModule<'a>> {
        let from_sources = self.laid_out();
        let from_directories = self
            .initializers
            .iter()
            .map(|(destination, directory)| (destination.as_path(), directory.as_path()));
        from_sources
            .chain(from_directories)
            .filter_map(|(destination, source)| {
                let components = destination
                    .components()
                    .map(|component| component.as_os_str().to_str())
                    .collect::<Option<Vec<_>>>()?;
                let (file, directories) = components.split_last()?;
                let mut path = directories.to_vec();
                path.push(module_name(file)?);
                Some(ProvidedModule {
                    path,
                    base: placement_base(roots, root, source),
                    source,
                })
            })
            .collect()
    }

    fn write_manifest(self) -> anyhow::Result<()> {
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
            if current.contains(stale.as_path()) {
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

/// A module file in the output tree, by the dotted path python imports it under, the last
/// component being `__init__` for a package's initializer.
struct ProvidedModule<'a> {
    path: Vec<&'a str>,
    /// the directory the file was placed relative to, `None` for one below no place in the
    /// project, whose whole path was kept
    base: Option<&'a Path>,
    /// the project file or directory that produced it
    source: &'a Path,
}

/// How a module name was provided from one place in the project, at one level of the tree.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Provision {
    /// a module file of that name
    Module,
    /// a directory of that name with an initializer: a regular package
    Package,
    /// a directory of that name holding modules but no initializer: a portion of a namespace
    /// package
    Portion,
}

/// Two places the tree was laid out from that provide one module: the first module, in
/// dotted path order, that the tree does not hold as `by check` resolves it.
///
/// The tree lays every module root out in one directory, and python reads that directory as
/// one: of a module and a package of one name it imports the package, and two packages of one
/// name are one package, holding the modules of both. `by check` instead takes a name from
/// the first module root that has it. The two agree only where every place provides a name as
/// a portion of a namespace package, which python and `by check` both make of every portion
/// there is, and then only if the same holds for each name inside it. Files that are no module
/// do not take part: a directory of data is no package
fn shadowed_module(modules: &[ProvidedModule<'_>]) -> Option<String> {
    shadowed_below(&modules.iter().collect::<Vec<_>>(), 0)
}

/// [`shadowed_module`] of `modules`, the modules inside one directory of the tree, at `depth`
fn shadowed_below(modules: &[&ProvidedModule<'_>], depth: usize) -> Option<String> {
    let mut by_name: BTreeMap<&str, Vec<&ProvidedModule<'_>>> = BTreeMap::new();
    for module in modules {
        if let Some(name) = module.path.get(depth) {
            by_name.entry(name).or_default().push(module);
        }
    }
    for named in by_name.into_values() {
        // each place providing the name, with how it provides it and a file that shows it
        let mut provisions: BTreeMap<Option<&Path>, (Provision, &Path)> = BTreeMap::new();
        for module in &named {
            let provision = match module.path.len() - depth {
                1 => Provision::Module,
                2 if module.path[depth + 1] == "__init__" => Provision::Package,
                _ => Provision::Portion,
            };
            provisions
                .entry(module.base)
                .and_modify(|(held, shown)| {
                    if provision != Provision::Portion && *held == Provision::Portion {
                        *held = provision;
                        *shown = module.source;
                    }
                })
                .or_insert((provision, module.source));
        }
        if provisions.len() < 2 {
            continue;
        }
        if provisions
            .values()
            .all(|(provision, _)| *provision == Provision::Portion)
        {
            if let Some(shadowed) = shadowed_below(&named, depth + 1) {
                return Some(shadowed);
            }
            continue;
        }
        let mut shown = provisions.iter();
        let (Some((first_base, (_, first))), Some((second_base, (_, second)))) =
            (shown.next(), shown.next())
        else {
            continue;
        };
        let module = named[0].path[..=depth].join(".");
        return Some(format!(
            "`{}` and `{}` both provide the module `{module}`, from {} and {} — the build lays \
             both out in one directory, where python would not import the `{module}` that \
             `by check` checks, so one of them has to be renamed or kept out of the build with \
             `build.exclude`",
            first.display(),
            second.display(),
            place(*first_base),
            place(*second_base),
        ));
    }
    None
}

/// how [`shadowed_module`] names the place a module was laid out from
fn place(base: Option<&Path>) -> String {
    base.map_or_else(
        || "outside the project".to_owned(),
        |base| format!("`{}`", base.display()),
    )
}

/// the name python imports a module file `file` under, `None` for a file that is no module
///
/// python finds a module `name` in a directory as `name` followed by a suffix it knows: a source
/// or bytecode suffix, or one of the platform's extension suffixes (`.cpython-313-darwin.so`,
/// `.abi3.so`, `.pyd`), any of which ends in `.so` or `.pyd`. a stub and a basedpython source are
/// what `by check` and a downstream basedpython project find a module as
fn module_name(file: &str) -> Option<&str> {
    let name = [".py", ".pyi", ".pyc", ".by", ".byi"]
        .into_iter()
        .find_map(|suffix| file.strip_suffix(suffix))
        .filter(|stem| !stem.contains('.'))
        .or_else(|| {
            [".so", ".pyd"]
                .into_iter()
                .any(|suffix| file.ends_with(suffix))
                .then(|| file.split('.').next())
                .flatten()
        })?;
    (!name.is_empty()).then_some(name)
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

/// A relative path with `/` separators, whatever the platform.
fn portable(path: &Path) -> String {
    path.components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect::<Vec<_>>()
        .join("/")
}

/// Where `source`'s output goes, relative to the output root.
///
/// The tree mirrored is the *module* tree, not the directory tree: a src-layout
/// project's `src/pkg/main.by` is the module `pkg.main`, so it has to land at
/// `pkg/main.py`. Mirroring the directory instead emits `src/pkg/main.py`, whose
/// module is `src.pkg.main` — a name nothing imports, and one `run.main` cannot
/// sensibly be set to. A file outside every module root keeps its place relative
/// to the project.
pub(crate) fn relative_destination(roots: &[PathBuf], root: &Path, source: &Path) -> PathBuf {
    let relative = placement_base(roots, root, source)
        .and_then(|base| source.strip_prefix(base).ok())
        .unwrap_or(source);
    // whatever happened above, the result has to be *relative*: joined onto the
    // output directory an absolute path replaces it outright, so every emitted
    // file would land outside the output tree. keeping only the named components
    // also drops any `..`, which would climb back out of it
    relative
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect()
}

/// The directory [`relative_destination`] places `source` relative to: the deepest module root
/// holding it, else the project root. `None` for a source below neither, whose whole path is kept
pub(crate) fn placement_base<'a>(
    roots: &'a [PathBuf],
    root: &'a Path,
    source: &Path,
) -> Option<&'a Path> {
    // a nested root shadows the one containing it, whatever order the roots come in
    roots
        .iter()
        .map(PathBuf::as_path)
        .filter(|candidate| source.starts_with(candidate))
        .max_by_key(|candidate| candidate.components().count())
        .or_else(|| source.starts_with(root).then_some(root))
}

/// What a transpiled source is called in the output.
///
/// A stub stays a stub: `.byi` transpiles to `.pyi`, not to `.py`. Emitting a
/// stub as a module would put a body-less definition where python expects the
/// implementation, and it would shadow the real module at runtime.
pub fn transpiled_destination(roots: &[PathBuf], root: &Path, source: &Path) -> PathBuf {
    let extension = match source.extension().and_then(std::ffi::OsStr::to_str) {
        Some("byi") => "pyi",
        _ => "py",
    };
    relative_destination(roots, root, source).with_extension(extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn a_module_root_is_stripped() {
        let destination = transpiled_destination(
            &roots(&["/p/src"]),
            Path::new("/p"),
            Path::new("/p/src/pkg/main.by"),
        );
        assert_eq!(destination, PathBuf::from("pkg/main.py"));
    }

    #[test]
    fn the_deepest_root_wins() {
        let destination = transpiled_destination(
            &roots(&["/p/src/inner", "/p/src"]),
            Path::new("/p"),
            Path::new("/p/src/inner/pkg/main.by"),
        );
        assert_eq!(destination, PathBuf::from("pkg/main.py"));
    }

    /// the roots `module_roots` gives come deepest first, and a list from anywhere else need not
    #[test]
    fn the_deepest_root_wins_whatever_the_order() {
        let destination = transpiled_destination(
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
        let destination = transpiled_destination(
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
        let destination =
            transpiled_destination(&roots(&["/p"]), Path::new("/p"), Path::new("/p/a.byi"));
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
        first.finish(&[], directory.path()).expect("finish");
        assert!(directory.path().join("pkg/gone.py").exists());

        let mut second = Staging::new(directory.path());
        second
            .write(Path::new("kept.py"), None, "x = 1\n")
            .expect("write");
        second.finish(&[], directory.path()).expect("finish");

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
        staging.finish(&[], directory.path()).expect("finish");

        Staging::new(directory.path())
            .finish(&[], directory.path())
            .expect("finish");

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
        staging.finish(&[], directory.path()).expect("finish");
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
        first.finish(&[], directory.path()).expect("finish");

        let mut second = Staging::new(directory.path());
        second
            .write(Path::new("kept.py"), None, "x = 1\n")
            .expect("write");
        assert!(
            read_manifest(&directory.path().join(MANIFEST_FILENAME)).contains(Path::new("gone.py")),
            "the previous build's record survives until this one replaces it"
        );
        second.finish(&[], directory.path()).expect("finish");
        assert!(!directory.path().join("gone.py").exists());
    }

    #[test]
    fn a_manifest_round_trips_through_its_portable_form() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut staging = Staging::new(directory.path());
        staging
            .write(&PathBuf::from("pkg").join("deep").join("a.py"), None, "")
            .expect("write");
        staging.finish(&[], directory.path()).expect("finish");

        let manifest = read_manifest(&directory.path().join(MANIFEST_FILENAME));
        assert!(manifest.contains(&PathBuf::from("pkg").join("deep").join("a.py")));
        let rendered = fs::read_to_string(directory.path().join(MANIFEST_FILENAME)).expect("read");
        assert!(
            rendered.contains("pkg/deep/a.py"),
            "the manifest is written with `/` separators:\n{rendered}"
        );
    }

    /// `files` written into a tree, each `(destination, source)`, finished as a project at `/p`
    /// with the module roots `/p/src` and `/p` would be: what the finish refuses, if anything
    fn shadowing(files: &[(&str, &str)]) -> Option<String> {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut staging = Staging::new(directory.path());
        for (destination, source) in files {
            match source.strip_suffix('/') {
                Some(package) => staging
                    .write_initializer(Path::new(destination), Path::new(package))
                    .expect("write"),
                None => staging
                    .write(Path::new(destination), Some(Path::new(source)), "")
                    .expect("write"),
            }
        }
        let refused = staging
            .finish(&roots(&["/p/src", "/p"]), Path::new("/p"))
            .err()
            .map(|error| error.to_string());
        assert!(
            read_manifest(&directory.path().join(MANIFEST_FILENAME))
                .contains(Path::new(files[0].0)),
            "a refused tree is recorded all the same, so the next build takes it back"
        );
        refused
    }

    /// a module and a package of one name from two module roots: python imports the package
    /// from the one directory the tree lays both out in, while `by check` takes the module
    /// from the root searched first
    #[test]
    fn a_module_and_a_package_of_one_name_from_two_roots_are_refused() {
        let refused = shadowing(&[
            ("x.py", "/p/src/x.by"),
            ("x/__init__.py", "/p/x/__init__.by"),
        ])
        .expect("refused");
        assert_eq!(
            refused,
            "`/p/x/__init__.by` and `/p/src/x.by` both provide the module `x`, from `/p` and \
             `/p/src` — the build lays both out in one directory, where python would not import \
             the `x` that `by check` checks, so one of them has to be renamed or kept out of the \
             build with `build.exclude`"
        );
    }

    /// two packages of one name from two module roots are one package to python, holding the
    /// modules of both, and the first root's alone to `by check`. a package the build writes
    /// the initializer of counts as one written by hand
    #[test]
    fn two_packages_of_one_name_from_two_roots_are_refused() {
        let refused = shadowing(&[
            ("common/__init__.py", "/p/src/common/"),
            ("common/a.py", "/p/src/common/a.by"),
            ("common/b.py", "/p/common/b.py"),
        ])
        .expect("refused");
        assert!(refused.contains("the module `common`"), "{refused}");
    }

    /// an extension module is a module of its name whatever its platform suffix, and python
    /// prefers it to a source module beside it
    #[test]
    fn an_extension_module_and_a_source_module_from_two_roots_are_refused() {
        let refused = shadowing(&[
            ("x.cpython-313-darwin.so", "/p/src/x.by"),
            ("x.py", "/p/x.py"),
        ])
        .expect("refused");
        assert!(refused.contains("the module `x`"), "{refused}");
    }

    /// portions of a namespace package are one package to python and to `by check` alike, so
    /// they meet in the tree as they meet in the project, unless a name inside them is
    /// provided twice
    #[test]
    fn namespace_portions_from_two_roots_meet_unless_a_name_inside_is_shadowed() {
        assert_eq!(
            shadowing(&[("ns/a.py", "/p/src/ns/a.by"), ("ns/b.py", "/p/ns/b.py")]),
            None
        );
        let refused = shadowing(&[
            ("ns/a.py", "/p/src/ns/a.by"),
            ("ns/a/__init__.py", "/p/ns/a/__init__.py"),
        ])
        .expect("refused");
        assert!(refused.contains("the module `ns.a`"), "{refused}");
    }

    /// a file that is no module provides no module name, so a directory of data beside a
    /// module of its name shadows nothing
    #[test]
    fn data_files_provide_no_module() {
        assert_eq!(
            shadowing(&[
                ("x.py", "/p/src/x.by"),
                ("x/table.json", "/p/x/table.json"),
                ("x/x.tar.gz", "/p/x/x.tar.gz"),
            ]),
            None
        );
    }

    /// one module root providing a name twice is python's own layout, which `by check` reads
    /// as python does
    #[test]
    fn one_root_providing_a_name_twice_is_its_own_layout() {
        assert_eq!(
            shadowing(&[
                ("x.py", "/p/src/x.by"),
                ("x/__init__.py", "/p/src/x/__init__.by"),
                ("x.pyi", "/p/src/x.byi"),
            ]),
            None
        );
    }

    #[test]
    fn a_module_is_named_as_python_imports_it() {
        assert_eq!(module_name("a.py"), Some("a"));
        assert_eq!(module_name("a.pyi"), Some("a"));
        assert_eq!(module_name("a.by"), Some("a"));
        assert_eq!(module_name("a.cpython-313-darwin.so"), Some("a"));
        assert_eq!(module_name("a.cp313-win_amd64.pyd"), Some("a"));
        assert_eq!(module_name("a.abi3.so"), Some("a"));
        assert_eq!(module_name("a.b.py"), None);
        assert_eq!(module_name("a.json"), None);
        assert_eq!(module_name("py.typed"), None);
        assert_eq!(module_name(".py"), None);
    }
}
