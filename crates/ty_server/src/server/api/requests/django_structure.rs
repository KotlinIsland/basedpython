//! `by/djangoStructure` — a django project as django sees it, for an editor's django structure
//! view
//!
//! each settings module with the apps it installs, in their order, and per app its models with
//! their fields and relations, admin classes, views, forms, serializers, signal receivers and
//! management commands, read through what the code means: see [`ty_ide::django_structure`].
//! asked of every project in the session, as `by/endpoints` is. `null` where no project has a
//! settings module

use lsp_types::{LspRequestMethod, MessageDirection, Range, Request, Uri};
use ty_ide::{
    DjangoAdminStructure, DjangoAppStructure, DjangoCommandStructure, DjangoDatabaseStructure,
    DjangoFieldStructure, DjangoModelStructure, DjangoProjectStructure, DjangoReceiverStructure,
    DjangoRelationStructure, DjangoViewStructure, StructureSymbol, django_structure,
};

use crate::Db;
use crate::PositionEncoding;
use crate::document::ToLink;
use crate::server::api::traits::{
    BackgroundRequestHandler, RequestHandler, RetriableRequestHandler,
};
use crate::session::SessionSnapshot;
use crate::session::client::Client;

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
        _client: &Client,
        _params: Option<DjangoStructureParams>,
    ) -> crate::server::Result<Option<DjangoStructure>> {
        let encoding = snapshot.position_encoding();
        let mut projects = Vec::new();
        for db in snapshot.projects() {
            let links = Links { db, encoding };
            projects.extend(
                django_structure(db)
                    .into_iter()
                    .filter_map(|project| links.project(project)),
            );
        }
        Ok((!projects.is_empty()).then_some(DjangoStructure { projects }))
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
