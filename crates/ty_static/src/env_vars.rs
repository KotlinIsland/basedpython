use ruff_macros::attribute_env_vars_metadata;

/// Declares all environment variable used throughout `ty` and its crates.
pub struct EnvVars;

#[attribute_env_vars_metadata]
impl EnvVars {
    /// If set, ty will use this value as the log level for its `--verbose` output.
    /// Accepts any filter compatible with the `tracing_subscriber` crate.
    ///
    /// For example:
    ///
    /// - `TY_LOG=ty=debug` is the equivalent of `-vv` to the command line
    /// - `TY_LOG=trace` will enable all trace-level logging.
    ///
    /// See the [tracing documentation](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html#example-syntax)
    /// for more.
    pub const TY_LOG: &'static str = "TY_LOG";

    /// If set to `"1"` or `"true"`, ty will enable flamegraph profiling.
    /// This creates a `tracing.folded` file that can be used to generate flame graphs
    /// for performance analysis.
    pub const TY_LOG_PROFILE: &'static str = "TY_LOG_PROFILE";

    /// Control memory usage reporting format after ty execution.
    ///
    /// Accepted values:
    ///
    /// * `short` - Display short memory report
    /// * `full` - Display full memory report
    /// * `json` - Display machine-readable JSON format and suppress workspace diagnostics
    #[attr_hidden]
    pub const TY_MEMORY_REPORT: &'static str = "TY_MEMORY_REPORT";

    /// Perturbs constraint-set variable ordering to help detect order-dependent inference.
    ///
    /// Set to `reverse` to reverse builder-local IDs, or to an integer to select an arbitrary
    /// permutation of the naturally chosen variable ordering.
    #[attr_hidden]
    pub const TY_CONSTRAINT_SET_ORDER: &'static str = "TY_CONSTRAINT_SET_ORDER";

    /// Specifies an upper limit for the number of tasks ty is allowed to run in parallel.
    ///
    /// For example, how many files should be checked in parallel.
    /// This isn't the same as a thread limit. ty may spawn additional threads
    /// when necessary, e.g. to watch for file system changes or a dedicated UI thread.
    pub const TY_MAX_PARALLELISM: &'static str = "TY_MAX_PARALLELISM";

    /// Path to a `ty.toml` configuration file to use.
    ///
    /// When set, ty will use this file for configuration instead of
    /// discovering project configuration files automatically.
    ///
    /// Equivalent to the `--config-file` command-line argument.
    pub const TY_CONFIG_FILE: &'static str = "TY_CONFIG_FILE";

    /// The format to use for printing diagnostic messages.
    ///
    /// When set, ty will use this format for output instead of the default.
    ///
    /// Accepts the same values as the `--output-format` command-line argument.
    pub const TY_OUTPUT_FORMAT: &'static str = "TY_OUTPUT_FORMAT";

    /// Disable the project server: the language server answering `by` command lines.
    ///
    /// A server started for a project holds it parsed and inferred, and a `by check` in that
    /// project asks the server rather than doing the work again. Set this to `1` to switch
    /// that off — on a command line, so it checks for itself, and on a server, so it does
    /// not open the socket that makes it reachable.
    ///
    /// Equivalent to the `--no-server` command-line argument.
    pub const BY_NO_PROJECT_SERVER: &'static str = "BY_NO_PROJECT_SERVER";

    /// report the tests pytest, or django's `manage.py test`, runs under `by run` as service
    /// messages, `TeamCity`'s protocol
    ///
    /// set this to `teamcity` for an IDE's test runner to read the run: a suite for each test
    /// file, named by the `.by` it was transpiled from, and one for each class in it, each test
    /// with its pytest node id and where it is in the `.by`, and a failing `==` or `assertEqual`
    /// with what each side was. a test pytest-xdist's workers run is reported by the pytest that
    /// started them. any other value is refused
    pub const BY_TEST_REPORTER: &'static str = "BY_TEST_REPORTER";

    /// run the browser tests of pytest-playwright under `by run pytest` in a browser that is
    /// already running
    ///
    /// set this to the websocket address of a playwright server, as `playwright run-server`
    /// prints it, and the tests connect to it where they would launch a browser. a project that
    /// defines pytest-playwright's `connect_options` fixture itself decides that instead, and the
    /// workers of pytest-xdist launch browsers of their own
    pub const BY_PLAYWRIGHT_ENDPOINT: &'static str = "BY_PLAYWRIGHT_ENDPOINT";

    /// the token `by repl --events` sends first on the connection it makes to an editor
    ///
    /// an editor listening for a session's events sets this to a value nothing else can guess,
    /// and takes the connection whose first line carries it as the session's. the program the
    /// session runs does not see it
    pub const BY_REPL_EVENTS_TOKEN: &'static str = "BY_REPL_EVENTS_TOKEN";

    /// Enable and configure uv integration.
    ///
    /// When set to `scripts`, ty uses [uv](https://docs.astral.sh/uv/) to create and update a
    /// Python environment for each script with [inline metadata](https://peps.python.org/pep-0723/).
    ///
    /// When set to `1` or `true`, ty also uses uv to discover the workspace root and its Python
    /// environment.
    ///
    /// Set to `off` to disable all uv integration, even when `project-manager.project` or
    /// `project-manager.script` is set to `"uv"`. An explicit `TY_UV` takes precedence over ty
    /// configuration.
    pub const TY_UV: &'static str = "TY_UV";

    /// The path to the uv executable.
    ///
    /// ty uses this path instead of looking uv up on the `PATH`, both for
    /// workspace discovery and scripts (when uv integration is enabled) and for the
    /// editor action that adds a dependency by running `uv add`.
    #[attr_hidden]
    pub const UV: &'static str = "UV";

    /// Used to detect an activated virtual environment.
    pub const VIRTUAL_ENV: &'static str = "VIRTUAL_ENV";

    /// the interpreter `by run` executes the transpiled program on, and the
    /// version `by init` targets a new project at, where the project has no
    /// environment of its own
    ///
    /// the project's environment — its `environment.python`, an activated
    /// virtual or Conda environment, or a `.venv` beside its `pyproject.toml` —
    /// wins over it, and it wins over a bare `python3` on `PATH`. the
    /// `--python` of `by run` overrides both
    pub const PYTHON: &'static str = "PYTHON";

    /// Adds additional directories to ty's search paths.
    /// The format is the same as the shell’s PATH:
    /// one or more directory pathnames separated by os appropriate pathsep
    /// (e.g. colons on Unix or semicolons on Windows).
    pub const PYTHONPATH: &'static str = "PYTHONPATH";

    /// Used to determine the name of the active Conda environment.
    pub const CONDA_DEFAULT_ENV: &'static str = "CONDA_DEFAULT_ENV";

    /// The path to the active Conda or Pixi environment. If it contains no Python interpreter,
    /// ty continues searching, including in the project's `.venv`.
    /// A non-empty `VIRTUAL_ENV` takes precedence.
    pub const CONDA_PREFIX: &'static str = "CONDA_PREFIX";

    /// Used to determine the root install path of Conda.
    pub const CONDA_ROOT: &'static str = "_CONDA_ROOT";

    // Externally defined environment variables

    /// Controls color in `ty check` diagnostics when stdout is a terminal.
    ///
    /// Setting this to `0` disables color. Any other non-empty value enables color, even if
    /// `TERM=dumb`. An empty value has the same effect as leaving the variable unset.
    ///
    /// An explicit `--color=always` or `--color=never` takes precedence, as does a non-empty
    /// `NO_COLOR`, `FORCE_COLOR`, or `CLICOLOR_FORCE` environment variable.
    pub const CLICOLOR: &'static str = "CLICOLOR";

    /// Alias for [`FORCE_COLOR`](#force_color).
    pub const CLICOLOR_FORCE: &'static str = "CLICOLOR_FORCE";

    /// Controls color in `ty check` diagnostics, including when piped.
    ///
    /// Setting this to any non-empty value (including `0`) forces color. An empty value has the
    /// same effect as leaving the variable unset. All of the following have higher precedence:
    /// setting the `NO_COLOR` environment variable to a non-empty value, passing `--color=always`,
    /// or passing `--color=never`.
    pub const FORCE_COLOR: &'static str = "FORCE_COLOR";

    /// Controls color in `ty check` diagnostics, including when piped.
    ///
    /// Setting this to any non-empty value (including `0`) disables color in diagnostics.
    /// Setting it to an empty value causes ty to defer to other environment variables and heuristics
    /// such as whether stdout is a tty.
    ///
    /// Passing `--color always` or `--color never` takes precedence over this environment variable.
    pub const NO_COLOR: &'static str = "NO_COLOR";

    /// In automatic mode, `ty check` uses color when stdout is a terminal unless `TERM` is
    /// exactly `dumb`. An empty or unset `TERM` allows color on a terminal. An explicit
    /// `--color=always` or `--color=never` takes precedence, as does a non-empty `NO_COLOR`,
    /// `FORCE_COLOR`, `CLICOLOR_FORCE`, or `CLICOLOR` environment variable.
    pub const TERM: &'static str = "TERM";

    /// Specifies an upper limit for the number of threads ty uses when performing work in parallel.
    /// Equivalent to `TY_MAX_PARALLELISM`.
    ///
    /// This is a standard Rayon environment variable.
    pub const RAYON_NUM_THREADS: &'static str = "RAYON_NUM_THREADS";

    /// Path to user-level configuration directory on Unix systems.
    pub const XDG_CONFIG_HOME: &'static str = "XDG_CONFIG_HOME";
}
