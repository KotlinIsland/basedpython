//! the cache `by run` runs a program out of: each `.by` module's transpile, and what
//! runs the program, kept outside the project
//!
//! # where
//!
//! under the user cache directory `by` shares with ty (`$XDG_CACHE_HOME/ty`, else `~/.cache/ty`,
//! or `%LOCALAPPDATA%\ty\cache` on windows), in `basedpython-run/<project>`, where `<project>` is
//! the project root's directory name and a digest of its canonical path. no part of it is inside
//! the project, and a cache directory that is not absolute is refused rather than made relative
//! to wherever `by` runs
//!
//! # what
//!
//! - `objects/ab/cdef….py`: one module's transpile, named by the sha-256 of the `.by` path it was
//!   transpiled from and the python it was transpiled into. a run that transpiles a module as an
//!   earlier run did reads the earlier run's file rather than writing it again
//! - `objects/ab/cdef….cpython-313-darwin.so`, with the interpreter's own suffix: one module's
//!   extension, for `--compiled`, named by the sha-256 of everything it is a function of (see
//!   `by_build::Prepared::identity`), and beside it, with `.sha256` after its name, the digest of
//!   what was built. a run that would build what an earlier run built uses the earlier run's
//! - `runs/<digest>/`: what one run needs beside its modules: the runner, the map from each
//!   module's transpile to its `.by` and lines, the record of the project, the runtime's helpers,
//!   and the list of the objects the map names. it is named by the sha-256 of those files, so a run
//!   that needs what an earlier run needed runs out of the earlier run's directory. its
//!   `retranspiled/` holds, named as the objects are, the transpile of each `.by` module saved or
//!   added while a program runs out of it, which the program has `by` make when it imports the
//!   module, and beside each, with `.json` for `.py`, the answer `by retranspile` gave for it. its
//!   `_by_check.json` holds what the last check of the program as it was to come to found, which
//!   answers whatever asks while nothing that check read has changed
//! - `runs/<digest>/boot/`: what puts the import support in each python the program starts: a
//!   `sitecustomize` that loads the runner out of the run directory
//! - `locks/<digest>`: a lock on each run directory, held shared by the `by` that runs a program
//!   out of it and by every python running the program, the program's own and each it starts, for
//!   as long as each lives: a child can outlive the program, and the program the `by` that started
//!   it. its modification time is when it last started one
//! - `lock`: the project's lock, held shared by a run while it writes into the cache, and by
//!   `by retranspile` while it writes into a run directory, and exclusively while the garbage is
//!   collected. its modification time is when a run last started
//! - `tmp/`: what is being written
//!
//! # writing
//!
//! a file or a directory is written whole under `tmp/` and renamed to its name, so a name holds a
//! whole entry or nothing. two runs that write one name write the same bytes, so whichever rename
//! comes second either replaces a file with its equal or finds the directory there already. what
//! is there already is read and compared before it is used, so an entry a crash left damaged is
//! written again rather than run
//!
//! # garbage
//!
//! a run that finds no other run of the project writing into the cache, nor running a program out
//! of a run directory it would remove, collects the garbage before it writes:
//!
//! - everything under `tmp/`, which nothing is writing: whatever writes there holds the project's
//!   lock shared
//! - every run directory but the 8 that most recently started a program, and those a program is
//!   running out of
//! - every object no run directory left lists
//! - the cache of every other project that has not started a run for 30 days, and no program is
//!   running out of, down to its lock, which is kept for a run that has it open to find the project
//!   empty
//!
//! a run directory is removed by renaming it under `tmp/` first, so a name never holds part of one,
//! and only while its lock is held exclusively: a python that takes the lock looks for the run
//! directory once it holds it, so it either keeps the directory or finds it gone

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, File, TryLockError};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use sha2::{Digest, Sha256};

use crate::emit::Transpiled;
use crate::sourcemap::{TracebackEntry, describe_module};

/// the directory of the user cache directory the cache is in
const CACHE_DIRECTORY: &str = "basedpython-run";

/// how many run directories a project keeps besides the ones a program is running out of
const KEPT_RUNS: usize = 8;

/// how long a project that starts no run keeps its cache
const ABANDONED_AFTER: Duration = Duration::from_hours(30 * 24);

const LOCK: &str = "lock";
const OBJECTS: &str = "objects";
const RUNS: &str = "runs";
const LOCKS: &str = "locks";
const TMP: &str = "tmp";

/// the directory of a run directory holding the modules transpiled again while a program ran out of
/// it
const RETRANSPILED: &str = "retranspiled";

/// the file of a run directory holding what the last check of the program as it was to come to
/// found, see [`RunDirectory::store_check`]
const CHECK: &str = "_by_check.json";

/// the file of a run directory listing the objects its map names, one a line, relative to
/// `objects/`
const OBJECT_LIST: &str = "objects.txt";

/// a project's part of the cache, held open for one run while that run writes into it
pub struct RunCache {
    dir: PathBuf,
    /// the project's lock, held shared until the run's directory is in place
    lock: File,
    /// every object this run's modules were stored as, relative to `objects/`
    objects: BTreeSet<String>,
}

/// a run directory in place, locked against garbage collection for as long as this lives
pub struct PublishedRun {
    dir: PathBuf,
    /// the project's part of the cache, which holds the run directory and the objects
    project: PathBuf,
    _lock: File,
}

impl PublishedRun {
    /// the run directory
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// the project's part of the cache: the run directory, the transpiles its map names and
    /// everything else of by's own the program can run code from
    pub fn project(&self) -> &Path {
        &self.project
    }
}

impl RunCache {
    /// the part of the cache under `cache_root`, as [`cache_root`] gives it, of the project
    /// rooted at `project_root`, after collecting the garbage when nothing else is using it
    pub fn open(cache_root: &Path, project_root: &Path) -> anyhow::Result<Self> {
        let dir = project_directory(cache_root, project_root);
        fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
        let lock = open_lock(&dir.join(LOCK))?;
        // read by another project's garbage collection as when this one last started a run
        let _ = lock.set_modified(SystemTime::now());
        match lock.try_lock() {
            Ok(()) => {
                collect_garbage(&dir);
                if let Some(parent) = dir.parent() {
                    collect_abandoned_projects(parent, &dir, SystemTime::now());
                }
                lock.unlock()
                    .with_context(|| format!("could not unlock {}", dir.join(LOCK).display()))?;
                lock.lock_shared()
            }
            Err(TryLockError::WouldBlock) => lock.lock_shared(),
            Err(TryLockError::Error(error)) => Err(error),
        }
        .with_context(|| format!("could not lock {}", dir.join(LOCK).display()))?;
        for part in [OBJECTS, RUNS, LOCKS, TMP] {
            let path = dir.join(part);
            fs::create_dir_all(&path)
                .with_context(|| format!("could not create {}", path.display()))?;
        }
        Ok(Self {
            dir,
            lock,
            objects: BTreeSet::new(),
        })
    }

    /// the module `emitted`, stored as an object, and described for the map with the object as
    /// its python
    pub fn store_module(&mut self, emitted: &Transpiled<'_>) -> anyhow::Result<TracebackEntry> {
        let mut entry = describe_module(emitted);
        let (path, relative) = store_object(
            &self.dir,
            &self.dir.join(OBJECTS),
            &entry.by_path,
            emitted.python.as_bytes(),
        )?;
        entry.py_path = path;
        self.objects.insert(relative);
        Ok(entry)
    }

    /// an extension module, stored as an object named by the sha-256 of `identity`, everything it
    /// is a function of, with `suffix`, the extension's own: where it is. `build` compiles it into
    /// the empty directory it is given and answers where the extension is, and is called only when
    /// the cache does not hold one of that name whole, so an extension a run built is never built
    /// again
    ///
    /// only the compiler can say what an extension should hold, so beside it, with `.sha256`
    /// after its name, is the digest of what was built: one that does not hold it, left part
    /// written or damaged, is built again
    pub fn store_extension(
        &mut self,
        identity: &[u8],
        suffix: &str,
        build: impl FnOnce(&Path) -> anyhow::Result<PathBuf>,
    ) -> anyhow::Result<PathBuf> {
        let mut digest = Sha256::new();
        digest.update(b"extension\0");
        digest.update(identity);
        let digest = hex(&digest.finalize());
        let relative = format!("{}/{}{suffix}", &digest[..2], &digest[2..]);
        let sealed_relative = format!("{relative}.sha256");
        let objects = self.dir.join(OBJECTS);
        let path = objects.join(&relative);
        let seal = objects.join(&sealed_relative);
        let whole = read_whole(&seal)
            .zip(read_whole(&path))
            .is_some_and(|(seal, held)| seal == hex(&Sha256::digest(held)).as_bytes());
        if !whole {
            let (scratch, ()) = fresh(&self.dir, |path| fs::create_dir(path))?;
            let stored = build(&scratch).and_then(|built| {
                let bytes = fs::read(&built)
                    .with_context(|| format!("could not read {}", built.display()))?;
                write_file(&self.dir, &path, &bytes)?;
                write_file(&self.dir, &seal, hex(&Sha256::digest(&bytes)).as_bytes())
            });
            let _ = fs::remove_dir_all(&scratch);
            stored?;
        }
        self.objects.insert(relative);
        self.objects.insert(sealed_relative);
        Ok(path)
    }

    /// put the run directory holding `files` in place, and lock it for as long as the run lasts
    ///
    /// `files` gives each file's path relative to the run directory and its text, for a run
    /// directory at the path it is called with: its map names the files beside it by their
    /// absolute paths. it is called once to name the directory, at a path the cache never puts
    /// one, and once more to write it
    pub fn publish(
        self,
        files: impl Fn(&Path) -> anyhow::Result<Vec<(PathBuf, String)>>,
    ) -> anyhow::Result<PublishedRun> {
        let runs = self.dir.join(RUNS);
        let listing = object_list(&self.objects);
        let mut named = files(&runs)?;
        named.push((PathBuf::from(OBJECT_LIST), listing.clone()));
        let name = run_digest(&named);
        let run = runs.join(&name);
        let mut contents = files(&run)?;
        contents.push((PathBuf::from(OBJECT_LIST), listing));
        publish_directory(&self.dir, &run, &contents)?;
        let lock_path = self.dir.join(LOCKS).join(&name);
        let lock = open_lock(&lock_path)?;
        lock.lock_shared()
            .with_context(|| format!("could not lock {}", lock_path.display()))?;
        // when it last started a program, which garbage collection keeps the latest of
        let _ = lock.set_modified(SystemTime::now());
        // the run directory is locked, so the project's lock can go: garbage collection keeps a
        // locked run directory and every object it lists
        drop(self.lock);
        Ok(PublishedRun {
            dir: run,
            project: self.dir,
            _lock: lock,
        })
    }
}

/// a run directory of the cache, held open to store a module of the program running out of it
/// that was transpiled again since the run directory was published
///
/// it holds the project's lock shared, as a run writing into the cache does, so no garbage
/// collection empties `tmp/` while it writes there, and the run directory's, so none removes the
/// run directory
pub(crate) struct RunDirectory {
    dir: PathBuf,
    project: PathBuf,
    _project_lock: File,
    _run_lock: File,
}

impl RunDirectory {
    /// the run directory `run`, or why it is not one of the cache's, before anything is written
    pub(crate) fn open(run: &Path) -> anyhow::Result<Self> {
        let not_a_run = || {
            format!(
                "`{}` is not a run directory of the run cache",
                run.display()
            )
        };
        let (Some(name), Some(project)) = (
            run.file_name(),
            run.parent()
                .filter(|runs| runs.file_name() == Some(OsStr::new(RUNS)))
                .and_then(Path::parent),
        ) else {
            anyhow::bail!(not_a_run());
        };
        if !run.is_dir() || !project.join(LOCK).is_file() {
            anyhow::bail!(not_a_run());
        }
        let project_lock = open_lock(&project.join(LOCK))?;
        project_lock
            .lock_shared()
            .with_context(|| format!("could not lock {}", project.join(LOCK).display()))?;
        let run_lock_path = project.join(LOCKS).join(name);
        let run_lock = open_lock(&run_lock_path)?;
        run_lock
            .lock_shared()
            .with_context(|| format!("could not lock {}", run_lock_path.display()))?;
        // removed before the lock was taken, which only garbage collection does
        if !run.is_dir() {
            anyhow::bail!("the run cache no longer holds `{}`", run.display());
        }
        Ok(Self {
            dir: run.to_path_buf(),
            project: project.to_path_buf(),
            _project_lock: project_lock,
            _run_lock: run_lock,
        })
    }

    /// the run directory
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// what the last check of the program as it was to come to found, as
    /// [`Self::store_check`] stored it
    pub(crate) fn check(&self) -> Option<String> {
        fs::read_to_string(self.dir.join(CHECK)).ok()
    }

    /// `check`, what a check of the program as it was to come to found, written whole in the run
    /// directory, in place of the one there: a check of the program as it is now replaces one of
    /// the program as it was
    pub(crate) fn store_check(&self, check: &str) -> anyhow::Result<()> {
        write_file(&self.project, &self.dir.join(CHECK), check.as_bytes())
    }

    /// `python`, the module `entry` describes, stored in the run directory's `retranspiled/`, and
    /// `entry` with what it stored as its python
    ///
    /// it goes in the run directory rather than among the objects, which garbage collection
    /// removes once no run directory lists them, so it lasts as long as the run directory does:
    /// at least while a program runs out of it. it is named as an object is, so two processes of
    /// a program that transpile a module alike write the same bytes to the same name
    pub(crate) fn store_retranspiled(
        &self,
        mut entry: TracebackEntry,
        python: &str,
    ) -> anyhow::Result<TracebackEntry> {
        let (path, _) = store_object(
            &self.project,
            &self.dir.join(RETRANSPILED),
            &entry.by_path,
            python.as_bytes(),
        )?;
        entry.py_path = path;
        Ok(entry)
    }

    /// `answer`, what `by retranspile` answered for the module it transpiled again into
    /// `transpile`, which [`Self::store_retranspiled`] stored, written whole beside it: named as
    /// the transpile is, with `.json` for `.py`. where it is
    ///
    /// a process of the program has `by` transpile a module again itself, as it imports it, and
    /// passes the answer to nothing else: whatever else reads the run directory, a debugger asking
    /// how the program's modules map to their `.by` lines, learns of it here. two answers for one
    /// transpile differ only in how the file asked about was named, and the last written is the
    /// one kept
    pub(crate) fn store_retranspiled_answer(
        &self,
        transpile: &Path,
        answer: &str,
    ) -> anyhow::Result<PathBuf> {
        let retranspiled = self.dir.join(RETRANSPILED);
        if !transpile.starts_with(&retranspiled) {
            anyhow::bail!(
                "`{}` is not a module transpiled again into `{}`",
                transpile.display(),
                retranspiled.display()
            );
        }
        let path = transpile.with_extension("json");
        write_file(&self.project, &path, answer.as_bytes())?;
        Ok(path)
    }
}

/// `python`, transpiled from the `.by` at `by_path`, stored in `objects`, written whole through
/// `dir`'s `tmp/`: where it is, and where relative to `objects`. the file is named by
/// [`object_digest`], and kept as it is when it holds what that name says
fn store_object(
    dir: &Path,
    objects: &Path,
    by_path: &Path,
    python: &[u8],
) -> anyhow::Result<(PathBuf, String)> {
    let digest = object_digest(by_path, python);
    let relative = format!("{}/{}.py", &digest[..2], &digest[2..]);
    let path = objects.join(&relative);
    let held = read_whole(&path).is_some_and(|held| object_digest(by_path, &held) == digest);
    if !held {
        write_file(dir, &path, python)?;
    }
    Ok((path, relative))
}

/// the user cache directory, `cache_dir`, as the cache takes it: absolute, or refused
pub fn cache_root(cache_dir: Option<&Path>) -> anyhow::Result<PathBuf> {
    match cache_dir {
        Some(dir) if dir.is_absolute() => Ok(dir.to_path_buf()),
        Some(dir) => anyhow::bail!(
            "`by run` keeps its cache in the user cache directory, and found none: \
             it would be `{}`, relative to wherever `by` runs. set `XDG_CACHE_HOME` to a \
             directory to keep it in",
            dir.display()
        ),
        None => anyhow::bail!(
            "`by run` keeps its cache in the user cache directory, and found none. \
             set `XDG_CACHE_HOME` to a directory to keep it in"
        ),
    }
}

/// the directory of the cache under `cache_root`, as [`cache_root`] gives it, holding the project
/// rooted at `project_root`
fn project_directory(cache_root: &Path, project_root: &Path) -> PathBuf {
    cache_root
        .join(CACHE_DIRECTORY)
        .join(project_key(project_root))
}

/// the name of a project's directory in the cache: its root's directory name, made of characters
/// any file system takes, and a digest of the root's path, which tells two projects of one name
/// apart
pub(crate) fn project_key(project_root: &Path) -> String {
    let name: String = project_root
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    let digest = hex(&Sha256::digest(project_root.as_os_str().as_encoded_bytes()));
    format!("{}-{}", name.trim_start_matches('.'), &digest[..16])
}

/// the name of the object holding `python`, transpiled from the `.by` at `by_path`. the path is
/// part of it because the map has one entry for each object, which names the `.by` frames of its
/// code are in: two modules that transpile alike are still two objects
fn object_digest(by_path: &Path, python: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(by_path.as_os_str().as_encoded_bytes());
    digest.update([0]);
    digest.update(python);
    hex(&digest.finalize())
}

/// the name of the run directory holding `files`
fn run_digest(files: &[(PathBuf, String)]) -> String {
    let mut sorted: Vec<&(PathBuf, String)> = files.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut digest = Sha256::new();
    for (path, text) in sorted {
        let path = path.as_os_str().as_encoded_bytes();
        digest.update((path.len() as u64).to_le_bytes());
        digest.update(path);
        digest.update((text.len() as u64).to_le_bytes());
        digest.update(text.as_bytes());
    }
    hex(&digest.finalize())
}

/// the text of a run directory's [`OBJECT_LIST`]
fn object_list<'a>(objects: impl IntoIterator<Item = &'a String>) -> String {
    objects
        .into_iter()
        .fold(String::new(), |mut listing, object| {
            listing.push_str(object);
            listing.push('\n');
            listing
        })
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub(crate) fn open_lock(path: &Path) -> anyhow::Result<File> {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("could not open {}", path.display()))
}

pub(crate) fn read_whole(path: &Path) -> Option<Vec<u8>> {
    let mut held = Vec::new();
    File::open(path).ok()?.read_to_end(&mut held).ok()?;
    Some(held)
}

/// a path under `dir`'s `tmp/` that nothing has, made by `make`, which refuses one that exists
fn fresh<T>(dir: &Path, make: impl Fn(&Path) -> io::Result<T>) -> anyhow::Result<(PathBuf, T)> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let tmp = dir.join(TMP);
    fs::create_dir_all(&tmp).with_context(|| format!("could not create {}", tmp.display()))?;
    loop {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let path = tmp.join(format!(
            "{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        match make(&path) {
            Ok(made) => return Ok((path, made)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).with_context(|| format!("could not create {}", path.display()));
            }
        }
    }
}

/// write `bytes` to `path` whole: to a file under `dir`'s `tmp/`, on the disk before it is renamed
/// to `path`, so a crash leaves the name holding the whole file or what it held before
pub(crate) fn write_file(dir: &Path, path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let (temporary, mut file) = fresh(dir, |path| {
        File::options().write(true).create_new(true).open(path)
    })?;
    io::Write::write_all(&mut file, bytes)
        .and_then(|()| file.sync_all())
        .with_context(|| format!("could not write {}", temporary.display()))?;
    drop(file);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        // another run renamed the same bytes into place first, and the file is held open where
        // that refuses a rename over it
        if read_whole(path).is_some_and(|held| held == bytes) {
            return Ok(());
        }
        return Err(error).with_context(|| format!("could not write {}", path.display()));
    }
    // the rename is on the disk once its directory is. a directory cannot be opened to be
    // synced on windows, whose renames need nothing more
    if let Some(parent) = path.parent() {
        let _ = File::open(parent).and_then(|directory| directory.sync_all());
    }
    Ok(())
}

/// whether the directory `run` holds each of `contents`, as it was written
fn holds_all(run: &Path, contents: &[(PathBuf, String)]) -> bool {
    contents.iter().all(|(relative, text)| {
        read_whole(&run.join(relative)).is_some_and(|held| held == text.as_bytes())
    })
}

/// put the directory `run` holding `contents` in place: written whole under `dir`'s `tmp/` and
/// renamed to `run`, or left as it is when another run put it there first. one holding something
/// else, which a crash left part written, is set aside and written again
fn publish_directory(dir: &Path, run: &Path, contents: &[(PathBuf, String)]) -> anyhow::Result<()> {
    // a rename can lose to one other run's at most once for each time that run set the
    // directory aside, which it does only to replace one that was damaged
    for _ in 0..3 {
        if run.is_dir() {
            if holds_all(run, contents) {
                return Ok(());
            }
            discard(dir, run);
        }
        let (temporary, ()) = fresh(dir, |path| fs::create_dir(path))?;
        for (relative, text) in contents {
            let path = temporary.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("could not create {}", parent.display()))?;
            }
            fs::write(&path, text)
                .with_context(|| format!("could not write {}", path.display()))?;
        }
        match fs::rename(&temporary, run) {
            Ok(()) => return Ok(()),
            Err(error) if !run.is_dir() => {
                let _ = fs::remove_dir_all(&temporary);
                return Err(error).with_context(|| format!("could not create {}", run.display()));
            }
            Err(_) => {
                let _ = fs::remove_dir_all(&temporary);
            }
        }
    }
    anyhow::bail!(
        "could not create {}: other runs kept replacing it",
        run.display()
    )
}

/// remove `path`, a run directory or a part of a project's cache, by renaming it under `dir`'s
/// `tmp/` first, so its name never holds part of it
pub(crate) fn discard(dir: &Path, path: &Path) {
    if let Ok((aside, ())) = fresh(dir, |aside| fs::rename(path, aside)) {
        let _ = fs::remove_dir_all(aside);
    }
}

pub(crate) fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
}

/// the lock at `path`, held exclusively, or `None` when a process holds it, or it cannot be
/// opened
///
/// a process that takes a run directory's lock looks for the run directory once it holds it, and
/// the run directory goes only while garbage collection holds the lock: so a process either holds
/// the lock first, and the run directory stays, or finds it gone
pub(crate) fn lock_exclusively(path: &Path) -> Option<File> {
    let file = open_lock(path).ok()?;
    file.try_lock().ok()?;
    Some(file)
}

pub(crate) fn children(path: &Path) -> Vec<PathBuf> {
    fs::read_dir(path)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn remove(path: &Path) {
    if path.is_dir() && !path.is_symlink() {
        let _ = fs::remove_dir_all(path);
    } else {
        let _ = fs::remove_file(path);
    }
}

/// collect the garbage of the project's cache at `dir`, whose lock is held exclusively, so no run
/// of the project is writing into it. it is best effort: what cannot be removed stays for the next
/// collection
fn collect_garbage(dir: &Path) {
    for leftover in children(&dir.join(TMP)) {
        remove(&leftover);
    }
    let locks = dir.join(LOCKS);
    let mut runs: Vec<(SystemTime, PathBuf)> = children(&dir.join(RUNS))
        .into_iter()
        .filter(|run| run.is_dir())
        .map(|run| {
            let started = run
                .file_name()
                .and_then(|name| modified(&locks.join(name)))
                .unwrap_or(SystemTime::UNIX_EPOCH);
            (started, run)
        })
        .collect();
    runs.sort_by_key(|run| std::cmp::Reverse(run.0));
    let mut kept = Vec::new();
    for (index, (_, run)) in runs.into_iter().enumerate() {
        let Some(name) = run.file_name().map(ToOwned::to_owned) else {
            continue;
        };
        let held = (index >= KEPT_RUNS)
            .then(|| lock_exclusively(&locks.join(&name)))
            .flatten();
        let Some(held) = held else {
            kept.push(run);
            continue;
        };
        discard(dir, &run);
        drop(held);
        let _ = fs::remove_file(locks.join(&name));
    }
    for lock in children(&locks) {
        if lock
            .file_name()
            .is_none_or(|name| !dir.join(RUNS).join(name).is_dir())
        {
            let _ = fs::remove_file(lock);
        }
    }
    let mut listed = BTreeSet::new();
    for run in &kept {
        // a run directory whose list cannot be read may name any object, so none is removed
        let Ok(listing) = fs::read_to_string(run.join(OBJECT_LIST)) else {
            return;
        };
        listed.extend(listing.lines().map(str::to_owned));
    }
    let objects = dir.join(OBJECTS);
    for fan in children(&objects) {
        for object in children(&fan) {
            let relative = object
                .strip_prefix(&objects)
                .ok()
                .map(|relative| relative.to_string_lossy().replace('\\', "/"));
            if relative.is_none_or(|relative| !listed.contains(&relative)) {
                remove(&object);
            }
        }
        let _ = fs::remove_dir(&fan);
    }
}

/// empty the cache of every project under `parent` but the one at `own` that has started no run
/// since `now` less [`ABANDONED_AFTER`], and that no run is using. each keeps its lock: a run
/// that opened it then finds the project empty, as a first run does
fn collect_abandoned_projects(parent: &Path, own: &Path, now: SystemTime) {
    let abandoned = |lock: &Path| {
        modified(lock).is_some_and(|started| {
            now.duration_since(started)
                .is_ok_and(|since| since > ABANDONED_AFTER)
        })
    };
    for project in children(parent) {
        let lock_path = project.join(LOCK);
        if project == own || !abandoned(&lock_path) {
            continue;
        }
        let Ok(lock) = open_lock(&lock_path) else {
            continue;
        };
        // a run that started since the first look has stamped the lock before waiting for it
        if lock.try_lock().is_err() || !abandoned(&lock_path) {
            continue;
        }
        // a program still running out of a run directory holds its lock, however long ago its
        // run started, and a process that takes one once these are let go of finds its run
        // directory gone
        let Some(held) = children(&project.join(LOCKS))
            .iter()
            .map(|run_lock| lock_exclusively(run_lock))
            .collect::<Option<Vec<File>>>()
        else {
            continue;
        };
        for part in [RUNS, OBJECTS] {
            let path = project.join(part);
            if path.exists() {
                discard(&project, &path);
            }
        }
        drop(held);
        let locks = project.join(LOCKS);
        if locks.exists() {
            discard(&project, &locks);
        }
        for leftover in children(&project.join(TMP)) {
            remove(&leftover);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_directory(project: &Path, name: &str, objects: &[&str], started: SystemTime) {
        let run = project.join(RUNS).join(name);
        fs::create_dir_all(&run).unwrap();
        let objects: Vec<String> = objects.iter().map(|object| (*object).to_owned()).collect();
        fs::write(run.join(OBJECT_LIST), object_list(&objects)).unwrap();
        fs::create_dir_all(project.join(LOCKS)).unwrap();
        let lock = open_lock(&project.join(LOCKS).join(name)).unwrap();
        lock.set_modified(started).unwrap();
    }

    fn object(project: &Path, relative: &str) {
        let path = project.join(OBJECTS).join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x = 1\n").unwrap();
    }

    fn project() -> (tempfile::TempDir, PathBuf) {
        let cache = tempfile::tempdir().unwrap();
        let dir = cache.path().join(CACHE_DIRECTORY).join("p-0");
        for part in [OBJECTS, RUNS, LOCKS, TMP] {
            fs::create_dir_all(dir.join(part)).unwrap();
        }
        (cache, dir)
    }

    fn names(path: &Path) -> BTreeSet<String> {
        children(path)
            .iter()
            .filter_map(|child| Some(child.file_name()?.to_string_lossy().into_owned()))
            .collect()
    }

    /// the most recently started runs stay, with the objects they list; older runs go, and so do
    /// the objects only they listed, and whatever was left being written
    #[test]
    fn garbage_collection_keeps_the_latest_runs_and_their_objects() {
        let (_cache, dir) = project();
        let epoch = SystemTime::UNIX_EPOCH;
        for index in 0..KEPT_RUNS + 2 {
            let started = epoch + Duration::from_secs(1000 + index as u64);
            let shared = "00/shared.py";
            let own = format!("{index:02}/own.py");
            object(&dir, shared);
            object(&dir, &own);
            run_directory(&dir, &format!("run{index:02}"), &[shared, &own], started);
        }
        fs::write(dir.join(TMP).join("left"), "").unwrap();

        collect_garbage(&dir);

        let expected: BTreeSet<String> = (2..KEPT_RUNS + 2).map(|i| format!("run{i:02}")).collect();
        assert_eq!(names(&dir.join(RUNS)), expected);
        assert_eq!(names(&dir.join(LOCKS)), expected);
        let objects = names(&dir.join(OBJECTS));
        assert!(objects.contains("00"), "an object a kept run lists went");
        assert!(
            !objects.contains("01"),
            "an object only a removed run listed stayed"
        );
        assert!(names(&dir.join(TMP)).is_empty());
    }

    /// a run directory a program is running out of stays, however long ago it started
    #[test]
    fn garbage_collection_keeps_a_run_in_use() {
        let (_cache, dir) = project();
        let epoch = SystemTime::UNIX_EPOCH;
        for index in 0..=KEPT_RUNS {
            let started = epoch + Duration::from_secs(1000 + index as u64);
            run_directory(&dir, &format!("run{index:02}"), &[], started);
        }
        let held = open_lock(&dir.join(LOCKS).join("run00")).unwrap();
        held.lock_shared().unwrap();

        collect_garbage(&dir);

        assert!(dir.join(RUNS).join("run00").is_dir());
        assert_eq!(names(&dir.join(RUNS)).len(), KEPT_RUNS + 1);
    }

    /// what a module transpiled again into a run directory is being written as, under `tmp/`, is
    /// left by the garbage collection of a run of the project that starts meanwhile, and so is the
    /// run directory, however many runs have started since
    #[test]
    fn garbage_collection_leaves_what_a_module_transpiled_again_is_written_as() {
        let cache = tempfile::tempdir().unwrap();
        let project_root = cache.path().join("project");
        let dir = project_directory(cache.path(), &project_root);
        for part in [OBJECTS, RUNS, LOCKS, TMP] {
            fs::create_dir_all(dir.join(part)).unwrap();
        }
        open_lock(&dir.join(LOCK)).unwrap();
        let epoch = SystemTime::UNIX_EPOCH;
        for index in 0..=KEPT_RUNS {
            let started = epoch + Duration::from_secs(1000 + index as u64);
            run_directory(&dir, &format!("run{index:02}"), &[], started);
        }
        let run = RunDirectory::open(&dir.join(RUNS).join("run00")).unwrap();
        let writing = dir.join(TMP).join("being-written");
        fs::write(&writing, "x = 1\n").unwrap();

        drop(RunCache::open(cache.path(), &project_root).unwrap());

        assert!(writing.is_file(), "what was being written went");
        assert!(run.dir().is_dir(), "the run directory went");
    }

    /// an extension the cache holds is used again only while it holds what was built: one left
    /// part written is built again
    #[test]
    fn an_extension_left_part_written_is_built_again() {
        let cache = tempfile::tempdir().unwrap();
        let project_root = cache.path().join("project");
        let mut run = RunCache::open(cache.path(), &project_root).unwrap();
        let builds = std::cell::Cell::new(0);
        let mut store = || {
            run.store_extension(b"identity", ".so", |directory| {
                builds.set(builds.get() + 1);
                let built = directory.join("m.so");
                fs::write(&built, "the whole extension").unwrap();
                Ok(built)
            })
            .unwrap()
        };

        let path = store();
        store();
        assert_eq!(builds.get(), 1);
        fs::write(&path, "the whole").unwrap();
        store();
        assert_eq!(builds.get(), 2);
        assert_eq!(fs::read_to_string(&path).unwrap(), "the whole extension");
    }

    /// a directory that holds a run's record but is not a run directory of the cache is refused
    /// before anything is written into it
    #[test]
    fn a_run_directory_outside_the_cache_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let error = RunDirectory::open(&elsewhere)
            .err()
            .map(|error| error.to_string());
        assert_eq!(
            error,
            Some(format!(
                "`{}` is not a run directory of the run cache",
                elsewhere.display()
            ))
        );
        assert!(!dir.path().join(TMP).exists());
    }

    /// another project that has started no run for a long while is emptied down to its lock; one
    /// that started a run recently, and one a run is using, are left
    #[test]
    fn garbage_collection_empties_an_abandoned_project() {
        let (cache, own) = project();
        let parent = cache.path().join(CACHE_DIRECTORY);
        let now = SystemTime::now();
        let long_ago = now - ABANDONED_AFTER - Duration::from_secs(60);
        let make = |name: &str, started: SystemTime| {
            let dir = parent.join(name);
            run_directory(&dir, "run", &["00/x.py"], started);
            object(&dir, "00/x.py");
            let lock = open_lock(&dir.join(LOCK)).unwrap();
            lock.set_modified(started).unwrap();
            dir
        };
        let abandoned = make("abandoned-0", long_ago);
        let recent = make("recent-0", now);
        // a program running out of a run directory holds the run's lock, and not the project's,
        // which its run let go of once the run directory was in place
        let busy = make("busy-0", long_ago);
        let held = open_lock(&busy.join(LOCKS).join("run")).unwrap();
        held.lock_shared().unwrap();

        collect_abandoned_projects(&parent, &own, now);

        assert_eq!(
            names(&abandoned),
            BTreeSet::from([LOCK.to_owned(), TMP.to_owned()])
        );
        assert!(names(&abandoned.join(TMP)).is_empty());
        assert!(recent.join(RUNS).join("run").is_dir());
        assert!(busy.join(RUNS).join("run").is_dir());
    }
}
