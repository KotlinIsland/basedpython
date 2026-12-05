use lsp_types::SemanticToken;
use ruff_source_file::OneIndexed;
use ruff_text_size::{Ranged, TextRange};
use ty_ide::{
    Fragments, SemanticTokenModifier, SemanticTokenType, UnreachableCode,
    django_template_semantic_tokens, mark_unreachable_code, semantic_tokens, unreachable_code,
};
use ty_project::{ProjectDatabase, SemanticDb as _};

use crate::capabilities::ResolvedClientCapabilities;
use crate::document::{PositionEncoding, RangeConverter};

/// Common logic for generating semantic tokens, either for full document or a specific range.
/// If no range is provided, the entire file is processed.
///
/// The two languages produce their tokens differently but encode them
/// identically, because they share one legend.
pub(crate) fn generate_semantic_tokens(
    db: &ProjectDatabase,
    file: ruff_db::files::File,
    range: Option<TextRange>,
    encoding: PositionEncoding,
    capabilities: ResolvedClientCapabilities,
    django_template: bool,
) -> Vec<SemanticToken> {
    let multiline_token_support = capabilities.supports_multiline_semantic_tokens();
    let fragments = if capabilities.supports_language_injection() {
        Fragments::Injected
    } else {
        Fragments::Strings
    };
    let without_unreachable_code = capabilities.leaves_unreachable_code_without_semantic_tokens();
    let ranges = RangeConverter::new(db, file, encoding);
    let semantic_token_data = if django_template {
        django_template_semantic_tokens(db, file, range)
    } else {
        semantic_tokens(db, db.program_file(file), range, fragments)
    };
    let marked;
    let semantic_token_data: &[ty_ide::SemanticToken] =
        if capabilities.marks_unreachable_semantic_tokens() && !django_template {
            marked = mark_unreachable_code(db, file, &semantic_token_data, range);
            &marked
        } else {
            &semantic_token_data
        };
    // the very ranges the unreachable-code hints report, so that a token is left out exactly where
    // the editor greys the code out
    let unreachable = if without_unreachable_code && !django_template {
        unreachable_code(db, file)
    } else {
        UnreachableCode::default()
    };

    let mut encoder = Encoder {
        tokens: Vec::with_capacity(semantic_token_data.len()),
        prev_line: 0,
        prev_start: 0,
    };

    for token in semantic_token_data {
        if unreachable.contains(token.range()) {
            continue;
        }
        let Some(lsp_range) = ranges.to_local_range(token.range()) else {
            continue;
        };

        if lsp_range.start.line == lsp_range.end.line {
            let len = lsp_range.end.character - lsp_range.start.character;
            encoder.push_token_at(lsp_range.start, len, token.token_type, token.modifiers);
        } else if multiline_token_support {
            // If the client supports multiline-tokens,
            // compute the length of the entire range.
            let mut len = 0;

            for line in lsp_range.start.line..lsp_range.end.line {
                let line_len = ranges.file_line_len(OneIndexed::from_zero_indexed(line as usize));

                len += u32::try_from(line_len).unwrap();
            }

            // Subtract the first line because we added the length from the beginning.
            len -= lsp_range.start.character;
            // We didn't compute the length of the last line, add it now.
            len += lsp_range.end.character;

            encoder.push_token_at(lsp_range.start, len, token.token_type, token.modifiers);
        } else {
            // Split the token across lines for clients that only support single-line tokens.
            let mut start = lsp_range.start;
            while start < lsp_range.end {
                let end = if start.line == lsp_range.end.line {
                    lsp_range.end.character
                } else {
                    let line_len =
                        ranges.file_line_len(OneIndexed::from_zero_indexed(start.line as usize));
                    u32::try_from(line_len).unwrap()
                };

                let len = end - start.character;
                encoder.push_token_at(start, len, token.token_type, token.modifiers);

                start = lsp_types::Position::new(start.line + 1, 0);
            }
        }
    }

    encoder.tokens
}

struct Encoder {
    tokens: Vec<SemanticToken>,
    prev_line: u32,
    prev_start: u32,
}

impl Encoder {
    fn push_token_at(
        &mut self,
        start: lsp_types::Position,
        length: u32,
        ty: SemanticTokenType,
        modifiers: SemanticTokenModifier,
    ) {
        // LSP semantic tokens are encoded as deltas
        let delta_line = start.line - self.prev_line;
        let delta_start = if delta_line == 0 {
            start.character - self.prev_start
        } else {
            start.character
        };

        let token_type = ty as u32;
        let token_modifiers = modifiers.bits();

        self.tokens.push(SemanticToken {
            delta_line,
            delta_start,
            length,
            token_type,
            token_modifiers_bitset: token_modifiers,
        });

        self.prev_line = start.line;
        self.prev_start = start.character;
    }
}
