//! the editable install of a basedpython project, as the checker reads it
//!
//! `basedpython.build` installs a project editable with a `.pth` that names no directory: it runs
//! an import hook it ships beside it (`python/basedpython/_editable.py`), which puts one entry on
//! `sys.path` right behind the directory holding it and answers there for exactly the top-level
//! names the project's build records under `installs` in its `_by_build.json`, each from the
//! directories of the build the record names for it. the line is
//!
//! ```text
//! import _by_editable_<distribution>; _by_editable_<distribution>.install(<build directory>)
//! ```
//!
//! with the build directory an absolute path, as an ascii string literal of one spelling
//! ([`literal_text`]). a `.pth` path line is read for the directory it puts on `sys.path`; this one
//! is read for the names the hook answers, from the directories it answers them from, so a project
//! with such an install in its environment resolves what python imports of it. it is recognised by
//! its exact form alone, and a `.pth` of another form is one of import lines python runs and the
//! checker knows nothing of. an unreadable record, or a build that is gone, answers for nothing, as
//! the hook then does

use std::fmt::Write as _;

use ruff_db::files::system_path_to_file;
use ruff_db::source::source_text;
use ruff_db::system::{SystemPath, SystemPathBuf};
use ruff_python_stdlib::identifiers::is_identifier;

use crate::db::Db;
use crate::path::SearchPath;

/// what the module of the hook an editable install of the distribution `d` ships is named,
/// `_by_editable_d`, as `MODULE_PREFIX` of `_editable.py` has it
pub(crate) const HOOK_MODULE_PREFIX: &str = "_by_editable_";

/// the record `by build` writes at the top of its tree, as `RECORD_NAME` of `_editable.py` has it
pub const BUILD_RECORD: &str = "_by_build.json";

/// the import hook of an editable install of a basedpython project, as the `.pth` that runs it
/// names it
#[derive(Debug, PartialEq, Eq)]
pub struct EditableHook<'a> {
    /// the module of the hook, `_by_editable_<distribution>`, a file beside the `.pth`
    pub module: &'a str,
    /// the build the hook imports the project from
    pub build: SystemPathBuf,
}

impl<'a> EditableHook<'a> {
    /// the hook a `.pth` of the text `text` runs, in the form an editable install of a basedpython
    /// project writes, `None` for one of any other form
    ///
    /// the install's line is all its `.pth` holds: python runs nothing of a `.pth` past a line that
    /// fails, so what another line ahead of it does decides whether it runs at all
    pub fn of_pth(text: &'a str) -> Option<Self> {
        let line = text.strip_suffix('\n').unwrap_or(text);
        let rest = line.strip_prefix("import ")?;
        let (module, rest) = rest.split_once("; ")?;
        if !module.starts_with(HOOK_MODULE_PREFIX)
            || module.len() == HOOK_MODULE_PREFIX.len()
            || !is_identifier(module)
        {
            return None;
        }
        let literal = rest
            .strip_prefix(module)?
            .strip_prefix(".install(\"")?
            .strip_suffix("\")")?;
        let build = SystemPathBuf::from(literal_text(literal)?);
        // the hook reads a relative build directory against whatever directory python starts in
        build
            .as_std_path()
            .has_root()
            .then_some(Self { module, build })
    }

    /// the `.pth` that runs the hook `module` for the build at `build`, a path that need not be of
    /// this machine, which [`Self::of_pth`] reads where it is one
    pub fn pth(module: &str, build: &str) -> String {
        let mut literal = String::with_capacity(build.len());
        for character in build.chars() {
            match character {
                '"' | '\\' => literal.extend(['\\', character]),
                ' '..='~' => literal.push(character),
                _ => {
                    let _ = write!(literal, "\\U{:08x}", u32::from(character));
                }
            }
        }
        format!("import {module}; {module}.install(\"{literal}\")\n")
    }
}

/// the text of the inside of a python string literal, spelled as `_literal` of `_editable.py`
/// spells it: ascii alone, a quote and a backslash behind a backslash, and any other character
/// than printable ascii as `\U` and the eight digits of its code point. `None` for one spelled
/// otherwise, or of a lone surrogate, which is part of no path the checker can read
fn literal_text(literal: &str) -> Option<String> {
    let mut text = String::with_capacity(literal.len());
    let mut characters = literal.chars();
    while let Some(character) = characters.next() {
        text.push(match character {
            '\\' => match characters.next()? {
                escaped @ ('"' | '\\') => escaped,
                'U' => {
                    let digits = characters.as_str().get(..8)?;
                    characters = characters.as_str()[8..].chars();
                    if !digits
                        .bytes()
                        .all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f'))
                    {
                        return None;
                    }
                    char::from_u32(u32::from_str_radix(digits, 16).ok()?)?
                }
                _ => return None,
            },
            '"' => return None,
            ' '..='~' => character,
            _ => return None,
        });
    }
    Some(text)
}

/// an editable install of a basedpython project, as its hook imports from its build
pub(crate) struct HookedEditable {
    pub(crate) build: SystemPathBuf,
    /// one for each directory of the build the hook answers names from, answering for those names
    /// alone, in the order the hook looks in them
    pub(crate) search_paths: Vec<SearchPath>,
}

/// the editable install the `.pth` of the text `text`, in the directory of installed packages
/// `site_packages` that holds the files `holds` answers for, is of. `None` for a `.pth` of another
/// form, or one whose hook module is not beside it, which python then fails to import
pub(crate) fn hooked_editable(
    db: &dyn Db,
    site_packages: &SystemPath,
    holds: impl Fn(&str) -> bool,
    text: &str,
) -> Option<HookedEditable> {
    let EditableHook {
        module,
        build: tree,
    } = EditableHook::of_pth(text)?;
    if !holds(&format!("{module}.py")) {
        return None;
    }
    tracing::debug!(
        "`{module}` of `{site_packages}` imports an editable install from the build `{tree}`"
    );
    // each directory with the names it answers for, the directories in the order a name first
    // names them, which is the order the hook looks in them for every name naming more than one
    let mut directories: Vec<(String, Vec<Box<str>>)> = Vec::new();
    for (name, holders) in installs(db, &tree) {
        for holder in holders {
            match directories.iter_mut().find(|(known, _)| *known == holder) {
                Some((_, names)) => names.push(name.as_str().into()),
                None => directories.push((holder, vec![name.as_str().into()])),
            }
        }
    }
    let system = db.system();
    let search_paths = directories
        .into_iter()
        .filter_map(|(holder, names)| {
            // as `os.path.join(tree, *holder.split("/"))`
            let directory = holder
                .split('/')
                .fold(tree.clone(), |directory, part| directory.join(part));
            let directory = system.canonicalize_path(&directory).unwrap_or(directory);
            SearchPath::editable_answering(system, directory, names.into_boxed_slice())
                .inspect_err(|error| {
                    tracing::debug!("Skipping a directory of an editable install: {error}");
                })
                .ok()
        })
        .collect();
    Some(HookedEditable {
        build: tree,
        search_paths,
    })
}

/// what the record of the build `tree` lists under `installs`, as the hook reads it: each name a
/// string with an array, and of each array its strings, in the order the record has them
fn installs(db: &dyn Db, tree: &SystemPath) -> Vec<(String, Vec<String>)> {
    let Ok(record) = system_path_to_file(db, tree.join(BUILD_RECORD)) else {
        return Vec::new();
    };
    let text = source_text(db, record);
    if text.read_error().is_some() {
        return Vec::new();
    }
    let Ok(serde_json::Value::Object(record)) = serde_json::from_str(text.as_str()) else {
        return Vec::new();
    };
    let Some(serde_json::Value::Object(installs)) = record.get("installs") else {
        return Vec::new();
    };
    let text = text.as_str();
    installs
        .iter()
        // the hook looks for a name where the record spells it, and nothing escaped
        .filter(|(name, _)| text.contains(&format!("\"{name}\"")))
        .filter_map(|(name, holders)| {
            let serde_json::Value::Array(holders) = holders else {
                return None;
            };
            Some((
                name.clone(),
                holders
                    .iter()
                    .filter_map(|holder| holder.as_str().map(str::to_owned))
                    .collect(),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use ruff_db::system::SystemPathBuf;

    use super::{BUILD_RECORD, EditableHook, HOOK_MODULE_PREFIX, literal_text};

    /// the writer of the line is python, so its definitions are read out of it
    const HOOK: &str = include_str!("../../../python/basedpython/_editable.py");

    #[test]
    fn the_hook_and_the_checker_spell_the_line_alike() {
        assert!(HOOK.contains(&format!("\nMODULE_PREFIX = \"{HOOK_MODULE_PREFIX}\"\n")));
        assert!(HOOK.contains(&format!("\nRECORD_NAME = \"{BUILD_RECORD}\"\n")));
        assert!(HOOK.contains("\n    literal = _literal(tree)\n"));
        assert!(
            HOOK.contains("\n    return f\"import {module}; {module}.install({literal})\\n\"\n")
        );
    }

    #[test]
    fn a_line_of_the_hooks_form_names_its_module_and_build() {
        for (text, tree) in [
            (r#"/p/my \"app\"/build"#, "/p/my \"app\"/build"),
            (
                r"/p/\U000000e9/\U0001f600/build",
                "/p/\u{e9}/\u{1f600}/build",
            ),
            // a backslash in a path is no escape of what follows it
            (
                r"/win\\udemy/\\ud83d/proj/build",
                r"/win\udemy/\ud83d/proj/build",
            ),
        ] {
            for end in ["", "\n"] {
                assert_eq!(
                    EditableHook::of_pth(&format!(
                        "import _by_editable_app; _by_editable_app.install(\"{text}\"){end}"
                    )),
                    Some(EditableHook {
                        module: "_by_editable_app",
                        build: SystemPathBuf::from(tree),
                    })
                );
            }
            assert_eq!(
                EditableHook::pth("_by_editable_app", tree),
                format!("import _by_editable_app; _by_editable_app.install(\"{text}\")\n")
            );
        }
    }

    /// a windows path reads as it is, whatever its names begin with
    #[test]
    fn a_windows_path_reads_as_it_is() {
        for path in [
            r"C:\udemy\proj\build",
            r"C:\Users\udara\build",
            r"C:\Users\uDFFF\Uabc\new\build",
            r"\\server\share\x\build",
        ] {
            assert_eq!(
                literal_text(&path.replace('\\', r"\\")).as_deref(),
                Some(path)
            );
        }
    }

    #[test]
    fn a_line_of_another_form_is_not_the_hooks() {
        for text in [
            // python's own spelling of the string, which the writer never uses
            "import _by_editable_app; _by_editable_app.install('/p/build')",
            "import _by_editable_app;_by_editable_app.install(\"/p/build\")",
            "import _by_editable_app; _by_editable_other.install(\"/p/build\")",
            "import _by_editable_app; _by_editable_app.install(\"/p/build\"); import os",
            "import _by_editable_app; _by_editable_app.install(\"/p\", \"/build\")",
            "import _by_editable_; _by_editable_.install(\"/p/build\")",
            "import other; other.install(\"/p/build\")",
            "import _by_editable_app; _by_editable_app.install(\"build\")",
            "import _by_editable_app; _by_editable_app.install(\"/p/\u{e9}/build\")",
            "import _by_editable_app; _by_editable_app.install(\"/p/\\u00e9/build\")",
            "import _by_editable_app; _by_editable_app.install(\"/p/\\U0000d83d/build\")",
            "import _by_editable_app; _by_editable_app.install(\"/p/\\U00110000/build\")",
            "import _by_editable_app; _by_editable_app.install(\"/p/\\U0000e9/build\")",
            "import _by_editable_app; _by_editable_app.install(\"/p/build\\\")",
            "import broken\nimport _by_editable_app; _by_editable_app.install(\"/p/build\")\n",
            "import _by_editable_app; _by_editable_app.install(\"/p/build\")\n/elsewhere\n",
            "\u{feff}import _by_editable_app; _by_editable_app.install(\"/p/build\")\n",
            "/p/build",
        ] {
            assert_eq!(EditableHook::of_pth(text), None, "{text}");
        }
    }
}
