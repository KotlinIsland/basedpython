//! the tests pytest collects from each project, which `by/testItems` answers from by default, see
//! `requests::test_items`
//!
//! a collection is a `by collect-tests` of the `by` this server is, run on a thread of its own in
//! the project's root: it stages the project as `by run` does and has pytest collect it, so what is
//! collected is what pytest collects, its configuration, plugins and hooks included. it runs the
//! project's code, so none is ever run for a workspace the client does not trust
//!
//! a collection runs when the projects are set up, and again once a test file, a `conftest` or a
//! pytest configuration file changes on disk, a module or a directory is added or a module is
//! removed, and once any file of a project is saved. each waits
//! [`DEBOUNCE`] after the last thing that asked for it, so a burst of changes is one collection,
//! and one that is asked for while another runs cancels it and takes over what it was for. a test
//! file that changes alone is collected alone, the rest of what was collected standing
//!
//! a request never waits for one: it answers from the last collection, and says one is coming

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash as _, Hasher as _};
use std::io::Read as _;
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lsp_types::{LspNotificationMethod, MessageDirection, Notification, Uri};
use ruff_db::system::{SystemPath, SystemPathBuf};
use rustc_hash::FxHasher;
use serde::Deserialize;
use ty_project::watch::{ChangeEvent, CreatedKind};

use crate::session::client::Client;

/// how long a collection waits after the last change that asked for it
pub(crate) const DEBOUNCE: Duration = Duration::from_millis(300);

/// the names pytest gives the modules that configure the tests of their directory, `conftest.by`
/// being the one of a `.by` project
const CONFTESTS: [&str; 2] = ["conftest.py", "conftest.by"];

/// `by/testItemsChanged`: the answer to `by/testItems` changed, for the file `uri`, or for the
/// whole project when there is none
enum TestItemsChangedNotification {}

impl Notification for TestItemsChangedNotification {
    type Params = TestItemsChangedParams;
    const METHOD: LspNotificationMethod<'static> =
        LspNotificationMethod::Custom("by/testItemsChanged");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ServerToClient;
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TestItemsChangedParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    uri: Option<Uri>,
}

/// every project's collection, shared by the main loop, the threads collections run on and the
/// requests answered from them
#[derive(Debug, Default)]
pub(crate) struct TestCollections {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// whether a client has asked for the tests, which nothing is sent about until it has
    asked: bool,
    /// whether a request has asked for pytest's collection, which keeps it collected whatever
    /// the client's setting
    pytest_asked: bool,
    /// each project's, by the root the session registers it under
    projects: BTreeMap<SystemPathBuf, ProjectCollection>,
    /// when to look at whether the answer read from the text changed
    static_check: Option<Instant>,
    /// that answer, the tests of each file by its uri, as last looked at
    static_answer: Option<BTreeMap<String, serde_json::Value>>,
    /// whether a look at it has read the tests of every file, pytest's included
    read_every_file: bool,
}

#[derive(Debug, Default)]
struct ProjectCollection {
    /// what the last collection found, `None` before the first has finished
    result: Option<Arc<Collected>>,
    running: Option<Running>,
    /// the collection asked for and not started yet
    due: Option<Due>,
    /// whether a request has answered that a collection is coming, which the client is told
    /// about once it has come, whatever it found
    seen_collecting: bool,
    /// the last collection started, which a collection that finishes after a later one started
    /// is not
    generation: u64,
}

#[derive(Debug)]
struct Due {
    at: Instant,
    scope: Scope,
}

#[derive(Debug)]
struct Running {
    generation: u64,
    scope: Scope,
    /// the standard input of the `by collect-tests` running it, which closing cancels
    stdin: Option<ChildStdin>,
}

/// what a collection collects
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Scope {
    /// every test of the project
    Project,
    /// the tests of these files, which the last collection collected from
    Files(BTreeSet<SystemPathBuf>),
}

impl Scope {
    fn merge(self, other: Scope) -> Scope {
        match (self, other) {
            (Scope::Files(mut files), Scope::Files(other)) => {
                files.extend(other);
                Scope::Files(files)
            }
            _ => Scope::Project,
        }
    }
}

/// what a collection found
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Collected {
    /// pytest could not be run, for this reason
    Unavailable(String),
    Found(Found),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Found {
    /// what pytest collected from each file, or failed to
    pub(crate) files: BTreeMap<SystemPathBuf, CollectedFile>,
    /// the errors that are of no file
    pub(crate) errors: Vec<CollectionError>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CollectedFile {
    /// a hash of the file's text when it was collected, see [`text_hash`]
    pub(crate) text_hash: Option<u64>,
    /// where pytest's order of the items puts the file's first, among the files
    pub(crate) order: usize,
    pub(crate) nodes: Vec<Node>,
}

/// a test, a collector tests are collected under, a case of a parametrized test, or an error
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Node {
    pub(crate) kind: NodeKind,
    pub(crate) name: String,
    /// the `::`-separated names after the file in its node id, `None` for an error
    pub(crate) id: Option<String>,
    /// the 0-based line pytest has it at, or an error was raised at
    pub(crate) line: Option<u32>,
    pub(crate) unittest: bool,
    /// what the error was
    pub(crate) message: Option<String>,
    pub(crate) children: Vec<Node>,
}

impl Node {
    fn new(kind: NodeKind, name: String, id: String, line: Option<u32>) -> Self {
        Self {
            kind,
            name,
            id: Some(id),
            line,
            unittest: false,
            message: None,
            children: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NodeKind {
    Class,
    Function,
    Case,
    Error,
}

/// an error that is no file's: of a directory, or of the whole run
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CollectionError {
    pub(crate) message: String,
    pub(crate) name: Option<String>,
    pub(crate) path: Option<SystemPathBuf>,
}

/// what a request answers from: the last collection of a project, and whether another is coming
pub(crate) struct ProjectView {
    pub(crate) result: Option<Arc<Collected>>,
    pub(crate) collecting: bool,
}

/// a collection that is due, which is running from the moment it is taken out of what is due
pub(crate) struct Starting {
    /// the root the session registers the project under
    pub(crate) key: SystemPathBuf,
    generation: u64,
    scope: Scope,
}

/// how a collection is run: by whom, where and on what
pub(crate) struct Launch {
    /// the `by` this server is
    pub(crate) by: PathBuf,
    /// the project's root, which the collection runs in
    pub(crate) root: SystemPathBuf,
    /// the environment the editor chose for the project, which `by` cannot find for itself
    pub(crate) python: Option<SystemPathBuf>,
}

impl TestCollections {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// a client asked for the tests, and for pytest's collection when `pytest`: from now on it is
    /// told when they change. the first time, the answer read from the text is looked at soon,
    /// to know when it changes
    pub(crate) fn asked(&self, pytest: bool, now: Instant) {
        let mut state = self.state();
        if !state.asked {
            state.asked = true;
            state.static_check = Some(now);
        }
        state.pytest_asked |= pytest;
    }

    /// whether a request has asked for pytest's collection
    pub(crate) fn pytest_asked(&self) -> bool {
        self.state().pytest_asked
    }

    /// the last collection of the project registered under `key`, and whether another is coming.
    /// a request that answers so is noted, and the client told once it has come
    pub(crate) fn view(&self, key: &SystemPath) -> ProjectView {
        let mut state = self.state();
        let Some(project) = state.projects.get_mut(key) else {
            return ProjectView {
                result: None,
                collecting: false,
            };
        };
        let collecting = project.running.is_some() || project.due.is_some();
        project.seen_collecting |= collecting;
        ProjectView {
            result: project.result.clone(),
            collecting,
        }
    }

    /// the last collection of the project registered under `key`, `None` before the first has
    /// finished
    pub(crate) fn peek(&self, key: &SystemPath) -> Option<Arc<Collected>> {
        self.state()
            .projects
            .get(key)
            .and_then(|project| project.result.clone())
    }

    /// asks for a collection of `scope` of the project registered under `key` at `at`, along with
    /// any already asked for. a change asks [`DEBOUNCE`] after it happened
    pub(crate) fn schedule(&self, key: &SystemPath, scope: Scope, at: Instant) {
        let mut state = self.state();
        let project = state.projects.entry(key.to_path_buf()).or_default();
        let scope = match project.due.take() {
            Some(due) => due.scope.merge(scope),
            None => scope,
        };
        project.due = Some(Due { at, scope });
    }

    /// asks for a collection of the project registered under `key` at once, when it has none and
    /// none is coming
    pub(crate) fn ensure(&self, key: &SystemPath, now: Instant) {
        let mut state = self.state();
        let project = state.projects.entry(key.to_path_buf()).or_default();
        if project.result.is_none() && project.running.is_none() && project.due.is_none() {
            project.due = Some(Due {
                at: now,
                scope: Scope::Project,
            });
        }
    }

    /// what a change of the file at `path`, which the project registered under `key` holds, asks
    /// to be collected: that file alone when it is a test file the last collection collected from,
    /// otherwise the whole project
    pub(crate) fn scope_of_change(&self, key: &SystemPath, path: &SystemPath) -> Scope {
        let state = self.state();
        let collected = state
            .projects
            .get(key)
            .and_then(|project| project.result.as_deref())
            .is_some_and(|result| {
                matches!(result, Collected::Found(found) if found.files.contains_key(path))
            });
        if collected && !is_conftest(path) {
            Scope::Files(BTreeSet::from([path.to_path_buf()]))
        } else {
            Scope::Project
        }
    }

    /// what a change on disk asks to be collected of the project registered under `key`, whose
    /// root is `root`: `None` for a change that cannot change what pytest collects
    pub(crate) fn scope_of_disk_change(
        &self,
        key: &SystemPath,
        root: &SystemPath,
        change: &ChangeEvent,
    ) -> Option<Scope> {
        match change {
            ChangeEvent::Rescan => Some(Scope::Project),
            // a module, or a directory, that may hold tests, or a configuration
            ChangeEvent::Created { path, kind } => (path.starts_with(root)
                && (matches!(kind, CreatedKind::Directory)
                    || is_python_source(path)
                    || is_pytest_configuration(path)))
            .then_some(Scope::Project),
            // a module that may have held tests, a configuration, or what held a file collected from
            ChangeEvent::Deleted { path, .. } => (path.starts_with(root)
                && (is_python_source(path)
                    || is_pytest_configuration(path)
                    || self.holds_collected_file(key, path)))
            .then_some(Scope::Project),
            ChangeEvent::Changed { path, .. } => {
                if !path.starts_with(root) {
                    return None;
                }
                if is_conftest(path) || is_pytest_configuration(path) {
                    return Some(Scope::Project);
                }
                match self.scope_of_change(key, path) {
                    files @ Scope::Files(_) => Some(files),
                    Scope::Project => None,
                }
            }
            ChangeEvent::Opened(_)
            | ChangeEvent::CreatedVirtual(_)
            | ChangeEvent::ChangedVirtual(_)
            | ChangeEvent::DeletedVirtual(_) => None,
        }
    }

    /// whether the last collection of the project registered under `key` collected from `path`, or
    /// from a file below it
    fn holds_collected_file(&self, key: &SystemPath, path: &SystemPath) -> bool {
        let state = self.state();
        state
            .projects
            .get(key)
            .and_then(|project| project.result.as_deref())
            .is_some_and(|result| {
                matches!(result, Collected::Found(found)
                    if found.files.keys().any(|file| file.starts_with(path)))
            })
    }

    /// forgets the projects not among `keys`, cancelling their collections
    pub(crate) fn retain_projects(&self, keys: &BTreeSet<SystemPathBuf>) {
        self.state().projects.retain(|key, _| keys.contains(key));
    }

    /// when the main loop next has a collection to start, or the answer read from the text to
    /// look at
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        let state = self.state();
        state
            .projects
            .values()
            .filter_map(|project| project.due.as_ref().map(|due| due.at))
            .chain(state.static_check)
            .min()
    }

    /// the session changed: the answer read from the text is looked at again [`DEBOUNCE`] after
    /// the last change, once a client has asked for the tests
    pub(crate) fn revision_changed(&self, now: Instant) {
        let mut state = self.state();
        if state.asked {
            state.static_check = Some(now + DEBOUNCE);
        }
    }

    /// whether a look at the answer read from the text has read the tests of every file
    pub(crate) fn has_read_every_file(&self) -> bool {
        self.state().read_every_file
    }

    /// a look at the answer read from the text read the tests of every file
    pub(crate) fn read_every_file(&self) {
        self.state().read_every_file = true;
    }

    /// whether the answer read from the text is due to be looked at, which this takes
    pub(crate) fn take_static_check(&self, now: Instant) -> bool {
        let mut state = self.state();
        match state.static_check {
            Some(at) if at <= now => {
                state.static_check = None;
                true
            }
            _ => false,
        }
    }

    /// keeps `answer`, the answer read from the text, and tells the client when it differs from
    /// the one kept before: of the file whose tests alone changed, or of the project
    pub(crate) fn replace_static_answer(
        &self,
        answer: BTreeMap<String, serde_json::Value>,
        client: &Client,
    ) {
        let mut state = self.state();
        let Some(previous) = state.static_answer.replace(answer) else {
            return;
        };
        let Some(current) = &state.static_answer else {
            return;
        };
        let changed: BTreeSet<&String> = previous
            .iter()
            .filter(|(uri, items)| current.get(*uri) != Some(items))
            .map(|(uri, _)| uri)
            .chain(current.keys().filter(|uri| !previous.contains_key(*uri)))
            .collect();
        let uri = match changed.len() {
            0 => return,
            1 => changed.first().and_then(|uri| uri.parse::<Uri>().ok()),
            _ => None,
        };
        let asked = state.asked;
        drop(state);
        if asked {
            client
                .send_notification::<TestItemsChangedNotification>(TestItemsChangedParams { uri });
        }
    }

    /// keeps the answer read from the text a whole-project request answered with, which is what
    /// the client knows of it
    pub(crate) fn answered_static(&self, answer: BTreeMap<String, serde_json::Value>) {
        self.state().static_answer = Some(answer);
    }

    /// the projects whose collection is due at `now`, each with what it collects, taken out of
    /// what is due
    ///
    /// each is running from now on, as a request sees it, and cancels the one that was running,
    /// whose scope it takes on
    pub(crate) fn take_due(&self, now: Instant) -> Vec<Starting> {
        let mut state = self.state();
        let mut taken = Vec::new();
        for (key, project) in &mut state.projects {
            if project.due.as_ref().is_none_or(|due| due.at > now) {
                continue;
            }
            let Some(Due { mut scope, .. }) = project.due.take() else {
                continue;
            };
            // dropping its standard input cancels it
            if let Some(running) = project.running.take() {
                scope = scope.merge(running.scope);
            }
            // a file is collected alone only into a collection of the project
            if !matches!(project.result.as_deref(), Some(Collected::Found(_))) {
                scope = Scope::Project;
            }
            project.generation += 1;
            project.running = Some(Running {
                generation: project.generation,
                scope: scope.clone(),
                stdin: None,
            });
            taken.push(Starting {
                key: key.clone(),
                generation: project.generation,
                scope,
            });
        }
        taken
    }

    /// cancels every collection running, and forgets those due
    pub(crate) fn cancel_all(&self) {
        let mut state = self.state();
        for project in state.projects.values_mut() {
            project.due = None;
            project.running = None;
        }
    }

    /// records that the project registered under `key` cannot be collected, for `reason`, and
    /// tells the client when that is news
    pub(crate) fn set_unavailable(&self, key: &SystemPath, reason: String, client: &Client) {
        let mut state = self.state();
        let asked = state.asked;
        let project = state.projects.entry(key.to_path_buf()).or_default();
        project.running = None;
        let result = Arc::new(Collected::Unavailable(reason));
        let changed = project.result.as_deref() != Some(&*result) || project.seen_collecting;
        project.result = Some(result);
        project.seen_collecting = false;
        drop(state);
        if asked && changed {
            client.send_notification::<TestItemsChangedNotification>(TestItemsChangedParams {
                uri: None,
            });
        }
    }

    /// runs `starting` as `launch` says, on a thread of its own
    pub(crate) fn start(self: &Arc<Self>, starting: Starting, launch: Launch, client: &Client) {
        let collections = self.clone();
        let client = client.clone();
        let Starting {
            key,
            generation,
            scope,
        } = starting;
        let spawned = std::thread::Builder::new()
            .name("by:collect".to_owned())
            .spawn({
                let key = key.clone();
                move || {
                    let collected = collections.collect(&key, generation, &scope, &launch);
                    collections.finish(&key, generation, &scope, collected, &client);
                }
            });
        if let Err(error) = spawned {
            tracing::error!("Failed to start a test collection: {error}");
            let mut state = self.state();
            if let Some(project) = state.projects.get_mut(&key)
                && project
                    .running
                    .as_ref()
                    .is_some_and(|running| running.generation == generation)
            {
                project.running = None;
            }
        }
    }

    /// runs the collection `generation` of `scope` of the project registered under `key`, and
    /// reads what it found
    fn collect(
        &self,
        key: &SystemPath,
        generation: u64,
        scope: &Scope,
        launch: &Launch,
    ) -> Collected {
        let out = match tempfile::Builder::new()
            .prefix("by-collect-")
            .suffix(".json")
            .tempfile()
        {
            Ok(out) => out.into_temp_path(),
            Err(error) => {
                return Collected::Unavailable(format!(
                    "could not make a file for the collection to write: {error}"
                ));
            }
        };
        // the collection writes it whole, or not at all
        if let Err(error) = std::fs::remove_file(&out) {
            tracing::debug!("Could not clear the collection's file: {error}");
        }
        let mut command = Command::new(&launch.by);
        command
            .arg("collect-tests")
            .arg("--out")
            .arg(&*out)
            .arg("--until-stdin-closes");
        if let Some(python) = &launch.python {
            command.arg("--python").arg(python.as_std_path());
        }
        if let Scope::Files(files) = scope {
            command.args(files.iter().map(|file| file.as_std_path()));
        }
        command
            .current_dir(launch.root.as_std_path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let started = Instant::now();
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                return Collected::Unavailable(format!(
                    "`{}` could not be run to collect the tests: {error}",
                    launch.by.display()
                ));
            }
        };
        {
            let mut state = self.state();
            let current = state
                .projects
                .get_mut(key)
                .and_then(|project| project.running.as_mut())
                .filter(|running| running.generation == generation);
            match current {
                Some(running) => running.stdin = child.stdin.take(),
                // a later collection started already, and this one's input is closed at once
                None => drop(child.stdin.take()),
            }
        }
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take()
            && let Err(error) = pipe.read_to_string(&mut stderr)
        {
            tracing::debug!("Could not read what the test collection wrote: {error}");
        }
        let status = child.wait();
        tracing::debug!(
            "Collected the tests of `{}` in {:?}: {status:?}\n{}",
            launch.root,
            started.elapsed(),
            stderr.trim_end()
        );
        let text = match std::fs::read_to_string(&out) {
            Ok(text) => text,
            Err(error) => {
                let status = status.map_or_else(|error| error.to_string(), |s| s.to_string());
                return Collected::Unavailable(format!(
                    "`by collect-tests` ended with {status} without saying what it collected \
                     ({error})"
                ));
            }
        };
        match serde_json::from_str::<Written>(&text) {
            Ok(written) => written.into_collected(),
            Err(error) => Collected::Unavailable(format!(
                "what `by collect-tests` wrote could not be read: {error}"
            )),
        }
    }

    /// keeps what the collection `generation` of `scope` found, unless a later one started, and
    /// tells the client when the answer changed
    fn finish(
        &self,
        key: &SystemPath,
        generation: u64,
        scope: &Scope,
        collected: Collected,
        client: &Client,
    ) {
        let mut state = self.state();
        let asked = state.asked;
        let Some(project) = state.projects.get_mut(key) else {
            return;
        };
        if project
            .running
            .as_ref()
            .is_none_or(|running| running.generation != generation)
        {
            return;
        }
        project.running = None;
        let previous = project.result.take();
        let (result, uri) = merge(previous.as_deref(), scope, collected);
        let changed = previous.as_deref() != Some(&result);
        project.result = Some(Arc::new(result));
        let seen_collecting = std::mem::take(&mut project.seen_collecting);
        drop(state);
        if asked && (changed || seen_collecting) {
            let uri = if changed { uri } else { None };
            client
                .send_notification::<TestItemsChangedNotification>(TestItemsChangedParams { uri });
        }
    }
}

/// `collected`, of `scope`, taken into `previous`: the files collected alone replace what was
/// collected from them before, beside the rest. with the uri of the one file whose tests changed,
/// when a file collected alone was all that changed
fn merge(
    previous: Option<&Collected>,
    scope: &Scope,
    collected: Collected,
) -> (Collected, Option<Uri>) {
    match (scope, previous, collected) {
        (Scope::Files(files), Some(Collected::Found(previous)), Collected::Found(mut found)) => {
            // a file collected alone keeps its place among the others, and a new one goes last
            let mut next = previous.files.values().map(|file| file.order + 1).max();
            for (path, file) in &mut found.files {
                file.order = match previous.files.get(path) {
                    Some(before) => before.order,
                    None => {
                        let order = next.unwrap_or_default();
                        next = Some(order + 1);
                        order
                    }
                };
            }
            let changed: Vec<&SystemPathBuf> = files
                .iter()
                .filter(|path| previous.files.get(*path) != found.files.get(*path))
                .collect();
            let mut errors = previous.errors.clone();
            for error in found.errors {
                if !errors.contains(&error) {
                    errors.push(error);
                }
            }
            let uri = match changed.as_slice() {
                [path] if errors.len() == previous.errors.len() => {
                    Uri::from_file_path(path.as_std_path()).ok()
                }
                _ => None,
            };
            let mut merged: BTreeMap<SystemPathBuf, CollectedFile> = previous
                .files
                .iter()
                .filter(|(path, _)| !files.contains(*path))
                .map(|(path, file)| (path.clone(), file.clone()))
                .collect();
            merged.extend(found.files);
            (
                Collected::Found(Found {
                    files: merged,
                    errors,
                }),
                uri,
            )
        }
        (_, _, collected) => (collected, None),
    }
}

/// whether `path` names a `conftest`
fn is_conftest(path: &SystemPath) -> bool {
    path.file_name()
        .is_some_and(|name| CONFTESTS.contains(&name))
}

/// whether `path` names a file pytest may read its configuration from
fn is_pytest_configuration(path: &SystemPath) -> bool {
    path.file_name()
        .is_some_and(|name| ty_python_semantic::PYTEST_CONFIG_FILE_NAMES.contains(&name))
}

/// whether `path` names a python or basedpython module, which may hold tests
fn is_python_source(path: &SystemPath) -> bool {
    matches!(path.extension(), Some("py" | "by"))
}

/// a hash of `text`, which tells a file's text apart from the text it was collected from
pub(crate) fn text_hash(text: &str) -> u64 {
    let mut hasher = FxHasher::default();
    text.hash(&mut hasher);
    hasher.finish()
}

/// what `by collect-tests` writes
#[derive(Debug, Deserialize)]
struct Written {
    #[serde(default)]
    unavailable: Option<String>,
    #[serde(default)]
    items: Vec<Row>,
    #[serde(default)]
    errors: Vec<ErrorRow>,
}

/// an item pytest collected
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    path: String,
    id: String,
    name: String,
    #[serde(default)]
    parents: Vec<Parent>,
    #[serde(default)]
    line: Option<u32>,
    #[serde(default)]
    unittest: bool,
    /// the name of the function a parametrized test's case is of
    #[serde(default)]
    function: Option<String>,
    #[serde(default)]
    function_id: Option<String>,
}

/// a collector an item is collected under
#[derive(Debug, Deserialize)]
struct Parent {
    id: String,
    name: String,
    #[serde(default)]
    line: Option<u32>,
}

/// a collector that failed, or what stopped pytest
#[derive(Debug, Deserialize)]
struct ErrorRow {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    name: Option<String>,
    message: String,
    #[serde(default)]
    line: Option<u32>,
}

impl Written {
    fn into_collected(self) -> Collected {
        if let Some(reason) = self.unavailable {
            return Collected::Unavailable(reason);
        }
        let mut files: BTreeMap<SystemPathBuf, CollectedFile> = BTreeMap::new();
        for row in self.items {
            let path = SystemPathBuf::from(row.path);
            let order = files.len();
            let file = files.entry(path).or_insert_with(|| CollectedFile {
                text_hash: None,
                order,
                nodes: Vec::new(),
            });
            let mut siblings = &mut file.nodes;
            for parent in row.parents {
                let index = match position(siblings, NodeKind::Class, &parent.id) {
                    Some(index) => index,
                    None => {
                        siblings.push(Node::new(
                            NodeKind::Class,
                            parent.name,
                            parent.id,
                            parent.line,
                        ));
                        siblings.len() - 1
                    }
                };
                siblings = &mut siblings[index].children;
            }
            let mut test = Node::new(NodeKind::Function, row.name, row.id, row.line);
            test.unittest = row.unittest;
            match (row.function, row.function_id) {
                (Some(function), Some(function_id)) => {
                    let index = match position(siblings, NodeKind::Function, &function_id) {
                        Some(index) => index,
                        None => {
                            let mut node =
                                Node::new(NodeKind::Function, function, function_id, row.line);
                            node.unittest = row.unittest;
                            siblings.push(node);
                            siblings.len() - 1
                        }
                    };
                    test.kind = NodeKind::Case;
                    test.unittest = false;
                    siblings[index].children.push(test);
                }
                _ => siblings.push(test),
            }
        }
        let mut errors = Vec::new();
        for error in self.errors {
            let path = error.path.map(SystemPathBuf::from);
            match path {
                Some(path) if path.as_std_path().is_file() => {
                    let order = files.len();
                    let file = files.entry(path).or_insert_with(|| CollectedFile {
                        text_hash: None,
                        order,
                        nodes: Vec::new(),
                    });
                    file.nodes.push(Node {
                        kind: NodeKind::Error,
                        name: error.name.unwrap_or_default(),
                        id: None,
                        line: error.line,
                        unittest: false,
                        message: Some(error.message),
                        children: Vec::new(),
                    });
                }
                path => errors.push(CollectionError {
                    message: error.message,
                    name: error.name,
                    path,
                }),
            }
        }
        for (path, file) in &mut files {
            file.text_hash = std::fs::read_to_string(path.as_std_path())
                .ok()
                .map(|text| text_hash(&text));
        }
        Collected::Found(Found { files, errors })
    }
}

/// where among `siblings` the node of `kind` identified as `id` is, looking from the last, which is
/// where pytest's order puts the one an item belongs to
fn position(siblings: &[Node], kind: NodeKind, id: &str) -> Option<usize> {
    siblings
        .iter()
        .rposition(|node| node.kind == kind && node.id.as_deref() == Some(id))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use ruff_db::system::{SystemPath, SystemPathBuf};
    use ty_project::watch::{ChangeEvent, ChangedKind, CreatedKind, DeletedKind};

    use super::{Scope, TestCollections, Written};

    /// collections whose last collection of the project at `/p` collected `/p/tests/test_a.py` and
    /// `/p/tests/data.yaml`
    fn collected() -> TestCollections {
        let written: Written = serde_json::from_value(serde_json::json!({
            "items": [
                {"path": "/p/tests/test_a.py", "id": "test_a", "name": "test_a"},
                {"path": "/p/tests/data.yaml", "id": "alpha", "name": "alpha"},
            ],
        }))
        .unwrap_or_else(|error| panic!("what `by collect-tests` writes: {error}"));
        let collections = TestCollections::default();
        collections
            .state()
            .projects
            .entry(SystemPathBuf::from("/p"))
            .or_default()
            .result = Some(Arc::new(written.into_collected()));
        collections
    }

    /// what each change on disk has collected: a test file collected from alone, and the whole
    /// project for what may change which tests there are, and nothing for the rest
    #[test]
    fn a_change_on_disk_collects_what_it_may_change() {
        let collections = collected();
        let root = SystemPath::new("/p");
        let scope = |change: ChangeEvent| collections.scope_of_disk_change(root, root, &change);
        let path = |file: &str| SystemPathBuf::from(file);
        let alone = |file: &str| Some(Scope::Files(BTreeSet::from([path(file)])));

        let changed = |file: &str| ChangeEvent::Changed {
            path: path(file),
            kind: ChangedKind::FileContent,
        };
        assert_eq!(
            scope(changed("/p/tests/test_a.py")),
            alone("/p/tests/test_a.py")
        );
        assert_eq!(
            scope(changed("/p/tests/data.yaml")),
            alone("/p/tests/data.yaml")
        );
        assert_eq!(scope(changed("/p/tests/conftest.py")), Some(Scope::Project));
        assert_eq!(scope(changed("/p/pyproject.toml")), Some(Scope::Project));
        assert_eq!(scope(changed("/p/src/helpers.py")), None);
        assert_eq!(scope(changed("/elsewhere/conftest.py")), None);

        let created = |file: &str, kind| ChangeEvent::Created {
            path: path(file),
            kind,
        };
        assert_eq!(
            scope(created("/p/tests/test_b.by", CreatedKind::File)),
            Some(Scope::Project)
        );
        assert_eq!(
            scope(created("/p/tests/sub", CreatedKind::Directory)),
            Some(Scope::Project)
        );
        assert_eq!(
            scope(created("/p/tests/test_a.py___jb_tmp___", CreatedKind::File)),
            None
        );

        let deleted = |file: &str| ChangeEvent::Deleted {
            path: path(file),
            kind: DeletedKind::Any,
        };
        assert_eq!(scope(deleted("/p/tests/helpers.py")), Some(Scope::Project));
        assert_eq!(scope(deleted("/p/tests")), Some(Scope::Project));
        assert_eq!(scope(deleted("/p/tests/data.yaml")), Some(Scope::Project));
        assert_eq!(scope(deleted("/p/tests/test_a.py~")), None);
        assert_eq!(scope(deleted("/p/docs")), None);

        assert_eq!(scope(ChangeEvent::Rescan), Some(Scope::Project));
    }
}
