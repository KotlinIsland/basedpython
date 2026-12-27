//! ## The Ruff Language Server

use std::num::NonZeroUsize;

use anyhow::Context as _;
use edit::DocumentKey;
pub use logging::{LogLevel, init_logging};
use lsp_types::CodeActionKind;
pub use server::{ConnectionInitializer, Server};
use session::{ClientOptions, Session};

pub use edit::{PositionEncoding, TextDocument};
pub use open_document::{DocumentClient, DocumentText, FormatSettings, OpenDocument};

mod edit;
mod fix;
mod format;
mod lint;
mod logging;
mod open_document;
mod resolve;
mod server;
mod session;
mod workspace;

const SERVER_NAME: &str = "ruff";

/// What a server calls the linter in what it answers.
#[derive(Debug)]
pub(crate) struct ToolNames {
    /// The `source` of its diagnostics, which its code actions are named after too.
    diagnostic: &'static str,
    fix_all: CodeActionKind,
    organize_imports: CodeActionKind,
    optimize_imports: CodeActionKind,
    format_and_organize_imports: CodeActionKind,
    format_and_optimize_imports: CodeActionKind,
    notebook_fix_all: CodeActionKind,
    notebook_organize_imports: CodeActionKind,
}

static RUFF: ToolNames = ToolNames {
    diagnostic: "ruff",
    fix_all: CodeActionKind::new("source.fixAll.ruff"),
    organize_imports: CodeActionKind::new("source.organizeImports.ruff"),
    optimize_imports: CodeActionKind::new("source.optimizeImports.ruff"),
    format_and_organize_imports: CodeActionKind::new("source.formatAndOrganizeImports.ruff"),
    format_and_optimize_imports: CodeActionKind::new("source.formatAndOptimizeImports.ruff"),
    notebook_fix_all: CodeActionKind::new("notebook.source.fixAll.ruff"),
    notebook_organize_imports: CodeActionKind::new("notebook.source.organizeImports.ruff"),
};

pub(crate) static BY: ToolNames = ToolNames {
    diagnostic: "by lint",
    fix_all: CodeActionKind::new("source.fixAll.by"),
    organize_imports: CodeActionKind::new("source.organizeImports.by"),
    optimize_imports: CodeActionKind::new("source.optimizeImports.by"),
    format_and_organize_imports: CodeActionKind::new("source.formatAndOrganizeImports.by"),
    format_and_optimize_imports: CodeActionKind::new("source.formatAndOptimizeImports.by"),
    notebook_fix_all: CodeActionKind::new("notebook.source.fixAll.by"),
    notebook_organize_imports: CodeActionKind::new("notebook.source.organizeImports.by"),
};

/// A common result type used in most cases where a
/// result type is needed.
pub(crate) type Result<T> = anyhow::Result<T>;

/// Whether the server may execute code from the workspace.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WorkspaceTrust {
    Trusted,
    Untrusted,
}

fn version() -> &'static str {
    ruff_linter::VERSION
}

pub fn run(preview: Option<bool>, workspace_trust: WorkspaceTrust) -> Result<()> {
    let four = NonZeroUsize::new(4).unwrap();

    // by default, we set the number of worker threads to `num_cpus`, with a maximum of 4.
    let worker_threads = std::thread::available_parallelism()
        .unwrap_or(four)
        .min(four);

    let (connection, io_threads) = ConnectionInitializer::stdio();

    let server_result = Server::new(worker_threads, connection, preview, workspace_trust, false)
        .context("Failed to start server")?
        .run();

    let io_result = io_threads.join();

    let result = match (server_result, io_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(server), Err(io)) => Err(server).context(format!("IO thread error: {io}")),
        (Err(server), _) => Err(server),
        (_, Err(io)) => Err(io).context("IO thread error"),
    };

    if let Err(err) = result.as_ref() {
        tracing::warn!("Server shut down with an error: {err}");
    } else {
        tracing::info!("Server shut down");
    }

    result
}
