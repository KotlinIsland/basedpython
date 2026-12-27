use std::ffi::OsString;
use std::num::NonZeroUsize;
use std::path::PathBuf;

use crate::logging::Verbosity;
use crate::python_version::PythonVersion;
use clap::builder::Styles;
use clap::builder::styling::{AnsiColor, Effects};
use clap::error::ErrorKind;
use clap::{ArgAction, ArgMatches, Error, Parser};
use ruff_command_line::TerminalColor;
use ruff_db::system::SystemPathBuf;
use ruff_ranged_value::{RangedValue, ValueSource};
use ty_combine::Combine;
use ty_project::metadata::options::{EnvironmentOptions, Options, SrcOptions, TerminalOptions};
use ty_project::metadata::value::{RelativeGlobPattern, RelativePathBuf};
use ty_python_semantic::lint;
use ty_static::EnvVars;

// Configures Clap v3-style help menu colors
const STYLES: Styles = Styles::styled()
    .header(AnsiColor::Green.on_default().effects(Effects::BOLD))
    .usage(AnsiColor::Green.on_default().effects(Effects::BOLD))
    .literal(AnsiColor::Cyan.on_default().effects(Effects::BOLD))
    .placeholder(AnsiColor::Cyan.on_default());

#[derive(Debug, Parser)]
#[command(
    author,
    name = "by",
    about = "the basedpython toolchain: a type checker, transpiler, linter and formatter for basedpython and python"
)]
#[command(long_version = crate::version::version())]
#[command(styles = STYLES)]
pub struct Cli {
    #[command(subcommand)]
    pub(crate) command: Command,
}

/// the command line of `by ty`: the commands ty has, with ty's own defaults
#[derive(Debug, Parser)]
#[command(
    author,
    name = "ty",
    about = "An extremely fast Python type checker.",
    long_version = crate::version::version(),
    styles = STYLES
)]
pub(crate) struct TyCli {
    #[command(subcommand)]
    pub(crate) command: TyCommand,
}

#[expect(clippy::large_enum_variant)]
#[derive(Debug, clap::Subcommand)]
pub(crate) enum TyCommand {
    /// Check a project for type errors.
    Check(CheckCommand),

    /// Start the language server
    Server(ServerCommand),

    /// Display ty's version
    Version {
        /// The format in which to display the version information
        #[arg(long, value_enum, default_value = "text")]
        output_format: HelpFormat,
    },

    /// Generate shell completion
    #[clap(hide = true)]
    GenerateShellCompletion { shell: clap_complete_command::Shell },

    /// Explain rules and other parts of ty
    Explain {
        #[command(subcommand)]
        command: ExplainCommand,
    },
}

/// the arguments of a command line `by` contains, which it parses itself
#[derive(Debug, clap::Args)]
pub(crate) struct PassedOn {
    #[arg(
        value_name = "ARGS",
        trailing_var_arg = true,
        allow_hyphen_values = true
    )]
    pub(crate) args: Vec<OsString>,
}

/// `by lint`: `ruff check`. clap names an argument group after its struct, so this one can't share the
/// name of the struct it flattens
#[derive(Debug, clap::Args)]
pub(crate) struct ByLintCommand {
    #[command(flatten)]
    pub(crate) lint: ruff::args::CheckCommand,
    #[command(flatten)]
    pub(crate) global_options: ruff::args::GlobalConfigArgs,
}

/// `by format`: `ruff format`
#[derive(Debug, clap::Args)]
pub(crate) struct ByFormatCommand {
    #[command(flatten)]
    pub(crate) format: ruff::args::FormatCommand,
    #[command(flatten)]
    pub(crate) global_options: ruff::args::GlobalConfigArgs,
}

#[expect(clippy::large_enum_variant)]
#[derive(Debug, clap::Subcommand)]
pub(crate) enum Command {
    /// Check a project for type errors.
    Check(CheckCommand),

    /// Lint files, and fix what can be fixed with `--fix`.
    Lint(ByLintCommand),

    /// Format files.
    Format(ByFormatCommand),

    /// Start the language server
    Server(ServerCommand),

    /// Run ruff's own command line, as `by ruff check` or `by ruff format`.
    #[command(disable_help_flag = true)]
    Ruff(PassedOn),

    /// Run ty's own command line, as `by ty check`, with ty's own defaults.
    #[command(disable_help_flag = true)]
    Ty(PassedOn),

    /// Display by's version
    Version {
        #[arg(
            long,
            value_enum,
            default_value = "text",
            help = "The format in which to display the version information"
        )]
        output_format: HelpFormat,
    },

    /// Generate shell completion
    #[clap(hide = true)]
    GenerateShellCompletion { shell: clap_complete_command::Shell },

    /// Explain the rules of `by check` and `by lint`.
    Explain {
        #[command(subcommand)]
        command: ExplainCommand,
    },

    // ── basedpython commands ─────────────────────────────────────────────────
    /// Transpile and run a module with `python -m <module>`.
    Run {
        /// module to run (e.g. `by run main` looks for main.by), or the path of a `.by` or
        /// `.py` file of the project, which runs as `python path/to/file.py` runs one: as
        /// `__main__` in no package, with its own directory at the head of `sys.path`
        /// [default: the `run.main` entry point configured for the project]
        module: Option<ModuleName>,
        /// arguments forwarded to the program, as `sys.argv[1:]`
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "ARGS"
        )]
        args: Vec<String>,
        /// minimum Python version the output must run on
        /// [default: the version of the interpreter that will run it]
        #[arg(long, value_name = "VERSION")]
        min_version: Option<String>,
        /// The interpreter to run on, or the environment holding it. A bare name
        /// that is neither, like `python3.14`, is found on `PATH`.
        ///
        /// Defaults to the project environment — the same one `by check`
        /// resolves imports against — then `$PYTHON`, then `python3` on `PATH`.
        #[arg(long, value_name = "PATH", alias = "venv")]
        python: Option<PathBuf>,
        /// A program to start the interpreter through, such as a debugger that
        /// has to be the process the program runs in.
        ///
        /// The interpreter is chosen exactly as it is without this, and the
        /// program is started as `LAUNCHER <interpreter> <runner> <module> <args>`:
        /// the launcher is handed the interpreter `by run` chose rather than
        /// having to name one, and is run once, for the program — never for the
        /// version probe, which is made against the interpreter itself.
        #[arg(long, value_name = "PATH")]
        launcher: Option<PathBuf>,
        #[command(flatten)]
        lowering: LoweringArgs,
        /// Compile every imported module to a native extension first.
        ///
        /// A function the compiler declines still runs — from the interpreted
        /// source embedded in the extension — so this changes speed, not
        /// behaviour. Needs a C toolchain and python development headers.
        ///
        /// The entry module itself stays interpreted: running something as
        /// `__main__` needs a code object, and an extension module has none.
        #[arg(long)]
        compiled: bool,
        /// refused: there is no staged tree to run a program in. a test runner given the
        /// project's files finds its `.by` test modules where they are
        #[arg(long, hide = true)]
        in_build: bool,
        /// Run against the project's own directories, which `by run` always does.
        ///
        /// The default, taken for the clients that pass it. The working directory,
        /// `__file__` and a package's `__path__` are the project's, so what the
        /// program writes lands where python would put it. Each `.by` module is
        /// imported from its transpile, kept in the user cache directory rather than
        /// in the project, by the program and by every python it starts, and a `.by`
        /// saved while it runs is transpiled again when it is next imported.
        #[arg(long)]
        in_place: bool,
        /// Measure which lines run, with coverage.py, and write them to PATH as
        /// an LCOV report.
        ///
        /// A transpiled module is reported against its `.by` file and lines: a
        /// `.by` line is covered when any statement written for it ran. The
        /// project's coverage.py configuration applies, and coverage.py has to be
        /// installed in the interpreter the program runs on.
        #[arg(long, value_name = "PATH", conflicts_with = "compiled")]
        coverage: Option<PathBuf>,
        /// profile the program with cProfile and write the snapshot to PATH, as
        /// the `pstats` file `cProfile` writes (`.pstat`)
        ///
        /// every function of a transpiled module is named by its `.by` file and
        /// the `.by` line it starts at, so a profile viewer's way to a function's
        /// source leads to the file it was written in. the runtime's helpers are named `<by runtime>`, at the line
        /// of `_by_runtime.py` they start on. the profile starts at the program's
        /// first line and ends after its last `atexit` handler, and by's own code is
        /// not in it: the loader it puts on each module is folded into python's
        /// import machinery, which called it
        #[arg(long, value_name = "PATH", conflicts_with = "coverage")]
        profile: Option<PathBuf>,
        /// write what `by run` says once the program has ended — a coverage report or profile
        /// it did not write — to PATH instead of stderr, one JSON object a line
        ///
        /// for an editor that shows the last line a command wrote as what came of it: on
        /// stderr, `by run`'s own lines would come after the program's. each line is
        /// `{"level":"warning","message":"no profile was written: …"}`, its level `note`,
        /// `warning` or `error`. a file that cannot be written makes a program that exited 0
        /// exit 1
        #[arg(long, value_name = "PATH")]
        notes: Option<PathBuf>,
        #[command(flatten)]
        source_roots: SourceRootArgs,
    },

    /// start an interactive session in basedpython
    ///
    /// each input is checked and transpiled as the continuation of the module made of the
    /// inputs that ran before it, and runs in one python process that lives as long as the
    /// session. the session runs against the project's own directories as `by run` runs a
    /// program, so its modules import as they do in a program
    Repl {
        /// minimum Python version the session's python must run on
        /// [default: the version of the interpreter that will run it]
        #[arg(long, value_name = "VERSION")]
        min_version: Option<String>,
        /// the interpreter to run on, or the environment holding it, as `by run` takes it
        #[arg(long, value_name = "PATH", alias = "venv")]
        python: Option<PathBuf>,
        #[command(flatten)]
        lowering: LoweringArgs,
        /// keep PATH holding the session's source: the inputs that ran, in order
        ///
        /// for an editor's console, whose completion is asked of the module this file holds
        /// followed by the input being typed
        #[arg(long, value_name = "PATH")]
        session_file: Option<PathBuf>,
        /// tell an editor what the session reads standard input for, on a connection of its own
        ///
        /// `by repl` connects to PORT, on the loopback interface unless HOST names another
        /// machine, and writes a line of JSON there each time it waits for an input, the program
        /// reads standard input, an input joins the session, or an input finishes: a console that
        /// talks to it through pipes cannot tell otherwise whether a line it sends is an input or
        /// a line for the program. the first line carries the token `BY_REPL_EVENTS_TOKEN` holds,
        /// for the editor to know the connection is the session's. a line `{"interrupt": true}`
        /// the editor writes there interrupts the session as ctrl-c does, but on windows. the
        /// editor closing the connection is the end of the session's standard input
        #[arg(long, value_name = "[HOST:]PORT")]
        events: Option<EventsAddress>,
        /// start in MODULE, a module of the project named, or the path of a file of it, as `by
        /// run` takes one: it runs first, as `__main__`, and the session goes on from it with
        /// its names, as `python -i -m MODULE` and `python -i path/to/file.py` do
        ///
        /// the module's source is the session's first, and each input is checked and
        /// transpiled as its continuation, as the module itself, so a relative import resolves
        /// in an input as it does in the module. a file given by its path runs as a script, in
        /// no package, so a relative import fails in it at runtime as in python. its `def main`
        /// is a function like any other in a session: nothing calls it
        #[arg(long, value_name = "MODULE")]
        module: Option<ModuleName>,
        /// run against the project's own directories, which `by repl` always does, as `by run`
        /// does
        ///
        /// the default, taken for the clients that pass it. the working directory, `__file__`
        /// and a package's `__path__` are the project's, so what the session writes lands where
        /// python would put it. each `.by` module is imported from its transpile, kept in the
        /// user cache directory, by the session and by every python it starts
        #[arg(long)]
        in_place: bool,
        #[command(flatten)]
        source_roots: SourceRootArgs,
    },

    /// Start a new project.
    ///
    /// Writes a `pyproject.toml` that names the basedpython build backend, a
    /// `src` layout, and a python version the checker, the transpiler and the
    /// interpreter all agree on — so the project is installable, runnable and
    /// publishable from the moment it exists.
    Init {
        /// Where to create the project [default: the current directory]
        #[arg(value_name = "PATH")]
        path: Option<PathBuf>,
        /// The project's name [default: the directory's name]
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// Create a library: no entry point, the same packaging.
        #[arg(long, conflicts_with = "app")]
        lib: bool,
        /// Create an application, with an entry point `by run` uses. The default.
        #[arg(long)]
        app: bool,
        /// The python version to target
        /// [default: the version of the project environment's interpreter]
        #[arg(long, value_name = "VERSION")]
        python_version: Option<String>,
        /// Set up git's merges of the project, a new one or one already there:
        /// `by merge-driver` as the merge driver for its python and basedpython
        /// files and its `api.lock`, in its `.gitattributes` and the
        /// repository's git configuration. Asked on a terminal without this or
        /// `--no-git-merge`.
        #[arg(long, conflicts_with = "no_git_merge")]
        git_merge: bool,
        /// Leave git's merges of the project as they are.
        #[arg(long)]
        no_git_merge: bool,
        /// Don't create the new project's environment. Without this, `by init`
        /// runs `uv sync` in the new project, which creates its `.venv` on the
        /// python the project targets.
        #[arg(long)]
        no_sync: bool,
    },

    /// Build the project as python.
    ///
    /// The output is the whole project, not only the transpiled half: every `.by`
    /// file becomes a `.py`, and every other file — a hand-written `.py`, a
    /// `py.typed`, a template, a data file — is carried over to the same place.
    /// What the previous build wrote and this one did not is deleted.
    Build {
        /// minimum Python version the output must run on
        /// [default: the project's configured python version]
        #[arg(long, value_name = "VERSION")]
        min_version: Option<String>,
        /// Build one publishable wheel per python version, and a source
        /// distribution, into `dist/`.
        ///
        /// Each wheel is lowered to the version it is tagged for, so an
        /// installer hands every interpreter the best wheel it can use rather
        /// than one lowered to the oldest python the project supports. Needs
        /// `uv`, which does the packaging. A wheel holds what the project's
        /// configuration lays out, so it takes no `--source-root`.
        #[arg(long, conflicts_with_all = ["min_version", "print_manifest", "roots"])]
        wheels: bool,
        /// Where to write the output [default: `build` in the project root, or `dist` with `--wheels`]
        #[arg(short = 'o', long, value_name = "DIR")]
        out: Option<PathBuf>,
        /// Report what the build read and produced, as `<kind> <value>` lines.
        ///
        /// `input <path>` for every file the project is made of — what a source
        /// distribution has to carry to rebuild into the same thing —
        /// `laid-out {"destination": <path>, "source": <path>}` for every file of
        /// the tree laid out from one of them, `package <name>` for every
        /// top-level package that came out,
        /// `namespace-package <name>` for every namespace package the project
        /// declares at the top of a packaging root that came out, and
        /// `requires <specifier>` for every distribution the lowering makes the
        /// output import, such as `typing_extensions` for an older python.
        ///
        /// The packaging backend reads these lines. It also passes `--layout wheel`,
        /// which is for it alone and lays the tree out as a wheel installs it.
        #[arg(long)]
        print_manifest: bool,
        /// How the tree lays the project out: `wheel` lays the packages and top-level modules of
        /// the roots a wheel ships packages from out in one directory, as a wheel installs them,
        /// and `mirror` keeps every file at its path in the project.
        #[arg(long, value_name = "LAYOUT", hide = true)]
        layout: Option<BuildLayout>,
        /// Build as the packaging backend does, which runs on python VERSION: check the project
        /// against the packages in each `--packages-from`, then against its own environment where
        /// it has one, and fail only on an error in a file a wheel ships. VERSION is the python
        /// checked for where neither the project nor its environment says one.
        #[arg(long, value_name = "VERSION", hide = true, conflicts_with = "wheels")]
        packaging: Option<ruff_python_ast::PythonVersion>,
        /// A directory packages are installed in for the build, repeated for each one.
        #[arg(long, value_name = "DIR", hide = true, requires = "packaging")]
        packages_from: Vec<SystemPathBuf>,
        /// The format to print the build's diagnostics in, as `by check` takes it.
        ///
        /// They go to stderr whatever the format, among the lines saying what
        /// the build wrote, so a structured format is what lets a CI job or an
        /// editor read them out of the rest.
        #[arg(long, env = EnvVars::TY_OUTPUT_FORMAT)]
        output_format: Option<OutputFormat>,
        #[command(flatten)]
        lowering: LoweringArgs,
        #[command(flatten)]
        source_roots: SourceRootArgs,
    },

    /// Recompute the slots of a set of edited files in a build tree that
    /// already exists.
    ///
    /// What a debugger needs to give an edit to a program running out of the
    /// tree `by build` or `by compile` wrote, where nothing the user edits is
    /// the file the interpreter compiled: a `.by` because it was transpiled, a
    /// hand-written `.py` because it was copied. This produces what each file's
    /// slot in the tree should now hold, and the one `_by_sourcemap.py` that
    /// describes all of them together. A program `by run` runs is given one
    /// with `by retranspile` instead.
    ///
    /// It **writes nothing** and prints JSON. The caller writes the bytes,
    /// because the caller is the only one that can take the write back when the
    /// replacement it was for is refused.
    ///
    /// Editors should send `by/transpileForBuild` to the language server
    /// instead, which answers the same question out of a project database that
    /// is already warm. This is the same operation for everything that is not an
    /// editor — `bpd`, a script, a test.
    Restage {
        /// The build tree the program is running out of.
        #[arg(value_name = "BUILD_DIR")]
        build_directory: PathBuf,
        /// The files in the project that were edited. Name every file of one
        /// edit together: they share a sourcemap, and re-staging them one at a
        /// time answers with a map per file that each drop the others' entries.
        #[arg(value_name = "FILE", required = true)]
        files: Vec<PathBuf>,
        #[command(flatten)]
        source_roots: SourceRootArgs,
    },

    /// Transpile again the `.by` modules of a program `by run` runs that were saved
    /// since the run transpiled them.
    ///
    /// The program runs this itself, as it imports such a module: it is how a program run in
    /// place sees an edit. It writes each module's transpile into the run directory and prints,
    /// as json, where it is and its `.by` lines, or why it was refused.
    #[clap(hide = true)]
    Retranspile {
        /// The run directory in the run cache the program runs out of.
        #[arg(value_name = "RUN_DIR")]
        run: PathBuf,
        /// The `.by` modules to transpile again.
        #[arg(value_name = "FILE", required = true)]
        files: Vec<PathBuf>,
    },

    /// Collect the project's tests with pytest, as `by run pytest --collect-only` collects
    /// them, and write them as json.
    ///
    /// An error `by check` reports stops no collection, and a `.by` module that cannot be
    /// transpiled is collected as pytest collects a module python cannot compile. It prints what
    /// pytest prints.
    ///
    /// The language server runs this to draw its test tree. Collecting imports every test
    /// module and `conftest`, which runs the project's code.
    #[clap(hide = true, name = "collect-tests")]
    CollectTests {
        /// Where to write what was collected.
        #[arg(long, value_name = "FILE")]
        out: PathBuf,
        /// The interpreter to collect on, or the environment holding it, as `by run` takes it.
        #[arg(long, value_name = "PATH")]
        python: Option<PathBuf>,
        /// Run in a process group of its own, ended whole once standard input is closed, which
        /// is how a collection ends with the language server that runs it.
        #[arg(long)]
        until_stdin_closes: bool,
        #[command(flatten)]
        source_roots: SourceRootArgs,
    },

    /// Pack the python environment `by run` would run the project around the working directory
    /// in, for an editor on another machine to check the project against.
    ///
    /// For an editor whose project runs in a container, over ssh or in wsl: the `by` there runs
    /// this, the editor unpacks what it wrote, and names the directory it unpacked it into as
    /// `environment.python` to the language server it runs itself.
    ///
    /// Writes `environment.json` to `--out`, and `environment.zip` beside it unless the
    /// environment is the one the editor says it has.
    #[clap(hide = true)]
    ExportEnvironment {
        /// The directory to write to, made where there is none.
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
        /// The directory of the editor's machine the archive will be unpacked into, an absolute
        /// path as that machine writes one.
        #[arg(long, value_name = "PATH")]
        installed_at: String,
        /// The directory TO of the editor's machine holds the files the directory FROM of this one
        /// does, as its copy of the project. Repeatable.
        ///
        /// An editable install from under FROM, or a directory there that `PYTHONPATH` names, is
        /// read from under TO. One from anywhere else is packed with the environment, one that
        /// holds FROM included: what is imported from there, from under FROM too, is as it was
        /// when it was packed.
        #[arg(long, value_name = "FROM=TO")]
        map: Vec<String>,
        /// The `fingerprint` of the environment the editor has already, which is not packed again.
        #[arg(long, value_name = "FINGERPRINT")]
        unless: Option<String>,
        /// The interpreter to pack the environment of, or the environment holding it, as `by run`
        /// takes it.
        #[arg(long, value_name = "PATH")]
        python: Option<PathBuf>,
        #[command(flatten)]
        source_roots: SourceRootArgs,
    },

    /// Print, as json, the flags of the commands an editor starts `by` with that this `by`
    /// takes: what its language server answers `initialize` with under `experimental`.
    ///
    /// For an editor that starts a `by` other than the one whose language server it talks to,
    /// such as one on a remote machine or in a container. A `by` from before this command
    /// refuses it, which is the answer that it takes none of them.
    #[clap(hide = true, name = "command-line-flags")]
    Flags,

    /// Compile .by and .py files to native CPython extension modules.
    ///
    /// A function the compiler cannot lower natively is left to its interpreted
    /// definition rather than failing the build, so compilation is always
    /// partial-credit. `--verbose` reports each one and why.
    Compile {
        /// Files to compile. Defaults to every `.by` and `.py` file under the
        /// project root.
        #[arg(value_name = "FILE")]
        files: Vec<PathBuf>,
        /// Where to write the generated C and the extension modules
        /// [default: `build` in the project root].
        ///
        /// The same directory `by build` writes, and the same flag names it —
        /// `--output` is kept because it was the only spelling this command took.
        #[arg(
            short = 'o',
            long = "out",
            visible_alias = "output",
            value_name = "DIR"
        )]
        output: Option<PathBuf>,
        /// Report every function that was not lowered natively, with the reason.
        #[arg(long)]
        verbose: bool,
        /// Emit the generated C without invoking the C compiler.
        #[arg(long)]
        emit_c_only: bool,
        /// Fail the build when a compiled function has a gradual type.
        ///
        /// A contract about predictability rather than a speed switch: a
        /// gradual type still compiles, through python's object protocol, so it
        /// costs speed with nothing to say so.
        #[arg(long)]
        no_any: bool,
        /// Fail the build if *any* function is left to its interpreted
        /// definition, whatever the reason.
        ///
        /// Stricter than `--no-any`, and a different question: `--no-any` asks
        /// whether the module is fully typed, this asks whether it compiles
        /// entirely.
        #[arg(long)]
        require_native: bool,
        /// Leave out the import-time check that every class reported as compiled is
        /// the class standing under its own name.
        ///
        /// The check runs once per module at import and raises `ImportError` naming
        /// the class when what was installed is not what was emitted for it. It is on
        /// by default: a class that quietly leaves its interpreted definition standing
        /// answers exactly as that definition does, so nothing else detects one.
        #[arg(long)]
        no_verify_install: bool,
        /// Write a `<module>.annotated` report next to the generated C: each
        /// function's BIR, whether it is infallible, and for every function left
        /// interpreted, the reason why.
        #[arg(long)]
        annotate: bool,
        /// Have every call that skipped a lookup re-ask it at runtime, and abort
        /// naming the class and the member when the answer is not the body it
        /// was about to run.
        ///
        /// The compiler licenses a call to go straight to a compiled body when
        /// nothing can have put something else under the name — a class python
        /// can neither subclass nor rebind a method on, a receiver whose type
        /// still matches. A licence that is wrong is a silent wrong answer: an
        /// override that stops being seen, a rebinding nothing notices. This
        /// turns every one of those into a crash instead.
        ///
        /// It costs the lookup each licence exists to avoid, so it is for tests
        /// and for chasing a wrong answer, not for a build that has to be fast.
        #[arg(long)]
        licence_recheck: bool,
        /// The format to print the compile's diagnostics in, as `by check` takes it:
        /// what the check and the transpile report, and with `--verbose`, every
        /// function left to its interpreted definition.
        ///
        /// They go to stderr whatever the format, among the lines saying what
        /// the compile wrote, so a structured format is what lets a CI job or an
        /// editor read them out of the rest.
        #[arg(long, env = EnvVars::TY_OUTPUT_FORMAT)]
        output_format: Option<OutputFormat>,
        /// The lowering options a declined function's interpreted definition is
        /// transpiled with.
        ///
        /// A declined function *runs* from that source, so these are also the ones
        /// the python written beside the extension is lowered with, or the two would
        /// disagree about what they check. `.py` sources are their own fallback
        /// and are unaffected.
        #[command(flatten)]
        lowering: LoweringArgs,
        #[command(flatten)]
        source_roots: SourceRootArgs,
    },

    /// Merge a file as git's merge driver, which `by init --git-merge` sets up.
    ///
    /// git runs it for each python, basedpython or `api.lock` file both sides of
    /// a merge changed, as `by merge-driver %O %A %B %L %P %S %X %Y`. It merges
    /// lines as git does, resolves the conflicts whose sides change different
    /// things, and adds or drops the imports the merged code needs. `api.lock`
    /// is generated, so a merge that changed it on both sides is left
    /// conflicted, with how to generate it again.
    MergeDriver {
        /// The common ancestor's version (`%O`)
        base: PathBuf,
        /// Our version, which the result is written over (`%A`)
        ours: PathBuf,
        /// Their version (`%B`)
        theirs: PathBuf,
        /// The size of the conflict markers (`%L`)
        marker_size: NonZeroUsize,
        /// The path in the work tree the result is for (`%P`)
        path: PathBuf,
        /// The common ancestor's conflict label (`%S`)
        base_label: Option<String>,
        /// Our conflict label (`%X`)
        ours_label: Option<String>,
        /// Their conflict label (`%Y`)
        theirs_label: Option<String>,
    },

    /// Generate an api lockfile (`api.lock`) summarising the public type-level
    /// surface of the project.
    ///
    /// The file is one record per public symbol in a terse, line-oriented
    /// format. It is not meant to be parsed back into types — the goal is that
    /// any meaningful change to the public api shows up as a diff.
    GenerateApiFile {
        /// Where to write the lockfile. Defaults to `api.lock` in the project root.
        #[arg(short = 'o', long, value_name = "PATH")]
        output: Option<PathBuf>,
        /// Write the lockfile to stdout instead of a file.
        #[arg(long, conflicts_with = "output")]
        stdout: bool,
        /// Run the command within the given project directory.
        #[arg(long, value_name = "PROJECT")]
        project: Option<SystemPathBuf>,
        /// Path to your project's Python environment or interpreter.
        #[arg(long, value_name = "PATH", alias = "venv")]
        python: Option<SystemPathBuf>,
        /// Python version to generate the lockfile for, which its `#python:` header names.
        /// Defaults to the version the existing lockfile's header names, or the project's.
        #[arg(long, value_name = "VERSION", alias = "target-version", value_enum)]
        python_version: Option<PythonVersion>,
    },

    /// Transpile a file to stdout, or a whole directory in place (reads stdin if no path given).
    Transpile {
        /// file to transpile to stdout, or a directory to transpile in place
        /// (every `.by` → `.py` and `.byi` → `.pyi`, or the other way with `--reverse`)
        file: Option<PathBuf>,
        /// convert Python source into basedpython idioms (instead of the default by → py direction)
        #[arg(long)]
        reverse: bool,
        /// in a directory, replace a file that already exists where the output of another is
        /// written, and holds something else. without this it is kept, and the file it is the
        /// output of is skipped
        #[arg(long)]
        overwrite: bool,
        /// minimum Python version the output must run on
        /// [default: the project's configured python version]
        #[arg(long, value_name = "VERSION")]
        min_version: Option<String>,
        #[command(flatten)]
        lowering: LoweringArgs,
        #[command(flatten)]
        source_roots: SourceRootArgs,
    },
}

/// the directories a command resolves the project's modules from besides its own module roots,
/// as an editor's source roots, shared by every command that reads the project's modules
#[derive(Clone, Debug, Default, Parser)]
pub(crate) struct SourceRootArgs {
    /// a directory to resolve the project's modules from as one of its own, after the module roots
    /// its configuration or its layout gives: a source root, as an editor marks one. repeatable
    ///
    /// a relative path is taken from the working directory, a directory that is already a module
    /// root keeps its place, and a path that is no directory is skipped with a warning. a root
    /// inside the project is laid out with it, so a program `by run` runs has it on its
    /// `PYTHONPATH` after the project's module roots. one outside it is not, and an import from it
    /// is reported as `shadowed-first-party-module`, or in `by repl`, which leaves it out, as
    /// unresolved. a wheel and the project's `api.lock` hold only what its own module roots do
    #[arg(long = "source-root", value_name = "DIR")]
    pub(crate) roots: Vec<SystemPathBuf>,
}

/// where an editor listens for the events of a `by repl` session: `PORT` on the loopback
/// interface, or `HOST:PORT`, the host an address or a name, and an ipv6 address in brackets
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EventsAddress {
    pub(crate) host: String,
    pub(crate) port: u16,
}

impl std::str::FromStr for EventsAddress {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (host, port) = if let Some(rest) = text.strip_prefix('[') {
            let (host, port) = rest
                .split_once("]:")
                .ok_or("an ipv6 address in brackets has a `:` and a port behind it")?;
            // a name in brackets would be looked up as one
            if !host.contains(':') {
                return Err(format!(
                    "`{host}` is no ipv6 address, which brackets are for"
                ));
            }
            (host, port)
        } else {
            match text.rsplit_once(':') {
                None => ("127.0.0.1", text),
                Some((host, _)) if host.contains(':') => {
                    return Err(
                        "it is not `PORT` or `HOST:PORT`, where an ipv6 address goes in brackets, \
                         as in `[::1]:8000`"
                            .to_owned(),
                    );
                }
                Some((host, port)) => (host, port),
            }
        };
        if host.is_empty() {
            return Err("there is no host before the `:`".to_owned());
        }
        let port = port
            .parse()
            .map_err(|_| format!("`{port}` is not a port"))?;
        Ok(Self {
            host: host.to_owned(),
            port,
        })
    }
}

impl std::fmt::Display for EventsAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.host.contains(':') {
            write!(f, "[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{}:{}", self.host, self.port)
        }
    }
}

/// How the transpiler lowers a program, shared by `run`, `build` and
/// `transpile`. Every option here changes the emitted python, never the
/// checker's verdict.
#[derive(Clone, Debug, Default, Parser)]
pub(crate) struct LoweringArgs {
    /// which runtime type-soundness checks to insert: `default`, `all`
    /// (adds the opt-in `parameters` entry checks), `none`, or a
    /// comma-separated subset of `generic-calls`, `projections`,
    /// `iterations`, `assignments`, `returns`, `arguments`, `parameters`
    /// [default: the project's `build.soundness` for `build` and `compile`, else `default`]
    #[arg(long, value_name = "SPEC")]
    pub(crate) soundness: Option<String>,
    /// wrap every function with a `raises` clause in a runtime guard that
    /// fails when it raises something the clause does not include
    #[arg(long)]
    pub(crate) runtime_raises_checks: bool,
    /// leave a closure made inside a loop sharing the loop's one binding,
    /// as python does, instead of binding the values of the iteration it
    /// was made in
    #[arg(long)]
    pub(crate) no_unique_loop_bindings: bool,
    /// supply a `build:` stamp, as `NAME=VALUE`. repeatable. overrides
    /// whatever this build could have worked out for itself, which is what a
    /// CI job that knows its own commit wants
    #[arg(long = "stamp", value_name = "NAME=VALUE")]
    pub(crate) stamps: Vec<String>,
}

#[derive(Debug, Parser)]
#[expect(clippy::struct_excessive_bools)]
pub(crate) struct CheckCommand {
    /// List of files or directories to check.
    #[clap(
        help = "List of files or directories to check [default: the project root]",
        value_name = "PATH"
    )]
    pub paths: Vec<SystemPathBuf>,

    #[command(flatten)]
    pub(crate) source_roots: SourceRootArgs,

    /// Apply fixes to resolve errors.
    #[arg(long)]
    pub(crate) fix: bool,

    /// Adds `ty: ignore` comments to suppress all rule diagnostics.
    #[arg(long, conflicts_with("fix"))]
    pub(crate) add_ignore: bool,

    /// Path to a JSON diagnostic baseline (preview).
    #[arg(long, value_name = "PATH")]
    baseline: Option<SystemPathBuf>,

    /// Create or update the configured diagnostic baseline (preview).
    #[arg(long, conflicts_with_all = ["watch", "fix", "add_ignore"])]
    pub(crate) update_baseline: bool,

    /// Run the command within the given project directory.
    ///
    /// `pyproject.toml` and `ty.toml` files will be discovered by walking up the directory tree from the given project
    /// directory; once one is found, it is assumed to be the project root. If a project root is discovered and a virtual
    /// environment exists at `<project_root>/.venv`, it may be selected as the Python environment for the project.
    ///
    /// Other command-line arguments (such as relative paths) will be resolved relative to the current working directory.
    #[arg(long, value_name = "PROJECT")]
    pub(crate) project: Option<SystemPathBuf>,

    /// Path to your project's Python environment or interpreter.
    ///
    /// ty uses your Python environment to resolve third-party imports in your code.
    ///
    /// This can be a path to:
    ///
    /// - A Python interpreter, e.g. `.venv/bin/python3`
    /// - A virtual environment directory, e.g. `.venv`
    /// - A system Python [`sys.prefix`] directory, e.g. `/usr`
    ///
    /// If you're using a project management tool such as uv or you have an activated Conda or virtual
    /// environment, you should not generally need to specify this option.
    ///
    /// [`sys.prefix`]: https://docs.python.org/3/library/sys.html#sys.prefix
    #[arg(long, value_name = "PATH", alias = "venv")]
    python: Option<SystemPathBuf>,

    /// Custom directory to use for stdlib typeshed stubs.
    #[arg(long, value_name = "PATH", alias = "custom-typeshed-dir")]
    typeshed: Option<SystemPathBuf>,

    /// Additional path to use as a module-resolution source (can be passed multiple times).
    ///
    /// This is an advanced option that should usually only be used for first-party or third-party
    /// modules that are not installed into your Python environment in a conventional way.
    /// Use `--python` to point ty to your Python environment if it is in an unusual location.
    #[arg(long, value_name = "PATH")]
    extra_search_path: Option<Vec<SystemPathBuf>>,

    /// Python version to assume when resolving types.
    ///
    /// The Python version affects allowed syntax, type definitions of the standard library, and
    /// type definitions of first- and third-party modules that are conditional on the Python version.
    ///
    /// If a version is not specified on the command line or in a configuration file,
    /// ty will try the following techniques in order of preference to determine a value:
    /// 1. Check for the `project.requires-python` setting in a `pyproject.toml` file
    ///    and use the minimum version from the specified range
    /// 2. Try to infer the version from the configured or automatically discovered Python environment.
    ///    This will often be either a project-local `.venv` or a system interpreter on `PATH`.
    /// 3. Fall back to the latest stable Python version supported by ty (see `ty check --help` output)
    #[arg(long, value_name = "VERSION", alias = "target-version", value_enum)]
    python_version: Option<PythonVersion>,

    /// Target platform to assume when resolving types.
    ///
    /// This is used to specialize the type of `sys.platform` and will affect the visibility
    /// of platform-specific functions and attributes. If the value is set to `all`, no
    /// assumptions are made about the target platform. If unspecified, the current system's
    /// platform will be used.
    #[arg(long, value_name = "PLATFORM", alias = "platform")]
    python_platform: Option<String>,

    /// The defaults that rules and analysis settings start from.
    ///
    /// `strict` enables every diagnostic and every analysis option that buys soundness.
    /// `ty-compatible` uses ty's own defaults instead, leaving basedpython's diagnostics and
    /// analysis options off, so that a project reports what ty itself would report.
    #[arg(long, value_name = "PRESET", value_enum)]
    type_checking_preset: Option<TypeCheckingPreset>,

    #[clap(flatten)]
    pub(crate) verbosity: Verbosity,

    #[clap(flatten)]
    rules: RulesArg,

    #[clap(flatten)]
    config: ConfigsArg,

    /// The path to a `basedpython.toml` or `ty.toml` file to use for configuration.
    ///
    /// While ty configuration can be included in a `pyproject.toml` file, it is not allowed in this context.
    #[arg(long, env = EnvVars::TY_CONFIG_FILE, value_name = "PATH")]
    pub(crate) config_file: Option<SystemPathBuf>,

    /// The format to use for printing diagnostic messages.
    #[arg(long, env = EnvVars::TY_OUTPUT_FORMAT)]
    output_format: Option<OutputFormat>,

    /// Use exit code 1 if there are any warning-level diagnostics.
    ///
    /// Cannot be used in combination with `--exit-zero` or `--exit-zero-on-warning`.
    #[arg(long, conflicts_with = "exit_zero", default_missing_value = "true", num_args=0..1)]
    error_on_warning: Option<bool>,

    /// Always use exit code 0, even when there are error-level diagnostics.
    ///
    /// Cannot be used in combination with `--error-on-warning`.
    #[arg(long)]
    pub(crate) exit_zero: bool,

    /// Use exit code 0 if there are no error-level diagnostics.
    ///
    /// Cannot be used in combination with `--error-on-warning`.
    #[arg(long, conflicts_with = "error_on_warning")]
    exit_zero_on_warning: bool,

    /// Watch files for changes and recheck files related to the changed files.
    #[arg(long, short = 'W')]
    pub(crate) watch: bool,

    /// Check the project from scratch instead of asking a running language server.
    ///
    /// A server holding this project has already parsed and inferred it, and answers a
    /// check out of that in a fraction of the time. It only answers when the two agree
    /// about the configuration and there is nothing unsaved, so this is a way to rule the
    /// server out rather than a way to get a different answer.
    ///
    /// `BY_NO_PROJECT_SERVER` does the same, and also stops a server from listening.
    #[arg(long, help_heading = "Global options")]
    pub(crate) no_server: bool,

    /// Respect file exclusions via `.gitignore` and other standard ignore files.
    /// Use `--no-respect-ignore-files` to disable.
    #[arg(
        long,
        overrides_with("no_respect_ignore_files"),
        help_heading = "File selection",
        default_missing_value = "true",
        num_args = 0..1
    )]
    respect_ignore_files: Option<bool>,
    #[clap(long, overrides_with("respect_ignore_files"), hide = true)]
    no_respect_ignore_files: bool,

    /// Enforce exclusions, even for paths passed to ty directly on the command-line.
    /// Use `--no-force-exclude` to disable.
    #[arg(
        long,
        overrides_with("no_force_exclude"),
        help_heading = "File selection"
    )]
    force_exclude: bool,
    #[clap(long, overrides_with("force_exclude"), hide = true)]
    no_force_exclude: bool,

    /// Exclude files containing PEP 723 inline script metadata.
    /// ty checks scripts passed explicitly on the command line unless you use `--force-exclude`.
    /// Use `--include-scripts` to disable.
    #[arg(
        long,
        overrides_with("include_scripts"),
        help_heading = "File selection",
        default_missing_value = "true",
        num_args = 0..1
    )]
    exclude_scripts: Option<bool>,
    #[clap(long, overrides_with("exclude_scripts"), hide = true)]
    include_scripts: bool,

    /// Glob patterns for files and directories to exclude from type checking.
    ///
    /// The syntax is inspired by `.gitignore`. Relative patterns start at the current working
    /// directory, so `tests/` matches `./tests/` and `**/tests/` matches at any depth.
    /// A leading `/`, as in `/tests/`, denotes an absolute path.
    #[arg(long, help_heading = "File selection")]
    exclude: Option<Vec<String>>,

    /// Control when colored output is used.
    #[arg(
        long,
        value_name = "WHEN",
        help_heading = "Global options",
        display_order = 1000
    )]
    pub(crate) color: Option<TerminalColor>,

    /// Hide all progress outputs.
    ///
    /// For example, spinners or progress bars.
    #[arg(global = true, long, value_parser = clap::builder::BoolishValueParser::new(), help_heading = "Global options")]
    pub no_progress: bool,
}

impl CheckCommand {
    /// this check with `preset` where the command line names none, whatever the project configures
    pub(crate) fn with_default_preset(mut self, preset: TypeCheckingPreset) -> Self {
        self.type_checking_preset.get_or_insert(preset);
        self
    }

    pub(crate) fn force_exclude(&self) -> bool {
        resolve_bool_arg(self.force_exclude, self.no_force_exclude).unwrap_or_default()
    }

    pub(crate) fn into_options(self) -> Options {
        let rules = if self.rules.is_empty() {
            None
        } else {
            Some(
                self.rules
                    .into_iter()
                    .map(|(rule, level)| (RangedValue::cli(rule), RangedValue::cli(level)))
                    .collect(),
            )
        };

        // --no-respect-gitignore defaults to false and is set true by CLI flag. If passed, override config file
        // Otherwise, only pass this through if explicitly set (don't default to anything here to
        // make sure that doesn't take precedence over an explicitly-set config file value)
        let respect_ignore_files = self
            .no_respect_ignore_files
            .then_some(false)
            .or(self.respect_ignore_files);
        let exclude_scripts = self
            .include_scripts
            .then_some(false)
            .or(self.exclude_scripts);
        let error_on_warning = self
            .exit_zero_on_warning
            .then_some(false)
            .or(self.error_on_warning);
        let options = Options {
            type_checking_preset: self
                .type_checking_preset
                .map(|preset| RangedValue::cli(preset.into())),
            baseline: self.baseline.map(RelativePathBuf::cli),
            environment: Some(EnvironmentOptions {
                python_version: self.python_version.map(Into::into).map(RangedValue::cli),
                python_platform: self
                    .python_platform
                    .map(|platform| RangedValue::cli(platform.into())),
                python: self.python.map(RelativePathBuf::cli),
                typeshed: self.typeshed.map(RelativePathBuf::cli),
                extra_paths: self.extra_search_path.map(|extra_search_paths| {
                    extra_search_paths
                        .into_iter()
                        .map(RelativePathBuf::cli)
                        .collect()
                }),
                ..EnvironmentOptions::default()
            }),
            terminal: Some(TerminalOptions {
                output_format: self
                    .output_format
                    .map(|output_format| RangedValue::cli(output_format.into())),
                error_on_warning,
            }),
            src: Some(SrcOptions {
                respect_ignore_files,
                exclude_scripts: exclude_scripts.map(RangedValue::cli),
                exclude: self.exclude.map(|excludes| {
                    RangedValue::cli(excludes.iter().map(RelativeGlobPattern::cli).collect())
                }),
                ..SrcOptions::default()
            }),
            rules,
            ..Options::default()
        };
        // Merge with options passed in via --config
        options.combine(self.config.into_options().unwrap_or_default())
    }
}

#[derive(Debug, Parser)]
pub(crate) struct ServerCommand {
    /// Print the absolute path to the ty executable to use for the current folder.
    ///
    /// Discover the project from the current working directory. Use `environment.python` if it
    /// is configured; otherwise, discover the Python environment in the normal order.
    /// Print the path to ty if it is installed there.
    /// If project discovery fails, use the current working directory as the discovery root.
    /// Exit with status 0 if ty is found, 1 if discovery fails, or 2 on an unexpected error.
    #[arg(long, hide = true)]
    pub(crate) find_executable: bool,
}

/// a module of the project, by its dotted name, as `by run` and `by repl --module` take one
///
/// a type of its own rather than a `String`, so that the command line `by` describes to an
/// editor says which values are modules from the parser itself: see `command_line`
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModuleName(String);

impl From<String> for ModuleName {
    fn from(name: String) -> Self {
        Self(name)
    }
}

impl std::ops::Deref for ModuleName {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

/// a rule, by its name, or `all`, as `--error`, `--warn`, `--ignore` and `by explain rule` take
/// one: a type of its own for the reason [`ModuleName`] is
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RuleName(String);

impl From<String> for RuleName {
    fn from(name: String) -> Self {
        Self(name)
    }
}

impl std::ops::Deref for RuleName {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

/// A list of rules to enable or disable with a given severity.
///
/// This type is used to parse the `--error`, `--warn`, and `--ignore` arguments
/// while preserving the order in which they were specified (arguments last override previous severities).
#[derive(Debug)]
pub(crate) struct RulesArg(Vec<(String, lint::Level)>);

impl RulesArg {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn into_iter(self) -> impl Iterator<Item = (String, lint::Level)> {
        self.0.into_iter()
    }
}

impl clap::FromArgMatches for RulesArg {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, Error> {
        let mut rules = Vec::new();

        for (level, arg_id) in [
            (lint::Level::Ignore, "ignore"),
            (lint::Level::Warn, "warn"),
            (lint::Level::Error, "error"),
        ] {
            let indices = matches.indices_of(arg_id).into_iter().flatten();
            let levels = matches.get_many::<RuleName>(arg_id).into_iter().flatten();
            rules.extend(
                indices
                    .zip(levels)
                    .map(|(index, rule)| (index, rule, level)),
            );
        }

        // Sort by their index so that values specified later override earlier ones.
        rules.sort_by_key(|(index, _, _)| *index);

        Ok(Self(
            rules
                .into_iter()
                .map(|(_, rule, level)| (rule.0.clone(), level))
                .collect(),
        ))
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), Error> {
        self.0 = Self::from_arg_matches(matches)?.0;
        Ok(())
    }
}

impl clap::Args for RulesArg {
    fn augment_args(cmd: clap::Command) -> clap::Command {
        const HELP_HEADING: &str = "Enabling / disabling rules";

        cmd.arg(
            clap::Arg::new("error")
                .long("error")
                .action(ArgAction::Append)
                .help(
                    "Treat the given rule as having severity 'error'. \
                    Can be specified multiple times. \
                    Use 'all' to apply to all rules.",
                )
                .value_name("RULE")
                .value_parser(clap::value_parser!(RuleName))
                .help_heading(HELP_HEADING),
        )
        .arg(
            clap::Arg::new("warn")
                .long("warn")
                .action(ArgAction::Append)
                .help(
                    "Treat the given rule as having severity 'warn'. \
                    Can be specified multiple times. \
                    Use 'all' to apply to all rules.",
                )
                .value_name("RULE")
                .value_parser(clap::value_parser!(RuleName))
                .help_heading(HELP_HEADING),
        )
        .arg(
            clap::Arg::new("ignore")
                .long("ignore")
                .action(ArgAction::Append)
                .help(
                    "Disables the rule. \
                    Can be specified multiple times. \
                    Use 'all' to apply to all rules.",
                )
                .value_name("RULE")
                .value_parser(clap::value_parser!(RuleName))
                .help_heading(HELP_HEADING),
        )
    }

    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        Self::augment_args(cmd)
    }
}

/// how `by build` lays the project out in its tree
#[derive(Copy, Clone, Hash, Debug, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
pub(crate) enum BuildLayout {
    /// the packages and top-level modules of the roots a wheel ships packages from, in one
    /// directory, as a wheel installs them
    Wheel,
    /// every file at its path in the project
    Mirror,
}

/// The defaults that `rules` and `analysis` start from.
#[derive(Copy, Clone, Hash, Debug, PartialEq, Eq, PartialOrd, Ord, Default, clap::ValueEnum)]
pub enum TypeCheckingPreset {
    /// Enable every diagnostic, and every analysis option that buys soundness (default).
    #[default]
    #[value(name = "strict")]
    Strict,

    /// Use ty's own defaults, leaving basedpython's diagnostics and analysis options off.
    #[value(name = "ty-compatible")]
    TyCompatible,
}

impl From<TypeCheckingPreset> for ty_python_semantic::TypeCheckingPreset {
    fn from(preset: TypeCheckingPreset) -> ty_python_semantic::TypeCheckingPreset {
        match preset {
            TypeCheckingPreset::Strict => Self::Strict,
            TypeCheckingPreset::TyCompatible => Self::TyCompatible,
        }
    }
}

/// The diagnostic output format.
#[derive(Copy, Clone, Hash, Debug, PartialEq, Eq, PartialOrd, Ord, Default, clap::ValueEnum)]
pub enum OutputFormat {
    /// Print diagnostics verbosely, with context and helpful hints (default).
    ///
    /// Diagnostic messages may include additional context and
    /// annotations on the input to help understand the message.
    #[default]
    #[value(name = "full")]
    Full,
    /// Print diagnostics concisely, one per line.
    ///
    /// This will guarantee that each diagnostic is printed on
    /// a single line. Only the most important or primary aspects
    /// of the diagnostic are included. Contextual information is
    /// dropped.
    #[value(name = "concise")]
    Concise,
    /// Print diagnostics in the JSON format expected by GitLab Code Quality reports.
    #[value(name = "gitlab")]
    Gitlab,
    /// Print diagnostics in the format used by GitHub Actions workflow error annotations.
    #[value(name = "github")]
    Github,
    /// Print diagnostics as a JUnit-style XML report.
    #[value(name = "junit")]
    Junit,
    /// Print diagnostics as a SARIF report.
    #[value(name = "sarif")]
    Sarif,
}

impl From<OutputFormat> for ty_project::metadata::options::OutputFormat {
    fn from(format: OutputFormat) -> ty_project::metadata::options::OutputFormat {
        match format {
            OutputFormat::Full => Self::Full,
            OutputFormat::Concise => Self::Concise,
            OutputFormat::Gitlab => Self::Gitlab,
            OutputFormat::Github => Self::Github,
            OutputFormat::Junit => Self::Junit,
            OutputFormat::Sarif => Self::Sarif,
        }
    }
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub(crate) enum HelpFormat {
    Text,
    Json,
}

/// A TOML `<KEY> = <VALUE>` pair
/// (such as you might find in a `ty.toml` configuration file)
/// overriding a specific configuration option.
///
/// Overrides of individual settings using this option always take precedence
/// over all configuration files.
#[derive(Debug, Clone)]
pub(crate) struct ConfigsArg(Option<Options>);

impl clap::FromArgMatches for ConfigsArg {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, Error> {
        let combined = matches
            .get_many::<String>("config")
            .into_iter()
            .flatten()
            .map(|s| {
                Options::from_toml_str(s, ValueSource::Cli)
                    .map_err(|err| Error::raw(ErrorKind::InvalidValue, err.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .reduce(|acc, item| item.combine(acc));
        Ok(Self(combined))
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), Error> {
        self.0 = Self::from_arg_matches(matches)?.0;
        Ok(())
    }
}

impl clap::Args for ConfigsArg {
    fn augment_args(cmd: clap::Command) -> clap::Command {
        cmd.arg(
            clap::Arg::new("config")
                .short('c')
                .long("config")
                .value_name("CONFIG_OPTION")
                .help("A TOML `<KEY> = <VALUE>` pair overriding a specific configuration option.")
                .long_help(
                    "
A TOML `<KEY> = <VALUE>` pair (such as you might find in a `ty.toml` configuration file)
overriding a specific configuration option.

Overrides of individual settings using this option always take precedence
over all configuration files.",
                )
                .action(ArgAction::Append),
        )
    }

    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        Self::augment_args(cmd)
    }
}

impl ConfigsArg {
    fn into_options(self) -> Option<Options> {
        self.0
    }
}

#[derive(Debug, clap::Subcommand)]
pub(crate) enum ExplainCommand {
    /// Explain a rule (or all rules).
    Rule {
        /// Rule to explain
        ///
        /// Defaults to all rules if omitted.
        #[arg(hide_possible_values = true)]
        rule: Option<RuleName>,

        /// Output format
        #[arg(long, value_enum, default_value = "text")]
        output_format: HelpFormat,
    },
}

fn resolve_bool_arg(yes: bool, no: bool) -> Option<bool> {
    match (yes, no) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        (false, false) => None,
        (..) => unreachable!("Clap should make this impossible"),
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::{Cli, EventsAddress};

    #[test]
    fn an_events_address_is_a_port_with_the_host_it_is_on() {
        for (text, host, port, shown) in [
            ("8000", "127.0.0.1", 8000, "127.0.0.1:8000"),
            (
                "host.docker.internal:1",
                "host.docker.internal",
                1,
                "host.docker.internal:1",
            ),
            ("10.0.0.2:65535", "10.0.0.2", 65535, "10.0.0.2:65535"),
            ("[::1]:8000", "::1", 8000, "[::1]:8000"),
        ] {
            let address: EventsAddress = text.parse().unwrap();
            assert_eq!((&*address.host, address.port), (host, port), "{text}");
            assert_eq!(address.to_string(), shown);
        }
        for (text, reason) in [
            ("", "`` is not a port"),
            (":8000", "no host"),
            ("[]:8000", "`` is no ipv6 address"),
            ("[host]:8000", "`host` is no ipv6 address"),
            ("::1:8000", "`[::1]:8000`"),
            ("http://host:8000", "`HOST:PORT`"),
            ("[::1]", "a `:` and a port behind it"),
            ("[::1]8000", "a `:` and a port behind it"),
            ("[a:8000", "a `:` and a port behind it"),
            ("host", "`host` is not a port"),
            ("host:", "`` is not a port"),
            ("host:65536", "`65536` is not a port"),
        ] {
            let error = text.parse::<EventsAddress>().unwrap_err();
            assert!(error.contains(reason), "{text:?}: {error}");
        }
    }

    /// what the language server tells an editor `by` takes on its command line is what it
    /// takes: each flag it names is a flag of the command it names it under
    #[test]
    fn the_language_server_names_only_flags_the_command_line_takes() {
        let cli = Cli::command();
        let of_flags = ty_server::COMMAND_LINE_FLAGS
            .into_iter()
            .map(|(name, flags)| (name, flags.to_vec()))
            .chain(
                ty_server::FLAG_FEATURES
                    .iter()
                    .map(|(name, flag, _)| (*name, vec![*flag])),
            );
        for (name, flags) in of_flags {
            let command = cli
                .find_subcommand(name)
                .unwrap_or_else(|| panic!("`by` has no command `{name}`"));
            for flag in flags {
                // `sessionFile` is `--session-file`
                let long: String = flag
                    .chars()
                    .flat_map(|c| {
                        [
                            c.is_ascii_uppercase().then_some('-'),
                            Some(c.to_ascii_lowercase()),
                        ]
                    })
                    .flatten()
                    .collect();
                assert!(
                    command
                        .get_arguments()
                        .any(|argument| argument.get_long() == Some(long.as_str())),
                    "`by {name}` has no `--{long}`, which the language server says it takes as `{flag}`"
                );
            }
        }
    }
}
