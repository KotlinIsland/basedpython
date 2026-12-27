use std::io::{self, BufWriter, Write};

use anyhow::Result;
use ruff_linter::registry::Rule;
use ruff_linter::rule_documentation;
use serde::{Serialize, Serializer};
use strum::IntoEnumIterator;

use ty_python_semantic::lint::{GetLintError, Level, LintId, LintStatus, TyCompat};
use ty_python_semantic::{default_lint_registry, did_you_mean};

use crate::args::HelpFormat;

#[derive(Serialize)]
struct Explanation<'a> {
    name: &'a str,
    summary: &'a str,
    documentation: String,
    default_level: Level,
    ty_compat: TyCompat,
    status: LintStatus,
    /// The rendered form, so a client reading the json gets the same prose the terminal shows.
    markdown: String,
}

impl<'a> Explanation<'a> {
    fn from_lint(lint: &'a LintId) -> Self {
        Self {
            name: lint.name().as_str(),
            summary: lint.summary(),
            documentation: lint.documentation(),
            default_level: lint.default_level(),
            ty_compat: lint.ty_compat(),
            status: *lint.status(),
            markdown: lint.documentation_markdown(),
        }
    }
}

impl std::fmt::Display for Explanation<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The lint renders its own documentation, so this and the editor's *Explain Rule* show the
        // same text rather than two renderings that drift.
        f.write_str(&self.markdown)
    }
}

/// whose rules to explain
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tools {
    /// the rules of `by check` and of `by lint`
    All,
    /// the rules of `by check`
    TypeChecker,
}

/// a rule of one of the tools, and the command that reports it
#[derive(Serialize)]
#[serde(tag = "command", rename_all = "kebab-case")]
enum ToolRule<'a> {
    Check(Explanation<'a>),
    Lint(LintExplanation),
}

#[derive(Serialize)]
struct LintExplanation {
    name: &'static str,
    code: Option<String>,
    summary: &'static str,
    preview: bool,
    /// the rendered form, which the terminal shows
    markdown: String,
}

impl From<Rule> for LintExplanation {
    fn from(rule: Rule) -> Self {
        Self {
            name: rule.name().as_str(),
            code: rule.noqa_code().map(|code| code.to_string()),
            summary: rule.summary(),
            preview: rule.is_preview(),
            markdown: rule_documentation(rule),
        }
    }
}

impl std::fmt::Display for ToolRule<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Check(explanation) => explanation.fmt(f),
            Self::Lint(explanation) => f.write_str(&explanation.markdown),
        }
    }
}

/// Explain the rules `name` names, or every rule.
///
/// A name can be a rule of both tools: `unused-import` is one of `by check` and, as `F401`, one of
/// `by lint`, and both are explained.
pub(crate) fn explain(name: Option<&str>, format: HelpFormat, tools: Tools) -> Result<()> {
    let registry = default_lint_registry();
    let mut lints: Vec<LintId> = Vec::new();
    let mut rules: Vec<Rule> = Vec::new();

    if let Some(name) = name {
        if tools == Tools::All {
            rules.extend(Rule::from_code(name).ok().or(Rule::from_name(name).ok()));
        }
        match registry.get(name) {
            Ok(lint) => lints.push(lint),
            // the type checker suggests its own rules alone
            Err(GetLintError::Unknown { code, .. }) if rules.is_empty() && tools == Tools::All => {
                let names: Vec<&str> = registry
                    .lints()
                    .iter()
                    .map(|lint| lint.name().as_str())
                    .chain(Rule::iter().map(|rule| rule.name().as_str()))
                    .collect();
                let suggestion = did_you_mean(names, &code).map(str::to_owned);
                return Err(anyhow::anyhow!(
                    "{}",
                    GetLintError::Unknown { code, suggestion }
                ));
            }
            Err(error) if rules.is_empty() => return Err(anyhow::anyhow!("{error}")),
            Err(_) => {}
        }
    } else {
        lints.extend(registry.lints());
        lints.sort_by_key(|lint| lint.name());
        if tools == Tools::All {
            rules.extend(Rule::iter());
        }
    }

    let explanations = lints
        .iter()
        .map(|lint| ToolRule::Check(Explanation::from_lint(lint)))
        .chain(rules.into_iter().map(|rule| ToolRule::Lint(rule.into())));

    let mut stdout = BufWriter::new(io::stdout().lock());
    match format {
        HelpFormat::Text => {
            for (index, explanation) in explanations.enumerate() {
                if index > 0 {
                    writeln!(stdout)?;
                }
                writeln!(stdout, "{explanation}")?;
            }
        }
        HelpFormat::Json => {
            let mut serializer = serde_json::Serializer::pretty(stdout);
            serializer.collect_seq(explanations)?;
        }
    }
    Ok(())
}
