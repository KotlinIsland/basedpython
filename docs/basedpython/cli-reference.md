# `by` CLI reference

basedpython ships with two executables: `by` and `buff`. `by` is the basedpython driver — an extension of `ty` and includes the
type-checker, the transpiler, and a few project-level commands

`buff` is the basedpython version of `ruff`

```text
by <command> [args...]
```

in addition to the cli provided by `ty`, `by` includes:

| command             | what it does                                                       |
| ------------------- | ------------------------------------------------------------------ |
| `run`               | transpile and run a module with `python -m <module>`               |
| `init`              | start a project, or set up git's merges of one                     |
| `repl`              | an interactive session in basedpython                              |
| `build`             | transpile every `.by`/`.byi` file and write to `build/`            |
| `compile`           | compile `.by` files to native CPython extension modules            |
| `generate-api-file` | write a public-api lockfile (see [api-lock](features/api-lock.md)) |
| `merge-driver`      | the merge driver git runs for python files and `api.lock`          |
| `transpile`         | transpile a single file to stdout (reads stdin if no file)         |

## source roots

`--source-root DIR` makes `DIR` a module root of the project after the ones its
configuration or its layout gives, as an editor's source root is one: `by check`,
`by run`, `by repl`, `by build`, `by compile`, `by transpile`, `by restage` and the
language server's `by collect-tests` all take it, as many times as there are roots,
and resolve the project's modules from it as from `src`. with `lib` a source root,
`src/main.py`'s `from helper import helper` finds `lib/helper.py`, and a program
`by run` runs imports it from there, `lib` on its `PYTHONPATH` behind the project's
own roots:

```console
$ by check --source-root lib
All checks passed!
```

a relative path is taken from the working directory, a directory that is already a
module root keeps its place, and a path that is no directory is skipped with a
warning. a directory outside the project is a module root for the check, but no
build lays it out, so the program does not have it, and each import from it is
reported as `shadowed-first-party-module`, as one from a configured root outside the
project is, and `by repl` leaves it out, so an import from it is unresolved there. a source root's modules are the checker's,
not the project's own: `by build --wheels` takes none, as a wheel holds what the
project's own roots do, and an import from one in a module the wheel ships is
reported as `unshippable-first-party-module`, and `api.lock` describes the project's
own modules alone, though what one takes from a source root is read with it. a root the project always has belongs in `environment.root`
instead

## `by run`

```sh
by run MODULE [ARGS...]             # transpile + run with `python -m MODULE`
by run path/to/file.by [ARGS...]    # run a file of the project as a script
by run                              # run the configured entry point
by run MODULE --min-version 3.12    # target a specific runtime python version
```

runs the program as `python -m MODULE` would if python could import a `.by` module: against
the project's own directories, in the directory `by run` was run in, with each `.by` module
imported from its transpile, which `by run` keeps outside the project

a project with no `.by` source runs as python runs it: `by run manage.py migrate` in a django
project written in python runs `python manage.py migrate`, on the interpreter `by run` finds,
with a `.by` module added while it runs imported as in any other project. a module that is
nowhere to be found is refused as `python -m` refuses it, once the program starts:

```console
$ by run nothere
ImportError: No module named 'nothere'
```

a run of tests finds the `.by` test modules of the project as it finds the `.py` ones, by
the names it goes by for those: `by run pytest`, `by run unittest discover`, and
`by run manage.py test`, whatever it is given. unittest's own discovery is what finds
them, so a runner of the project's that calls it, as one that extends django's does,
finds them too, and one that looks through the directories itself finds the `.py` ones
alone. a module the build leaves out is found by neither, as it is no module of the
program

a path to a `.by` or `.py` file of the project, relative to where `by run` is
run, runs that file as `python path/to/file.py` runs one: as `__main__`, in no
package, with its own directory at the head of `sys.path`.
`by run backend/manage.py check` runs as `python backend/manage.py check` does,
so `backend/proj/settings.by` is imported as `proj.settings`, and a relative
import in the file fails, as it does in python. `__file__` is the path as it was
typed, joined to the directory `by run` was run in, and `sys.argv[0]` is the path
as it was typed, as python gives a script them, so a file run through a symbolic
link is named by the link. a file the build does not stage — one outside the
project, or one it excludes — is no file of the program, and is refused before
anything runs

an argument with a path separator in it is a path, since no module name has one,
and runs whatever file it names, as python runs any file it is given. one that
names no file fails at once, as python fails, before the project is checked, and
exits 2:

```console
$ by run tools/nothere.py
by: can't open file '/home/me/site/tools/nothere.py': [Errno 2] No such file or directory
```

a directory is refused the same way. an argument without a separator is a path
only when it names an existing `.by` or `.py` file, and a module name otherwise,
as `python -m` takes one: `by run foo.py` with no `foo.py` there runs the module
`py` of the package `foo`, as `python -m foo.py` does

the module can be left out when the project configures an entry point:

```toml
[tool.basedpython.run]
main = "app.cli"
```

`by run` then runs `app.cli`. a module named on the command line always wins,
so `by run other` still runs `other`. the first positional argument is always
the module — to reach the entry point's own arguments, name it: `by run app.cli --name asdf`

everything after `MODULE` is forwarded to the program as `sys.argv[1:]`,
including options — `by run main --name asdf` passes `--name asdf` on. the one
exception is a leading `-h` / `--help`, which prints `by run`'s own help; write
`by run main -- --help` to reach the program's. when the program's entry point
is a [`main` function](features/main-function.md), those arguments are parsed
into its parameters

the project is type-checked first, and a program with check *errors* is not
run — the checker's verdict and the runtime must not diverge. warnings don't
block; a rule can be downgraded in configuration where its error is unwanted

the interpreter is the project's own: the environment `by check` resolves
imports against — the `environment.python` the project configures, else an
activated virtual environment, a conda environment, or a `.venv` beside the
project's `pyproject.toml`. `--python` overrides it for one run, and `PYTHON`
stands in only where the project has no environment of its own, above the bare
`python3` discovery falls back to. a third-party package lives in that
environment's `site-packages` and nowhere else, so running anywhere else fails
on an import the checker had no complaint about. so the check before the run is
made against the python the run uses: one `--python` or `PYTHON` names, a bare name
found on `PATH` by the `sys.prefix` it reports, has its packages checked as well as
run. all of that resolves against
the project root rather than the working directory, so `by run` in a
subdirectory is still this project

### where the program runs

the program runs in the directory `by run` was run in, as `python -m` does, and every
path python derives from a module is the project's: a `.by` module's `__file__` is
the `.by`, a package's `__path__` is its directory in the project, and what python
finds beside either is what the project holds there. so a relative path on the command
line means what it meant when it was written, and what the program writes lands where
python would put it:

```console
$ by run manage.py makemigrations app
Migrations for 'app':
  app/migrations/0001_initial.py
    + Create model Widget
```

a `.by` module is imported from its transpile, which `by run` keeps in the user
cache directory (`$XDG_CACHE_HOME/ty`, else `~/.cache/ty`, or
`%LOCALAPPDATA%\ty\cache` on windows), never in the project. it is compiled at the
`.by`'s lines, so a traceback, a warning and `inspect` name the `.by` and its lines,
and no bytecode is written beside it, where it would be the cache of a `.py` of that
name. a `.py` module of the project is imported by python from where it is, and
python writes its bytecode where it always does. a module the program imports that the
build leaves out — one the project's configuration or the build excludes, a link, one
in the build's output — is one the built program cannot import: the checker reports the
import as `shadowed-first-party-module`, and `by run` refuses it as `by build` does,
whether or not that rule is enabled

the program imports the project's modules from the project's own directories, as plain
python imports them with the project's search paths on `sys.path`, and as the built
program, a mirror of the project, imports them from its own: the extra paths of the
project's configuration, then the entries of the `PYTHONPATH` the program was started
with, then the module roots, in the order the checker reads them, ahead of the standard
library and the installed packages. ahead of them all is the directory python puts at the
head of `sys.path`: a module name runs as `python -m` run in the project root runs one,
with the project root there, and a path runs the file as a script, with its own
directory there. `by run` given a path checks the names the program imports with that
directory at the head, so a module beside the script that shadows one the checker reads
is refused. a module the build leaves out is none of the program's, and a module of a
module root below another is a module of both, by either name, as it is to python. a
project's module named as one of the standard library's is the project's, as the search
paths are ahead of the standard library, and the installed packages, a virtual
environment's kept in the project among them, are where python puts them. a flat
project's root is on `sys.path` twice for a python started in it, once where python puts
it and once as a module root on `PYTHONPATH`, as it is for plain python given that
`PYTHONPATH`; the program itself has it once. by's own import support imports none of
the standard library's modules into the program but `warnings`, through which python
reports what compiling a module warns of, which a project module of its name loses to,
as it does when python is given `-W`, `PYTHONWARNINGS` or `-X dev`.
a directory the checker reads as a package without an `__init__` — one holding a
basedpython module — is imported as a package whose `__init__` is empty, rather than as
the namespace package python would make of it: its `__path__` is a list, and its
`__file__` names that `__init__.py` in the directory, which is not there. a project in
which a `.by` and a `.py` are one module is refused, and so is one with a module named
as one of by's own the program imports, `_by_runtime`, `_by_runner`, `_by_boot` or
`_by_launch`

each module's transpile is kept under the digest of its `.by` path and its python,
so a run that transpiles a module as an earlier run did reads the earlier run's
copy, and what a run needs beside its modules — the runner, and the map from each
module to its `.by` lines — is kept under the digest of what it holds. each is
written whole and then renamed into place, so two runs of a project at once share
what they both write. a project keeps what its 8 most recently started runs need,
and what any run still going needs; the next run that finds no other run of the
project writing into the cache removes the rest, and the cache of any project that
has not run for 30 days. every python running a program out of the cache keeps what
it runs out of there for as long as it lives: the program's own, each python it
starts, one that outlives the program or the `by` that ran it, and a python that runs
itself again in its place with `os.exec*`, but on windows, where the one in its place
takes it as it starts. another program run in a python's place holds nothing of it, and
neither does a python started so that it imports none of the program's modules: with
`-E`, `-I` or `-S`, or without the `PYTHONPATH` the program was given. a python that
closes every descriptor it inherited,
as a daemon does, keeps it again from the next time it imports a module of the
program, and one the cache collected meanwhile is an `ImportError` saying so

every python the program starts imports the project's modules as the program does: a
child started with `sys.executable` through `subprocess`, the workers of
`multiprocessing`'s spawn and forkserver, and django's autoreloader, which runs the
program again in a child each time a module it imported is saved. a child gets the
import support through its environment: `by run` puts a directory of its cache at the
head of the program's `PYTHONPATH`, and python's `site` imports the `sitecustomize`
there as the child starts, which runs the next `sitecustomize` on the child's
`sys.path` after it: the project's, where a module root holds one, as plain python given
the project's search paths runs it, or else the environment's. the program itself runs
none of the project's, having started before it had them. the project's search paths
follow it on the `PYTHONPATH`, as the built program's launcher puts them there, so the
child's `sys.path` is python's for how it was started, with the directory it starts in,
or the one of the script it runs, at its head, or none of them under `-P` or
`PYTHONSAFEPATH`, and the search paths behind it. so each process imports a module as
the built program would, and a
`.by` run as a script by its path, as spawn runs the
program's `__main__` again, runs its transpile at its lines rather than being read as
python. python runs it as it runs a zip file by its path: the file is the entry at the
head of `sys.path`, imports are looked for in its directory, and its `__main__` has a
`__spec__`, named `__main__`. a child
that leaves the environment out gets what python gives it of it: one started with
`-E`, `-I` or `-S`, or with an environment that has no `PYTHONPATH`, runs no
`sitecustomize` of the run's and gets no import support: python imports a `.py` module
of a project directory on its `sys.path`, the directory it starts in or the one of the
script it runs, from where it is, and no `.by` module at all, as it finds no python of
one there. a child started with a python older than the one the program was
transpiled for gets nothing either, since it cannot run the transpiles

`pkgutil.iter_modules` lists a directory's `.by` modules and packages with its python
ones, so django finds a management command written in basedpython

a `.by` saved while the program runs is transpiled again when a module is next
imported from it, or reloaded, in the program or in a child: the program runs `by`
for it, which checks the program with it as `by run` checks the program, every module
as it is then, and transpiles it with the run's configuration, and the module runs what
was saved, at its lines. a `.by` the program does not check with, because it has an
error or because a module importing it no longer checks, is not transpiled again: the
module runs what was transpiled before, at the lines of its python, and the program says
why once for what the file holds. one saved with a source that does not parse raises its
`SyntaxError` as it is imported or reloaded, as a `.py` does. a python asks once for every module saved since it
last asked, and what `by` found answers every python of the program while nothing it
read has changed. the stamps a `build:` block reads that `by` works out for itself, the
commit and `BUILT_AT` among them, are worked out again for such a module, which is
transpiled out of the project as it is then; one given with `--stamp` is kept. a `.by`
module added while the program runs, in any directory of the project's module roots
but a virtual environment's kept among them, is imported as the program first imports
it, transpiled the same way, and a directory made for one is a package when the checker
reads it as one. no
module is transpiled again while the project holds two files that are one module, a
`.by` added beside a `.py` of its name among them, which `by run` refuses

### tests

pytest runs the project's tests where they are: a `.by` test module is collected as
the `.py` a build writes for it would be, by the project's `python_files`, and its node
id is its `.by` path. so a test is named on the command line by that path, pytest's
cache is the project's own, and `--lf` runs again what failed last time:

```console
$ by run pytest tests/test_calc.by::test_add
$ by run pytest --lf
```

assertions are rewritten as pytest rewrites them, and a failure is reported at the
`.by` line. a `conftest.by` is loaded where pytest loads a `conftest.py`, its fixtures
for the tests in its directory and below, and a test module or a `conftest` is imported
by the name a build gives it: a directory the checker reads as a package is a package
to pytest too. pytest-xdist's workers are pythons the program starts, so they run the
tests as it would. a directory with an `__init__.by` is collected as a package, whose
`setup_module` runs before its tests and `teardown_module` after them, in each of
pytest's import modes, and `--doctest-modules` collects the doctests of each `.by`
module as it does a `.py` module's, a failing example reported at its `.by` line.
running pytest needs pytest 8.0 or later: an older one is refused, saying so

a run that names its tests by node id, as an editor runs the tests it shows, starts no more
pytest-xdist workers than it names node ids, however `-n` asks for them, in `addopts`, in
`PYTEST_ADDOPTS` or on the command line, as a number, `auto` or `logical`: it runs as `-n`
with that number runs it, and a run that names one node id runs as `-n 0` runs it, so a
test debugged alone runs where the debugger is. a node id counts once whatever it selects,
the cases of a parametrized test and what `-k` leaves of them alike, since pytest-xdist's
workers are the ones that collect. a run of one node id is a run without pytest-xdist, so
what only a worker has doesn't apply to it: no `pytest_configure_node` runs and there is no
`workerinput`, the `worker_id` fixture is `master` and `PYTEST_XDIST_WORKER` is unset, and a
test that ends the interpreter ends the run, where pytest-xdist would report the worker's
crash as the test's failure. a run given a file, a directory or nothing starts the workers
it asks for, and so do `--dist each`, which runs every test in every worker, and workers
`--tx` names alone

`--in-build`, which ran a program in a staged copy of the project so that a test runner
given the project's files could find them, is refused, saying so: pytest collects the
`.by` test modules where they are. `--in-place` is how `by run` always runs a program,
and is taken, doing nothing more, for the editors that pass it

### debuggers

`--launcher PATH` starts the program through another program — a debugger that
has to be the process the program runs in, say, see [debugging](features/debugger.md) —
without choosing the
interpreter for it. discovery runs exactly as above, and the program starts as
`PATH <interpreter> <runner> [--path DIR...] MODULE [ARGS...]`, so the launcher is
handed the interpreter `by run` chose and runs once, for the program: the version
probe is still made against the interpreter itself. each `--path DIR` is a directory of
the project the runner puts at the head of `sys.path`

what a debugger finds in that process is the program under `<runner>`, the
`_by_runner.py` `by run` writes into the run's directory in its cache. the runner's
frames are the outermost of the main thread, beneath the program's module, and they
are by's alone: every frame whose file is `<runner>` is the runner's. the runner
catches nothing the program raises, so an exception the program does not catch
leaves the interpreter as it leaves `python main.py` — the program's own
exception, with the program's frames on top of its traceback — and python
reports it and exits 1. a debugger that stops where such an exception leaves the
outermost frame stops in the program by treating the runner's frames as it
treats `runpy`'s under `python -m`: as the launcher's, not the program's

the run's directory says which file the runner is, so a launcher need not be told:
the `_by_sourcemap.py` beside the runner names it as `LAUNCHER`, an absolute path
spelled as the map's other paths are (see [sourcemaps](development/sourcemaps.md#code-by-writes-for-itself)).
a `by build` tree, which no program is started from, says `LAUNCHER = None`

### signals

a signal that ends the program ends `by run` with 128 and the signal's number,
as a shell reports it

on unix, the signals that ask a process to end — `SIGTERM`, `SIGINT`, `SIGHUP`
and `SIGQUIT` — are passed on to the program when they are sent to `by run` (and
to the interpreter of a `by repl` session the same way), and
`by run` exits as the program then does: a program that handles one gets to tidy
up, and its status is `by run`'s. so `docker stop`, a supervisor or an editor's
Stop that sends `by run` a `SIGTERM` stops the program, `by run` as the first
process of a container included. `SIGTERM` is always passed on. the other three
are what a terminal sends to every process of its foreground process group,
which the program is in with `by run`, so while `by run` is in that group they
are left to reach the program from the terminal rather than sent to it twice:
ctrl-c interrupts the program once. a signal sent to the whole process group, or
to every process of the tree, reaches the program twice, so to stop a run,
signal `by run` alone. the one exception is the `SIGHUP` of a hangup, which goes
to the first process of the terminal's session: when that is `by run`, nothing
else has been told, so it is passed on. a signal `by run` was started ignoring,
as `nohup` starts it ignoring `SIGHUP`, stays ignored, by the program too. a
signal that arrives before the program has started ends `by run` with 128 and
its number. on windows, ctrl-c and ctrl-break reach the program through the
console it shares with `by run`, which waits for it and exits as it does, and
end `by run` with 130 before the program has started

### compiled modules

with `--compiled`, each `.by` module the program imports is the extension built of
it, kept in the cache beside the transpiles, under the digest of everything it was
built from, so a run of an unchanged module imports the extension an earlier run
built rather than building it again. a module is built as the name the program
imports it under, its path below the nearest directory at the head of `sys.path`, so
a class in `backend/app/models.by` of `by run --compiled backend/manage.py` is
`app.models.Widget`, which `pickle` finds again. its `__file__` is the `.by`, as
without `--compiled`, and a python the program starts imports the extensions too.
the module that runs as `__main__` runs its transpile, since running something as
`__main__` takes a code object, and an extension has none, and so does a module
imported under another name than the one it was built as, and one outside the
directories at the head of `sys.path`, which has no name to be built as. a `.by`
saved while the program runs is transpiled again, as above, and runs that transpile
until the next run builds its extension

### coverage and profiles

`--coverage PATH` measures which lines the program runs, with coverage.py, and
writes them to `PATH` as an LCOV report — the format an editor's gutter,
`genhtml` and CI coverage services all read. coverage.py measures the python the
program actually ran, so the report is mapped back before it is written: a
transpiled module is reported against its `.by` file, a `.by` line counting as
covered when any statement transpiled from it ran, and a `.py` of the project is
reported where it is. that holds for a module a test runner compiled itself,
rewriting its assertions, as much as for one python imported

```console
$ by run --coverage coverage.lcov pytest
```

coverage.py has to be installed in the interpreter the program runs on: without
it the program is not started, and the error names that interpreter. the project's own
coverage.py configuration (`[tool.coverage]`, `.coveragerc`) applies, except that
no `.coverage` data file is written: the report is the result. its `source`,
`include` and `omit` name the project's files, which is what every module runs as,
and a `.by` module under `source` that never ran is reported as not run, as
coverage.py reports a `.py` that never ran. what ran out of `by run`'s cache, the
runner and the runtime's helpers among it, is not reported. coverage.py is imported
from the environment, and stays imported with every module it imports, which it imports
again by name as it measures and reports: under `--coverage`, a module of the project
named as one of those is the environment's, where the checker reads the project's. every
python the program starts with its environment, which gives it the import support, is
measured too: one started with `sys.executable` through `subprocess`, pytest-xdist's
workers, and the processes of `multiprocessing`'s spawn and forkserver methods. each is
measured with the coverage.py configuration the program read, wherever it starts, as
coverage.py measures a subprocess given `COVERAGE_PROCESS_START`, and the report holds what
any of them ran: a line counts as run when one of them ran it. a process forked off one that
is measured, as `multiprocessing`'s fork method starts one, is measured as coverage.py
measures it, where the configuration's `concurrency` holds `multiprocessing`, and leaves no
data file. a python started without the program's environment isn't measured, nor is a
program that `by run` runs from within the program, which is a program of its own. one that
cannot import coverage.py is noted, and what it ran isn't reported, one that leaves on
`os._exit`, an `os.exec*` or a signal leaves nothing of what it ran, and neither does one
that outlives `by run`. a program that leaves without returning to `by run` that way leaves
no report, and `--compiled` cannot be combined with it, since a native module runs no
python lines to measure

`--profile PATH` profiles the program with cProfile and writes the snapshot to
`PATH`, in the `pstats` format `cProfile` writes — the `.pstat` file python's
`pstats` module and PyCharm's profiler viewer open. a profiler names each
function by the file and first line of its code, so the snapshot is mapped back
before it is written, as a coverage report is: a function of a transpiled module
is named by its `.by` file and the `.by` line it starts at, and a viewer's way from a
function to its source then leads to the file it was written in. that holds for a
module a test runner compiled itself too, and two functions that turn out to be one —
the same name at the same `.by` line — are added up as one, as `pstats` adds two
profiles. a function the transpiler wrote on its own has no `.by` line, and is named
by its module's `.by` at line 0

the runtime's helpers — what the emitted python calls for `!!`, a lazy import or
a soundness check — are named `<by runtime>`, at the line of `_by_runtime.py`
they start on, as `by build` writes that file, and by their own names:
`<by runtime>:103(_force_unwrap)`. one helper is then one function whether the
transpiler wrote it into a module or it ran from the copy of the runtime `by run`
keeps beside the runner, which every module imports from, and two helpers that share
a name, such as two `__init__` methods, stay two. like python's own `<frozen runpy>`,
the name is no file: a viewer's way to the source opens nothing, where line 0 of the
module the helper was written into would open that module at its first line, as
PyCharm's viewer opens a file it finds at the line it is given

```console
$ by run --profile run.pstat main
$ python -m pstats run.pstat
```

the profile starts at the program's first line and ends after its last `atexit`
handler, so it holds the program and not `by run`'s search for it, nor the
writing of the snapshot or the traceback of an exception the program did not
catch. `by`'s own python is not in it either: what `by run` does to load a module —
finding it, and compiling it under its `.by` lines — is time the program spends, so
it is folded into python's import machinery, which called it, as python's own finder
and loader are under `python main.py`. so is pytest's plugin into pytest, under a test
run. a function of `by`'s called from two places is shared between them by how often
each called it. cProfile measures every thread on python 3.12 and later, and only the
thread the program starts on before that, as `python -m cProfile` does. a program that
leaves without returning to `by run` — on `os._exit`, an `os.exec*` or a signal —
leaves no snapshot, and `--coverage` cannot be combined with it, since a profile taken
under coverage.py's tracer measures the tracer

`--notes PATH` writes what `by run` says once the program has ended — that a coverage
report or a profile was not written — to `PATH` instead of stderr, one JSON object a
line, for an editor that sums up what came of a command with the last line the command
wrote — `OK`, `No changes detected` — which on stderr would be `by run`'s instead:

```json
{"level":"warning","message":"no profile was written: the program ended without returning to `by run`, as one that calls `os._exit`, replaces itself with `os.exec*` or is killed by a signal does"}
```

the level is `warning` for a report that was not written and why, and `error` for one
that could not be written. the file is replaced when `by run` starts, so a run that
ends before the program does leaves none, and a file that cannot be written makes a
program that exited 0 exit 1

### the python it targets

the emitted code targets that interpreter's version by default. an explicit
`--min-version` wins, but must not exceed the interpreter — `by run` refuses
rather than emit code the interpreter cannot parse. an interpreter *older* than
the version the project declares is refused too: the source may use syntax that
python has no lowering for, and the failure would land as a `SyntaxError` inside
generated code. passing `--min-version` for the interpreter's own version builds
for it instead

hidden directories (`.claude`, `.git`, `.venv`, …) and build outputs are never
treated as project source: they are neither checked nor transpiled, by `run`
and `build` alike

## `by repl`

```sh
by repl                             # an interactive session, on the project's interpreter
by repl --python python3.14         # on another interpreter
by repl --module app.main           # starting in a module of the project, after running it
by repl --module scripts/seed.by    # starting in a file of the project, run as a script
```

an interactive session in which you type basedpython, each input checked and transpiled as the
continuation of the inputs before it and run in one python process. it starts where `by run`
would, against the project's own directories as `by run` runs a program, so the project's
modules import as they do in a program: a module's `__file__` and a package's `__path__` are
the project's, and a python the session starts imports the project's `.by` modules.
`--session-file PATH` keeps `PATH` holding the inputs that ran, for an editor's console to
complete against, and `--events PORT` tells the console, on a connection to `PORT`, whether
standard input is read for an input or by the program. `--module MODULE` starts the session in
a module of the project, or in a file of it given by its path, which runs as `by run` runs
one: it runs first, and each input is its continuation. `--in-place` is taken, doing nothing
more, as `by run` takes it. see [the repl](features/repl.md)

## `by build`

```sh
by build                            # transpile every .by/.byi the project claims
by build --min-version 3.12         # target a specific runtime python version
```

`by build` walks the project's *own* file set — the one `by check` walks — so
`src.exclude` and the ignore files it honours apply here too, and the two halves
of the toolchain never disagree about which files are in the project. hidden
directories (`.claude`, `.git`, `.venv`, …) and build outputs are skipped

a project with no `.by` source builds as any other does: its module tree holds its python as
it is, and a wheel is made of its packages, as `by compile` builds such a project

without `--min-version` the emit target is the project's configured python
version (`environment.python-version`, else the `requires-python` lower bound),
so the checker and the emitter agree about which python this project targets

a file that fails to parse fails the build, but only for itself: every other
module is still written. a code generator and a test runner are exactly what you
reach for when one file is mid-edit

artifacts and exit status answer different questions. everything that could be
emitted is emitted, sourcemap and package markers included; the exit status says
whether anything was *reported*. so a build that prints an error exits 1 while
still leaving a usable `build/`, and
`by build && python build/_by_launch.py -m pytest build/tests` runs the tests only
against a tree the checker had nothing to say about. when a reported
diagnostic is fatal the exit status is 101 instead, as it is for `by check`. the
fatal one is `panic`, reported when `by` itself panicked while checking or
transpiling a file, so a script can tell a crash in `by` from a problem in the
code. `by run`, `by compile` and `by transpile <dir>` answer the same way

writes the transpiled python to the project root's `build/` — wherever in the
project it is run, as `by compile` does too; `--out DIR` names another directory,
relative to where you typed it — mirroring the project file for file: a
src-layout project's `src/package_name/main.by` lands at
`build/src/package_name/main.py`, and a `templates/` or a `manage.py` at the
project root lands at the top of `build/`, so a path a module works out from its
`__file__` leads where it leads in the project. the module roots are directories
of the tree, as they are of the project, and the program is given them as `by run`
gives them: `build/_by_launch.py`, plain python the build writes, starts it with the
project's extra paths, the `PYTHONPATH` it was given and the module roots on
`sys.path`, in the order the checker reads them, and gives every python it starts
them through `PYTHONPATH`:

```sh
python build/_by_launch.py -m package_name.main   # a module, from the top of the tree
python build/_by_launch.py build/manage.py check  # a script, from its own directory
python build/_by_launch.py                        # the project's `run.main`
```

the same, without the launcher, is `PYTHONPATH=build/src python -m package_name.main`
run in `build/`, for the module roots `_by_build.json` names as its `searchPath`. a
copy of `build/` runs wherever it is put. the build leaves a `.by-manifest` at the
top of what it writes, which keeps the output out of the project: `by check` does not
check it, and `by generate-api-file` does not describe it

alongside the python it writes `build/_by_sourcemap.py`, mapping each generated
line back to the `.by` line it came from, with a digest of both files so a tool
reading it can tell whether it still describes what is on disk — see
[sourcemaps](development/sourcemaps.md)

## `by compile`

for how to use it, see [native compilation](features/compilation.md)

```sh
by compile                         # every .by and .py file under the project root → build/
by compile hot.by                  # one file, named by its path rather than its module
by compile -o native hot.by        # a different output directory
by compile --verbose               # report every function left interpreted, and why
by compile --emit-c-only           # write the generated C without compiling it
by compile --no-any                # refuse a gradual type in a compiled function
by compile --require-native        # refuse to leave *any* function interpreted
by compile --licence-recheck       # re-ask, at runtime, every lookup a call skipped
by compile --no-verify-install     # leave out the import-time install check
by compile --output-format github  # each diagnostic on a line of its own, as `by check` prints it
```

the output directory mirrors the project, the way `by build`'s does, with each
extension beside the python of its module: the package member `src/pkg/sub/dup.py`
of a src-layout project lands at `build/src/pkg/sub/dup.cpython-313-darwin.so`,
and the package `src/pkg/sub/__init__.py` at
`build/src/pkg/sub/__init__.cpython-313-darwin.so` — so the program the launcher
starts imports every module under the dotted name it was compiled as

**`by compile` writes everything `by build` writes, and the extensions as well.**
a compiled module is not a program on its own: it reads its templates and
fixtures relative to itself, and imports the modules beside it. so the tree holds
the whole project as importable python — every `.by` transpiled, every `.byi` as
the `.pyi` it lowers to, every hand-written `.py` and `.pyi`, `py.typed`, the data
files, the sourcemap — with a native extension beside each module that was
compiled. a stub is never compiled itself: `m.byi` beside `m.by` is the stub of
the module `m` compiled from `m.by`, as `m.pyi` beside `m.py` is. python's finder prefers an
extension to source, so those modules load natively and the rest are interpreted,
which is what makes naming files a speed decision rather than a correctness one:

```sh
by compile hot.by        # hot is native, every other module is interpreted
```

naming files decides what is *compiled*, not what is written: the whole project
is checked and transpiled either way, so `by compile hot.by` costs what a
`by build` costs plus the one module's native compile. that is the price of the
tree being a program rather than a heap.

`build/` is a mirror rather than a pile. what the previous run wrote and this one
did not is taken back, which matters most for extensions: python prefers one to
source, so an extension left behind by a deleted or renamed module would go on
shadowing the `.py` written in its place. the artefacts therefore describe the
*last* invocation — `by compile a.by` then `by compile b.by` leaves `b` native and
`a` interpreted, and `--emit-c-only`, which stops before the C compiler, leaves a
tree with no extensions at all. in every case each module still imports, so this
costs speed rather than correctness; `by compile` with no arguments compiles the
whole project.

the directory is shared with `by build` on purpose — the same tree, built two
ways — and the two take each other's output back accordingly. it is also a name
setuptools and `python -m build` use, so a project using both writes them into one
directory; nothing is destroyed, because the manifest only ever takes back what
`by` itself wrote.

a directory holding a `.by-manifest` is a build output, whoever wrote it, and is
never read as source or carried into another tree — a project that builds into
two directories would otherwise put a copy of each inside the other. that is by
the marker rather than by the directory's name, because `--out` can say anything.
a project that deliberately ships a directory containing one has to rename the
marker or keep the directory outside its source roots.

> upgrading from a version that wrote `out/`: nothing migrates it, and nothing
> reads it any more. delete it — a stale `out/` holds importable python that no
> build refreshes.

`--no-any` buys no speed on its own — it is a **predictability contract**. a
gradual type still compiles, through python's object protocol, so it costs speed
with nothing to say so, and a module that means to be fully typed can be held to
it:

```by
def loose(x: dynamic) -> dynamic:
    return x
```

```console
$ by compile loose.by --no-any
by failed
  Cause: could not compile /app/loose.by
  Cause: `no-any` is on and 2 place(s) in this module have a gradual type:
  loose: `x` is gradual
  loose: `return` is gradual
```

`--require-native` asks a different question. `--no-any` asks *is this module
fully typed*; `--require-native` asks *does this module compile entirely*, and so
fails on a function the compiler cannot lower, however precise its types:

```by
def run_code(source: str) -> object:
    return eval(source)
```

```console
$ by compile hot.by --require-native
by failed
  Cause: could not compile /app/hot.by
  Cause: `require-native` is on and 1 function(s) were left interpreted:
  run_code: `eval` with no namespace of its own runs in the calling frame's, and a compiled function pushes none
```

either failure exits 2 and writes no extension for that module

`--licence-recheck` is for chasing a wrong answer rather than for shipping. the
compiler *licenses* a call to go straight to a compiled body wherever nothing can
have put something else under the name — a class python can neither subclass nor
rebind a method on, a receiver whose type still matches the one the licence was
taken against. that decision is a claim nothing checks, and one that is wrong is
a wrong answer with nothing to report it: an override that stops being seen, a
rebinding nothing notices. under this flag each of those calls does the lookup it
was licensed to skip, compares where it lands with the body it is about to run,
and stops the process when the two disagree:

```console
$ by compile app.py --licence-recheck -o out && python -c 'import app; app.go()'
by: licence re-check failed on Shape.area: the receiver is not this class (app.Square)
by: the compiled call was licensed to skip this lookup, and the lookup no longer agrees
```

it costs the lookup each licence exists to avoid, so it is slower than an
ordinary build and slower than no compilation at all in the places licences do
the most work. a program that passes under it answers exactly what it answers
without it — a re-check that agrees changes nothing

a function the compiler cannot lower natively is **not** an error: the module's
transpiled python is embedded in the extension and executed at import, so
declined functions still exist and module-level code still runs. the natively
compiled functions are installed over the top

```console
$ by compile hot.by --verbose
/app/hot.by -> /app/build/hot.cpython-313-darwin.so
info[declined]: `run_code` was left to its interpreted definition
 --> hot.by:1:1
  |
1 | / def run_code(source: str) -> object:
2 | |     return eval(source)
  | |_______________________^ `eval` with no namespace of its own runs in the calling frame's, and a compiled function pushes none

Found 1 diagnostic

compiled 1 module(s)
1 function(s) left to the interpreted definition
```

a **class** left interpreted is harder to see, because it answers exactly as the
compiled one would. so the emitted module checks its own classes once at import
and raises `ImportError` naming any that did not install as the compiler meant
them to, and `BY_INSTALL_CENSUS` names a file it writes the whole verdict into:

```console
$ BY_INSTALL_CENSUS=census.tsv python -c 'import hot'
$ cat census.tsv
hot Held interpreted
hot Plain installed
```

comparing that against `--annotate`'s class headings is what says whether a
report of *n* compiled classes is *n* classes that ran.
`--no-verify-install` leaves the check out.

the C toolchain and the cpython headers come from the same interpreter `by run`
uses, chosen the same way, and it must have development headers available. it
has to be the same one: an extension built against one abi is unimportable by
another, and `by run --compiled` imports what this wrote

## `by generate-api-file`

```sh
by generate-api-file                       # writes api.lock in the project root
by generate-api-file --stdout              # writes lockfile to stdout
by generate-api-file -o public.lock        # custom output path
by generate-api-file --python-version 3.10 # target a specific python version
by generate-api-file --project lib         # the lockfile of the project in lib, lib/api.lock
```

see [api-lock](features/api-lock.md) for the lockfile format and workflow, and
for what the language server says about a stale lockfile

## `by init`

```sh
by init my-app                      # a new application in my-app/
by init my-library --lib            # a new library
by init --git-merge                 # set up git's merges of the project here
by init my-app --no-git-merge       # a new project, and leave git as it is
by init my-app --no-sync            # a new project, without its environment
```

writes a new project: see [packaging](packaging.md#starting-from-scratch). it
will not write over a `pyproject.toml` that is already there

a new project gets its environment from `uv sync`, run in it once it is written: a
`.venv` on the python the project targets, with the project installed. a `.venv`
already in the directory is left as it is. `--no-sync` leaves the environment out;
without `uv` on `PATH`, `by init` writes nothing and fails saying so, and a sync
that fails leaves the project written, for `uv sync` to finish

in a git work tree it also sets up git's merges of the project, with
[`by merge-driver`](#by-merge-driver) as the merge driver for its python and
basedpython files and its `api.lock`. on a terminal it asks;
`--git-merge` sets them up and `--no-git-merge` does not, and without a terminal
or either flag they are left as they are. `--git-merge` works in a project that is
already there too, and writes nothing else. what it sets up:

- in the project's `.gitattributes`, `*.by`, `*.byi`, `*.py`, `*.pyi` and
    `api.lock` with `merge=by`, after whatever lines are there and in their line
    ending, for each pattern git does not already merge with the driver. commit
    it: every clone then merges with it. a `.gitattributes` that is there but
    cannot be read is not written, and nothing is set up
- in the repository's own git configuration, `merge.by.name` and
    `merge.by.driver`: `'/path/to/by' merge-driver %O %A %B %L %P %S %X %Y`,
    followed by a fallback. the configuration is not committed, so each clone
    sets it up again. a linked work tree shares its repository's

the driver names the `by` that set it up by the absolute path it was run as: an
editor's git runs a merge driver without the project's environment on `PATH`, so a
bare `by` would not be found there. the path is the one it was run by, not where
its links lead, so a virtual environment's `bin/by`, uv's `~/.local/bin/by` or a
package manager's link keeps working through an upgrade. git takes a driver
that fails as a conflict holding ours alone, the other side's changes nowhere in
the file, so where `by merge-driver` does not merge the file, because its `by` is
gone or is too old to have the subcommand, the command runs git's own line merge
instead, exactly as `git merge` would without the driver, and says so on stderr.
`by init --git-merge` again sets up a driver whose `by` is gone, or whose command
an older `by` wrote, with the `by` that runs it, and says which command it
replaced; a current driver whose `by` is there is left alone, so running it twice
changes nothing

it needs git 2.44 or later, the first git that gives a merge driver the labels of
the versions it merges and whose `git merge-file` takes the diff algorithm
`git merge` uses. with an older git nothing is set up, since neither the driver
nor its fallback could merge a file. it fails, having said what it wrote, where
git still does not merge every path with the driver afterwards

an editor asks the language server the same, `by/gitMergeIntegration`
(see [merges and diffs](features/editor.md#merges-and-diffs))

## `by merge-driver`

```sh
by merge-driver BASE OURS THEIRS MARKER_SIZE PATH [BASE_LABEL OURS_LABEL THEIRS_LABEL]
```

the merge driver git runs, as `by merge-driver %O %A %B %L %P %S %X %Y`, for each
file both sides of a merge changed that `.gitattributes` gives to it. git runs a
merge driver for every such file, conflicting or not, from the command line or
from an editor that runs git, and for a `git rebase` or `git cherry-pick` as for
a `git merge`

for a `.by`, `.byi`, `.py` or `.pyi` file it

1. merges lines as `git merge` does: `git merge-file` with the histogram diff
    `git merge` uses, the repository's `merge.conflictStyle` and git's conflict
    labels and marker size
1. resolves each conflict whose sides change different things, as an editor's
    *resolve simple conflicts* asks `by/resolveMergeConflicts`
    (see [merges and diffs](features/editor.md#merges-and-diffs)): imports both
    sides added, definitions each side added under its own name, and the like
1. reconciles the imports with the three versions, as
    `by/reconcileMergeImports` does. a line merge can be clean and still leave a
    file reading a name it no longer imports: ours removes `import json` with the
    last function reading it, theirs adds another reading it. the import is added
    back, and an import a side removed that nothing reads is dropped. with
    conflicts left, it does that outside them, with what either side of each
    reads, so that whatever you choose in a conflict has its imports. where the
    versions import one name from different places, the imports of it become a
    conflict, `by` says why on stderr, and the file is left for you

it exits 0 only when nothing is left to resolve. a conflict it does not resolve is
left as git writes it, in the repository's conflict style, whatever it resolved
beside it, so with nothing resolved the file is exactly what `git merge` alone
would have written. the options `git merge -X` takes are not passed to a
merge driver

`api.lock` is generated from the source (see [api-lock](features/api-lock.md)).
git runs a merge driver while other files may still conflict, or not yet be
written, so there is no source to generate it from: a lockfile both sides changed
differently is never merged clean. it is left as git's line merge wrote it,
conflicted even where those lines merged cleanly, and `by` says which
`by generate-api-file` to run once the rest of the merge is resolved. a lockfile
only one side changed is not given to a merge driver at all, and may still be
stale after the merge: the language server reports it

## `by transpile`

```sh
by transpile FILE           # read FILE, write transpiled python to stdout
by transpile                # read from stdin, write to stdout
by transpile FILE --reverse         # convert python source into basedpython idioms
by transpile FILE --min-version 3.12 # target a specific runtime python version
echo 'x: int = 1' | by transpile
```

`by transpile` also accepts a directory, transpiling it in place (every `.by` →
`.py`, or with `--reverse` every `.py` → `.by`)

stops at the first transpile error and prints a diagnostic

a python source that declares its own encoding with a
[PEP 263](https://peps.python.org/pep-0263/) comment is decoded as it is read.
what is written back out is utf-8, so the declaration is rewritten to say `utf-8`
— left alone it would name an encoding the file no longer has. utf-8 and the
latin-1 family are decodable; a file declaring anything else is skipped and named
rather than guessed at
