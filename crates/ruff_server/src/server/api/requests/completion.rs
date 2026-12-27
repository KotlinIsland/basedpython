//! `textDocument/completion` — the rule codes a `noqa` comment can name
//!
//! a `noqa` comment is the one place in a document where what is written is the linter's to
//! know: its codes are this linter's rules. everywhere else completion is the type checker's, so
//! this answers an empty list there rather than competing with it

use lsp_types::{self as types, CompletionRequest};
use ruff_linter::registry::Rule;
use ruff_linter::rule_code_written_at_offset;
use ruff_linter::rule_documentation;
use ruff_python_ast::SourceType;
use ruff_python_ast::token::TokenKind;
use ruff_python_parser::parse_unchecked_source;
use ruff_text_size::Ranged;
use strum::IntoEnumIterator;

use crate::edit::{RangeExt, ToRangeExt};
use crate::server::Result;
use crate::session::{Client, DocumentSnapshot};

pub(crate) struct Completion;

impl super::RequestHandler for Completion {
    type RequestType = CompletionRequest;
}

impl super::BackgroundDocumentRequestHandler for Completion {
    fn document_uri(params: &types::CompletionParams) -> std::borrow::Cow<'_, lsp_types::Uri> {
        std::borrow::Cow::Borrowed(&params.text_document_position_params.text_document.uri)
    }

    fn run_with_snapshot(
        snapshot: Self::Snapshot,
        _client: &Client,
        params: types::CompletionParams,
    ) -> Result<Option<types::CompletionResponse>> {
        let snapshot = match snapshot {
            Ok(snapshot) => snapshot,
            Err(uri) => {
                tracing::warn!("Returning no completions because document `{uri}` isn't open.");
                return Ok(None);
            }
        };

        let items =
            completions(&snapshot, &params.text_document_position_params).unwrap_or_default();
        Ok(Some(types::CompletionResponse::CompletionItemList(items)))
    }
}

/// every rule code that starts with what is written of the code at the position, when the
/// position is among the codes of a `noqa` comment
pub(crate) fn completions(
    snapshot: &DocumentSnapshot,
    position: &types::TextDocumentPositionParams,
) -> Option<Vec<types::CompletionItem>> {
    let SourceType::Python(source_type) = snapshot.query().source_type_for_lint() else {
        return None;
    };
    let document = snapshot.query().as_single_document().ok()?;
    let source = document.contents();
    let cursor = types::Range::new(position.position, position.position)
        .to_text_range(source, document.index(), snapshot.encoding())
        .start();

    // no `noqa` before the cursor on its line, so no need to parse the document: a document of
    // 100k lines takes a debug build most of a second to parse, on each request in a comment
    let line_start = source[..cursor.to_usize()]
        .rfind(['\n', '\r'])
        .map_or(0, |newline| newline + 1);
    let line = &source.as_bytes()[line_start..cursor.to_usize()];
    memchr::memchr(b'#', line)?;
    line.windows(4)
        .any(|word| word.eq_ignore_ascii_case(b"noqa"))
        .then_some(())?;

    let parsed = parse_unchecked_source(source, source_type);
    let comment = parsed
        .tokens()
        .at_offset(cursor)
        .find(|token| token.kind() == TokenKind::Comment && token.start() < cursor)?;
    let typed = rule_code_written_at_offset(source, comment.range(), cursor)?;
    let prefix = &source[typed];
    let replace = typed.to_range(source, document.index(), snapshot.encoding());

    Some(
        Rule::iter()
            .filter(|rule| !rule.is_removed())
            .filter_map(|rule| {
                let code = rule.noqa_code()?.to_string();
                code.starts_with(prefix)
                    .then(|| completion_item(rule, code, replace))
            })
            .collect(),
    )
}

fn completion_item(rule: Rule, code: String, replace: types::Range) -> types::CompletionItem {
    types::CompletionItem {
        label: code.clone(),
        kind: Some(types::CompletionItemKind::EnumMember),
        detail: Some(rule.name().as_str().to_string()),
        documentation: Some(types::Documentation::MarkupContent(types::MarkupContent {
            kind: types::MarkupKind::Markdown,
            value: rule_documentation(rule),
        })),
        tags: rule
            .is_deprecated()
            .then(|| vec![types::CompletionItemTag::Deprecated]),
        text_edit: Some(types::TextEdit::new(replace, code).into()),
        ..types::CompletionItem::default()
    }
}
