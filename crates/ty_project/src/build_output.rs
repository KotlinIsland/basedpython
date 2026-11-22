//! the trees `by build` and `by compile` write, which are not part of the project they were built
//! from
//!
//! a build output holds a copy of the project: a `.py` for every `.by`, every hand-written `.py`
//! carried over verbatim, and the `.by` sources too when `build.sources` is on. taken for part of
//! the project, each of those would be checked a second time, and every diagnostic in a source
//! reported again against its copy, at a path the author never edits
//!
//! an output is recognised by the manifest the build leaves at its top, not by its name. the
//! default output is `build/` in the project root, but `--out` can name any directory, and a
//! project can have several; each one describes itself. a directory the author happens to call
//! `build` holds no manifest, so it stays part of the project wherever the build writes
//!
//! the exclusion applies where the project's files are discovered (the walk, and the file
//! watcher's changes) the way an ignore file's does, so that `by check`, the language server's
//! workspace diagnostics, and everything else that reads [`crate::Project::files`] agree. it
//! does not make the output unreadable: module resolution reads the file system, not the
//! project's file list, and a generated file an editor opens is still a file it can ask about

use ruff_db::files::{File, directory_listing, system_path_to_directory, system_path_to_file};
use ruff_db::source::source_text;
use ruff_db::system::walk_directory::WalkDirectoryBuilder;
use ruff_db::system::{System, SystemPath, SystemPathBuf};
use ty_module_resolver::{BuildInput, left_out_by_the_build};

use crate::walk::create_walker_builder;
use crate::{Db, Project};

pub use ty_module_resolver::BUILD_MANIFEST;

/// whether `by build` leaves the path `path` of `project` out of the tree it lays the project out
/// in by a rule of its own ([`left_out_by_the_build`]) or of the project's configuration: a
/// directory `src.exclude` excludes, a basedpython source it excludes, any other file
/// `src.exclude` or `build.exclude` excludes, and a basedpython source or stub an ignore file
/// hides (`hidden_by_an_ignore_file`)
///
/// `build.exclude` leaves a basedpython source in: the build transpiles every source of the
/// project, and carries over only what is no source by `build.exclude`. an ignore file leaves in
/// what is neither a basedpython source nor a stub, a generated module a `.gitignore` names among
/// them, and takes out one that is altogether: the build transpiles none, and carries none over
/// either, where a project depending on this one would read it. what this does not cover is the
/// build's to add: it lays out no symlink
pub fn leaves_out(db: &dyn Db, project: Project, path: &SystemPath, input: BuildInput) -> bool {
    let root = project.root(db);
    if !path.starts_with(root) {
        return false;
    }
    if left_out_by_the_build(db, root, path, input) {
        return true;
    }
    let settings = project.settings(db);
    match input {
        BuildInput::Directory => !settings.src().is_directory_included(path),
        BuildInput::Source => {
            !settings.src().is_file_included(path) || hidden_by_an_ignore_file(db, project, path)
        }
        BuildInput::File => {
            !settings.src().is_file_included(path)
                || !settings.build().is_file_included(path)
                || hidden_by_an_ignore_file(db, project, path)
        }
    }
}

/// whether `path` is a basedpython source or stub of `project` an ignore file hides from the walk
/// the project's files are found by, as that walk decides it from the project root, which is where
/// the build's starts whatever paths a check names: `.ignore` files, and inside a git repository
/// `.gitignore` files, `.git/info/exclude` and git's global excludes, a directory's over its
/// parent's and `.ignore` over `.gitignore`
///
/// such a file is no part of the project: nothing of the project is checked, built, shipped or
/// read by a project depending on it because of it
pub(crate) fn hidden_by_an_ignore_file(db: &dyn Db, project: Project, path: &SystemPath) -> bool {
    if !matches!(path.extension(), Some("by" | "byi"))
        || !path.starts_with(project.root(db))
        || !project.settings(db).src().respect_ignore_files
    {
        return false;
    }
    let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    system_path_to_directory(db, directory).is_ok_and(|directory| {
        hidden_sources(db, directory)
            .iter()
            .any(|hidden| **hidden == *name)
    })
}

/// the names of the basedpython sources and stubs directly in the project directory `directory` an
/// ignore file hides ([`hidden_by_an_ignore_file`])
#[salsa::tracked(returns(deref), heap_size=ruff_memory_usage::heap_size)]
fn hidden_sources(db: &dyn Db, directory: File) -> Box<[Box<str>]> {
    let Some(path) = directory.path(db).as_system_path() else {
        return Box::default();
    };
    let Ok(listing) = directory_listing(db, path) else {
        return Box::default();
    };
    let mut sources = listing
        .iter()
        .filter(|(name, file_type)| {
            !file_type.is_directory()
                && matches!(SystemPath::new(name).extension(), Some("by" | "byi"))
        })
        .peekable();
    if sources.peek().is_none() {
        return Box::default();
    }
    depend_on_ignore_files(db, path);
    let Some(mut matcher) = create_walker_builder(db, [db.project().root(db)])
        .map(WalkDirectoryBuilder::incremental_matcher)
    else {
        return Box::default();
    };
    sources
        .filter(|(name, _)| matcher.is_ignored(&path.join(name), false))
        .map(|(name, _)| Box::from(name))
        .collect()
}

/// make the query asking depend on the contents of each ignore file that can hide a file of the
/// directory `path`, which the matcher reads behind the database's back: the ignore files of the
/// directory and of every directory above it, and the excludes of a git repository one of them is,
/// those of the repository it is a worktree of among them
///
/// git's global excludes are read and not depended on: they are the user's, outside everything a
/// running check is told the changes of. a change to them, as to an ignore file above what the
/// running check watches, is seen by the next one
fn depend_on_ignore_files(db: &dyn Db, path: &SystemPath) {
    let depend = |path: SystemPathBuf| {
        let file = system_path_to_file(db, path).ok()?;
        let _ = file.revision(db);
        Some(file)
    };
    for directory in path.ancestors() {
        depend(directory.join(".ignore"));
        depend(directory.join(".gitignore"));
        // a directory in a repository, and in a worktree of one a file naming where its own is
        let git = directory.join(".git");
        match depend(git.clone()) {
            None => {
                depend(git.join("info/exclude"));
            }
            Some(pointer) => {
                let text = source_text(db, pointer);
                let Some(own) = text
                    .lines()
                    .next()
                    .and_then(|line| line.strip_prefix("gitdir: "))
                else {
                    continue;
                };
                let own = SystemPath::absolute(own, directory);
                let Some(common) = depend(own.join("commondir")) else {
                    continue;
                };
                let text = source_text(db, common);
                if let Some(common) = text.lines().next() {
                    depend(SystemPath::absolute(common, &own).join("info/exclude"));
                }
            }
        }
    }
}

/// whether `directory` is the top of a build output
pub fn is_build_output(system: &dyn System, directory: &SystemPath) -> bool {
    system.is_file(&directory.join(BUILD_MANIFEST))
}

/// whether `path` lies inside a build output below the walk root that holds it
///
/// what the walk decides for a path it reaches from one of `walk_roots` (the project root, or
/// the paths a command line named), decided for one path on its own, as the file watcher's
/// changes need. a walk root is never itself skipped: the project root is never an output,
/// whatever it holds, and a directory a command line names is checked because it was asked for,
/// output or not. only the directories between the walk root and `path` are asked
pub(crate) fn is_within_build_output(
    system: &dyn System,
    path: &SystemPath,
    walk_roots: &[SystemPathBuf],
) -> bool {
    let Some(walk_root) = innermost_walk_root(path, walk_roots) else {
        return false;
    };
    path.ancestors()
        .skip(1)
        .take_while(|directory| *directory != walk_root)
        .any(|directory| is_build_output(system, directory))
}

/// whether `path` is the manifest of a build output inside one of `walk_roots`: its appearing or
/// disappearing changes which of the files under its directory belong to the project
pub(crate) fn is_build_manifest(path: &SystemPath, walk_roots: &[SystemPathBuf]) -> bool {
    path.file_name() == Some(BUILD_MANIFEST)
        && path.parent().is_some_and(|directory| {
            innermost_walk_root(directory, walk_roots)
                .is_some_and(|walk_root| directory != walk_root)
        })
}

/// the walk root nearest above `path`, or `path` itself if it is one
///
/// the walk starts again from each of its roots, one nested in another included, so a path is
/// reached from every root above it, and from the innermost one through the fewest directories.
/// a path any of the walks keeps, that one keeps
fn innermost_walk_root<'a>(
    path: &SystemPath,
    walk_roots: &'a [SystemPathBuf],
) -> Option<&'a SystemPath> {
    walk_roots
        .iter()
        .filter(|walk_root| path.starts_with(walk_root))
        .max_by_key(|walk_root| walk_root.components().count())
        .map(SystemPathBuf::as_path)
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use ruff_db::system::{
        OsSystem, System as _, SystemPath, SystemPathBuf, TestSystem, WritableSystem as _,
    };
    use ty_module_resolver::BuildInput;

    use super::{BUILD_MANIFEST, is_build_manifest, is_within_build_output, leaves_out};
    use crate::watch::{ChangeEvent, ChangedKind};
    use crate::{Db as _, ProjectDatabase, ProjectMetadata};

    /// a project on disk, whose ignore files are edited while its database lives
    struct Ignoring {
        _temp: tempfile::TempDir,
        system: OsSystem,
        root: SystemPathBuf,
        db: ProjectDatabase,
    }

    impl Ignoring {
        /// the project in `project` below a directory holding `files`
        fn new(project: &str, files: &[(&str, &str)]) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let directory = SystemPath::from_std_path(temp.path()).unwrap();
            let system = OsSystem::new(directory);
            let directory = system.canonicalize_path(directory).unwrap();
            for (path, contents) in files {
                let path = directory.join(path);
                system.create_directory_all(path.parent().unwrap()).unwrap();
                system.write_file(&path, contents).unwrap();
            }
            let root = directory.join(project);
            let system = OsSystem::new(&root);
            let db =
                ProjectDatabase::fallible(ProjectMetadata::new("p", root.clone()), system.clone())
                    .unwrap();
            Self {
                _temp: temp,
                system,
                root,
                db,
            }
        }

        fn hides(&self, path: &str) -> bool {
            let path = self.root.join(path);
            let input = if path.extension() == Some("by") {
                BuildInput::Source
            } else {
                BuildInput::File
            };
            leaves_out(&self.db, self.db.project(), &path, input)
        }

        /// replace the contents of a file that is already there
        fn edit(&mut self, path: &str, contents: &str) {
            let path = self.root.join(path);
            self.system.write_file(&path, contents).unwrap();
            // an edit within the file system's resolution of a time is one no database sees
            let file = std::fs::File::options()
                .write(true)
                .open(path.as_std_path())
                .unwrap();
            file.set_modified(SystemTime::now() + std::time::Duration::from_secs(5))
                .unwrap();
            self.db.apply_changes(&[ChangeEvent::Changed {
                path,
                kind: ChangedKind::FileContent,
            }]);
        }
    }

    /// what an ignore file hides is a basedpython source or stub, and nothing else it names,
    /// whichever way the build would take the file
    #[test]
    fn an_ignore_file_hides_basedpython_sources_alone() {
        let project = Ignoring::new(
            "",
            &[
                (".ignore", "gen.*\n"),
                ("gen.by", ""),
                ("gen.byi", ""),
                ("gen.py", ""),
                ("gen.json", ""),
                ("kept.by", ""),
            ],
        );
        assert!(project.hides("gen.by"));
        assert!(project.hides("gen.byi"));
        assert!(!project.hides("gen.py"));
        assert!(!project.hides("gen.json"));
        assert!(!project.hides("kept.by"));
        // a source the build would carry over beside what it transpiles
        let path = project.root.join("gen.by");
        assert!(leaves_out(
            &project.db,
            project.db.project(),
            &path,
            BuildInput::File
        ));
    }

    /// editing an ignore file that is already there hides what it comes to name, and shows what it
    /// no longer does, though the file neither appears nor goes away
    #[test]
    fn an_edit_to_an_ignore_file_is_seen() {
        for ignore in [".ignore", ".gitignore", "pkg/.ignore", ".git/info/exclude"] {
            let mut project = Ignoring::new(
                "",
                &[
                    (".git/HEAD", "ref: refs/heads/main\n"),
                    (ignore, "# nothing yet\n"),
                    ("pkg/mod.by", ""),
                ],
            );
            assert!(!project.hides("pkg/mod.by"), "{ignore}");
            project.edit(ignore, "mod.by\n");
            assert!(project.hides("pkg/mod.by"), "{ignore}: hidden");
            project.edit(ignore, "# nothing again\n");
            assert!(!project.hides("pkg/mod.by"), "{ignore}: shown");
        }
    }

    /// the excludes of the repository a worktree is of hide what is in the worktree, and an edit
    /// to them is seen, wherever the repository is
    #[test]
    fn an_edit_to_the_excludes_of_a_worktrees_repository_is_seen() {
        let mut project = Ignoring::new(
            "worktree",
            &[
                ("main/.git/HEAD", "ref: refs/heads/main\n"),
                ("main/.git/info/exclude", "# nothing yet\n"),
                ("main/.git/worktrees/w/commondir", "../..\n"),
                ("worktree/mod.by", ""),
            ],
        );
        let directory = project.root.parent().unwrap().to_path_buf();
        let own = directory.join("main/.git/worktrees/w");
        let pointer = format!("gitdir: {own}\n");
        project
            .system
            .write_file(&project.root.join(".git"), &pointer)
            .unwrap();
        assert!(!project.hides("mod.by"));
        let exclude = directory.join("main/.git/info/exclude").to_string();
        project.edit(&exclude, "mod.by\n");
        assert!(project.hides("mod.by"));
    }

    fn system_with(files: &[&str]) -> TestSystem {
        let system = TestSystem::default();
        for file in files {
            system
                .memory_file_system()
                .write_file_all(file, "")
                .expect("an in-memory write succeeds");
        }
        system
    }

    fn roots(paths: &[&str]) -> Vec<SystemPathBuf> {
        paths
            .iter()
            .map(|path| SystemPathBuf::from(*path))
            .collect()
    }

    /// `--out` can name any directory, and a directory the author calls `build` is theirs until
    /// a build writes a manifest into it
    #[test]
    fn an_output_is_recognised_by_its_manifest_not_its_name() {
        let system = system_with(&["/p/anything/.by-manifest", "/p/build/tool.py"]);
        let walk_roots = roots(&["/p"]);
        assert!(is_within_build_output(
            &system,
            SystemPath::new("/p/anything/a.py"),
            &walk_roots
        ));
        assert!(
            is_within_build_output(
                &system,
                SystemPath::new("/p/anything/pkg/a.py"),
                &walk_roots
            ),
            "a file deeper inside the output is inside it too"
        );
        assert!(!is_within_build_output(
            &system,
            SystemPath::new("/p/build/tool.py"),
            &walk_roots
        ));
    }

    /// a manifest left at the root would otherwise empty the project of every file, and a
    /// directory named on the command line is checked because it was asked for
    #[test]
    fn a_walk_root_is_never_itself_an_output() {
        let system = system_with(&["/p/.by-manifest", "/p/build/.by-manifest"]);
        assert!(!is_within_build_output(
            &system,
            SystemPath::new("/p/a.py"),
            &roots(&["/p"])
        ));
        assert!(!is_within_build_output(
            &system,
            SystemPath::new("/p/build/a.py"),
            &roots(&["/p/build"])
        ));
        assert!(!is_build_manifest(
            &SystemPath::new("/p").join(BUILD_MANIFEST),
            &roots(&["/p"])
        ));
        assert!(is_build_manifest(
            &SystemPath::new("/p/build").join(BUILD_MANIFEST),
            &roots(&["/p"])
        ));

        // named inside another walk root, it is still a root of its own: the walk from it keeps
        // what the walk from the root above skips
        let nested = roots(&["/p", "/p/build"]);
        assert!(!is_within_build_output(
            &system,
            SystemPath::new("/p/build/a.py"),
            &nested
        ));
        assert!(!is_build_manifest(
            &SystemPath::new("/p/build").join(BUILD_MANIFEST),
            &nested
        ));
    }
}
