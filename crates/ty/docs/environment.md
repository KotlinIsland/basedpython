# Environment variables

ty defines and respects the following environment variables:

### `BY_NO_PROJECT_SERVER`

Disable the project server: the language server answering `by` command lines.

A server started for a project holds it parsed and inferred, and a `by check` in that
project asks the server rather than doing the work again. Set this to `1` to switch
that off — on a command line, so it checks for itself, and on a server, so it does
not open the socket that makes it reachable.

Equivalent to the `--no-server` command-line argument.

### `BY_REPL_EVENTS_TOKEN`

the token `by repl --events` sends first on the connection it makes to an editor

an editor listening for a session's events sets this to a value nothing else can guess,
and takes the connection whose first line carries it as the session's. the program the
session runs does not see it

### `BY_TEST_REPORTER`

report the tests pytest, or django's `manage.py test`, runs under `by run` as service
messages, `TeamCity`'s protocol

set this to `teamcity` for an IDE's test runner to read the run: a suite for each test
file, named by the `.by` it was transpiled from, and one for each class in it, each test
with its pytest node id and where it is in the `.by`, and a failing `==` or `assertEqual`
with what each side was. a test pytest-xdist's workers run is reported by the pytest that
started them. any other value is refused

### `TY_CONFIG_FILE`

Path to a `ty.toml` configuration file to use.

When set, ty will use this file for configuration instead of
discovering configuration files automatically.

Equivalent to the `--config-file` command-line argument.

### `TY_LOG`

If set, ty will use this value as the log level for its `--verbose` output.
Accepts any filter compatible with the `tracing_subscriber` crate.

For example:

- `TY_LOG=ty=debug` is the equivalent of `-vv` to the command line
- `TY_LOG=trace` will enable all trace-level logging.

See the [tracing documentation](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html#example-syntax)
for more.

### `TY_LOG_PROFILE`

If set to `"1"` or `"true"`, ty will enable flamegraph profiling.
This creates a `tracing.folded` file that can be used to generate flame graphs
for performance analysis.

### `TY_MAX_PARALLELISM`

Specifies an upper limit for the number of tasks ty is allowed to run in parallel.

For example, how many files should be checked in parallel.
This isn't the same as a thread limit. ty may spawn additional threads
when necessary, e.g. to watch for file system changes or a dedicated UI thread.

### `TY_OUTPUT_FORMAT`

The format to use for printing diagnostic messages.

When set, ty will use this format for output instead of the default.

Accepts the same values as the `--output-format` command-line argument.

## Externally-defined variables

ty also reads the following externally defined environment variables:

### `CONDA_DEFAULT_ENV`

Used to determine the name of the active Conda environment.

### `CONDA_PREFIX`

Used to detect the path of an active Conda environment.
If both `VIRTUAL_ENV` and `CONDA_PREFIX` are present, `VIRTUAL_ENV` will be preferred.

### `PYTHON`

the interpreter `by run` executes the transpiled program on, and the
version `by init` targets a new project at, where the project has no
environment of its own

the project's environment — its `environment.python`, an activated
virtual or Conda environment, or a `.venv` beside its `pyproject.toml` —
wins over it, and it wins over a bare `python3` on `PATH`. the
`--python` of `by run` overrides both

### `PYTHONPATH`

Adds additional directories to ty's search paths.
The format is the same as the shell’s PATH:
one or more directory pathnames separated by os appropriate pathsep
(e.g. colons on Unix or semicolons on Windows).

### `RAYON_NUM_THREADS`

Specifies an upper limit for the number of threads ty uses when performing work in parallel.
Equivalent to `TY_MAX_PARALLELISM`.

This is a standard Rayon environment variable.

### `VIRTUAL_ENV`

Used to detect an activated virtual environment.

### `XDG_CONFIG_HOME`

Path to user-level configuration directory on Unix systems.

### `_CONDA_ROOT`

Used to determine the root install path of Conda.

