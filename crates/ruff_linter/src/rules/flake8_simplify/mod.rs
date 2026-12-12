//! Rules from [flake8-simplify](https://pypi.org/project/flake8-simplify/).
pub(crate) mod rules;

#[cfg(test)]
mod tests {
    use std::path::Path;

    use anyhow::Result;
    use test_case::test_case;

    use crate::registry::Rule;
    use crate::test::test_path;
    use crate::{assert_diagnostics, settings};

    #[test_case(Rule::CollapsibleIf, Path::new("SIM102.py"))]
    // basedpython: a pattern-matching clause is never merged or rewritten
    #[test_case(Rule::CollapsibleIf, Path::new("if_let_basedpython.by"))]
    #[test_case(Rule::NeedlessBool, Path::new("if_let_basedpython.by"))]
    #[test_case(
        Rule::IfElseAssignmentToSameVariable,
        Path::new("if_let_basedpython.by")
    )]
    #[test_case(Rule::IfWithIdenticalBranches, Path::new("if_let_basedpython.by"))]
    #[test_case(Rule::SuppressibleException, Path::new("SIM105_4.py"))]
    #[test_case(Rule::IfElseAssignmentToSameVariable, Path::new("SIM108.py"))]
    #[test_case(Rule::ExprOrTrue, Path::new("SIM222_basedpython.by"))]
    #[test_case(Rule::ExprAndFalse, Path::new("SIM222_basedpython.by"))]
    #[test_case(Rule::YodaConditions, Path::new("SIM300_basedpython.by"))]
    fn rules(rule_code: Rule, path: &Path) -> Result<()> {
        let snapshot = format!("{}_{}", rule_code.name(), path.to_string_lossy());
        let diagnostics = test_path(
            Path::new("flake8_simplify").join(path).as_path(),
            &settings::LinterSettings::for_rule(rule_code),
        )?;
        assert_diagnostics!(snapshot, diagnostics);
        Ok(())
    }
}
