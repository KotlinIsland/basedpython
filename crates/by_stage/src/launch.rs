//! `_by_launch.py` — how a program is started from a tree laid out as a mirror of the project.
//!
//! a mirror keeps every file where it is in the project, so its module roots are directories of
//! the tree rather than the tree itself, and python finds a module of a src-layout project only
//! once `src` is on `sys.path`. that is as true of the project's own sources, which plain python
//! imports only with the roots on `PYTHONPATH` or through an editable install. the launcher is the
//! plain python a build writes for it: it gives the program the project's search paths where
//! `by check` reads them, as `by run` gives a program run in place, and runs it
//!
//! nothing of by's runs in it, so a copy of the tree runs wherever it is put, on any python the
//! tree was built for

use std::path::Path;

use ruff_db::system::SystemPath;
use ty_project::{Db as _, ProjectDatabase};

use crate::record::SearchPathRecord;
use crate::sourcemap::py_str_literal;
use crate::staging::Staging;

/// the name of the launcher, at the top of the tree
pub const BY_LAUNCH_FILENAME: &str = "_by_launch.py";

/// the directories of the tree a mirror of the project rooted at `root` gives the program on
/// `sys.path`, relative to the tree, as [`ty_module_resolver::mirror_search_path`] says the
/// checker reads them
pub fn mirror_search_path(db: &ProjectDatabase, root: &Path) -> SearchPathRecord {
    let Some(system_root) = SystemPath::from_std_path(root) else {
        return SearchPathRecord::default();
    };
    let found = ty_module_resolver::mirror_search_path(
        db,
        db.project().program(db).resolver_environment(db),
        system_root,
    );
    let relative = |paths: &[ruff_db::system::SystemPathBuf]| -> Vec<String> {
        paths
            .iter()
            .filter_map(|path| ty_module_resolver::below_root(system_root, path))
            .map(|names| {
                if names.is_empty() {
                    ".".to_owned()
                } else {
                    names.join("/")
                }
            })
            .collect()
    };
    SearchPathRecord {
        extra: relative(&found.extra),
        roots: relative(&found.roots),
    }
}

/// write the launcher into `staging`, for a program whose search path is `search_path` and that
/// runs `main` when it is given nothing to run
pub fn stage_launcher(
    staging: &mut Staging,
    search_path: &SearchPathRecord,
    main: Option<&str>,
) -> anyhow::Result<()> {
    staging.write(
        Path::new(BY_LAUNCH_FILENAME),
        None,
        &render(search_path, main),
    )
}

/// the launcher's source
fn render(search_path: &SearchPathRecord, main: Option<&str>) -> String {
    let list = |entries: &[String]| -> String {
        let items: Vec<String> = entries.iter().map(|entry| py_str_literal(entry)).collect();
        format!("[{}]", items.join(", "))
    };
    let definitions = format!(
        "EXTRA = {}\nROOTS = {}\nMAIN = {}\n",
        list(&search_path.extra),
        list(&search_path.roots),
        main.map_or_else(|| "None".to_owned(), py_str_literal)
    );
    format!("{LAUNCHER_HEAD}{definitions}{LAUNCHER_BODY}")
}

/// the launcher up to its search path and its entry module
const LAUNCHER_HEAD: &str = r#"# written by `by build`: starts the program this tree holds as `by run` starts it in the project
#
#     python _by_launch.py -m package.module [arguments]
#     python _by_launch.py path/to/script.py [arguments]
#     python _by_launch.py -c command [arguments]
#     python _by_launch.py [arguments]                     runs the project's `run.main`
#
# the tree mirrors the project, so its module roots are directories of it. the program is given
# them as plain python is given them on `PYTHONPATH`, where `by check` reads them: the extra paths
# of the project's configuration, then the entries of `PYTHONPATH`, then the module roots, ahead
# of the standard library and the installed packages, behind the directory python puts first, the
# top of the tree for a module and a script's own directory for a script. every python the program
# starts is given them through `PYTHONPATH`. the project's `sitecustomize` and `usercustomize`,
# which python imports from them as it starts, are run once they are there, as python's `site` runs
# them
#
# python has imported `os` and `sys` as it started, and nothing else is imported but `runpy` to run
# a module, which `python -m` imports as well: a module of the project may be named as one of the
# standard library's, which python would import in its place
import os
import sys

"#;

/// the launcher after its search path and its entry module
const LAUNCHER_BODY: &str = r#"
TOP = os.path.dirname(os.path.abspath(__file__))
HERE = os.path.normcase(os.path.realpath(__file__))


def _absolute(paths):
    return [os.path.normpath(os.path.join(TOP, *path.split("/"))) for path in paths]


def _real(path):
    return os.path.normcase(os.path.realpath(path or os.curdir))


def install(head):
    """Give this python and every python it starts the project's search paths, behind `head`,
    the directory python puts at the head of `sys.path` for how the program starts, there where
    python put this file's, or nothing under `-P`."""
    extra, roots = _absolute(EXTRA), _absolute(ROOTS)
    given = "" if sys.flags.ignore_environment else os.environ.get("PYTHONPATH", "")
    written = given.split(os.pathsep) if given else []
    # as python puts them on `sys.path`: absolute, an empty one the working directory
    inherited = [os.path.abspath(entry) for entry in written]
    started = 0 if sys.flags.safe_path else 1
    spelled = {os.path.normcase(entry) for entry in inherited}
    rest = [
        entry
        for entry in sys.path[started:]
        if os.path.normcase(os.path.abspath(entry)) not in spelled
    ]
    path = [] if sys.flags.safe_path else [head]
    seen = {_real(entry) for entry in path}
    for entry in extra + inherited + roots:
        if _real(entry) not in seen:
            seen.add(_real(entry))
            path.append(entry)
    sys.path[:] = path + rest
    os.environ["PYTHONPATH"] = os.pathsep.join(extra + written + roots)
    # python's `site` imported the first `sitecustomize` and `usercustomize` on a `sys.path` without
    # the search paths. one of them now ahead of it is the one it imports with them
    search = extra + inherited + roots + rest
    if not sys.flags.no_site:
        _customize("sitecustomize", search)
        if not sys.flags.isolated and not sys.flags.no_user_site:
            _customize("usercustomize", search)


def _customize(name, search):
    finder = sys.modules["_frozen_importlib_external"].PathFinder
    spec = finder.find_spec(name, search)
    if spec is None or spec.loader is None:
        return
    imported = sys.modules.get(name)
    if imported is not None and getattr(imported, "__file__", None) == spec.origin:
        return
    module = sys.modules["_frozen_importlib"].module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)


def _fresh_main():
    import builtins

    main = type(sys)("__main__")
    main.__builtins__ = builtins
    sys.modules["__main__"] = main
    return main


def run_module(name, arguments):
    """Run the module `name` as `python -m` runs it, in a `__main__` of its own."""
    import runpy

    _fresh_main()
    sys.argv = ["-m", *arguments]
    runpy._run_module_as_main(name)


def run_code(code, arguments):
    """Run `code` as `python -c` runs it."""
    main = _fresh_main()
    sys.argv = ["-c", *arguments]
    exec(compile(code, "<string>", "exec", dont_inherit=True), main.__dict__)


def run_path(path, arguments):
    """Run the file, directory or zip file at `path` as `python path` runs it."""
    if os.path.isdir(path) or not path.endswith((".py", ".pyw")) and _is_zip(path):
        # python runs the `__main__` of what it puts at the head of `sys.path`
        import runpy

        _fresh_main()
        sys.argv = arguments
        runpy._run_module_as_main("__main__", alter_argv=False)
        return
    loader = sys.modules["_frozen_importlib_external"].SourceFileLoader("__main__", path)
    main = _fresh_main()
    main.__file__ = path
    main.__loader__ = loader
    if sys.version_info < (3, 15):
        main.__cached__ = None
    sys.argv = arguments
    with open(path, "rb") as source:
        code = compile(source.read(), path, "exec", dont_inherit=True)
    exec(code, main.__dict__)


def _is_zip(path):
    try:
        with open(path, "rb") as file:
            file.seek(-22, 2)
            return b"PK\x05\x06" in file.read(22)
    except OSError:
        return False


def _usage(message):
    sys.stderr.write(
        f"{message}\nusage: {sys.executable} [option] ... [-c cmd | -m mod | file | -] [arg] ...\n"
        "Try `python -h' for more information.\n"
    )
    sys.exit(2)


def _start(arguments):
    if arguments[:1] == ["-m"]:
        if len(arguments) < 2:
            _usage("Argument expected for the -m option")
        install(TOP)
        run_module(arguments[1], arguments[2:])
    elif arguments[:1] == ["-c"]:
        if len(arguments) < 2:
            _usage("Argument expected for the -c option")
        install("")
        run_code(arguments[1], arguments[2:])
    elif arguments:
        path = os.path.abspath(arguments[0])
        if not os.path.exists(path):
            sys.stderr.write(
                f"{sys.executable}: can't open file {path!r}: [Errno 2] No such file or directory\n"
            )
            sys.exit(2)
        # python puts the directory of the file it runs, its links resolved, at the head, and the
        # directory or zip file it runs itself
        head = path if os.path.isdir(path) or _is_zip(path) else os.path.dirname(os.path.realpath(path))
        install(head)
        run_path(path, arguments)
    elif MAIN is not None:
        install(TOP)
        run_module(MAIN, arguments)
    else:
        _usage("Argument expected: a module, a script, or the project's `run.main`")


def main():
    try:
        _start(sys.argv[1:])
    except (SystemExit, KeyboardInterrupt):
        raise
    except BaseException as error:
        # what the program raised, reported as python reports it, without this file's frames
        traceback = error.__traceback__
        while traceback is not None and _real(traceback.tb_frame.f_code.co_filename) == HERE:
            traceback = traceback.tb_next
        sys.excepthook(type(error), error.with_traceback(traceback), traceback)
        sys.exit(1)


if __name__ == "__main__":
    main()
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_launcher_names_its_search_path_and_entry() {
        let rendered = render(
            &SearchPathRecord {
                extra: vec!["vendor".to_owned()],
                roots: vec!["src".to_owned(), ".".to_owned()],
            },
            Some("app.main"),
        );
        assert!(rendered.contains("\nEXTRA = [\"vendor\"]\n"), "{rendered}");
        assert!(
            rendered.contains("\nROOTS = [\"src\", \".\"]\n"),
            "{rendered}"
        );
        assert!(rendered.contains("\nMAIN = \"app.main\"\n"), "{rendered}");
    }
}
