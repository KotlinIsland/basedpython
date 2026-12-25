//! ast patches applied to the basedpython typeshed (`.byi`) after fresh
//! reverse-transpile from upstream `.pyi`
//!
//! each patch declares a set of target symbols and emits text edits over a
//! parsed module. patches run as phase 2 of the sync — after reverse-transpile
//! but before the pep 695 `ruff-fix` — so they operate on the legacy
//! `TypeVar(...)` + `Generic[...]` form, where typevars appear as plain name
//! references in class bases and method signatures
//!
//! see `docs/development/typeshed-patches.md` for the full design
//! and the ongoing typeshed sync workflow

pub mod patches;
pub mod pep695;

use std::fs;
use std::path::{Path, PathBuf};

use ruff_python_ast::{ModModule, PySourceType, Stmt};
use ruff_python_parser::{Parsed, parse_unchecked_source};
use ruff_text_size::{Ranged, TextRange, TextSize};
use walkdir::WalkDir;

/// a single semantic adjustment applied to one or more typeshed modules
pub trait Patch {
    /// stable identifier used in logs and drift alerts
    fn name(&self) -> &'static str;

    /// qualified symbols this patch touches, e.g. `["typing.Mapping"]`. used
    /// for drift detection: if any of these symbols changed in an upstream
    /// sync, the patch is flagged for review
    fn target_symbols(&self) -> &'static [&'static str];

    /// return text edits over `parsed` if this patch applies to the module at
    /// `module_path` (relative to the typeshed `stdlib/` root). empty vec
    /// means no-op for this file
    fn rewrite(&self, module_path: &Path, parsed: &Parsed<ModModule>, source: &str) -> Vec<Edit>;

    /// what this patch leaves in the finished stubs, which upstream does not write itself
    ///
    /// `rewrite` cannot tell a stub it has already patched from one upstream has reworded
    /// out of its reach: both give no edits. a patch aimed at particular declarations lists
    /// what they become here, and [`missing_text`] reports whatever is not there once no
    /// patch has an edit left to make
    ///
    /// the `override` modifiers are written after that, so the text must not include one
    fn expected_text(&self) -> Vec<Expected> {
        Vec::new()
    }
}

/// text a patch writes inside one declaration of the finished stubs
#[derive(Debug, Clone, Copy)]
pub struct Expected {
    /// the dotted name of the module the declaration is in
    module: &'static str,
    /// the module-level class or function whose source holds the text. several classes are
    /// patched into the same text, so each has to be looked at on its own
    declaration: &'static str,
    text: &'static str,
}

/// every [`Patch::expected_text`] the stubs below `root` do not contain, described for a
/// person to act on. it is only meaningful once the patches have reached a fixed point
pub fn missing_text(root: &Path, patches: &[Box<dyn Patch>]) -> Vec<String> {
    let mut missing = Vec::new();
    for patch in patches {
        for Expected {
            module,
            declaration,
            text,
        } in patch.expected_text()
        {
            let relative = module.replace('.', "/");
            let source = [
                format!("{relative}.byi"),
                format!("{relative}/__init__.byi"),
            ]
            .iter()
            .find_map(|candidate| fs::read_to_string(root.join(candidate)).ok());
            let found = source.is_some_and(|source| {
                let parsed = parse_unchecked_source(&source, PySourceType::BasedPythonStub);
                declares_text(&parsed.syntax().body, declaration, text, &source)
            });
            if !found {
                missing.push(format!(
                    "`{}` expects `{module}.{declaration}` to contain `{text}`",
                    patch.name()
                ));
            }
        }
    }
    missing
}

/// whether a class or function called `name` contains `text`, looking inside the version
/// guards of `body`
fn declares_text(body: &[Stmt], name: &str, text: &str, source: &str) -> bool {
    body.iter().any(|stmt| match stmt {
        Stmt::ClassDef(class) if class.name.as_str() == name => {
            source[class.range()].contains(text)
        }
        Stmt::FunctionDef(function) if function.name.as_str() == name => {
            source[function.range()].contains(text)
        }
        Stmt::If(node) => {
            declares_text(&node.body, name, text, source)
                || node
                    .elif_else_clauses
                    .iter()
                    .any(|clause| declares_text(&clause.body, name, text, source))
        }
        _ => false,
    })
}

/// the path of every stub below `root`
pub fn stub_paths(root: &Path) -> walkdir::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in WalkDir::new(root) {
        let path = entry?.into_path();
        if path.extension().is_some_and(|extension| extension == "byi") {
            paths.push(path);
        }
    }
    Ok(paths)
}

/// every syntax error in `source`, the stub at `path`, with the line it is on. a patch reads
/// whatever the parser recovered, so it would skip the declarations around the error, or
/// rewrite them wrongly
pub fn syntax_errors(path: &Path, source: &str) -> Vec<String> {
    parse_unchecked_source(source, PySourceType::BasedPythonStub)
        .errors()
        .iter()
        .map(|error| {
            let before = &source[..error.location.start().to_usize()];
            let line = before.matches('\n').count() + 1;
            format!("{}:{line}: {}", path.display(), error.error)
        })
        .collect()
}

/// minimal text edit. (start, end, replacement). end is exclusive
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    start: usize,
    end: usize,
    replacement: String,
}

/// registry of every legacy-form patch, applied in pass 1 before the pep 695
/// conversion. these see the `TypeVar(...)` + `Generic[...]` form
///
/// `root` is the typeshed `stdlib/` directory, for the one patch whose decision
/// depends on the rest of the tree (`numeric_promotion`, which has to know where
/// a type alias is used before it can widen it)
pub fn all_patches(root: &Path) -> Vec<Box<dyn Patch>> {
    // patches are added here as upstream syncs surface concrete drift. each
    // entry must have a corresponding module in `src/patches/` with tests
    vec![
        Box::new(patches::mapping::MappingKeyCovariance),
        // `re` capture groups: `AnyStr | MaybeNone` (i.e. `Any`) becomes the
        // honest `AnyStr | None`. nothing about it depends on the pep 695
        // conversion, so it belongs in the pass that a re-apply over the
        // committed tree also runs
        Box::new(patches::re_optional_groups::ReOptionalGroups),
        // writes the typing spec's `float` / `complex` special case into the
        // parameter annotations that rely on it. it reads only names and the
        // shape of a type expression, both of which survive the pep 695
        // conversion unchanged, so it belongs in the pass that a re-apply over
        // the committed tree also runs
        Box::new(patches::numeric_promotion::NumericPromotion::new(
            patches::numeric_promotion::scan(root),
        )),
        // marks the members whose result a caller may throw away, and those whose
        // result it must use. it reads only class and function names, which the
        // pep 695 conversion leaves alone, so it belongs in the pass that a
        // re-apply over the committed tree also runs
        Box::new(patches::return_value_markers::ReturnValueMarkers),
    ]
}

/// registry of every post-conversion patch, applied in pass 3 after the pep 695
/// conversion. these see the final idiomatic `.byi` form — pep 695 headers with
/// explicit variance, `dynamic`, `final class`, and so on — and rewrite it into
/// still-more-idiomatic basedpython (deleting mypy-only overloads and comments,
/// unwrapping `Literal`/`Final`/`Callable`, tightening variance and bounds, ...)
///
/// each post-patch is applied on its own re-parse so two patches never have to
/// coordinate disjoint edits; they run in declared order
///
/// `root` is the typeshed `stdlib/` directory; the patches whose decision
/// depends on the rest of the tree (`private_type_aliases` and
/// `private_protocols`) share one scan of it, taken here before any file is
/// rewritten
pub fn all_post_patches(root: &Path) -> Vec<Box<dyn Patch>> {
    let private_names = patches::private_names::scan(root);
    vec![
        // moves the `collections.abc` ABCs out of `typing` and into
        // `_collections_abc`. it runs before every other post-patch so that the
        // rest of them see the classes in their new home and rewrite them there,
        // rather than polishing a copy in `typing` that is about to be cut
        Box::new(patches::collections_abc_home::scan(root)),
        // widens invariant list/set/dict output typevars over the explicit-variance
        // form; runs first so later idiom patches (e.g. `any_to_dynamic`) still see
        // and normalise anything it introduces
        Box::new(patches::output_widening::OutputWidening),
        // rewrites membership/lookup parameters over the converted names
        // (`Element`, `Key`), so it cannot run in pass 1 alongside
        // `MappingKeyCovariance` — both would edit `Mapping.__getitem__`
        Box::new(patches::container_overlapping::ContainerMembershipOverlapping),
        Box::new(patches::cleanup::StripIgnoreComments),
        Box::new(patches::cleanup::BodylessStubs),
        Box::new(patches::dead_symbols::DeleteDeadSymbols),
        Box::new(patches::redundant_overloads::DeleteRedundantOverloads),
        Box::new(patches::builtins_tweaks::FrozendictCovariant),
        Box::new(patches::builtins_tweaks::TypeDictProxyCovariant),
        Box::new(patches::builtins_tweaks::HashableKeyBound),
        Box::new(patches::builtins_tweaks::BorrowingBuiltins),
        Box::new(patches::builtins_tweaks::ObjectFormatSpec),
        Box::new(patches::builtins_tweaks::GenericRange),
        Box::new(patches::not_implemented_type::NotImplementedTypeStatic),
        Box::new(patches::functools_cache::FunctoolsCache),
        Box::new(patches::builtin_functions::BuiltinFunctions),
        Box::new(patches::protocol_keyword::ProtocolKeyword),
        Box::new(patches::property_to_let::PropertyToLet),
        Box::new(patches::stray_comments::DeleteStrayComments),
        Box::new(patches::dead_typevars::DeleteDeadTypevars),
        Box::new(patches::final_modifier::FinalModifier),
        Box::new(patches::final_annotation::FinalAnnotation),
        Box::new(patches::init_shorthand::InitShorthand),
        // reads the same question `init_shorthand` answers for `__init__` — what a
        // `def` returns with its `-> None` gone — for every other `def`. it has to
        // see the overload groups `redundant_overloads` left and the accessors
        // `property_to_let` took away, so it runs after both
        Box::new(patches::redundant_none_return::RedundantNoneReturn),
        Box::new(patches::context_manager_abstract::ContextManagerAbstractEnter),
        Box::new(patches::generator_exceptions::GeneratorExceptions),
        Box::new(patches::arrow_callable::ArrowCallable),
        Box::new(patches::literal_unwrap::UnwrapLiteral),
        Box::new(patches::type_aliases::TypeAliasStatements),
        // runs after the alias statements exist, so an alias promoted from
        // `_X: TypeAlias = …` this pass is a candidate on the next sync
        Box::new(patches::private_type_aliases::PrivateTypeAliases::new(
            private_names.aliases,
        )),
        // `protocol_keyword` above turned `class _X(Protocol)` into
        // `protocol _X`, which is the form the scan looked for
        Box::new(patches::private_protocols::PrivateProtocols::new(
            private_names.protocols,
        )),
        Box::new(patches::homogeneous_tuple::HomogeneousTuple),
        Box::new(patches::any_to_dynamic::AnyToDynamic),
        // `T | None` → `T?`. it runs last of the type-expression rewrites so it
        // sees the arrows, homogeneous tuples and unwrapped literals the earlier
        // ones produced, and marks the optional over whatever they left
        Box::new(patches::optional_marker::OptionalMarker),
        Box::new(patches::strip_typing_imports::StripTypingImports),
    ]
}

/// dotted module name for a typeshed file path relative to `stdlib/`, e.g.
/// `typing.byi` -> `typing`, `os/path.byi` -> `os.path`,
/// `asyncio/__init__.byi` -> `asyncio`
pub(crate) fn module_qualname(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let mut parts: Vec<&str> = path
        .parent()
        .into_iter()
        .flat_map(Path::components)
        .filter_map(|component| component.as_os_str().to_str())
        .collect();
    if stem != "__init__" {
        parts.push(stem);
    }
    Some(parts.join("."))
}

/// the offset just past the newline ending the line `offset` is on
fn line_end(source: &str, offset: TextSize) -> TextSize {
    let start = offset.to_usize();
    let end = source[start..]
        .find('\n')
        .map_or(source.len(), |newline| start + newline + 1);
    TextSize::try_from(end).unwrap_or(offset)
}

/// `from _basedpython_extensions import {name}`, after the imports `body` starts with or else after its
/// docstring. nothing where the module imports it already
pub(crate) fn import_from_extensions_core(body: &[Stmt], source: &str, name: &str) -> Option<Edit> {
    let imported = body.iter().any(|stmt| {
        matches!(stmt, Stmt::ImportFrom(import)
            if import.module.as_deref() == Some("_basedpython_extensions")
                && import.names.iter().any(|alias| alias.name.as_str() == name))
    });
    if imported {
        return None;
    }
    let docstring = body
        .first()
        .filter(|stmt| matches!(stmt, Stmt::Expr(expr) if expr.value.is_string_literal_expr()));
    let last_import = body[usize::from(docstring.is_some())..]
        .iter()
        .take_while(|stmt| matches!(stmt, Stmt::Import(_) | Stmt::ImportFrom(_)))
        .last();
    let (at, before, after) = match (last_import, docstring) {
        (Some(import), _) => (line_end(source, import.end()), "", ""),
        (None, Some(docstring)) => (line_end(source, docstring.end()), "\n", ""),
        (None, None) => (TextSize::default(), "", "\n"),
    };
    Some(Edit {
        start: at.to_usize(),
        end: at.to_usize(),
        replacement: format!("{before}from _basedpython_extensions import {name}\n{after}"),
    })
}

/// deletion edit covering `range` (a statement, decorators included) plus the
/// run of comment lines immediately above it and the trailing newline. stops at
/// the first blank line or code line so an unrelated section header is spared.
/// `range` must begin at the statement's own line (offsets are extended to line
/// bounds, so a mid-line start would swallow preceding code)
pub(crate) fn delete_with_leading_comments(range: TextRange, source: &str) -> Edit {
    let bytes = source.as_bytes();

    // start of the statement's own line (decorators are inside `range`, so this
    // is the `@` or `class`/`def` line)
    let mut start = range.start().to_usize();
    while start > 0 && bytes[start - 1] != b'\n' {
        start -= 1;
    }
    // walk upward over whole comment lines that abut the statement
    while start > 0 {
        // `start` sits just after a newline; find the bounds of the line before it
        let line_end = start - 1; // the '\n'
        let mut line_start = line_end;
        while line_start > 0 && bytes[line_start - 1] != b'\n' {
            line_start -= 1;
        }
        if source[line_start..line_end].trim_start().starts_with('#') {
            start = line_start;
        } else {
            break;
        }
    }

    // extend past the statement's trailing newline
    let mut end = range.end().to_usize();
    while end < bytes.len() && bytes[end] != b'\n' {
        end += 1;
    }
    if end < bytes.len() {
        end += 1;
    }
    Edit {
        start,
        end,
        replacement: String::new(),
    }
}

/// apply `edits` to `source`, returning the new text. edits must be disjoint;
/// applied in reverse start order so earlier offsets remain valid
pub fn apply_edits(source: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|e| std::cmp::Reverse(e.start));
    let mut out = source.to_string();
    let mut last_start = usize::MAX;
    for edit in edits {
        assert!(
            edit.end <= last_start,
            "overlapping edits: {edit:?} overlaps prior at {last_start}"
        );
        last_start = edit.start;
        out.replace_range(edit.start..edit.end, &edit.replacement);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_edits_disjoint() {
        let src = "hello world";
        let edits = vec![
            Edit {
                start: 0,
                end: 5,
                replacement: "HI".into(),
            },
            Edit {
                start: 6,
                end: 11,
                replacement: "THERE".into(),
            },
        ];
        assert_eq!(apply_edits(src, edits), "HI THERE");
    }

    #[test]
    fn the_committed_stubs_carry_every_patch() {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../ty_vendored/vendor/typeshed/stdlib");
        for patches in [all_patches(&root), all_post_patches(&root)] {
            let missing = missing_text(&root, &patches);
            assert!(missing.is_empty(), "{}", missing.join("\n"));
        }
    }

    #[test]
    fn missing_text_looks_in_the_declaration_itself() {
        let root = tempfile::tempdir().unwrap();
        let patches: Vec<Box<dyn Patch>> = vec![Box::new(patches::functools_cache::FunctoolsCache)];
        let expected = patches[0].expected_text();
        let missing_from = |source: &str| {
            fs::write(root.path().join("functools.byi"), source).unwrap();
            missing_text(root.path(), &patches)
        };

        // no stub at all, and a stub with none of the text
        assert_eq!(missing_text(root.path(), &patches).len(), expected.len());
        assert_eq!(missing_from("class Other: ...\n").len(), expected.len());

        // `cache`'s text counts for `cache`, wherever a version guard puts it, and not when
        // another function has it
        let signature = "(user_function: Fn, /) -> _lru_cache_wrapper[Fn]: ...";
        let named =
            |name: &str| format!("if True:\n    def {name}[Fn: (...) -> object]{signature}\n");
        assert_eq!(missing_from(&named("cache")).len(), expected.len() - 1);
        let missing = missing_from(&named("other"));
        assert!(
            missing.iter().any(|line| line
                .starts_with("`functools-cache` expects `functools.cache` to contain `def cache[")),
            "{missing:?}"
        );
    }

    #[test]
    fn syntax_errors_say_where() {
        let path = Path::new("m.byi");
        assert!(syntax_errors(path, "x: int\ny: Callable[[(int) -> str], str]\n").is_empty());
        let errors = syntax_errors(path, "x: int\ny: = 1\n");
        assert!(errors[0].starts_with("m.byi:2: "), "{errors:?}");
    }

    #[test]
    fn apply_edits_empty() {
        assert_eq!(apply_edits("unchanged", vec![]), "unchanged");
    }
}
