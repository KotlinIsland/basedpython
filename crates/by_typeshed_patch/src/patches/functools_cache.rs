//! precise typing for `functools.cache` / `functools.lru_cache`
//!
//! upstream parametrizes `_lru_cache_wrapper` by the return type only, so the
//! cached callable loses its parameter list — `@cache def f(x: int)` accepts
//! `f(1, 2, 3)`. this rewrites the wrapper to capture the *whole* wrapped
//! callable (`_lru_cache_wrapper[Fn]`):
//!
//! - `__call__` is an attribute of type `Fn | ((*: CacheArg, **: CacheArg) -> Never)`.
//!   a call to a union is checked against every member, so the arguments are checked
//!   against the real signature and every one passed must also be a `CacheArg`, the
//!   requirement upstream's `CacheArgT` makes: the wrapper hashes each argument to
//!   build its cache key. the `Never` member drops out of the call's result
//! - a `__get__` overload strips the leading `self` when the wrapper decorates a
//!   method, by generic self-binding. the instance is part of the key, so it must
//!   be a `CacheArg` too
//!
//! `CacheArg` is `Hashable`, except under `maxsize=0` (or a negative `maxsize`, which
//! cpython treats as 0), where the wrapper caches nothing and makes no key, so it is
//! `object`
//!
//! this needs no `ParamSpec` or `Concatenate` spelling — a callable-type bound
//! (`Fn: (...) -> object`) plus generic-self decomposition is enough. the edits
//! are literal, unique fragments that vanish after substitution, so the patch is
//! idempotent and scoped to `functools`

use std::path::Path;

use ruff_python_ast::ModModule;
use ruff_python_parser::Parsed;

use crate::{Edit, Expected, Patch};

pub struct FunctoolsCache;

/// (declaration, exact source fragment, replacement). each fragment is unique within
/// `functools.byi`. `rewrite` skips a fragment it does not find, as on a tree that is
/// already converted; `expected_text` is what notices one that upstream reworded
const REPLACEMENTS: &[(&str, &str, &str)] = &[
    // the wrapper is generic over the whole wrapped callable, not its return type
    (
        "_lru_cache_wrapper",
        "_lru_cache_wrapper[out Element, in CacheArgT = Hashable]",
        "_lru_cache_wrapper[Fn: (...) -> object, in CacheArg = Hashable]",
    ),
    // `__wrapped__` is matched together with `__call__` because
    // `_SingleDispatchMethodCallable` declares the same `__wrapped__`
    (
        "_lru_cache_wrapper",
        "    __wrapped__: Callable[dynamic, Element]\n    def __call__(self, /, *args: CacheArgT, **kwargs: CacheArgT) -> Element:\n        \"\"\"Call self as a function.\"\"\"\n",
        "    __wrapped__: Fn\n    __call__: Fn | ((*: CacheArg, **: CacheArg) -> Never)\n    \"\"\"Call self as a function.\"\"\"\n",
    ),
    (
        "cache",
        "def cache[Element](user_function: Callable[dynamic, Element], /) -> _lru_cache_wrapper[Element]:",
        "def cache[Fn: (...) -> object](user_function: Fn, /) -> _lru_cache_wrapper[Fn]:",
    ),
    (
        "lru_cache",
        "def lru_cache[Element](maxsize: 0 | False, typed: bool = False) -> (Callable[dynamic, Element]) -> _lru_cache_wrapper[Element, object]",
        "def lru_cache[Fn: (...) -> object](maxsize: LiteralRange[None, 1] | False, typed: bool = False) -> (Fn) -> _lru_cache_wrapper[Fn, object]",
    ),
    (
        "lru_cache",
        "def lru_cache[Element](maxsize: int? = 128, typed: bool = False) -> (Callable[dynamic, Element]) -> _lru_cache_wrapper[Element]",
        "def lru_cache[Fn: (...) -> object](maxsize: int? = 128, typed: bool = False) -> (Fn) -> _lru_cache_wrapper[Fn]",
    ),
    (
        "lru_cache",
        "def lru_cache[Element](maxsize: Callable[dynamic, Element], typed: bool = False) -> _lru_cache_wrapper[Element]",
        "def lru_cache[Fn: (...) -> object](maxsize: Fn, typed: bool = False) -> _lru_cache_wrapper[Fn]",
    ),
];

/// our own `__get__` overload marker (distinct from functools' other `__get__`s),
/// used to skip re-inserting on an already-converted tree
const GET_MARKER: &str = "def __get__[S, Parameters: (...), R](self: _lru_cache_wrapper[(S, **Parameters) -> R, CacheArg]";

/// the member the `__get__` overloads are inserted before (unique to `_lru_cache_wrapper`)
const GET_ANCHOR: &str = "    def cache_info(self) -> _CacheInfo:";

impl Patch for FunctoolsCache {
    fn name(&self) -> &'static str {
        "functools-cache"
    }

    fn target_symbols(&self) -> &'static [&'static str] {
        &[
            "functools._lru_cache_wrapper",
            "functools.cache",
            "functools.lru_cache",
        ]
    }

    fn rewrite(&self, module_path: &Path, parsed: &Parsed<ModModule>, source: &str) -> Vec<Edit> {
        if crate::module_qualname(module_path).as_deref() != Some("functools") {
            return Vec::new();
        }
        let mut edits = Vec::new();
        // the `maxsize` overload that makes no key reads `LiteralRange`
        edits.extend(crate::import_from_extensions_core(
            &parsed.syntax().body,
            source,
            "LiteralRange",
        ));
        for (_, old, new) in REPLACEMENTS {
            if let Some(start) = source.find(old) {
                edits.push(Edit {
                    start,
                    end: start + old.len(),
                    replacement: (*new).to_string(),
                });
            }
        }
        // strip the receiver when the wrapper decorates a method (descriptor
        // access); the `instance: None` overload keeps class-level access
        // returning the wrapper. anchored before `cache_info` (unique to
        // `_lru_cache_wrapper`), guarded on our own marker so a re-run doesn't
        // stack a second pair (functools has unrelated `__get__`s elsewhere)
        if !source.contains(GET_MARKER) {
            if let Some(start) = source.find(GET_ANCHOR) {
                edits.push(Edit {
                    start,
                    end: start,
                    replacement: "    def __get__(self, instance: None, owner: type | None = None) -> Self\n    \
def __get__[S, Parameters: (...), R](self: _lru_cache_wrapper[(S, **Parameters) -> R, CacheArg], instance: S & CacheArg, owner: type | None = None) -> _lru_cache_wrapper[(**Parameters) -> R, CacheArg]\n\n"
                        .to_string(),
                });
            }
        }
        edits
    }

    fn expected_text(&self) -> Vec<Expected> {
        REPLACEMENTS
            .iter()
            .map(|(declaration, _, new)| (*declaration, *new))
            .chain([("_lru_cache_wrapper", GET_MARKER)])
            .map(|(declaration, text)| Expected {
                module: "functools",
                declaration,
                text,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruff_python_ast::PySourceType;
    use ruff_python_parser::parse_unchecked_source;

    use crate::apply_edits;

    fn run(src: &str) -> String {
        let parsed = parse_unchecked_source(src, PySourceType::BasedPythonStub);
        let edits = FunctoolsCache.rewrite(Path::new("functools.byi"), &parsed, src);
        apply_edits(src, edits)
    }

    #[test]
    fn rewrites_wrapper_cache_and_lru_cache() {
        let src = "\
\"\"\"doc\"\"\"

from collections.abc import Hashable
from typing_extensions import Self

final class _lru_cache_wrapper[out Element, in CacheArgT = Hashable]:
    __wrapped__: Callable[dynamic, Element]
    def __call__(self, /, *args: CacheArgT, **kwargs: CacheArgT) -> Element:
        \"\"\"Call self as a function.\"\"\"

    def cache_info(self) -> _CacheInfo:
        \"\"\"Report cache statistics\"\"\"

    def cache_parameters(self) -> _CacheParameters
    def __copy__(self) -> Self

class cached_property[out Element]:
    def __get__(self, instance: object, owner: type | None = None) -> Element

def lru_cache[Element](maxsize: 0 | False, typed: bool = False) -> (Callable[dynamic, Element]) -> _lru_cache_wrapper[Element, object]:
    \"\"\"doc\"\"\"
def lru_cache[Element](maxsize: int? = 128, typed: bool = False) -> (Callable[dynamic, Element]) -> _lru_cache_wrapper[Element]
def lru_cache[Element](maxsize: Callable[dynamic, Element], typed: bool = False) -> _lru_cache_wrapper[Element]
def cache[Element](user_function: Callable[dynamic, Element], /) -> _lru_cache_wrapper[Element]:
    \"\"\"doc\"\"\"

class _SingleDispatchMethodCallable[in out Element]:
    __wrapped__: Callable[dynamic, Element]
";
        let expected = "\
\"\"\"doc\"\"\"

from collections.abc import Hashable
from typing_extensions import Self
from _basedpython_extensions import LiteralRange

final class _lru_cache_wrapper[Fn: (...) -> object, in CacheArg = Hashable]:
    __wrapped__: Fn
    __call__: Fn | ((*: CacheArg, **: CacheArg) -> Never)
    \"\"\"Call self as a function.\"\"\"

    def __get__(self, instance: None, owner: type | None = None) -> Self
    def __get__[S, Parameters: (...), R](self: _lru_cache_wrapper[(S, **Parameters) -> R, CacheArg], instance: S & CacheArg, owner: type | None = None) -> _lru_cache_wrapper[(**Parameters) -> R, CacheArg]

    def cache_info(self) -> _CacheInfo:
        \"\"\"Report cache statistics\"\"\"

    def cache_parameters(self) -> _CacheParameters
    def __copy__(self) -> Self

class cached_property[out Element]:
    def __get__(self, instance: object, owner: type | None = None) -> Element

def lru_cache[Fn: (...) -> object](maxsize: LiteralRange[None, 1] | False, typed: bool = False) -> (Fn) -> _lru_cache_wrapper[Fn, object]:
    \"\"\"doc\"\"\"
def lru_cache[Fn: (...) -> object](maxsize: int? = 128, typed: bool = False) -> (Fn) -> _lru_cache_wrapper[Fn]
def lru_cache[Fn: (...) -> object](maxsize: Fn, typed: bool = False) -> _lru_cache_wrapper[Fn]
def cache[Fn: (...) -> object](user_function: Fn, /) -> _lru_cache_wrapper[Fn]:
    \"\"\"doc\"\"\"

class _SingleDispatchMethodCallable[in out Element]:
    __wrapped__: Callable[dynamic, Element]
";
        assert_eq!(run(src), expected);
        // idempotent: the fragments are gone after the first pass
        assert_eq!(run(expected), expected);
    }

    #[test]
    fn skips_non_functools() {
        let parsed = parse_unchecked_source(
            "final class _lru_cache_wrapper[out Element]: ...\n",
            PySourceType::BasedPythonStub,
        );
        let edits = FunctoolsCache.rewrite(Path::new("other.byi"), &parsed, "irrelevant");
        assert!(edits.is_empty());
    }
}
