//! writes the `__all__` of a module that does not bind one itself
//!
//! a module exports every module-level name it binds itself that is not `private` and does
//! not start with `_`. a name it only imports is no export, but one it re-exports is:
//!
//! ```by
//! import sys
//! from .models export Widget
//! from .shapes export *  # a module that defines `class Circle`
//!
//! def connect(): ...
//! private def helper(): ...
//!
//! if sys.platform == "win32":
//!     SEP = "\\"
//! ```
//!
//! becomes
//!
//! ```python
//! import sys
//! from .models import Widget as Widget
//! from .shapes import *; _by_star_export("__by_star_exports__", "shapes", 1, ("Circle",))
//!
//! def connect(): ...
//! def _helper(): ...
//!
//! if sys.platform == "win32":
//!     SEP = "\\"
//! __all__ = ["Widget", "connect"]
//! __all__ += _by_exported_names(__all__, ("SEP",), "__by_star_exports__")
//! ```
//!
//! `from m import *` raises for a name `__all__` lists that `m` has not bound, so a list
//! written down when the module is transpiled may only name what the module has bound once
//! it has run, on any platform and python version: what a statement of the module body binds
//! outright, and nothing deletes. any other name is added as the module runs, if it is bound
//! by then. so is each name a `from x export *` re-exports, which only the module `x` the
//! running program finds can say: the star import records them as it runs, so one that never
//! ran re-exports nothing. a stub never runs, so it lists every name up front, a star
//! export's as ty reads them
//!
//! which names are listed, and which are bound wherever the module runs, is
//! [`ty_python_core::generated_dunder_all`]'s answer, which ty's view of a star import of the
//! module reads too

use std::collections::HashSet;

use ruff_python_ast::ModModule;
use ruff_python_ast::name::Name;
use ruff_text_size::TextRange;
use ty_python_core::generated_dunder_all::{GeneratedDunderAll, StarExportTarget};

use super::ast_driver::{AstPass, EpilogueLine, PassContext};
use super::repeated_underscore::WrittenNames;

/// what the pass writes for a module that does not bind `__all__` itself
pub(crate) struct ModuleExports<'db> {
    pub(crate) generated: GeneratedDunderAll,
    /// the module each of [`GeneratedDunderAll::star_exports`] imports, in the same order
    pub(crate) targets: Vec<Option<StarExportTarget<'db>>>,
}

pub(crate) struct DunderAllPass<'src, 'db> {
    written: WrittenNames<'src>,
    exports: Option<ModuleExports<'db>>,
    is_stub: bool,
}

impl<'src, 'db> DunderAllPass<'src, 'db> {
    /// `exports` is `None` where nothing is written: for a module that binds `__all__`
    /// itself, and where the config asks for none
    pub(crate) fn new(
        written: WrittenNames<'src>,
        exports: Option<ModuleExports<'db>>,
        is_stub: bool,
    ) -> Self {
        Self {
            written,
            exports,
            is_stub,
        }
    }

    /// a stub's `__all__`, every name it exports in one list. a stub with a star export ty
    /// can't resolve is given none: no list written down can name what that module exports,
    /// and without one a checker reads the star import of a stub as re-exporting it all
    fn stub(exports: &ModuleExports, ctx: &mut PassContext) {
        let mut star_names = Vec::new();
        for target in &exports.targets {
            let Some(target) = target else {
                return;
            };
            star_names.extend(target.names);
        }
        // `import a.b` binds `a`, which is the name a star import of it binds
        let star_names = star_names
            .into_iter()
            .map(|name| name.split('.').next().unwrap_or(name));
        let mut seen = HashSet::new();
        let names: Vec<&str> = exports
            .generated
            .names
            .iter()
            .map(|name| name.name.as_str())
            .chain(star_names)
            .filter(|name| seen.insert(*name))
            .collect();
        ctx.epilogue.push(EpilogueLine::unattributed(format!(
            "__all__ = [{}]",
            quoted(names.into_iter()).join(", ")
        )));
    }
}

impl AstPass for DunderAllPass<'_, '_> {
    fn run(&self, _module: &mut ModModule, ctx: &mut PassContext) {
        let Some(exports) = &self.exports else {
            return;
        };
        if self.is_stub {
            Self::stub(exports, ctx);
            return;
        }
        let generated = &exports.generated;

        let record = (!generated.star_exports.is_empty())
            .then(|| format!("\"{}\"", self.written.fresh("__by_star_exports__")));
        if let Some(record) = &record {
            for (star, target) in generated.star_exports.iter().zip(&exports.targets) {
                // the namespace of a basedpython module still running holds the names its
                // lowering binds, which are none of its exports, alongside the ones that are
                let exports = target
                    .as_ref()
                    .and_then(|target| target.lowered_names)
                    .map(|names| format!(", {}", tuple(names.iter().map(Name::as_str))))
                    .unwrap_or_default();
                // one line holds the star import and what records it, wherever it is written
                ctx.text_edits.push((
                    TextRange::empty(star.range.end()),
                    format!(
                        "; {}({record}, \"{}\", {}{exports})",
                        crate::runtime::STAR_EXPORT.name(),
                        star.module.as_ref().map_or("", Name::as_str),
                        star.level,
                    ),
                ));
            }
            ctx.runtime.insert(crate::runtime::STAR_EXPORT);
        }

        ctx.epilogue.push(EpilogueLine::unattributed(format!(
            "__all__ = [{}]",
            quoted(
                generated
                    .names
                    .iter()
                    .filter(|name| name.always_bound && !name.declared_only)
                    .map(|name| name.name.as_str())
            )
            .join(", ")
        )));
        let maybe_bound: Vec<&str> = generated
            .names
            .iter()
            .filter(|name| !name.always_bound && !name.declared_only)
            .map(|name| name.name.as_str())
            .collect();
        if !maybe_bound.is_empty() || record.is_some() {
            let record = record
                .map(|record| format!(", {record}"))
                .unwrap_or_default();
            ctx.epilogue.push(EpilogueLine::unattributed(format!(
                "__all__ += {}(__all__, {}{record})",
                crate::runtime::EXPORTED_NAMES.name(),
                tuple(maybe_bound.into_iter()),
            )));
            ctx.runtime.insert(crate::runtime::EXPORTED_NAMES);
        }
    }
}

fn quoted<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    names.map(|name| format!("\"{name}\"")).collect()
}

/// a tuple of `names`, quoted
fn tuple<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names = quoted(names);
    // a one-element tuple needs its comma
    let trailing = if names.len() == 1 { "," } else { "" };
    format!("({}{trailing})", names.join(", "))
}

#[cfg(test)]
mod tests {
    use crate::{Config, transpile};
    use indoc::indoc;

    fn config() -> Config {
        Config {
            generate_dunder_all: true,
            ..Config::test_default()
        }
    }

    fn check(input: &str, expected: &str) {
        assert_eq!(transpile(input, &config()).unwrap(), expected);
    }

    fn check_stub(input: &str, expected: &str) {
        let config = Config {
            is_stub: true,
            ..config()
        };
        assert_eq!(transpile(input, &config).unwrap(), expected);
    }

    /// the module's runtime helpers, pasted in ahead of it, are left out
    fn tail(input: &str) -> String {
        let out = transpile(input, &config()).unwrap();
        let at = out
            .find("__all__ = ")
            .unwrap_or_else(|| panic!("no `__all__` in:\n{out}"));
        out[at..].to_owned()
    }

    #[test]
    fn every_name_the_module_binds() {
        check(
            indoc! {"
                def connect(): ...
                class Widget: ...
                limit = 3
                let name = \"x\"
            "},
            indoc! {r#"
                from typing import Final
                def connect(): ...
                class Widget: ...
                limit = 3
                name: Final = "x"
                __all__ = ["connect", "Widget", "limit", "name"]
            "#},
        );
    }

    #[test]
    fn an_empty_module_exports_nothing() {
        check("import os\n", "import os\n__all__ = []\n");
        check("", "__all__ = []\n");
    }

    #[test]
    fn public_is_the_default() {
        check(
            "public def api(): ...\n",
            indoc! {r#"
                def api(): ...
                __all__ = ["api"]
            "#},
        );
    }

    #[test]
    fn private_and_underscored_names_are_left_out() {
        check(
            indoc! {"
                private def helper(): ...
                def _internal(): ...
                def api(): ...
            "},
            indoc! {r#"
                def _helper(): ...
                def _internal(): ...
                def api(): ...
                __all__ = ["api"]
            "#},
        );
    }

    #[test]
    fn an_import_is_not_an_export() {
        check(
            indoc! {"
                import os
                import collections.abc
                from typing import Any
                from .models import Widget as W
            "},
            indoc! {"
                import os
                import collections.abc
                from typing import Any
                from .models import Widget as W
                __all__ = []
            "},
        );
    }

    #[test]
    fn a_re_export_is() {
        check(
            indoc! {"
                from .models export Widget
                from .views import render as render
                import json as json
            "},
            indoc! {r#"
                from .models import Widget as Widget
                from .views import render as render
                import json as json
                __all__ = ["Widget", "render", "json"]
            "#},
        );
    }

    #[test]
    fn a_name_bound_under_a_condition_is_listed_once_bound() {
        assert_eq!(
            tail(indoc! {r#"
                import sys
                if sys.platform == "win32":
                    SEP = "\\"
                else:
                    SEP = "/"
                def api(): ...
            "#}),
            indoc! {r#"
                __all__ = ["api"]
                __all__ += _by_exported_names(__all__, ("SEP",))
            "#},
        );
    }

    #[test]
    fn what_may_not_be_bound() {
        // a `try` may not complete, a loop may not run, a walrus may not be evaluated,
        // a `del` may unbind, and a `with` may swallow what its body raises
        assert_eq!(
            tail(indoc! {"
                try:
                    import tomllib as tomllib
                except ImportError:
                    pass
                for item in []:
                    pass
                with open(__file__) as handle:
                    pass
                flag = (seen := 1)
                gone = 1
                del gone
                kept = 1
            "}),
            indoc! {r#"
                __all__ = ["flag", "kept"]
                __all__ += _by_exported_names(__all__, ("tomllib", "item", "handle", "seen", "gone"))
            "#},
        );
    }

    #[test]
    fn an_anonymous_named_tuple_field_binds_nothing() {
        assert_eq!(
            tail(indoc! {"
                def stats() -> (count: int, total: int):
                    return (1, 2)
                pair: (first: int, second: int) = (1, 2)
            "}),
            indoc! {r#"
                __all__ = ["stats", "pair"]
            "#},
        );
    }

    #[test]
    fn a_function_that_deletes_a_global_unbinds_it() {
        assert_eq!(
            tail(indoc! {"
                cache = {}
                def reset():
                    global cache
                    del cache
            "}),
            indoc! {r#"
                __all__ = ["reset"]
                __all__ += _by_exported_names(__all__, ("cache",))
            "#},
        );
    }

    #[test]
    fn a_name_bound_through_global_is_listed_once_bound() {
        assert_eq!(
            tail(indoc! {"
                limit: int
                def init():
                    global LEVEL, limit
                    LEVEL = 1
                    limit = 2
                class Setup:
                    global READY
                    READY = True
            "}),
            indoc! {r#"
                __all__ = ["init", "Setup"]
                __all__ += _by_exported_names(__all__, ("limit", "LEVEL", "READY"))
            "#},
        );
    }

    #[test]
    fn a_block_that_deletes_a_name_it_writes_unbinds_the_module_s() {
        // the lowering writes `cache` through to the module's with a `global`
        assert_eq!(
            tail(indoc! {"
                def run(f: () -> None):
                    f()
                cache = 1
                kept = 1
                run():
                    cache = 2
                    del cache
                    kept = 2
            "}),
            indoc! {r#"
                __all__ = ["run", "kept"]
                __all__ += _by_exported_names(__all__, ("cache",))
            "#},
        );
        assert_eq!(
            tail(indoc! {"
                def run(f: () -> None):
                    f()
                cache = 1
                run():
                    cache = 2
                    try:
                        pass
                    except ValueError as cache:
                        pass
            "}),
            indoc! {r#"
                __all__ = ["run"]
                __all__ += _by_exported_names(__all__, ("cache",))
            "#},
        );
    }

    #[test]
    fn a_block_that_binds_a_name_again_after_deleting_it_leaves_the_module_s_bound() {
        assert_eq!(
            tail(indoc! {"
                def run(f: () -> None):
                    f()
                cache = 1
                run():
                    cache = 2
                    del cache
                    cache = 3
            "}),
            indoc! {r#"
                __all__ = ["run", "cache"]
            "#},
        );
    }

    #[test]
    fn a_name_a_block_binds_only_by_except_or_deletes_only_is_its_own() {
        // the lowering writes neither name through to the module's
        assert_eq!(
            tail(indoc! {"
                def run(f: () -> None):
                    f()
                err = 1
                cache = 1
                run():
                    try:
                        pass
                    except ValueError as err:
                        pass
                    del cache
            "}),
            indoc! {r#"
                __all__ = ["run", "err", "cache"]
            "#},
        );
    }

    #[test]
    fn a_block_that_writes_an_imported_name_binds_the_module_s() {
        assert_eq!(
            tail(indoc! {"
                import os
                def run(f: () -> None):
                    f()
                run():
                    os = 1
            "}),
            indoc! {r#"
                __all__ = ["run"]
                __all__ += _by_exported_names(__all__, ("os",))
            "#},
        );
    }

    #[test]
    fn a_once_block_binds_what_it_assigns_on_every_path() {
        assert_eq!(
            tail(indoc! {"
                def run(once f: () -> None):
                    f()
                run():
                    created = 1
                    if created:
                        maybe = 1
            "}),
            indoc! {r#"
                __all__ = ["run"]
                __all__ += _by_exported_names(__all__, ("created",))
            "#},
        );
    }

    #[test]
    fn a_sentinel_is_exported() {
        assert_eq!(
            tail(
                "sentinel MISSING
"
            ),
            indoc! {r#"
                __all__ = ["MISSING"]
            "#},
        );
    }

    #[test]
    fn a_let_in_a_block_is_no_name_of_the_module() {
        assert_eq!(
            tail(indoc! {"
                import sys
                if sys.platform == \"win32\":
                    let blocked = 1
                    var changing = 2
                    plain = 3
                let top = 4
            "}),
            indoc! {r#"
                __all__ = ["top"]
                __all__ += _by_exported_names(__all__, ("plain",))
            "#},
        );
    }

    #[test]
    fn a_star_export_records_what_it_binds_as_it_runs() {
        let out = transpile(
            indoc! {"
                import sys
                from .models export *
                try:
                    from fast_impl export *
                except ImportError:
                    from json export *
                if sys.platform == \"win32\": from winreg export *
            "},
            &config(),
        )
        .unwrap();
        let body = &out[out.find("import sys\nfrom .models").unwrap()..];
        assert_eq!(
            body,
            indoc! {r#"
                import sys
                from .models import *; _by_star_export("__by_star_exports__", "models", 1)
                try:
                    from fast_impl import *; _by_star_export("__by_star_exports__", "fast_impl", 0)
                except ImportError:
                    from json import *; _by_star_export("__by_star_exports__", "json", 0)
                if sys.platform == "win32": from winreg import *; _by_star_export("__by_star_exports__", "winreg", 0)
                __all__ = []
                __all__ += _by_exported_names(__all__, (), "__by_star_exports__")
            "#},
        );
    }

    #[test]
    fn a_plain_star_import_exports_nothing() {
        check("from json import *\n", "from json import *\n__all__ = []\n");
    }

    #[test]
    fn a_declared_all_is_no_list_of_the_module_s() {
        check(
            indoc! {"
                __all__: list[str]
                def api(): ...
            "},
            indoc! {r#"
                __all__: list[str]
                def api(): ...
                __all__ = ["api"]
            "#},
        );
    }

    #[test]
    fn a_hand_written_all_is_kept() {
        unchanged_all(indoc! {r#"
            def api(): ...
            def other(): ...
            __all__ = ["api"]
        "#});
        unchanged_all(indoc! {r#"
            def api(): ...
            __all__: list[str] = []
        "#});
        unchanged_all(indoc! {r#"
            def api(): ...
            def register():
                global __all__
                __all__ = ["api"]
        "#});
    }

    fn unchanged_all(input: &str) {
        let out = transpile(input, &config()).unwrap();
        assert_eq!(
            out.matches("__all__").count(),
            input.matches("__all__").count(),
            "{out}"
        );
    }

    #[test]
    fn a_stub_lists_every_name_up_front() {
        check_stub(
            indoc! {"
                import sys
                if sys.version_info >= (3, 12):
                    def new(): ...
                version: str
                def api(): ...
            "},
            indoc! {r#"
                import sys
                if sys.version_info >= (3, 12):
                    def new(): ...
                version: str
                def api(): ...
                __all__ = ["new", "version", "api"]
            "#},
        );
    }

    #[test]
    fn a_stub_with_a_star_export_lists_what_it_re_exports() {
        check_stub(
            indoc! {"
                from json export *
                def api(): ...
            "},
            indoc! {r#"
                from json import *
                def api(): ...
                __all__ = ["api", "JSONDecodeError", "JSONDecoder", "JSONEncoder", "dump", "dumps", "load", "loads"]
            "#},
        );
    }

    #[test]
    fn a_stub_with_a_star_export_ty_can_t_resolve_has_none() {
        check_stub(
            indoc! {"
                from missing export *
                def api(): ...
            "},
            indoc! {"
                from missing import *
                def api(): ...
            "},
        );
    }
}
