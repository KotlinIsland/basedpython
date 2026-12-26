//! `by/testItems` — the tests a run would collect.
//!
//! By default the tests are pytest's own collection, run in the background in by's own staging of
//! the project ([`crate::session::test_collection`]): no set of static rules matches what pytest's
//! configuration, its plugins and hooks such as `pytest_generate_tests` and
//! `pytest_collection_modifyitems` make of a project. A request never waits for a collection: it
//! answers from the last one, with `collecting` while another is coming, and the client is sent
//! `by/testItemsChanged` as one is asked for and once it has come. Before the first has come,
//! the files are read from the text. A file whose text differs from the text it was collected
//! from is marked `editedSinceCollected`, and still answered from what was collected.
//!
//! Collecting imports every test module, and importing a module runs whatever it does at the top
//! level, so in a workspace the client does not trust, when the client asks for it with
//! `testCollection: "static"`, and for a file django's runner runs the tests of, the answer is the
//! checker's static model of the collection instead, read from the live text, which executes
//! nothing ([`ty_python_semantic::collected_pytest_tests`], or the model of unittest's for a file
//! django's runner runs: [`ty_ide::collected_tests`] picks between them). A file is answered one
//! way or the other, never both, and says which as its `source`.
//!
//! A parametrized test has the cases pytest makes of it as children. In a static answer they are
//! read from its marks and fixtures by [`ty_python_semantic::pytest_test_cases`], and none are
//! listed where they cannot be known without running pytest.
//!
//! A standard `textDocument/documentSymbol` answer is not enough to derive this from: it lists
//! declarations, and which of them pytest collects depends on inheritance, constructors, fixtures
//! and `__test__` flags that only the checker can resolve.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use lsp_server::RequestId;
use lsp_types::{LspRequestMethod, MessageDirection, Range, Request, Uri};
use ruff_db::files::{File, system_path_to_file};
use ruff_db::parsed::parsed_module;
use ruff_db::source::{line_index, source_text};
use ruff_db::system::{SystemPath, SystemPathBuf};
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{
    Expr, ExprCall, HasNodeIndex, NodeIndex, PySourceType, Stmt, StmtClassDef, StmtFunctionDef,
};
use ruff_source_file::{LineIndex, OneIndexed};
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::FxHashMap;
use ty_ide::TestRunner;
use ty_project::{Db as _, ProjectDatabase};
use ty_python_semantic::{CollectedTest, Db as _, SemanticModel};

use crate::PositionEncoding;
use crate::document::ToRangeExt;
use crate::server::Action;
use crate::server::api::program_files::project_file;
use crate::server::api::traits::{
    BackgroundRequestHandler, RequestHandler, RetriableRequestHandler,
};
use crate::server::schedule::{BackgroundSchedule, Task};
use crate::session::client::Client;
use crate::session::test_collection::{
    Collected, CollectedFile, Found, Known, KnownFile, Node, NodeKind, ProjectView, SetsArgument,
    WrittenMark, WrittenSet, text_hash,
};
use crate::session::{Session, SessionSnapshot, TestCollection};
use crate::system::file_to_uri;

pub(crate) enum TestItemsRequest {}

impl Request for TestItemsRequest {
    type Params = TestItemsParams;
    type Result = TestItemsResponse;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/testItems");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// Where to look.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TestItemsParams {
    /// One file — its buffer when it is open. Absent for every file of every project.
    #[serde(default)]
    uri: Option<Uri>,
    /// Where to take the tests from, ahead of the client's `testCollection` setting: for a
    /// whole-project request, until a later one says otherwise, and for one file, only for that
    /// answer, but that asking for pytest's collection while the tests are read from the text
    /// moves them as a whole-project request would.
    #[serde(default)]
    test_collection: Option<TestCollection>,
}

/// The tests found, per file.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TestItemsResponse {
    /// For a request naming one file, that file, with an empty list when it holds no tests, and
    /// none when no project holds it. For a whole-project request, only the files that hold some,
    /// or that failed to collect.
    files: Vec<TestFile>,
    /// Whether a collection the answer is not from yet is due or running, after which the client
    /// is sent `by/testItemsChanged`.
    collecting: bool,
    /// Why pytest cannot collect the tests, which are then read from the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    collection_unavailable: Option<String>,
    /// What failed to collect that is no file's: a directory, or the whole run.
    errors: Vec<CollectionError>,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TestFile {
    uri: Uri,
    /// What runs the file's tests: `pytest`, or `django` for `manage.py test`, which collects only
    /// the items that are `unittest`.
    runner: String,
    /// The `manage.py` of the django project the file is in, whichever runs its tests. Absent for a
    /// file that is in none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manage: Option<Uri>,
    /// Where the tests are from: `pytest`'s collection, or `static`, read from the text.
    source: String,
    /// Whether the file's text differs from the text pytest collected it from: it has been edited
    /// since, and saved or not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    edited_since_collected: bool,
    /// The module-level classes and functions, in source order, or as pytest orders them.
    tests: Vec<TestItem>,
}

/// A test, a class tests are collected under, a case of a parametrized test, or an error.
#[derive(Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TestItem {
    /// The name pytest reports it under: for a case, the test's name with the case's id in
    /// brackets, `test_b[two]`; for an error, what failed to collect.
    name: String,
    /// `class`, `function`, `case` or `error`.
    kind: String,
    /// The `::`-separated names after the file in the item's pytest node id: `TestA::test_b`, and
    /// `TestA::test_b[two]` for a case. Absent for an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    /// The whole declaration; for a case, the parameter set it comes from, absent when it comes
    /// from more than one, from a fixture's `params`, or from a mark written in another file; for
    /// an error, the line it was raised at, or for one pytest raised applying a `parametrize`
    /// mark made in the file, the call that made the mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    range: Option<Range>,
    /// The name; for a case, the same as `range`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selection_range: Option<Range>,
    /// What the error was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    /// What the error was, in a line: of an error of pytest's collection, what pytest's short
    /// test summary shows of its report, or for a module that fails to import or to compile, or a
    /// `SyntaxError`, the line python writes the error as, and of one read from the text, the
    /// message. Absent where there is no such line, as for a module that skips outside a test.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    /// Collected as a `unittest.TestCase` method, into which pytest injects no fixtures.
    unittest: bool,
    /// The classes and tests collected under a class, and the cases of a parametrized test, in
    /// order. Empty for a test whose cases are not known, as for one pytest does not parametrize,
    /// for a case and for an error.
    children: Vec<TestItem>,
}

/// An error that is no file's.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CollectionError {
    message: String,
    /// The message in a line, where there is one: of a directory's error, as for an error item,
    /// of a usage error, the first line of pytest's error, and of an internal error, the line
    /// python writes its exception as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// The directory it is of, when it is of one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    uri: Option<Uri>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    range: Option<Range>,
}

pub(crate) struct TestItemsHandler;

impl RequestHandler for TestItemsHandler {
    type RequestType = TestItemsRequest;
}

impl BackgroundRequestHandler for TestItemsHandler {
    /// the answer alone: what is told of the tests follows the response, which
    /// [`Self::handle_request`] sends, and it is that which answers every request
    fn run(
        snapshot: &SessionSnapshot,
        _client: &Client,
        params: TestItemsParams,
    ) -> crate::server::Result<TestItemsResponse> {
        Ok(answer(snapshot, params).response)
    }

    /// answers, and then notes each collection the answer said was coming: the client is told
    /// once it has come, after the answer, however soon it comes, and of one that has become
    /// coming since the answer said none was. nothing is sent about the tests before the response
    /// to the request that caused it, or before the first answer, which is put together from the
    /// collections that have finished
    fn handle_request(
        id: &RequestId,
        snapshot: SessionSnapshot,
        client: &Client,
        params: TestItemsParams,
    ) {
        let answered = answer(&snapshot, params);
        answered.respond(id, &snapshot, client, |response| response);
    }
}

/// an answer, and what follows its response
pub(super) struct Answered {
    response: TestItemsResponse,
    /// what the answer says of the collections of each project it takes from pytest's collection
    coming: Vec<(SystemPathBuf, Said)>,
    /// whether the client is to be told to ask about the whole project again
    tell: bool,
}

/// what an answer says of the collections of a project
enum Said {
    /// the collection of this generation is coming
    Coming(u64),
    /// none is coming, and the answer is from the collection of this generation
    Idle(u64),
}

impl Said {
    /// what an answer from `source` says, when it is taken from pytest's collection
    fn of(source: &Source) -> Option<Said> {
        match source {
            Source::Pytest {
                coming: Some(generation),
                ..
            } => Some(Said::Coming(*generation)),
            Source::Pytest {
                coming: None,
                settled,
                ..
            } => Some(Said::Idle(*settled)),
            Source::Static => None,
        }
    }
}

impl Answered {
    /// the answer `response` of a request that asked for a collection of each project of `began`,
    /// whose `collecting` turned true as it did. the answer says so of the projects it is of, and
    /// the client is told of any other, as a request for one file asks for a collection of every
    /// project
    fn asked(
        response: TestItemsResponse,
        coming: Vec<(SystemPathBuf, Said)>,
        tell: bool,
        began: &[SystemPathBuf],
    ) -> Self {
        let unseen = began
            .iter()
            .any(|key| coming.iter().all(|(answered, _)| answered != key));
        Answered {
            response,
            coming,
            tell: tell || unseen,
        }
    }

    /// sends the response to the request `id`, which `wrap` makes of the answer, and then notes
    /// each collection the answer said was coming: the client is told once one has ended, after
    /// the answer, however soon it ends, and at once of a project the answer said none was coming
    /// for, when one has become coming since, or has come
    pub(super) fn respond<R: serde::Serialize>(
        self,
        id: &RequestId,
        snapshot: &SessionSnapshot,
        client: &Client,
        wrap: impl FnOnce(TestItemsResponse) -> R,
    ) {
        let Answered {
            response,
            coming,
            mut tell,
        } = self;
        client.respond(id, Ok(wrap(response)));
        let collections = snapshot.test_collections();
        collections.answered(Instant::now());
        for (key, said) in coming {
            tell |= match said {
                Said::Coming(generation) => collections.answered_coming(&key, generation),
                Said::Idle(settled) => collections.answered_idle(&key, settled),
            };
        }
        if tell {
            client.queue_action(Action::TestItemsChanged(None));
        }
    }
}

impl RetriableRequestHandler for TestItemsHandler {}

/// the answer to `params`
///
/// the tests are taken from where a whole-project request asks, or from where the client's
/// setting says when it does not say, and the server keeps them so until a whole-project request
/// asks otherwise: one that moves them to pytest's collection has every project collected again,
/// as nothing is collected while they are read from the text but what a `by/collectTests` waits
/// for, and one that moves them to the text ends every collection but those. a request for one
/// file answers it from where it asks, and moves nothing,
/// but for one that asks for pytest's collection while the tests are read from the text, which
/// moves them as a whole-project request would, since the file needs a collection
fn answer(snapshot: &SessionSnapshot, params: TestItemsParams) -> Answered {
    let encoding = snapshot.position_encoding();
    let collections = snapshot.test_collections();
    let trusted = snapshot.is_workspace_trusted();
    let setting = snapshot.global_settings().test_collection();
    let mut coming = Vec::new();
    let mut tell = false;
    let mut began = Vec::new();
    let moves = match (&params.uri, params.test_collection) {
        (None, requested) => Some(requested),
        (Some(_), Some(TestCollection::Pytest))
            if collections.wanted(setting) == TestCollection::Static =>
        {
            Some(Some(TestCollection::Pytest))
        }
        (Some(_), _) => None,
    };
    let wanted = match moves {
        Some(requested) => {
            let (before, wanted) = collections.request(requested, setting);
            if trusted && before != wanted {
                match wanted {
                    TestCollection::Pytest => {
                        for (key, _) in snapshot.projects_with_keys() {
                            if collections.schedule(key, Instant::now()) {
                                began.push(key.to_path_buf());
                            }
                        }
                    }
                    TestCollection::Static => tell |= collections.cancel_unrequested(),
                }
            }
            wanted
        }
        None => params
            .test_collection
            .unwrap_or_else(|| collections.wanted(setting)),
    };
    let pytest = trusted && wanted == TestCollection::Pytest;
    let mut source = |key: &SystemPath| -> Source {
        if !pytest {
            return Source::Static;
        }
        collections.ensure(key, Instant::now());
        let source = Source::of(collections.view(key));
        if let Some(said) = Said::of(&source) {
            coming.push((key.to_path_buf(), said));
        }
        source
    };

    let mut answer = Answer::default();
    if wanted == TestCollection::Pytest && !pytest {
        answer.collection_unavailable = Some(UNTRUSTED.to_owned());
    }
    if let Some(uri) = params.uri {
        // a file no project holds is no project's test file, and in no file of the answer
        let Some((key, db, file)) = held(snapshot, &uri) else {
            return Answered::asked(answer.into_response(), coming, tell, &began);
        };
        // read before the collection is looked at, which may finish meanwhile
        let read = test_items(db, file, encoding);
        let source = source(key);
        answer.note(&source);
        let test_file = file_alone(db, file, uri.clone(), read, &source, encoding);
        if let Some(found) = source.found() {
            answer.errors(found);
        }
        // what the client now knows of the file, which an edit of it is looked at against
        collections.answered_alone(
            uri.to_string(),
            snapshot.revision(),
            params.test_collection,
            known_file(db, file, &test_file, &source),
        );
        answer.files.push(test_file);
        return Answered::asked(answer.into_response(), coming, tell, &began);
    }

    let projects: Vec<_> = snapshot.projects_with_keys().collect();
    let known = every_file(&projects, encoding, &mut source, &mut answer);
    // what the client now knows of every file
    collections.answered_known(snapshot.revision(), known);
    Answered::asked(answer.into_response(), coming, tell, &began)
}

/// the answer to `by/collectTests` for the projects registered under `keys`, whose collections
/// have finished: every file of each, as a whole-project request answers it, from the last
/// collection of each project, wherever the tests are taken from otherwise, but for a workspace
/// the client does not trust, which is read from the text. `None` when none of them is a project
/// of the session any more
pub(super) fn collected_answer(
    snapshot: &SessionSnapshot,
    keys: &[SystemPathBuf],
) -> Option<Answered> {
    let projects: Vec<_> = snapshot
        .projects_with_keys()
        .filter(|(key, _)| keys.iter().any(|asked| asked.as_path() == *key))
        .collect();
    if projects.is_empty() {
        return None;
    }
    let collections = snapshot.test_collections();
    let trusted = snapshot.is_workspace_trusted();
    let mut coming = Vec::new();
    let mut source = |key: &SystemPath| -> Source {
        if !trusted {
            return Source::Static;
        }
        let source = Source::of(collections.view(key));
        if let Some(said) = Said::of(&source) {
            coming.push((key.to_path_buf(), said));
        }
        source
    };
    let mut answer = Answer::default();
    if !trusted {
        answer.collection_unavailable = Some(UNTRUSTED.to_owned());
    }
    // what the client knows, which an edit is looked at against, stays what `by/testItems` last
    // answered: while the tests are read from the text this answer is not what it answers, and
    // otherwise the news the collection ended, sent before this answer, has the client ask it
    every_file(
        &projects,
        snapshot.position_encoding(),
        &mut source,
        &mut answer,
    );
    Some(Answered {
        response: answer.into_response(),
        coming,
        tell: false,
    })
}

/// the project that holds the file of `uri`, as the session registers it, its database and the
/// file, `None` for a file no project holds
fn held<'a>(
    snapshot: &'a SessionSnapshot,
    uri: &Uri,
) -> Option<(&'a SystemPath, &'a ProjectDatabase, File)> {
    let (db, file) = project_file(snapshot, uri)?;
    let (key, _) = snapshot
        .projects_with_keys()
        .find(|(_, project)| std::ptr::eq(*project, db))?;
    Some((key, db, file))
}

/// `file`, as a request for it alone answers it, its tests from `source`, `read` being those read
/// from its text
fn file_alone(
    db: &ProjectDatabase,
    file: File,
    uri: Uri,
    read: Vec<TestItem>,
    source: &Source,
    encoding: PositionEncoding,
) -> TestFile {
    match (source.found(), ty_ide::test_runner(db, file)) {
        (Some(found), TestRunner::Pytest) => {
            let collected = file
                .path(db)
                .as_system_path()
                .and_then(|path| found.files.get(path));
            match collected {
                Some(collected) => pytest_file(db, file, uri, collected, read, encoding),
                None => TestFile {
                    runner: runner(db, file),
                    manage: manage(db, file),
                    uri,
                    source: PYTEST.to_owned(),
                    edited_since_collected: false,
                    tests: Vec::new(),
                },
            }
        }
        _ => TestFile {
            runner: runner(db, file),
            manage: manage(db, file),
            uri,
            source: STATIC.to_owned(),
            edited_since_collected: false,
            tests: static_tests(db, file, ty_ide::test_runner(db, file), read, encoding),
        },
    }
}

/// what an answer tells the client of `test_file`, `file` as it answers it from `source`
fn known_file(
    db: &ProjectDatabase,
    file: File,
    test_file: &TestFile,
    source: &Source,
) -> KnownFile {
    KnownFile {
        collection: source.collection().filter(|_| test_file.source == PYTEST),
        file: serde_json::to_value(test_file).unwrap_or_default(),
        text: text_hash(source_text(db, file).as_str()),
    }
}

/// puts every file of each of `projects`, by the roots the session registers them under, that
/// holds a test or failed to collect into `answer`, with the tests of each project from where
/// `source` says: pytest's files in the order of their first items, after the project's they are
/// of, and then the files read from the text by their uris. says what the answer tells the client
/// of each file
fn every_file(
    projects: &[(&SystemPath, &ProjectDatabase)],
    encoding: PositionEncoding,
    source: &mut dyn FnMut(&SystemPath) -> Source,
    answer: &mut Answer,
) -> Known {
    // the tests of every file are read before the collections are looked at, so the answer is
    // from the last collection that finished while they were read
    let mut read: Vec<FxHashMap<File, Vec<TestItem>>> = projects
        .iter()
        .map(|&(_, db)| {
            db.project()
                .files(db)
                .iter()
                .map(|file| (file, test_items(db, file, encoding)))
                .collect()
        })
        .collect();
    let sources: Vec<Source> = projects.iter().map(|&(key, _)| source(key)).collect();
    let mut collected_files = Vec::new();
    let mut read_files = Vec::new();
    for (((project, &(_, db)), source), read) in
        projects.iter().enumerate().zip(&sources).zip(&mut read)
    {
        let mut read = |file: File| {
            read.remove(&file)
                .unwrap_or_else(|| test_items(db, file, encoding))
        };
        answer.note(source);
        let found = source.found();
        if let Some(found) = found {
            for (path, collected) in &found.files {
                let Ok(file) = system_path_to_file(db, path) else {
                    continue;
                };
                if ty_ide::test_runner(db, file) == TestRunner::Django {
                    continue;
                }
                let Some(uri) = file_to_uri(db, file) else {
                    continue;
                };
                collected_files.push((
                    (project, collected.order),
                    pytest_file(db, file, uri, collected, read(file), encoding),
                    text_hash(source_text(db, file).as_str()),
                ));
            }
            answer.errors(found);
        }
        for file in &db.project().files(db) {
            let file_runner = ty_ide::test_runner(db, file);
            if found.is_some() && file_runner == TestRunner::Pytest {
                continue;
            }
            // a file a run of pytest given no path, from the project's root as the collection runs
            // it, does not collect is no test file of the project, though a request for it alone
            // answers it, as a run given its path collects it
            if file_runner == TestRunner::Pytest
                && !ty_python_semantic::pytest_run_may_collect(
                    db,
                    db.program_file(file),
                    db.project().root(db),
                )
            {
                continue;
            }
            let tests = static_tests(db, file, file_runner, read(file), encoding);
            if tests.is_empty() {
                continue;
            }
            let Some(uri) = file_to_uri(db, file) else {
                continue;
            };
            read_files.push((
                TestFile {
                    runner: file_runner.as_str().to_owned(),
                    manage: manage(db, file),
                    uri,
                    source: STATIC.to_owned(),
                    edited_since_collected: false,
                    tests,
                },
                text_hash(source_text(db, file).as_str()),
            ));
        }
    }
    collected_files.sort_by_key(|((project, order), _, _)| (*project, *order));
    read_files.sort_by(|(a, _), (b, _)| a.uri.as_str().cmp(b.uri.as_str()));
    let mut known = Known::new();
    let files = collected_files
        .into_iter()
        .map(|((project, _), file, text)| (sources[project].collection(), file, text))
        .chain(
            read_files
                .into_iter()
                .map(|(file, text)| (None, file, text)),
        );
    for (collection, file, text) in files {
        if let Ok(value) = serde_json::to_value(&file) {
            known.insert(
                file.uri.to_string(),
                KnownFile {
                    collection,
                    file: value,
                    text,
                },
            );
        }
        answer.files.push(file);
    }
    known
}

/// what a project's tests are taken from
enum Source {
    /// read from the text
    Static,
    /// pytest's collection: the last one, `None` before the first has finished, when the tests are
    /// read from the text, as they are when it could not collect them, the generation of the
    /// collection it is, and the generation of the one coming, if one is
    Pytest {
        result: Option<Arc<Collected>>,
        settled: u64,
        coming: Option<u64>,
    },
}

impl Source {
    fn of(view: ProjectView) -> Source {
        Source::Pytest {
            result: view.result,
            settled: view.settled,
            coming: view.coming,
        }
    }

    /// the generation of the collection the tests are pytest's from, when they are
    fn collection(&self) -> Option<u64> {
        match self {
            Source::Pytest { settled, .. } => self.found().map(|_| *settled),
            Source::Static => None,
        }
    }

    /// what pytest collected, when the tests are taken from its collection and one has finished
    fn found(&self) -> Option<&Found> {
        match self {
            Source::Pytest { result, .. } => match result.as_deref() {
                Some(Collected::Found(found)) => Some(found),
                Some(Collected::Unavailable(_)) | None => None,
            },
            Source::Static => None,
        }
    }

    /// why pytest could not collect the tests, when they are taken from its collection and the
    /// last one could not
    fn unavailable(&self) -> Option<&str> {
        match self {
            Source::Pytest { result, .. } => match result.as_deref() {
                Some(Collected::Unavailable(reason)) => Some(reason),
                Some(Collected::Found(_)) | None => None,
            },
            Source::Static => None,
        }
    }
}

/// the answer as it is put together
#[derive(Default)]
struct Answer {
    files: Vec<TestFile>,
    collecting: bool,
    collection_unavailable: Option<String>,
    errors: Vec<CollectionError>,
}

impl Answer {
    fn note(&mut self, source: &Source) {
        if let Source::Pytest { coming, .. } = source {
            self.collecting |= coming.is_some();
        }
        if let Some(reason) = source.unavailable() {
            self.collection_unavailable
                .get_or_insert_with(|| reason.to_owned());
        }
    }

    /// the errors of `found` that are no file's
    fn errors(&mut self, found: &Found) {
        for error in &found.errors {
            self.errors.push(CollectionError {
                message: error.message.clone(),
                summary: error.summary.clone(),
                name: error.name.clone(),
                uri: error
                    .path
                    .as_ref()
                    .and_then(|path| Uri::from_file_path(path.as_std_path()).ok()),
                range: None,
            });
        }
    }

    fn into_response(self) -> TestItemsResponse {
        TestItemsResponse {
            files: self.files,
            collecting: self.collecting,
            collection_unavailable: self.collection_unavailable,
            errors: self.errors,
        }
    }
}

/// `file`, its tests what pytest collected from it, where `read`, the tests read from its text, has
/// them. while the text is what pytest collected from, a class or a test is at the declaration
/// that starts on the line pytest has it at, and a case at the parameter set the collection says
/// it came from, or else the one the text has for it in that declaration. otherwise, and for an
/// item pytest has at no line of the file, each is at the declaration the text has for its node id
fn pytest_file(
    db: &ProjectDatabase,
    file: File,
    uri: Uri,
    collected: &CollectedFile,
    read: Vec<TestItem>,
    encoding: PositionEncoding,
) -> TestFile {
    let edited_since_collected = collected
        .text_hash
        .is_some_and(|hash| hash != text_hash(source_text(db, file).as_str()));
    let mut known = HashMap::new();
    declared_ranges(&read, &mut known);
    let places = Places {
        db,
        file,
        encoding,
        read,
        known,
        edited_since_collected,
        calls: OnceCell::new(),
    };
    TestFile {
        runner: runner(db, file),
        manage: manage(db, file),
        uri,
        source: PYTEST.to_owned(),
        edited_since_collected,
        tests: collected
            .nodes
            .iter()
            .map(|node| places.item(node, Cases::ById))
            .collect(),
    }
}

/// every item of `items`, by its id, with its ranges
fn declared_ranges(
    items: &[TestItem],
    known: &mut HashMap<String, (Option<Range>, Option<Range>)>,
) {
    for item in items {
        if let Some(id) = &item.id {
            known.insert(id.clone(), (item.range, item.selection_range));
        }
        declared_ranges(&item.children, known);
    }
}

/// the test of `items` declared at `range`, with the cases read from the text for it
fn read_test(items: &[TestItem], range: Range) -> Option<&TestItem> {
    items.iter().find_map(|item| {
        if item.kind == FUNCTION && item.range == Some(range) {
            Some(item)
        } else {
            read_test(&item.children, range)
        }
    })
}

/// where the cases of a test are in the text
#[derive(Clone, Copy)]
enum Cases<'a> {
    /// at the parameter sets the text has for their ids
    ById,
    /// at the parameter sets of this test the text has for their ids, or at none when the text
    /// has no test where pytest has it
    Of(Option<&'a TestItem>),
}

/// where the items pytest collected from a file are in its text
struct Places<'a> {
    db: &'a ProjectDatabase,
    file: File,
    encoding: PositionEncoding,
    /// the tests read from the text
    read: Vec<TestItem>,
    /// the ranges of each of them, by its id
    known: HashMap<String, (Option<Range>, Option<Range>)>,
    /// whether the text differs from what pytest collected from, whose lines it then may not have
    edited_since_collected: bool,
    /// the calls of the text, by where each is, once a case is looked for in one
    calls: OnceCell<FxHashMap<TextRange, WrittenCall>>,
}

impl Places<'_> {
    /// `node`, a case of a test whose cases are where `cases` says
    fn item(&self, node: &Node, cases: Cases<'_>) -> TestItem {
        let by_id = || node.id.as_ref().and_then(|id| self.known.get(id).copied());
        let (range, selection_range) = match node.kind {
            NodeKind::Error => {
                let range = node
                    .mark
                    .as_ref()
                    .and_then(|mark| self.mark_call(mark))
                    .and_then(|(range, _)| {
                        range
                            .to_lsp_range(self.db, self.file, self.encoding)
                            .map(|range| range.local_range())
                    })
                    .or_else(|| node.line.and_then(|line| self.line_range(line)));
                (range, range)
            }
            NodeKind::Case => match node
                .parameter_set
                .as_ref()
                .and_then(|set| self.written(set))
            {
                Some(range) => (Some(range), Some(range)),
                None => match cases {
                    Cases::ById => by_id(),
                    Cases::Of(test) => test.and_then(|test| {
                        test.children
                            .iter()
                            .find(|case| case.id == node.id)
                            .map(|case| (case.range, case.selection_range))
                    }),
                }
                .unwrap_or_default(),
            },
            NodeKind::Class | NodeKind::Function => match node.line {
                Some(line) if !self.edited_since_collected => self.declared_at(line),
                _ => by_id(),
            }
            .unwrap_or_default(),
        };
        let cases = match (node.kind, node.line) {
            (NodeKind::Function, Some(_)) if !self.edited_since_collected => {
                Cases::Of(range.and_then(|range| read_test(&self.read, range)))
            }
            _ => Cases::ById,
        };
        TestItem {
            name: node.name.clone(),
            kind: match node.kind {
                NodeKind::Class => CLASS,
                NodeKind::Function => FUNCTION,
                NodeKind::Case => CASE,
                NodeKind::Error => ERROR,
            }
            .to_owned(),
            id: node.id.clone(),
            range,
            selection_range,
            message: node.message.clone(),
            summary: node.summary.clone(),
            unittest: node.unittest,
            children: node
                .children
                .iter()
                .map(|child| self.item(child, cases))
                .collect(),
        }
    }

    /// where the parameter set `set` says is, while the text is what pytest collected from: the
    /// element at its index of the list or tuple display the call that wrote it gives as the
    /// argument it names, the call [`Self::mark_call`] finds
    fn written(&self, set: &WrittenSet) -> Option<Range> {
        let (_, call) = self.mark_call(&set.mark)?;
        let sets = match &set.argument {
            SetsArgument::Position(position) => call.positional.get(*position)?,
            SetsArgument::Keyword(name) => {
                &call.keywords.iter().find(|(keyword, _)| keyword == name)?.1
            }
        };
        sets.as_ref()?
            .get(set.index)?
            .to_lsp_range(self.db, self.file, self.encoding)
            .map(|range| range.local_range())
    }

    /// the call of the text that made the `parametrize` mark `mark`, with where it is, while the
    /// text is what pytest collected from: the call at the place `mark` says, where it is one of
    /// `pytest.mark.parametrize` given as many arguments by position as `mark` says and those by
    /// name it says, none of them starred, so that each argument of the call is one the mark was
    /// made with. the call is where python says it ran, which is the text only of a python
    /// source, not of the transpiled python of a `.by` module
    fn mark_call(&self, mark: &WrittenMark) -> Option<(TextRange, &WrittenCall)> {
        if self.edited_since_collected || self.file.source_type(self.db) != PySourceType::Python {
            return None;
        }
        let source = source_text(self.db, self.file);
        let index = line_index(self.db, self.file);
        let offset = |line: u32, column: u32| {
            let line = OneIndexed::new(usize::try_from(line).ok()?)?;
            if line.to_zero_indexed() >= index.line_count() {
                return None;
            }
            let offset = index.line_start(line, source.as_str()) + TextSize::new(column);
            (offset <= index.line_end(line, source.as_str())).then_some(offset)
        };
        let [line, column, end_line, end_column] = mark.call;
        let start = offset(line, column)?;
        let end = offset(end_line, end_column)?;
        if start > end {
            return None;
        }
        let program_file = self.db.program_file(self.file);
        let parsed = parsed_module(self.db, program_file.python_file(self.db)).load(self.db);
        let calls = self.calls.get_or_init(|| {
            let mut finder = Calls::default();
            finder.visit_body(parsed.suite());
            finder.calls
        });
        let range = TextRange::new(start, end);
        let call = calls.get(&range)?;
        let mut keywords: Vec<&str> = call
            .keywords
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        keywords.sort_unstable();
        if call.positional.len() != mark.positional || keywords != mark.keywords {
            return None;
        }
        // python says only which call ran the one that made the mark: one that calls the mark from
        // outside python, as `next(map(pytest.mark.parametrize, ...), ...)` does, is no call of it
        let Ok(Expr::Call(node)) = <&Expr>::try_from(parsed.get_by_index(call.node)) else {
            return None;
        };
        ty_python_semantic::parametrize_mark(&SemanticModel::new(self.db, program_file), node)?;
        Some((range, call))
    }

    /// the whole of the 0-based `line`, while the text is what pytest collected from
    fn line_range(&self, line: u32) -> Option<Range> {
        if self.edited_since_collected {
            return None;
        }
        let source = source_text(self.db, self.file);
        let index = line_index(self.db, self.file);
        let line = line_of(&index, line)?;
        let start = index.line_start(line, source.as_str());
        let end = index.line_end(line, source.as_str());
        TextRange::new(start, end)
            .to_lsp_range(self.db, self.file, self.encoding)
            .map(|range| range.local_range())
    }

    /// the whole and the name of the class or function declared, decorators included, from the
    /// 0-based `line`, at whatever depth: the one whose object pytest collected there, as at most
    /// one declaration starts on a line
    fn declared_at(&self, line: u32) -> Option<(Option<Range>, Option<Range>)> {
        let parsed = parsed_module(
            self.db,
            self.db.program_file(self.file).python_file(self.db),
        )
        .load(self.db);
        let index = line_index(self.db, self.file);
        let source = source_text(self.db, self.file);
        let line = line_of(&index, line)?;
        let mut finder = DeclarationAt {
            starts: index.line_start(line, source.as_str()),
            line_start: &|offset| index.line_start(index.line_index(offset), source.as_str()),
            found: None,
        };
        finder.visit_body(parsed.suite());
        let (full, focus) = finder.found?;
        let range = |range: TextRange| {
            range
                .to_lsp_range(self.db, self.file, self.encoding)
                .map(|range| range.local_range())
        };
        Some((range(full), range(focus)))
    }
}

/// the 0-based `line`, when the text has it: a line pytest has an item at need not be one of the
/// text, which may have changed since
fn line_of(index: &LineIndex, line: u32) -> Option<OneIndexed> {
    let line = usize::try_from(line).ok()?;
    (line < index.line_count()).then(|| OneIndexed::from_zero_indexed(line))
}

/// a call of the text no argument of which is starred, as the parameter sets a case came from are
/// read from one
struct WrittenCall {
    /// the call, among the nodes of the module
    node: NodeIndex,
    /// the elements of each argument given by position, where it is a list or tuple display that
    /// holds no starred element
    positional: Vec<Option<Vec<TextRange>>>,
    /// the name of each argument given by name, with its elements as for one given by position
    keywords: Vec<(String, Option<Vec<TextRange>>)>,
}

/// finds every call of the text no argument of which is starred, by where it is
#[derive(Default)]
struct Calls {
    calls: FxHashMap<TextRange, WrittenCall>,
}

impl<'a> Visitor<'a> for Calls {
    fn visit_expr(&mut self, expr: &'a Expr) {
        if let Expr::Call(ExprCall { arguments, .. }) = expr
            && !arguments.args.iter().any(Expr::is_starred_expr)
            && arguments
                .keywords
                .iter()
                .all(|keyword| keyword.arg.is_some())
        {
            let elements = |argument: &Expr| {
                let elements = match argument {
                    Expr::List(list) => &list.elts,
                    Expr::Tuple(tuple) => &tuple.elts,
                    _ => return None,
                };
                (!elements.iter().any(Expr::is_starred_expr))
                    .then(|| elements.iter().map(Ranged::range).collect())
            };
            self.calls.insert(
                expr.range(),
                WrittenCall {
                    node: expr.node_index().load(),
                    positional: arguments.args.iter().map(elements).collect(),
                    keywords: arguments
                        .keywords
                        .iter()
                        .filter_map(|keyword| {
                            Some((keyword.arg.as_ref()?.to_string(), elements(&keyword.value)))
                        })
                        .collect(),
                },
            );
        }
        visitor::walk_expr(self, expr);
    }
}

/// finds the class or function whose declaration starts on the line that starts at `starts`
struct DeclarationAt<'a> {
    starts: TextSize,
    /// where the line holding an offset starts
    line_start: &'a dyn Fn(TextSize) -> TextSize,
    /// the whole declaration and its name
    found: Option<(TextRange, TextRange)>,
}

impl<'a> StatementVisitor<'a> for DeclarationAt<'_> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if self.found.is_some() {
            return;
        }
        let name = match stmt {
            Stmt::FunctionDef(StmtFunctionDef { name, .. })
            | Stmt::ClassDef(StmtClassDef { name, .. }) => Some(name.range()),
            _ => None,
        };
        if let Some(name) = name
            && (self.line_start)(stmt.range().start()) == self.starts
        {
            self.found = Some((stmt.range(), name));
            return;
        }
        walk_stmt(self, stmt);
    }
}

fn runner(db: &ProjectDatabase, file: File) -> String {
    ty_ide::test_runner(db, file).as_str().to_owned()
}

fn manage(db: &ProjectDatabase, file: File) -> Option<Uri> {
    file_to_uri(db, ty_ide::enclosing_django_manage_script(db, file)?)
}

/// `tests`, the tests read from the text of `file`, whose tests `runner` runs, as a static answer
/// gives them: where the checker proves pytest fails to collect the module, an error in place of
/// every test, and where it proves pytest fails to collect a class, an error in place of the class,
/// after the rest, as pytest's collection has them
/// ([`ty_python_semantic::pytest_collection_errors`])
fn static_tests(
    db: &ProjectDatabase,
    file: File,
    runner: TestRunner,
    mut tests: Vec<TestItem>,
    encoding: PositionEncoding,
) -> Vec<TestItem> {
    if runner != TestRunner::Pytest {
        return tests;
    }
    for error in ty_python_semantic::pytest_collection_errors(db, db.program_file(file)) {
        let range = error.range.and_then(|range| {
            range
                .to_lsp_range(db, file, encoding)
                .map(|range| range.local_range())
        });
        let item = |name: String| TestItem {
            name,
            kind: ERROR.to_owned(),
            id: None,
            range,
            selection_range: range,
            message: Some(error.message.clone()),
            summary: Some(error.message.clone()),
            unittest: false,
            children: Vec::new(),
        };
        match error.classes.split_last() {
            Some((class, outer)) => {
                if let Some(item) = replace_class(&mut tests, outer, class, item(class.clone())) {
                    tests.push(item);
                }
            }
            None => {
                tests.clear();
                let path = file.path(db).as_str();
                tests.push(item(
                    path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned(),
                ));
            }
        }
    }
    tests
}

/// puts `error` in place of the class named `class` among `items`, where it is collected in the
/// classes named `outer`, outermost first, after the other items collected with it, or gives it
/// back when no class is collected there
fn replace_class(
    items: &mut Vec<TestItem>,
    outer: &[String],
    class: &str,
    error: TestItem,
) -> Option<TestItem> {
    let Some((first, rest)) = outer.split_first() else {
        items.retain(|item| !(item.kind == CLASS && item.name == class));
        items.push(error);
        return None;
    };
    match items
        .iter_mut()
        .find(|item| item.kind == CLASS && item.name == *first)
    {
        Some(item) => replace_class(&mut item.children, rest, class, error),
        None => Some(error),
    }
}

/// The tests in `file`, arranged under the classes they are collected in.
fn test_items(db: &ProjectDatabase, file: File, encoding: PositionEncoding) -> Vec<TestItem> {
    let range = |range: TextRange| {
        range
            .to_lsp_range(db, file, encoding)
            .map(|range| range.local_range())
    };
    let mut roots: Vec<TestItem> = Vec::new();
    for test in ty_ide::collected_tests(db, db.program_file(file)) {
        let cases = ty_python_semantic::pytest_test_cases(db, &test);
        let CollectedTest {
            binding: _,
            name,
            classes,
            full_range,
            focus_range,
            is_unittest,
        } = test;
        let mut siblings = &mut roots;
        let mut id = String::new();
        let mut placed = true;
        for class in classes {
            if !id.is_empty() {
                id.push_str("::");
            }
            id.push_str(&class.name);
            let (Some(class_range), Some(class_selection)) =
                (range(class.full_range), range(class.focus_range))
            else {
                placed = false;
                break;
            };
            let index = match siblings.iter().position(|item| {
                item.kind == CLASS
                    && item.name == class.name
                    && item.selection_range.as_ref() == Some(&class_selection)
            }) {
                Some(index) => index,
                None => {
                    siblings.push(TestItem {
                        name: class.name,
                        kind: CLASS.to_owned(),
                        id: Some(id.clone()),
                        range: Some(class_range),
                        selection_range: Some(class_selection),
                        message: None,
                        summary: None,
                        unittest: false,
                        children: Vec::new(),
                    });
                    siblings.len() - 1
                }
            };
            siblings = &mut siblings[index].children;
        }
        let (true, Some(test_range), Some(test_selection)) =
            (placed, range(full_range), range(focus_range))
        else {
            continue;
        };
        if !id.is_empty() {
            id.push_str("::");
        }
        id.push_str(&name);
        let children = cases
            .unwrap_or_default()
            .iter()
            .map(|case| {
                let suffix = case
                    .id
                    .as_ref()
                    .map(|case| format!("[{case}]"))
                    .unwrap_or_default();
                let range = case.range.and_then(range);
                TestItem {
                    name: format!("{name}{suffix}"),
                    kind: CASE.to_owned(),
                    id: Some(format!("{id}{suffix}")),
                    range,
                    selection_range: range,
                    message: None,
                    summary: None,
                    unittest: false,
                    children: Vec::new(),
                }
            })
            .collect();
        siblings.push(TestItem {
            name,
            kind: FUNCTION.to_owned(),
            id: Some(id),
            range: Some(test_range),
            selection_range: Some(test_selection),
            message: None,
            summary: None,
            unittest: is_unittest,
            children,
        });
    }
    roots
}

/// looks at whether an edit changed the answer since it was last looked at, and tells the client
/// when it did: the tests read from the text, and what pytest collected from a file whose text
/// now differs from the text it collected from, which is `editedSinceCollected` and at the
/// declarations the text has. an edit cancels it, and the change it is asks for it again
pub(in crate::server) fn check_edited_test_items() -> Task {
    Task::background(BackgroundSchedule::Worker, None, |session: &Session| {
        let snapshot = session.snapshot_session();
        Box::new(move |client| check_edits(&snapshot, client))
    })
}

fn check_edits(snapshot: &SessionSnapshot, client: &Client) {
    let collections = snapshot.test_collections();
    let answers = || {
        let whole = collections
            .knows_every_file()
            .then(|| known_answer(snapshot));
        (whole, files_alone(snapshot))
    };
    match ruff_db::panic::catch_unwind(answers) {
        Ok((whole, alone)) => {
            collections.replace_known(snapshot.revision(), whole, alone, client);
        }
        Err(error) if error.payload.downcast_ref::<salsa::Cancelled>().is_some() => {
            tracing::debug!("Looking at the tests for an edit was cancelled");
        }
        Err(error) => tracing::error!("Failed to look at the tests for an edit: {error}"),
    }
}

/// each file a request for it alone answered, as such a request, asking where that one did, would
/// answer it now, from the collections that have finished, without asking for one. a file no
/// project holds any more is nothing
fn files_alone(snapshot: &SessionSnapshot) -> Vec<(String, KnownFile)> {
    let collections = snapshot.test_collections();
    let trusted = snapshot.is_workspace_trusted();
    let setting = snapshot.global_settings().test_collection();
    let encoding = snapshot.position_encoding();
    collections
        .known_alone()
        .into_iter()
        .map(|(uri, asked)| {
            let known = uri.parse::<Uri>().ok().and_then(|uri| {
                let (key, db, file) = held(snapshot, &uri)?;
                let read = test_items(db, file, encoding);
                let wanted = asked.unwrap_or_else(|| collections.wanted(setting));
                let source = if trusted && wanted == TestCollection::Pytest {
                    Source::of(collections.view(key))
                } else {
                    Source::Static
                };
                let test_file = file_alone(db, file, uri, read, &source, encoding);
                Some(known_file(db, file, &test_file, &source))
            });
            let nothing = || KnownFile {
                collection: None,
                file: serde_json::Value::Null,
                text: 0,
            };
            (uri, known.unwrap_or_else(nothing))
        })
        .collect()
}

/// every file a whole-project request would answer now, from the collections that have finished,
/// without asking for one
fn known_answer(snapshot: &SessionSnapshot) -> Known {
    let collections = snapshot.test_collections();
    let pytest = snapshot.is_workspace_trusted()
        && collections.wanted(snapshot.global_settings().test_collection())
            == TestCollection::Pytest;
    let projects: Vec<_> = snapshot.projects_with_keys().collect();
    every_file(
        &projects,
        snapshot.position_encoding(),
        &mut |key| {
            if pytest {
                Source::of(collections.view(key))
            } else {
                Source::Static
            }
        },
        &mut Answer::default(),
    )
}

const CLASS: &str = "class";
const FUNCTION: &str = "function";
const CASE: &str = "case";
const ERROR: &str = "error";
const PYTEST: &str = "pytest";
/// why the tests of a workspace the client does not trust are read from the text
pub(super) const UNTRUSTED: &str =
    "the workspace is not trusted, and collecting its tests would run its code";
const STATIC: &str = "static";

#[cfg(test)]
mod tests {
    use super::*;

    /// Both forms a client sends: one file, and the whole project, each with or without where to
    /// take the tests from
    #[test]
    fn the_params_a_client_sends_parse() {
        let one: TestItemsParams = serde_json::from_str(r#"{"uri":"file:///p/test_a.by"}"#)
            .expect("a client names a file");
        assert_eq!(one.uri.expect("a uri").as_str(), "file:///p/test_a.by");
        let all: TestItemsParams = serde_json::from_str("{}").expect("a client names nothing");
        assert!(all.uri.is_none());
        let source: TestItemsParams = serde_json::from_str(r#"{"testCollection":"static"}"#)
            .expect("a client says where to take the tests from");
        assert_eq!(source.test_collection, Some(TestCollection::Static));
        assert!(serde_json::from_str::<TestItemsParams>(r#"{"other":1}"#).is_err());
    }
}
