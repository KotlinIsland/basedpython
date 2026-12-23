//! `by/djangoStructure` — a django project as django sees it, for an editor's django structure
//! view
//!
//! each settings module with the apps it installs, in their order, and per app its models with
//! their fields and relations, admin classes, views, forms, serializers, signal receivers and
//! management commands, read through what the code means: see [`ty_ide::django_structure`].
//! asked of every project in the session, as `by/endpoints` is. `null` where no project has a
//! settings module

use std::ffi::OsString;
use std::fmt::Write as _;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use by_stage::answer_store::AnswerStore;
use lsp_server::RequestId;
use lsp_types::{LspRequestMethod, MessageDirection, Range, Request, Uri};
use ruff_db::Db as _;
use ruff_db::system::System;
use salsa::Database as _;
use ty_ide::{
    DjangoAdminStructure, DjangoAppStructure, DjangoCommandStructure, DjangoDatabaseStructure,
    DjangoFieldStructure, DjangoModelStructure, DjangoProjectStructure, DjangoReceiverStructure,
    DjangoRelationStructure, DjangoViewStructure, StructureSymbol, django_structure,
};
use ty_project::parallel::CancellationScope;
use ty_project::{Db as _, ProjectDatabase};
use ty_python_semantic::{
    ANALYSIS_ENVIRONMENT_VARIABLES, type_function_runs, type_functions_unanswered,
};

use crate::Db;
use crate::PositionEncoding;
use crate::document::ToLink;
use crate::server::api::traits::{
    BackgroundRequestHandler, RequestHandler, RetriableRequestHandler,
};
use crate::server::main_loop::Action;
use crate::server::schedule::{BackgroundSchedule, Task};
use crate::session::client::Client;
use crate::session::{Session, SessionSnapshot};
use crate::system::LSPSystem;

pub(crate) enum DjangoStructureRequest {}

impl Request for DjangoStructureRequest {
    type Params = Option<DjangoStructureParams>;
    type Result = Option<DjangoStructure>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/djangoStructure");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// nothing: the answer is every project's
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::empty_structs_with_brackets,
    reason = "the brackets make it the empty object a client sends, which a unit struct is not"
)]
pub(crate) struct DjangoStructureParams {}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct DjangoStructure {
    projects: Vec<Project>,
}

/// a declaration, as `by/endpoints` names one
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Symbol {
    name: String,
    uri: Uri,
    /// the whole declaration
    range: Range,
    /// its name
    selection_range: Range,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct Project {
    settings: Symbol,
    #[serde(skip_serializing_if = "Option::is_none")]
    urlconf: Option<Symbol>,
    #[serde(skip_serializing_if = "Option::is_none")]
    manage: Option<Symbol>,
    apps: Vec<App>,
    commands: Vec<Command>,
    databases: Vec<Database>,
    /// the settings whose value can't be told in full: what is read from one may be missing
    /// some of it. left out where every setting read could be
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    undecided: Vec<String>,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct App {
    label: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    config: Option<Symbol>,
    #[serde(skip_serializing_if = "Option::is_none")]
    module: Option<Symbol>,
    external: bool,
    models: Vec<Model>,
    admins: Vec<Admin>,
    views: Vec<View>,
    forms: Vec<Symbol>,
    serializers: Vec<Symbol>,
    receivers: Vec<Receiver>,
    commands: Vec<Symbol>,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Model {
    symbol: Symbol,
    /// left out where whether django makes it abstract can't be told
    #[serde(rename = "abstract", skip_serializing_if = "Option::is_none")]
    is_abstract: Option<bool>,
    /// left out where whether it is a proxy can't be told
    #[serde(skip_serializing_if = "Option::is_none")]
    proxy: Option<bool>,
    fields: Vec<Field>,
    admins: Vec<Symbol>,
    /// left out where a registration that can't be read may register it
    #[serde(skip_serializing_if = "Option::is_none")]
    in_admin: Option<bool>,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Field {
    symbol: Symbol,
    kind: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    type_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inherited_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relation: Option<Relation>,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Relation {
    kind: String,
    target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_symbol: Option<Symbol>,
    #[serde(skip_serializing_if = "Option::is_none")]
    related_name: Option<String>,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct Admin {
    symbol: Symbol,
    models: Vec<String>,
    /// left out where a registration that could not be read may register it
    #[serde(skip_serializing_if = "Option::is_none")]
    registered: Option<bool>,
    inline: bool,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct View {
    symbol: Symbol,
    kind: String,
    routes: Vec<String>,
    /// left out where which templates it renders can't be told
    #[serde(skip_serializing_if = "Option::is_none")]
    templates: Option<Vec<Symbol>>,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct Receiver {
    symbol: Symbol,
    signal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    sender: Option<String>,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct Command {
    name: String,
    app: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    help: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    symbol: Option<Symbol>,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct Database {
    alias: String,
    engine: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    port: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    symbol: Option<Symbol>,
}

pub(crate) struct DjangoStructureHandler;

impl RequestHandler for DjangoStructureHandler {
    type RequestType = DjangoStructureRequest;
}

impl BackgroundRequestHandler for DjangoStructureHandler {
    fn run(
        snapshot: &SessionSnapshot,
        client: &Client,
        _params: Option<DjangoStructureParams>,
    ) -> crate::server::Result<Option<DjangoStructure>> {
        Ok(answer(snapshot, client).structure)
    }

    fn handle_request(
        id: &RequestId,
        snapshot: SessionSnapshot,
        client: &Client,
        _params: Option<DjangoStructureParams>,
    ) {
        let answered = answer(&snapshot, client);
        client.respond(id, Ok(answered.structure));
        keep_live_answers(snapshot, answered.live);
    }
}

/// what a request is answered with, and each project's structure the session's own database
/// worked out, rendered, by the database's index in the snapshot, for [`keep_live_answers`]
struct Answered {
    structure: Option<DjangoStructure>,
    live: Vec<(usize, String)>,
}

/// the structure of every project of the session
///
/// a project's database that has worked the structure out works it out again, reusing all an
/// edit left standing. one that has not starts working it out in the background, and the
/// request is answered with what an earlier server kept, while everything it read holds; or, for
/// the first request of the project, from a frozen copy of the database, which works the
/// structure out several times faster than the database itself, which records what each query
/// read so that it can follow edits; or, for any later request, from the database itself, sharing
/// what the background work has worked out so far
fn answer(snapshot: &SessionSnapshot, client: &Client) -> Answered {
    let encoding = snapshot.position_encoding();
    if snapshot
        .projects_with_django_structure()
        .any(|(_, warmth)| !warmth.is_warm())
    {
        client.queue_action(Action::WarmDjangoStructure);
    }
    let keeps_live_answers = keeps_live_answers(snapshot);
    let mut projects = Vec::new();
    let mut live = Vec::new();
    for (index, (db, warmth)) in snapshot.projects_with_django_structure().enumerate() {
        if !warmth.is_warm() {
            if let Some(kept) = kept_answer(snapshot, db, encoding) {
                projects.extend(kept);
                continue;
            }
            if let Some(claim) = warmth.claim_frozen_copy()
                && let Some(answer) = frozen_answer(snapshot, db, encoding)
            {
                claim.keep();
                projects.extend(answer);
                continue;
            }
        }
        let answer = worked_out(db, encoding);
        warmth.mark_warm();
        if keeps_live_answers && let Ok(rendered) = serde_json::to_string(&answer) {
            live.push((index, rendered));
        }
        projects.extend(answer);
    }
    Answered {
        structure: (!projects.is_empty()).then_some(DjangoStructure { projects }),
        live,
    }
}

/// the structure of `db`'s projects, worked out in `db`
fn worked_out(db: &ProjectDatabase, encoding: PositionEncoding) -> Vec<Project> {
    let links = Links { db, encoding };
    django_structure(db)
        .into_iter()
        .filter_map(|project| links.project(project))
        .collect()
}

/// the store of the answers kept for `db`'s project, `None` where the session keeps none
fn answer_store(snapshot: &SessionSnapshot, db: &ProjectDatabase) -> Option<AnswerStore> {
    snapshot
        .answer_directory()
        .map(|directory| AnswerStore::new(directory, db.project().root(db).as_std_path()))
}

/// the structure of `live`'s projects an earlier server kept, while everything it was worked out
/// from holds as `live` reads it
fn kept_answer(
    snapshot: &SessionSnapshot,
    live: &ProjectDatabase,
    encoding: PositionEncoding,
) -> Option<Vec<Project>> {
    let key = answer_key(live, encoding)?;
    let answer = answer_store(snapshot, live)?.answer(&key, live.system())?;
    let projects = serde_json::from_str(&answer).ok()?;
    tracing::debug!("Gave the django structure a server kept");
    Some(projects)
}

/// the structure of `live`'s projects worked out in a frozen copy of `live`, then kept for a later
/// server. `None` where `live` can't be copied
fn frozen_answer(
    snapshot: &SessionSnapshot,
    live: &ProjectDatabase,
    encoding: PositionEncoding,
) -> Option<Vec<Project>> {
    // the copy reads the open documents as they are now, through a system of its own: the
    // session's index stays the session's to take back for an edit
    let frozen = live
        .system()
        .as_any()
        .downcast_ref::<LSPSystem>()
        .and_then(LSPSystem::detached)
        .and_then(|system| live.frozen_copy(system))?;
    if let Some(scope) = CancellationScope::current() {
        scope.register(&frozen);
    }
    let counted = counted_type_functions();
    let started = Instant::now();
    let projects = following_edits(snapshot, &frozen, || worked_out(&frozen, encoding));
    tracing::debug!(
        "Worked out the django structure in a frozen copy in {:?}",
        started.elapsed()
    );
    // the copy is fresh, so a type function counts for this answer only if it was counted meanwhile
    if counted_type_functions() == counted
        && let Some(key) = answer_key(live, encoding)
        && let Some(lookups) = by_stage::lookups::looked_up(&frozen)
        && let Some(store) = answer_store(snapshot, live)
        && let Ok(rendered) = serde_json::to_string(&projects)
    {
        keep(&store, &key, lookups, rendered, snapshot.native_system());
    }
    Some(projects)
}

/// keeps `projects` under `key` with what they were worked out from, where that is what a later
/// server reads too: one that read an editor's unsaved text, or a file changed on disk since,
/// is no answer for later
fn keep(
    store: &AnswerStore,
    key: &str,
    lookups: Vec<(PathBuf, String)>,
    answer: String,
    disk: &dyn System,
) {
    if !by_stage::lookups::all_hold(&lookups, disk) {
        return;
    }
    if let Err(error) = store.store(key, lookups, answer) {
        tracing::warn!("Failed to keep the django structure for a later server: {error:#}");
    }
}

/// whether the structures the session's own databases work out are kept for a later server: not
/// where the session keeps no answers, nor once this process has wanted the value of a type
/// function, which the databases hold on to
fn keeps_live_answers(snapshot: &SessionSnapshot) -> bool {
    snapshot.answer_directory().is_some() && counted_type_functions() == (0, 0)
}

/// how many times this process has run a type function, and how many times it wanted to and python
/// gave no answer. its value is what a python answered, or that none did, which no file says
fn counted_type_functions() -> (u64, u64) {
    (type_function_runs(), type_functions_unanswered())
}

/// keeps each structure the session's own databases worked out for a later server, once the
/// request is answered. what each database looked up is read while the snapshot is held, which
/// an edit cancels, and is checked against the disk and kept once it is let go of
fn keep_live_answers(snapshot: SessionSnapshot, live: Vec<(usize, String)>) {
    if live.is_empty() {
        return;
    }
    let encoding = snapshot.position_encoding();
    let looked_up = ruff_db::panic::catch_unwind(|| {
        live.into_iter()
            .filter_map(|(index, answer)| {
                let db = snapshot.projects().get(index)?;
                Some((
                    answer_store(&snapshot, db)?,
                    answer_key(db, encoding)?,
                    by_stage::lookups::looked_up(db)?,
                    answer,
                ))
            })
            .collect::<Vec<_>>()
    });
    let disk = snapshot.native_system_handle();
    drop(snapshot);
    match looked_up {
        Ok(answers) => {
            for (store, key, lookups, answer) in answers {
                keep(&store, &key, lookups, answer, &*disk);
            }
        }
        Err(error) if error.payload.downcast_ref::<salsa::Cancelled>().is_some() => {}
        Err(error) => tracing::error!("Failed to read what the django structure read: {error}"),
    }
}

/// how often a computation in a frozen copy looks for an edit to the session's databases
const EDIT_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// what `compute` works out in `frozen`, which follows no edit, as the session's databases are
/// when it is asked: an edit to any of them while it runs cancels it, as it cancels a computation
/// in one of them, and so does an edit that came after its last query, which the session waits
/// to apply until this returns. the request is then asked again of the edited session
///
/// a write to a database marks its computations cancelled, then waits for every handle on it to
/// go, the snapshot's among them. so while `compute` runs, the databases are watched for the mark
fn following_edits<T>(
    snapshot: &SessionSnapshot,
    frozen: &ProjectDatabase,
    compute: impl FnOnce() -> T,
) -> T {
    let token = frozen.cancellation_token();
    let finished = AtomicBool::new(false);
    let live = snapshot.projects().to_vec();
    let computed = std::thread::scope(|scope| {
        let watching = &finished;
        let watcher = scope.spawn(move || {
            while !watching.load(Ordering::Acquire) {
                if live.iter().any(edit_pending) {
                    token.cancel();
                    return;
                }
                std::thread::park_timeout(EDIT_POLL_INTERVAL);
            }
        });
        let _finish = Finish {
            finished: &finished,
            watcher: watcher.thread(),
        };
        compute()
    });
    for db in snapshot.projects() {
        db.unwind_if_revision_cancelled();
    }
    computed
}

/// whether a write to `db` waits for its computations to stop
fn edit_pending(db: &ProjectDatabase) -> bool {
    std::panic::catch_unwind(AssertUnwindSafe(|| db.unwind_if_revision_cancelled())).is_err()
}

/// tells the watcher of [`following_edits`] that the computation is over, however it ends
struct Finish<'a> {
    finished: &'a AtomicBool,
    watcher: &'a std::thread::Thread,
}

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::Release);
        self.watcher.unpark();
    }
}

/// what the structure kept for a later server is a function of besides the paths it read: the
/// build of `by` that worked it out, how a frozen copy of `db` is made, the environment variables
/// analysis reads, and the position encoding its ranges are in. `None` where the build can't be
/// told, which keeps nothing
fn answer_key(db: &ProjectDatabase, encoding: PositionEncoding) -> Option<String> {
    let build = by_stage::record::build_identity().ok()?;
    Some(structure_key(
        build,
        &db.frozen_copy_inputs(),
        &ANALYSIS_ENVIRONMENT_VARIABLES.map(|name| (name, std::env::var_os(name))),
        encoding,
    ))
}

fn structure_key(
    build: &str,
    copy: &str,
    variables: &[(&str, Option<OsString>)],
    encoding: PositionEncoding,
) -> String {
    let mut key = format!("by/djangoStructure\nbuild {build}\nencoding {encoding:?}\n{copy}");
    for (name, value) in variables {
        let _ = writeln!(key, "{name} {value:?}");
    }
    key
}

/// a task working the structure out in each database that has not, see [`warm`]
pub(in crate::server) fn warm_django_structure() -> Task {
    Task::background(BackgroundSchedule::Worker, None, |session: &Session| {
        let snapshot = session.snapshot_session();
        Box::new(move |client| warm(&snapshot, client))
    })
}

/// works the structure out in each database that has not, beside the request that asked first,
/// so that the requests after it reuse what it works out. an edit cancels it, and it is asked
/// for again once the edit is applied, keeping all it worked out that the edit left standing
fn warm(snapshot: &SessionSnapshot, client: &Client) {
    for (db, warmth) in snapshot.projects_with_django_structure() {
        if warmth.is_warm() || !warmth.start_warming() {
            continue;
        }
        let started = Instant::now();
        match ruff_db::panic::catch_unwind(|| django_structure(db)) {
            Ok(_) => {
                tracing::debug!(
                    "Worked out the django structure in the database in {:?}",
                    started.elapsed()
                );
                warmth.stop_warming(true);
            }
            Err(error) if error.payload.downcast_ref::<salsa::Cancelled>().is_some() => {
                tracing::debug!(
                    "Working out the django structure in the database was cancelled after {:?}",
                    started.elapsed()
                );
                warmth.stop_warming(false);
                client.queue_action(Action::WarmDjangoStructure);
                return;
            }
            Err(error) => {
                warmth.stop_warming(false);
                tracing::error!("Failed to work out the django structure: {error}");
                return;
            }
        }
    }
}

impl RetriableRequestHandler for DjangoStructureHandler {
    // an edit that lands while the structure is worked out cancels it; the client asked for the
    // answer, so it is worked out again on the edited project, reusing what the edit left
    // standing, rather than answered with `content modified`
    const RETRY_ON_CANCELLATION: bool = true;
}

/// turns the structure's declarations into locations a client opens
struct Links<'a> {
    db: &'a dyn Db,
    encoding: PositionEncoding,
}

impl Links<'_> {
    fn symbol(&self, symbol: StructureSymbol) -> Option<Symbol> {
        let link = symbol.target.to_link(self.db, None, self.encoding)?;
        Some(Symbol {
            name: symbol.name,
            uri: link.target_uri,
            range: link.target_range,
            selection_range: link.target_selection_range,
        })
    }

    fn symbols(&self, symbols: Vec<StructureSymbol>) -> Vec<Symbol> {
        symbols
            .into_iter()
            .filter_map(|symbol| self.symbol(symbol))
            .collect()
    }

    /// a project whose settings module cannot be linked is left out with it
    fn project(&self, project: DjangoProjectStructure) -> Option<Project> {
        Some(Project {
            settings: self.symbol(project.settings)?,
            urlconf: project.urlconf.and_then(|urlconf| self.symbol(urlconf)),
            manage: project.manage.and_then(|manage| self.symbol(manage)),
            apps: project.apps.into_iter().map(|app| self.app(app)).collect(),
            commands: project
                .commands
                .into_iter()
                .map(|command| self.command(command))
                .collect(),
            databases: project
                .databases
                .into_iter()
                .map(|database| self.database(database))
                .collect(),
            undecided: project.undecided,
        })
    }

    fn app(&self, app: DjangoAppStructure) -> App {
        App {
            label: app.label,
            name: app.name,
            config: app.config.and_then(|config| self.symbol(config)),
            module: app.module.and_then(|module| self.symbol(module)),
            external: app.external,
            models: app
                .models
                .into_iter()
                .filter_map(|model| self.model(model))
                .collect(),
            admins: app
                .admins
                .into_iter()
                .filter_map(|admin| self.admin(admin))
                .collect(),
            views: app
                .views
                .into_iter()
                .filter_map(|view| self.view(view))
                .collect(),
            forms: self.symbols(app.forms),
            serializers: self.symbols(app.serializers),
            receivers: app
                .receivers
                .into_iter()
                .filter_map(|receiver| self.receiver(receiver))
                .collect(),
            commands: self.symbols(app.commands),
        }
    }

    fn model(&self, model: DjangoModelStructure) -> Option<Model> {
        Some(Model {
            symbol: self.symbol(model.symbol)?,
            is_abstract: model.abstract_model,
            proxy: model.proxy,
            fields: model
                .fields
                .into_iter()
                .filter_map(|field| self.field(field))
                .collect(),
            admins: self.symbols(model.admins),
            in_admin: model.in_admin,
        })
    }

    fn field(&self, field: DjangoFieldStructure) -> Option<Field> {
        Some(Field {
            symbol: self.symbol(field.symbol)?,
            kind: field.kind,
            type_name: field.type_name,
            inherited_from: field.inherited_from,
            relation: field.relation.map(|relation| self.relation(relation)),
        })
    }

    fn relation(&self, relation: DjangoRelationStructure) -> Relation {
        Relation {
            kind: relation.kind.as_str().to_string(),
            target: relation.target,
            target_symbol: relation
                .target_symbol
                .and_then(|target| self.symbol(target)),
            related_name: relation.related_name,
        }
    }

    fn admin(&self, admin: DjangoAdminStructure) -> Option<Admin> {
        Some(Admin {
            symbol: self.symbol(admin.symbol)?,
            models: admin.models,
            registered: admin.registered,
            inline: admin.inline,
        })
    }

    fn view(&self, view: DjangoViewStructure) -> Option<View> {
        Some(View {
            symbol: self.symbol(view.symbol)?,
            kind: view.kind.as_str().to_string(),
            routes: view.routes,
            templates: view.templates.map(|templates| self.symbols(templates)),
        })
    }

    fn receiver(&self, receiver: DjangoReceiverStructure) -> Option<Receiver> {
        Some(Receiver {
            symbol: self.symbol(receiver.symbol)?,
            signal: receiver.signal,
            sender: receiver.sender,
        })
    }

    fn command(&self, command: DjangoCommandStructure) -> Command {
        Command {
            name: command.name,
            app: command.app,
            help: command.help,
            symbol: command.symbol.and_then(|symbol| self.symbol(symbol)),
        }
    }

    fn database(&self, database: DjangoDatabaseStructure) -> Database {
        Database {
            alias: database.alias,
            engine: database.engine,
            name: database.name,
            host: database.host,
            port: database.port,
            user: database.user,
            symbol: database.symbol.and_then(|symbol| self.symbol(symbol)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::structure_key;
    use crate::PositionEncoding;

    /// a structure kept by one build of `by`, with one set of settings, in one environment, for
    /// one encoding, is no answer for another of any of them
    #[test]
    fn the_key_of_a_kept_structure_tells_apart_everything_it_is_a_function_of() {
        let unset = [("TY_CONSTRAINT_SET_ORDER", None)];
        let set = [("TY_CONSTRAINT_SET_ORDER", Some(OsString::from("reverse")))];
        let key = structure_key("build a", "settings a", &unset, PositionEncoding::UTF16);
        for other in [
            structure_key("build b", "settings a", &unset, PositionEncoding::UTF16),
            structure_key("build a", "settings b", &unset, PositionEncoding::UTF16),
            structure_key("build a", "settings a", &set, PositionEncoding::UTF16),
            structure_key("build a", "settings a", &unset, PositionEncoding::UTF8),
        ] {
            assert_ne!(key, other);
        }
        assert_eq!(
            key,
            structure_key("build a", "settings a", &unset, PositionEncoding::UTF16)
        );
    }
}
