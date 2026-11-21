//! `by/retranspile` — the `.by` modules of a program `by run` runs, saved since it started,
//! transpiled again into its run directory
//!
//! the sibling of `by/transpileForBuild`, for a program run in place rather than out of a tree a
//! build wrote. a program run in place imports each `.by` module from its transpile in the run
//! cache, and a debugger reloading a saved module into it needs that module transpiled again as
//! the run transpiled the rest. `by retranspile RUN_DIR FILE…` does that, and this request does what it
//! does, through the one function both call, [`by_stage::retranspile::retranspile`], so an
//! editor gets the answer without starting `by` itself
//!
//! ## it reads the run, not the editor
//!
//! the module is checked as `by run` checked the program, with the gate `by run` uses: with the
//! configuration, the python environment and the `PYTHONPATH` the run recorded in its directory,
//! out of the project as it is on disk. so the answer is not the server's project database's, and
//! does not depend on the environment the server was started in: it is the one `by retranspile`
//! gives, whoever asks. a buffer the editor has not saved is not what the program would load, so
//! it is not what is transpiled
//!
//! ## it writes the transpile, not the map
//!
//! the transpile goes into the run directory's `retranspiled/`, named for what it holds, where
//! nothing the program runs reads it until it is told to, and the answer is what the program
//! needs to be told: where the transpile is and its `.by` lines, as the map's tables spell an
//! entry. the client hands the answer to the debugger, which puts the entry in the program's map
//! as the program would itself

use std::path::PathBuf;

use by_stage::retranspile::{Retranspile, retranspile};
use lsp_types::{LspRequestMethod, MessageDirection, Request, TextDocumentIdentifier};

use super::detached_transpile::transpile_detached;
use crate::document::DocumentKey;
use crate::server::api::traits::{
    BackgroundRequestHandler, RequestHandler, RetriableRequestHandler,
};
use crate::session::SessionSnapshot;
use crate::session::client::Client;

/// the request a client sends to reload a saved module into a program run in place
pub(crate) enum RetranspileRequest {}

impl Request for RetranspileRequest {
    type Params = RetranspileParams;
    /// one answer for each of the documents, in their order, each as `by retranspile` prints it
    type Result = Vec<Retranspile>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/retranspile");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// what the client knows: which modules were saved, and which run is running
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RetranspileParams {
    /// the saved `.by` modules, each read from disk
    text_documents: Vec<TextDocumentIdentifier>,

    /// the run directory the program runs out of, in the run cache
    ///
    /// whatever started the program knows it, from the runner's own path, and the server cannot.
    /// it is not trusted on the strength of being sent: its `_by_run.json` has to say it was
    /// written by this same `by`, or every module is refused
    run_directory: PathBuf,
}

pub(crate) struct RetranspileRequestHandler;

impl RequestHandler for RetranspileRequestHandler {
    type RequestType = RetranspileRequest;
}

impl BackgroundRequestHandler for RetranspileRequestHandler {
    fn run(
        snapshot: &SessionSnapshot,
        _client: &Client,
        params: RetranspileParams,
    ) -> crate::server::Result<Vec<Retranspile>> {
        let RetranspileParams {
            text_documents,
            run_directory,
        } = params;
        // each document's file, or the uri of one that is no file, which is named as it was sent
        let named: Vec<Result<PathBuf, &str>> = text_documents
            .iter()
            .map(|document| {
                DocumentKey::from_uri(&document.uri)
                    .file_path()
                    .map(|path| path.clone().into_std_path_buf())
                    .ok_or(document.uri.as_str())
            })
            .collect();
        let refuse_all = |reason: &str| {
            named
                .iter()
                .map(|named| {
                    let source = match named {
                        Ok(path) => path.clone(),
                        Err(uri) => PathBuf::from(uri),
                    };
                    Retranspile::refused(source, reason.to_owned())
                })
                .collect()
        };

        // reading the project as `by run` reads it runs what `by run` runs: `git`, for the
        // stamps a module is transpiled with, and whatever reads the environment
        if !snapshot.is_workspace_trusted() {
            return Ok(refuse_all(
                "transpiling a module again runs what `by run` runs to read the project, \
                 which is not run in an untrusted workspace",
            ));
        }
        // an untitled buffer or a notebook cell is no module the program imports, and a reload is
        // one gesture over every module of it, refused together as `by/transpileForBuild` refuses
        // its set
        let files = match named.iter().cloned().collect::<Result<Vec<_>, _>>() {
            Ok(files) => files,
            Err(uri) => {
                return Ok(refuse_all(&format!(
                    "`{uri}` is not a file on disk, so the program was transpiled from no such \
                     module"
                )));
            }
        };

        // on a thread of its own, see [`super::detached_transpile`]: the transpile builds databases
        // of its own, which cannot be attached on a thread that has one attached already
        let Ok(answered) = transpile_detached(move || retranspile(&run_directory, &files)) else {
            return Ok(refuse_all(
                "the transpiler panicked while transpiling these modules again",
            ));
        };
        match answered {
            // a module whose source does not parse is no transpile to swap into the program, and is
            // refused for the parser's error, as one the program does not check with is
            Ok(answers) => Ok(answers
                .into_iter()
                .map(Retranspile::refusing_unparsed)
                .collect()),
            // the operation failing rather than refusing: the run's record could not be read, a
            // transpile could not be written. a client has one shape to read, so it is answered
            // as a refusal of each module, with the error's own sentence
            Err(error) => Ok(refuse_all(&format!("{error:#}"))),
        }
    }
}

/// answered against the run, not the server's database, so an edit in the editor does not cancel
/// it
impl RetriableRequestHandler for RetranspileRequestHandler {}
