//! what is packed of a directory that a `.pth` or `PYTHONPATH` names
//!
//! such a directory is not one of installed packages: it is a repository, a home directory, or `/`,
//! with whatever its owner keeps there. so what is packed of it is what the checker reads, and not
//! what is left once some names are taken out:
//!
//! - what an import of its modules reads, see [`SearchedDirectory`]
//! - the static resources its `.by` sources import by path
//! - the templates and static files of the installed django apps, which its checks look up
//!
//! a link to a directory is packed as what it leads to, since a package can be there by no other
//! name, but for one that leads back to where it is, and for one after the first of those that
//! another link leads to. a directory that holds the project is as large as the machine in the end,
//! and what runs there has links to all of it: each directory of that is packed once, so what is
//! packed grows with the files there are and not with the ways to them

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use ruff_db::resource::resource_format;
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::{PySourceType, Stmt};
use ruff_python_parser::parse_unchecked_source;
use rustc_hash::FxHashSet;
use ty_module_resolver::{SearchedDirectory, is_module_file};

use super::{Listed, Listing, below, canonical, child, is_environment, listing, warn_left_out};

/// how many directories of one that is packed are looked into. of one that holds the project, which
/// can be `/` or the home directory of whoever works on it, it is how many beside the project
const MOST_DIRECTORIES: usize = 20_000;

/// how large a file that is no module can be, in bytes
const LARGEST_FILE: u64 = 16 * 1024 * 1024;

/// the directories that are packed, each path canonical
pub(super) struct Sources {
    /// those a `.pth` or `PYTHONPATH` names
    named: Vec<PathBuf>,
    /// those of installed packages and of the standard library, which are packed by themselves
    installed: Vec<PathBuf>,
    /// those the checker searches for modules, which can be below a named one
    searched: FxHashSet<PathBuf>,
    /// the project, and the directories the editor has a copy of
    projects: Vec<PathBuf>,
    /// those of template and static files, each below the canonical path of the directory that is
    /// searched for the app it is of
    templates: FxHashSet<PathBuf>,
    /// each directory above one that is searched, or of templates
    above: FxHashSet<PathBuf>,
}

/// what is packed of a directory, by path below it, whose components are separated by `/`
#[derive(Default)]
pub(super) struct Source {
    pub(super) directories: BTreeMap<String, SourceDirectory>,
    pub(super) files: BTreeMap<String, PathBuf>,
    /// where each link that was followed leads, canonical
    pub(super) links: Vec<(String, PathBuf)>,
    left_out: LeftOut,
    /// the directories that a link led to, and what is below them
    linked: FxHashSet<PathBuf>,
    /// each link that was followed where another had led, by where it is
    followed: FxHashSet<PathBuf>,
}

pub(super) struct SourceDirectory {
    /// canonical
    pub(super) real: PathBuf,
    /// whether a link leads there
    pub(super) is_linked: bool,
}

/// what is read of a directory
#[derive(Clone, Copy, PartialEq, Eq)]
enum Read {
    /// what an import reads
    Modules(SearchedDirectory),
    /// all that is not hidden: a template or a static file can have any name
    Everything,
}

impl Read {
    fn reads(self, name: &str) -> bool {
        match self {
            Self::Modules(directory) => directory.reads(name),
            Self::Everything => !name.starts_with('.') || SearchedDirectory::Package.reads(name),
        }
    }

    fn directory(self, name: &str) -> Option<Self> {
        match self {
            Self::Modules(directory) => directory.directory(name).map(Self::Modules),
            Self::Everything => (!name.starts_with('.')).then_some(Self::Everything),
        }
    }
}

/// a directory to look into
struct Waiting {
    /// as it was reached
    path: PathBuf,
    /// canonical
    real: PathBuf,
    /// its path below the directory that is packed
    relative: String,
    /// what is read of it, `None` where that is only what a directory further below it holds
    read: Option<Read>,
    is_linked: bool,
    /// whether it is one that is searched itself, or below one, other than the one that is packed
    is_searched: bool,
}

impl Sources {
    pub(super) fn new(
        named: Vec<PathBuf>,
        installed: Vec<PathBuf>,
        searched: FxHashSet<PathBuf>,
        projects: Vec<PathBuf>,
        templates: FxHashSet<PathBuf>,
    ) -> Self {
        let above = searched
            .iter()
            .chain(&templates)
            .flat_map(|directory| directory.ancestors().skip(1))
            .map(Path::to_path_buf)
            .collect();
        Self {
            named,
            installed,
            searched,
            projects,
            templates,
            above,
        }
    }

    /// what is packed of `root`, one of [`Self::named`]
    pub(super) fn find(&self, root: &Path) -> Source {
        let mut source = Source::default();
        let holds_a_project = self.holds_a_project(root);
        // the shallowest first, so that where there are too many it is the deepest that are left
        // out. those a search starts in by itself come before the others, with the project's, which
        // are not counted, and those that links lead to come after them
        let mut waiting = [const { VecDeque::new() }; 3];
        waiting[0].push_back(Waiting {
            path: root.to_path_buf(),
            real: root.to_path_buf(),
            relative: String::new(),
            read: self.read(root, root, None),
            is_linked: false,
            is_searched: false,
        });
        let mut looked_into = 0;
        while let Some(directory) = waiting.iter_mut().find_map(VecDeque::pop_front) {
            if !(holds_a_project && self.is_of_a_project(&directory.real)) {
                looked_into += 1;
            }
            if looked_into > MOST_DIRECTORIES {
                warn_too_many(root, holds_a_project);
                break;
            }
            let Listing {
                entries, unread, ..
            } = listing(&directory.path);
            for (path, error) in unread {
                source.left_out.add_unread(&path, &error);
            }
            let is_marked = |entry: &Listed| matches!(&*entry.name, "pyvenv.cfg" | "conda-meta");
            if directory.path != root
                && entries.iter().any(is_marked)
                && is_environment(&directory.path)
            {
                continue;
            }
            for entry in entries {
                let Some(next) = self.sort(root, &directory, entry, &mut source) else {
                    continue;
                };
                let turn = if next.is_searched
                    || self.above.contains(&next.real)
                    || holds_a_project && self.is_of_a_project(&next.real)
                {
                    0
                } else {
                    1 + usize::from(next.is_linked)
                };
                waiting[turn].push_back(next);
            }
            // one that holds no module can be imported as well, as a namespace
            if directory
                .read
                .is_some_and(|read| read != Read::Modules(SearchedDirectory::Metadata))
            {
                source.directories.insert(
                    directory.relative,
                    SourceDirectory {
                        real: directory.real,
                        is_linked: directory.is_linked,
                    },
                );
            }
        }
        for (importing, path) in resources(&source.files) {
            match relative_to(root, &path) {
                Some(relative) => source.add(relative, path),
                None => warn_left_out(
                    &path,
                    &format_args!(
                        "`{}` imports it from outside `{}`",
                        importing.display(),
                        root.display()
                    ),
                ),
            }
        }
        std::mem::take(&mut source.left_out).warn();
        source
    }

    /// what is read of the directory at `path`, canonical `real`, `within` being what is because of
    /// the directory it is in
    fn read(&self, path: &Path, real: &Path, within: Option<Read>) -> Option<Read> {
        if self.templates.contains(path) {
            Some(Read::Everything)
        } else if self.searched.contains(real) && within != Some(Read::Everything) {
            Some(Read::Modules(SearchedDirectory::Root))
        } else {
            within
        }
    }

    /// add `entry` of `directory` to `source` where it is a file that is read, and answer the
    /// directory it is where that has to be looked into
    fn sort(
        &self,
        root: &Path,
        directory: &Waiting,
        entry: Listed,
        source: &mut Source,
    ) -> Option<Waiting> {
        let Listed {
            name,
            path,
            is_link,
        } = entry;
        // by its name first: of most of what there is nothing more is asked
        let is_read = directory.read.is_some_and(|read| read.reads(&name))
            && path.extension().is_none_or(|extension| extension != "pyc");
        let real = directory.real.join(&name);
        let within = directory
            .read
            .filter(|_| name != "__pycache__")
            .and_then(|read| read.directory(&name));
        let read = self.read(&path, &real, within);
        if !is_read && read.is_none() && !self.above.contains(&real) && !self.above.contains(&path)
        {
            return None;
        }
        let relative = child(&directory.relative, &name);
        // through a link. one that is neither, such as a pipe, is nothing to import, and to open it
        // can be to wait for whoever writes to it
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                source.left_out.add_unread(&path, &error);
                return None;
            }
        };
        if !metadata.is_dir() {
            if !is_read || !metadata.is_file() {
                return None;
            }
            if is_module_file(&name) {
                source.files.insert(relative, path);
            } else {
                source.add(relative, path);
            }
            return None;
        }
        // one that is only read as a file
        if read.is_none() && !self.above.contains(&real) && !self.above.contains(&path) {
            return None;
        }
        if !is_link && self.installed.contains(&real) {
            return None;
        }
        let is_searched = directory.is_searched || self.searched.contains(&real);
        let link = real;
        let real = if is_link {
            canonical(&path)
        } else {
            link.clone()
        };
        let is_linked = directory.is_linked || is_link;
        let refused = if self.holds_a_project(root) {
            let is_looked_into = |other: &PathBuf| real.starts_with(other);
            let leads_back = is_link
                && (root.starts_with(&real)
                    || self.holds_a_project(&real)
                    || self.named.iter().any(is_looked_into)
                    || self.installed.iter().any(is_looked_into))
                // below what a link leads to there can be one of these, and one another led to
                || is_linked && (self.named.contains(&real) || source.linked.contains(&real));
            leads_back.then_some(
                "it leads into a directory that is looked into itself, or to one that holds one",
            )
        } else if !is_link {
            None
        } else if directory.real.starts_with(&real) || root.starts_with(&real) {
            Some("it is a link to a directory that holds it")
        } else if directory.is_linked && !source.followed.insert(link) {
            Some("it is a link that is packed elsewhere already")
        } else {
            None
        };
        if let Some(reason) = refused {
            source.left_out.add(&path, reason);
            return None;
        }
        if is_link {
            source.links.push((relative.clone(), real.clone()));
        }
        if is_linked {
            source.linked.insert(real.clone());
        }
        Some(Waiting {
            path,
            real,
            relative,
            read,
            is_linked,
            is_searched,
        })
    }

    fn holds_a_project(&self, directory: &Path) -> bool {
        self.projects
            .iter()
            .any(|project| project != directory && project.starts_with(directory))
    }

    /// whether `directory` is in a project, or on the way to one
    fn is_of_a_project(&self, directory: &Path) -> bool {
        self.projects
            .iter()
            .any(|project| project.starts_with(directory) || directory.starts_with(project))
    }
}

impl Source {
    /// add the file at `path`, which is no module, unless it is one there is or it is too large
    fn add(&mut self, relative: String, path: PathBuf) {
        if self.files.contains_key(&relative) {
            return;
        }
        match fs::metadata(&path) {
            Ok(metadata) if !metadata.is_file() => {}
            Ok(metadata) if metadata.len() > LARGEST_FILE => warn_left_out(
                &path,
                &format_args!("it is larger than {} MB", LARGEST_FILE / 1024 / 1024),
            ),
            // one that is there and cannot be read is said to be left out as any other is
            _ => {
                // by way of a directory that is a link and nothing is read of, for one
                let real = canonical(&path);
                if real != path {
                    self.links.push((relative.clone(), real));
                }
                self.files.insert(relative, path);
            }
        }
    }
}

/// the path of `path` below `root`, its components separated by `/`
fn relative_to(root: &Path, path: &Path) -> Option<String> {
    let names: Vec<&str> = below(root, path)?
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    Some(names.join("/"))
}

/// each static resource the basedpython sources among `files` import, with the source
fn resources(files: &BTreeMap<String, PathBuf>) -> Vec<(PathBuf, PathBuf)> {
    struct Imported(Vec<String>);

    impl<'a> StatementVisitor<'a> for Imported {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            if let Stmt::Import(import) = stmt {
                self.0.extend(
                    import
                        .names
                        .iter()
                        .filter(|alias| alias.is_resource)
                        .map(|alias| alias.name.to_string()),
                );
            }
            walk_stmt(self, stmt);
        }
    }

    let mut resources = Vec::new();
    for path in files.values() {
        let Some(source_type) = path
            .extension()
            .and_then(|extension| extension.to_str())
            .and_then(PySourceType::try_from_extension)
            .filter(|source_type| source_type.is_basedpython())
        else {
            continue;
        };
        // one that cannot be read is said to be left out where it is packed
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let parsed = parse_unchecked_source(&text, source_type);
        let mut imported = Imported(Vec::new());
        imported.visit_body(parsed.suite());
        let Some(directory) = path.parent() else {
            continue;
        };
        for name in imported.0 {
            let name = Path::new(&name);
            let extension = name.extension().and_then(|extension| extension.to_str());
            if name.is_absolute() || resource_format(extension).is_none() {
                continue;
            }
            let resource = normalized(&directory.join(name));
            if resource.is_file() {
                resources.push((path.clone(), resource));
            }
        }
    }
    resources
}

/// `path`, absolute, without its `.` and `..`, as the checker finds a resource: by the text of its
/// path and not by where the links in it lead
fn normalized(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component),
        }
    }
    normalized
}

/// what is left out of a directory, by why it is: the first, and how many more. it is said in one
/// line for each reason, as below `/` there can be thousands
#[derive(Default)]
struct LeftOut(BTreeMap<String, (PathBuf, usize)>);

impl LeftOut {
    fn add(&mut self, path: &Path, reason: &str) {
        if let Some((_, others)) = self.0.get_mut(reason) {
            *others += 1;
        } else {
            self.0.insert(reason.to_owned(), (path.to_path_buf(), 0));
        }
    }

    fn add_unread(&mut self, path: &Path, error: &io::Error) {
        // a process that ends takes its directory below `/proc` with it
        if error.kind() != io::ErrorKind::NotFound {
            self.add(path, &error.to_string());
        }
    }

    fn warn(self) {
        for (reason, (path, others)) in self.0 {
            if others == 0 {
                warn_left_out(&path, &reason);
            } else {
                warn_left_out(
                    &path,
                    &format_args!("{reason}. {others} more are left out like it"),
                );
            }
        }
    }
}

#[expect(clippy::print_stderr)]
fn warn_too_many(root: &Path, holds_a_project: bool) {
    let held = if holds_a_project {
        format!("the project and more than {MOST_DIRECTORIES} directories beside it")
    } else {
        format!("more than {MOST_DIRECTORIES} directories, with those its links lead to")
    };
    eprintln!(
        "warning: `{}`, which a `.pth` or `PYTHONPATH` names, holds {held}. the deepest of them \
         are left out of the environment, and an import from one is not resolved",
        root.display()
    );
}
