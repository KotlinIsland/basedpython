//! The side channel a `by` command line reaches a running server on.
//!
//! Exercised through a real server, because everything worth testing about it is about the
//! session: which database answers, what the editor's open buffers do to the answer, and
//! whether the configuration and environment the caller resolved are the ones the server did.
//! None of that exists in the library the handler calls.
//!
//! Requests are built out of a real cold [`ProjectDatabase`], the way the `by` command line
//! builds them, rather than by hand. That is the whole point of [`answers_what_a_cold_check
//!_would_have`]: a request assembled to suit the server would agree with the server about
//! anything, including the things it gets wrong.
//!
//! The server under test publishes itself into a temporary directory rather than the user's
//! own, so that a `by check` running elsewhere on this machine never finds it.

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use ruff_db::diagnostic::{DisplayDiagnosticConfig, ProgramIdentity};
use ruff_db::system::{OsSystem, SystemPath, TestSystem};
use ruff_ranged_value::{ValueSource, ValueSourceGuard};
use tempfile::TempDir;
use ty_project::{Db as _, ProjectDatabase, ProjectMetadata};
use ty_server::project_server::protocol;
use ty_server::project_server::protocol::{
    Answer, Build, CheckRequest, PROTOCOL, Payload, Refusal, Request, Response,
};
use ty_server::project_server::{client, discovery, environment};
use ty_server::{ClientOptions, DiagnosticMode};

use crate::{TestServer, TestServerBuilder};

/// A file whose one error is easy to recognise in rendered output.
const MAIN: &str = "def f() -> str:\n    return 42\n";

/// How long a test will wait for an answer.
///
/// Bounded so that a change which stops the server answering — a dropped request, a wedged
/// main loop — fails the suite rather than hanging it.
const TIMEOUT: Duration = Duration::from_secs(60);

/// Where a test server publishes itself: never the directory a real `by check` reads.
fn published(directory: &TempDir) -> &SystemPath {
    SystemPath::from_std_path(directory.path()).expect("a temporary directory to be utf-8")
}

/// A server holding `src`, reachable by a command line, checking the whole project.
///
/// Workspace diagnostics because that is the precondition: a server diagnosing only what is
/// open has not checked the project and refuses outright — see
/// [`refuses_while_checking_only_open_files`].
fn server(directory: &TempDir, files: &[(&SystemPath, &str)]) -> Result<TestServer> {
    let mut builder = TestServerBuilder::new()?
        .with_project_server(published(directory))
        .with_workspace(
            SystemPath::new("src"),
            Some(ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace)),
        )?;
    for (path, content) in files {
        builder = builder.with_file(path, content)?;
    }
    Ok(builder.build().wait_until_workspaces_are_initialized())
}

/// The database a `by check` in `project_root` would build for itself.
fn cold(project_root: &SystemPath) -> Result<ProjectDatabase> {
    cold_with(project_root, None)
}

/// The same, for a `by check` that was given flags.
///
/// The flags arrive as a layer over the configuration file, the way `--python-version` and
/// the rest do, rather than by editing the file: the layering is exactly what this has to
/// exercise.
fn cold_with(project_root: &SystemPath, overrides: Option<&str>) -> Result<ProjectDatabase> {
    // the same environment the server under test was given. an interpreter discovered out of
    // one process's environment and not the other's is a real disagreement, and one this
    // refuses over — see [`refuses_an_environment_it_does_not_share`] — so a test that wants
    // an answer has to stand where the server stands
    let system = TestSystem::new(OsSystem::new(project_root));
    system.clear_env_vars();

    let mut metadata = ProjectMetadata::discover(project_root, &system)?;
    metadata.apply_configuration_files(&system)?;
    if let Some(overrides) = overrides {
        // the same source a flag's value carries, which is what decides whether a range is
        // expected alongside it
        let _guard = ValueSourceGuard::new(ValueSource::Cli, false);
        metadata.set_override_options(serde_json::from_str(overrides)?);
    }

    let mut db = ProjectDatabase::fallible(metadata, system)?;
    db.set_checker(Arc::new(ty_ide::DjangoChecker));
    Ok(db)
}

/// The request that command line would send, resolved from its own database.
fn request_for(db: &ProjectDatabase) -> Result<CheckRequest> {
    let project = db.project();
    Ok(CheckRequest {
        project_root: project.root(db).to_path_buf(),
        working_directory: project.root(db).to_path_buf(),
        options: protocol::configuration(project.metadata(db).to_merged_options().options())?,
        environment: environment(db),
        force_exclude: project.force_exclude(db),
        verbose: project.verbose(db),
        color: false,
    })
}

/// One round trip on the side channel, bypassing the client so that a test can send something
/// a client never would.
///
/// Every response the main loop reaches is preceded by an acceptance, and this reads past it:
/// what these tests are about is the answer. [`takes_the_request_before_answering_it`] is where
/// the acceptance itself is asserted.
fn ask(
    directory: &TempDir,
    project_root: &SystemPath,
    request: impl FnOnce(&discovery::Record) -> Result<Request>,
) -> Result<Option<Response>> {
    match responses(directory, project_root, request)?.as_slice() {
        [] => Ok(None),
        [Response::Accepted, answered] | [answered] => Ok(Some(answered.clone())),
        several => anyhow::bail!("the server said {several:?}"),
    }
}

/// Everything one request is answered with, in order.
fn responses(
    directory: &TempDir,
    project_root: &SystemPath,
    request: impl FnOnce(&discovery::Record) -> Result<Request>,
) -> Result<Vec<Response>> {
    let candidates = discovery::candidates(published(directory), project_root);
    let Some(record) = candidates.first().map(|candidate| &candidate.record) else {
        anyhow::bail!("the server published no record covering `{project_root}`");
    };

    let mut connection = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, record.port)))?;
    connection.set_read_timeout(Some(TIMEOUT))?;
    connection.set_write_timeout(Some(TIMEOUT))?;

    let mut line = serde_json::to_vec(&request(record)?)?;
    line.push(b'\n');
    connection.write_all(&line)?;
    connection.flush()?;

    let mut answers = BufReader::new(&connection);
    let mut responses = Vec::new();
    loop {
        let mut response = String::new();
        answers.read_line(&mut response)?;
        if response.is_empty() {
            return Ok(responses);
        }

        let answer: Answer = serde_json::from_str(&response)?;
        // the caller has no way to know it is talking to the server unless the server proves
        // it read the record, so every test asserts it along the way
        assert_eq!(answer.token, record.token);

        let accepted = matches!(answer.response, Response::Accepted);
        responses.push(answer.response);
        if !accepted {
            return Ok(responses);
        }
    }
}

/// A well-formed request, which the tests below then spoil one field at a time.
fn check_request(record: &discovery::Record, db: &ProjectDatabase) -> Result<Request> {
    Ok(Request {
        protocol: PROTOCOL,
        token: record.token.clone(),
        client: record.build.clone(),
        payload: serde_json::to_value(Payload::Check(request_for(db)?))?,
    })
}

/// Asks the usual way, from a database built the way the command line builds one.
fn check(directory: &TempDir, db: &ProjectDatabase) -> Result<Option<Response>> {
    ask(directory, db.project().root(db), |record| {
        check_request(record, db)
    })
}

/// The claim the whole design rests on: what the server answers is what this process would
/// have produced on its own, character for character.
#[test]
fn answers_what_a_cold_check_would_have() -> Result<()> {
    let directory = TempDir::new()?;
    let server = server(
        &directory,
        &[
            (SystemPath::new("src/main.py"), MAIN),
            (
                SystemPath::new("src/other.py"),
                "import collections\n\nx: int = collections\n",
            ),
        ],
    )?;

    let db = cold(&server.file_path(SystemPath::new("src")))?;
    let Some(Response::Check(response)) = check(&directory, &db)? else {
        panic!("the server did not answer");
    };

    let diagnostics = db.check();
    let config = DisplayDiagnosticConfig::new(ProgramIdentity::BASEDPYTHON)
        .color(false)
        .context(0);
    let expected = db
        .project()
        .settings(&db)
        .terminal()
        .output_format
        .display(&db, &config, &diagnostics)
        .to_string();

    assert_eq!(response.rendered, expected);
    assert_eq!(response.diagnostics, diagnostics.len());
    assert!(response.human_readable);
    assert!(!response.empty_project);

    Ok(())
}

/// A binding a module's lowering would read in place of a runtime helper is reported from what
/// the transpiler refuses, which has to work on the thread a server answers on: a transpile that
/// builds a database of its own panics under one already attached.
#[test]
fn answers_with_a_helper_name_its_lowering_would_read() -> Result<()> {
    let directory = TempDir::new()?;
    let server = server(
        &directory,
        &[(
            SystemPath::new("src/main.by"),
            concat!(
                "def pick[T](items: list[T], i: int) -> T:\n",
                "    return items[i]\n",
                "\n",
                "xs: list[str] = [\"a\"]\n",
                "_soundness_check = 3\n",
                "print(pick(xs, 0))\n",
            ),
        )],
    )?;

    let db = cold(&server.file_path(SystemPath::new("src")))?;
    let Some(Response::Check(response)) = check(&directory, &db)? else {
        panic!("the server did not answer");
    };

    assert!(
        response.rendered.contains("transpile-refused")
            && response.rendered.contains("`_soundness_check`"),
        "{}",
        response.rendered
    );

    Ok(())
}

/// A caller waits on this channel instead of running the check itself, so it has to be able to
/// tell a server that is working from one that is never going to answer. Accepting a connection
/// cannot tell it — that happens on a thread of its own, and would happen just the same with the
/// main loop wedged. So the main loop says so itself, before it re-reads the file system and
/// before it checks anything.
#[test]
fn takes_the_request_before_answering_it() -> Result<()> {
    let directory = TempDir::new()?;
    let server = server(&directory, &[(SystemPath::new("src/main.py"), MAIN)])?;
    let db = cold(&server.file_path(SystemPath::new("src")))?;

    let said = responses(&directory, db.project().root(&db), |record| {
        check_request(record, &db)
    })?;

    assert!(
        matches!(said.as_slice(), [Response::Accepted, Response::Check(_)]),
        "the server said {said:?}"
    );

    Ok(())
}

/// A request the main loop never sees is answered without one: a listener that has already
/// decided it will not be answered has nothing to promise.
#[test]
fn does_not_take_a_request_it_refuses_out_of_hand() -> Result<()> {
    let directory = TempDir::new()?;
    let server = server(&directory, &[(SystemPath::new("src/main.py"), MAIN)])?;
    let db = cold(&server.file_path(SystemPath::new("src")))?;

    let said = responses(&directory, db.project().root(&db), |record| {
        Ok(Request {
            protocol: PROTOCOL + 1,
            ..check_request(record, &db)?
        })
    })?;

    assert!(
        matches!(
            said.as_slice(),
            [Response::Refused {
                reason: Refusal::Protocol { .. }
            }]
        ),
        "the server said {said:?}"
    );

    Ok(())
}

/// The whole point of asking is to be quicker than checking, so a server that has taken the
/// connection and then gone quiet has to be walked away from — and quickly. It is what a wedged
/// main loop looks like from the outside, and the caller cannot tell it apart from a busy one
/// except by being told.
///
/// Slow enough to notice if this stops working: what it used to cost was two minutes on a
/// project that checks cold in fifteen seconds.
#[test]
fn walks_away_from_a_server_that_does_not_take_the_request() -> Result<()> {
    let directory = TempDir::new()?;
    let project = TempDir::new()?;
    let project_root = SystemPath::from_std_path(project.path())
        .expect("a temporary directory to be utf-8")
        .to_path_buf();

    // accepted and then never read from, which is a listener thread that is doing its job
    // above a main loop that is not doing its own
    let silent = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
    let port = silent.local_addr()?.port();
    std::thread::spawn(move || {
        let _held: Vec<_> = silent.incoming().filter_map(Result::ok).collect();
    });

    let build = Build::current("a build both sides are");
    let record = discovery::Record {
        protocol: PROTOCOL,
        build: build.clone(),
        port,
        token: "0".repeat(64),
        roots: vec![project_root.clone()],
    };
    std::fs::write(
        directory.path().join("silent.json"),
        serde_json::to_vec(&record)?,
    )?;

    let asked = Instant::now();
    let answered = client::check(
        published(&directory),
        CheckRequest {
            project_root,
            working_directory: SystemPath::new(".").to_path_buf(),
            options: serde_json::Value::Null,
            environment: String::new(),
            force_exclude: false,
            verbose: false,
            color: false,
        },
        &build,
    );

    assert!(answered.is_none(), "a silent server answered");
    assert!(
        asked.elapsed() < TIMEOUT,
        "waited {:?} on a server that said nothing",
        asked.elapsed()
    );

    Ok(())
}

/// A change made behind the server's back is a change the answer has to include. The editor's
/// watcher is what feeds this session, and nothing tells it about a file written by a `git
/// checkout`, a code generator, or this test.
#[test]
fn answers_from_the_file_system_rather_than_from_the_watcher() -> Result<()> {
    let directory = TempDir::new()?;
    let server = server(&directory, &[(SystemPath::new("src/main.py"), MAIN)])?;
    let project_root = server.file_path(SystemPath::new("src"));

    // no `didChangeWatchedFiles`, because the test client is not watching anything
    std::fs::write(project_root.join("added.py").as_std_path(), "y: str = 1\n")?;

    let db = cold(&project_root)?;
    let Some(Response::Check(response)) = check(&directory, &db)? else {
        panic!("the server did not answer");
    };

    assert!(
        response.rendered.contains("added.py"),
        "the answer did not see a file written behind the server's back:\n{}",
        response.rendered
    );
    assert_eq!(response.diagnostics, db.check().len());

    Ok(())
}

/// A flag on the command line lands in the merged configuration, and moves what the check
/// reports. Comparing the configuration file alone would compare the one thing that could
/// never have differed.
#[test]
fn refuses_a_flag_that_changes_the_answer() -> Result<()> {
    let directory = TempDir::new()?;
    let server = server(&directory, &[(SystemPath::new("src/main.py"), MAIN)])?;

    let db = cold_with(
        &server.file_path(SystemPath::new("src")),
        Some(r#"{"rules": {"invalid-return-type": "ignore"}}"#),
    )?;

    let response = check(&directory, &db)?;
    assert!(
        matches!(
            response,
            Some(Response::Refused {
                reason: Refusal::Options { .. }
            })
        ),
        "expected a refusal over the configuration, got {response:?}"
    );

    Ok(())
}

/// Two processes that agree about every option can still be checking against different
/// site-packages: an environment is discovered as much as configured, and a server discovers
/// it from the editor's environment rather than the caller's shell.
#[test]
fn refuses_an_environment_it_does_not_share() -> Result<()> {
    let directory = TempDir::new()?;
    let server = server(&directory, &[(SystemPath::new("src/main.py"), MAIN)])?;
    let db = cold(&server.file_path(SystemPath::new("src")))?;

    let response = ask(&directory, db.project().root(&db), |record| {
        let mut request = request_for(&db)?;
        request.environment.push_str(" (somewhere else)");
        Ok(Request {
            protocol: PROTOCOL,
            token: record.token.clone(),
            client: record.build.clone(),
            payload: serde_json::to_value(Payload::Check(request))?,
        })
    })?;

    assert!(
        matches!(
            response,
            Some(Response::Refused {
                reason: Refusal::Environment { .. }
            })
        ),
        "expected a refusal over the environment, got {response:?}"
    );

    Ok(())
}

/// A verbose check adds a note to every diagnostic saying where its rule was turned on, and a
/// server's database never does. Refused rather than declined to ask, so that the reason is
/// in the log where somebody looking for it can find it.
#[test]
fn refuses_a_verbose_check() -> Result<()> {
    let directory = TempDir::new()?;
    let server = server(&directory, &[(SystemPath::new("src/main.py"), MAIN)])?;
    let db = cold(&server.file_path(SystemPath::new("src")))?;

    let response = ask(&directory, db.project().root(&db), |record| {
        let mut request = request_for(&db)?;
        request.verbose = true;
        Ok(Request {
            protocol: PROTOCOL,
            token: record.token.clone(),
            client: record.build.clone(),
            payload: serde_json::to_value(Payload::Check(request))?,
        })
    })?;

    assert!(
        matches!(
            response,
            Some(Response::Refused {
                reason: Refusal::Verbose
            })
        ),
        "expected a refusal over verbosity, got {response:?}"
    );

    Ok(())
}

/// The editor is holding text that is not in the file, so the server is checking a program
/// the caller cannot see.
#[test]
fn refuses_while_a_buffer_is_unsaved() -> Result<()> {
    let directory = TempDir::new()?;
    let main = SystemPath::new("src/main.py");
    let mut server = server(&directory, &[(main, MAIN)])?;

    server.open_text_document(main, "x: int = 1\n", 1);

    let db = cold(&server.file_path(SystemPath::new("src")))?;
    match check(&directory, &db)? {
        Some(Response::Refused {
            reason: Refusal::Unsaved { files },
        }) => assert_eq!(files, vec!["main.py".to_string()]),
        other => panic!("expected a refusal over the open buffer, got {other:?}"),
    }

    Ok(())
}

/// A notebook the editor is holding carries no text to compare against the file, because what
/// is on disk is a serialization whose formatting is the writer's choice. Refused, rather than
/// skipped for want of a way to compare it.
#[test]
fn refuses_while_a_notebook_is_open() -> Result<()> {
    let directory = TempDir::new()?;
    let notebook = SystemPath::new("src/notes.ipynb");
    let mut server = server(
        &directory,
        &[
            (SystemPath::new("src/main.py"), MAIN),
            (notebook, EMPTY_NOTEBOOK),
        ],
    )?;

    server.send_notification::<lsp_types::DidOpenNotebookDocumentNotification>(
        lsp_types::DidOpenNotebookDocumentParams {
            notebook_document: lsp_types::NotebookDocument {
                uri: server.file_uri(notebook),
                notebook_type: "jupyter-notebook".to_string(),
                version: 0,
                metadata: None,
                cells: Vec::new(),
            },
            cell_text_documents: Vec::new(),
        },
    );

    let db = cold(&server.file_path(SystemPath::new("src")))?;
    match check(&directory, &db)? {
        Some(Response::Refused {
            reason: Refusal::Unsaved { files },
        }) => assert_eq!(files, vec!["notes.ipynb".to_string()]),
        other => panic!("expected a refusal over the open notebook, got {other:?}"),
    }

    Ok(())
}

/// An open document that still matches its file is not a reason to refuse. Otherwise the
/// feature would be unavailable to anyone who had the project open, which is everyone it is
/// for.
#[test]
fn answers_while_a_buffer_is_open_and_saved() -> Result<()> {
    let directory = TempDir::new()?;
    let main = SystemPath::new("src/main.py");
    let mut server = server(&directory, &[(main, MAIN)])?;

    server.open_text_document(main, MAIN, 1);

    let db = cold(&server.file_path(SystemPath::new("src")))?;
    let response = check(&directory, &db)?;
    assert!(
        matches!(response, Some(Response::Check(_))),
        "an open, saved buffer should not stop the server answering, got {response:?}\nclient: {}",
        environment(&db)
    );

    Ok(())
}

/// The default editor setting diagnoses only what is open. A server in that mode has not
/// checked the project and must not answer as though it had.
#[test]
fn refuses_while_checking_only_open_files() -> Result<()> {
    let directory = TempDir::new()?;
    let server = TestServerBuilder::new()?
        .with_project_server(published(&directory))
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(SystemPath::new("src/main.py"), MAIN)?
        .build()
        .wait_until_workspaces_are_initialized();

    let db = cold(&server.file_path(SystemPath::new("src")))?;
    let response = check(&directory, &db)?;
    assert!(
        matches!(
            response,
            Some(Response::Refused {
                reason: Refusal::CheckMode
            })
        ),
        "expected a refusal over the check mode, got {response:?}"
    );

    Ok(())
}

/// a workspace folder the client adds after initialization is held like one given at it: a
/// command line in it finds the server and is answered, and the working directory the server
/// started in without folders is no longer published as held
#[test]
fn answers_for_a_folder_added_after_initialization() -> Result<()> {
    let directory = TempDir::new()?;
    let src = SystemPath::new("src");
    let mut server = TestServerBuilder::new()?
        .with_project_server(published(&directory))
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_current_directory(SystemPath::new("editor"))?
        .with_file(SystemPath::new("src/main.py"), MAIN)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.add_workspace_folder(src, None)?;
    server.change_workspace_folders([src], []);
    server = server.wait_until_workspaces_are_initialized();
    // a round trip, so that the main loop has taken in the configuration before the record is read
    server.workspace_diagnostic_request(None, None);

    assert!(
        discovery::candidates(published(&directory), &server.file_path("editor")).is_empty(),
        "the working directory is still published as held"
    );
    let db = cold(&server.file_path(src))?;
    let response = check(&directory, &db)?;
    assert!(
        matches!(response, Some(Response::Check(_))),
        "expected an answer, got {response:?}"
    );

    Ok(())
}

/// A server holds a database per workspace, and is asked about a project rather than about a
/// workspace. One it does not hold, it does not answer for.
#[test]
fn refuses_a_project_it_does_not_hold() -> Result<()> {
    let directory = TempDir::new()?;
    let server = server(&directory, &[(SystemPath::new("src/main.py"), MAIN)])?;
    let db = cold(&server.file_path(SystemPath::new("src")))?;

    let response = ask(&directory, db.project().root(&db), |record| {
        let mut request = request_for(&db)?;
        request.project_root = request.project_root.join("nested");
        Ok(Request {
            protocol: PROTOCOL,
            token: record.token.clone(),
            client: record.build.clone(),
            payload: serde_json::to_value(Payload::Check(request))?,
        })
    })?;

    assert!(
        matches!(
            response,
            Some(Response::Refused {
                reason: Refusal::UnknownProject
            })
        ),
        "expected a refusal over the project, got {response:?}"
    );

    Ok(())
}

/// Two builds of `by` disagree about a project's diagnostics as readily as they disagree
/// about anything else, and the caller asked for its own build's answer.
#[test]
fn refuses_a_different_build() -> Result<()> {
    let directory = TempDir::new()?;
    let server = server(&directory, &[(SystemPath::new("src/main.py"), MAIN)])?;
    let db = cold(&server.file_path(SystemPath::new("src")))?;

    let response = ask(&directory, db.project().root(&db), |record| {
        let mut request = check_request(record, &db)?;
        request.client.version = "0.0.0-not-this-one".to_owned();
        Ok(request)
    })?;

    assert!(
        matches!(
            response,
            Some(Response::Refused {
                reason: Refusal::Version { .. }
            })
        ),
        "expected a refusal over the build, got {response:?}"
    );

    Ok(())
}

/// Two builds of the same commit report the same version — which is the ordinary state of an
/// editor holding a server while its `by` is rebuilt — so the executable settles it.
#[test]
fn refuses_a_rebuild_of_the_same_version() -> Result<()> {
    let directory = TempDir::new()?;
    let server = server(&directory, &[(SystemPath::new("src/main.py"), MAIN)])?;
    let db = cold(&server.file_path(SystemPath::new("src")))?;

    let response = ask(&directory, db.project().root(&db), |record| {
        let mut request = check_request(record, &db)?;
        if let Some(executable) = request.client.executable.as_mut() {
            executable.modified += 1;
        }
        Ok(request)
    })?;

    assert!(
        matches!(
            response,
            Some(Response::Refused {
                reason: Refusal::Version { .. }
            })
        ),
        "expected a refusal over the executable, got {response:?}"
    );

    Ok(())
}

/// A protocol the server does not speak is said so, rather than left to fail to parse.
#[test]
fn refuses_a_protocol_it_does_not_speak() -> Result<()> {
    let directory = TempDir::new()?;
    let server = server(&directory, &[(SystemPath::new("src/main.py"), MAIN)])?;
    let db = cold(&server.file_path(SystemPath::new("src")))?;

    let response = ask(&directory, db.project().root(&db), |record| {
        let mut request = check_request(record, &db)?;
        request.protocol = PROTOCOL + 1;
        // a later protocol's payload is not this one's, and must not have to be
        request.payload = serde_json::json!({ "kind": "SomethingLater" });
        Ok(request)
    })?;

    assert!(
        matches!(
            response,
            Some(Response::Refused {
                reason: Refusal::Protocol { .. }
            })
        ),
        "expected a refusal over the protocol, got {response:?}"
    );

    Ok(())
}

/// The port is on loopback, which every user on this machine can reach; the token is what
/// makes reaching it depend on being able to read a file that only this user can.
#[test]
fn says_nothing_without_the_token() -> Result<()> {
    let directory = TempDir::new()?;
    let server = server(&directory, &[(SystemPath::new("src/main.py"), MAIN)])?;
    let db = cold(&server.file_path(SystemPath::new("src")))?;

    let response = ask(&directory, db.project().root(&db), |record| {
        let mut request = check_request(record, &db)?;
        request.token = "not the token".to_owned();
        Ok(request)
    })?;

    assert!(
        response.is_none(),
        "a request without the token was answered with {response:?}"
    );

    Ok(())
}

/// A record only rules a server *in*. Whether the database is really rooted there is the
/// server's to answer, but a server for an unrelated tree is not worth connecting to at all.
#[test]
fn a_record_is_found_only_from_inside_its_roots() -> Result<()> {
    let directory = TempDir::new()?;
    let server = server(&directory, &[(SystemPath::new("src/main.py"), MAIN)])?;
    let published = published(&directory);
    let project_root = server.file_path(SystemPath::new("src"));

    assert_eq!(discovery::candidates(published, &project_root).len(), 1);
    assert_eq!(
        discovery::candidates(published, &project_root.join("nested")).len(),
        1,
        "a directory inside a root is inside it"
    );
    assert_eq!(
        discovery::candidates(published, SystemPath::new("/somewhere/else")).len(),
        0
    );

    Ok(())
}

/// A record whose server has gone is taken away by whoever discovers that, or it would cost
/// every later `by check` a connection attempt for the life of the machine.
///
/// No server here at all: a record is a file, and this is about what happens to a file whose
/// process is not there any more.
#[test]
fn a_record_outlives_a_server_only_until_somebody_tries_it() -> Result<()> {
    let project = TempDir::new()?;
    let project_root = SystemPath::from_std_path(project.path())
        .unwrap()
        .to_path_buf();
    std::fs::write(project_root.join("main.py").as_std_path(), MAIN)?;

    let directory = TempDir::new()?;
    let published = published(&directory);
    let build = Build::current(ruff_db::program_version().unwrap_or("test"));

    // a port nothing is listening on: bound to learn a free number, then let go
    let port = std::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?
        .local_addr()?
        .port();
    std::fs::write(
        directory.path().join("stale.json"),
        serde_json::to_vec(&discovery::Record {
            protocol: PROTOCOL,
            build: build.clone(),
            port,
            token: "irrelevant".to_owned(),
            roots: vec![project_root.clone()],
        })?,
    )?;

    let db = cold(&project_root)?;
    assert_eq!(discovery::candidates(published, &project_root).len(), 1);
    assert!(
        ty_server::project_server::client::check(published, request_for(&db)?, &build).is_none(),
        "a record whose server is gone should not produce an answer"
    );
    assert_eq!(
        discovery::candidates(published, &project_root).len(),
        0,
        "the stale record should have been taken away"
    );

    Ok(())
}

/// The smallest notebook the server will accept as one.
const EMPTY_NOTEBOOK: &str = r#"{
 "cells": [],
 "metadata": {},
 "nbformat": 4,
 "nbformat_minor": 5
}"#;
