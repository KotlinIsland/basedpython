//! answers kept on disk, each with every path the computation that made it looked up, for a later
//! process to give while each of those paths holds what it held
//!
//! # where
//!
//! under the user cache directory `by` shares with ty, in `basedpython-answers/<project>`, where
//! `<project>` is named as `by run` names a project in its cache: the project root's directory
//! name and a digest of its path. nothing is written inside the project
//!
//! # what
//!
//! - `answers/<digest>.json`: one answer, named by the sha-256 of its key, holding the key, the
//!   paths looked up with what was found at each (see [`crate::lookups`]), and the answer
//! - `lock`: held shared while an answer is written, and exclusively while the garbage is
//!   collected. its modification time is when the project last stored or gave an answer
//! - `tmp/`: what is being written
//!
//! the key says everything the answer is a function of besides the paths: which build of `by`
//! made it, and how the database it was computed in was set up. an answer is given only when its
//! key is the one asked for and every path holds what it held, so an edited file, a package
//! installed or removed, a module created where it would shadow one that was found, another build
//! of `by` or other settings each make it no answer
//!
//! # writing
//!
//! an answer is written whole under `tmp/` and renamed to its name, so a name holds a whole answer
//! or nothing. two processes that store under one key rename one answer over the other, and each
//! is an answer for the paths it lists. what can't be read, or reads as something other than an
//! answer, is no answer, and the next store replaces it
//!
//! # garbage
//!
//! a store that finds no other process writing into the project collects the garbage: everything
//! under `tmp/`, every answer but the [`KEPT_ANSWERS`] most recently stored or given, and every
//! other project that has not stored or given an answer for 30 days. delete
//! `basedpython-answers` to empty the store

use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use ruff_db::system::System;
use sha2::{Digest, Sha256};

use crate::lookups;
use crate::run_cache::{
    children, hex, lock_exclusively, modified, open_lock, project_key, read_whole, remove,
    write_file,
};

/// the directory of the user cache directory the store is in
const CACHE_DIRECTORY: &str = "basedpython-answers";

/// how many answers a project keeps
const KEPT_ANSWERS: usize = 16;

/// how long a project that stores and gives no answer keeps its answers
const ABANDONED_AFTER: Duration = Duration::from_hours(30 * 24);

const ANSWERS: &str = "answers";
const LOCK: &str = "lock";
const TMP: &str = "tmp";

/// what an answer's file holds
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    key: String,
    lookups: Vec<(PathBuf, String)>,
    answer: String,
}

/// the answers of one project
#[derive(Debug, Clone)]
pub struct AnswerStore {
    dir: PathBuf,
}

impl AnswerStore {
    /// the answers of the project rooted at `project_root`, under the user cache directory
    /// `cache_root`. nothing is read or written until an answer is asked for or stored
    pub fn new(cache_root: &Path, project_root: &Path) -> Self {
        Self {
            dir: cache_root
                .join(CACHE_DIRECTORY)
                .join(project_key(project_root)),
        }
    }

    /// the answer stored under `key`, while every path it lists holds what it held as `system`
    /// reads it
    pub fn answer(&self, key: &str, system: &dyn System) -> Option<String> {
        let path = self.entry_path(key);
        let entry: Entry = serde_json::from_slice(&read_whole(&path)?).ok()?;
        if entry.key != key || !lookups::all_hold(&entry.lookups, system) {
            return None;
        }
        // read by garbage collection as when the answer, and the project, were last given
        let now = SystemTime::now();
        if let Ok(file) = File::options().write(true).open(&path) {
            let _ = file.set_modified(now);
        }
        if let Ok(lock) = File::options().write(true).open(self.dir.join(LOCK)) {
            let _ = lock.set_modified(now);
        }
        Some(entry.answer)
    }

    /// store `answer` under `key`, with every path the computation looked up
    pub fn store(
        &self,
        key: &str,
        lookups: Vec<(PathBuf, String)>,
        answer: String,
    ) -> anyhow::Result<()> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("could not create {}", self.dir.display()))?;
        let lock_path = self.dir.join(LOCK);
        let lock = open_lock(&lock_path)?;
        let _ = lock.set_modified(SystemTime::now());
        lock.lock_shared()
            .with_context(|| format!("could not lock {}", lock_path.display()))?;
        let entry = Entry {
            key: key.to_owned(),
            lookups,
            answer,
        };
        let bytes = serde_json::to_vec(&entry).context("could not render an answer")?;
        write_file(&self.dir, &self.entry_path(key), &bytes)?;
        lock.unlock()
            .with_context(|| format!("could not unlock {}", lock_path.display()))?;
        match lock.try_lock() {
            Ok(()) => {
                self.collect_garbage();
                if let Some(parent) = self.dir.parent() {
                    collect_abandoned_projects(parent, &self.dir, SystemTime::now());
                }
            }
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => {
                return Err(error)
                    .with_context(|| format!("could not lock {}", lock_path.display()));
            }
        }
        Ok(())
    }

    fn entry_path(&self, key: &str) -> PathBuf {
        let digest = hex(&Sha256::digest(key.as_bytes()));
        self.dir
            .join(ANSWERS)
            .join(format!("{}.json", &digest[..32]))
    }

    /// collect the garbage of the project, whose lock is held exclusively. best effort: what
    /// cannot be removed stays for the next collection
    fn collect_garbage(&self) {
        for leftover in children(&self.dir.join(TMP)) {
            remove(&leftover);
        }
        let mut answers: Vec<(SystemTime, PathBuf)> = children(&self.dir.join(ANSWERS))
            .into_iter()
            .map(|answer| (modified(&answer).unwrap_or(SystemTime::UNIX_EPOCH), answer))
            .collect();
        answers.sort_by_key(|answer| std::cmp::Reverse(answer.0));
        for (_, answer) in answers.into_iter().skip(KEPT_ANSWERS) {
            remove(&answer);
        }
    }
}

/// empty every project under `parent` but the one at `own` that has stored and given no answer
/// since `now` less [`ABANDONED_AFTER`], and that no process is writing into
fn collect_abandoned_projects(parent: &Path, own: &Path, now: SystemTime) {
    let abandoned = |lock: &Path| {
        modified(lock).is_some_and(|stamped| {
            now.duration_since(stamped)
                .is_ok_and(|since| since > ABANDONED_AFTER)
        })
    };
    for project in children(parent) {
        let lock_path = project.join(LOCK);
        if project == own || !abandoned(&lock_path) {
            continue;
        }
        let Some(_held) = lock_exclusively(&lock_path) else {
            continue;
        };
        if !abandoned(&lock_path) {
            continue;
        }
        for part in [ANSWERS, TMP] {
            remove(&project.join(part));
        }
    }
}

#[cfg(test)]
mod tests {
    use ruff_db::system::{OsSystem, SystemPathBuf};

    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        cache: PathBuf,
        project: PathBuf,
        system: OsSystem,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let cache = root.join("cache");
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("settings.py"), "DEBUG = True\n").unwrap();
        let system = OsSystem::new(SystemPathBuf::from_path_buf(root).unwrap());
        Fixture {
            _dir: dir,
            cache,
            project,
            system,
        }
    }

    impl Fixture {
        fn store(&self) -> AnswerStore {
            AnswerStore::new(&self.cache, &self.project)
        }

        /// what the computation of an answer looked up: the settings module, and a module that
        /// was not there
        fn lookups(&self) -> Vec<(PathBuf, String)> {
            [
                self.project.join("settings.py"),
                self.project.join("django"),
            ]
            .into_iter()
            .map(|path| {
                let found = lookups::found_in(&self.system, &path).unwrap();
                (path, found)
            })
            .collect()
        }
    }

    #[test]
    fn an_answer_is_given_while_what_it_read_holds() {
        let fixture = fixture();
        let store = fixture.store();
        store
            .store("key", fixture.lookups(), "the answer".to_owned())
            .unwrap();
        assert_eq!(
            store.answer("key", &fixture.system).as_deref(),
            Some("the answer")
        );
        let in_project: Vec<PathBuf> = children(&fixture.project);
        assert_eq!(in_project, [fixture.project.join("settings.py")]);
    }

    #[test]
    fn an_edited_file_makes_it_no_answer() {
        let fixture = fixture();
        let store = fixture.store();
        store
            .store("key", fixture.lookups(), "the answer".to_owned())
            .unwrap();
        fs::write(fixture.project.join("settings.py"), "DEBUG = False\n").unwrap();
        assert_eq!(store.answer("key", &fixture.system), None);
    }

    #[test]
    fn a_module_made_where_nothing_was_makes_it_no_answer() {
        let fixture = fixture();
        let store = fixture.store();
        store
            .store("key", fixture.lookups(), "the answer".to_owned())
            .unwrap();
        fs::create_dir(fixture.project.join("django")).unwrap();
        assert_eq!(store.answer("key", &fixture.system), None);
    }

    #[test]
    fn another_key_is_no_answer() {
        let fixture = fixture();
        let store = fixture.store();
        store
            .store("build a", fixture.lookups(), "the answer".to_owned())
            .unwrap();
        assert_eq!(store.answer("build b", &fixture.system), None);
    }

    #[test]
    fn a_damaged_answer_is_no_answer_and_is_replaced() {
        let fixture = fixture();
        let store = fixture.store();
        store
            .store("key", fixture.lookups(), "the answer".to_owned())
            .unwrap();
        let path = store.entry_path("key");
        let held = fs::read(&path).unwrap();
        fs::write(&path, &held[..held.len() / 2]).unwrap();
        assert_eq!(store.answer("key", &fixture.system), None);

        store
            .store("key", fixture.lookups(), "again".to_owned())
            .unwrap();
        assert_eq!(
            store.answer("key", &fixture.system).as_deref(),
            Some("again")
        );
    }

    /// processes storing at once each leave a whole answer: one reading meanwhile is given an
    /// answer whole, never one part written
    #[test]
    fn answers_stored_at_once_are_each_whole() {
        let fixture = fixture();
        let lookups = fixture.lookups();
        let first = fixture.store();
        first
            .store("key", lookups.clone(), "answer first".to_owned())
            .unwrap();
        std::thread::scope(|scope| {
            for writer in 0..6 {
                let store = fixture.store();
                let lookups = lookups.clone();
                scope.spawn(move || {
                    for round in 0..20 {
                        // answers of many lengths, so that one written over another in place
                        // would leave part of each
                        let answer =
                            format!("answer {writer} {round} {}", "x".repeat(writer * 4000));
                        store.store("key", lookups.clone(), answer).unwrap();
                    }
                });
            }
            for _ in 0..2 {
                let store = fixture.store();
                let system = &fixture.system;
                scope.spawn(move || {
                    for _ in 0..200 {
                        let answer = store.answer("key", system);
                        assert!(
                            answer
                                .as_deref()
                                .is_some_and(|answer| answer.starts_with("answer ")),
                            "{answer:?}"
                        );
                    }
                });
            }
        });
    }

    #[test]
    fn the_store_keeps_the_latest_answers() {
        let fixture = fixture();
        let store = fixture.store();
        for answer in 0..KEPT_ANSWERS + 4 {
            store
                .store(
                    &format!("key {answer}"),
                    fixture.lookups(),
                    answer.to_string(),
                )
                .unwrap();
            // modification times are coarse on some file systems
            let path = store.entry_path(&format!("key {answer}"));
            let stamped = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000 + answer as u64);
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(stamped)
                .unwrap();
        }
        store
            .store("last", fixture.lookups(), "last".to_owned())
            .unwrap();
        assert_eq!(children(&store.dir.join(ANSWERS)).len(), KEPT_ANSWERS);
        assert_eq!(store.answer("key 0", &fixture.system), None);
        assert_eq!(
            store.answer("last", &fixture.system).as_deref(),
            Some("last")
        );
    }

    #[test]
    fn an_abandoned_project_is_emptied() {
        let fixture = fixture();
        let other = fixture.cache.join("other-project");
        let store = AnswerStore::new(&fixture.cache, &other);
        store
            .store("key", fixture.lookups(), "the answer".to_owned())
            .unwrap();
        File::options()
            .write(true)
            .open(store.dir.join(LOCK))
            .unwrap()
            .set_modified(SystemTime::now() - ABANDONED_AFTER - Duration::from_secs(60))
            .unwrap();

        fixture
            .store()
            .store("key", fixture.lookups(), "the answer".to_owned())
            .unwrap();
        assert!(!store.dir.join(ANSWERS).exists());
        assert_eq!(store.answer("key", &fixture.system), None);
    }
}
