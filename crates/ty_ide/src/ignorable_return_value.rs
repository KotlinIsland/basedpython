//! Marking the declaration a discarded call result is reported against as one whose result may
//! be thrown away, the quick fix for `unused-return-value`.
//!
//! A declaration of the project's own is marked where it is declared, with
//! `@ignorable_return_value`, which is often another file than the call's. One the project can't
//! edit, of a package or the standard library, is listed in the `ignorable-return-value`
//! setting of the project's configuration instead.

use ruff_db::files::{File, system_path_to_file};
use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use ruff_diagnostics::Edit;
use ruff_python_ast::AnyNodeRef;
use ruff_python_ast::find_node::covering_node;
use ruff_python_codegen::Stylist;
use ruff_text_size::{Ranged, TextRange, TextSize};
use toml_edit::{Array, DocumentMut, Item, Table, Value};
use ty_project::Db;
use ty_project::metadata::ConfigurationLocation;
use ty_python_core::ProgramFile;
use ty_python_core::definition::DefinitionKind;
use ty_python_semantic::importer::ImportRequest;
use ty_python_semantic::types::return_value_markers::{
    CalleeDeclaration, DiscardedResult, discarded_result, is_ignorable_return_value_marker,
};

use crate::add_dependency::{minimal_edit, push_entry};
use crate::code_action::{FileEdit, QuickFix};
use crate::import_order;

/// The marker the fix writes.
const MARKER: &str = "ignorable_return_value";

/// The setting the fix lists a declaration in.
const SETTING: &str = "ignorable-return-value";

/// The action that marks the declaration the `unused-return-value` diagnostic at `range` is
/// reported against, if the diagnostic names one this can mark.
pub(crate) fn code_actions(db: &dyn Db, file: ProgramFile<'_>, range: TextRange) -> Vec<QuickFix> {
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let Ok(covering) = covering_node(parsed.syntax().into(), range).find_first(
        |node| matches!(node, AnyNodeRef::StmtExpr(statement) if statement.value.range() == range),
    ) else {
        return Vec::new();
    };
    let AnyNodeRef::StmtExpr(statement) = covering.node() else {
        return Vec::new();
    };
    let Some(DiscardedResult {
        declaration,
        listed_name,
    }) = discarded_result(db, file, statement)
    else {
        return Vec::new();
    };
    // a class marked as a whole marks every method of it too, which is more than the call asks
    // for, so a discarded instance is left to be marked by hand
    let CalleeDeclaration::Function(_) = declaration else {
        return Vec::new();
    };
    let fix = if declaration.is_first_party(db) {
        decorate(db, declaration)
    } else {
        listed_name.and_then(|name| list(db, &name))
    };
    fix.into_iter().collect()
}

/// The fix that writes `@ignorable_return_value` on `declaration`, importing the marker where
/// the file it is declared in has to.
fn decorate(db: &dyn Db, declaration: CalleeDeclaration<'_>) -> Option<QuickFix> {
    let definition = declaration.marked_definition(db);
    let file = definition.program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return None;
    };
    let function = function.node(&module);
    let source = source_text(db, file.file(db));

    // the marker goes above the decorators already there, at the declaration's indentation
    let first = function
        .decorator_list
        .first()
        .map_or_else(|| function.start(), Ranged::start);
    let line_start = TextSize::try_from(
        source[..first.to_usize()]
            .rfind('\n')
            .map_or(0, |newline| newline + 1),
    )
    .ok()?;
    let indent = &source[TextRange::new(line_start, first)];

    // a basedpython file resolves the marker without an import. a stub imports it from
    // `ty_extensions`, which only a type checker reads, and a python module from the runtime
    // module the `basedpython` distribution ships, as its decorators run
    let source_type = file.file(db).source_type(db);
    let marker_module = if source_type.is_basedpython() {
        None
    } else if source_type.is_stub() {
        Some("ty_extensions")
    } else {
        Some("basedpython.markers")
    };
    let importer = import_order::importer(db, file, &module);
    let members = importer.members_in_scope_at(AnyNodeRef::from(function), first);
    let mut edits = Vec::new();
    let symbol = match marker_module {
        // a basedpython file that binds the name to something else has no other name for
        // the marker
        None if members
            .find_member(MARKER)
            .is_some_and(|member| !is_ignorable_return_value_marker(db, member.ty)) =>
        {
            return None;
        }
        None => MARKER.to_string(),
        Some(marker_module) => {
            let action =
                importer.import(ImportRequest::import_from(marker_module, MARKER), &members);
            edits.extend(action.import().cloned());
            action.symbol_text().to_string()
        }
    };
    let line_ending = Stylist::from_tokens(module.tokens(db), &source).line_ending();
    edits.push(Edit::insertion(
        format!("{indent}@{symbol}{}", line_ending.as_str()),
        line_start,
    ));

    Some(QuickFix {
        title: format!("Mark `{}` with `@{MARKER}`", function.name.as_str()),
        edits: edits
            .into_iter()
            .map(|edit| FileEdit {
                file: file.file(db),
                edit,
            })
            .collect(),
        preferred: true,
        create: None,
        add_dependency: None,
        unambiguous_import: false,
    })
}

/// The fix that lists `name` in the `ignorable-return-value` setting of the project's
/// configuration, adding the setting if it is not there.
fn list(db: &dyn Db, name: &str) -> Option<QuickFix> {
    let metadata = db.project().metadata(db);
    let location = metadata.configuration_location()?;
    let (path, pyproject) = match &location {
        ConfigurationLocation::Pyproject(path) => (path.as_path(), true),
        ConfigurationLocation::File(path) => (*path, false),
    };
    let file: File = system_path_to_file(db, path).ok()?;
    let source = source_text(db, file);
    let updated = add_entry(&source, pyproject, name)?;
    let edit = minimal_edit(&source, &updated)?;
    Some(QuickFix {
        title: format!(
            "List `{name}` in `{SETTING}` in `{}`",
            path.file_name().unwrap_or(path.as_str())
        ),
        edits: vec![FileEdit { file, edit }],
        // a change to the project's configuration is not one to make without asking
        preferred: false,
        create: None,
        add_dependency: None,
        unambiguous_import: false,
    })
}

/// `source` with `name` added to its `ignorable-return-value` list, or `None` when it is listed
/// already.
///
/// `pyproject` says `source` is a `pyproject.toml`, where the setting is in the
/// `[tool.basedpython]` or `[tool.ty]` section: the one that lists something already, then the
/// one that is there, and `[tool.basedpython]` when neither is.
fn add_entry(source: &str, pyproject: bool, name: &str) -> Option<String> {
    let mut document: DocumentMut = source.parse().ok()?;
    let options = if pyproject {
        let tool = section(document.as_table_mut(), "tool")?;
        let listed = |section: &str| {
            tool.get(section)
                .and_then(|options| options.get("analysis"))
                .and_then(|analysis| analysis.get(SETTING))
                .is_some()
        };
        let written = ["basedpython", "ty"]
            .into_iter()
            .find(|section| listed(section))
            .or_else(|| {
                ["basedpython", "ty"]
                    .into_iter()
                    .find(|section| tool.contains_key(section))
            })
            .unwrap_or("basedpython");
        section(tool, written)?
    } else {
        document.as_table_mut()
    };
    let analysis = options
        .entry("analysis")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()?;
    let array = analysis
        .entry(SETTING)
        .or_insert(Item::Value(Value::Array(Array::new())))
        .as_array_mut()?;
    if array.iter().any(|entry| entry.as_str() == Some(name)) {
        return None;
    }
    push_entry(array, name);
    Some(document.to_string())
}

/// The table `key` of `table`, added as one only on the way to another when it is not there,
/// so that adding `[tool.ty.analysis]` writes no empty `[tool]` or `[tool.ty]` header.
fn section<'a>(table: &'a mut Table, key: &str) -> Option<&'a mut Table> {
    table
        .entry(key)
        .or_insert_with(|| {
            let mut section = Table::new();
            section.set_implicit(true);
            Item::Table(section)
        })
        .as_table_mut()
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use insta::assert_snapshot;
    use ruff_db::files::system_path_to_file;
    use ruff_db::source::source_text;
    use ruff_db::system::{
        DbWithTestSystem, DbWithWritableSystem, SystemPath, SystemPathBuf, TestSystem,
        WritableSystem,
    };
    use ruff_text_size::{Ranged, TextRange, TextSize};
    use ty_project::{Db as _, ProjectMetadata};
    use ty_python_core::ProgramFile;

    use super::{add_entry, code_actions, minimal_edit};

    /// A project to offer the fix in: its files, by path from the project root, and the files of
    /// the packages it has installed, by path from their site-packages directory.
    #[derive(Default)]
    struct Project {
        files: Vec<(&'static str, &'static str)>,
        installed: Vec<(&'static str, &'static str)>,
    }

    impl Project {
        fn file(mut self, path: &'static str, content: &'static str) -> Self {
            self.files.push((path, content));
            self
        }

        fn installed(mut self, path: &'static str, content: &'static str) -> Self {
            self.installed.push((path, content));
            self
        }

        /// The fix offered for the discarded call `reported` of `main.py`, as its title and
        /// every file it edits as the edit leaves it.
        fn fix(&self, reported: &str) -> String {
            let root = SystemPathBuf::from("/project");
            let site_packages = SystemPathBuf::from("/site-packages");

            // the project is discovered from its files, as an editor discovers it, so that it
            // knows which of them holds its configuration
            let discovery = TestSystem::default();
            discovery
                .memory_file_system()
                .create_directory_all(&root)
                .unwrap();
            for (path, content) in &self.files {
                discovery.write_file(&root.join(path), content).unwrap();
            }
            let metadata = ProjectMetadata::discover(&root, &discovery).unwrap();

            let mut db = ty_project::TestDb::new(metadata);
            for (path, content) in &self.files {
                db.write_file(root.join(path), *content).unwrap();
            }
            db.memory_file_system()
                .create_directory_all(&site_packages)
                .unwrap();
            for (path, content) in &self.installed {
                db.write_file(site_packages.join(path), *content).unwrap();
            }
            db.init_program_with_site_packages([&site_packages])
                .unwrap();

            let main = system_path_to_file(&db, root.join("main.py")).unwrap();
            let source = source_text(&db, main);
            let start = source
                .find(reported)
                .expect("`reported` should be in `main.py`");
            let range = TextRange::at(
                TextSize::try_from(start).unwrap(),
                TextSize::try_from(reported.len()).unwrap(),
            );
            let file = ProgramFile::new(&db, main, db.project().program(&db));

            let mut rendered = String::new();
            for action in code_actions(&db, file, range) {
                writeln!(rendered, "{}", action.title).unwrap();
                let mut edited: Vec<_> = action.edits.iter().map(|edit| edit.file).collect();
                edited.dedup();
                for file in edited {
                    let mut edits: Vec<_> = action
                        .edits
                        .iter()
                        .filter(|edit| edit.file == file)
                        .map(|edit| &edit.edit)
                        .collect();
                    // applied from the end of the file, and of two at one offset the later
                    // first, so that the earlier is the one written ahead, as an editor applies them
                    edits.reverse();
                    edits.sort_by_key(|edit| std::cmp::Reverse(edit.start()));
                    let mut content = source_text(&db, file).to_string();
                    for edit in edits {
                        content.replace_range(
                            usize::from(edit.start())..usize::from(edit.end()),
                            edit.content().unwrap_or_default(),
                        );
                    }
                    let path = file.path(&db).as_system_path().unwrap();
                    let path = path
                        .strip_prefix(SystemPath::new("/project"))
                        .unwrap_or(path);
                    write!(rendered, "--- {path}\n{content}").unwrap();
                }
            }
            rendered
        }
    }

    #[test]
    fn a_basedpython_declaration_is_decorated_where_it_is_declared() {
        let fix = Project::default()
            .file("jobs.by", "def queue(name: str) -> int:\n    return 1\n")
            .file("main.py", "from jobs import queue\n\nqueue(\"a\")\n")
            .fix("queue(\"a\")");
        assert_snapshot!(fix, @"
        Mark `queue` with `@ignorable_return_value`
        --- jobs.by
        @ignorable_return_value
        def queue(name: str) -> int:
            return 1
        ");
    }

    #[test]
    fn a_python_declaration_imports_the_runtime_marker() {
        let fix = Project::default()
            .file(
                "jobs.py",
                "import os\n\n\ndef queue(name: str) -> int:\n    return 1\n",
            )
            .file("main.py", "from jobs import queue\n\nqueue(\"a\")\n")
            .fix("queue(\"a\")");
        assert_snapshot!(fix, @"
        Mark `queue` with `@ignorable_return_value`
        --- jobs.py
        import os

        from basedpython.markers import ignorable_return_value


        @ignorable_return_value
        def queue(name: str) -> int:
            return 1
        ");
    }

    #[test]
    fn an_import_of_the_other_marker_is_extended() {
        let fix = Project::default()
            .file(
                "jobs.py",
                "from basedpython.markers import must_use_return_value\n\n\ndef queue(name: str) -> int:\n    return 1\n",
            )
            .file("main.py", "from jobs import queue\n\nqueue(\"a\")\n")
            .fix("queue(\"a\")");
        assert_snapshot!(fix, @"
        Mark `queue` with `@ignorable_return_value`
        --- jobs.py
        from basedpython.markers import ignorable_return_value, must_use_return_value


        @ignorable_return_value
        def queue(name: str) -> int:
            return 1
        ");
    }

    #[test]
    fn a_stub_declaration_imports_the_marker_from_ty_extensions() {
        let fix = Project::default()
            .file("jobs.pyi", "def queue(name: str) -> int: ...\n")
            .file("jobs.py", "def queue(name):\n    return 1\n")
            .file("main.py", "from jobs import queue\n\nqueue(\"a\")\n")
            .fix("queue(\"a\")");
        assert_snapshot!(fix, @"
        Mark `queue` with `@ignorable_return_value`
        --- jobs.pyi
        from ty_extensions import ignorable_return_value


        @ignorable_return_value
        def queue(name: str) -> int: ...
        ");
    }

    #[test]
    fn a_method_is_decorated_rather_than_its_class() {
        let fix = Project::default()
            .file(
                "jobs.by",
                "class Queue:\n    @staticmethod\n    def push(name: str) -> int:\n        return 1\n",
            )
            .file("main.py", "from jobs import Queue\n\nQueue.push(\"a\")\n")
            .fix("Queue.push(\"a\")");
        assert_snapshot!(fix, @"
        Mark `push` with `@ignorable_return_value`
        --- jobs.by
        class Queue:
            @ignorable_return_value
            @staticmethod
            def push(name: str) -> int:
                return 1
        ");
    }

    #[test]
    fn an_overloaded_function_is_decorated_on_its_implementation() {
        let fix = Project::default()
            .file(
                "jobs.py",
                "from typing import overload\n\n\n@overload\ndef queue(name: str) -> int: ...\n@overload\ndef queue(name: bytes) -> int: ...\ndef queue(name: str | bytes) -> int:\n    return 1\n",
            )
            .file("main.py", "from jobs import queue\n\nqueue(\"a\")\n")
            .fix("queue(\"a\")");
        assert_snapshot!(fix, @"
        Mark `queue` with `@ignorable_return_value`
        --- jobs.py
        from typing import overload

        from basedpython.markers import ignorable_return_value


        @overload
        def queue(name: str) -> int: ...
        @overload
        def queue(name: bytes) -> int: ...
        @ignorable_return_value
        def queue(name: str | bytes) -> int:
            return 1
        ");
    }

    #[test]
    fn an_overloaded_stub_is_decorated_on_its_first_overload() {
        let fix = Project::default()
            .file(
                "jobs.pyi",
                "from typing import overload\n\n@overload\ndef queue(name: str) -> int: ...\n@overload\ndef queue(name: bytes) -> int: ...\n",
            )
            .file("jobs.py", "def queue(name):\n    return 1\n")
            .file("main.py", "from jobs import queue\n\nqueue(\"a\")\n")
            .fix("queue(\"a\")");
        assert_snapshot!(fix, @"
        Mark `queue` with `@ignorable_return_value`
        --- jobs.pyi
        from typing import overload

        from ty_extensions import ignorable_return_value

        @ignorable_return_value
        @overload
        def queue(name: str) -> int: ...
        @overload
        def queue(name: bytes) -> int: ...
        ");
    }

    #[test]
    fn a_forwarded_result_marks_the_call_that_made_it() {
        let fix = Project::default()
            .file(
                "jobs.by",
                "def make() -> int:\n    return 1\n\ndef same[T](value: T) -> T:\n    return value\n",
            )
            .file("main.py", "from jobs import make, same\n\nsame(make())\n")
            .fix("same(make())");
        assert_snapshot!(fix, @"
        Mark `make` with `@ignorable_return_value`
        --- jobs.by
        @ignorable_return_value
        def make() -> int:
            return 1

        def same[T](value: T) -> T:
            return value
        ");
    }

    #[test]
    fn a_package_declaration_is_listed_under_the_name_it_was_imported_by() {
        let fix = Project::default()
            .file("pyproject.toml", "[project]\nname = \"app\"\n")
            .file("main.py", "import store\n\nstore.save(1)\n")
            .installed("store/__init__.pyi", "from .api import save as save\n")
            .installed("store/api.pyi", "def save(record: object) -> int: ...\n")
            .fix("store.save(1)");
        assert_snapshot!(fix, @r#"
        List `store.save` in `ignorable-return-value` in `pyproject.toml`
        --- pyproject.toml
        [project]
        name = "app"

        [tool.basedpython.analysis]
        ignorable-return-value = ["store.save"]
        "#);
    }

    #[test]
    fn a_from_import_is_listed_under_the_module_it_names() {
        let fix = Project::default()
            .file(
                "pyproject.toml",
                "[tool.ty.analysis]\nignorable-return-value = [\"store.load\"]\n",
            )
            .file("main.py", "from store import save as keep\n\nkeep(1)\n")
            .installed("store/__init__.pyi", "from .api import save as save\n")
            .installed("store/api.pyi", "def save(record: object) -> int: ...\n")
            .fix("keep(1)");
        assert_snapshot!(fix, @r#"
        List `store.save` in `ignorable-return-value` in `pyproject.toml`
        --- pyproject.toml
        [tool.ty.analysis]
        ignorable-return-value = ["store.load", "store.save"]
        "#);
    }

    #[test]
    fn a_standalone_configuration_file_is_written_to() {
        let fix = Project::default()
            .file("ty.toml", "[rules]\nunused-return-value = \"warn\"\n")
            .file(
                "main.py",
                "import subprocess\n\nsubprocess.check_output([\"ls\"])\n",
            )
            .fix("subprocess.check_output([\"ls\"])");
        assert_snapshot!(fix, @r#"
        List `subprocess.check_output` in `ignorable-return-value` in `ty.toml`
        --- ty.toml
        [rules]
        unused-return-value = "warn"

        [analysis]
        ignorable-return-value = ["subprocess.check_output"]
        "#);
    }

    #[test]
    fn a_method_of_an_instance_is_listed_under_its_declared_name() {
        let fix = Project::default()
            .file("pyproject.toml", "[project]\nname = \"app\"\n")
            .file("main.py", "def use(text: str):\n    text.strip()\n")
            .fix("text.strip()");
        assert_snapshot!(fix, @r#"
        List `builtins.str.strip` in `ignorable-return-value` in `pyproject.toml`
        --- pyproject.toml
        [project]
        name = "app"

        [tool.basedpython.analysis]
        ignorable-return-value = ["builtins.str.strip"]
        "#);
    }

    #[test]
    fn a_discarded_instance_is_not_offered_a_fix() {
        let fix = Project::default()
            .file("jobs.by", "class Job:\n    pass\n")
            .file("main.py", "from jobs import Job\n\nJob()\n")
            .fix("Job()");
        assert_snapshot!(fix, @"");
    }

    #[test]
    fn a_must_use_declaration_is_not_offered_a_fix() {
        let fix = Project::default()
            .file(
                "jobs.by",
                "@must_use_return_value\ndef make() -> int:\n    return 1\n",
            )
            .file("main.py", "from jobs import make\n\nmake()\n")
            .fix("make()");
        assert_snapshot!(fix, @"");
    }

    #[test]
    fn a_basedpython_declaration_that_shadows_the_marker_is_not_offered_a_fix() {
        let fix = Project::default()
            .file(
                "jobs.by",
                "class Jobs:\n    ignorable_return_value = 1\n\n    def queue(self) -> int:\n        return 1\n",
            )
            .file("main.py", "from jobs import Jobs\n\nJobs().queue()\n")
            .fix("Jobs().queue()");
        assert_snapshot!(fix, @"");
    }

    #[test]
    fn the_decorator_ends_its_line_as_the_file_does() {
        let fix = Project::default()
            .file(
                "jobs.by",
                "def queue(name: str) -> int:\r\n    return 1\r\n",
            )
            .file("main.py", "from jobs import queue\n\nqueue(\"a\")\n")
            .fix("queue(\"a\")");
        assert!(
            fix.contains("@ignorable_return_value\r\ndef queue"),
            "{fix:?}"
        );
    }

    #[test]
    fn a_method_reached_through_an_instance_is_listed_under_its_class() {
        let fix = Project::default()
            .file("pyproject.toml", "[project]\nname = \"app\"\n")
            .installed(
                "store/__init__.pyi",
                "class Client:\n    def save(self) -> int: ...\n\nclient: Client\n",
            )
            .file("main.py", "import store\n\nstore.client.save()\n")
            .fix("store.client.save()");
        assert_snapshot!(fix, @r#"
        List `store.Client.save` in `ignorable-return-value` in `pyproject.toml`
        --- pyproject.toml
        [project]
        name = "app"

        [tool.basedpython.analysis]
        ignorable-return-value = ["store.Client.save"]
        "#);
    }

    #[test]
    fn a_comment_in_a_list_stays_with_its_entry() {
        assert_snapshot!(
            add_entry(
                "[analysis]\nignorable-return-value = [\n    # read for the side effect\n    \"os.getcwd\",  # why\n]\n",
                false,
                "requests.post"
            )
            .unwrap_or_default(),
            @r#"
        [analysis]
        ignorable-return-value = [
            # read for the side effect
            "os.getcwd",  # why
            "requests.post",
        ]
        "#
        );
    }

    #[test]
    fn an_edit_of_a_file_ending_its_lines_with_crlf_keeps_them() {
        let before = "[analysis]\r\nignorable-return-value = [\"a.b\"]\r\n";
        let after = add_entry(before, false, "requests.post").unwrap();
        let edit = minimal_edit(before, &after).unwrap();
        assert_eq!(edit.content(), Some(", \"requests.post\""));
    }

    #[test]
    fn a_pyproject_without_the_setting_gains_its_section() {
        assert_eq!(
            add_entry("[project]\nname = \"a\"\n", true, "requests.post").as_deref(),
            Some(
                "[project]\nname = \"a\"\n\n[tool.basedpython.analysis]\nignorable-return-value = [\"requests.post\"]\n"
            )
        );
    }

    #[test]
    fn the_section_already_there_is_written_to() {
        assert_eq!(
            add_entry("[tool.ty.rules]\nx = \"warn\"\n", true, "requests.post").as_deref(),
            Some(
                "[tool.ty.rules]\nx = \"warn\"\n\n[tool.ty.analysis]\nignorable-return-value = [\"requests.post\"]\n"
            )
        );
    }

    #[test]
    fn an_existing_list_is_extended() {
        assert_eq!(
            add_entry(
                "[analysis]\nignorable-return-value = [\"a.b\"]\n",
                false,
                "requests.post"
            )
            .as_deref(),
            Some("[analysis]\nignorable-return-value = [\"a.b\", \"requests.post\"]\n")
        );
    }

    #[test]
    fn a_listed_name_is_not_listed_again() {
        assert_eq!(
            add_entry(
                "[analysis]\nignorable-return-value = [\"requests.post\"]\n",
                false,
                "requests.post"
            ),
            None
        );
    }
}
