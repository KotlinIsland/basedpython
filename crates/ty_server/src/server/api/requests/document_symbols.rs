use std::borrow::Cow;

use lsp_types::DocumentSymbolRequest;
use lsp_types::{DocumentSymbol, DocumentSymbolParams, Uri};
use ruff_db::files::File;
use ty_ide::{
    HierarchicalSymbols, SymbolId, SymbolInfo, TemplateSymbol, django_template_document_symbols,
    document_symbols, symbol_detail,
};
use ty_project::{ProjectDatabase, SemanticDb as _};

use crate::Db;
use crate::document::{PositionEncoding, RangeConverter, ToRangeExt, cell_content_range};
use crate::server::api::symbols::{convert_symbol_kind, convert_to_lsp_symbol_information};
use crate::server::api::traits::{
    BackgroundDocumentRequestHandler, RequestHandler, RetriableRequestHandler,
};
use crate::session::DocumentSnapshot;
use crate::session::client::Client;

pub(crate) struct DocumentSymbolRequestHandler;

impl RequestHandler for DocumentSymbolRequestHandler {
    type RequestType = DocumentSymbolRequest;
}

impl BackgroundDocumentRequestHandler for DocumentSymbolRequestHandler {
    // a parse and what is read off it: the same for a file read from disk as for a buffer
    const ANSWERS_CLOSED_DOCUMENTS: bool = true;

    fn document_uri(params: &DocumentSymbolParams) -> Cow<'_, Uri> {
        Cow::Borrowed(&params.text_document.uri)
    }

    fn run_with_snapshot(
        db: &ProjectDatabase,
        snapshot: &DocumentSnapshot,
        _client: &Client,
        _params: DocumentSymbolParams,
    ) -> crate::server::Result<Option<lsp_types::DocumentSymbolResponse>> {
        if snapshot
            .workspace_settings()
            .is_language_services_disabled()
        {
            return Ok(None);
        }

        let Some(file) = snapshot.document().to_notebook_or_file(db) else {
            return Ok(None);
        };

        let cell_range = cell_content_range(db, file, snapshot.document().uri());
        if snapshot.document().is_cell() && cell_range.is_none() {
            return Ok(None);
        }

        // Check if the client supports hierarchical document symbols
        let supports_hierarchical = snapshot
            .resolved_client_capabilities()
            .supports_hierarchical_document_symbols();

        if snapshot.is_django_template() {
            return Ok(template_symbols(
                db,
                file,
                supports_hierarchical,
                snapshot.encoding(),
            ));
        }

        let symbols = document_symbols(db, db.program_file(file));
        if symbols.is_empty() {
            return Ok(None);
        }

        if supports_hierarchical {
            let ranges = RangeConverter::new(db, file, snapshot.encoding());
            let symbols = symbols.to_hierarchical();
            let lsp_symbols = symbols
                .iter()
                .filter(|(_, symbol)| {
                    cell_range.is_none_or(|cell| cell.contains_range(symbol.full_range))
                })
                .filter_map(|(id, symbol)| {
                    convert_to_lsp_document_symbol(db, file, &ranges, &symbols, id, symbol)
                })
                .collect();

            Ok(Some(lsp_types::DocumentSymbolResponse::DocumentSymbolList(
                lsp_symbols,
            )))
        } else {
            // Return flattened symbols as SymbolInformation
            let lsp_symbols = symbols
                .iter()
                .filter(|(_, symbol)| {
                    cell_range.is_none_or(|cell| cell.contains_range(symbol.full_range))
                })
                .filter_map(|(_, symbol)| {
                    convert_to_lsp_symbol_information(db, file, symbol, None, snapshot.encoding())
                })
                .collect();

            Ok(Some(
                lsp_types::DocumentSymbolResponse::SymbolInformationList(lsp_symbols),
            ))
        }
    }
}

impl RetriableRequestHandler for DocumentSymbolRequestHandler {}

/// the outline of a django template, in whichever shape the client understands
fn template_symbols(
    db: &ProjectDatabase,
    file: File,
    supports_hierarchical: bool,
    encoding: PositionEncoding,
) -> Option<lsp_types::DocumentSymbolResponse> {
    let symbols = django_template_document_symbols(db, file);
    if symbols.is_empty() {
        return None;
    }

    if supports_hierarchical {
        let lsp_symbols = symbols
            .iter()
            .filter_map(|symbol| convert_template_symbol(db, file, symbol, encoding))
            .collect();

        return Some(lsp_types::DocumentSymbolResponse::DocumentSymbolList(
            lsp_symbols,
        ));
    }

    let mut flattened = Vec::new();
    flatten_template_symbols(&symbols, &mut flattened);

    let lsp_symbols = flattened
        .into_iter()
        .filter_map(|symbol| convert_to_lsp_symbol_information(db, file, symbol, None, encoding))
        .collect();

    Some(lsp_types::DocumentSymbolResponse::SymbolInformationList(
        lsp_symbols,
    ))
}

fn convert_template_symbol(
    db: &dyn Db,
    file: File,
    symbol: &TemplateSymbol,
    encoding: PositionEncoding,
) -> Option<DocumentSymbol> {
    Some(DocumentSymbol {
        name: symbol.name.clone(),
        detail: None,
        kind: convert_symbol_kind(symbol.kind),
        tags: None,
        #[allow(deprecated)]
        deprecated: None,
        range: symbol
            .full_range
            .to_lsp_range(db, file, encoding)?
            .local_range(),
        selection_range: symbol
            .name_range
            .to_lsp_range(db, file, encoding)?
            .local_range(),
        children: Some(
            symbol
                .children
                .iter()
                .filter_map(|child| convert_template_symbol(db, file, child, encoding))
                .collect(),
        ),
    })
}

/// every symbol of the outline, each parent before what it encloses
fn flatten_template_symbols<'a>(
    symbols: &'a [TemplateSymbol],
    flattened: &mut Vec<SymbolInfo<'a>>,
) {
    for symbol in symbols {
        flattened.push(symbol.symbol_info());
        flatten_template_symbols(&symbol.children, flattened);
    }
}

fn convert_to_lsp_document_symbol(
    db: &dyn Db,
    file: File,
    ranges: &RangeConverter<'_>,
    symbols: &HierarchicalSymbols,
    id: SymbolId,
    symbol: SymbolInfo<'_>,
) -> Option<DocumentSymbol> {
    let symbol_kind = convert_symbol_kind(symbol.kind);
    let detail = symbol_detail(db, db.program_file(file), &symbol);

    Some(DocumentSymbol {
        name: symbol.name.into_owned(),
        detail,
        kind: symbol_kind,
        tags: None,
        #[allow(deprecated)]
        deprecated: None,
        range: ranges.to_local_range(symbol.full_range)?,
        selection_range: ranges.to_local_range(symbol.name_range)?,
        children: Some(
            symbols
                .children(id)
                .filter_map(|(child_id, child)| {
                    convert_to_lsp_document_symbol(db, file, ranges, symbols, child_id, child)
                })
                .collect(),
        ),
    })
}
