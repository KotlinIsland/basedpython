//! the tests pytest collects from each project, which `by/testItems` answers from by default, see
//! `requests::test_items`
//!
//! a collection is a `by collect-tests` of the `by` this server is, run on a thread of its own in
//! the project's root: it stages the project as `by run` does, but for what `by check` reports, and
//! has pytest collect it, so what is collected is what pytest collects, its configuration, plugins
//! and hooks included. it runs the project's code, so none is ever run for a workspace the client
//! does not trust. what it writes is kept, the start and the end of it, for each project, for
//! `by/testCollectionOutput`
//!
//! a collection runs when the projects are set up, and again once a module of the project, a
//! pytest configuration file or a file collected from changes on disk to hold other text than
//! before, a directory holding a module of the project is added or one holding a file collected
//! from is removed, and once any file of a project is saved. each collects the whole project, and
//! waits [`DEBOUNCE`] after the last thing that asked for it, so a burst of changes is one
//! collection. one that is asked for while another runs ends it, with every process it started
//!
//! a `conftest` may write a module each time it is imported, as a step generating code does, or
//! make and remove a directory: a change on disk is looked at for what it changed, so that a
//! collection that writes the same thing again does not ask for the next one
//!
//! a request never waits for one: it answers from the last collection, and says one is coming.
//! the client is told once any collection has ended, through the main loop, after the answer that
//! said one was coming, and as a project's `collecting` turns true, which it does once a
//! collection of it is coming while the session collects, and not again until none is. one a
//! request asks for is told of by its answer, but for a project the answer is not of
//!
//! `by/collectTests` asks for one at once, which ends the one running, and is answered once it,
//! or a later one, has finished, after the news it ended. while a request waits for a collection,
//! it runs though the tests are read from the text, where nothing else is collected, and the
//! tests being taken to the text leave it running. a request the client cancels waits for nothing

mod output;
mod process_tree;

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash as _, Hasher as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lsp_server::{ErrorCode, RequestId, Response};
use lsp_types::{LspNotificationMethod, MessageDirection, Notification, Uri};
use ruff_db::system::{SystemPath, SystemPathBuf};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use serde::Deserialize;
use ty_project::watch::{ChangeEvent, CreatedKind};

use self::output::Capture;
pub(crate) use self::output::Output;
use self::process_tree::ProcessTree;
use crate::server::{Action, Event, MainLoopSender};
use crate::session::TestCollection;
use crate::session::client::Client;

/// how long a collection waits after the last change that asked for it
pub(crate) const DEBOUNCE: Duration = Duration::from_millis(300);

/// `by/testItemsChanged`: the answer to `by/testItems` may have changed, its `collecting` among it,
/// for the file `uri`, or for the whole project when there is none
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

/// sends `by/testItemsChanged`, for the file `uri` or for the whole project, which the main loop
/// does in the order it was asked to, after the answers queued before it
pub(crate) fn send_test_items_changed(client: &Client, uri: Option<Uri>) {
    client.send_notification::<TestItemsChangedNotification>(TestItemsChangedParams { uri });
}

/// asks the main loop to send `by/testItemsChanged`
fn queue_test_items_changed(sender: &MainLoopSender, uri: Option<Uri>) {
    // the main loop is gone only once the server is, and the client with it
    if sender
        .send(Event::Action(Action::TestItemsChanged(uri)))
        .is_err()
    {
        tracing::debug!("Not telling the client the tests changed: the main loop is closed");
    }
}

/// every project's collection, shared by the main loop, the threads collections run on and the
/// requests answered from them
#[derive(Debug, Default)]
pub(crate) struct TestCollections {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// whether a client has been answered about the tests, which nothing is sent about until it has
    answered: bool,
    /// where the latest request asked for the tests to be taken from, `None` when it did not say,
    /// which leaves it to the client's setting
    requested: Option<TestCollection>,
    /// where the latest request took the tests from, `None` before the first, when they are from
    /// where the setting says
    taken: Option<TestCollection>,
    /// each project's, by the root the session registers it under
    projects: BTreeMap<SystemPathBuf, ProjectCollection>,
    /// the last generation given to a collection asked for, of any project: a project added
    /// again never takes a number a collection of the one before it had
    generation: u64,
    /// when to look at whether an edit changed the answer
    edit_check: Option<Instant>,
    /// the answer for every file of every project as the client last knew it, which an edit is
    /// looked at against, with the revision of the session it was put together at
    known: Option<(u64, Known)>,
    /// the answer for each file a request for it alone was answered with, by its uri, as the
    /// client last knew it, which an edit of it is looked at against
    known_alone: BTreeMap<String, KnownAlone>,
    /// each `by/collectTests` waiting for the collections it asked for
    waiting: Vec<Waiting>,
}

/// a `by/collectTests` waiting for the collections it asked for
#[derive(Debug)]
struct Waiting {
    id: RequestId,
    /// the projects it asked about, by the roots the session registers them under
    keys: Vec<SystemPathBuf>,
    /// each of them whose collection it still waits for, with the generation of the one it asked
    /// for, which a later one stands in for
    pending: BTreeMap<SystemPathBuf, u64>,
    sender: MainLoopSender,
}

impl Waiting {
    /// asks the main loop to answer the request from the collections that have finished
    fn answer(self) {
        let Waiting {
            id, keys, sender, ..
        } = self;
        // the main loop is gone only once the server is, and the client with it
        if sender
            .send(Event::Action(Action::AnswerCollectTests { id, keys }))
            .is_err()
        {
            tracing::debug!("Not answering a request for a collection: the main loop is closed");
        }
    }

    /// answers that the server's ending ended the collection it waited for
    fn end(self) {
        let response = Response::new_err(
            self.id,
            ErrorCode::ServerCancelled as i32,
            "the server is shutting down, which ended the collection".to_owned(),
        );
        if self
            .sender
            .send(Event::Action(Action::SendResponse(response)))
            .is_err()
        {
            tracing::debug!("Not answering a request for a collection: the main loop is closed");
        }
    }
}

/// takes each request of `waiting` that waits for no more than the collection `generation` of the
/// project registered under `key`, or an earlier one, out of it
fn settle(waiting: &mut Vec<Waiting>, key: &SystemPath, generation: u64) -> Vec<Waiting> {
    stop_waiting(waiting, |pending, asked| {
        pending == key && asked <= generation
    })
}

/// has each request of `waiting` stop waiting for each project, by its key, and the generation of
/// the collection of it the request asked for, that `done` says it is done with, and takes those
/// that wait for nothing more out of it
fn stop_waiting(
    waiting: &mut Vec<Waiting>,
    mut done: impl FnMut(&SystemPath, u64) -> bool,
) -> Vec<Waiting> {
    for waiter in waiting.iter_mut() {
        waiter
            .pending
            .retain(|pending, asked| !done(pending, *asked));
    }
    waiting
        .extract_if(.., |waiter| waiter.pending.is_empty())
        .collect()
}

/// whether a request of `waiting` waits for the collection `generation` of the project registered
/// under `key`: it asked for it, or for an earlier one it took the place of
fn is_requested(waiting: &[Waiting], key: &SystemPath, generation: u64) -> bool {
    waiting.iter().any(|waiter| {
        waiter
            .pending
            .get(key)
            .is_some_and(|asked| *asked <= generation)
    })
}

/// a file a request for it alone was answered with
#[derive(Debug)]
struct KnownAlone {
    /// the revision of the session the answer was put together at
    revision: u64,
    /// where the request asked for the tests to be taken from
    asked: Option<TestCollection>,
    file: KnownFile,
}

/// the files of a whole-project answer, by their uris
pub(crate) type Known = BTreeMap<String, KnownFile>;

/// a file of a whole-project answer
#[derive(Debug, PartialEq)]
pub(crate) struct KnownFile {
    /// the generation of the collection its tests are pytest's from, `None` for tests read from
    /// the text
    pub(crate) collection: Option<u64>,
    /// the file as the answer has it
    pub(crate) file: serde_json::Value,
    /// a hash of the file's text, see [`text_hash`]
    pub(crate) text: u64,
}

impl KnownFile {
    /// whether an edit changed the file from `before` to `after`, either absent from the answer.
    /// from the one collection, that is whether the answer differs. a collection that finished
    /// between the two changed the answer too, which the client is told of as it finishes, so
    /// across collections it is whether the text differs, which its finishing tells nothing of.
    /// only a collection starts or stops collecting a file, and only the text takes a file out of
    /// the tests read from it or puts it in
    fn edited(before: Option<&KnownFile>, after: Option<&KnownFile>) -> bool {
        match (before, after) {
            (Some(before), Some(after)) if before.collection == after.collection => {
                before.file != after.file
            }
            (Some(before), Some(after)) => before.text != after.text,
            (Some(only), None) | (None, Some(only)) => only.collection.is_none(),
            (None, None) => false,
        }
    }
}

#[derive(Debug, Default)]
struct ProjectCollection {
    /// what the last collection found, `None` before the first has finished
    result: Option<Arc<Collected>>,
    /// how the last collection ran and what it wrote, `None` before the first has finished
    run: Option<Arc<CollectionRun>>,
    /// every file it collected from, and every directory above one
    collected_paths: FxHashSet<SystemPathBuf>,
    running: Option<Running>,
    /// the collection asked for and not started yet
    due: Option<Due>,
    /// the latest generation a request answered was coming, which the client is told about once
    /// it, or a later one, has finished
    owed: Option<u64>,
    /// the generation of the last collection that finished
    settled: u64,
    /// whether the project is collecting as an answer has it: a collection of it is coming while
    /// the session takes the tests from pytest's collection
    collecting: bool,
    /// a hash of the text of each file a change on disk was last looked at for, see [`text_hash`]
    seen: FxHashMap<SystemPathBuf, u64>,
}

impl ProjectCollection {
    /// the generation of the collection coming, if one is: the one due, unless only directories
    /// added asked for it, or the one running
    fn coming(&self) -> Option<u64> {
        self.due
            .as_ref()
            .filter(|due| due.is_coming())
            .map(|due| due.generation)
            .or(self.running.as_ref().map(|running| running.generation))
    }

    /// a collection is coming while the session collects: says whether `collecting` turned true
    fn begin_collecting(&mut self) -> bool {
        !std::mem::replace(&mut self.collecting, true)
    }

    /// keeps `collecting` only while a collection is still coming
    fn settle_collecting(&mut self) {
        self.collecting &= self.coming().is_some();
    }
}

#[derive(Debug)]
struct Due {
    at: Instant,
    generation: u64,
    /// the directories added that asked for it, when nothing else has: it runs only if one of
    /// them still holds a module of the project once it is due
    added: Option<Vec<SystemPathBuf>>,
}

impl Due {
    /// whether a request is told the collection is coming, which one asked for only by the
    /// directories added may never be
    fn is_coming(&self) -> bool {
        self.added.is_none()
    }
}

/// a collection running, whose processes are ended once it is let go of before it has finished
#[derive(Debug)]
struct Running {
    generation: u64,
    /// its processes, once they are started
    processes: Option<Arc<ProcessTree>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(processes) = &self.processes {
            processes.kill();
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
    /// for a case, where the parameter set it came from is written, where the collection says
    pub(crate) parameter_set: Option<WrittenSet>,
    /// for an error pytest raised as it applied a `parametrize` mark, the call that made the
    /// mark, where the collection says
    pub(crate) mark: Option<WrittenMark>,
    /// what the error was
    pub(crate) message: Option<String>,
    /// the error's message in a line, where pytest gives one
    pub(crate) summary: Option<String>,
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
            parameter_set: None,
            mark: None,
            message: None,
            summary: None,
            children: Vec::new(),
        }
    }
}

/// where the parameter set a case came from is written, as the collection says: it came from that
/// set alone, of the one parametrization pytest made of its test, its own of a `parametrize` mark
/// a call written out in the case's file made, given the very sets that call wrote
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct WrittenSet {
    /// the index of the set among those the call wrote
    pub(crate) index: usize,
    /// the call that wrote the sets
    #[serde(flatten)]
    pub(crate) mark: WrittenMark,
    /// the argument of the call that gives the sets
    pub(crate) argument: SetsArgument,
}

/// the call in a file that made a `parametrize` mark, as the collection says where python ran it
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct WrittenMark {
    /// how many arguments the call was given by position
    pub(crate) positional: usize,
    /// the names of the arguments the call was given by name, in order
    pub(crate) keywords: Vec<String>,
    /// the call: its first line, counted from 1, the column it starts at, its last line and the
    /// column it ends at, the columns as offsets into the utf-8 text of their lines
    pub(crate) call: [u32; 4],
}

/// an argument of a call, by its position or by its name
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub(crate) enum SetsArgument {
    Position(usize),
    Keyword(String),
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
    /// the message in a line, where pytest gives one
    pub(crate) summary: Option<String>,
    pub(crate) name: Option<String>,
    pub(crate) path: Option<SystemPathBuf>,
}

/// how a collection ran and what it wrote, as far as it is known: a collection that could not be
/// started has no exit code, and one that was never started no command either
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CollectionRun {
    /// the command it ran, as its arguments, the program first
    pub(crate) command: Option<Vec<String>>,
    /// the directory it ran in
    pub(crate) cwd: SystemPathBuf,
    pub(crate) exit_code: Option<i32>,
    pub(crate) duration: Option<Duration>,
    pub(crate) started_at: Option<jiff::Timestamp>,
    /// what it wrote, `by`'s own staging output and pytest's standard output and error in the
    /// order they were written, or why it could not be started
    pub(crate) output: Output,
}

impl CollectionRun {
    /// a collection that never ran a command, for `reason`
    pub(crate) fn not_run(cwd: SystemPathBuf, reason: &str) -> CollectionRun {
        CollectionRun {
            command: None,
            cwd,
            exit_code: None,
            duration: None,
            started_at: None,
            output: Output::of(&format!("{reason}\n")),
        }
    }
}

/// what a request answers from: the last collection of a project, and whether another is coming
pub(crate) struct ProjectView {
    pub(crate) result: Option<Arc<Collected>>,
    /// the generation of the collection `result` is from
    pub(crate) settled: u64,
    /// the generation of the collection coming, which the client is told of once it has finished
    pub(crate) coming: Option<u64>,
}

/// a collection that is due, which is running from the moment it is taken out of what is due
pub(crate) struct Starting {
    /// the root the session registers the project under
    pub(crate) key: SystemPathBuf,
    generation: u64,
}

/// what [`TestCollections::take_due`] took out of what is due
pub(crate) struct TakenDue {
    /// the collections to start
    pub(crate) starting: Vec<Starting>,
    /// whether a collection a request answered was coming was ended, which the client is then to
    /// be told has come, as none will
    pub(crate) ended_what_was_coming: bool,
    /// whether a project's `collecting` turned true as its collection started, as one only
    /// directories added asked for does
    pub(crate) began: bool,
}

/// how a collection is run: by whom, where and on what
pub(crate) struct Launch {
    /// the `by` this server is
    pub(crate) by: PathBuf,
    /// the project's root, which the collection runs in
    pub(crate) root: SystemPathBuf,
    /// the environment the editor chose for the project, which `by` cannot find for itself
    pub(crate) python: Option<SystemPathBuf>,
    /// the source roots the editor named for the project, which `by` is told as it is told the
    /// environment
    pub(crate) source_roots: Vec<SystemPathBuf>,
}

/// what a change on disk asks of a project
enum Asks {
    Nothing,
    Collection,
    /// a collection, if this directory added still holds a module of the project once it is due
    IfItHoldsAModule(SystemPathBuf),
}

/// how the last collection's answer differs from the one before it
enum Change {
    Unchanged,
    /// in the tests of this file alone
    File(SystemPathBuf),
    Project,
}

impl TestCollections {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// a client was answered about the tests: from now on it is told when they change. the first
    /// time, the answer is looked at soon, to know when an edit changes it
    pub(crate) fn answered(&self, now: Instant) {
        let mut state = self.state();
        if !state.answered {
            state.answered = true;
            state.edit_check = Some(now);
        }
    }

    /// a request asked for the tests to be taken from `requested`, or from the client's `setting`
    /// when it did not say: says where the request before it took them from, and where they are
    /// from now. a setting changed since then moves them too
    pub(crate) fn request(
        &self,
        requested: Option<TestCollection>,
        setting: TestCollection,
    ) -> (TestCollection, TestCollection) {
        let mut state = self.state();
        let wanted = requested.unwrap_or(setting);
        let before = state.taken.replace(wanted).unwrap_or(setting);
        state.requested = requested;
        (before, wanted)
    }

    /// where the tests are taken from, as the latest request asked, or as the client's `setting`
    /// says when it did not say or none has asked yet
    pub(crate) fn wanted(&self, setting: TestCollection) -> TestCollection {
        self.state().requested.unwrap_or(setting)
    }

    /// the last collection of the project registered under `key`, and the one coming, if one is
    pub(crate) fn view(&self, key: &SystemPath) -> ProjectView {
        let state = self.state();
        let Some(project) = state.projects.get(key) else {
            return ProjectView {
                result: None,
                settled: 0,
                coming: None,
            };
        };
        ProjectView {
            result: project.result.clone(),
            settled: project.settled,
            coming: project.coming(),
        }
    }

    /// a request answered that no collection of the project registered under `key` was coming,
    /// from the collection `settled`, and the answer was queued: says whether the client is to be
    /// told now, as one has become coming since, or has finished already
    pub(crate) fn answered_idle(&self, key: &SystemPath, settled: u64) -> bool {
        self.state()
            .projects
            .get(key)
            .is_some_and(|project| project.collecting || project.settled > settled)
    }

    /// whether a client has been answered about the tests, which nothing is sent about until it
    /// has
    pub(crate) fn is_answered(&self) -> bool {
        self.state().answered
    }

    /// a request answered that the collection `generation` of the project registered under `key`
    /// was coming, and the answer was queued: says whether the client is to be told now, as that
    /// collection, or a later one, has already finished, or none that late is running or due any
    /// more, as when one was ended while the answer was put together. otherwise it is told once
    /// one has finished, or is ended
    pub(crate) fn answered_coming(&self, key: &SystemPath, generation: u64) -> bool {
        let mut state = self.state();
        let Some(project) = state.projects.get_mut(key) else {
            return true;
        };
        let coming = project
            .running
            .as_ref()
            .is_some_and(|running| running.generation >= generation)
            || project
                .due
                .as_ref()
                .is_some_and(|due| due.generation >= generation);
        if project.settled >= generation || !coming {
            return true;
        }
        project.owed = Some(project.owed.map_or(generation, |owed| owed.max(generation)));
        false
    }

    /// asks for a collection of the project registered under `key` at `at`, in place of any
    /// asked for already, which a `by/collectTests` waiting for that one then waits for instead. a
    /// change asks [`DEBOUNCE`] after it happened. it is asked for only while the session
    /// collects: says whether the project's `collecting` turned true
    pub(crate) fn schedule(&self, key: &SystemPath, at: Instant) -> bool {
        let mut state = self.state();
        state.generation += 1;
        let generation = state.generation;
        let project = state.projects.entry(key.to_path_buf()).or_default();
        project.due = Some(Due {
            at,
            generation,
            added: None,
        });
        project.begin_collecting()
    }

    /// asks for a collection of each project registered under one of `keys` at `now`, in place
    /// of any asked for already, for the `by/collectTests` request `id`, which is answered through
    /// `sender` once each has finished, or a later one has. says whether a project's `collecting`
    /// turned true, which it does only while the session `collects`
    pub(crate) fn collect_now(
        &self,
        keys: Vec<SystemPathBuf>,
        id: RequestId,
        now: Instant,
        sender: MainLoopSender,
        collects: bool,
    ) -> bool {
        let mut state = self.state();
        let mut pending = BTreeMap::new();
        let mut began = false;
        for key in &keys {
            state.generation += 1;
            let generation = state.generation;
            let project = state.projects.entry(key.clone()).or_default();
            project.due = Some(Due {
                at: now,
                generation,
                added: None,
            });
            if collects {
                began |= project.begin_collecting();
            }
            pending.insert(key.clone(), generation);
        }
        state.waiting.push(Waiting {
            id,
            keys,
            pending,
            sender,
        });
        began
    }

    /// asks for a collection of the project registered under `key` at `at` for the directories
    /// `added`, which runs only if one of them holds a module of the project once it is due,
    /// unless something else asks for it
    fn schedule_for_added(&self, key: &SystemPath, added: Vec<SystemPathBuf>, at: Instant) {
        let mut state = self.state();
        state.generation += 1;
        let generation = state.generation;
        let project = state.projects.entry(key.to_path_buf()).or_default();
        match &mut project.due {
            Some(due) => {
                due.at = at;
                if let Some(directories) = &mut due.added {
                    directories.extend(added);
                }
            }
            None => {
                project.due = Some(Due {
                    at,
                    generation,
                    added: Some(added),
                });
            }
        }
    }

    /// asks for a collection of the project registered under `key` at once, when it has none and
    /// none is coming, while the session collects, for a request whose answer is of the project
    pub(crate) fn ensure(&self, key: &SystemPath, now: Instant) {
        let idle = self.state().projects.get(key).is_none_or(|project| {
            project.result.is_none() && project.running.is_none() && project.due.is_none()
        });
        if idle {
            self.schedule(key, now);
        }
    }

    /// `changes` reached the disk: asks for a collection of the project registered under `key`,
    /// whose root is `root` and whose modules `is_module` says are, at `at`, when they may change
    /// what pytest collects from it, while the session collects: says whether the project's
    /// `collecting` turned true
    pub(crate) fn files_changed(
        &self,
        key: &SystemPath,
        root: &SystemPath,
        changes: &[ChangeEvent],
        is_module: &dyn Fn(&SystemPath) -> bool,
        at: Instant,
    ) -> bool {
        let mut collect = false;
        let mut added = Vec::new();
        // each change is looked at, as each notes the text it saw
        for change in changes {
            match self.asks(key, root, change, is_module) {
                Asks::Collection => collect = true,
                Asks::IfItHoldsAModule(directory) => added.push(directory),
                Asks::Nothing => {}
            }
        }
        if collect {
            return self.schedule(key, at);
        }
        if !added.is_empty() {
            self.schedule_for_added(key, added, at);
        }
        false
    }

    /// what a change on disk asks of the project registered under `key`, whose root is `root` and
    /// whose modules `is_module` says are
    fn asks(
        &self,
        key: &SystemPath,
        root: &SystemPath,
        change: &ChangeEvent,
        is_module: &dyn Fn(&SystemPath) -> bool,
    ) -> Asks {
        let configures = |path: &SystemPath| {
            path.starts_with(root) && (is_module(path) || is_pytest_configuration(path))
        };
        match change {
            ChangeEvent::Rescan => Asks::Collection,
            ChangeEvent::Created { path, kind } => {
                let directory = match kind {
                    CreatedKind::Directory => true,
                    CreatedKind::File => false,
                    CreatedKind::Any => path.as_std_path().is_dir(),
                };
                if directory {
                    if path.starts_with(root) {
                        Asks::IfItHoldsAModule(path.clone())
                    } else {
                        Asks::Nothing
                    }
                } else if configures(path) && self.text_changed(key, path) {
                    Asks::Collection
                } else {
                    Asks::Nothing
                }
            }
            // a file collected from that is no module, or what held one
            ChangeEvent::Deleted { path, .. } => {
                self.forget_text(key, path);
                if configures(path) || self.collected_from_or_below(key, path) {
                    Asks::Collection
                } else {
                    Asks::Nothing
                }
            }
            ChangeEvent::Changed { path, .. } => {
                if (configures(path) || self.collected_from(key, path))
                    && self.text_changed(key, path)
                {
                    Asks::Collection
                } else {
                    Asks::Nothing
                }
            }
            ChangeEvent::Opened(_)
            | ChangeEvent::CreatedVirtual(_)
            | ChangeEvent::ChangedVirtual(_)
            | ChangeEvent::DeletedVirtual(_) => Asks::Nothing,
        }
    }

    /// whether the file at `path` holds other text than when a change to it was last looked at,
    /// for the project registered under `key`, noting the text it holds now. a file not looked
    /// at before has changed
    fn text_changed(&self, key: &SystemPath, path: &SystemPath) -> bool {
        let hash = std::fs::read(path.as_std_path())
            .ok()
            .map(|bytes| bytes_hash(&bytes));
        let mut state = self.state();
        let project = state.projects.entry(key.to_path_buf()).or_default();
        match hash {
            Some(hash) => project.seen.insert(path.to_path_buf(), hash) != Some(hash),
            None => project.seen.remove(path).is_some(),
        }
    }

    /// forgets the text of the file at `path`, which was removed
    fn forget_text(&self, key: &SystemPath, path: &SystemPath) {
        if let Some(project) = self.state().projects.get_mut(key) {
            project.seen.remove(path);
        }
    }

    /// whether the last collection of the project registered under `key` collected from `path`
    fn collected_from(&self, key: &SystemPath, path: &SystemPath) -> bool {
        self.state().projects.get(key).is_some_and(|project| {
            matches!(project.result.as_deref(), Some(Collected::Found(found))
                if found.files.contains_key(path))
        })
    }

    /// whether the last collection of the project registered under `key` collected from `path`, or
    /// from a file below it
    fn collected_from_or_below(&self, key: &SystemPath, path: &SystemPath) -> bool {
        self.state()
            .projects
            .get(key)
            .is_some_and(|project| project.collected_paths.contains(path))
    }

    /// the session takes the tests from the text from now on, where no project is collecting as
    /// an answer has it, whatever is still due or running
    pub(crate) fn stop_collecting(&self) {
        stop_collecting(&mut self.state());
    }

    /// forgets the projects not among `keys`, ending their collections. a `by/collectTests` that
    /// waited only for theirs is answered
    pub(crate) fn retain_projects(&self, keys: &BTreeSet<SystemPathBuf>) {
        let mut state = self.state();
        state.projects.retain(|key, _| keys.contains(key));
        let ready = stop_waiting(&mut state.waiting, |key, _| !keys.contains(key));
        drop(state);
        for waiter in ready {
            waiter.answer();
        }
    }

    /// when the main loop next has a collection to start, or the answer to look at for an edit
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        let state = self.state();
        state
            .projects
            .values()
            .filter_map(|project| project.due.as_ref().map(|due| due.at))
            .chain(state.edit_check)
            .min()
    }

    /// the session changed: the answer is looked at again [`DEBOUNCE`] after the last change, once
    /// a client has been answered about the tests
    pub(crate) fn revision_changed(&self, now: Instant) {
        let mut state = self.state();
        if state.answered {
            state.edit_check = Some(now + DEBOUNCE);
        }
    }

    /// whether the answer is due to be looked at for an edit, which this takes
    pub(crate) fn take_edit_check(&self, now: Instant) -> bool {
        let mut state = self.state();
        match state.edit_check {
            Some(at) if at <= now => {
                state.edit_check = None;
                true
            }
            _ => false,
        }
    }

    /// keeps `known`, the whole-project answer as the text now makes it, when the client was given
    /// one, and `alone`, each file a request for it alone was answered with as the text now makes
    /// it, and tells the client when an edit changed them from those kept before: of the file an
    /// edit alone changed, or of the project
    /// a whole-project answer put together at an earlier revision of the session than the one kept
    /// is not looked at, nor kept
    pub(crate) fn replace_known(
        &self,
        revision: u64,
        known: Option<Known>,
        alone: Vec<(String, KnownFile)>,
        client: &Client,
    ) {
        let mut state = self.state();
        let mut changed: BTreeSet<String> = BTreeSet::new();
        if let Some(known) = known
            && let Some((kept, previous)) = &mut state.known
            && *kept <= revision
        {
            changed.extend(
                previous
                    .keys()
                    .chain(known.keys())
                    .filter(|uri| KnownFile::edited(previous.get(*uri), known.get(*uri)))
                    .cloned(),
            );
            *kept = revision;
            *previous = known;
        }
        for (uri, file) in alone {
            if let Some(kept) = state.known_alone.get_mut(&uri)
                && kept.revision <= revision
            {
                if KnownFile::edited(Some(&kept.file), Some(&file)) {
                    changed.insert(uri);
                }
                kept.revision = revision;
                kept.file = file;
            }
        }
        let uri = match changed.len() {
            0 => return,
            1 => changed.first().and_then(|uri| uri.parse::<Uri>().ok()),
            _ => None,
        };
        let answered = state.answered;
        drop(state);
        if answered {
            client.queue_action(Action::TestItemsChanged(uri));
        }
    }

    /// keeps `known`, the files a whole-project request answered with, which is what the client
    /// knows of them
    /// put together at the session's `revision`, unless what is kept is of a later one
    pub(crate) fn answered_known(&self, revision: u64, known: Known) {
        let mut state = self.state();
        if state
            .known
            .as_ref()
            .is_none_or(|(kept, _)| *kept <= revision)
        {
            state.known = Some((revision, known));
        }
    }

    /// whether the client knows of the answer for every file, which an edit is looked at against
    pub(crate) fn knows_every_file(&self) -> bool {
        self.state().known.is_some()
    }

    /// keeps `file`, the file of `uri` a request for it alone, asking for the tests to be taken
    /// from `asked`, answered with, put together at the session's `revision`, unless what is kept
    /// of it is of a later one
    pub(crate) fn answered_alone(
        &self,
        uri: String,
        revision: u64,
        asked: Option<TestCollection>,
        file: KnownFile,
    ) {
        let mut state = self.state();
        let kept = state.known_alone.get(&uri);
        if kept.is_none_or(|kept| kept.revision <= revision) {
            state.known_alone.insert(
                uri,
                KnownAlone {
                    revision,
                    asked,
                    file,
                },
            );
        }
    }

    /// each file a request for it alone was answered with, and where that request asked for the
    /// tests to be taken from
    pub(crate) fn known_alone(&self) -> Vec<(String, Option<TestCollection>)> {
        self.state()
            .known_alone
            .iter()
            .map(|(uri, kept)| (uri.clone(), kept.asked))
            .collect()
    }

    /// the projects whose collection is due at `now`, taken out of what is due
    ///
    /// each is running from now on, as a request sees it, and ends the one that was running. one
    /// asked for only by directories added runs only if one of them still is a directory that
    /// `holds_module` says holds a module of the project registered under the key it is given.
    /// unless the session `collects`, only one a `by/collectTests` waits for runs, and any other
    /// that is due ends every collection no such request waits for
    pub(crate) fn take_due(
        &self,
        now: Instant,
        holds_module: &dyn Fn(&SystemPath, &SystemPath) -> bool,
        collects: bool,
    ) -> TakenDue {
        let mut state = self.state();
        let State {
            projects, waiting, ..
        } = &mut *state;
        let mut starting = Vec::new();
        let mut unrequested = false;
        let mut began = false;
        for (key, project) in projects {
            let Some(due) = project.due.take_if(|due| due.at <= now) else {
                continue;
            };
            if !collects && !is_requested(waiting, key, due.generation) {
                unrequested = true;
                continue;
            }
            if let Some(added) = &due.added
                && !added.iter().any(|directory| {
                    directory.as_std_path().is_dir() && holds_module(key, directory)
                })
            {
                continue;
            }
            project.running = Some(Running {
                generation: due.generation,
                processes: None,
            });
            if collects {
                began |= project.begin_collecting();
            }
            starting.push(Starting {
                key: key.clone(),
                generation: due.generation,
            });
        }
        let ended_what_was_coming = unrequested && end_unrequested(&mut state);
        TakenDue {
            starting,
            ended_what_was_coming,
            began,
        }
    }

    /// the tests are taken to the text: ends every collection running that no `by/collectTests`
    /// waits for, and forgets those due, and no project is collecting from then on, as an answer
    /// has it. says whether a request answered that one of them was coming, which the client is
    /// then to be told has come, as none will
    pub(crate) fn cancel_unrequested(&self) -> bool {
        let mut state = self.state();
        stop_collecting(&mut state);
        end_unrequested(&mut state)
    }

    /// forgets the `by/collectTests` request `id`, which the client cancelled, and unless the
    /// session `collects`, ends every collection that no other request waits for, as
    /// [`TestCollections::cancel_unrequested`] does, saying what it says. while it does collect,
    /// the collection the request asked for goes on, as any other would
    pub(crate) fn forget_request(&self, id: &RequestId, collects: bool) -> bool {
        let mut state = self.state();
        let Some(index) = state.waiting.iter().position(|waiter| waiter.id == *id) else {
            return false;
        };
        state.waiting.remove(index);
        !collects && end_unrequested(&mut state)
    }

    /// ends every collection running, and forgets those due, as the server ends: a
    /// `by/collectTests` waiting for one is answered that it was ended. says whether a request
    /// answered that one of them was coming, which the client is then to be told has come, as
    /// none will
    pub(crate) fn cancel_all(&self) -> bool {
        let mut state = self.state();
        let mut owed = false;
        for project in state.projects.values_mut() {
            project.due = None;
            project.running = None;
            project.collecting = false;
            owed |= project.owed.take().is_some();
        }
        let waiting = std::mem::take(&mut state.waiting);
        drop(state);
        for waiter in waiting {
            waiter.end();
        }
        owed
    }

    /// records that `starting` cannot be run, for `reason`, as a collection that found so
    pub(crate) fn unavailable(&self, starting: &Starting, reason: String, client: &Client) {
        let sender = client.main_loop_sender();
        let run = CollectionRun::not_run(starting.key.clone(), &reason);
        self.finish(
            &starting.key,
            starting.generation,
            (Collected::Unavailable(reason), run),
            &sender,
        );
    }

    /// how the last collection of the project registered under `key` to have finished ran,
    /// `None` before any has
    pub(crate) fn run(&self, key: &SystemPath) -> Option<Arc<CollectionRun>> {
        self.state()
            .projects
            .get(key)
            .and_then(|project| project.run.clone())
    }

    /// runs `starting` as `launch` says, on a thread of its own
    pub(crate) fn start(self: &Arc<Self>, starting: Starting, launch: Launch, client: &Client) {
        let collections = self.clone();
        let sender = client.main_loop_sender();
        let Starting { key, generation } = starting;
        let spawned = std::thread::Builder::new()
            .name("by:collect".to_owned())
            .spawn({
                let key = key.clone();
                let sender = sender.clone();
                move || {
                    let collected = collections.collect(&key, generation, &launch);
                    collections.finish(&key, generation, collected, &sender);
                }
            });
        if let Err(error) = spawned {
            let reason = format!("the collection could not be started: {error}");
            let run = CollectionRun::not_run(key.clone(), &reason);
            self.finish(
                &key,
                generation,
                (Collected::Unavailable(reason), run),
                &sender,
            );
        }
    }

    /// runs the collection `generation` of the project registered under `key`, and reads what it
    /// found, with how it ran
    fn collect(
        &self,
        key: &SystemPath,
        generation: u64,
        launch: &Launch,
    ) -> (Collected, CollectionRun) {
        let not_run = |reason: String| {
            let run = CollectionRun::not_run(launch.root.clone(), &reason);
            (Collected::Unavailable(reason), run)
        };
        let scratch = match tempfile::Builder::new().prefix("by-collect-").tempdir() {
            Ok(scratch) => scratch,
            Err(error) => {
                return not_run(format!(
                    "could not make a directory for the collection to write in: {error}"
                ));
            }
        };
        let out = scratch.path().join("collected.json");
        let mut command = Command::new(&launch.by);
        command
            .arg("collect-tests")
            .arg("--out")
            .arg(&out)
            .arg("--until-stdin-closes");
        if let Some(python) = &launch.python {
            command.arg("--python").arg(python.as_std_path());
        }
        for root in &launch.source_roots {
            command.arg("--source-root").arg(root.as_std_path());
        }
        let argv: Vec<String> = std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        let mut run = CollectionRun {
            command: Some(argv),
            cwd: launch.root.clone(),
            exit_code: None,
            duration: None,
            started_at: None,
            output: Output::default(),
        };
        // one pipe for both, so that what is read of it is in the order it was written
        let (reader, writer) = match std::io::pipe().and_then(|(reader, writer)| {
            let stdout = writer.try_clone()?;
            Ok((reader, (stdout, writer)))
        }) {
            Ok(pipe) => pipe,
            Err(error) => {
                let reason =
                    format!("could not make a pipe for the collection to write in: {error}");
                run.output = Output::of(&format!("{reason}\n"));
                return (Collected::Unavailable(reason), run);
            }
        };
        command
            .current_dir(launch.root.as_std_path())
            .stdin(Stdio::piped())
            .stdout(writer.0)
            .stderr(writer.1);
        run.started_at = Some(jiff::Timestamp::now());
        let started = Instant::now();
        let spawned = ProcessTree::spawn(&mut command);
        // the command holds the pipe's ends it was given until it is dropped, and the pipe is read
        // to its end once the processes holding the rest of them have ended
        drop(command);
        let (mut child, processes) = match spawned {
            Ok(spawned) => spawned,
            Err(error) => {
                let reason = format!(
                    "`{}` could not be run to collect the tests: {error}",
                    launch.by.display()
                );
                run.output = Output::of(&format!("{reason}\n"));
                return (Collected::Unavailable(reason), run);
            }
        };
        let capture = Capture::start(reader);
        let processes = Arc::new(processes);
        // held until it has finished: closing it, as the server's ending does, ends it
        let stdin = child.stdin.take();
        {
            let mut state = self.state();
            let current = state
                .projects
                .get_mut(key)
                .and_then(|project| project.running.as_mut())
                .filter(|running| running.generation == generation);
            match current {
                Some(running) => running.processes = Some(processes.clone()),
                // a later collection started already
                None => processes.kill(),
            }
        }
        let status = processes.wait(&mut child);
        run.duration = Some(started.elapsed());
        drop(stdin);
        run.output = capture.finish();
        run.exit_code = status
            .as_ref()
            .ok()
            .and_then(std::process::ExitStatus::code);
        tracing::debug!(
            "Collected the tests of `{}` in {:?}: {status:?}\n{}",
            launch.root,
            started.elapsed(),
            run.output.text().0.trim_end()
        );
        let text = match std::fs::read_to_string(&out) {
            Ok(text) => text,
            Err(error) => {
                let status = status.map_or_else(|error| error.to_string(), |s| s.to_string());
                return (
                    Collected::Unavailable(format!(
                        "`by collect-tests` ended with {status} without saying what it collected \
                         ({error})"
                    )),
                    run,
                );
            }
        };
        let place = Place::new(&launch.root);
        let collected = match serde_json::from_str::<Written>(&text) {
            Ok(written) => written.into_collected(&|path| place.of(path)),
            Err(error) => Collected::Unavailable(format!(
                "what `by collect-tests` wrote could not be read: {error}"
            )),
        };
        (collected, run)
    }

    /// keeps what the collection `generation` of the project registered under `key` found, unless
    /// a later one started, and tells the client when the answer changed, or a request said it was
    /// coming
    fn finish(
        &self,
        key: &SystemPath,
        generation: u64,
        (collected, run): (Collected, CollectionRun),
        sender: &MainLoopSender,
    ) {
        let mut state = self.state();
        let answered = state.answered;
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
        project.settle_collecting();
        let change = change(project.result.as_deref(), &collected);
        let owed = project.owed.is_some_and(|owed| owed <= generation);
        if owed {
            project.owed = None;
        }
        project.settled = generation;
        project.collected_paths = collected_paths(&collected);
        project.result = Some(Arc::new(collected));
        project.run = Some(Arc::new(run));
        let ready = settle(&mut state.waiting, key, generation);
        drop(state);
        // the client is told of every collection that ends, though it changed nothing, so that
        // one any answer told a collection was coming sees it end. a request owed the news may
        // have been of any file, or of the whole project
        let uri = match change {
            Change::File(path) if !owed => Uri::from_file_path(path.as_std_path()).ok(),
            Change::Unchanged | Change::File(_) | Change::Project => None,
        };
        if answered {
            queue_test_items_changed(sender, uri);
        }
        // after the news, which the main loop sends as it comes to it, where each answer is put
        // together on a worker, so the news always comes first
        for waiter in ready {
            waiter.answer();
        }
    }
}

/// has no project of `state` collecting, as an answer has it, see
/// [`TestCollections::stop_collecting`]
fn stop_collecting(state: &mut State) {
    for project in state.projects.values_mut() {
        project.collecting = false;
    }
}

/// ends every collection of `state` running that no `by/collectTests` waits for, and forgets those
/// due. says whether a request answered that one of them was coming, when none as late as it is
/// running or due any more
fn end_unrequested(state: &mut State) -> bool {
    let State {
        projects, waiting, ..
    } = state;
    let mut owed = false;
    for (key, project) in projects {
        project.due = project
            .due
            .take()
            .filter(|due| is_requested(waiting, key, due.generation));
        project.running = project
            .running
            .take()
            .filter(|running| is_requested(waiting, key, running.generation));
        project.settle_collecting();
        let coming = project
            .running
            .as_ref()
            .map(|running| running.generation)
            .max(project.due.as_ref().map(|due| due.generation));
        if project
            .owed
            .is_some_and(|owed| coming.is_none_or(|coming| coming < owed))
        {
            project.owed = None;
            owed = true;
        }
    }
    owed
}

/// where pytest's paths are in the project: python's working directory, and so every path pytest
/// reports, is the project's root with its symbolic links resolved, which the project's own paths
/// may not be
struct Place<'a> {
    root: &'a SystemPath,
    resolved: Option<SystemPathBuf>,
}

impl<'a> Place<'a> {
    fn new(root: &'a SystemPath) -> Self {
        let resolved = dunce::canonicalize(root.as_std_path())
            .ok()
            .and_then(|resolved| SystemPathBuf::from_path_buf(resolved).ok())
            .filter(|resolved| resolved.as_path() != root);
        Self { root, resolved }
    }

    /// `path`, as pytest reports it, as a path of the project
    fn of(&self, path: &str) -> SystemPathBuf {
        let path = SystemPath::new(path);
        match &self.resolved {
            Some(resolved) => match path.strip_prefix(resolved) {
                Ok(relative) => self.root.join(relative),
                Err(_) => path.to_path_buf(),
            },
            None => path.to_path_buf(),
        }
    }
}

/// how `collected` differs from `previous`
fn change(previous: Option<&Collected>, collected: &Collected) -> Change {
    match (previous, collected) {
        (Some(previous), collected) if previous == collected => Change::Unchanged,
        (Some(Collected::Found(previous)), Collected::Found(found))
            if previous.errors == found.errors =>
        {
            let mut changed = previous
                .files
                .iter()
                .filter(|(path, file)| found.files.get(*path) != Some(*file))
                .map(|(path, _)| path)
                .chain(
                    found
                        .files
                        .keys()
                        .filter(|path| !previous.files.contains_key(*path)),
                );
            match (changed.next(), changed.next()) {
                (Some(path), None) => Change::File(path.clone()),
                (None, None) => Change::Unchanged,
                _ => Change::Project,
            }
        }
        _ => Change::Project,
    }
}

/// every file `collected` is from, and every directory above one
fn collected_paths(collected: &Collected) -> FxHashSet<SystemPathBuf> {
    let Collected::Found(found) = collected else {
        return FxHashSet::default();
    };
    let mut paths = FxHashSet::default();
    for file in found.files.keys() {
        for path in file.ancestors() {
            if !paths.insert(path.to_path_buf()) {
                break;
            }
        }
    }
    paths.shrink_to_fit();
    paths
}

/// whether `path` names a file pytest may read its configuration from
fn is_pytest_configuration(path: &SystemPath) -> bool {
    path.file_name()
        .is_some_and(|name| ty_python_semantic::PYTEST_CONFIG_FILE_NAMES.contains(&name))
}

/// whether `path` names a python or basedpython module, which may hold tests, configure them as
/// a `conftest` does, or be imported by either
pub(crate) fn is_python_source(path: &SystemPath) -> bool {
    matches!(path.extension(), Some("py" | "by"))
}

/// a hash of `text`, which tells a file's text apart from the text it was collected from
pub(crate) fn text_hash(text: &str) -> u64 {
    let mut hasher = FxHasher::default();
    text.hash(&mut hasher);
    hasher.finish()
}

/// a hash of what a file holds, which tells it apart from what it held before
fn bytes_hash(bytes: &[u8]) -> u64 {
    let mut hasher = FxHasher::default();
    bytes.hash(&mut hasher);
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
    /// where the parameter set a case came from is written, where the collection says
    #[serde(default)]
    parameter_set: Option<WrittenSet>,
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
    /// the error's message in a line, where pytest gives one
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    line: Option<u32>,
    /// the call that made the `parametrize` mark pytest was applying as it raised the error
    #[serde(default)]
    mark: Option<WrittenMark>,
}

impl Written {
    /// what was collected, each path pytest reports placed in the project by `place`
    fn into_collected(self, place: &dyn Fn(&str) -> SystemPathBuf) -> Collected {
        if let Some(reason) = self.unavailable {
            return Collected::Unavailable(reason);
        }
        let mut files: BTreeMap<SystemPathBuf, CollectedFile> = BTreeMap::new();
        for row in self.items {
            let path = place(&row.path);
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
                    test.parameter_set = row.parameter_set;
                    test.unittest = false;
                    siblings[index].children.push(test);
                }
                _ => siblings.push(test),
            }
        }
        let mut errors = Vec::new();
        for error in self.errors {
            let path = error.path.as_deref().map(place);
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
                        parameter_set: None,
                        mark: error.mark,
                        message: Some(error.message),
                        summary: error.summary,
                        children: Vec::new(),
                    });
                }
                path => errors.push(CollectionError {
                    message: error.message,
                    summary: error.summary,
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
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Instant;

    use lsp_server::RequestId;
    use lsp_types::Uri;
    use ruff_db::system::{SystemPath, SystemPathBuf};
    use ty_project::watch::{ChangeEvent, ChangedKind, CreatedKind, DeletedKind};

    #[cfg(unix)]
    use super::Place;
    use super::{
        Collected, CollectionRun, Found, TestCollections, Written, collected_paths,
        is_python_source,
    };
    use crate::server::{Action, Event};

    /// how a collection a test finishes ran, which these tests say nothing of
    fn ran(key: &SystemPath) -> CollectionRun {
        CollectionRun::not_run(key.to_path_buf(), "")
    }

    /// a project in a directory of its own, whose last collection collected `tests/test_a.py` and
    /// `tests/data.yaml`, with the files a test changes beside them
    struct Project {
        _directory: tempfile::TempDir,
        root: SystemPathBuf,
        collections: TestCollections,
    }

    impl Project {
        fn new() -> Project {
            let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
            let root = dunce::canonicalize(directory.path())
                .ok()
                .and_then(|root| SystemPathBuf::from_path_buf(root).ok())
                .unwrap_or_else(|| panic!("a path of the system"));
            for file in [
                "tests/test_a.py",
                "tests/data.yaml",
                "tests/conftest.py",
                "pyproject.toml",
                "src/helpers.py",
                "README.md",
                ".venv/lib/site.py",
            ] {
                let path = root.join(file);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent.as_std_path())
                        .unwrap_or_else(|error| panic!("{error}"));
                }
                std::fs::write(path.as_std_path(), "x = 1\n")
                    .unwrap_or_else(|error| panic!("{error}"));
            }
            let written: Written = serde_json::from_value(serde_json::json!({
                "items": [
                    {"path": root.join("tests/test_a.py").as_str(), "id": "test_a", "name": "test_a"},
                    {"path": root.join("tests/data.yaml").as_str(), "id": "alpha", "name": "alpha"},
                ],
            }))
            .unwrap_or_else(|error| panic!("what `by collect-tests` writes: {error}"));
            let result = written.into_collected(&|path: &str| SystemPathBuf::from(path));
            let collections = TestCollections::default();
            {
                let mut state = collections.state();
                let project = state.projects.entry(root.clone()).or_default();
                project.collected_paths = collected_paths(&result);
                project.result = Some(Arc::new(result));
            }
            Project {
                _directory: directory,
                root,
                collections,
            }
        }

        fn path(&self, file: &str) -> SystemPathBuf {
            self.root.join(file)
        }

        /// the collection `change` asks for, taken out of what is due: `Some(true)` for one that
        /// runs, `Some(false)` for one that runs only if a directory added holds a module
        fn asks(&self, change: ChangeEvent) -> Option<bool> {
            let root = self.root.clone();
            let is_module = move |path: &SystemPath| {
                is_python_source(path) && !path.starts_with(root.join(".venv"))
            };
            self.collections.files_changed(
                &self.root,
                &self.root,
                &[change],
                &is_module,
                Instant::now(),
            );
            let mut state = self.collections.state();
            let due = state.projects.get_mut(&self.root)?.due.take()?;
            Some(due.is_coming())
        }

        fn changed(&self, file: &str) -> ChangeEvent {
            ChangeEvent::Changed {
                path: self.path(file),
                kind: ChangedKind::FileContent,
            }
        }
    }

    /// the whole project is collected again for a change on disk that may change which tests
    /// there are: a module of the project, whether pytest collected from it or not, a pytest
    /// configuration file, a file collected from, a directory added, when it holds a module, and
    /// one removed that held a file collected from. nothing else is
    #[test]
    fn a_change_on_disk_collects_what_it_may_change() {
        let project = Project::new();
        let collects = |change| project.asks(change) == Some(true);

        assert!(collects(project.changed("tests/test_a.py")));
        assert!(collects(project.changed("tests/data.yaml")));
        assert!(collects(project.changed("tests/conftest.py")));
        assert!(collects(project.changed("pyproject.toml")));
        assert!(collects(project.changed("src/helpers.py")));
        assert!(!collects(project.changed("tests")));
        assert!(!collects(project.changed("README.md")));
        assert!(!collects(project.changed(".venv/lib/site.py")));
        assert!(!collects(ChangeEvent::Changed {
            path: SystemPathBuf::from("/elsewhere/conftest.py"),
            kind: ChangedKind::FileContent,
        }));

        let created = |file: &str, kind| ChangeEvent::Created {
            path: project.path(file),
            kind,
        };
        std::fs::write(project.path("tests/test_b.by").as_std_path(), "x = 1\n")
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(collects(created("tests/test_b.by", CreatedKind::File)));
        assert_eq!(
            project.asks(created("tests/sub", CreatedKind::Directory)),
            Some(false)
        );
        assert!(!collects(created(
            "tests/test_a.py___jb_tmp___",
            CreatedKind::File
        )));

        let deleted = |file: &str| ChangeEvent::Deleted {
            path: project.path(file),
            kind: DeletedKind::Any,
        };
        assert!(collects(deleted("tests/helpers.py")));
        assert!(collects(deleted("tests")));
        assert!(collects(deleted("tests/data.yaml")));
        assert!(!collects(deleted("tests/test_a.py~")));
        assert!(!collects(deleted("docs")));

        assert!(collects(ChangeEvent::Rescan));
    }

    /// a module written again with the text it held, as a `conftest` generating it writes it each
    /// time it is imported, or only touched, collects nothing, so a collection that writes it does
    /// not ask for the next one
    #[test]
    fn a_module_written_with_the_same_text_collects_nothing() {
        let project = Project::new();
        let helpers = project.path("src/helpers.py");

        assert_eq!(project.asks(project.changed("src/helpers.py")), Some(true));
        std::fs::write(helpers.as_std_path(), "x = 1\n").unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(project.asks(project.changed("src/helpers.py")), None);
        assert_eq!(
            project.asks(ChangeEvent::Created {
                path: helpers.clone(),
                kind: CreatedKind::File,
            }),
            None
        );
        std::fs::write(helpers.as_std_path(), "x = 2\n").unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(project.asks(project.changed("src/helpers.py")), Some(true));
    }

    /// a directory added asks for a collection that no request is told is coming, and that runs
    /// only if the directory is still there once it is due, and holds a module of the project.
    /// a change that asks for one outright makes it run
    #[test]
    fn a_directory_added_is_collected_only_while_it_holds_a_module() {
        let project = Project::new();
        let key = project.root.as_path();
        let scratch = project.path("scratch");
        let added = || ChangeEvent::Created {
            path: scratch.clone(),
            kind: CreatedKind::Directory,
        };
        let is_module = |path: &SystemPath| is_python_source(path);
        let collections = &project.collections;
        let started = |holds: bool| {
            collections
                .take_due(Instant::now(), &|_, _| holds, true)
                .starting
                .len()
        };

        // made and removed again before the collection was due
        collections.files_changed(key, key, &[added()], &is_module, Instant::now());
        assert_eq!(collections.view(key).coming, None);
        assert_eq!(started(true), 0);

        std::fs::create_dir(scratch.as_std_path()).unwrap_or_else(|error| panic!("{error}"));
        collections.files_changed(key, key, &[added()], &is_module, Instant::now());
        assert_eq!(started(false), 0);
        collections.files_changed(key, key, &[added()], &is_module, Instant::now());
        assert_eq!(started(true), 1);

        collections.files_changed(key, key, &[added()], &is_module, Instant::now());
        collections.files_changed(
            key,
            key,
            &[project.changed("src/helpers.py")],
            &is_module,
            Instant::now(),
        );
        assert!(collections.view(key).coming.is_some());
        assert_eq!(started(false), 1);
    }

    /// the news a request is owed is of the whole project, whatever file the collection changed
    /// the tests of: the request may have been of another file, or of every file. and a
    /// collection cancelled pays what it owed
    #[test]
    fn the_news_a_request_is_owed_is_of_the_whole_project() {
        // a path of the project absolute on each platform, so it can be a file's uri
        let root = if cfg!(windows) { "C:/p" } else { "/p" };
        let key = SystemPath::new(root);
        let test_b = format!("{root}/tests/test_b.py");
        let (sender, events) = crossbeam::channel::unbounded();
        let told = || -> Vec<Option<String>> {
            events
                .try_iter()
                .filter_map(|event| match event {
                    Event::Action(Action::TestItemsChanged(uri)) => {
                        Some(uri.map(|uri| uri.as_str().to_owned()))
                    }
                    _ => None,
                })
                .collect()
        };
        let collections = TestCollections::default();
        collections.answered(Instant::now());
        let found = |tests: &[&str]| {
            let written: Written = serde_json::from_value(serde_json::json!({
                "items": tests
                    .iter()
                    .map(|test| serde_json::json!({"path": test_b, "id": test, "name": test}))
                    .collect::<Vec<_>>(),
            }))
            .unwrap_or_else(|error| panic!("what `by collect-tests` writes: {error}"));
            written.into_collected(&|path: &str| SystemPathBuf::from(path))
        };
        let run = |collected: Collected| {
            collections.schedule(key, Instant::now());
            let [starting] = &collections
                .take_due(Instant::now(), &|_, _| false, true)
                .starting[..]
            else {
                panic!("one collection is due");
            };
            collections.finish(key, starting.generation, (collected, ran(key)), &sender);
        };
        run(found(&["test_b"]));
        told();

        // nothing owed: the one file whose tests changed
        run(found(&["test_b", "test_b2"]));
        let uri = Uri::from_file_path(Path::new(&test_b)).expect("an absolute path");
        assert_eq!(told(), [Some(uri.as_str().to_owned())]);

        // owed
        collections.schedule(key, Instant::now());
        let [starting] = &collections
            .take_due(Instant::now(), &|_, _| false, true)
            .starting[..]
        else {
            panic!("one collection is due");
        };
        let coming = collections.view(key).coming.expect("one is coming");
        assert!(!collections.answered_coming(key, coming));
        collections.finish(
            key,
            starting.generation,
            (found(&["test_b"]), ran(key)),
            &sender,
        );
        assert_eq!(told(), [None]);

        // cancelled while owed
        collections.schedule(key, Instant::now());
        let coming = collections.view(key).coming.expect("one is coming");
        assert!(!collections.answered_coming(key, coming));
        assert!(collections.cancel_all());
        assert!(!collections.cancel_all());
    }

    /// the client is told of every collection that finishes, and what a request answered was
    /// coming is owed until a collection as late as it has finished, whether the answer was queued
    /// before or after it finished. a collection a later one replaced, or one of a project since
    /// removed and added again, is never kept
    #[test]
    fn the_client_is_told_once_what_was_coming_has_come() {
        let key = SystemPath::new("/p");
        let (sender, events) = crossbeam::channel::unbounded();
        let told = || {
            events
                .try_iter()
                .filter(|event| matches!(event, Event::Action(Action::TestItemsChanged(_))))
                .count()
        };
        let collections = TestCollections::default();
        collections.answered(Instant::now());
        let found = || Collected::Found(Found::default());

        // answered while the collection ran, and queued before it finished
        collections.schedule(key, Instant::now());
        let [first] = &collections
            .take_due(Instant::now(), &|_, _| false, true)
            .starting[..]
        else {
            panic!("one collection is due");
        };
        let coming = collections.view(key).coming.expect("one is coming");
        assert!(!collections.answered_coming(key, coming));
        collections.finish(key, first.generation, (found(), ran(key)), &sender);
        assert_eq!(told(), 1);
        assert_eq!(collections.view(key).coming, None);

        // answered while it ran, and queued after it finished, with nothing changed
        collections.schedule(key, Instant::now());
        let [second] = &collections
            .take_due(Instant::now(), &|_, _| false, true)
            .starting[..]
        else {
            panic!("one collection is due");
        };
        let coming = collections.view(key).coming.expect("one is coming");
        collections.finish(key, second.generation, (found(), ran(key)), &sender);
        assert_eq!(told(), 1);
        assert!(collections.answered_coming(key, coming));

        // answered while one was due behind the one running: the one running finishing pays
        // nothing owed, as what the answer waits for has not come
        collections.schedule(key, Instant::now());
        let [third] = &collections
            .take_due(Instant::now(), &|_, _| false, true)
            .starting[..]
        else {
            panic!("one collection is due");
        };
        collections.schedule(key, Instant::now());
        let coming = collections.view(key).coming.expect("one is coming");
        assert!(!collections.answered_coming(key, coming));
        collections.finish(key, third.generation, (found(), ran(key)), &sender);
        assert_eq!(told(), 1);
        assert_eq!(collections.state().projects[key].owed, Some(coming));
        let [fourth] = &collections
            .take_due(Instant::now(), &|_, _| false, true)
            .starting[..]
        else {
            panic!("one collection is due");
        };
        collections.finish(key, fourth.generation, (found(), ran(key)), &sender);
        assert_eq!(told(), 1);
        assert_eq!(collections.state().projects[key].owed, None);

        // the project removed while its collection runs, and added again
        collections.schedule(key, Instant::now());
        let [removed] = &collections
            .take_due(Instant::now(), &|_, _| false, true)
            .starting[..]
        else {
            panic!("one collection is due");
        };
        collections.retain_projects(&BTreeSet::new());
        collections.ensure(key, Instant::now());
        let [added] = &collections
            .take_due(Instant::now(), &|_, _| false, true)
            .starting[..]
        else {
            panic!("one collection is due");
        };
        assert_ne!(removed.generation, added.generation);
        collections.finish(
            key,
            removed.generation,
            (Collected::Unavailable("gone".to_owned()), ran(key)),
            &sender,
        );
        assert_eq!(collections.view(key).result, None);
        collections.finish(key, added.generation, (found(), ran(key)), &sender);
        assert_eq!(collections.view(key).result.as_deref(), Some(&found()));
    }

    /// a request that answered a collection was coming, which a later request ended before the
    /// answer was queued, is told at once, as nothing will come
    #[test]
    fn what_was_coming_and_was_ended_is_told_of_at_once() {
        let key = SystemPath::new("/p");
        let collections = TestCollections::default();
        collections.schedule(key, Instant::now());
        let [_starting] = &collections
            .take_due(Instant::now(), &|_, _| false, true)
            .starting[..]
        else {
            panic!("one collection is due");
        };
        let coming = collections.view(key).coming.expect("one is coming");
        assert!(!collections.cancel_all());
        assert!(collections.answered_coming(key, coming));

        collections.schedule(key, Instant::now());
        let coming = collections.view(key).coming.expect("one is coming");
        assert!(!collections.cancel_all());
        assert!(collections.answered_coming(key, coming));
    }

    /// a project's `collecting` turns true once a collection of it is coming while the session
    /// collects, and not again while one stays coming: a collection asked for again as one waits,
    /// one that takes the place of the one running, or one that starts as another finishes. it
    /// turns false once none is coming, and the tests taken to the text turn it false whatever is
    /// coming, where a `by/collectTests` collection never turns it true
    #[test]
    fn collecting_turns_true_once_while_a_collection_is_coming() {
        let key = SystemPath::new("/p");
        let (sender, _events) = crossbeam::channel::unbounded();
        let collections = TestCollections::default();
        let take = |collects| collections.take_due(Instant::now(), &|_, _| true, collects);
        let found = || (Collected::Found(Found::default()), ran(key));
        let collecting = || collections.state().projects[key].collecting;

        // asked for again as it waits, and as it runs
        assert!(collections.schedule(key, Instant::now()));
        assert!(!collections.schedule(key, Instant::now()));
        let [first] = &take(true).starting[..] else {
            panic!("one collection is due");
        };
        assert!(!collections.schedule(key, Instant::now()));
        let taken = take(true);
        assert!(!taken.began);
        let [second] = &taken.starting[..] else {
            panic!("one collection is due");
        };
        collections.finish(key, first.generation, found(), &sender);
        assert!(collecting());
        collections.finish(key, second.generation, found(), &sender);
        assert!(!collecting());

        // one due behind the one that finishes
        assert!(collections.schedule(key, Instant::now()));
        let [third] = &take(true).starting[..] else {
            panic!("one collection is due");
        };
        assert!(!collections.schedule(key, Instant::now()));
        collections.finish(key, third.generation, found(), &sender);
        assert!(collecting());
        let taken = take(true);
        assert!(!taken.began);
        let [fourth] = &taken.starting[..] else {
            panic!("one collection is due");
        };
        collections.finish(key, fourth.generation, found(), &sender);
        assert!(!collecting());

        // asked for only by a directory added, which is coming once it starts
        let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let added = SystemPathBuf::from_path_buf(directory.path().to_path_buf())
            .unwrap_or_else(|path| panic!("a path of the system: {}", path.display()));
        collections.schedule_for_added(key, vec![added], Instant::now());
        assert!(!collecting());
        let taken = take(true);
        assert!(taken.began);
        let [fifth] = &taken.starting[..] else {
            panic!("one collection is due");
        };
        collections.finish(key, fifth.generation, found(), &sender);
        assert!(!collecting());

        // while the tests are read from the text, and as they are taken to pytest's collection and
        // back
        assert!(!collections.collect_now(
            vec![key.to_path_buf()],
            RequestId::from(1),
            Instant::now(),
            sender.clone(),
            false,
        ));
        let taken = take(false);
        assert!(!taken.began);
        assert_eq!(taken.starting.len(), 1);
        assert!(!collecting());
        assert!(collections.schedule(key, Instant::now()));
        assert!(!collections.cancel_unrequested());
        assert!(!collecting());
        collections.cancel_all();

        // a `by/collectTests` while the session collects, and the setting taking the tests to the
        // text
        assert!(collections.collect_now(
            vec![key.to_path_buf()],
            RequestId::from(2),
            Instant::now(),
            sender,
            true,
        ));
        collections.stop_collecting();
        assert!(!collecting());
    }

    /// a request that answered no collection was coming is told of one that became coming before
    /// the answer was noted, and of one that has finished by then, though that one sent no news
    /// as it ended before the client's first answer
    #[test]
    fn what_was_not_coming_and_came_is_told_of() {
        let key = SystemPath::new("/p");
        let (sender, events) = crossbeam::channel::unbounded();
        let collections = TestCollections::default();
        let found = || (Collected::Found(Found::default()), ran(key));
        let start = || {
            let [starting] = &collections
                .take_due(Instant::now(), &|_, _| false, true)
                .starting[..]
            else {
                panic!("one collection is due");
            };
            starting.generation
        };
        collections.schedule(key, Instant::now());
        collections.finish(key, start(), found(), &sender);
        let view = collections.view(key);
        assert_eq!(view.coming, None);
        assert!(!collections.answered_idle(key, view.settled));

        collections.schedule(key, Instant::now());
        assert!(collections.answered_idle(key, view.settled));
        collections.finish(key, start(), found(), &sender);
        assert_eq!(events.try_iter().count(), 0);
        assert!(collections.answered_idle(key, view.settled));
        assert!(!collections.answered_idle(key, collections.view(key).settled));
    }

    /// a collection `by/collectTests` waits for runs while the tests are read from the text, where
    /// no other does, outlives the tests being taken to the text, and has the request answered
    /// once it, or one that replaced it, has finished, or at once when its project goes. a
    /// request cancelled waits for nothing, and the server's ending answers it that the collection
    /// was ended
    #[test]
    fn a_requested_collection_runs_until_it_has_answered() {
        let key = SystemPath::new("/p");
        let (sender, events) = crossbeam::channel::unbounded();
        let answered = || -> Vec<String> {
            events
                .try_iter()
                .filter_map(|event| match event {
                    Event::Action(Action::AnswerCollectTests { id, .. }) => Some(id.to_string()),
                    Event::Action(Action::SendResponse(response)) => {
                        Some(format!("{} ended", response.id))
                    }
                    _ => None,
                })
                .collect()
        };
        let collections = TestCollections::default();
        let found = || (Collected::Found(Found::default()), ran(key));

        // while the tests are read from the text
        collections.schedule(key, Instant::now());
        let taken = collections
            .take_due(Instant::now(), &|_, _| false, false)
            .starting;
        assert!(taken.is_empty());
        collections.collect_now(
            vec![key.to_path_buf()],
            RequestId::from(1),
            Instant::now(),
            sender.clone(),
            false,
        );
        let taken = collections
            .take_due(Instant::now(), &|_, _| false, false)
            .starting;
        let [first] = &taken[..] else {
            panic!("the requested collection runs");
        };
        assert!(!collections.cancel_unrequested());
        assert!(collections.view(key).coming.is_some());

        // replaced by one a change asked for before it finished
        collections.schedule(key, Instant::now());
        let taken = collections
            .take_due(Instant::now(), &|_, _| false, true)
            .starting;
        let [second] = &taken[..] else {
            panic!("one collection is due");
        };
        collections.finish(key, first.generation, found(), &sender);
        assert!(answered().is_empty());
        assert!(!collections.cancel_unrequested());
        collections.finish(key, second.generation, found(), &sender);
        assert_eq!(answered(), ["1"]);

        // its project removed
        collections.collect_now(
            vec![key.to_path_buf()],
            RequestId::from(2),
            Instant::now(),
            sender.clone(),
            false,
        );
        collections.retain_projects(&BTreeSet::new());
        assert_eq!(answered(), ["2"]);

        // cancelled: while the session collects, its collection goes on, and while the tests are
        // read from the text, it ends with nothing waiting for it
        for (id, collects) in [(4, true), (5, false)] {
            collections.collect_now(
                vec![key.to_path_buf()],
                RequestId::from(id),
                Instant::now(),
                sender.clone(),
                collects,
            );
            let taken = collections
                .take_due(Instant::now(), &|_, _| false, collects)
                .starting;
            assert_eq!(taken.len(), 1);
            assert!(!collections.forget_request(&RequestId::from(id), collects));
            assert_eq!(collections.view(key).coming.is_some(), collects);
        }
        collections.schedule(key, Instant::now());
        assert!(
            collections
                .take_due(Instant::now(), &|_, _| false, false)
                .starting
                .is_empty()
        );
        assert!(answered().is_empty());

        // the server ending
        collections.collect_now(
            vec![key.to_path_buf()],
            RequestId::from(3),
            Instant::now(),
            sender,
            false,
        );
        collections.cancel_all();
        assert_eq!(answered(), ["3 ended"]);
    }

    /// pytest reports the paths below the project's root with the root's symbolic links resolved,
    /// and they are placed back below the root as the project has it
    #[cfg(unix)]
    #[test]
    fn a_path_pytest_resolved_is_the_project_s_own() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let real = directory.path().join("real");
        std::fs::create_dir(&real)?;
        let link = directory.path().join("link");
        std::os::unix::fs::symlink(&real, &link)?;
        let root = SystemPathBuf::from_path_buf(link).unwrap_or_else(|path| {
            panic!("a path of the system: {}", path.display());
        });
        let resolved = dunce::canonicalize(&real)?;

        let place = Place::new(&root);
        assert_eq!(
            place.of(&resolved.join("tests/test_a.py").to_string_lossy()),
            root.join("tests/test_a.py")
        );
        assert_eq!(
            place.of("/elsewhere/test_b.py"),
            SystemPathBuf::from("/elsewhere/test_b.py")
        );
        Ok(())
    }
}
