//! the name a lowering passes to the typing factory it writes a definition as, `NewType`,
//! `TypeVar`, `TypeAliasType`, `sentinel` and the rest, which is the definition's own name
//! qualified by the classes it stands in
//!
//! pickle finds a class attribute by its path from the module, and a function's locals by no
//! path at all, so the classes are the ones back to the nearest function or the module, as
//! the checker's `mismatched-*-name` rules expect:
//!
//! ```python
//! class A:
//!     class B:
//!         N = NewType("A.B.N", int)
//!
//! def f():
//!     class C:
//!         N = NewType("C.N", int)
//!     M = NewType("M", int)
//! ```
//!
//! each class is named as the output spells it, which a visibility keyword may rename. a
//! name a class body declares `global` or `nonlocal` binds in the module or a function, so
//! it is left unqualified

use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_stmt};
use ruff_python_ast::{Stmt, StmtClassDef, StmtGlobal, StmtNonlocal};
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::modifiers::{ClassPlace, renamed_class};
use super::repeated_underscore::WrittenNames;

/// the path of classes each class body of a module is nested in
pub(crate) struct QualifiedNames {
    bodies: Vec<Body>,
}

/// a class or function body of the module
struct Body {
    range: TextRange,
    /// the path of a class body's classes, outermost first and joined with `.`, and `None`
    /// for a function's
    path: Option<String>,
    /// the names the body declares `global` or `nonlocal`
    escaped: Vec<Name>,
}

impl QualifiedNames {
    /// the paths of every body of `stmts`, the module `source` parses to, where `visibility`
    /// are the renames a visibility keyword asks for
    pub(crate) fn collect(
        source: &str,
        written: WrittenNames,
        stmts: &[Stmt],
        visibility: &[(TextRange, String)],
    ) -> Self {
        let mut collector = Collector {
            source,
            written,
            visibility,
            scopes: Vec::new(),
            bodies: Vec::new(),
        };
        collector.visit_body(stmts);
        Self {
            bodies: collector.bodies,
        }
    }

    /// `name`, which a statement written at `at` binds, qualified by the classes the
    /// statement stands in
    pub(crate) fn qualify(&self, at: TextSize, name: &str) -> String {
        // bodies nest, so the innermost body around `at` is the one starting last
        let innermost = self
            .bodies
            .iter()
            .filter(|body| body.range.contains(at))
            .max_by_key(|body| body.range.start());
        match innermost {
            Some(Body {
                path: Some(path),
                escaped,
                ..
            }) if !escaped.iter().any(|escaped| escaped == name) => format!("{path}.{name}"),
            _ => name.to_owned(),
        }
    }
}

/// what `class`, declared at `place`, is read as in the output: the name a visibility keyword
/// gives it, or the one it is written with
pub(crate) fn class_written_as(
    source: &str,
    written: WrittenNames,
    visibility: &[(TextRange, String)],
    class: &StmtClassDef,
    place: ClassPlace,
) -> String {
    renamed_class(source, written, class, place).unwrap_or_else(|| {
        visibility
            .iter()
            .find(|(renamed, _)| *renamed == class.name.range())
            .map_or(class.name.as_str(), |(_, written)| written.as_str())
            .to_owned()
    })
}

/// the range the body of `definition` is written in, from the end of the last part of its
/// `header` to the end of the definition. a definition the parser writes for a basedpython
/// construct need not span its header, and has no body written in the source
fn body_range<const N: usize>(
    header: [Option<TextRange>; N],
    definition: TextRange,
) -> Option<TextRange> {
    let header_end = header.into_iter().flatten().map(TextRange::end).max()?;
    (header_end <= definition.end()).then(|| TextRange::new(header_end, definition.end()))
}

struct Collector<'a> {
    source: &'a str,
    written: WrittenNames<'a>,
    visibility: &'a [(TextRange, String)],
    /// the scope each definition around the statement being visited opens, innermost last:
    /// a class body's path, or `None` for a function's body, with the index of its body in
    /// `bodies` where it has one
    scopes: Vec<(Option<String>, Option<usize>)>,
    bodies: Vec<Body>,
}

impl<'ast> Visitor<'ast> for Collector<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        let scope = match stmt {
            Stmt::ClassDef(class) => {
                let place = match self.scopes.last() {
                    None => ClassPlace::Module,
                    Some((Some(_), _)) => ClassPlace::ClassBody,
                    Some((None, _)) => ClassPlace::Function,
                };
                let name =
                    class_written_as(self.source, self.written, self.visibility, class, place);
                let path = match self.scopes.last() {
                    Some((Some(path), _)) => format!("{path}.{name}"),
                    _ => name,
                };
                let header = [
                    Some(class.name.range()),
                    class.type_params.as_deref().map(Ranged::range),
                    class.arguments.as_deref().map(Ranged::range),
                ];
                Some((body_range(header, class.range()), Some(path)))
            }
            Stmt::FunctionDef(function) => {
                let header = [
                    Some(function.name.range()),
                    function.type_params.as_deref().map(Ranged::range),
                    Some(function.parameters.range()),
                    function.returns.as_deref().map(Ranged::range),
                    function.raises.as_deref().map(Ranged::range),
                ];
                Some((body_range(header, function.range()), None))
            }
            Stmt::Global(StmtGlobal { names, .. }) | Stmt::Nonlocal(StmtNonlocal { names, .. }) => {
                if let Some((_, Some(body))) = self.scopes.last()
                    && let Some(body) = self.bodies.get_mut(*body)
                {
                    body.escaped
                        .extend(names.iter().map(|name| name.id.clone()));
                }
                None
            }
            _ => None,
        };
        let Some((range, path)) = scope else {
            walk_stmt(self, stmt);
            return;
        };
        let body = range.map(|range| {
            self.bodies.push(Body {
                range,
                path: path.clone(),
                escaped: Vec::new(),
            });
            self.bodies.len() - 1
        });
        self.scopes.push((path, body));
        walk_stmt(self, stmt);
        self.scopes.pop();
    }
}
