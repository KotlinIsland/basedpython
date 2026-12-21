//! access sites of a member declared with a visibility keyword (basedpython)
//!
//! a visibility keyword renames the member it is written on: `private def
//! helper()` in a class body lowers to `def __helper()`, which python
//! name-mangles to `_A__helper` while class `A`'s body is executed, and
//! `protected def helper()` lowers to `def _helper()`. Either way the access
//! sites keep the name the source wrote, so they have to be pointed at the same
//! attribute:
//!
//! ```by
//! class A:
//!     private def helper(self) -> int:
//!         return 1
//!
//!     def use(self) -> int:
//!         return self.helper()
//! ```
//!
//! →
//!
//! ```python
//! class A:
//!     def __helper(self) -> int:
//!         return 1
//!
//!     def use(self) -> int:
//!         return self._A__helper()
//! ```
//!
//! the mangled name is written out rather than left to python: python mangles
//! lexically, so `self.__helper` would mean `_B__helper` in a subclass's body
//! and `__helper` outside a class altogether, while `_A__helper` names the same
//! attribute from every one of those places

use std::collections::HashSet;

use ruff_python_ast::helpers::{MemberVisibility, declaration_marker_visibility};
use ruff_python_ast::statement_visitor::{self, StatementVisitor};
use ruff_python_ast::visitor::{Visitor, walk_except_handler, walk_expr, walk_pattern, walk_stmt};
use ruff_python_ast::{self as ast, Expr, ExprContext, Stmt};
use ruff_python_stdlib::basedpython::visibility_rename;
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::ast_driver::{PassContext, TextFunction, TypeAwarePass};
use super::repeated_underscore::WrittenNames;
use super::source_util::header_end;
use crate::functions::FunctionRecord;
use crate::type_info::TypeInfo;

pub(crate) struct VisibilityRenamePass {
    /// the rewrite of each name a visibility keyword renames, [`collect`]ed ahead of every pass
    pub(crate) rewrites: Rewrites,
}

/// what a visibility keyword renames, [`collect`]ed ahead of every pass
pub(crate) struct Rewrites {
    /// what each name a visibility keyword renames is written as, where it stands
    pub(crate) names: Vec<(TextRange, String)>,
    /// the rewrites of `names` that rename a function the author wrote without the keyword,
    /// which shares its name with a module-level `private` symbol
    functions: Vec<TextFunction>,
}

/// what each name a visibility keyword renames is written as, where it stands
pub(crate) fn collect(stmts: &[Stmt], types: &dyn TypeInfo, written: WrittenNames) -> Rewrites {
    let module_private: HashSet<String> = types.private_module_symbols().into_iter().collect();
    let mut declarations = RenamedDeclarations::default();
    declarations.visit_body(stmts);
    let mut renamer = Renamer {
        types,
        written,
        edits: Vec::new(),
        functions: Vec::new(),
        header_end: TextSize::new(0),
        module_private,
        declarations: declarations.targets,
        scope: LexicalScope::Module,
        globals: HashSet::new(),
    };
    for stmt in stmts {
        renamer.visit_stmt(stmt);
    }
    Rewrites {
        names: renamer.edits,
        functions: renamer.functions,
    }
}

impl TypeAwarePass for VisibilityRenamePass {
    fn lowering(&self) -> Option<super::ast_driver::Lowering> {
        Some(super::ast_driver::Lowering::VisibilityRename)
    }

    /// a private definition it renames is written under its mangled name, without the
    /// `private` keyword
    fn subsumes(&self) -> &'static [super::ast_driver::Lowering] {
        &[super::ast_driver::Lowering::Modifiers]
    }

    fn run(&self, _stmts: &[Stmt], _types: &dyn TypeInfo, ctx: &mut PassContext) {
        ctx.text_edits.extend(self.rewrites.names.iter().cloned());
        ctx.text_functions
            .extend(self.rewrites.functions.iter().cloned());
    }
}

/// every name a visibility keyword gives a member a class body binds, `_step` for `protected
/// step: int = 2` and `__bump` for `private def bump(self)`, at any depth, which no name a
/// lowering picks may be: the class body reads such a name as its member
pub(crate) fn member_names(stmts: &[Stmt], source: &str) -> Vec<String> {
    struct Members<'src> {
        source: &'src str,
        class_body: bool,
        names: Vec<String>,
    }

    impl Members<'_> {
        fn keyword(&self, decorators: &[ast::Decorator]) -> MemberVisibility {
            decorators
                .iter()
                .find_map(|decorator| match &decorator.expression {
                    Expr::Name(name)
                        if super::source_util::is_synthetic_decorator(self.source, decorator) =>
                    {
                        match name.id.as_str() {
                            "private" => Some(MemberVisibility::Private),
                            "protected" => Some(MemberVisibility::Protected),
                            _ => None,
                        }
                    }
                    _ => None,
                })
                .unwrap_or(MemberVisibility::Public)
        }

        fn member(&mut self, name: &str, visibility: MemberVisibility) {
            if self.class_body
                && let Some(renamed) = visibility_rename(name, visibility.name_prefix())
            {
                self.names.push(renamed);
            }
        }

        fn scope(&mut self, body: &[Stmt], class_body: bool) {
            let enclosing = std::mem::replace(&mut self.class_body, class_body);
            self.visit_body(body);
            self.class_body = enclosing;
        }
    }

    impl<'a> StatementVisitor<'a> for Members<'_> {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            match stmt {
                Stmt::ClassDef(class) => {
                    self.member(&class.name, self.keyword(&class.decorator_list));
                    self.scope(&class.body, true);
                }
                Stmt::FunctionDef(function) => {
                    self.member(&function.name, self.keyword(&function.decorator_list));
                    self.scope(&function.body, false);
                }
                Stmt::AnnAssign(assign) => {
                    if let Expr::Name(name) = assign.target.as_ref() {
                        self.member(&name.id, declaration_marker_visibility(&assign.annotation));
                    }
                }
                _ => statement_visitor::walk_stmt(self, stmt),
            }
        }
    }

    let mut members = Members {
        source,
        class_body: false,
        names: Vec::new(),
    };
    members.visit_body(stmts);
    members.names
}

/// the names a declaration's own lowering renames — every annotated target whose
/// marker carries a visibility keyword, at any depth. the `modifiers` pass writes
/// those along with the keyword prefix it erases, so they are not references for
/// this pass to rename a second time. a type alias's name is not among them:
/// `modifiers` only erases its keyword, and the name is renamed here like every
/// other reference to it
#[derive(Default)]
struct RenamedDeclarations {
    targets: HashSet<TextRange>,
}

impl<'a> StatementVisitor<'a> for RenamedDeclarations {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if let Stmt::AnnAssign(assign) = stmt
            && declaration_marker_visibility(&assign.annotation) != MemberVisibility::Public
            && let Expr::Name(name) = assign.target.as_ref()
        {
            self.targets.insert(name.range);
        }
        statement_visitor::walk_stmt(self, stmt);
    }
}

/// the name the reference `name` is written under, when a visibility keyword renamed what
/// it reads: a module-level `private` symbol, given the module's `module_private` names, or a
/// bare name in a class body that is one of the class's own restricted members
///
/// a reference is renamed only when it reads the renamed binding — a parameter, a local or a
/// class attribute that shares the name is a different binding, and renaming it would split
/// it from its uses — so ty is asked where each resolves
fn renamed_reference(
    types: &dyn TypeInfo,
    written: WrittenNames,
    module_private: &HashSet<String>,
    name: &ast::ExprName,
) -> Option<String> {
    // a name the parser synthesized has no source to rename
    if name.ctx == ExprContext::Invalid || name.range.is_empty() {
        return None;
    }
    if module_private.contains(name.id.as_str())
        && types.resolves_to_module_scope(name) == Some(true)
    {
        return Some(written.module_private(name.id.as_str()));
    }
    types.class_body_member_name(name)
}

/// the kind of scope a statement is directly in
#[derive(Clone, Copy, PartialEq, Eq)]
enum LexicalScope {
    Module,
    Class,
    Function,
}

/// the names a function body declares `global` — python's `global` holds for the
/// whole body, wherever in it the statement is written, and not for a nested
/// function or class
fn declared_globals(body: &[Stmt]) -> HashSet<String> {
    #[derive(Default)]
    struct Globals(HashSet<String>);
    impl<'a> StatementVisitor<'a> for Globals {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            match stmt {
                Stmt::Global(global) => {
                    self.0
                        .extend(global.names.iter().map(|name| name.as_str().to_owned()));
                }
                Stmt::FunctionDef(_) | Stmt::ClassDef(_) => {}
                _ => statement_visitor::walk_stmt(self, stmt),
            }
        }
    }
    let mut globals = Globals::default();
    globals.visit_body(body);
    globals.0
}

/// whether a `def` or `class` carries the synthetic decorator a visibility
/// keyword parses to — its name is then renamed by the `modifiers` pass
fn has_visibility_modifier(decorators: &[ast::Decorator]) -> bool {
    decorators.iter().any(|decorator| {
        matches!(
            &decorator.expression,
            Expr::Name(name)
                if name.ctx == ExprContext::Invalid
                    && matches!(name.id.as_str(), "private" | "protected")
        )
    })
}

struct Renamer<'a> {
    types: &'a dyn TypeInfo,
    written: WrittenNames<'a>,
    edits: Vec<(ruff_text_size::TextRange, String)>,
    /// the edits of `edits` that rename a function
    functions: Vec<TextFunction>,
    /// the offset past the enclosing `def`'s header, or zero outside one
    header_end: TextSize,
    /// the module-level names this file declares `private`
    module_private: HashSet<String>,
    /// see [`RenamedDeclarations`]
    declarations: HashSet<TextRange>,
    /// the kind of scope the statement being visited is directly in
    scope: LexicalScope,
    /// the names the enclosing function declares `global`
    globals: HashSet<String>,
}

impl Renamer<'_> {
    /// `__slots__` and `__match_args__` name members by string, so a string that
    /// names a member a visibility keyword renames is renamed too. python mangles a
    /// `__slots__` entry as it does the class body's own names, so it takes the
    /// class-body spelling; `__match_args__` is read with `getattr`, which does not,
    /// so it takes the spelling that reaches the attribute from anywhere
    fn rename_member_name_lists(&mut self, class: &ast::StmtClassDef) {
        for stmt in &class.body {
            let (targets, value) = match stmt {
                Stmt::Assign(assign) => (assign.targets.as_slice(), assign.value.as_ref()),
                Stmt::AnnAssign(assign) => match &assign.value {
                    Some(value) => (std::slice::from_ref(assign.target.as_ref()), value.as_ref()),
                    None => continue,
                },
                _ => continue,
            };
            let Some(list) = targets.iter().find_map(|target| match target {
                Expr::Name(name) if matches!(name.id.as_str(), "__slots__" | "__match_args__") => {
                    Some(name.id.as_str())
                }
                _ => None,
            }) else {
                continue;
            };
            let elements = match value {
                Expr::Tuple(tuple) => tuple.elts.as_slice(),
                Expr::List(list) => list.elts.as_slice(),
                Expr::Set(set) => set.elts.as_slice(),
                Expr::StringLiteral(_) => std::slice::from_ref(value),
                _ => continue,
            };
            for element in elements {
                let Expr::StringLiteral(string) = element else {
                    continue;
                };
                let [part] = string.value.as_slice() else {
                    continue;
                };
                let Some((in_body, anywhere)) = self
                    .types
                    .class_member_spellings(class, part.value.as_ref())
                else {
                    continue;
                };
                let renamed = if list == "__slots__" {
                    in_body
                } else {
                    anywhere
                };
                self.edits.push((part.content_range(), renamed));
            }
        }
    }

    /// whether a binding of `name` written here binds the module's private
    /// symbol — at module level, or in a function that declares it `global`
    fn binds_module(&self, name: &str) -> bool {
        self.module_private.contains(name)
            && match self.scope {
                LexicalScope::Module => true,
                LexicalScope::Function => self.globals.contains(name),
                LexicalScope::Class => false,
            }
    }

    /// renames an identifier that binds a module-level private symbol
    fn rename_binding(&mut self, name: &ast::Identifier) {
        if self.binds_module(name.as_str()) {
            self.edits
                .push((name.range, self.written.module_private(name.as_str())));
        }
    }

    /// renames the name of a function that binds a module-level private symbol, which then runs
    /// under that symbol's name. a name the rename leaves as it is stays the author's own text
    fn rename_function(&mut self, name: &ast::Identifier) {
        if !self.binds_module(name.as_str()) {
            return;
        }
        let renamed = self.written.module_private(name.as_str());
        if renamed == name.as_str() {
            return;
        }
        self.functions.push(TextFunction {
            range: name.range,
            name: 0..renamed.len(),
            text: renamed.clone(),
            record: FunctionRecord::Renamed { name: name.range },
        });
        self.edits.push((name.range, renamed));
    }

    /// an import that rebinds a module-level private symbol binds its
    /// underscored name instead. an alias is renamed; an import written without
    /// one gains one, since the name after `import` is what is being imported
    fn rename_import_binding(&mut self, alias: &ast::Alias, plain_import: bool) {
        let name = alias.name.as_str();
        let bound = match &alias.asname {
            Some(asname) => asname.as_str(),
            None if plain_import => name.split('.').next().unwrap_or(name),
            None => name,
        };
        if !self.binds_module(bound) {
            return;
        }
        let renamed = self.written.module_private(bound);
        match &alias.asname {
            Some(asname) => self.edits.push((asname.range, renamed)),
            // `import a.b` binds its top-level package, which no alias keeps: the
            // checker reports the rebinding instead
            None if plain_import && name.contains('.') => {}
            None => self.edits.push((
                TextRange::empty(alias.name.range.end()),
                format!(" as {renamed}"),
            )),
        }
    }
}

impl<'ast> Visitor<'ast> for Renamer<'_> {
    fn visit_except_handler(&mut self, handler: &'ast ast::ExceptHandler) {
        let ast::ExceptHandler::ExceptHandler(handler_node) = handler;
        if let Some(name) = &handler_node.name {
            self.rename_binding(name);
        }
        walk_except_handler(self, handler);
    }

    fn visit_pattern(&mut self, pattern: &'ast ast::Pattern) {
        match pattern {
            ast::Pattern::MatchAs(ast::PatternMatchAs {
                name: Some(name), ..
            })
            | ast::Pattern::MatchStar(ast::PatternMatchStar {
                name: Some(name), ..
            }) => self.rename_binding(name),
            ast::Pattern::MatchMapping(mapping) => {
                for item in &mapping.items {
                    if let ast::MappingPatternItem::Rest(name) = item {
                        self.rename_binding(name);
                    }
                }
            }
            // `case A(x=...)` reads `x` off the subject, so it names the attribute
            // an access would
            ast::Pattern::MatchClass(class_pattern) => {
                for keyword in class_pattern.arguments.iter_keywords() {
                    if let Some(renamed) = self
                        .types
                        .class_pattern_keyword_name(class_pattern, keyword.attr.as_str())
                    {
                        self.edits.push((keyword.attr.range, renamed));
                    }
                }
            }
            _ => {}
        }
        walk_pattern(self, pattern);
    }

    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        // a statement the parser synthesized from an `init(…)` parameter carries
        // that parameter's range, so it sits inside the signature rather than the
        // body. an edit keyed on one would rename the parameter; the `init_method`
        // pass writes those lines itself, visibility spelled out and all
        if stmt.range().start() < self.header_end {
            return;
        }
        // `global count` names the module's binding by definition, so it follows
        // the rename wherever it is written
        if let Stmt::Global(global) = stmt {
            for name in &global.names {
                if self.module_private.contains(name.as_str()) {
                    self.edits
                        .push((name.range, self.written.module_private(name.as_str())));
                }
            }
        }
        match stmt {
            Stmt::FunctionDef(function) => {
                if !has_visibility_modifier(&function.decorator_list) {
                    self.rename_function(&function.name);
                }
                let enclosing = (
                    std::mem::replace(&mut self.header_end, header_end(function)),
                    std::mem::replace(&mut self.scope, LexicalScope::Function),
                    std::mem::replace(&mut self.globals, declared_globals(&function.body)),
                );
                walk_stmt(self, stmt);
                (self.header_end, self.scope, self.globals) = enclosing;
                return;
            }
            Stmt::ClassDef(class) => {
                if !has_visibility_modifier(&class.decorator_list) {
                    self.rename_binding(&class.name);
                }
                self.rename_member_name_lists(class);
                let enclosing = std::mem::replace(&mut self.scope, LexicalScope::Class);
                walk_stmt(self, stmt);
                self.scope = enclosing;
                return;
            }
            Stmt::Import(import) => {
                for alias in &import.names {
                    self.rename_import_binding(alias, true);
                }
            }
            Stmt::ImportFrom(import) => {
                for alias in &import.names {
                    if alias.name.as_str() != "*" {
                        self.rename_import_binding(alias, false);
                    }
                }
            }
            _ => {}
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Name(name) = expr
            && !self.declarations.contains(&name.range)
            && let Some(renamed) =
                renamed_reference(self.types, self.written, &self.module_private, name)
        {
            self.edits.push((name.range, renamed));
        }
        if let Expr::Attribute(attribute) = expr
            && let Some(mangled) = self.types.restricted_member_name(attribute)
        {
            self.edits.push((attribute.attr.range(), mangled));
        }
        walk_expr(self, expr);
    }
}

#[cfg(test)]
mod tests {
    use crate::{Config, transpile};
    use indoc::indoc;

    fn out(input: &str) -> String {
        transpile(input, &Config::test_default()).unwrap()
    }

    #[test]
    fn a_call_reaches_the_mangled_definition() {
        let out = out(indoc! {"
            class A:
                private def helper(self) -> int:
                    return 1

                def use(self) -> int:
                    return self.helper()
        "});
        assert!(out.contains("def __helper(self) -> int:"), "got:\n{out}");
        assert!(out.contains("return self._A__helper()"), "got:\n{out}");
    }

    #[test]
    fn a_call_from_a_nested_scope_reaches_the_declaring_class() {
        // the comprehension is its own scope, and python mangles lexically —
        // the declaring class is what the written-out name records
        let out = out(indoc! {"
            class A:
                private def helper(self) -> int:
                    return 1

                def use(self) -> list[int]:
                    return [self.helper() for _ in range(2)]
        "});
        assert!(out.contains("[self._A__helper() for _"), "got:\n{out}");
    }

    #[test]
    fn a_protected_member_keeps_one_name_across_the_hierarchy() {
        // `protected` renames to `_helper`, which python does not mangle, so a
        // subclass reaches the same attribute under the same name
        let out = out(indoc! {"
            class A:
                protected def helper(self) -> int:
                    return 1

            class B(A):
                def use(self) -> int:
                    return self.helper()
        "});
        assert!(out.contains("def _helper(self) -> int:"), "got:\n{out}");
        assert!(out.contains("return self._helper()"), "got:\n{out}");
    }

    #[test]
    fn a_private_attribute_is_reached_by_its_mangled_name() {
        let out = out(indoc! {"
            class A:
                private count: int = 0

                def bump(self) -> int:
                    self.count = self.count + 1
                    return self.count
        "});
        assert!(out.contains("__count: int = 0"), "got:\n{out}");
        assert!(
            out.contains("self._A__count = self._A__count + 1"),
            "got:\n{out}"
        );
    }

    #[test]
    fn an_init_parameter_attribute_is_reached_by_the_name_it_was_written_with() {
        // the parameter keeps its own name; only the attribute is renamed
        let out = out(indoc! {"
            class A:
                init(private let x: int)

                def get(self) -> int:
                    return self.x
        "});
        assert!(out.contains("def __init__(self, x: int):"), "got:\n{out}");
        assert!(out.contains("self.__x: int = x"), "got:\n{out}");
        assert!(out.contains("return self._A__x"), "got:\n{out}");
    }

    #[test]
    fn a_visibility_keyword_composes_with_a_class_variable() {
        let out = out(indoc! {"
            class Outer:
                private class var count: int = 0
                protected class let LIMIT: int = 3
                private class total = 0

                def read(self) -> int:
                    return self.count + self.LIMIT + self.total
        "});
        assert!(out.contains("__count: ClassVar[int] = 0"), "got:\n{out}");
        assert!(out.contains("_LIMIT: Final[int] = 3"), "got:\n{out}");
        assert!(out.contains("__total: ClassVar = 0"), "got:\n{out}");
        assert!(
            out.contains("return self._Outer__count + self._LIMIT + self._Outer__total"),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_class_variable_is_reached_through_the_class_object() {
        // python mangles the declaration in the class body, so an access through
        // the class itself has to name the same attribute
        let out = out(indoc! {"
            class Registry:
                private class var made: int = 0

                @classmethod
                def total(cls) -> int:
                    return cls.made

                def bump(self) -> None:
                    Registry.made += 1
        "});
        assert!(out.contains("return cls._Registry__made"), "got:\n{out}");
        assert!(out.contains("Registry._Registry__made += 1"), "got:\n{out}");
    }

    /// a private type alias in a class body is declared under the name python mangles, and
    /// read by the mangled name itself, which an annotation python keeps as a string
    /// still resolves by
    #[test]
    fn a_private_class_type_alias_is_declared_mangled() {
        let source = indoc! {"
            class Shape:
                private type Size = int | str
                type Sizes = list[Size]

                width: Size = 1

                def area(self) -> Size:
                    return self.width

                def scaled[T](self, by: T) -> Size:
                    return self.width
        "};
        let native = transpile(
            source,
            &Config {
                min_version: crate::PythonVersion::PY312,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            native.contains("    type __Size = int | str\n"),
            "got:\n{native}"
        );
        assert!(
            native.contains("    type Sizes = list[_Shape__Size]\n"),
            "got:\n{native}"
        );
        assert!(
            native.contains("    width: _Shape__Size = 1\n"),
            "got:\n{native}"
        );
        assert!(
            native.contains("    def area(self) -> _Shape__Size:\n"),
            "got:\n{native}"
        );
        // a generic method's signature is its own scope, which reads the class's names
        assert!(
            native.contains("    def scaled[T](self, by: T) -> _Shape__Size:\n"),
            "got:\n{native}"
        );

        // below 3.12 the statement is a `TypeAliasType` call, which names the alias too
        let polyfilled = transpile(
            source,
            &Config {
                min_version: crate::PythonVersion::PY310,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            polyfilled.contains("    __Size = TypeAliasType(\"Shape.__Size\", int | str)\n"),
            "got:\n{polyfilled}"
        );
        assert!(
            polyfilled.contains("    Sizes = TypeAliasType(\"Shape.Sizes\", list[_Shape__Size])\n"),
            "got:\n{polyfilled}"
        );
        assert!(
            polyfilled.contains("    width: _Shape__Size = 1\n"),
            "got:\n{polyfilled}"
        );
    }

    #[test]
    fn a_module_level_private_variable_is_renamed_where_it_is_the_symbol() {
        let out = out(indoc! {"
            private count: int = 0

            def bump() -> int:
                global count
                count = count + 1
                return count

            def shadow(count: int) -> int:
                return count

            class Holder:
                count = 5

                def get(self) -> int:
                    return count
        "});
        assert!(out.contains("_count: int = 0"), "got:\n{out}");
        assert!(out.contains("global _count"), "got:\n{out}");
        assert!(out.contains("_count = _count + 1"), "got:\n{out}");
        // a parameter and a class attribute that share the name are bindings of
        // their own, and are left alone with every use of them
        assert!(
            out.contains("def shadow(count: int) -> int:\n    return count\n"),
            "got:\n{out}"
        );
        assert!(out.contains("class Holder:\n    count"), "got:\n{out}");
        // a method reads past its class body to the module
        assert!(out.contains("        return _count"), "got:\n{out}");
    }

    #[test]
    fn a_member_is_renamed_wherever_the_class_body_declares_it() {
        // a declaration inside a nested block, a decorated method and a nested
        // class are members like any other, and a bare name in the class body
        // reads the declaration under its mangled name, as an annotation python
        // keeps as a string has to
        let out = out(indoc! {"
            class Shape:
                if True:
                    private sides: int = 3
                private scale: int = 2
                doubled = scale * 2

                private class Inner:
                    pass

                @staticmethod
                private def make() -> int:
                    return 4

                def area(self) -> int:
                    return self.sides * self.scale + self.make()

                def inner(self) -> object:
                    return Shape.Inner()
        "});
        assert!(out.contains("        __sides: int = 3"), "got:\n{out}");
        assert!(
            out.contains("doubled: int = _Shape__scale * 2"),
            "got:\n{out}"
        );
        assert!(out.contains("class __Inner:"), "got:\n{out}");
        assert!(out.contains("    def __make() -> int:"), "got:\n{out}");
        assert!(
            out.contains("self._Shape__sides * self._Shape__scale + self._Shape__make()"),
            "got:\n{out}"
        );
        assert!(out.contains("return Shape._Shape__Inner()"), "got:\n{out}");
    }

    #[test]
    fn a_name_list_names_the_member_the_way_its_reader_looks_it_up() {
        // python mangles a `__slots__` entry like a name in the class body, but
        // reads a `__match_args__` entry and a class pattern's keyword with
        // `getattr`, which mangles nothing
        let out = out(indoc! {"
            class Slotted:
                __slots__ = ('x',)
                private x: int

            class Point:
                __match_args__ = ('x',)
                private x: int

                def unpack(self) -> int:
                    match self:
                        case Point(x=v):
                            return v
                    return -1
        "});
        assert!(out.contains("__slots__ = ('__x',)"), "got:\n{out}");
        assert!(
            out.contains("__match_args__ = ('_Point__x',)"),
            "got:\n{out}"
        );
        assert!(out.contains("case Point(_Point__x=v):"), "got:\n{out}");
    }

    #[test]
    fn a_protected_member_is_reached_through_super_and_a_union() {
        let out = out(indoc! {"
            class Base:
                protected def hook(self) -> int:
                    return 1

            class Child(Base):
                protected override def hook(self) -> int:
                    return super().hook() + 1

                def pick(self, o: Child | Other) -> int:
                    return o.hook()

            class Other(Base): ...
        "});
        assert!(out.contains("return super()._hook() + 1"), "got:\n{out}");
        assert!(out.contains("return o._hook()"), "got:\n{out}");
    }

    #[test]
    fn every_binding_of_a_module_level_private_name_is_renamed() {
        // an import, an `except` target and a match capture rebind the module's
        // symbol, so each has to bind the renamed one
        let out = out(indoc! {"
            private last: int = 0
            private err: Exception | None = None
            private def loads(s: str) -> int:
                return 0
            from json import loads

            try:
                raise ValueError('boom')
            except ValueError as err:
                pass

            match 7:
                case last:
                    pass
        "});
        assert!(out.contains("def _loads(s: str) -> int:"), "got:\n{out}");
        assert!(out.contains("loads as _loads"), "got:\n{out}");
        assert!(out.contains("except ValueError as _err:"), "got:\n{out}");
        assert!(out.contains("case _last:"), "got:\n{out}");
    }

    #[test]
    fn an_ordinary_method_is_untouched() {
        let out = out(indoc! {"
            class A:
                def helper(self) -> int:
                    return 1

                def use(self) -> int:
                    return self.helper()
        "});
        assert!(out.contains("return self.helper()"), "got:\n{out}");
    }

    #[test]
    fn a_same_named_method_on_another_class_is_untouched() {
        let out = out(indoc! {"
            class A:
                private def helper(self) -> int:
                    return 1

            class B:
                def helper(self) -> int:
                    return 2

                def use(self) -> int:
                    return self.helper()
        "});
        assert!(out.contains("return self.helper()"), "got:\n{out}");
    }
}
