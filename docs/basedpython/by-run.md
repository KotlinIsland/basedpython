# running programs

```sh
by run MODULE [ARGS...]             # run a module, as `python -m MODULE` does
by run path/to/file.by [ARGS...]    # run a file as a script
by run                              # run the configured entry point
by run MODULE --min-version 3.12    # target a specific python version
```

`by run` type-checks the project, transpiles its `.by` modules and runs the program. a
program with check errors is not run. warnings do not stop it

the program runs in the current directory and imports the project's modules from the
project itself. the transpiled files are kept in a cache, not in the project

a project without `.by` files runs as python runs it, so `by run manage.py migrate`
works in a python django project

## choosing what runs

an argument is a path when it contains a path separator, or when it names an existing
`.by` or `.py` file. any other argument is a module name

- a module runs as `python -m MODULE` runs it, with the project root first on
    `sys.path`
- a file runs as `python path/to/file.py` runs it: as `__main__`, in no package, with
    its own directory first on `sys.path`. relative imports fail in it, as in python

a path that names no file is refused before the project is checked, and `by run` exits
2:

```console
$ by run tools/nothere.py
by: can't open file '/home/me/site/tools/nothere.py': [Errno 2] No such file or directory
```

a file the build excludes, or one outside the project, is refused too

the module can be left out when the project configures an entry point:

```toml
[tool.basedpython.run]
main = "app.cli"
```

## arguments

everything after `MODULE` is passed to the program as `sys.argv[1:]`, options
included: `by run main --name asdf`. to pass arguments to the configured entry point,
name it: `by run app.cli --name asdf`

`-h` or `--help` right after `MODULE` prints the help of `by run`. write
`by run main -- --help` for the program's own

when the program has a [`main` function](features/main-function.md), its arguments are
parsed into the function's parameters

## the interpreter

`by run` uses the project's environment, the same one `by check` resolves imports
against (see [running on the right python](packaging.md#running-on-the-right-python)).
`--python PATH` picks another interpreter or environment for one run. a bare name such
as `python3.14` is found on `PATH`

the output targets the interpreter's version. `--min-version` targets an older one. a
`--min-version` newer than the interpreter is refused, and so is an interpreter older
than the python version the project declares, unless `--min-version` is passed

## where the program runs

- the working directory is the directory `by run` was started in
- `__file__` of a `.by` module is the `.by` file, and `__path__` of a package is its
    directory in the project
- tracebacks, warnings and `inspect` show the `.by` file and its lines
- `sys.argv[0]` of a script is its path as it was typed

files the program writes next to its modules land in the project:

```console
$ by run manage.py makemigrations app
Migrations for 'app':
  app/migrations/0001_initial.py
    + Create model Widget
```

the project's search paths come before the standard library and the installed packages:
first the configured extra paths, then `PYTHONPATH`, then the module roots. a project
module named like a standard library module therefore replaces it

a directory that holds a basedpython module and no `__init__` is imported as a regular
package with an empty `__init__`, not as a namespace package

these projects are refused:

- one where a `.by` and a `.py` file are the same module
- one with a module named `_by_runtime`, `_by_runner`, `_by_boot` or `_by_launch`
- one that imports a module the build leaves out, such as an excluded file or a symbolic
    link. the check reports the import as `shadowed-first-party-module`

hidden directories (`.git`, `.venv` and so on) and build outputs are never project
source

## the cache

transpiled modules are kept in `$XDG_CACHE_HOME/ty`, or `~/.cache/ty`, or
`%LOCALAPPDATA%\ty\cache` on windows. an unchanged module is not transpiled again

each project keeps the files of its 8 most recent runs and of any run still going. the
cache of a project that has not run for 30 days is removed. a daemon that closes all
its inherited file descriptors can lose its cached modules. its next import of one then
raises an `ImportError` that says so

## child processes

python processes the program starts can import the project's `.by` modules too:
`subprocess` with `sys.executable`, `multiprocessing` workers and django's autoreloader

`by run` sets this up through `PYTHONPATH`. a child process cannot import `.by` modules
when it is started:

- with `-E`, `-I` or `-S`
- with an environment that has no `PYTHONPATH`
- with an older python than the program was transpiled for

`pkgutil.iter_modules` lists `.by` modules, so django finds management commands written
in basedpython

## editing while the program runs

a `.by` file saved while the program runs is checked and transpiled again when a module
is next imported from it or reloaded. a `.by` module added while the program runs can
be imported too

- when the new version, or a module that imports it, does not check, the program keeps
    using the old version and prints the reason once
- when it does not parse, importing it raises `SyntaxError`
- `build:` stamps that `by` computes are computed again. a stamp given with `--stamp`
    is kept
- nothing is transpiled again while the project has a `.by` and a `.py` file that are
    the same module

## tests

`by run pytest`, `by run unittest discover` and `by run manage.py test` find `.by` test
modules as they find `.py` ones. a custom test runner that does not use unittest's
discovery finds only `.py` tests

pytest 8.0 or later is required. name a test by its `.by` path:

```console
$ by run pytest tests/test_calc.by::test_add
$ by run pytest --lf
```

- a `.by` file is a test module when the `.py` file of the same name would be, so
    `python_files` applies
- assertions are rewritten, and failures are reported at the `.by` line
- `conftest.by` works like `conftest.py`
- `__init__.by` makes a directory a package, with its `setup_module` and
    `teardown_module`
- `--doctest-modules` collects the doctests of `.by` modules
- pytest-xdist workers run `.by` tests

a run that names tests by node id starts at most one pytest-xdist worker per node id,
whatever `-n` says. a node id counts once, however many parametrized cases it selects.
a run of one node id does not use pytest-xdist at all, so a debugger can attach to it:

- `worker_id` is `master`, and `PYTEST_XDIST_WORKER` and `workerinput` are not set
- `pytest_configure_node` hooks do not run
- a test that ends the interpreter ends the run

runs of files or directories, `--dist each` and workers given only with `--tx` start
the number of workers they ask for

## debuggers

`--launcher PATH` starts the program through another program, such as a debugger (see
[debugging](features/debugger.md)). the launcher is started once, as:

```text
PATH <interpreter> <runner> [--path DIR...] MODULE [ARGS...]
```

`<runner>` is a `_by_runner.py` file that `by` writes to its cache. its frames are the
outermost frames of the main thread. they do not belong to the program, so a debugger
should hide them, as it does `runpy`'s under `python -m`. the `_by_sourcemap.py` file in
the same directory holds the absolute path of the runner as `LAUNCHER`, and maps each
transpiled line to its `.by` line. each `--path DIR` is a project directory that the
runner puts first on `sys.path`

an exception the program does not catch is reported by python with the program's
traceback, and the exit status is 1

## signals

a program ended by a signal makes `by run` exit with 128 plus the signal's number

on unix, `by run` passes `SIGTERM`, `SIGINT`, `SIGHUP` and `SIGQUIT` on to the program
and exits with the program's status, so `docker stop` and process supervisors work. so
does `by repl`

- `SIGINT`, `SIGHUP` and `SIGQUIT` are not passed on while `by run` is in the terminal's
    foreground process group, because the terminal sends them to the program itself. so
    ctrl-c interrupts the program once. the exception is `SIGHUP` when `by run` is the
    first process of the terminal session: only `by run` receives it, so it is passed on
- to stop a run, signal `by run` alone. a signal sent to the whole process group reaches
    the program twice
- a signal that `by run` was started ignoring, as with `nohup`, stays ignored by the
    program
- a signal that arrives before the program starts ends `by run` with 128 plus its number

on windows, ctrl-c and ctrl-break reach the program through the shared console. before
the program starts, they end `by run` with status 130

## compiled modules

`--compiled` builds each imported `.by` module as a
[native extension](features/compilation.md) first. the extensions are kept in the
cache, and an unchanged module is not built again. `__file__` is still the `.by` file,
and child processes use the extensions too

these modules run as python instead:

- the module that runs as `__main__`
- a module imported under a name other than the one it was built as
- a module outside the directories first on `sys.path`
- a `.by` file saved while the program runs, until the next run

## coverage

`--coverage PATH` measures which lines run, with coverage.py, and writes an LCOV report
to `PATH`:

```console
$ by run --coverage coverage.lcov pytest
```

a `.by` module is reported by its `.by` lines. a line is covered when any code
transpiled from it ran

- coverage.py has to be installed in the interpreter the program runs on
- the project's coverage.py configuration applies. `source`, `include` and `omit` name
    `.by` files, and a `.by` file under `source` that never ran is reported as not run
- no `.coverage` data file is written
- child python processes are measured too, including pytest-xdist and `multiprocessing`
    workers. processes made with `fork` are measured when `concurrency` includes
    `multiprocessing`
- a process that ends with `os._exit`, `os.exec*` or a signal reports nothing. neither
    does one that outlives `by run`, or one started without the program's environment.
    when that process is the program itself, no report is written
- a project module with the same name as a module coverage.py imports is replaced by
    that module
- `--coverage` cannot be combined with `--compiled`

## profiles

`--profile PATH` profiles the program with cProfile and writes a snapshot to `PATH`, in
the format of python's `pstats` module:

```console
$ by run --profile run.pstat main
$ python -m pstats run.pstat
```

- functions are named by their `.by` file and line. a function the transpiler added has
    line 0
- helper functions from basedpython's runtime are named `<by runtime>`
- before python 3.12, only the thread the program starts on is measured
- a program that ends with `os._exit`, `os.exec*` or a signal writes no snapshot
- `--profile` cannot be combined with `--coverage`

## notes for editors

`--notes PATH` writes what `by run` reports after the program ends to `PATH` instead of
stderr, one JSON object per line. it covers a coverage report or profile that was not
written:

```json
{"level":"warning","message":"no profile was written: the program ended without returning to `by run`, as one that calls `os._exit`, replaces itself with `os.exec*` or is killed by a signal does"}
```

the level is `warning` when there was nothing to write, and `error` when writing failed.
the file is replaced when `by run` starts. when the file cannot be written, a program
that exited 0 makes `by run` exit 1

`--in-place` is accepted here and by `by repl`, and does nothing, because programs always
run in the project
