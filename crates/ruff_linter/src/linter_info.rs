//! the linters rules come from, listed once for `by ruff linter --output-format json` and
//! `buff/linters` alike

use serde::{Deserialize, Serialize};
use strum::IntoEnumIterator;

use crate::registry::{Linter, RuleNamespace};

/// a linter, as the codes of its rules name it
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinterInfo {
    /// what every code of the linter's rules starts with, `F` for Pyflakes. empty for a linter
    /// whose codes start with one of several prefixes, each one of its `categories`, as
    /// pycodestyle's `E` and `W`
    pub prefix: String,
    /// the linter's name, `Pyflakes`
    pub name: String,
    /// where the tool the linter's rules were ported from lives
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// the groups its rules come in upstream, for a linter whose rules are grouped
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub categories: Option<Vec<LinterCategoryInfo>>,
}

/// a group of a linter's rules, as it is grouped upstream
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinterCategoryInfo {
    /// what the codes of the group's rules start with after the linter's prefix: the `E` of
    /// pycodestyle's `E501`, and of pylint's `PLE0101`
    prefix: String,
    /// the group's name, `Error`
    name: String,
}

/// every linter, in the order the registry declares them
pub fn linters() -> Vec<LinterInfo> {
    Linter::iter()
        .map(|linter| LinterInfo {
            prefix: linter.common_prefix().to_string(),
            name: linter.name().to_string(),
            url: linter.url().map(str::to_string),
            categories: linter.upstream_categories().map(|categories| {
                categories
                    .iter()
                    .map(|category| LinterCategoryInfo {
                        prefix: category.prefix.to_string(),
                        name: category.category.to_string(),
                    })
                    .collect()
            }),
        })
        .collect()
}
