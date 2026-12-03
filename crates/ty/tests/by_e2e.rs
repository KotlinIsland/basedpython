use by_ir::mangle::mangle;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};
use ty_static::EnvVars;

pub mod common;

use common::{by_executable, user_config_directory_env_var, without_user_configuration};

/// `by`, as a test starts it: reading no user-level configuration, as [`common::by_command`]
/// starts it, and with [`test_cache_home`] for its cache
fn by_command() -> Command {
    let mut command = common::by_command();
    command.envs(cache_home(test_cache_home()));
    command
}

/// `text` as python's `repr` of a string writes it between its quotes: a windows path's `\`
/// doubled
fn in_repr(text: &str) -> String {
    text.replace('\\', "\\\\")
}

/// the variables that make `dir` the user cache directory of a `by` started with them: windows
/// reads `LOCALAPPDATA` where unix reads `XDG_CACHE_HOME`
fn cache_home(dir: impl AsRef<Path>) -> [(&'static str, PathBuf); 2] {
    let dir = dir.as_ref().to_path_buf();
    [("XDG_CACHE_HOME", dir.clone()), ("LOCALAPPDATA", dir)]
}

/// the user cache directory `by` shares with ty, where `by run` keeps what it transpiles a
/// program into, for a `by` a test starts: in the test target directory, so that what each test's
/// project leaves there is not left in the user's own
fn test_cache_home() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("by_e2e-cache")
}

/// the system temp directory with its links resolved, where every test's directories are made
///
/// `by` reports a path of a project in canonical form, as it reads the project, so a test
/// comparing its own path with one `by` or python reports has to have made it there: on macOS the
/// temp directory `/var/folders/…` is `/private/var/folders/…` once resolved. it is also handed to
/// `tempfile`, so a [`tempdir`] is made below it
fn temp_root() -> &'static Path {
    static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        let root =
            dunce::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        // another root already handed over is one this process resolved the same way
        let _ = tempfile::env::override_temp_dir(&root);
        root
    })
}

/// a temporary directory below [`temp_root`], which goes when it is dropped
fn tempdir() -> std::io::Result<tempfile::TempDir> {
    temp_root();
    tempfile::tempdir()
}

/// a directory a test builds a project in, which goes when the test passes
///
/// a failing test keeps it, so the project and whatever the command wrote into it can
/// still be read, and names it on stderr, which the test runner prints with the failure
///
/// the name carries the process id, for the same reason the `by_build` suites' directories
/// do: a fixed path under the system temp directory is shared by two concurrent runs,
/// which then overwrite each other between the build and the read
struct Scratch(PathBuf);

impl Scratch {
    /// an empty place for `name` under the system temp directory
    fn new(name: impl std::fmt::Display) -> Self {
        let path = temp_root().join(format!("{name}_p{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if std::thread::panicking() {
            #[expect(
                clippy::print_stderr,
                reason = "the failure output is where a kept directory has to be named"
            )]
            {
                eprintln!("kept the failing test's directory: {}", self.0.display());
            }
        } else {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

/// what a process wrote, as text whose every line ends with `\n`: python writes its output in
/// text mode, which ends a line with `\r\n` on windows
fn output_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

/// every test starts the `by` under test through `common`, which keeps the user-level
/// configuration of the machine running the tests away from it: no other test source names the
/// binary, and none spawns the path `common` hands out for another program to start
#[test]
fn only_the_common_module_names_the_by_under_test() {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let common = tests.join("common").join("mod.rs");
    // spelled in pieces, so this source does not name what it looks for
    let names = [
        concat!("CARGO_BIN_", "EXE_"),
        concat!("cargo_", "bin("),
        concat!("cargo_", "bin!("),
    ];
    let spawned = regex::Regex::new(concat!(
        r"Command::new\(\s*(common::)?",
        r"by_executable\(\)"
    ))
    .unwrap();
    let mut offenders = Vec::new();
    for entry in walkdir::WalkDir::new(&tests) {
        let entry = entry.unwrap();
        let path = entry.path();
        if path == common || path.extension().is_none_or(|extension| extension != "rs") {
            continue;
        }
        let source = fs::read_to_string(path).unwrap();
        for (number, line) in source.lines().enumerate() {
            if names.iter().any(|name| line.contains(name)) || spawned.is_match(line) {
                offenders.push(format!("{}:{}: {line}", path.display(), number + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "start the `by` under test through `common::by_command`, or hand `common::by_executable` \
         to a program whose command goes through `common::without_user_configuration`:\n{}",
        offenders.join("\n")
    );
}

fn transpile(source: &str) -> String {
    let raw = run_transpile(source, &[]);
    // the future import is opt-in, so it's normally absent. a few inputs
    // (e.g. user-written `from __future__`) can still surface it first;
    // strip it here so tests assert on the user-relevant tail either way
    raw.strip_prefix("from __future__ import annotations\n")
        .map(str::to_owned)
        .unwrap_or(raw)
}

fn reverse_transpile(source: &str) -> String {
    run_transpile(source, &["--reverse"])
}

fn run_transpile(source: &str, extra_args: &[&str]) -> String {
    let mut cmd = by_command();
    cmd.arg("transpile");
    cmd.args(extra_args);
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn by");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(source.as_bytes())
        .unwrap();

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "by exited with error:\n{}",
        output_text(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// A project whose program reads a data file sitting beside it.
///
/// Written by each `compile` staging test, which then differ only in what they do
/// to the tree afterwards.
fn resource_project(name: &str) -> Scratch {
    let dir = Scratch::new(name);
    fs::create_dir_all(dir.join("data")).unwrap();
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("data").join("config.json"),
        "{\"greeting\": \"hi\"}\n",
    )
    .unwrap();
    fs::write(
        dir.join("helper.py"),
        "def helper() -> int:\n    return 1\n",
    )
    .unwrap();
    fs::write(
        dir.join("main.by"),
        "from pathlib import Path\n\n\ndef go() -> str:\n    \
         return (Path(__file__).parent / \"data\" / \"config.json\").read_text()\n",
    )
    .unwrap();
    dir
}

/// Whether `by` refused because this host's interpreter is below the native floor.
///
/// `by compile` probes an interpreter before it does anything, and
/// `by_build::MINIMUM_PYTHON` refuses one older than 3.11 by name. On a host whose
/// ambient `python3` is older that is not a failure of the code under test, and a
/// test that asserted its way through it reported a wall of unrelated noise — so
/// every `compile` test here skips on it, the way `by_build`'s own suite does.
/// Pin `PYTHON` to a 3.11+ interpreter to actually run them.
#[allow(
    clippy::print_stderr,
    reason = "skip notices belong on the harness's stderr"
)]
fn refused_for_python_version(result: &std::process::Output) -> bool {
    let refused = output_text(&result.stderr).contains("a native build needs python 3.11 or later");
    if refused {
        eprintln!("skipping: this host's python is below the native compilation floor");
    }
    refused
}

/// Run `by compile` in `dir`, or `None` when this host cannot compile natively.
fn compile_in(dir: &Path) -> Option<std::process::Output> {
    let result = by_command()
        .args(["compile", "--emit-c-only"])
        .current_dir(dir)
        .output()
        .expect("failed to spawn by");
    if refused_for_python_version(&result) {
        return None;
    }
    assert!(
        result.status.success(),
        "by exited with error:\n{}",
        output_text(&result.stderr)
    );
    Some(result)
}

#[test]
fn compile_carries_the_rest_of_the_project_into_the_output_tree() {
    // a compiled module is only half of a project. `main.by` reads its data file
    // relative to itself, and the extension's `__file__` is its own place in the
    // output tree — so a tree holding artefacts and nothing else fails on the
    // first `open`, with a `FileNotFoundError` naming a path in a directory the
    // author never wrote anything to. `compile` writes everything `build` writes
    // and the extensions as well, so a compiled module finds its data exactly
    // where its interpreted twin would
    let dir = resource_project("by_cli_compile_resources");
    if compile_in(&dir).is_none() {
        return;
    }

    let out = dir.join("build");
    assert!(out.join("main.c").exists(), "the module is compiled");
    assert!(
        out.join("data").join("config.json").exists(),
        "a data file lands at the same relative place it had in the source"
    );
    assert!(
        out.join("helper.py").exists(),
        "a hand-written python module beside the source is carried over too"
    );
    assert!(
        out.join("main.py").exists(),
        "the `.by` is transpiled too, so the module imports whether or not its \
         extension was built"
    );
    assert!(
        out.join("_by_sourcemap.py").exists() && out.join("_by_build.json").exists(),
        "the tree describes itself, the way a `by build` tree does"
    );
}

#[test]
fn compiling_one_module_leaves_the_others_importable() {
    // the docs offer `by compile app.hot` as "compile one module, leave the rest
    // interpreted". while `compile` wrote artefacts alone that was not what
    // happened: the modules nobody named reached the tree as `.by`, which python
    // cannot import, and the second invocation's `finish` took the first's
    // artefact back as well — so `compile a` then `compile b` left a tree that
    // could import neither
    let dir = resource_project("by_cli_compile_one_of_many");
    fs::write(dir.join("other.by"), "def other() -> int:\n    return 2\n").unwrap();

    let compile_one = |name: &str| -> bool {
        let result = by_command()
            .args(["compile", "--emit-c-only", name])
            .current_dir(&dir)
            .output()
            .expect("failed to spawn by");
        if refused_for_python_version(&result) {
            return false;
        }
        assert!(
            result.status.success(),
            "by exited with error:\n{}",
            output_text(&result.stderr)
        );
        true
    };
    let out = dir.join("build");

    if !compile_one("main.by") {
        return;
    }
    assert!(out.join("main.c").exists(), "the named module is compiled");
    assert!(
        out.join("other.py").exists(),
        "a module nobody named still reaches the tree as importable python"
    );

    assert!(compile_one("other.by"), "the second compile ran");
    assert!(
        out.join("other.c").exists(),
        "the newly named one is compiled"
    );
    assert!(
        out.join("main.py").exists(),
        "and the previously named one is still importable"
    );
}

#[test]
fn a_compile_leaves_a_build_tree_readable() {
    // `compile` and `build` write to the same directory by design. while
    // `compile` wrote artefacts alone it took the sourcemap and the build record
    // with it, and `by restage` — the language server's re-stage —
    // then refused the tree for having no `_by_build.json`, so a compile silently
    // disabled the editor plugin against it
    let dir = resource_project("by_cli_compile_then_restage");
    let result = by_command()
        .arg("build")
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    assert!(result.status.success());
    if compile_in(&dir).is_none() {
        return;
    }

    let restaged = by_command()
        .args(["restage", "build", "main.by"])
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    let answer = output_text(&restaged.stdout);
    assert!(
        answer.contains("\"generated\""),
        "the tree is still one a re-stage can read:\n{answer}"
    );
}

/// a project with no `.by` source builds as any other does, into a mirror of the project, which
/// holds its python as it is, and `--print-manifest` names the packages it builds into, which a
/// wheel is made of
#[test]
fn a_project_with_no_basedpython_source_builds_into_its_module_tree() {
    let dir = Scratch::new("by_cli_build_no_by_source");
    fs::create_dir_all(dir.join("src/pkg")).unwrap();
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
    )
    .unwrap();
    fs::write(dir.join("src/pkg/__init__.py"), "x = 1\n").unwrap();

    let result = by_command()
        .args(["build", "--print-manifest"])
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&result.stdout);
    let stderr = output_text(&result.stderr);
    assert!(result.status.success(), "by build failed:\n{stderr}");
    assert!(
        stdout.lines().any(|line| line == "package pkg"),
        "the build names no package:\n{stdout}\n{stderr}"
    );
    assert_eq!(
        fs::read_to_string(dir.join("build/src/pkg/__init__.py"))
            .ok()
            .as_deref(),
        Some("x = 1\n"),
        "{stderr}"
    );
}

#[test]
fn a_second_output_directory_is_not_carried_into_the_first() {
    // a project can have more than one output tree — `by build --out one` beside
    // `by build --out two`. only the directory *this* run was given is known to
    // be an output from its arguments; the other is recognised by the
    // `.by-manifest` it carries, and without that it is carried over as though it
    // were source, putting a whole copy of one tree inside the other
    let dir = Scratch::new("by_cli_two_outputs");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
    )
    .unwrap();
    fs::write(dir.join("main.by"), "x = 1\n").unwrap();
    fs::write(dir.join("data.json"), "{}\n").unwrap();

    let build_into = |name: &str| {
        let result = by_command()
            .args(["build", "--out", name])
            .current_dir(&dir)
            .output()
            .expect("failed to spawn by");
        assert!(
            result.status.success(),
            "by build failed:\n{}",
            output_text(&result.stderr)
        );
    };
    build_into("one");
    build_into("two");

    assert!(dir.join("two").join("main.py").exists(), "the build ran");
    assert!(
        !dir.join("two").join("one").exists(),
        "the first output tree was copied into the second"
    );
}

#[test]
fn compile_takes_back_what_the_previous_compile_wrote() {
    // the output tree is a mirror rather than a pile: a resource deleted from the
    // source is deleted from the tree. without the manifest it would keep being
    // read, and a wheel built from the same tree would ship it
    let dir = resource_project("by_cli_compile_stale");
    if compile_in(&dir).is_none() {
        return;
    }
    let out = dir.join("build");
    assert!(out.join("data").join("config.json").exists());

    fs::remove_file(dir.join("data").join("config.json")).unwrap();
    assert!(compile_in(&dir).is_some(), "the second compile ran");
    assert!(
        !out.join("data").join("config.json").exists(),
        "a resource the source no longer has is taken back out of the tree"
    );
}

#[test]
fn a_build_takes_back_the_artifacts_a_compile_left() {
    // `compile` and `build` write to the same directory by default, and python's
    // finder prefers an extension to source. an artefact left behind by an
    // earlier `compile` would therefore go on shadowing the `.py` this `build`
    // writes in its place — which is why `compile` records what it produced even
    // though `by_build` is what laid it out
    let dir = resource_project("by_cli_compile_then_build");
    if compile_in(&dir).is_none() {
        return;
    }
    let out = dir.join("build");
    assert!(out.join("main.c").exists());

    let result = by_command()
        .arg("build")
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    assert!(
        result.status.success(),
        "by exited with error:\n{}",
        output_text(&result.stderr)
    );
    assert!(out.join("main.py").exists(), "the build wrote the module");
    assert!(
        !out.join("main.c").exists(),
        "what the compile produced is taken back"
    );
}

#[test]
fn compile_refuses_to_carry_a_file_over_an_artifact_it_wrote() {
    // a project can keep a `main.c` of its own beside `main.by` — and the
    // compiler writes its generated C under that same name. carrying the
    // hand-written one over would leave a tree whose generated half is somebody
    // else's file, with nothing said about it, so it is reported the way two
    // sources claiming one module are
    let dir = resource_project("by_cli_compile_artifact_collision");
    fs::write(dir.join("main.c"), "/* hand-written */\n").unwrap();

    let result = by_command()
        .args(["compile", "--emit-c-only"])
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    if refused_for_python_version(&result) {
        return;
    }
    let stderr = output_text(&result.stderr);
    assert!(!result.status.success(), "by should have failed:\n{stderr}");
    assert!(
        stderr.contains("already wrote an artifact of that name"),
        "the collision is named:\n{stderr}"
    );
    assert!(
        !fs::read_to_string(dir.join("build").join("main.c"))
            .unwrap()
            .contains("hand-written"),
        "the generated C is left as the compiler wrote it"
    );
}

#[test]
fn compile_does_not_read_the_tree_it_writes() {
    // the output holds a copy of every resource the build carried over, including
    // the project's `.py` modules. a second `compile` that walked them would
    // compile each module twice — once from the source and once from the copy —
    // and the two would claim the same artifact
    //
    // the directory is deliberately *not* one of the names the project walk skips
    // by default (`build`, `out`, `target`, …). those are turned away whoever
    // asks, so a tree written to one of them would pass this test even if the
    // build never told the database where its own output was going.
    //
    // two mechanisms keep `generated/` out — the output this run was given, and
    // the `.by-manifest` any output carries — and either alone is enough here.
    // the manifest is the only one that covers an output this run was *not*
    // given, which `a_second_output_directory_is_not_carried_into_the_first`
    // is for
    let dir = resource_project("by_cli_compile_not_own_input");
    let compile = || -> Option<usize> {
        let result = by_command()
            .args(["compile", "--emit-c-only", "-o", "generated"])
            .current_dir(&dir)
            .output()
            .expect("failed to spawn by");
        if refused_for_python_version(&result) {
            return None;
        }
        assert!(
            result.status.success(),
            "by exited with error:\n{}",
            output_text(&result.stderr)
        );
        // the count `compile` reports, not the per-artifact lines: `--emit-c-only`
        // does not print those, so counting them compares nothing to nothing
        let stderr = output_text(&result.stderr);
        let reported = stderr
            .lines()
            .find_map(|line| line.strip_prefix("compiled ")?.strip_suffix(" module(s)"))
            .and_then(|count| count.parse::<usize>().ok());
        Some(reported.unwrap_or_else(|| panic!("no module count in:\n{stderr}")))
    };
    let Some(first) = compile() else {
        return;
    };
    assert!(first > 0, "the first compile compiled something");
    assert_eq!(
        Some(first),
        compile(),
        "the second compile sees the same sources as the first"
    );
}

#[test]
fn compile_emits_only_the_files_it_was_given_and_still_resolves_the_others() {
    // `by compile a.py` used to compile every source in the project and ignore the
    // argument entirely. that is not a harmless superset: it costs every other
    // module's build time, it fails the command for a diagnostic in a file nobody
    // named, and it silently compiles a file sitting beside the one under test —
    // which invalidated a delta-debugging run whose original was in the same
    // directory as each candidate
    //
    // the database still holds the whole project, because a type imported from a
    // sibling has to resolve. that is what `lib.py` is here to prove: it is never
    // compiled, and `wanted.py` still lowers `Point` rather than declining
    let dir = Scratch::new("by_cli_only_named");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("lib.py"),
        "class Point:\n    def __init__(self) -> None:\n        self.x: int = 7\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("wanted.py"),
        "from lib import Point\n\n\ndef go() -> int:\n    p = Point()\n    return p.x\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("other.py"),
        "def unrelated() -> int:\n    return 2\n",
    )
    .unwrap();

    let out = dir.join("build");
    let result = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["compile", "wanted.py", "-o"])
        .arg(&out)
        .arg("--emit-c-only")
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    if refused_for_python_version(&result) {
        return;
    }
    assert!(
        result.status.success(),
        "by exited with error:\n{}",
        output_text(&result.stderr)
    );

    assert!(out.join("wanted.c").exists(), "the named file is compiled");
    assert!(
        !out.join("lib.c").exists() && !out.join("other.c").exists(),
        "a file that was not named is not compiled"
    );

    // the cross-module type resolved: a declined body would not carry the
    // attribute read at all
    let emitted = std::fs::read_to_string(out.join("wanted.c")).expect("the C is readable");
    assert!(
        emitted.contains(&format!("by_{}_{}", mangle("wanted"), mangle("go"))),
        "`go` lowered natively, so `Point` resolved out of the uncompiled sibling"
    );
}

#[test]
fn compile_checks_the_files_it_was_given_as_check_does() {
    // a sibling of a named file is resolved, not checked. the checker runs its lints in
    // every file the project claims, and a lint reads further code of its own — the
    // override check reads each base class's methods — so a compile whose project claimed
    // every module did that for every module the named file's inference reached. on a
    // copy of the stdlib that was most of it, and `by compile configparser.py` ran for
    // minutes after `by check configparser.py` had finished
    //
    // what tells the two apart from outside is a note the checker adds only where the
    // project claims the code it points at: `P.m` is in `lib.py`, which `by check
    // main.py` does not claim, so its diagnostic goes without the advice to change
    // `m`'s body
    let dir = Scratch::new("by_cli_compile_checks_as_check");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("lib.py"),
        "from typing import Protocol\n\n\nclass P(Protocol):\n    def m(self) -> None: ...\n\n\nclass C(P):\n    pass\n",
    )
    .unwrap();
    std::fs::write(dir.join("main.py"), "from lib import C\n\nC()\n").unwrap();

    let checked = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["check", "main.py"])
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    let checked = output_text(&checked.stdout);
    assert!(
        checked.contains("Cannot instantiate abstract class `C`"),
        "the check reports the instantiation:\n{checked}"
    );

    let out = dir.join("build");
    let compiled = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["compile", "main.py", "-o"])
        .arg(&out)
        .arg("--emit-c-only")
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    if refused_for_python_version(&compiled) {
        return;
    }
    let reported = output_text(&compiled.stderr);
    assert!(
        compiled.status.success(),
        "by exited with error:\n{reported}"
    );
    assert!(
        reported.contains(&checked),
        "`by compile main.py` reports what `by check main.py` reports\n\
         check:\n{checked}\ncompile:\n{reported}"
    );
}

#[test]
fn compile_reports_each_diagnostic_once() {
    // a `.by` source is checked by the transpile that writes the tree, as `by build` checks
    // it, and the compile reports what that check found rather than checking a named one a
    // second time. a `.py` source is not transpiled, so its check is the compile's own
    let dir = Scratch::new("by_cli_compile_reports_once");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("main.by"), "x: int = \"in main\"\n").unwrap();
    std::fs::write(dir.join("lib.py"), "y: int = \"in lib\"\n").unwrap();

    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(args)
            .current_dir(&dir)
            .output()
            .expect("failed to spawn by")
    };
    let checked = String::from_utf8_lossy(&by(&["check", "main.by"]).stdout).into_owned();
    assert!(
        checked.contains("in main") && checked.contains("Found 1 diagnostic\n"),
        "the check reports the assignment:\n{checked}"
    );
    let built = String::from_utf8_lossy(&by(&["build"]).stderr).into_owned();
    assert!(
        built.contains(&checked),
        "`by build` reports what `by check main.by` reports\ncheck:\n{checked}\nbuild:\n{built}"
    );

    let compiled = by(&["compile", "main.by", "--emit-c-only"]);
    if refused_for_python_version(&compiled) {
        return;
    }
    let reported = output_text(&compiled.stderr);
    assert!(
        reported.contains(&checked) && reported.matches("--> main.by").count() == 1,
        "`by compile main.by` reports what `by check main.by` reports, once\n\
         check:\n{checked}\ncompile:\n{reported}"
    );

    let compiled = by(&["compile", "--emit-c-only"]);
    let reported = output_text(&compiled.stderr);
    assert!(
        reported.matches("--> main.by").count() == 1
            && reported.matches("--> lib.py").count() == 1
            && reported.matches("Found ").count() == 1
            && reported.contains("Found 2 diagnostics\n"),
        "`by compile` reports each source's diagnostic once, under one count\n{reported}"
    );
}

#[test]
fn build_transpile_and_compile_read_the_user_configuration_as_check_does() {
    let dir = Scratch::new("by_cli_build_reads_user_configuration");
    let project = dir.join("project");
    let config = dir.join("config");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(config.join("ty")).unwrap();
    std::fs::write(
        project.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
    )
    .unwrap();
    std::fs::write(project.join("main.by"), "x: int = \"a\"\n").unwrap();
    std::fs::write(
        config.join("ty").join("ty.toml"),
        "[rules]\ninvalid-assignment = \"ignore\"\n",
    )
    .unwrap();

    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env(user_config_directory_env_var(), &config)
            .args(args)
            .current_dir(&project)
            .output()
            .expect("failed to spawn by")
    };
    let checked = by(&["check"]);
    assert!(
        checked.status.success(),
        "the user's configuration ignores the rule\n{}",
        output_text(&checked.stdout)
    );

    let built = by(&["build"]);
    let reported = output_text(&built.stderr);
    assert!(
        built.status.success() && !reported.contains("invalid-assignment"),
        "`by build` reads the user's configuration as `by check` does\n{reported}"
    );

    let transpiled = by(&["transpile", "main.by"]);
    let reported = output_text(&transpiled.stderr);
    assert!(
        transpiled.status.success() && !reported.contains("invalid-assignment"),
        "`by transpile main.by` reads the user's configuration as `by check main.by` does\n{reported}"
    );

    let compiled = by(&["compile", "main.by", "--emit-c-only"]);
    if refused_for_python_version(&compiled) {
        return;
    }
    let reported = output_text(&compiled.stderr);
    assert!(
        compiled.status.success() && !reported.contains("invalid-assignment"),
        "`by compile` reads the user's configuration as `by check` does\n{reported}"
    );
}

/// a project of `files` under a new `name`d directory, and a user-level `configuration` beside
/// it: the project's directory, and a `by` that runs in it with that configuration
fn with_user_configuration(
    name: &str,
    files: &[(&str, &str)],
    configuration: &str,
) -> (Scratch, PathBuf, impl Fn(&[&str]) -> std::process::Output) {
    let dir = Scratch::new(name);
    let project = dir.join("project");
    let config = dir.join("config");
    for (path, source) in files {
        let path = project.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
    fs::create_dir_all(config.join("ty")).unwrap();
    fs::write(config.join("ty").join("ty.toml"), configuration).unwrap();
    let in_project = project.clone();
    let by = move |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env(user_config_directory_env_var(), &config)
            .args(args)
            .current_dir(&in_project)
            .output()
            .expect("failed to spawn by")
    };
    (dir, project, by)
}

#[test]
fn build_lowers_as_the_user_configuration_asks() {
    let (_dir, project, by) = with_user_configuration(
        "by_cli_build_lowers_as_user_configuration_asks",
        &[
            (
                "pyproject.toml",
                "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
            ),
            ("main.by", "ratio: 1.5 = 1.5\n"),
        ],
        "[lowering]\nfloat-literals = \"literal\"\n",
    );
    let built = by(&["build"]);
    assert!(built.status.success(), "{}", output_text(&built.stderr));
    let emitted = fs::read_to_string(project.join("build/main.py")).unwrap();
    assert!(
        emitted.contains("ratio: Literal[1.5]"),
        "the float literal is lowered as the user's configuration asks\n{emitted}"
    );
}

#[test]
fn run_takes_the_environment_the_user_configuration_names() {
    // an environment that is not there, which `by check` refuses, and so does the run rather
    // than run the program on another python than the one it was to be checked against
    let (_dir, _project, by) = with_user_configuration(
        "by_cli_run_takes_user_environment",
        &[
            (
                "pyproject.toml",
                "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
            ),
            ("main.by", "print(\"ran\")\n"),
        ],
        "[environment]\npython = \"not-a-python-environment\"\n",
    );
    let checked = by(&["check"]);
    assert!(
        output_text(&checked.stderr).contains("Invalid `environment.python` setting"),
        "the check refuses the environment\n{checked:?}"
    );
    let ran = by(&["run", "main"]);
    let reported = output_text(&ran.stderr);
    assert!(
        !ran.status.success() && reported.contains("`environment.python` is"),
        "`by run` takes the environment the user's configuration names\n{ran:?}"
    );
}

#[test]
fn run_takes_its_main_module_from_the_user_configuration() {
    let (_dir, _project, by) = with_user_configuration(
        "by_cli_run_takes_user_main",
        &[
            (
                "pyproject.toml",
                "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n",
            ),
            ("app.by", "print(\"ran app\")\n"),
        ],
        "[run]\nmain = \"app\"\n",
    );
    let ran = by(&["run"]);
    assert!(
        ran.status.success() && output_text(&ran.stdout).contains("ran app"),
        "`by run` runs the module the user's configuration names\n{ran:?}"
    );
}

#[test]
fn compile_reads_its_options_from_the_user_configuration() {
    // a compiled call asks whether the name still holds the function unless the module's
    // functions are never rebound, and then it asks nothing
    let (_dir, project, by) = with_user_configuration(
        "by_cli_compile_reads_user_options",
        &[
            (
                "pyproject.toml",
                "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
            ),
            (
                "calls.py",
                "def add(a: int, b: int) -> int:\n    return a + b\n\n\ndef twice(a: int) -> int:\n    return add(a, a)\n",
            ),
        ],
        "[compile]\nbind-functions-early = true\n",
    );
    let compiled = by(&["compile", "--emit-c-only", "calls.py"]);
    if refused_for_python_version(&compiled) {
        return;
    }
    assert!(
        compiled.status.success(),
        "{}",
        output_text(&compiled.stderr)
    );
    let emitted = fs::read_to_string(project.join("build/calls.c")).unwrap();
    assert!(
        !emitted.contains("By_ResolveFunction"),
        "the call asks nothing, as the user's configuration says"
    );
}

#[test]
fn build_and_transpile_refuse_a_misconfigured_project_as_check_does() {
    let dir = Scratch::new("by_cli_build_refuses_misconfigured_project");
    fs::create_dir_all(&*dir).unwrap();
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n\n\
         [tool.ty.environment]\npython = \"not-a-python-environment\"\n",
    )
    .unwrap();
    fs::write(dir.join("main.by"), "x: int = 1\n").unwrap();
    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(args)
            .current_dir(&dir)
            .output()
            .expect("failed to spawn by")
    };
    let refusal = "Invalid `environment.python` setting";
    let checked = by(&["check"]);
    assert!(
        !checked.status.success() && output_text(&checked.stderr).contains(refusal),
        "the check refuses the project\n{checked:?}"
    );
    for command in [&["build"][..], &["transpile", "main.by"]] {
        let refused = by(command);
        assert!(
            !refused.status.success() && output_text(&refused.stderr).contains(refusal),
            "`by {}` refuses the project as `by check` does\n{refused:?}",
            command.join(" ")
        );
    }
    assert!(!dir.join("build").exists(), "nothing is built");
}

#[test]
fn run_build_transpile_and_compile_hide_what_a_baseline_suppresses_as_check_does() {
    let dir = Scratch::new("by_cli_baseline_hides_suppressed_diagnostics");
    fs::create_dir_all(&*dir).unwrap();
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n\n\
         [tool.ty]\nbaseline = \"baseline.json\"\n",
    )
    .unwrap();
    fs::write(dir.join("main.by"), "x: int = \"s\"\nprint(\"ran\", x)\n").unwrap();
    fs::write(
        dir.join("calc.py"),
        "def twice(n: int) -> int:\n    return n * 2\n\n\ny: int = \"s\"\n",
    )
    .unwrap();
    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(args)
            .current_dir(&dir)
            .output()
            .expect("failed to spawn by")
    };
    let updated = by(&["check", "--update-baseline"]);
    assert!(
        updated.status.success(),
        "the baseline takes the diagnostics\n{updated:?}"
    );
    let reported = |output: &std::process::Output| {
        format!(
            "{}{}",
            output_text(&output.stdout),
            output_text(&output.stderr)
        )
    };
    let checked = by(&["check"]);
    assert!(
        checked.status.success() && !reported(&checked).contains("invalid-assignment"),
        "the check hides what the baseline suppresses\n{checked:?}"
    );
    for command in [&["run", "main"][..], &["build"], &["transpile", "main.by"]] {
        let output = by(command);
        assert!(
            output.status.success() && !reported(&output).contains("invalid-assignment"),
            "`by {}` hides what the baseline suppresses, as `by check` does\n{output:?}",
            command.join(" ")
        );
    }
    let compiled = by(&["compile", "--emit-c-only", "calc.py"]);
    if refused_for_python_version(&compiled) {
        return;
    }
    assert!(
        compiled.status.success() && !reported(&compiled).contains("invalid-assignment"),
        "`by compile` hides what the baseline suppresses, as `by check` does\n{compiled:?}"
    );
}

#[test]
fn build_reads_a_django_setting_as_check_does() {
    // a setting takes its type from the project's settings module, which `manage.py` names
    // and the checker `by check` registers for django finds. django is written outside the
    // project and reached through an extra search path, as an installed package is
    let dir = Scratch::new("by_cli_build_reads_django_settings");
    let project = dir.join("project");
    for (path, source) in [
        (
            "project/ty.toml",
            "[environment]\nextra-paths = [\"../libs\"]\n",
        ),
        (
            "project/manage.py",
            "import os\n\nos.environ.setdefault(\"DJANGO_SETTINGS_MODULE\", \"mysite.settings\")\n",
        ),
        ("project/mysite/__init__.py", ""),
        (
            "project/mysite/settings.py",
            "ROOT_URLCONF = \"mysite.urls\"\n",
        ),
        (
            "project/main.by",
            "from django.conf import settings\n\nx: int = settings.ROOT_URLCONF\n",
        ),
        ("libs/django/__init__.py", ""),
        (
            "libs/django/conf/__init__.py",
            "from typing import Any\n\n\nclass LazySettings:\n    \
             def __getattr__(self, name: str) -> Any: ...\n\n\nsettings = LazySettings()\n",
        ),
    ] {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }

    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env(EnvVars::TY_OUTPUT_FORMAT, "concise")
            .args(args)
            .current_dir(&project)
            .output()
            .expect("failed to spawn by")
    };
    let expected = "main.by:3:10: error[invalid-assignment] ";
    let checked = String::from_utf8_lossy(&by(&["check"]).stdout).into_owned();
    assert!(
        checked.contains(expected),
        "the check reads the setting as a `str`\n{checked}"
    );
    let built = String::from_utf8_lossy(&by(&["build"]).stderr).into_owned();
    assert!(
        built.contains(expected),
        "`by build` reads the setting as `by check` does\n{built}"
    );
}

/// each command discovers the project once and asks uv about its workspace once, however many
/// databases it builds of the project and options it reads from it
#[cfg(unix)]
#[test]
fn each_command_asks_uv_about_the_workspace_once() {
    use std::os::unix::fs::PermissionsExt;

    let dir = Scratch::new("by_cli_uv_workspace_asked_once");
    let project = dir.join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("pyproject.toml"),
        "[project]\nname = \"p\"\nversion = \"0\"\n\n[tool.ty]\n",
    )
    .unwrap();
    fs::write(project.join("main.by"), "print(1)\n").unwrap();
    // a uv that writes down what it was asked, and cannot answer: the project is then read
    // without a workspace, which every command here still runs
    let uv = dir.join("uv");
    let asked = dir.join("asked");
    fs::write(
        &uv,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 1\n",
            asked.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&uv, fs::Permissions::from_mode(0o755)).unwrap();

    for args in [
        &["check"][..],
        &["transpile", "main.by"],
        &["run", "main"],
        &["build"],
        &["compile", "--emit-c-only"],
    ] {
        let _ = fs::remove_file(&asked);
        let output = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env(EnvVars::TY_UV, "1")
            .env("UV", &uv)
            .args(args)
            .current_dir(&project)
            .output()
            .expect("failed to spawn by");
        let asked = fs::read_to_string(&asked).unwrap_or_default();
        assert_eq!(
            asked
                .lines()
                .filter(|line| line.starts_with("workspace metadata"))
                .count(),
            1,
            "`by {}` asked uv:\n{asked}\n{output:?}",
            args.join(" ")
        );
    }
}

/// what a test here runs reads no user-level configuration but the one the test gives it: run
/// again under a user-level configuration no `by` can read, a test of `by check` and `by build`
/// still passes
#[test]
fn a_user_configuration_where_the_tests_run_reaches_none_of_them() {
    let dir = Scratch::new("by_cli_host_user_configuration");
    fs::create_dir_all(dir.join("ty")).unwrap();
    fs::write(dir.join("ty").join("ty.toml"), "this is not toml\n").unwrap();
    let rerun = Command::new(std::env::current_exe().expect("the test binary"))
        .args(["--exact", "build_reads_a_django_setting_as_check_does"])
        .env(user_config_directory_env_var(), &*dir)
        .output()
        .expect("failed to spawn the tests again");
    let reported = output_text(&rerun.stdout);
    assert!(
        rerun.status.success() && reported.contains("1 passed"),
        "the test passes whatever user-level configuration it runs under\n{reported}\n{}",
        output_text(&rerun.stderr)
    );
}

#[cfg(feature = "test-uv")]
#[test]
fn build_takes_a_uv_workspace_for_its_project_as_check_does() {
    // with uv's discovery on, the project a member of a uv workspace sits in is the
    // workspace, so a sibling member is the project's as much as the member itself
    let dir = Scratch::new("by_cli_build_uv_workspace");
    for (path, source) in [
        (
            "pyproject.toml",
            "[tool.uv.workspace]\nmembers = [\"packages/*\"]\n",
        ),
        (
            "packages/member/pyproject.toml",
            "[project]\nname = \"member\"\nversion = \"0.1.0\"\nrequires-python = \">=3.13\"\n",
        ),
        ("packages/member/main.by", "x: int = 1\n"),
        (
            "packages/sibling/pyproject.toml",
            "[project]\nname = \"sibling\"\nversion = \"0.1.0\"\nrequires-python = \">=3.13\"\n",
        ),
        ("packages/sibling/other.by", "y: int = \"in the sibling\"\n"),
    ] {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }

    let by = |args: &[&str]| {
        // cleared first, which takes the directory `by_command` names away with the rest
        without_user_configuration(by_command().env_clear())
            .envs(ty_project::uv_test_env_vars())
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env(EnvVars::TY_OUTPUT_FORMAT, "concise")
            .env(EnvVars::TY_UV, "1")
            .env("UV", "uv")
            .env("UV_CACHE_DIR", dir.join("cache"))
            .env("UV_OFFLINE", "1")
            .env("UV_PYTHON_DOWNLOADS", "never")
            .args(args)
            .current_dir(dir.join("packages/member"))
            .output()
            .expect("failed to spawn by")
    };
    let expected = "error[invalid-assignment] Object of type `\"in the sibling\"`";
    let checked = String::from_utf8_lossy(&by(&["check"]).stdout).into_owned();
    assert!(
        checked.contains(expected),
        "the check reports the sibling\n{checked}"
    );
    let built = String::from_utf8_lossy(&by(&["build"]).stderr).into_owned();
    assert!(
        built.contains(expected),
        "`by build` takes the workspace for its project as `by check` does\n{built}"
    );
}

/// a uv workspace member laid out in `src` runs from the member as `by check` resolves it: through
/// the workspace's search paths before anything is synced, and as well once the workspace is
/// synced into an environment
#[cfg(feature = "test-uv")]
#[test]
fn run_finds_a_uv_workspace_member_in_src_layout() {
    let dir = Scratch::new("by_cli_run_uv_member_src_layout");
    for (path, source) in [
        (
            "pyproject.toml",
            "[tool.uv.workspace]\nmembers = [\"pkgs/*\"]\n",
        ),
        (
            "pkgs/m/pyproject.toml",
            "[project]\nname = \"m\"\nversion = \"0.1.0\"\nrequires-python = \">=3.13\"\n",
        ),
        ("pkgs/m/src/m/__init__.py", ""),
        (
            "pkgs/m/src/m/core.by",
            "def hello() -> int:\n    return 1\n",
        ),
        (
            "pkgs/m/src/m/app.by",
            "from m.core import hello\n\nprint(\"hi\", hello())\n",
        ),
    ] {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }

    let uv_environment = |command: &mut Command| {
        command
            .envs(ty_project::uv_test_env_vars())
            .envs(std::env::var_os(EnvVars::PYTHON).map(|python| (EnvVars::PYTHON, python)))
            .env("UV", "uv")
            .env("UV_CACHE_DIR", dir.join("cache"))
            .env("UV_OFFLINE", "1")
            .env("UV_PYTHON_DOWNLOADS", "never");
    };
    let by = |args: &[&str]| {
        // cleared first, which takes the directory `by_command` names away with the rest
        let mut command = by_command();
        without_user_configuration(command.env_clear());
        uv_environment(&mut command);
        command
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env(EnvVars::TY_UV, "1")
            .args(args)
            .current_dir(dir.join("pkgs/m"))
            .output()
            .expect("failed to spawn by")
    };

    let ran = by(&["run", "m.app"]);
    assert_eq!(
        output_text(&ran.stdout),
        "hi 1\n",
        "`by run` finds the member before the workspace is synced\n{ran:?}"
    );

    let mut sync = Command::new("uv");
    sync.env_clear();
    uv_environment(&mut sync);
    let synced = sync
        .args(["sync", "--all-packages"])
        .current_dir(&*dir)
        .output()
        .expect("failed to spawn uv");
    assert!(synced.status.success(), "uv sync failed\n{synced:?}");
    assert!(dir.join(".venv").is_dir());

    let ran = by(&["run", "m.app"]);
    assert_eq!(
        output_text(&ran.stdout),
        "hi 1\n",
        "`by run` finds the member in a synced workspace\n{ran:?}"
    );
    let built = by(&["build"]);
    assert!(
        built.status.success(),
        "`by build` builds a synced workspace\n{built:?}"
    );
}

/// a module two module roots provide is refused by `by run` and `by build`, which lay every root
/// out in one directory, where python imports the package of the name while `by check` checks the
/// module of the root it searches first: the program would run another module than the one checked.
/// the check they run reports it first, and with that rule off, the build refuses it itself
#[test]
fn run_and_build_refuse_a_module_two_module_roots_provide() {
    let dir = Scratch::new("by_cli_two_roots_one_module");
    for (path, source) in [
        (
            "pyproject.toml",
            "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n",
        ),
        ("src/x.by", "def fx() -> str:\n    return \"src\"\n"),
        ("x/__init__.by", "def fx() -> int:\n    return 1\n"),
        ("main.by", "from x import fx\n\nprint(fx().upper())\n"),
    ] {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(args)
            .current_dir(&*dir)
            .output()
            .expect("failed to spawn by")
    };
    let refused = |output: &std::process::Output| {
        let stderr = output_text(&output.stderr);
        !output.status.success()
            && stderr.contains(&format!(
                "`by check` resolves the module `x` to `{}`",
                dir.join("src").join("x.by").display()
            ))
            && stderr.contains(&format!(
                "python imports `x` from `{}`",
                dir.join("x").join("__init__.by").display()
            ))
    };

    let reported = |output: &std::process::Output| {
        !output.status.success()
            && output_text(&output.stderr)
                .contains("Module `x` resolves to another module once the project is built")
    };
    let nothing_ran = |output: &std::process::Output| {
        output.stdout.is_empty() && !output_text(&output.stderr).contains("AttributeError")
    };

    let ran = by(&["run", "main"]);
    assert!(reported(&ran), "`by run` reports the module\n{ran:?}");
    assert!(nothing_ran(&ran), "nothing ran\n{ran:?}");
    let built = by(&["build"]);
    assert!(reported(&built), "`by build` reports the module\n{built:?}");

    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n\
         [tool.basedpython.rules]\nshadowed-first-party-module = \"ignore\"\n",
    )
    .unwrap();
    let ran = by(&["run", "main"]);
    assert!(refused(&ran), "`by run` refuses the module\n{ran:?}");
    assert!(nothing_ran(&ran), "nothing ran\n{ran:?}");
    let built = by(&["build"]);
    assert!(refused(&built), "`by build` refuses the module\n{built:?}");
}

/// `by check` resolves a module the build leaves out of its tree all the same, one in a directory
/// the build never lays out or one the project excludes, and never resolves one below no module
/// root, which the build lays out relative to the project root. where python, importing from the
/// tree, would take another module of the name than `by check` resolves, the build refuses the
/// project, whether or not the rule is enabled, and `by check` reports it
#[test]
fn run_and_build_refuse_a_module_check_reads_and_the_build_leaves_out() {
    struct Layout {
        name: &'static str,
        environment: &'static str,
        files: &'static [(&'static str, &'static str)],
        /// the module `main` imports
        module: &'static str,
        main: &'static str,
    }
    let layouts = [
        Layout {
            name: "unbuilt",
            environment: "[tool.ty.environment]\nroot = [\"lib\", \".\"]\n",
            files: &[
                ("lib/build/__init__.py", "v = \"pkg\"\n"),
                ("build.py", "v = 1\n"),
            ],
            module: "build",
            main: "main.by",
        },
        Layout {
            name: "excluded",
            environment: "[tool.ty.environment]\nroot = [\".\", \"src\"]\n\
                          [tool.ty.src]\nexclude = [\"legacy.py\"]\n",
            files: &[
                ("legacy.py", "v = \"root\"\n"),
                ("src/legacy/__init__.py", "v = 1\n"),
            ],
            module: "legacy",
            main: "main.by",
        },
        Layout {
            name: "below_no_root",
            environment: "[tool.ty.environment]\nroot = [\"lib\"]\n",
            files: &[
                ("lib/util.py", "v = \"lib\"\n"),
                ("util/__init__.py", "v = 1\n"),
            ],
            module: "util",
            main: "lib/main.by",
        },
        // `by check` reads `util` as a namespace package of `lib`, while python imports the
        // module below no root, which the build lays out beside `lib`'s directory
        Layout {
            name: "module_below_no_root",
            environment: "[tool.ty.environment]\nroot = [\"lib\"]\n",
            files: &[
                ("lib/util/v.py", "upper = str.upper\n"),
                ("util.py", "v = 1\n"),
            ],
            module: "util",
            main: "lib/main.by",
        },
    ];
    for Layout {
        name,
        environment,
        files,
        module,
        main,
    } in layouts
    {
        let dir = Scratch::new(format_args!("by_cli_left_out_{name}"));
        let configuration = |rule: &str| {
            format!(
                "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n{environment}\
                 [tool.ty.rules]\nshadowed-first-party-module = \"{rule}\"\n"
            )
        };
        let main_source = if name == "module_below_no_root" {
            format!("from {module} import v\n\nprint(v.upper(\"a\"))\n")
        } else {
            format!("import {module}\n\nv: str = {module}.v\nprint(v.upper())\n")
        };
        for (path, contents) in files
            .iter()
            .map(|(path, contents)| (*path, (*contents).to_owned()))
            .chain([
                ("pyproject.toml", configuration("ignore")),
                (main, main_source),
            ])
        {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        let by = |args: &[&str]| {
            by_command()
                .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
                .args(args)
                .current_dir(&*dir)
                .output()
                .expect("failed to spawn by")
        };

        // `by check` reads the `str` the build leaves out
        let checked = by(&["check", "--output-format", "concise"]);
        assert!(
            checked.status.success(),
            "{name}: `by check` passes\n{checked:?}"
        );

        let refused = |output: &std::process::Output| {
            !output.status.success()
                && output_text(&output.stderr)
                    .contains(&format!("`by check` resolves the module `{module}` to"))
        };
        let ran = by(&["run", "main"]);
        assert!(
            refused(&ran),
            "{name}: `by run` refuses the module\n{ran:?}"
        );
        assert!(ran.stdout.is_empty(), "{name}: nothing ran\n{ran:?}");
        let built = by(&["build"]);
        assert!(
            refused(&built),
            "{name}: `by build` refuses the module\n{built:?}"
        );

        // the lint reports it too, a module below no root included
        fs::write(dir.join("pyproject.toml"), configuration("error")).unwrap();
        let checked = by(&["check", "--output-format", "concise"]);
        assert!(
            !checked.status.success()
                && output_text(&checked.stdout).contains(&format!(
                    "Module `{module}` resolves to another module once the project is built"
                )),
            "{name}: `by check` reports the module\n{checked:?}"
        );
    }
}

/// a module `by check` resolves where python, importing from the tree, finds nothing of its name
/// is refused by `by run` and `by build` even where no other directory provides the name: one of
/// an extra search path outside the project, which the build never lays out, and one an ignore
/// file hides, `.ignore` anywhere and `.gitignore` in a git repository, which it never transpiles.
/// `by check` reports each at its import, whether it checks the project or only the importing
/// file, which the build reads its sources from the whole project for all the same
#[test]
fn run_and_build_refuse_a_module_the_build_never_lays_out() {
    struct Layout {
        name: &'static str,
        environment: &'static str,
        files: &'static [(&'static str, &'static str)],
        /// the module the program imports, which python finds nothing of
        module: &'static str,
        main: &'static str,
    }
    let layouts = [
        Layout {
            name: "extra_path",
            environment: "[tool.ty.environment]\nextra-paths = [\"../shared\"]\n",
            files: &[("../shared/helpers.py", "v = \"shared\"\n")],
            module: "helpers",
            main: "src/main.by",
        },
        Layout {
            name: "ignored",
            environment: "",
            files: &[(".ignore", "src/gen.by\n"), ("src/gen.by", "v = \"gen\"\n")],
            module: "gen",
            main: "src/main.by",
        },
        Layout {
            name: "gitignored",
            environment: "",
            files: &[
                (".git/HEAD", "ref: refs/heads/main\n"),
                (".gitignore", "/src/gen.by\n"),
                ("src/gen.by", "v = \"gen\"\n"),
            ],
            module: "gen",
            main: "src/main.by",
        },
    ];
    for Layout {
        name,
        environment,
        files,
        module,
        main,
    } in layouts
    {
        let scratch = Scratch::new(format_args!("by_cli_never_laid_out_{name}"));
        let dir = scratch.join("project");
        for (path, contents) in files.iter().copied().chain([
            (
                "pyproject.toml",
                &*format!(
                    "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n\
                     {environment}[tool.ty.rules]\nshadowed-first-party-module = \"ignore\"\n"
                ),
            ),
            (
                main,
                &*format!("import {module}\n\nv: str = {module}.v\nprint(v.upper())\n"),
            ),
        ]) {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        let by = |args: &[&str]| {
            by_command()
                .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
                .args(args)
                .current_dir(&dir)
                .output()
                .expect("failed to spawn by")
        };
        let refused = |output: &std::process::Output| {
            let stderr = output_text(&output.stderr);
            !output.status.success()
                && stderr.contains(&format!("`by check` resolves the module `{module}` to"))
                && stderr.contains(&format!("python finds no `{module}` to import"))
        };

        for paths in [&[][..], &[main]] {
            let checked = by(&[
                &[
                    "check",
                    "--error",
                    "shadowed-first-party-module",
                    "--output-format",
                    "concise",
                ][..],
                paths,
            ]
            .concat());
            let stdout = output_text(&checked.stdout);
            assert!(
                !checked.status.success()
                    && stdout.contains(&format!(
                        "{}:1:1: error[shadowed-first-party-module] Module `{module}`",
                        main.replace('/', std::path::MAIN_SEPARATOR_STR)
                    )),
                "{name}: `by check {}` reports the module at its import\n{checked:?}",
                paths.join(" ")
            );
        }

        let ran = by(&["run", "main"]);
        assert!(
            refused(&ran),
            "{name}: `by run` refuses the module\n{ran:?}"
        );
        assert!(ran.stdout.is_empty(), "{name}: nothing ran\n{ran:?}");
        let built = by(&["build"]);
        assert!(
            refused(&built),
            "{name}: `by build` refuses the module\n{built:?}"
        );
    }
}

/// an ignore file hides a basedpython source from the build, and nothing else: a module a
/// `.gitignore` names, which a generator writes and the repository leaves out, is carried over and
/// imported, and a `.gitignore` outside a git repository hides nothing, as the walk the project's
/// files are found by reads it
#[test]
fn an_ignore_file_hides_only_a_basedpython_source_in_a_git_repository() {
    let scratch = Scratch::new("by_cli_ignore_file_hides_only_sources");
    let cache = tempdir().expect("tempdir");
    for (name, git) in [("repository", true), ("plain", false)] {
        let dir = scratch.join(name);
        write_project(
            &dir,
            &[
                (
                    "pyproject.toml",
                    "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n",
                ),
                (".gitignore", "/generated.py\n/notes.by\n"),
                ("generated.py", "V = 'generated'\n"),
                ("notes.by", "N: str = 'notes'\n"),
                (
                    "main.by",
                    "import generated\nimport notes\n\nprint(generated.V, notes.N)\n",
                ),
            ],
        );
        if git {
            write_project(&dir, &[(".git/HEAD", "ref: refs/heads/main\n")]);
        }
        let ran = run_in_place(&dir, cache.path(), &["main"]);
        let stderr = output_text(&ran.stderr);
        if git {
            assert!(
                !ran.status.success()
                    && stderr.contains("Module `notes` resolves to another module")
                    && !stderr.contains("Module `generated`"),
                "{name}: the hidden source alone is reported\n{ran:?}"
            );
        } else {
            assert_eq!(
                output_text(&ran.stdout),
                "generated notes\n",
                "{name}: nothing is hidden\n{ran:?}"
            );
        }
    }
}

/// `by run` and `by build` refuse a name `by check` reports whether or not the rule is enabled, but
/// not one each report of which a comment suppresses, which is the checker's verdict on it: a module
/// of an extra search path outside the project, imported in two modules, is refused while one of
/// the imports is reported, and taken once both are suppressed, python then failing to import it
#[test]
fn run_and_build_take_a_name_each_report_of_which_is_suppressed() {
    let scratch = Scratch::new("by_cli_suppressed_report");
    let dir = scratch.join("project");
    let write = |path: &str, contents: &str| {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    };
    write(
        "pyproject.toml",
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n\
         [tool.ty.environment]\nextra-paths = [\"../shared\"]\n\
         [tool.ty.rules]\nshadowed-first-party-module = \"ignore\"\n",
    );
    write("../shared/helpers.py", "v = 'shared'\n");
    write(
        "src/main.by",
        "import other\nimport helpers  # ty: ignore[shadowed-first-party-module]\n\n\
         print(helpers.v, other.v)\n",
    );
    write("src/other.by", "import helpers\n\nv = helpers.v\n");
    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(args)
            .current_dir(&dir)
            .output()
            .expect("failed to spawn by")
    };
    let refused = |output: &std::process::Output| {
        !output.status.success()
            && output_text(&output.stderr).contains("`by check` resolves the module `helpers` to")
    };

    let ran = by(&["run", "main"]);
    assert!(
        refused(&ran),
        "`by run` refuses the name one import reports\n{ran:?}"
    );
    let built = by(&["build"]);
    assert!(refused(&built), "`by build` refuses it\n{built:?}");

    write(
        "src/other.by",
        "import helpers  # ty: ignore[shadowed-first-party-module]\n\nv = helpers.v\n",
    );
    let checked = by(&["check", "--error", "shadowed-first-party-module"]);
    assert!(checked.status.success(), "`by check` passes\n{checked:?}");
    let ran = by(&["run", "main"]);
    assert!(
        !refused(&ran)
            && output_text(&ran.stderr).contains("ModuleNotFoundError: No module named 'helpers'"),
        "`by run` runs the program, which fails to import the name\n{ran:?}"
    );
    let built = by(&["build"]);
    assert!(built.status.success(), "`by build` builds\n{built:?}");
}

/// a file below no module root runs only as a script, with its own directory at the head of
/// `sys.path`: `by check` reports, and `by run` and `by build` refuse, a name the program it runs
/// imports that python takes from that directory, the script importing its own name and a module
/// it imports one of a file beside it, while a file beside a script that nothing imports is
/// nothing to either. a mirror `by build` refuses holds no launcher to start the program with
#[test]
fn check_run_and_build_take_a_script_with_its_own_directory_at_the_head() {
    struct Layout {
        name: &'static str,
        files: &'static [(&'static str, &'static str)],
        script: &'static str,
        /// the import of the script the name is reported at, and the file python takes it from,
        /// `None` for a script that runs
        refused: Option<(&'static str, &'static str)>,
    }
    let layouts = [
        Layout {
            name: "own_name",
            files: &[("scripts/app.by", "import app\n\napp.main()\n")],
            script: "scripts/app.by",
            refused: Some(("scripts/app.by:1:1", "scripts/app.by")),
        },
        Layout {
            name: "through_a_module",
            files: &[
                ("scripts/run.by", "import lib\n\nlib.go()\n"),
                ("scripts/app.py", "print('tool app')\n"),
                ("src/lib.by", "import app\n\n\ndef go():\n    app.main()\n"),
            ],
            script: "scripts/run.by",
            refused: Some(("scripts/run.by:1:1", "scripts/app.py")),
        },
        Layout {
            name: "beside",
            files: &[
                ("scripts/deploy.by", "print('deploying')\n"),
                ("scripts/app.py", "print('tool app')\n"),
            ],
            script: "scripts/deploy.by",
            refused: None,
        },
    ];
    for Layout {
        name,
        files,
        script,
        refused,
    } in layouts
    {
        let scratch = Scratch::new(format_args!("by_cli_script_head_{name}"));
        let dir = scratch.join("project");
        for (path, contents) in files.iter().copied().chain([
            (
                "pyproject.toml",
                "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n\
                 [tool.ty.environment]\nroot = [\"src\"]\n\
                 [tool.ty.rules]\nshadowed-first-party-module = \"ignore\"\n",
            ),
            (
                "src/app/__init__.by",
                "def main():\n    print('app main')\n",
            ),
        ]) {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        let by = |args: &[&str]| {
            by_command()
                .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
                .args(args)
                .current_dir(&dir)
                .output()
                .expect("failed to spawn by")
        };
        let checked = by(&[
            "check",
            "--error",
            "shadowed-first-party-module",
            "--output-format",
            "concise",
        ]);
        let ran = by(&["run", script]);
        let built = by(&["build", "--layout", "mirror"]);
        let launcher = dir.join("build").join("_by_launch.py");
        let Some((at, taken)) = refused else {
            assert!(
                checked.status.success(),
                "{name}: `by check` passes\n{checked:?}"
            );
            assert_eq!(
                output_text(&ran.stdout),
                "deploying\n",
                "{name}: `by run` runs the script\n{ran:?}"
            );
            assert!(
                built.status.success(),
                "{name}: `by build` builds\n{built:?}"
            );
            assert!(launcher.is_file(), "{name}: the tree holds its launcher");
            continue;
        };
        let stdout = output_text(&checked.stdout);
        assert!(
            !checked.status.success()
                && stdout.contains(&format!(
                    "{}: error[shadowed-first-party-module] Module `app`",
                    at.replace('/', std::path::MAIN_SEPARATOR_STR)
                )),
            "{name}: `by check` reports the name at the script's import\n{checked:?}"
        );
        let refuses = |output: &std::process::Output| {
            let stderr = output_text(&output.stderr);
            !output.status.success()
                && stderr.contains(&format!("`{}` runs", canonical(&dir.join(script))))
                && stderr.contains(&format!(
                    "python imports `app` from `{}`",
                    canonical(&dir.join(taken))
                ))
                && stderr.contains("the script's own directory")
                && !stderr.contains("the project root for a module run")
        };
        assert!(refuses(&ran), "{name}: `by run` refuses the name\n{ran:?}");
        assert!(ran.stdout.is_empty(), "{name}: nothing ran\n{ran:?}");
        assert!(
            refuses(&built),
            "{name}: `by build` refuses the name\n{built:?}"
        );
        assert!(
            !launcher.exists(),
            "{name}: the refused tree holds no launcher"
        );
    }
}

/// directories the build never lays out are no modules of the program, whatever `by check`
/// resolves in them: bytecode caches beside two module roots, a setuptools build of the project,
/// a virtual environment, built wheels and tests `build.exclude` keeps out of the build. where
/// python finds nothing of such a name, the project runs and builds
#[test]
fn run_and_build_take_directories_the_build_leaves_out() {
    let dir = Scratch::new("by_cli_directories_left_out");
    for (path, contents) in [
        (
            "pyproject.toml",
            "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n\
             [tool.basedpython.build]\nexclude = [\"tests\"]\n\
             [tool.ty.rules]\nshadowed-first-party-module = \"error\"\n",
        ),
        ("src/app/core.by", "X = 7\n"),
        ("src/main.by", "from app.core import X\n\nprint(X)\n"),
        ("__pycache__/conftest.cpython-313.pyc", ""),
        ("src/__pycache__/main.cpython-313.pyc", ""),
        ("src/app/__pycache__/core.cpython-313.pyc", ""),
        ("build/lib/app/__init__.py", ""),
        ("build/lib/app/core.py", "X = 1\n"),
        ("env/bin/activate_this.py", "x = 1\n"),
        ("env/pyvenv.cfg", "home = /\n"),
        ("dist/s-0-py3-none-any.whl", ""),
        ("tests/__init__.py", ""),
        ("tests/test_core.py", "def test():\n    pass\n"),
    ] {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(args)
            .current_dir(&*dir)
            .output()
            .expect("failed to spawn by")
    };

    let checked = by(&["check", "--output-format", "concise"]);
    assert!(checked.status.success(), "`by check` passes\n{checked:?}");
    let ran = by(&["run", "main"]);
    assert!(
        ran.status.success() && output_text(&ran.stdout).trim() == "7",
        "`by run` runs the program\n{ran:?}"
    );
    let built = by(&["build", "--out", "out"]);
    assert!(built.status.success(), "`by build` builds\n{built:?}");
}

/// the lint works out the tree the build would lay out, and the build looks at the one it laid
/// out, so each reports what the other does: a source `build.exclude` names is transpiled all the
/// same, and a directory package whose sources the project excludes is laid out with no initializer
/// at all, being laid out with nothing in it
#[test]
fn the_lint_and_the_build_agree_on_the_tree() {
    struct Layout {
        name: &'static str,
        configuration: &'static str,
        files: &'static [(&'static str, &'static str)],
        main: &'static str,
        /// the module both report, or `None` where the program runs, printing `1`
        reported: Option<&'static str>,
    }
    let layouts = [
        Layout {
            name: "excluded_source",
            configuration: "[tool.basedpython.build]\nexclude = [\"util/**\"]\n",
            files: &[("util/__init__.by", "v = 1\n"), ("lib/util.by", "v = 1\n")],
            main: "import util\n\nprint(util.v)\n",
            reported: Some("util"),
        },
        Layout {
            name: "emptied_package",
            configuration: "[tool.ty.src]\nexclude = [\"m/a.by\"]\n",
            files: &[("m/a.by", "a = 1\n"), ("lib/m.py", "v = 1\n")],
            main: "import m\n\nprint(m.v)\n",
            reported: None,
        },
    ];
    for Layout {
        name,
        configuration,
        files,
        main,
        reported,
    } in layouts
    {
        let dir = Scratch::new(format_args!("by_cli_lint_and_build_{name}"));
        for (path, contents) in files.iter().copied().chain([
            (
                "pyproject.toml",
                &*format!(
                    "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n\
                     [tool.ty.environment]\nroot = [\"lib\", \".\"]\n{configuration}\
                     [tool.ty.rules]\nshadowed-first-party-module = \"error\"\n"
                ),
            ),
            ("main.by", main),
        ]) {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        let by = |args: &[&str]| {
            by_command()
                .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
                .args(args)
                .current_dir(&*dir)
                .output()
                .expect("failed to spawn by")
        };

        let checked = by(&["check", "--output-format", "concise"]);
        let ran = by(&["run", "main"]);
        if let Some(module) = reported {
            assert!(
                !checked.status.success()
                    && output_text(&checked.stdout).contains(&format!(
                        "Module `{module}` resolves to another module once the project is built"
                    )),
                "{name}: `by check` reports the module\n{checked:?}"
            );
            assert!(
                !ran.status.success() && ran.stdout.is_empty(),
                "{name}: `by run` refuses the module\n{ran:?}"
            );
        } else {
            assert!(
                checked.status.success(),
                "{name}: `by check` passes\n{checked:?}"
            );
            assert!(
                ran.status.success() && output_text(&ran.stdout).trim() == "1",
                "{name}: `by run` runs the program\n{ran:?}"
            );
        }
    }
}

/// a virtual environment of python `$PYTHON` (`python3` where unset) at `root`, with `pth` written
/// into its packages as `_editable.pth`, as the directory of its packages, `None` where that python
/// cannot make one
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn environment_with_pth(root: &Path, pth: &str) -> Option<PathBuf> {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let made = Command::new(&python)
        .args(["-m", "venv", "--without-pip"])
        .arg(root)
        .status()
        .is_ok_and(|status| status.success());
    if !made {
        eprintln!("skipping: {python} cannot make a virtual environment");
        return None;
    }
    let purelib = Command::new(&python)
        .args([
            "-c",
            "import sys, sysconfig\n\
             print(sysconfig.get_path('purelib', 'venv', vars={'base': sys.argv[1], 'platbase': sys.argv[1]}))",
        ])
        .arg(root)
        .output()
        .expect("failed to spawn python");
    if !purelib.status.success() {
        eprintln!(
            "skipping: {python} cannot say where a virtual environment keeps its packages:\n{}",
            output_text(&purelib.stderr)
        );
        return None;
    }
    let site_packages = PathBuf::from(output_text(&purelib.stdout).trim());
    fs::write(site_packages.join("_editable.pth"), pth).unwrap();
    Some(site_packages)
}

/// an editable install of a directory of the project stays where its `.pth` puts it, behind the
/// installed packages, where `by check` reads it too: a module of it that one of the installed
/// packages shadows is the installed one, to `by check` and to the program
#[test]
fn run_takes_an_installed_module_ahead_of_an_editable_install_s() {
    let dir = Scratch::new("by_cli_installed_ahead_of_editable");
    for (path, contents) in [
        (
            "pyproject.toml",
            "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n",
        ),
        ("packages/core/src/shared.py", "NAME = \"editable\"\n"),
        ("main.by", "import shared\n\nprint(shared.NAME)\n"),
    ] {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    let editable = dir.join("packages").join("core").join("src");
    let Some(installed) =
        environment_with_pth(&dir.join(".venv"), &format!("{}\n", editable.display()))
    else {
        return;
    };
    fs::write(installed.join("shared.py"), "NAME = \"installed\"\n").unwrap();
    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env_remove("VIRTUAL_ENV")
            .env_remove("CONDA_PREFIX")
            .env_remove("PYTHONPATH")
            .args(args)
            .current_dir(&*dir)
            .output()
            .expect("failed to spawn by")
    };
    let checked = by(&["check", "--output-format", "concise"]);
    assert!(checked.status.success(), "`by check` passes\n{checked:?}");
    let ran = by(&["run", "main"]);
    assert!(ran.status.success(), "`by run` runs\n{ran:?}");
    assert_eq!(output_text(&ran.stdout), "installed\n", "{ran:?}");
}

/// an editable install of a directory of the project stays among the installed packages, where
/// `by check` searches it after the module roots: both take `utils` from `src`, and the package the
/// editable install brings is read by neither
#[test]
fn run_takes_a_module_of_a_root_beside_a_package_an_editable_install_brings() {
    let dir = Scratch::new("by_cli_editable_package_beside_a_module");
    let configuration = |rule: &str| {
        format!(
            "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n\
             [tool.ty.environment]\nroot = [\"src\"]\n\
             [tool.ty.rules]\nshadowed-first-party-module = \"{rule}\"\n"
        )
    };
    for (path, contents) in [
        ("pyproject.toml", configuration("error")),
        ("src/utils.py", "v = \"module\"\n".to_owned()),
        ("packages/core/src/utils/__init__.py", "v = 1\n".to_owned()),
        (
            "main.by",
            "import utils\n\nprint(utils.v.upper())\n".to_owned(),
        ),
    ] {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    let editable = dir.join("packages").join("core").join("src");
    if environment_with_pth(&dir.join(".venv"), &format!("{}\n", editable.display())).is_none() {
        return;
    }
    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env_remove("VIRTUAL_ENV")
            .env_remove("CONDA_PREFIX")
            .env_remove("PYTHONPATH")
            .args(args)
            .current_dir(&*dir)
            .output()
            .expect("failed to spawn by")
    };

    let checked = by(&["check", "--output-format", "concise"]);
    assert!(checked.status.success(), "`by check` passes\n{checked:?}");

    let ran = by(&["run", "main"]);
    assert!(ran.status.success(), "`by run` runs\n{ran:?}");
    assert_eq!(output_text(&ran.stdout), "MODULE\n", "{ran:?}");
}

/// `by check` searches `PYTHONPATH` before the module roots, and python searches it after the
/// tree the build lays them out in, so a regular package of `PYTHONPATH` beside a namespace
/// portion of the project is the one both import: python goes past the portion to the package
#[test]
fn run_takes_a_package_of_pythonpath_beside_a_portion_of_the_project() {
    let dir = Scratch::new("by_cli_pythonpath_package_beside_a_portion");
    for (path, contents) in [
        (
            "project/pyproject.toml",
            "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n\
             [tool.ty.environment]\nroot = [\".\"]\n\
             [tool.ty.rules]\nshadowed-first-party-module = \"error\"\n",
        ),
        ("external/launch/__init__.py", "L = \"external\"\n"),
        ("project/launch/robot_launch.py", "x = 1\n"),
        (
            "project/main.by",
            "import launch\n\nprint(launch.L.upper())\n",
        ),
    ] {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env("PYTHONPATH", dir.join("external"))
            .args(args)
            .current_dir(dir.join("project"))
            .output()
            .expect("failed to spawn by")
    };
    let checked = by(&["check", "--output-format", "concise"]);
    assert!(checked.status.success(), "`by check` passes\n{checked:?}");
    let ran = by(&["run", "main"]);
    assert!(
        ran.status.success() && output_text(&ran.stdout).trim() == "EXTERNAL",
        "`by run` runs the package of `PYTHONPATH`\n{ran:?}"
    );
}

/// the build lays out no symlink, and `by check` reads through one to the file it points at: a
/// package of the project root that links to the package of `src` is the package python imports
/// from `src`. a directory linking back up the tree is looked into by neither: `by check` reads a
/// namespace package of links of one name in two roots, which python, finding neither, never
/// imports, and which the build leaves out by its rule for a symlink, so the project runs
#[cfg(unix)]
#[test]
fn run_takes_a_package_a_symlink_of_another_root_points_at() {
    let dir = Scratch::new("by_cli_symlinked_package");
    for (path, contents) in [
        (
            "pyproject.toml",
            "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n\
             [tool.ty.environment]\nroot = [\".\", \"src\", \"lib\"]\n\
             [tool.ty.rules]\nshadowed-first-party-module = \"error\"\n",
        ),
        ("src/mypkg/__init__.py", "v = \"src\"\n"),
        ("src/x.py", "x = 1\n"),
        ("lib/y.py", "y = 1\n"),
        ("main.by", "import mypkg\n\nprint(mypkg.v.upper())\n"),
    ] {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    std::os::unix::fs::symlink(dir.join("src").join("mypkg"), dir.join("mypkg")).unwrap();
    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(args)
            .current_dir(&*dir)
            .output()
            .expect("failed to spawn by")
    };
    let checked = by(&["check", "--output-format", "concise"]);
    assert!(checked.status.success(), "`by check` passes\n{checked:?}");
    let ran = by(&["run", "main"]);
    assert!(
        ran.status.success() && output_text(&ran.stdout).trim() == "SRC",
        "`by run` runs the package\n{ran:?}"
    );

    std::os::unix::fs::symlink(".", dir.join("src").join("ns")).unwrap();
    std::os::unix::fs::symlink(".", dir.join("lib").join("ns")).unwrap();
    let ran = by(&["run", "main"]);
    assert!(
        ran.status.success() && output_text(&ran.stdout).trim() == "SRC",
        "`by run` runs the package beside the links\n{ran:?}"
    );
}

/// a file the build leaves out of the tree is no module python imports, so an excluded module
/// below no root, in a directory of the name of a package of `src`, takes nothing from it
#[test]
fn run_takes_a_package_beside_an_excluded_directory_below_no_root() {
    let dir = Scratch::new("by_cli_package_beside_an_excluded_directory");
    for (path, contents) in [
        (
            "pyproject.toml",
            "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n\
             [tool.ty.environment]\nroot = [\"src\"]\n\
             [tool.ty.src]\nexclude = [\"scripts/deploy.py\"]\n\
             [tool.ty.rules]\nshadowed-first-party-module = \"error\"\n",
        ),
        ("src/scripts/__init__.py", "v = \"package\"\n"),
        ("scripts/deploy.py", "d = 1\n"),
        (
            "src/main.by",
            "import scripts\n\nprint(scripts.v.upper())\n",
        ),
    ] {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(args)
            .current_dir(&*dir)
            .output()
            .expect("failed to spawn by")
    };
    let checked = by(&["check", "--output-format", "concise"]);
    assert!(checked.status.success(), "`by check` passes\n{checked:?}");
    let ran = by(&["run", "main"]);
    assert!(
        ran.status.success() && output_text(&ran.stdout).trim() == "PACKAGE",
        "`by run` runs the package\n{ran:?}"
    );
}

/// two package roots that each hold a directory package of one name lay both out in one
/// directory, which python imports as one package, with the empty initializer the build writes
/// it, holding the modules of both. `by check` takes the package of the root it searches first,
/// which is the same package without an initializer, so the two agree on every module of it
/// `by check` resolves: with the root holding the source module first, the program runs. with the
/// root holding only a stub first, `by check` takes the package of the stub, which declares a
/// module python finds nowhere, as a stub of one the program gets by other means does, and reports
/// the import of the other root's module as unresolved
#[test]
fn two_directory_packages_of_one_name_are_one_package_whatever_their_order() {
    for (first, second) in [("m1", "m2"), ("m2", "m1")] {
        let dir = Scratch::new(format_args!("by_cli_two_directory_packages_{first}"));
        for (path, contents) in [
            (
                "pyproject.toml".to_owned(),
                format!(
                    "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n\
                     [tool.ty.environment]\nroot = [\"{first}/src\", \"{second}/src\", \".\"]\n\
                     package-roots = [\"m1/src\", \"m2/src\"]\n\
                     [tool.ty.rules]\nshadowed-first-party-module = \"error\"\n"
                ),
            ),
            ("m1/src/common/a.by".to_owned(), "x = 1\n".to_owned()),
            ("m2/src/common/b.byi".to_owned(), "y: int\n".to_owned()),
            (
                "main.by".to_owned(),
                "import common.a\n\nprint(common.a.x)\n".to_owned(),
            ),
        ] {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        let by = |args: &[&str]| {
            by_command()
                .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
                .args(args)
                .current_dir(&*dir)
                .output()
                .expect("failed to spawn by")
        };

        let checked = by(&["check", "--output-format", "concise"]);
        let stdout = output_text(&checked.stdout);
        if first == "m1" {
            assert!(checked.status.success(), "`by check` passes\n{checked:?}");
            let ran = by(&["run", "main"]);
            assert!(
                ran.status.success() && output_text(&ran.stdout).trim() == "1",
                "`by run` runs the package\n{ran:?}"
            );
        } else {
            assert!(
                !checked.status.success()
                    && stdout.contains(
                        "error[import-not-found] Cannot resolve imported module `common.a`"
                    )
                    && !stdout.contains("shadowed-first-party-module"),
                "`by check` reads the package of the stub alone\n{checked:?}"
            );
        }
    }
}

/// a module of the workspace root is what a package of a uv workspace member's `src` of one name
/// stands behind for python as for `by check`, which both search the workspace root first: nothing
/// is reported, and `by run` runs the root's module
#[cfg(feature = "test-uv")]
#[test]
fn run_takes_the_workspace_root_s_module_ahead_of_a_member_s_package_of_its_name() {
    let dir = Scratch::new("by_cli_run_uv_member_shadowed");
    for (path, source) in [
        (
            "pyproject.toml",
            "[project]\nname = \"w\"\nversion = \"0.1.0\"\nrequires-python = \">=3.13\"\n\
             [tool.uv.workspace]\nmembers = [\"pkgs/*\"]\n[tool.ty]\n",
        ),
        ("m.by", "def fm() -> str:\n    return \"root\"\n"),
        (
            "pkgs/m/pyproject.toml",
            "[project]\nname = \"m\"\nversion = \"0.1.0\"\nrequires-python = \">=3.13\"\n",
        ),
        (
            "pkgs/m/src/m/__init__.by",
            "def fm() -> int:\n    return 1\n",
        ),
        ("main2.by", "from m import fm\n\nprint(fm().upper())\n"),
    ] {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
    let by = |args: &[&str]| {
        let mut command = by_command();
        without_user_configuration(command.env_clear());
        command
            .envs(ty_project::uv_test_env_vars())
            .envs(std::env::var_os(EnvVars::PYTHON).map(|python| (EnvVars::PYTHON, python)))
            .env("UV", "uv")
            .env("UV_CACHE_DIR", dir.join("cache"))
            .env("UV_OFFLINE", "1")
            .env("UV_PYTHON_DOWNLOADS", "never")
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env(EnvVars::TY_UV, "1")
            .args(args)
            .current_dir(&*dir)
            .output()
            .expect("failed to spawn by")
    };
    let checked = by(&["check", "--output-format", "concise"]);
    let stdout = output_text(&checked.stdout);
    assert!(
        !stdout.contains("shadowed-first-party-module"),
        "`by check` reports nothing of `m`\n{checked:?}"
    );
    let ran = by(&["run", "main2"]);
    assert_eq!(
        output_text(&ran.stdout).trim(),
        "ROOT",
        "`by run` runs the root's module\n{ran:?}"
    );
}

/// write a project of package members under `dir`, each answering with its own
/// dotted name
fn write_package_project(dir: &std::path::Path) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join("pkg/sub")).unwrap();
    std::fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
    )
    .unwrap();
    for (path, tag) in [
        ("pkg/__init__.py", 1),
        ("pkg/sub/__init__.py", 2),
        ("pkg/dup.py", 3),
        ("pkg/sub/dup.py", 4),
    ] {
        std::fs::write(
            dir.join(path),
            format!("def tag() -> int:\n    return {tag}\n"),
        )
        .unwrap();
    }
}

#[test]
fn compile_writes_each_package_member_at_its_own_place_in_the_output_tree() {
    // `by compile -o out` used to write every artefact flat, named after the
    // module's last component. two members of a package sharing a last component
    // then wrote the same file and the second silently won — and *no* package
    // member's artefact was importable under the name it had been compiled as,
    // because a flat `dup.so` can only ever be imported as `dup`
    let dir = Scratch::new("by_cli_package_tree");
    write_package_project(&dir);

    let out = dir.join("o");
    let result = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["compile", "-o"])
        .arg(&out)
        .arg("--emit-c-only")
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    if refused_for_python_version(&result) {
        return;
    }
    assert!(
        result.status.success(),
        "by exited with error:\n{}",
        output_text(&result.stderr)
    );

    // four sources, four artefacts — a package's own file is the `__init__` inside
    // its directory, which is the only name cpython's finder looks for
    for relative in [
        "pkg/__init__.c",
        "pkg/sub/__init__.c",
        "pkg/dup.c",
        "pkg/sub/dup.c",
    ] {
        assert!(out.join(relative).exists(), "{relative} was written");
    }
    // and nothing named after a last component alone
    assert!(
        !out.join("dup.c").exists() && !out.join("sub.c").exists() && !out.join("pkg.c").exists()
    );

    // the two `dup` members are distinct modules, not one file written twice
    let first = fs::read_to_string(out.join("pkg/dup.c")).unwrap();
    let second = fs::read_to_string(out.join("pkg/sub/dup.c")).unwrap();
    assert!(
        first.contains(&format!("by_{}_{}", mangle("pkg.dup"), mangle("tag"))),
        "{first}"
    );
    assert!(
        second.contains(&format!("by_{}_{}", mangle("pkg.sub.dup"), mangle("tag"))),
        "{second}"
    );
}

#[test]
fn compile_refuses_two_sources_that_would_write_the_same_artifact() {
    // laying the output out as the module tree settles the collision between two
    // package members, but not this one: neither directory here has a name python
    // could import, so neither file has a dotted name and both fall back to their
    // stem. one artefact would be written twice and only the second kept, which is
    // the silent loss the tree was meant to end — so it is refused before anything
    // is written rather than half-performed
    let dir = Scratch::new("by_cli_artifact_clash");
    std::fs::create_dir_all(dir.join("a-one")).unwrap();
    std::fs::create_dir_all(dir.join("b-two")).unwrap();
    std::fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("a-one/m.py"), "def tag() -> int:\n    return 1\n").unwrap();
    std::fs::write(dir.join("b-two/m.py"), "def tag() -> int:\n    return 2\n").unwrap();

    let out = dir.join("o");
    let result = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["compile", "-o"])
        .arg(&out)
        .arg("--emit-c-only")
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    if refused_for_python_version(&result) {
        return;
    }
    assert!(!result.status.success(), "the clash is refused");
    let stderr = output_text(&result.stderr);
    assert!(
        stderr.contains("would both be compiled as the module `m`"),
        "{stderr}"
    );
    // and it said so before writing either one
    assert!(!out.join("m.c").exists(), "{stderr}");
}

#[test]
fn compile_declines_a_package_body_whose_package_has_no_importable_name() {
    // an `__init__.py` is the body of the package its directory names, and `a-one`
    // is not a name python can import — so there is no package for the file to be
    // the body of. compiled under its stem it became a module called `__init__`,
    // which loads and answers `__name__ == "__init__"`: its relative imports have
    // no package to be relative to and its submodules are bound to nothing. a
    // sibling that *is* nameable from its own directory still compiles, because
    // its stem really is the only name it could be imported under
    let dir = Scratch::new("by_cli_unnameable_package");
    std::fs::create_dir_all(dir.join("a-one")).unwrap();
    std::fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("a-one/__init__.py"), "VALUE = 1\n").unwrap();
    std::fs::write(dir.join("a-one/inner.py"), "VALUE = 2\n").unwrap();

    let out = dir.join("o");
    let result = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["compile", "-o"])
        .arg(&out)
        .arg("--emit-c-only")
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    if refused_for_python_version(&result) {
        return;
    }
    let stderr = output_text(&result.stderr);
    // declining one source is not a failed build — the rest of the project is
    // compiled, and what was left out is said rather than silently produced
    assert!(result.status.success(), "{stderr}");
    assert!(stderr.contains("skipping"), "{stderr}");
    assert!(!out.join("__init__.c").exists(), "{stderr}");
    assert!(out.join("inner.c").exists(), "{stderr}");
}

#[test]
fn compile_transpiles_the_fallback_with_the_lowering_options_it_was_given() {
    // a declined function *runs* from the embedded source, so `by compile` has to
    // transpile it with the same options a `by transpile` would use. the library
    // has always taken them; until this reached the cli there was no way to say so,
    // and every compile silently used the defaults
    //
    // an `async def` has no native lowering, so this declines and the fallback
    // is what runs
    let source = "\
async def total(s: str, n: int) -> int:
    return len(s) + n
";
    let dir = Scratch::new("by_cli_soundness");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("sound.by");
    std::fs::write(&file, source).unwrap();

    let emitted = |spec: &str| -> Option<String> {
        let out = dir.join(spec);
        let status = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(["compile"])
            .arg(&file)
            .arg("-o")
            .arg(&out)
            .args(["--emit-c-only", "--soundness", spec])
            .current_dir(&dir)
            .output()
            .expect("failed to spawn by");
        if refused_for_python_version(&status) {
            return None;
        }
        assert!(
            status.status.success(),
            "by exited with error:\n{}",
            output_text(&status.stderr)
        );
        Some(std::fs::read_to_string(out.join("sound.c")).expect("the C is readable"))
    };

    let Some(all) = emitted("all") else {
        return;
    };
    assert!(
        all.contains("_soundness_check"),
        "`all` puts the entry checks in the fallback"
    );
    assert!(
        !emitted("none").is_some_and(|none| none.contains("_soundness_check")),
        "`none` leaves them out, so the flag is what made the difference"
    );
}

#[test]
fn compile_reads_whether_to_follow_the_recursion_limit_from_the_project() {
    // the option is only worth anything if the command a project actually runs reads
    // it: a module compiled with the count left out says so to the header it includes
    let emitted = |name: &str, table: &str| -> Option<String> {
        let dir = Scratch::new(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("pyproject.toml"),
            format!("[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n{table}"),
        )
        .unwrap();
        fs::write(
            dir.join("deep.py"),
            "def depth(n: int) -> int:\n    if n == 0:\n        return 0\n    return depth(n - 1) + 1\n",
        )
        .unwrap();
        let result = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(["compile", "--emit-c-only", "deep.py"])
            .current_dir(&dir)
            .output()
            .expect("failed to spawn by");
        if refused_for_python_version(&result) {
            return None;
        }
        assert!(
            result.status.success(),
            "by exited with error:\n{}",
            output_text(&result.stderr)
        );
        Some(fs::read_to_string(dir.join("build").join("deep.c")).expect("the C is readable"))
    };
    let Some(counted) = emitted("by_cli_recursion_default", "") else {
        return;
    };
    assert!(
        counted.contains("By_DepthEnter"),
        "the recursion is guarded"
    );
    assert!(!counted.contains("BY_RECURSION_STACK_ONLY"));
    let Some(stack_only) = emitted(
        "by_cli_recursion_stack_only",
        "\n[tool.ty.compile]\nfollow-recursion-limit = false\n",
    ) else {
        return;
    };
    assert!(stack_only.contains("#define BY_RECURSION_STACK_ONLY 1"));
    assert!(
        stack_only.contains("By_DepthEnter"),
        "the stack is still watched"
    );
}

#[test]
fn compile_reads_whether_to_bind_functions_early_from_the_project() {
    // a compiled call asks whether the name still holds the function unless the project
    // says the module's functions are never rebound, and then it asks nothing
    let emitted = |name: &str, table: &str| -> Option<String> {
        let dir = Scratch::new(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("pyproject.toml"),
            format!("[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n{table}"),
        )
        .unwrap();
        fs::write(
            dir.join("calls.py"),
            "def add(a: int, b: int) -> int:\n    return a + b\n\n\ndef twice(a: int) -> int:\n    return add(a, a)\n",
        )
        .unwrap();
        let result = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(["compile", "--emit-c-only", "calls.py"])
            .current_dir(&dir)
            .output()
            .expect("failed to spawn by");
        if refused_for_python_version(&result) {
            return None;
        }
        assert!(
            result.status.success(),
            "by exited with error:\n{}",
            output_text(&result.stderr)
        );
        Some(fs::read_to_string(dir.join("build").join("calls.c")).expect("the C is readable"))
    };
    let Some(asked) = emitted("by_cli_binding_default", "") else {
        return;
    };
    assert!(
        asked.contains(&format!("By_ResolveFunction(&by_fs_{}", mangle("add"))),
        "the call asks"
    );
    let Some(early) = emitted(
        "by_cli_binding_early",
        "\n[tool.ty.compile]\nbind-functions-early = true\n",
    ) else {
        return;
    };
    assert!(
        !early.contains("By_ResolveFunction"),
        "the call asks nothing"
    );
}

#[test]
fn run_executes_module() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "print('hello from by run')\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "hello from by run");
}

/// a typed dict literal's class says it is closed, which only 3.15's `typing.TypedDict` can say.
/// declared on `typing_extensions`'s instead, the program checked clean and then raised
/// `ModuleNotFoundError` wherever that was not installed, which `by run` has no way to install
#[test]
fn run_needs_no_typing_extensions_for_a_typed_dict_literal() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "x: {\"p\": int}\ndef main():\n    print(\"ok\")\n",
    )
    .unwrap();
    // a module of that name ahead of every installed package, which fails to import as an
    // uninstalled one does, whatever the interpreter has installed
    let missing = tempdir().expect("tempdir");
    fs::write(
        missing.path().join("typing_extensions.py"),
        "raise ModuleNotFoundError(\"No module named 'typing_extensions'\", name=__name__)\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env("PYTHONPATH", missing.path())
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "ok");
}

/// a program is checked against the packages of the python `--python` names to run it on, not
/// against the environment the project would have found, so a package only that python has
/// resolves rather than failing the check that comes before the run
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_checks_against_the_python_it_runs_on() {
    let dir = tempdir().expect("tempdir");
    let environment = dir.path().join("env");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let made = Command::new(&python)
        .args(["-m", "venv", "--without-pip"])
        .arg(&environment)
        .status()
        .is_ok_and(|status| status.success());
    if !made {
        eprintln!("skipping: {python} cannot make a virtual environment");
        return;
    }
    // where the environment keeps its packages, which is `lib/pythonX.Y/site-packages` on unix
    // and `Lib/site-packages` on windows
    let purelib = Command::new(&python)
        .args([
            "-c",
            "import sys, sysconfig\n\
             print(sysconfig.get_path('purelib', 'venv', vars={'base': sys.argv[1], 'platbase': sys.argv[1]}))",
        ])
        .arg(&environment)
        .output()
        .expect("failed to spawn python");
    if !purelib.status.success() {
        eprintln!(
            "skipping: {python} cannot say where a virtual environment keeps its packages:\n{}",
            output_text(&purelib.stderr)
        );
        return;
    }
    let site_packages = PathBuf::from(output_text(&purelib.stdout).trim());
    fs::create_dir_all(site_packages.join("fancypkg")).unwrap();
    fs::write(site_packages.join("fancypkg/__init__.py"), "VALUE = 42\n").unwrap();

    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("pyproject.toml"),
        "[project]\nname = \"project\"\nversion = \"0\"\n[tool.basedpython]\n",
    )
    .unwrap();
    fs::write(
        project.join("main.by"),
        "import fancypkg\n\nprint(fancypkg.VALUE)\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env_remove("VIRTUAL_ENV")
        .env_remove("CONDA_PREFIX")
        .env_remove("PYTHON")
        .arg("run")
        .arg("--python")
        .arg(&environment)
        .arg("main")
        .current_dir(&project)
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "42");
}

/// the environment a program is checked against is the one the interpreter `--python` names
/// says it runs in, not one guessed from where the file is: a launcher script that runs a
/// virtual environment's python is checked against that environment
#[cfg(unix)]
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_checks_against_the_environment_a_launcher_runs_in() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().expect("tempdir");
    let environment = dir.path().join("env");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let made = Command::new(&python)
        .args(["-m", "venv", "--without-pip"])
        .arg(&environment)
        .status()
        .is_ok_and(|status| status.success());
    if !made {
        eprintln!("skipping: {python} cannot make a virtual environment");
        return;
    }
    // where the environment keeps its packages, which is `lib/pythonX.Y/site-packages` on unix
    // and `Lib/site-packages` on windows
    let purelib = Command::new(&python)
        .args([
            "-c",
            "import sys, sysconfig\n\
             print(sysconfig.get_path('purelib', 'venv', vars={'base': sys.argv[1], 'platbase': sys.argv[1]}))",
        ])
        .arg(&environment)
        .output()
        .expect("failed to spawn python");
    if !purelib.status.success() {
        eprintln!(
            "skipping: {python} cannot say where a virtual environment keeps its packages:\n{}",
            output_text(&purelib.stderr)
        );
        return;
    }
    let site_packages = PathBuf::from(output_text(&purelib.stdout).trim());
    fs::create_dir_all(site_packages.join("fancypkg")).unwrap();
    fs::write(site_packages.join("fancypkg/__init__.py"), "VALUE = 42\n").unwrap();
    let launcher = dir.path().join("launcher").join("python3");
    fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    fs::write(
        &launcher,
        format!(
            "#!/bin/sh\nexec '{}' \"$@\"\n",
            environment.join("bin").join("python").display()
        ),
    )
    .unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();

    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("pyproject.toml"),
        "[project]\nname = \"project\"\nversion = \"0\"\n[tool.basedpython]\n",
    )
    .unwrap();
    fs::write(
        project.join("main.by"),
        "import fancypkg\n\nprint(fancypkg.VALUE)\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env_remove("VIRTUAL_ENV")
        .env_remove("CONDA_PREFIX")
        .env_remove("PYTHON")
        .arg("run")
        .arg("--python")
        .arg(&launcher)
        .arg("main")
        .current_dir(&project)
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "42");
}

/// a program a signal ends makes `by run` exit as a shell reports that, with 128 and the
/// signal's number
#[cfg(unix)]
#[test]
fn run_exits_with_the_signal_that_ended_the_program() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "import os\nimport signal\n\nos.kill(os.getpid(), signal.SIGKILL)\n",
    )
    .unwrap();
    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert_eq!(
        output.status.code(),
        Some(128 + 9),
        "{}",
        output_text(&output.stderr)
    );
}

/// a program that tidies up when it is asked to end, and ends with its own status
#[cfg(unix)]
const ENDS_WHEN_ASKED: &str = "\
import signal
import sys
import time


asked: list[int] = []


def ask(signum: int, frame: object) -> None:
    # printing here could interrupt the print of \"ready\", a write python refuses to reenter
    asked.append(signum)


_ = signal.signal(signal.SIGTERM, ask)
_ = signal.signal(signal.SIGINT, ask)
print(\"ready\", flush=True)
while len(asked) == 0:
    time.sleep(0.05)
print(f\"got {signal.Signals(asked[0]).name}\", flush=True)
sys.exit(7)
";

/// start `by run main` in `dir`, wait for the program to say it is ready, send `by` — and only
/// `by` — `signal`, and hand back how `by` ended and what the program printed
#[cfg(unix)]
fn run_and_signal(dir: &Path, signal: &str, command: &mut Command) -> (Option<i32>, String) {
    let mut by = command
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn by");
    let mut stdout = BufReader::new(by.stdout.take().expect("piped"));
    let mut printed = String::new();
    while !printed.contains("ready") {
        let read = stdout
            .read_line(&mut printed)
            .expect("the program's output");
        assert!(read > 0, "the program ended before it was ready: {printed}");
    }
    let sent = Command::new("kill")
        .args([format!("-{signal}"), by.id().to_string()])
        .status()
        .expect("kill runs");
    assert!(sent.success());
    // the program that was not told keeps running, and so does `by`, waiting on it
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = by.try_wait().expect("by can be waited on") {
            break status;
        }
        if Instant::now() > deadline {
            by.kill().expect("by can be killed");
            panic!("`by run` did not end after {signal}: {printed}");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut rest = String::new();
    let _ = std::io::Read::read_to_string(&mut stdout, &mut rest);
    printed.push_str(&rest);
    // what a test's assertion shows when the program ended some other way
    let mut errors = String::new();
    if let Some(mut stderr) = by.stderr.take() {
        let _ = std::io::Read::read_to_string(&mut stderr, &mut errors);
    }
    printed.push_str("\n--- stderr ---\n");
    printed.push_str(&errors);
    (status.code(), printed)
}

/// `SIGTERM` is how a run is stopped — `docker stop`, a supervisor, an editor's Stop — and it
/// reaches `by` alone: the program is told, gets to tidy up, and `by` exits as it does
#[cfg(unix)]
#[test]
fn run_passes_a_sigterm_on_to_the_program() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), ENDS_WHEN_ASKED).unwrap();
    let (code, printed) = run_and_signal(dir.path(), "TERM", &mut by_command());
    assert_eq!(code, Some(7), "{printed}");
    assert!(printed.contains("got SIGTERM"), "{printed}");
}

/// a `SIGINT` sent to `by` alone is passed on too when no terminal has sent it to the program,
/// which `by` outside any terminal's foreground process group is sure of
#[cfg(unix)]
#[test]
fn run_passes_a_sigint_on_to_the_program_outside_a_terminal() {
    use std::os::unix::process::CommandExt as _;

    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), ENDS_WHEN_ASKED).unwrap();
    let mut by = by_command();
    // a process group of its own is the foreground of no terminal, whatever runs the tests
    by.process_group(0);
    let (code, printed) = run_and_signal(dir.path(), "INT", &mut by);
    assert_eq!(code, Some(7), "{printed}");
    assert!(printed.contains("got SIGINT"), "{printed}");
}

/// a signal `by` was started ignoring, as `nohup` starts it ignoring `SIGHUP`, stays ignored by
/// the program, which is the whole of what `nohup` promises it
#[cfg(unix)]
#[test]
fn run_leaves_a_signal_it_was_started_ignoring_ignored() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "import signal\nprint(signal.getsignal(signal.SIGHUP) == signal.SIG_IGN)\n",
    )
    .unwrap();
    let output = without_user_configuration(&mut Command::new("sh"))
        .args(["-c", "trap '' HUP; exec \"$0\" run main"])
        .arg(by_executable())
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .envs(cache_home(test_cache_home()))
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(output_text(&output.stdout).contains("True"), "{output:?}");
}

/// the program of a `by run` under a terminal that hangs up: `command` is what the terminal starts,
/// and the answer is how many times the program was sent `SIGHUP`, which it counts for a second
/// before it writes the number down
///
/// the terminal is hung up by closing its other end, once the program says it is ready, and the
/// answer waits for the terminal's first process to end, since a `by` that does not end after a
/// hangup is the failure. the number appears whole, by a rename, because a first process that is a
/// shell ends at the hangup, before the program has written it
#[cfg(unix)]
fn sighups_after_a_hangup(command: &[&str]) -> String {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
import os
import signal
import time

received = 0


def hang_up(signum: int, frame: object) -> None:
    global received
    received += 1


_ = signal.signal(signal.SIGHUP, hang_up)
print(\"ready\", flush=True)
while received == 0:
    time.sleep(0.01)
time.sleep(1)
with open(\"received.tmp\", \"w\") as file:
    _ = file.write(str(received))
os.replace(\"received.tmp\", \"received.txt\")
",
    )
    .unwrap();
    // a line of its own, as the program's own output is: a diagnostic that quotes the source says
    // `ready` too. the modem control flag is what makes closing the other end a hangup
    let driver = "\
import os, pty, sys, termios, time

pid, terminal = pty.fork()
if pid == 0:
    os.execvp(sys.argv[1], sys.argv[1:])
written = b\"\"
while b\"ready\\r\\n\" not in written:
    written += os.read(terminal, 1024)
attributes = termios.tcgetattr(terminal)
attributes[2] &= ~termios.CLOCAL
termios.tcsetattr(terminal, termios.TCSANOW, attributes)
os.close(terminal)
deadline = time.monotonic() + 30
while not os.path.exists(\"received.txt\"):
    if time.monotonic() > deadline:
        sys.exit(\"the program did not finish after the hangup\")
    time.sleep(0.05)
while os.waitpid(pid, os.WNOHANG)[0] == 0:
    if time.monotonic() > deadline:
        sys.exit(\"the terminal's first process did not end after the hangup\")
    time.sleep(0.05)
";
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let output = without_user_configuration(&mut Command::new(python))
        .args(["-c", driver])
        .args(command)
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .envs(cache_home(test_cache_home()))
        .current_dir(dir.path())
        .output()
        .expect("the driver runs");
    assert!(output.status.success(), "{output:?}");
    fs::read_to_string(dir.path().join("received.txt")).expect("the program finished")
}

/// a hangup is sent to the first process of the terminal's session, and to nothing else, so when
/// that is `by` the program hears of it from `by`, and `by` ends with it
#[cfg(unix)]
#[test]
fn run_passes_on_the_sighup_of_a_hangup_when_it_is_the_terminals_first_process() {
    assert_eq!(
        sighups_after_a_hangup(&[by_executable(), "run", "main"]),
        "1"
    );
}

/// when the first process is a shell, its exit sends `SIGHUP` to the foreground process group, so
/// the program has had it, from the kernel, and hears of it once. by then the terminal has gone, and
/// `by` must not take that to mean it was never in the terminal's foreground
#[cfg(unix)]
#[test]
fn run_passes_on_no_second_sighup_when_its_terminals_shell_hangs_up() {
    assert_eq!(
        sighups_after_a_hangup(&["sh", "-c", "\"$0\" run main; exit", by_executable(),]),
        "1"
    );
}

/// the program runs out of a directory of transpiled copies that is deleted when
/// the run ends, so every path python derives from a module's origin named a
/// temporary file — leaving a tool started anywhere but the project root with
/// nothing but the cwd to walk up from
#[test]
fn run_names_the_by_source_for_file_and_argv() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("helper.by"),
        "def where() -> str:\n    return __file__\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import sys\nimport helper\n\nprint(__file__)\nprint(sys.argv[0])\nprint(helper.where())\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    let stdout = output_text(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "unexpected output:\n{stdout}");
    // the entry module, `sys.argv[0]`, and a module the entry imported
    assert!(lines[0].ends_with("main.by"), "__file__ was {}", lines[0]);
    assert!(lines[1].ends_with("main.by"), "argv[0] was {}", lines[1]);
    assert!(
        lines[2].ends_with("helper.by"),
        "an imported module's __file__ was {}",
        lines[2]
    );
}

/// A project whose entry module reports the directory it runs in and whether it
/// can see the project's own files from there, at `app/calc.py` (python only in
/// the staged tree) and `pyproject.toml` (carried over into it unchanged).
fn project_reporting_where_it_runs(dir: &Path) {
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let package = dir.join("app");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();
    fs::write(
        package.join("calc.by"),
        "def add(a: int, b: int) -> int:\n    return a + b\n",
    )
    .unwrap();
    fs::write(
        dir.join("main.by"),
        "import os\n\nprint(os.getcwd())\nprint(os.path.exists('app/calc.py'))\nprint(os.path.exists('pyproject.toml'))\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join("tools")).unwrap();
}

/// the directory the program runs in is the one `by` was invoked from, not the
/// project root and not the tree it staged: a relative path the program was
/// given, and anything it reads or writes beside the project, mean what they
/// meant when they were written
#[test]
fn run_runs_in_the_directory_it_was_started_in() {
    let dir = tempdir().expect("tempdir");
    project_reporting_where_it_runs(dir.path());
    let elsewhere = dir.path().join("tools");

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(&elsewhere)
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        dunce::canonicalize(lines[0]).ok(),
        dunce::canonicalize(&elsewhere).ok(),
        "ran in {} rather than where it was started:\n{stdout}",
        lines[0]
    );
    assert_eq!(
        &lines[1..],
        ["False", "False"],
        "the caller's directory holds neither, so neither is visible:\n{stdout}"
    );
}

/// `--notes` writes what `by run` says once the program has ended to a file of its own, one json
/// object a line, so that what the program wrote last is what stderr ends on. the program here
/// leaves no profile, ending as `os._exit` ends it
#[test]
fn run_writes_its_notes_to_the_file_it_is_given() {
    let dir = Scratch::new("run_writes_its_notes");
    fs::create_dir_all(&*dir).unwrap();
    fs::write(
        dir.join("main.by"),
        "import os\nimport sys\n\n_ = sys.stderr.write('the program is done\\n')\n\
         _ = sys.stderr.flush()\nos._exit(0)\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args([
            "run",
            "--notes",
            "notes.jsonl",
            "--profile",
            "out.pstat",
            "main",
        ])
        .current_dir(&*dir)
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    let notes = fs::read_to_string(dir.join("notes.jsonl")).unwrap_or_default();

    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.ends_with("the program is done\n"), "{stderr}");
    let lines: Vec<serde_json::Value> = notes
        .lines()
        .map(|line| serde_json::from_str(line).expect("a json object a line"))
        .collect();
    assert_eq!(lines.len(), 1, "{notes}");
    assert_eq!(lines[0]["level"], "warning", "{notes}");
    assert!(
        lines[0]["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("no profile was written")),
        "{notes}"
    );
}

/// a notes file left by an earlier run is gone once `by run` starts, so a run that stops before
/// the program, here on a project that does not check, is not read as having said it
#[test]
fn run_replaces_the_notes_an_earlier_run_left() {
    let dir = Scratch::new("run_replaces_earlier_notes");
    fs::create_dir_all(&*dir).unwrap();
    fs::write(dir.join("main.by"), "count: int = 'one'\n").unwrap();
    let notes = dir.join("out").join("notes.jsonl");
    fs::create_dir_all(notes.parent().unwrap()).unwrap();
    fs::write(
        &notes,
        "{\"level\":\"warning\",\"message\":\"no profile was written: stale\"}\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--notes", "out/notes.jsonl", "main"])
        .current_dir(&*dir)
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(stderr.contains("invalid-assignment"), "{stderr}");
    assert!(!notes.exists(), "{stderr}");
}

/// an argument with a path separator in it is a path, as no module name has one, and a path
/// that names no file fails as python fails, before the project is checked: the error in it is
/// never reached
#[test]
fn run_refuses_a_path_naming_no_file_before_checking() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "count: int = 'one'\n").unwrap();
    let cwd = dunce::canonicalize(dir.path()).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "tools/nothere.py"])
        .current_dir(&cwd)
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    // named as python names it, by the `repr` of the path made absolute, which on windows
    // spells each separator `\` and doubles it
    let named = cwd
        .join("tools")
        .join("nothere.py")
        .display()
        .to_string()
        .replace('\\', "\\\\");
    assert_eq!(
        stderr,
        format!("by: can't open file '{named}': [Errno 2] No such file or directory\n")
    );
}

/// a file it cannot read fails as python fails to open it, before the project is checked, rather
/// than when the build copies it
#[cfg(unix)]
#[test]
fn run_refuses_a_script_it_cannot_read_as_python_does() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempdir().expect("tempdir");
    let cwd = dunce::canonicalize(dir.path()).unwrap();
    fs::write(cwd.join("main.by"), "count: int = 'one'\n").unwrap();
    fs::create_dir_all(cwd.join("tools")).unwrap();
    let script = cwd.join("tools").join("locked.py");
    fs::write(&script, "print('ran')\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&script).is_ok() {
        // a user who reads every file, as root does, is never refused one
        return;
    }

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "tools/locked.py"])
        .current_dir(&cwd)
        .output()
        .expect("failed to spawn by");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();

    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert_eq!(
        stderr,
        format!(
            "by: can't open file '{}': [Errno 13] Permission denied\n",
            script.display()
        )
    );
}

/// a `.py` named without a path separator runs as a script when the file is there, so a file
/// there that cannot be read fails as python fails to open it, as one named by a path does
#[cfg(unix)]
#[test]
fn run_refuses_a_script_named_without_a_separator_it_cannot_read_as_python_does() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempdir().expect("tempdir");
    let cwd = dunce::canonicalize(dir.path()).unwrap();
    fs::write(cwd.join("main.by"), "count: int = 'one'\n").unwrap();
    let script = cwd.join("locked.py");
    fs::write(&script, "print('ran')\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&script).is_ok() {
        // a user who reads every file, as root does, is never refused one
        return;
    }

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "locked.py"])
        .current_dir(&cwd)
        .output()
        .expect("failed to spawn by");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();

    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert_eq!(
        stderr,
        format!(
            "by: can't open file '{}': [Errno 13] Permission denied\n",
            script.display()
        )
    );
}

/// `command` run in `dir`: its exit status, and what it wrote on stdout and stderr
fn ran(command: &mut Command, dir: &Path) -> (Option<i32>, String, String) {
    let output = command
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .current_dir(dir)
        .output()
        .expect("failed to spawn");
    (
        output.status.code(),
        output_text(&output.stdout),
        output_text(&output.stderr),
    )
}

/// a hand-written `.py` run by its path ends in an uncaught exception as it does run by python:
/// the same traceback, chained exceptions and all, with none of the runner's frames above it
#[test]
fn run_reports_a_scripts_uncaught_exception_as_python_does() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let dir = tempdir().expect("tempdir");
    let dir = dunce::canonicalize(dir.path()).unwrap();
    fs::write(dir.join("main.by"), "x = 1\n").unwrap();
    fs::create_dir_all(dir.join("tools")).unwrap();
    fs::write(
        dir.join("tools").join("exc.py"),
        "import sys\n\n\n\
         def recurse(n: int) -> int:\n    if n < 30:\n        return recurse(n + 1)\n    raise ValueError('deep')\n\n\n\
         def inner() -> None:\n    raise ValueError('inner')\n\n\n\
         def chained() -> None:\n    try:\n        inner()\n    except ValueError as error:\n        \
         raise RuntimeError('outer') from error\n\n\n\
         class Unprintable(Exception):\n    def __str__(self) -> str:\n        \
         raise RuntimeError('no str')\n\n\n\
         mode = sys.argv[1]\n\
         if mode == 'chain':\n    try:\n        chained()\n    except RuntimeError:\n        \
         raise TypeError('while handling')\n\
         elif mode == 'recurse':\n    recurse(0)\n\
         else:\n    raise Unprintable()\n",
    )
    .unwrap();

    for mode in ["chain", "recurse", "unprintable"] {
        let by = ran(
            by_command().args(["run", "--python", &python, "tools/exc.py", mode]),
            &dir,
        );
        let python = ran(Command::new(&python).args(["tools/exc.py", mode]), &dir);
        assert_eq!(by, python, "{mode}");
    }
}

/// a file run by its path gets what python gives a script: `sys.argv[0]` as typed, `__file__`
/// as typed and made absolute, a symbolic link named as the link, `__builtins__` as the module,
/// and the names python puts in a script's namespace, `__annotations__` on the pythons that
/// put it there
#[cfg(unix)]
#[test]
fn run_gives_a_script_what_python_gives_one() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let dir = tempdir().expect("tempdir");
    let dir = dunce::canonicalize(dir.path()).unwrap();
    fs::write(dir.join("main.by"), "x = 1\n").unwrap();
    fs::create_dir_all(dir.join("tools")).unwrap();
    fs::write(
        dir.join("tools").join("show.py"),
        "import sys\n\n\
         print(sys.argv[0])\n\
         print(__file__)\n\
         print(type(globals()['__builtins__']).__name__)\n\
         print(sorted(name for name in globals() if name.startswith('__')))\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("tools/show.py", dir.join("linked.py")).unwrap();

    for typed in ["tools/show.py", "./tools/../tools/show.py", "linked.py"] {
        let by = ran(by_command().args(["run", "--python", &python, typed]), &dir);
        let python = ran(Command::new(&python).arg(typed), &dir);
        assert_eq!((by.0, &by.1), (python.0, &python.1), "{typed}\n{}", by.2);
    }
}

/// `by run ARGS` in `dir`, which runs the program in place, with its run cache in `cache`, which
/// is outside the project
fn in_place(dir: &Path, cache: &Path) -> Command {
    let mut command = by_command();
    command
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .envs(cache_home(cache))
        .arg("run")
        .current_dir(dir);
    command
}

fn run_in_place(dir: &Path, cache: &Path, args: &[&str]) -> std::process::Output {
    in_place(dir, cache)
        .args(args)
        .output()
        .expect("failed to spawn by")
}

/// a project's path as python reports it: canonical, as `by` reads the project
fn canonical(path: &Path) -> String {
    dunce::canonicalize(path).unwrap().display().to_string()
}

/// every file below `dir`, relative to it
fn files_below(dir: &Path) -> std::collections::BTreeSet<PathBuf> {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.path().strip_prefix(dir).unwrap().to_path_buf())
        .collect()
}

/// every file below `dir`, relative to it, but the bytecode python writes beside a `.py` it imports
fn sources_below(dir: &Path) -> std::collections::BTreeSet<PathBuf> {
    files_below(dir)
        .into_iter()
        .filter(|path| {
            !path
                .components()
                .any(|part| part.as_os_str() == "__pycache__")
        })
        .collect()
}

/// a django-shaped project: an app package with a model written in basedpython, and a
/// `manage.py` that imports it and writes a migration into the app's `migrations` package, through
/// the package's `__path__`, as `makemigrations` does
fn project_writing_a_migration(dir: &Path) {
    fs::create_dir_all(dir.join("app/migrations")).unwrap();
    fs::write(dir.join("app/__init__.py"), "").unwrap();
    fs::write(dir.join("app/migrations/__init__.py"), "").unwrap();
    fs::write(
        dir.join("app/models.by"),
        "class Widget:\n    name: str = \"widget\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("manage.py"),
        "import os\n\
         import app.models\n\
         import app.migrations\n\
         \n\
         target = os.path.join(app.migrations.__path__[0], '0001_initial.py')\n\
         with open(target, 'w') as handle:\n    handle.write('# ' + app.models.Widget.name + '\\n')\n\
         print('Migrations for app:', target)\n",
    )
    .unwrap();
}

/// the program runs against the project's own directories: a package's `__path__` is the
/// project's, so a migration written through it lands in the project, at the path the program
/// names, and nothing is carried back afterwards
#[test]
fn run_in_place_writes_into_the_project_through_a_package() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    project_writing_a_migration(dir.path());

    let output = run_in_place(dir.path(), cache.path(), &["manage.py"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    let migration = dir.path().join("app/migrations/0001_initial.py");
    assert_eq!(
        stdout.trim(),
        format!(
            "Migrations for app: {}{}0001_initial.py",
            canonical(&dir.path().join("app/migrations")),
            std::path::MAIN_SEPARATOR
        ),
        "the program named somewhere else than the project:\n{stderr}"
    );
    assert_eq!(output_text(&fs::read(&migration).unwrap()), "# widget\n");
    assert!(
        !stderr.contains("wrote back"),
        "a run in place has nothing to write back:\n{stderr}"
    );
}

/// a program that makes a new package where it runs, as `manage.py startapp` does, makes it in
/// the project directory it was started in
#[test]
fn run_in_place_makes_new_files_where_it_runs() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"site\"\nversion = \"0\"\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("site")).unwrap();
    fs::write(
        dir.path().join("startapp.by"),
        "import os\nimport sys\n\nname = sys.argv[1]\nos.makedirs(os.path.join(name, 'migrations'))\n\
         for file in ['__init__.py', 'models.py', 'migrations/__init__.py']:\n    \
         with open(os.path.join(name, file), 'w') as handle:\n        handle.write('')\n",
    )
    .unwrap();

    let output = run_in_place(
        &dir.path().join("site"),
        cache.path(),
        &["../startapp.by", "blog"],
    );
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        files_below(&dir.path().join("site")),
        [
            "blog/__init__.py",
            "blog/models.py",
            "blog/migrations/__init__.py"
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect(),
        "{stderr}"
    );
    assert!(!stderr.contains("wrote back"), "{stderr}");
}

/// a directory the checker reads as a package without an `__init__` (one below a package root,
/// `src` by default, holding a basedpython module) is imported as a regular package, as a build
/// makes it with an empty `__init__.py`, rather than as the namespace package python would make of
/// it: its `__path__` is a list, and its `__file__` names that initializer in the project
/// directory, which django reads both of
#[test]
fn run_in_place_imports_a_directory_package_as_a_regular_package() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"site\"\nversion = \"0\"\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("src/app")).unwrap();
    fs::write(dir.path().join("src/app/models.by"), "NAME = 'widget'\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import app\nimport app.models\n\n\
         print(type(app.__path__).__name__, list(app.__path__))\n\
         print(app.__file__)\n\
         print(app.models.__file__)\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    let app = canonical(&dir.path().join("src/app"));
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [
            format!("list ['{}']", in_repr(&app)),
            format!("{app}{}__init__.py", std::path::MAIN_SEPARATOR),
            format!("{app}{}models.by", std::path::MAIN_SEPARATOR),
        ],
        "{stderr}"
    );
}

/// the program's frames name the `.by` files and lines it was written at, with python's carets
/// under the part of the line that failed
#[test]
fn run_in_place_traceback_names_by_lines() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("helper.by"),
        "def fail(x: int | None) -> int:\n    raise ValueError(f\"failed {x ?? 0}\")\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("boom.by"),
        "import helper\n\n\ndef outer() -> int:\n    return helper.fail(None) + 1\n\n\n_ = outer()\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["boom.by"]);
    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let boom = dir.path().join("boom.by");
    let helper = canonical(&dir.path().join("helper.by"));
    let traceback = &stderr[stderr.find("Traceback").expect("a traceback")..];
    let boom = canonical(&boom);
    // the carets are python's own, which differ between its versions, so only where they are is
    // asserted: under a call whose text is the author's, where python marks part of the line
    let carets = |line: &str| {
        line.trim_start().chars().all(|c| matches!(c, '~' | '^')) && line.contains('^')
    };
    let lines: Vec<&str> = traceback.lines().collect();
    assert_eq!(
        lines
            .iter()
            .copied()
            .filter(|line| !carets(line))
            .collect::<Vec<_>>(),
        [
            "Traceback (most recent call last):".to_owned(),
            format!("  File \"{boom}\", line 8, in <module>"),
            "    _ = outer()".to_owned(),
            format!("  File \"{boom}\", line 5, in outer"),
            "    return helper.fail(None) + 1".to_owned(),
            format!("  File \"{helper}\", line 2, in fail"),
            "    raise ValueError(f\"failed {x ?? 0}\")".to_owned(),
            "ValueError: failed 0".to_owned(),
        ],
        "{stderr}"
    );
    let call = "    return helper.fail(None) + 1";
    let at = lines.iter().position(|line| *line == call).unwrap();
    assert!(carets(lines[at + 1]), "no carets under {call:?}:\n{stderr}");
}

/// run in place too, a traceback through a hand-written `.py` keeps that file's frames
#[test]
fn run_in_place_traceback_keeps_the_frames_of_a_py_entry() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    project_with_a_py_entry_into_a_failing_by(dir.path());

    let output = run_in_place(dir.path(), cache.path(), &["main.py"]);
    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_frames_of_a_py_entry(dir.path(), &stderr);
}

/// a `main.py` calling into a `.by` module that raises
fn project_with_a_py_entry_into_a_failing_by(dir: &Path) {
    fs::create_dir_all(dir.join("app")).unwrap();
    fs::write(
        dir.join("app/boom.by"),
        "def fail() -> None:\n    raise ValueError(\"x\")\n",
    )
    .unwrap();
    fs::write(
        dir.join("main.py"),
        "import app.boom\n\n\ndef run():\n    app.boom.fail()\n\n\nrun()\n",
    )
    .unwrap();
}

fn assert_frames_of_a_py_entry(dir: &Path, stderr: &str) {
    let traceback = &stderr[stderr.find("Traceback").expect("a traceback")..];
    let frames: Vec<&str> = traceback
        .lines()
        .filter(|line| line.trim_start().starts_with("File "))
        .collect();
    let main = canonical(&dir.join("main.py"));
    let boom = canonical(&dir.join("app/boom.by"));
    assert_eq!(
        frames,
        [
            format!("  File \"{main}\", line 8, in <module>"),
            format!("  File \"{main}\", line 5, in run"),
            format!("  File \"{boom}\", line 2, in fail"),
        ],
        "{stderr}"
    );
}

/// a traceback through a hand-written `.py` keeps that file's frames above the first `.by` one,
/// as python prints them
#[test]
fn run_traceback_keeps_the_frames_of_a_py_entry() {
    let dir = tempdir().expect("tempdir");
    project_with_a_py_entry_into_a_failing_by(dir.path());

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main.py"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_frames_of_a_py_entry(dir.path(), &stderr);
}

/// a src-layout project: a script at the root runs with its own directory at the head of
/// `sys.path`, and imports `src/pkg` as `pkg`, as the checker reads it; a module of the package
/// run by its name has the project root there, as `python -m` run there has, and `src` behind it.
/// every path is the project's
#[test]
fn run_in_place_runs_a_src_layout_project_from_its_directories() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"srcprobe\"\nversion = \"0\"\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("src/pkg")).unwrap();
    fs::write(dir.path().join("src/pkg/__init__.py"), "").unwrap();
    fs::write(
        dir.path().join("src/pkg/core.by"),
        "def double(x: int) -> int:\n    return x * 2\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("src/pkg/main.by"),
        "import sys\n\nprint(sys.path[0])\nprint(__file__)\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("script.by"),
        "import sys\n\nimport pkg.core\n\n\
         print(sys.path[0])\nprint(list(pkg.__path__))\nprint(pkg.core.__file__)\nprint(pkg.core.double(2))\n",
    )
    .unwrap();
    let root = canonical(dir.path());
    let package = canonical(&dir.path().join("src/pkg"));
    let separator = std::path::MAIN_SEPARATOR;

    let output = run_in_place(dir.path(), cache.path(), &["script.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [
            root.clone(),
            format!("['{}']", in_repr(&package)),
            format!("{package}{separator}core.by"),
            "4".to_owned(),
        ],
        "{stderr}"
    );

    let output = run_in_place(dir.path(), cache.path(), &["pkg.main"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [root, format!("{package}{separator}main.by")],
        "{stderr}"
    );
}

/// a file the program writes through the package, as `importlib.resources` finds it, is the file
/// a module reads beside its `__file__`, and the other way about: one directory, the project's
#[test]
fn run_in_place_finds_the_same_files_beside_file_and_through_the_package() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("app")).unwrap();
    fs::write(dir.path().join("app/__init__.py"), "").unwrap();
    fs::write(
        dir.path().join("app/mixed.by"),
        "import importlib.resources\nfrom pathlib import Path\n\n\n\
         def roundtrip():\n    \
         package = Path(str(importlib.resources.files(\"app\")))\n    \
         (package / \"one.txt\").write_text(\"written through the package\")\n    \
         print((Path(__file__).parent / \"one.txt\").read_text())\n    \
         (Path(__file__).parent / \"two.txt\").write_text(\"written beside __file__\")\n    \
         print((package / \"two.txt\").read_text())\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import app.mixed\n\napp.mixed.roundtrip()\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        stdout, "written through the package\nwritten beside __file__\n",
        "{stderr}"
    );
    assert!(dir.path().join("app/one.txt").is_file());
    assert!(dir.path().join("app/two.txt").is_file());
}

/// a `.by` and a `.py` of one name are one module, which a run in place refuses as a staged run
/// does, rather than importing one and having checked the other
#[test]
fn run_in_place_refuses_a_by_and_a_py_of_one_module() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("app")).unwrap();
    fs::write(dir.path().join("app/__init__.py"), "").unwrap();
    fs::write(dir.path().join("app/dup.by"), "X = 1\n").unwrap();
    fs::write(dir.path().join("app/dup.py"), "X = 2\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import app.dup\n\nprint(app.dup.X)\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(!output.status.success(), "the program ran:\n{stdout}");
    assert!(stdout.is_empty(), "the program ran:\n{stdout}");
    assert!(
        stderr.contains("python imports `app.dup` from one of")
            && stderr.contains("which the build lays out at one path"),
        "{stderr}"
    );
}

/// the files of a project, each a path and what it holds
type ProjectFiles<'a> = &'a [(&'a str, &'a str)];

/// a project of `files` in `dir`
fn write_project(dir: &Path, files: ProjectFiles<'_>) {
    for (path, source) in files {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
}

/// what `by build` in `dir` says, writing its tree into `out`
fn build_out_into(dir: &Path, out: &Path) -> std::process::Output {
    by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--out"])
        .arg(out)
        .current_dir(dir)
        .output()
        .expect("failed to spawn by")
}

/// a module the program imports that the build leaves out is one the built program cannot import:
/// `by check` reports the import as `shadowed-first-party-module`, and with that rule off,
/// `by run` and `by build` refuse it, as they refuse a name python takes from elsewhere. each
/// `pyproject.toml` says how the module is left out: excluded from the project's sources or from
/// the build
#[test]
fn run_and_build_refuse_an_import_of_a_module_the_build_does_not_lay_out() {
    let project = "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n";
    let layouts: [(&str, &str, ProjectFiles<'_>); 2] = [
        (
            "hidden",
            "[tool.ty.src]\nexclude = [\"hidden.by\"]\n",
            &[
                ("hidden.by", "X: int = 1\n"),
                ("main.by", "import hidden\n\nprint(hidden.X)\n"),
            ],
        ),
        (
            "helper",
            "[tool.basedpython.build]\nexclude = [\"helper.py\"]\n",
            &[
                ("helper.py", "X = 1\n"),
                ("main.by", "import helper\n\nprint(helper.X)\n"),
            ],
        ),
    ];
    for (module, configuration, files) in layouts {
        let dir = tempdir().expect("tempdir");
        let cache = tempdir().expect("tempdir");
        let out = tempdir().expect("tempdir");
        write_project(dir.path(), files);
        fs::write(
            dir.path().join("pyproject.toml"),
            format!("{project}{configuration}"),
        )
        .unwrap();
        let ran = run_in_place(dir.path(), cache.path(), &["main"]);
        let stderr = output_text(&ran.stderr);
        assert!(
            !ran.status.success() && ran.stdout.is_empty(),
            "{module}: ran\n{stderr}"
        );
        assert!(
            stderr.contains(&format!(
                "Module `{module}` resolves to another module once the project is built"
            )),
            "{module}: the check reports the import\n{stderr}"
        );

        fs::write(
            dir.path().join("pyproject.toml"),
            format!(
                "{project}{configuration}\n[tool.ty.rules]\nshadowed-first-party-module = \"ignore\"\n"
            ),
        )
        .unwrap();
        let refused = |output: &std::process::Output| {
            let stderr = output_text(&output.stderr);
            !output.status.success()
                && stderr.contains(&format!("`by check` resolves the module `{module}` to"))
                && stderr.contains(&format!("python finds no `{module}` to import"))
        };
        let ran = run_in_place(dir.path(), cache.path(), &["main"]);
        assert!(
            refused(&ran) && ran.stdout.is_empty(),
            "{module}: run\n{ran:?}"
        );
        let built = build_out_into(dir.path(), out.path());
        assert!(refused(&built), "{module}: build\n{built:?}");
    }
}

/// `by check` reports what `by run` and `by build` refuse of an import: a relative import python
/// cannot resolve once it runs the module as the name the program imports it as, which `by check`
/// reads as another, and an import of a module the build leaves out whose first import is in code
/// `by check` takes for unreachable. with the rule off, `by run` and `by build` refuse each,
/// before python fails to import it
#[test]
fn check_reports_what_run_and_build_refuse_of_an_import() {
    let project = "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n";
    let layouts: [(&str, &str, ProjectFiles<'_>, &str, &str); 2] = [
        (
            "mod",
            "[tool.ty.environment]\nroot = [\".\", \"lib\"]\n",
            &[
                ("lib/other.py", "v = 1\n"),
                ("lib/mod.py", "from . import other\n"),
                ("main.by", "import mod\n\nprint(mod.other.v)\n"),
            ],
            "Module `mod` fails to import once the project is built",
            "there `from . import other` fails, as the module is in no package",
        ),
        (
            "helper",
            "[tool.basedpython.build]\nexclude = [\"helper.py\"]\n",
            &[
                ("helper.py", "X = 1\n"),
                (
                    "main.by",
                    "import sys\n\nif sys.version_info < (3, 9):\n    import helper\nimport helper\n\n\
                     print(helper.X)\n",
                ),
            ],
            "Module `helper` resolves to another module once the project is built",
            "python finds no `helper` to import",
        ),
    ];
    for (module, configuration, files, reported, refused) in layouts {
        let dir = tempdir().expect("tempdir");
        let cache = tempdir().expect("tempdir");
        let out = tempdir().expect("tempdir");
        write_project(dir.path(), files);
        fs::write(
            dir.path().join("pyproject.toml"),
            format!("{project}{configuration}"),
        )
        .unwrap();
        let ran = run_in_place(dir.path(), cache.path(), &["main"]);
        let stderr = output_text(&ran.stderr);
        assert!(
            !ran.status.success() && ran.stdout.is_empty() && stderr.contains(reported),
            "{module}: the check reports the import\n{stderr}"
        );

        fs::write(
            dir.path().join("pyproject.toml"),
            format!(
                "{project}{configuration}\n[tool.ty.rules]\nshadowed-first-party-module = \"ignore\"\n"
            ),
        )
        .unwrap();
        let refuses = |output: &std::process::Output| {
            let stderr = output_text(&output.stderr);
            !output.status.success()
                && stderr.contains(&format!("`by check` resolves the module `{module}` to"))
                && stderr.contains(refused)
        };
        let ran = run_in_place(dir.path(), cache.path(), &["main"]);
        assert!(
            refuses(&ran) && ran.stdout.is_empty(),
            "{module}: run\n{ran:?}"
        );
        let built = build_out_into(dir.path(), out.path());
        assert!(refuses(&built), "{module}: build\n{built:?}");
    }
}

/// a package two module roots hold a directory of is the package of the root searched first, to
/// python as to the checker, which reads a module of the other as unresolved: `pkgutil` lists the
/// modules of the first alone, and a module of the other is none of the program's
#[test]
fn run_in_place_takes_a_package_from_the_first_module_root_holding_it() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n\
                 [tool.ty.environment]\nroot = [\"src\", \"lib\"]\n",
            ),
            ("src/app/a.by", "A: int = 1\n"),
            ("lib/app/b.by", "B: int = 2\n"),
            (
                "src/app/main.by",
                "import importlib\nimport pkgutil\n\nimport app\n\n\
                 print(sorted(module.name for module in pkgutil.iter_modules(app.__path__)))\n\
                 try:\n    \
                     importlib.import_module('app.b')\n\
                 except ModuleNotFoundError as error:\n    \
                     print(error.name ?? '')\n",
            ),
        ],
    );
    let output = run_in_place(dir.path(), cache.path(), &["app.main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout),
        "['_by_runtime', 'a', 'main']\napp.b\n",
        "{stderr}"
    );
}

/// a module of a module root below another is a module of both roots, as it is to python with both
/// on `sys.path`, however the program computes its name, in a program run in place as in the built
/// program
#[test]
fn run_in_place_imports_a_module_of_a_root_below_another_by_both_names() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n\
                 [tool.ty.environment]\nroot = [\"src\", \"src/inner\"]\n",
            ),
            ("src/inner/mod.by", "X: int = 27\n"),
            (
                "src/app/main.by",
                "import importlib\n\n\
                 for name in ['mod', 'inner.mod']:\n    \
                     try:\n        \
                         print(name, importlib.import_module(name).X)\n    \
                     except ModuleNotFoundError as error:\n        \
                         print(name, error.name ?? '')\n",
            ),
        ],
    );
    let output = run_in_place(dir.path(), cache.path(), &["app.main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout),
        "mod 27\ninner.mod 27\n",
        "{stderr}"
    );
}

/// a python the program starts with `-P`, which python puts no directory at the head of
/// `sys.path` for, still finds the project's modules through the module roots on its `PYTHONPATH`,
/// as one the built program starts with it does, and as plain python given that `PYTHONPATH` does
#[test]
fn run_in_place_a_child_started_with_safe_path_finds_the_module_roots() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            ("helper.by", "X: int = 1\n"),
            (
                "main.by",
                "import subprocess\nimport sys\n\n\
                 code = 'import importlib.util; print(importlib.util.find_spec(\"helper\") is None)'\n\
                 for flags in ([], ['-P']):\n    \
                     child = subprocess.run([sys.executable, *flags, '-c', code], capture_output=True, text=True)\n    \
                     print(child.stdout.strip(), child.stderr.strip())\n",
            ),
        ],
    );
    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(output_text(&output.stdout), "False \nFalse \n", "{stderr}");
}

/// a `.by` module added while the program runs to the directory of the package python takes, of
/// the two module roots holding a directory of it, is a module of that package, and one added to
/// the directory of the other is none
#[test]
fn run_in_place_imports_a_module_added_to_the_package_python_takes() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n\
                 [tool.ty.environment]\nroot = [\"src\", \"lib\"]\n",
            ),
            ("src/app/a.by", "A: int = 1\n"),
            ("lib/app/b.by", "B: int = 2\n"),
            (
                "src/app/main.by",
                "import importlib\nimport pathlib\n\nimport app\n\n\
                 here = pathlib.Path(__file__ ?? '').parent\n\
                 (here.parent.parent / 'lib' / 'app' / 'other.by').write_text('OTHER: int = 4\\n')\n\
                 (here / 'late.by').write_text('LATE: int = 3\\n')\n\
                 importlib.invalidate_caches()\n\
                 print(importlib.import_module('app.late').LATE)\n\
                 try:\n    \
                     importlib.import_module('app.other')\n\
                 except ModuleNotFoundError as error:\n    \
                     print(error.name ?? '')\n",
            ),
        ],
    );
    let output = run_in_place(dir.path(), cache.path(), &["app.main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(output_text(&output.stdout), "3\napp.other\n", "{stderr}");
}

/// a directory the build leaves out is no package of the program run in place, however the program
/// names it: one `build.exclude` excludes, a data directory below a package among them. one above a
/// module root is a directory of the project root the build mirrors, which python, searching the
/// project root first, makes a namespace package of. a static import of a left out one is refused by
/// `by run` and `by build` alike
#[test]
fn run_in_place_imports_no_directory_the_build_leaves_out() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let out = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n\
                 [tool.ty.environment]\nroot = [\"src/app_root\", \".\"]\n\
                 [tool.basedpython.build]\nexclude = [\"excl\", \"pkg/assets\"]\n",
            ),
            ("excl/ex.py", "X = 1\n"),
            ("pkg/__init__.by", ""),
            ("pkg/assets/data.txt", "data\n"),
            ("src/app_root/app/__init__.by", ""),
            (
                "main.by",
                "import importlib\n\n\
                 for name in ['excl', 'excl.ex', 'pkg.assets', 'src', 'app']:\n    \
                     try:\n        \
                         importlib.import_module(name)\n        \
                         print(name, 'imported')\n    \
                     except ModuleNotFoundError:\n        \
                         print(name, 'not found')\n",
            ),
        ],
    );
    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout),
        "excl not found\nexcl.ex not found\npkg.assets not found\nsrc imported\napp imported\n",
        "{stderr}"
    );

    fs::write(dir.path().join("main.by"), "import pkg.assets\n").unwrap();
    for output in [
        run_in_place(dir.path(), cache.path(), &["main"]),
        build_out_into(dir.path(), out.path()),
    ] {
        let stderr = output_text(&output.stderr);
        assert!(!output.status.success(), "not refused:\n{stderr}");
        assert!(
            stderr.contains("python finds no `pkg.assets` to import"),
            "{stderr}"
        );
    }
}

/// a `.by` deleted while the program runs is no module of it, and a package whose `__init__.by`
/// is deleted is a namespace package, as the built program would have them built again
#[test]
fn run_in_place_imports_no_module_of_a_by_deleted_since_it_started() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            ("pkg/__init__.by", ""),
            ("pkg/gone.by", "D: int = 1\n"),
            ("pkg2/__init__.by", "P: int = 1\n"),
            ("pkg2/kept.py", "K = 2\n"),
            (
                "main.by",
                "import importlib\nimport importlib.util\nimport os\n\n\
                 os.remove(os.path.join('pkg', 'gone.by'))\n\
                 os.remove(os.path.join('pkg2', '__init__.by'))\n\
                 importlib.invalidate_caches()\n\
                 print(importlib.util.find_spec('pkg.gone') is None)\n\
                 pkg2 = importlib.import_module('pkg2')\n\
                 print(hasattr(pkg2, 'P'), getattr(pkg2, '__file__', None))\n",
            ),
        ],
    );
    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout),
        "True\nFalse None\n",
        "{stderr}"
    );
    assert!(!stderr.contains("saved since"), "{stderr}");
}

/// a package's copy of the runtime, which the build writes into it, is a module of the package in
/// place too: the one beside the runner, imported under the package's name and listed with it
#[test]
fn run_in_place_imports_and_lists_a_package_s_copy_of_the_runtime() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            ("pkg/__init__.by", ""),
            ("pkg/a.by", "A: int = 1\n"),
            (
                "main.by",
                "import importlib\nimport pkgutil\n\nimport pkg\n\n\
                 print(importlib.import_module('pkg._by_runtime').__name__)\n\
                 print(sorted(module.name for module in pkgutil.iter_modules(pkg.__path__)))\n",
            ),
        ],
    );
    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout),
        "pkg._by_runtime\n['_by_runtime', 'a']\n",
        "{stderr}"
    );
}

/// a `.py` added while the program runs is a module of it where `by` answers the build would lay
/// it out, and none where the build leaves it out
#[test]
fn run_in_place_imports_a_py_added_since_it_started_where_the_build_lays_it_out() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n\
                 [tool.basedpython.build]\nexclude = [\"skipped.py\"]\n",
            ),
            (
                "main.by",
                "import importlib\nimport importlib.util\nimport pathlib\n\n\
                 pathlib.Path('late.py').write_text('L = 1\\n')\n\
                 pathlib.Path('skipped.py').write_text('S = 1\\n')\n\
                 importlib.invalidate_caches()\n\
                 print(importlib.import_module('late').L, importlib.util.find_spec('skipped') is None)\n",
            ),
        ],
    );
    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(output_text(&output.stdout), "1 True\n", "{stderr}");
}

/// a module of the project named as one of by's own, a package among them, and one at a place
/// the build writes a file of its own at, are refused by `by run` as `by build` refuses them
#[test]
fn run_and_build_refuse_a_module_where_by_has_its_own() {
    let project = "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n";
    let layouts: [(&str, ProjectFiles<'_>, &str); 4] = [
        (
            "main",
            &[
                ("_by_project/__init__.by", "X: int = 1\n"),
                ("main.by", "print(1)\n"),
            ],
            "is part of the package `_by_project`, which is one of by's own",
        ),
        (
            "main",
            &[("_by_repl.by", "X: int = 1\n"), ("main.by", "print(1)\n")],
            "is the module `_by_repl`, which is one of by's own",
        ),
        (
            "app.main",
            &[
                ("src/app/_by_runtime.by", "X: int = 1\n"),
                ("src/app/main.by", "print(1)\n"),
            ],
            "and the build both build to `src/app/_by_runtime.py` — they are the same module",
        ),
        (
            "app.main",
            &[("src/app/by.typed", ""), ("src/app/main.by", "print(1)\n")],
            "and the build both build to `src/app/by.typed` — they are the same file",
        ),
    ];
    for (module, files, said) in layouts {
        let dir = tempdir().expect("tempdir");
        let cache = tempdir().expect("tempdir");
        let out = tempdir().expect("tempdir");
        write_project(dir.path(), files);
        fs::write(dir.path().join("pyproject.toml"), project).unwrap();
        for output in [
            run_in_place(dir.path(), cache.path(), &[module]),
            build_out_into(dir.path(), out.path()),
        ] {
            let stderr = output_text(&output.stderr);
            // the path the build writes is spelled as the platform spells one
            let said = said.replace('/', std::path::MAIN_SEPARATOR_STR);
            assert!(!output.status.success(), "{said}: not refused\n{stderr}");
            assert!(stderr.contains(&said), "{said}\n{stderr}");
        }
    }
}

/// nothing of by's imports a module of the standard library's before the program does, so a
/// project's module named as one the runtime or the runner uses is the one the program imports,
/// as it is in the built program
#[test]
fn run_in_place_imports_a_project_module_named_as_one_by_s_machinery_uses() {
    // the project is 3.13's: an older python imports `collections` itself as it starts
    if python_at_least(13, "the modules python imports as it starts are 3.13's").is_none() {
        return;
    }
    for name in [
        "collections",
        "copyreg",
        "enum",
        "functools",
        "keyword",
        "operator",
        "re",
        "reprlib",
        "typing",
        "warnings",
        "weakref",
    ] {
        let dir = tempdir().expect("tempdir");
        let cache = tempdir().expect("tempdir");
        write_project(
            dir.path(),
            &[
                (
                    "pyproject.toml",
                    "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.13\"\n",
                ),
                (&format!("{name}.py"), "MINE = 'project'\n"),
                (
                    "main.by",
                    &format!("import {name}\n\nprint(getattr({name}, 'MINE', 'stdlib'))\n"),
                ),
            ],
        );
        let output = run_in_place(dir.path(), cache.path(), &["main"]);
        let stderr = output_text(&output.stderr);
        assert_eq!(output_text(&output.stdout), "project\n", "{name}\n{stderr}");
    }
}

/// a module two module roots provide is refused by a run in place as `by build` refuses it, by the
/// rule `by check` reports as `shadowed-first-party-module`, and with that rule disabled as well: a
/// run in place lays no tree out, but runs what the build would, which python imports the package
/// of the name from while `by check` checks the module of the root it searches first
#[test]
fn run_in_place_refuses_a_module_two_module_roots_provide_as_the_build_does() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    for (path, source) in [
        (
            "pyproject.toml",
            "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n\
             [tool.basedpython.rules]\nshadowed-first-party-module = \"ignore\"\n",
        ),
        ("src/x.by", "def fx() -> str:\n    return \"src\"\n"),
        ("x/__init__.by", "def fx() -> int:\n    return 1\n"),
        ("main.by", "from x import fx\n\nprint(fx().upper())\n"),
    ] {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
    let refused = |output: &std::process::Output| {
        let stderr = output_text(&output.stderr);
        !output.status.success()
            && output.stdout.is_empty()
            && stderr.contains(&format!(
                "`by check` resolves the module `x` to `{}`",
                canonical(&dir.path().join("src/x.by"))
            ))
            && stderr.contains(&format!(
                "python imports `x` from `{}`",
                canonical(&dir.path().join("x/__init__.by"))
            ))
    };

    let ran = run_in_place(dir.path(), cache.path(), &["main.by"]);
    assert!(refused(&ran), "a run in place refuses the module\n{ran:?}");
    let built = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(refused(&built), "`by build` refuses the module\n{built:?}");
}

/// a program that does not check does not run, in place as staged
#[test]
fn run_in_place_does_not_run_a_program_that_does_not_check() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "x: int = 'no'\nprint('ran')\n").unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stdout = output_text(&output.stdout);
    assert!(!output.status.success(), "the program ran:\n{stdout}");
    assert!(!stdout.contains("ran"), "the program ran:\n{stdout}");
}

/// a project whose sources are all python, as `by run` sees one: a package of the project, and a
/// `main.py` that imports it
fn project_with_no_basedpython_source(dir: &Path) {
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname = \"site\"\nversion = \"0\"\n\n[tool.ty]\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join("pkg")).unwrap();
    fs::write(dir.join("pkg/__init__.py"), "").unwrap();
    fs::write(
        dir.join("pkg/greet.py"),
        "def hello() -> str:\n    return 'hello'\n",
    )
    .unwrap();
    fs::write(
        dir.join("main.py"),
        "import sys\n\
         import pkg.greet\n\
         \n\
         print(__name__, pkg.greet.hello(), sys.argv[1:])\n",
    )
    .unwrap();
}

/// a project with no `.by` source runs as python runs it, by its module and by its path, since
/// the checker reports nothing of it that `by run` would refuse
#[test]
fn run_in_place_runs_a_project_with_no_basedpython_source() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    project_with_no_basedpython_source(dir.path());

    for target in ["main", "main.py"] {
        let output = run_in_place(dir.path(), cache.path(), &[target, "a", "b"]);
        let stdout = output_text(&output.stdout);
        let stderr = output_text(&output.stderr);
        assert!(
            output.status.success(),
            "{target}: by run failed:\n{stderr}"
        );
        assert_eq!(stdout, "__main__ hello ['a', 'b']\n", "{target}: {stderr}");
    }
}

/// a python a program with no `.by` source starts is served as one of any other program is: it
/// imports the project's modules from the tree where it starts in the project's directory, and a
/// `.by` module added while the program runs, which python alone could not import, is transpiled
/// for it and for the program alike
#[test]
fn run_in_place_serves_the_children_of_a_project_with_no_basedpython_source() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    project_with_no_basedpython_source(dir.path());
    fs::write(
        dir.path().join("main.py"),
        "import importlib\n\
         import pathlib\n\
         import subprocess\n\
         import sys\n\
         \n\
         here = pathlib.Path(__file__).parent\n\
         (here / 'pkg' / 'late.by').write_text('def name(x: str | None) -> str:\\n    return x ?? \"late\"\\n')\n\
         importlib.invalidate_caches()\n\
         import pkg.late\n\
         print(pkg.late.name(None))\n\
         code = 'import pkg.greet, pkg.late; print(pkg.greet.hello(), pkg.late.name(None))'\n\
         child = subprocess.run([sys.executable, '-c', code], capture_output=True, text=True)\n\
         print(child.returncode, child.stdout.strip(), child.stderr.strip())\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main.py"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "late\n0 hello late \n", "{stderr}");
}

/// a module no root of a project with no `.by` source holds is refused as `python -m` refuses it,
/// as it is in any other project, once the program runs
#[test]
fn run_in_place_refuses_a_module_a_project_with_no_basedpython_source_does_not_hold() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    project_with_no_basedpython_source(dir.path());

    let output = run_in_place(dir.path(), cache.path(), &["nothere"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stdout}{stderr}");
    assert_eq!(
        stderr, "ImportError: No module named 'nothere'\n",
        "{stdout}"
    );
}

/// `by run pytest` runs the tests of a project with no `.by` source as pytest runs them
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_pytest_runs_the_tests_of_a_project_with_no_basedpython_source() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    project_with_no_basedpython_source(dir.path());
    fs::create_dir_all(dir.path().join("tests")).unwrap();
    fs::write(
        dir.path().join("tests/test_greet.py"),
        "import pkg.greet\n\n\ndef test_hello():\n    assert pkg.greet.hello() == 'hello'\n",
    )
    .unwrap();

    let (status, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[],
        &["-q", "-p", "no:cacheprovider", "tests"],
    );
    assert_eq!(status, Some(0), "{stdout}");
    assert!(stdout.contains("1 passed"), "{stdout}");
}

/// a run in place writes nothing into the project: its cache is in the user cache directory, and
/// no bytecode goes beside a `.by` module, where it would be the cache of a `.py` of that name.
/// what is new in the project afterwards is what the program wrote, and the bytecode python
/// writes for the project's one `.py` module
#[cfg(unix)]
#[test]
fn run_in_place_writes_nothing_into_the_project_but_what_the_program_writes() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("pkg")).unwrap();
    fs::write(dir.path().join("helper.by"), "NAME = 'helper'\n").unwrap();
    fs::write(dir.path().join("pkg/mod.by"), "NAME = 'mod'\n").unwrap();
    fs::write(dir.path().join("plain.py"), "NAME = 'plain'\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import helper\nimport plain\nimport pkg.mod\n\n\
         with open('out.txt', 'w') as handle:\n    handle.write(helper.NAME + plain.NAME + pkg.mod.NAME)\n",
    )
    .unwrap();
    let before = files_below(dir.path());

    let output = in_place(dir.path(), cache.path())
        .env_remove("PYTHONDONTWRITEBYTECODE")
        .arg("main")
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        fs::read_to_string(dir.path().join("out.txt")).unwrap(),
        "helperplainmod"
    );
    let new: Vec<PathBuf> = files_below(dir.path())
        .difference(&before)
        .cloned()
        .collect();
    let (bytecode, others): (Vec<&PathBuf>, Vec<&PathBuf>) =
        new.iter().partition(|path| path.starts_with("__pycache__"));
    assert_eq!(others, [&PathBuf::from("out.txt")], "{new:?}");
    assert_eq!(bytecode.len(), 1, "{new:?}");
    assert!(
        bytecode[0]
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("plain.")),
        "{new:?}"
    );
    assert!(
        !files_below(cache.path()).is_empty(),
        "nothing was cached where the cache is"
    );
}

/// the run directories and objects of the run cache, each with when it was last written
#[cfg(unix)]
fn cache_entries(cache: &Path) -> BTreeMap<PathBuf, std::time::SystemTime> {
    let project = fs::read_dir(cache.join("ty/basedpython-run"))
        .unwrap()
        .next()
        .expect("a project in the cache")
        .unwrap()
        .path();
    let mut entries = BTreeMap::new();
    for part in ["runs", "objects"] {
        for path in walkdir::WalkDir::new(project.join(part))
            .into_iter()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_file())
            .map(walkdir::DirEntry::into_path)
            // python's own bytecode of the runner's modules, which it writes beside them
            .filter(|path| {
                !path
                    .components()
                    .any(|part| part.as_os_str() == "__pycache__")
            })
        {
            let written = fs::metadata(&path).unwrap().modified().unwrap();
            entries.insert(path.strip_prefix(&project).unwrap().to_path_buf(), written);
        }
    }
    entries
}

/// a second run of an unchanged project runs out of what the first one cached, writing none of
/// it again: the same run directory and the same objects, untouched since. a change to one module
/// makes a new run directory, and one new object, the changed module's
#[cfg(unix)]
#[test]
fn run_in_place_reuses_what_an_earlier_run_cached() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(dir.path().join("helper.by"), "NAME = 'one'\n").unwrap();
    fs::write(dir.path().join("other.by"), "OTHER = 'other'\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import helper\nimport other\n\nprint(helper.NAME, other.OTHER)\n",
    )
    .unwrap();
    let run = || {
        let output = run_in_place(dir.path(), cache.path(), &["main"]);
        assert!(
            output.status.success(),
            "by run failed:\n{}",
            output_text(&output.stderr)
        );
        output_text(&output.stdout)
    };

    assert_eq!(run(), "one other\n");
    let first = cache_entries(cache.path());
    let runs = |entries: &BTreeMap<PathBuf, std::time::SystemTime>| {
        entries
            .keys()
            .filter(|path| path.starts_with("runs"))
            .filter_map(|path| path.components().nth(1))
            .map(|name| name.as_os_str().to_owned())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let objects = |entries: &BTreeMap<PathBuf, std::time::SystemTime>| {
        entries
            .keys()
            .filter(|path| path.starts_with("objects"))
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(runs(&first).len(), 1, "{first:?}");
    assert_eq!(objects(&first).len(), 3, "{first:?}");

    assert_eq!(run(), "one other\n");
    assert_eq!(
        cache_entries(cache.path()),
        first,
        "the second run wrote the cache again"
    );

    fs::write(dir.path().join("helper.by"), "NAME = 'two'\n").unwrap();
    assert_eq!(run(), "two other\n");
    let third = cache_entries(cache.path());
    assert_eq!(runs(&third).len(), 2, "{third:?}");
    let added: Vec<_> = objects(&third)
        .difference(&objects(&first))
        .cloned()
        .collect();
    assert_eq!(added.len(), 1, "{third:?}");
    for (path, written) in &first {
        if path.starts_with("objects") {
            assert_eq!(
                third.get(path),
                Some(written),
                "{} was written again",
                path.display()
            );
        }
    }
}

/// two runs of one project at once, from an empty cache, both write what they need into it and
/// both run. a third run of the project as it has changed meanwhile, which collects the cache's
/// garbage, leaves what the two are still to import from it: they import what they transpiled,
/// and the module saved meanwhile as it was saved, which each has `by` transpile again
#[test]
fn run_in_place_two_runs_of_one_project_at_once() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    for index in 0..20 {
        fs::write(
            dir.path().join(format!("mod{index}.by")),
            format!("VALUE = {index}\n"),
        )
        .unwrap();
    }
    let imports = (0..20).fold(String::new(), |mut imports, index| {
        let _ = writeln!(imports, "import mod{index}");
        imports
    });
    let sum = (0..20)
        .map(|index| format!("mod{index}.VALUE"))
        .collect::<Vec<_>>()
        .join(", ");
    // each waits for `go` before it imports anything of the project's
    fs::write(
        dir.path().join("main.by"),
        format!(
            "import os\nimport sys\nimport time\n\nprint(sys.argv[1], 'started', flush=True)\n\
             while not os.path.exists('go'):\n    time.sleep(0.05)\n{imports}\nprint(sys.argv[1], sum([{sum}]))\n"
        ),
    )
    .unwrap();
    fs::write(dir.path().join("quick.by"), "print('quick')\n").unwrap();

    let mut children: Vec<(Child, &str)> = ["a", "b"]
        .into_iter()
        .map(|name| {
            let child = in_place(dir.path(), cache.path())
                .args(["main", name])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("failed to spawn by");
            (child, name)
        })
        .collect();
    let mut outputs: Vec<BufReader<std::process::ChildStdout>> = Vec::new();
    for (child, name) in &mut children {
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        assert_eq!(
            output_text(line.as_bytes()),
            format!("{name} started\n"),
            "run {name} did not start"
        );
        outputs.push(stdout);
    }
    fs::write(dir.path().join("mod19.by"), "VALUE = 100\n").unwrap();
    let quick = run_in_place(dir.path(), cache.path(), &["quick"]);
    assert!(quick.status.success(), "{}", output_text(&quick.stderr));
    fs::write(dir.path().join("go"), "").unwrap();
    for ((mut child, name), mut stdout) in children.into_iter().zip(outputs) {
        let mut rest = String::new();
        std::io::Read::read_to_string(&mut stdout, &mut rest).unwrap();
        let status = child.wait().expect("by ran");
        let mut stderr = String::new();
        std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut stderr).unwrap();
        assert!(status.success(), "run {name} failed:\n{stderr}");
        assert_eq!(
            output_text(rest.as_bytes()),
            format!("{name} 271\n"),
            "{stderr}"
        );
        assert!(!stderr.contains("note:"), "{stderr}");
    }
}

/// the contents of `name` in `dir` once it is there, waiting up to two minutes for it, or what
/// `err` in `dir` holds, the stderr of what was to write it, when it does not come
#[cfg(unix)]
fn written_by_then(dir: &Path, name: &str, err: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline {
        if let Ok(written) = fs::read_to_string(dir.join(name))
            && !written.is_empty()
        {
            return written;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "no {name} in {}:\n{}",
        dir.display(),
        fs::read_to_string(dir.join(err)).unwrap_or_default()
    );
}

/// a project in `dir/name` whose program starts a child that outlives it, and stays itself when
/// it is run with `stay`. each says it has started in `<who>-ready`, waits for `go`, and then
/// imports a module of the project and writes what it holds to `<who>-done`
#[cfg(unix)]
fn project_outliving_its_run(dir: &Path, name: &str) -> PathBuf {
    let project = dir.join(name);
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("helper.by"), "NAME: str = 'helper'\n").unwrap();
    fs::write(
        project.join("wait.by"),
        "import os\n\
         import time\n\
         \n\
         \n\
         def then_import(who: str) -> None:\n    \
             open(who + '-ready', 'w').close()\n    \
             while not os.path.exists('go'):\n        \
                 time.sleep(0.05)\n    \
             import helper\n\
         \n    \
             with open(who + '-done', 'w') as done:\n        \
                 done.write(helper.NAME)\n",
    )
    .unwrap();
    fs::write(
        project.join("main.by"),
        "import os\n\
         import subprocess\n\
         import sys\n\
         import time\n\
         \n\
         import wait\n\
         \n\
         with open('child-err', 'w') as err:\n    \
             code = 'import wait; wait.then_import(\"child\")'\n    \
             subprocess.Popen([sys.executable, '-c', code], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=err, start_new_session=True)\n\
         while not os.path.exists('child-ready'):\n    \
             time.sleep(0.05)\n\
         if sys.argv[1:] == ['stay']:\n    \
             wait.then_import('main')\n",
    )
    .unwrap();
    project
}

/// every process running a program out of the run cache keeps the run directory it runs out of:
/// a child that outlives the program, and the program once the `by` that started it is gone.
/// another project's run, which empties the cache of each project that has started no run for
/// 30 days, leaves both what they import
#[cfg(unix)]
#[test]
fn run_in_place_a_program_and_its_children_keep_their_run_directory() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let outlived = project_outliving_its_run(dir.path(), "outlived");
    let output = run_in_place(&outlived, cache.path(), &["main"]);
    assert!(output.status.success(), "{}", output_text(&output.stderr));

    let killed = project_outliving_its_run(dir.path(), "killed");
    let mut by = in_place(&killed, cache.path())
        .args(["main", "stay"])
        .stderr(fs::File::create(killed.join("main-err")).unwrap())
        .spawn()
        .expect("failed to spawn by");
    let deadline = Instant::now() + Duration::from_secs(120);
    while !killed.join("main-ready").exists() {
        assert!(Instant::now() < deadline, "the program did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    by.kill().unwrap();
    by.wait().unwrap();

    // the two projects as one that started its last run long ago
    let long_ago = std::time::SystemTime::now() - Duration::from_hours(31 * 24);
    for project in fs::read_dir(cache.path().join("ty/basedpython-run")).unwrap() {
        fs::File::options()
            .write(true)
            .open(project.unwrap().path().join("lock"))
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
    }
    let fresh = dir.path().join("fresh");
    fs::create_dir_all(&fresh).unwrap();
    fs::write(fresh.join("main.by"), "print('fresh')\n").unwrap();
    let output = run_in_place(&fresh, cache.path(), &["main"]);
    assert!(output.status.success(), "{}", output_text(&output.stderr));

    for project in [&outlived, &killed] {
        fs::write(project.join("go"), "").unwrap();
    }
    assert_eq!(
        written_by_then(&outlived, "child-done", "child-err"),
        "helper"
    );
    assert_eq!(
        written_by_then(&killed, "child-done", "child-err"),
        "helper"
    );
    assert_eq!(written_by_then(&killed, "main-done", "main-err"), "helper");
}

/// a project in `dir/name` whose program starts a python that outlives it, running `code` with the
/// program's `-c` imports through `then_import` of `wait`, and writes its run directory to `run`
#[cfg(unix)]
fn project_with_a_detached_child(dir: &Path, name: &str, code: &str) -> PathBuf {
    let project = project_outliving_its_run(dir, name);
    fs::write(
        project.join("main.by"),
        format!(
            "import os\n\
             import subprocess\n\
             import sys\n\
             import time\n\
             \n\
             with open('run', 'w') as run:\n    \
                 run.write(sys.modules['_by_runner']._RUN_DIR)\n\
             with open('child-err', 'w') as err:\n    \
                 subprocess.Popen([sys.executable, '-c', {code:?}], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=err, start_new_session=True)\n\
             while not os.path.exists('child-ready'):\n    \
                 time.sleep(0.05)\n"
        ),
    )
    .unwrap();
    project
}

/// `by run tick` in `project` `times` times, each with a module changed, so each runs out of a run
/// directory of its own, which the run cache keeps among the 8 most recently started
#[cfg(unix)]
fn run_anew(project: &Path, cache: &Path, times: u32) {
    for time in 0..times {
        fs::write(project.join("tick.by"), format!("TIME: int = {time}\n")).unwrap();
        let output = run_in_place(project, cache, &["tick"]);
        assert!(output.status.success(), "{}", output_text(&output.stderr));
    }
}

/// a python the program starts keeps its run directory through the collection the project's own
/// later runs make, which keeps only the 8 that most recently started a program and those held:
/// one that holds it as it started, and one that closed every descriptor it inherited, as a daemon
/// does, which takes its hold again as it next imports a module of the program
#[cfg(unix)]
#[test]
fn run_in_place_a_child_keeps_its_run_directory_through_the_project_s_own_collection() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let held =
        project_with_a_detached_child(dir.path(), "held", "import wait; wait.then_import('child')");
    let daemon = project_with_a_detached_child(
        dir.path(),
        "daemon",
        "import os; os.closerange(3, 4096); import wait; wait.then_import('child')",
    );
    for project in [&held, &daemon] {
        let output = run_in_place(project, cache.path(), &["main"]);
        assert!(output.status.success(), "{}", output_text(&output.stderr));
        run_anew(project, cache.path(), 9);
        let run = fs::read_to_string(project.join("run")).unwrap();
        assert!(Path::new(&run).is_dir(), "{run} was collected");
        fs::write(project.join("go"), "").unwrap();
        assert_eq!(
            written_by_then(project, "child-done", "child-err"),
            "helper"
        );
    }
}

/// a python that closed every descriptor it inherited, as a daemon does, no longer holds its run
/// directory, which the project's later runs can collect before it imports a module of the
/// program again: a module the cache no longer holds the transpile of is then an `ImportError`
/// saying so
#[cfg(unix)]
#[test]
fn run_in_place_a_child_that_closed_its_hold_is_told_its_run_directory_was_collected() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let project = project_with_a_detached_child(
        dir.path(),
        "collected",
        "import os, time\n\
         os.closerange(3, 4096)\n\
         open('child-ready', 'w').close()\n\
         while not os.path.exists('go'):\n    \
             time.sleep(0.05)\n\
         try:\n    \
             import helper\n    \
             said = helper.NAME\n\
         except Exception as error:\n    \
             said = type(error).__name__ + ': ' + str(error)\n\
         with open('child-done', 'w') as done:\n    \
             done.write(said)\n",
    );
    let output = run_in_place(&project, cache.path(), &["main"]);
    assert!(output.status.success(), "{}", output_text(&output.stderr));
    // later runs without `helper.by` leave nothing listing its transpile, which goes with the
    // run directory
    let helper = fs::read_to_string(project.join("helper.by")).unwrap();
    fs::remove_file(project.join("helper.by")).unwrap();
    fs::write(project.join("wait.by"), "\n").unwrap();
    run_anew(&project, cache.path(), 9);
    fs::write(project.join("helper.by"), helper).unwrap();
    fs::write(project.join("go"), "").unwrap();

    let said = written_by_then(&project, "child-done", "child-err");
    assert!(
        said.starts_with("ImportError: the run cache no longer holds the transpile of")
            && said.contains("stopped holding"),
        "{said}"
    );
}

/// a python of the program that runs itself again in its place, through `os.execv`, holds its run
/// directory until the one in its place ends, which takes over the descriptor the hold was taken
/// through: there is no moment between the two at which nothing holds it. another program run in
/// its place holds nothing
#[cfg(unix)]
#[test]
fn run_in_place_a_program_holds_its_run_directory_across_exec() {
    for (program, held) in [
        (
            "[sys.executable, sys.executable, '-c', 'import os, time\\nopen(\"ready\", \"w\").close()\\nwhile not os.path.exists(\"go\"):\\n    time.sleep(0.05)']",
            true,
        ),
        (
            "['/bin/sh', 'sh', '-c', 'touch ready; while [ ! -f go ]; do sleep 0.05; done']",
            false,
        ),
    ] {
        let dir = tempdir().expect("tempdir");
        let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
        fs::write(
            dir.path().join("main.by"),
            format!(
                "import os\n\
                 import sys\n\
                 \n\
                 boot = sys.modules['_by_boot']\n\
                 project = os.path.dirname(os.path.dirname(boot._RUN))\n\
                 with open('lock', 'w') as lock:\n    \
                     lock.write(os.path.join(project, 'locks', os.path.basename(boot._RUN)))\n\
                 program = {program}\n\
                 os.execv(program[0], program[1:])\n"
            ),
        )
        .unwrap();
        let mut by = in_place(dir.path(), cache.path())
            .arg("main")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("failed to spawn by");
        let deadline = Instant::now() + Duration::from_secs(120);
        while !dir.path().join("ready").exists() {
            assert!(Instant::now() < deadline, "the program did not exec");
            std::thread::sleep(Duration::from_millis(50));
        }
        // `by` holds the run directory while the program runs, and the program in its place is
        // all that can hold it once `by` is gone
        by.kill().unwrap();
        by.wait().unwrap();
        let lock = fs::read_to_string(dir.path().join("lock")).unwrap();
        let taken = fs::File::open(&lock).unwrap().try_lock();
        fs::write(dir.path().join("go"), "").unwrap();
        assert_eq!(
            matches!(taken, Err(fs::TryLockError::WouldBlock)),
            held,
            "{program}: {lock}: {taken:?}"
        );
    }
}

/// what a python of the program hands the python run in its place is no part of a program it
/// starts otherwise: an environment the program gave an exec is passed on as it is, and neither
/// it nor another program run in its place inherits the descriptor of the run directory's lock
#[cfg(unix)]
#[test]
fn run_in_place_hands_nothing_to_an_exec_given_an_environment_or_another_program() {
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let count = "import os, sys\n\
                 lock = os.stat(sys.argv[1])\n\
                 held = 0\n\
                 for fd in range(256):\n    \
                     try:\n        \
                         found = os.fstat(fd)\n    \
                     except OSError:\n        \
                         continue\n    \
                     held += (found.st_dev, found.st_ino) == (lock.st_dev, lock.st_ino)\n\
                 print(held, sorted(name for name in os.environ if name.startswith('_BY')))\n";
    for exec in [
        "os.execve(sys.executable, [sys.executable, 'count.py', lock], {'ONLY': '1'})",
        "os.execv('/bin/sh', ['sh', '-c', f'exec {sys.executable} -I count.py {lock}'])",
    ] {
        let dir = tempdir().expect("tempdir");
        fs::write(dir.path().join("count.py"), count).unwrap();
        fs::write(
            dir.path().join("main.by"),
            format!(
                "import os\n\
                 import sys\n\
                 \n\
                 boot = sys.modules['_by_boot']\n\
                 lock = os.path.join(os.path.dirname(os.path.dirname(boot._RUN)), 'locks', os.path.basename(boot._RUN))\n\
                 {exec}\n"
            ),
        )
        .unwrap();
        let output = run_in_place(dir.path(), cache.path(), &["main"]);
        let stderr = output_text(&output.stderr);
        assert!(output.status.success(), "{exec}: by run failed:\n{stderr}");
        assert_eq!(output_text(&output.stdout), "0 []\n", "{exec}: {stderr}");
    }
}

/// `os.execv` and `os.execve` stand for the interpreter's own in a program run in place: their
/// signatures, a call they refuse refused as they refuse it, their pickling and their errors, and
/// the environment `os.putenv` changed passed on to the program run in a python's place. and
/// nothing of by's is called on any other call python audits, which a hook of python's would be
#[cfg(unix)]
#[test]
fn run_in_place_leaves_os_exec_the_interpreter_s_own() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "import inspect\n\
         import os\n\
         import pickle\n\
         import posix\n\
         import sys\n\
         import time\n\
         \n\
         def refused(call):\n    \
             try:\n        \
                 call()\n    \
             except BaseException as error:\n        \
                 return type(error).__name__, str(error), getattr(error, 'filename', None)\n\
         keywords: dict[str, object] = {'path': 'x', 'argv': ['x']}\n\
         same = [\n    \
             inspect.signature(os.execv) == inspect.signature(posix.execv),\n    \
             pickle.loads(pickle.dumps(os.execv)) == os.execv,\n    \
             refused(lambda: getattr(os, 'execv')(**keywords)) == refused(lambda: getattr(posix, 'execv')(**keywords)),\n    \
             refused(lambda: os.execv('/nonexistent', ['x'])) == refused(lambda: posix.execv('/nonexistent', ['x'])),\n    \
             os.execve == posix.execve,\n\
         ]\n\
         def timed(call):\n    \
             best = None\n    \
             for _ in range(5):\n        \
                 started = time.perf_counter()\n        \
                 for _ in range(200_000):\n            \
                     call(timed)\n        \
                 took = time.perf_counter() - started\n        \
                 best = took if best is None or took < best else best\n    \
             return best\n\
         # `id` raises an audit event and `hash` none: a hook of python's makes the one slower\n\
         same.append(timed(id) < 2 * timed(hash))\n\
         print(*same)\n\
         os.putenv('PUT_ONLY', 'yes')\n\
         sys.stdout.flush()\n\
         os.execve(sys.executable, argv=[sys.executable, '-c', 'import os; print(os.environ.get(\"PUT_ONLY\"))'], env=dict(os.environ, PUT_ONLY='given'))\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("put.by"),
        "import os\n\
         import sys\n\
         \n\
         os.putenv('PUT_ONLY', 'yes')\n\
         os.execv(sys.executable, [sys.executable, '-c', 'import os; print(os.environ.get(\"PUT_ONLY\"))'])\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout),
        "True True True True True True\ngiven\n",
        "{stderr}"
    );
    let output = run_in_place(dir.path(), cache.path(), &["put"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(output_text(&output.stdout), "yes\n", "{stderr}");
}

/// an exec that fails takes back the descriptor of the run directory's lock it was to hand over:
/// a program started after it, however it is started, inherits nothing
#[cfg(unix)]
#[test]
fn run_in_place_takes_the_lock_back_from_an_exec_that_fails() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "import ctypes\n\
         import os\n\
         import sys\n\
         \n\
         def sandbox(event: str, args: tuple[object, ...]) -> None:\n    \
             if event == 'os.exec':\n        \
                 raise PermissionError('exec refused')\n\
         sys.addaudithook(sandbox)\n\
         try:\n    \
             os.execv(sys.executable, [sys.executable, '-c', 'pass'])\n\
         except PermissionError as error:\n    \
             print(error)\n\
         sys.stdout.flush()\n\
         # a program started by no call python audits\n\
         ctypes.CDLL(None).system(b'echo \"[$_BY_RUN_LOCK]\"')\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout),
        "exec refused\n[]\n",
        "{stderr}"
    );
}

/// this python run again in a python's place with what keeps it from importing the run's `boot`,
/// which never takes over the descriptor of the run directory's lock, is handed none: one started
/// with `-E`, `-I` or `-S`, or without the `PYTHONPATH` the program was given
#[cfg(unix)]
#[test]
fn run_in_place_hands_nothing_to_this_python_kept_from_its_boot() {
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let count = "import os, sys\n\
                 lock = os.stat(sys.argv[1])\n\
                 held = 0\n\
                 for fd in range(256):\n    \
                     try:\n        \
                         found = os.fstat(fd)\n    \
                     except OSError:\n        \
                         continue\n    \
                     held += (found.st_dev, found.st_ino) == (lock.st_dev, lock.st_ino)\n\
                 print(held, os.environ.get('_BY_RUN_LOCK'))\n";
    for exec in [
        "os.execv(sys.executable, [sys.executable, '-I', 'count.py', lock])",
        "os.execv(sys.executable, [sys.executable, '-bE', 'count.py', lock])",
        "os.execv(sys.executable, [sys.executable, '-W', 'error', '-S', 'count.py', lock])",
        "os.environ.pop('PYTHONPATH')\nos.execv(sys.executable, [sys.executable, 'count.py', lock])",
    ] {
        let dir = tempdir().expect("tempdir");
        fs::write(dir.path().join("count.py"), count).unwrap();
        fs::write(
            dir.path().join("main.by"),
            format!(
                "import os\n\
                 import sys\n\
                 \n\
                 boot = sys.modules['_by_boot']\n\
                 lock = os.path.join(os.path.dirname(os.path.dirname(boot._RUN)), 'locks', os.path.basename(boot._RUN))\n\
                 {exec}\n"
            ),
        )
        .unwrap();
        let output = run_in_place(dir.path(), cache.path(), &["main"]);
        let stderr = output_text(&output.stderr);
        assert!(output.status.success(), "{exec}: by run failed:\n{stderr}");
        assert_eq!(output_text(&output.stdout), "0 None\n", "{exec}: {stderr}");
    }
}

/// an exception the program does not catch is reported as python reports it, with none of by's
/// frames, by python's own excepthook, which imports the program's `traceback` from python 3.13
/// on, as python's does, and none before
#[test]
fn run_in_place_reports_an_uncaught_exception_as_python_does() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    fs::write(
        dir.path().join("traceback.by"),
        "print('the project traceback')\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "def f() -> None:\n    raise ValueError('boom')\n\n\nf()\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    let stdout = output_text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let main = canonical(&dir.path().join("main.by"));
    let traceback = &stderr[stderr.find("Traceback").expect(&stderr)..];
    let frames: Vec<&str> = traceback
        .lines()
        .filter(|line| line.starts_with("  File "))
        .collect();
    assert_eq!(
        frames,
        [
            format!("  File \"{main}\", line 5, in <module>"),
            format!("  File \"{main}\", line 2, in f"),
        ],
        "{stderr}"
    );
    assert!(traceback.ends_with("ValueError: boom\n"), "{stderr}");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let imports_traceback = Command::new(&python)
        .args(["-c", "import sys; print(sys.version_info >= (3, 13))"])
        .output()
        .is_ok_and(|output| output_text(&output.stdout).trim() == "True");
    assert_eq!(
        stdout,
        if imports_traceback {
            "the project traceback\n"
        } else {
            ""
        },
        "{stderr}"
    );
}

/// `by retranspile` starts all the same when a descriptor it would have closed in it is closed as
/// it starts, by a hook of the program's or another thread: its descriptors are listed again
#[cfg(unix)]
#[test]
fn run_in_place_starts_by_when_a_descriptor_closes_as_it_starts() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    fs::write(dir.path().join("mod.by"), "V: int = 1\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import importlib\n\
         import os\n\
         import sys\n\
         \n\
         import mod\n\
         \n\
         read, write = os.pipe()\n\
         os.set_inheritable(write, True)\n\
         def close_once(event: str, args: tuple[object, ...]) -> None:\n    \
             global write\n    \
             if event == 'os.posix_spawn' and write is not None:\n        \
                 os.close(write)\n        \
                 write = None\n\
         sys.addaudithook(close_once)\n\
         with open(mod.__file__ ?? '', 'w') as saved:\n    \
             saved.write('V: int = 2\\n')\n\
         mod = importlib.reload(mod)\n\
         print(mod.V)\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(output_text(&output.stdout), "2\n", "{stderr}");
}

/// a program that puts calls of its own in `os` and `_thread`, as gevent's and eventlet's monkey
/// patching do, has a module saved while it runs transpiled again all the same: by's code makes
/// the interpreter's own calls, and starts `by` with no descriptor of the program's but its
/// standard ones, and with the environment `os.putenv` changed
#[cfg(unix)]
#[test]
fn run_in_place_transpiles_again_in_a_program_that_replaces_os_calls() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    fs::write(dir.path().join("mod.by"), "V: int = 1\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import _thread\n\
         import faulthandler\n\
         import importlib\n\
         import os\n\
         \n\
         import mod\n\
         \n\
         faulthandler.dump_traceback_later(60, exit=True)\n\
         # a close that waits for a loop to run, and a thread that never starts, as a greenlet\n\
         # nothing switches to does not\n\
         setattr(os, 'close', lambda fd: None)\n\
         setattr(os, 'read', lambda fd, n: b'')\n\
         setattr(_thread, 'start_new_thread', lambda function, args, kwargs=None: 0)\n\
         print('before', mod.V)\n\
         with open(mod.__file__ ?? '', 'w') as saved:\n    \
             saved.write('V: int = 2\\n')\n\
         mod = importlib.reload(mod)\n\
         print('after', mod.V)\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout),
        "before 1\nafter 2\n",
        "{stderr}"
    );
}

/// `by retranspile` starts as `subprocess` starts a program: it inherits no descriptor of the
/// program's but its standard ones, and the environment `os.putenv` changed, from python 3.13 on,
/// where python can start a program with it
#[cfg(unix)]
#[test]
fn run_in_place_starts_by_with_its_standard_descriptors_alone() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "import os\n\
         import sys\n\
         \n\
         runner = sys.modules['_by_runner']\n\
         read, write = os.pipe()\n\
         os.set_inheritable(write, True)\n\
         os.putenv('PUT_ONLY', 'yes')\n\
         probe = 'import os, sys; print(write in [int(fd) for fd in os.listdir(\"/dev/fd\")], os.environ.get(\"PUT_ONLY\"), file=sys.stderr)'\n\
         script = os.path.abspath('probe.sh')\n\
         with open(script, 'w') as handle:\n    \
             handle.write(f'#!/bin/sh\\nexec {sys.executable} -I -c {probe!r}\\n'.replace('write', str(write)))\n\
         os.chmod(script, 0o755)\n\
         setattr(runner, 'BY', script)\n\
         status, out, err = getattr(runner, '_run_by')(['retranspile'])\n\
         print(status, err.decode().strip())\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let modern = Command::new(&python)
        .args(["-c", "import sys; print(sys.version_info >= (3, 13))"])
        .output()
        .is_ok_and(|output| output_text(&output.stdout).trim() == "True");
    let environment = if modern { "yes" } else { "None" };
    assert_eq!(
        output_text(&output.stdout),
        format!("0 False {environment}\n"),
        "{stderr}"
    );
}

/// a python run in place of a python of the program, which takes over the descriptor of the run
/// directory's lock it is handed, takes the lock again later without changing the `sys.path` its
/// program reads, as it imports what it takes the lock with as it starts
#[cfg(unix)]
#[test]
fn run_in_place_takes_the_lock_again_without_changing_sys_path() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    fs::write(dir.path().join("late.by"), "V: int = 1\n").unwrap();
    fs::write(
        dir.path().join("again.py"),
        "import os\n\
         import sys\n\
         \n\
         # what `sys.path` is whenever anything is imported\n\
         seen = []\n\
         class Watch:\n    \
             def find_spec(self, name, path=None, target=None):\n        \
                 seen.append(list(sys.path))\n        \
                 return None\n\
         sys.meta_path.insert(0, Watch())\n\
         path = list(sys.path)\n\
         boot = sys.modules['_by_boot']\n\
         # what a daemon closing every descriptor it inherited does\n\
         os.close(boot._HELD[0])\n\
         import late\n\
         print(late.V, all(each == path for each in seen))\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import os\n\
         import sys\n\
         \n\
         os.execv(sys.executable, [sys.executable, 'again.py'])\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(output_text(&output.stdout), "1 True\n", "{stderr}");
}

/// the descriptor a python of the program holds its run directory through is handed only to the
/// program that runs in its place: a process it starts inherits none, whatever starts it, and a
/// python run in its place takes over the one it was handed rather than holding a second
#[cfg(unix)]
#[test]
fn run_in_place_hands_the_run_directory_s_lock_only_across_exec() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    // how many descriptors of the process that runs it are open on the lock file at `argv[1]`
    let count = "import os, sys\n\
                 lock = os.stat(sys.argv[1])\n\
                 held = 0\n\
                 for fd in range(256):\n    \
                     try:\n        \
                         found = os.fstat(fd)\n    \
                     except OSError:\n        \
                         continue\n    \
                     held += (found.st_dev, found.st_ino) == (lock.st_dev, lock.st_ino)\n";
    fs::write(dir.path().join("count.py"), count).unwrap();
    fs::write(
        dir.path().join("again.py"),
        format!(
            "{count}print('exec', sys.argv[2], held, flush=True)\n\
             if sys.argv[2] != '3':\n    \
                 os.execv(sys.executable, [sys.executable, __file__, sys.argv[1], str(int(sys.argv[2]) + 1)])\n"
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import os\n\
         import shlex\n\
         import subprocess\n\
         import sys\n\
         \n\
         boot = sys.modules['_by_boot']\n\
         lock = os.path.join(os.path.dirname(os.path.dirname(boot._RUN)), 'locks', os.path.basename(boot._RUN))\n\
         probe = [sys.executable, '-I', '-c', 'exec(open(\"count.py\").read()); print(held)', lock]\n\
         print('system', flush=True)\n\
         os.system(shlex.join(probe))\n\
         print('inheriting', flush=True)\n\
         subprocess.run(probe, close_fds=False)\n\
         os.execv(sys.executable, [sys.executable, 'again.py', lock, '1'])\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout),
        "system\n0\ninheriting\n0\nexec 1 1\nexec 2 1\nexec 3 1\n",
        "{stderr}"
    );
}

/// `--in-build` ran a program in the staged tree, which there is none of: it is refused before
/// anything runs, naming what a test runner given the project's files does instead
#[test]
fn run_refuses_in_build_naming_what_replaces_it() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "print('ran')\n").unwrap();
    let output = in_place(dir.path(), cache.path())
        .args(["--in-build", "main"])
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stdout.is_empty(), "ran the program:\n{stdout}");
    assert!(
        stderr.contains("`--in-build` is no longer taken")
            && stderr.contains("by run pytest tests/test_x.by"),
        "{stderr}"
    );
}

/// `--in-place` is how a program has always run, and is taken, by `by run` and `by repl`, for
/// the clients that pass it
#[test]
fn run_and_repl_take_in_place_as_what_they_always_do() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "print(__file__)\n").unwrap();
    let main = canonical(&dir.path().join("main.by"));
    for flags in [&[][..], &["--in-place"][..]] {
        let output = in_place(dir.path(), cache.path())
            .args(flags)
            .arg("main")
            .output()
            .expect("failed to spawn by");
        let stderr = output_text(&output.stderr);
        assert!(output.status.success(), "{flags:?}: {stderr}");
        assert_eq!(output_text(&output.stdout).trim(), main, "{flags:?}");
    }
    let (status, stdout, stderr) = repl_in_place_session(
        dir.path(),
        cache.path(),
        "import main\nprint(main.__name__)\n",
        &["--in-place"],
    );
    assert_eq!(status, Some(0), "{stderr}");
    assert_eq!(stdout, format!("{main}\nmain\n"), "{stderr}");
}

/// `by run --in-place --compiled ARGS` in `dir` on `python`, with its run cache in `cache`: what it
/// printed, or `None`, having said why, when this host has no C toolchain
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_compiled(dir: &Path, cache: &Path, python: &str, args: &[&str]) -> Option<String> {
    let output = in_place(dir, cache)
        .args(["--compiled", "--python", python])
        .args(args)
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    if stderr.contains("C toolchain") || stderr.contains("no working C compiler") {
        eprintln!("skipping: no working C toolchain");
        return None;
    }
    assert!(
        output.status.success(),
        "by run --in-place --compiled failed:\n{stderr}"
    );
    Some(output_text(&output.stdout))
}

/// a program that asks of a module whether it was imported from the extension `--compiled` built
/// of it: whether its loader is the one for an extension, and a method of its class is one the
/// extension made rather than a function python made of a `def`
const IMPORTED_FROM_ITS_EXTENSION: &str = "\
def compiled(module, method) -> bool:
    return type(module.__loader__).__name__ == '_ByExtensionLoader' and type(method).__module__ == 'by'
";

/// with `--compiled`, a module the program imports is the extension built of it, which the run
/// cache keeps: its `__file__` and its spec's origin are the `.by` in the project, in the program
/// and in a python it starts. the module that runs as `__main__`, which takes a code object, runs
/// its transpile. a second run of the unchanged project imports the extensions the first built,
/// writing nothing into the cache again
#[cfg(unix)]
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_compiled_imports_a_module_from_its_extension() {
    let Some(python) = native_interpreter() else {
        eprintln!("skipping: no interpreter new enough for a native build");
        return;
    };
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("app")).unwrap();
    fs::write(dir.path().join("app/__init__.py"), "").unwrap();
    fs::write(
        dir.path().join("app/calc.by"),
        "class Point:\n    def __init__(self, x: int) -> None:\n        self.x = x\n\n\
         \x20   def norm(self) -> int:\n        return self.x\n\n\n\
         def add(a: int, b: int | None = None) -> int:\n    return a + (b ?? 0)\n",
    )
    .unwrap();
    fs::write(dir.path().join("probe.py"), IMPORTED_FROM_ITS_EXTENSION).unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import subprocess\nimport sys\n\nimport app.calc\nfrom probe import compiled\n\n\
         print(app.calc.add(2, 3), compiled(app.calc, app.calc.Point.norm))\n\
         print(app.calc.__file__ == app.calc.__spec__!.origin, app.calc.__file__)\n\
         print(type(sys.modules['__main__'].__loader__).__name__)\n\
         child = 'import app.calc, probe; print(probe.compiled(app.calc, app.calc.Point.norm))'\n\
         print(subprocess.run([sys.executable, '-c', child], capture_output=True, text=True).stdout, end='')\n",
    )
    .unwrap();
    let calc = canonical(&dir.path().join("app/calc.by"));
    let expected = format!("5 True\nTrue {calc}\n_ByModuleLoader\nTrue\n");

    let Some(stdout) = run_in_place_compiled(dir.path(), cache.path(), &python, &["main"]) else {
        return;
    };
    assert_eq!(stdout, expected);
    let first = cache_entries(cache.path());
    let extensions = first
        .keys()
        .filter(|path| path.starts_with("objects") && path.extension().is_some_and(|x| x == "so"))
        .count();
    assert_eq!(extensions, 1, "{first:?}");

    let stdout = run_in_place_compiled(dir.path(), cache.path(), &python, &["main"]).unwrap();
    assert_eq!(stdout, expected);
    assert_eq!(
        cache_entries(cache.path()),
        first,
        "the second run wrote the cache again"
    );
    assert_eq!(
        sources_below(dir.path()),
        ["app/__init__.py", "app/calc.by", "main.by", "probe.py"]
            .map(PathBuf::from)
            .into(),
        "a compiled run wrote into the project"
    );
}

/// a module is built as the name the program imports it under, which for a script in a
/// subdirectory is its path below the script's directory, so its classes name the module python
/// imported and `pickle` finds them again. imported under another name, by a python the program
/// starts in the project's root, it runs its transpile. a module of a module root is built as its
/// name below the root, which the program has on `sys.path` whatever it runs, and so loads from its
/// extension
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_compiled_builds_a_module_as_the_name_it_is_imported_under() {
    let Some(python) = native_interpreter() else {
        eprintln!("skipping: no interpreter new enough for a native build");
        return;
    };
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"site\"\nversion = \"0\"\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("backend/app")).unwrap();
    fs::write(dir.path().join("backend/app/__init__.py"), "").unwrap();
    fs::write(
        dir.path().join("backend/app/models.by"),
        "class Widget:\n    def size(self) -> int:\n        return 3\n",
    )
    .unwrap();
    fs::write(dir.path().join("shared.by"), "NAME = 'shared'\n").unwrap();
    fs::write(
        dir.path().join("backend/probe.py"),
        IMPORTED_FROM_ITS_EXTENSION,
    )
    .unwrap();
    fs::write(
        dir.path().join("backend/manage.py"),
        "import os\nimport pickle\nimport subprocess\nimport sys\n\nimport app.models\nfrom probe import compiled\n\n\
         widget = pickle.loads(pickle.dumps(app.models.Widget()))\n\
         print(app.models.Widget.__module__, compiled(app.models, app.models.Widget.size), widget.size())\n\
         root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))\n\
         child = 'import backend.app.models as m; print(m.Widget.__module__, type(m.__loader__).__name__)'\n\
         print(subprocess.run([sys.executable, '-c', child], capture_output=True, text=True, cwd=root).stdout, end='')\n\
         sys.path.append(root)\n\
         import shared\n\
         print(shared.NAME, type(shared.__loader__).__name__)\n",
    )
    .unwrap();

    let Some(stdout) =
        run_in_place_compiled(dir.path(), cache.path(), &python, &["backend/manage.py"])
    else {
        return;
    };
    assert_eq!(
        stdout,
        "app.models True 3\nbackend.app.models _ByModuleLoader\nshared _ByExtensionLoader\n"
    );
}

/// a module saved while the program runs is imported again from its transpile, which `by`
/// transpiles again as it is reloaded: the extension was built of what the module held. the next
/// run builds the extension of what it holds then
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_compiled_runs_a_module_saved_since_from_its_transpile() {
    let Some(python) = native_interpreter() else {
        eprintln!("skipping: no interpreter new enough for a native build");
        return;
    };
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("calc.by"),
        "class Box:\n    def side(self) -> int:\n        return 1\n\n\ndef square(x: int) -> int:\n    return x * x\n",
    )
    .unwrap();
    fs::write(dir.path().join("probe.py"), IMPORTED_FROM_ITS_EXTENSION).unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import importlib\nimport pathlib\nimport sys\n\nimport calc\nfrom probe import compiled\n\n\
         print(calc.square(3), compiled(calc, calc.Box.side))\n\
         if sys.argv[1:] == ['save']:\n\
         \x20   path = pathlib.Path(calc.__file__ ?? '')\n\
         \x20   path.write_text(path.read_text().replace('x * x', 'x * x + 1'))\n\
         \x20   importlib.reload(calc)\n\
         \x20   print(calc.square(3), compiled(calc, calc.Box.side))\n",
    )
    .unwrap();

    let Some(stdout) = run_in_place_compiled(dir.path(), cache.path(), &python, &["main", "save"])
    else {
        return;
    };
    assert_eq!(stdout, "9 True\n10 False\n");
    let stdout = run_in_place_compiled(dir.path(), cache.path(), &python, &["main"]).unwrap();
    assert_eq!(stdout, "10 True\n");
}

/// the project the pytest runs in place run: `pytest_project`'s, with a test module of a test
/// that passes, asking for a fixture of the `conftest.by` beside it, and a test that fails at line
/// 10. `None`, having said why, when the interpreter cannot import pytest
fn in_place_pytest_project(dir: &Path) -> Option<String> {
    let python = pytest_project(dir)?;
    fs::write(
        dir.join("tests/conftest.by"),
        "import pytest\n\n\n@pytest.fixture\ndef base() -> int:\n    let value = 1\n    return value\n",
    )
    .unwrap();
    fs::write(
        dir.join("tests/test_calc.by"),
        "from pkg.calc import add\n\n\ndef test_add(base: int):\n    assert add(base, 2) == 3\n\n\ndef test_sum():\n    let total = add(1, 2)\n    assert total == 4\n",
    )
    .unwrap();
    Some(python)
}

/// `--doctest-modules` collects the doctests of a `.by` module as pytest collects a `.py`
/// module's, and a package whose initializer is an `__init__.by` runs the `setup_module` in it
/// before its tests, as one with an `__init__.py` does
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_pytest_collects_doctests_and_runs_a_package_s_setup() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    fs::create_dir_all(dir.path().join("pkg")).unwrap();
    fs::write(
        dir.path().join("pkg/__init__.by"),
        "import os\n\n\ndef setup_module() -> None:\n    os.environ[\"SET_UP\"] = \"yes\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("pkg/test_set_up.by"),
        "import os\n\n\ndef test_set_up():\n    assert os.environ.get(\"SET_UP\") == \"yes\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("pkg/doubling.by"),
        "def double(x: int) -> int:\n    \"\"\"\n    >>> double(2)\n    4\n    \"\"\"\n    return x * 2\n",
    )
    .unwrap();

    for mode in ["prepend", "importlib"] {
        let (status, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[],
            &[
                "--doctest-modules",
                "-q",
                "-p",
                "no:cacheprovider",
                &format!("--import-mode={mode}"),
                "pkg",
            ],
        );
        assert_eq!(status, Some(0), "{mode}: {stdout}");
        assert!(stdout.contains("2 passed"), "{mode}: {stdout}");
    }
}

/// in each of pytest's import modes, a test module imports the packages holding it out of their
/// `__init__.by`, as it imports them out of an `__init__.py`: pytest imports them itself under
/// `--import-mode=importlib`, and runs a package's `setup_module` before its tests
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_pytest_imports_the_packages_holding_a_test_module_in_each_import_mode() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    fs::create_dir_all(dir.path().join("pkg/sub")).unwrap();
    fs::write(dir.path().join("pkg/__init__.by"), "X = 1\n").unwrap();
    fs::write(
        dir.path().join("pkg/sub/__init__.by"),
        "import os\n\n\ndef setup_module() -> None:\n    os.environ[\"SET_UP\"] = \"yes\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("pkg/sub/test_set_up.by"),
        "import os\nimport sys\n\nimport pkg\n\n\ndef test_set_up():\n    \
         assert os.environ.get(\"SET_UP\") == \"yes\"\n    assert pkg.X == 1\n    \
         assert hasattr(sys.modules[\"pkg.sub\"], \"setup_module\")\n",
    )
    .unwrap();

    for mode in ["prepend", "append", "importlib"] {
        let (status, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[],
            &[
                "-q",
                "-p",
                "no:cacheprovider",
                &format!("--import-mode={mode}"),
                "pkg",
            ],
        );
        assert_eq!(status, Some(0), "{mode}: {stdout}");
        assert!(stdout.contains("1 passed"), "{mode}: {stdout}");
    }
}

/// pytest's report of an error of a run of by's is the one pytest alone makes of it: the frames
/// of by's pytest plugin, which a test module is imported, a `conftest` is loaded and a package's
/// `setup_module` is run through, are left out, as pytest leaves out a frame that sets
/// `__tracebackhide__`, and pytest takes them for its own where it leaves out its own, as it
/// starts a report of a `conftest` it refuses or cannot import after them
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_pytest_reports_an_error_as_pytest_alone_does() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    for (path, text) in [
        (
            "tests/test_import.py",
            "import missing_module_of_the_frames_test\n",
        ),
        ("tests/test_syntax.py", "def test_x(:\n    pass\n"),
        (
            "tests/test_raise.py",
            "raise ValueError(\"the module raises\")\n",
        ),
        (
            "tests/refused/conftest.py",
            "def pytest_collection_modifyitems(not_a_hook_argument):\n    pass\n",
        ),
        ("tests/refused/test_refused.py", "def test_r():\n    pass\n"),
        (
            "tests/broken/conftest.py",
            "raise ImportError(\"the conftest is broken\")\n",
        ),
        ("tests/broken/test_broken.py", "def test_b():\n    pass\n"),
    ] {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    for mode in ["prepend", "importlib"] {
        let args = [
            "-q",
            "-p",
            "no:cacheprovider",
            "--continue-on-collection-errors",
            &format!("--import-mode={mode}"),
        ];
        let (status, stdout) = in_place_pytest(dir.path(), cache.path(), &python, &[], &args);
        assert_eq!(status, Some(1), "{mode}: {stdout}");
        let alone = Command::new(&python)
            .args(["-m", "pytest"])
            .args(args)
            .current_dir(dir.path())
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .output()
            .expect("python runs");
        let alone = output_text(&alone.stdout);
        let reported = errors_reported(&stdout);
        for error in [
            "ModuleNotFoundError: No module named 'missing_module_of_the_frames_test'",
            "SyntaxError: ",
            "ValueError: the module raises",
            "not_a_hook_argument",
            "ImportError: the conftest is broken",
        ] {
            assert!(reported.contains(error), "{mode}: {error}: {stdout}");
        }
        assert_eq!(reported, errors_reported(&alone), "{mode}");
    }
}

/// what pytest's report of a run's errors and failures says, between its `ERRORS` or `FAILURES`
/// heading and its short test summary
fn errors_reported(output: &str) -> String {
    let mut reported = String::new();
    let mut within = false;
    for line in output.lines() {
        let heading = line.trim_matches('=').trim();
        if line.starts_with('=') && matches!(heading, "ERRORS" | "FAILURES") {
            within = true;
        } else if line.starts_with('=') && heading == "short test summary info" {
            within = false;
        }
        if within {
            reported.push_str(line);
            reported.push('\n');
        }
    }
    reported
}

/// pytest's report of an error of a `.by` module leaves out the frames of by's pytest plugin, which
/// a package's `setup_module` is run through and a `.by` module is collected through, by a
/// `conftest`'s `pytest_pycollect_makemodule`
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_pytest_reports_an_error_of_a_by_module_without_by_s_frames() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    for (path, text) in [
        (
            "pkg/__init__.by",
            "def setup_module() -> None:\n    raise RuntimeError(\"the package's setup failed\")\n",
        ),
        ("pkg/test_set_up.by", "def test_set_up():\n    pass\n"),
        (
            "made/conftest.py",
            "def pytest_pycollect_makemodule(module_path, parent):\n    \
                 raise RuntimeError(\"the module is not made\")\n",
        ),
        ("made/test_made.by", "def test_m():\n    pass\n"),
    ] {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    for mode in ["prepend", "importlib"] {
        let (status, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[],
            &[
                "-q",
                "-p",
                "no:cacheprovider",
                "--continue-on-collection-errors",
                &format!("--import-mode={mode}"),
            ],
        );
        assert_eq!(status, Some(1), "{mode}: {stdout}");
        for reported in [
            "RuntimeError: the package's setup failed",
            "RuntimeError: the module is not made",
        ] {
            assert!(stdout.contains(reported), "{mode}: {reported}: {stdout}");
        }
        assert!(!stdout.contains("_by_pytest.py"), "{mode}: {stdout}");
    }
}

/// `-p no:doctest` leaves pytest's doctest plugin out, and with it the doctests of the `.by`
/// modules, whose collection is by's: the tests run as they do without it
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_pytest_runs_without_its_doctest_plugin() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    fs::write(
        dir.path().join("doubling.by"),
        "def double(x: int) -> int:\n    \"\"\"\n    >>> double(2)\n    5\n    \"\"\"\n    return x * 2\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("test_doubling.by"),
        "from doubling import double\n\n\ndef test_double():\n    assert double(2) == 4\n",
    )
    .unwrap();

    let (status, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[],
        &["-q", "-p", "no:cacheprovider", "-p", "no:doctest"],
    );
    assert_eq!(status, Some(0), "{stdout}");
    assert!(stdout.contains("1 passed"), "{stdout}");
}

/// a doctest of a `.by` module that fails is reported at the `.by` line of its example: in a
/// dedented docstring, whose value starts on the line after its quotes, with a blank first line
/// or not, after a `\` continuing its quotes' line, and on the line of a line break written as
/// an escape
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_pytest_reports_a_failing_doctest_at_the_line_of_its_example() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    fs::write(
        dir.path().join("doubling.by"),
        "\"\"\"\n>>> 1 + 1\n3\n\"\"\"\n\n\ndef double(x: int) -> int:\n    \"\"\"\n    >>> double(2)\n    5\n    \"\"\"\n    return x * 2\n\n\n\
         def blank() -> None:\n    \"\"\"\n\n    >>> 1\n    2\n    \"\"\"\n\n\n\
         def continued() -> None:\n    \"\"\"\\\n    >>> 1\n    2\n    \"\"\"\n\n\n\
         def escaped() -> None:\n    \"\\n>>> 1\\n2\"\n",
    )
    .unwrap();

    let (status, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[],
        &[
            "--doctest-modules",
            "-q",
            "-p",
            "no:cacheprovider",
            "doubling.by",
        ],
    );
    assert_eq!(status, Some(1), "{stdout}");
    let file = canonical(&dir.path().join("doubling.by"));
    assert!(
        [2, 9, 18, 25, 31]
            .iter()
            .all(|line| stdout.contains(&format!("{file}:{line}: DocTestFailure"))),
        "{stdout}"
    );
}

/// pytest older than the one by's plugin takes part in collecting a directory with is refused,
/// saying which it needs, rather than failing inside pytest: as it loads the plugin, before it
/// registers any hook of it, which an older pytest reads by older hook specifications and fails
/// on. a plugin named with `-p`, which pytest loads ahead of the plugins installed, says it is an
/// older pytest, and fails the run should by's plugin be registered
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_pytest_refuses_a_pytest_older_than_it_runs() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    fs::write(
        dir.path().join("older.py"),
        "import pytest\n\n\
         pytest.version_tuple = (7, 4, 4)\n\
         pytest.__version__ = '7.4.4'\n\n\n\
         def pytest_plugin_registered(plugin, manager):\n    \
             if manager.get_name(plugin) == 'by':\n        \
                 raise AssertionError('registered by\\'s plugin')\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("test_x.by"),
        "def test_x() -> None:\n    assert True\n",
    )
    .unwrap();

    let output = in_place(dir.path(), cache.path())
        .args([
            "--python",
            &python,
            "pytest",
            "-q",
            "-p",
            "no:cacheprovider",
            "-p",
            "older",
        ])
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(4), "{stderr}");
    assert!(
        stderr.contains("`by run` runs pytest 8.0 or later, and this is pytest 7.4.4"),
        "{stderr}"
    );
}

/// `by run --in-place --python PYTHON pytest ARGS` in `dir`, with `env` set: its exit status and
/// standard output. `CI` and `BUILD_NUMBER` are taken out of the environment unless `env` sets
/// them, as pytest explains a comparison in full on CI, which it says it is by either
fn in_place_pytest(
    dir: &Path,
    cache: &Path,
    python: &str,
    env: &[(&str, &str)],
    args: &[&str],
) -> (Option<i32>, String) {
    let output = in_place(dir, cache)
        .env_remove("CI")
        .env_remove("BUILD_NUMBER")
        .envs(env.iter().copied())
        .args(["--python", python, "pytest"])
        .args(args)
        .output()
        .expect("failed to spawn by");
    (output.status.code(), output_text(&output.stdout))
}

/// pytest collects a `.by` test module where it is, under its `.by` path, which is its node id,
/// and rewrites its assertions: a failure is reported at the `.by` line, explained. its cache is
/// the project's, so a second run with `--lf` runs only what failed in the first
#[test]
fn run_in_place_pytest_reruns_the_last_failure_by_its_by_node_id() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };

    let (code, first) = in_place_pytest(dir.path(), cache.path(), &python, &[], &[]);
    assert_eq!(code, Some(1), "{first}");
    assert!(
        first.contains("FAILED tests/test_calc.by::test_sum - assert 3 == 4")
            && first.contains("1 failed, 1 passed"),
        "{first}"
    );
    assert!(
        first.contains(&format!(
            "{}:10: AssertionError",
            Path::new("tests").join("test_calc.by").display()
        )) && first.contains(">       assert total == 4"),
        "the failure is not reported at its `.by` line:\n{first}"
    );
    let last_failed = fs::read_to_string(dir.path().join(".pytest_cache/v/cache/lastfailed"))
        .unwrap_or_else(|error| panic!("no cache in the project ({error}):\n{first}"));
    assert!(
        last_failed.contains("\"tests/test_calc.by::test_sum\": true"),
        "{last_failed}"
    );

    let (code, second) = in_place_pytest(dir.path(), cache.path(), &python, &[], &["--lf"]);
    assert_eq!(code, Some(1), "{second}");
    assert!(
        second.contains("collected 1 item")
            && second.contains("run-last-failure: rerun previous 1 failure")
            && second.contains("FAILED tests/test_calc.by::test_sum")
            && second.contains("= 1 failed in "),
        "the second run did not run only the failure:\n{second}"
    );
}

/// a test is named on pytest's command line by its node id, which is its `.by` path
#[test]
fn run_in_place_pytest_runs_a_test_named_by_its_by_path() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };

    let (code, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[],
        &["-p", "no:cacheprovider", "tests/test_calc.by::test_add"],
    );
    assert_eq!(code, Some(0), "{stdout}");
    assert!(
        stdout.contains("collected 1 item") && stdout.contains("1 passed"),
        "{stdout}"
    );
}

/// pytest imports a test module and a `conftest` by the name its packages give it, and a
/// directory the program imports as a package — one the checker reads as a package without an
/// `__init__` — is one to it too, as it is in a build, which writes one there. a `conftest.by`
/// is loaded as a `conftest.py` is, and its fixtures are for the tests in its directory and below
#[test]
fn run_in_place_pytest_imports_a_test_module_by_its_name_in_the_program() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    let mut configuration = fs::read_to_string(dir.path().join("pyproject.toml")).unwrap();
    configuration.push_str("package-roots = [\".\"]\n");
    fs::write(dir.path().join("pyproject.toml"), configuration).unwrap();
    fs::create_dir_all(dir.path().join("tests/sub")).unwrap();
    fs::create_dir_all(dir.path().join("tests/plain")).unwrap();
    fs::write(
        dir.path().join("tests/test_names.by"),
        "def test_name(base: int):\n    assert (__name__, base) == (\"tests.test_names\", 1)\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/sub/conftest.by"),
        "import pytest\n\n\n@pytest.fixture\ndef base() -> int:\n    return 2\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/sub/test_sub.by"),
        "def test_overridden(base: int):\n    assert (__name__, base) == (\"tests.sub.test_sub\", 2)\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/plain/conftest.py"),
        "import pytest\n\n\n@pytest.fixture\ndef plain():\n    return 3\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/plain/test_plain.by"),
        "def test_beside_a_py_conftest(base: int, plain: int):\n    assert (__name__, base, plain) == (\"tests.plain.test_plain\", 1, 3)\n",
    )
    .unwrap();

    let (code, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[],
        &[
            "-p",
            "no:cacheprovider",
            "tests/test_names.by",
            "tests/sub",
            "tests/plain",
        ],
    );
    assert_eq!(code, Some(0), "{stdout}");
    assert!(stdout.contains("3 passed"), "{stdout}");
}

/// a test module that fails as it is imported is reported as `by run` reports an error: from
/// the line of the `.by` that failed, with none of what ran before it
#[test]
fn run_in_place_pytest_reports_an_error_importing_a_test_module_at_the_by_line() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/test_broken.by"),
        "from pkg.calc import add\n\nlet total = add(1, 2)\nraise RuntimeError(f\"broken at {total}\")\n",
    )
    .unwrap();
    let project = dunce::canonicalize(dir.path()).unwrap();

    let (code, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[],
        &["-p", "no:cacheprovider", "tests/test_broken.by"],
    );
    assert_eq!(code, Some(2), "{stdout}");
    let traceback = format!(
        "Traceback (most recent call last):\n  File \"{}\", line 4, in <module>\n    raise RuntimeError(f\"broken at {{total}}\")\nRuntimeError: broken at 3\n",
        project.join("tests").join("test_broken.by").display()
    );
    assert!(
        stdout.contains(&traceback),
        "the error is not reported from its `.by` line alone:\n{stdout}"
    );
}

/// a service message a run wrote: its kind, and its attributes, unescaped
struct ServiceMessage {
    kind: String,
    attributes: BTreeMap<String, String>,
}

impl ServiceMessage {
    fn get(&self, attribute: &str) -> Option<&str> {
        self.attributes.get(attribute).map(String::as_str)
    }
}

/// the messages a run wrote, having checked what an IDE builds a tree by: each message of a test or
/// a suite has its name and id, each id is started once, in what is open, a test in a suite and a
/// subtest in its test, and what is finished was open with nothing open in it
fn service_messages(stdout: &str) -> Vec<ServiceMessage> {
    let messages: Vec<ServiceMessage> = stdout
        .split("##teamcity[")
        .skip(1)
        .map(|message| {
            let text = message.lines().next().unwrap_or_default();
            let text = text.strip_suffix(']').unwrap_or(text);
            let (kind, mut rest) = text.split_once(' ').unwrap_or((text, ""));
            let mut attributes = BTreeMap::new();
            while let Some((key, value)) = rest.split_once("='") {
                let mut read = String::new();
                let mut characters = value.char_indices();
                let mut end = value.len();
                while let Some((at, character)) = characters.next() {
                    match character {
                        '\'' => {
                            end = at + 1;
                            break;
                        }
                        '|' => match characters.next() {
                            Some((_, 'n')) => read.push('\n'),
                            Some((_, 'r')) => read.push('\r'),
                            Some((_, '0')) => {
                                let code: String = characters
                                    .by_ref()
                                    .take("x0000".len())
                                    .skip("x".len())
                                    .map(|(_, digit)| digit)
                                    .collect();
                                read.extend(
                                    u32::from_str_radix(&code, 16).ok().and_then(char::from_u32),
                                );
                            }
                            Some((_, escaped)) => read.push(escaped),
                            None => {}
                        },
                        _ => read.push(character),
                    }
                }
                attributes.insert(key.trim().to_owned(), read);
                rest = &value[end..];
            }
            ServiceMessage {
                kind: kind.to_owned(),
                attributes,
            }
        })
        .collect();

    let mut seen = BTreeSet::from(["0"]);
    // each suite and test that is open, by its id: what it is in, and whether it is a suite
    let mut open: BTreeMap<&str, (&str, bool)> = BTreeMap::new();
    for message in &messages {
        if matches!(message.kind.as_str(), "enteredTheMatrix" | "testCount") {
            continue;
        }
        let (Some(id), Some(_)) = (message.get("nodeId"), message.get("name")) else {
            panic!("a {} of nothing:\n{stdout}", message.kind);
        };
        if message.kind.ends_with("Started") {
            let parent = message.get("parentNodeId").unwrap_or_default();
            assert!(seen.insert(id), "{id} started again:\n{stdout}");
            // a subtest is in its test, and anything else in a suite
            let in_suite = message.get("subtest") != Some("true");
            assert!(
                (parent == "0" && in_suite)
                    || open
                        .get(parent)
                        .is_some_and(|(_, suite)| *suite == in_suite),
                "{id} started in {parent}, which is not open, or not what it can be in:\n{stdout}"
            );
            open.insert(id, (parent, message.kind == "testSuiteStarted"));
        } else {
            assert!(
                open.contains_key(id),
                "a {} of {id}, which is not open:\n{stdout}",
                message.kind
            );
            if message.kind.ends_with("Finished") {
                open.remove(id);
                assert!(
                    open.values().all(|(parent, _)| *parent != id),
                    "{id} finished with something open in it:\n{stdout}"
                );
            }
        }
    }
    messages
}

/// the ids the messages of `kind` are of, in the order they were written
fn ids<'a>(messages: &'a [ServiceMessage], kind: &str) -> Vec<&'a str> {
    messages
        .iter()
        .filter(|message| message.kind == kind)
        .filter_map(|message| message.get("nodeId"))
        .collect()
}

/// the message of `kind` of the test or suite `id`
fn message_of<'a>(messages: &'a [ServiceMessage], kind: &str, id: &str) -> &'a ServiceMessage {
    messages
        .iter()
        .find(|message| message.kind == kind && message.get("nodeId") == Some(id))
        .unwrap_or_else(|| panic!("no {kind} of {id}, of {:?}", ids(messages, kind)))
}

/// with `BY_TEST_REPORTER=teamcity` a run in place is reported as a staged one is, each test
/// carrying its node id, which is its `.by` path
#[test]
fn run_in_place_pytest_reports_teamcity_messages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    let project = dunce::canonicalize(dir.path()).unwrap();
    let url = format!(
        "file://{}",
        project.join("tests").join("test_calc.by").display()
    );

    let (_, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
        &["-p", "no:cacheprovider"],
    );
    let messages = service_messages(&stdout);
    for message in [
        format!(
            "##teamcity[testSuiteStarted name='tests/test_calc.by' nodeId='tests/test_calc.by' parentNodeId='0' locationHint='{url}']\n"
        ),
        format!(
            "##teamcity[testStarted name='test_add' nodeId='tests/test_calc.by::test_add' parentNodeId='tests/test_calc.by' locationHint='{url}:4' metainfo='tests/test_calc.by::test_add' captureStandardOutput='false']\n"
        ),
    ] {
        assert!(stdout.contains(&message), "no `{message}`:\n{stdout}");
    }
    let failed = message_of(&messages, "testFailed", "tests/test_calc.by::test_sum");
    assert_eq!(failed.get("message"), Some("assert 3 == 4"));
    assert_eq!(
        (failed.get("actual"), failed.get("expected")),
        (Some("3"), Some("4"))
    );
}

/// the arguments of a reported run of `files`: with and without `-v`, in the pytest `by run`
/// starts and, where pytest-xdist can be imported, in two of its workers
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn reported_runs<'a>(python: &str, files: &[&'a str]) -> Vec<Vec<&'a str>> {
    let mut runs = vec![];
    let workers: &[&[&str]] = if imports(python, "xdist") {
        &[&[], &["-n", "2"]]
    } else {
        eprintln!("skipping the workers: {python} cannot import xdist");
        &[&[]]
    };
    for verbose in [&[][..], &["-v"]] {
        for workers in workers {
            let mut run = vec!["-p", "no:cacheprovider"];
            run.extend(verbose.iter().chain(workers.iter()).chain(files));
            runs.push(run);
        }
    }
    runs
}

/// a test whose fixture failed is sent as an error, one expected to fail is sent as what pytest
/// counts it as, and a test that failed and then failed tearing down is sent as its failure, with
/// what it raised tearing down after it
#[test]
fn run_in_place_pytest_reports_each_outcome_in_teamcity_messages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/test_outcomes.py"),
        "import pytest\n\n\n\
         @pytest.fixture\ndef broken():\n    raise RuntimeError(\"db down\")\n\n\n\
         @pytest.fixture\ndef cleanup():\n    yield\n    raise OSError(\"cleanup failed\")\n\n\n\
         def test_setup_error(broken):\n    pass\n\n\n\
         def test_teardown_error(cleanup):\n    pass\n\n\n\
         def test_both(cleanup):\n    assert 1 == 2\n\n\n\
         @pytest.mark.xfail(reason=\"known bug\")\ndef test_xfail():\n    assert 1 == 2\n\n\n\
         @pytest.mark.xfail(reason=\"flaky\")\ndef test_xpass():\n    pass\n\n\n\
         @pytest.mark.xfail(reason=\"fixed\", strict=True)\ndef test_strict():\n    pass\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/test_uncollectable.py"),
        "import a_module_there_is_none_of\n",
    )
    .unwrap();
    let test = |name: &str| format!("tests/test_outcomes.py::{name}");

    for args in reported_runs(
        &python,
        &[
            "--continue-on-collection-errors",
            "tests/test_outcomes.py",
            "tests/test_uncollectable.py",
        ],
    ) {
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
            &args,
        );
        assert_eq!(code, Some(1), "{args:?}: {stdout}");
        let messages = service_messages(&stdout);
        for (id, message) in [
            (
                test("test_setup_error"),
                "error at setup: RuntimeError: db down",
            ),
            (
                test("test_teardown_error"),
                "error at teardown: OSError: cleanup failed",
            ),
            // the last line of what pytest wrote of it
            (
                "tests/test_uncollectable.py".to_owned(),
                "E   ModuleNotFoundError: No module named 'a_module_there_is_none_of'",
            ),
        ] {
            let failed = message_of(&messages, "testFailed", &id);
            assert_eq!(
                (
                    failed.get("message"),
                    failed.get("error"),
                    failed.get("outcome")
                ),
                (Some(message), Some("true"), Some("error")),
                "{args:?}: {stdout}"
            );
        }
        // one failure, the call's, and the error of the teardown after it under pytest's heading
        let both = message_of(&messages, "testFailed", &test("test_both"));
        assert_eq!(
            (
                both.get("message"),
                both.get("error"),
                both.get("outcome"),
                both.get("actual"),
                both.get("expected")
            ),
            (Some("assert 1 == 2"), None, None, Some("1"), Some("2")),
            "{args:?}: {stdout}"
        );
        let details = both.get("details").unwrap_or_default();
        let (call, teardown) = details
            .split_once("\n\n_____ ERROR at teardown of test_both _____\n\n")
            .unwrap_or_else(|| panic!("{args:?}: no teardown heading in {details:?}"));
        assert!(
            call.contains("assert 1 == 2") && teardown.contains("OSError: cleanup failed"),
            "{args:?}: {details}"
        );
        assert_eq!(
            ids(&messages, "testFailed")
                .iter()
                .filter(|id| id.ends_with("test_both"))
                .count(),
            1,
            "{args:?}: {stdout}"
        );
        let xfail = message_of(&messages, "testIgnored", &test("test_xfail"));
        assert_eq!(
            (xfail.get("message"), xfail.get("outcome")),
            (Some("expected failure: known bug"), Some("xfailed")),
            "{args:?}: {stdout}"
        );
        let xpass = message_of(&messages, "testFinished", &test("test_xpass"));
        assert_eq!(
            (xpass.get("outcome"), xpass.get("message")),
            (Some("xpassed"), Some("flaky")),
            "{args:?}: {stdout}"
        );
        for kind in ["testFailed", "testIgnored", "testStdOut"] {
            assert!(
                !ids(&messages, kind).contains(&&*test("test_xpass")),
                "{args:?}: {stdout}"
            );
        }
        let strict = message_of(&messages, "testFailed", &test("test_strict"));
        assert_eq!(
            (
                strict.get("message"),
                strict.get("error"),
                strict.get("outcome"),
                strict.get("details")
            ),
            (Some("XPASS(strict) fixed"), None, Some("xpassed"), None),
            "{args:?}: {stdout}"
        );
    }
}

/// what a run wrote outside its messages, having checked that none of it was written while a test
/// was running, which would be the test's output, and that each message is on a line of its own
fn root_output(stdout: &str, args: &[&str]) -> String {
    let mut running = 0usize;
    let mut root = String::new();
    for line in stdout.lines() {
        if let Some(message) = line.strip_prefix("##teamcity[") {
            if message.starts_with("testStarted ") {
                running += 1;
            } else if message.starts_with("testFinished ") {
                running -= 1;
            }
        } else {
            assert!(
                running == 0 && !line.contains("##teamcity["),
                "{args:?}: {line:?} in a test's output, or before a message:\n{stdout}"
            );
            root.push_str(line);
            root.push('\n');
        }
    }
    root
}

/// what pytest captured of a test, other than its output, and the warnings it raised, are sent with
/// it, each under pytest's heading of it, and pytest's terminal report is left with what is of no
/// test: its header, the warnings of none, and the counts. nothing pytest writes is in a test's
/// output, with `-v` or without
#[test]
fn run_in_place_pytest_leaves_each_test_s_report_to_its_teamcity_messages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/test_output.py"),
        "import logging\nimport warnings\n\nwarnings.warn(\"at import\", UserWarning)\n\n\n\
         def test_logs():\n    logging.getLogger(\"app\").warning(\"cache miss\")\n    assert 1 == 2\n\n\n\
         def test_warns():\n    warnings.warn(\"deprecated thing\", DeprecationWarning)\n",
    )
    .unwrap();
    let test = |name: &str| format!("tests/test_output.py::{name}");

    for args in reported_runs(&python, &["tests/test_output.py"]) {
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
            &args,
        );
        assert_eq!(code, Some(1), "{args:?}: {stdout}");
        let messages = service_messages(&stdout);
        let logged = message_of(&messages, "testStdErr", &test("test_logs"));
        assert_eq!(
            logged.get("out"),
            Some("----- Captured log call -----\nWARNING  app:test_output.py:8 cache miss\n"),
            "{args:?}: {stdout}"
        );
        let warned = message_of(&messages, "testStdErr", &test("test_warns"))
            .get("out")
            .unwrap_or_default();
        assert!(
            warned.starts_with("----- warnings -----\n")
                && warned.contains("DeprecationWarning: deprecated thing\n"),
            "{args:?}: {stdout}"
        );

        let root = root_output(&stdout, &args);
        for reported in [
            "test session starts",
            "warnings summary",
            "UserWarning: at import",
            "1 failed, 1 passed, ",
        ] {
            assert!(
                root.contains(reported),
                "{args:?}: no {reported:?} in:\n{root}"
            );
        }
        for of_a_test in [
            "FAILURES",
            "short test summary info",
            "cache miss",
            "deprecated thing",
            "PASSED",
            "test_output.py::test_",
        ] {
            assert!(
                !root.contains(of_a_test),
                "{args:?}: {of_a_test:?} in:\n{root}"
            );
        }
    }
}

/// a subtest, of pytest's `subtests` or of unittest's `subTest`, is a test of its own in its
/// test, at its test's line, named as pytest names it, and a test a subtest of which failed has
/// failed, as pytest 9 fails it, whichever ran its subtests
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_pytest_reports_subtests_in_their_test_in_teamcity_messages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    // pytest's own, from pytest 9, or pytest-subtests'
    if !imports(&python, "_pytest.subtests") && !imports(&python, "pytest_subtests") {
        eprintln!("skipping: {python} has no subtests");
        return;
    }
    fs::write(
        dir.path().join("tests/test_sub.py"),
        "def test_sub(subtests):\n    for i in range(3):\n        with subtests.test(msg=\"item\", i=i):\n            print(\"in\", i)\n            assert i != 1\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/test_unit_sub.py"),
        "import unittest\n\n\nclass TestUnit(unittest.TestCase):\n    def test_sub(self):\n        for i in range(2):\n            with self.subTest(i=i):\n                self.assertNotEqual(i, 1)\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/test_bare_sub.py"),
        "def test_bare(subtests):\n    with subtests.test():\n        pass\n",
    )
    .unwrap();
    let parent = "tests/test_sub.py::test_sub";
    let unit = "tests/test_unit_sub.py::TestUnit::test_sub";
    let subtests_of = |messages: &[ServiceMessage], parent: &str| -> Vec<String> {
        messages
            .iter()
            .filter(|message| {
                message.kind == "testStarted" && message.get("parentNodeId") == Some(parent)
            })
            .filter_map(|message| message.get("nodeId").map(str::to_owned))
            .collect()
    };

    let files = [
        "tests/test_sub.py",
        "tests/test_unit_sub.py",
        "tests/test_bare_sub.py",
    ];
    for args in reported_runs(&python, &files) {
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
            &args,
        );
        assert_eq!(code, Some(1), "{args:?}: {stdout}");
        let messages = service_messages(&stdout);
        let location = message_of(&messages, "testStarted", parent).get("locationHint");
        let subtests: Vec<&ServiceMessage> = messages
            .iter()
            .filter(|message| {
                message.kind == "testStarted" && message.get("parentNodeId") == Some(parent)
            })
            .collect();
        assert_eq!(subtests.len(), 3, "{args:?}: {stdout}");
        for (index, subtest) in subtests.iter().enumerate() {
            assert_eq!(
                (
                    subtest.get("subtest"),
                    subtest.get("parentNodeId"),
                    subtest.get("locationHint"),
                    subtest.get("metainfo")
                ),
                (Some("true"), Some(parent), location, None),
                "{args:?}: {stdout}"
            );
            let name = subtest.get("name").unwrap_or_default();
            // a pytest-xdist worker sends what a subtest is given written as python writes it
            assert!(
                name == format!("[item] (i={index})") || name == format!("[item] (i='{index}')"),
                "{args:?}: {name}"
            );
            let id = subtest.get("nodeId").unwrap_or_default();
            let said = message_of(&messages, "testStdOut", id);
            assert_eq!(
                said.get("out"),
                Some(&*format!("in {index}\n")),
                "{args:?}: {stdout}"
            );
            assert_eq!(
                ids(&messages, "testFailed").contains(&id),
                index == 1,
                "{args:?}: {stdout}"
            );
        }
        let failed = subtests[1].get("nodeId").unwrap_or_default();
        assert_eq!(
            message_of(&messages, "testFailed", failed).get("message"),
            Some("assert 1 != 1"),
            "{args:?}: {stdout}"
        );
        // a subtest given nothing
        let bare = subtests_of(&messages, "tests/test_bare_sub.py::test_bare");
        assert_eq!(bare.len(), 1, "{args:?}: {stdout}");
        assert_eq!(
            message_of(&messages, "testStarted", &bare[0]).get("name"),
            Some("<subtest>"),
            "{args:?}: {stdout}"
        );
        let unit_subtests = subtests_of(&messages, unit);
        assert_eq!(unit_subtests.len(), 2, "{args:?}: {stdout}");
        for (index, id) in unit_subtests.iter().enumerate() {
            let started = message_of(&messages, "testStarted", id);
            assert_eq!(started.get("subtest"), Some("true"), "{args:?}: {stdout}");
            let name = started.get("name").unwrap_or_default();
            assert!(
                name == format!("(i={index})") || name == format!("(i='{index}')"),
                "{args:?}: {name}"
            );
            assert_eq!(
                ids(&messages, "testFailed").contains(&id.as_str()),
                index == 1,
                "{args:?}: {stdout}"
            );
        }
        for test in [parent, unit] {
            let failed = message_of(&messages, "testFailed", test);
            assert_eq!(
                (failed.get("message"), failed.get("details")),
                (Some("contains 1 failed subtest"), None),
                "{args:?}: {stdout}"
            );
        }
    }
}

/// the `byTestReport` of the test `id`, its data parsed, having checked that it is the message
/// before the test's `testFinished`
fn test_report(messages: &[ServiceMessage], id: &str, stdout: &str) -> serde_json::Value {
    let finished = messages
        .iter()
        .position(|message| message.kind == "testFinished" && message.get("nodeId") == Some(id))
        .unwrap_or_else(|| panic!("no testFinished of {id}:\n{stdout}"));
    let report = finished
        .checked_sub(1)
        .map(|before| &messages[before])
        .filter(|before| before.kind == "byTestReport" && before.get("nodeId") == Some(id))
        .unwrap_or_else(|| panic!("no byTestReport of {id} before its testFinished:\n{stdout}"));
    let data = report.get("data").unwrap_or_default();
    serde_json::from_str(data).unwrap_or_else(|error| panic!("{error}: {data}"))
}

/// each finished test is sent a `byTestReport` before its `testFinished`, the json an IDE builds
/// its card of the test's failure by: what it came to and in which phase, its parameters, the
/// exception it failed with, what pytest explained of it and the two sides of the `==` it failed,
/// the exceptions chained to it, the frames pytest shows of each, which of them are a library's and
/// which the test's, with the arguments pytest writes of each, and what was captured of the test
#[test]
fn run_in_place_pytest_sends_a_report_of_each_test_in_teamcity_messages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/test_report.py"),
        r#"import json
import logging
import warnings

import pytest


def helper(x):
    raise ValueError(f"bad {x}")


class Bad:
    def __repr__(self):
        raise RuntimeError("no repr")


def check(value):
    assert value is None


@pytest.fixture
def broken():
    raise RuntimeError("db down")


@pytest.fixture
def cleanup():
    yield
    raise OSError("cleanup failed")


def test_dict():
    assert {"a": 1, "b": 2} == {"a": 1, "b": 3}


def test_text():
    assert "one\ntwo\nthree" == "one\n2\nthree"


@pytest.mark.parametrize("n, sq", [(3, 10), (2, 4)])
def test_square(n, sq):
    assert n * n == sq


def test_helper():
    helper(1)


def test_chain():
    try:
        helper(2)
    except ValueError as error:
        raise RuntimeError("wrapped") from error


def test_library():
    json.loads("{")


def test_output():
    print("out")
    logging.getLogger("app").warning("cache miss")
    warnings.warn("old", DeprecationWarning)


def test_bad_repr():
    check(Bad())


def test_setup_error(broken):
    pass


def test_teardown_error(cleanup):
    pass


@pytest.mark.xfail(reason="known bug")
def test_xfail():
    assert 1 == 2


@pytest.mark.xfail(reason="flaky")
def test_xpass():
    pass


@pytest.mark.skip(reason="not here")
def test_skip():
    pass
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/test_frames.by"),
        "def total(a: int, b: int) -> None:\n    let sum = a + b\n    raise ValueError(f\"sum {sum}\")\n\n\ndef test_by():\n    total(1, 2)\n",
    )
    .unwrap();
    let file = "tests/test_report.py";
    let test = |name: &str| format!("{file}::{name}");
    let frame = |line: u32, function: &str, is_test: bool, args: serde_json::Value| {
        serde_json::json!({
            "file": file, "line": line, "function": function, "library": false,
            "test": is_test, "args": args, "locals": {},
        })
    };

    for args in reported_runs(&python, &[file, "tests/test_frames.by"]) {
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
            &args,
        );
        assert_eq!(code, Some(1), "{args:?}: {stdout}");
        let messages = service_messages(&stdout);
        let report = |id: &str| test_report(&messages, id, &stdout);
        assert_eq!(
            ids(&messages, "byTestReport").len(),
            ids(&messages, "testFinished").len(),
            "{args:?}: {stdout}"
        );

        let dict = report(&test("test_dict"));
        assert_eq!(
            (&dict["outcome"], &dict["phase"], &dict["params"]),
            (&"failed".into(), &"call".into(), &serde_json::json!([])),
            "{args:?}: {dict}"
        );
        assert!(dict["durationMs"].is_u64(), "{args:?}: {dict}");
        assert_eq!(
            dict["exception"]["type"], "AssertionError",
            "{args:?}: {dict}"
        );
        // one item a line, as pytest's full diff writes them with `-v`, and as the standard
        // message has them without, of which pytest writes no full diff
        let sides = if args.contains(&"-v") {
            (
                "{\n    'a': 1,\n    'b': 2,\n}",
                "{\n    'a': 1,\n    'b': 3,\n}",
            )
        } else {
            ("{'a': 1, 'b': 2}", "{'a': 1, 'b': 3}")
        };
        assert_eq!(
            dict["exception"]["comparison"],
            serde_json::json!({"op": "==", "left": sides.0, "right": sides.1}),
            "{args:?}: {dict}"
        );
        // a comparison is sent of a failed test where its standard message carries one
        for finished in ids(&messages, "testFailed") {
            let compared = report(finished)["exception"].get("comparison").is_some();
            let standard = messages.iter().any(|message| {
                message.kind == "testFailed"
                    && message.get("nodeId") == Some(finished)
                    && message.get("type") == Some("comparisonFailure")
            });
            assert_eq!(compared, standard, "{args:?}: {finished}: {stdout}");
        }
        assert_eq!(
            dict["frames"],
            serde_json::json!([frame(33, "test_dict", true, serde_json::json!({}))]),
            "{args:?}: {dict}"
        );
        let text = report(&test("test_text"));
        assert_eq!(
            text["exception"]["comparison"],
            serde_json::json!({"op": "==", "left": "one\ntwo\nthree", "right": "one\n2\nthree"}),
            "{args:?}: {text}"
        );

        let square = report(&test("test_square[3-10]"));
        let args_of_square = serde_json::json!({"n": "3", "sq": "10"});
        assert_eq!(
            (&square["params"], &square["paramReprs"]),
            (
                &serde_json::json!([{"names": ["n", "sq"], "id": "3-10"}]),
                &args_of_square
            ),
            "{args:?}: {square}"
        );
        assert_eq!(
            square["exception"],
            serde_json::json!({
                "type": "AssertionError",
                "message": "assert (3 * 3) == 10",
                "explanation": ["assert (3 * 3) == 10"],
                "comparison": {"op": "==", "left": "9", "right": "10"},
            }),
            "{args:?}: {square}"
        );
        assert_eq!(
            square["frames"],
            serde_json::json!([frame(42, "test_square", true, args_of_square)]),
            "{args:?}: {square}"
        );
        let passed = report(&test("test_square[2-4]"));
        assert_eq!(
            passed,
            serde_json::json!({
                "outcome": "passed", "phase": "call", "durationMs": passed["durationMs"],
                "params": [{"names": ["n", "sq"], "id": "2-4"}], "exception": null, "causes": [],
                "frames": [],
                "sections": {"log": [], "warnings": []},
            }),
            "{args:?}: {passed}"
        );

        let helped = report(&test("test_helper"));
        assert_eq!(
            helped["exception"],
            serde_json::json!({
                "type": "ValueError", "message": "bad 1", "explanation": ["ValueError: bad 1"],
            }),
            "{args:?}: {helped}"
        );
        assert_eq!(
            helped["frames"],
            serde_json::json!([
                frame(46, "test_helper", true, serde_json::json!({})),
                frame(9, "helper", false, serde_json::json!({"x": "1"})),
            ]),
            "{args:?}: {helped}"
        );

        let chained = report(&test("test_chain"));
        assert_eq!(
            (&chained["exception"]["type"], &chained["frames"]),
            (
                &"RuntimeError".into(),
                &serde_json::json!([frame(53, "test_chain", true, serde_json::json!({}))])
            ),
            "{args:?}: {chained}"
        );
        assert_eq!(
            chained["causes"],
            serde_json::json!([{
                "type": "ValueError",
                "message": "bad 2",
                "relation": "cause",
                "frames": [
                    frame(51, "test_chain", true, serde_json::json!({})),
                    frame(9, "helper", false, serde_json::json!({"x": "2"})),
                ],
            }]),
            "{args:?}: {chained}"
        );

        let library = report(&test("test_library"));
        let frames = library["frames"].as_array().cloned().unwrap_or_default();
        assert_eq!(
            frames.first(),
            Some(&frame(57, "test_library", true, serde_json::json!({}))),
            "{args:?}: {library}"
        );
        assert!(
            frames.len() > 1
                && frames[1..].iter().all(|frame| frame["library"] == true
                    && frame["test"] == false
                    && Path::new(frame["file"].as_str().unwrap_or_default()).is_absolute()),
            "{args:?}: {library}"
        );

        let output = report(&test("test_output"));
        assert_eq!(
            (&output["outcome"], &output["exception"]),
            (&"passed".into(), &serde_json::Value::Null),
            "{args:?}: {output}"
        );
        assert_eq!(
            output["sections"],
            serde_json::json!({
                "log": [{
                    "level": "WARNING", "logger": "app", "message": "cache miss",
                    "file": file, "line": 62,
                }],
                "warnings": [{
                    "category": "DeprecationWarning", "message": "old", "file": file, "line": 63,
                }],
            }),
            "{args:?}: {output}"
        );

        // a repr that raises is written as pytest writes it
        let bad = report(&test("test_bad_repr"));
        let value = bad["frames"][1]["args"]["value"]
            .as_str()
            .unwrap_or_default();
        assert!(
            value.starts_with("<[RuntimeError('no repr') raised in repr()] Bad object at 0x"),
            "{args:?}: {bad}"
        );

        for (name, phase, error, line, function) in [
            ("test_setup_error", "setup", "RuntimeError", 23, "broken"),
            ("test_teardown_error", "teardown", "OSError", 29, "cleanup"),
        ] {
            let errored = report(&test(name));
            assert_eq!(
                (
                    &errored["outcome"],
                    &errored["phase"],
                    &errored["exception"]["type"],
                    &errored["frames"]
                ),
                (
                    &"error".into(),
                    &phase.into(),
                    &error.into(),
                    &serde_json::json!([frame(line, function, false, serde_json::json!({}))])
                ),
                "{args:?}: {errored}"
            );
        }
        for (name, outcome, phase, exception) in [
            ("test_xfail", "xfailed", "call", Some("AssertionError")),
            ("test_xpass", "xpassed", "call", None),
            ("test_skip", "skipped", "setup", None),
        ] {
            let reported = report(&test(name));
            assert_eq!(
                (
                    &reported["outcome"],
                    &reported["phase"],
                    reported["exception"]["type"].as_str()
                ),
                (&outcome.into(), &phase.into(), exception),
                "{args:?}: {reported}"
            );
        }

        // the frames of a `.by` test module are at its lines
        let by = report("tests/test_frames.by::test_by");
        let by_frame = |line: u32, function: &str, is_test: bool, args: serde_json::Value| {
            serde_json::json!({
                "file": "tests/test_frames.by", "line": line, "function": function,
                "library": false, "test": is_test, "args": args, "locals": {},
            })
        };
        assert_eq!(
            by["frames"],
            serde_json::json!([
                by_frame(7, "test_by", true, serde_json::json!({})),
                by_frame(3, "total", false, serde_json::json!({"a": "1", "b": "2"})),
            ]),
            "{args:?}: {by}"
        );
    }

    // a frame's locals are sent as pytest writes them, with `--showlocals` alone
    for (showlocals, locals) in [
        (&[][..], serde_json::json!({})),
        (&["--showlocals"], serde_json::json!({"x": "1"})),
    ] {
        let mut args = vec!["-p", "no:cacheprovider"];
        args.extend(showlocals);
        args.push("tests/test_report.py::test_helper");
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
            &args,
        );
        assert_eq!(code, Some(1), "{args:?}: {stdout}");
        let messages = service_messages(&stdout);
        let helped = test_report(&messages, &test("test_helper"), &stdout);
        assert_eq!(helped["frames"][1]["locals"], locals, "{args:?}: {helped}");
    }
}

/// a subtest's `byTestReport` is of the subtest, and its test's of the test
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_pytest_sends_a_report_of_each_subtest_in_teamcity_messages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    if !imports(&python, "_pytest.subtests") && !imports(&python, "pytest_subtests") {
        eprintln!("skipping: {python} has no subtests");
        return;
    }
    fs::write(
        dir.path().join("tests/test_sub.py"),
        "def test_sub(subtests):\n    for i in range(3):\n        with subtests.test(msg=\"item\", i=i):\n            print(\"in\", i)\n            assert i != 1\n",
    )
    .unwrap();
    let parent = "tests/test_sub.py::test_sub";

    for args in reported_runs(&python, &["tests/test_sub.py"]) {
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
            &args,
        );
        assert_eq!(code, Some(1), "{args:?}: {stdout}");
        let messages = service_messages(&stdout);
        for index in 0..3 {
            let id = format!("{parent}[sub]{}", index + 1);
            let report = test_report(&messages, &id, &stdout);
            assert_eq!(
                (
                    &report["outcome"],
                    &report["phase"],
                    &report["sections"]["log"]
                ),
                (
                    &(if index == 1 { "failed" } else { "passed" }).into(),
                    &"call".into(),
                    &serde_json::json!([])
                ),
                "{args:?}: {report}"
            );
            let frames = &report["frames"];
            if index == 1 {
                assert_eq!(
                    (
                        &report["exception"]["message"],
                        &frames[0]["function"],
                        &frames[0]["test"],
                        &frames[0]["line"]
                    ),
                    (
                        &"assert 1 != 1".into(),
                        &"test_sub".into(),
                        &true.into(),
                        &5.into()
                    ),
                    "{args:?}: {report}"
                );
            } else {
                assert_eq!(report["exception"], serde_json::Value::Null, "{report}");
            }
        }
        let report = test_report(&messages, parent, &stdout);
        assert_eq!(
            (&report["outcome"], &report["phase"], &report["exception"]),
            (&"failed".into(), &"call".into(), &serde_json::Value::Null),
            "{args:?}: {report}"
        );
    }
}

/// a test's `params` are the pieces of its id, one each time pytest parametrized it, in the id's
/// order whichever way it was parametrized: the names each piece parametrizes it by and the id
/// pytest made of it, from `ids=` and `pytest.param(id=)` too, with the suffix that makes it
/// unique, and `fixture` for the piece of a parametrized fixture or of `indirect=` names.
/// `paramReprs`, of a failed test only, writes each value, a fixture's among them
#[test]
fn run_in_place_pytest_reports_the_pieces_of_a_test_s_id_in_teamcity_messages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/test_params.py"),
        r#"import pytest


@pytest.fixture(params=["x", "y"], ids=["ex", "why"])
def letter(request):
    return request.param


@pytest.fixture
def doubled(request):
    return request.param * 2


@pytest.mark.parametrize("b", [3])
@pytest.mark.parametrize("a", [1, 2])
def test_stacked(a, b):
    pass


def test_fixture(letter):
    assert letter == "x"


@pytest.mark.parametrize("doubled", [5], indirect=True)
def test_indirect(doubled):
    pass


@pytest.mark.parametrize("n, sq", [pytest.param(3, 10, id="three"), (2, 4)])
def test_ids(n, sq):
    assert n * n == sq


@pytest.mark.parametrize("v", ["a", "a"])
def test_dupes(v):
    pass


def test_plain():
    pass
"#,
    )
    .unwrap();
    let test = |name: &str| format!("tests/test_params.py::{name}");

    for args in reported_runs(&python, &["tests/test_params.py"]) {
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
            &args,
        );
        assert_eq!(code, Some(1), "{args:?}: {stdout}");
        let messages = service_messages(&stdout);
        for (name, params, reprs) in [
            (
                "test_stacked[1-3]",
                serde_json::json!([{"names": ["a"], "id": "1"}, {"names": ["b"], "id": "3"}]),
                None,
            ),
            (
                "test_fixture[ex]",
                serde_json::json!([{"names": ["letter"], "id": "ex", "fixture": true}]),
                None,
            ),
            (
                "test_fixture[why]",
                serde_json::json!([{"names": ["letter"], "id": "why", "fixture": true}]),
                Some(serde_json::json!({"letter": "'y'"})),
            ),
            (
                "test_indirect[5]",
                serde_json::json!([{"names": ["doubled"], "id": "5", "fixture": true}]),
                None,
            ),
            (
                "test_ids[three]",
                serde_json::json!([{"names": ["n", "sq"], "id": "three"}]),
                Some(serde_json::json!({"n": "3", "sq": "10"})),
            ),
            (
                "test_dupes[a1]",
                serde_json::json!([{"names": ["v"], "id": "a1"}]),
                None,
            ),
            ("test_plain", serde_json::json!([]), None),
        ] {
            let report = test_report(&messages, &test(name), &stdout);
            assert_eq!(
                (&report["params"], report.get("paramReprs")),
                (&params, reprs.as_ref()),
                "{args:?}: {name}: {report}"
            );
        }
    }
}

/// a test that patches what the reporter uses, or is parametrized with values whose own code
/// raises, is reported and the run goes on: the reporter calls no code of the test's pytest did not
/// call, and what it could not tell of a test leaves it without a `byTestReport` rather than
/// breaking the run
#[test]
fn run_in_place_pytest_reports_a_test_that_patches_or_parametrizes_with_hostile_values_in_teamcity_messages()
 {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/test_hostile.py"),
        r#"import enum
import json
import logging

import pytest


def test_patched_json_logs(monkeypatch):
    monkeypatch.setattr(json, "dumps", lambda *args, **kwargs: "not json")
    logging.getLogger("x").warning("hi")


def test_patched_json_fails(monkeypatch):
    def refuse(*args, **kwargs):
        raise RuntimeError("no json for you")

    monkeypatch.setattr(json, "dumps", refuse)
    assert 1 == 2


class Lazy:
    def __getattr__(self, name):
        raise RuntimeError(f"not configured: {name}")


@pytest.mark.parametrize("obj", [Lazy()], ids=["lazy"])
def test_lazy(obj):
    pass


class Color(enum.Enum):
    RED = 1

    def __str__(self):
        raise RuntimeError("no str")


@pytest.mark.parametrize("c", [Color.RED], ids=["red"])
def test_enum(c):
    pass


def test_after():
    pass
"#,
    )
    .unwrap();
    let test = |name: &str| format!("tests/test_hostile.py::{name}");

    for args in reported_runs(&python, &["tests/test_hostile.py"]) {
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
            &args,
        );
        assert_eq!(code, Some(1), "{args:?}: {stdout}");
        assert!(
            !stdout.contains("INTERNALERROR") && stdout.contains("1 failed, 4 passed"),
            "{args:?}: {stdout}"
        );
        let messages = service_messages(&stdout);
        let report = |id: &str| test_report(&messages, id, &stdout);
        let logs = report(&test("test_patched_json_logs"));
        assert_eq!(
            logs["sections"]["log"][0]["message"], "hi",
            "{args:?}: {logs}"
        );
        let fails = report(&test("test_patched_json_fails"));
        assert_eq!(
            (&fails["outcome"], &fails["exception"]["type"]),
            (&"failed".into(), &"AssertionError".into()),
            "{args:?}: {fails}"
        );
        for (name, params) in [
            (
                "test_lazy[lazy]",
                serde_json::json!([{"names": ["obj"], "id": "lazy"}]),
            ),
            (
                "test_enum[red]",
                serde_json::json!([{"names": ["c"], "id": "red"}]),
            ),
        ] {
            let parametrized = report(&test(name));
            assert_eq!(
                (&parametrized["outcome"], &parametrized["params"]),
                (&"passed".into(), &params),
                "{args:?}: {parametrized}"
            );
        }
        report(&test("test_after"));
    }
}

/// the reporter calls each `__repr__` and `__eq__` of a test's values pytest calls reporting the
/// test under each `--tb`, `--showlocals`, `-v` and `--full-trace`, and no other: pytest's own
/// report is what it reads, its cut of a recursion among it
#[test]
fn run_in_place_pytest_reports_a_test_calling_only_what_pytest_calls_in_teamcity_messages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/test_calls.py"),
        r#"import inspect
import os
import sys

LOG = os.path.join(os.path.dirname(__file__), "calls.log")


def note(what):
    with open(LOG, "a") as handle:
        handle.write(what + "\n")


class R:
    def __init__(self, name):
        self.name = name

    def __repr__(self):
        note(f"repr {self.name}")
        return f"R({self.name})"


def a(x):
    return b(x)


def b(x):
    return c(x)


def c(x):
    raise ValueError("deep")


def test_frames():
    local = R("local")
    a(R("arg"))


def g(y):
    raise KeyError("k")


def test_chain():
    try:
        g(R("cause"))
    except KeyError as error:
        raise RuntimeError("w") from error


class E:
    def __eq__(self, other):
        note("eq E")
        return False

    __hash__ = object.__hash__


def recurse(e):
    return recurse(E())


def test_recursion():
    limit = sys.getrecursionlimit()
    sys.setrecursionlimit(len(inspect.stack()) + 40)
    try:
        recurse(E())
    finally:
        sys.setrecursionlimit(limit)
"#,
    )
    .unwrap();
    let log = dir.path().join("tests/calls.log");
    let calls = |reporter: bool, extra: &[&str]| -> Vec<String> {
        let _ = fs::remove_file(&log);
        let mut args = vec!["-p", "no:cacheprovider", "tests/test_calls.py"];
        args.extend(extra);
        let env: &[(&str, &str)] = if reporter {
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")]
        } else {
            &[]
        };
        let (code, stdout) = in_place_pytest(dir.path(), cache.path(), &python, env, &args);
        assert_eq!(code, Some(1), "{args:?}: {stdout}");
        if reporter {
            let messages = service_messages(&stdout);
            assert_eq!(
                ids(&messages, "byTestReport").len(),
                3,
                "{args:?}: {stdout}"
            );
        }
        let mut called: Vec<String> = fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        called.sort();
        called
    };

    for extra in [
        &[][..],
        &["--tb=short"],
        &["--tb=native"],
        &["--tb=no"],
        &["--tb=line"],
        &["--showlocals"],
        &["-v"],
        &["--full-trace"],
    ] {
        assert_eq!(calls(true, extra), calls(false, extra), "{extra:?}");
    }
}

/// what pytest writes of a failure has no frame of the reporter's in it: with `--full-trace`, which
/// shows each frame, and where pytest writes python's own report of an exception, as pytest 8
/// writes one whose chain is a cycle
#[test]
fn run_in_place_pytest_writes_no_frame_of_the_reporter_into_a_failure_in_teamcity_messages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/test_traced.py"),
        "def test_fails():\n    assert 1 == 2\n\n\n\
         def test_cycle():\n    a = ValueError(\"a\")\n    b = TypeError(\"b\")\n    a.__context__ = b\n    b.__context__ = a\n    raise a\n\n\n\
         def test_cause_cycle():\n    a = ValueError(\"a\")\n    b = TypeError(\"b\")\n    a.__cause__ = b\n    b.__cause__ = a\n    raise a\n",
    )
    .unwrap();

    for extra in [&[][..], &["--full-trace"], &["--tb=native"]] {
        let mut args = vec!["-p", "no:cacheprovider", "tests/test_traced.py"];
        args.extend(extra);
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
            &args,
        );
        assert_eq!(code, Some(1), "{args:?}: {stdout}");
        let messages = service_messages(&stdout);
        assert_eq!(ids(&messages, "testFailed").len(), 3, "{args:?}: {stdout}");
        for failed in messages
            .iter()
            .filter(|message| message.kind == "testFailed")
        {
            let details = failed.get("details").unwrap_or_default();
            assert!(!details.contains("_by_pytest.py"), "{args:?}: {details}");
        }
    }
}

/// of a test a plugin ran again, as pytest-rerunfailures runs a flaky one, the report is of the last
/// time it ran
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_pytest_reports_the_last_run_of_a_test_run_again_in_teamcity_messages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    if !imports(&python, "pytest_rerunfailures") {
        eprintln!("skipping: {python} cannot import pytest_rerunfailures");
        return;
    }
    fs::write(
        dir.path().join("tests/test_rerun.py"),
        r#"import os

import pytest

STATE = os.path.join(os.path.dirname(__file__), "runs.state")


@pytest.mark.flaky(reruns=2)
def test_flaky():
    runs = int(open(STATE).read()) if os.path.exists(STATE) else 0
    open(STATE, "w").write(str(runs + 1))
    assert runs >= 1


@pytest.mark.flaky(reruns=1)
def test_always():
    assert 1 == 2
"#,
    )
    .unwrap();

    for args in reported_runs(&python, &["tests/test_rerun.py"]) {
        let _ = fs::remove_file(dir.path().join("tests/runs.state"));
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
            &args,
        );
        assert_eq!(code, Some(1), "{args:?}: {stdout}");
        let messages = service_messages(&stdout);
        let flaky = test_report(&messages, "tests/test_rerun.py::test_flaky", &stdout);
        assert_eq!(
            (&flaky["outcome"], &flaky["exception"], &flaky["frames"]),
            (
                &"passed".into(),
                &serde_json::Value::Null,
                &serde_json::json!([])
            ),
            "{args:?}: {flaky}"
        );
        let always = test_report(&messages, "tests/test_rerun.py::test_always", &stdout);
        assert_eq!(
            (&always["outcome"], &always["exception"]["message"]),
            (&"failed".into(), &"assert 1 == 2".into()),
            "{args:?}: {always}"
        );
    }
}

/// a frame of an installed package is a library's though the package is a link out of the
/// environment's directory, as uv's `link-mode=symlink` and nix install one
#[cfg(unix)]
#[test]
fn run_in_place_pytest_reports_a_frame_of_a_linked_package_as_a_library_s_in_teamcity_messages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    let environment = dir.path().join(".venv");
    let created = Command::new(&python)
        .args(["-m", "venv", "--without-pip"])
        .arg(&environment)
        .output()
        .expect("python runs");
    assert!(created.status.success(), "{created:?}");
    let linked_python = environment.join("bin").join("python");
    let directories = |python: &Path| -> String {
        let output = Command::new(python)
            .args([
                "-c",
                "import sysconfig; print(sysconfig.get_paths()['purelib'])",
            ])
            .output()
            .expect("python runs");
        output_text(&output.stdout).trim().to_owned()
    };
    // the environment finds pytest where the test's python has it
    let packages = PathBuf::from(directories(&linked_python));
    fs::write(
        packages.join("_outer.pth"),
        format!("{}\n", directories(Path::new(&python))),
    )
    .unwrap();
    let outside = tempdir().expect("tempdir");
    fs::write(
        outside.path().join("linklib.py"),
        "def explode():\n    raise ValueError(\"linked\")\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("linklib.py"),
        packages.join("linklib.py"),
    )
    .unwrap();
    fs::write(
        dir.path().join("pyproject.toml"),
        format!(
            "[tool.basedpython.environment]\npython = {:?}\n",
            linked_python.display().to_string()
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/test_linked.py"),
        "import linklib\n\n\ndef test_linked():\n    linklib.explode()\n",
    )
    .unwrap();

    let (code, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &linked_python.display().to_string(),
        &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
        &["-p", "no:cacheprovider", "tests/test_linked.py"],
    );
    assert_eq!(code, Some(1), "{stdout}");
    let messages = service_messages(&stdout);
    let report = test_report(&messages, "tests/test_linked.py::test_linked", &stdout);
    let frames = &report["frames"];
    assert_eq!(
        (
            &frames[0]["library"],
            &frames[1]["function"],
            &frames[1]["library"]
        ),
        (&false.into(), &"explode".into(), &true.into()),
        "{report}"
    );
}

/// each section by sends with a test is a `testStdErr` of its own, marked as the section it is,
/// and what the test wrote to its standard error is not, though it writes a section's heading
#[test]
fn run_in_place_pytest_marks_each_section_it_sends_with_a_test_in_teamcity_messages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/test_sections.py"),
        "import logging\nimport sys\nimport warnings\n\n\n\
         def test_sections():\n    sys.stderr.write(\"----- Captured log call -----\\n\")\n    logging.getLogger(\"app\").warning(\"cache miss\")\n    warnings.warn(\"old\", DeprecationWarning)\n",
    )
    .unwrap();
    let id = "tests/test_sections.py::test_sections";

    for live in [false, true] {
        for mut args in reported_runs(&python, &["tests/test_sections.py"]) {
            if live {
                args.extend(["-o", "log_cli=true"]);
            }
            let (code, stdout) = in_place_pytest(
                dir.path(),
                cache.path(),
                &python,
                &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
                &args,
            );
            assert_eq!(code, Some(0), "{args:?}: {stdout}");
            let messages = service_messages(&stdout);
            let errors: Vec<(Option<&str>, Option<&str>, &str)> = messages
                .iter()
                .filter(|message| message.kind == "testStdErr" && message.get("nodeId") == Some(id))
                .map(|message| {
                    (
                        message.get("bySection"),
                        message.get("phase"),
                        message.get("out").unwrap_or_default(),
                    )
                })
                .collect();
            // a pytest-xdist worker writes no live log
            let log = if live && !args.contains(&"-n") {
                (
                    Some("live log"),
                    Some("call"),
                    "----- live log call -----\n",
                )
            } else {
                (Some("log"), Some("call"), "----- Captured log call -----\n")
            };
            assert_eq!(errors.len(), 3, "{args:?}: {stdout}");
            assert!(
                errors.contains(&(None, None, "----- Captured log call -----\n")),
                "{args:?}: {errors:?}"
            );
            assert!(
                errors
                    .iter()
                    .any(|(section, phase, out)| (*section, *phase) == (log.0, log.1)
                        && out.starts_with(log.2)
                        && out.contains("cache miss")),
                "{args:?}: {errors:?}"
            );
            assert!(
                errors
                    .iter()
                    .any(|(section, phase, out)| *section == Some("warnings")
                        && phase.is_none()
                        && out.starts_with("----- warnings -----\n")),
                "{args:?}: {errors:?}"
            );
        }
    }
}

/// of a failure pytest reports no frame of, as a doctest's, no frame is sent, and each cause's
/// `relation` is how it links to the exception after it: a context `raise ... from None` hides is
/// left out
#[test]
fn run_in_place_pytest_reports_the_frames_and_chain_pytest_reports_in_teamcity_messages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/doubling.py"),
        "def double(x):\n    \"\"\"\n    >>> double(2)\n    5\n    \"\"\"\n    return x * 2\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/test_chains.py"),
        r#"def test_chain():
    try:
        try:
            raise KeyError("inner")
        except KeyError:
            raise ValueError("middle")
    except ValueError as error:
        raise RuntimeError("outer") from error


def test_hidden():
    try:
        raise KeyError("hidden")
    except KeyError:
        raise RuntimeError("alone") from None
"#,
    )
    .unwrap();

    for args in reported_runs(
        &python,
        &[
            "--doctest-modules",
            "tests/doubling.py",
            "tests/test_chains.py",
        ],
    ) {
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
            &args,
        );
        assert_eq!(code, Some(1), "{args:?}: {stdout}");
        let messages = service_messages(&stdout);
        let doctest = test_report(&messages, "tests/doubling.py::doubling.double", &stdout);
        assert_eq!(
            (&doctest["outcome"], &doctest["frames"], &doctest["causes"]),
            (
                &"failed".into(),
                &serde_json::json!([]),
                &serde_json::json!([])
            ),
            "{args:?}: {doctest}"
        );
        let chained = test_report(&messages, "tests/test_chains.py::test_chain", &stdout);
        let relations: Vec<(&str, &str)> = chained["causes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|cause| {
                (
                    cause["type"].as_str().unwrap_or_default(),
                    cause["relation"].as_str().unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(
            relations,
            [("KeyError", "context"), ("ValueError", "cause")],
            "{args:?}: {chained}"
        );
        let hidden = test_report(&messages, "tests/test_chains.py::test_hidden", &stdout);
        assert_eq!(
            (&hidden["exception"]["message"], &hidden["causes"]),
            (&"alone".into(), &serde_json::json!([])),
            "{args:?}: {hidden}"
        );
    }
}

/// a warning of a test the run stopped in, which is not sent, is left to pytest's warnings summary
#[test]
fn run_in_place_pytest_leaves_the_warnings_of_a_stopped_test_to_pytest_s_report() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/test_stopped.py"),
        "import warnings\n\nimport pytest\n\n\n\
         def test_a():\n    warnings.warn(\"before exit\")\n\n\n\
         def test_b():\n    warnings.warn(\"in exit test\")\n    pytest.exit(\"stop now\")\n",
    )
    .unwrap();

    for verbose in [&[][..], &["-v"]] {
        let mut args = vec!["-p", "no:cacheprovider"];
        args.extend(verbose);
        args.push("tests/test_stopped.py");
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
            &args,
        );
        assert_eq!(code, Some(2), "{args:?}: {stdout}");
        let messages = service_messages(&stdout);
        let warned = message_of(&messages, "testStdErr", "tests/test_stopped.py::test_a")
            .get("out")
            .unwrap_or_default();
        assert!(
            warned.contains("UserWarning: before exit\n"),
            "{args:?}: {stdout}"
        );
        assert!(
            !ids(&messages, "testFinished").contains(&"tests/test_stopped.py::test_b"),
            "{args:?}: {stdout}"
        );
        // the test the run stopped in is left running, so what pytest writes after it is not
        // checked to be outside a test
        let root: Vec<&str> = stdout
            .lines()
            .filter(|line| !line.starts_with("##teamcity["))
            .collect();
        let root = root.join("\n");
        assert!(
            root.contains("UserWarning: in exit test") && !root.contains("before exit"),
            "{args:?}: {root}"
        );
    }
}

/// with `log_cli`, the live log of a test is sent with it as each record is logged, under pytest's
/// title of the phase, and pytest's captured log of the phase, which holds the same records, is not
/// sent again. a pytest-xdist worker writes no live log, and its test's captured log is sent
#[test]
fn run_in_place_pytest_sends_the_live_log_with_its_test() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/test_live.py"),
        "import logging\n\n\ndef test_logs():\n    logging.getLogger(\"app\").warning(\"cache miss\")\n",
    )
    .unwrap();
    let record = "WARNING  app:test_live.py:5 cache miss\n";

    for mut args in reported_runs(&python, &["tests/test_live.py"]) {
        args.extend(["-o", "log_cli=true"]);
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
            &args,
        );
        assert_eq!(code, Some(0), "{args:?}: {stdout}");
        let messages = service_messages(&stdout);
        let logged: Vec<&str> = messages
            .iter()
            .filter(|message| {
                message.kind == "testStdErr"
                    && message.get("nodeId") == Some("tests/test_live.py::test_logs")
            })
            .filter_map(|message| message.get("out"))
            .collect();
        let section = if args.contains(&"-n") {
            "----- Captured log call -----\n"
        } else {
            "----- live log call -----\n"
        };
        assert_eq!(logged, [format!("{section}{record}")], "{args:?}: {stdout}");
        let root = root_output(&stdout, &args);
        assert!(!root.contains("cache miss"), "{args:?}: {root}");
    }
}

/// a run is reported by the pytest it was asked of, and a run a test starts is not asked to be: what
/// that writes is the test's output. a pytest-xdist worker's test is no different, and a program that
/// runs pytest twice is reported both times
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_pytest_reports_no_run_a_test_starts() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/test_starts.by"),
        "import subprocess\nimport sys\n\n\n\
         def test_starts():\n    let run = subprocess.run([sys.executable, \"-m\", \"pytest\", \"-p\", \"no:cacheprovider\", \"tests/test_calc.by::test_add\"], capture_output=True, text=True)\n    \
         assert (run.returncode, \"teamcity\" in run.stdout) == (0, False)\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("twice.by"),
        "import sys\n\nimport pytest\n\nfor _ in range(2):\n    pytest.main(sys.argv[1:])\n",
    )
    .unwrap();
    let env = [(EnvVars::BY_TEST_REPORTER, "teamcity")];
    let mut alone = vec!["-p", "no:cacheprovider", "tests/test_starts.by"];
    let mut runs = vec![alone.clone()];
    if imports(&python, "xdist") {
        alone.extend(["-n", "1"]);
        runs.push(alone);
    } else {
        eprintln!("skipping the worker: {python} cannot import xdist");
    }
    for args in runs {
        let (code, stdout) = in_place_pytest(dir.path(), cache.path(), &python, &env, &args);
        assert_eq!(code, Some(0), "{stdout}");
        assert_eq!(
            ids(&service_messages(&stdout), "testStarted"),
            ["tests/test_starts.by::test_starts"],
            "{stdout}"
        );
    }

    let output = in_place(dir.path(), cache.path())
        .envs(env)
        .args(["--python", &python, "twice"])
        .args(["-p", "no:cacheprovider", "tests/test_calc.by::test_add"])
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    assert_eq!(
        stdout.matches("##teamcity[enteredTheMatrix]").count(),
        2,
        "{stdout}"
    );
}

/// what plugins and tests do to a run is told of the tests it is done to: a file run in two goes is
/// one suite, a test run again by a plugin is one test, one that patches what says where it is ends
/// nothing, a report given another node id is of its test, and a side of an `==` that cannot be
/// written is left to pytest's own report
#[test]
fn run_in_place_pytest_reports_teamcity_messages_of_a_run_plugins_change() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = tempfile::tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    // runs a test that failed again, saying it has started and finished each time, as
    // pytest-rerunfailures does
    fs::write(
        dir.path().join("conftest.py"),
        "import pytest\nfrom _pytest.runner import runtestprotocol\n\n\n\
         def pytest_collection_modifyitems(items):\n    items.sort(key=lambda item: item.name)\n\n\n\
         @pytest.hookimpl(wrapper=True)\n\
         def pytest_runtest_makereport(item, call):\n    report = yield\n    report.nodeid = report.nodeid + '!'\n    return report\n\n\n\
         def pytest_runtest_protocol(item, nextitem):\n    for attempt in range(2):\n        item.ihook.pytest_runtest_logstart(nodeid=item.nodeid, location=item.location)\n        reports = runtestprotocol(item, nextitem=nextitem, log=False)\n        failed = any(report.failed for report in reports)\n        for report in reports:\n            if failed and attempt == 0 and report.failed:\n                report.outcome = 'rerun'\n            item.ihook.pytest_runtest_logreport(report=report)\n        item.ihook.pytest_runtest_logfinish(nodeid=item.nodeid, location=item.location)\n        if not failed:\n            break\n    return True\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/test_plugins.py"),
        "import os\n\nattempts = []\n\n\n\
         def test_again():\n    attempts.append(1)\n    assert len(attempts) == 2\n\n\n\
         def test_patches(monkeypatch):\n    def refuse(path):\n        raise OSError\n    monkeypatch.setattr(os.path, \"abspath\", refuse)\n\n\n\
         class Unwritable:\n    def __repr__(self):\n        raise ValueError\n\n\n\
         def test_unwritable():\n    assert Unwritable() == 1\n\n\n\
         def test_surrogate():\n    assert \"\\ud800\" == \"a\"\n\n\n\
         def test_arrow():\n    assert \"\\u2192\" == \"a\"\n",
    )
    .unwrap();

    // an output that has no character for what the tests compare
    let (code, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[
            (EnvVars::BY_TEST_REPORTER, "teamcity"),
            ("PYTHONIOENCODING", "ascii"),
        ],
        &["-p", "no:cacheprovider"],
    );
    assert_eq!(code, Some(1), "{stdout}");
    let messages = service_messages(&stdout);
    // `test_sum`, of the first file, is run after tests of the second
    let mut suites = ids(&messages, "testSuiteFinished");
    suites.sort_unstable();
    assert_eq!(
        suites,
        ["tests/test_calc.by", "tests/test_plugins.py"],
        "{stdout}"
    );
    assert_eq!(
        ids(&messages, "testFinished"),
        [
            "tests/test_calc.by::test_add",
            "tests/test_plugins.py::test_again",
            "tests/test_plugins.py::test_arrow",
            "tests/test_plugins.py::test_patches",
            "tests/test_calc.by::test_sum",
            "tests/test_plugins.py::test_surrogate",
            "tests/test_plugins.py::test_unwritable",
        ],
        "{stdout}"
    );
    assert_eq!(
        ids(&messages, "testFailed"),
        [
            "tests/test_plugins.py::test_arrow",
            "tests/test_calc.by::test_sum",
            "tests/test_plugins.py::test_surrogate",
            "tests/test_plugins.py::test_unwritable",
        ],
        "{stdout}"
    );
    let arrow = message_of(&messages, "testFailed", "tests/test_plugins.py::test_arrow");
    assert_eq!(arrow.get("actual"), Some("\u{2192}"), "{stdout}");
    let unwritable = message_of(
        &messages,
        "testFailed",
        "tests/test_plugins.py::test_unwritable",
    );
    assert_eq!(unwritable.get("type"), None, "{stdout}");
}

/// a test named twice is two tests, one run again after others is another of the same name, and a
/// file outside the root directory, which pytest gives no node id, is its own suite
#[test]
fn run_in_place_pytest_gives_each_test_an_id_of_its_own_in_teamcity_messages() {
    let parent = tempfile::tempdir().expect("tempdir");
    let cache = tempfile::tempdir().expect("tempdir");
    let dir = parent.path().join("project");
    let outside = parent.path().join("outside");
    fs::create_dir_all(&dir).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let Some(python) = in_place_pytest_project(&dir) else {
        return;
    };
    // runs the first test again once every test has run, and the second inside the first
    fs::write(
        dir.join("conftest.py"),
        "import pytest\n\n\n\
         @pytest.hookimpl(wrapper=True)\n\
         def pytest_runtestloop(session):\n    result = yield\n    if len(session.items) > 1:\n        first = session.items[0]\n        first.ihook.pytest_runtest_protocol(item=first, nextitem=None)\n    return result\n\n\n\
         @pytest.hookimpl(tryfirst=True)\n\
         def pytest_runtest_protocol(item, nextitem):\n    if item.name == 'test_outer' and nextitem is not None:\n        item.ihook.pytest_runtest_protocol(item=nextitem, nextitem=None)\n",
    )
    .unwrap();
    for name in ["test_one.py", "test_two.py"] {
        fs::write(
            outside.join(name),
            "class TestSame:\n    def test_same(self):\n        pass\n",
        )
        .unwrap();
    }
    fs::write(
        dir.join("tests/test_inside.py"),
        "def test_outer():\n    pass\n\n\ndef test_inner():\n    pass\n",
    )
    .unwrap();
    let outside = dunce::canonicalize(&outside).unwrap();
    let files: Vec<String> = ["test_one.py", "test_two.py"]
        .iter()
        .map(|name| outside.join(name).display().to_string())
        .collect();

    let (code, stdout) = in_place_pytest(
        &dir,
        cache.path(),
        &python,
        &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
        &[
            "-p",
            "no:cacheprovider",
            "--rootdir",
            &dunce::canonicalize(&dir).unwrap().display().to_string(),
            "--keep-duplicates",
            "tests/test_inside.py",
            "tests/test_inside.py::test_inner",
            &files[0],
            &files[1],
        ],
    );
    assert_eq!(code, Some(0), "{stdout}");
    let messages = service_messages(&stdout);
    let suites: Vec<_> = messages
        .iter()
        .filter(|message| message.kind == "testSuiteStarted")
        .filter_map(|message| message.get("name"))
        .filter(|name| {
            Path::new(name)
                .extension()
                .is_some_and(|extension| extension == "py")
        })
        .collect();
    for file in &files {
        assert_eq!(
            suites.iter().filter(|suite| *suite == file).count(),
            1,
            "{stdout}"
        );
    }
    // once where it is, once more as it is named twice, and inside `test_outer`
    assert_eq!(
        ids(&messages, "testFinished")
            .iter()
            .filter(|id| id.contains("test_inner"))
            .count(),
        3,
        "{stdout}"
    );
    let mut started = ids(&messages, "testStarted");
    let mut finished = ids(&messages, "testFinished");
    started.sort_unstable();
    finished.sort_unstable();
    assert_eq!(started, finished, "{stdout}");
}

/// a test the run was interrupted in is left running, with the suites it is in, unless it had
/// already failed
#[test]
fn run_in_place_pytest_leaves_an_interrupted_test_running_in_teamcity_messages() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = tempfile::tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/test_stops.by"),
        "import pytest\n\n\n@pytest.fixture\ndef stops():\n    yield\n    raise KeyboardInterrupt\n\n\n\
         def test_fails(stops):\n    assert 1 == 2\n\n\ndef test_stops(stops):\n    pass\n",
    )
    .unwrap();

    for (test, finished) in [("test_fails", true), ("test_stops", false)] {
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
            &[
                "-p",
                "no:cacheprovider",
                &format!("tests/test_stops.by::{test}"),
            ],
        );
        assert_eq!(code, Some(2), "{stdout}");
        let messages = service_messages(&stdout);
        for kind in ["testFailed", "testFinished", "testSuiteFinished"] {
            assert_eq!(!ids(&messages, kind).is_empty(), finished, "{stdout}");
        }
    }
}

/// under pytest-xdist the tests run in its workers, and the pytest that started them writes the
/// messages: each names the test it is of, which a worker's report says what it is, and a test its
/// worker died in has failed, at its line even when it died setting up
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_pytest_reports_teamcity_messages_of_tests_in_xdist_workers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = tempfile::tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    if !imports(&python, "xdist") {
        eprintln!("skipping: {python} cannot import xdist");
        return;
    }
    fs::create_dir_all(dir.path().join("tests/in[a]")).unwrap();
    fs::write(
        dir.path().join("tests/in[a]/test_dies.by"),
        "import os\nimport pytest\n\n\n@pytest.fixture\ndef dies():\n    os._exit(3)\n\n\n\
         class TestDies:\n    def test_dies(self):\n        os._exit(3)\n\n    def test_after(self):\n        print(\"said\")\n\n\n\
         def test_dies_setting_up(dies):\n    pass\n\n\n\
         @pytest.mark.parametrize(\"to\", [\"a::b\"])\ndef test_patches(monkeypatch, to):\n    def refuse(path):\n        raise OSError\n    monkeypatch.setattr(os.path, \"abspath\", refuse)\n",
    )
    .unwrap();
    // reports the death of a worker in a test as the failure it is known for
    fs::write(
        dir.path().join("conftest.py"),
        "def pytest_handlecrashitem(crashitem, report, sched):\n    if crashitem.endswith('test_known'):\n        report.outcome = 'skipped'\n        report.wasxfail = 'known'\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/test_known.by"),
        "import os\n\n\ndef test_known():\n    os._exit(3)\n",
    )
    .unwrap();
    // sides of an `==` a worker cannot send as they are
    fs::write(
        dir.path().join("tests/test_sides.py"),
        "import enum\n\n\nclass Color(str, enum.Enum):\n    RED = \"red\"\n\n\n\
         class TestSides:\n    class TestNested:\n        def test_enum(self):\n            assert Color.RED == \"blue\"\n\n\n\
         def test_surrogate():\n    left = [\"line\"] * 60\n    left[50] = \"\\ud800\"\n    assert \"\\n\".join(left) == \"\\n\".join([\"other\"] * 60)\n",
    )
    .unwrap();
    let project = dunce::canonicalize(dir.path()).unwrap();
    let tests = project.join("tests");
    let calc = format!("file://{}", tests.join("test_calc.by").display());
    let dies = format!(
        "file://{}",
        tests.join("in[a]").join("test_dies.by").display()
    );
    let in_dies = |test: &str| format!("tests/in[a]/test_dies.by::{test}");

    let (code, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
        &["-p", "no:cacheprovider", "-n", "2"],
    );
    assert_eq!(code, Some(1), "{stdout}");
    let messages = service_messages(&stdout);
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.kind == "testCount")
            .filter_map(|message| message.get("count"))
            .collect::<Vec<_>>(),
        ["9"],
        "{stdout}"
    );
    let known = message_of(&messages, "testIgnored", "tests/test_known.by::test_known");
    assert_eq!(
        known.get("message"),
        Some("expected failure: known"),
        "{stdout}"
    );
    assert!(
        !ids(&messages, "testFailed").contains(&"tests/test_known.by::test_known"),
        "{stdout}"
    );
    let sides = message_of(
        &messages,
        "testFailed",
        "tests/test_sides.py::TestSides::TestNested::test_enum",
    );
    assert_eq!(
        (sides.get("actual"), sides.get("expected")),
        (Some("red"), Some("blue")),
        "{stdout}"
    );
    message_of(
        &messages,
        "testFailed",
        "tests/test_sides.py::test_surrogate",
    );
    let started = message_of(&messages, "testStarted", "tests/test_calc.by::test_sum");
    assert_eq!(
        (
            started.get("parentNodeId"),
            started.get("locationHint"),
            started.get("metainfo")
        ),
        (
            Some("tests/test_calc.by"),
            Some(&*format!("{calc}:8")),
            Some("tests/test_calc.by::test_sum")
        ),
        "{stdout}"
    );
    let failed = message_of(&messages, "testFailed", "tests/test_calc.by::test_sum");
    assert_eq!(
        (failed.get("actual"), failed.get("expected")),
        (Some("3"), Some("4")),
        "{stdout}"
    );
    for test in ["TestDies::test_dies", "test_dies_setting_up"] {
        let failed = message_of(&messages, "testFailed", &in_dies(test));
        assert!(
            failed
                .get("message")
                .is_some_and(|message| message.contains("crashed while running")),
            "{stdout}"
        );
    }
    assert_eq!(
        message_of(&messages, "testStarted", &in_dies("test_dies_setting_up")).get("locationHint"),
        Some(&*format!("{dies}:18")),
        "{stdout}"
    );
    // every test that started has finished, and every suite once the tests in it have
    for (started, finished) in [
        ("testStarted", "testFinished"),
        ("testSuiteStarted", "testSuiteFinished"),
    ] {
        let mut started = ids(&messages, started);
        let mut finished = ids(&messages, finished);
        started.sort_unstable();
        finished.sort_unstable();
        assert_eq!(started, finished, "{stdout}");
    }
    let said = message_of(&messages, "testStdOut", &in_dies("TestDies::test_after"));
    assert_eq!(said.get("out"), Some("said\n"), "{stdout}");
    for suite in ["tests/test_calc.by", &in_dies("TestDies")] {
        message_of(&messages, "testSuiteFinished", suite);
    }
}

/// a pytest project whose configuration asks pytest-xdist for a worker on every cpu, and the
/// interpreter to run it with: `None`, having said so, for one that cannot import xdist
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn xdist_pytest_project(dir: &Path) -> Option<String> {
    let python = in_place_pytest_project(dir)?;
    if !imports(&python, "xdist") {
        eprintln!("skipping: {python} cannot import xdist");
        return None;
    }
    let mut pyproject = fs::read_to_string(dir.join("pyproject.toml")).unwrap();
    pyproject.push_str("\n[tool.pytest.ini_options]\naddopts = \"-n auto\"\n");
    fs::write(dir.join("pyproject.toml"), pyproject).unwrap();
    fs::write(
        dir.join("tests/test_where.py"),
        "def test_one(worker_id):\n    print(\"ran in\", worker_id)\n\n\n\
         def test_two():\n    pass\n\n\ndef test_three():\n    pass\n",
    )
    .unwrap();
    Some(python)
}

/// a run that names one test by node id, in a project whose configuration asks pytest-xdist for
/// workers, runs it in the pytest `by run` starts, as `-n 0` runs it: no worker is started, and
/// the test is the same test, with the same outcome
#[test]
fn run_in_place_pytest_runs_one_selected_test_without_xdist_workers() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = xdist_pytest_project(dir.path()) else {
        return;
    };

    for (selected, outcome) in [
        ("tests/test_where.py::test_one", "PASSED"),
        ("tests/test_calc.by::test_sum", "FAILED"),
    ] {
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[],
            &["-p", "no:cacheprovider", "-s", "-rA", selected],
        );
        assert_eq!(code, Some(i32::from(outcome == "FAILED")), "{stdout}");
        assert!(!stdout.contains("workers ["), "{stdout}");
        assert!(
            stdout.contains(&format!("{outcome} {selected}")),
            "{stdout}"
        );
    }
    let (_, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[],
        &[
            "-p",
            "no:cacheprovider",
            "-s",
            "tests/test_where.py::test_one",
        ],
    );
    assert!(stdout.contains("ran in master"), "{stdout}");
}

/// how many workers pytest-xdist said it created, from its `created: K/K workers` line
fn xdist_workers(stdout: &str) -> Option<usize> {
    let created = stdout
        .lines()
        .find_map(|line| line.strip_prefix("created: "))?;
    created.split('/').next()?.parse().ok()
}

/// a run that names a few tests by node id starts a pytest-xdist worker for each, however the
/// workers were asked for, and runs the tests they select. a node id counts once whatever `-k`
/// leaves of it, as pytest-xdist's workers are the ones that collect. `--dist each`, which runs
/// every test in every worker, starts the workers it asks for
#[test]
fn run_in_place_pytest_starts_no_more_xdist_workers_than_named_tests() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = xdist_pytest_project(dir.path()) else {
        return;
    };
    let named = [
        "tests/test_calc.by::test_add",
        "tests/test_calc.by::test_sum",
        "tests/test_where.py::test_one",
        "tests/test_where.py::test_two",
        "tests/test_where.py::test_three",
    ];
    let outcomes = ["PASSED", "FAILED", "PASSED", "PASSED", "PASSED"];

    for asked in [
        &["-n", "8"][..],
        &["--numprocesses", "8", "--dist", "loadfile"],
    ] {
        let (code, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[],
            &[&["-p", "no:cacheprovider", "-rA"][..], asked, &named].concat(),
        );
        assert_eq!(code, Some(1), "{asked:?}: {stdout}");
        assert!(
            stdout.contains("5 workers [5 items]"),
            "{asked:?}: {stdout}"
        );
        for (id, outcome) in named.iter().zip(outcomes) {
            assert!(
                stdout.contains(&format!("{outcome} {id}")),
                "{asked:?}: {id}\n{stdout}"
            );
        }
    }

    // `-n auto` from the configuration, which asks for no more than the cpus there are
    let (code, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[],
        &["-p", "no:cacheprovider", named[2], named[3]],
    );
    assert_eq!(code, Some(0), "{stdout}");
    assert!(
        xdist_workers(&stdout).is_some_and(|workers| (1..=2).contains(&workers)),
        "{stdout}"
    );

    let (code, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[("PYTEST_ADDOPTS", "-n 8")],
        &[&["-p", "no:cacheprovider", "-k", "one or two"][..], &named].concat(),
    );
    assert_eq!(code, Some(0), "{stdout}");
    assert!(stdout.contains("5 workers [2 items]"), "{stdout}");

    let (code, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[],
        &[
            "-p",
            "no:cacheprovider",
            "-n",
            "2",
            "--dist",
            "each",
            "tests/test_where.py::test_one",
            "tests/test_where.py::test_two",
            "tests/test_where.py::test_three",
        ],
    );
    assert_eq!(code, Some(0), "{stdout}");
    assert!(
        stdout.contains("2 workers [3 items]") && stdout.contains("6 passed"),
        "{stdout}"
    );

    // the workers a run that names a module that fails to collect starts stop it as they stop
    // a run of `-n 2`
    fs::write(dir.path().join("tests/test_broken.py"), "def test_bad(:\n").unwrap();
    let (code, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[],
        &[
            "-p",
            "no:cacheprovider",
            "-n",
            "8",
            "-x",
            "tests/test_broken.py::test_bad",
            "tests/test_where.py::test_one",
        ],
    );
    assert_eq!(code, Some(2), "{stdout}");
    assert_eq!(xdist_workers(&stdout), Some(2), "{stdout}");
    assert!(
        stdout.contains("xdist.dsession.Interrupted: stopping after 1 failures"),
        "{stdout}"
    );
}

/// a run that does not name its tests by node id, of the whole project, of a directory or of a
/// file, narrowed by `-k` or not, starts the workers it asks for, and the pytest that starts
/// them collects nothing, whichever run it is
#[test]
fn run_in_place_pytest_leaves_xdist_alone_for_a_run_that_names_no_tests() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let marks = tempdir().expect("tempdir");
    let Some(python) = xdist_pytest_project(dir.path()) else {
        return;
    };
    // where each process that collected the tests says so
    fs::write(
        dir.path().join("conftest.py"),
        "import os\n\n\n\
         def pytest_collection_modifyitems(config, items):\n    \
             where = os.environ.get(\"PYTEST_XDIST_WORKER\", \"controller\")\n    \
             open(os.path.join(os.environ[\"MARKS\"], where), \"w\").close()\n",
    )
    .unwrap();
    let marks_dir = marks.path().to_str().expect("a utf-8 path");

    for (selected, workers) in [
        (&[][..], "8 workers [5 items]"),
        (&["tests"], "8 workers [5 items]"),
        (&["tests/test_where.py"], "8 workers [3 items]"),
        (&["tests", "-k", "one or two"], "8 workers [2 items]"),
        (
            &["tests/test_where.py::test_one", "tests"],
            "8 workers [5 items]",
        ),
        (
            &[
                "tests/test_where.py::test_one",
                "tests/test_where.py::test_two",
            ],
            "2 workers [2 items]",
        ),
    ] {
        for entry in fs::read_dir(marks.path()).unwrap() {
            fs::remove_file(entry.unwrap().path()).unwrap();
        }
        let (_, stdout) = in_place_pytest(
            dir.path(),
            cache.path(),
            &python,
            &[("MARKS", marks_dir)],
            &[&["-p", "no:cacheprovider", "-n", "8"][..], selected].concat(),
        );
        assert!(stdout.contains(workers), "{selected:?}: {stdout}");
        assert!(
            !marks.path().join("controller").exists() && marks.path().join("gw0").exists(),
            "{selected:?}: {stdout}"
        );
    }
}

/// a run that names several tests by node id under pytest-xdist is reported as any run in its
/// workers is: counted once, each test started and finished under its own node id
#[test]
fn run_in_place_pytest_reports_teamcity_messages_of_named_tests_in_fewer_workers() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = xdist_pytest_project(dir.path()) else {
        return;
    };
    let named = [
        "tests/test_where.py::test_one",
        "tests/test_where.py::test_two",
        "tests/test_calc.by::test_sum",
    ];

    let (code, stdout) = in_place_pytest(
        dir.path(),
        cache.path(),
        &python,
        &[(EnvVars::BY_TEST_REPORTER, "teamcity")],
        &[&["-p", "no:cacheprovider", "-n", "8"][..], &named].concat(),
    );
    assert_eq!(code, Some(1), "{stdout}");
    assert!(stdout.contains("3 workers [3 items]"), "{stdout}");
    let messages = service_messages(&stdout);
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.kind == "testCount")
            .filter_map(|message| message.get("count"))
            .collect::<Vec<_>>(),
        ["3"],
        "{stdout}"
    );
    for id in named {
        message_of(&messages, "testStarted", id);
        message_of(&messages, "testFinished", id);
    }
    message_of(&messages, "testFailed", "tests/test_calc.by::test_sum");
}

/// a django project in `dir` with a `.by` and a `.py` module of tests, and the interpreter to run
/// it with, `$PYTHON`: `None`, having said so, for one that cannot import django
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn django_test_project(dir: &Path) -> Option<String> {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "django") {
        eprintln!("skipping: {python} cannot import django");
        return None;
    }
    for (path, text) in [
        (
            "manage.py",
            "import os\nimport sys\n\nif __name__ == \"__main__\":\n    os.environ.setdefault(\"DJANGO_SETTINGS_MODULE\", \"site_settings\")\n    from django.core.management import execute_from_command_line\n\n    execute_from_command_line(sys.argv)\n",
        ),
        (
            "site_settings.py",
            "SECRET_KEY = \"x\"\nLOGGING = {\n    \"version\": 1,\n    \"handlers\": {\"console\": {\"class\": \"logging.StreamHandler\"}},\n    \"loggers\": {\"polls\": {\"handlers\": [\"console\"], \"level\": \"INFO\"}},\n}\n",
        ),
        (
            "site_runner.py",
            "from django.test.runner import DiscoverRunner\n\n\nclass OwnRunner(DiscoverRunner):\n    pass\n",
        ),
        ("polls/__init__.py", ""),
        ("polls/tests/__init__.py", ""),
        (
            "polls/tests/test_greet.by",
            r#"import logging

from django.test import SimpleTestCase


class GreetTests(SimpleTestCase):
    def test_diff(self) -> None:
        let greeting = "hello a"
        self.assertEqual(greeting, "bye")

    def test_pass(self) -> None:
        print("printed")
        logging.getLogger("polls").info("logged")
        self.assertEqual(1, 1)
"#,
        ),
        (
            "polls/tests/test_views.py",
            r#"from django.test import SimpleTestCase


class ViewTests(SimpleTestCase):
    def test_error(self):
        raise RuntimeError("boom")

    def test_skip(self):
        self.skipTest("not today")

    def test_sub(self):
        for i in range(3):
            with self.subTest(i=i):
                self.assertLess(i, 2)


class BrokenTests(SimpleTestCase):
    @classmethod
    def setUpClass(cls):
        raise RuntimeError("not set up")

    def test_never(self):
        pass
"#,
        ),
    ] {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    Some(python)
}

/// `by run manage test` in `dir` with `BY_TEST_REPORTER` set to `reporter`
fn run_django_tests(
    dir: &Path,
    cache: &Path,
    python: &str,
    reporter: &str,
    args: &[&str],
) -> std::process::Output {
    in_place(dir, cache)
        .env(EnvVars::BY_TEST_REPORTER, reporter)
        .args(["--python", python, "manage", "test"])
        .args(args)
        .output()
        .expect("failed to spawn by")
}

/// with `BY_TEST_REPORTER=teamcity`, `manage.py test` run by django's own runner is reported as
/// service messages: a tree of node ids, each a test's project file and the names in it, with its
/// `.by` line, what a failed `assertEqual` compared, and what the test wrote, whether it printed it
/// or a logging handler of the settings' did
#[test]
fn run_django_tests_reports_teamcity_messages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = django_test_project(dir.path()) else {
        return;
    };

    let output = run_django_tests(
        dir.path(),
        cache.path(),
        &python,
        "teamcity",
        &["polls.tests.test_greet", "polls.tests.test_views"],
    );
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stdout}{stderr}");

    let project = dunce::canonicalize(dir.path()).unwrap();
    let url = |file: &str| {
        let path = project.join("polls").join("tests").join(file);
        format!("file://{}", path.display())
    };
    let greet = url("test_greet.by");
    let views = url("test_views.py");
    let class = "polls/tests/test_greet.by::GreetTests";
    let view = "polls/tests/test_views.py::ViewTests";
    let broken = "polls/tests/test_views.py::BrokenTests";
    for message in [
        "##teamcity[enteredTheMatrix]\n".to_owned(),
        "##teamcity[testCount count='6']\n".to_owned(),
        format!(
            "##teamcity[testSuiteStarted name='polls/tests/test_greet.by' nodeId='polls/tests/test_greet.by' parentNodeId='0' locationHint='{greet}']\n"
        ),
        format!(
            "##teamcity[testSuiteStarted name='GreetTests' nodeId='{class}' parentNodeId='polls/tests/test_greet.by' locationHint='{greet}:6']\n"
        ),
        format!(
            "##teamcity[testStarted name='test_diff' nodeId='{class}::test_diff' parentNodeId='{class}' locationHint='{greet}:7' metainfo='{class}::test_diff']\n"
        ),
        "|nAssertionError: |'hello a|' != |'bye|'|n- hello a|n+ bye' type='comparisonFailure' expected='bye' actual='hello a']\n".to_owned(),
        format!(
            "##teamcity[testStdOut name='test_pass' nodeId='{class}::test_pass' parentNodeId='{class}' out='printed|n']\n"
        ),
        format!(
            "##teamcity[testStdErr name='test_pass' nodeId='{class}::test_pass' parentNodeId='{class}' out='logged|n']\n"
        ),
        format!(
            "##teamcity[testSuiteFinished name='GreetTests' nodeId='{class}' parentNodeId='polls/tests/test_greet.by']\n"
        ),
        format!(
            "##teamcity[testFailed name='test_error' nodeId='{view}::test_error' parentNodeId='{view}' message='RuntimeError: boom' details='Traceback (most recent call last):|n"
        ),
        "|nRuntimeError: boom' error='true']\n".to_owned(),
        format!(
            "##teamcity[testIgnored name='test_skip' nodeId='{view}::test_skip' parentNodeId='{view}' message='not today']\n"
        ),
        format!(
            "##teamcity[testFailed name='test_sub' nodeId='{view}::test_sub' parentNodeId='{view}' message='(i=2) AssertionError: 2 not less than 2' details='(i=2)|nTraceback"
        ),
        format!(
            "##teamcity[testStarted name='setUpClass' nodeId='{broken}::setUpClass' parentNodeId='{broken}' locationHint='{views}:17' metainfo='{broken}']\n"
        ),
        format!(
            "##teamcity[testFailed name='setUpClass' nodeId='{broken}::setUpClass' parentNodeId='{broken}' message='RuntimeError: not set up'"
        ),
        "##teamcity[testSuiteFinished name='polls/tests/test_views.py' nodeId='polls/tests/test_views.py' parentNodeId='0']\n".to_owned(),
    ] {
        assert!(stdout.contains(&message), "no `{message}`:\n{stdout}");
    }
    // the failure's traceback is at the `.by` line
    assert!(
        stdout.contains(&format!(
            "File \"{}\", line 9, in test_diff|n    self.assertEqual(greeting, \"bye\")",
            project
                .join("polls")
                .join("tests")
                .join("test_greet.by")
                .display()
        )),
        "{stdout}"
    );
    // the run starts with the first message, and all but that and the count are a node's
    assert!(
        stdout
            .trim_start()
            .starts_with("##teamcity[enteredTheMatrix]\n"),
        "{stdout}"
    );
    for message in stdout
        .lines()
        .filter(|line| line.starts_with("##teamcity[test"))
    {
        assert!(
            message.starts_with("##teamcity[testCount ")
                || (message.contains(" nodeId='") && message.contains(" parentNodeId='")),
            "{message}"
        );
    }
    for (started, finished) in [
        ("[testStarted ", "[testFinished "),
        ("[testSuiteStarted ", "[testSuiteFinished "),
    ] {
        assert_eq!(
            stdout.matches(started).count(),
            stdout.matches(finished).count(),
            "{stdout}"
        );
    }
    // what the test wrote is the test's alone, and what django's runner writes is left as it is
    assert!(!stdout.contains("\nprinted\n"), "{stdout}");
    assert!(
        !stderr.contains("logged") && stderr.contains("Ran 5 tests in "),
        "{stderr}"
    );
}

/// a module that cannot be imported, and a name there is none of in one that can, is a test of the
/// file, which a module that was never imported is run again by
#[test]
fn run_django_tests_reports_what_cannot_be_loaded_in_its_file() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = django_test_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("polls/tests/test_bad.by"),
        "import not_installed  # ty: ignore[unresolved-import]\n",
    )
    .unwrap();

    let output = run_django_tests(
        dir.path(),
        cache.path(),
        &python,
        "teamcity",
        &["polls.tests.test_bad", "polls.tests.test_views.NoTests"],
    );
    let stdout = output_text(&output.stdout);
    let bad = "polls/tests/test_bad.by";
    let views = "polls/tests/test_views.py";
    let project = dunce::canonicalize(dir.path()).unwrap();
    let url = |file: &str| {
        let path = project.join("polls").join("tests").join(file);
        format!("file://{}", path.display())
    };
    for message in [
        format!(
            "##teamcity[testStarted name='test_bad' nodeId='{bad}::test_bad' parentNodeId='{bad}' locationHint='{}' metainfo='{bad}']\n",
            url("test_bad.by")
        ),
        format!(
            "##teamcity[testFailed name='test_bad' nodeId='{bad}::test_bad' parentNodeId='{bad}' message='ImportError: Failed to import test module"
        ),
        format!(
            "##teamcity[testStarted name='NoTests' nodeId='{views}::NoTests' parentNodeId='{views}' locationHint='{}' metainfo='{views}::NoTests']\n",
            url("test_views.py")
        ),
    ] {
        assert!(stdout.contains(&message), "no `{message}`:\n{stdout}");
    }
}

/// what reporting a run never does: change what the run comes to, or what a test sees. a value whose
/// `repr` raises, one a tearDown or a `finally` has changed by the time the failure is reported, text
/// the stream cannot encode, a test that closes or detaches standard output, writes that leave it
/// inside a line, from the test, from a process it starts, and from the file descriptor, and a run of
/// tests a test starts, which is not the one reported
#[test]
fn run_django_tests_reports_without_changing_the_run() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = django_test_project(dir.path()) else {
        return;
    };
    for (name, text) in [
        (
            "test_values.py",
            r#"import os
import sys

from django.test import SimpleTestCase


class NoRepr:
    def __repr__(self):
        raise RuntimeError("no repr")


class Counted:
    written = 0

    def __repr__(self):
        Counted.written += 1
        return f"written {Counted.written}"


class Values(SimpleTestCase):
    def setUp(self):
        self.held = [1]

    def tearDown(self):
        self.held.clear()

    def test_changed(self):
        self.assertEqual(self.held, [2])

    def test_changed_in_finally(self):
        mine = {"a": 1}
        try:
            self.assertEqual(mine, {"a": 2})
        finally:
            mine.clear()

    def test_no_repr(self):
        self.assertEqual(NoRepr(), 1)

    def test_own_error(self):
        try:
            self.assertEqual([1], [2])
        except AssertionError:
            raise AssertionError("another")

    def test_subtest_no_repr(self):
        with self.subTest(value=NoRepr()):
            pass

    def test_surrogate(self):
        self.assertEqual("text\udce9 \U0001F600 é", "cafe")

    def test_sets(self):
        self.assertEqual({1}, {2})

    def test_written_once(self):
        value = Counted()
        try:
            self.assertEqual(value, 1)
        except AssertionError:
            pass
        self.assertEqual(Counted.written, 1)
"#,
        ),
        (
            "test_streams.py",
            r#"import os
import subprocess
import sys

from django.test import SimpleTestCase


class Streams(SimpleTestCase):
    def test_a_descriptor(self):
        os.write(1, b"descriptor")

    def test_b_process(self):
        subprocess.run([sys.executable, "-c", "print('process', end='')"])

    def test_c_unencodable(self):
        with self.assertRaises(UnicodeEncodeError):
            sys.stdout.write("\udc80")
        print("\udc80", file=sys.stderr)

    def test_d_own_run(self):
        run = subprocess.run(
            [sys.executable, "manage.py", "test", "polls.tests.test_inner"],
            capture_output=True,
            text=True,
        )
        self.assertEqual((run.returncode, "teamcity" in run.stdout), (0, False), run.stderr)

    def test_e_closes(self):
        sys.stdout.close()

    def test_f_after(self):
        with self.assertRaises(ValueError):
            print("closed")
"#,
        ),
        (
            "test_inner.py",
            "from django.test import SimpleTestCase\n\n\nclass Inner(SimpleTestCase):\n    def test_inner(self):\n        pass\n",
        ),
    ] {
        fs::write(dir.path().join("polls/tests").join(name), text).unwrap();
    }
    let outcome = |output: &std::process::Output| {
        let stderr = output_text(&output.stderr);
        let ran: Vec<String> = stderr
            .lines()
            .filter(|line| line.starts_with("Ran ") || line.starts_with("FAILED") || *line == "OK")
            .map(|line| line.split(" in ").next().unwrap_or(line).to_owned())
            .collect();
        (output.status.code(), ran)
    };
    for (label, encoding) in [
        ("polls.tests.test_values", "utf-8"),
        ("polls.tests.test_values", "ascii"),
        ("polls.tests.test_streams", "utf-8"),
    ] {
        let run = |reporter: &str| {
            in_place(dir.path(), cache.path())
                .env(EnvVars::BY_TEST_REPORTER, reporter)
                .env("PYTHONIOENCODING", encoding)
                .args(["--python", &python, "manage", "test", label])
                .output()
                .expect("failed to spawn by")
        };
        let plain = run("");
        let reported = run("teamcity");
        let stdout = output_text(&reported.stdout);
        let stderr = output_text(&reported.stderr);
        assert_eq!(outcome(&plain), outcome(&reported), "{stdout}{stderr}");
        assert!(stdout.is_ascii(), "{stdout}");

        // each message is a line of its own, and each test that started is finished
        let messages: Vec<&str> = stdout
            .lines()
            .filter(|line| line.contains("##teamcity["))
            .collect();
        for message in &messages {
            assert!(
                message.starts_with("##teamcity[") && message.ends_with(']'),
                "{message}"
            );
        }
        let names = |kind: &str| -> Vec<&str> {
            let start = format!("##teamcity[{kind} name='");
            messages
                .iter()
                .filter_map(|message| message.strip_prefix(start.as_str())?.split('\'').next())
                .collect()
        };
        assert_eq!(names("testStarted"), names("testFinished"), "{stdout}");
        assert!(
            stdout.contains(&format!(
                "##teamcity[testCount count='{}']",
                names("testStarted").len()
            )),
            "{stdout}"
        );
        if label.ends_with("test_values") {
            for (test, compared) in [
                ("test_changed", Some(("[2]", "[1]"))),
                (
                    "test_changed_in_finally",
                    Some(("{|'a|': 2}", "{|'a|': 1}")),
                ),
                ("test_no_repr", None),
                ("test_own_error", None),
                ("test_sets", None),
                (
                    "test_surrogate",
                    Some(("cafe", "text|0xdce9 |0xd83d|0xde00 |0x00e9")),
                ),
            ] {
                let message = messages
                    .iter()
                    .find(|message| {
                        message.starts_with(&format!("##teamcity[testFailed name='{test}' "))
                    })
                    .unwrap_or_else(|| panic!("no failure of {test}:\n{stdout}"));
                match compared {
                    Some((expected, actual)) => {
                        let expected = expected.replace('[', "|[").replace(']', "|]");
                        let actual = actual.replace('[', "|[").replace(']', "|]");
                        assert!(
                            message.contains(&format!(
                                " type='comparisonFailure' expected='{expected}' actual='{actual}']"
                            )),
                            "{message}"
                        );
                    }
                    None if test == "test_no_repr" => assert!(
                        message.contains(
                            " expected='1' actual='<polls.tests.test_values.NoRepr object at "
                        ),
                        "{message}"
                    ),
                    None => assert!(!message.contains("comparisonFailure"), "{message}"),
                }
            }
        }
    }
}

/// what could not be loaded is in the project's file it is of, whichever label asked for it, and a
/// syntax error's message is the error
#[test]
fn run_django_tests_places_what_cannot_be_loaded() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = django_test_project(dir.path()) else {
        return;
    };
    for (path, text) in [
        ("polls/tests/tests.py", "import not_installed\n"),
        (
            "polls/tests/test_skipped.by",
            "import unittest\n\nraise unittest.SkipTest(\"needs a thing\")\n",
        ),
        (
            "polls/tests/test_syntax.py",
            "from django.test import SimpleTestCase\n\n\nclass S(SimpleTestCase):\n    def test_s(self):\n        compile(\"def (\", \"<s>\", \"exec\")\n",
        ),
    ] {
        fs::write(dir.path().join(path), text).unwrap();
    }
    let output = run_django_tests(
        dir.path(),
        cache.path(),
        &python,
        "teamcity",
        &[
            "--pattern",
            "test_s*.py",
            "polls.tests.tests",
            "polls.tests.test_greet.Nope",
            "polls.tests.test_views.ViewTests.nope",
            "json.absent",
            "polls",
        ],
    );
    let stdout = output_text(&output.stdout);
    let started: Vec<&str> = stdout
        .lines()
        .filter(|line| line.starts_with("##teamcity[testStarted "))
        .filter_map(|line| line.split(" nodeId='").nth(1)?.split('\'').next())
        .collect();
    for node in [
        "polls/tests/tests.py::tests",
        "polls/tests/test_greet.by::Nope",
        "polls/tests/test_views.py::ViewTests::nope",
        "polls/tests/test_skipped.by::test_skipped",
        "unittest.loader._FailedTest.absent",
    ] {
        assert!(
            started.contains(&node),
            "no `{node}` in {started:?}\n{stdout}"
        );
    }
    assert!(
        started.iter().all(|node| !node.starts_with('/')),
        "{started:?}"
    );
    assert!(
        stdout.contains("##teamcity[testFailed name='test_s' ")
            && stdout.contains(" message='SyntaxError: invalid syntax' "),
        "{stdout}"
    );
}

/// a run by a runner the project chose, a subclass of django's among them, is not reported, and
/// neither is one `BY_TEST_REPORTER` does not ask for. a reporter there is none of is refused
#[test]
fn run_django_tests_reports_the_default_runner_alone() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = django_test_project(dir.path()) else {
        return;
    };
    let label = "polls.tests.test_greet.GreetTests.test_pass";
    let run = |reporter: &str, args: &[&str]| {
        let output = run_django_tests(dir.path(), cache.path(), &python, reporter, args);
        (
            output.status.code(),
            output_text(&output.stdout),
            output_text(&output.stderr),
        )
    };

    let (code, stdout, stderr) = run("", &[label]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        !stdout.contains("##teamcity") && stdout.contains("printed\n"),
        "{stdout}"
    );

    let (code, stdout, stderr) = run(
        "teamcity",
        &["--testrunner", "site_runner.OwnRunner", label],
    );
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(!stdout.contains("##teamcity"), "{stdout}");

    let (code, stdout, stderr) = run("junit", &[label]);
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(
        stderr.contains(
            "CommandError: BY_TEST_REPORTER is 'junit', and the one reporter is teamcity"
        ),
        "{stderr}"
    );

    let settings = fs::read_to_string(dir.path().join("site_settings.py")).unwrap();
    fs::write(
        dir.path().join("site_settings.py"),
        format!("{settings}TEST_RUNNER = \"site_runner.OwnRunner\"\n"),
    )
    .unwrap();
    let (code, stdout, stderr) = run("teamcity", &[label]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(!stdout.contains("##teamcity"), "{stdout}");
}

/// what a run of django's tests is reported as is a tree as a run of pytest's is: each suite and test
/// has an id of its own, the second of two tests named alike one followed by `#2`, and is started in
/// a suite that is open and finished with nothing open in it, whichever process ran it
#[test]
fn run_django_tests_reports_each_node_by_an_id_of_its_own() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = django_test_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("polls/tests/test_twice.by"),
        "from django.test import SimpleTestCase\n\n\n\
         class Twice(SimpleTestCase):\n    def test_one(self):\n        pass\n\n\n\
         First = Twice\n\n\n\
         class Twice(SimpleTestCase):  # type: ignore\n    def test_one(self):\n        pass\n\n\n\
         def tearDownModule():\n    raise RuntimeError(\"not torn down\")\n",
    )
    .unwrap();

    fs::write(
        dir.path().join("polls/tests/test_classes.by"),
        "from django.test import SimpleTestCase\n\n\n\
         class First(SimpleTestCase):\n    def test_one(self):\n        for i in range(2):\n            with self.subTest(i=i):\n                self.assertLess(i, 2)\n\n    \
         def test_two(self):\n        self.skipTest(\"not today\")\n\n\n\
         class Second(SimpleTestCase):\n    def test_one(self):\n        pass\n",
    )
    .unwrap();

    let serial = [
        "polls.tests.test_greet",
        "polls.tests.test_views",
        "polls.tests.test_classes",
        "polls.tests.test_twice",
    ];
    // without `tblib`, django's processes send no failure
    let parallel = [
        "--parallel",
        "2",
        "polls.tests.test_greet.GreetTests.test_pass",
        "polls.tests.test_classes",
    ];
    for (args, status, tests) in [(&serial[..], 1, 12), (&parallel, 0, 4)] {
        let output = run_django_tests(dir.path(), cache.path(), &python, "teamcity", args);
        let stdout = output_text(&output.stdout);
        let stderr = output_text(&output.stderr);
        assert_eq!(output.status.code(), Some(status), "{stdout}{stderr}");
        let messages = service_messages(&stdout);
        for (started, finished) in [
            ("testStarted", "testFinished"),
            ("testSuiteStarted", "testSuiteFinished"),
        ] {
            let mut started = ids(&messages, started);
            let mut finished = ids(&messages, finished);
            started.sort_unstable();
            finished.sort_unstable();
            assert_eq!(started, finished, "{stdout}");
        }
        assert_eq!(
            ids(&messages, "testStarted").len(),
            tests,
            "{stdout}{stderr}"
        );
        let test = "polls/tests/test_twice.by::Twice::test_one";
        let ran: Vec<&str> = ids(&messages, "testStarted")
            .into_iter()
            .filter(|id| id.starts_with(test))
            .collect();
        if args == serial {
            let second = format!("{test}#2");
            assert_eq!(ran, [test, &second], "{stdout}");
            let second = message_of(&messages, "testStarted", &second);
            assert_eq!(second.get("metainfo"), Some(test), "{stdout}");
        }
    }
}

/// a runner of the project's that runs pytest is reported as pytest is run anywhere else, and the
/// tests it runs are asked to report no run of their own: one django makes in the same python is the
/// test's
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_django_tests_reports_a_runner_that_runs_pytest() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = django_test_project(dir.path()) else {
        return;
    };
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    fs::write(
        dir.path().join("site_runner.py"),
        "import pytest\n\n\nclass Runner:\n    def __init__(self, **options):\n        pass\n\n    \
         def run_tests(self, labels):\n        return pytest.main([\"-p\", \"no:cacheprovider\", \"-p\", \"no:django\", \"-s\", *labels])\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("polls/tests/test_command.by"),
        "from django.core.management import call_command\n\n\n\
         def test_command():\n    call_command(\"test\", \"polls.tests.test_inner\", testrunner=\"django.test.runner.DiscoverRunner\")\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("polls/tests/test_inner.py"),
        "from django.test import SimpleTestCase\n\n\nclass Inner(SimpleTestCase):\n    def test_inner(self):\n        pass\n",
    )
    .unwrap();

    let output = run_django_tests(
        dir.path(),
        cache.path(),
        &python,
        "teamcity",
        &[
            "--testrunner",
            "site_runner.Runner",
            "polls/tests/test_command.by",
        ],
    );
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    let messages = service_messages(&stdout);
    assert_eq!(
        ids(&messages, "testStarted"),
        ["polls/tests/test_command.by::test_command"],
        "{stdout}{stderr}"
    );
}

/// `manage.py test` finds the `.by` test modules of a program run in place where it finds a `.py`'s,
/// by the same names: with no label, an app's, a package's or a directory's, `--pattern`, in
/// parallel, and by a runner of the project's own. what the reporter says there is to run is what
/// ran
#[test]
fn run_django_tests_discovers_basedpython_test_modules() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let Some(python) = django_test_project(dir.path()) else {
        return;
    };
    let test = "from django.test import SimpleTestCase\n\n\nclass T(SimpleTestCase):\n    def test_a(self) -> None:\n        self.assertEqual(1, 1)\n";
    for (path, text) in [
        ("polls/tests/test_greet.by", test),
        ("polls/tests/test_views.py", test),
        ("polls/tests/check_greet.by", test),
        ("shop/__init__.by", ""),
        ("shop/tests.by", test),
    ] {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let polls = &["polls.tests.test_greet.T", "polls.tests.test_views.T"][..];
    let all = &[polls[0], polls[1], "shop.tests.T"][..];
    for (args, expected) in [
        (&[][..], all),
        (&["polls"], polls),
        (&["polls.tests"], polls),
        (&["polls/tests"], polls),
        (&["shop"], &all[2..]),
        (&["--parallel", "2"], all),
        (&["--testrunner", "site_runner.OwnRunner"], all),
        (&["--pattern", "check_*.py"], &["polls.tests.check_greet.T"]),
    ] {
        let mut arguments = vec!["-v", "2"];
        arguments.extend(args);
        let output = run_django_tests(dir.path(), cache.path(), &python, "teamcity", &arguments);
        let stdout = output_text(&output.stdout);
        let stderr = output_text(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {stdout}{stderr}");
        // `test_a (polls.tests.test_greet.T) ... ok`, with the test's name again from python 3.11 on
        let mut ran: Vec<&str> = stderr
            .lines()
            .filter_map(|line| line.strip_prefix("test_a (")?.split(')').next())
            .map(|qualified| qualified.trim_end_matches(".test_a"))
            .collect();
        ran.sort_unstable();
        assert_eq!(ran, expected, "{args:?}: {stdout}{stderr}");
        assert!(
            args.contains(&"--testrunner")
                || stdout.contains(&format!("##teamcity[testCount count='{}']\n", ran.len())),
            "{args:?}: {stdout}"
        );
    }
}

/// `unittest` discovers the `.by` test modules of a program run in place, in a package with an
/// `__init__.by` and in a directory the checker reads as a package without an initializer, as it
/// does in a python the program starts, and one added since the program started. the built program
/// discovers the same
#[test]
fn run_in_place_unittest_discovers_basedpython_test_modules() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let test = "import unittest\n\n\nclass T(unittest.TestCase):\n    def test_a(self) -> None:\n        self.assertEqual(1, 1)\n";
    for (path, text) in [
        ("test_top.by", test),
        ("test_py.py", test),
        ("helper.by", ""),
        ("pkg/__init__.by", ""),
        ("pkg/test_in_package.by", test),
        ("pkg/_not_a_test.by", test),
        ("loose/test_in_directory.by", test),
        (
            "child.by",
            "import subprocess\nimport sys\n\nsubprocess.run([sys.executable, \"-m\", \"unittest\", \"discover\", \"-v\"])\n",
        ),
        (
            "adds.by",
            "import unittest\nfrom pathlib import Path\n\nPath(\"pkg/test_added.by\").write_text(Path(\"test_top.by\").read_text())\nunittest.TextTestRunner(verbosity=2).run(unittest.defaultTestLoader.discover(\".\"))\n",
        ),
        (
            "breaks.by",
            "import unittest\nfrom pathlib import Path\n\nPath(\"pkg/test_broken.by\").write_text(\"def (\")\nfound = unittest.defaultTestLoader.discover(\".\")\nPath(\"pkg/test_broken.by\").unlink()\nprint(\"test_broken\" in str(found))\n",
        ),
        ("pkg/test_left_out.py", test),
        ("pkg/test_left_out_too.by", test),
        ("left_out/__init__.py", ""),
        ("left_out/test_left_out.py", test),
    ] {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let interpreter = Command::new(&python)
        .args([
            "-c",
            "import sys; print(sys.executable); print('%d.%d' % sys.version_info[:2])",
        ])
        .output()
        .expect("python runs");
    let interpreter = output_text(&interpreter.stdout);
    let mut interpreter = interpreter.lines();
    let (executable, version) = (interpreter.next().unwrap(), interpreter.next().unwrap());
    // the version the build writes for, which a windows installation's layout does not say as a
    // unix one's `lib/python3.x` does
    fs::write(
        dir.path().join("pyproject.toml"),
        format!(
            "[tool.basedpython.environment]\npackage-roots = [\".\"]\npython = {executable:?}\npython-version = {version:?}\n\n[tool.basedpython.src]\nexclude = [\"pkg/test_left_out*\", \"left_out\"]\n"
        ),
    )
    .unwrap();
    let found = |output: &std::process::Output| {
        let mut found: Vec<String> = output_text(&output.stderr)
            .lines()
            .filter_map(|line| {
                let qualified = line.strip_prefix("test_a (")?.split(')').next()?;
                Some(qualified.trim_end_matches(".test_a").to_owned())
            })
            .collect();
        found.sort_unstable();
        (found, output_text(&output.stderr))
    };
    let run = |args: &[&str]| {
        let mut arguments = vec!["--python", &python];
        arguments.extend(args);
        found(&run_in_place(dir.path(), cache.path(), &arguments))
    };
    let all = [
        "loose.test_in_directory.T",
        "pkg.test_in_package.T",
        "test_py.T",
        "test_top.T",
    ];
    for args in [
        &["unittest", "-v"][..],
        &["unittest", "discover", "-v"],
        &["child"],
    ] {
        let (found, stderr) = run(args);
        assert_eq!(found, all, "{args:?}: {stderr}");
    }
    let (found_in_package, stderr) = run(&["unittest", "discover", "-v", "-s", "pkg", "-t", "."]);
    assert_eq!(found_in_package, all[1..2], "{stderr}");
    // a file the build writes, by its path
    let (found_by_path, stderr) = run(&["unittest", "-v", "pkg/test_in_package.py"]);
    assert_eq!(found_by_path, all[1..2], "{stderr}");
    // a path is no module's name
    let (found_by_name, stderr) = run(&["unittest", "-v", "pkg/test_in_package"]);
    assert!(
        found_by_name.is_empty() && stderr.contains("No module named 'pkg/test_in_package'"),
        "{stderr}"
    );
    // a module that does not parse is found, and fails, though it was added since the run started
    let broken = run_in_place(dir.path(), cache.path(), &["--python", &python, "breaks"]);
    assert_eq!(
        output_text(&broken.stdout).trim(),
        "True",
        "{}",
        output_text(&broken.stderr)
    );

    let built = by_command()
        .args(["build", "--out", "built"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(built.status.success(), "{}", output_text(&built.stderr));
    let (found_built, stderr) = found(
        &Command::new(&python)
            .args(["_by_launch.py", "-m", "unittest", "discover", "-v"])
            .current_dir(dir.path().join("built"))
            .output()
            .expect("failed to spawn the built program"),
    );
    assert_eq!(found_built, all, "{stderr}");
    fs::remove_dir_all(dir.path().join("built")).unwrap();

    let (found, stderr) = run(&["adds"]);
    assert_eq!(
        found,
        [all[0], "pkg.test_added.T", all[1], all[2], all[3]],
        "{stderr}"
    );
}

/// `--coverage` reports each `.by` module at its lines, the project's `.py` where it is, a `.by`
/// module under `source` that never ran as not run, and nothing of by's own, the run cache
/// included
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_coverage_leaves_out_the_run_cache() {
    let (python, importable) = coverage_interpreter();
    if !importable {
        eprintln!("skipping: {python} cannot import coverage");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let reports = tempdir().expect("tempdir");
    project_with_partly_covered_modules(dir.path());
    fs::write(
        dir.path().join("pkg/unused.by"),
        "def unused() -> int:\n    return 5\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("pyproject.toml"),
        "[tool.coverage.run]\nsource = [\".\"]\n",
    )
    .unwrap();
    let project = dunce::canonicalize(dir.path()).unwrap();
    let in_place_report = reports.path().join("in-place.lcov");

    let output = in_place(dir.path(), cache.path())
        .args(["--python", &python, "--coverage"])
        .arg(&in_place_report)
        .arg("main")
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(output_text(&output.stdout).trim(), "4");

    let report = fs::read_to_string(&in_place_report).expect("a report");
    assert_eq!(
        lcov_lines(&report, &project_file(&project, "pkg/calc.by")),
        Some(vec!["DA:1,1", "DA:2,1", "DA:3,0", "DA:4,1"]),
        "{report}"
    );
    assert_eq!(
        lcov_lines(&report, &project_file(&project, "pkg/unused.by")),
        Some(vec!["DA:1,0", "DA:2,0"]),
        "{report}"
    );
    assert_eq!(
        lcov_lines(&report, &project_file(&project, "pkg/plain.py")),
        Some(vec!["DA:1,1", "DA:2,1", "DA:5,1", "DA:6,0"]),
        "{report}"
    );
    let named: Vec<&str> = report
        .lines()
        .filter_map(|line| line.strip_prefix("SF:"))
        .collect();
    assert!(
        named
            .iter()
            .all(|file| Path::new(file).starts_with(&project)),
        "a file outside the project was reported: {named:?}"
    );
}

/// a pytest run measured with `--coverage` reports its test modules and their `conftest.by`,
/// compiled as pytest compiles them, at their `.by` lines
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_coverage_of_a_pytest_run_reports_test_modules_at_their_by_lines() {
    let (python, importable) = coverage_interpreter();
    if !importable {
        eprintln!("skipping: {python} cannot import coverage");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let reports = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    let project = dunce::canonicalize(dir.path()).unwrap();
    let in_place_report = reports.path().join("in-place.lcov");

    let output = in_place(dir.path(), cache.path())
        .args(["--python", &python, "--coverage"])
        .arg(&in_place_report)
        .args(["pytest", "-p", "no:cacheprovider"])
        .output()
        .expect("failed to spawn by");
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        output_text(&output.stdout)
    );

    let report = fs::read_to_string(&in_place_report).expect("a report");
    assert_eq!(
        lcov_lines(&report, &project_file(&project, "tests/test_calc.by")),
        Some(vec![
            "DA:1,1", "DA:4,1", "DA:5,1", "DA:8,1", "DA:9,1", "DA:10,1"
        ]),
        "{report}"
    );
    assert_eq!(
        lcov_lines(&report, &project_file(&project, "tests/conftest.by")),
        Some(vec!["DA:1,1", "DA:4,1", "DA:5,1", "DA:6,1", "DA:7,1"]),
        "{report}"
    );
}

/// the tests pytest-xdist runs in its workers are measured there, and the report holds what every
/// worker ran, mapped to the `.by` lines, as a run without workers reports it: the bodies of the
/// tests and what they called ran in the workers alone
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_coverage_of_a_pytest_run_measures_xdist_workers() {
    let (python, importable) = coverage_interpreter();
    if !importable {
        eprintln!("skipping: {python} cannot import coverage");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let reports = tempdir().expect("tempdir");
    let Some(python) = in_place_pytest_project(dir.path()) else {
        return;
    };
    if !imports(&python, "xdist") {
        eprintln!("skipping: {python} cannot import xdist");
        return;
    }
    let project = dunce::canonicalize(dir.path()).unwrap();
    let measure = |name: &str, workers: &[&str]| {
        let report = reports.path().join(name);
        let output = in_place(dir.path(), cache.path())
            .args(["--python", &python, "--coverage"])
            .arg(&report)
            .args(["pytest", "-p", "no:cacheprovider"])
            .args(workers)
            .output()
            .expect("failed to spawn by");
        let stdout = output_text(&output.stdout);
        assert_eq!(output.status.code(), Some(1), "{workers:?}: {stdout}");
        assert_eq!(
            stdout.contains("2 workers ["),
            !workers.is_empty(),
            "{workers:?}: {stdout}"
        );
        fs::read_to_string(&report).expect("a report")
    };

    let without = measure("without.lcov", &[]);
    for workers in [&["-n", "2"][..], &["-n", "2", "--dist", "each"]] {
        let report = measure("workers.lcov", workers);
        for file in ["tests/test_calc.by", "tests/conftest.by", "pkg/calc.by"] {
            let file = project_file(&project, file);
            assert_eq!(
                lcov_lines(&report, &file),
                lcov_lines(&without, &file),
                "{workers:?}: {}\n{report}",
                file.display()
            );
        }
    }
    assert_eq!(
        lcov_lines(&without, &project_file(&project, "pkg/calc.by")),
        Some(vec!["DA:1,1", "DA:2,1", "DA:3,0", "DA:4,1"]),
        "{without}"
    );
}

/// a python the program starts imports the project's `.by` modules as the program does, through
/// the environment it inherits. one started with `-E`, which leaves the environment out, gets
/// none of it, as python gives it nothing of the environment
#[test]
fn run_in_place_child_process_imports_a_by_module() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("helper.by"),
        "def name(prefix: str | None = None) -> str:\n    return (prefix ?? \"\") + \"helper\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import subprocess\n\
         import sys\n\
         \n\
         code = \"import helper; print(helper.name(), helper.__file__)\"\n\
         for flags in ([], [\"-E\"]):\n    \
             result = subprocess.run([sys.executable, *flags, \"-c\", code], capture_output=True, text=True)\n    \
             said = result.stdout.strip() or result.stderr.strip().splitlines()[-1]\n    \
             print(flags, result.returncode, said)\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        stdout,
        format!(
            "[] 0 helper {}\n['-E'] 1 ModuleNotFoundError: No module named 'helper'\n",
            canonical(&dir.path().join("helper.by"))
        ),
        "{stderr}"
    );
}

/// a python the program starts in the project's directory has the project's search paths ahead of
/// the standard library, as one the built program starts does: it imports the project's modules,
/// one named as a module of the standard library's among them, and the project's `sitecustomize`,
/// which python finds on its search path as it starts, runs in it, as it runs in the program itself
/// and as plain python with that `PYTHONPATH` runs it. the project's `usercustomize` runs in the
/// program where python's `site` imports one, with the user's site directory enabled
#[test]
fn run_in_place_a_child_started_in_the_project_has_the_tree_ahead_of_the_standard_library() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(dir.path().join("helper.by"), "NAME: str = \"helper\"\n").unwrap();
    fs::write(dir.path().join("shlex.py"), "SHADOW = True\n").unwrap();
    fs::write(dir.path().join("colorsys.by"), "SHADOW: bool = True\n").unwrap();
    fs::write(
        dir.path().join("sitecustomize.py"),
        "import sys\n\nPROJECT = True\nsys.stderr.write('the project sitecustomize ran\\n')\n",
    )
    .unwrap();
    fs::write(dir.path().join("usercustomize.py"), "USER = True\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import site\n\
         import subprocess\n\
         import sys\n\
         \n\
         import colorsys\n\
         import shlex\n\
         \n\
         code = \"import colorsys, helper, shlex; print(helper.NAME, hasattr(shlex, 'SHADOW'), hasattr(colorsys, 'SHADOW'))\"\n\
         result = subprocess.run([sys.executable, \"-c\", code], capture_output=True, text=True)\n\
         print(hasattr(shlex, \"SHADOW\"), colorsys.SHADOW, result.stdout.strip(), result.stderr.strip(), hasattr(sys.modules.get(\"sitecustomize\"), \"PROJECT\"))\n\
         print(bool(site.ENABLE_USER_SITE) == hasattr(sys.modules.get(\"usercustomize\"), \"USER\"))\n",
    )
    .unwrap();

    let output = in_place(dir.path(), cache.path())
        .arg("main")
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        stdout, "True True helper True True the project sitecustomize ran True\nTrue\n",
        "{stderr}"
    );
}

/// the program and every python it starts in the project's directory read the project's
/// directories ahead of the standard library, as the built program and one it starts in its tree
/// do: its extra paths, which the build lays out in the tree, ahead of the `PYTHONPATH`'s entries,
/// and its module roots
#[test]
fn run_in_place_reads_extra_paths_python_path_and_module_roots_ahead_of_the_standard_library() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let python_path = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"ordered\"\nversion = \"0\"\n\n\
         [tool.ty.environment]\nextra-paths = [\"lib\"]\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("lib")).unwrap();
    // each named as a module of the standard library's: `colorsys` in the extra path and the
    // `PYTHONPATH`, `quopri` in the `PYTHONPATH` alone, and `sched` in the project's root
    fs::write(dir.path().join("lib/colorsys.py"), "WHO = 'extra'\n").unwrap();
    fs::write(
        python_path.path().join("colorsys.py"),
        "WHO = 'pythonpath'\n",
    )
    .unwrap();
    fs::write(python_path.path().join("quopri.py"), "WHO = 'pythonpath'\n").unwrap();
    fs::write(dir.path().join("sched.by"), "WHO: str = \"root\"\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import colorsys\n\
         import quopri\n\
         import sched\n\
         import subprocess\n\
         import sys\n\
         \n\
         code = \"import colorsys, quopri, sched; print(colorsys.WHO, quopri.WHO, sched.WHO)\"\n\
         child = subprocess.run([sys.executable, \"-c\", code], capture_output=True, text=True)\n\
         print(colorsys.WHO, quopri.WHO, sched.WHO, child.stdout.strip(), child.stderr.strip())\n",
    )
    .unwrap();

    let output = in_place(dir.path(), cache.path())
        .env("PYTHONPATH", python_path.path())
        .arg("main")
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        stdout, "extra pythonpath root extra pythonpath root \n",
        "{stderr}"
    );
}

/// the entries of a `PYTHONPATH` are on the program's `sys.path` as python puts them there, each
/// once and absolute, ahead of every entry of the installation's, run in place and built
#[test]
fn a_program_has_its_python_path_as_python_does() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let elsewhere = tempdir().expect("tempdir");
    let shown = "print([p for p in sys.path if os.path.realpath(p) not in drop])\n";
    write_project(
        dir.path(),
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"paths\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n",
            ),
            (
                "main.by",
                &format!(
                    "import os\nimport sys\n\ndrop = [os.path.realpath(os.curdir), os.path.dirname(os.path.realpath(__file__))]\n{shown}"
                ),
            ),
        ],
    );
    fs::create_dir_all(dir.path().join("relative")).unwrap();
    let built = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env_remove("PYTHONPATH")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(built.status.success(), "{built:?}");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let (first, second) = (elsewhere.path().join("first"), elsewhere.path().join("x"));
    for entries in [
        vec![first.clone(), first.clone(), first.clone(), first.clone()],
        vec![first, PathBuf::new(), second.clone()],
        vec![PathBuf::from("relative"), second],
        vec![],
    ] {
        let python_path = std::env::join_paths(&entries).unwrap();
        let run = |command: &mut Command| {
            let output = command
                .env("PYTHONPATH", &python_path)
                .current_dir(dir.path())
                .output()
                .expect("failed to spawn");
            let stderr = output_text(&output.stderr);
            assert!(output.status.success(), "{entries:?}:\n{stderr}");
            output_text(&output.stdout)
        };
        let plain = run(Command::new(&python).args([
            "-c",
            &format!("import os\nimport sys\ndrop = [os.path.realpath(os.curdir)]\n{shown}"),
        ]));
        let in_place = run(in_place(dir.path(), cache.path()).args(["--python", &python, "main"]));
        assert_eq!(in_place, plain, "{entries:?}");
        let launched = run(Command::new(&python).args(["build/_by_launch.py", "-m", "main"]));
        assert_eq!(launched, plain, "{entries:?}");
    }
}

/// a python the program starts with the directories of the standard library and of the installed
/// packages on its `PYTHONPATH` too, as one given the program's whole `sys.path` is, imports the
/// project's modules, and by's own code imports the standard library's module of a name the project
/// has one of
#[test]
fn run_in_place_finds_the_standard_library_a_python_path_names() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"named\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n",
            ),
            ("opcode.py", "SHADOW = True\n"),
            (
                "shown.by",
                "class Shown:\n    def it(self) -> str:\n        return \"shown\"\n",
            ),
            (
                "main.by",
                "import os\n\
                 import subprocess\n\
                 import sys\n\
                 \n\
                 code = \"import shown, opcode; print(shown.Shown().it(), opcode.SHADOW)\"\n\
                 library = os.path.dirname(os.__file__)\n\
                 given = os.environ[\"PYTHONPATH\"]\n\
                 for entries in ([given, library], [given, *sys.path], [given, given, given]):\n    \
                     env = {**os.environ, \"PYTHONPATH\": os.pathsep.join(entries)}\n    \
                     child = subprocess.run([sys.executable, \"-c\", code], env=env, capture_output=True, text=True)\n    \
                     print(child.stdout.strip(), child.stderr.strip())\n",
            ),
        ],
    );

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout),
        "shown True \n".repeat(3),
        "{stderr}"
    );
}

/// a launcher that runs the program in its own python can put a directory it gives the program's
/// children on the `PYTHONPATH` anywhere on `sys.path`, as a debugger does: by's own code still
/// imports the standard library's modules, and none of the directory's
#[cfg(unix)]
#[test]
fn run_in_place_finds_the_standard_library_whatever_a_launcher_puts_on_the_search_path() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let given = tempdir().expect("tempdir");
    fs::write(given.path().join("opcode.py"), "SHADOW = True\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "class Shown:\n    def it(self) -> str:\n        return \"shown\"\n\nprint(Shown().it())\n",
    )
    .unwrap();
    let launcher = dir.path().join("launcher");
    fs::write(
        &launcher,
        r#"#!/bin/sh
python="$1"
shift
exec "$python" -c '
import os, sys
given, at, runner = os.environ["GIVEN"], os.environ["AT"], sys.argv[1]
sys.argv = sys.argv[1:]
sys.path[0] = os.path.dirname(runner)
os.environ["PYTHONPATH"] = given + os.pathsep + os.environ["PYTHONPATH"]
for index in at.split():
    sys.path.insert(int(index) % (len(sys.path) + 1), given)
__file__ = runner
exec(compile(open(runner).read(), runner, "exec"), globals())
' "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();

    for at in ["", "-1", "1", "-3", "1 -1"] {
        let output = in_place(dir.path(), cache.path())
            .env("GIVEN", given.path())
            .env("AT", at)
            .arg("--launcher")
            .arg(&launcher)
            .arg("main")
            .output()
            .expect("failed to spawn by");
        assert_eq!(
            output_text(&output.stdout),
            "shown\n",
            "at `{at}`:\n{}",
            output_text(&output.stderr)
        );
    }
}

/// a program is measured in an environment that has the project installed as an editable one, whose
/// `.pth` file puts a module root among the installed packages
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_in_place_measures_a_program_installed_editably() {
    let (python, importable) = coverage_interpreter();
    if !importable {
        eprintln!("skipping: {python} cannot import coverage");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let environment = tempdir().expect("tempdir");
    let venv = environment.path().join("venv");
    let created = Command::new(&python)
        .args(["-m", "venv", "--without-pip"])
        .arg(&venv)
        .output()
        .expect("failed to spawn python");
    assert!(created.status.success(), "{}", output_text(&created.stderr));
    let interpreter = venv.join(if cfg!(windows) {
        "Scripts/python.exe"
    } else {
        "bin/python"
    });
    let printed = |python: &Path, code: &str| {
        let output = Command::new(python)
            .args(["-c", code])
            .output()
            .expect("failed to spawn python");
        output_text(&output.stdout).trim().to_owned()
    };
    let installed = printed(
        &interpreter,
        "import site; print(site.getsitepackages()[-1])",
    );
    let coverage = printed(
        Path::new(&python),
        "import coverage, os; print(os.path.dirname(os.path.dirname(coverage.__file__)))",
    );
    fs::write(
        Path::new(&installed).join("project.pth"),
        format!("{coverage}\n{}\n", canonical(dir.path())),
    )
    .unwrap();
    fs::write(dir.path().join("main.by"), "print(\"measured\")\n").unwrap();

    let output = in_place(dir.path(), cache.path())
        .arg("--python")
        .arg(&interpreter)
        .args(["--coverage", "coverage.json", "main"])
        .output()
        .expect("failed to spawn by");
    assert_eq!(
        output_text(&output.stdout),
        "measured\n",
        "{}",
        output_text(&output.stderr)
    );
}

/// a module a `PYTHONPATH` entry and a module root both provide is refused: the checker takes it
/// from the `PYTHONPATH`, and a build, which lays the module roots out ahead of it, from the root.
/// the check reports it as `shadowed-first-party-module`, and with that rule off, a run in place
/// refuses it as the build does
#[test]
fn run_in_place_refuses_a_module_python_path_and_a_module_root_both_provide() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let python_path = tempdir().expect("tempdir");
    fs::write(python_path.path().join("shared.py"), "WHO = 'pythonpath'\n").unwrap();
    fs::write(dir.path().join("shared.by"), "WHO: str = \"root\"\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import shared\n\nprint(shared.WHO)\n",
    )
    .unwrap();
    let run = || {
        in_place(dir.path(), cache.path())
            .env("PYTHONPATH", python_path.path())
            .arg("main")
            .output()
            .expect("failed to spawn by")
    };

    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"ordered\"\nversion = \"0\"\n",
    )
    .unwrap();
    let checked = run();
    let stderr = output_text(&checked.stderr);
    assert!(!checked.status.success(), "the program ran:\n{stderr}");
    assert!(checked.stdout.is_empty(), "the program ran:\n{stderr}");
    assert!(
        stderr.contains("Module `shared` resolves to another module once the project is built"),
        "{stderr}"
    );

    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"ordered\"\nversion = \"0\"\n\n\
         [tool.ty.rules]\nshadowed-first-party-module = \"ignore\"\n",
    )
    .unwrap();
    let laid_out = run();
    let stderr = output_text(&laid_out.stderr);
    assert!(!laid_out.status.success(), "the program ran:\n{stderr}");
    assert!(laid_out.stdout.is_empty(), "the program ran:\n{stderr}");
    assert!(
        stderr.contains("`by check` resolves the module `shared` to")
            && stderr.contains("python imports `shared` from"),
        "{stderr}"
    );
}

/// a module root an editable install's `.pth` file also puts among the environment's installed
/// packages is given to a python the program starts on its `PYTHONPATH`, ahead of them, wherever it
/// starts: it imports the project's module of a name the environment installed too, as the checker
/// reads it and as one the built program starts does
#[cfg(unix)]
#[test]
fn run_in_place_gives_a_child_started_elsewhere_the_module_roots_ahead_of_the_installed_packages() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let elsewhere = tempdir().expect("tempdir");
    let environment = tempdir().expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let venv = environment.path().join("venv");
    let created = Command::new(&python)
        .args(["-m", "venv", "--without-pip"])
        .arg(&venv)
        .output()
        .expect("failed to spawn python");
    assert!(created.status.success(), "{}", output_text(&created.stderr));
    let installed = Command::new(venv.join("bin/python"))
        .args(["-c", "import site; print(site.getsitepackages()[0])"])
        .output()
        .expect("failed to spawn the environment's python");
    let installed = PathBuf::from(output_text(&installed.stdout).trim());
    fs::write(installed.join("shared.py"), "NAME = 'installed'\n").unwrap();
    fs::write(
        installed.join("project.pth"),
        format!("{}\n", canonical(dir.path())),
    )
    .unwrap();
    fs::write(dir.path().join("shared.by"), "NAME: str = \"project\"\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import subprocess\n\
         import sys\n\
         \n\
         import shared\n\
         \n\
         code = \"import shared; print(shared.NAME)\"\n\
         child = subprocess.run([sys.executable, \"-c\", code], cwd=sys.argv[1], capture_output=True, text=True)\n\
         print(shared.NAME, child.stdout.strip(), child.stderr.strip())\n",
    )
    .unwrap();

    let output = in_place(dir.path(), cache.path())
        .arg("--python")
        .arg(venv.join("bin/python"))
        .arg("main")
        .arg(elsewhere.path())
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "project project \n", "{stderr}");
}

/// a python the program starts takes its hold on the run directory through a lock file it can only
/// read: a shared lock needs no more
#[cfg(unix)]
#[test]
fn run_in_place_a_child_holds_its_run_directory_through_a_lock_file_it_can_only_read() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    fs::write(dir.path().join("helper.by"), "NAME: str = \"helper\"\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import os\n\
         import subprocess\n\
         import sys\n\
         \n\
         boot = sys.modules['_by_boot']\n\
         project = os.path.dirname(os.path.dirname(boot._RUN))\n\
         os.chmod(os.path.join(project, 'locks', os.path.basename(boot._RUN)), 0o444)\n\
         code = 'import helper; print(helper.NAME)'\n\
         child = subprocess.run([sys.executable, '-c', code], capture_output=True, text=True)\n\
         print(child.stdout.strip(), child.stderr.strip())\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "helper \n", "{stderr}");
}

/// a file run by its path imports from its own directory, as python imports from the directory of
/// the script it runs, and from the module roots behind it: a module of another root's directory of
/// the same name is none of its directory's
#[test]
fn run_in_place_a_script_imports_from_its_own_directory_and_the_module_roots() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"site\"\nversion = \"0\"\n\
                 [tool.ty.environment]\nroot = [\"src\", \"lib\", \".\"]\n",
            ),
            ("src/app/__init__.by", ""),
            ("src/app/near.by", "X: int = 2\n"),
            ("lib/app/helper.by", "X: int = 1\n"),
            (
                "src/app/tool.by",
                "import importlib\nimport importlib.util\n\n\
                 print(importlib.import_module('near').X)\n\
                 try:\n    \
                     importlib.import_module('helper')\n\
                 except ModuleNotFoundError as error:\n    \
                     print(error.name ?? '')\n\
                 print(importlib.util.find_spec('app') is not None)\n",
            ),
        ],
    );

    let output = run_in_place(dir.path(), cache.path(), &["src/app/tool.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "2\nhelper\nTrue\n", "{stderr}");
}

/// the spec of a `.by` module pickles in the program and unpickles in a python it starts, as a
/// `.py` module's does: its loader is by's, named after the module every python of the program
/// finds it in
#[test]
fn run_in_place_a_module_s_spec_pickles_across_the_program_s_pythons() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(dir.path().join("helper.by"), "NAME: str = \"helper\"\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import importlib\n\
         import pickle\n\
         import subprocess\n\
         import sys\n\
         \n\
         helper = importlib.import_module(\"helper\")\n\
         pickled = pickle.dumps(helper.__spec__)\n\
         code = \"import pickle, sys; spec = pickle.loads(sys.stdin.buffer.read()); print(spec.name, type(spec.loader).__name__)\"\n\
         child = subprocess.run([sys.executable, \"-c\", code], input=pickled, capture_output=True)\n\
         print(child.stdout.decode().strip(), child.stderr.decode().strip())\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "helper _ByModuleLoader \n", "{stderr}");
}

/// a module whose transpile the run cache no longer holds is said to be so as it is imported,
/// rather than taken for a `.by` saved since, and is an `ImportError`
#[test]
fn run_in_place_says_a_transpile_is_gone_rather_than_its_by_saved() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(dir.path().join("helper.by"), "NAME: str = \"helper\"\n").unwrap();
    fs::write(
        dir.path().join("main.py"),
        "import os\n\
         import sys\n\
         \n\
         runner = sys.modules['_by_runner']\n\
         os.remove(runner._BY_SOURCES[os.path.realpath('helper.by')])\n\
         try:\n    \
             import helper\n\
         except ImportError:\n    \
             pass\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main.py"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert!(
        stderr.contains("the run cache no longer holds the transpile of")
            && !stderr.contains("no longer matches what it was transpiled from"),
        "{stderr}"
    );
}

/// `multiprocessing`'s spawn starts each worker with the program's interpreter, which imports the
/// program's `__main__` again: a module by its name, and a script by its path, which is a `.by`
/// that runs as the program's modules do, at its lines, rather than as python. either way the
/// worker imports the `.by` modules the work needs
#[test]
fn run_in_place_spawned_workers_import_the_program_again() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("helper.by"),
        "def square(x: int) -> int:\n    return x * x\n",
    )
    .unwrap();
    // a worker that cannot import what it needs is replaced by another, for ever, so the pool is
    // given a while and no longer
    fs::write(
        dir.path().join("pool_main.by"),
        "import multiprocessing\n\
         \n\
         from helper import square\n\
         \n\
         \n\
         def work(x: int | None) -> int:\n    \
             return square(x ?? 0)\n\
         \n\
         \n\
         if __name__ == \"__main__\":\n    \
             with multiprocessing.get_context(\"spawn\").Pool(2) as pool:\n        \
                 print(pool.map_async(work, [1, 2, 3]).get(timeout=120))\n",
    )
    .unwrap();

    for target in ["pool_main.by", "pool_main"] {
        let output = run_in_place(dir.path(), cache.path(), &[target]);
        let stdout = output_text(&output.stdout);
        let stderr = output_text(&output.stderr);
        assert!(output.status.success(), "{target}:\n{stderr}");
        assert_eq!(stdout, "[1, 4, 9]\n", "{target}:\n{stderr}");
    }
}

/// `pkgutil` lists the modules and packages of a directory the program runs in place as its
/// finder finds them, the `.by` ones among them: a module, a package with an `__init__.by`, and a
/// directory the checker reads as a package without an initializer. django finds the management
/// commands of an app this way, and imports one by its name
#[test]
fn run_in_place_pkgutil_lists_the_by_modules_of_a_directory() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"site\"\nversion = \"0\"\n",
    )
    .unwrap();
    let commands = dir.path().join("src/commands");
    fs::create_dir_all(commands.join("with_init")).unwrap();
    fs::create_dir_all(commands.join("directory")).unwrap();
    fs::write(commands.join("__init__.py"), "").unwrap();
    fs::write(
        commands.join("hello.by"),
        "def run(name: str | None = None) -> str:\n    return \"hello \" + (name ?? \"world\")\n",
    )
    .unwrap();
    fs::write(commands.join("plain.py"), "").unwrap();
    fs::write(commands.join("with_init/__init__.by"), "X = 1\n").unwrap();
    fs::write(commands.join("directory/inner.by"), "X = 1\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import importlib\n\
         import pkgutil\n\
         \n\
         import commands\n\
         \n\
         print([(info.name, info.ispkg) for info in pkgutil.iter_modules(commands.__path__)])\n\
         print(importlib.import_module(\"commands.hello\").run())\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        stdout,
        "[('_by_runtime', False), ('directory', True), ('hello', False), ('plain', False), \
         ('with_init', True)]\nhello world\n",
        "{stderr}"
    );
}

/// a reloader that runs the program again in a child each time a module of it is saved, as
/// django's autoreloader runs `manage.py runserver`: the child is started as the program was, a
/// `.by` script by its path, and serves the module as it was saved, which it has `by` transpile
/// again as it imports it
#[test]
fn run_in_place_a_restarted_child_serves_a_saved_edit() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("view.by"),
        "def response(suffix: str | None = None) -> str:\n    return \"first\" + (suffix ?? \"\")\n",
    )
    .unwrap();
    // the child saves the edit itself, where django's waits for the user to, and asks to be
    // restarted for it as django's does when it sees a module it imported change
    fs::write(
        dir.path().join("serve.by"),
        "import os\n\
         import subprocess\n\
         import sys\n\
         \n\
         EDITED = 'def response(suffix: str | None = None) -> str:\\n    return \"edited\" + (suffix ?? \"\")\\n'\n\
         \n\
         if os.environ.get(\"RUN_MAIN\") != \"true\":\n    \
             while True:\n        \
                 child = subprocess.run([sys.executable, *sys.argv], env={**os.environ, \"RUN_MAIN\": \"true\"})\n        \
                 if child.returncode != 3:\n            \
                     sys.exit(child.returncode)\n\
         else:\n    \
             import view\n\
         \n    \
             print(view.response())\n    \
             if view.response() == \"first\":\n        \
                 with open(view.__file__ ?? \"\", \"w\") as handle:\n            \
                     handle.write(EDITED)\n        \
                 sys.exit(3)\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["serve.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "first\nedited\n", "{stderr}");
}

/// a `.by` added while the program runs is imported as a module of the program, by the program and
/// by a python it starts, as django's autoreloader starts one for a view file just written: `by`
/// transpiles it as the run transpiled the rest. a directory made for one below a package root is
/// a package, as the checker reads it
#[test]
fn run_in_place_imports_a_module_added_while_it_runs() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"site\"\nversion = \"0\"\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/pages.by"), "NAME: str = \"pages\"\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import importlib\n\
         import pathlib\n\
         import subprocess\n\
         import sys\n\
         \n\
         here = pathlib.Path(__file__ ?? \"\").parent / \"src\"\n\
         (here / \"views.by\").write_text(\"def hello() -> str:\\n    return 'hello'\\n\")\n\
         (here / \"urls.by\").write_text(\"from views import hello\\n\\ndef page() -> str:\\n    return hello()\\n\")\n\
         (here / \"blog\").mkdir()\n\
         (here / \"blog\" / \"posts.by\").write_text(\"TITLE: str = 'post'\\n\")\n\
         importlib.invalidate_caches()\n\
         urls = importlib.import_module(\"urls\")\n\
         posts = importlib.import_module(\"blog.posts\")\n\
         blog = sys.modules[\"blog\"]\n\
         print(urls.page(), posts.TITLE, type(blog.__path__).__name__)\n\
         code = \"import urls, blog.posts; print(urls.page(), blog.posts.TITLE)\"\n\
         child = subprocess.run([sys.executable, \"-c\", code], capture_output=True, text=True)\n\
         print(child.stdout.strip(), child.stderr.strip())\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "hello post list\nhello post \n", "{stderr}");
}

/// a directory of the module roots holding no basedpython module, as one holding data kept beside
/// the sources does, is a portion of python's namespace package, which a module of its name later
/// on `sys.path`, the standard library's here, is imported ahead of: `by` is not asked about it
#[test]
fn run_in_place_asks_nothing_of_a_directory_holding_no_basedpython_module() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    for data in ["email", "html", "logging"] {
        fs::create_dir(dir.path().join(data)).unwrap();
        fs::write(dir.path().join(data).join("fixture.json"), "{}\n").unwrap();
    }
    fs::write(
        dir.path().join("main.by"),
        "import sys\n\
         \n\
         spawned: list[object] = []\n\
         \n\
         \n\
         def watch(event: str, arguments: tuple[object, ...]) -> None:\n    \
             if event == \"subprocess.Popen\":\n        \
                 spawned.append(arguments[1])\n\
         \n\
         \n\
         sys.addaudithook(watch)\n\
         \n\
         import email.message\n\
         import html\n\
         import logging\n\
         \n\
         print(email.message.__name__, html.escape(\"<\"), logging.getLogger().name, spawned)\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "email.message &lt; root []\n", "{stderr}");
}

/// a directory asked about is asked about again once a basedpython module the run had no entry for
/// is added to it: python imported it as a namespace package while it held none, and imports it as
/// the package the checker reads it as once it holds one
#[test]
fn run_in_place_asks_again_of_a_directory_a_module_was_added_to() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"site\"\nversion = \"0\"\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("src/extra")).unwrap();
    fs::write(dir.path().join("src/extra/data.json"), "{}\n").unwrap();
    fs::write(dir.path().join("src/pages.by"), "NAME: str = \"pages\"\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import importlib\n\
         import pathlib\n\
         import sys\n\
         \n\
         first = importlib.import_module(\"extra\")\n\
         kind = type(first.__path__).__name__\n\
         del sys.modules[\"extra\"]\n\
         here = pathlib.Path(__file__ ?? \"\").parent / \"src\" / \"extra\"\n\
         (here / \"late.by\").write_text(\"NAME: str = 'late'\\n\")\n\
         importlib.invalidate_caches()\n\
         second = importlib.import_module(\"extra\")\n\
         print(kind, type(second.__path__).__name__)\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "_NamespacePath list\n", "{stderr}");
}

/// the import support imports nothing while it answers an import: asked about a directory named as
/// a module it uses, `json` here, that a basedpython module was added to while the program runs, it
/// reads what `by` answers without importing `json`, which it would be asked about again, without
/// end. the checker reads the directory as a package now, ahead of the standard library's `json`,
/// and so does the program
#[test]
fn run_in_place_imports_nothing_while_it_answers_an_import() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"site\"\nversion = \"0\"\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("src/json")).unwrap();
    fs::write(dir.path().join("src/json/fixture.json"), "{}\n").unwrap();
    fs::write(dir.path().join("src/pages.by"), "NAME: str = \"pages\"\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import importlib\n\
         import pathlib\n\
         \n\
         here = pathlib.Path(__file__ ?? \"\").parent / \"src\" / \"json\"\n\
         (here / \"late.by\").write_text(\"NAME: str = 'late'\\n\")\n\
         importlib.invalidate_caches()\n\
         json = importlib.import_module(\"json\")\n\
         print(type(json.__path__).__name__, hasattr(json, \"dumps\"))\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "list False\n", "{stderr}");
}

/// a `.by` added beside a `.py` of the same name while the program runs is not imported: `by run`
/// refuses a project in which the two are one module, and a python the program starts imports the
/// `.py` it imported before, saying why
#[test]
fn run_in_place_refuses_a_by_added_beside_a_py_of_one_module() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    fs::write(dir.path().join("helper.py"), "NAME = 'py'\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import pathlib\n\
         import subprocess\n\
         import sys\n\
         \n\
         import helper\n\
         \n\
         here = pathlib.Path(__file__ ?? \"\").parent\n\
         (here / \"helper.by\").write_text(\"NAME: str = 'by'\\n\")\n\
         code = \"import helper; print(helper.NAME)\"\n\
         child = subprocess.run([sys.executable, \"-c\", code], capture_output=True, text=True)\n\
         print(helper.NAME, child.stdout.strip(), \"they are the same module\" in child.stderr)\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "py py True\n", "{stderr}");
}

/// a module whose source does not parse raises its `SyntaxError` as python raises one, at the `.by`
/// line of it, reloaded once saved with an error. one the build leaves out, which the checker reads
/// without reporting what is wrong in it, is no module of the program however it is named, as it
/// is none of the built program
#[test]
fn run_in_place_raises_a_syntax_error_from_a_module_found_not_to_parse_while_it_runs() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"site\"\nversion = \"0\"\n\n[tool.ty.src]\nexclude = [\"ext\"]\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("ext")).unwrap();
    fs::write(dir.path().join("ext/__init__.by"), "").unwrap();
    fs::write(dir.path().join("ext/broken.by"), "def f(:\n").unwrap();
    fs::write(dir.path().join("mod.by"), "V: int = 1\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import importlib\n\
         \n\
         import mod\n\
         \n\
         for name in ['ext.' + 'broken']:\n    \
             try:\n        \
                 _ = importlib.import_module(name)\n    \
             except ModuleNotFoundError as error:\n        \
                 print(name, type(error).__name__)\n\
         with open(mod.__file__ ?? '', 'w') as saved:\n    \
             saved.write('V = (2\\n')\n\
         try:\n    \
             importlib.reload(mod)\n\
         except SyntaxError as error:\n    \
             print('mod', error.lineno, error.msg)\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout),
        "ext.broken ModuleNotFoundError\n\
         mod 2 unexpected EOF while parsing\n",
        "{stderr}"
    );
}

/// a module added while the program runs that python could not compile raises what python raises
/// as it imports it: a `SyntaxError` for syntax the python it runs on does not have, and for a
/// source that is not utf-8, `IndentationError` and `TabError` for indentation, and the refusal of
/// a null byte, which names no line
#[test]
fn run_in_place_raises_python_s_exception_for_a_module_added_that_python_could_not_compile() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "import importlib\n\
         import os\n\
         \n\
         cases = {\n    \
             'newer': b'x = t\"a\"\\n',\n    \
             'latin': b\"x = '\\xe9'\\n\",\n    \
             'indent': b'x = 1\\n    y = 2\\n',\n    \
             'tabs': b'if True:\\n\\tx = 1\\n \\ty = 2\\n',\n    \
             'null': b'x = 1\\x00\\n',\n\
         }\n\
         for name, source in cases.items():\n    \
             with open(name + '.by', 'wb') as written:\n        \
                 written.write(source)\n    \
             importlib.invalidate_caches()\n    \
             try:\n        \
                 importlib.import_module(name)\n    \
             except SyntaxError as error:\n        \
                 print(name, type(error).__name__, error.lineno)\n    \
             os.remove(name + '.by')\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    // a template string is python 3.14's
    let newer = Command::new(&python)
        .args(["-c", "import sys; print(sys.version_info >= (3, 14))"])
        .output()
        .is_ok_and(|output| output_text(&output.stdout).trim() == "True");
    let expected = format!(
        "{}latin SyntaxError 1\nindent IndentationError 2\ntabs TabError 3\nnull SyntaxError None\n",
        if newer { "" } else { "newer SyntaxError 1\n" }
    );
    assert_eq!(output_text(&output.stdout), expected, "{stderr}");
}

/// a virtual environment kept in the project is the environment's, not the project's: no module
/// added to it while the program runs is asked of `by`, and python finds what is in it
#[cfg(unix)]
#[test]
fn run_in_place_leaves_a_virtual_environment_in_the_project_to_python() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let created = Command::new(&python)
        .args(["-m", "venv", "--without-pip"])
        .arg(dir.path().join(".venv"))
        .output()
        .expect("failed to run python");
    assert!(created.status.success(), "{}", output_text(&created.stderr));
    let installed = Command::new(dir.path().join(".venv/bin/python"))
        .args(["-c", "import site; print(site.getsitepackages()[0])"])
        .output()
        .expect("failed to run python");
    let installed = PathBuf::from(output_text(&installed.stdout).trim());
    fs::write(installed.join("installed.py"), "NAME = 'installed'\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import os\n\
         import sys\n\
         \n\
         import installed\n\
         \n\
         entry = os.path.dirname(installed.__file__ ?? \"\")\n\
         print(installed.NAME, type(sys.path_importer_cache.get(entry)).__name__)\n",
    )
    .unwrap();

    let output = in_place(dir.path(), cache.path())
        .arg("--python")
        .arg(dir.path().join(".venv/bin/python"))
        .arg("main")
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "installed FileFinder\n", "{stderr}");
}

/// the installed packages of a virtual environment kept in the project are where python and the
/// checker read them, after the standard library, in the program and in every python it starts:
/// a module they hold named as one of the standard library's is not the one either imports
#[cfg(unix)]
#[test]
fn run_in_place_reads_the_installed_packages_of_a_virtual_environment_in_the_project_after_the_standard_library()
 {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let elsewhere = tempdir().expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let created = Command::new(&python)
        .args(["-m", "venv", "--without-pip"])
        .arg(dir.path().join(".venv"))
        .output()
        .expect("failed to run python");
    assert!(created.status.success(), "{}", output_text(&created.stderr));
    let installed = Command::new(dir.path().join(".venv/bin/python"))
        .args(["-c", "import site; print(site.getsitepackages()[0])"])
        .output()
        .expect("failed to run python");
    let installed = PathBuf::from(output_text(&installed.stdout).trim());
    fs::write(installed.join("colorsys.py"), "WHO = 'installed'\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import colorsys\n\
         import subprocess\n\
         import sys\n\
         \n\
         code = \"import colorsys; print(getattr(colorsys, 'WHO', 'stdlib'))\"\n\
         child = subprocess.run([sys.executable, \"-c\", code], cwd=sys.argv[1], capture_output=True, text=True)\n\
         print(getattr(colorsys, \"WHO\", \"stdlib\"), child.stdout.strip(), child.stderr.strip())\n",
    )
    .unwrap();

    let output = in_place(dir.path(), cache.path())
        .arg("--python")
        .arg(dir.path().join(".venv/bin/python"))
        .arg("main")
        .arg(elsewhere.path())
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "stdlib stdlib \n", "{stderr}");
}

/// a project checked out into the virtual environment it runs in, as pip checks out an editable
/// install into the environment's `src`, is the project's: a module added to it while the program
/// runs is imported, as it is anywhere else
#[cfg(unix)]
#[test]
fn run_in_place_imports_a_module_added_to_a_project_in_its_virtual_environment() {
    let environment = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let venv = environment.path().join("env");
    let created = Command::new(&python)
        .args(["-m", "venv", "--without-pip"])
        .arg(&venv)
        .output()
        .expect("failed to run python");
    assert!(created.status.success(), "{}", output_text(&created.stderr));
    let project = venv.join("src/project");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("main.by"),
        "import importlib\n\
         import pathlib\n\
         \n\
         here = pathlib.Path(__file__ ?? \"\").parent\n\
         (here / \"app\").mkdir()\n\
         (here / \"app\" / \"views.by\").write_text(\"NAME: str = 'views'\\n\")\n\
         importlib.invalidate_caches()\n\
         print(importlib.import_module(\"app.views\").NAME)\n",
    )
    .unwrap();

    let output = in_place(&project, cache.path())
        .arg("--python")
        .arg(venv.join("bin/python"))
        .arg("main")
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "views\n", "{stderr}");
}

/// the contents of `helper.by` for the reloading tests: `value` answers `value`, and `boom` raises
/// on the line after `gap` empty lines below it
fn reloaded_helper(value: u32, gap: usize) -> String {
    format!(
        "def value(extra: int | None = None) -> int:\n    return {value} + (extra ?? 0)\n\n\n{}\
         def boom() -> int:\n    raise ValueError(\"boom\")\n",
        "\n".repeat(gap)
    )
}

/// a module reloaded after its `.by` was saved runs what was saved, transpiled again, and a
/// traceback through it names the line it is on now
#[test]
fn run_in_place_a_reload_after_an_edit_runs_the_edit() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(dir.path().join("helper.by"), reloaded_helper(1, 0)).unwrap();
    fs::write(
        dir.path().join("main.by"),
        format!(
            "import importlib\n\
             import traceback\n\
             \n\
             import helper\n\
             \n\
             print(helper.value())\n\
             with open(helper.__file__ ?? \"\", \"w\") as handle:\n    \
                 handle.write({:?})\n\
             importlib.reload(helper)\n\
             print(helper.value())\n\
             try:\n    \
                 helper.boom()\n\
             except ValueError:\n    \
                 print(traceback.format_exc().splitlines()[-3].strip())\n",
            reloaded_helper(2, 2)
        ),
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        stdout,
        format!(
            "1\n2\nFile \"{}\", line 8, in boom\n",
            canonical(&dir.path().join("helper.by"))
        ),
        "{stderr}"
    );
}

/// a `.by` saved with an error is not transpiled again: a reload of it runs what was transpiled
/// before, and says why once, however often it is loaded
#[test]
fn run_in_place_a_reload_of_an_edit_that_does_not_check_runs_the_last_transpile() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(dir.path().join("helper.by"), reloaded_helper(1, 0)).unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import importlib\n\
         \n\
         import helper\n\
         \n\
         with open(helper.__file__ ?? \"\", \"w\") as handle:\n    \
             handle.write(\"def value() -> int:\\n    return no_such_name\\n\")\n\
         importlib.reload(helper)\n\
         importlib.reload(helper)\n\
         print(helper.value())\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "1\n", "{stderr}");
    assert_eq!(
        stderr.matches("could not be transpiled again").count(),
        1,
        "{stderr}"
    );
    assert!(stderr.contains("no_such_name"), "{stderr}");
}

/// a `.by` saved so that it checks on its own but breaks a module that imports it is not
/// transpiled again either: the program as `by run` would check it now does not check, so a reload
/// runs what was transpiled before, and says which module it breaks
#[test]
fn run_in_place_a_reload_of_an_edit_that_breaks_an_importer_runs_the_last_transpile() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("helper.by"),
        "def value() -> int:\n    return 1\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import importlib\n\
         \n\
         import helper\n\
         \n\
         \n\
         def total() -> int:\n    \
             return helper.value() + 1\n\
         \n\
         \n\
         print(total())\n\
         with open(helper.__file__ ?? \"\", \"w\") as handle:\n    \
             handle.write(\"def value() -> str:\\n    return 'two'\\n\")\n\
         importlib.reload(helper)\n\
         print(total())\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(stdout, "2\n2\n", "{stderr}");
    assert!(
        stderr.contains("could not be transpiled again") && stderr.contains("main.by:7"),
        "{stderr}"
    );
}

/// a project run in place whose `helper.by` reads `base` from `extra`, a module the program finds
/// only through the environment variables `env` it is started with: `main.py` prints
/// `helper.value()` and then the directory the program runs out of. `dir` holds the project in
/// `proj` and the run cache in `cache`. what was run, and where: the project and the run directory
fn run_in_place_reading_extra(dir: &Path, env: &[(&str, &Path)]) -> (PathBuf, PathBuf) {
    let project = dir.join("proj");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("helper.by"), retranspiled_helper(1)).unwrap();
    fs::write(
        project.join("main.py"),
        "import os\n\
         import sys\n\
         \n\
         import helper\n\
         \n\
         print(helper.value())\n\
         print(os.path.dirname(sys.modules['_by_project'].__file__))\n",
    )
    .unwrap();
    let mut command = in_place(&project, &dir.join("cache"));
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.arg("main.py").output().expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    let mut lines = stdout.lines();
    assert_eq!(lines.next(), Some("41"), "{stdout}");
    let run = PathBuf::from(
        lines
            .next()
            .unwrap_or_else(|| panic!("no run directory:\n{stdout}")),
    );
    (project, run)
}

/// [`run_in_place_reading_extra`] with `extra` in a directory of its own, `dir/extra`, on the
/// program's `PYTHONPATH`
fn run_in_place_with_python_path(dir: &Path) -> (PathBuf, PathBuf) {
    let extra = dir.join("extra");
    fs::create_dir_all(&extra).unwrap();
    fs::write(extra.join("extra.py"), "base = 40\n").unwrap();
    run_in_place_reading_extra(dir, &[("PYTHONPATH", &extra)])
}

/// the contents of `helper.by` for [`run_in_place_reading_extra`]: `value` answers `base`
/// and `step`
fn retranspiled_helper(step: u32) -> String {
    format!("from extra import base\n\ndef value() -> int:\n    return base + {step}\n")
}

/// `by retranspile RUN FILES` in `project`, with `PYTHONPATH` and `VIRTUAL_ENV` left out of its
/// environment
fn retranspile(project: &Path, run: &Path, files: &[&str]) -> std::process::Output {
    by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env_remove("PYTHONPATH")
        .env_remove("VIRTUAL_ENV")
        .arg("retranspile")
        .arg(run)
        .args(files)
        .current_dir(project)
        .output()
        .expect("failed to spawn by")
}

/// a module transpiled again is checked with the `PYTHONPATH` the run was started with, which the
/// run records, not with the one whatever asks has: asked with none, `extra` still resolves
#[test]
fn retranspile_checks_a_module_with_the_python_path_the_run_recorded() {
    let dir = tempdir().expect("tempdir");
    let (project, run) = run_in_place_with_python_path(dir.path());
    fs::write(project.join("helper.by"), retranspiled_helper(2)).unwrap();

    let output = retranspile(&project, &run, &["helper.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "{stdout}{stderr}");
    let answer: serde_json::Value = serde_json::from_str(stdout.trim_end()).unwrap();
    assert_eq!(answer["source"], "helper.by", "{answer}");
    let key = answer["key"]
        .as_str()
        .unwrap_or_else(|| panic!("refused: {answer}"));
    assert!(
        fs::read_to_string(key).unwrap().contains("base + 2"),
        "{answer}"
    );
}

/// a module added while the program runs is checked with every environment variable reading the
/// project asked for as the run started, as it was then, whatever the program has set since: a
/// configuration value's `$EXTRA`, and the user's configuration directory
#[test]
fn run_in_place_checks_a_module_added_with_the_environment_the_run_started_with() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let empty = tempdir().expect("tempdir");
    let strict = tempdir().expect("tempdir");
    fs::create_dir_all(empty.path().join("ty")).unwrap();
    fs::write(empty.path().join("ty/ty.toml"), "").unwrap();
    fs::create_dir_all(strict.path().join("ty")).unwrap();
    fs::write(
        strict.path().join("ty/ty.toml"),
        "[rules]\nused-underscore-name = \"error\"\n",
    )
    .unwrap();
    write_project(
        dir.path(),
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n\
                 [tool.ty.environment]\nextra-paths = [\"$EXTRA\"]\n",
            ),
            ("vendor_a/dep.py", "X = 1\n"),
            ("vendor_b/other.py", "Y = 2\n"),
            (
                "main.by",
                "import importlib\nimport os\nimport pathlib\nimport sys\n\n\
                 os.environ['EXTRA'] = 'vendor_b'\n\
                 os.environ['XDG_CONFIG_HOME'] = sys.argv[1]\n\
                 pathlib.Path('added.by').write_text('import dep\\n\\n_x = dep.X\\nVALUE = _x + 2\\n')\n\
                 importlib.invalidate_caches()\n\
                 print(importlib.import_module('added').VALUE)\n",
            ),
        ],
    );
    let output = in_place(dir.path(), cache.path())
        .env("EXTRA", "vendor_a")
        .env("XDG_CONFIG_HOME", empty.path())
        .arg("main")
        .arg(strict.path())
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(output_text(&output.stdout), "3\n", "{stderr}");
}

/// a check of a module added while the program runs that a later run of the program finds in its
/// run directory is answered again only while the user's configuration it was made with still
/// holds: a configuration made strict since has the module checked again, and refused
#[test]
fn run_in_place_checks_a_module_added_again_once_the_user_s_configuration_changes() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let configuration = tempdir().expect("tempdir");
    fs::create_dir_all(configuration.path().join("ty")).unwrap();
    fs::write(configuration.path().join("ty/ty.toml"), "").unwrap();
    write_project(
        dir.path(),
        &[(
            "main.by",
            "import importlib\nimport pathlib\n\n\
             pathlib.Path('added.by').write_text('_x = 1\\nVALUE = _x + 2\\n')\n\
             importlib.invalidate_caches()\n\
             print(importlib.import_module('added').VALUE)\n",
        )],
    );
    let run = || {
        let _ = fs::remove_file(dir.path().join("added.by"));
        in_place(dir.path(), cache.path())
            .env(user_config_directory_env_var(), configuration.path())
            .arg("main")
            .output()
            .expect("failed to spawn by")
    };
    let first = run();
    let stderr = output_text(&first.stderr);
    assert!(first.status.success(), "by run failed:\n{stderr}");
    assert_eq!(output_text(&first.stdout), "3\n", "{stderr}");

    fs::write(
        configuration.path().join("ty/ty.toml"),
        "[rules]\nused-underscore-name = \"error\"\n",
    )
    .unwrap();
    let second = run();
    let stderr = output_text(&second.stderr);
    assert!(
        !second.status.success(),
        "the module was imported:\n{stderr}"
    );
    assert!(stderr.contains("used-underscore-name"), "{stderr}");
}

/// with `HOME` set empty, the user's configuration directory is the home directory's `.config`,
/// as etcetera finds it from the password database, and never the `.config` of the directory `by`
/// runs in: a project's own `.config/ty/ty.toml` is no user configuration
#[test]
fn check_reads_no_user_configuration_from_the_project_under_an_empty_home() {
    let dir = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            (
                ".config/ty/ty.toml",
                "[rules]\nused-underscore-name = \"error\"\n",
            ),
            ("main.by", "_x = 1\nprint(_x)\n"),
        ],
    );
    let output = by_command()
        .env_remove("XDG_CONFIG_HOME")
        .env("HOME", "")
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("check")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    assert!(
        !stdout.contains("error[used-underscore-name]"),
        "the project's .config was read as the user's:\n{stdout}"
    );
}

/// a run directory is the same whatever `HOME` is where no user configuration is read: the
/// directory the environment would find one in makes no difference to the run
#[test]
fn run_in_place_keeps_one_run_directory_whatever_home_is_without_a_user_configuration() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let homes = [tempdir().expect("tempdir"), tempdir().expect("tempdir")];
    write_project(dir.path(), &[("main.by", "print(1)\n")]);
    for home in &homes {
        let output = in_place(dir.path(), cache.path())
            .env_remove("XDG_CONFIG_HOME")
            .env("HOME", home.path())
            .arg("main")
            .output()
            .expect("failed to spawn by");
        let stderr = output_text(&output.stderr);
        assert!(output.status.success(), "by run failed:\n{stderr}");
    }
    let runs: Vec<_> = walkdir::WalkDir::new(cache.path())
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_dir()
                && entry
                    .path()
                    .parent()
                    .is_some_and(|parent| parent.ends_with("runs"))
        })
        .collect();
    assert_eq!(runs.len(), 1, "{runs:?}");
}

/// what `by retranspile` printed: one json answer a line, in the order the files were named
fn retranspile_answers(output: &std::process::Output) -> Vec<serde_json::Value> {
    output_text(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("not json: {line}")))
        .collect()
}

/// each file is answered on its own: a `.by` added to the project since the run started is
/// transpiled as the run transpiled the rest, beside a module transpiled again, and one that is
/// none of the project's sources is refused. a directory no run made is no run directory, and
/// refuses every file
#[test]
fn retranspile_refuses_a_file_that_is_not_one_of_the_project_s_sources() {
    let dir = tempdir().expect("tempdir");
    let (project, run) = run_in_place_with_python_path(dir.path());
    fs::write(project.join("added.by"), "x: int = 1\n").unwrap();
    fs::create_dir_all(project.join(".hidden")).unwrap();
    fs::write(project.join(".hidden/copy.by"), "x: int = 1\n").unwrap();

    let output = retranspile(
        &project,
        &run,
        &[".hidden/copy.by", "added.by", "helper.by"],
    );
    assert!(!output.status.success());
    let answers = retranspile_answers(&output);
    assert_eq!(answers.len(), 3, "{answers:?}");
    assert_eq!(answers[0]["source"], ".hidden/copy.by", "{answers:?}");
    assert!(
        answers[0]["refused"]
            .as_str()
            .is_some_and(|refused| refused.contains("not one of the project's `.by` sources")),
        "{answers:?}"
    );
    assert!(answers[1]["key"].is_string(), "{answers:?}");
    assert!(answers[2]["key"].is_string(), "{answers:?}");

    let nothing = dir.path().join("nothing");
    fs::create_dir_all(&nothing).unwrap();
    let output = retranspile(&project, &nothing, &["helper.by"]);
    assert!(!output.status.success());
    let answers = retranspile_answers(&output);
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert!(
        answers[0]["refused"]
            .as_str()
            .is_some_and(|refused| refused.contains("is not a run directory of the run cache")),
        "{answers:?}"
    );
}

/// a run directory whose record another build of `by` wrote is refused for that, however that
/// build spells the rest of the record: one naming its build, and one naming none where this build
/// names it
#[test]
fn retranspile_refuses_a_run_another_build_recorded() {
    let dir = tempdir().expect("tempdir");
    let (project, run) = run_in_place_with_python_path(dir.path());
    fs::write(project.join("helper.by"), retranspiled_helper(2)).unwrap();
    let record_path = run.join("_by_run.json");
    let recorded: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&record_path).unwrap()).unwrap();
    let refused = |record: &serde_json::Value| {
        fs::write(&record_path, serde_json::to_string(record).unwrap()).unwrap();
        let output = retranspile(&project, &run, &["helper.by"]);
        assert!(!output.status.success());
        let answers = retranspile_answers(&output);
        assert_eq!(answers.len(), 1, "{answers:?}");
        answers[0]["refused"]
            .as_str()
            .unwrap_or_else(|| panic!("not refused: {answers:?}"))
            .to_owned()
    };

    let mut other = recorded.clone();
    other["build"]["byBuild"] = "0123456789abcdef".into();
    other["build"]["addedLater"] = true.into();
    other["addedLater"] = true.into();
    let refusal = refused(&other);
    assert!(
        refusal.contains("transpiled by by 0123456789abcdef"),
        "{refusal}"
    );

    let mut unnamed = recorded;
    unnamed["build"]
        .as_object_mut()
        .expect("the record's build is an object")
        .remove("byBuild");
    unnamed["build"]["writtenBy"] = "0123456789abcdef".into();
    let refusal = refused(&unnamed);
    assert!(refusal.contains("another build of by"), "{refusal}");
}

/// `by retranspile` records what it answered for each module it transpiled again beside the
/// transpile, byte for byte as it printed it, and nothing for a module it refused
#[test]
fn retranspile_records_its_answer_beside_the_transpile() {
    let dir = tempdir().expect("tempdir");
    let (project, run) = run_in_place_with_python_path(dir.path());
    fs::write(project.join("helper.by"), retranspiled_helper(2)).unwrap();
    fs::create_dir_all(project.join(".hidden")).unwrap();
    fs::write(project.join(".hidden/copy.by"), "x: int = 1\n").unwrap();

    let output = retranspile(&project, &run, &["helper.by", ".hidden/copy.by"]);
    let answers = retranspile_answers(&output);
    let key = answers[0]["key"]
        .as_str()
        .unwrap_or_else(|| panic!("refused: {answers:?}"));
    let printed = output_text(&output.stdout);
    let first_line = printed.split_inclusive('\n').next().unwrap();
    assert_eq!(
        fs::read_to_string(Path::new(key).with_extension("json")).unwrap(),
        first_line
    );
    let recorded: Vec<_> = files_below(&run.join("retranspiled"))
        .into_iter()
        .filter(|file| {
            file.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
}

/// what `by retranspile` found is kept in the run directory, and answers whatever asks while
/// everything it read is as it was: asked again, it checks nothing. a file the check read changed
/// since, though no module was saved, and a source added since, each make it check again
#[test]
fn retranspile_answers_from_an_earlier_check_while_nothing_it_read_has_changed() {
    let dir = tempdir().expect("tempdir");
    let (project, run) = run_in_place_with_python_path(dir.path());
    fs::write(project.join("helper.by"), retranspiled_helper(2)).unwrap();
    let check = run.join("_by_check.json");
    let refused = |answers: &[serde_json::Value]| {
        answers[0]["diagnostics"]
            .as_array()
            .is_some_and(|lines| lines.iter().any(|line| line == "kept"))
    };
    // what an earlier check found, marked so an answer read from it can be told apart from one
    // checked again
    let keep_marked = || {
        let mut kept: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&check).unwrap()).unwrap();
        kept["blocking"] = serde_json::json!(["kept"]);
        fs::write(&check, kept.to_string()).unwrap();
    };

    let answers = retranspile_answers(&retranspile(&project, &run, &["helper.by"]));
    assert!(answers[0]["key"].is_string(), "{answers:?}");
    keep_marked();
    let answers = retranspile_answers(&retranspile(&project, &run, &["helper.by"]));
    assert!(refused(&answers), "{answers:?}");

    fs::write(dir.path().join("extra/extra.py"), "base = 50\n").unwrap();
    let answers = retranspile_answers(&retranspile(&project, &run, &["helper.by"]));
    assert!(answers[0]["key"].is_string(), "{answers:?}");
    keep_marked();
    fs::write(project.join("other.by"), "x: int = 1\n").unwrap();
    let answers = retranspile_answers(&retranspile(&project, &run, &["helper.by"]));
    assert!(answers[0]["key"].is_string(), "{answers:?}");
}

/// the answer for a module the program had `by` transpile again itself, on a reload, is in the run
/// directory beside the transpile, for whatever reads the run directory to learn of it
#[test]
fn run_in_place_a_reload_after_an_edit_records_the_answer_in_the_run_directory() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(dir.path().join("helper.by"), reloaded_helper(1, 0)).unwrap();
    fs::write(
        dir.path().join("main.py"),
        format!(
            "import importlib\n\
             import os\n\
             import sys\n\
             \n\
             import helper\n\
             \n\
             with open(helper.__file__, 'w') as handle:\n    \
                 handle.write({:?})\n\
             importlib.reload(helper)\n\
             print(helper.value())\n\
             print(os.path.dirname(sys.modules['_by_project'].__file__))\n",
            reloaded_helper(2, 2)
        ),
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main.py"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    let mut lines = stdout.lines();
    assert_eq!(lines.next(), Some("2"), "{stdout}");
    let run = PathBuf::from(lines.next().unwrap());
    let recorded: Vec<_> = files_below(&run.join("retranspiled"))
        .into_iter()
        .filter(|file| {
            file.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    let answer: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(run.join("retranspiled").join(&recorded[0])).unwrap(),
    )
    .unwrap();
    assert_eq!(
        answer["byPath"].as_str(),
        Some(canonical(&dir.path().join("helper.by")).as_str()),
        "{answer}"
    );
    assert_eq!(
        Path::new(answer["key"].as_str().unwrap()),
        run.join("retranspiled")
            .join(recorded[0].with_extension("py")),
        "{answer}"
    );
}

/// `by server`, started in `dir` with no `PYTHONPATH` or `VIRTUAL_ENV`, asked `method` with
/// `params` once it is initialized: its answer's `result`
fn ask_by_server(dir: &Path, method: &str, params: &serde_json::Value) -> serde_json::Value {
    let mut child = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env_remove("PYTHONPATH")
        .env_remove("VIRTUAL_ENV")
        .arg("server")
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn by server");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
    send_lsp(
        &mut stdin,
        &serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"processId": null, "rootUri": null, "capabilities": {}}}),
    );
    let answer = loop {
        let message = receive_lsp(&mut stdout);
        if message["id"] == 1 && message.get("method").is_none() {
            send_lsp(
                &mut stdin,
                &serde_json::json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
            );
            send_lsp(
                &mut stdin,
                &serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": method, "params": params}),
            );
        } else if message["id"] == 2 && message.get("method").is_none() {
            break message;
        } else if let Some(id) = message
            .get("id")
            .filter(|_| message.get("method").is_some())
        {
            // a request of the server's own, which it waits on before it answers ours
            let result = match message["params"]["items"].as_array() {
                Some(items) => serde_json::Value::Array(vec![serde_json::Value::Null; items.len()]),
                None => serde_json::Value::Null,
            };
            send_lsp(
                &mut stdin,
                &serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result}),
            );
        }
    };
    send_lsp(
        &mut stdin,
        &serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown"}),
    );
    send_lsp(
        &mut stdin,
        &serde_json::json!({"jsonrpc": "2.0", "method": "exit"}),
    );
    drop(stdin);
    let _ = child.wait();
    answer["result"].clone()
}

/// the language server's `by/retranspile` answers what `by retranspile` answers, from the same
/// run directory, whatever environment the server was started in: a saved module transpiled
/// again, its answer recorded beside the transpile, and a `.by` that is none of the project's
/// sources refused
#[test]
fn the_server_retranspiles_a_module_of_a_program_run_in_place_as_by_retranspile_does() {
    let dir = tempdir().expect("tempdir");
    let (project, run) = run_in_place_with_python_path(dir.path());
    fs::write(project.join("helper.by"), retranspiled_helper(2)).unwrap();
    fs::create_dir_all(project.join(".hidden")).unwrap();
    fs::write(project.join(".hidden/copy.by"), "x: int = 1\n").unwrap();
    let helper = canonical(&project.join("helper.by"));
    let hidden = canonical(&project.join(".hidden/copy.by"));
    // a temporary directory's path holds nothing a uri escapes
    let uri = |path: &str| {
        if cfg!(windows) {
            format!("file:///{}", path.replace('\\', "/"))
        } else {
            format!("file://{path}")
        }
    };

    let answers = ask_by_server(
        &project,
        "by/retranspile",
        &serde_json::json!({
            "textDocuments": [{"uri": uri(&helper)}, {"uri": uri(&hidden)}],
            "runDirectory": run,
        }),
    );

    let printed = retranspile_answers(&retranspile(&project, &run, &[&helper, &hidden]));
    assert_eq!(answers, serde_json::Value::Array(printed), "{answers}");
    let key = answers[0]["key"]
        .as_str()
        .unwrap_or_else(|| panic!("refused: {answers}"));
    assert!(
        fs::read_to_string(key).unwrap().contains("base + 2"),
        "{answers}"
    );
    let recorded: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(Path::new(key).with_extension("json")).unwrap())
            .unwrap();
    assert_eq!(recorded, answers[0]);
    assert!(
        answers[1]["refused"]
            .as_str()
            .is_some_and(|refused| refused.contains("not one of the project's `.by` sources")),
        "{answers}"
    );
}

/// a module transpiled again is checked against the environment the run found, which the run
/// records, not against the one whatever asks finds: asked with no `VIRTUAL_ENV`, the package
/// the run's virtual environment holds still resolves
#[test]
fn retranspile_checks_a_module_against_the_environment_the_run_found() {
    let dir = tempdir().expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let venv = dir.path().join("venv");
    let created = Command::new(&python)
        .args(["-m", "venv", "--without-pip"])
        .arg(&venv)
        .output()
        .expect("failed to spawn python");
    assert!(created.status.success(), "{}", output_text(&created.stderr));
    let interpreter = venv.join(if cfg!(windows) {
        "Scripts/python.exe"
    } else {
        "bin/python"
    });
    let site = Command::new(&interpreter)
        .args([
            "-c",
            "import sysconfig; print(sysconfig.get_paths()['purelib'])",
        ])
        .output()
        .expect("failed to spawn the environment's python");
    let site = PathBuf::from(output_text(&site.stdout).trim());
    fs::write(site.join("extra.py"), "base = 40\n").unwrap();
    let (project, run) = run_in_place_reading_extra(dir.path(), &[("VIRTUAL_ENV", &venv)]);
    fs::write(project.join("helper.by"), retranspiled_helper(2)).unwrap();

    let output = retranspile(&project, &run, &["helper.by"]);
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "{stdout}{stderr}");
    let answer: serde_json::Value = serde_json::from_str(stdout.trim_end()).unwrap();
    assert!(answer["key"].is_string(), "{answer}");
}

/// the modules, separated by whitespace, that whoever installed them says the interpreter
/// `$PYTHON` names can import. a test that needs one fails when it cannot import it, rather
/// than skipping as it does on an interpreter that was not given it
const BY_TEST_PYTHON_PROVIDES: &str = "BY_TEST_PYTHON_PROVIDES";

/// whether `python` can import `module`. an interpreter `BY_TEST_PYTHON_PROVIDES` says can
/// import it and cannot fails the test
fn imports(python: &str, module: &str) -> bool {
    let importable = Command::new(python)
        .args(["-c", &format!("import {module}")])
        .status()
        .is_ok_and(|status| status.success());
    let provided = std::env::var(BY_TEST_PYTHON_PROVIDES)
        .is_ok_and(|provided| provided.split_whitespace().any(|name| name == module));
    assert!(
        importable || !provided,
        "`{python}` cannot import {module}, which {BY_TEST_PYTHON_PROVIDES} says it can"
    );
    importable
}

/// The interpreter the coverage tests run on, and whether it can import
/// coverage.py: `$PYTHON` when it is set, as for every python-executing test,
/// and `python3` otherwise.
fn coverage_interpreter() -> (String, bool) {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let importable = imports(&python, "coverage");
    (python, importable)
}

/// The cores coverage.py can measure with on `python`, decided as coverage.py
/// decides it: `ctrace` needs its C tracer, which its build for free-threaded
/// python 3.13 lacks, and `sysmon` needs `sys.monitoring`, which python 3.12 added
fn coverage_cores(python: &str) -> Vec<String> {
    let output = Command::new(python)
        .args([
            "-c",
            "import coverage.env\n\
             try:\n    from coverage.tracer import CTracer\nexcept ImportError:\n    pass\n\
             else:\n    print('ctrace')\n\
             if coverage.env.PYBEHAVIOR.pep669:\n    print('sysmon')",
        ])
        .output()
        .expect("failed to spawn python");
    assert!(output.status.success(), "{}", output_text(&output.stderr));
    output_text(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// A project with a transpiled module that runs only partly, a hand-written
/// `.py` the build carries over, and an entry point calling into both.
fn project_with_partly_covered_modules(dir: &Path) {
    let package = dir.join("pkg");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.py"), "").unwrap();
    fs::write(
        package.join("calc.by"),
        "def add(a: int, b: int) -> int:\n    if a > 100:\n        return -1\n    return a + b\n",
    )
    .unwrap();
    fs::write(
        package.join("plain.py"),
        "def helper() -> int:\n    return 3\n\n\ndef never() -> int:\n    return 4\n",
    )
    .unwrap();
    fs::write(
        dir.join("main.by"),
        "from pkg.calc import add\nfrom pkg.plain import helper\n\nprint(add(1, helper()))\n",
    )
    .unwrap();
}

/// `relative`, written with `/`, as a path under `root` that uses the platform's separator,
/// which is how `by` names a project file
fn project_file(root: &Path, relative: &str) -> PathBuf {
    root.join(relative.split('/').collect::<PathBuf>())
}

/// The `DA:` lines of `file`'s record in an LCOV `report`, or `None` when it has
/// no record.
fn lcov_lines<'a>(report: &'a str, file: &Path) -> Option<Vec<&'a str>> {
    let header = format!("SF:{}", file.display());
    let record = report
        .split("end_of_record")
        .find(|record| record.lines().any(|line| line == header))?;
    Some(
        record
            .lines()
            .filter(|line| line.starts_with("DA:"))
            .collect(),
    )
}

/// coverage.py measures the generated python, and what reaches the report is
/// the `.by` it was written from — the file and lines an editor shows — and the
/// project's own `.py` rather than the staged copy of it that ran, which is gone
/// once the run ends
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped leg must say why it skipped, or it reads as a pass"
)]
fn run_coverage_reports_by_lines_and_project_files() {
    let (python, importable) = coverage_interpreter();
    let dir = tempdir().expect("tempdir");
    project_with_partly_covered_modules(dir.path());
    let project = dunce::canonicalize(dir.path()).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args([
            "run",
            "--python",
            &python,
            "--coverage",
            "out/report.lcov",
            "main",
        ])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);

    if !importable {
        eprintln!("only checking the refusal: {python} cannot import coverage");
        assert!(
            !output.status.success(),
            "ran without coverage.py:\n{stderr}"
        );
        assert!(
            stderr.contains("cannot import") && stderr.contains("pip install coverage"),
            "the refusal says neither what is missing nor how to get it:\n{stderr}"
        );
        assert!(!dir.path().join("out/report.lcov").exists());
        return;
    }
    assert!(
        output.status.success(),
        "by run --coverage failed:\n{stderr}"
    );
    assert_eq!(output_text(&output.stdout).trim(), "4");
    let report = fs::read_to_string(dir.path().join("out/report.lcov")).expect("a report");

    assert_eq!(
        lcov_lines(&report, &project_file(&project, "pkg/calc.by")),
        Some(vec!["DA:1,1", "DA:2,1", "DA:3,0", "DA:4,1"]),
        "calc.by is reported on its own lines:\n{report}"
    );
    assert_eq!(
        lcov_lines(&report, &project.join("main.by")),
        Some(vec!["DA:1,1", "DA:2,1", "DA:4,1"]),
        "{report}"
    );
    assert_eq!(
        lcov_lines(&report, &project_file(&project, "pkg/plain.py")),
        Some(vec!["DA:1,1", "DA:2,1", "DA:5,1", "DA:6,0"]),
        "the staged copy is reported as the project file:\n{report}"
    );
    let named: Vec<&str> = report
        .lines()
        .filter_map(|line| line.strip_prefix("SF:"))
        .collect();
    assert!(
        named
            .iter()
            .all(|file| Path::new(file).starts_with(&project)),
        "a file outside the project — the runner, a staged copy — was reported: {named:?}"
    );
    assert!(
        !dir.path().join(".coverage").exists(),
        "coverage.py left a data file of its own beside the project"
    );
}

/// the class a typed dict literal lowers to is made as the module starts, not where the type is
/// written, so a function that never ran is reported as never having run, the line its
/// annotation is on included
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_coverage_does_not_count_a_synthesized_class_as_its_types_line() {
    let (python, importable) = coverage_interpreter();
    if !importable {
        eprintln!("skipping: {python} cannot import coverage");
        return;
    }
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "def never():\n    print(\"never\")\n    y: {\"p\": int} = {\"p\": 1}\n    print(y)\n\n\
         def main():\n    print(\"ok\")\n",
    )
    .unwrap();
    let project = dunce::canonicalize(dir.path()).unwrap();

    let report = coverage_report(dir.path(), &python, "ok\n");
    let lines = lcov_lines(&report, &project.join("main.by")).expect("main.by is reported");
    for line in ["DA:2,0", "DA:3,0", "DA:4,0"] {
        assert!(lines.contains(&line), "`{line}` is missing:\n{report}");
    }
}

/// The report of a `by run --coverage main` of `dir` with `python`, which can
/// import coverage.py, after checking the run succeeded and printed `stdout`.
fn coverage_report(dir: &Path, python: &str, stdout: &str) -> String {
    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args([
            "run",
            "--python",
            python,
            "--coverage",
            "report.lcov",
            "main",
        ])
        .current_dir(dir)
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert!(
        output.status.success(),
        "by run --coverage failed:\n{stderr}"
    );
    assert_eq!(output_text(&output.stdout), stdout, "{stderr}");
    fs::read_to_string(dir.join("report.lcov"))
        .unwrap_or_else(|error| panic!("no report ({error}):\n{stderr}"))
}

/// the project's coverage configuration names project files, and a hand-written
/// `.py` runs as its project file, so `source` takes it in and `omit` leaves it out
/// as it does a `.by`
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_coverage_applies_the_configuration_to_project_files() {
    let (python, importable) = coverage_interpreter();
    if !importable {
        eprintln!("skipping: {python} cannot import coverage");
        return;
    }
    let dir = tempdir().expect("tempdir");
    project_with_partly_covered_modules(dir.path());
    let project = dunce::canonicalize(dir.path()).unwrap();

    fs::write(
        dir.path().join("pyproject.toml"),
        "[tool.coverage.run]\nsource = [\"pkg\"]\n",
    )
    .unwrap();
    let report = coverage_report(dir.path(), &python, "4\n");
    assert_eq!(
        lcov_lines(&report, &project_file(&project, "pkg/plain.py")),
        Some(vec!["DA:1,1", "DA:2,1", "DA:5,1", "DA:6,0"]),
        "{report}"
    );
    assert_eq!(
        lcov_lines(&report, &project.join("main.by")),
        None,
        "main.by is outside `source`:\n{report}"
    );

    fs::write(
        dir.path().join("pyproject.toml"),
        "[tool.coverage.run]\nomit = [\"pkg/plain.py\"]\n",
    )
    .unwrap();
    let report = coverage_report(dir.path(), &python, "4\n");
    assert_eq!(
        lcov_lines(&report, &project_file(&project, "pkg/plain.py")),
        None,
        "pkg/plain.py is omitted:\n{report}"
    );
    assert!(
        lcov_lines(&report, &project_file(&project, "pkg/calc.by")).is_some(),
        "{report}"
    );
}

/// coverage.py reports a `.py` under `source` that never ran, and a `.by` that
/// never ran is reported the same way, on every core coverage.py measures with
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_coverage_reports_a_by_module_that_never_ran() {
    let (python, importable) = coverage_interpreter();
    if !importable {
        eprintln!("skipping: {python} cannot import coverage");
        return;
    }
    let dir = tempdir().expect("tempdir");
    project_with_partly_covered_modules(dir.path());
    fs::write(
        dir.path().join("pkg/unused.by"),
        "def unused() -> int:\n    return 5\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("pyproject.toml"),
        "[tool.coverage.run]\nsource = [\"pkg\"]\n",
    )
    .unwrap();
    let project = dunce::canonicalize(dir.path()).unwrap();

    let cores = coverage_cores(&python);
    assert!(
        !cores.is_empty(),
        "coverage.py has no core to test on {python}"
    );
    for core in &cores {
        let output = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env("COVERAGE_CORE", core)
            .args([
                "run",
                "--python",
                &python,
                "--coverage",
                "report.lcov",
                "main",
            ])
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by");
        let stderr = output_text(&output.stderr);
        assert!(output.status.success(), "{core}: by run failed:\n{stderr}");
        assert!(
            !stderr.contains("CoverageWarning"),
            "{core}: coverage.py warned:\n{stderr}"
        );
        let report = fs::read_to_string(dir.path().join("report.lcov")).expect("a report");
        assert_eq!(
            lcov_lines(&report, &project_file(&project, "pkg/unused.by")),
            Some(vec!["DA:1,0", "DA:2,0"]),
            "{core}: {report}"
        );
    }

    fs::write(
        dir.path().join("pyproject.toml"),
        "[tool.coverage.run]\nsource = [\"pkg\"]\nomit = [\"pkg/unused.by\"]\n",
    )
    .unwrap();
    let report = coverage_report(dir.path(), &python, "4\n");
    assert_eq!(
        lcov_lines(&report, &project_file(&project, "pkg/unused.by")),
        None,
        "pkg/unused.by is omitted:\n{report}"
    );
}

/// a hand-written `.py` runs as its project file, so a traceback through it
/// names that file rather than a copy in a directory gone once the run ends
#[test]
fn run_names_a_hand_written_module_s_project_file_in_a_traceback() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("helper.py"),
        "def fail() -> None:\n    raise ValueError(\"no\")\n\nwhere = __file__\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import helper\n\nprint(helper.where)\nhelper.fail()\n",
    )
    .unwrap();
    let project = dunce::canonicalize(dir.path()).unwrap();
    let helper = project.join("helper.py");

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert_eq!(
        dunce::canonicalize(stdout.trim()).ok(),
        Some(helper.clone()),
        "`__file__` names a staged copy:\n{stdout}\n{stderr}"
    );
    let raised_in = stderr
        .lines()
        .filter_map(|line| line.trim().strip_prefix("File \""))
        .filter_map(|line| line.split('"').next())
        .next_back()
        .expect("a traceback");
    assert_eq!(
        dunce::canonicalize(raised_in).ok(),
        Some(helper),
        "the traceback names a staged copy:\n{stderr}"
    );
}

/// with branch coverage on, coverage.py records the arcs between lines rather
/// than the lines, and the report still names the `.by` lines that ran
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_coverage_reports_lines_when_branches_are_measured() {
    let (python, importable) = coverage_interpreter();
    if !importable {
        eprintln!("skipping: {python} cannot import coverage");
        return;
    }
    let dir = tempdir().expect("tempdir");
    project_with_partly_covered_modules(dir.path());
    fs::write(
        dir.path().join("pyproject.toml"),
        "[tool.coverage.run]\nbranch = true\n",
    )
    .unwrap();
    let project = dunce::canonicalize(dir.path()).unwrap();

    let report = coverage_report(dir.path(), &python, "4\n");
    assert_eq!(
        lcov_lines(&report, &project_file(&project, "pkg/calc.by")),
        Some(vec!["DA:1,1", "DA:2,1", "DA:3,0", "DA:4,1"]),
        "{report}"
    );
}

/// a program has not ended until its other threads have and its `atexit`
/// handlers have run, and what they run is measured too
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_coverage_measures_threads_and_exit_handlers() {
    let (python, importable) = coverage_interpreter();
    if !importable {
        eprintln!("skipping: {python} cannot import coverage");
        return;
    }
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "import atexit\nimport threading\nimport time\n\ndef late():\n    time.sleep(0.2)\n    print(\"late\")\n\ndef bye():\n    print(\"bye\")\n\natexit.register(bye)\nthreading.Thread(target=late).start()\n",
    )
    .unwrap();
    let project = dunce::canonicalize(dir.path()).unwrap();

    let report = coverage_report(dir.path(), &python, "late\nbye\n");
    let lines = lcov_lines(&report, &project.join("main.by")).expect("main.by is reported");
    for ran in ["DA:6,1", "DA:7,1", "DA:10,1"] {
        assert!(lines.contains(&ran), "{ran} is not covered:\n{report}");
    }
}

/// a python the program starts is measured as the program is, with the coverage
/// configuration the program read wherever it starts, here outside the project, and
/// the report holds what it ran: the program itself imports neither module
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_coverage_measures_a_python_the_program_starts() {
    let (python, importable) = coverage_interpreter();
    if !importable {
        eprintln!("skipping: {python} cannot import coverage");
        return;
    }
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[tool.coverage.run]\nomit = [\"*omitted.by\"]\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("helper.by"),
        "def child():\n    print(\"child\")\n\n\ndef never():\n    print(\"never\")\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("omitted.by"),
        "def child():\n    print(\"omitted\")\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import subprocess\nimport sys\n\n\
         code = \"import helper, omitted; helper.child(); omitted.child()\"\n\
         subprocess.run([sys.executable, \"-c\", code], cwd=\"..\", check=True)\n",
    )
    .unwrap();
    let project = dunce::canonicalize(dir.path()).unwrap();

    let report = coverage_report(dir.path(), &python, "child\nomitted\n");
    assert_eq!(
        lcov_lines(&report, &project.join("helper.by")),
        Some(vec!["DA:1,1", "DA:2,1", "DA:5,1", "DA:6,0"]),
        "{report}"
    );
    assert_eq!(
        lcov_lines(&report, &project.join("omitted.by")),
        None,
        "{report}"
    );
}

/// with coverage.py's `concurrency = ["multiprocessing"]`, what a process `multiprocessing`
/// starts runs is reported with the program's, whether it is a python of its own or forked off
/// the program, and no data file of coverage.py's is left in the project
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_coverage_measures_the_processes_multiprocessing_starts() {
    let (python, importable) = coverage_interpreter();
    if !importable {
        eprintln!("skipping: {python} cannot import coverage");
        return;
    }
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[tool.coverage.run]\nconcurrency = [\"multiprocessing\"]\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("helper.by"),
        "def spawned():\n    print(\"spawned\")\n\n\ndef forked():\n    print(\"forked\")\n",
    )
    .unwrap();
    // fork is a method on posix alone
    fs::write(
        dir.path().join("main.by"),
        "import multiprocessing\nimport sys\n\nimport helper\n\n\
         if __name__ == \"__main__\":\n    \
             spawned = multiprocessing.get_context(\"spawn\").Process(target=helper.spawned)\n    \
             spawned.start()\n    \
             spawned.join()\n    \
             if sys.platform != \"win32\":\n        \
                 forked = multiprocessing.get_context(\"fork\").Process(target=helper.forked)\n        \
                 forked.start()\n        \
                 forked.join()\n",
    )
    .unwrap();
    let project = dunce::canonicalize(dir.path()).unwrap();

    let expected = if cfg!(unix) {
        "spawned\nforked\n"
    } else {
        "spawned\n"
    };
    let report = coverage_report(dir.path(), &python, expected);
    let lines = lcov_lines(&report, &project.join("helper.by")).expect("helper.by is reported");
    assert!(lines.contains(&"DA:2,1"), "{report}");
    if cfg!(unix) {
        assert!(lines.contains(&"DA:6,1"), "{report}");
    }
    let left: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".coverage"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// a python the program starts that outlives `by run` finds nowhere to write what it
/// measured, and says nothing of it
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_coverage_lets_a_python_that_outlives_the_run_end_quietly() {
    let (python, importable) = coverage_interpreter();
    if !importable {
        eprintln!("skipping: {python} cannot import coverage");
        return;
    }
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "import subprocess\nimport sys\n\n\
         subprocess.Popen([sys.executable, \"-c\", \"import time; time.sleep(1)\"])\n",
    )
    .unwrap();

    // the output is read until the child, which holds it too, ends
    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args([
            "run",
            "--python",
            &python,
            "--coverage",
            "report.lcov",
            "main",
        ])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        !stderr.contains("Traceback") && !stderr.contains("Exception ignored"),
        "{stderr}"
    );
    assert!(dir.path().join("report.lcov").is_file(), "{stderr}");
}

/// a test runner compiles a test module itself, rewriting its assertions, and the
/// report still names the `.by` and its lines
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_coverage_maps_a_module_a_test_runner_compiled() {
    let (python, importable) = coverage_interpreter();
    let pytest = imports(&python, "pytest");
    if !importable || !pytest {
        eprintln!("skipping: {python} cannot import both coverage and pytest");
        return;
    }
    let dir = tempdir().expect("tempdir");
    project_with_partly_covered_modules(dir.path());
    fs::create_dir_all(dir.path().join("tests")).unwrap();
    fs::write(
        dir.path().join("tests/test_calc.by"),
        "from pkg.calc import add\n\n\ndef test_add():\n    assert add(1, 2) == 3\n\n\ndef test_big():\n    assert add(1000, 2) == -1\n",
    )
    .unwrap();
    let project = dunce::canonicalize(dir.path()).unwrap();
    let report = project.join("report.lcov");

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("run")
        .args(["--python", &python, "--coverage"])
        .arg(&report)
        .args(["pytest", "-q", "-p", "no:cacheprovider"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(
        output.status.success(),
        "by run --coverage pytest failed:\n{}\n{}",
        output_text(&output.stdout),
        output_text(&output.stderr)
    );
    let report = fs::read_to_string(&report).expect("a report");
    assert_eq!(
        lcov_lines(&report, &project_file(&project, "tests/test_calc.by")),
        Some(vec!["DA:1,1", "DA:4,1", "DA:5,1", "DA:8,1", "DA:9,1"]),
        "{report}"
    );
    assert_eq!(
        lcov_lines(&report, &project_file(&project, "pkg/calc.by")),
        Some(vec!["DA:1,1", "DA:2,1", "DA:3,1", "DA:4,1"]),
        "{report}"
    );
}

/// one function of a `pstats` snapshot: where it is, how often it was called (the
/// calls that were not recursive first), and where it was called from
#[derive(Debug)]
struct Profiled {
    file: String,
    line: u32,
    name: String,
    primitive_calls: u64,
    calls: u64,
    callers: Vec<ProfiledFunction>,
}

/// a function as a `pstats` snapshot names it: its file, first line and name
type ProfiledFunction = (String, u32, String);

/// the functions of the `pstats` snapshot at `snapshot`, as python's `pstats` reads
/// them
fn profiled_functions(python: &str, snapshot: &Path) -> Vec<Profiled> {
    let output = Command::new(python)
        .args([
            "-c",
            "import json, pstats, sys\n\
             stats = pstats.Stats(sys.argv[1]).stats\n\
             print(json.dumps([[function, cc, nc, list(callers)] \
             for function, (cc, nc, _, _, callers) in stats.items()]))",
        ])
        .arg(snapshot)
        .output()
        .expect("python runs");
    assert!(
        output.status.success(),
        "pstats could not read {}:\n{}",
        snapshot.display(),
        output_text(&output.stderr)
    );
    let rows: Vec<(ProfiledFunction, u64, u64, Vec<ProfiledFunction>)> =
        serde_json::from_slice(&output.stdout).expect("json");
    rows.into_iter()
        .map(
            |((file, line, name), primitive_calls, calls, callers)| Profiled {
                file,
                line,
                name,
                primitive_calls,
                calls,
                callers,
            },
        )
        .collect()
}

/// the import support of a program run in place leaves the program's modules to it: a module of
/// the project named as one of the standard library's that the runner reports an error or lists a
/// directory with is the project's in the program and in a python it starts, as the checker reads
/// it, and a python it starts holds one copy of each module that keeps state of the process's
#[test]
fn run_in_place_leaves_the_standard_library_s_modules_to_the_program() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    for name in ["traceback", "pkgutil"] {
        fs::write(
            dir.path().join(format!("{name}.by")),
            format!("WHO: str = \"project {name}\"\n"),
        )
        .unwrap();
    }
    fs::write(
        dir.path().join("child.py"),
        "import gc\n\
         import signal, subprocess, sys, threading\n\
         import traceback, pkgutil\n\
         \n\
         copies = sorted(\n    \
             {m.__name__ for m in gc.get_objects() if type(m) is type(sys) and sys.modules.get(m.__name__) is not m}\n\
         )\n\
         stateful = ['locale', 'selectors', 'signal', 'subprocess', 'threading', 'warnings']\n\
         print(traceback.WHO, pkgutil.WHO, [name for name in copies if name in stateful])\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import subprocess\n\
         import sys\n\
         \n\
         import pkgutil\n\
         import traceback\n\
         \n\
         print(traceback.WHO, pkgutil.WHO)\n\
         child = subprocess.run([sys.executable, 'child.py'], capture_output=True, text=True)\n\
         print(child.stdout.strip(), child.stderr.strip())\n",
    )
    .unwrap();

    let output = run_in_place(dir.path(), cache.path(), &["main"]);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout),
        "project traceback project pkgutil\n\
         project traceback project pkgutil [] \n",
        "{stderr}"
    );
}

/// under `PYTHONSAFEPATH`, which keeps python from putting the directory of what it runs at the
/// head of `sys.path`, the program still finds the project's modules through the module roots on
/// its `PYTHONPATH`, as the built program and plain python given that `PYTHONPATH` do: a module runs,
/// and a file run by its path imports nothing of its own directory, which is no module root
#[test]
fn run_in_place_runs_a_program_under_pythonsafepath() {
    let dir = tempdir().expect("tempdir");
    let cache = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    write_project(
        dir.path(),
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n\
                 [tool.ty.environment]\nroot = [\"src\"]\n",
            ),
            ("src/helper.by", "X: int = 1\n"),
            (
                "src/main.by",
                "import importlib.util\n\nprint(importlib.util.find_spec('helper') is None)\n",
            ),
            ("tools/near.by", "Y: int = 2\n"),
            (
                "tools/tool.by",
                "import importlib.util\n\n\
                 print(importlib.util.find_spec('helper') is None, importlib.util.find_spec('near') is None)\n",
            ),
        ],
    );
    let module = in_place(dir.path(), cache.path())
        .env("PYTHONSAFEPATH", "1")
        .arg("main")
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&module.stderr);
    assert!(module.status.success(), "by run failed:\n{stderr}");
    assert_eq!(output_text(&module.stdout), "False\n", "{stderr}");
    let script = in_place(dir.path(), cache.path())
        .env("PYTHONSAFEPATH", "1")
        .arg("tools/tool.by")
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&script.stderr);
    assert!(script.status.success(), "by run failed:\n{stderr}");
    assert_eq!(output_text(&script.stdout), "False True\n", "{stderr}");
}

/// the modules a profile is measured and written with, and coverage.py, are the installation's,
/// whatever the project names a module of its own: the profile and the report are written all the
/// same, and a project module named as one the profile is written with is the one the program
/// imports
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped leg must say why it skipped, or it reads as a pass"
)]
fn run_measures_with_the_installation_s_modules_beside_project_modules_named_as_them() {
    let (python, importable) = coverage_interpreter();
    let dir = tempdir().expect("tempdir");
    for name in ["ast", "cProfile", "coverage", "pathlib"] {
        fs::write(dir.path().join(format!("{name}.py")), "NAME = 'project'\n").unwrap();
    }
    fs::write(
        dir.path().join("main.by"),
        "import ast\n\
         import pathlib\n\
         \n\
         \n\
         def step(n: int) -> int:\n    return n + 1\n\
         \n\
         \n\
         print(ast.NAME, pathlib.NAME, step(1))\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("measured.by"),
        "def step(n: int) -> int:\n    return n + 1\n\n\nprint(step(1))\n",
    )
    .unwrap();
    let run = |flag: &str, written: &str, module: &str| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(["run", "--python", &python, flag, written, module])
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by")
    };

    let output = run("--profile", "out/run.pstat", "main");
    let stderr = output_text(&output.stderr);
    assert!(
        output.status.success(),
        "by run --profile failed:\n{stderr}"
    );
    assert_eq!(
        output_text(&output.stdout),
        "project project 2\n",
        "{stderr}"
    );
    let functions = profiled_functions(&python, &dir.path().join("out/run.pstat"));
    let main = project_file(&dunce::canonicalize(dir.path()).unwrap(), "main.by")
        .display()
        .to_string();
    assert!(
        functions
            .iter()
            .any(|function| function.file == main && function.name == "step"),
        "{functions:#?}"
    );

    if !importable {
        eprintln!("only checking the profile: {python} cannot import coverage");
        return;
    }
    let output = run("--coverage", "out/report.lcov", "measured");
    let stderr = output_text(&output.stderr);
    assert!(
        output.status.success(),
        "by run --coverage failed:\n{stderr}"
    );
    assert_eq!(output_text(&output.stdout), "2\n", "{stderr}");
    let report = fs::read_to_string(dir.path().join("out/report.lcov")).expect("a report");
    let measured = project_file(&dunce::canonicalize(dir.path()).unwrap(), "measured.by");
    assert!(
        report.contains(&format!("SF:{}", measured.display())),
        "{report}"
    );
}

/// a profile viewer finds a function's source by the file and line the snapshot
/// names it by, so a function of a transpiled module is named by its `.by` and the
/// line it starts at there, and one of a carried-over `.py` by the project's file
/// rather than the staged copy that ran, which is gone once the run ends
#[test]
fn run_profile_names_functions_by_their_project_files() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let dir = tempdir().expect("tempdir");
    let package = dir.path().join("pkg");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.py"), "").unwrap();
    fs::write(
        package.join("calc.by"),
        "def fib(n: int) -> int:\n    if n < 2:\n        return n\n    return fib(n - 1) + fib(n - 2)\n",
    )
    .unwrap();
    fs::write(
        package.join("plain.py"),
        "def helper() -> int:\n    return 3\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "from pkg.calc import fib\nfrom pkg.plain import helper\n\n\nclass Worker:\n    def work(self, n: int) -> int:\n        return fib(n) + helper()\n\n\nprint(Worker().work(10))\n",
    )
    .unwrap();
    let project = dunce::canonicalize(dir.path()).unwrap();
    let file = |relative: &str| project_file(&project, relative).display().to_string();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args([
            "run",
            "--python",
            &python,
            "--profile",
            "out/run.pstat",
            "main",
        ])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert!(
        output.status.success(),
        "by run --profile failed:\n{stderr}"
    );
    assert_eq!(output_text(&output.stdout), "58\n", "{stderr}");
    let functions = profiled_functions(&python, &dir.path().join("out/run.pstat"));
    let find = |file: &str, name: &str| {
        functions
            .iter()
            .find(|function| function.file == file && function.name == name)
            .unwrap_or_else(|| panic!("no {name} in {file}: {functions:#?}"))
    };

    let fib = find(&file("pkg/calc.by"), "fib");
    assert_eq!(fib.line, 1);
    assert_eq!((fib.primitive_calls, fib.calls), (1, 177));
    let work = find(&file("main.by"), "work");
    assert_eq!(work.line, 6);
    assert!(
        fib.callers
            .contains(&(file("main.by"), 6, "work".to_owned()))
            && fib
                .callers
                .contains(&(file("pkg/calc.by"), 1, "fib".to_owned())),
        "fib is called by work and by itself: {:?}",
        fib.callers
    );
    let helper = find(&file("pkg/plain.py"), "helper");
    assert_eq!(helper.line, 1);
    assert_eq!(
        helper.callers,
        [(file("main.by"), 6, "work".to_owned())],
        "the caller is named the same way"
    );
    let staged: Vec<&String> = functions
        .iter()
        .flat_map(|function| {
            std::iter::once(&function.file).chain(function.callers.iter().map(|(file, ..)| file))
        })
        .filter(|named| {
            ["main.py", "calc.py", "plain.py"]
                .iter()
                .any(|copy| named.ends_with(copy))
                && **named != file("pkg/plain.py")
        })
        .collect();
    assert!(staged.is_empty(), "a staged copy is named: {staged:?}");
}

/// the runtime's helpers are named `<by runtime>`, at the line of `_by_runtime.py` they start
/// on and by their own names, whether the transpiler wrote them into a module at a root or they
/// ran from the copy of the runtime beside a package's modules: one helper is one function
/// wherever it ran from, and none is named as line 0 of the module it was written into, which a
/// viewer opens at the module's first line
#[test]
fn run_profile_names_the_runtime_s_helpers_by_the_runtime() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let dir = tempdir().expect("tempdir");
    let package = dir.path().join("pkg");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();
    fs::write(
        package.join("util.by"),
        "def twice(x: int | None) -> int:\n    return x!! * 2\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "from pkg.util import twice\n\n\ndef first(xs: list[int] | None) -> int:\n    return xs!![0]\n\n\nprint(twice(first([3])))\n",
    )
    .unwrap();
    let project = dunce::canonicalize(dir.path()).unwrap();
    let main = project.join("main.by").display().to_string();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--python", &python, "--profile", "run.pstat", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert!(
        output.status.success(),
        "by run --profile failed:\n{stderr}"
    );
    assert_eq!(output_text(&output.stdout), "6\n", "{stderr}");
    let functions = profiled_functions(&python, &dir.path().join("run.pstat"));

    let runtime = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../by_transforms/src/runtime/_by_runtime.py"),
    )
    .expect("the runtime's source");
    let runtime: Vec<&str> = runtime.lines().collect();
    let helper = |name: &str| {
        let found: Vec<&Profiled> = functions
            .iter()
            .filter(|function| function.file == "<by runtime>" && function.name == name)
            .collect();
        found
    };

    // called from `main.py` and from `pkg/util.py`: one function
    let unwrap = helper("_force_unwrap");
    assert_eq!(unwrap.len(), 1, "{functions:#?}");
    let unwrap = unwrap[0];
    assert!(
        runtime[unwrap.line as usize - 1].starts_with("def _force_unwrap("),
        "line {} of the runtime is {:?}",
        unwrap.line,
        runtime[unwrap.line as usize - 1]
    );
    let callers: Vec<&str> = unwrap
        .callers
        .iter()
        .map(|(_, _, name)| name.as_str())
        .collect();
    assert!(
        callers.contains(&"first") && callers.contains(&"twice"),
        "{callers:?}"
    );

    // two methods of a helper written into `main.py` are two functions, each at its own line
    for (name, text) in [
        ("__init__", "    def __init__(self, namespace, names):"),
        ("__getattr__", "    def __getattr__(self, name):"),
    ] {
        assert!(
            helper(name)
                .iter()
                .any(|function| runtime[function.line as usize - 1] == text),
            "no {name} at {text:?}: {functions:#?}"
        );
    }

    let at_line_0: Vec<&Profiled> = functions
        .iter()
        .filter(|function| {
            function.file == main && function.line == 0 && function.name != "<module>"
        })
        .collect();
    assert!(at_line_0.is_empty(), "{at_line_0:#?}");
}

/// the functions of `functions` in a file of by's own python, or called from one
fn by_s_own(functions: &[Profiled]) -> Vec<&Profiled> {
    let by_s = |file: &str| {
        [
            "_by_runner.py",
            "_by_repl.py",
            "_by_pytest.py",
            "_by_coverage_plugin.py",
        ]
        .iter()
        .any(|name| file.ends_with(name))
    };
    functions
        .iter()
        .filter(|function| {
            by_s(&function.file) || function.callers.iter().any(|(file, ..)| by_s(file))
        })
        .collect()
}

/// a profile is the program's: the loader the runner puts on every staged module is
/// folded into python's import machinery, which called it, as python's own finder and
/// loader are there under `python main.py`; the runner ending the profile and writing
/// it is not in it; and neither is the traceback the runner prints for an exception the
/// program did not catch, which python prints once the program has ended
#[test]
fn run_profile_leaves_out_by_s_own_machinery() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let dir = tempdir().expect("tempdir");
    let package = dir.path().join("pkg");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();
    fs::write(
        package.join("calc.by"),
        "def double(n: int) -> int:\n    return n * 2\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "from pkg.calc import double\n\n\nprint(double(2))\nraise ValueError('done')\n",
    )
    .unwrap();
    let project = dunce::canonicalize(dir.path()).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--python", &python, "--profile", "run.pstat", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("ValueError: done"), "{stderr}");
    let functions = profiled_functions(&python, &dir.path().join("run.pstat"));

    let calc = project_file(&project, "pkg/calc.by").display().to_string();
    assert!(
        functions
            .iter()
            .any(|function| function.file == calc && function.name == "double"),
        "{functions:#?}"
    );
    assert_eq!(by_s_own(&functions).len(), 0, "{:#?}", by_s_own(&functions));
    let machinery: Vec<&Profiled> = functions
        .iter()
        .filter(|function| {
            function.name.contains("'disable' of '_lsprof.Profiler'")
                || function.file.ends_with("traceback.py")
        })
        .collect();
    assert!(machinery.is_empty(), "{machinery:#?}");
    // what the runner's finder did is python's import machinery's: each function is
    // called as often as it was, by a function that is in the profile
    for function in &functions {
        if function.callers.is_empty() {
            continue;
        }
        for (file, line, name) in &function.callers {
            assert!(
                functions
                    .iter()
                    .any(|caller| (&caller.file, &caller.line, &caller.name) == (file, line, name)),
                "{function:#?} is called by {name} in {file}, which is not in the profile"
            );
        }
    }
}

/// a test runner compiles a test module itself, and the module's own top level is
/// still named by the `.by`
#[test]
fn run_profile_maps_a_module_a_test_runner_compiled() {
    let dir = tempdir().expect("tempdir");
    let Some(python) = pytest_project(dir.path()) else {
        return;
    };
    let project = dunce::canonicalize(dir.path()).unwrap();
    let snapshot = project.join("tests.pstat");

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("run")
        .args(["--python", &python, "--profile"])
        .arg(&snapshot)
        .args(["pytest", "-q", "-p", "no:cacheprovider"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    // the project's tests fail on purpose; the profile is written all the same
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        output_text(&output.stderr)
    );
    let functions = profiled_functions(&python, &snapshot);
    let test_module = project_file(&project, "tests/test_calc.by")
        .display()
        .to_string();
    for name in ["<module>", "test_sum"] {
        assert!(
            functions
                .iter()
                .any(|function| function.file == test_module && function.name == name),
            "no {name} in {test_module}: {functions:#?}"
        );
    }
    assert!(
        !functions
            .iter()
            .any(|function| function.name == "test_sum" && function.file != test_module),
        "the test module's transpile is named: {functions:#?}"
    );
    // pytest's plugin is pytest's to call, and is folded into what called it
    assert_eq!(by_s_own(&functions).len(), 0, "{:#?}", by_s_own(&functions));
}

/// what a `by repl` session in `dir` printed, and how it ended, given `input` on its standard
/// input, which is not a terminal: no prompts are written
fn repl_session(dir: &Path, input: &str, extra: &[&str]) -> (Option<i32>, String, String) {
    repl_session_of(by_command(), dir, input, extra)
}

/// [`repl_session`], of `by` as `command` starts it
fn repl_session_of(
    mut command: Command,
    dir: &Path,
    input: &str,
    extra: &[&str],
) -> (Option<i32>, String, String) {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let mut child = command
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env("NO_COLOR", "1")
        .args(["repl", "--python", &python])
        .args(extra)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn by");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("the session reads its input");
    let output = child.wait_with_output().expect("the session ends");
    (
        output.status.code(),
        output_text(&output.stdout),
        output_text(&output.stderr),
    )
}

/// a project with a `.by` module for a session to import
fn project_with_a_module(dir: &Path) {
    let package = dir.join("pkg");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.py"), "").unwrap();
    fs::write(
        package.join("calc.by"),
        "def fib(n: int) -> int:\n    if n < 2:\n        return n\n    return fib(n - 1) + fib(n - 2)\n\n\ndef ratio(a: int, b: int) -> float:\n    return a / b\n",
    )
    .unwrap();
}

/// each input is checked as the continuation of the inputs before it: a name defined earlier
/// is defined, a `let` stays read-only, and an expression's value is printed
#[test]
fn repl_checks_each_input_as_the_session_s_continuation() {
    let dir = tempdir().expect("tempdir");
    project_with_a_module(dir.path());
    let (status, stdout, stderr) = repl_session(
        dir.path(),
        "let rate = 0.2\n\
         def taxed(amount: float) -> float:\n    return amount * (1 + rate)\n\n\
         taxed(10.0)\n\
         rate = 0.3\n\
         rate\n\
         from pkg.calc import fib\n\
         fib(10)\n\
         def main():\n    print(\"main ran\")\n\n\
         print('done')\n",
        &[],
    );
    assert_eq!(status, Some(0), "{stderr}");
    assert_eq!(stdout, "12.0\n0.2\n55\ndone\n", "{stderr}");
    // the refused input is reported against itself, and the declaration it breaks against the
    // input that made it
    assert!(
        stderr.contains("error[invalid-assignment]")
            && stderr.contains("--> <by-input-4>:1:1")
            && stderr.contains("::: <by-input-1>:1:1"),
        "{stderr}"
    );
}

/// an input that raises prints a traceback whose frames are the inputs and the project's
/// modules, at their own lines, and the session goes on
#[test]
fn repl_reports_an_exception_at_the_inputs_lines() {
    let dir = tempdir().expect("tempdir");
    project_with_a_module(dir.path());
    let (status, stdout, stderr) = repl_session(
        dir.path(),
        "from pkg.calc import ratio\n\
         def share(total: int, parts: int) -> float:\n    return ratio(total, parts)\n\n\
         share(1, 0)\n\
         'still here'\n",
        &[],
    );
    assert_eq!(status, Some(0), "{stderr}");
    assert_eq!(stdout, "'still here'\n", "{stderr}");
    let calc = project_file(&dunce::canonicalize(dir.path()).unwrap(), "pkg/calc.by")
        .display()
        .to_string();
    assert!(
        stderr.contains("  File \"<by-input-3>\", line 1, in <module>\n    share(1, 0)\n"),
        "{stderr}"
    );
    assert!(
        stderr.contains(
            "  File \"<by-input-2>\", line 2, in share\n    return ratio(total, parts)\n"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!(
            "  File \"{calc}\", line 8, in ratio\n    return a / b\n"
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains("ZeroDivisionError: division by zero"),
        "{stderr}"
    );
    assert!(!stderr.contains("_by_repl.py"), "{stderr}");
}

/// an input sent framed, as a terminal frames a paste, is one input whatever blank lines it
/// holds; the lines after it that the program reads with `input()` are the program's; and
/// the session's exit status is what `sys.exit` was given
#[test]
fn repl_takes_a_framed_input_whole_and_hands_input_lines_to_the_program() {
    let dir = tempdir().expect("tempdir");
    let (status, stdout, stderr) = repl_session(
        dir.path(),
        "\x1b[200~def total() -> int:\n    first = 1\n\n    return first + 1\n\x1b[201~\n\
         total()\n\
         name = input()\n\
         basedpython\n\
         name\n\
         import sys\n\
         sys.exit(3)\n\
         'never'\n",
        &[],
    );
    assert_eq!(status, Some(3), "{stderr}");
    assert_eq!(stdout, "2\n'basedpython'\n", "{stderr}");
}

/// as in python's repl, each expression statement of an input prints its value, not only the
/// last: those on one line, and those in a block, but not those in a function's body
#[test]
fn repl_prints_the_value_of_every_expression_statement() {
    let dir = tempdir().expect("tempdir");
    let (status, stdout, stderr) = repl_session(
        dir.path(),
        "1; 2\n\
         x = 3; x\n\
         for i in range(2):\n    i\n\n\
         def quiet() -> None:\n    4\n\n\
         quiet()\n\
         None\n",
        &[],
    );
    assert_eq!(status, Some(0), "{stderr}");
    assert_eq!(stdout, "1\n2\n3\n0\n1\n", "{stderr}");
}

/// a line that opens a block, starts a clause after one, decorates a definition, leaves a
/// bracket or a triple-quoted string open or ends in `\` waits for the next line, and a block
/// runs at the blank line after it, whatever statement opened it
#[test]
fn repl_waits_for_the_rest_of_every_kind_of_input() {
    let dir = tempdir().expect("tempdir");
    let (status, stdout, stderr) = repl_session(
        dir.path(),
        "try:\n    int(\"x\")\nexcept ValueError:\n    print(\"caught\")\n\n\
         match 3:\n    case 3:\n        print(\"three\")\n\n\
         class Box:\n    size = 2\n\n\
         def deco(f):\n    return f\n\n\
         @deco\ndef twice(x: int) -> int:\n    return x * 2\n\n\
         twice(Box.size)\n\
         flag = len(\"\") > 0\n\
         if flag:\n    print(\"if\")\nelif not flag:\n    print(\"elif\")\nelse:\n    print(\"else\")\n\n\
         for i in range(1):\n    pass\nelse:\n    print(\"for else\")\n\n\
         with open(\"data.txt\", \"w\") as f:\n    f.write(\"x\")\n\n\
         async def fetch() -> int:\n    return 5\n\n\
         import asyncio\n\
         asyncio.run(fetch())\n\
         total = (1 +\n    2)\n\
         total\n\
         text = \"\"\"a\nb\"\"\"\n\
         text\n\
         value = 1 + \\\n    2\n\
         value\n",
        &[],
    );
    assert_eq!(status, Some(0), "{stderr}");
    assert_eq!(
        stdout, "caught\nthree\n4\nelif\nfor else\n1\n5\n3\n'a\\nb'\n3\n",
        "{stderr}"
    );
}

/// the session's module is the project's own code, so a `sealed` class declared in it can be
/// subclassed in a later input, as in any module of the project
#[test]
fn repl_s_module_is_first_party() {
    let dir = tempdir().expect("tempdir");
    project_with_a_module(dir.path());
    let (status, stdout, stderr) = repl_session(
        dir.path(),
        "\x1b[200~sealed class Shape:\n    pass\n\x1b[201~\n\
         \x1b[200~class Circle(Shape):\n    pass\n\x1b[201~\n\
         type(Circle()).__name__\n",
        &[],
    );
    assert_eq!(status, Some(0), "{stderr}");
    assert_eq!(stdout, "'Circle'\n", "{stderr}");
}

/// `--session-file` holds the inputs that ran, and not one the checker refused, for an
/// editor's console to complete against
#[test]
fn repl_session_file_holds_the_inputs_that_ran() {
    let dir = tempdir().expect("tempdir");
    let (status, _, stderr) = repl_session(
        dir.path(),
        "let rate = 0.2\nrate = 0.3\nx = rate * 2\n",
        &["--session-file", "session.by"],
    );
    assert_eq!(status, Some(0), "{stderr}");
    assert_eq!(
        fs::read_to_string(dir.path().join("session.by")).expect("the session file"),
        "let rate = 0.2\nx = rate * 2\n"
    );
}

/// a package whose module `app.main` imports a sibling relatively, for a session to start in
fn project_with_a_program(dir: &Path) {
    let package = dir.join("app");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();
    fs::write(
        package.join("helpers.by"),
        "def double(x: int) -> int:\n    return x * 2\n",
    )
    .unwrap();
    fs::write(
        package.join("main.by"),
        "from .helpers import double\n\nlet base = 21\nanswer = double(base)\nprint(f\"answer is {answer}\")\n\n\ndef main():\n    print(\"main ran\")\n",
    )
    .unwrap();
}

/// with `--module`, the session starts in a module of the project: it runs first, as
/// `__main__` and as `by run` runs it but for its `def main`, and each input is its
/// continuation — its names are defined, its `let` stays read-only, and its relative import
/// resolves, in the check and when the session runs
#[test]
fn repl_starts_in_a_module() {
    let dir = tempdir().expect("tempdir");
    project_with_a_program(dir.path());
    let (status, stdout, stderr) = repl_session(
        dir.path(),
        "answer + 1\n\
         base = 1\n\
         from .helpers import double as twice\n\
         twice(base)\n\
         main()\n\
         (__name__, __package__, __file__.endswith('main.by'))\n",
        &["--module", "app.main", "--session-file", "session.by"],
    );
    assert_eq!(status, Some(0), "{stderr}");
    assert_eq!(
        stdout, "answer is 42\n43\n42\nmain ran\n('__main__', 'app', True)\n",
        "{stderr}"
    );
    // the refused input is reported against itself, and the declaration it breaks against the
    // module's own file
    let main = Path::new("app").join("main.by").display().to_string();
    assert!(
        stderr.contains("error[invalid-assignment]")
            && stderr.contains("--> <by-input-2>:1:1")
            && stderr.contains(&format!("::: {main}:3:1")),
        "{stderr}"
    );
    // the session's source starts with the module's
    let session = fs::read_to_string(dir.path().join("session.by")).expect("the session file");
    assert!(
        session.starts_with("from .helpers import double\n")
            && session.ends_with("main()\n(__name__, __package__, __file__.endswith('main.by'))\n"),
        "{session}"
    );
}

/// `--module` takes the path of a file, as `by run` does, and starts in it as `python -i` starts
/// in a script: as `__main__` in no package, with its own directory at the head of `sys.path`,
/// `sys.argv[0]` the path as it was typed and `__file__` that path made absolute
#[test]
fn repl_starts_in_a_file_given_by_its_path_as_a_script() {
    let dir = tempdir().expect("tempdir");
    project_with_a_program(dir.path());
    let scripts = dir.path().join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    fs::write(
        scripts.join("start.by"),
        "import os\nimport sys\n\nhere = os.path.basename(sys.path[0])\nprint('started')\n",
    )
    .unwrap();
    let (status, stdout, stderr) = repl_session(
        dir.path(),
        "(__name__, __package__, __spec__, here, sys.argv[0])\n\
         __file__ == os.path.join(os.getcwd(), 'scripts', 'start.by')\n",
        &["--module", "scripts/start.by"],
    );
    assert_eq!(status, Some(0), "{stderr}");
    assert_eq!(
        stdout, "started\n('__main__', None, None, 'scripts', 'scripts/start.by')\nTrue\n",
        "{stderr}"
    );
}

/// a module the project does not have is no session to start in
#[test]
fn repl_does_not_start_in_a_module_the_project_does_not_have() {
    let dir = tempdir().expect("tempdir");
    project_with_a_program(dir.path());
    let (status, stdout, stderr) = repl_session(dir.path(), "1\n", &["--module", "app.nowhere"]);
    assert_ne!(status, Some(0), "{stderr}");
    assert_eq!(stdout, "");
    assert!(
        stderr.contains("no module named `app.nowhere` in the project"),
        "{stderr}"
    );
}

/// what a `by repl` session in `dir`, with its run cache in `cache`, printed, and how it ended, as
/// [`repl_session`] says
fn repl_in_place_session(
    dir: &Path,
    cache: &Path,
    input: &str,
    extra: &[&str],
) -> (Option<i32>, String, String) {
    let mut command = by_command();
    command.envs(cache_home(cache));
    repl_session_of(command, dir, input, extra)
}

/// a session run in place imports the project's modules where they are: a module's `__file__` is
/// the project's, the session runs in the directory it was started in, a python it starts imports
/// the project's `.by` modules too, and what it writes through a package's `__path__` is written
/// into the project, with nothing to carry back when it ends
#[test]
fn repl_in_place_imports_the_project_s_modules_where_they_are() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    project_with_a_module(dir.path());
    let before = sources_below(dir.path());
    let (status, stdout, stderr) = repl_in_place_session(
        dir.path(),
        cache.path(),
        "import os\nimport subprocess\nimport sys\nimport pkg.calc\n\
         pkg.calc.__file__ == os.path.join(os.getcwd(), 'pkg', 'calc.by')\n\
         child = 'import pkg.calc; print(pkg.calc.__file__, pkg.calc.fib(10))'\n\
         subprocess.run([sys.executable, '-c', child], capture_output=True, text=True).stdout\n\
         open(os.path.join(pkg.__path__[0], 'made.txt'), 'w').write('made')\n",
        &[],
    );
    assert_eq!(status, Some(0), "{stderr}");
    let calc = canonical(&dir.path().join("pkg/calc.by"));
    assert_eq!(
        stdout,
        format!("True\n'{} 55\\n'\n4\n", in_repr(&calc)),
        "{stderr}"
    );
    assert!(!stderr.contains("wrote back"), "{stderr}");
    let mut expected = before;
    expected.insert(PathBuf::from("pkg/made.txt"));
    assert_eq!(sources_below(dir.path()), expected, "{stderr}");
}

/// run in place, `--module` takes the path of a file, as `by run --in-place` does, and starts in
/// it as `python -i` starts in a script: as `__main__` in no package, with the project's own
/// directory of it at the head of `sys.path`
#[test]
fn repl_in_place_starts_in_a_file_given_by_its_path_as_a_script() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    project_with_a_program(dir.path());
    let scripts = dir.path().join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    fs::write(
        scripts.join("start.by"),
        "import os\nimport sys\n\nhere = sys.path[0]\nprint('started')\n",
    )
    .unwrap();
    let (status, stdout, stderr) = repl_in_place_session(
        dir.path(),
        cache.path(),
        "(__name__, __package__, __spec__, sys.argv[0])\n\
         __file__ == os.path.join(os.getcwd(), 'scripts', 'start.by')\n\
         here\n",
        &["--module", "scripts/start.by"],
    );
    assert_eq!(status, Some(0), "{stderr}");
    assert_eq!(
        stdout,
        format!(
            "started\n('__main__', None, None, 'scripts/start.by')\nTrue\n'{}'\n",
            in_repr(&canonical(&scripts))
        ),
        "{stderr}"
    );
}

/// a session whose interpreter a signal ends exits as a shell reports that, with 128 and the
/// signal's number
#[cfg(unix)]
#[test]
fn repl_exits_with_the_signal_that_ended_its_interpreter() {
    let dir = tempdir().expect("tempdir");
    let (status, _, stderr) = repl_session(
        dir.path(),
        "import os\nimport signal\nos.kill(os.getpid(), signal.SIGKILL)\n",
        &[],
    );
    assert_eq!(status, Some(128 + 9), "{stderr}");
}

/// a `SIGTERM` that stops a session reaches the interpreter it runs in, as one that stops a
/// `by run` reaches its program, rather than leaving it running with no one to answer it
#[cfg(unix)]
#[test]
fn repl_passes_a_sigterm_on_to_its_interpreter() {
    let dir = tempdir().expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let mut by = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env("NO_COLOR", "1")
        .args(["repl", "--python", &python])
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn by");
    // the input stays open, so the session waits for more
    let mut stdin = by.stdin.take().expect("stdin");
    stdin
        .write_all(b"import os\nos.getpid()\n")
        .expect("the session reads its input");
    let mut stdout = BufReader::new(by.stdout.take().expect("stdout"));
    let mut line = String::new();
    stdout.read_line(&mut line).expect("the interpreter's pid");
    let interpreter = line.trim().to_owned();
    assert!(interpreter.parse::<u32>().is_ok(), "{line:?}");

    let sent = Command::new("kill")
        .args(["-TERM", &by.id().to_string()])
        .status()
        .expect("kill runs");
    assert!(sent.success());
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = by.try_wait().expect("by can be waited on") {
            break status;
        }
        if Instant::now() > deadline {
            by.kill().expect("by can be killed");
            panic!("`by repl` did not end after SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    drop(stdin);
    // the interpreter does not handle `SIGTERM`, so it ends of it, and the session with it
    assert_eq!(status.code(), Some(128 + 15));
    let still_running = Command::new("kill")
        .args(["-0", &interpreter])
        .stderr(Stdio::null())
        .status()
        .expect("kill runs")
        .success();
    assert!(
        !still_running,
        "the interpreter {interpreter} was left running"
    );
}

/// a `by repl` session in a project, driven as an editor's console drives one: through pipes,
/// listening for the session's events on a port of its own with `--events`
struct EditorSession {
    child: Child,
    stdin: ChildStdin,
    events: BufReader<TcpStream>,
}

impl EditorSession {
    /// the session started in `dir` with `extra` arguments, its connection taken once it has
    /// sent the token the editor gave it
    fn start(dir: &Path, extra: &[&str]) -> Self {
        let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a port to listen on");
        let port = listener.local_addr().expect("the port").port().to_string();
        let mut child = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env(EnvVars::BY_REPL_EVENTS_TOKEN, "the editor's token")
            .env("NO_COLOR", "1")
            .args(["repl", "--python", &python, "--events", &port])
            .args(extra)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn by");
        listener
            .set_nonblocking(true)
            .expect("a listener that does not block");
        let started = Instant::now();
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if let Some(status) = child.try_wait().expect("the session") {
                        let output = child.wait_with_output().expect("the session's output");
                        panic!(
                            "the session ended ({status}) without connecting: {}",
                            output_text(&output.stderr)
                        );
                    }
                    assert!(
                        started.elapsed() < Duration::from_secs(120),
                        "the session did not connect"
                    );
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => panic!("could not accept the session: {error}"),
            }
        };
        stream.set_nonblocking(false).expect("a blocking stream");
        stream
            .set_read_timeout(Some(Duration::from_secs(120)))
            .expect("a read timeout");
        let stdin = child.stdin.take().expect("stdin");
        let mut session = Self {
            child,
            stdin,
            events: BufReader::new(stream),
        };
        assert_eq!(
            session.next_event(),
            serde_json::json!({ "token": "the editor's token" })
        );
        session
    }

    /// the next event the session sent, `null` once it has closed the connection
    fn next_event(&mut self) -> serde_json::Value {
        let mut line = String::new();
        self.events.read_line(&mut line).expect("an event");
        if line.is_empty() {
            return serde_json::Value::Null;
        }
        serde_json::from_str(&line).expect("an event is a line of json")
    }

    /// wait for `expected`, the next event
    #[track_caller]
    fn expect(&mut self, expected: &serde_json::Value) {
        assert_eq!(&self.next_event(), expected);
    }

    /// send `text` to the session's standard input as it is
    fn send(&mut self, text: &str) {
        self.stdin
            .write_all(text.as_bytes())
            .expect("the session reads");
        self.stdin.flush().expect("the session reads");
    }

    /// send `text` as an editor sends an input, framed as a paste
    fn send_input(&mut self, text: &str) {
        self.send(&format!("\x1b[200~{text}\x1b[201~\n"));
    }

    /// end the session's input, and what it printed and how it ended
    fn finish(self) -> (Option<i32>, String, String, Vec<serde_json::Value>) {
        let Self {
            child,
            stdin,
            mut events,
        } = self;
        drop(stdin);
        let output = child.wait_with_output().expect("the session ends");
        let mut rest = Vec::new();
        let mut line = String::new();
        while events.read_line(&mut line).is_ok_and(|read| read > 0) {
            rest.push(serde_json::from_str(&line).expect("an event is a line of json"));
            line.clear();
        }
        (
            output.status.code(),
            output_text(&output.stdout),
            output_text(&output.stderr),
            rest,
        )
    }
}

/// with `--events`, an editor is told on a connection of its own what standard input is read
/// for: an input, the next line of one, or the program, whether it reads with `input()`,
/// `sys.stdin` or `sys.stdin.buffer` — so a line it sends for the program is sent as the
/// program's, unframed, and arrives as it was typed — and when each input has finished, and
/// whether it ran
#[test]
fn repl_tells_an_editor_what_standard_input_is_read_for() {
    let dir = tempdir().expect("tempdir");
    let mut session = EditorSession::start(dir.path(), &[]);
    session.expect(&serde_json::json!({ "reading": "input" }));

    session.send_input("name = input('who? ')");
    session.expect(&serde_json::json!({ "reading": "program" }));
    session.send("bob\n");
    session.expect(&serde_json::json!({ "finished": 1, "ran": true }));
    session.expect(&serde_json::json!({ "reading": "input" }));

    // refused: it does not run, and is not part of the session
    session.send_input("let count: int = name");
    session.expect(&serde_json::json!({ "finished": 2, "ran": false }));
    session.expect(&serde_json::json!({ "reading": "input" }));

    // an input sent a line at a time waits for the line that completes it
    session.send("if name:\n");
    session.expect(&serde_json::json!({ "reading": "continuation" }));
    session.send("    print(repr(name))\n");
    session.expect(&serde_json::json!({ "reading": "continuation" }));
    session.send("\n");
    session.expect(&serde_json::json!({ "finished": 3, "ran": true }));
    session.expect(&serde_json::json!({ "reading": "input" }));

    session.send_input("import sys\nlines = [sys.stdin.readline(), sys.stdin.buffer.readline()]");
    session.expect(&serde_json::json!({ "reading": "program" }));
    session.send("text\n");
    session.expect(&serde_json::json!({ "reading": "program" }));
    session.send("bytes\n");
    session.expect(&serde_json::json!({ "finished": 4, "ran": true }));
    session.expect(&serde_json::json!({ "reading": "input" }));

    // an input that raises has run all the same
    session.send_input("lines[2]");
    session.expect(&serde_json::json!({ "finished": 5, "ran": true }));
    session.expect(&serde_json::json!({ "reading": "input" }));
    session.send_input("lines");
    session.expect(&serde_json::json!({ "finished": 6, "ran": true }));
    session.expect(&serde_json::json!({ "reading": "input" }));

    let (status, stdout, stderr, rest) = session.finish();
    assert_eq!(status, Some(0), "{stderr}");
    assert_eq!(stdout, "who? 'bob'\n['text\\n', b'bytes\\n']\n", "{stderr}");
    assert!(stderr.contains("IndexError"), "{stderr}");
    // the connection closes with the session
    assert_eq!(rest, Vec::<serde_json::Value>::new());
}

/// a `KeyboardInterrupt` while the program reads standard input is the program's: its
/// traceback ends at the line that read, as python's does, and not in the standard input
/// `by repl` reads the program's lines through
///
/// unix only: the program interrupts itself with `os.kill(pid, SIGINT)`, which windows has no
/// equivalent of, its `os.kill` ending the process for any signal but a console event
#[cfg(unix)]
#[test]
fn repl_interrupts_a_read_of_the_program_s_at_the_program_s_line() {
    let dir = tempdir().expect("tempdir");
    let mut session = EditorSession::start(dir.path(), &[]);
    session.expect(&serde_json::json!({ "reading": "input" }));

    // ctrl-c, as the console sends it, once the program is waiting for its line
    session.send_input(
        "import os, signal, threading\n\
         threading.Timer(0.2, os.kill, (os.getpid(), signal.SIGINT)).start()\n\
         name = input('who? ')",
    );
    session.expect(&serde_json::json!({ "reading": "program" }));
    session.expect(&serde_json::json!({ "finished": 1, "ran": true }));
    session.expect(&serde_json::json!({ "reading": "input" }));

    let (status, _, stderr, _) = session.finish();
    assert_eq!(status, Some(0), "{stderr}");
    let frames: Vec<&str> = stderr
        .lines()
        .filter(|line| line.trim_start().starts_with("File "))
        .collect();
    assert_eq!(
        frames,
        [r#"  File "<by-input-1>", line 3, in <module>"#],
        "{stderr}"
    );
    assert!(stderr.ends_with("KeyboardInterrupt\n"), "{stderr}");
}

/// a project of `.by` tests for pytest to run, with a module they test, checked
/// against the environment the tests run in: the `conftest` imports pytest, which
/// `--python` does not configure. `None`, having said why, when `$PYTHON` (or
/// `python3`) cannot import pytest
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn pytest_project(dir: &Path) -> Option<String> {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return None;
    }
    let executable = Command::new(&python)
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .expect("python runs");
    let executable = output_text(&executable.stdout).trim().to_owned();
    project_with_partly_covered_modules(dir);
    fs::write(
        dir.join("pyproject.toml"),
        format!("[tool.basedpython.environment]\npython = {executable:?}\n"),
    )
    .unwrap();
    fs::create_dir_all(dir.join("tests")).unwrap();
    // `let` is basedpython's own, so the quoted source is the `.by`'s and not python
    fs::write(
        dir.join("tests/test_calc.by"),
        "from pkg.calc import add\n\n\ndef test_sum():\n    let total = add(1, 2)\n    assert total == 4\n\n\nclass TestGroup:\n    def test_fixture(self, broken: int):\n        assert broken\n",
    )
    .unwrap();
    fs::write(
        dir.join("tests/conftest.by"),
        "import pytest\n\n\n@pytest.fixture\ndef broken() -> int:\n    let value = 0\n    assert value == 1\n    return value\n",
    )
    .unwrap();
    Some(python)
}

/// `by run pytest` in `dir`, with `env` set, answering its standard output
fn run_pytest(dir: &Path, python: &str, env: &[(&str, &str)]) -> String {
    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .envs(env.iter().copied())
        .arg("run")
        .args(["--python", python])
        .args(["pytest", "-p", "no:cacheprovider"])
        .current_dir(dir)
        .output()
        .expect("failed to spawn by");
    output_text(&output.stdout)
}

/// pytest compiles a test module itself, to rewrite its assertions, and the runner
/// compiles it as pytest does at the `.by`'s lines, so a failure — in a test, or in a
/// fixture of a `conftest.by` — is reported at the `.by` line that failed, quoting the
/// `.by`
#[test]
fn run_pytest_reports_a_failure_at_the_by_line() {
    let dir = tempdir().expect("tempdir");
    let Some(python) = pytest_project(dir.path()) else {
        return;
    };
    let stdout = run_pytest(dir.path(), &python, &[]);
    assert!(
        stdout.contains(&format!(
            "{}:6: AssertionError",
            Path::new("tests").join("test_calc.by").display()
        )) && stdout.contains(">       assert total == 4"),
        "the test's failure is not reported at its `.by` line:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "{}:7: AssertionError",
            Path::new("tests").join("conftest.by").display()
        )) && stdout.contains(">       assert value == 1"),
        "the fixture's failure is not reported at its `.by` line:\n{stdout}"
    );
    // a node id names no line, as `tests/test_calc.by::test_sum`; a location names one, as
    // `tests/test_calc.by:6`
    assert!(
        !stdout
            .match_indices(".py:")
            .any(|(at, found)| stdout[at + found.len()..].starts_with(|c: char| c.is_ascii_digit())),
        "a failure is reported at a line of the generated python:\n{stdout}"
    );
}

/// pytest compiles a test module, and a `conftest`, itself, to rewrite its assertions.
/// the runner compiles such a module as pytest does, and every line of it — its top
/// level, a class body, a comprehension or a lambda there, as much as a function — runs
/// as the `.by` it was transpiled from, at that line, where a debugger stops at a
/// breakpoint
#[test]
fn run_pytest_runs_all_of_a_test_module_at_its_by_lines() {
    let dir = tempdir().expect("tempdir");
    let Some(python) = pytest_project(dir.path()) else {
        return;
    };
    fs::write(
        dir.path().join("tests/test_where.by"),
        "import os\nimport sys\n\n\ndef record(name: str):\n    let frame = sys._getframe(1)\n    with open(os.environ[\"WHERE_OUT\"], \"a\") as out:\n        out.write(f\"{name} {frame.f_code.co_filename}:{frame.f_lineno}\\n\")\n\n\nrecord(\"module\")\n\n\nclass TestWhere:\n    record(\"class\")\n\n    def test_method(self):\n        record(\"method\")\n\n\nlet listed = [record(\"comprehension\") for _ in range(1)]\nlet called = (lambda: record(\"lambda\"))()\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/conftest.by"),
        "import os\nimport sys\n\nimport pytest\n\nwith open(os.environ[\"WHERE_OUT\"], \"a\") as out:\n    out.write(f\"conftest {sys._getframe().f_code.co_filename}:{sys._getframe().f_lineno}\\n\")\n\n\n@pytest.fixture\ndef broken() -> int:\n    let value = 0\n    assert value == 1\n    return value\n",
    )
    .unwrap();
    let out = dir.path().join("where.txt");
    let project = dunce::canonicalize(dir.path()).unwrap();

    let stdout = run_pytest(
        dir.path(),
        &python,
        &[("WHERE_OUT", out.to_str().expect("a utf-8 path"))],
    );
    let recorded = fs::read_to_string(&out)
        .unwrap_or_else(|error| panic!("nothing was recorded ({error}):\n{stdout}"));
    let tests = project.join("tests");
    let expected = [
        ("conftest", tests.join("conftest.by"), 7),
        ("module", tests.join("test_where.by"), 11),
        ("class", tests.join("test_where.by"), 15),
        ("comprehension", tests.join("test_where.by"), 21),
        ("lambda", tests.join("test_where.by"), 22),
        ("method", tests.join("test_where.by"), 18),
    ]
    .map(|(name, file, line)| format!("{name} {}:{line}", file.display()))
    .join("\n");
    assert_eq!(recorded.trim_end(), expected, "{stdout}");
}

/// `multiprocessing`'s spawn start method — the default on macos and windows —
/// reads `__main__.__spec__.name` to tell the child what to re-import, and falls
/// back to running `__file__` as a *path* when there is none. `__file__` is a
/// `.by`, which python cannot compile, so a missing spec broke every child
#[test]
fn run_leaves_a_spawned_child_able_to_start() {
    let dir = tempdir().expect("tempdir");
    // a basedpython-only construct, so a child that tried to compile the `.by`
    // as python would fail rather than accidentally succeed
    fs::write(
        dir.path().join("main.by"),
        r#"import multiprocessing as mp

class Pair:
    init(let a: int, let b: int)

def main():
    ctx = mp.get_context("spawn")
    p = ctx.Process(target=print, args=("child ran",))
    p.start()
    p.join()
    print("exitcode", p.exitcode)
"#,
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(
        stdout.contains("child ran") && stdout.contains("exitcode 0"),
        "the spawned child did not run:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

/// `by run <package>` runs the package's `__main__`, the way `python -m` does.
/// Running the package's own `__init__` instead executes the wrong file and
/// never reaches the program
#[test]
fn run_enters_a_package_through_its_main_module() {
    let dir = tempdir().expect("tempdir");
    fs::create_dir(dir.path().join("app")).unwrap();
    fs::write(dir.path().join("app/__init__.by"), "print('init ran')\n").unwrap();
    fs::write(
        dir.path().join("app/__main__.by"),
        "print('package main ran')\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "app"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    assert!(
        stdout.contains("package main ran"),
        "the package's `__main__` did not run:\n{stdout}"
    );
}

/// what `by run ARGS` in `cwd` printed, and whether it succeeded
fn run_in(cwd: &Path, args: &[&str]) -> (bool, String, String) {
    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("run")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("failed to spawn by");
    (
        output.status.success(),
        output_text(&output.stdout),
        output_text(&output.stderr),
    )
}

/// a path to a `.by` or `.py` file of the project runs that file as `python manage.py` runs
/// one: as `__main__` in no package, with the path read from the directory `by` was started in,
/// and with the arguments after it. a relative import in it then fails, as it does in python
#[test]
fn run_runs_a_file_given_by_its_path_as_a_script() {
    let dir = tempdir().expect("tempdir");
    project_with_a_program(dir.path());
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("manage.py"),
        "import sys\n\nfrom app.helpers import double\n\n\
         print(__name__, __package__, __spec__, double(int(sys.argv[1])))\n",
    )
    .unwrap();
    let tools = dir.path().join("tools");
    fs::create_dir_all(&tools).unwrap();

    let (success, stdout, stderr) = run_in(dir.path(), &["manage.py", "4"]);
    assert!(success, "by run manage.py failed:\n{stderr}");
    assert_eq!(stdout, "__main__ None None 8\n", "{stderr}");

    let (success, stdout, stderr) = run_in(&tools, &["../app/main.by"]);
    assert!(!success, "{stdout}");
    assert!(
        stderr.contains("ImportError: attempted relative import with no known parent package"),
        "{stderr}"
    );
}

/// `python backend/manage.py` puts `backend/` at the head of `sys.path`, not the directory it
/// was started in, so the project's `backend/proj` is importable as `proj`; so does `by run`,
/// with the staged copy of `backend/`. `__file__` names the project file, and `sys.argv[0]` is
/// the path as it was typed, as python has them
#[test]
fn run_puts_a_script_s_own_directory_at_the_head_of_sys_path() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let backend = dir.path().join("backend");
    fs::create_dir_all(backend.join("proj")).unwrap();
    fs::write(backend.join("proj/__init__.by"), "").unwrap();
    fs::write(backend.join("proj/settings.by"), "NAME = \"settings\"\n").unwrap();
    fs::write(
        backend.join("manage.py"),
        "import importlib\nimport os\nimport sys\n\n\
         settings = importlib.import_module('proj.settings')\n\
         print(settings.NAME, os.path.basename(sys.path[0]))\n\
         print(__file__ == os.path.join(os.getcwd(), 'backend', 'manage.py'), sys.argv[0])\n",
    )
    .unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();

    let (success, stdout, stderr) = run_in(&root, &["backend/manage.py"]);
    assert!(success, "by run backend/manage.py failed:\n{stderr}");
    assert_eq!(
        stdout, "settings backend\nTrue backend/manage.py\n",
        "{stderr}"
    );
}

/// the distribution that names `_by_pytest` as a pytest plugin is found once, whether the tree is
/// on `sys.path`, as for a module, or not, as for a script in a directory of its own
#[test]
fn run_finds_by_s_own_distribution_once_wherever_sys_path_points() {
    let dir = tempdir().expect("tempdir");
    let count = "import importlib.metadata\n\n\
                 names = [d.metadata['Name'] for d in importlib.metadata.distributions()]\n\
                 print(names.count('by-pytest'))\n";
    fs::write(dir.path().join("main.by"), count).unwrap();
    fs::create_dir_all(dir.path().join("tools")).unwrap();
    fs::write(dir.path().join("tools/count.py"), count).unwrap();

    let (success, stdout, stderr) = run_in(dir.path(), &["main"]);
    assert!(success, "by run main failed:\n{stderr}");
    assert_eq!(stdout, "1\n", "{stderr}");
    let (success, stdout, stderr) = run_in(dir.path(), &["tools/count.py"]);
    assert!(success, "by run tools/count.py failed:\n{stderr}");
    assert_eq!(stdout, "1\n", "{stderr}");
}

/// a script's name need not be one a module can have, as `my-site/manage.py`'s directory's is
/// not
#[test]
fn run_runs_a_script_whose_path_is_no_module_name() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let site = dir.path().join("my-site");
    fs::create_dir_all(site.join("app")).unwrap();
    fs::write(site.join("app/__init__.by"), "").unwrap();
    fs::write(site.join("app/models.by"), "MODEL = \"widget\"\n").unwrap();
    fs::write(
        site.join("manage.py"),
        "import importlib\n\nprint(__name__, importlib.import_module('app.models').MODEL)\n",
    )
    .unwrap();

    let (success, stdout, stderr) = run_in(&site, &["manage.py"]);
    assert!(success, "by run manage.py in my-site failed:\n{stderr}");
    assert_eq!(stdout, "__main__ widget\n", "{stderr}");
}

/// a package's `__init__` given by its path runs as a script, as `python app/__init__.py` runs
/// it, rather than as the package
#[test]
fn run_runs_a_package_s_init_given_by_its_path_as_a_script() {
    let dir = tempdir().expect("tempdir");
    project_with_a_program(dir.path());
    fs::write(
        dir.path().join("app/__init__.by"),
        "print('init ran', __name__, __package__)\n",
    )
    .unwrap();

    let (success, stdout, stderr) = run_in(dir.path(), &["app/__init__.by"]);
    assert!(success, "by run app/__init__.by failed:\n{stderr}");
    assert_eq!(stdout, "init ran __main__ None\n", "{stderr}");
}

/// a file the build does not stage is no file of the program, so given by its path it is
/// refused before anything runs
#[test]
fn run_refuses_a_file_the_build_does_not_stage() {
    let dir = tempdir().expect("tempdir");
    let project = dir.path().join("project");
    project_with_a_program(&project);
    fs::write(
        project.join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(dir.path().join("outside.py"), "print('outside ran')\n").unwrap();

    let (success, stdout, stderr) = run_in(&project, &["../outside.py"]);
    assert!(!success, "{stdout}");
    assert_eq!(stdout, "", "{stderr}");
    assert!(
        stderr.contains("`../outside.py` is not one of the files a build of the project stages"),
        "{stderr}"
    );
}

/// only a source file is read as a path: a file of another kind with the same name as a module
/// leaves the name meaning the module
#[test]
fn run_reads_a_name_that_is_no_source_file_as_a_module() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "print('main.by ran')\n").unwrap();
    fs::write(
        dir.path().join("main"),
        "#!/bin/sh\necho 'the script ran'\n",
    )
    .unwrap();

    let (success, stdout, stderr) = run_in(dir.path(), &["main"]);
    assert!(success, "by run main failed:\n{stderr}");
    assert_eq!(stdout, "main.by ran\n", "{stderr}");
}

/// a frame is still keyed by the staged `.py` the code object came from, so
/// moving `__file__` must not stop the sourcemap finding it
#[test]
fn run_still_rewrites_traceback_frames_to_by_lines() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("lib.by"),
        "def boom(items: list[int]) -> int:\n    return items[9]\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import lib\n\ndef main():\n    print(lib.boom([1, 2]))\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(
        stderr.contains("main.by\", line 4"),
        "no mapped entry frame:\n{stderr}"
    );
    assert!(
        stderr.contains("lib.by\", line 2"),
        "no mapped library frame:\n{stderr}"
    );
    assert!(
        stderr.contains("IndexError"),
        "the exception itself is missing:\n{stderr}"
    );
}

/// what a running program reads back about its own locations is the `.by` it was
/// written as: a traceback it formats itself, the place a warning is attributed to,
/// and a code object's file, which agrees with the module's `__file__`
#[test]
fn run_hands_a_program_its_own_by_locations() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
import traceback
import warnings

def boom(a: int?) -> int:
    return a!

def main():
    try:
        _ = boom(None)
    except RuntimeError:
        print(traceback.format_exc())
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter(\"always\")
        warnings.warn(\"careful\")
    print(\"warned at\", caught[0].filename, caught[0].lineno)
    print(\"same file\", main.__code__.co_filename == __file__)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert!(
        stdout.contains("main.by\", line 9, in main") && stdout.contains("_ = boom(None)"),
        "a formatted traceback should name the .by line of the call:\n{stdout}"
    );
    assert!(
        stdout.contains("main.by\", line 5, in boom") && stdout.contains("return a!"),
        "and the .by line that raised, as it is written:\n{stdout}"
    );
    assert!(
        !stdout.contains("main.py\"") && !stdout.contains("_force_unwrap(a)"),
        "no frame may name the generated file or its text:\n{stdout}"
    );
    // the helper the transpiler called is by's, and runs from the copy of the runtime at the
    // tree's root, so its frame is there, at a line of it, rather than at a line of the `.by`
    // that none of the `.by` is behind
    assert!(
        stdout.contains("_by_runtime.py\", line ")
            && stdout.contains("in _force_unwrap\n    raise RuntimeError("),
        "the helper's frame is the runtime's, at its own line:\n{stdout}"
    );
    assert!(
        stdout.contains("main.by 14"),
        "a warning should be attributed to its .by line:\n{stdout}"
    );
    assert!(
        stdout.contains("same file True"),
        "a code object's file should be the module's own:\n{stdout}"
    );
}

/// a frame inside a trailing-lambda block is reported at the block's own `.by`
/// line. the block's suite is hoisted into a `def` ahead of the call it hung
/// off, and the map used to charge every line of that `def` — header and body
/// alike — to the statement owning the block, so an exception raised in a
/// handler named the widget call instead of the line that raised
#[test]
fn run_reports_a_handler_blocks_own_line_for_an_exception_raised_in_it() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
def handle(fn: () -> None):
    fn()

def main():
    handle:
        print(\"handling\")
        raise ValueError(\"boom\")

main()
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(!output.status.success(), "expected a non-zero exit");
    let stderr = output_text(&output.stderr);
    assert!(
        stderr.contains("main.by\", line 7, in _trailing_lambda_0")
            && stderr.contains("raise ValueError(\"boom\")"),
        "the raise inside the block should map to its own .by line 7:\n{stderr}"
    );
    assert!(
        stderr.contains("main.by\", line 2, in handle") && stderr.contains("fn()"),
        "the callee's frame should map to .by line 2:\n{stderr}"
    );
    assert!(
        stderr.contains("main.by\", line 5, in main") && stderr.contains("handle:"),
        "the statement owning the block should map to .by line 5:\n{stderr}"
    );
    assert!(
        stderr.contains("main.by\", line 9, in <module>"),
        "the module-level call should map to .by line 9:\n{stderr}"
    );
    assert!(
        !stderr.contains(".py\""),
        "traceback should not leak generated .py paths:\n{stderr}"
    );
    assert!(
        stderr.contains("ValueError: boom"),
        "exception type should be preserved:\n{stderr}"
    );
}

/// the `__main__` guard the transpiler appends calls `main` at the line `main` is
/// defined on, so a traceback names that line for the module's frame, and quotes it,
/// where a `.py` program's names its own call of `main`. it named line 0 and quoted
/// nothing. the module itself starts at line 1 whatever the transpiler wrote there —
/// the import of `Final` a `let` needs — as python's own module does, which is the
/// line a profile names it by, where it named line 0
#[test]
fn run_reports_the_call_of_main_at_the_line_main_is_defined_on() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "let numbers: dict[str, int] = {}\n\n\ndef main():\n    print(numbers[\"missing\"])\n",
    )
    .unwrap();
    let main = dunce::canonicalize(dir.path()).unwrap().join("main.by");

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--python", &python, "--profile", "run.pstat", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert!(
        stderr.contains(&format!(
            "  File \"{0}\", line 4, in <module>\n    def main():\n  File \"{0}\", line 5, in main\n",
            main.display()
        )),
        "the call of `main` is not at the line `main` is defined on:\n{stderr}"
    );
    let functions = profiled_functions(&python, &dir.path().join("run.pstat"));
    let module = functions
        .iter()
        .find(|function| function.file == main.display().to_string() && function.name == "<module>")
        .unwrap_or_else(|| panic!("no <module> of main.by: {functions:#?}"));
    assert_eq!(module.line, 1, "{functions:#?}");
}

/// inference recurses with the shape of the expression it is checking, and `run`
/// checks on the thread it was dispatched to rather than through the rayon pool.
/// on the stack a process starts with — 1 MiB on windows — a file like this one
/// overflowed before that thread was sized for the work
#[test]
fn run_checks_a_deeply_nested_expression() {
    let dir = tempdir().expect("tempdir");
    let terms = vec!["1"; 2000].join(" + ");
    fs::write(dir.path().join("main.by"), format!("print({terms})\n")).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "2000");
}

/// python 3.9 to 3.11 compile a syntax tree handed to `compile` under the
/// interpreter's recursion limit, and refuse one nested deeper than the source
/// they compile without complaint. `by run` names each module's code after its
/// `.by`, and a module nested this deep still runs on each of them
#[test]
fn run_compiles_a_deeply_nested_expression_on_each_interpreter() {
    let dir = tempdir().expect("tempdir");
    let terms = vec!["1"; 2000].join(" + ");
    fs::write(dir.path().join("main.by"), format!("print({terms})\n")).unwrap();

    let interpreters = ["python3", "python3.9", "python3.10", "python3.11"]
        .into_iter()
        .filter(|python| {
            Command::new(python)
                .args(["-c", ""])
                .status()
                .is_ok_and(|status| status.success())
        });
    for python in interpreters {
        let output = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(["run", "--python", python, "main"])
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by");

        assert!(
            output.status.success(),
            "by run on {python} failed:\n{}",
            output_text(&output.stderr)
        );
        assert_eq!(output_text(&output.stdout).trim(), "2000", "on {python}");
    }
}

/// a warning python raises while compiling a module names the `.by` line it came
/// from, like one the program raises as it runs
#[test]
fn run_names_the_by_line_of_a_compile_time_warning() {
    let dir = tempdir().expect("tempdir");
    // the force-unwrap writes a runtime helper above the print, so the generated
    // line is not the `.by` line
    fs::write(
        dir.path().join("main.by"),
        "def f(a: int?) -> int:\n    return a!\n\nprint(\"\\d\", f(1))\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        // an invalid escape is a `DeprecationWarning` before 3.12, hidden by default
        .env("PYTHONWARNINGS", "always")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert!(
        stderr.contains("main.by:4: ") && stderr.contains("invalid escape sequence"),
        "the warning should name the .by line of the string:\n{stderr}"
    );
    assert!(
        !stderr.contains(".py:"),
        "the warning should not name the generated file:\n{stderr}"
    );
}

/// a warning the filters make an error is raised by python's compiler as a `SyntaxError`
/// at the line it would have warned about, which names the `.by` line as the warning does.
/// in the module `by run` was asked to run, it is reported the way python reports a script
/// it cannot compile, with none of the runner's frames above it
#[test]
fn run_names_the_by_line_of_a_compile_time_warning_made_an_error() {
    let dir = tempdir().expect("tempdir");
    // the force-unwrap writes a runtime helper above the print, so the generated
    // line is not the `.by` line
    let program = "def f(a: int?) -> int:\n    return a!\n\nprint(\"\\d\", f(1))\n";
    fs::write(dir.path().join("main.by"), program).unwrap();
    fs::write(dir.path().join("bad.by"), program).unwrap();
    fs::write(
        dir.path().join("importer.by"),
        "import bad\n\nprint(bad.f(2))\n",
    )
    .unwrap();

    for (module, by_file) in [("main", "main.by"), ("importer", "bad.by")] {
        let output = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            // an invalid escape is a `DeprecationWarning` before 3.12 and a
            // `SyntaxWarning` from it, and an error under this filter on both
            .env("PYTHONWARNINGS", "error")
            .args(["run", module])
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by");

        let stderr = output_text(&output.stderr);
        assert!(
            !output.status.success(),
            "by run {module} succeeded:\n{stderr}"
        );
        assert!(
            stderr.contains(&format!("{by_file}\", line 4\n"))
                && stderr.contains("SyntaxError")
                && stderr.contains("invalid escape sequence"),
            "the error should name the .by line of the string:\n{stderr}"
        );
        let generated = by_file.replace(".by", ".py");
        assert!(
            !stderr.contains(&generated) && !stderr.contains("_by_runner"),
            "the error should name neither the generated file nor the runner:\n{stderr}"
        );
    }
}

#[test]
fn run_force_unwrap_yields_inner_value() {
    // `Some(x)` lowers to the `Optional(x)` wrapper; force-unwrapping it must
    // yield the inner value, not the wrapper object
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "x = Some(5)\nprint(x! + 1)\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "6");
}

#[test]
fn run_invokes_top_level_main() {
    // a top-level `def main` with no hand-written call still executes when the
    // module is run, via the synthesised `if __name__ == "__main__"` guard
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "def main():\n    print('ran main')\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "ran main");
}

#[test]
fn run_invokes_async_main_via_asyncio() {
    // an `async def main` entry point is driven through `asyncio.run`
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "async def main():\n    print('ran async main')\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "ran async main");
}

#[test]
fn run_uses_the_configured_entry_point() {
    // `run.main` names the module `by run` executes when none is given
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("ty.toml"), "[run]\nmain = \"app\"\n").unwrap();
    fs::write(dir.path().join("app.by"), "print('ran the entry point')\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("run")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "ran the entry point");
}

#[test]
fn run_reads_the_entry_point_from_pyproject() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[tool.ty.run]\nmain = \"pkg.cli\"\n",
    )
    .unwrap();
    fs::create_dir(dir.path().join("pkg")).unwrap();
    fs::write(dir.path().join("pkg/__init__.by"), "").unwrap();
    fs::write(dir.path().join("pkg/cli.by"), "print('ran pkg.cli')\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("run")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "ran pkg.cli");
}

#[test]
fn run_reads_the_entry_point_from_basedpython_toml() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("basedpython.toml"),
        "[run]\nmain = \"app\"\n",
    )
    .unwrap();
    fs::write(dir.path().join("app.by"), "print('ran the entry point')\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("run")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "ran the entry point");
}

#[test]
fn run_reads_the_entry_point_from_the_basedpython_section() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[tool.basedpython.run]\nmain = \"pkg.cli\"\n",
    )
    .unwrap();
    fs::create_dir(dir.path().join("pkg")).unwrap();
    fs::write(dir.path().join("pkg/__init__.by"), "").unwrap();
    fs::write(dir.path().join("pkg/cli.by"), "print('ran pkg.cli')\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("run")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "ran pkg.cli");
}

#[test]
fn run_prefers_an_explicit_module_over_the_configured_entry_point() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("ty.toml"), "[run]\nmain = \"app\"\n").unwrap();
    fs::write(dir.path().join("app.by"), "print('configured')\n").unwrap();
    fs::write(dir.path().join("other.by"), "print('explicit')\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "other"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "explicit");
}

#[test]
fn run_forwards_arguments_to_the_named_entry_point() {
    // arguments belong to the module, so reaching the configured entry point's
    // parameters means naming it: the first positional is always the module
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("ty.toml"), "[run]\nmain = \"app\"\n").unwrap();
    fs::write(
        dir.path().join("app.by"),
        "def main(name: str):\n    print(name)\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "app", "--name", "asdf"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "asdf");
}

#[test]
fn run_without_a_module_or_entry_point_reports_both_ways_out() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "print('unreached')\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("run")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(!output.status.success());
    let stderr = output_text(&output.stderr);
    assert!(
        stderr.contains("no module given and no entry point configured"),
        "stderr:\n{stderr}"
    );
    assert!(stderr.contains("run.main"), "stderr:\n{stderr}");
}

/// write `source` as `main.by`, run it with `args`, and return
/// `(stdout, stderr, exit code)`
fn run_main_with_args(source: &str, args: &[&str]) -> (String, String, i32) {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), source).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .args(args)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    (
        output_text(&output.stdout).trim().to_owned(),
        output_text(&output.stderr).trim().to_owned(),
        output.status.code().unwrap_or(-1),
    )
}

/// an abstract method reads through to an implementation in a class mixed in after the
/// declaring one, for a method, a class method, a static method and a property alike, while
/// what the declaring class inherits, `object`'s methods included, implements nothing
#[test]
fn run_reads_an_abstract_method_through_to_a_later_implementation() {
    let (stdout, stderr, code) = run_main_with_args(
        "\
abstract class Shape:
    abstract def name(self) -> str
    abstract class def make(cls) -> int
    abstract static def check() -> bool
    @property
    abstract def size(self) -> int
    abstract override def __str__(self) -> str

class ShapeImpl:
    def name(self) -> str:
        return \"square\"
    class def make(cls) -> int:
        return 1
    static def check() -> bool:
        return True
    @property
    def size(self) -> int:
        return 4
    override def __str__(self) -> str:
        return \"a shape\"

class Square(Shape, ShapeImpl)

class Bare(Shape):
    override def name(self) -> str:
        return \"bare\"
    override class def make(cls) -> int:
        return 0
    override static def check() -> bool:
        return False
    @property
    override def size(self) -> int:
        return 0

def main():
    square = Square()
    print(square.name(), Square.make(), square.check(), square.size, str(square))
    try:
        Bare.__str__(object.__new__(Bare))
    except NotImplementedError:
        print(\"bare has no __str__\")
",
        &[],
    );
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout, "square 1 True 4 a shape\nbare has no __str__",
        "stderr:\n{stderr}"
    );
}

/// what `_by_abstract` wraps keeps working as python's own decorators would: a property's
/// accessors chain, a slotted data class's `super()` reaches the class it was given, an
/// abstract `__init_subclass__` is still a class method, and a property a class attribute
/// implements is written to the instance
#[test]
fn run_keeps_what_an_abstract_member_wraps_working() {
    let (stdout, stderr, code) = run_main_with_args(
        "\
abstract class Sized:
    abstract var size: int
        get() = field
        set(value):
            field = value

class Base:
    def greet(self) -> str:
        return \"base\"

abstract data class Greeter(Base):
    override abstract def greet(self) -> str:
        return \"greeter+\" + super().greet()

data class Loud(Greeter):
    override def greet(self) -> str:
        return \"loud+\" + super().greet()

abstract class Registry:
    abstract def __init_subclass__(cls) -> None:
        print(\"registered\", cls.__name__)

class Entry(Registry)

class SizeAttribute:
    size: int = 4

class Fixed(Sized, SizeAttribute)

def main():
    print(\"defined\", Loud().greet())
    fixed = Fixed()
    before = fixed.size
    fixed.size = 5
    print(before, fixed.size, Fixed().size)
",
        &[],
    );
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout, "registered Entry\ndefined loud+greeter+base\n4 5 4",
        "stderr:\n{stderr}"
    );
}

/// a `protocol` lowers onto the runtime's base, which has no metaclass and takes no part in making
/// an instance, so a class implementing it mixes it with an ABC or an enum, and is ordinary, its
/// `__init__` chain, signature and `is` test included
#[test]
fn run_lowers_a_protocol_onto_the_runtime_base() {
    let (stdout, stderr, code) = run_main_with_args(
        "\
from abc import ABC
from enum import Enum
from inspect import signature
from typing import get_protocol_members

protocol Sized:
    def size(self) -> int

class Color(Sized, Enum):
    red = 1

    override def size(self) -> int:
        return 4

class Tagged:
    tag: str

    def __init__(self) -> None:
        self.tag = \"tagged\"

class Box(Sized, Tagged, ABC):
    x: int

    def __init__(self, x: int) -> None:
        super().__init__()
        self.x = x

    override def size(self) -> int:
        return self.x

class Plain:
    def size(self) -> int:
        return 2

protocol Measured(Sized):
    def unit(self) -> str

def check(v: object) -> str:
    if v is Sized:
        return \"sized\"
    return \"not sized\"

def main():
    box = Box(3)
    print(box.size(), box.tag, check(box), check(Plain()), check(1))
    print(Color.red.size(), signature(Box))
    print(sorted(get_protocol_members(Measured)))
",
        &[],
    );
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout, "3 tagged sized sized not sized\n4 (x: int) -> None\n['size', 'unit']",
        "stderr:\n{stderr}"
    );
}

/// Build stamps are experimental, so a project that writes a `build:` block has
/// to ask for them by name — these tests are projects like any other.
const OPT_IN_TO_STAMPS: &str = "[experimental]\nbuild-stamps = true\n";

/// `--stamp` comes before the module: everything after the module name is the
/// program's own `sys.argv`
fn run_main_stamped(source: &str, stamps: &[&str]) -> (String, String, i32) {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), source).unwrap();
    fs::write(dir.path().join("basedpython.toml"), OPT_IN_TO_STAMPS).unwrap();

    let mut command = by_command();
    command.env(EnvVars::BY_NO_PROJECT_SERVER, "1");
    command.arg("run");
    for stamp in stamps {
        command.args(["--stamp", stamp]);
    }
    let output = command
        .arg("main")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    (
        output_text(&output.stdout).trim().to_owned(),
        output_text(&output.stderr).trim().to_owned(),
        output.status.code().unwrap_or(-1),
    )
}

#[test]
fn run_supplies_a_stamp_the_command_line_gave_it() {
    let source = r#"
build:
    GIT_SHA: str
    BUILD_NUMBER: int

def main():
    print(build.GIT_SHA, build.BUILD_NUMBER + 1)
"#;

    let (stdout, stderr, code) =
        run_main_stamped(source, &["GIT_SHA=deadbeef", "BUILD_NUMBER=416"]);
    assert_eq!(
        (stdout.as_str(), code),
        ("deadbeef 417", 0),
        "stderr:\n{stderr}"
    );
}

/// a stamp with no default is a claim the build has to satisfy, and nothing
/// supplies a name this one invented — so the transpile has to say so rather
/// than reach for a value
#[test]
fn run_refuses_a_required_stamp_nothing_supplied() {
    let source = r#"
build:
    RELEASE_CHANNEL: str

def main():
    print(build.RELEASE_CHANNEL)
"#;

    let (_, stderr, code) = run_main_stamped(source, &[]);
    assert_ne!(code, 0, "a stamp nothing supplied must not build");
    assert!(
        stderr.contains("supplied no value for the stamp `RELEASE_CHANNEL`"),
        "stderr:\n{stderr}"
    );
}

#[test]
fn run_falls_back_to_a_stamp_default() {
    let source = r#"
build:
    RELEASE_CHANNEL: str = "dev"

def main():
    print(build.RELEASE_CHANNEL)
"#;

    let (stdout, stderr, code) = run_main_stamped(source, &[]);
    assert_eq!((stdout.as_str(), code), ("dev", 0), "stderr:\n{stderr}");
}

/// the python the output was lowered to is one of the values a build knows
/// without being told, and `by run` lowers for the interpreter it runs on
#[test]
fn run_discovers_the_python_it_lowered_for() {
    let source = r#"
import sys

build:
    PYTHON_VERSION: str

def main():
    print(build.PYTHON_VERSION == f"{sys.version_info[0]}.{sys.version_info[1]}")
"#;

    let (stdout, stderr, code) = run_main_stamped(source, &[]);
    assert_eq!((stdout.as_str(), code), ("True", 0), "stderr:\n{stderr}");
}

/// An interpreter that can host a native build, or `None` to skip.
///
/// `by compile` needs 3.11 or later, so on a host whose ambient python is older
/// the compiled leg cannot run at all — see `by_build::MINIMUM_PYTHON`.
fn native_interpreter() -> Option<String> {
    let candidates = std::env::var("PYTHON")
        .map(|python| vec![python])
        .unwrap_or_else(|_| {
            [
                "python3.14",
                "python3.13",
                "python3.12",
                "python3.11",
                "python3",
            ]
            .map(String::from)
            .to_vec()
        });
    candidates.into_iter().find(|python| {
        Command::new(python)
            .args([
                "-c",
                "import sys; sys.exit(0 if sys.version_info >= (3, 11) else 1)",
            ])
            .status()
            .is_ok_and(|status| status.success())
    })
}

/// A stamp has to survive native compilation with its value intact.
///
/// The entry module always runs interpreted, so the block goes in an imported
/// module — the one that actually gets compiled. A stamp reaching the native
/// leg as an annotation with no value would leave `build.GIT_SHA` an
/// `AttributeError` that nothing else in this suite would catch.
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn a_stamp_survives_native_compilation() {
    let Some(python) = native_interpreter() else {
        eprintln!("skipping: no interpreter new enough for a native build");
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("stamps.by"),
        r#"
build:
    GIT_SHA: str
    GIT_DIRTY: bool

def describe() -> str:
    return build.GIT_SHA + ("-dirty" if build.GIT_DIRTY else "")
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "from stamps import describe

def main():
    print(describe())
",
    )
    .unwrap();
    fs::write(dir.path().join("basedpython.toml"), OPT_IN_TO_STAMPS).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--compiled", "--python"])
        .arg(&python)
        .args([
            "--stamp",
            "GIT_SHA=abc123",
            "--stamp",
            "GIT_DIRTY=true",
            "main",
        ])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    if stderr.contains("C toolchain") || stderr.contains("no working C compiler") {
        eprintln!("skipping: no working C toolchain");
        return;
    }
    assert!(
        output.status.success(),
        "by run --compiled failed:\n{stderr}"
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "abc123-dirty",
        "stderr:\n{stderr}"
    );
}

/// `run --compiled` analyses an imported module at the version of the interpreter it runs
/// on, as the fallback it embeds is transpiled for. analysed at ty's newest python, the version test below took its
/// first branch, laid `LIMIT` out as a `float`, and refused the `int` the interpreter's own
/// branch bound
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_compiled_analyses_a_module_at_the_interpreter_s_version() {
    let Some(python) = native_interpreter() else {
        eprintln!("skipping: no interpreter new enough for a native build");
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("limits.by"),
        "import sys

if sys.version_info >= (3, 15):
    LIMIT = 1.5
else:
    LIMIT = 2

def doubled() -> object:
    return LIMIT * 2
",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import limits

def main():
    print(limits.doubled(), limits.doubled.__code__.co_filename)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--compiled", "--python"])
        .arg(&python)
        .arg("main")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    if stderr.contains("C toolchain") || stderr.contains("no working C compiler") {
        eprintln!("skipping: no working C toolchain");
        return;
    }
    assert!(
        output.status.success(),
        "by run --compiled failed:\n{stderr}"
    );
    // a compiled function is installed behind a forwarder, so the answer came from the
    // extension rather than from the source it embeds
    assert_eq!(
        output_text(&output.stdout).trim(),
        "4 <by native forwarder>",
        "stderr:\n{stderr}"
    );
}

/// `run --compiled` lowers a module out of the project, as `compile` does: lowered from its own
/// text alone, `Round` was a name the module could not see through to the class it aliases, and
/// `x is Round` raised `TypeError: isinstance() arg 2 must be a type` where the interpreted run
/// answered
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_compiled_lowers_a_module_against_the_rest_of_the_project() {
    let Some(python) = native_interpreter() else {
        eprintln!("skipping: no interpreter new enough for a native build");
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shapes.by"),
        "class Circle:
    pass

class Square:
    pass

type Round = Circle
",
    )
    .unwrap();
    fs::write(
        dir.path().join("m.by"),
        "from shapes import Round

def is_round(x: object) -> bool:
    return x is Round
",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import m, shapes

def main():
    print(m.is_round(shapes.Circle()), m.is_round(shapes.Square()), m.is_round.__code__.co_filename)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--compiled", "--python"])
        .arg(&python)
        .arg("main")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    if stderr.contains("C toolchain") || stderr.contains("no working C compiler") {
        eprintln!("skipping: no working C toolchain");
        return;
    }
    assert!(
        output.status.success(),
        "by run --compiled failed:\n{stderr}"
    );
    // a compiled function is installed behind a forwarder, so the answer came from the
    // extension rather than from the source it embeds
    assert_eq!(
        output_text(&output.stdout).trim(),
        "True False <by native forwarder>",
        "stderr:\n{stderr}"
    );
}

/// a whole-project `compile` analyses each module at the version of the interpreter it builds
/// for, as the fallback the module embeds is transpiled for, rather than at the project's. the
/// project declares no version, so it is checked at ty's newest python: analysed there, the
/// version test below took its first branch, laid `LIMIT` out as a `float`, and refused the
/// `int` the interpreter's own branch bound
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn compile_analyses_a_module_at_the_interpreter_s_version() {
    let Some(python) = native_interpreter() else {
        eprintln!("skipping: no interpreter new enough for a native build");
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"limits\"\nversion = \"0\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("limits.by"),
        "import sys

if sys.version_info >= (3, 15):
    LIMIT = 1.5
else:
    LIMIT = 2

def doubled() -> object:
    return LIMIT * 2
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env(EnvVars::PYTHON, &python)
        .args(["compile", "limits.by"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    if stderr.contains("C toolchain") || stderr.contains("no working C compiler") {
        eprintln!("skipping: no working C toolchain");
        return;
    }
    assert!(output.status.success(), "by compile failed:\n{stderr}");

    let imported = Command::new(&python)
        .args([
            "-c",
            "import limits; print(limits.doubled(), limits.doubled.__code__.co_filename)",
        ])
        .current_dir(dir.path().join("build"))
        .output()
        .expect("failed to spawn python");
    // a compiled function is installed behind a forwarder, so the answer came from the
    // extension rather than from the source it embeds
    assert_eq!(
        output_text(&imported.stdout).trim(),
        "4 <by native forwarder>",
        "stderr:\n{}",
        output_text(&imported.stderr)
    );
}

#[test]
fn a_stamp_that_is_not_a_pair_is_refused() {
    let (_, stderr, code) = run_main_stamped("def main(): ...\n", &["GIT_SHA"]);
    assert_ne!(code, 0);
    assert!(
        stderr.contains("is not a `NAME=VALUE` pair"),
        "stderr:\n{stderr}"
    );
}

#[test]
fn run_fills_main_parameter_positionally_or_by_name() {
    let source = "def main(name: str):\n    print(name)\n";

    let (stdout, stderr, code) = run_main_with_args(source, &["asdf"]);
    assert_eq!((stdout.as_str(), code), ("asdf", 0), "stderr:\n{stderr}");

    let (stdout, stderr, code) = run_main_with_args(source, &["--name", "asdf"]);
    assert_eq!((stdout.as_str(), code), ("asdf", 0), "stderr:\n{stderr}");
}

#[test]
fn run_converts_arguments_to_the_annotated_type() {
    let source = "from pathlib import Path\n\
                  def main(count: int, ratio: float, out: Path):\n\
                  \x20   print(count + 1, ratio * 2, out.name)\n";

    let (stdout, stderr, code) = run_main_with_args(source, &["2", "1.5", "/tmp/x.txt"]);
    assert_eq!(
        (stdout.as_str(), code),
        ("3 3.0 x.txt", 0),
        "stderr:\n{stderr}"
    );
}

#[test]
fn run_rejects_an_argument_the_annotation_cannot_convert() {
    let source = "def main(count: int):\n    print(count)\n";

    let (_, stderr, code) = run_main_with_args(source, &["nope"]);
    assert_eq!(code, 2, "stderr:\n{stderr}");
    assert!(
        stderr.contains("invalid int value: 'nope'"),
        "stderr:\n{stderr}"
    );
}

#[test]
fn run_reports_a_missing_required_argument() {
    let source = "def main(name: str):\n    print(name)\n";

    let (_, stderr, code) = run_main_with_args(source, &[]);
    assert_eq!(code, 2, "stderr:\n{stderr}");
    assert!(
        stderr.contains("the following arguments are required: name"),
        "stderr:\n{stderr}"
    );
}

#[test]
fn run_treats_a_bool_parameter_as_a_flag() {
    // a `bool` never takes a positional slot: it is set by `--name` /
    // `--no-name`, so the value token still binds to the next real parameter
    let source = "def main(name: str, verbose: bool = False):\n    print(name, verbose)\n";

    let (stdout, stderr, code) = run_main_with_args(source, &["bob"]);
    assert_eq!(
        (stdout.as_str(), code),
        ("bob False", 0),
        "stderr:\n{stderr}"
    );

    let (stdout, stderr, code) = run_main_with_args(source, &["bob", "--verbose"]);
    assert_eq!(
        (stdout.as_str(), code),
        ("bob True", 0),
        "stderr:\n{stderr}"
    );

    let source = "def main(name: str, verbose: bool = True):\n    print(name, verbose)\n";
    let (stdout, stderr, code) = run_main_with_args(source, &["bob", "--no-verbose"]);
    assert_eq!(
        (stdout.as_str(), code),
        ("bob False", 0),
        "stderr:\n{stderr}"
    );
}

#[test]
fn run_fills_positional_only_and_keyword_only_parameters() {
    // a positional-only parameter must be passed positionally even when the
    // command line named it, and a keyword-only one only ever by name
    let source = "async def main(a: str, /, b: int = 1, *, c: str = \"z\"):\n\
                  \x20   print(a, b, c)\n";

    let (stdout, stderr, code) = run_main_with_args(source, &["x", "7", "--c", "q"]);
    assert_eq!((stdout.as_str(), code), ("x 7 q", 0), "stderr:\n{stderr}");

    let (stdout, stderr, code) = run_main_with_args(source, &["--a", "x"]);
    assert_eq!((stdout.as_str(), code), ("x 1 z", 0), "stderr:\n{stderr}");
}

#[test]
fn run_rejects_an_argument_given_twice() {
    let source = "def main(name: str):\n    print(name)\n";

    let (_, stderr, code) = run_main_with_args(source, &["bob", "--name", "jim"]);
    assert_eq!(code, 2, "stderr:\n{stderr}");
    assert!(
        stderr.contains("given both positionally and as an option"),
        "stderr:\n{stderr}"
    );
}

#[test]
fn run_forwards_argv_to_a_hand_written_entry_point() {
    // the arguments reach the program itself, not just a synthesised guard
    let source = "import sys\nprint(sys.argv[1:])\n";

    let (stdout, stderr, code) = run_main_with_args(source, &["a", "--b"]);
    assert_eq!(
        (stdout.as_str(), code),
        ("['a', '--b']", 0),
        "stderr:\n{stderr}"
    );
}

#[test]
fn run_applies_transforms() {
    // Sanity check: tuple subscripts pass through unchanged after the
    // forward subscript-normalization transform was shelved. __getitem__
    // receives the tuple key directly, matching Python semantics.
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
class Grid:
    def __getitem__(self, key):
        row, col = key
        print(row, col)

Grid()[(1, 2)]
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "1 2");
}

#[test]
fn sealed_class_exposes_members_at_runtime() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
sealed class A
class B(A)
class C(A)

print(A.__sealed_members__ == (B, C))
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "True");
}

/// a subclass in another module adds itself to the tuple as its statement runs, however it
/// spells the sealed class. an `import` is lazy, so a module nothing has read from yet has
/// added nothing
#[test]
fn sealed_class_lists_members_from_other_modules_at_runtime() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shapes.by"),
        "\
sealed class Shape
class Circle(Shape)

sealed class Box[T]
",
    )
    .unwrap();
    fs::write(
        dir.path().join("square.by"),
        "\
import shapes
from shapes import Box, Shape as Renamed

class Square(Renamed)
class Triangle(shapes.Shape)
class Full[T](Box[T])

sealed class Own
class Mixed(Own, Renamed)

def make():
    class Local(Renamed): ...
    return Local
",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "\
import shapes

def names(cls):
    return [member.__name__ for member in cls.__sealed_members__]

print(names(shapes.Shape))

import square

print(names(shapes.Shape))
own = names(square.Own)
print(names(shapes.Shape), names(shapes.Box), own)
square.make()
print(names(shapes.Shape))
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    let stdout = output_text(&output.stdout);
    assert_eq!(
        stdout.trim(),
        "\
['Circle']
['Circle']
['Circle', 'Square', 'Triangle', 'Mixed'] ['Full'] ['Mixed']
['Circle', 'Square', 'Triangle', 'Mixed', 'Local']"
    );
}

/// the `match` a sealed hierarchy makes exhaustive produces its value at runtime
#[test]
fn sealed_class_match_expression_runs() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
sealed class A

class B(A)
class C(A)

def f(a: A) -> str:
    let result = match a:
        case B(): \"b\"
        case C(): \"c\"
    return result

print(f(B()), f(C()))
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "b c");
}

/// a sealed class declared in a function or class body has its members tuple at
/// runtime too, assigned in the body that declares it
#[test]
fn nested_sealed_class_exposes_members_at_runtime() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
def make():
    sealed class A
    class B(A)
    class C(A)
    return A, (B, C)

class Outer:
    sealed class X
    class Y(X)

sealed, members = make()
print(sealed.__sealed_members__ == members, Outer.X.__sealed_members__ == (Outer.Y,))
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "True True");
}

#[test]
fn context_parameters_pass_implicitly_at_runtime() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
def greet(name: str, context greeting: str) -> str:
    return f\"{greeting}, {name}\"

def shout(name: str, context greeting: str) -> str:
    return greet(name).upper()

context g = \"hello\"
print(greet(\"world\"))
print(shout(\"moon\", greeting=\"good night\"))
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "hello, world\nGOOD NIGHT, MOON"
    );
}

#[test]
fn extension_methods_run_and_track_element_types() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
extension list:
    def second(self) -> Element:
        return self[1]

extension str:
    @property
    def shouty(self) -> str:
        return self.upper()

xs = [1, 2, 3]
print(xs.second())
print(\"quiet\".shouty)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "2\nQUIET");
}

/// an extension may supply an operator's dunder; the checker accepts the
/// operator and the lowering emits the backing-function call it resolved to
#[test]
fn extension_operators_run() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
class Money:
    def __init__(self, cents: int):
        self.cents = cents

extension Money:
    def __add__(self, other: Money) -> Money:
        return Money(self.cents + other.cents)

    def __neg__(self) -> Money:
        return Money(-self.cents)

    def __lt__(self, other: Money) -> bool:
        return self.cents < other.cents

class Wallet:
    def __init__(self, held: list[int]):
        self.held = held

extension Wallet:
    def __contains__(self, m: Money) -> bool:
        return m.cents in self.held

a = Money(5)
b = Money(7)
print((a + b).cents)
print((-a).cents)
print(a < b)
w = Wallet([5])
print(a in w)
print(b not in w)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "12\n-5\nTrue\nTrue\nTrue"
    );
}

#[test]
fn static_property_reads_off_the_class_and_the_instance() {
    // a `static let` accessor block is a class-level computed property: in a plain
    // class it lowers to a descriptor, in an extension to a backing call taking the
    // class. both spellings have to answer on a class *and* an instance receiver
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
class Config:
    static let default_name: str
        get() = \"config\"

class Widget: ...

extension Widget:
    static let kind: str
        get() = \"widget\"

print(Config.default_name)
print(Config().default_name)
print(Widget.kind)
print(Widget().kind)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "config\nconfig\nwidget\nwidget"
    );
}

#[test]
fn extension_member_called_before_its_block_runs() {
    // the backing function is hoisted above the call, so a member used before
    // the `extension` block's source position resolves at runtime
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
print(\"asdf\".shout())

extension str:
    def shout(self) -> str:
        return self.upper() + \"!\"
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "ASDF!");
}

#[test]
fn extension_member_called_in_a_class_body_runs() {
    // python private-name-mangles any `__name` reference inside a class body,
    // so the backing function carries a single leading underscore
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
extension list:
    def second(self) -> Element:
        return self[1]

class Holder:
    value: int = [1, 2, 3].second()

print(Holder.value)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "2");
}

#[test]
fn imported_extension_runs_across_modules() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("ext.by"),
        "\
extension list:
    def second(self) -> Element:
        return self[1]
",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "\
import ext

xs = [\"a\", \"b\", \"c\"]
print(xs.second())
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "b");
}

#[test]
fn enum_lowers_to_sealed_dataclass_hierarchy() {
    let out = transpile(
        "\
enum class Shape:
    case Circle(radius: int)
    case Point

    def kind(self) -> str:
        return type(self).__name__
",
    );
    assert!(out.contains("class Shape:"), "got:\n{out}");
    // variants are module-level subclasses of the enum, attached back as
    // `Shape.Circle` / `Shape.Point` (the unit variant as its singleton value)
    assert!(out.contains("class _Shape_Circle(Shape):"), "got:\n{out}");
    assert!(out.contains("class _Shape_Point(Shape):"), "got:\n{out}");
    assert!(out.contains("Shape.Circle = _Shape_Circle"), "got:\n{out}");
    assert!(out.contains("Shape.Point = _Shape_Point()"), "got:\n{out}");
    // unit variants get a derived repr (the bare name), not the default object repr
    assert!(
        out.contains("def __repr__(self): return \"Point\""),
        "unit variant should have a derived __repr__\n{out}"
    );
}

#[test]
fn enum_bounded_generic_lowers_type_args_not_declaration() {
    // a bounded generic enum must not leak the declaration text
    // `[T in (int, str)]` (invalid python) into the output; on the
    // 3.10 polyfill path the params become constrained `TypeVar`s and the
    // variant field annotations are renamed to match
    let out = transpile(
        "\
enum class Box[T in (int, str)]:
    case Full(T)
    case Empty
",
    );
    assert!(
        !out.contains("T in (int, str)"),
        "type mapping leaked into output\n{out}"
    );
    assert!(
        out.contains("class _Box_Full(Box):"),
        "variant should subclass the enum\n{out}"
    );
    assert!(
        out.contains("_0: _T"),
        "variant field should use the mangled typevar\n{out}"
    );
}

#[test]
fn enum_all_unit_runs_as_python_enum() {
    // an all-unit enum lowers to `enum.Enum` + `auto()`, which runs on any
    // supported Python (no match/union syntax involved)
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
enum class Color:
    case Red, Green, Blue

print(Color.Green.name)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "Green");
}

#[test]
fn run_traceback_rewritten_to_by_source() {
    // a runtime error must surface a traceback in `.by` coordinates: the
    // original file path, the original line numbers, and the original surface
    // syntax (here the `int & str` intersection, not its transpiled form)
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
def deeper(n: int) -> int:
    x: int & object = compute(n)
    return x

def compute(n: int) -> int:
    return n // 0  # ty: ignore[division-by-zero]

def main() -> None:
    deeper(5)

main()
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(!output.status.success(), "expected a non-zero exit");
    let stderr = output_text(&output.stderr);

    // frames point at main.by, never at a generated .py in the build dir
    assert!(
        stderr.contains("main.by"),
        "traceback should reference the .by file:\n{stderr}"
    );
    assert!(
        !stderr.contains(".py\""),
        "traceback should not leak generated .py paths:\n{stderr}"
    );
    // correct line + original surface syntax for the failing call site
    assert!(
        stderr.contains("line 6, in compute") && stderr.contains("return n // 0"),
        "compute frame should map to .by line 6:\n{stderr}"
    );
    assert!(
        stderr.contains("line 2, in deeper") && stderr.contains("x: int & object = compute(n)"),
        "deeper frame should show the original intersection syntax at .by line 2:\n{stderr}"
    );
    assert!(
        stderr.contains("ZeroDivisionError"),
        "exception type should be preserved:\n{stderr}"
    );
}

/// the traceback `by run` prints for an exception the program did not catch is python's,
/// whose own `traceback.format_exc()` the program prints first: so it has every exception
/// chained to it, the cause of a `raise … from`, the one it was raised while handling, and
/// not the one a `raise … from None` hid
#[test]
fn run_prints_the_exceptions_chained_to_an_uncaught_one() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
import traceback


def hidden() -> int:
    try:
        return {'a': 1}['b']
    except KeyError:
        raise TypeError('the key was never there') from None


def handled() -> int:
    try:
        return hidden()
    except TypeError:
        return int('not a number')


def explained() -> int:
    try:
        return handled()
    except ValueError as error:
        raise RuntimeError('could not explain') from error


try:
    _ = explained()
except RuntimeError:
    print(traceback.format_exc(), end='')
    raise  # ty: ignore[unhandled-exception]
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let printed = &stderr[stderr.find("Traceback").expect(&stderr)..];
    assert_eq!(printed, stdout, "not the traceback python formats");
    let order = [
        "main.by\", line 8, in hidden",
        "TypeError: the key was never there",
        "During handling of the above exception, another exception occurred:",
        "main.by\", line 15, in handled",
        "ValueError: invalid literal",
        "The above exception was the direct cause of the following exception:",
        "main.by\", line 22, in explained",
        "RuntimeError: could not explain",
    ];
    let mut rest = printed;
    for expected in order {
        let at = rest
            .find(expected)
            .unwrap_or_else(|| panic!("no `{expected}` in order:\n{printed}"));
        rest = &rest[at + expected.len()..];
    }
    assert!(!printed.contains("KeyError"), "{printed}");
}

/// an exception group is printed as python prints one: each of its exceptions, with its own
/// chain, and the notes added to it
#[test]
fn run_prints_an_uncaught_exception_group_as_python_does() {
    let Some(python) = python_at_least(11, "an exception group needs") else {
        return;
    };
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
import traceback


def check(value: str) -> int:
    try:
        return int(value)
    except ValueError as error:
        raise LookupError(f'no number in {value!r}') from error


def check_all(values: list[str]) -> None:
    errors: list[Exception] = []
    for value in values:
        try:
            _ = check(value)
        except LookupError as error:
            errors.append(error)
    group = ExceptionGroup('some values are not numbers', errors)
    group.add_note('checked every value')
    raise group


try:
    check_all(['1', 'a', 'b'])
except ExceptionGroup:
    print(traceback.format_exc(), end='')
    raise  # ty: ignore[unhandled-exception]
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--python", &python, "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let printed = &stderr[stderr.find("  + Exception Group Traceback").expect(&stderr)..];
    assert_eq!(printed, stdout, "not the traceback python formats");
    for expected in [
        "ExceptionGroup: some values are not numbers (2 sub-exceptions)",
        "checked every value",
        "LookupError: no number in 'a'",
        "LookupError: no number in 'b'",
        "main.by\", line 8, in check",
        "The above exception was the direct cause of the following exception:",
    ] {
        assert!(printed.contains(expected), "no `{expected}`:\n{printed}");
    }
}

/// `multiprocessing` raises a worker's exception in the parent with the worker's traceback,
/// as text, as its cause: printing the cause is the only way the error's origin is shown
#[test]
fn run_shows_the_traceback_of_a_failed_pool_worker() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
import multiprocessing as mp


def fail(x: int) -> int:
    raise ValueError(f'worker {x} failed')


def main():
    with mp.get_context('spawn').Pool(1) as pool:
        _ = pool.map(fail, [7])  # ty: ignore[unhandled-exception]
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let remote = stderr
        .find("multiprocessing.pool.RemoteTraceback")
        .unwrap_or_else(|| panic!("the worker's traceback is missing:\n{stderr}"));
    let cause = stderr[remote..]
        .find("The above exception was the direct cause of the following exception:")
        .unwrap_or_else(|| panic!("the worker's traceback is not the cause:\n{stderr}"));
    let worker = &stderr[remote..remote + cause];
    assert!(
        worker.contains("in fail") && worker.contains("ValueError: worker 7 failed"),
        "{worker}"
    );
    assert!(
        stderr.trim_end().ends_with("ValueError: worker 7 failed"),
        "{stderr}"
    );
}

/// a debugger stops for an exception the program did not catch as it leaves the outermost
/// frame, and shows the frames it came through. that has to be the program's own exception,
/// raised where the program raised it, as it is under `python main.py` — not a `SystemExit`
/// the runner raised after catching it, whose frames are all the runner's
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test prints why it was skipped"
)]
fn run_lets_an_exception_the_program_did_not_catch_leave_the_interpreter() {
    let Some(python) = python_at_least_312() else {
        eprintln!("skipping: no python 3.12+ interpreter available");
        return;
    };
    let dir = tempdir().expect("tempdir");
    // what a debugger listens for: `PY_UNWIND`, in the frame nothing called
    fs::write(
        dir.path().join("watch.py"),
        "\
import atexit
import os
import sys

left = []


def unwound(code, offset, exception):
    if sys._getframe(1).f_back is None:
        tb = exception.__traceback__
        while tb.tb_next is not None:
            tb = tb.tb_next
        raised_in = os.path.basename(tb.tb_frame.f_code.co_filename)
        left.append(f'{type(exception).__name__} from {raised_in}:{tb.tb_lineno}')


monitoring = sys.monitoring
monitoring.use_tool_id(monitoring.DEBUGGER_ID, 'watch')
monitoring.register_callback(monitoring.DEBUGGER_ID, monitoring.events.PY_UNWIND, unwound)
monitoring.set_events(monitoring.DEBUGGER_ID, monitoring.events.PY_UNWIND)
atexit.register(lambda: print(left))
",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "\
import watch


def boom() -> None:
    raise ValueError('bad')


print(watch.left)
boom()
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--python", &python, "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(
        output_text(&output.stdout),
        "[]\n['ValueError from main.by:5']\n",
        "{stderr}"
    );
    assert!(
        stderr.contains("line 5, in boom") && stderr.contains("ValueError: bad"),
        "{stderr}"
    );
}

#[test]
fn run_traceback_of_a_failed_import_shows_no_import_machinery() {
    // python removes its own import machinery from a traceback raised while a
    // module is imported, so that what shows is the line that imported and the
    // line that failed. a module `by run` imports has to come out the same: the
    // traceback is formatted by `traceback.print_exc`, which no excepthook sees
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("broken.by"),
        "\
table = {'a': 1}
print(table['missing'])
",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "\
import traceback

try:
    import broken
except KeyError:
    traceback.print_exc()
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    let stderr = output_text(&output.stderr);
    let frames: Vec<&str> = stderr
        .lines()
        .filter(|line| line.trim_start().starts_with("File "))
        .collect();
    assert_eq!(
        frames.len(),
        2,
        "the importing line and the failing one:\n{stderr}"
    );
    assert!(
        frames[0].contains("main.by") && frames[0].contains("line 4"),
        "{stderr}"
    );
    assert!(
        frames[1].contains("broken.by") && frames[1].contains("line 2"),
        "{stderr}"
    );
}

#[test]
fn run_sourcemap_digests_match_the_files_they_describe() {
    // `SOURCEMAP` describes a pair of files, and a consumer that reports a `.by`
    // line from it is trusting that both are still the ones it was built from.
    // `DIGESTS` is what makes that checkable, so it has to be over the bytes
    // actually read and written — the debuggee recomputes both from disk here,
    // then edits its own source to prove the digest discriminates at all. it edits its
    // transpile too, so its run cache is one of its own
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
import hashlib
import importlib

# imported dynamically: it is generated into the run directory, so there is nothing
# for the checker to resolve at the time this file is checked
sourcemap = importlib.import_module('_by_sourcemap')


def digest_of(path: str) -> str:
    with open(path, 'rb') as handle:
        return 'sha256:' + hashlib.sha256(handle.read()).hexdigest()


checked = 0
for py_path, entry in sourcemap.SOURCEMAP.items():
    by_path = entry[0]
    digests = sourcemap.DIGESTS[py_path]
    assert digest_of(by_path) == digests['by'], 'stale .by digest for ' + by_path
    assert digest_of(py_path) == digests['py'], 'stale .py digest for ' + py_path
    for path, side in ((by_path, 'by'), (py_path, 'py')):
        with open(path, 'ab') as handle:
            handle.write(b'# edited after the transpile\\n')
        assert digest_of(path) != digests[side], 'an edited file still matched its digest'
    checked += 1

print('verified', checked)
",
    )
    .unwrap();

    let output = in_place(dir.path(), cache.path())
        .arg("main")
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout).trim(),
        "verified 1",
        "every sourcemap entry should have been checked:\n{stderr}"
    );
}

#[test]
fn run_leaves_a_frame_generated_when_its_source_no_longer_matches() {
    // the traceback shim is the digests' first consumer: once the `.by` has been
    // saved over, its line table describes the file that was replaced, so a
    // mapped frame would quote the *new* text at the *old* line numbers. it has
    // to refuse the mapping and say why, rather than answer confidently wrong
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
import importlib

sourcemap = importlib.import_module('_by_sourcemap')


def boom() -> None:
    raise ValueError('bang')


# stand a different file in the place of every source the map describes
for entry in sourcemap.SOURCEMAP.values():
    with open(entry[0], 'w') as handle:
        handle.write('# not the file that was transpiled\\n')

boom()
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(!output.status.success(), "expected a non-zero exit");
    let stderr = output_text(&output.stderr);

    assert!(
        stderr.contains("no longer matches what it was transpiled from"),
        "the refusal should be reported, not silent:\n{stderr}"
    );
    assert!(
        !stderr.contains("main.by\", line"),
        "no frame may claim a line in a .by the map no longer describes:\n{stderr}"
    );
    assert!(
        stderr.contains(".py\", line"),
        "frames should fall back to the generated python:\n{stderr}"
    );
    assert!(
        stderr.contains("ValueError"),
        "exception type should be preserved:\n{stderr}"
    );
}

#[test]
fn build_skips_a_source_it_cannot_read() {
    // a source ty cannot decode reads as an empty module, so emitting for it
    // would write an empty `.py` over the real one. it is reported and skipped
    // instead, and every other module still builds
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("good.by"), "x = 1\n").unwrap();
    // PEP 263: a declared latin-1 encoding, and a byte no utf-8 decoder accepts
    fs::write(
        dir.path().join("bad.by"),
        b"# -*- coding: latin-1 -*-\ns = '\xdf'\n".as_slice(),
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--min-version", "3.12"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(
        !output.status.success(),
        "a module that did not build must not report success:\n{stderr}"
    );
    assert!(
        stderr.contains("valid UTF-8"),
        "the skipped file must be reported:\n{stderr}"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("build/good.py")).unwrap(),
        "x = 1\n"
    );
    assert!(
        !dir.path().join("build/bad.py").exists(),
        "an unreadable source must not be emitted as an empty module"
    );
}

#[test]
fn parenthesized_tuple_subscript_unchanged() {
    // Subscript normalization is shelved: tuple keys pass through verbatim.
    assert_eq!(transpile("x = {}\nx[(a, b)]\n"), "x = {}\nx[(a, b)]\n");
}

#[test]
fn bare_tuple_subscript_unchanged() {
    assert_eq!(transpile("x = {}\nx[a, b]\n"), "x = {}\nx[a, b]\n");
}

#[test]
fn empty_tuple_subscript_unchanged() {
    // Critical edge: `x[()]` must keep its empty-tuple key intact.
    assert_eq!(transpile("x = {}\nx[()]\n"), "x = {}\nx[()]\n");
}

#[test]
fn single_element_tuple_subscript_unchanged() {
    // `x[(a,)]` and `x[a,]` are author-explicit 1-tuple keys; never re-wrap.
    assert_eq!(transpile("x = {}\nx[(a,)]\n"), "x = {}\nx[(a,)]\n");
    assert_eq!(transpile("x = {}\nx[a,]\n"), "x = {}\nx[a,]\n");
}

#[test]
fn scalar_subscript_unchanged() {
    assert_eq!(transpile("x = {}\nx[a]\n"), "x = {}\nx[a]\n");
}

#[test]
fn subscript_in_function_unchanged() {
    let src = "d = {}\ndef foo():\n    return d[(x, y)]\n";
    assert_eq!(transpile(src), src);
}

#[test]
fn multiple_subscripts_unchanged() {
    let src = "a = {}\nb = {}\nc = {}\na[(1, 2)]\nb[(3, 4)]\nc[x]\n";
    assert_eq!(transpile(src), src);
}

#[test]
fn comments_and_unrelated_code_preserved() {
    let src = "# a comment\nx = 1\ny = {}\ny[(a, b)]\n";
    assert_eq!(transpile(src), src);
}

#[test]
fn reverse_empty_class() {
    assert_eq!(reverse_transpile("class A: ...\n"), "class A\n");
}

#[test]
fn export_generates_dunder_all() {
    let src = "export def api(): ...\nprivate def helper(): ...\ndef internal(): ...\n";
    let out = "def api(): ...\ndef _helper(): ...\ndef internal(): ...\n__all__ = [\"api\"]\n";
    assert_eq!(transpile(src), out);
}

#[test]
fn reverse_literal_union() {
    assert_eq!(reverse_transpile("a: Literal[1, 2]\n"), "a: 1 | 2\n",);
}

#[test]
fn reverse_paren_tuple_in_type_subscript() {
    assert_eq!(
        reverse_transpile("a: dict[(int, str)]\n"),
        "a: dict[int, str]\n",
    );
}

/// a module the transpiler declines to lower is not a syntax error, and does not read as one:
/// the author's `.by` parses, and the report names what to rename. `invalid-syntax` is kept for
/// the failures that really are syntax, which `transpile_renders_parse_error_with_location`
/// covers
#[test]
fn a_refused_transpile_is_not_reported_as_a_syntax_error() {
    let dir = tempdir().expect("tempdir");
    let by_path = dir.path().join("clash.by");
    fs::write(
        &by_path,
        "from typing import Optional\n\nx = Some(3)\nprint(x!)\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("transpile")
        .arg(&by_path)
        .output()
        .expect("failed to spawn by");

    assert!(!output.status.success(), "expected non-zero exit");
    let stderr = output_text(&output.stderr);
    assert!(
        stderr.contains("error[transpile-refused]"),
        "the refusal should carry its own code:\n{stderr}"
    );
    assert!(
        !stderr.contains("invalid-syntax"),
        "and must not read as a syntax error:\n{stderr}"
    );
    assert!(
        stderr.contains("`Optional`"),
        "naming what to rename:\n{stderr}"
    );
}

#[test]
fn transpile_renders_parse_error_with_location() {
    // file-based transpile should surface ty-style diagnostics on invalid
    // input rather than the opaque "transpiled output has invalid syntax"
    let dir = tempdir().expect("tempdir");
    let by_path = dir.path().join("broken.by");
    fs::write(&by_path, "a b\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("transpile")
        .arg(&by_path)
        .output()
        .expect("failed to spawn by");

    assert!(
        !output.status.success(),
        "expected non-zero exit on bad input"
    );
    let stderr = output_text(&output.stderr);
    assert!(
        stderr.contains("invalid-syntax"),
        "stderr should include invalid-syntax diagnostic:\n{stderr}"
    );
    assert!(
        stderr.contains("broken.by"),
        "stderr should include file path:\n{stderr}"
    );
    assert!(
        stderr.contains("Found 3 diagnostics"),
        "stderr should include diagnostic count footer:\n{stderr}"
    );
    assert!(
        !stderr.contains("transpile failed"),
        "stderr should not include legacy opaque message:\n{stderr}"
    );
    let stdout = output_text(&output.stdout);
    assert!(
        stdout.is_empty(),
        "stdout should be empty when transpile aborts:\n{stdout}"
    );
}

/// The lowering asks for the names it needs one at a time and the driver puts them on one
/// `from typing import …` line. The lazy-import rewrite reads that line again and re-emits the
/// names it leaves eager, which it has to do without taking the line apart. `by_transforms`'
/// own tests run with lazy imports switched off, so only a test of the command sees this.
#[test]
fn transpile_writes_one_import_line_for_the_names_it_adds() {
    let out = transpile(
        "def apply(f: (int) -> int, xs: list[int] = []) -> int:\n\
         \x20   return f(xs[0] if xs else 0)\n",
    );
    assert!(out.contains("from typing import Any, Callable\n"), "{out}");
    assert_eq!(
        out.matches("from typing import").count(),
        1,
        "the names the lowering added should share one import line:\n{out}"
    );
}

#[test]
fn transpile_malformed_inputs_never_panic() {
    // adversarial / truncated basedpython snippets must produce a clean
    // outcome (a diagnostic or valid output), never a Rust panic
    let inputs = [
        "x: (",
        "a ?? ",
        "() -> ",
        "class A[",
        "a: int &",
        "lazy",
        "def f[T:",
        "x: (name:",
        "@kw",
        "typeof",
        "(a: int, b: int) ->",
        "x: list[(name: str,",
        "def f() ->",
        "a: int & str &",
        "match",
    ];
    for src in inputs {
        let mut child = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .arg("transpile")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn by");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(src.as_bytes())
            .unwrap();
        let output = child.wait_with_output().expect("by did not exit");
        let stderr = output_text(&output.stderr);
        assert!(
            !stderr.contains("panicked") && !stderr.contains("RUST_BACKTRACE"),
            "transpiler panicked on malformed input {src:?}:\n{stderr}"
        );
        // a panic is signalled by exit code 101; anything else is a clean
        // diagnostic (failure) or successful transpile
        assert_ne!(
            output.status.code(),
            Some(101),
            "transpiler aborted (panic) on malformed input {src:?}"
        );
    }
}

#[test]
fn run_renders_parse_error_and_aborts() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "a b\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(!output.status.success(), "expected non-zero exit");
    let stderr = output_text(&output.stderr);
    assert!(
        stderr.contains("invalid-syntax"),
        "stderr should include invalid-syntax diagnostic:\n{stderr}"
    );
    assert!(
        stderr.contains("main.by"),
        "stderr should reference the offending file:\n{stderr}"
    );
    assert!(
        stderr.contains("Found 3 diagnostics"),
        "stderr should include diagnostic count footer:\n{stderr}"
    );
}

#[test]
fn build_renders_parse_error_and_aborts() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("bad.by"), "a b\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(!output.status.success(), "expected non-zero exit");
    let stderr = output_text(&output.stderr);
    assert!(
        stderr.contains("invalid-syntax"),
        "stderr should include invalid-syntax diagnostic:\n{stderr}"
    );
    assert!(
        !dir.path().join("build").join("bad.py").exists(),
        "build should not emit output when parse error present"
    );
}

/// `--output-format` puts each diagnostic on a line of its own, apart from the lines saying what
/// the build wrote, and drops the count, which is a sentence for a person
#[test]
fn build_prints_its_diagnostics_in_the_format_asked_for() {
    let dir = Scratch::new("build_output_format");
    fs::create_dir_all(&*dir).unwrap();
    fs::write(dir.join("main.by"), "x: int = \"nope\"\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--output-format", "github"])
        .current_dir(&*dir)
        .output()
        .expect("failed to spawn by");

    assert!(
        !output.status.success(),
        "a diagnostic still fails the build"
    );
    let stderr = output_text(&output.stderr);
    let diagnostics: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("::"))
        .collect();
    assert_eq!(diagnostics.len(), 1, "one line per diagnostic:\n{stderr}");
    assert!(
        diagnostics[0].starts_with("::error title=ty (invalid-assignment),file=")
            && diagnostics[0].contains("main.by,line=1,col=10,"),
        "{stderr}"
    );
    assert!(stderr.contains("main.by -> "), "{stderr}");
    assert!(!stderr.contains("Found 1 diagnostic"), "{stderr}");
    // the output is written whatever the format
    assert!(dir.join("build").join("main.py").exists());
}

/// the format is read from `TY_OUTPUT_FORMAT` too, as `by check` reads it
#[test]
fn build_reads_the_output_format_from_the_environment() {
    let dir = Scratch::new("build_output_format_env");
    fs::create_dir_all(&*dir).unwrap();
    fs::write(dir.join("main.by"), "x: int = \"nope\"\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env(EnvVars::TY_OUTPUT_FORMAT, "concise")
        .arg("build")
        .current_dir(&*dir)
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(
        stderr.contains("main.by:1:10: error[invalid-assignment] "),
        "{stderr}"
    );
}

#[test]
fn run_refuses_to_execute_on_check_errors() {
    // a program that fails `by check` must never execute — here `T` cannot be
    // inferred from the `object`-typed argument, so the bare call is a check
    // error; it previously slipped through to a runtime TypeError from the
    // `generic` wrapper
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "def f[T](t: object):\n    print(T)\n\nf(1)\nf(\"\")\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(!output.status.success(), "expected non-zero exit");
    let stderr = output_text(&output.stderr);
    let stdout = output_text(&output.stdout);
    assert!(
        stderr.contains("unspecialized-reified-generic"),
        "stderr should carry the check error:\n{stderr}"
    );
    assert!(
        !stderr.contains("Traceback") && !stdout.contains("Traceback"),
        "the program must not have executed:\nstdout: {stdout}\nstderr: {stderr}"
    );
}

#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test prints why it was skipped"
)]
fn run_min_version_newer_than_interpreter_errors() {
    // an explicit --min-version above the interpreter's version would emit
    // code the interpreter cannot parse; `run` must refuse with a clear error
    let Some(python) = ["python3.13", "python3"].into_iter().find(|p| {
        Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }) else {
        eprintln!("skipping: no python interpreter available");
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "print(1)\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--min-version", "3.99", "main"])
        .env("PYTHON", python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(!output.status.success(), "expected non-zero exit");
    let stderr = output_text(&output.stderr);
    assert!(
        stderr.contains("is newer than") && stderr.contains("3.99"),
        "stderr should explain the version conflict:\n{stderr}"
    );
}

#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test prints why it was skipped"
)]
fn run_honors_explicit_min_version() {
    // the flag used to be silently overridden by the interpreter probe
    let Some(python) = ["python3.13", "python3"].into_iter().find(|p| {
        Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }) else {
        eprintln!("skipping: no python interpreter available");
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "print('versioned')\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--min-version", "3.9", "main"])
        .env("PYTHON", python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "versioned");
}

#[test]
fn build_skips_hidden_directories() {
    // files under hidden directories (`.claude`, `.git`, …) are not project
    // sources: they must be neither checked nor emitted
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "print(1)\n").unwrap();
    let hidden = dir.path().join(".claude").join("worktrees").join("x");
    fs::create_dir_all(&hidden).unwrap();
    fs::write(hidden.join("junk.by"), "a b\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    assert!(
        !stderr.contains("junk"),
        "hidden-directory file must not be checked:\n{stderr}"
    );
    assert!(dir.path().join("build").join("main.py").exists());
    assert!(
        !dir.path().join("build").join(".claude").exists(),
        "hidden-directory file must not be emitted"
    );
}

/// what a project exports is not in its `pyproject.toml` as far as its users are
/// concerned — nothing installs one — so the build writes it into the package
#[test]
fn build_writes_what_the_project_exports_into_its_marker() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"my-lib\"\nversion = \"0.1.0\"\n\
         \n[tool.basedpython.analysis]\nexported-dependencies = [\"numpy\"]\n",
    )
    .unwrap();
    let package = dir.path().join("my_lib");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();
    fs::write(
        package.join("frames.by"),
        "def frame() -> int:\n    return 1\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    assert_eq!(
        fs::read_to_string(dir.path().join("build").join("my_lib").join("by.typed")).unwrap(),
        "exported-dependencies = [\"numpy\"]\n"
    );
}

/// how the `.by` sources were lowered is fixed in the python the build ships, so a project
/// that reads the sources has to be told, and the marker is what travels with them
#[test]
fn build_writes_its_lowering_into_its_marker() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"my-lib\"\nversion = \"0.1.0\"\n\
         \n[tool.basedpython.lowering]\ncompatibility = true\n",
    )
    .unwrap();
    let package = dir.path().join("my_lib");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        package.join("__init__.by"),
        "protocol Labelled:\n    def label(self) -> str\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    assert_eq!(
        fs::read_to_string(dir.path().join("build").join("my_lib").join("by.typed")).unwrap(),
        "[lowering]\ncompatibility = true\n"
    );
}

/// a package the build emitted is marked as basedpython's even when the project
/// exports nothing: the file's presence is what marks it
#[test]
fn build_writes_a_marker_for_a_project_that_exports_nothing() {
    let dir = tempdir().expect("tempdir");
    let package = dir.path().join("my_lib");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    let marker = dir.path().join("build").join("my_lib").join("by.typed");
    assert!(marker.exists(), "expected build/my_lib/by.typed:\n{stderr}");
    assert_eq!(fs::read_to_string(marker).unwrap(), "");
}

/// the build mirrors the project file for file: a src-layout project's `src/pkg/main.by` lands
/// at `build/src/pkg/main.py`, where a path it works out from its `__file__` leads where it does in
/// the project, and the launcher the build writes starts the program with `src` on `sys.path`, as
/// the checker reads it, so `run.main` names the module as an import does
#[test]
fn build_mirrors_the_project_and_starts_it_through_its_launcher() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"package-name\"\nversion = \"0.1.0\"\n\
         \n[tool.basedpython.run]\nmain = \"package_name.main\"\n",
    )
    .unwrap();
    let package = dir.path().join("src").join("package_name");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();
    fs::write(package.join("main.by"), "print(\"src layout\")\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    let out = dir.path().join("build");
    assert!(
        out.join("src")
            .join("package_name")
            .join("main.py")
            .exists(),
        "expected build/src/package_name/main.py:\n{stderr}"
    );
    assert!(
        !out.join("package_name").exists(),
        "the module root is a directory of the mirror, as it is of the project:\n{stderr}"
    );
    let record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(out.join("_by_build.json")).unwrap()).unwrap();
    assert_eq!(record["layout"], "mirror");
    assert_eq!(
        record["searchPath"]["roots"],
        serde_json::json!(["src", "."])
    );
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let ran = Command::new(&python)
        .arg("_by_launch.py")
        .current_dir(&out)
        .output()
        .expect("failed to spawn python");
    assert_eq!(
        output_text(&ran.stdout).trim(),
        "src layout",
        "{}",
        output_text(&ran.stderr)
    );
}

/// a `PYTHONPATH` naming a module root of the project is that root, whose `.by` modules python
/// imports: it passes the check, the run and the built program, and the search path the build
/// records, and its launcher, are the configuration's whatever `PYTHONPATH` the build ran with
#[test]
fn a_python_path_naming_a_module_root_is_that_root() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n",
            ),
            ("src/app/__init__.by", ""),
            ("src/app/__main__.by", "print(\"app ran\")\n"),
        ],
    );
    let src = dir.path().join("src");
    let checked = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env("PYTHONPATH", &src)
        .arg("check")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(checked.status.success(), "{checked:?}");
    let ran = in_place(dir.path(), cache.path())
        .env("PYTHONPATH", &src)
        .arg("app")
        .output()
        .expect("failed to spawn by");
    assert_eq!(output_text(&ran.stdout), "app ran\n", "{ran:?}");
    let built = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env("PYTHONPATH", &src)
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(built.status.success(), "{built:?}");
    let record: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(dir.path().join("build").join("_by_build.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        record["searchPath"]["roots"],
        serde_json::json!(["src", "."])
    );
}

/// a build whose check fails still writes its tree, for a debugger to read, but no launcher in a
/// mirror: nothing starts the program the build refused
#[test]
fn a_build_whose_check_fails_writes_no_launcher() {
    let dir = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.13\"\n",
            ),
            ("main.by", "x: int = 'one'\nprint(x)\n"),
        ],
    );
    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--layout", "mirror"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(!output.status.success(), "the check fails\n{output:?}");
    let tree = dir.path().join("build");
    assert!(
        tree.join("main.py").is_file(),
        "the tree is written\n{output:?}"
    );
    assert!(
        !tree.join("_by_launch.py").exists(),
        "the tree holds no launcher\n{output:?}"
    );
}

/// the launcher starts the program as plain python with the project's search paths on `PYTHONPATH`
/// starts it: the project's `sitecustomize` runs in the program and in every python it starts, and
/// a module it cannot find is python's own `No module named` and exit status
#[test]
fn the_launcher_starts_the_program_as_plain_python_with_the_search_paths_does() {
    let dir = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.13\"\n\
                 [tool.ty.environment]\nroot = [\"src\"]\n",
            ),
            ("src/sitecustomize.py", "PROJECT = True\n"),
            (
                "src/main.by",
                "import subprocess\nimport sys\n\n\
                 code = 'import sys; print(hasattr(sys.modules.get(\"sitecustomize\"), \"PROJECT\"))'\n\
                 child = subprocess.run([sys.executable, '-c', code], capture_output=True, text=True)\n\
                 print(hasattr(sys.modules.get('sitecustomize'), 'PROJECT'), child.stdout.strip())\n",
            ),
        ],
    );
    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(
        output.status.success(),
        "by build failed:\n{}",
        output_text(&output.stderr)
    );
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let launch = |args: &[&str]| {
        Command::new(&python)
            .args(args)
            .current_dir(dir.path().join("build"))
            .env_remove("PYTHONPATH")
            .output()
            .expect("failed to spawn python")
    };
    let ran = launch(&["_by_launch.py", "-m", "main"]);
    assert_eq!(
        output_text(&ran.stdout),
        "True True\n",
        "{}",
        output_text(&ran.stderr)
    );
    let missing = launch(&["_by_launch.py", "-m", "nope"]);
    let plain = launch(&["-m", "nope"]);
    assert_eq!(missing.status.code(), plain.status.code());
    assert_eq!(output_text(&missing.stderr), output_text(&plain.stderr));
    // a wrapper that runs the launcher as its script keeps running in the program's python
    let profiled = launch(&["-m", "cProfile", "_by_launch.py", "-m", "main"]);
    let profiled_out = output_text(&profiled.stdout);
    assert!(
        profiled_out.starts_with("True True\n") && profiled_out.contains("function calls"),
        "{profiled:?}"
    );
    // the head of `sys.path` and the search path behind it are plain python's with the module
    // roots on `PYTHONPATH`, and so are the interpreter's flags
    let code = "import sys; print(sys.path[:2], sys.flags.optimize)";
    let launched = launch(&["-O", "_by_launch.py", "-c", code]);
    let src = dir.path().join("build").join("src");
    let plain = Command::new(&python)
        .args(["-O", "-c", code])
        .current_dir(dir.path().join("build"))
        .env("PYTHONPATH", &src)
        .output()
        .expect("failed to spawn python");
    assert_eq!(
        output_text(&launched.stdout),
        output_text(&plain.stdout),
        "{launched:?}"
    );
    // a script's exit status is its own, and what it raises is reported without the launcher
    fs::write(
        dir.path().join("build").join("exits.py"),
        "import sys\nif len(sys.argv) > 1:\n    raise ValueError(sys.argv[1])\nsys.exit(3)\n",
    )
    .unwrap();
    assert_eq!(
        launch(&["_by_launch.py", "exits.py"]).status.code(),
        Some(3)
    );
    let raised = launch(&["_by_launch.py", "exits.py", "boom"]);
    let raised_err = output_text(&raised.stderr);
    assert_eq!(raised.status.code(), Some(1));
    assert!(
        raised_err.contains("ValueError: boom") && !raised_err.contains("_by_launch.py"),
        "{raised_err}"
    );
}

/// a project packaged with `basedpython.build` is asked of as a wheel installs it: a module the
/// wheel ships that imports one it does not ship is reported by `by check` as
/// `unshippable-first-party-module`, and the build the backend packages from refuses it, whether or
/// not the rule is enabled, while the project without that import builds, naming its package
#[test]
fn check_and_the_wheel_build_refuse_an_import_the_wheel_does_not_ship() {
    let dir = tempdir().expect("tempdir");
    let out = tempdir().expect("tempdir");
    let configuration = |rule: &str| {
        format!(
            "[build-system]\nrequires = [\"basedpython\"]\nbuild-backend = \"basedpython.build\"\n\n\
             [project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.13\"\n\
             [tool.ty.environment]\nroot = [\"src\", \"lib\"]\n\
             [tool.ty.rules]\nunshippable-first-party-module = \"{rule}\"\n"
        )
    };
    write_project(
        dir.path(),
        &[
            ("lib/helpers.by", "X: int = 1\n"),
            ("src/app/__init__.by", "import helpers\n\nY = helpers.X\n"),
        ],
    );
    fs::write(dir.path().join("pyproject.toml"), configuration("error")).unwrap();
    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(args)
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by")
    };
    let wheel_build = |by: &dyn Fn(&[&str]) -> std::process::Output| {
        by(&[
            "build",
            "--layout",
            "wheel",
            "--print-manifest",
            "--out",
            out.path().to_str().unwrap(),
        ])
    };
    let checked = by(&["check", "--output-format", "concise"]);
    let stdout = output_text(&checked.stdout);
    assert!(
        !checked.status.success()
            && stdout.contains(
                "error[unshippable-first-party-module] Module `helpers` resolves to another \
                 module once the project is installed from its wheel"
            ),
        "{checked:?}"
    );

    fs::write(dir.path().join("pyproject.toml"), configuration("ignore")).unwrap();
    let built = wheel_build(&by);
    let stderr = output_text(&built.stderr);
    assert!(
        !built.status.success() && stderr.contains("python finds no `helpers` to import"),
        "{built:?}"
    );

    fs::write(dir.path().join("src/app/__init__.by"), "Y: int = 1\n").unwrap();
    fs::write(dir.path().join("pyproject.toml"), configuration("error")).unwrap();
    let checked = by(&["check"]);
    assert!(checked.status.success(), "{checked:?}");
    let built = wheel_build(&by);
    assert!(built.status.success(), "{built:?}");
    assert!(
        output_text(&built.stdout)
            .lines()
            .any(|line| line == "package app"),
        "{built:?}"
    );
}

/// a wheel ships a namespace package the project declares at the top of a packaging root as python
/// imports one, a directory without an initializer, which the build names to the backend apart
/// from its packages. its `by.typed` markers go in the outermost packages inside it, as a marker
/// counts only inside a package and one in the namespace package's own directory would be every
/// distribution's that installs a portion of it. a namespace package the project does not declare
/// is no part of the wheel, so an import of one from a shipped module is reported and refused
#[test]
fn check_and_the_wheel_build_ship_a_declared_namespace_package() {
    let dir = tempdir().expect("tempdir");
    let out = tempdir().expect("tempdir");
    let configuration = |namespace: &str| {
        format!(
            "[build-system]\nrequires = [\"basedpython\"]\nbuild-backend = \"basedpython.build\"\n\n\
             [project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.13\"\n\
             [tool.ty.environment]\nnamespace-packages = [{namespace}]\n"
        )
    };
    write_project(
        dir.path(),
        &[
            ("src/acme/thing.by", "T: int = 1\n"),
            ("src/acme/plugin/__init__.by", "P: int = 2\n"),
            ("src/tools/run.py", "R = 3\n"),
            (
                "src/app/__init__.by",
                "import acme.thing\nimport acme.plugin\n\nX = acme.thing.T + acme.plugin.P\n",
            ),
        ],
    );
    fs::write(
        dir.path().join("pyproject.toml"),
        configuration("\"src/acme\""),
    )
    .unwrap();
    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(args)
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by")
    };
    let wheel_build = || {
        by(&[
            "build",
            "--layout",
            "wheel",
            "--print-manifest",
            "--out",
            out.path().to_str().unwrap(),
        ])
    };
    let checked = by(&["check"]);
    assert!(checked.status.success(), "{checked:?}");
    let built = wheel_build();
    assert!(built.status.success(), "{built:?}");
    let manifest = output_text(&built.stdout);
    let shipped: Vec<&str> = manifest
        .lines()
        .filter(|line| line.starts_with("package ") || line.starts_with("namespace-package "))
        .collect();
    assert_eq!(
        shipped,
        ["namespace-package acme", "package app"],
        "{built:?}"
    );
    let laid_out = files_below(out.path());
    for (path, present) in [
        ("acme/thing.py", true),
        ("acme/__init__.py", false),
        ("acme/by.typed", false),
        ("acme/plugin/__init__.py", true),
        ("acme/plugin/by.typed", true),
        ("app/by.typed", true),
    ] {
        assert_eq!(
            laid_out.contains(Path::new(path)),
            present,
            "{path}: {laid_out:?}"
        );
    }

    // declared nowhere, `tools` is a namespace package to python, but not one the wheel ships
    fs::write(
        dir.path().join("src/app/__init__.by"),
        "import tools.run\n\nX = tools.run.R\n",
    )
    .unwrap();
    let checked = by(&["check", "--output-format", "concise"]);
    assert!(
        !checked.status.success()
            && output_text(&checked.stdout).contains(
                "error[unshippable-first-party-module] Module `tools.run` resolves to another \
                 module once the project is installed from its wheel"
            ),
        "{checked:?}"
    );
    let built = wheel_build();
    assert!(
        !built.status.success()
            && output_text(&built.stderr).contains("python finds no `tools.run` to import"),
        "{built:?}"
    );
}

/// an environment a test packages a project for and installs it into, as a frontend would: the
/// packaging backend of this repository, run by the environment's own python with the `by` under
/// test beside it, and a stand-in for `uv_build`, which no python the tests run on has to have,
/// that packages what it is asked to as `uv_build` does
struct Packaging {
    python: PathBuf,
    site_packages: PathBuf,
    /// where the stand-in is, and the backend
    modules: [PathBuf; 2],
}

impl Packaging {
    /// the stand-in for `uv_build`: a wheel of every file below the directories `module-name`
    /// names, each of which holds an initializer unless `namespace` is set
    const UV_BUILD: &'static str = r#"
import os, tomllib, zipfile


def _project():
    with open("pyproject.toml", "rb") as file:
        return tomllib.load(file)


def _stem():
    project = _project()["project"]
    return f"{project['name'].replace('-', '_')}-{project['version']}"


def prepare_metadata_for_build_wheel(out, settings=None):
    directory = _stem() + ".dist-info"
    os.makedirs(os.path.join(out, directory))
    with open(os.path.join(out, directory, "METADATA"), "w") as file:
        file.write("Metadata-Version: 2.3\n")
    return directory


prepare_metadata_for_build_editable = prepare_metadata_for_build_wheel


def _write(out, files):
    name = _stem() + "-py3-none-any.whl"
    record = _stem() + ".dist-info/RECORD"
    files[record] = "".join(f"{path},,\n" for path in [*files, record]).encode()
    with zipfile.ZipFile(os.path.join(out, name), "w") as archive:
        for path, contents in files.items():
            archive.writestr(path, contents)
    return name


def build_wheel(out, settings=None):
    backend = _project()["tool"]["uv"]["build-backend"]
    files = {}
    for module in backend["module-name"]:
        if not backend.get("namespace") and not any(
            os.path.exists(os.path.join(module, "__init__" + suffix))
            for suffix in (".py", ".pyi")
        ):
            raise Exception(f"Expected a Python module at: {module}/__init__.py")
        for directory, _, names in os.walk(module):
            for name in names:
                path = os.path.join(directory, name)
                with open(path, "rb") as file:
                    files[path.replace(os.sep, "/")] = file.read()
    return _write(out, files)


def build_editable(out, settings=None):
    return _write(out, {_stem() + ".pth": os.getcwd().encode()})
"#;

    /// an environment at `directory`, `None` on a python the backend reads no project with
    fn new(directory: &Path) -> Option<Self> {
        let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
        let modern = without_user_configuration(&mut Command::new(&python))
            .args(["-c", "import tomllib"])
            .output()
            .expect("python runs");
        if !modern.status.success() {
            return None;
        }
        let venv = directory.join("venv");
        let created = without_user_configuration(&mut Command::new(&python))
            .args(["-m", "venv", "--without-pip"])
            .arg(&venv)
            .output()
            .expect("python runs");
        assert!(created.status.success(), "{created:?}");
        let (scripts, executable) = if cfg!(windows) {
            (venv.join("Scripts"), ".exe")
        } else {
            (venv.join("bin"), "")
        };
        let by = scripts.join(format!("by{executable}"));
        fs::hard_link(by_executable(), &by)
            .or_else(|_| fs::copy(by_executable(), &by).map(|_| ()))
            .unwrap();
        let python = scripts.join(format!("python{executable}"));
        let site_packages = without_user_configuration(&mut Command::new(&python))
            .args([
                "-c",
                "import sysconfig; print(sysconfig.get_paths()['purelib'])",
            ])
            .output()
            .expect("python runs");
        let site_packages = output_text(&site_packages.stdout);
        let stand_in = directory.join("stand-in");
        write_project(&stand_in, &[("uv_build.py", Self::UV_BUILD)]);
        Some(Self {
            site_packages: PathBuf::from(site_packages.trim()),
            python,
            modules: [
                stand_in,
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../python"),
            ],
        })
    }

    /// what the backend's hook `hook` makes of `project` in `out`
    fn build(&self, project: &Path, hook: &str, out: &Path) -> std::process::Output {
        let program = format!(
            "import sys\nsys.path[:0] = sys.argv[1:3]\nimport basedpython.build as backend\n\
             print(backend.{hook}(sys.argv[3]))"
        );
        without_user_configuration(&mut Command::new(&self.python))
            .args(["-c", &program])
            .args(&self.modules)
            .arg(out)
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .envs(cache_home(test_cache_home()))
            .env_remove(EnvVars::VIRTUAL_ENV)
            .current_dir(project)
            .output()
            .expect("python runs")
    }

    /// the artifact the backend's hook `hook` makes of `project`
    fn built(&self, project: &Path, hook: &str) -> PathBuf {
        let out = self.modules[0].join("dist").join(hook);
        let built = self.build(project, hook, &out);
        assert!(built.status.success(), "{hook}: {built:?}");
        let name = output_text(&built.stdout);
        out.join(name.trim().lines().last().unwrap())
    }

    /// the names of the files in the wheel or source distribution `archive`
    fn names(&self, archive: &Path) -> std::collections::BTreeSet<String> {
        let program = "\
import sys, tarfile, zipfile
path = sys.argv[1]
names = zipfile.ZipFile(path).namelist() if path.endswith('.whl') else tarfile.open(path).getnames()
print('\\n'.join(names))";
        let listed = without_user_configuration(&mut Command::new(&self.python))
            .args(["-c", program])
            .arg(archive)
            .output()
            .expect("python runs");
        assert!(listed.status.success(), "{listed:?}");
        output_text(&listed.stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// put what is in `archive` into `directory`
    fn extract(&self, archive: &Path, directory: &Path) {
        let extracted = without_user_configuration(&mut Command::new(&self.python))
            .args([
                "-c",
                "import shutil, sys; shutil.unpack_archive(*sys.argv[1:])",
            ])
            .arg(archive)
            .arg(directory)
            .arg(
                if archive
                    .extension()
                    .is_some_and(|extension| extension == "whl")
                {
                    "zip"
                } else {
                    "gztar"
                },
            )
            .output()
            .expect("python runs");
        assert!(extracted.status.success(), "{extracted:?}");
    }

    /// install what the backend's hook `hook` makes of `project`
    fn install(&self, project: &Path, hook: &str) {
        self.extract(&self.built(project, hook), &self.site_packages);
    }

    /// what the environment's python prints of `program`, the last line of what it raises after it
    fn run(&self, program: &str) -> String {
        let output = without_user_configuration(&mut Command::new(&self.python))
            .args(["-I", "-c", program])
            .current_dir(&self.modules[0])
            .output()
            .expect("python runs");
        let raised = output_text(&output.stderr);
        format!(
            "{}{}",
            output_text(&output.stdout),
            raised.lines().last().unwrap_or_default()
        )
    }

    /// what `by check` of a project holding `main`, with this environment, says on each line of it
    fn check(&self, main: &str) -> Vec<String> {
        let dependent = self.modules[0].join("dependent");
        write_project(
            &dependent,
            &[
                (
                    "pyproject.toml",
                    "[project]\nname = \"dependent\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n",
                ),
                ("main.py", main),
            ],
        );
        let checked = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(["check", "--output-format", "concise", "--python"])
            .arg(self.python.parent().unwrap().parent().unwrap())
            .current_dir(&dependent)
            .output()
            .expect("failed to spawn by");
        output_text(&checked.stdout)
            .lines()
            .filter(|line| line.starts_with("main.py") && !line.contains("undeclared-dependency"))
            .map(str::to_owned)
            .collect()
    }
}

/// the `pyproject.toml` of a project packaged with `basedpython.build`
const PACKAGED: &str = "[build-system]\nrequires = [\"basedpython\"]\n\
                        build-backend = \"basedpython.build\"\n\n[project]\nname = \"s\"\n\
                        version = \"0\"\nrequires-python = \">=3.11\"\n";

/// a basedpython source or stub an ignore file hides is no part of the project: the build carries
/// none over, where a project depending on this one would read it, and neither the wheel nor the
/// source distribution holds one, nor does what is rebuilt from that, away from the repository
/// whose ignore file hides it. a project depending on either install says the same of an import of
/// one, and gets the same at runtime: nothing of a module that is only hidden, and the python of one
/// beside python. what is no basedpython source is carried over, whatever an ignore file says
#[test]
fn a_source_an_ignore_file_hides_is_shipped_nowhere() {
    let scratch = Scratch::new("by_cli_hidden_source_ships_nowhere");
    let Some(wheel) = Packaging::new(&scratch.join("wheel")) else {
        return;
    };
    let editable = Packaging::new(&scratch.join("editable")).expect("the same python");
    let project = scratch.join("project");
    write_project(
        &project,
        &[
            ("pyproject.toml", PACKAGED),
            (".git/HEAD", "ref: refs/heads/main\n"),
            (
                ".gitignore",
                "secret.by\nboth.by\nstub.byi\ngenerated.py\n/src/hidden/\nbuild/\n",
            ),
            ("src/app/__init__.by", ""),
            ("src/app/main.by", "M: int = 1\n"),
            ("src/app/secret.by", "TOKEN: str = \"s3cr3t\"\n"),
            ("src/app/both.by", "B: int = 1\n"),
            ("src/app/both.py", "B = \"python\"\n"),
            ("src/app/stub.byi", "S: int\n"),
            ("src/app/stub.py", "S = \"python\"\n"),
            ("src/app/generated.py", "G = 1\n"),
            ("src/hidden/__init__.by", "H: int = 1\n"),
            ("src/hidden/data.json", "{}\n"),
        ],
    );
    let hidden = |path: &str| {
        [
            "secret.",
            "both.by",
            "stub.byi",
            "stub.pyi",
            "hidden/__init__",
        ]
        .iter()
        .any(|name| path.contains(name))
    };

    let built = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(&project)
        .output()
        .expect("failed to spawn by");
    assert!(built.status.success(), "{built:?}");
    let mirror: Vec<String> = files_below(&project.join("build"))
        .iter()
        .map(|path| path.display().to_string().replace('\\', "/"))
        .collect();
    let mirror: Vec<&str> = mirror.iter().map(String::as_str).collect();
    for path in ["src/app/main.by", "src/app/both.py", "src/app/generated.py"] {
        assert!(mirror.contains(&path), "{path}: {mirror:?}");
    }
    assert!(!mirror.iter().any(|path| hidden(path)), "{mirror:?}");

    let shipped = wheel.built(&project, "build_wheel");
    let names = wheel.names(&shipped);
    for path in [
        "app/main.by",
        "app/main.py",
        "app/both.py",
        "app/generated.py",
    ] {
        assert!(names.contains(path), "{path}: {names:?}");
    }
    assert!(!names.iter().any(|path| hidden(path)), "{names:?}");
    assert!(
        !names.iter().any(|path| path.starts_with("hidden/")),
        "{names:?}"
    );

    let source = wheel.built(&project, "build_sdist");
    let sources = wheel.names(&source);
    assert!(sources.contains("s-0/src/app/main.by"), "{sources:?}");
    assert!(!sources.iter().any(|path| hidden(path)), "{sources:?}");
    let unpacked = scratch.join("unpacked");
    wheel.extract(&source, &unpacked);
    let rebuilt = wheel.built(&unpacked.join("s-0"), "build_wheel");
    assert_eq!(
        wheel.names(&rebuilt),
        names,
        "the wheel of the source distribution"
    );

    wheel.install(&project, "build_wheel");
    editable.install(&project, "build_editable");
    for (kind, install) in [("wheel", &wheel), ("editable", &editable)] {
        assert_eq!(
            install.check(
                "from app.secret import TOKEN\nfrom app.both import B\nfrom app.stub import S\n\
                 import hidden\nfrom typing import reveal_type\nreveal_type(B)\nreveal_type(S)\n"
            ),
            [
                "main.py:1:6: error[import-not-found] Cannot resolve imported module `app.secret`",
                "main.py:4:8: error[import-not-found] Cannot resolve imported module `hidden`",
                "main.py:6:13: info[revealed-type] Revealed type: `Literal[\"python\"]`",
                "main.py:7:13: info[revealed-type] Revealed type: `Literal[\"python\"]`",
            ],
            "{kind}"
        );
        assert_eq!(
            install.run("from app.both import B; from app.stub import S; print(B, S)"),
            "python python\n",
            "{kind}"
        );
        for module in ["app.secret", "hidden"] {
            assert_eq!(
                install.run(&format!("import {module}")),
                format!("ModuleNotFoundError: No module named '{module}'"),
                "{kind}"
            );
        }
    }
}

/// a source or stub an ignore file hides speaks for no module the project has python for: `by check`
/// reads the python beside it, which is what runs, whatever the package declares of its sources
#[test]
fn check_reads_the_python_beside_a_source_an_ignore_file_hides() {
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    write_project(
        dir.path(),
        &[
            ("pyproject.toml", PACKAGED),
            (".ignore", "both.by\nstub.byi\n"),
            ("src/app/__init__.py", ""),
            ("src/app/both.by", "B: int = 1\n"),
            ("src/app/both.py", "B = \"python\"\n"),
            ("src/app/stub.byi", "S: int\n"),
            ("src/app/stub.py", "S = \"python\"\n"),
            (
                "src/app/main.by",
                "from app.both import B\nfrom app.stub import S\n\nprint(B.upper(), S.upper())\n",
            ),
        ],
    );
    let ran = run_in_place(dir.path(), cache.path(), &["app.main"]);
    assert_eq!(output_text(&ran.stdout), "PYTHON PYTHON\n", "{ran:?}");
    // a package that declares its sources authoritative, where a visible one would speak for it
    write_project(dir.path(), &[("src/app/by.typed", "")]);
    let checked = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("check")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(checked.status.success(), "{checked:?}");
}

/// `by build` and `by run` refuse a name the project provides exactly where `by check` reports it:
/// nothing of a package an ignore file hides, whatever the build carries over beside it, nor of a
/// module of an extra search path outside the project, is reported anywhere where the program
/// imports none of it, and an import of either is reported and refused
#[test]
fn check_and_the_build_agree_on_a_module_no_file_of_the_project_is() {
    let layouts: [(&str, &str, ProjectFiles<'_>, &str); 6] = [
        (
            "a hidden package beside data",
            "",
            &[
                (".ignore", "gen/\n"),
                ("src/gen/__init__.by", "G: int = 1\n"),
                ("src/gen/data.json", "{}\n"),
            ],
            "gen",
        ),
        (
            "a hidden package",
            "",
            &[
                (".ignore", "gen/\n"),
                ("src/gen/__init__.by", "G: int = 1\n"),
            ],
            "gen",
        ),
        (
            "a hidden package beside hidden python",
            "",
            &[
                (".ignore", "gen/\n"),
                ("src/gen/__init__.by", "G: int = 1\n"),
                ("src/gen/plain.py", "P = 1\n"),
            ],
            "gen",
        ),
        (
            "a directory of nothing but a hidden module",
            "",
            &[
                (".ignore", "mod.by\n"),
                ("src/gen/mod.by", "G: int = 1\n"),
                ("src/gen/data.json", "{}\n"),
            ],
            "gen.mod",
        ),
        (
            "an ignore file of the package's own",
            "",
            &[
                ("src/gen/.ignore", "*\n"),
                ("src/gen/__init__.by", "G: int = 1\n"),
                ("src/gen/mod.by", "G: int = 1\n"),
            ],
            "gen.mod",
        ),
        (
            "an extra search path outside the project",
            "[tool.ty.environment]\nextra-paths = [\"../extra\"]\n",
            &[("../extra/gen.py", "G = 1\n")],
            "gen",
        ),
    ];
    for (index, (name, configuration, files, module)) in layouts.into_iter().enumerate() {
        let scratch = Scratch::new(format_args!("by_cli_check_and_build_agree_{index}"));
        let project = scratch.join("project");
        write_project(&project, files);
        let pyproject = format!("{PACKAGED}{configuration}");
        write_project(
            &project,
            &[("pyproject.toml", &pyproject), ("src/app/__init__.by", "")],
        );
        for (program, accepted) in [
            ("print(\"ran\")\n".to_owned(), true),
            (format!("import {module}\n\nprint({module})\n"), false),
        ] {
            write_project(&project, &[("src/app/main.by", &program)]);
            let by = |args: &[&str]| {
                by_command()
                    .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
                    .args(args)
                    .current_dir(&project)
                    .output()
                    .expect("failed to spawn by")
            };
            let checked = by(&["check"]);
            assert_eq!(
                checked.status.success(),
                accepted,
                "{name}: check of {program}{checked:?}"
            );
            let wheel = scratch.join("wheel");
            for args in [
                &["build"][..],
                &[
                    "build",
                    "--layout",
                    "wheel",
                    "--out",
                    wheel.to_str().unwrap(),
                ],
            ] {
                let built = by(args);
                assert_eq!(
                    built.status.success(),
                    accepted,
                    "{name}: {args:?} of {program}{built:?}"
                );
            }
            let ran = by(&["run", "app.main"]);
            assert_eq!(
                output_text(&ran.stdout),
                if accepted { "ran\n" } else { "" },
                "{name}: run of {program}{ran:?}"
            );
            assert_eq!(ran.status.success(), accepted, "{name}: {ran:?}");
        }
    }
}

/// a wheel ships what its project declares of the root that declares it: a directory of a declared
/// namespace package's name in another root, a packaging root or the project root, is shipped on
/// its own account or not at all, by a wheel and an editable install alike, and an import of a
/// module in one from a module that is shipped is reported and refused
#[test]
fn a_namespace_package_is_shipped_from_the_root_that_declares_it() {
    let scratch = Scratch::new("by_cli_namespace_of_one_root");
    let Some(wheel) = Packaging::new(&scratch.join("wheel")) else {
        return;
    };
    let editable = Packaging::new(&scratch.join("editable")).expect("the same python");
    let project = scratch.join("project");
    let pyproject = format!(
        "{PACKAGED}[tool.ty.environment]\nroot = [\"src\", \"lib\", \".\"]\n\
         package-roots = [\"src\", \"lib\"]\nnamespace-packages = [\"src/acme\"]\n"
    );
    write_project(
        &project,
        &[
            ("pyproject.toml", &pyproject),
            (
                "src/app/__init__.by",
                "from acme.one import ONE\n\nprint(ONE)\n",
            ),
            ("src/acme/one.by", "ONE: int = 1\n"),
            ("lib/acme/two.py", "TWO = 2\n"),
            ("acme/script.py", "print(\"a script of the project's\")\n"),
        ],
    );
    let names = wheel.names(&wheel.built(&project, "build_wheel"));
    let acme: Vec<&String> = names
        .iter()
        .filter(|name| name.starts_with("acme/"))
        .collect();
    assert_eq!(acme, ["acme/one.by", "acme/one.py"], "{names:?}");
    // what is left out of the wheel is part of the project all the same
    let sources = wheel.names(&wheel.built(&project, "build_sdist"));
    assert!(sources.contains("s-0/lib/acme/two.py"), "{sources:?}");
    assert!(sources.contains("s-0/acme/script.py"), "{sources:?}");
    wheel.install(&project, "build_wheel");
    editable.install(&project, "build_editable");
    for (kind, install) in [("wheel", &wheel), ("editable", &editable)] {
        assert_eq!(install.run("import app"), "1\n", "{kind}");
        for module in ["acme.two", "acme.script"] {
            assert_eq!(
                install.run(&format!("import {module}")),
                format!("ModuleNotFoundError: No module named '{module}'"),
                "{kind}"
            );
            assert_eq!(
                install.check(&format!("import {module}\n")).len(),
                1,
                "{kind}"
            );
        }
    }

    write_project(
        &project,
        &[(
            "src/app/__init__.by",
            "from acme.two import TWO\n\nprint(TWO)\n",
        )],
    );
    let checked = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["check", "--output-format", "concise"])
        .current_dir(&project)
        .output()
        .expect("failed to spawn by");
    assert!(
        !checked.status.success()
            && output_text(&checked.stdout)
                .contains("error[unshippable-first-party-module] Module `acme.two`"),
        "{checked:?}"
    );
    for hook in ["build_wheel", "build_editable"] {
        let refused = wheel.build(&project, hook, &scratch.join("refused"));
        assert!(!refused.status.success(), "{hook}: {refused:?}");
    }
}

/// a tree `by compile` writes is one an editable install imports from as it does from one `by build`
/// writes, whether or not the sources are in it, as both write the same record of it
#[test]
fn an_editable_install_imports_what_by_compile_writes() {
    let Some(native) = native_interpreter() else {
        return;
    };
    let scratch = Scratch::new("by_cli_editable_compiled");
    let Some(install) = Packaging::new(&scratch.join("environment")) else {
        return;
    };
    for (index, configuration) in ["", "[tool.basedpython.build]\nsources = false\n"]
        .into_iter()
        .enumerate()
    {
        let project = scratch.join(format!("project{index}"));
        let pyproject = format!("{PACKAGED}{configuration}");
        write_project(
            &project,
            &[
                ("pyproject.toml", &pyproject),
                ("src/app/__init__.by", "def f() -> int:\n    return 1\n"),
                ("src/app/sub/mod.by", "def g() -> int:\n    return 2\n"),
            ],
        );
        install.install(&project, "build_editable");
        let program = "import app, app.sub.mod; print(app.f(), app.sub.mod.g())";
        assert_eq!(install.run(program), "1 2\n", "{index}: built");
        let record = || {
            let record = fs::read_to_string(project.join("build/_by_build.json")).unwrap();
            let record: serde_json::Value = serde_json::from_str(&record).unwrap();
            record["installs"].clone()
        };
        let built = record();
        let compiled = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env(EnvVars::PYTHON, &native)
            .arg("compile")
            .current_dir(&project)
            .output()
            .expect("failed to spawn by");
        assert!(compiled.status.success(), "{compiled:?}");
        assert_eq!(record(), built, "{index}");
        assert_eq!(install.run(program), "1 2\n", "{index}: compiled");
    }
}

/// the import hook of an editable install answers for nothing of a record that is not what
/// `by build` writes, and says nothing of any other import, whatever is in the record: it is asked
/// about every name nothing ahead of it has, by every program of the environment
#[test]
fn the_hook_of_an_editable_install_survives_its_record() {
    let scratch = Scratch::new("by_cli_editable_record");
    let Some(install) = Packaging::new(&scratch.join("environment")) else {
        return;
    };
    let project = scratch.join("project");
    write_project(
        &project,
        &[
            ("pyproject.toml", PACKAGED),
            ("src/app/__init__.by", "A: int = 1\n"),
        ],
    );
    install.install(&project, "build_editable");
    let record = project.join("build/_by_build.json");
    let written = fs::read(&record).unwrap();
    let program = "\
try:
    import not_there
except ModuleNotFoundError:
    print('not there')
import app
print(app.A)";
    assert_eq!(install.run(program), "not there\n1\n");
    let deep = format!("{{\"not_there\": {}", "[".repeat(200_000));
    for (name, contents) in [
        ("nothing", &b""[..]),
        ("not utf-8", b"\xff\xfe\"not_there\" \"app\""),
        ("no json", b"\"not_there\" \"app\""),
        ("no object", b"[\"not_there\", \"app\"]"),
        (
            "no object of installs",
            b"{\"installs\": [\"not_there\", \"app\"]}",
        ),
        (
            "not a number",
            b"{\"installs\": {\"app\": [\"src\"]}, \"x\": NaN}",
        ),
        (
            "no path",
            b"{\"installs\": {\"app\": [\"a\\u0000b\"], \"not_there\": [\"\\u0000\"]}}",
        ),
        ("nested too deep", deep.as_bytes()),
    ] {
        fs::write(&record, contents).unwrap();
        assert_eq!(
            install.run(program),
            "not there\nModuleNotFoundError: No module named 'app'",
            "{name}"
        );
        assert_eq!(
            install.check("import app\n"),
            ["main.py:1:8: error[import-not-found] Cannot resolve imported module `app`"],
            "{name}"
        );
    }
    fs::write(&record, written).unwrap();
    assert_eq!(install.run(program), "not there\n1\n");
}

/// a project in a directory whose path is not ascii, or reads like an escape, is imported from as
/// any other, whatever encoding python reads a `.pth` in, and by `by check` alike
#[test]
fn an_editable_install_of_a_project_at_an_unusual_path() {
    let scratch = Scratch::new("by_cli_editable_path");
    let Some(install) = Packaging::new(&scratch.join("environment")) else {
        return;
    };
    let mut names = vec!["calf\u{e9} \u{1f600} 'quoted'"];
    if cfg!(unix) {
        names.extend([r"win\udemy", r"a\ud83d\n", "a\"b"]);
    }
    for name in names {
        let project = scratch.join(name).join("project");
        write_project(
            &project,
            &[
                ("pyproject.toml", PACKAGED),
                ("src/app/__init__.by", "A: int = 1\n"),
            ],
        );
        install.install(&project, "build_editable");
        let pth = fs::read(install.site_packages.join("s-0.pth")).unwrap();
        assert!(pth.is_ascii(), "{name}: {pth:?}");
        let canonical = canonical(&project.join("build/src/app/__init__.py"));
        assert_eq!(
            install.run(
                "import app, os, sys\nsys.stdout.reconfigure(encoding='utf-8')\n\
                 print(os.path.realpath(app.__file__))"
            ),
            format!("{canonical}\n")
        );
        assert_eq!(
            install.check("import app\nfrom typing import reveal_type\nreveal_type(app.A)\n"),
            ["main.py:3:13: info[revealed-type] Revealed type: `int`"],
            "{name}"
        );
    }
}

/// an editable install imports from the tree `by build` writes what a wheel of the project
/// installs, where the wheel installs it, among the installed packages: an installed
/// distribution's `helpers` is imported, not the module of the project root the wheel does not
/// ship, nothing of the tree but the shipped packages is importable, a declared namespace package
/// takes the portion another distribution installs along with its own, and a package a rebuild
/// adds is imported without installing the project again. `by check` of another project with it
/// installed resolves what python imports of it, a stub package of its among them, and reports a
/// module of its build the install does not import
#[test]
fn an_editable_install_imports_what_a_wheel_installs() {
    let scratch = Scratch::new("by_cli_editable_install");
    let Some(install) = Packaging::new(&scratch.join("environment")) else {
        return;
    };
    let project = scratch.join("project");
    let pyproject = format!(
        "{PACKAGED}[tool.ty.environment]\nroot = [\"src\", \".\"]\n\
         namespace-packages = [\"src/acme\"]\n"
    );
    write_project(
        &project,
        &[
            ("pyproject.toml", &pyproject),
            (
                "src/app/__init__.by",
                "def main() -> str:\n    return \"app\"\n",
            ),
            ("src/acme/thing.by", "T: str = \"thing\"\n"),
            ("src/untyped-stubs/__init__.pyi", "U: int\n"),
            ("helpers.py", "H = \"project\"\n"),
            ("tests/test_app.py", "import app\n"),
        ],
    );
    // what the environment installs beside the project: distributions of a top-level `helpers` and
    // of the package the project's stubs are of, and another portion of the namespace package
    write_project(
        &install.site_packages,
        &[
            ("helpers/__init__.py", "H = \"distribution\"\n"),
            ("untyped/__init__.py", "U = \"untyped\"\n"),
            ("acme/other.py", "O = \"other\"\n"),
        ],
    );
    install.install(&project, "build_editable");
    assert_eq!(
        install.run(
            "import app, helpers, acme.thing, acme.other, os, pkgutil\n\
             print(app.main(), helpers.H, acme.thing.T, acme.other.O)\n\
             print(app.__file__.endswith(os.path.join('build', 'src', 'app', '__init__.py')))\n\
             names = {module.name for module in pkgutil.iter_modules()}\n\
             print(names & {'app', 'acme', 'tests', 'untyped-stubs'})\n\
             for name in ['tests', 'src', 'scripts', '_by_launch', '_by_sourcemap']:\n\
             \x20   try:\n\
             \x20       __import__(name)\n\
             \x20       print('imported', name)\n\
             \x20   except ImportError:\n\
             \x20       pass\n"
        ),
        "app distribution thing other\nTrue\n{'app'}\n"
    );
    assert_eq!(
        install.check(
            "from typing import reveal_type\n\nfrom app import main\nimport acme.thing\n\
             import tests.test_app\nfrom untyped import U\n\nreveal_type(main())\nreveal_type(U)\n"
        ),
        [
            "main.py:5:8: error[import-not-found] Cannot resolve imported module `tests.test_app`",
            "main.py:8:13: info[revealed-type] Revealed type: `str`",
            "main.py:9:13: info[revealed-type] Revealed type: `int`",
        ]
    );

    write_project(&project, &[("src/extra/__init__.by", "E: int = 1\n")]);
    let rebuilt = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(&project)
        .output()
        .expect("failed to spawn by");
    assert!(rebuilt.status.success(), "{rebuilt:?}");
    assert_eq!(install.run("import extra\nprint(extra.E)\n"), "1\n");
}

/// a wheel installs its packages into the directory every other distribution of the environment
/// installed into: a package the project ships that another distribution installed too is
/// reported by `by check` and refused by the build the backend packages from, as installing the
/// one overwrites the other's files, while one the project's own earlier install put there is not
#[test]
fn check_and_the_wheel_build_refuse_a_package_another_distribution_installs() {
    let dir = tempdir().expect("tempdir");
    let out = tempdir().expect("tempdir");
    let Some(site_packages) = environment_with_pth(&dir.path().join(".venv"), "") else {
        return;
    };
    // an installed `django`, and the project's own earlier install of `app`
    for (path, contents) in [
        ("django/__init__.py", "VERSION = (6, 0)\n"),
        (
            "django-6.0.dist-info/RECORD",
            "django/__init__.py,,\ndjango-6.0.dist-info/RECORD,,\n",
        ),
        (
            "django-6.0.dist-info/METADATA",
            "Name: django\nVersion: 6.0\n",
        ),
        ("app/__init__.py", "Y = 1\n"),
        (
            "s-0.dist-info/RECORD",
            "app/__init__.py,,\ns-0.dist-info/RECORD,,\n",
        ),
        ("s-0.dist-info/METADATA", "Name: s\nVersion: 0\n"),
    ] {
        let path = site_packages.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    fs::write(
        dir.path().join("pyproject.toml"),
        "[build-system]\nrequires = [\"basedpython\"]\nbuild-backend = \"basedpython.build\"\n\n\
         [project]\nname = \"s\"\nversion = \"0\"\nrequires-python = \">=3.13\"\n\
         [tool.ty.environment]\nroot = [\"src\"]\n",
    )
    .unwrap();
    write_project(
        dir.path(),
        &[
            ("src/app/__init__.by", "Y: int = 1\n"),
            ("src/django/__init__.by", "MINE: int = 1\n"),
        ],
    );
    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env_remove("VIRTUAL_ENV")
            .env_remove("CONDA_PREFIX")
            .args(args)
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by")
    };
    let wheel_build = || {
        by(&[
            "build",
            "--layout",
            "wheel",
            "--out",
            out.path().to_str().unwrap(),
        ])
    };
    let checked = by(&["check", "--output-format", "concise"]);
    let stdout = output_text(&checked.stdout);
    assert!(
        !checked.status.success()
            && stdout.contains("error[unshippable-first-party-module] Module `django`")
            && !stdout.contains("Module `app`"),
        "{checked:?}"
    );
    let built = wheel_build();
    let stderr = output_text(&built.stderr);
    assert!(
        !built.status.success()
            && stderr.contains("where the distribution `django` installed one of the name too"),
        "{built:?}"
    );

    fs::remove_dir_all(dir.path().join("src/django")).unwrap();
    let checked = by(&["check"]);
    assert!(checked.status.success(), "{checked:?}");
    let built = wheel_build();
    assert!(built.status.success(), "{built:?}");
}

/// `build/` outlives the build that wrote it — a test runner, a debugger or an
/// editor reads it later — so it is the tree where a `.by` really can be saved
/// after the transpile, and the one that needs the digests to say so
#[test]
fn build_writes_a_sourcemap_beside_the_generated_python() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "print(\"built\")\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    let out = dir.path().join("build");
    let map = fs::read_to_string(out.join("_by_sourcemap.py")).expect("sourcemap module");

    // read the keys out of the file rather than rebuilding them: the build
    // spells a path the way the system handed it over, which is neither the
    // test's `dir.path()` (a symlink under `/tmp` on macOS) nor its canonical
    // form (a `\\?\` path with the long directory name on windows)
    let first_key_of = |table: &str| {
        let (_, body) = map
            .split_once(&format!("{table} = {{\n"))
            .unwrap_or_else(|| panic!("no {table} table:\n{map}"));
        let entry = body.lines().next().expect("an entry");
        entry
            .trim()
            .split_once(": ")
            .unwrap_or_else(|| panic!("no key in {table}:\n{map}"))
            .0
            .to_owned()
    };

    let mapped = first_key_of("SOURCEMAP");
    assert!(
        mapped.ends_with("main.py\""),
        "the generated module should be mapped by its own path:\n{map}"
    );
    assert_eq!(
        mapped,
        first_key_of("DIGESTS"),
        "both tables key the same generated file:\n{map}"
    );
    assert!(
        map.contains(&format!("{mapped}: {{\"by\": \"sha256:")),
        "the entry should carry a digest of each side:\n{map}"
    );
    // the runner shim belongs to `by run`; a build output is not an entry point
    assert!(
        !out.join("_by_runner.py").exists(),
        "the runner shim should not be written into a build output"
    );
}

/// Build `source` on its own and return its one `SOURCEMAP` line table, plus the
/// generated python it describes.
fn sourcemap_table_for(source: &str) -> (Vec<Option<u32>>, String) {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), source).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(
        output.status.success(),
        "by build failed:\n{}",
        output_text(&output.stderr)
    );

    let out = dir.path().join("build");
    let map = fs::read_to_string(out.join("_by_sourcemap.py")).expect("sourcemap module");
    let generated = fs::read_to_string(out.join("main.py")).expect("generated module");

    // the one entry's line table, read out of the rendered table rather than rebuilt:
    // this is the text a debugger reads, so it is the text worth asserting on. it is the
    // entry's last string, packed as the map's comment describes
    let (_, body) = map
        .split_once("SOURCEMAP = {\n")
        .expect("a SOURCEMAP table");
    let entry = body.lines().next().expect("an entry");
    let packed = entry
        .strip_suffix("\"),")
        .and_then(|rest| rest.rsplit_once(", \""))
        .unwrap_or_else(|| panic!("no line table in {entry}:\n{map}"))
        .1;
    // the empty string is a table of no lines, which `split` would read as one empty element
    let table = if packed.is_empty() {
        Vec::new()
    } else {
        packed
            .split(',')
            .map(|item| match item {
                "-" => None,
                n => Some(n.parse::<u32>().unwrap_or_else(|e| panic!("{n}: {e}"))),
            })
            .collect()
    };
    (table, generated)
}

/// An empty `.by` is an entry whose line table and columns are both empty strings: a table of no
/// lines, which a run unpacks when it imports the module, and past which it maps the frames of
/// the module that imported it.
#[test]
fn an_empty_module_maps_to_a_table_of_no_lines_and_runs() {
    let (table, generated) = sourcemap_table_for("");
    assert_eq!(table.len(), generated.lines().count(), "{generated:?}");

    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("empty.by"), "").unwrap();
    fs::write(
        dir.path().join("main.by"),
        "import empty\n\ndef boom() -> None:\n    raise ValueError(\"bang\")\n\nboom()\n",
    )
    .unwrap();
    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert!(!output.status.success(), "expected the program to raise");
    assert!(
        stderr.contains("main.by\", line 6, in <module>")
            && stderr.contains("main.by\", line 4, in boom")
            && stderr.contains("ValueError: bang"),
        "{stderr}"
    );
}

/// **The last line of a file that ends without a newline is still a line.**
///
/// A debugger binds a `.by` breakpoint by looking the line up in this table, and
/// `None` there means "prelude, no `.by` line is behind this". The table used to
/// be built one entry per `\n`, so a file whose last line had no terminator lost
/// that line's entry and the entry-point epilogue's `None`s slid up over it — the
/// user's own last line reported as generated prelude, and a breakpoint on it
/// refused and silently never hit.
///
/// Asserted against the rendered `_by_sourcemap.py` rather than the library that
/// wrote it, because what a debugger reads is the file.
#[test]
fn a_source_without_a_trailing_newline_still_maps_its_last_line() {
    let body = "def helper() -> int:\n    return 1\n\ndef main():\n    print(helper())";
    let (without, generated) = sourcemap_table_for(body);
    let (with_newline, _) = sourcemap_table_for(&format!("{body}\n"));

    assert_eq!(
        without, with_newline,
        "the terminator closes the last line, it does not add one"
    );
    assert_eq!(
        without.len(),
        generated.lines().count(),
        "one entry per generated line:\n{generated}"
    );

    // `    print(helper())` is `.by` line 4
    let printed = generated
        .lines()
        .position(|line| line.contains("print(helper())"))
        .expect("the statement is in the output");
    assert_eq!(
        without[printed],
        Some(4),
        "the user's last line maps to itself:\n{without:?}\n{generated}"
    );

    // and the entry-point guard `by` appended is charged to the line `main` is
    // defined on, `.by` line 3, which is what asks for it — the fix must not buy
    // the last line back by mapping the guard onto it
    let epilogue = generated
        .lines()
        .position(|line| line.starts_with("if __name__ =="))
        .expect("the entry-point guard is appended");
    assert!(
        without[epilogue..].iter().all(|line| *line == Some(3)),
        "the appended guard is not at `def main`'s line:\n{without:?}\n{generated}"
    );
    assert!(
        epilogue > printed,
        "the guard comes after the user's code:\n{generated}"
    );
}

/// the counterpart at run time: `run.main` names the module, and the temporary
/// tree `by run` executes has to be rooted the same way
#[test]
fn run_resolves_a_src_layout_entry_point() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"package-name\"\nversion = \"0.1.0\"\n\
         \n[tool.basedpython.run]\nmain = \"package_name.main\"\n",
    )
    .unwrap();
    let package = dir.path().join("src").join("package_name");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();
    fs::write(package.join("main.by"), "print(\"src layout\")\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("run")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "src layout");
}

/// the emit target defaults to the version the project configures, so the two
/// halves of the toolchain agree about which python this project targets — a
/// 3.13 project was getting `typing_extensions` shims it does not need and
/// cannot import
#[test]
fn build_targets_the_configured_python_version() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\nrequires-python = \">=3.13\"\n",
    )
    .unwrap();
    fs::write(dir.path().join("main.by"), "type X = int\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    let emitted = fs::read_to_string(dir.path().join("build/main.py")).unwrap();
    assert!(
        !emitted.contains("typing_extensions"),
        "a 3.13 target needs no shim:\n{emitted}"
    );
    assert!(emitted.contains("type X = int"), "got:\n{emitted}");
}

/// a build is not all-or-nothing: a file mid-edit must not take down the build
/// of every unrelated module, which is exactly when a code generator or a test
/// runner is reached for
#[test]
fn build_emits_every_file_it_can_past_a_broken_one() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("good.by"), "print(1)\n").unwrap();
    fs::write(dir.path().join("broken.by"), "x = (\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(
        dir.path().join("build/good.py").exists(),
        "the parseable file must still be emitted:\n{stderr}"
    );
    assert!(
        !output.status.success(),
        "the broken file still fails the build:\n{stderr}"
    );
    assert!(stderr.contains("broken.by"), "got:\n{stderr}");
}

/// the modules are transpiled in parallel and handed over in source order. a
/// build reports every module it could not emit, in that order, while a run
/// stops at the first one: the program cannot run without it, so nothing after
/// it is reported or run
#[test]
fn transpile_failures_are_reported_in_source_order() {
    let dir = tempdir().expect("tempdir");
    // each module takes over the name the runtime's `Some(...)` wrapper is
    // provided under, which the transpile refuses. `by check` has nothing to say
    // about it, so a run gets as far as transpiling
    let refused = "from typing import Optional\n\nx = Some(3)\nprint(x!)\n";
    // the first module is the larger, so it is the last to finish: an order
    // the transpiles finished in would put it after `b.by`
    let mut larger = String::new();
    for i in 0..400 {
        let _ = write!(larger, "\ndef f{i}(x: int) -> int:\n    return x + {i}\n");
    }
    fs::write(dir.path().join("a.by"), format!("{refused}{larger}")).unwrap();
    fs::write(dir.path().join("b.by"), refused).unwrap();
    fs::write(dir.path().join("main.by"), "print('main ran')\n").unwrap();
    let by = |args: &[&str]| {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(args)
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by")
    };
    let refusals = |stderr: &str| -> Vec<String> {
        let lines: Vec<&str> = stderr.lines().collect();
        lines
            .windows(2)
            .filter(|pair| pair[0].starts_with("error[transpile-refused]"))
            .map(|pair| pair[1].trim().to_owned())
            .collect()
    };

    let build = by(&["build"]);
    let stderr = output_text(&build.stderr);
    assert!(!build.status.success(), "{stderr}");
    assert_eq!(
        refusals(&stderr),
        ["--> a.by:1:20", "--> b.by:1:20"],
        "got:\n{stderr}"
    );

    let run = by(&["run", "main"]);
    let stderr = output_text(&run.stderr);
    assert!(!run.status.success(), "{stderr}");
    assert_eq!(refusals(&stderr), ["--> a.by:1:20"], "got:\n{stderr}");
    assert!(
        !output_text(&run.stdout).contains("main ran"),
        "the program ran past a module it could not transpile"
    );
}

/// `by build` walks the project's own file set, so `src.exclude` applies to it
/// exactly as it does to `by check`
#[test]
fn build_honours_src_exclude() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n\
         \n[tool.basedpython.src]\nexclude = [\"tests/negative\"]\n",
    )
    .unwrap();
    fs::write(dir.path().join("main.by"), "print(1)\n").unwrap();
    let negative = dir.path().join("tests").join("negative");
    fs::create_dir_all(&negative).unwrap();
    fs::write(negative.join("bad.by"), "def f(:\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    assert!(
        !stderr.contains("bad.by"),
        "excluded file checked:\n{stderr}"
    );
    assert!(dir.path().join("build/main.py").exists());
    assert!(!dir.path().join("build/tests").exists());
}

#[test]
fn transpile_proceeds_past_non_syntax_errors() {
    // type errors are surfaced as diagnostics but don't block transpile —
    // many basedpython type forms look like type errors to ty
    let dir = tempdir().expect("tempdir");
    let by_path = dir.path().join("typed.by");
    fs::write(&by_path, "x: int = \"string\"\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("transpile")
        .arg(&by_path)
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "expected success despite type error:\n{}",
        output_text(&output.stderr)
    );
    let stderr = output_text(&output.stderr);
    assert!(
        stderr.contains("invalid-assignment"),
        "stderr should include type-error diagnostic:\n{stderr}"
    );
    let stdout = output_text(&output.stdout);
    let body = stdout
        .strip_prefix("from __future__ import annotations\n")
        .unwrap_or(&stdout);
    assert_eq!(body.trim(), "x: int = \"string\"");
}

#[test]
fn transpile_directory_reverses_in_place() {
    // `by transpile --reverse <dir>` converts every `.py` under the tree into a
    // `.by` in place, deleting the original; venv/cache dirs are skipped
    let dir = tempdir().expect("tempdir");
    let root = dir.path();
    fs::create_dir_all(root.join("pkg")).unwrap();
    fs::write(
        root.join("pkg/models.py"),
        "def find(x: int | None) -> int:\n    return x if x is not None else 0\n",
    )
    .unwrap();
    // a file inside a skipped directory must be left untouched
    fs::create_dir_all(root.join(".venv")).unwrap();
    fs::write(root.join(".venv/dep.py"), "x = 1\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("transpile")
        .arg("--reverse")
        .arg(root)
        .output()
        .expect("failed to spawn by");
    assert!(
        output.status.success(),
        "reverse dir failed:\n{}",
        output_text(&output.stderr)
    );

    assert!(!root.join("pkg/models.py").exists(), "original .py removed");
    let reversed = fs::read_to_string(root.join("pkg/models.by")).unwrap();
    assert!(
        reversed.contains("?? 0"),
        "coalesce reversed to basedpython form:\n{reversed}"
    );
    // skipped-dir file is left as-is
    assert!(root.join(".venv/dep.py").exists());
    assert!(!root.join(".venv/dep.by").exists());
}

#[test]
fn transpile_directory_round_trips_through_build() {
    // reverse a whole project, then `by build` it back: the forward pass uses
    // one shared project db, so the cross-module form round-trips
    let dir = tempdir().expect("tempdir");
    let root = dir.path();
    fs::create_dir_all(root.join("pkg")).unwrap();
    fs::write(root.join("pkg/__init__.by"), "").unwrap();
    fs::write(
        root.join("pkg/models.by"),
        "def find(x: int | None) -> int:\n    return x ?? 0\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(root)
        .output()
        .expect("failed to spawn by");
    assert!(
        output.status.success(),
        "build failed:\n{}",
        output_text(&output.stderr)
    );

    let built = fs::read_to_string(root.join("build/pkg/models.py")).unwrap();
    assert!(
        built.contains("x if x is not None else 0"),
        "coalesce lowered back to python:\n{built}"
    );
}

/// an interpreter of python `3.minor` or later, for a test whose program needs it: `needs` says
/// why. none is a skip, said so
///
/// `$PYTHON` is what pins the interpreter for every python-executing test, so an explicit one is
/// the answer whenever it is new enough, and a skip when it is not: a run that pinned an old
/// interpreter is asking about that interpreter, and quietly picking another would answer a
/// question nobody asked
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn python_at_least(minor: u8, needs: &str) -> Option<String> {
    let new_enough = |python: &str| {
        Command::new(python)
            .args([
                "-c",
                &format!("import sys; sys.exit(sys.version_info < (3, {minor}))"),
            ])
            .output()
            .is_ok_and(|out| out.status.success())
    };
    let found = match std::env::var("PYTHON") {
        Ok(pinned) => Some(pinned).filter(|pinned| new_enough(pinned)),
        Err(_) => ["python3.13", "python3.12", "python3"]
            .into_iter()
            .find(|python| new_enough(python))
            .map(str::to_owned),
    };
    if found.is_none() {
        eprintln!("skipping: no python 3.{minor}+ interpreter, which {needs}");
    }
    found
}

/// an interpreter new enough to run a reified generic: reification keeps the native pep 695
/// type-parameter list, which python has from 3.12, and the transpiler refuses one for an older
/// target rather than write a program that cannot run there (see
/// `reified_generic_below_312_is_refused_rather_than_run`)
fn python_at_least_312() -> Option<String> {
    python_at_least(12, "a reified generic needs")
}

/// source read from stdin is analysed at the version it is transpiled for, as a project's
/// modules are. `frozendict` is a builtin from 3.15, past ty's newest python, so the
/// conversion its annotation makes is only written where the analysis knows it
#[test]
fn stdin_is_analysed_at_the_version_it_is_transpiled_for() {
    let out = run_transpile("a: frozendict[str, str] = {}\n", &["--min-version", "3.15"]);
    assert!(out.contains("= frozendict()"), "{out}");
}

/// a file, and a directory, are checked at the version they are transpiled for rather than at
/// the version the project declares. an f-string that reuses its quote is python from 3.12, so
/// checked at the project's 3.11 the transpile refused it
#[test]
fn a_project_is_checked_at_the_version_it_is_transpiled_for() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"p\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "name = \"world\"\nprint(f\"{\"hello\"} {name}\")\n",
    )
    .unwrap();

    let file = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .current_dir(dir.path())
        .args(["transpile", "--min-version", "3.12", "main.by"])
        .output()
        .expect("failed to spawn by");
    assert!(file.status.success(), "{}", output_text(&file.stderr));
    assert!(
        output_text(&file.stdout).contains("print(f\"{\"hello\"} {name}\")"),
        "{}",
        output_text(&file.stdout)
    );

    let tree = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .current_dir(dir.path())
        .args(["transpile", "--min-version", "3.12", "."])
        .output()
        .expect("failed to spawn by");
    assert!(tree.status.success(), "{}", output_text(&tree.stderr));
    let written = fs::read_to_string(dir.path().join("main.py")).unwrap();
    assert!(
        written.contains("print(f\"{\"hello\"} {name}\")"),
        "{written}"
    );
}

/// transpile with `--min-version 3.13` — reified generics require native PEP
/// 695 syntax in the output (the closure mechanism), available from 3.12+.
fn transpile_at_313(source: &str) -> String {
    run_transpile(source, &["--min-version", "3.13"])
}

#[test]
fn reified_generic_wraps_and_preserves_call_site() {
    // `T` in a value position reifies: the function is wrapped in `@generic`
    // and the specialized call site keeps its `[int]` (routes through the
    // wrapper) instead of being stripped like an erased generic
    let out = transpile_at_313(
        "\
def f[T](t: object):
    return isinstance(t, T)

f[int](1)
",
    );
    assert!(
        out.contains("@generic  # basedpython: reified"),
        "reified function should be wrapped:\n{out}"
    );
    assert!(
        out.contains("f[int](1)"),
        "reified call site must keep its type args:\n{out}"
    );
}

#[test]
fn reified_class_binds_its_type_argument_from_the_receiver() {
    // `T` in a value position reifies the class: it is decorated with
    // `@generic_class`, the method that reads `T` opens by binding it from its
    // receiver, and the construction names the specialization ty solved
    let out = transpile_at_313(
        "\
class A[T]:
    def f(self):
        print(T)

a: A[int] = A()
a.f()
",
    );
    assert!(
        out.contains("@generic_class  # basedpython: reified"),
        "reified class should be decorated:\n{out}"
    );
    assert!(
        out.contains("        T = _type_argument(self, \"T\")"),
        "the read should bind from the receiver:\n{out}"
    );
    assert!(
        out.contains("a: A[int] = A[int]()"),
        "the construction should name its specialization:\n{out}"
    );
}

#[test]
fn reified_class_reads_its_type_argument_at_runtime() {
    // the whole contract end to end: an instance built from `A[int]` answers
    // `int` when its method reads the class's type parameter
    let Some(python) = python_at_least_312() else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
class A[T]:
    def f(self):
        print(T)

a: A[int] = A()
a.f()
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .env("PYTHON", &python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "<class 'int'>");
}

#[test]
fn reified_function_binds_a_type_argument_given_by_name() {
    // a keyword names the type parameter it binds, the way the checker reads it, whatever
    // order the keywords are written in: against the receiver's declared class, whose method an
    // override may rename, and through a module attribute. a keyword-variadic pack still takes
    // them all
    let Some(python) = python_at_least(13, "a type-parameter default needs") else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("helpers.by"),
        "\
def pick[T, U]():
    return (T, U)
",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "\
import helpers

def g[T]():
    return T

def h[T, U = str]():
    return (T, U)

def p[**Kwargs]():
    return Kwargs

class D:
    def m[T = bytes, U = str](self):
        return (T, U)

class E(D):
    override def m[U = bytes, T = str](self):
        return (U, T)

def through(d: D):
    return d.m[U=int]()

def main():
    print(g[T=int]())
    print(h[U=int, T=str]())
    print(p[a=int, b=str]())
    print(D().m[U=int]())
    print(through(E()))
    print(helpers.pick[U=int, T=str]())
",
    )
    .unwrap();

    let check = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["check"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(
        check.status.success(),
        "by check failed:\n{}",
        output_text(&check.stdout)
    );

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .env("PYTHON", &python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).lines().collect::<Vec<_>>(),
        [
            "<class 'int'>",
            "(<class 'str'>, <class 'int'>)",
            "{'a': <class 'int'>, 'b': <class 'str'>}",
            "(<class 'bytes'>, <class 'int'>)",
            "(<class 'bytes'>, <class 'int'>)",
            "(<class 'str'>, <class 'int'>)",
        ]
    );
}

/// below 3.12 python has no native type-parameter list for a reified generic to keep, so
/// `by run` refuses the program rather than run one that cannot read its type argument. a 3.11
/// interpreter makes 3.11 the target, as `--min-version 3.11` does here on any interpreter
#[test]
fn reified_generic_below_312_is_refused_rather_than_run() {
    let Some(python) = python_at_least(11, "the program is built for") else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
class A[T]:
    def f(self):
        print(T)

print(\"ran\")
A[int]().f()
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--min-version", "3.11", "main"])
        .env("PYTHON", &python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(!output.status.success(), "by run should refuse:\n{stderr}");
    assert!(
        stderr.contains("reified generic class `A` requires python 3.12 or newer"),
        "the refusal should name the class and the version it needs:\n{stderr}"
    );
    assert_eq!(output_text(&output.stdout).trim(), "", "nothing should run");
}

#[test]
fn declared_reified_generic_wraps_a_body_that_never_reads_it() {
    // the `reified` modifier drives the whole pipeline on its own: the keyword
    // is stripped from the output, the function is wrapped, and the call site
    // keeps its type argument even though the body never reads `T`
    let out = transpile_at_313(
        "\
def f[reified T]():
    print(\"ok\")

f[int]()
",
    );
    assert!(
        out.contains("@generic  # basedpython: reified"),
        "declared reification should wrap the function:\n{out}"
    );
    assert!(
        out.contains("def f[T]():"),
        "the modifier has no python spelling and must be stripped:\n{out}"
    );
    assert!(
        out.contains("f[int]()"),
        "reified call site must keep its type args:\n{out}"
    );
}

#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test prints why it was skipped"
)]
fn declared_reified_generic_runs() {
    // the specialization step is a real runtime operation, so `f[int]()` only
    // works because the keyword put the wrapper there — a plain `def f[T]` is
    // not subscriptable
    let Some(python) = ["python3.13"].into_iter().find(|p| {
        Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }) else {
        eprintln!("skipping: no python 3.13 interpreter available");
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "def f[reified T]():\n    print(\"ok\")\n\nf[int]()\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .env("PYTHON", python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "ok");
}

#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test prints why it was skipped"
)]
fn reified_generic_infers_specialization_from_arguments() {
    // bare calls of a reified generic reify through inference: the transpiler
    // injects the statically inferred type argument, so `1 is T` observes the
    // argument's class at runtime
    let Some(python) = ["python3.13"].into_iter().find(|p| {
        Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }) else {
        eprintln!("skipping: no python 3.13 interpreter available");
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "def f[T](t: T):\n    print(1 is T)\n\nf(1)\nf(\"\")\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .env("PYTHON", python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "True\nFalse");
}

/// a binding the rewritten call can't see leaves it reading what the checker solved
#[test]
fn bare_call_reads_the_module_binding_past_one_it_cannot_see() {
    let Some(python) = python_at_least_312() else {
        return;
    };
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
class K: ...

def solved[T](x: T):
    return T

class Attribute:
    K = 5

    def m(self):
        return solved(K())

print(Attribute().m())
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .env("PYTHON", python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "<class '__main__.K'>");
}

/// a literal the runtime can't compare is written as its class, and a test reads that class
#[test]
fn bare_call_tests_the_class_a_float_literal_is_written_as() {
    let Some(python) = python_at_least_312() else {
        return;
    };
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
def tests[T](v: T, x: object) -> bool:
    return x is T

class Field[T]:
    def __init__(self, v: T) -> None: ...
    def has(self, x: object) -> bool:
        return x is T

print(tests(1.5, 2.5))
print(tests(1.5, \"a\"))
print(tests(\"a\".upper(), \"A\"))
print(Field(1.5).has(2.5))
print(Field(1.5).has(\"a\"))
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .env("PYTHON", python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).lines().collect::<Vec<_>>(),
        ["True", "False", "True", "True", "False"]
    );
}

/// a bare call holds what the subscript the call could have written holds
#[test]
fn new_type_default_runs_as_the_specialization_written_out() {
    let Some(python) = python_at_least(13, "a type-parameter default needs") else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
from typing import NewType

U = NewType(\"U\", int)

def g[T = U]():
    return T

def nested[T = list[U]]():
    return T

def solved[T](x: T):
    return T

class C[T = U]:
    def read(self) -> object:
        return T

print(g())
print(g[U]())
print(nested())
print(nested[list[U]]())
print(solved(U(1)))
print(C().read())
print(C[U]().read())
print(C[int]().read())
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .env("PYTHON", python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).lines().collect::<Vec<_>>(),
        [
            "__main__.U",
            "__main__.U",
            "list[__main__.U]",
            "list[__main__.U]",
            "__main__.U",
            "__main__.U",
            "__main__.U",
            "<class 'int'>"
        ]
    );
}

#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test prints why it was skipped"
)]
fn reified_generic_runs_value_position() {
    // run only on a 3.13+ interpreter — the source's `def g[T = int]()` uses a
    // PEP 696 type-param default, which parses natively only from 3.13 (a 3.12
    // interpreter rejects it). probe `python3.13`; skip cleanly when it's absent
    let Some(python) = ["python3.13"].into_iter().find(|p| {
        Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }) else {
        eprintln!("skipping: no python 3.13 interpreter available");
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
def f[T](t: object):
    print(T)
    return t is T

def g[T = int]():
    print(T)

class Box:
    def kind[T](self) -> object:
        print(T)
        return T

print(f[int](1))
print(f[str](1))
g()
g[bytes]()
Box().kind[float]()
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .env("PYTHON", python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "<class 'int'>\nTrue\n<class 'str'>\nFalse\n<class 'int'>\n<class 'bytes'>\n<class 'float'>"
    );
}

#[test]
fn type_reification_makes_specializations_explicit() {
    // a bare generic *constructor* call carries its inferred specialization in
    // the generated python (the instance stamps `__orig_class__`); builtin
    // collection literals are not reified — the wrap would be erased bloat
    let out = transpile_at_313(
        "\
class A[T]:
    def __init__(self, t: T):
        self.t = t

a = A(1)
xs = [1, 2]
d = {\"k\": 1}
",
    );
    assert!(
        out.contains("a = A[int](1)"),
        "constructor should reify:\n{out}"
    );
    assert!(out.contains("xs = [1, 2]"), "list stays bare:\n{out}");
    assert!(out.contains("d = {\"k\": 1}"), "dict stays bare:\n{out}");
    assert!(
        !out.contains("list[int]") && !out.contains("dict[str"),
        "no collection reification:\n{out}"
    );
}

#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test prints why it was skipped"
)]
fn type_reification_observable_at_runtime() {
    // `A[int](…)` routes through `GenericAlias.__call__`, which stamps
    // `__orig_class__` on the instance — the specialization becomes a runtime
    // value. wrapped collection literals construct identical values
    let Some(python) = ["python3.13"].into_iter().find(|p| {
        Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }) else {
        eprintln!("skipping: no python 3.13 interpreter available");
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
class A[T]:
    def __init__(self, t: T):
        self.t = t

a = A(1)
print(getattr(a, \"__orig_class__\", None), a.t)
xs = [1, 2]
print(xs)
d = {\"k\": 1}
print(d)
t = 1, \"x\"
print(t)
s = {3}
print(sorted(s))
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .env("PYTHON", python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "__main__.A[int] 1\n[1, 2]\n{'k': 1}\n(1, 'x')\n[3]"
    );
}

#[test]
fn parametric_is_folds_and_lowers() {
    // a concrete value folds statically; a dynamic value against a builtin
    // erases to `False`, but against a user generic probes `__orig_class__`
    let out = transpile_at_313(
        "\
class A[T]:
    def __init__(self, t: T): ...

xs = [1, 2]
a = xs is list[int]
b = xs is list[str]

def f(x) -> bool:
    return x is list[int]

def p(x) -> bool:
    return x is A[int]
",
    );
    assert!(
        out.contains("a = True"),
        "concrete match folds true:\n{out}"
    );
    assert!(
        out.contains("b = False"),
        "concrete mismatch folds false:\n{out}"
    );
    assert!(
        out.contains("return False"),
        "dynamic value against an erased builtin folds false:\n{out}"
    );
    assert!(
        out.contains("return _parametric_is(x, A[int], ("),
        "dynamic value against a user generic probes __orig_class__:\n{out}"
    );
}

#[test]
fn parametric_is_builtin_target_probes_at_runtime() {
    // a builtin-specialization target is probed, not rejected: the runtime
    // unwinds the value's mro. `A(True)` is not a `list`, so `is list[bool]`
    // is `False`; its `__orig_class__` makes `is A[bool]` `True`. no
    // erased-type-check error
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
class A[T]:
    def __init__(self, t: T): ...

def x(a: object):
    print(a is list[bool])
    print(a is A[bool])

x(A(True))
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(
        output.status.success(),
        "a builtin target now probes rather than erroring:\n{stderr}"
    );
    assert!(
        !stderr.contains("erased-type-check"),
        "no erased-type-check for a builtin target:\n{stderr}"
    );
    assert_eq!(output_text(&output.stdout).trim(), "False\nTrue");
}

#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test prints why it was skipped"
)]
fn parametric_is_observable_at_runtime() {
    // a user-generic probe reads `__orig_class__` (stamped by `A[int](…)`); a
    // reified type parameter carries the exact specialization even against a
    // builtin target; a user-generic union is discriminated per arm by the
    // probe (an invariant field keeps the union from collapsing)
    let Some(python) = ["python3.13"].into_iter().find(|p| {
        Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }) else {
        eprintln!("skipping: no python 3.13 interpreter available");
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
class A[T]:
    def __init__(self, t: T):
        self.v: list[T] = [t]

def probe(a: object) -> bool:
    return a is A[int]

print(probe(A(1)))
print(probe(A(\"x\")))
print(probe([1]))

def g[T](x: T) -> bool:
    return x is list[int]

print(g([1, 2]))
print(g(\"x\"))

def h(items: A[int] | A[str]) -> bool:
    return items is A[int]

print(h(A(1)))
print(h(A(\"x\")))
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .env("PYTHON", python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "True\nFalse\nFalse\nTrue\nFalse\nTrue\nFalse"
    );
}

#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test prints why it was skipped"
)]
fn parametric_is_respects_variance_at_runtime() {
    // `a is C[args]` means `type(a) <: C[args]`, so the runtime probe follows
    // the target's variance: a covariant `A[int]` is an `A[object]`, an
    // invariant one is not, and a contravariant `A[object]` is an `A[int]`
    let Some(python) = ["python3.13"].into_iter().find(|p| {
        Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }) else {
        eprintln!("skipping: no python 3.13 interpreter available");
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
class Co[out T]:
    def __init__(self): ...

class Inv[T]:
    def __init__(self):
        self.v: list[T] = []

class Con[in T]:
    def __init__(self): ...

def co(a: object):
    print(a is Co[object], a is Co[str])

def inv(a: object):
    print(a is Inv[object])

def con(a: object):
    print(a is Con[int])

co(Co[int]())
inv(Inv[int]())
con(Con[object]())
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .env("PYTHON", python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        // covariant Co[int] is Co[object] but not Co[str]; invariant Inv[int]
        // is not Inv[object]; contravariant Con[object] is Con[int]
        output_text(&output.stdout).trim(),
        "True False\nFalse\nTrue"
    );
}

#[test]
fn parametric_is_erased_union_answers_from_the_call_site() {
    // an empty `list[int]` records nothing in its mro, so no amount of looking
    // at the value can answer this — a probe used to say `False`, which was
    // sound (the positive branch is the only one that narrows) but useless.
    // the parameter's union is erased, so it carries a reified type parameter
    // and the answer comes from where the argument was written instead.
    //
    // asserted on the lowered output rather than by running it: reification
    // needs a 3.12+ *interpreter*, which the ambient `python3` may not be. the
    // runtime behaviour is covered by the mdtest divergence harness
    let out = transpile_at_313(
        "\
def x(a: list[int] | list[str]):
    print(a is list[int])

a: list[int] = []
x(a)
",
    );
    assert!(
        out.contains("print((__by_erased_0 == int))"),
        "the test reads the reified cell rather than probing the value:\n{out}"
    );
    assert!(
        out.contains("x[int](a)"),
        "the call site supplies the specialization the value cannot carry:\n{out}"
    );
}

/// the interpreter `by run` picks outside an environment — `$PYTHON`, and `python3` when nothing
/// pins one — when a program writing `override` can run on it: the transpiler takes it from
/// `typing` from 3.12, and from `typing_extensions` below, which a bare interpreter does not
/// have. none is a skip, said so
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn python_running_override() -> Option<String> {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let runs = Command::new(&python)
        .args([
            "-c",
            "import sys\nif sys.version_info < (3, 12): import typing_extensions",
        ])
        .output()
        .is_ok_and(|out| out.status.success());
    if !runs {
        eprintln!(
            "skipping: `{python}` is older than 3.12 and has no `typing_extensions`, which the \
             program's `override` comes from there"
        );
    }
    runs.then_some(python)
}

/// the headline case: a concrete subclass fixes its type arguments in
/// `__orig_bases__`, so the runtime probe confirms it — even across the
/// `list` -> `Sequence` boundary, which pure `__mro__` introspection can't see
/// but `issubclass` + the recorded arguments can
#[test]
fn parametric_is_concrete_subclass_confirms_across_origins() {
    let Some(python) = python_running_override() else {
        return;
    };
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
from collections.abc import Sequence

class A(Sequence[int]):
    override def __getitem__(self, i): ...
    override def __len__(self): ...

class B(list[int]): ...

def f(x: object):
    print(x is Sequence[int])

f(A())
f(B())
print(object() is Sequence[int])
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .env("PYTHON", &python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(output_text(&output.stdout).trim(), "True\nTrue\nFalse");
}

#[test]
fn raises_guard_rejects_an_undeclared_exception_at_runtime() {
    // the guard exists for what the checker cannot see: `boom` raises whatever
    // it is handed, so only the runtime knows the clause was broken
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
def boom(kind: dynamic):
    raise kind(\"boom\")

def bad() raises ValueError:
    boom(TypeError)

def good() raises ValueError:
    raise ValueError(\"expected\")

def main():
    try:
        good()
    except ValueError as e:
        print(\"good\", type(e).__name__)
    try:
        bad()
    except BaseException as e:
        print(\"bad\", type(e).__name__)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main", "--runtime-raises-checks"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "good ValueError\nbad AssertionError"
    );
}

#[test]
fn raises_guard_of_a_reified_generic_tests_the_type_argument() {
    // a reified type parameter carries the type the caller chose, so the guard
    // tests exactly that rather than the ceiling: `PermissionError` is an
    // `OSError`, which the bound allows and `T = FileNotFoundError` does not.
    // the specialization is applied after the guard decorator, so this also says
    // the guard kept `rethrow[...]` answering
    let Some(python) = python_at_least_312() else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "def boom(kind: dynamic):
    raise kind(\"boom\")

def rethrow[reified T: OSError](kind: dynamic) raises T:
    boom(kind)

def main():
    try:
        rethrow[FileNotFoundError](FileNotFoundError)
    except BaseException as e:
        print(\"declared\", type(e).__name__)
    try:
        rethrow[FileNotFoundError](PermissionError)
    except BaseException as e:
        print(\"undeclared\", type(e).__name__)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main", "--runtime-raises-checks"])
        .env("PYTHON", &python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "declared FileNotFoundError\nundeclared AssertionError"
    );
}

#[test]
fn raises_guard_of_a_reified_class_reads_the_receiver() {
    // a class's type argument belongs to the instance, so a method's guard asks
    // the receiver it was called on for it
    let Some(python) = python_at_least_312() else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "def boom(kind: dynamic):
    raise kind(\"boom\")

class Rethrower[reified T: OSError]:
    def rethrow(self, kind: dynamic) raises T:
        boom(kind)

def main():
    r = Rethrower[FileNotFoundError]()
    try:
        r.rethrow(FileNotFoundError)
    except BaseException as e:
        print(\"declared\", type(e).__name__)
    try:
        r.rethrow(PermissionError)
    except BaseException as e:
        print(\"undeclared\", type(e).__name__)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main", "--runtime-raises-checks"])
        .env("PYTHON", &python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "declared FileNotFoundError\nundeclared AssertionError"
    );
}

#[test]
fn raises_guard_of_an_unreified_parameter_tests_its_ceiling() {
    // nothing carries `T` at runtime here, and asking for it would mean reifying
    // the parameter — an option that adds a check must not change the shape of
    // the program. so the guard tests what the declaration states without it:
    // an `OSError` passes, anything else does not. built for 3.9, the generic
    // `def` goes through the pep 695 polyfill, whose `TypeVar` definitions have
    // to land above the guard
    let Some(python) = python_at_least(9, "the program is built for") else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "def boom(kind: dynamic):
    raise kind(\"boom\")

def rethrow[T: OSError](kind: dynamic) raises T:
    boom(kind)

def main():
    try:
        rethrow(PermissionError)
    except BaseException as e:
        print(\"inside the bound\", type(e).__name__)
    try:
        rethrow(ValueError)
    except BaseException as e:
        print(\"outside the bound\", type(e).__name__)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args([
            "run",
            "main",
            "--runtime-raises-checks",
            "--min-version",
            "3.9",
        ])
        .env("PYTHON", &python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "inside the bound PermissionError\noutside the bound AssertionError"
    );
}

#[test]
fn raises_guard_of_a_reified_generic_method_reads_the_bound_instance() {
    // a method that is itself reified is wrapped in `generic`, which binds the
    // receiver and passes the rest on: the class's argument comes from the
    // instance the method was looked up on, not from whatever is passed first
    let Some(python) = python_at_least_312() else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
def boom(kind: dynamic):
    raise kind(\"boom\")

class R[reified T: OSError]:
    def m[reified U](self, other: dynamic, marker: U, kind: dynamic) raises T:
        boom(kind)

def main():
    r = R[FileNotFoundError]()
    try:
        r.m(R[PermissionError](), 1, PermissionError)
    except BaseException as e:
        print(\"undeclared\", type(e).__name__)
    try:
        r.m(R[PermissionError](), 1, FileNotFoundError)
    except BaseException as e:
        print(\"declared\", type(e).__name__)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main", "--runtime-raises-checks"])
        .env("PYTHON", &python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "undeclared AssertionError\ndeclared FileNotFoundError"
    );
}

#[test]
fn raises_guard_of_a_nested_function_tests_a_class_parameter_at_its_ceiling() {
    // `inner` is not a method, so its first argument is not a receiver and the
    // class's argument cannot be read off it: the guard tests the bound instead
    let Some(python) = python_at_least_312() else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
def boom(kind: dynamic):
    raise kind(\"boom\")

class R[reified T: OSError]:
    def m(self):
        def inner(source: dynamic, kind: dynamic) raises T:
            boom(kind)
        for kind in [FileNotFoundError, PermissionError, ValueError]:
            try:
                inner(R[PermissionError](), kind)
            except BaseException as e:
                print(kind.__name__, type(e).__name__)

def main():
    R[FileNotFoundError]().m()
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main", "--runtime-raises-checks"])
        .env("PYTHON", &python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "FileNotFoundError FileNotFoundError\nPermissionError PermissionError\nValueError AssertionError"
    );
}

#[test]
fn raises_guard_of_a_nested_function_reads_an_enclosing_reified_argument() {
    // the guard on `inner` is evaluated inside a call of `outer`, where `T` is
    // already the argument `outer` was specialized with
    let Some(python) = python_at_least_312() else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
def boom(kind: dynamic):
    raise kind(\"boom\")

def outer[reified T: OSError](kind: dynamic):
    def inner() raises T:
        boom(kind)
    try:
        inner()
    except BaseException as e:
        print(kind.__name__, type(e).__name__)

def main():
    outer[FileNotFoundError](FileNotFoundError)
    outer[FileNotFoundError](PermissionError)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main", "--runtime-raises-checks"])
        .env("PYTHON", &python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "FileNotFoundError FileNotFoundError\nPermissionError AssertionError"
    );
}

#[test]
fn raises_guard_tests_a_subscripted_type_argument_by_its_origin() {
    // `isinstance` refuses `MyErr[int]`, and a guard that raised `TypeError`
    // there would replace the exception the function legitimately raised. the
    // shallow test is the origin, as `list[str]` is tested as `list`
    let Some(python) = python_at_least_312() else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
def boom(kind: dynamic):
    raise kind(\"boom\")

class MyErr[X](OSError): ...

def rethrow[reified T: OSError](kind: dynamic) raises T:
    boom(kind)

def main():
    try:
        rethrow[MyErr[int]](MyErr)
    except BaseException as e:
        print(\"declared\", type(e).__name__)
    try:
        rethrow[MyErr[int]](PermissionError)
    except BaseException as e:
        print(\"undeclared\", type(e).__name__)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main", "--runtime-raises-checks"])
        .env("PYTHON", &python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "declared MyErr\nundeclared AssertionError"
    );
}

#[test]
fn raises_guard_keeps_a_reified_generic_documented() {
    // the guard wraps a reified generic in an object of its own, which must not
    // answer for the function's docstring with its own
    let Some(python) = python_at_least_312() else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
def rethrow[reified T: OSError](error: T) raises T:
    \"\"\"rethrows what it is given\"\"\"
    raise error

def main():
    print(rethrow.__doc__)
    print(rethrow[OSError].__doc__)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main", "--runtime-raises-checks"])
        .env("PYTHON", &python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "rethrows what it is given\nrethrows what it is given"
    );
}

#[test]
fn raises_guard_covers_an_async_generator() {
    // an async generator answers `False` to both `iscoroutinefunction` and
    // `isgeneratorfunction`, so a wrapper that forgets it returns the generator
    // object without ever entering the body and catches nothing
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "\
async def boom(kind: dynamic):
    raise kind(\"x\")

async def gen() raises ValueError:
    yield 1
    await boom(TypeError)

async def drive():
    try:
        async for v in gen():
            print(\"got\", v)
    except BaseException as e:
        print(\"caught\", type(e).__name__)

def main():
    import asyncio
    asyncio.run(drive())
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main", "--runtime-raises-checks"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        output_text(&output.stdout).trim(),
        "got 1\ncaught AssertionError"
    );
}

/// The `override-raise` strictness option is on under the default preset, and off under
/// `ty-compatible`.
///
/// mdtest force-enables every rule, including default-ignored ones, so the default posture can
/// only be pinned from outside it.
#[test]
fn override_raise_follows_the_preset() {
    let dir = tempdir().expect("tempdir");
    let source = "\
def a() -> A:
    return B()

class A:
    def foo(self):
        pass

class B(A):
    override def foo(self):
        raise TypeError

def main():
    a().foo()
";
    fs::write(dir.path().join("main.by"), source).unwrap();

    let check = || {
        by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .arg("check")
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by")
    };

    let output = check();
    let rendered = output_text(&output.stdout);
    assert!(
        rendered.contains("override-raise")
            && rendered.contains("which the method it overrides cannot"),
        "expected the override to be reported by default:\n{rendered}"
    );

    fs::write(
        dir.path().join("pyproject.toml"),
        "[tool.ty]\ntype-checking-preset = \"ty-compatible\"\n",
    )
    .unwrap();

    let output = check();
    assert!(
        output.status.success(),
        "expected no diagnostic under `ty-compatible`:\n{}",
        output_text(&output.stdout)
    );
}

#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test prints why it was skipped"
)]
fn a_lazy_from_import_resolves_a_submodule_and_refuses_a_missing_name_as_python_does() {
    // a deferred `from` import reads an attribute off the module on first use, and
    // reading an attribute is not how a submodule gets bound: `urllib/__init__.py`
    // never imports `parse`, and cpython binds it only because `__import__` is
    // handed a fromlist. so a transpiled
    // `from urllib import parse` used to raise `AttributeError` where the same source
    // run by cpython is fine — a wrong answer in shipped output rather than a decline
    //
    // the refusal for a name that really is missing is asserted against the
    // interpreter's own, on the same interpreter, rather than against a string
    // written here: a program that catches this reports it, so the report must not
    // say where the import was written
    let Some(python) = ["python3.13", "python3"].into_iter().find(|p| {
        Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }) else {
        eprintln!("skipping: no python interpreter available");
        return;
    };

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "from urllib import parse\nfrom urllib import nosuch\n\n\n\
         def main():\n\
         \x20   print(parse.quote(\"a b\"))\n\
         \x20   try:\n\
         \x20       print(nosuch)\n\
         \x20   except ImportError as e:\n\
         \x20       print(type(e).__name__, str(e), e.name, e.path, sep=\"|\")\n",
    )
    .unwrap();

    let transpiled = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["transpile", "main.by"])
        .env("PYTHON", python)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(
        transpiled.status.success(),
        "{}",
        output_text(&transpiled.stderr)
    );
    let program = output_text(&transpiled.stdout);
    // the laziness is the thing under test, so its absence must not pass silently
    assert!(
        program.contains("_lazy_from(_by_lazy, \"urllib\", {\"parse\": \"parse\"})"),
        "{program}"
    );
    fs::write(dir.path().join("prog.py"), &program).unwrap();

    let run = |body: &str| {
        let out = Command::new(python)
            .args(["-c", body])
            .current_dir(dir.path())
            .output()
            .expect("the interpreter runs");
        assert!(out.status.success(), "{}", output_text(&out.stderr));
        output_text(&out.stdout).trim().to_string()
    };
    let mut lines = run("import prog; prog.main()")
        .lines()
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert_eq!(
        lines.first().map(String::as_str),
        Some("a%20b"),
        "{lines:?}"
    );
    let ours = lines.pop().expect("the refusal is printed");

    // the same import, written the way python writes it, refused by python itself
    let theirs = run(
        "try:\n    from urllib import nosuch\nexcept ImportError as e:\n\
         \x20   print(type(e).__name__, str(e), e.name, e.path, sep='|')\n",
    );
    assert_eq!(ours, theirs);
}

// ── building a project, not just its `.by` files ─────────────────────────────

/// a project is its hand-written python too. an output tree holding only the
/// transpiled half is not a project: the first `import` of a `.py` sibling
/// fails, and there is nothing the author can do about it from the `.by` side
#[test]
fn build_carries_a_python_module_into_the_output() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "from helper import shout\n").unwrap();
    fs::write(
        dir.path().join("helper.py"),
        "def shout(text: str) -> str:\n    return text.upper()\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    assert_eq!(
        fs::read_to_string(dir.path().join("build/helper.py")).unwrap(),
        "def shout(text: str) -> str:\n    return text.upper()\n",
        "a hand-written python module belongs in the output verbatim"
    );
}

/// and its data. a program that opens a file beside itself is the ordinary case,
/// not an exotic one
#[test]
fn build_carries_data_files_into_the_output() {
    let dir = tempdir().expect("tempdir");
    let package = dir.path().join("app");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();
    fs::write(package.join("settings.json"), "{\"key\": 1}\n").unwrap();
    fs::write(package.join("py.typed"), "").unwrap();
    fs::write(package.join("template.html"), "<p>hi</p>\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    let out = dir.path().join("build").join("app");
    assert_eq!(
        fs::read_to_string(out.join("settings.json")).unwrap(),
        "{\"key\": 1}\n"
    );
    assert!(out.join("py.typed").exists());
    assert!(out.join("template.html").exists());
}

/// a stub is not a module: emitting `a.byi` as `a.py` would put a body-less
/// definition where python imports the implementation, and shadow the real
/// module at runtime
#[test]
fn build_writes_a_stub_as_a_stub() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "x = 1\n").unwrap();
    fs::write(dir.path().join("shapes.byi"), "def area() -> int: ...\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    assert!(
        dir.path().join("build/shapes.pyi").exists(),
        "a `.byi` builds to a `.pyi`:\n{stderr}"
    );
    assert!(
        !dir.path().join("build/shapes.py").exists(),
        "a stub emitted as a module shadows the implementation"
    );
}

/// a stub is read by a checker and never run, so a built one holds what its
/// source declares and none of what a module gets for running: its imports stay
/// imports, and `main` gets no entry point. a build hands every source the same
/// config, so it is the file that says it is a stub
#[test]
fn build_writes_a_stub_as_declarations() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "x = 1\n").unwrap();
    let stub =
        "import json\nfrom dataclasses import dataclass\n\ndef main(name: str) -> None: ...\n";
    fs::write(dir.path().join("shapes.byi"), stub).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    assert_eq!(
        fs::read_to_string(dir.path().join("build/shapes.pyi")).unwrap(),
        stub
    );
}

/// `a.by` and a hand-written `a.py` are both the module `a`. picking one and
/// carrying on means the build disagrees with what python will import, so this
/// is reported rather than resolved
#[test]
fn build_refuses_two_sources_that_are_one_module() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("thing.by"), "x = 1\n").unwrap();
    fs::write(dir.path().join("thing.py"), "x = 2\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(
        !output.status.success(),
        "a collision must fail the build:\n{stderr}"
    );
    assert!(
        stderr.contains("same module"),
        "the collision must say what is wrong:\n{stderr}"
    );
}

/// an output tree that only ever grows keeps a module that was deleted months
/// ago importable — locally, where nobody notices, and then in the wheel built
/// from the same tree, where somebody does
#[test]
fn build_deletes_output_the_project_no_longer_has() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("kept.by"), "x = 1\n").unwrap();
    fs::write(dir.path().join("removed.by"), "y = 2\n").unwrap();

    let build = || {
        let output = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .arg("build")
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by");
        assert!(
            output.status.success(),
            "by build failed:\n{}",
            output_text(&output.stderr)
        );
    };

    build();
    assert!(dir.path().join("build/removed.py").exists());

    fs::remove_file(dir.path().join("removed.by")).unwrap();
    build();

    assert!(dir.path().join("build/kept.py").exists());
    assert!(
        !dir.path().join("build/removed.py").exists(),
        "output for a source that is gone must not survive the next build"
    );
}

/// only what the build itself wrote is ever deleted — anything else in the
/// output directory was put there by somebody
#[test]
fn build_leaves_output_it_never_wrote_alone() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "x = 1\n").unwrap();
    fs::create_dir_all(dir.path().join("build")).unwrap();
    fs::write(dir.path().join("build/theirs.txt"), "hands off\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by build failed:\n{}",
        output_text(&output.stderr)
    );
    assert!(dir.path().join("build/theirs.txt").exists());
}

#[test]
fn build_writes_where_out_says() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "x = 1\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--out", "elsewhere"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    assert!(dir.path().join("elsewhere/main.py").exists());
    assert!(!dir.path().join("build").exists());
}

/// the output directory is not an input to itself, wherever it is put
#[test]
fn build_does_not_read_its_own_output() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "x = 1\n").unwrap();

    for _ in 0..2 {
        let output = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(["build", "--out", "elsewhere"])
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by");
        assert!(
            output.status.success(),
            "by build failed:\n{}",
            output_text(&output.stderr)
        );
    }

    assert!(
        !dir.path().join("elsewhere/elsewhere").exists(),
        "a second build must not copy the first build's output into itself"
    );
}

/// a source distribution has to carry exactly what the build read, and a wheel
/// exactly the packages it produced. both are the build's answers
#[test]
fn build_reports_what_it_read_and_what_it_produced() {
    let dir = tempdir().expect("tempdir");
    let package = dir.path().join("src").join("app");
    fs::create_dir_all(&package).unwrap();
    fs::write(dir.path().join("README.md"), "# app\n").unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();
    fs::write(package.join("helper.py"), "x = 1\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--print-manifest"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    let listed: Vec<&str> = stdout.lines().collect();
    assert!(
        output.status.success(),
        "by build failed:\n{}",
        output_text(&output.stderr)
    );
    for expected in ["README.md", "src/app/__init__.by", "src/app/helper.py"] {
        let expected = format!(
            "input {}",
            expected.replace('/', std::path::MAIN_SEPARATOR_STR)
        );
        assert!(
            listed.contains(&expected.as_str()),
            "`{expected}` is part of this project:\n{stdout}"
        );
    }
    assert!(
        listed.contains(&"package app"),
        "the package the wheel ships:\n{stdout}"
    );
    assert_eq!(
        listed
            .iter()
            .filter(|line| line.ends_with("__init__.by"))
            .count(),
        1,
        "a source that produced two outputs is still one input:\n{stdout}"
    );
}

/// below a package root, `src` by default, a directory holding a basedpython module is a
/// package without an `__init__.by`: the build writes it the `__init__.py` python needs, and a
/// wheel ships it. a directory declared a namespace package gets none, and so does a directory
/// outside the package roots
#[test]
fn build_writes_the_initializer_of_a_package_without_one() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
         [tool.basedpython.environment]\nnamespace-packages = [\"src/plugins\"]\n",
    )
    .unwrap();
    let src = dir.path().join("src");
    for (path, text) in [
        (
            "app/main.by",
            "from app.util.text import shout\nprint(shout('hi'))\n",
        ),
        (
            "app/util/text.by",
            "def shout(s: str) -> str:\n    return s.upper()\n",
        ),
        ("plugins/extra/tool.by", "x = 1\n"),
    ] {
        let path = src.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let tests = dir.path().join("tests");
    fs::create_dir_all(&tests).unwrap();
    fs::write(tests.join("test_it.by"), "def test_x(): pass\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--print-manifest"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    let listed: Vec<&str> = stdout.lines().collect();
    assert!(
        output.status.success(),
        "by build failed:\n{}",
        output_text(&output.stderr)
    );
    let build = dir.path().join("build").join("src");
    for package in ["app", "app/util", "plugins/extra"] {
        assert_eq!(
            fs::read_to_string(build.join(package).join("__init__.py")).ok(),
            Some(String::new()),
            "`{package}` is a package"
        );
    }
    assert!(
        !build.join("plugins/__init__.py").exists(),
        "`plugins` is declared a namespace package"
    );
    assert!(
        !dir.path().join("build/tests/__init__.py").exists(),
        "`tests` beside `src` is no package root"
    );
    assert!(listed.contains(&"package app"), "{stdout}");
    assert!(
        !listed.contains(&"package tests"),
        "`tests` is not part of the distribution:\n{stdout}"
    );
    // an initializer is produced from no file, so the source distribution carries nothing for it
    assert!(
        !listed
            .iter()
            .any(|line| line.starts_with("input") && !line.contains('.')),
        "only files are inputs:\n{stdout}"
    );
}

/// two module roots holding a directory of the same name are each laid out where they are, the
/// directory package of `src` with the initializer the build writes it and the package of `lib`
/// with its own, and python, searching `src` first as the checker does, takes the one `by check`
/// reads
#[test]
fn build_lays_out_a_directory_package_apart_from_another_root_s_package_of_its_name() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
         [tool.basedpython.environment]\nroot = [\"src\", \"lib\"]\n",
    )
    .unwrap();
    for (path, text) in [
        ("src/app/Consts.by", "x = 1\n"),
        ("lib/app/__init__.py", "V = 'lib init'\n"),
    ] {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build builds:\n{stderr}");
    let build = dir.path().join("build");
    assert_eq!(
        fs::read_to_string(build.join("src/app/__init__.py")).ok(),
        Some(String::new()),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(build.join("lib/app/__init__.py")).ok(),
        Some("V = 'lib init'\n".to_owned()),
        "{stderr}"
    );
}

/// `tests` beside `src` is a package python can import and a package nobody
/// installs. a wheel that shipped it would put a top-level `tests` module into
/// every environment the project is installed into
#[test]
fn build_does_not_ship_what_lives_outside_the_source_root() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let package = dir.path().join("src").join("app");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();
    let tests = dir.path().join("tests");
    fs::create_dir_all(&tests).unwrap();
    fs::write(tests.join("__init__.py"), "").unwrap();
    fs::write(tests.join("test_it.py"), "def test_x(): pass\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--print-manifest"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    let listed: Vec<&str> = stdout.lines().collect();
    assert!(
        output.status.success(),
        "by build failed:\n{}",
        output_text(&output.stderr)
    );
    assert!(listed.contains(&"package app"), "{stdout}");
    assert!(
        !listed.contains(&"package tests"),
        "`tests` is not part of the distribution:\n{stdout}"
    );
    // it is still built, because it is still the project — running the tests out
    // of the output tree is the point of building them
    assert!(dir.path().join("build/tests/test_it.py").exists());
    assert!(
        !dir.path().join("build/tests/by.typed").exists(),
        "a marker only speaks for what the project ships"
    );
}

/// the marker is what tells a downstream basedpython project to read the `.by`
/// beside a module rather than the python it was transpiled into
#[test]
fn build_marks_a_package_as_carrying_its_sources() {
    let dir = tempdir().expect("tempdir");
    let package = dir.path().join("app");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();
    fs::write(package.join("deep.by"), "x = 1\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    let out = dir.path().join("build").join("app");
    assert!(
        out.join("by.typed").exists(),
        "expected a marker:\n{stderr}"
    );
    assert!(
        out.join("deep.by").exists(),
        "the marker is a claim about sources, which have to be there:\n{stderr}"
    );
    assert!(out.join("deep.py").exists());
}

#[test]
fn build_ships_python_only_when_the_project_says_so() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n\
         \n[tool.basedpython.build]\nsources = false\n",
    )
    .unwrap();
    let package = dir.path().join("app");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    let out = dir.path().join("build").join("app");
    assert!(out.join("__init__.py").exists());
    assert!(
        !out.join("__init__.by").exists(),
        "`sources = false` ships python only"
    );
    // the marker still goes out. its precedence claim is vacuous without sources
    // — there is no `.by` to prefer — but its contents are what declare which
    // dependencies this project hands out on purpose, and a python-only build has
    // those too
    assert!(
        out.join("by.typed").exists(),
        "the marker carries the export declaration, sources or no sources"
    );
}

#[test]
fn build_honours_the_configured_exclusions() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n\
         \n[tool.basedpython.build]\nexclude = [\"secrets.json\"]\n",
    )
    .unwrap();
    fs::write(dir.path().join("main.by"), "x = 1\n").unwrap();
    fs::write(dir.path().join("secrets.json"), "{}\n").unwrap();
    fs::write(dir.path().join("public.json"), "{}\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    assert!(dir.path().join("build/public.json").exists());
    assert!(
        !dir.path().join("build/secrets.json").exists(),
        "an excluded file must not reach the output"
    );
}

/// a directory ty's defaults drop can be taken back with a negated exclude, and
/// the build has to honour that for every file in it — not just the `.by` ones.
/// re-dropping the rest would leave the transpiled half of a directory the
/// project deliberately re-included
#[test]
fn build_carries_a_directory_a_negated_exclude_takes_back() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n\
         \n[tool.basedpython.src]\nexclude = [\"!dist\"]\n",
    )
    .unwrap();
    let generated = dir.path().join("dist");
    fs::create_dir_all(&generated).unwrap();
    fs::write(generated.join("kept.by"), "x = 1\n").unwrap();
    fs::write(generated.join("kept.json"), "{}\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    assert!(
        dir.path().join("build/dist/kept.py").exists(),
        "the re-included `.by` builds:\n{stderr}"
    );
    assert!(
        dir.path().join("build/dist/kept.json").exists(),
        "and so does everything beside it:\n{stderr}"
    );
}

/// the rule follows the module tree rather than the name `src`. a `src` that is
/// itself a package is not a source root, so the module really is `src.mymod` —
/// and a wheel that dropped the `src` component would ship a package under a name
/// nothing imports
#[test]
fn build_ships_a_source_directory_that_is_itself_a_package() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"mymod\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let package = dir.path().join("src").join("mymod");
    fs::create_dir_all(&package).unwrap();
    fs::write(dir.path().join("src").join("__init__.py"), "").unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--print-manifest"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    assert!(
        output.status.success(),
        "by build failed:\n{}",
        output_text(&output.stderr)
    );
    assert!(
        stdout.lines().any(|line| line == "package src"),
        "`src.mymod` is the module, so `src` is the package:\n{stdout}"
    );
    assert!(dir.path().join("build/src/mymod/__init__.py").exists());
}

/// lowering for an older python can put a name in the output that only
/// `typing_extensions` has there. nothing in the source says so — the project
/// never asked for it — so nothing but the build can, and a wheel that shipped
/// without it would install cleanly and fail on the first import
#[test]
fn build_reports_what_lowering_needs_at_run_time() {
    let dir = tempdir().expect("tempdir");
    let package = dir.path().join("src").join("app");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"app\"\nversion = \"0.1.0\"\nrequires-python = \">=3.9\"\n",
    )
    .unwrap();
    // `Self` reached `typing` in 3.11, so a 3.9 target has to borrow it
    fs::write(
        package.join("__init__.by"),
        "from typing import Self\n\nclass N:\n    def me(self) -> Self:\n        return self\n",
    )
    .unwrap();

    let manifest = |extra: &[&str]| -> String {
        let output = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(["build", "--print-manifest"])
            .args(extra)
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by");
        assert!(
            output.status.success(),
            "by build failed:\n{}",
            output_text(&output.stderr)
        );
        output_text(&output.stdout)
    };

    let lowered = manifest(&[]);
    assert!(
        lowered
            .lines()
            .any(|line| line.starts_with("requires typing_extensions")),
        "a 3.9 target borrows the name, so the wheel depends on it:\n{lowered}"
    );

    // and on a python that has it, the dependency would be dead weight
    let native = manifest(&["--min-version", "3.13"]);
    assert!(
        !native.contains("requires "),
        "a 3.13 target needs no backport:\n{native}"
    );
}

/// the packaging is `uv`'s, so without it there is nothing to drive — and the
/// command has to say that rather than fail somewhere further in
#[test]
fn building_wheels_without_a_frontend_says_what_is_missing() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\nrequires-python = \">=3.12\"\n",
    )
    .unwrap();
    let package = dir.path().join("src").join("demo");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--wheels"])
        .current_dir(dir.path())
        // an empty `PATH` is the only way to be sure this machine's `uv` is not
        // found, whatever the developer happens to have installed
        .env("PATH", "")
        .env_remove("VIRTUAL_ENV")
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(!output.status.success(), "expected a failure:\n{stderr}");
    assert!(
        stderr.contains("could not find `uv`"),
        "the message has to name what is missing:\n{stderr}"
    );
    assert!(
        stderr.contains("uv build"),
        "and what to do without it:\n{stderr}"
    );
}

/// one source touched by all three lowering options, so a test can tell which
/// of them crossed the wire and which quietly did not
///
/// each moves in a different direction, so a payload of non-defaults cannot
/// pass by accident: the soundness check disappears, the raises guard appears,
/// and the loop's per-iteration wrapper disappears
const LOWERED_THREE_WAYS: &str = "\
items: list[int] = []
fns: list[object] = []


def t[T]() -> T:
    raise NotImplementedError


def uses():
    a: str = t()


def f() raises ValueError:
    raise ValueError


for i in items:
    fns.append(lambda: i)
";

/// build `source` in a fresh project and return the emitted python
fn build_emitting(source: &str, settled: Option<&str>) -> String {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), source).unwrap();

    let mut command = by_command();
    command.env(EnvVars::BY_NO_PROJECT_SERVER, "1");
    command
        .args(["build", "--out", "build"])
        .current_dir(dir.path());
    match settled {
        Some(settled) => command.env("BY_BUILD_LOWERING", settled),
        // whatever the developer's own environment holds must not decide what
        // this observes
        None => command.env_remove("BY_BUILD_LOWERING"),
    };
    let output = command.output().expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    fs::read_to_string(dir.path().join("build").join("main.py")).expect("emitted python")
}

/// the builds inside a `--wheels` release are the ones that transpile, so every
/// lowering option has to reach them. one that stopped at the outer command
/// would be accepted and then change nothing about the wheels
#[test]
fn a_build_inside_a_release_lowers_the_way_the_release_settled() {
    // on its own the build lowers with the defaults, which is what makes each
    // difference below mean something
    let alone = build_emitting(LOWERED_THREE_WAYS, None);
    assert!(
        alone.contains("_soundness_check(t(), str)"),
        "checks are on by default:\n{alone}"
    );
    assert!(
        !alone.contains("_by_raises"),
        "the raises guard is off by default:\n{alone}"
    );
    assert!(
        alone.contains("fns.append((lambda i: lambda: i)(i))"),
        "a loop binds per iteration by default:\n{alone}"
    );

    let inside_a_release = build_emitting(
        LOWERED_THREE_WAYS,
        Some(r#"{"soundness":"none","runtime_raises_checks":true,"no_unique_loop_bindings":true}"#),
    );
    assert!(
        !inside_a_release.contains("_soundness_check"),
        "the release settled `--soundness none`:\n{inside_a_release}"
    );
    assert!(
        inside_a_release.contains("_by_raises"),
        "the release settled `--runtime-raises-checks`:\n{inside_a_release}"
    );
    assert!(
        inside_a_release.contains("fns.append(lambda: i)"),
        "the release settled `--no-unique-loop-bindings`:\n{inside_a_release}"
    );
}

/// the two `by` executables in a release need not be the same build, because a
/// project asks for `basedpython` by a lower bound and the backend prefers the
/// one the frontend resolved. so a build has to read a message written by a
/// `by` that had never heard of one of these options, and take the rest of it
#[test]
fn a_build_reads_settled_lowering_written_by_an_older_by() {
    let emitted = build_emitting(LOWERED_THREE_WAYS, Some(r#"{"soundness":"none"}"#));
    assert!(
        !emitted.contains("_soundness_check"),
        "the option that was written still applies:\n{emitted}"
    );
    assert!(
        !emitted.contains("_by_raises"),
        "and one that was not written takes its own default:\n{emitted}"
    );
}

/// the variable is the outer command's, so anything else in it is not this
/// build's to refuse: it lowers the way it would have anyway rather than
/// stopping for a reason nobody could act on
#[test]
fn a_build_ignores_settled_lowering_it_cannot_read() {
    let emitted = build_emitting(LOWERED_THREE_WAYS, Some("not the outer command's"));
    assert!(
        emitted.contains("_soundness_check(t(), str)"),
        "an unreadable value leaves the lowering alone:\n{emitted}"
    );
}

/// only `by build` is ever run inside a release, and these options change what
/// the emitted python does — so a variable left in the environment must not
/// silently re-lower a `by transpile` that was given options of its own
#[test]
fn only_a_build_takes_its_lowering_from_the_environment() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), LOWERED_THREE_WAYS).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["transpile", "main.by"])
        .current_dir(dir.path())
        .env(
            "BY_BUILD_LOWERING",
            r#"{"soundness":"none","runtime_raises_checks":false,"no_unique_loop_bindings":false}"#,
        )
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by transpile failed:\n{stderr}");
    let emitted = output_text(&output.stdout);
    assert!(
        emitted.contains("_soundness_check(t(), str)"),
        "a stray variable must not re-lower an unrelated transpile:\n{emitted}"
    );
}

/// the release settles the options once, so a spec it cannot parse is one error
/// from the command the user ran — not the same error from each of the builds
/// inside it, and not a release that got as far as driving the frontend
#[test]
fn building_wheels_refuses_a_soundness_spec_it_cannot_parse() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "x = 1\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--wheels", "--soundness", "nonsense"])
        .current_dir(dir.path())
        // refused before the frontend is even looked for, so this holds on a
        // machine with no `uv` as well as on one with it
        .env("PATH", "")
        .env_remove("VIRTUAL_ENV")
        .output()
        .expect("failed to spawn by");

    assert!(!output.status.success(), "expected a failure");
    let stderr = output_text(&output.stderr);
    assert!(
        stderr.contains("unknown soundness position"),
        "the message has to name what was wrong with the spec:\n{stderr}"
    );
}

/// what the outer command actually writes, which nothing else here observes:
/// every test above sets the variables by hand, so a release that wrote them to
/// the wrong names — or swapped them — would pass all of them
///
/// this drives the real `cmd_build_wheels` with a stub standing in for `uv`, so
/// it needs no frontend and no network. the release fails afterwards, because
/// the stub builds nothing, but by then it has recorded what it was handed
#[cfg(unix)]
#[test]
fn a_release_hands_each_build_the_stamps_and_the_lowering() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\nrequires-python = \">=3.13\"\n",
    )
    .unwrap();
    fs::write(dir.path().join("main.by"), "x = 1\n").unwrap();

    let bin = dir.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let report = dir.path().join("handed.txt");
    let uv = bin.join("uv");
    fs::write(
        &uv,
        "#!/bin/sh\n\
         printf 'STAMPS=%s\\nLOWERING=%s\\n' \"$BY_BUILD_STAMPS\" \"$BY_BUILD_LOWERING\" \
         >> \"$BY_TEST_REPORT\"\n",
    )
    .unwrap();
    fs::set_permissions(&uv, fs::Permissions::from_mode(0o755)).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--wheels", "--soundness", "none"])
        .current_dir(dir.path())
        // the stub is the only `uv` reachable, so this cannot accidentally
        // drive the developer's real one
        .env("PATH", &bin)
        .env_remove("VIRTUAL_ENV")
        .env("BY_TEST_REPORT", &report)
        .output()
        .expect("failed to spawn by");

    let handed = fs::read_to_string(&report).unwrap_or_else(|_| {
        panic!(
            "the release never ran the frontend:\n{}",
            output_text(&output.stderr)
        )
    });

    assert!(
        handed.contains(r#"LOWERING={"soundness":"none""#),
        "the release has to hand down what it was asked to lower to:\n{handed}"
    );
    // and the stamps still travel beside them, under their own name
    assert!(
        handed.contains(r#"STAMPS={"#) && handed.contains("BUILT_AT"),
        "the stamps must not have been displaced:\n{handed}"
    );
}

/// the versions a release builds for are the user's configuration's to choose too: the ones it
/// lists, else every one from the version it targets up
#[cfg(unix)]
#[test]
fn a_release_builds_for_the_versions_the_user_configuration_asks_for() {
    use std::os::unix::fs::PermissionsExt;

    for (configuration, expected) in [
        (
            "[environment]\npython-version = \"3.12\"\n",
            "building for 3.12, 3.13, ",
        ),
        (
            "[build]\nwheel-versions = [\"3.13\"]\n",
            "building for 3.13\n",
        ),
    ] {
        let (dir, project, _) = with_user_configuration(
            "by_cli_release_reads_user_configuration",
            &[
                (
                    "pyproject.toml",
                    "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n",
                ),
                ("main.by", "x = 1\n"),
            ],
            configuration,
        );
        // a `uv` that builds nothing, so the release fails once it has said what it builds for
        let bin = dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("uv"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(bin.join("uv"), fs::Permissions::from_mode(0o755)).unwrap();

        let output = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env(user_config_directory_env_var(), dir.join("config"))
            .args(["build", "--wheels"])
            .current_dir(&project)
            .env("PATH", &bin)
            .env_remove("VIRTUAL_ENV")
            .output()
            .expect("failed to spawn by");
        let reported = output_text(&output.stderr);
        assert!(
            reported.contains(expected),
            "the release builds for what `{configuration}` asks for\n{reported}"
        );
    }
}

/// `--wheels` produces a release, `--min-version` produces one tree lowered to
/// one python. asking for both is asking for two different things at once
#[test]
fn building_wheels_refuses_a_single_target_version() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "x = 1\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--wheels", "--min-version", "3.12"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(!output.status.success());
    let stderr = output_text(&output.stderr);
    assert!(
        stderr.contains("cannot be used with"),
        "clap has to reject the combination:\n{stderr}"
    );
}

// ── running a project, not just its `.by` files ──────────────────────────────

/// the same hole at run time, where it is fatal rather than untidy: `by run`
/// executes out of a directory it stages, so a `.py` module missing from it
/// cannot be imported at all
#[test]
fn run_imports_a_python_module_beside_the_transpiled_ones() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "from helper import shout\n\nprint(shout(\"mixed\"))\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("helper.py"),
        "def shout(text: str) -> str:\n    return text.upper()\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "MIXED");
}

#[test]
fn run_reads_a_data_file_beside_the_program() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        "from pathlib import Path\n\n\
         print(Path(__file__).parent.joinpath(\"greeting.txt\").read_text().strip())\n",
    )
    .unwrap();
    fs::write(dir.path().join("greeting.txt"), "read from disk\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "read from disk");
}

/// running a project on an interpreter older than it targets used to fail as a
/// `SyntaxError` inside generated code, in a temporary directory that was
/// already deleted. it is knowable before anything runs, so it is said before
/// anything runs
#[test]
fn run_refuses_an_interpreter_older_than_the_project_targets() {
    let dir = tempdir().expect("tempdir");
    // the environment is named rather than discovered, so the version the project
    // is refused for is the version of the interpreter it would actually have run
    // on — probing whatever `python3` resolves to says nothing about the one
    // `by run` would pick
    let environment = python_environment(&dir.path().join(".venv"));
    let (major, minor) = environment.version;
    let unreachable = format!("{major}.{}", minor + 1);
    fs::write(
        dir.path().join("pyproject.toml"),
        format!(
            "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n\
             requires-python = \">={unreachable}\"\n\
             \n[tool.basedpython.environment]\npython = \".venv\"\n"
        ),
    )
    .unwrap();
    fs::write(dir.path().join("main.by"), "print(1)\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .env_remove("PYTHON")
        .env_remove("VIRTUAL_ENV")
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(
        !output.status.success(),
        "a project that cannot run on this interpreter must say so:\n{stderr}"
    );
    assert!(
        stderr.contains(&format!("targets python {unreachable}")),
        "the message has to name both versions:\n{stderr}"
    );
    assert!(
        stderr.contains("--min-version"),
        "and what to do about it:\n{stderr}"
    );
}

/// A real virtual environment, and the version of the interpreter in it.
///
/// `python -m venv` rather than a directory shaped like one: this is what
/// discovery looks for, `by run` has to be able to *execute* what it finds, and
/// on windows a python is not something a shell script can stand in for.
///
/// The version comes back because it is the thing a project has to declare it
/// targets. Probing whatever `python3` resolves to says nothing about the
/// interpreter `by run` would pick, which is the whole question here.
struct Environment {
    root: PathBuf,
    version: (u8, u8),
}

fn python_environment(root: &Path) -> Environment {
    let status = Command::new("python3")
        .args(["-m", "venv", "--without-pip"])
        .arg(root)
        .status()
        .expect("python3 is needed to run this test");
    assert!(
        status.success(),
        "could not create a virtual environment at {}",
        root.display()
    );
    Environment {
        root: root.to_path_buf(),
        version: interpreter_version(&interpreter_in(root)),
    }
}

impl Environment {
    /// what a project must say it targets to run on this
    fn requires_python(&self) -> String {
        let (major, minor) = self.version;
        format!("requires-python = \">={major}.{minor}\"\n")
    }

    fn interpreter(&self) -> PathBuf {
        interpreter_in(&self.root)
    }

    /// Whether the program ran on this environment's interpreter.
    ///
    /// Compared as canonical *directories*: windows hands a process the short
    /// (`RUNNER~1`) form of a path it was given the long form of, so two
    /// spellings of one directory do not compare equal as text. It is the
    /// directory that is canonicalized rather than the interpreter itself,
    /// because a virtual environment's `python3` is a symlink to the interpreter
    /// it was made from — resolving *that* leads out of the environment, which is
    /// the one place this must not look.
    fn ran_it(&self, stdout: &str) -> bool {
        let reported = PathBuf::from(stdout.trim());
        let Some(Ok(directory)) = reported.parent().map(fs::canonicalize) else {
            return false;
        };
        let Ok(root) = fs::canonicalize(&self.root) else {
            return false;
        };
        directory.starts_with(root)
    }
}

/// the program these tests run: it reports the interpreter that ran it, which is
/// the whole question
const REPORTS_ITS_INTERPRETER: &str = "import sys\n\nprint(sys.executable)\n";

fn interpreter_in(root: &Path) -> PathBuf {
    if cfg!(windows) {
        root.join("Scripts").join("python.exe")
    } else {
        root.join("bin").join("python3")
    }
}

fn interpreter_version(python: &Path) -> (u8, u8) {
    let output = Command::new(python)
        .args([
            "-c",
            "import sys; print(f'{sys.version_info[0]} {sys.version_info[1]}')",
        ])
        .output()
        .unwrap_or_else(|error| panic!("could not run {}: {error}", python.display()));
    let rendered = output_text(&output.stdout);
    let mut parts = rendered.split_whitespace();
    let major = parts.next().expect("a major version").parse().unwrap();
    let minor = parts.next().expect("a minor version").parse().unwrap();
    (major, minor)
}

/// the project environment is the environment the project *is* — `by check`
/// resolved this project's imports against it, so running against a different
/// python answers a question nobody asked
#[test]
fn run_uses_the_environment_the_project_configures() {
    let dir = tempdir().expect("tempdir");
    let environment = python_environment(&dir.path().join("environments").join("current"));
    fs::write(
        dir.path().join("pyproject.toml"),
        format!(
            "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n{}\
             \n[tool.basedpython.environment]\npython = \"environments/current\"\n",
            environment.requires_python()
        ),
    )
    .unwrap();
    fs::write(dir.path().join("main.by"), REPORTS_ITS_INTERPRETER).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .env_remove("PYTHON")
        .env_remove("VIRTUAL_ENV")
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    assert!(
        environment.ran_it(&stdout),
        "expected the configured environment's interpreter ({}):\n{stdout}\n{}",
        environment.interpreter().display(),
        output_text(&output.stderr)
    );
}

/// a `.venv` belongs to the project, not to whichever directory the command was
/// run from — and neither do the sources
#[test]
fn run_from_a_subdirectory_is_still_the_project() {
    let dir = tempdir().expect("tempdir");
    let environment = python_environment(&dir.path().join(".venv"));
    fs::write(
        dir.path().join("pyproject.toml"),
        format!(
            "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n{}\
             \n[tool.basedpython.run]\nmain = \"app.main\"\n",
            environment.requires_python()
        ),
    )
    .unwrap();
    let package = dir.path().join("src").join("app");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();
    fs::write(package.join("main.by"), REPORTS_ITS_INTERPRETER).unwrap();
    let elsewhere = dir.path().join("tools");
    fs::create_dir_all(&elsewhere).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("run")
        .current_dir(&elsewhere)
        .env_remove("PYTHON")
        .env_remove("VIRTUAL_ENV")
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    assert!(
        environment.ran_it(&stdout),
        "the project's `.venv` is the project's wherever this was run:\n{stdout}\n{}",
        output_text(&output.stderr)
    );
}

/// a launcher is handed the interpreter the project's discovery chose, and is run once — for the
/// program, not for the version probe
#[cfg(unix)]
#[test]
fn run_starts_the_program_through_a_launcher_with_the_interpreter_it_discovered() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempdir().expect("tempdir");
    let environment = python_environment(&dir.path().join(".venv"));
    fs::write(
        dir.path().join("pyproject.toml"),
        format!(
            "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n{}",
            environment.requires_python()
        ),
    )
    .unwrap();
    fs::write(dir.path().join("main.by"), REPORTS_ITS_INTERPRETER).unwrap();
    let seen = dir.path().join("seen");
    let launcher = dir.path().join("launcher");
    fs::write(
        &launcher,
        format!(
            "#!/bin/sh\n\
             printf 'invoked\\n' >> '{seen}'\n\
             for arg in \"$@\"; do printf 'arg %s\\n' \"$arg\" >> '{seen}'; done\n\
             exec \"$@\"\n",
            seen = seen.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("run")
        .arg("--launcher")
        .arg(&launcher)
        .args(["main", "extra"])
        .current_dir(dir.path())
        .env_remove("PYTHON")
        .env_remove("VIRTUAL_ENV")
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert!(
        environment.ran_it(&stdout),
        "the program ran on the project's environment, launcher or not:\n{stdout}\n{stderr}"
    );
    let seen = fs::read_to_string(&seen).expect("the launcher ran");
    assert_eq!(
        seen.matches("invoked").count(),
        1,
        "the launcher is run for the program alone:\n{seen}"
    );
    let arguments: Vec<&str> = seen
        .lines()
        .filter_map(|line| line.strip_prefix("arg "))
        .collect();
    assert!(
        arguments
            .first()
            .is_some_and(|python| environment.ran_it(python)),
        "the launcher's first argument is the interpreter discovery chose:\n{seen}"
    );
    assert!(
        arguments
            .get(1)
            .is_some_and(|runner| runner.ends_with("_by_runner.py")),
        "then the runner:\n{seen}"
    );
    let program = arguments.get(2..).unwrap_or_default();
    let (search_path, program) = program.split_at(program.len().saturating_sub(2));
    assert!(
        search_path
            .chunks(2)
            .all(|pair| pair.len() == 2 && pair[0] == "--path"),
        "then the project's directories the program runs out of:\n{seen}"
    );
    assert_eq!(program, ["main", "extra"], "then the program:\n{seen}");
}

#[test]
fn build_from_a_subdirectory_builds_the_project() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let package = dir.path().join("src").join("app");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();
    let elsewhere = dir.path().join("tools");
    fs::create_dir_all(&elsewhere).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(&elsewhere)
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    // the tree the language server's `by/buildOutput` names for this project, which is the
    // project's `build/` wherever the build was run from
    assert!(
        dir.path()
            .join("build")
            .join("src")
            .join("app")
            .join("__init__.py")
            .exists(),
        "the mirror is the project's, and so is where it is written:\n{stderr}"
    );
    assert!(
        !elsewhere.join("build").exists(),
        "a build run from a subdirectory wrote a second tree there:\n{stderr}"
    );
}

/// `--out` is a path the caller typed, so it is the caller's directory it is relative to — only the
/// default belongs to the project
#[test]
fn an_explicit_output_directory_is_relative_to_where_the_build_runs() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(dir.path().join("main.by"), "x = 1\n").unwrap();
    let elsewhere = dir.path().join("tools");
    fs::create_dir_all(&elsewhere).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--out", "here"])
        .current_dir(&elsewhere)
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    assert!(
        elsewhere.join("here").join("main.py").exists(),
        "`--out` names a directory relative to where it was typed:\n{stderr}"
    );
    assert!(
        !dir.path().join("build").exists(),
        "an explicit `--out` still wrote the default tree:\n{stderr}"
    );
}

/// `$PYTHON` names an interpreter, not an environment, so it stands in only where
/// there is no project environment to prefer. this is a change in what the
/// variable does: it used to be the only mechanism, and so beat everything
#[test]
fn run_prefers_the_project_environment_to_the_python_variable() {
    let dir = tempdir().expect("tempdir");
    let project = python_environment(&dir.path().join(".venv"));
    // a second environment, so that what `$PYTHON` names is never what the
    // project would have chosen anyway — otherwise the two answers are the same
    // and the test asserts nothing
    let named = python_environment(&dir.path().join("named"));
    fs::write(
        dir.path().join("pyproject.toml"),
        format!(
            "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n{}",
            project.requires_python()
        ),
    )
    .unwrap();
    fs::write(dir.path().join("main.by"), REPORTS_ITS_INTERPRETER).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .env("PYTHON", named.interpreter())
        .env_remove("VIRTUAL_ENV")
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    assert!(
        project.ran_it(&stdout),
        "the project's environment outranks `$PYTHON`:\n{stdout}\n{}",
        output_text(&output.stderr)
    );
}

/// and where there is no project environment, `$PYTHON` is still what stands in —
/// demoting it below discovery entirely would have made it dead, since discovery
/// always ends at *some* interpreter on `PATH`
#[test]
fn run_falls_back_to_the_python_variable() {
    let dir = tempdir().expect("tempdir");
    // outside the project, so that discovery does not find it and the only way
    // to reach it is the variable
    let elsewhere = python_environment(&dir.path().join("chosen"));
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("pyproject.toml"),
        format!(
            "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n{}",
            elsewhere.requires_python()
        ),
    )
    .unwrap();
    fs::write(project.join("main.by"), REPORTS_ITS_INTERPRETER).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(&project)
        .env("PYTHON", elsewhere.interpreter())
        .env_remove("VIRTUAL_ENV")
        .output()
        .expect("failed to spawn by");

    let stdout = output_text(&output.stdout);
    assert!(
        elsewhere.ran_it(&stdout),
        "with no project environment, `$PYTHON` is the answer:\n{stdout}\n{}",
        output_text(&output.stderr)
    );
}

/// `--python` takes a bare name, like `$PYTHON` does, and finds it on `PATH`. it
/// was read as a path relative to the working directory and panicked there
#[test]
fn run_finds_a_bare_python_name_on_path() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "print(1)\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--python", "python3", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "1");
}

/// a relative `--python` that is neither an interpreter nor an environment is
/// reported as an interpreter that cannot be run, not a panic
#[test]
fn run_reports_a_relative_python_that_is_not_one() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "print(1)\n").unwrap();
    fs::create_dir(dir.path().join("empty")).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--python", "empty", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(!output.status.success(), "expected a refusal:\n{stderr}");
    assert!(
        stderr.contains("could not run `empty`"),
        "the message has to name the interpreter it could not run:\n{stderr}"
    );
}

/// a configured environment that cannot be resolved is what `by check` refuses
/// outright. falling past it ran the program on a different python than the one
/// it had just been checked against, and reported that as a version mismatch —
/// naming the wrong cause entirely
#[test]
fn run_refuses_a_configured_environment_that_is_not_one() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n\
         \n[tool.basedpython.environment]\npython = \"absent\"\n",
    )
    .unwrap();
    fs::write(dir.path().join("main.by"), "print(1)\n").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(!output.status.success(), "expected a refusal:\n{stderr}");
    assert!(
        stderr.contains("`environment.python`"),
        "the message has to name the setting that is wrong:\n{stderr}"
    );
}

/// the runner finds its own modules by name ahead of anything on `sys.path`, and every python the
/// program starts imports `_by_boot`, so a module of the project with one of their names could
/// never be imported: it is refused as one of by's own, rather than run as by's stands in for it
#[test]
fn run_refuses_a_project_file_that_collides_with_its_shim() {
    for own in ["_by_runner", "_by_boot"] {
        let dir = tempdir().expect("tempdir");
        fs::write(dir.path().join("main.by"), "print(1)\n").unwrap();
        fs::write(dir.path().join(format!("{own}.py")), "x = 1\n").unwrap();

        let output = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(["run", "main"])
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by");

        let stderr = output_text(&output.stderr);
        assert!(!output.status.success(), "expected a refusal:\n{stderr}");
        assert!(
            stderr.contains(&format!("is the module `{own}`, which is one of by's own")),
            "{stderr}"
        );
    }
}

/// a compiler's output directory is not project source, and it is the one most
/// likely to be enormous — this used to be copied in full on every build and
/// every run
#[test]
fn build_does_not_carry_a_compilers_output_directory() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("main.by"), "x = 1\n").unwrap();
    let artifacts = dir.path().join("target").join("debug");
    fs::create_dir_all(&artifacts).unwrap();
    fs::write(artifacts.join("blob"), "an enormous binary").unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by build failed:\n{stderr}");
    assert!(dir.path().join("build").join("main.py").exists());
    assert!(
        !dir.path().join("build").join("target").exists(),
        "a build directory must not be carried into the build:\n{stderr}"
    );
}

// ── merging with git ─────────────────────────────────────────────────────────

/// `git` in `dir`, with none of the configuration of the machine it runs on: a user's
/// `merge.conflictStyle` would change what a merge writes
fn git_in(dir: &Path, args: &[&str]) -> std::process::Output {
    git_command(dir)
        .args(args)
        .output()
        .expect("failed to spawn git")
}

/// the tests' commands drop the git environment the tests run with: a test run by a `git` that
/// names its own repository in `GIT_DIR`, as `git rebase --exec` does, sets up the repository it
/// makes, and leaves the one `GIT_DIR` names as it was
#[test]
fn a_test_run_with_a_git_environment_leaves_its_repository_alone() {
    let repository = tempdir().expect("tempdir");
    git_in(repository.path(), &["init", "-q"]);
    let config = repository.path().join(".git").join("config");
    let before = fs::read_to_string(&config).unwrap();
    let ran = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "--ignored",
            "--exact",
            "a_repository_a_test_sets_up_is_its_own",
        ])
        .env("GIT_DIR", repository.path().join(".git"))
        .env("GIT_WORK_TREE", repository.path())
        .output()
        .expect("failed to spawn the test binary");
    assert!(ran.status.success(), "{ran:?}");
    assert!(output_text(&ran.stdout).contains("1 passed"), "{ran:?}");
    assert_eq!(fs::read_to_string(&config).unwrap(), before);
}

/// what [`a_test_run_with_a_git_environment_leaves_its_repository_alone`] runs with a git
/// environment naming another repository
#[test]
#[ignore = "run by a_test_run_with_a_git_environment_leaves_its_repository_alone"]
fn a_repository_a_test_sets_up_is_its_own() {
    let dir = tempdir().expect("tempdir");
    git_in(dir.path(), &["init", "-q", "-b", "main"]);
    git_in(dir.path(), &["config", "user.email", "test@example.com"]);
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"s\"\nversion = \"0\"\n",
    )
    .unwrap();
    let set_up = by_command()
        .args(["init", "--git-merge"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(set_up.status.success(), "{set_up:?}");
    let config = fs::read_to_string(dir.path().join(".git").join("config")).unwrap();
    assert!(
        config.contains("test@example.com") && config.contains("merge-driver"),
        "{config}"
    );
}

/// `git` in `dir`, reading the repository's configuration and no other
fn git_command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    without_user_configuration(&mut command)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    command
}

/// a repository whose `file` was `base`, changed to `theirs` on the branch `theirs` and to
/// `ours` on `main`, with `by merge-driver` set up for it, after `git merge theirs`
fn merged_with_the_driver(
    file: &str,
    base: &str,
    ours: &str,
    theirs: &str,
) -> (tempfile::TempDir, std::process::Output) {
    merged_with_the_driver_configured(file, base, ours, theirs, &[])
}

/// [`merged_with_the_driver`] in a repository with `config` set too
fn merged_with_the_driver_configured(
    file: &str,
    base: impl AsRef<[u8]>,
    ours: impl AsRef<[u8]>,
    theirs: impl AsRef<[u8]>,
    config: &[(&str, &str)],
) -> (tempfile::TempDir, std::process::Output) {
    let dir = repository_to_merge(file, base, ours, theirs, config);
    let output = git_in(dir.path(), &["merge", "--no-edit", "theirs"]);
    (dir, output)
}

/// the repository [`merged_with_the_driver_configured`] merges in, before the merge
fn repository_to_merge(
    file: &str,
    base: impl AsRef<[u8]>,
    ours: impl AsRef<[u8]>,
    theirs: impl AsRef<[u8]>,
    config: &[(&str, &str)],
) -> tempfile::TempDir {
    let (base, ours, theirs) = (base.as_ref(), ours.as_ref(), theirs.as_ref());
    let dir = tempdir().expect("tempdir");
    let git = |args: &[&str]| {
        let output = git_in(dir.path(), args);
        assert!(output.status.success(), "git {args:?}: {output:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "test"]);
    git(&["config", "merge.by.name", "by merge driver"]);
    let driver = format!("'{}' merge-driver %O %A %B %L %P %S %X %Y", by_executable());
    git(&["config", "merge.by.driver", &driver]);
    for (key, value) in config {
        git(&["config", key, value]);
    }
    fs::write(
        dir.path().join(".gitattributes"),
        "*.by merge=by\napi.lock merge=by\n",
    )
    .unwrap();
    for (content, branch) in [(base, None), (theirs, Some("theirs")), (ours, Some("main"))] {
        if let Some(branch) = branch {
            git(&["checkout", "-q", "-B", branch]);
        }
        fs::write(dir.path().join(file), content).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", branch.unwrap_or("base")]);
        if branch == Some("theirs") {
            git(&["checkout", "-q", "HEAD~1"]);
        }
    }
    dir
}

/// ours removed the last function reading `json` and its import, theirs changed another
/// function to read it: lines apart, so git's merge is clean, and reads `json` without importing
/// it
#[test]
fn the_merge_driver_imports_what_a_clean_line_merge_dropped() {
    let (dir, output) = merged_with_the_driver(
        "m.by",
        "import json\nimport os\n\n\ndef a():\n    return os.sep\n\n\ndef b():\n    return json.dumps(1)\n\n\ndef c():\n    return 1\n",
        "import os\n\n\ndef a():\n    return os.sep\n\n\ndef c():\n    return 1\n",
        "import json\nimport os\n\n\ndef a():\n    return os.sep\n\n\ndef b():\n    return json.dumps(1)\n\n\ndef c():\n    return json.loads(\"3\")\n",
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("m.by")).unwrap(),
        "import json\nimport os\n\n\ndef a():\n    return os.sep\n\n\ndef c():\n    return json.loads(\"3\")\n"
    );
}

/// the merged file is read as `by check` reads it, at the python version the user's configuration
/// names: `ExceptionGroup` is a builtin from 3.11, so at 3.10 the merged file reads it unbound, and
/// it is imported as the versions import it
#[test]
fn the_merge_driver_reads_the_user_configuration() {
    let base = "from compat import ExceptionGroup\nimport os\n\n\ndef a():\n    return os.sep\n\n\ndef b():\n    return ExceptionGroup\n\n\ndef c():\n    return 1\n";
    let ours = "import os\n\n\ndef a():\n    return os.sep\n\n\ndef c():\n    return 1\n";
    let theirs = "from compat import ExceptionGroup\nimport os\n\n\ndef a():\n    return os.sep\n\n\ndef b():\n    return ExceptionGroup\n\n\ndef c():\n    return ExceptionGroup\n";

    let (dir, output) = merged_with_the_driver("m.by", base, ours, theirs);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("m.by")).unwrap(),
        "import os\n\n\ndef a():\n    return os.sep\n\n\ndef c():\n    return ExceptionGroup\n",
        "without the configuration, the builtin is read"
    );

    let config = tempdir().expect("tempdir");
    fs::create_dir_all(config.path().join("ty")).unwrap();
    fs::write(
        config.path().join("ty").join("ty.toml"),
        "[environment]\npython-version = \"3.10\"\n",
    )
    .unwrap();
    let dir = repository_to_merge("m.by", base, ours, theirs, &[]);
    let output = git_command(dir.path())
        .env(user_config_directory_env_var(), config.path())
        .args(["merge", "--no-edit", "theirs"])
        .output()
        .expect("failed to spawn git");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("m.by")).unwrap(),
        "import os\n\nfrom compat import ExceptionGroup\n\n\ndef a():\n    return os.sep\n\n\ndef c():\n    return ExceptionGroup\n"
    );
}

/// a user-level configuration the driver cannot read fails no merge: the file is merged as its
/// project alone would have it
#[test]
fn the_merge_driver_merges_past_a_user_configuration_it_cannot_read() {
    let config = tempdir().expect("tempdir");
    fs::create_dir_all(config.path().join("ty")).unwrap();
    fs::write(
        config.path().join("ty").join("ty.toml"),
        "this is not toml\n",
    )
    .unwrap();
    let dir = repository_to_merge(
        "m.by",
        "import json\nimport os\n\n\ndef a():\n    return os.sep\n\n\ndef b():\n    return json.dumps(1)\n\n\ndef c():\n    return 1\n",
        "import os\n\n\ndef a():\n    return os.sep\n\n\ndef c():\n    return 1\n",
        "import json\nimport os\n\n\ndef a():\n    return os.sep\n\n\ndef b():\n    return json.dumps(1)\n\n\ndef c():\n    return json.loads(\"3\")\n",
        &[],
    );
    let output = git_command(dir.path())
        .env(user_config_directory_env_var(), config.path())
        .args(["merge", "--no-edit", "theirs"])
        .output()
        .expect("failed to spawn git");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("m.by")).unwrap(),
        "import json\nimport os\n\n\ndef a():\n    return os.sep\n\n\ndef c():\n    return json.loads(\"3\")\n"
    );
    assert!(
        output_text(&output.stderr).contains("read without it"),
        "the driver says what it could not read\n{output:?}"
    );
}

/// the imports both sides added in one place are resolved, and the limit both changed is left
/// as git writes it
#[test]
fn the_merge_driver_resolves_what_it_can_and_leaves_the_rest_as_git_writes_it() {
    let (dir, output) = merged_with_the_driver(
        "m.by",
        "import os\n\nA = 1\n\nLIMIT = 1\n",
        "import os\nimport json\n\nA = json\n\nLIMIT = 2\n",
        "import os\nimport sys\n\nA = 1\n\nLIMIT = 3\nB = sys\n",
    );
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("m.by")).unwrap(),
        "import os\nimport json\nimport sys\n\nA = json\n\n<<<<<<< HEAD\nLIMIT = 2\n=======\nLIMIT = 3\nB = sys\n>>>>>>> theirs\n"
    );
}

/// the import a clean part of the merge dropped goes back while a conflict nothing resolves is
/// left open beside it: resolving the conflict leaves a file that imports what it reads
#[test]
fn the_merge_driver_imports_what_the_merge_dropped_around_an_open_conflict() {
    let (dir, output) = merged_with_the_driver(
        "m.by",
        "import json\nimport os\n\n\ndef b():\n    return json.dumps(1)\n\n\ndef c():\n    return 3\n\n\nLIMIT = 1\n",
        "import os\n\n\ndef c():\n    return 3\n\n\nLIMIT = 2\n",
        "import json\nimport os\n\n\ndef b():\n    return json.dumps(1)\n\n\ndef c():\n    return json.loads(\"3\")\n\n\nLIMIT = 3\n",
    );
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("m.by")).unwrap(),
        "import json\nimport os\n\n\ndef c():\n    return json.loads(\"3\")\n\n\n<<<<<<< HEAD\nLIMIT = 2\n=======\nLIMIT = 3\n>>>>>>> theirs\n"
    );
}

/// the import of a name each side imports from a different module is a conflict, not whichever
/// line a line merge happens to keep last
#[test]
fn the_merge_driver_makes_a_name_imported_from_two_places_a_conflict() {
    let (dir, output) = merged_with_the_driver(
        "m.by",
        "import os\n\nA = os\n\n\ndef f():\n    return 1\n",
        "from a import x\nimport os\n\nA = os\n\n\ndef f():\n    return 1\n",
        "import os\nfrom b import x\n\nA = os\n\n\ndef f():\n    return x\n",
    );
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("m.by")).unwrap(),
        "<<<<<<< HEAD\nfrom a import x\n=======\nfrom b import x\n>>>>>>> theirs\nimport os\n\nA = os\n\n\ndef f():\n    return x\n"
    );
}

/// both sides added the same lines before the line each changed differently: a conflict left
/// beside one the driver resolves is written as git writes it, with those lines outside it, in
/// the default style and in `zdiff3`
#[test]
fn a_conflict_left_beside_a_resolved_one_is_as_git_writes_it_in_every_style() {
    let base = "import os\n\n\ndef f():\n    return 1\n";
    let ours = "import os\nimport json\n\n\ndef f():\n    x = 1\n    y = 2\n    return 2\n";
    let theirs = "import os\nimport sys\n\n\ndef f():\n    x = 1\n    y = 2\n    return 3\n";
    let (dir, output) = merged_with_the_driver_configured("m.by", base, ours, theirs, &[]);
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("m.by")).unwrap(),
        "import os\nimport json\nimport sys\n\n\ndef f():\n    x = 1\n    y = 2\n<<<<<<< HEAD\n    return 2\n=======\n    return 3\n>>>>>>> theirs\n"
    );
    let (dir, output) = merged_with_the_driver_configured(
        "m.by",
        base,
        ours,
        theirs,
        &[("merge.conflictStyle", "zdiff3")],
    );
    assert!(!output.status.success(), "{output:?}");
    let merged = fs::read_to_string(dir.path().join("m.by")).unwrap();
    assert!(
        merged.starts_with("import os\nimport json\nimport sys\n\n\ndef f():\n    x = 1\n    y = 2\n<<<<<<< HEAD\n    return 2\n||||||| "),
        "{merged}"
    );
    assert!(
        merged.ends_with("\n    return 1\n=======\n    return 3\n>>>>>>> theirs\n"),
        "{merged}"
    );
}

/// a file written with `\r\n` line endings gets the import the merge dropped in them too
#[test]
fn the_merge_driver_writes_an_import_in_the_files_line_ending() {
    let crlf = |text: &str| text.replace('\n', "\r\n");
    let (dir, output) = merged_with_the_driver_configured(
        "m.by",
        crlf(
            "import json\nimport os\n\n\ndef a():\n    return os.sep\n\n\ndef b():\n    return json.dumps(1)\n\n\ndef c():\n    return 1\n",
        ),
        crlf("import os\n\n\ndef a():\n    return os.sep\n\n\ndef c():\n    return 1\n"),
        crlf(
            "import json\nimport os\n\n\ndef a():\n    return os.sep\n\n\ndef b():\n    return json.dumps(1)\n\n\ndef c():\n    return json.loads(\"3\")\n",
        ),
        &[("core.autocrlf", "false")],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("m.by")).unwrap(),
        crlf(
            "import json\nimport os\n\n\ndef a():\n    return os.sep\n\n\ndef c():\n    return json.loads(\"3\")\n"
        )
    );
}

/// a file that is not utf-8 is merged as git merges it, its bytes as they are
#[test]
fn the_merge_driver_merges_a_file_that_is_not_utf8_as_git_does() {
    let (dir, output) = merged_with_the_driver_configured(
        "m.by",
        b"# \xe9t\xe9\nA = 1\n\n\nB = 1\n".as_slice(),
        b"# \xe9t\xe9\nA = 2\n\n\nB = 1\n".as_slice(),
        b"# \xe9t\xe9\nA = 1\n\n\nB = 3\n".as_slice(),
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read(dir.path().join("m.by")).unwrap(),
        b"# \xe9t\xe9\nA = 2\n\n\nB = 3\n"
    );
}

/// `api.lock` is generated from the source, which may still conflict while git merges: lines
/// apart, git's merge of it would be clean, and it is still left conflicted
#[test]
fn the_merge_driver_leaves_an_api_lock_both_sides_changed_conflicted() {
    let (dir, output) = merged_with_the_driver(
        "api.lock",
        "#api-lock:v=1\n#python:3.10\na:v=int\nm:v=int\nz:v=int\n",
        "#api-lock:v=1\n#python:3.10\nb:v=int\nm:v=int\nz:v=int\n",
        "#api-lock:v=1\n#python:3.10\na:v=int\nm:v=int\ny:v=int\n",
    );
    assert!(!output.status.success(), "{output:?}");
    let stderr = output_text(&output.stderr);
    assert!(
        stderr.contains("by generate-api-file --python-version 3.10"),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("api.lock")).unwrap(),
        "#api-lock:v=1\n#python:3.10\nb:v=int\nm:v=int\ny:v=int\n"
    );
}

// ── starting a project ───────────────────────────────────────────────────────

/// what `by init` writes has to be a project the rest of the toolchain accepts,
/// or it is a template for a thing that does not work
///
/// the new project is started without an environment of its own, so `by run` runs it on
/// the python `PYTHON` names. the test names that interpreter itself, and targets
/// the project at its version, rather than leaving an activated environment or
/// whichever `python3` comes first on `PATH` to decide either
#[test]
fn init_writes_a_project_that_builds_and_runs() {
    let dir = tempdir().expect("tempdir");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let (major, minor) = interpreter_version(Path::new(&python));

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args([
            "init",
            "demo",
            "--no-sync",
            "--python-version",
            &format!("{major}.{minor}"),
        ])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by init failed:\n{stderr}");

    let project = dir.path().join("demo");
    let pyproject = fs::read_to_string(project.join("pyproject.toml")).unwrap();
    assert!(pyproject.contains("build-backend = \"basedpython.build\""));
    assert!(project.join("src/demo/main.by").exists());
    // a directory holding a module is a package without one
    assert!(!project.join("src/demo/__init__.by").exists());

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env_remove("VIRTUAL_ENV")
        .env_remove("CONDA_PREFIX")
        .env("PYTHON", &python)
        .arg("run")
        .current_dir(&project)
        .output()
        .expect("failed to spawn by");
    assert!(
        output.status.success(),
        "a new project has to run:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(output_text(&output.stdout).trim(), "hello from basedpython");
}

/// a directory holding only an executable `uv` that runs `script` in the directory it is run
/// in, and a `PATH` that finds it first
#[cfg(unix)]
fn fake_uv(script: &str) -> (tempfile::TempDir, std::ffi::OsString) {
    use std::os::unix::fs::PermissionsExt;

    let bin = tempdir().expect("tempdir");
    let uv = bin.path().join("uv");
    fs::write(&uv, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&uv, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(std::iter::once(bin.path().to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    (bin, path)
}

/// `by init` with `uv` found on `path`, in `dir`, outside any environment
#[cfg(unix)]
fn init_with_path(dir: &Path, path: &std::ffi::OsStr, args: &[&str]) -> std::process::Output {
    by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("VIRTUAL_ENV")
        .env("PATH", path)
        .arg("init")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("failed to spawn by")
}

/// a new project gets its environment from `uv sync`, run in the project once it is written,
/// and only adding to what is there
#[cfg(unix)]
#[test]
fn init_creates_the_environment_with_uv_sync() {
    let dir = tempdir().expect("tempdir");
    let (_bin, path) = fake_uv("test -f pyproject.toml && printf '%s\\n' \"$*\" > ran-uv");

    let output = init_with_path(
        dir.path(),
        &path,
        &["demo", "--no-git-merge", "--python-version", "3.12"],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("demo/ran-uv")).unwrap(),
        "sync --inexact\n"
    );
}

/// `--no-sync` starts a project without running `uv` at all
#[cfg(unix)]
#[test]
fn init_no_sync_leaves_uv_alone() {
    let dir = tempdir().expect("tempdir");
    let (bin, path) = fake_uv("touch \"$(dirname \"$0\")/ran-uv\"; exit 1");

    let output = init_with_path(
        dir.path(),
        &path,
        &[
            "demo",
            "--no-git-merge",
            "--no-sync",
            "--python-version",
            "3.12",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    assert!(dir.path().join("demo/pyproject.toml").exists());
    assert!(!bin.path().join("ran-uv").exists(), "uv was run");
}

/// a `.venv` already in the directory is somebody's environment: the sync would replace or
/// prune it, so it is left as it is
#[cfg(unix)]
#[test]
fn init_leaves_an_existing_venv_alone() {
    let dir = tempdir().expect("tempdir");
    fs::create_dir(dir.path().join(".venv")).unwrap();
    fs::write(dir.path().join(".venv/mine"), "").unwrap();
    let (bin, path) = fake_uv("touch \"$(dirname \"$0\")/ran-uv\"; exit 1");

    let output = init_with_path(
        dir.path(),
        &path,
        &["--no-git-merge", "--python-version", "3.12"],
    );
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("left as it is"), "{stderr}");
    assert!(!bin.path().join("ran-uv").exists(), "uv was run");
    assert!(dir.path().join(".venv/mine").exists());
}

/// a sync that fails leaves the project written and git's merges set up as asked, and says
/// how to finish
#[cfg(unix)]
#[test]
fn init_reports_a_failing_sync_after_setting_up_git_merges() {
    let dir = tempdir().expect("tempdir");
    let output = git_in(dir.path(), &["init", "-q", "-b", "main"]);
    assert!(output.status.success(), "{output:?}");
    let (_bin, path) = fake_uv("exit 1");

    let output = init_with_path(
        dir.path(),
        &path,
        &["--git-merge", "--python-version", "3.12"],
    );
    let stderr = output_text(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("run `uv sync`"), "{stderr}");
    assert!(dir.path().join("pyproject.toml").exists());
    assert!(
        fs::read_to_string(dir.path().join(".gitattributes"))
            .unwrap()
            .contains("*.by merge=by"),
        "{stderr}"
    );
}

/// with no `uv` to create the environment, nothing is written, so the `--no-sync` the error
/// suggests still works
#[cfg(unix)]
#[test]
fn init_without_uv_writes_nothing() {
    let dir = tempdir().expect("tempdir");
    // a `PATH` with git, which `by init` asks about the repository, and nothing else
    let bin = tempdir().expect("tempdir");
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|directory| directory.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git on PATH");
    std::os::unix::fs::symlink(git, bin.path().join("git")).unwrap();
    // a `uv` that cannot be executed is not one
    fs::write(bin.path().join("uv"), "").unwrap();

    let output = init_with_path(
        dir.path(),
        bin.path().as_os_str(),
        &["demo", "--no-git-merge", "--python-version", "3.12"],
    );
    let stderr = output_text(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("is not on `PATH`"), "{stderr}");
    assert!(!dir.path().join("demo").exists());

    let output = init_with_path(
        dir.path(),
        bin.path().as_os_str(),
        &[
            "demo",
            "--no-git-merge",
            "--no-sync",
            "--python-version",
            "3.12",
        ],
    );
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn init_refuses_to_write_over_a_project() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"already-here\"\nversion = \"9.9.9\"\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("init")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(!output.status.success(), "expected a refusal:\n{stderr}");
    assert!(stderr.contains("already exists"), "{stderr}");
    assert!(
        fs::read_to_string(dir.path().join("pyproject.toml"))
            .unwrap()
            .contains("9.9.9"),
        "the existing project must be untouched"
    );
}

/// `by init --git-merge` in `dir`, with none of the configuration of the machine it runs on
fn init_git_merge(dir: &Path) -> std::process::Output {
    by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["init", "--git-merge"])
        .current_dir(dir)
        .output()
        .expect("failed to spawn by")
}

/// a project that is already there gets git's merges set up and nothing else, the lines its
/// `.gitattributes` has are kept, and doing it again changes nothing
#[test]
fn init_sets_up_git_merges_of_a_project_already_there() {
    let dir = tempdir().expect("tempdir");
    let git = |args: &[&str]| {
        let output = git_in(dir.path(), args);
        assert!(output.status.success(), "git {args:?}: {output:?}");
        output_text(&output.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "test"]);
    let pyproject = "[project]\nname = \"already-here\"\nversion = \"9.9.9\"\n";
    fs::write(dir.path().join("pyproject.toml"), pyproject).unwrap();
    fs::write(dir.path().join(".gitattributes"), "*.png binary").unwrap();

    let output = init_git_merge(dir.path());
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("pyproject.toml")).unwrap(),
        pyproject
    );
    assert!(!dir.path().join("src").exists(), "nothing is scaffolded");
    let attributes = fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert_eq!(
        attributes,
        "*.png binary\n# merged by `by merge-driver`: see `by init --git-merge`\n*.by merge=by\n*.byi merge=by\n*.py merge=by\n*.pyi merge=by\napi.lock merge=by\n"
    );
    let driver = git(&["config", "--get", "merge.by.driver"]);
    assert!(
        driver.starts_with(&format!(
            "'{}' merge-driver %O %A %B %L %P %S %X %Y; ",
            by_executable()
        )),
        "{driver}"
    );
    let config = fs::read_to_string(dir.path().join(".git/config")).unwrap();

    let again = init_git_merge(dir.path());
    assert!(again.status.success(), "{again:?}");
    assert!(output_text(&again.stderr).contains("already"), "{again:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join(".gitattributes")).unwrap(),
        attributes
    );
    assert_eq!(
        fs::read_to_string(dir.path().join(".git/config")).unwrap(),
        config
    );

    // and git merges with it: ours removes the last reader of `json` and its import, theirs
    // makes another function read it, and the merge imports it
    fs::write(
        dir.path().join("m.by"),
        "import json\nimport os\n\n\ndef a():\n    return os.sep\n\n\ndef b():\n    return json.dumps(1)\n\n\ndef c():\n    return 1\n",
    )
    .unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "base"]);
    git(&["checkout", "-q", "-b", "theirs"]);
    fs::write(
        dir.path().join("m.by"),
        "import json\nimport os\n\n\ndef a():\n    return os.sep\n\n\ndef b():\n    return json.dumps(1)\n\n\ndef c():\n    return json.loads(\"3\")\n",
    )
    .unwrap();
    git(&["commit", "-q", "-am", "theirs"]);
    git(&["checkout", "-q", "main"]);
    fs::write(
        dir.path().join("m.by"),
        "import os\n\n\ndef a():\n    return os.sep\n\n\ndef c():\n    return 1\n",
    )
    .unwrap();
    git(&["commit", "-q", "-am", "ours"]);
    git(&["merge", "-q", "--no-edit", "theirs"]);
    assert!(
        fs::read_to_string(dir.path().join("m.by"))
            .unwrap()
            .starts_with("import json\nimport os\n")
    );
}

/// a driver whose `by` is gone, or too old to have `by merge-driver`, leaves what git's own line
/// merge writes, conflict markers and all, rather than a conflict holding ours alone; and setting
/// the integration up again names a `by` that is there
#[test]
fn a_driver_whose_by_does_not_merge_falls_back_to_git_and_is_set_up_again() {
    let dir = tempdir().expect("tempdir");
    let git = |args: &[&str]| {
        let output = git_in(dir.path(), args);
        output_text(&output.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "test"]);
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"p\"\n",
    )
    .unwrap();
    assert!(init_git_merge(dir.path()).status.success());
    let by = by_executable();
    let driver = git(&["config", "--get", "merge.by.driver"]);

    for (gone, version_without_it) in [
        ("/nonexistent/by", false),
        // `by version` takes no arguments, which is how a `by` without the subcommand fails
        (by, true),
    ] {
        let stale = if version_without_it {
            driver.replace("merge-driver", "version")
        } else {
            driver.replace(by, gone)
        };
        git(&["config", "merge.by.driver", &stale]);
        git(&["checkout", "-q", "-B", "main"]);
        fs::write(dir.path().join("m.by"), "import os\n\nLIMIT = 1\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "base"]);
        git(&["checkout", "-q", "-B", "theirs"]);
        fs::write(dir.path().join("m.by"), "import os\n\nLIMIT = 3\n").unwrap();
        git(&["commit", "-q", "-am", "theirs"]);
        git(&["checkout", "-q", "main"]);
        fs::write(dir.path().join("m.by"), "import os\n\nLIMIT = 2\n").unwrap();
        git(&["commit", "-q", "-am", "ours"]);
        let merge = git_in(dir.path(), &["merge", "--no-edit", "theirs"]);
        assert!(!merge.status.success(), "{merge:?}");
        assert_eq!(
            fs::read_to_string(dir.path().join("m.by")).unwrap(),
            "import os\n\n<<<<<<< HEAD\nLIMIT = 2\n=======\nLIMIT = 3\n>>>>>>> theirs\n",
            "{merge:?}"
        );
        git(&["merge", "--abort"]);
    }

    git(&[
        "config",
        "merge.by.driver",
        &driver.replace(by, "/nonexistent/by"),
    ]);
    assert!(init_git_merge(dir.path()).status.success());
    assert_eq!(git(&["config", "--get", "merge.by.driver"]), driver);
}

#[test]
fn init_refuses_to_set_up_git_merges_outside_a_repository() {
    let dir = tempdir().expect("tempdir");
    let output = init_git_merge(dir.path());
    assert!(!output.status.success(), "{output:?}");
    assert!(
        output_text(&output.stderr).contains("git init"),
        "{output:?}"
    );
    assert!(
        !dir.path().join("pyproject.toml").exists(),
        "nothing is written when the setup is refused"
    );
}

/// a git repository holding a project, for setting git's merges of it up
fn repository_with_a_project() -> tempfile::TempDir {
    let dir = tempdir().expect("tempdir");
    for args in [
        ["init", "-q", "-b", "main"].as_slice(),
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "test"],
    ] {
        let output = git_in(dir.path(), args);
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"already-here\"\nversion = \"9.9.9\"\n",
    )
    .unwrap();
    dir
}

/// a `.gitattributes` that is there but cannot be read as text is not written over: its lines
/// would be lost
#[test]
fn init_leaves_a_gitattributes_it_cannot_read_alone() {
    let dir = repository_with_a_project();
    let attributes = b"# \xe9t\xe9\n*.png binary\n*.psd filter=lfs diff=lfs merge=lfs -text\n";
    fs::write(dir.path().join(".gitattributes"), attributes).unwrap();
    let output = init_git_merge(dir.path());
    assert!(!output.status.success(), "{output:?}");
    assert!(
        output_text(&output.stderr).contains(".gitattributes"),
        "{output:?}"
    );
    assert_eq!(
        fs::read(dir.path().join(".gitattributes")).unwrap(),
        attributes
    );
}

/// a `.gitattributes` written with `\r\n` line endings gets its new lines in them too
#[test]
fn init_writes_the_attributes_in_the_files_line_ending() {
    let dir = repository_with_a_project();
    fs::write(dir.path().join(".gitattributes"), "*.png binary\r\n").unwrap();
    let output = init_git_merge(dir.path());
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join(".gitattributes")).unwrap(),
        "*.png binary\r\n# merged by `by merge-driver`: see `by init --git-merge`\r\n*.by merge=by\r\n*.byi merge=by\r\n*.py merge=by\r\n*.pyi merge=by\r\napi.lock merge=by\r\n"
    );
}

/// a git older than 2.44 gives a merge driver neither the labels nor the diff `by merge-driver`
/// merges with, so nothing is set up with it
#[cfg(unix)]
#[test]
fn init_refuses_to_set_up_git_merges_with_a_git_older_than_2_44() {
    use std::os::unix::fs::PermissionsExt;

    let dir = repository_with_a_project();
    let bin = tempdir().expect("tempdir");
    let git = bin.path().join("git");
    let real = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .expect("failed to spawn sh")
            .stdout,
    )
    .unwrap();
    fs::write(
        &git,
        format!(
            "#!/bin/sh\ncase \" $* \" in *\" version \"*) echo 'git version 2.39.5'; exit 0;; esac\nexec '{}' \"$@\"\n",
            real.trim()
        ),
    )
    .unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(std::iter::once(bin.path().to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("PATH", path)
        .args(["init", "--git-merge"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(!output.status.success(), "{output:?}");
    assert!(output_text(&output.stderr).contains("2.44"), "{output:?}");
    assert!(!dir.path().join(".gitattributes").exists());
}

/// a `by` run by a path relative to where it is run from is named by where that path leads from
/// there, not from the project
#[cfg(unix)]
#[test]
fn init_names_a_by_run_by_a_relative_path_absolutely() {
    let dir = tempdir().expect("tempdir");
    let project = dir.path().join("proj");
    fs::create_dir(&project).unwrap();
    let output = git_in(&project, &["init", "-q", "-b", "main"]);
    assert!(output.status.success(), "{output:?}");
    fs::create_dir(dir.path().join("bin")).unwrap();
    std::os::unix::fs::symlink(by_executable(), dir.path().join("bin/by")).unwrap();

    let output = without_user_configuration(&mut Command::new("bin/by"))
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["init", "proj", "--git-merge", "--no-sync"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(output.status.success(), "{output:?}");
    let driver = git_in(&project, &["config", "--get", "merge.by.driver"]);
    let driver = output_text(&driver.stdout);
    // the directory `by` was run in, as the process sees it, links and all resolved
    let by = dunce::canonicalize(dir.path()).unwrap().join("bin/by");
    assert!(
        driver.starts_with(&format!("'{}' merge-driver", by.display())),
        "{driver}"
    );
}

/// a project for the runtime tests: a package whose modules import one another
/// relatively, a subpackage, a hoisted named tuple and a call to a helper, and a
/// script in a folder that is no package at all
fn runtime_project(name: &str) -> Scratch {
    let dir = Scratch::new(format!("by_cli_{name}"));
    let app = dir.join("src").join("app");
    fs::create_dir_all(app.join("sub")).unwrap();
    fs::create_dir_all(dir.join("scripts")).unwrap();
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n",
    )
    .unwrap();
    fs::write(app.join("__init__.py"), "").unwrap();
    fs::write(app.join("sub").join("__init__.py"), "").unwrap();
    // `cast!` of an `object` to a parameterized class is a runtime probe, and
    // `int??` in a named tuple
    // field is the runtime's `Optional` evaluated as the hoisted class is built
    fs::write(
        app.join("one.by"),
        "import json\n\n\ndef dumps(a: object) -> str:\n    return json.dumps(a cast! dict[str, int])\n\n\n\
         def pair() -> (a: int??, b: int):\n    return (a=None, b=2)\n",
    )
    .unwrap();
    fs::write(
        app.join("sub").join("deep.by"),
        "from .. import one\n\n\ndef twice(a: dict[str, int]) -> str:\n    return one.dumps(a) * 2\n",
    )
    .unwrap();
    fs::write(
        app.join("main.by"),
        "from . import one\nfrom .sub import deep\n\n\ndef main():\n    \
         print(one.dumps({}), deep.twice({}), one.pair().b)\n",
    )
    .unwrap();
    fs::write(
        dir.join("scripts").join("tool.by"),
        "def f(a: object) -> int:\n    return a cast! int\n\n\nprint(f(3))\n",
    )
    .unwrap();
    fs::write(
        dir.join("src").join("cli.by"),
        "def f(a: object) -> int:\n    return a cast! int\n\n\nprint(f(4))\n",
    )
    .unwrap();
    dir
}

fn build_in(dir: &Path) {
    let result = by_command()
        .arg("build")
        .current_dir(dir)
        .output()
        .expect("failed to spawn by");
    assert!(
        result.status.success(),
        "by build failed:\n{}",
        output_text(&result.stderr)
    );
}

fn run_python(python: &str, dir: &Path, args: &[&str]) -> String {
    let ran = Command::new(python)
        .args(args)
        .current_dir(dir)
        .output()
        .expect("failed to spawn python");
    assert!(
        ran.status.success(),
        "python failed:\n{}",
        output_text(&ran.stderr)
    );
    output_text(&ran.stdout).trim().to_owned()
}

/// a build writes the runtime once per package and its modules call into it
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn a_built_package_runs_off_one_copy_of_the_runtime() {
    let Some(python) = native_interpreter() else {
        eprintln!("skipping: no interpreter new enough to run the built tree");
        return;
    };
    let dir = runtime_project("shared_runtime_build");
    build_in(&dir);

    // the mirror keeps `src`, the module root the package is below
    let build = dir.join("build").join("src");
    assert!(
        build.join("app").join("_by_runtime.py").is_file(),
        "the package carries the runtime"
    );
    assert!(
        !build
            .join("app")
            .join("sub")
            .join("_by_runtime.py")
            .exists(),
        "which its subpackage shares"
    );
    // a distribution ships packages, so a copy at the root would not ship
    assert!(!build.join("_by_runtime.py").exists());
    assert!(!dir.join("build").join("_by_runtime.py").exists());

    let one = fs::read_to_string(build.join("app").join("one.py")).unwrap();
    assert!(
        one.contains("from app._by_runtime import"),
        "the module imports what it calls:\n{one}"
    );
    assert!(
        !one.contains("def _checked_cast("),
        "and does not define it as well:\n{one}"
    );
    // a deferred helper would be an attribute read on every use
    assert!(
        !one.contains("\"app._by_runtime\""),
        "the runtime import is eager:\n{one}"
    );
    // the lowering asks for helpers in two places — `cast!` during the AST rewrite, the
    // lazified `import json` after it — and both sets belong on the one import line
    assert_eq!(
        one.matches("from app._by_runtime import").count(),
        1,
        "every helper the module calls should share one runtime import:\n{one}"
    );
    for helper in ["_checked_cast_pred", "_lazy_module"] {
        assert!(
            one.lines()
                .find(|line| line.starts_with("from app._by_runtime import"))
                .is_some_and(|line| line.contains(helper)),
            "`{helper}` should be on that line:\n{one}"
        );
    }

    assert_eq!(
        run_python(
            &python,
            &build,
            &["-c", "from app.main import main; main()"]
        ),
        "{} {}{} 2"
    );
}

#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn by_run_runs_a_package_that_imports_relatively() {
    let Some(python) = native_interpreter() else {
        eprintln!("skipping: no interpreter new enough to run the program");
        return;
    };
    let dir = runtime_project("shared_runtime_run");
    let ran = by_command()
        .args(["run", "app.main"])
        .env("PYTHON", &python)
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    assert!(
        ran.status.success(),
        "by run failed:\n{}",
        output_text(&ran.stderr)
    );
    assert_eq!(output_text(&ran.stdout).trim(), "{} {}{} 2");
}

/// each package carries its own copy of the runtime, so a protocol of one package is built on a
/// different copy of the protocol base than a protocol in another that extends it. the copies
/// mix, and `is` reads a protocol's members the same through either
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn a_protocol_extends_a_protocol_of_another_package() {
    let Some(python) = native_interpreter() else {
        eprintln!("skipping: no interpreter new enough to run the program");
        return;
    };
    let dir = Scratch::new("by_cli_protocol_across_packages");
    let shapes = dir.join("src").join("shapes");
    let app = dir.join("src").join("app");
    fs::create_dir_all(&shapes).unwrap();
    fs::create_dir_all(&app).unwrap();
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.11\"\n",
    )
    .unwrap();
    fs::write(shapes.join("__init__.by"), "").unwrap();
    fs::write(
        shapes.join("sized.by"),
        "protocol Sized:\n    def size(self) -> int\n",
    )
    .unwrap();
    fs::write(app.join("__init__.by"), "").unwrap();
    fs::write(
        app.join("main.by"),
        "from shapes.sized import Sized\n\n\nprotocol Both(Sized):\n    def both(self) -> int\n\n\n\
         class Box:\n    def size(self) -> int:\n        return 1\n\n\n\
         def main():\n    print(Box() is Sized, Box() is Both)\n",
    )
    .unwrap();
    let ran = by_command()
        .args(["run", "app.main"])
        .env("PYTHON", &python)
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    assert!(
        ran.status.success(),
        "by run failed:\n{}",
        output_text(&ran.stderr)
    );
    assert_eq!(output_text(&ran.stdout).trim(), "True False");
}

/// a script in a folder that is no package has no import that works when it is
/// run, since the folder above it is not on the path — so it carries its own
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn a_script_in_no_package_carries_its_own_helpers() {
    let Some(python) = native_interpreter() else {
        eprintln!("skipping: no interpreter new enough to run the script");
        return;
    };
    let dir = runtime_project("shared_runtime_script");
    build_in(&dir);

    let scripts = dir.join("build").join("scripts");
    let tool = fs::read_to_string(scripts.join("tool.py")).unwrap();
    assert!(
        !tool.contains("_by_runtime"),
        "the script imports no runtime:\n{tool}"
    );
    assert!(!scripts.join("_by_runtime.py").exists());
    assert_eq!(run_python(&python, &dir, &["build/scripts/tool.py"]), "3");
}

/// a copy at the root would be a top-level module, which a second basedpython
/// wheel built by another version overwrites on install — so a module at the
/// module root carries its own helpers too
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn a_root_module_carries_its_own_helpers() {
    let Some(python) = native_interpreter() else {
        eprintln!("skipping: no interpreter new enough to run the module");
        return;
    };
    let dir = runtime_project("shared_runtime_root_module");
    build_in(&dir);

    // the module root, `src`, as the mirror keeps it
    let build = dir.join("build").join("src");
    let cli = fs::read_to_string(build.join("cli.py")).unwrap();
    assert!(
        !cli.contains("_by_runtime"),
        "the root module imports no runtime:\n{cli}"
    );
    assert!(!build.join("_by_runtime.py").exists());
    assert_eq!(run_python(&python, &build, &["cli.py"]), "4");
}

fn holds_file(dir: &Path, name: &str) -> bool {
    fs::read_dir(dir).unwrap().any(|entry| {
        let path = entry.unwrap().path();
        path.file_name().is_some_and(|file| file == name)
            || (path.is_dir() && holds_file(&path, name))
    })
}

/// transpiling in place writes into the source tree, where a runtime file with
/// no `.by` beside it would read as a module the author wrote
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn transpiling_a_directory_in_place_writes_no_runtime_file() {
    let Some(python) = native_interpreter() else {
        eprintln!("skipping: no interpreter new enough to run the output");
        return;
    };
    let dir = runtime_project("shared_runtime_in_place");
    let result = by_command()
        .args(["transpile", "src"])
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    assert!(
        result.status.success(),
        "by transpile failed:\n{}",
        output_text(&result.stderr)
    );
    assert!(!holds_file(&dir.join("src"), "_by_runtime.py"));
    assert_eq!(
        run_python(
            &python,
            &dir.join("src"),
            &["-c", "from app.main import main; main()"]
        ),
        "{} {}{} 2"
    );
}

/// the python a directory transpiles to in place reads the packages the checker did: a
/// directory holding a basedpython module is given the `__init__.py` it has no `.by` for
#[test]
fn transpiling_a_directory_in_place_writes_the_initializer_of_a_package_without_one() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let inner = dir.path().join("src/app/inner");
    fs::create_dir_all(&inner).unwrap();
    fs::write(inner.join("a.by"), "x = 1\n").unwrap();

    let result = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["transpile", "src"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(
        result.status.success(),
        "by transpile failed:\n{}",
        output_text(&result.stderr)
    );
    for package in ["src/app", "src/app/inner"] {
        assert_eq!(
            fs::read_to_string(dir.path().join(package).join("__init__.py")).ok(),
            Some(String::new()),
            "`{package}` is a package"
        );
    }
    assert!(
        !dir.path().join("src/__init__.py").exists(),
        "a module root is no package"
    );
}

/// a re-stage patches one module into a tree an earlier build wrote, so an edit
/// that calls a helper nothing in that build called still has to find it there
#[test]
fn a_restaged_module_finds_a_helper_the_build_never_used() {
    let dir = runtime_project("shared_runtime_restage");
    build_in(&dir);
    let runtime = fs::read_to_string(
        dir.join("build")
            .join("src")
            .join("app")
            .join("_by_runtime.py"),
    )
    .unwrap();
    assert!(runtime.contains("def _try_cast("));

    fs::write(
        dir.join("src").join("app").join("main.by"),
        "from . import one\n\n\ndef check(x: object) -> str | None:\n    return x cast? str\n\n\ndef main():\n    print(one.dumps({}), check(1))\n",
    )
    .unwrap();
    let restaged = by_command()
        .args(["restage", "build", "src/app/main.by"])
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    let answer = output_text(&restaged.stdout);
    assert!(
        answer.contains("_try_cast") && answer.contains("app._by_runtime"),
        "the re-staged module imports the helper from the tree's copy:\n{answer}\n{}",
        output_text(&restaged.stderr)
    );
}

/// `by check` in `dir`, as the path, relative to `dir`, of each diagnostic it reports
fn checked_paths(dir: &Path, extra: &[&str]) -> Vec<String> {
    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["check", "--output-format", "concise"])
        .args(extra)
        .current_dir(dir)
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    let mut paths: Vec<String> = stdout
        .lines()
        .filter(|line| !line.starts_with("Found ") && !line.trim().is_empty())
        .filter_map(|line| {
            line.split_once(':')
                .map(|(path, _)| path.replace('\\', "/"))
        })
        .collect();
    paths.sort();
    paths
}

/// a project whose one `.by` module and one hand-written `.py` module each assign a `str` to an
/// `int`, so that a copy of either in a build output would be reported again
fn project_with_an_error_in_each_module(name: &str) -> Scratch {
    let dir = Scratch::new(name);
    fs::create_dir_all(dir.join("pkg")).unwrap();
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
    )
    .unwrap();
    fs::write(dir.join("pkg").join("__init__.py"), "").unwrap();
    fs::write(dir.join("pkg").join("main.by"), "x: int = \"by\"\n").unwrap();
    fs::write(dir.join("pkg").join("helper.py"), "y: int = \"py\"\n").unwrap();
    dir
}

/// `by build` in `dir` with `args`, which has to write `pkg/main.py` into `out`
///
/// the build reports the project's type errors and exits non-zero for them, and writes the tree
/// all the same, which is the tree these tests are about
fn build_into(dir: &Path, out: &str, args: &[&str]) {
    let build = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("build")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("failed to spawn by");
    assert!(
        dir.join(out).join("pkg").join("main.py").exists(),
        "by build wrote no tree:\n{}",
        output_text(&build.stderr)
    );
}

#[test]
fn check_does_not_check_the_tree_a_build_wrote() {
    // the build output is a copy of the project: a `.py` for every `.by` and every hand-written
    // `.py` carried over. checked as part of the project, each copy is checked again and every
    // diagnostic is reported twice, once at a path nobody edits — in a project that imports
    // torch that was most of what a check cost
    let dir = project_with_an_error_in_each_module("by_cli_check_skips_build");
    build_into(&dir, "build", &[]);

    assert_eq!(
        checked_paths(&dir, &[]),
        ["pkg/helper.py", "pkg/main.by"],
        "only the sources are checked, not their copies under build/"
    );

    // a tree asked for by name is still checked: naming it is asking for it
    let named = checked_paths(&dir, &["build"]);
    assert!(
        named.iter().any(|path| path.starts_with("build/")),
        "the output named on the command line was not checked: {named:?}"
    );
}

#[test]
fn check_follows_the_build_to_another_directory_and_keeps_a_package_called_build() {
    // the output is recognised by the manifest the build leaves, not by its name: `--out` can
    // write anywhere, and a directory of the author's own that happens to be called `build` is
    // part of the project when the build writes somewhere else
    let dir = project_with_an_error_in_each_module("by_cli_check_skips_out");
    fs::create_dir_all(dir.join("build")).unwrap();
    fs::write(dir.join("build").join("tool.py"), "z: int = \"mine\"\n").unwrap();

    build_into(&dir, "elsewhere", &["--out", "elsewhere"]);

    assert_eq!(
        checked_paths(&dir, &[]),
        ["build/tool.py", "pkg/helper.py", "pkg/main.by"],
        "the sources and the author's own `build/`, and nothing the build wrote"
    );
}

/// what a launcher given `by run`'s runner finds beside it, in a project of `files`: the
/// `_by_sourcemap.py` of the run directory the runner is in, the runner's path as the launcher was
/// handed it, and every python file in the run directory
#[cfg(unix)]
fn run_through_a_launcher_reading_the_map(files: &[(&str, &str)]) -> (String, String, String) {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    for (path, text) in files {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let map = dir.path().join("map");
    let runner = dir.path().join("runner");
    let tree = dir.path().join("tree");
    let launcher = dir.path().join("launcher");
    fs::write(
        &launcher,
        format!(
            "#!/bin/sh\n\
             cp \"$(dirname \"$2\")/_by_sourcemap.py\" '{map}'\n\
             printf '%s' \"$2\" > '{runner}'\n\
             find \"$(dirname \"$2\")\" -name '*.py' > '{tree}'\n\
             exec \"$@\"\n",
            map = map.display(),
            runner = runner.display(),
            tree = tree.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "--launcher"])
        .arg(&launcher)
        .arg("main")
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    (
        fs::read_to_string(&map).expect("the launcher copied the map"),
        fs::read_to_string(&runner).expect("the launcher was handed the runner"),
        fs::read_to_string(&tree).expect("the launcher listed the tree"),
    )
}

/// the map declares the runner as the script the program is started through, so a launcher — a
/// debugger — knows the frames under the program's are not the program's without being told
#[cfg(unix)]
#[test]
fn run_declares_its_runner_as_the_launcher() {
    let (map, runner, _) = run_through_a_launcher_reading_the_map(&[("main.by", "print('ran')\n")]);
    assert!(
        map.lines()
            .any(|line| line == format!("LAUNCHER = \"{runner}\"")),
        "the launcher is the runner the program was started through:\n{map}"
    );
}

/// the map lists every file of by's own python in the run directory — the runner, its plugins,
/// the runtime's helpers, the bootstrap of a python the program starts — so a debugger stepping
/// through only the program's code leaves them out as it leaves out the standard library, without
/// knowing their names
#[cfg(unix)]
#[test]
fn run_declares_by_s_own_python_in_the_tree() {
    let (map, runner, tree) = run_through_a_launcher_reading_the_map(&[
        ("main.by", "import pkg.util\n\nprint(pkg.util.x)\n"),
        ("pkg/__init__.py", ""),
        ("pkg/util.by", "x = 1\n"),
    ]);
    let root = Path::new(&runner)
        .parent()
        .expect("the runner is in the run directory");
    let listed: Vec<&str> = map
        .lines()
        .skip_while(|line| *line != "BY_CODE = [")
        .skip(1)
        .take_while(|line| *line != "]")
        .map(|line| {
            line.trim()
                .strip_prefix('"')
                .and_then(|line| line.strip_suffix("\","))
                .expect("a path as the map spells one")
        })
        .collect();
    let expected: Vec<String> = [
        "_by_collect.py",
        "_by_coverage_plugin.py",
        "_by_django.py",
        "_by_project.py",
        "_by_pytest.py",
        "_by_repl.py",
        "_by_runner.py",
        "_by_runtime.py",
        "_by_sourcemap.py",
        "_by_teamcity.py",
        "boot/_by_boot.py",
        "boot/sitecustomize.py",
    ]
    .iter()
    .map(|file| root.join(file).display().to_string())
    .collect();
    assert_eq!(listed, expected, "{map}");
    for file in &listed {
        assert!(
            tree.lines().any(|line| line == *file),
            "{file} is a file of the run directory:\n{tree}"
        );
    }
    // the transpile of each of the program's modules, which the map names, is the program's
    let transpiles: Vec<&str> = map
        .lines()
        .skip_while(|line| *line != "SOURCEMAP = {")
        .skip(1)
        .take_while(|line| *line != "}")
        .filter_map(|line| line.trim().strip_prefix('"')?.split('"').next())
        .collect();
    assert_eq!(transpiles.len(), 2, "{map}");
    for transpile in transpiles {
        assert!(
            Path::new(transpile).is_file() && !listed.contains(&transpile),
            "{transpile} is the program's:\n{map}"
        );
    }
}

/// write one language server message, framed as the protocol frames it
fn send_lsp(stdin: &mut ChildStdin, message: &serde_json::Value) {
    let body = message.to_string();
    write!(stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).expect("the server's stdin");
    stdin.flush().expect("the server's stdin");
}

/// read one language server message
fn receive_lsp(stdout: &mut BufReader<std::process::ChildStdout>) -> serde_json::Value {
    let mut length = None;
    loop {
        let mut header = String::new();
        stdout.read_line(&mut header).expect("a header");
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some(value) = header.strip_prefix("Content-Length: ") {
            length = Some(value.parse::<usize>().expect("a length"));
        }
    }
    let mut body = vec![0; length.expect("a Content-Length header")];
    std::io::Read::read_exact(stdout, &mut body).expect("the body");
    serde_json::from_slice(&body).expect("a json message")
}

/// `by server` answers `by/commandLine` with the command line of the `by` it is, described from
/// the parser that parses it: a module where `by run` takes one, and the program's arguments after
#[test]
fn the_server_describes_by_s_own_command_line() {
    let dir = tempdir().expect("tempdir");
    let mut child = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("server")
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn by server");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));

    send_lsp(
        &mut stdin,
        &serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"processId": null, "rootUri": null, "capabilities": {}}}),
    );
    let answer = loop {
        let message = receive_lsp(&mut stdout);
        if message["id"] == 1 && message.get("method").is_none() {
            send_lsp(
                &mut stdin,
                &serde_json::json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
            );
            send_lsp(
                &mut stdin,
                &serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "by/commandLine"}),
            );
        } else if message["id"] == 2 && message.get("method").is_none() {
            break message;
        } else if let Some(id) = message
            .get("id")
            .filter(|_| message.get("method").is_some())
        {
            // a request of the server's own, which it waits on before it answers ours
            let result = match message["params"]["items"].as_array() {
                Some(items) => serde_json::Value::Array(vec![serde_json::Value::Null; items.len()]),
                None => serde_json::Value::Null,
            };
            send_lsp(
                &mut stdin,
                &serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result}),
            );
        }
    };
    send_lsp(
        &mut stdin,
        &serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown"}),
    );
    send_lsp(
        &mut stdin,
        &serde_json::json!({"jsonrpc": "2.0", "method": "exit"}),
    );
    drop(stdin);
    let _ = child.wait();

    let by = &answer["result"];
    assert_eq!(by["name"], "by", "{answer}");
    let run = by["subcommands"]
        .as_array()
        .and_then(|commands| commands.iter().find(|command| command["name"] == "run"))
        .unwrap_or_else(|| panic!("no `run`:\n{answer}"));
    assert_eq!(run["positionals"][0]["value"]["kind"], "module", "{run}");
    assert_eq!(run["positionals"][1]["trailing"], true, "{run}");
    let python = run["options"]
        .as_array()
        .and_then(|options| options.iter().find(|option| option["long"] == "python"))
        .unwrap_or_else(|| panic!("no `--python`:\n{run}"));
    assert_eq!(python["value"]["kind"], "path", "{python}");
}

/// a `by server` spoken to over its standard streams, with what it says read on a thread of its
/// own so that a test gives up on a server that says nothing rather than waiting forever
struct LspServer {
    child: Child,
    stdin: ChildStdin,
    messages: std::sync::mpsc::Receiver<serde_json::Value>,
    next_id: i64,
    /// each notification received, by its method, and each answer, as `answer`, in the order they
    /// came
    heard: Vec<String>,
}

impl LspServer {
    /// a server started in `dir`, initialized with `dir` as its one workspace folder, keeping
    /// its run cache in `cache`
    fn start(dir: &Path, cache: &Path) -> Self {
        let mut child = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .envs(cache_home(cache))
            .arg("server")
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("failed to spawn by server");
        let stdin = child.stdin.take().expect("stdin");
        let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let (sender, messages) = std::sync::mpsc::channel();
        std::thread::spawn(
            move || {
                while sender.send(receive_lsp(&mut stdout)).is_ok() {}
            },
        );
        let mut server = LspServer {
            child,
            stdin,
            messages,
            next_id: 0,
            heard: Vec::new(),
        };
        let root = format!("file://{}", dunce::canonicalize(dir).unwrap().display());
        server.request(
            "initialize",
            &serde_json::json!({
                "processId": null,
                "rootUri": root,
                "workspaceFolders": [{"uri": root, "name": "project"}],
                "capabilities": {},
            }),
        );
        send_lsp(
            &mut server.stdin,
            &serde_json::json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
        );
        server
    }

    /// the server's answer to `method` with `params`: its result, or the error it answered with
    fn request(&mut self, method: &str, params: &serde_json::Value) -> serde_json::Value {
        self.next_id += 1;
        let id = self.next_id;
        send_lsp(
            &mut self.stdin,
            &serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        );
        loop {
            let message = self
                .messages
                .recv_timeout(Duration::from_mins(2))
                .unwrap_or_else(|_| panic!("no answer to `{method}`"));
            match (message.get("id"), message.get("method")) {
                (Some(answered), None) if *answered == id => {
                    self.heard.push("answer".to_owned());
                    return message
                        .get("result")
                        .or_else(|| message.get("error"))
                        .cloned()
                        .unwrap_or_default();
                }
                // a request of the server's own, which it waits on before it answers ours
                (Some(request), Some(_)) => {
                    let result = match message["params"]["items"].as_array() {
                        Some(items) => {
                            serde_json::Value::Array(vec![serde_json::Value::Null; items.len()])
                        }
                        None => serde_json::Value::Null,
                    };
                    let request = request.clone();
                    send_lsp(
                        &mut self.stdin,
                        &serde_json::json!({"jsonrpc": "2.0", "id": request, "result": result}),
                    );
                }
                (None, Some(notification)) => {
                    self.heard
                        .push(notification.as_str().unwrap_or_default().to_owned());
                }
                _ => {}
            }
        }
    }

    /// sends the notification `method` with `params`
    fn notify(&mut self, method: &str, params: &serde_json::Value) {
        send_lsp(
            &mut self.stdin,
            &serde_json::json!({"jsonrpc": "2.0", "method": method, "params": params}),
        );
    }

    /// `by/testItems` for `params`, asked again until no collection is coming
    fn settled_test_items(&mut self, params: &serde_json::Value) -> serde_json::Value {
        let started = Instant::now();
        loop {
            let answer = self.request("by/testItems", params);
            if answer["collecting"] != serde_json::json!(true) {
                return answer;
            }
            assert!(
                started.elapsed() < Duration::from_mins(3),
                "the collection never came: {answer:#}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn shutdown(mut self) {
        self.request("shutdown", &serde_json::Value::Null);
        send_lsp(
            &mut self.stdin,
            &serde_json::json!({"jsonrpc": "2.0", "method": "exit"}),
        );
        drop(self.stdin);
        let _ = self.child.wait();
    }
}

/// the pytest node id of each test and case of `answer`, as `<file relative to dir>::<id>`, and an
/// error as `<file>::<error NAME>`, in order
fn collected_ids(dir: &Path, answer: &serde_json::Value) -> Vec<String> {
    fn walk(items: &serde_json::Value, file: &str, out: &mut Vec<String>) {
        for item in items.as_array().into_iter().flatten() {
            let children = item["children"].as_array().map_or(0, Vec::len);
            match item["kind"].as_str() {
                Some("error") => out.push(format!("{file}::<error {}>", item["name"])),
                Some("function" | "case") if children == 0 => {
                    out.push(format!(
                        "{file}::{}",
                        item["id"].as_str().unwrap_or_default()
                    ));
                }
                _ => {}
            }
            walk(&item["children"], file, out);
        }
    }
    let root = format!("file://{}/", dunce::canonicalize(dir).unwrap().display());
    let mut out = Vec::new();
    for file in answer["files"].as_array().into_iter().flatten() {
        let uri = file["uri"].as_str().unwrap_or_default();
        walk(
            &file["tests"],
            uri.strip_prefix(&root).unwrap_or(uri),
            &mut out,
        );
    }
    out
}

/// a project checked against and collected on `python`, whose pyproject has `pytest` as the
/// `[tool.pytest.ini_options]` it gives pytest
fn collection_project(dir: &Path, python: &str, pytest: &str) {
    let executable = Command::new(python)
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .expect("python runs");
    let executable = output_text(&executable.stdout).trim().to_owned();
    fs::write(
        dir.join("pyproject.toml"),
        format!(
            "[tool.ty]\n\n[tool.basedpython.environment]\npython = {executable:?}\n\n\
             [tool.pytest.ini_options]\n{pytest}"
        ),
    )
    .unwrap();
    fs::create_dir_all(dir.join("tests")).unwrap();
}

/// in pytest's own collection, the default, `by/testItems` lists what `by run pytest
/// --collect-only` collects, in its order: the cases a `pytest_generate_tests` hook makes, which
/// no static reading sees, and none of the tests a `pytest_collection_modifyitems` hook deselects,
/// a `.by` test module under its own path, and a module that fails to import as an error at the
/// line it failed at. nothing is written into the project
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn the_server_lists_the_tests_pytest_collects() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    collection_project(
        dir.path(),
        &python,
        "python_functions = [\"test_*\", \"check_*\"]\n",
    );
    fs::write(
        dir.path().join("conftest.py"),
        "def pytest_generate_tests(metafunc):\n    \
             if \"n\" in metafunc.fixturenames:\n        \
                 metafunc.parametrize(\"n\", [1, 2], ids=[\"one\", \"two\"])\n\n\n\
         def pytest_collection_modifyitems(config, items):\n    \
             deselected = [item for item in items if item.name == \"test_deselected\"]\n    \
             config.hook.pytest_deselected(items=deselected)\n    \
             items[:] = [item for item in items if item not in deselected]\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/test_a.by"),
        "def test_plain():\n    let x = 1\n    assert x == 1\n\n\n\
         def test_deselected():\n    pass\n\n\n\
         def check_named():\n    pass\n\n\n\
         class TestGroup:\n    def test_method(self):\n        pass\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/test_gen.py"),
        "def test_generated(n):\n    assert n\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/test_broken.py"),
        "\nimport missing_module_of_the_collection_test\n\n\ndef test_never():\n    pass\n",
    )
    .unwrap();

    let mut server = LspServer::start(dir.path(), cache.path());
    let answer = server.settled_test_items(&serde_json::json!({}));
    let read = server.request(
        "by/testItems",
        &serde_json::json!({"uri": format!("file://{}", dunce::canonicalize(dir.path().join("tests/test_gen.py")).unwrap().display()), "testCollection": "static"}),
    );
    server.shutdown();
    // the collection writes nothing into the project. `by run pytest` below writes bytecode
    // where python writes it, as pytest run on its own does
    assert!(!dir.path().join(".pytest_cache").exists());
    assert!(!dir.path().join("tests/__pycache__").exists());

    assert_eq!(
        collected_ids(dir.path(), &answer),
        [
            "tests/test_a.by::test_plain",
            "tests/test_a.by::check_named",
            "tests/test_a.by::TestGroup::test_method",
            "tests/test_gen.py::test_generated[one]",
            "tests/test_gen.py::test_generated[two]",
            "tests/test_broken.py::<error \"test_broken.py\">",
        ],
        "{answer:#}"
    );
    let collect_only = in_place(dir.path(), cache.path())
        .args(["pytest", "--collect-only", "-q", "-p", "no:cacheprovider"])
        .output()
        .expect("failed to spawn by");
    let pytest_ids: Vec<String> = output_text(&collect_only.stdout)
        .lines()
        .filter(|line| line.contains("::"))
        .map(str::to_owned)
        .collect();
    let listed: Vec<String> = collected_ids(dir.path(), &answer)
        .into_iter()
        .filter(|id| !id.contains("<error"))
        .collect();
    assert_eq!(listed, pytest_ids);

    let files = answer["files"].as_array().expect("files");
    assert!(
        files.iter().all(|file| file["source"] == "pytest"),
        "{answer:#}"
    );
    let broken = files
        .iter()
        .find(|file| {
            file["uri"]
                .as_str()
                .is_some_and(|uri| uri.ends_with("test_broken.py"))
        })
        .expect("the module that failed to import");
    let error = &broken["tests"][0];
    assert_eq!(error["range"]["start"]["line"], 1, "{error:#}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| message.contains("missing_module_of_the_collection_test")),
        "{error:#}"
    );
    // the text alone says nothing of the cases the hook makes
    assert_eq!(read["files"][0]["source"], "static", "{read:#}");
    assert_eq!(
        read["files"][0]["tests"][0]["children"],
        serde_json::json!([])
    );
}

/// when the interpreter cannot import pytest, every file's tests are read from the text, and the
/// answer says why; what stops pytest before it collects anything is an error of the answer's own
#[test]
fn the_server_says_why_pytest_cannot_collect() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let venv = dir.path().join("venv");
    let created = Command::new(&python)
        .args(["-m", "venv", "--without-pip"])
        .arg(&venv)
        .output()
        .expect("failed to spawn python");
    assert!(created.status.success(), "{}", output_text(&created.stderr));
    let interpreter = venv.join(if cfg!(windows) {
        "Scripts/python.exe"
    } else {
        "bin/python"
    });
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();
    collection_project(&project, &interpreter.display().to_string(), "");
    fs::write(project.join("tests/test_a.py"), "def test_a():\n    pass\n").unwrap();

    let mut server = LspServer::start(&project, cache.path());
    let answer = server.settled_test_items(&serde_json::json!({}));
    server.shutdown();
    assert!(
        answer["collectionUnavailable"]
            .as_str()
            .is_some_and(|reason| reason.starts_with("pytest cannot be imported")),
        "{answer:#}"
    );
    assert_eq!(answer["files"][0]["source"], "static", "{answer:#}");
    assert_eq!(answer["files"][0]["tests"][0]["id"], "test_a", "{answer:#}");
}

/// pytest collects as `by run pytest` runs: an error `by check` reports in a `.py` module stops
/// neither, and one in a `.by` module stops both, which the answer says
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn the_server_collects_what_by_run_runs() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    for (file, text, runs) in [
        (
            "tests/test_py.py",
            "x: int = \"not an int\"\n\n\ndef test_py():\n    pass\n",
            true,
        ),
        (
            "tests/test_by.by",
            "let x: int = \"not an int\"\n\n\ndef test_by():\n    pass\n",
            false,
        ),
    ] {
        let dir = tempdir().expect("tempdir");
        let cache = tempdir().expect("tempdir");
        collection_project(dir.path(), &python, "");
        fs::write(dir.path().join(file), text).unwrap();
        let checked = by_command()
            .arg("check")
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by");
        assert_eq!(checked.status.code(), Some(1), "{file}");
        let ran = in_place(dir.path(), cache.path())
            .args(["pytest", "-q", "-p", "no:cacheprovider"])
            .output()
            .expect("failed to spawn by");

        let mut server = LspServer::start(dir.path(), cache.path());
        let answer = server.settled_test_items(&serde_json::json!({}));
        server.shutdown();
        if runs {
            assert!(ran.status.success(), "{}", output_text(&ran.stderr));
            assert_eq!(answer.get("collectionUnavailable"), None, "{answer:#}");
            assert_eq!(answer["files"][0]["source"], "pytest", "{answer:#}");
        } else {
            assert!(!ran.status.success());
            assert!(
                answer["collectionUnavailable"]
                    .as_str()
                    .is_some_and(|reason| reason.starts_with("a `.by` module of the project")),
                "{answer:#}"
            );
            assert_eq!(answer["files"][0]["source"], "static", "{answer:#}");
        }
    }
}

/// nothing is sent about the tests before the first answer, which is put together from the
/// collection that finished while the files of the project were read: here a project of many
/// modules, which pytest does not collect from and the server reads
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn the_server_answers_first_from_the_collection_that_finished_meanwhile() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    collection_project(dir.path(), &python, "testpaths = [\"tests\"]\n");
    fs::write(
        dir.path().join("tests/test_a.py"),
        "def test_a():\n    pass\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("pkg")).unwrap();
    let module = "import pytest\n\n\n\
                  @pytest.mark.parametrize(\"a\", [1, 2, 3])\n\
                  def test_f(a):\n    \
                      assert a\n";
    for index in 0..1500 {
        fs::write(dir.path().join(format!("pkg/m{index}.py")), module).unwrap();
    }

    let mut server = LspServer::start(dir.path(), cache.path());
    let first = server.request("by/testItems", &serde_json::json!({}));
    let heard = server.heard.clone();
    server.shutdown();
    let answered = heard.iter().position(|heard| heard == "answer");
    let told = heard
        .iter()
        .position(|heard| heard == "by/testItemsChanged");
    assert!(
        told.is_none_or(|told| answered.is_some_and(|answered| told > answered)),
        "{heard:?}"
    );
    assert_eq!(first["collecting"], false, "{first:#}");
    assert_eq!(
        collected_ids(dir.path(), &first),
        ["tests/test_a.py::test_a"],
        "{first:#}"
    );
    assert_eq!(first["files"][0]["source"], "pytest", "{first:#}");
}

/// each case of `items` and of their children, by its id, with the text of `lines` at its range
fn placed_cases(
    items: &serde_json::Value,
    lines: &[&str],
    placed: &mut Vec<(String, Option<String>)>,
) {
    for item in items.as_array().into_iter().flatten() {
        if item["kind"] == "case" {
            let range = &item["range"];
            let at = range["start"]["line"].as_u64().map(|line| {
                let line = lines[usize::try_from(line).unwrap()];
                let start = usize::try_from(range["start"]["character"].as_u64().unwrap()).unwrap();
                let end = usize::try_from(range["end"]["character"].as_u64().unwrap()).unwrap();
                line[start..end].to_owned()
            });
            placed.push((item["id"].as_str().unwrap_or_default().to_owned(), at));
        }
        placed_cases(&item["children"], lines, placed);
    }
}

/// each case of a test a `parametrize` mark parametrizes is at the parameter set it came from,
/// under a `pytest_generate_tests` hook that leaves that test as it is: the set of the mark pytest
/// parametrized with, wherever that is written, a class's, a module's, a base class's, the class's
/// whose test another class takes, or the one a `pytestmark` written later holds. a case is at none
/// where a hook parametrizes its test too, gives it a mark of its own, or changes the sets of its
/// mark in place, and where the call at the place python says made the mark is not given the
/// mark's own arguments, as a call of a `functools.partial` of it, of `operator.call` or of the
/// unbound `MarkDecorator.__call__` is not, or is no call of the mark at all, as one of `next` is
/// whose `map` called the mark
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn the_server_places_a_case_at_the_parameter_set_it_came_from() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    collection_project(dir.path(), &python, "");
    fs::write(
        dir.path().join("conftest.py"),
        "import pytest\n\n\n\
         @pytest.hookimpl(tryfirst=True)\n\
         def pytest_generate_tests(metafunc):\n    \
             for mark in metafunc.definition.iter_markers(\"parametrize\"):\n        \
                 if \"slow\" in mark.args[1]:\n            \
                     mark.args[1].remove(\"slow\")\n    \
             if \"n\" in metafunc.fixturenames:\n        \
                 metafunc.parametrize(\"n\", [1, 2])\n    \
             if metafunc.function.__name__ == \"test_marked\":\n        \
                 metafunc.definition.add_marker(pytest.mark.parametrize(\"q\", [7]))\n",
    )
    .unwrap();
    let text = "import functools\nimport operator\n\nimport pytest\n\n\n\
                @pytest.mark.parametrize(\n    \"a,b\",\n    [\n        (1, 2),\n        (2, 3),\n    ],\n)\n\
                def test_eq(a, b):\n    assert a < b\n\n\n\
                @pytest.mark.parametrize(\"a\", [1])\n\
                def test_both(a, n):\n    pass\n\n\n\
                def test_marked(q):\n    pass\n\n\n\
                @pytest.mark.parametrize(\"s\", [\"slow\", \"fast\"])\n\
                def test_filtered(s):\n    pass\n\n\n\
                @pytest.mark.parametrize(\"c\", [10, 20])\n\
                class TestClass:\n    def test_c(self, c):\n        pass\n\n\n\
                @pytest.mark.parametrize(\"c\", [30])\n\
                class TestTakes:\n    test_c = TestClass.test_c\n\n\n\
                @pytest.mark.parametrize(\"i\", [5, 6])\n\
                class Base:\n    pass\n\n\n\
                class TestInherits(Base):\n    def test_i(self, i):\n        pass\n\n\n\
                @pytest.mark.parametrize(\"r\", [1, 2])\n\
                def test_replaced(r):\n    pass\n\n\n\
                test_replaced.pytestmark = [pytest.mark.parametrize(\"r\", [9])]\n\n\n\
                px = functools.partial(pytest.mark.parametrize, \"p\")\n\n\n\
                @px([7, 8])\n\
                def test_partial(p):\n    pass\n\n\n\
                @operator.call(pytest.mark.parametrize, [\"o\"], [[1], [2]])\n\
                def test_called(o):\n    pass\n\n\n\
                @pytest.MarkDecorator.__call__(pytest.mark.parametrize, [\"u\"], [[4], [5]])\n\
                def test_unbound(u):\n    pass\n\n\n\
                mw = next(map(pytest.mark.parametrize, [\"w\"], [[1, 2]]), [9, 8])\n\n\n\
                @mw\n\
                def test_mapped(w):\n    pass\n";
    fs::write(dir.path().join("tests/test_p.py"), text).unwrap();
    let module = "import pytest\n\n\
                  pytestmark = pytest.mark.parametrize(\"m\", [\"x\", \"y\"])\n\n\n\
                  def test_m(m):\n    pass\n";
    fs::write(dir.path().join("tests/test_q.py"), module).unwrap();

    let mut server = LspServer::start(dir.path(), cache.path());
    let answer = server.settled_test_items(&serde_json::json!({}));
    server.shutdown();
    let mut placed = Vec::new();
    for file in answer["files"].as_array().into_iter().flatten() {
        let uri = file["uri"].as_str().unwrap_or_default();
        let lines: Vec<&str> = if uri.ends_with("test_q.py") {
            module.lines().collect()
        } else {
            text.lines().collect()
        };
        placed_cases(&file["tests"], &lines, &mut placed);
    }
    let at = |id: &str, text: Option<&str>| (id.to_owned(), text.map(str::to_owned));
    assert_eq!(
        placed,
        [
            at("test_eq[1-2]", Some("(1, 2)")),
            at("test_eq[2-3]", Some("(2, 3)")),
            at("test_both[1-1]", None),
            at("test_both[2-1]", None),
            at("test_marked[7]", None),
            at("test_filtered[fast]", None),
            at("TestClass::test_c[10]", Some("10")),
            at("TestClass::test_c[20]", Some("20")),
            at("TestTakes::test_c[30]", Some("30")),
            at("TestInherits::test_i[5]", Some("5")),
            at("TestInherits::test_i[6]", Some("6")),
            at("test_replaced[9]", Some("9")),
            at("test_partial[7]", None),
            at("test_partial[8]", None),
            at("test_called[1]", None),
            at("test_called[2]", None),
            at("test_unbound[4]", None),
            at("test_unbound[5]", None),
            at("test_mapped[1]", None),
            at("test_mapped[2]", None),
            at("test_m[x]", Some("\"x\"")),
            at("test_m[y]", Some("\"y\"")),
        ],
        "{answer:#}"
    );
}

/// an error pytest raises as it applies a `parametrize` mark, as of a name the test takes no
/// argument for or an `indirect` name the mark does not parametrize, is at the call that made the
/// mark, a test's or a class's, the one of a test's marks pytest was applying, where the call is in
/// the file that failed and the text is what pytest collected from, on python 3.11 or later,
/// which says where in a file the code it runs is. a mark made in another file, and a file with
/// an unsaved edit, have the error at no place, and an error the project's code raises as pytest
/// reads the parameter sets, as a generator of them does, is at the line it was raised at
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn the_server_places_an_error_of_a_parametrize_mark_at_the_mark() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let says_where = Command::new(&python)
        .args(["-c", "import sys; print(sys.version_info >= (3, 11))"])
        .output()
        .is_ok_and(|output| output_text(&output.stdout).trim() == "True");
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    collection_project(dir.path(), &python, "");
    let test = "import pytest\n\n\n@pytest.mark.parametrize(\"x\", [1])\ndef test_c():\n    pass\n";
    let class = "import pytest\n\n\n@pytest.mark.parametrize(\"y\", range(2))\n\
                 class TestK:\n    def test_k(self):\n        pass\n";
    for (path, text) in [
        ("tests/test_noarg.py", test),
        ("tests/test_class.py", class),
        (
            "tests/test_stacked.py",
            "import pytest\n\n\n@pytest.mark.parametrize(\"s\", [1])\n\
             @pytest.mark.parametrize(\"t\", [2])\ndef test_s(s):\n    pass\n",
        ),
        (
            "tests/test_indirect.py",
            "import pytest\n\n\n@pytest.mark.parametrize(\"i\", [1], indirect=[\"j\"])\n\
             def test_i(i):\n    pass\n",
        ),
        (
            "tests/test_generated.py",
            "import pytest\n\n\ndef sets():\n    raise RuntimeError(\"the sets fail\")\n    \
             yield 1\n\n\n@pytest.mark.parametrize(\"g\", sets())\ndef test_g(g):\n    pass\n",
        ),
        (
            "tests/marks.py",
            "import pytest\n\nm = pytest.mark.parametrize(\"z\", [1])\n",
        ),
        (
            "tests/test_other.py",
            "from marks import m\n\n\n@m\ndef test_z():\n    pass\n",
        ),
    ] {
        fs::write(dir.path().join(path), text).unwrap();
    }

    let mut server = LspServer::start(dir.path(), cache.path());
    let answer = server.settled_test_items(&serde_json::json!({}));
    let error = |answer: &serde_json::Value, name: &str| {
        answer["files"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|file| file["uri"].as_str().is_some_and(|uri| uri.ends_with(name)))
            .map(|file| file["tests"][0].clone())
            .unwrap_or_default()
    };
    let mark = |line: u64, end: u64| {
        says_where.then(|| {
            serde_json::json!({
                "start": {"line": line, "character": 1},
                "end": {"line": line, "character": end},
            })
        })
    };
    let raised = serde_json::json!({
        "start": {"line": 4, "character": 0},
        "end": {"line": 5, "character": 0},
    });
    for (name, said, range) in [
        (
            "tests/test_noarg.py",
            "function uses no argument 'x'",
            mark(3, 34),
        ),
        (
            "tests/test_class.py",
            "function uses no argument 'y'",
            mark(3, 39),
        ),
        (
            "tests/test_stacked.py",
            "function uses no argument 't'",
            mark(4, 34),
        ),
        (
            "tests/test_indirect.py",
            "indirect fixture 'j' doesn't exist",
            mark(3, 50),
        ),
        ("tests/test_other.py", "function uses no argument 'z'", None),
        (
            "tests/test_generated.py",
            "RuntimeError: the sets fail",
            Some(raised),
        ),
    ] {
        let error = error(&answer, name);
        assert_eq!(error["kind"], "error", "{name}: {answer:#}");
        assert!(
            error["summary"]
                .as_str()
                .is_some_and(|summary| summary.ends_with(said)),
            "{name}: {answer:#}"
        );
        assert_eq!(error.get("range"), range.as_ref(), "{name}: {answer:#}");
        assert_eq!(
            error.get("selectionRange"),
            range.as_ref(),
            "{name}: {answer:#}"
        );
    }

    let path = dunce::canonicalize(dir.path().join("tests/test_noarg.py")).unwrap();
    let uri = format!("file://{}", path.display());
    server.notify(
        "textDocument/didOpen",
        &serde_json::json!({"textDocument": {
            "uri": uri,
            "languageId": "python",
            "version": 1,
            "text": format!("\n{test}"),
        }}),
    );
    let edited = server.settled_test_items(&serde_json::json!({"uri": uri}));
    server.shutdown();
    let file = &edited["files"][0];
    assert_eq!(file["unsaved"], true, "{edited:#}");
    assert_eq!(file["tests"][0]["kind"], "error", "{edited:#}");
    assert_eq!(file["tests"][0].get("range"), None, "{edited:#}");
}

/// what stops pytest before it collects anything, an option of `addopts` it does not take, a
/// `conftest` that fails to import, or a `pytest_configure` that raises a usage error or exits,
/// leaves the collection unavailable: every file's tests are read from the text, and the answer
/// says why, pytest's error first, whatever pytest writes before it
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn says_what_stopped_pytest(pytest: &str, conftest: Option<&str>, reason: &str) {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    collection_project(dir.path(), &python, pytest);
    if let Some(conftest) = conftest {
        fs::write(dir.path().join("conftest.py"), conftest).unwrap();
    }
    fs::write(
        dir.path().join("tests/test_a.py"),
        "def test_a():\n    pass\n",
    )
    .unwrap();

    let mut server = LspServer::start(dir.path(), cache.path());
    let answer = server.settled_test_items(&serde_json::json!({}));
    server.shutdown();
    assert!(
        answer["collectionUnavailable"]
            .as_str()
            .is_some_and(|unavailable| unavailable.starts_with(reason)),
        "{answer:#}"
    );
    assert_eq!(answer["errors"], serde_json::json!([]), "{answer:#}");
    assert_eq!(
        collected_ids(dir.path(), &answer),
        ["tests/test_a.py::test_a"],
        "{answer:#}"
    );
    assert_eq!(answer["files"][0]["source"], "static", "{answer:#}");
}

#[test]
fn the_server_says_an_option_pytest_does_not_take_stopped_it() {
    says_what_stopped_pytest(
        "addopts = \"--no-such-option-of-the-collection-test\"\n",
        None,
        "pytest stopped before it collected anything: unrecognized arguments: \
         --no-such-option-of-the-collection-test",
    );
}

#[test]
fn the_server_says_a_conftest_that_fails_to_import_stopped_pytest() {
    says_what_stopped_pytest(
        "",
        Some("\nimport missing_module_of_the_collection_test\n"),
        "pytest stopped before it collected anything: ImportError while loading conftest",
    );
}

#[test]
fn the_server_says_a_usage_error_stopped_pytest() {
    says_what_stopped_pytest(
        "",
        Some(
            "import pytest\n\n\n\
             def pytest_configure(config):\n    \
                 raise pytest.UsageError(\"a usage error of the collection test\")\n",
        ),
        "pytest stopped before it collected anything: a usage error of the collection test",
    );
}

#[test]
fn the_server_says_an_exit_stopped_pytest() {
    says_what_stopped_pytest(
        "",
        Some(
            "import pytest\n\n\n\
             def pytest_configure(config):\n    \
                 pytest.exit(\"the collection test exits\")\n",
        ),
        "pytest stopped before it collected anything: Exit: the collection test exits",
    );
}

#[test]
fn the_server_says_an_error_of_pytest_configure_stopped_pytest() {
    says_what_stopped_pytest(
        "",
        Some(
            "def pytest_configure(config):\n    \
                 raise RuntimeError(\"the collection test fails\")\n",
        ),
        "pytest stopped before it collected anything: RuntimeError: the collection test fails",
    );
}

#[test]
fn the_server_says_pytest_collected_nothing() {
    says_what_stopped_pytest(
        "addopts = \"--markers\"\n",
        None,
        "pytest collected nothing, ending with exit code 0",
    );
}

/// what pytest raises once it has collected, a `-k` it cannot read or a configuration
/// `--strict-config` refuses, is an error of the answer's own, beside what pytest collected, and
/// what collects without the hook, as `--fixtures` does, is pytest's collection still
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn lists_what_pytest_collected_before_it_stopped(pytest: &str, error: Option<&str>) {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    collection_project(dir.path(), &python, pytest);
    fs::write(
        dir.path().join("tests/test_a.py"),
        "def test_a():\n    pass\n",
    )
    .unwrap();

    let mut server = LspServer::start(dir.path(), cache.path());
    let answer = server.settled_test_items(&serde_json::json!({}));
    server.shutdown();
    assert_eq!(answer.get("collectionUnavailable"), None, "{answer:#}");
    assert_eq!(answer["files"][0]["source"], "pytest", "{answer:#}");
    assert_eq!(
        collected_ids(dir.path(), &answer),
        ["tests/test_a.py::test_a"],
        "{answer:#}"
    );
    let errors: Vec<&str> = answer["errors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|error| error["message"].as_str())
        .collect();
    match error {
        Some(error) => assert!(
            errors.len() == 1 && errors[0].starts_with(error),
            "{answer:#}"
        ),
        None => assert!(errors.is_empty(), "{answer:#}"),
    }
}

#[test]
fn the_server_lists_what_pytest_collected_before_a_k_it_cannot_read() {
    lists_what_pytest_collected_before_it_stopped(
        "addopts = \"-k 'foo and'\"\n",
        Some("Wrong expression passed to '-k'"),
    );
}

#[test]
fn the_server_lists_what_pytest_collected_before_strict_config_refused_it() {
    lists_what_pytest_collected_before_it_stopped(
        "addopts = \"--strict-config\"\nno_such_key_of_the_collection_test = 1\n",
        Some("Unknown config option: no_such_key_of_the_collection_test"),
    );
}

#[test]
fn the_server_lists_what_pytest_collects_without_the_hook() {
    lists_what_pytest_collected_before_it_stopped("addopts = \"--fixtures\"\n", None);
}

/// an error's `summary` is pytest's own line of it: what pytest's short test summary shows of its
/// report, or for a module that fails to import or to compile, or an error that is a
/// `SyntaxError`, the line python writes the error as, which pytest's report ends with, without
/// the error's notes. a module that skips outside a test, a module pytest imports as another of
/// the same name, a collector that gives its own report or raises its own `CollectError`, and a
/// report a plugin replaces, have none. the `message` is pytest's report, with no frame of by's
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn the_server_summarises_an_error_as_pytest_does() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    collection_project(dir.path(), &python, "");
    fs::write(
        dir.path().join("conftest.py"),
        "import pytest\n\n\n\
         class OwnReport(pytest.Module):\n    \
             def repr_failure(self, excinfo):\n        \
                 return \"the summary test's own report\"\n\n\n\
         class OwnCollectError(pytest.Module):\n    \
             def collect(self):\n        \
                 raise self.CollectError(\"the summary test's collector failed\") from \
                     ImportError(\"not pytest's import\")\n\n\n\
         def pytest_pycollect_makemodule(module_path, parent):\n    \
             if module_path.name == \"test_own.py\":\n        \
                 return OwnReport.from_parent(parent, path=module_path)\n    \
             if module_path.name == \"test_collector.py\":\n        \
                 return OwnCollectError.from_parent(parent, path=module_path)\n\n\n\
         @pytest.hookimpl(wrapper=True)\n\
         def pytest_make_collect_report(collector):\n    \
             report = yield\n    \
             if report.failed and collector.path.name == \"test_replaced.py\":\n        \
                 report.longrepr = \"the summary test's plugin report\"\n    \
             return report\n",
    )
    .unwrap();
    for (path, text) in [
        (
            "tests/test_import.py",
            "import missing_module_of_the_summary_test\n",
        ),
        (
            "tests/test_import_lines.py",
            "raise ImportError(\"the first line\\nthe second line\")\n",
        ),
        (
            "tests/test_import_break.py",
            "raise ImportError(\"\\nafter a line break\")\n",
        ),
        (
            "tests/test_notes.py",
            "error = ImportError(\"noted\")\nerror.add_note(\"a note\")\nraise error\n",
        ),
        ("tests/test_syntax.py", "def test_x(:\n    pass\n"),
        (
            "tests/test_skip.py",
            "import pytest\n\npytest.skip(\"the summary test skips\")\n",
        ),
        (
            "tests/test_replaced.py",
            "import missing_module_of_the_plugin\n",
        ),
        ("tests/test_collector.py", "def test_c():\n    pass\n"),
        (
            "tests/test_own.py",
            "raise ValueError(\"reported by the collector\")\n",
        ),
        (
            "tests/test_fail.py",
            "import pytest\n\n\n\
             @pytest.mark.parametrize(\"unregistered\", [1])\n\
             def test_c():\n    pass\n",
        ),
        (
            "tests/test_raise.py",
            "raise ValueError(\"the first line\\nthe second line\")\n",
        ),
        ("tests/sub/conftest.py", "x = (\n"),
        ("tests/sub/test_sub.py", "def test_sub():\n    pass\n"),
        ("a/test_same.py", "def test_a():\n    pass\n"),
        ("b/test_same.py", "def test_b():\n    pass\n"),
    ] {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    let mut server = LspServer::start(dir.path(), cache.path());
    let answer = server.settled_test_items(&serde_json::json!({}));
    server.shutdown();
    let error = |name: &str| {
        answer["files"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|file| file["uri"].as_str().is_some_and(|uri| uri.ends_with(name)))
            .map(|file| file["tests"][0].clone())
            .unwrap_or_default()
    };
    assert_eq!(
        error("tests/test_import.py")["summary"],
        "ModuleNotFoundError: No module named 'missing_module_of_the_summary_test'",
        "{answer:#}"
    );
    assert_eq!(
        error("tests/test_import_lines.py")["summary"],
        "ImportError: the first line",
        "{answer:#}"
    );
    assert_eq!(
        error("tests/test_notes.py")["summary"],
        "ImportError: noted",
        "{answer:#}"
    );
    assert!(
        error("tests/test_syntax.py")["summary"]
            .as_str()
            .is_some_and(|summary| summary.starts_with("SyntaxError: ")),
        "{answer:#}"
    );
    for (name, message) in [
        ("tests/test_import_break.py", None),
        ("tests/test_skip.py", None),
        ("b/test_same.py", None),
        (
            "tests/test_replaced.py",
            Some("the summary test's plugin report"),
        ),
        (
            "tests/test_collector.py",
            Some("the summary test's collector failed"),
        ),
        ("tests/test_own.py", Some("the summary test's own report")),
    ] {
        let error = error(name);
        assert_eq!(error["kind"], "error", "{name}: {answer:#}");
        assert_eq!(error.get("summary"), None, "{name}: {answer:#}");
        if let Some(message) = message {
            assert_eq!(error["message"], message, "{name}: {answer:#}");
        }
    }
    assert!(
        error("tests/test_fail.py")["summary"]
            .as_str()
            .is_some_and(|summary| {
                summary.starts_with("Failed: In ")
                    && summary.ends_with("function uses no argument 'unregistered'")
            }),
        "{answer:#}"
    );
    assert_eq!(
        error("tests/test_raise.py")["summary"],
        "ValueError: the first line",
        "{answer:#}"
    );
    // pytest 8.0 reports a `conftest` that fails to import as its directory's error, and later
    // pytest as the `conftest`'s
    let conftest = match error("tests/sub/conftest.py") {
        serde_json::Value::Null => answer["errors"][0].clone(),
        conftest => conftest,
    };
    assert!(
        conftest["summary"]
            .as_str()
            .is_some_and(|summary| summary.starts_with("SyntaxError: ")),
        "{answer:#}"
    );
    // as pytest alone reports them, without a frame of by's plugin, which imports a test module
    assert!(
        error("tests/test_import.py")["message"]
            .as_str()
            .is_some_and(|message| message.contains("missing_module_of_the_summary_test")),
        "{answer:#}"
    );
    assert!(!answer.to_string().contains("_by_pytest.py"), "{answer:#}");
}

/// under `--fulltrace` pytest reports a module that fails to import with the traceback of the
/// error it raised of it, and its summary is still the line python writes the error it failed on
/// as
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn the_server_summarises_a_module_that_fails_to_import_under_fulltrace() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    collection_project(dir.path(), &python, "addopts = \"--fulltrace\"\n");
    for (path, text) in [
        (
            "tests/test_import.py",
            "import missing_module_of_the_summary_test\n",
        ),
        ("tests/test_syntax.py", "def test_x(:\n    pass\n"),
        (
            "tests/test_skip.py",
            "import pytest\n\npytest.skip(\"the summary test skips\")\n",
        ),
    ] {
        fs::write(dir.path().join(path), text).unwrap();
    }

    let mut server = LspServer::start(dir.path(), cache.path());
    let answer = server.settled_test_items(&serde_json::json!({}));
    server.shutdown();
    let summary = |name: &str| {
        answer["files"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|file| file["uri"].as_str().is_some_and(|uri| uri.ends_with(name)))
            .map(|file| file["tests"][0]["summary"].clone())
            .unwrap_or_default()
    };
    assert_eq!(
        summary("tests/test_import.py"),
        "ModuleNotFoundError: No module named 'missing_module_of_the_summary_test'",
        "{answer:#}"
    );
    assert!(
        summary("tests/test_syntax.py")
            .as_str()
            .is_some_and(|summary| summary.starts_with("SyntaxError: ")),
        "{answer:#}"
    );
    assert_eq!(
        summary("tests/test_skip.py"),
        serde_json::Value::Null,
        "{answer:#}"
    );
}

/// summarising an error runs nothing of the project: python works out the suggestion it adds to
/// an `ImportError` of a name from a module by importing the module, which the summary leaves out,
/// so a module of a circular import runs as many times as pytest alone runs it
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn the_server_summarises_an_error_without_running_the_project() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    collection_project(dir.path(), &python, "");
    // outside the project, whose files the server watches
    let record = tempdir().expect("tempdir");
    let runs = record.path().join("runs.log");
    fs::write(
        dir.path().join("tests/circular_a.py"),
        format!(
            "with open({:?}, \"a\") as runs:\n    runs.write(\"ran\\n\")\nimport circular_b\n",
            runs.display().to_string()
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/circular_b.py"),
        "from circular_a import missing\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/test_circular.py"),
        "import circular_a\n",
    )
    .unwrap();
    let count = || {
        fs::read_to_string(&runs)
            .map(|runs| runs.lines().count())
            .unwrap_or_default()
    };

    let mut server = LspServer::start(dir.path(), cache.path());
    let answer = server.settled_test_items(&serde_json::json!({}));
    server.shutdown();
    let collected = count();
    assert!(
        answer["files"][0]["tests"][0]["summary"]
            .as_str()
            .is_some_and(|summary| summary.starts_with("ImportError: cannot import name 'missing'")),
        "{answer:#}"
    );
    fs::remove_file(&runs).unwrap();
    let alone = Command::new(&python)
        .args([
            "-m",
            "pytest",
            "--collect-only",
            "-q",
            "-p",
            "no:cacheprovider",
        ])
        .current_dir(dir.path())
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .expect("failed to spawn python");
    assert!(!alone.status.success(), "{alone:?}");
    assert_eq!(collected, count(), "{answer:#}");
}

/// the summary of an error of the whole run: of a usage error, the first line of pytest's error,
/// none where the error says nothing, and of an internal error, the line python writes its
/// exception as
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn summarises_an_error_of_the_whole_run(pytest: &str, conftest: &str, summary: Option<&str>) {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    collection_project(dir.path(), &python, pytest);
    fs::write(dir.path().join("conftest.py"), conftest).unwrap();
    fs::write(
        dir.path().join("tests/test_a.py"),
        "def test_a():\n    pass\n",
    )
    .unwrap();

    let mut server = LspServer::start(dir.path(), cache.path());
    let answer = server.settled_test_items(&serde_json::json!({}));
    server.shutdown();
    let errors = answer["errors"].as_array().cloned().unwrap_or_default();
    assert_eq!(errors.len(), 1, "{answer:#}");
    match summary {
        Some(summary) => assert!(
            errors[0]["summary"]
                .as_str()
                .is_some_and(|line| line.starts_with(summary) && !line.contains('\n')),
            "{answer:#}"
        ),
        None => assert_eq!(errors[0].get("summary"), None, "{answer:#}"),
    }
}

#[test]
fn the_server_summarises_a_usage_error_by_its_first_line() {
    summarises_an_error_of_the_whole_run(
        "addopts = \"-k 'foo and'\"\n",
        "",
        Some("Wrong expression passed to '-k': foo and: at column 8"),
    );
}

#[test]
fn the_server_gives_a_usage_error_that_says_nothing_no_summary() {
    summarises_an_error_of_the_whole_run(
        "",
        "import pytest\n\n\n\
         def pytest_collection_modifyitems(items):\n    \
             raise pytest.UsageError()\n",
        None,
    );
}

#[test]
fn the_server_summarises_an_internal_error_as_python_writes_it() {
    summarises_an_error_of_the_whole_run(
        "",
        "def pytest_collection_modifyitems(items):\n    \
             raise RuntimeError(\"a hook of the summary test failed\\nits second line\")\n",
        Some("RuntimeError: a hook of the summary test failed"),
    );
}

#[test]
fn the_server_summarises_a_syntax_error_of_the_whole_run() {
    summarises_an_error_of_the_whole_run(
        "",
        "def pytest_collection_modifyitems(items):\n    \
             compile(\"a b\", \"<hook>\", \"exec\")\n",
        Some("SyntaxError: "),
    );
}

/// every file below `dir`, relative to it
fn listing(dir: &Path) -> Vec<PathBuf> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            out.push(path.strip_prefix(root).unwrap().to_path_buf());
            if path.is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// collecting writes nothing into the project, whatever reports and logs the configuration asks
/// pytest for
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn the_server_collects_without_writing_reports() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    collection_project(
        dir.path(),
        &python,
        "addopts = \"--junitxml=report.xml --debug=debug.log --log-file=cli.log\"\n\
         log_file = \"pytest.log\"\n",
    );
    fs::write(
        dir.path().join("tests/test_a.py"),
        "def test_a():\n    pass\n",
    )
    .unwrap();
    let before = listing(dir.path());

    let mut server = LspServer::start(dir.path(), cache.path());
    let answer = server.settled_test_items(&serde_json::json!({}));
    server.shutdown();
    assert_eq!(
        collected_ids(dir.path(), &answer),
        ["tests/test_a.py::test_a"],
        "{answer:#}"
    );
    assert_eq!(listing(dir.path()), before);
}

/// the collection ends once pytest has collected, so nothing pytest or a plugin does as a session
/// finishes runs: not a removal of what no test used, as of a snapshot plugin's, not a report
/// written as pytest is unconfigured. so too when collecting stops on an internal error, which is
/// still in the answer
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn the_server_collects_without_finishing_the_session() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let ends = "import pathlib\n\n\n\
                def pytest_sessionfinish(session):\n    \
                    pathlib.Path(__file__).with_name(\"kept.txt\").unlink()\n\n\n\
                def pytest_unconfigure(config):\n    \
                    pathlib.Path(__file__).with_name(\"report.txt\").write_text(\"\")\n";
    for broken in [false, true] {
        let dir = tempdir().expect("tempdir");
        let cache = tempdir().expect("tempdir");
        collection_project(dir.path(), &python, "");
        let hooks = if broken {
            format!(
                "{ends}\n\ndef pytest_collection_modifyitems(items):\n    \
                     raise RuntimeError(\"a hook of the collection test failed\")\n"
            )
        } else {
            ends.to_owned()
        };
        fs::write(dir.path().join("conftest.py"), hooks).unwrap();
        fs::write(dir.path().join("kept.txt"), "").unwrap();
        fs::write(
            dir.path().join("tests/test_a.py"),
            "def test_a():\n    pass\n",
        )
        .unwrap();
        let before = listing(dir.path());

        let mut server = LspServer::start(dir.path(), cache.path());
        let answer = server.settled_test_items(&serde_json::json!({}));
        server.shutdown();
        assert_eq!(listing(dir.path()), before, "{answer:#}");
        if broken {
            assert!(
                answer["errors"]
                    .as_array()
                    .is_some_and(|errors| errors.iter().any(|error| error["message"]
                        .as_str()
                        .is_some_and(
                            |message| message.contains("a hook of the collection test failed")
                        ))),
                "{answer:#}"
            );
        } else {
            assert_eq!(
                collected_ids(dir.path(), &answer),
                ["tests/test_a.py::test_a"],
                "{answer:#}"
            );
        }
    }
}

/// a saved file is collected with the rest of its project, under the project's configuration,
/// whatever a configuration file nearer to it says
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn the_server_collects_a_saved_file_with_its_project() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    collection_project(dir.path(), &python, "");
    fs::create_dir_all(dir.path().join("tests/sub")).unwrap();
    fs::write(
        dir.path().join("tests/sub/pytest.ini"),
        "[pytest]\npython_functions = check_*\n",
    )
    .unwrap();
    let saved = dir.path().join("tests/sub/test_s.py");
    fs::write(
        &saved,
        "def test_s():\n    pass\n\n\ndef check_s():\n    pass\n",
    )
    .unwrap();

    let mut server = LspServer::start(dir.path(), cache.path());
    let before = server.settled_test_items(&serde_json::json!({}));
    let uri = format!("file://{}", dunce::canonicalize(&saved).unwrap().display());
    server.notify(
        "textDocument/didSave",
        &serde_json::json!({"textDocument": {"uri": uri}}),
    );
    let collecting = server.request("by/testItems", &serde_json::json!({}));
    let after = server.settled_test_items(&serde_json::json!({}));
    server.shutdown();
    assert_eq!(
        collected_ids(dir.path(), &before),
        ["tests/sub/test_s.py::test_s"],
        "{before:#}"
    );
    assert_eq!(collecting["collecting"], true, "{collecting:#}");
    assert_eq!(
        collected_ids(dir.path(), &after),
        ["tests/sub/test_s.py::test_s"],
        "{after:#}"
    );
}

/// an item whose node id is not its file's followed by `::`, as a plugin may make one, is in no
/// file of the answer, which lists only node ids pytest collects
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn the_server_lists_an_item_only_in_its_own_file() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    collection_project(dir.path(), &python, "");
    fs::write(
        dir.path().join("conftest.py"),
        "import pytest\n\n\n\
         class Item(pytest.Item):\n    \
             def runtest(self):\n        \
                 pass\n\n\n\
         class Spec(pytest.File):\n    \
             def collect(self):\n        \
                 for line in self.path.read_text().splitlines():\n            \
                     nodeid = \"elsewhere::\" + line if line == \"beta\" else None\n            \
                     yield Item.from_parent(self, name=line, nodeid=nodeid)\n\n\n\
         def pytest_collect_file(parent, file_path):\n    \
             if file_path.suffix == \".spec\":\n        \
                 return Spec.from_parent(parent, path=file_path)\n",
    )
    .unwrap();
    fs::write(dir.path().join("tests/cases.spec"), "alpha\nbeta\n").unwrap();
    fs::write(
        dir.path().join("tests/test_t.py"),
        "def test_t():\n    pass\n",
    )
    .unwrap();

    let mut server = LspServer::start(dir.path(), cache.path());
    let answer = server.settled_test_items(&serde_json::json!({}));
    server.shutdown();
    assert_eq!(
        collected_ids(dir.path(), &answer),
        ["tests/cases.spec::alpha", "tests/test_t.py::test_t"],
        "{answer:#}"
    );
    let collect_only = in_place(dir.path(), cache.path())
        .args(["pytest", "--collect-only", "-q", "-p", "no:cacheprovider"])
        .output()
        .expect("failed to spawn by");
    let pytest_ids: Vec<String> = output_text(&collect_only.stdout)
        .lines()
        .filter(|line| line.contains("::"))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        pytest_ids,
        [
            "tests/cases.spec::alpha",
            "elsewhere::beta",
            "tests/test_t.py::test_t"
        ]
    );
}

/// a process a `conftest` starts and leaves running neither holds up the collection, though it
/// holds what the collection writes to, nor outlives it
#[cfg(unix)]
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn the_server_ends_what_a_collection_leaves_running() {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    if !imports(&python, "pytest") {
        eprintln!("skipping: {python} cannot import pytest");
        return;
    }
    let dir = tempdir().expect("tempdir");
    let cache = tempdir().expect("tempdir");
    let marker = tempdir().expect("tempdir");
    let pid = marker.path().join("pid");
    collection_project(dir.path(), &python, "addopts = \"-s\"\n");
    fs::write(
        dir.path().join("conftest.py"),
        format!(
            "import subprocess\nimport sys\n\n\
             child = subprocess.Popen([sys.executable, \"-c\", \"import time; time.sleep(300)\"])\n\
             with open({:?}, \"w\") as handle:\n    \
                 handle.write(str(child.pid))\n",
            pid.display().to_string()
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("tests/test_a.py"),
        "def test_a():\n    pass\n",
    )
    .unwrap();

    let mut server = LspServer::start(dir.path(), cache.path());
    let started = Instant::now();
    let answer = server.settled_test_items(&serde_json::json!({}));
    assert!(
        started.elapsed() < Duration::from_mins(1),
        "the collection waited on what it left running"
    );
    assert_eq!(
        collected_ids(dir.path(), &answer),
        ["tests/test_a.py::test_a"],
        "{answer:#}"
    );
    let pid = fs::read_to_string(&pid).expect("the conftest ran");
    let running = || {
        Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    let ended = Instant::now();
    while running() && ended.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let left = running();
    server.shutdown();
    assert!(!left, "the process the conftest started is still running");
}

/// the editor's lens for `manage.py makemigrations app` in a project whose model is a `.by`
/// module runs it through `by run`: python alone imports no `.by` module, so the command would
/// run without the model. what the command writes lands in the project, where it runs, and the
/// outcome the editor shows is the command's own last line. the last line is the last one
/// written, of either stream:
/// the stand-in's `test` writes a line on stdout and then its last on stderr, and the one on
/// stderr is shown. (django's own test runner writes `Destroying test database for alias
/// 'default'...` after its summary for a `TestCase`, so that is the line shown for one.) the
/// command reads nothing from stdin: the server's own stdin is the editor's connection
///
/// `manage.py` here stands in for django's: it imports the model, as django's app registry does,
/// and writes a migration into the app package's directory, where `makemigrations` writes one
#[cfg(unix)]
#[test]
fn the_server_runs_a_management_command_of_a_by_project_through_by_run() {
    let dir = Scratch::new("server_runs_manage_through_by_run");
    let app = dir.join("app");
    fs::create_dir_all(&app).unwrap();
    fs::create_dir_all(dir.join("proj")).unwrap();
    // the environment the server checks the project against, which is the interpreter the
    // command runs on: the one every python-executing test runs on
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let prefix = Command::new(&python)
        .args(["-c", "import sys; print(sys.prefix)"])
        .output()
        .expect("failed to spawn python");
    let prefix = output_text(&prefix.stdout).trim().to_owned();
    fs::write(
        dir.join("pyproject.toml"),
        format!(
            "[project]\nname = \"demo\"\nversion = \"0\"\n\n\
             [tool.ty.environment]\npython = {prefix:?}\n"
        ),
    )
    .unwrap();
    fs::write(dir.join("proj").join("__init__.py"), "").unwrap();
    fs::write(
        dir.join("proj").join("settings.py"),
        "INSTALLED_APPS = ['app']\n",
    )
    .unwrap();
    fs::write(app.join("__init__.py"), "").unwrap();
    fs::write(app.join("models.by"), "class Widget:\n    pass\n").unwrap();
    fs::write(
        dir.join("manage.py"),
        "\
import os
import sys
import time

os.environ.setdefault('DJANGO_SETTINGS_MODULE', 'proj.settings')

import app
import app.models

if os.path.samestat(os.fstat(0), os.stat(os.devnull)):
    print('stdin:', repr(sys.stdin.read()))
else:
    print('stdin: not the null device')

if sys.argv[1:] == ['makemigrations', 'app']:
    migrations = os.path.join(app.__path__[0], 'migrations')
    os.makedirs(migrations, exist_ok=True)
    with open(os.path.join(migrations, '0001_initial.py'), 'w') as file:
        _ = file.write(f'# {app.models.Widget.__name__}\\n')
    print(\"Migrations for 'app':\")
    print('  + Create model Widget')
elif sys.argv[1:] == ['test', 'app']:
    print('Found 1 test(s).')
    time.sleep(1)
    _ = sys.stderr.write('Ran 1 test in 0.001s\\n\\nOK\\n')
",
    )
    .unwrap();

    let mut child = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .arg("server")
        .current_dir(&*dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn by server");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let (messages, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while stdout.fill_buf().is_ok_and(|buffer| !buffer.is_empty()) {
            if messages.send(receive_lsp(&mut stdout)).is_err() {
                break;
            }
        }
    });

    let root = format!("file://{}", dir.display());
    send_lsp(
        &mut stdin,
        &serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"processId": null, "rootUri": root, "capabilities": {},
                "workspaceFolders": [{"uri": root, "name": "demo"}]}}),
    );
    let mut commands = [["makemigrations", "app"], ["test", "app"]].into_iter();
    let mut run_next = |stdin: &mut ChildStdin, id: usize| {
        let Some(arguments) = commands.next() else {
            return false;
        };
        send_lsp(
            stdin,
            &serde_json::json!({"jsonrpc": "2.0", "id": id,
                "method": "workspace/executeCommand",
                "params": {"command": "ty.runManageCommand",
                    "arguments": [{"manage": dir.join("manage.py"), "arguments": arguments}]}}),
        );
        true
    };
    let mut logged = Vec::new();
    let mut shown = Vec::new();
    loop {
        let message = received
            .recv_timeout(Duration::from_mins(5))
            .unwrap_or_else(|_| panic!("the server said nothing more after:\n{logged:#?}"));
        match message["method"].as_str() {
            None if message["id"] == 1 => {
                send_lsp(
                    &mut stdin,
                    &serde_json::json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
                );
                run_next(&mut stdin, 2);
            }
            None => assert!(message.get("error").is_none(), "{message}"),
            Some("window/logMessage") => {
                logged.push(message["params"]["message"].as_str().unwrap().to_owned());
            }
            Some("window/showMessage") => {
                shown.push(message["params"].clone());
                if !run_next(&mut stdin, 2 + shown.len()) {
                    break;
                }
            }
            Some(_) => {
                // a request of the server's own, which it waits on before it answers ours
                if let Some(id) = message.get("id") {
                    let result = match message["params"]["items"].as_array() {
                        Some(items) => {
                            serde_json::Value::Array(vec![serde_json::Value::Null; items.len()])
                        }
                        None => serde_json::Value::Null,
                    };
                    send_lsp(
                        &mut stdin,
                        &serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result}),
                    );
                }
            }
        }
    }
    send_lsp(
        &mut stdin,
        &serde_json::json!({"jsonrpc": "2.0", "id": 100, "method": "shutdown"}),
    );
    send_lsp(
        &mut stdin,
        &serde_json::json!({"jsonrpc": "2.0", "method": "exit"}),
    );
    drop(stdin);
    let _ = child.wait();

    let shown: Vec<_> = shown
        .iter()
        .map(|shown| (shown["type"].clone(), shown["message"].clone()))
        .collect();
    assert_eq!(
        shown,
        [
            (
                serde_json::json!(3),
                serde_json::json!(format!(
                    "by run manage.py makemigrations app in {} succeeded: + Create model Widget",
                    dir.display()
                ))
            ),
            (
                serde_json::json!(3),
                serde_json::json!(format!(
                    "by run manage.py test app in {} succeeded: OK",
                    dir.display()
                ))
            ),
        ],
        "{logged:#?}"
    );
    assert!(
        logged
            .iter()
            .flat_map(|logged| logged.lines())
            .any(|line| line == "stdin: ''"),
        "{logged:#?}"
    );
    assert_eq!(
        fs::read_to_string(app.join("migrations").join("0001_initial.py"))
            .ok()
            .as_deref(),
        Some("# Widget\n"),
        "{logged:#?}"
    );
}

/// a call the author wrote is located at the author's text in the `.by`, columns and all, read
/// through the lazy-import holder or not, and a call the transpiler wrote has its `.by` line and
/// no columns: what a debugger names a step-into target by, and tells the two apart by
#[test]
fn run_locates_a_call_at_the_author_s_columns() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("geometry.by"),
        "\
from dataclasses import dataclass

@dataclass
class Point:
    x: float
    y: float

def classify(p: Point) -> str:
    return \"origin\" if p.x == 0 else \"other\"
",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "\
import dis
import sys
import types
from geometry import Point, classify

def build(points: list[Point]) -> list[str]:
    origin = Point(0.0, 0.0)
    return [classify(p) for p in points] + [classify(origin)]

def calls(code: types.CodeType) -> list[object]:
    found: list[object] = []
    for instruction in dis.get_instructions(code):
        if instruction.opname == \"CALL\":
            found.append(tuple(instruction.positions!))
    for constant in code.co_consts:
        if isinstance(constant, types.CodeType):
            found.extend(calls(constant))
    return found

if sys.version_info < (3, 11):
    print(\"no columns\")
elif sys.version_info < (3, 12):
    print(\"comprehensions called\")
else:
    print(\"comprehensions inlined\")
for position in sorted(calls(build.__code__), key=str):
    print(position)
",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    if stdout.starts_with("no columns") {
        return;
    }
    let mut lines = stdout.lines();
    let comprehensions = lines.next();
    let mut expected = vec![
        // `Point(0.0, 0.0)`
        "(7, 7, 13, 28)",
        // `classify(p)`, read as `_by_lazy.classify(p)`
        "(8, 8, 12, 23)",
        // `classify(origin)`
        "(8, 8, 44, 60)",
        // `_soundness_iter(points, Point)`, which the author did not write
        "(8, 8, None, None)",
    ];
    // before python 3.12 a comprehension is a function of its own, called where it is written,
    // and the comprehension it is called at holds `_soundness_iter(points, Point)` too
    if comprehensions == Some("comprehensions called") {
        expected.push("(8, 8, None, None)");
    }
    assert_eq!(lines.collect::<Vec<_>>(), expected, "{stdout}");
}

/// a location is moved to its `.by` as often as a test reporter or a profile asks, and the
/// staged `.py` and its `.by` are read for it once: when the first location checks them
/// against the map
#[test]
fn run_reads_a_module_s_files_once_however_often_it_is_located() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("shapes.by"),
        "def area(width: int, height: int) -> int:\n    return width * height\n",
    )
    .unwrap();
    // python rather than basedpython: the runner it reaches into has no types to check it against
    fs::write(
        dir.path().join("probe.py"),
        "\
import importlib
import os
import sys


def locate():
    runner = importlib.import_module(\"_by_runner\")
    staged = os.path.join(os.path.dirname(runner.__file__), \"shapes.py\")
    print(runner.project_location(staged, 1)[1])
    read = []

    def audit(event, args):
        if event == \"open\" and isinstance(args[0], str):
            name = os.path.basename(args[0])
            if name.startswith(\"shapes.\"):
                read.append(name)

    sys.addaudithook(audit)
    for line in (1, 2, 1):
        print(runner.project_location(staged, line)[1])
    print(read)
",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "from probe import locate\n\nlocate()\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        ["1", "1", "2", "1", "[]"],
        "{stdout}"
    );
}

/// a module's line table is unpacked from the map when the module is first located, and a module
/// the program never imports is never unpacked: the import of the map costs the same however
/// large the project is
///
/// read off the runner's cache of unpacked tables, since nothing the program can see tells an
/// unpacking from none but the time it takes
#[test]
fn run_unpacks_only_the_line_tables_of_the_modules_it_locates() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0\"\nrequires-python = \">=3.11\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("idle.by"),
        "def unused() -> int:\n    return 1\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("shapes.by"),
        "def area(width: int, height: int) -> int:\n    return width * height\n",
    )
    .unwrap();
    // python rather than basedpython: the runner it reaches into has no types to check it against
    fs::write(
        dir.path().join("probe.py"),
        "\
import importlib
import os

def unpacked():
    runner = importlib.import_module(\"_by_runner\")
    return sorted(os.path.basename(runner.SOURCEMAP[key][0]) for key in runner._LINE_TABLES)

def locate():
    print(unpacked())
    import shapes
    print(unpacked())
    print(shapes.area(2, 3))
",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "from probe import locate\n\nlocate()\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stdout = output_text(&output.stdout);
    assert!(
        output.status.success(),
        "by run failed:\n{}",
        output_text(&output.stderr)
    );
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        ["['main.by']", "['main.by', 'shapes.by']", "6"],
        "{stdout}"
    );
}

/// the `.py` of another file may have been built on its own terms, for a target that can't hold a
/// forwarded type argument, and is then a plain function that can't be subscripted
#[test]
fn a_forwarding_function_of_another_file_is_called_through_the_helper() {
    if python_at_least_312().is_none() {
        return;
    }
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join("lib.by"),
        "class Box[T]:\n    init(var t: T)\n\ndef wrap[T](t: T) -> object:\n    return Box(t)\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        "from lib import wrap\n\ndef local[T](t: T) -> object:\n    return wrap(t)\n\nprint(wrap(1), local(1))\n",
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["transpile", "main.by"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    // how `wrap` is read depends on the python `by` finds: a python without `lazy` reads it
    // through the polyfill's namespace
    let stdout = output_text(&output.stdout).replace("_by_lazy.wrap", "wrap");
    assert!(
        stdout.contains("return _by_specialized(wrap, T)(t)"),
        "a hop keeps to the helper:\n{stdout}"
    );
    assert!(
        stdout.contains("print(_by_specialized(wrap, _by_lit(1))(1), local[_by_lit(1)](1))"),
        "only the function of another file goes through the helper:\n{stdout}"
    );
}

/// a build writes a copy of each source beside its output, and a class in that copy derives from
/// the same sealed class. neither that nor an excluded file is part of the hierarchy, and which
/// files a run is asked about doesn't change what it is
#[test]
fn a_sealed_class_closes_over_the_source_of_the_project() {
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"pkg\"\nversion = \"0\"\nrequires-python = \">=3.13\"\n\n\
         [tool.ty.src]\nexclude = [\"generated\"]\n",
    )
    .unwrap();
    let package = dir.path().join("pkg");
    let generated = dir.path().join("generated");
    fs::create_dir_all(&package).unwrap();
    fs::create_dir_all(&generated).unwrap();
    fs::write(package.join("__init__.by"), "").unwrap();
    fs::write(package.join("base.by"), "sealed class A\nclass B(A)\n").unwrap();
    fs::write(
        package.join("other.by"),
        "from pkg.base import A\nclass C(A)\n",
    )
    .unwrap();
    fs::write(
        package.join("use.by"),
        "from pkg.base import A, B\nfrom pkg.other import C\n\n\
         def name(a: A) -> int:\n    return match a:\n        case B(): 1\n        case C(): 2\n",
    )
    .unwrap();
    fs::write(
        generated.join("excluded.by"),
        "from pkg.base import A\nclass Generated(A)\n",
    )
    .unwrap();

    let by = |args: &[&str]| {
        let output = by_command()
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .args(args)
            .current_dir(dir.path())
            .output()
            .expect("failed to spawn by");
        assert!(
            output.status.success(),
            "by {args:?} failed:\n{}{}",
            output_text(&output.stdout),
            output_text(&output.stderr),
        );
    };
    by(&["check", "pkg"]);
    by(&["build"]);
    by(&["check", "pkg"]);
    by(&["check", "pkg/use.by"]);
    by(&["build"]);
}

/// `inspect` reads a class's source from the `.by` by the first line the class records, which
/// python compiled from the generated file: there the runtime's import sits above it, and a
/// class that varies has a decorator of the transpiler's
#[test]
fn run_keeps_the_by_line_a_class_records_for_inspect() {
    // python below 3.13 finds a class by parsing the file it was compiled from, and a `.by`
    // holding its own syntax doesn't parse. it has no first line to keep either
    if python_at_least(13, "a class that records its first line").is_none() {
        return;
    }
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        concat!(
            "import inspect\n",
            "from dataclasses import dataclass\n",
            "def f[T]() -> object:\n",
            "    return T\n",
            "print(f[int]())\n",
            "class Plain:\n",
            "    three = 8\n",
            "class Varies[out T]:\n",
            "    def m(self) -> int:\n",
            "        return 1\n",
            "@dataclass(slots=True)\n",
            "class Decorated[out T]:\n",
            "    v: int = 1\n",
            "for klass in (Plain, Varies, Decorated):\n",
            "    source, line = inspect.getsourcelines(klass)\n",
            "    print(line, source[0].rstrip())\n",
        ),
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    let stdout = output_text(&output.stdout);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert!(
        stdout.contains("6 class Plain:\n"),
        "a class under the runtime's import should name its own line:\n{stdout}"
    );
    assert!(
        stdout.contains("8 class Varies[out T]:\n"),
        "a class under a decorator of the transpiler's should name its own line:\n{stdout}"
    );
    assert!(
        stdout.contains("11 @dataclass(slots=True)\n"),
        "a class's own decorators are part of it:\n{stdout}"
    );
}

/// a subscript reached through a module is as ordinary as any, and what a module exports is
/// read for what it is
#[test]
fn run_reads_a_subscript_of_another_module_as_what_it_is() {
    if python_at_least_312().is_none() {
        return;
    }
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("dep.by"),
        concat!(
            "class M(type):\n",
            "    def __getitem__(cls, k: int) -> int:\n",
            "        return k + 1\n",
            "class Reg(metaclass=M): pass\n",
            "def f[T](x: object) -> object:\n",
            "    return x\n",
            "class O[T = int]:\n",
            "    v: T\n",
            "    def __init__(self, v: T):\n",
            "        self.v = v\n",
            "type X = O\n",
            "A = O\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        concat!(
            "import dep\n",
            "def chk[T](x: object) -> bool:\n",
            "    return x is T\n",
            "print(dep.Reg[1])\n",
            "print(dep.f[int](2))\n",
            "y = dep.f[1]\n",
            "print(y(3))\n",
            "print(chk[dep.O](dep.O[str](\"a\")), chk[dep.O](dep.O[int](1)))\n",
            "print(chk[dep.X](dep.O[str](\"a\")), chk[dep.X](dep.O[int](1)))\n",
            "print(chk[dep.A](dep.O[str](\"a\")), chk[dep.A](dep.O[int](1)))\n",
        ),
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout).lines().collect::<Vec<_>>(),
        ["2", "2", "3", "False True", "False True", "False True"]
    );
}

/// the helper is imported under a name of its own where the program uses the helper's
#[test]
fn run_keeps_the_name_of_a_helper_the_program_binds_its_own() {
    if python_at_least_312().is_none() {
        return;
    }
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.by"),
        concat!(
            "_by_lit = 5\n",
            "def f[T]() -> object:\n",
            "    return T\n",
            "def g(_by_variance: int) -> object:\n",
            "    return (f[1](), _by_lit, _by_variance)\n",
            "print(g(2))\n",
        ),
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout).trim(),
        "(typing.Literal[1], 5, 2)"
    );
}

/// what a type argument names is read for what it holds, a class of another module included,
/// and that module's name need not be anything this one spells
#[test]
fn run_reads_a_type_argument_holding_a_class_of_another_module_for_what_its_defaults_solve() {
    if python_at_least_312().is_none() {
        return;
    }
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("third.by"),
        concat!(
            "class Far[T = int]:\n",
            "    v: T\n",
            "    def __init__(self, v: T):\n",
            "        self.v = v\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("dep.by"),
        concat!(
            "from third import Far\n",
            "class O[T = int]:\n",
            "    v: T\n",
            "    def __init__(self, v: T):\n",
            "        self.v = v\n",
            "class Outer:\n",
            "    class N[T = int]:\n",
            "        v: T\n",
            "        def __init__(self, v: T):\n",
            "            self.v = v\n",
            "B = O | None\n",
            "F = Far | None\n",
            "M = Outer.N | None\n",
            "type X = O | None\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        concat!(
            "import dep\n",
            "from dep import B as Imported, F\n",
            "from third import Far as Near\n",
            "def chk[T](x: object) -> bool:\n",
            "    return x is T\n",
            "s, i = dep.O[str](\"a\"), dep.O[int](1)\n",
            "print(chk[dep.B](s), chk[dep.B](i))\n",
            "print(chk[Imported](s), chk[Imported](i))\n",
            "print(chk[dep.X](s), chk[dep.X](i))\n",
            "print(chk[list[dep.B] | dep.B](s), chk[list[dep.B] | dep.B](i))\n",
            "print(chk[F](Near[str](\"a\")), chk[F](Near[int](1)))\n",
            "print(chk[dep.M](dep.Outer.N[str](\"a\")), chk[dep.M](dep.Outer.N[int](1)))\n",
            "def local() -> tuple[bool, bool]:\n",
            "    class O: ...\n",
            "    print(O.__name__)\n",
            "    return (chk[dep.B](s), chk[dep.B](i))\n",
            "print(local())\n",
        ),
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout).lines().collect::<Vec<_>>(),
        [
            "False True",
            "False True",
            "False True",
            "False True",
            "False True",
            "False True",
            "O",
            "(False, True)",
        ]
    );
}

/// a module that binds the name of a class some alias holds, or the name of the module it would
/// reach the class through, reads neither of those for it
#[test]
fn run_reads_a_class_of_another_module_past_the_names_this_one_binds() {
    if python_at_least_312().is_none() {
        return;
    }
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("dep.by"),
        concat!(
            "class O[T = int]:\n",
            "    v: T\n",
            "    def __init__(self, v: T):\n",
            "        self.v = v\n",
            "B = O | None\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        concat!(
            "from dep import B, O as Dep\n",
            "class O: ...\n",
            "dep = 5\n",
            "def chk[T](x: object) -> bool:\n",
            "    return x is T\n",
            "print(chk[B](Dep[str](\"a\")), chk[B](Dep[int](1)), dep, O.__name__)\n",
        ),
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(output_text(&output.stdout).trim(), "False True 5 O");
}

/// a test written in place reads what a name of another module holds as a type argument does:
/// what the defaults of a class in it solve, whichever way the name reaches the class
#[test]
fn run_tests_in_place_as_a_type_argument_tests_what_another_module_holds() {
    if python_at_least_312().is_none() {
        return;
    }
    let dir = tempdir().expect("tempdir");
    let class = |name: &str, indent: &str, modifier: &str| {
        format!(
            "{indent}{modifier}class {name}[T = int]:\n\
             {indent}    v: T\n\
             {indent}    def __init__(self, v: T):\n\
             {indent}        self.v = v\n"
        )
    };
    fs::write(dir.path().join("third.by"), class("Far", "", "")).unwrap();
    fs::write(
        dir.path().join("dep.by"),
        format!(
            "from third import Far\n{}class Outer:\n{}{}A = O\ntype X = O\nU = O | None\ntype XU = O | None\nF = Far | None\nM = Outer.N | None\nPB = P\ndef make(n: int) -> object:\n    return P[str](\"a\") if n == 0 else P[int](1) if n == 1 else 3\n",
            class("O", "", ""),
            class("N", "    ", ""),
            class("P", "", "private "),
        ),
    )
    .unwrap();
    let forms = |value: &str, target: &str| {
        format!(
            "print(chk[{target}]({value}(0)), chk[{target}]({value}(1)), chk[{target}]({value}(2)))\n\
             print({value}(0) is {target}, {value}(1) is {target}, {value}(2) is {target})\n\
             print(({value}(0) cast? {target}) is not None, ({value}(1) cast? {target}) is not None, ({value}(2) cast? {target}) is not None)\n\
             print(raises(lambda: {value}(0) cast! {target}), raises(lambda: {value}(1) cast! {target}), raises(lambda: {value}(2) cast! {target}))\n"
        )
    };
    let targets = [
        ("o", "dep.O"),
        ("o", "dep.A"),
        ("o", "dep.X"),
        ("o", "dep.U"),
        ("o", "dep.XU"),
        ("o", "Imported"),
        ("n", "dep.M"),
        ("n", "dep.Outer.N"),
        ("f", "dep.F"),
        ("dep.make", "dep.PB"),
    ];
    let mut main = String::from(concat!(
        "import dep\n",
        "import third\n",
        "from dep import A as Imported\n",
        "def chk[T](x: object) -> bool:\n",
        "    return x is T\n",
        "def raises(f: () -> object) -> bool:\n",
        "    try:\n",
        "        f()\n",
        "    except TypeError:\n",
        "        return False\n",
        "    return True\n",
        "def o(n: int) -> object:\n",
        "    return dep.O[str](\"a\") if n == 0 else dep.O[int](1) if n == 1 else 3\n",
        "def n(i: int) -> object:\n",
        "    return dep.Outer.N[str](\"a\") if i == 0 else dep.Outer.N[int](1) if i == 1 else 3\n",
        "def f(n: int) -> object:\n",
        "    return third.Far[str](\"a\") if n == 0 else third.Far[int](1) if n == 1 else 3\n",
    ));
    for (value, target) in targets {
        main.push_str(&forms(value, target));
    }
    fs::write(dir.path().join("main.by"), main).unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    let stdout = output_text(&output.stdout);
    for (index, line) in stdout.lines().enumerate() {
        assert_eq!(
            line,
            "False True False",
            "{} of {}, form {}",
            targets[index / 4].1,
            targets[index / 4].0,
            index % 4
        );
    }
    assert_eq!(stdout.lines().count(), targets.len() * 4, "{stdout}");
}

/// a name bound only for a checker is no name to test against, however the test comes to be
/// spelled
#[test]
fn run_refuses_a_test_of_a_name_bound_only_for_a_checker() {
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join("dep.by"), "class O[T = int]: ...\nB = O\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        concat!(
            "from typing import TYPE_CHECKING\n",
            "if TYPE_CHECKING:\n",
            "    from dep import B\n",
            "def f(x: object) -> bool:\n",
            "    return x is B\n",
            "print(f(1))\n",
        ),
    )
    .unwrap();

    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");

    let stderr = output_text(&output.stderr);
    assert!(!output.status.success(), "should be refused");
    assert!(stderr.contains("is not bound when it runs"), "{stderr}");
}

/// what a stub says of a class is in the file that holds the program's helpers, whichever module
/// read the class, so a module reads as it was written
#[test]
fn the_file_of_helpers_holds_what_every_module_reads_of_a_stub() {
    let dir = Scratch::new("by_told_in_the_shared_runtime");
    let package = dir.join("pkg");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
    )
    .unwrap();
    fs::write(package.join("__init__.py"), "").unwrap();
    fs::write(
        package.join("plain.by"),
        "from collections.abc import Sequence\nprint(list(\"ab\"))\nprint(Sequence[int])\nclass A(list[str]): pass\n",
    )
    .unwrap();
    fs::write(
        package.join("values.by"),
        "class Out[out T]: pass\nVALUE = Out[str]()\n",
    )
    .unwrap();
    fs::write(
        package.join("tests.by"),
        concat!(
            "from collections.abc import Sequence\n",
            "from pkg.values import Out, VALUE\n",
            "def chk[T](x: object) -> bool:\n",
            "    return x is T\n",
            "print(chk[Out[Sequence[str]]](VALUE))\n",
        ),
    )
    .unwrap();
    let result = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--out", "out"])
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    assert!(
        result.status.success(),
        "by build failed:\n{}",
        output_text(&result.stderr)
    );
    let out = dir.join("out").join("pkg");
    let plain = fs::read_to_string(out.join("plain.py")).unwrap();
    assert!(plain.contains("print(list(\"ab\"))"), "{plain}");
    assert!(plain.contains("Sequence[int]"), "{plain}");
    assert!(plain.contains("class A(list[str]): pass"), "{plain}");
    for module in ["plain", "values", "tests"] {
        let python = fs::read_to_string(out.join(module).with_extension("py")).unwrap();
        assert!(!python.contains("_by_told"), "{module}: {python}");
        assert!(
            !python.contains("_by_variance(1)(Sequence)"),
            "{module}: {python}"
        );
    }
    let runtime = fs::read_to_string(out.join("_by_runtime.py")).unwrap();
    let told = runtime
        .lines()
        .find(|line| line.starts_with("_by_told("))
        .expect("the file of helpers says what the program read");
    assert!(told.contains("\"builtins:str\""), "{told}");
    assert!(told.contains("\"_collections_abc:Sequence\""), "{told}");
}

/// a module holding its own helpers holds what the whole program reads, since a value can come
/// from any of it, and one that tests nothing holds none of it
#[test]
fn a_module_holding_its_own_helpers_holds_what_the_program_reads_if_it_tests() {
    let dir = Scratch::new("by_told_pasted");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname=\"s\"\nversion=\"0\"\nrequires-python=\">=3.13\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("values.by"),
        "class Out[out T]: pass\nVALUE = Out[str]()\n",
    )
    .unwrap();
    fs::write(
        dir.join("tester.by"),
        concat!(
            "from collections.abc import Iterable\n",
            "from values import Out, VALUE\n",
            "def chk[T](x: object) -> bool:\n",
            "    return x is T\n",
            "print(chk[Out[Iterable[object]]](VALUE))\n",
        ),
    )
    .unwrap();
    let result = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["build", "--out", "out"])
        .current_dir(&dir)
        .output()
        .expect("failed to spawn by");
    assert!(
        result.status.success(),
        "by build failed:\n{}",
        output_text(&result.stderr)
    );
    let values = fs::read_to_string(dir.join("out").join("values.py")).unwrap();
    assert!(!values.contains("_by_told"), "{values}");
    let tester = fs::read_to_string(dir.join("out").join("tester.py")).unwrap();
    let told = tester
        .lines()
        .find(|line| line.starts_with("_by_told("))
        .expect("the module tests something");
    // read only by the other module
    assert!(told.contains("\"builtins:str\""), "{told}");
}

/// nothing a stub's module does can reach a test of something else
#[test]
fn a_module_a_stub_describes_can_not_upset_a_test() {
    if python_at_least_312().is_none() {
        return;
    }
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("lazy_dep.pyi"),
        "calls: list[str]\nclass HiddenBase[T]: ...\nclass Weird(HiddenBase[int]): ...\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("lazy_dep.py"),
        concat!(
            "calls = []\n",
            "class Weird: pass\n",
            "def __getattr__(name):\n",
            "    calls.append(name)\n",
            "    raise ImportError(\"lazy thing cannot load \" + name)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("dict_dep.pyi"),
        "from collections.abc import Sequence\nclass Weird(Sequence[int]): ...\n",
    )
    .unwrap();
    fs::write(dir.path().join("dict_dep.py"), "Weird = {}\n").unwrap();
    fs::write(
        dir.path().join("main.by"),
        concat!(
            "import lazy_dep\n",
            "from lazy_dep import Weird\n",
            "from dict_dep import Weird as Odd\n",
            "class Out[out T]: pass\n",
            "def chk[T](x: object) -> bool:\n",
            "    return x is T\n",
            "print(chk[Out[str]](Out[str]()))\n",
            "print(chk[Out[Weird]](Out[Weird]()))\n",
            "print(chk[Out[Odd]](Out[int]()))\n",
            "print(chk[Out[str]](Out[str]()))\n",
            "print(lazy_dep.calls)\n",
        ),
    )
    .unwrap();
    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout).lines().collect::<Vec<_>>(),
        ["True", "True", "False", "True", "[]"]
    );
}

#[test]
fn run_records_the_type_argument_of_a_class_a_stub_outside_the_standard_library_describes() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("third.pyi"),
        "class Rec[T](list[T]):\n    def __init__(self, x: T) -> None: ...\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("third.py"),
        "class Rec(list):\n    def __init__(self, x):\n        super().__init__([x])\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("main.by"),
        concat!(
            "from collections import deque\n",
            "from third import Rec\n",
            "def test(x: object):\n",
            "    return x is Rec[int]\n",
            "print(test(Rec(1)), test(Rec(\"a\")))\n",
            "print(deque([1]))\n",
        ),
    )
    .unwrap();
    let output = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["run", "main"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let stderr = output_text(&output.stderr);
    assert!(output.status.success(), "by run failed:\n{stderr}");
    assert_eq!(
        output_text(&output.stdout).lines().collect::<Vec<_>>(),
        ["True False", "deque([1])"]
    );
    let transpiled = by_command()
        .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
        .args(["transpile", "main.by"])
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn by");
    let transpiled = output_text(&transpiled.stdout);
    assert!(
        transpiled.contains("deque([1])"),
        "a call of a class of the standard library reads as written:\n{transpiled}"
    );
}

/// the landing page shows its example next to the python `by` writes for it, and that python is
/// pasted in, not generated by the docs build. this keeps the paste honest: when the lowering
/// changes, the new output is printed here to be copied into `docs/basedpython/index.md`
#[test]
fn the_landing_page_shows_what_by_writes_for_its_example() {
    let page = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/basedpython/index.md"),
    )
    .unwrap();
    // the body of the fenced block of `language` inside the content tab titled `tab`, with the
    // tab's four spaces of indentation taken off
    let block = |tab: &str, language: &str| -> String {
        let start = page
            .find(&format!("=== \"{tab}"))
            .unwrap_or_else(|| panic!("no tab titled {tab:?} on the landing page"));
        let fence = format!("    ```{language}\n");
        let body = start + page[start..].find(&fence).unwrap() + fence.len();
        let end = body + page[body..].find("    ```\n").unwrap();
        page[body..end]
            .lines()
            .map(|line| line.strip_prefix("    ").unwrap_or(line))
            .fold(String::new(), |mut out, line| {
                out.push_str(line);
                out.push('\n');
                out
            })
    };
    let written = run_transpile(&block("shapes.by", "by"), &["--min-version", "3.12"]);
    let shown = block("shapes.py", "python");
    assert!(
        written == shown,
        "the landing page's shapes.py is not what `by` writes for its shapes.by any more. \
         paste this into docs/basedpython/index.md, indented four spaces under the tab:\n{written}"
    );
}
