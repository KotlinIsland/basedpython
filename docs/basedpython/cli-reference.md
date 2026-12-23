# `by` CLI reference

basedpython ships two executables. `by` contains the type checker, the transpiler and
the project commands, and is built on [ty](https://github.com/astral-sh/ty). `buff` is
the linter and formatter, built on [ruff](https://github.com/astral-sh/ruff)

```text
by <command> [args...]
```

| command             | what it does                                                       |
| ------------------- | ------------------------------------------------------------------ |
| `check`             | type check the project                                             |
| `run`               | run a module, a file or the project's entry point                  |
| `repl`              | start an interactive session in basedpython                        |
| `init`              | create a project, or set up git's merges of one                    |
| `build`             | write the project as python to `build/`, or build its wheels       |
| `compile`           | compile the project to native CPython extension modules            |
| `transpile`         | transpile a file to stdout, or a directory in place                |
| `generate-api-file` | write a public api lockfile (see [api-lock](features/api-lock.md)) |
| `merge-driver`      | merge a file as git's merge driver                                 |
| `restage`           | recompute edited files of a build tree, for a debugger             |
| `server`            | start the language server                                          |
| `explain`           | explain a rule                                                     |
| `version`           | print the version                                                  |

`by <command> --help` lists every option of a command

## source roots

`--source-root DIR` adds `DIR` to the project's module roots, after the configured
ones. pass it once per directory. `by check`, `by run`, `by repl`, `by build`,
`by compile`, `by transpile` and `by restage` take it

here `src/main.py` contains `from helper import helper`, and the module is
`lib/helper.py`:

```console
$ by check --source-root lib
All checks passed!
```

- a relative path is relative to the working directory
- a directory that is already a module root keeps its place
- a path that is not a directory is skipped with a warning
- a program started with `by run` has the source root on its `PYTHONPATH`, after the
    project's own roots
- a directory outside the project is used by the check only. each import from it is
    reported as `shadowed-first-party-module`, because the program cannot import it.
    `by repl` ignores such a directory, so the import is unresolved there
- `by build --wheels` does not take `--source-root`. a shipped module that imports from
    a source root is reported as `unshippable-first-party-module`
- modules of a source root are not described in `api.lock`

to add a root permanently, set `environment.root` in the
[configuration](configuration.md)

## lowering options

`by run`, `by repl`, `by build`, `by compile` and `by transpile` take these options.
they change the emitted python, and never what the checker reports:

| option                      | what it does                                                                                                    |
| --------------------------- | --------------------------------------------------------------------------------------------------------------- |
| `--soundness SPEC`          | which runtime [soundness checks](features/soundness.md) to insert: `default`, `all`, `none` or a list of checks |
| `--runtime-raises-checks`   | check at runtime that a function with a `raises` clause raises nothing else                                     |
| `--no-unique-loop-bindings` | let closures made in a loop share the loop variable, as python does                                             |
| `--stamp NAME=VALUE`        | set a [build stamp](features/build-stamps.md). repeatable                                                       |

## `by check`

```sh
by check                                        # check the project
by check src/app                                # check a file or directory
by check --type-checking-preset ty-compatible   # use ty's default rules and options
by check --no-server                            # check from scratch
```

`--type-checking-preset` sets the [preset](configuration.md#the-preset) for one run

`--update-baseline` records the current diagnostics in the JSON file that `--baseline PATH`
or the `baseline` option names. both flags are in preview

when a language server has the project open, `by check` may get its answer from the
server, which is faster. it does so only when both use the same configuration and no
file has unsaved changes. `--no-server`, or the `BY_NO_PROJECT_SERVER` environment
variable, turns this off (see [the project server](features/project-server.md))

## `by run`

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

### choosing what runs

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

### arguments

everything after `MODULE` is passed to the program as `sys.argv[1:]`, options
included: `by run main --name asdf`. to pass arguments to the configured entry point,
name it: `by run app.cli --name asdf`

`-h` or `--help` right after `MODULE` prints the help of `by run`. write
`by run main -- --help` for the program's own

when the program has a [`main` function](features/main-function.md), its arguments are
parsed into the function's parameters

### the interpreter

`by run` uses the project's environment, the same one `by check` resolves imports
against (see [running on the right python](packaging.md#running-on-the-right-python)).
`--python PATH` picks another interpreter or environment for one run. a bare name such
as `python3.14` is found on `PATH`

the output targets the interpreter's version. `--min-version` targets an older one. a
`--min-version` newer than the interpreter is refused, and so is an interpreter older
than the python version the project declares, unless `--min-version` is passed

### where the program runs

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

### the cache

transpiled modules are kept in `$XDG_CACHE_HOME/ty`, or `~/.cache/ty`, or
`%LOCALAPPDATA%\ty\cache` on windows. an unchanged module is not transpiled again

each project keeps the files of its 8 most recent runs and of any run still going. the
cache of a project that has not run for 30 days is removed. a daemon that closes all
its inherited file descriptors can lose its cached modules. its next import of one then
raises an `ImportError` that says so

### child processes

python processes the program starts can import the project's `.by` modules too:
`subprocess` with `sys.executable`, `multiprocessing` workers and django's autoreloader

`by run` sets this up through `PYTHONPATH`. a child process cannot import `.by` modules
when it is started:

- with `-E`, `-I` or `-S`
- with an environment that has no `PYTHONPATH`
- with an older python than the program was transpiled for

`pkgutil.iter_modules` lists `.by` modules, so django finds management commands written
in basedpython

### editing while the program runs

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

### tests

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

### debuggers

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

### signals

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

### compiled modules

`--compiled` builds each imported `.by` module as a
[native extension](features/compilation.md) first. the extensions are kept in the
cache, and an unchanged module is not built again. `__file__` is still the `.by` file,
and child processes use the extensions too

these modules run as python instead:

- the module that runs as `__main__`
- a module imported under a name other than the one it was built as
- a module outside the directories first on `sys.path`
- a `.by` file saved while the program runs, until the next run

### coverage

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

### profiles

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

### notes for editors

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

## `by repl`

```sh
by repl                             # a session on the project's interpreter
by repl --python python3.14         # on another interpreter
by repl --module app.main           # run a module first, and continue in it
by repl --module scripts/seed.by    # run a file as a script first, and continue in it
```

each input is type-checked, transpiled and run as the continuation of the inputs before
it. imports, `__file__` and child processes work as they do under `by run`. see
[the repl](features/repl.md)

`--min-version` works as it does for `by run`. two options are for editors:

- `--session-file PATH` keeps the inputs that ran in `PATH`
- `--events PORT` reports to a local port when the session waits for an input, when the
    program reads standard input and when an input finishes

## `by build`

```sh
by build                            # write the project as python to build/
by build --out DIR                  # write to another directory
by build --min-version 3.12         # target a specific python version
by build --wheels                   # build one wheel per python version into dist/
by build --output-format github     # print diagnostics in another format
by build --print-manifest           # list the files the build read and wrote
```

`by build` writes the project to `build/` in the project root, file for file:
`src/app/main.by` becomes `build/src/app/main.py`, and other files are copied to the same
place. `--out` is relative to the working directory. `by build` builds the files
`by check` checks, so `src.exclude` and ignore files apply (see
[packaging](packaging.md#choosing-what-goes-in))

the output targets the project's python version: `environment.python-version`, or the
lower bound of `requires-python`

for `--wheels`, see [a wheel for each python](packaging.md#a-wheel-for-each-python)

### running the output

`build/_by_launch.py` starts a program with the project's module roots on `sys.path`:

```sh
python build/_by_launch.py -m package_name.main   # a module, from the top of the tree
python build/_by_launch.py build/manage.py check  # a script, from its own directory
python build/_by_launch.py                        # the project's `run.main`
```

without the launcher, set the module roots yourself:
`PYTHONPATH=build/src python -m package_name.main`. `build/` can be copied elsewhere and
still runs

the build also writes three files that describe it:

- `_by_sourcemap.py` maps each generated line to its `.by` line. debuggers and other
    tools read it. it holds a digest of each file, so a tool can tell when the map is out
    of date
- `_by_build.json` lists the module roots as `searchPath`
- `.by-manifest` marks the directory as a build output. `by` never checks, builds or
    describes files in a directory that has one

### errors and exit status

everything that can be built is written, even when there are errors. a `.by` file that does
not parse gets no `.py`, and the rest of the project is still built. `_by_launch.py` is only
written when there are no errors

| exit status | meaning                                                              |
| ----------- | -------------------------------------------------------------------- |
| 0           | no error was reported. there may be warnings                         |
| 1           | an error was reported                                                |
| 2           | nothing was built, for example because two files are the same module |
| 101         | `by` crashed on a file (rule `panic`)                                |

so `by build && python build/_by_launch.py -m pytest build/tests` runs the tests only
when the build reported no errors. `by compile` and `by transpile DIR` use the same exit
statuses

## `by compile`

see [native compilation](features/compilation.md) for how to use it

```sh
by compile                         # every .by and .py file of the project, to build/
by compile hot.by                  # one file, named by its path
by compile -o native hot.by        # another output directory
by compile --verbose               # report every function left interpreted, and why
by compile --annotate              # write a report for each module
by compile --emit-c-only           # write the generated C without compiling it
by compile --no-any                # refuse a gradual type in a compiled function
by compile --require-native        # refuse to leave any function interpreted
by compile --licence-recheck       # check skipped lookups at runtime
by compile --no-verify-install     # leave out the import-time install check
by compile --output-format github  # print diagnostics in another format
```

`by compile` writes everything `by build` writes, with a native extension beside each
compiled module: `src/pkg/sub/dup.py` gives
`build/src/pkg/sub/dup.cpython-313-darwin.so`. python imports an extension before a
`.py` file of the same module, so compiled modules run natively and the rest run as
python. stub files are not compiled

the C toolchain and the python headers have to match the interpreter `by run` uses. an
extension built for one python version cannot be imported by another

### what is written

naming files limits what is compiled. the whole project is still checked and transpiled

`by build` and `by compile` share `build/`, and each deletes files the previous run wrote
and it did not. so after `by compile a.by` and then `by compile b.by`, only `b` is
native, and after `--emit-c-only` nothing is. files that `by` did not write are never
deleted

a directory with a `.by-manifest` is never read as source. to ship a directory that
contains one, rename the file or keep the directory outside the module roots

### functions left interpreted

a function that cannot be compiled is not an error. the extension runs its transpiled
python instead. `--verbose` lists these functions:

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

`--annotate` writes a `<module>.annotated` report next to the generated C, with each
function and the reason any function was left interpreted

### requiring full compilation

`--no-any` fails when a compiled function has a gradual type. such a function still
compiles without the flag, but runs slower:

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

`--require-native` fails when any function is left interpreted, whatever its types:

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

both exit 2 and write no extension for that module

### checking compiled output

a compiled module checks its classes when it is imported, and raises `ImportError` naming
any class that was not installed as compiled. `--no-verify-install` leaves the check out.
set `BY_INSTALL_CENSUS` to a file to append the result for each class to it, as
tab-separated module, class and result:

```console
$ BY_INSTALL_CENSUS=census.tsv python -c 'import hot'
$ cat census.tsv
hot Plain installed
```

compiled code calls a method directly when nothing can have replaced it.
`--licence-recheck` checks each of those calls at runtime, and stops the process when the
direct call would have run the wrong method. the message names the class and the method. it
makes the module slower, so use it to track down a wrong result

## `by transpile`

```sh
by transpile FILE                     # write the transpiled python to stdout
by transpile                          # read from stdin
by transpile DIR                      # transpile a directory in place
by transpile FILE --reverse           # convert python to basedpython
by transpile FILE --min-version 3.12  # target a specific python version
echo 'x: int = 1' | by transpile
```

a directory is transpiled in place: each `.by` file gets a `.py` file beside it, or with
`--reverse`, each `.py` file a `.by` file

`by transpile FILE` stops at the first transpile error

output is always utf-8. a python source with a
[PEP 263](https://peps.python.org/pep-0263/) encoding comment is decoded with that
encoding, and the comment is rewritten to `utf-8`. utf-8 and the latin-1 family are
supported. a file with any other encoding is refused, and skipped with a message in a
directory

## `by generate-api-file`

```sh
by generate-api-file                       # write api.lock in the project root
by generate-api-file --stdout              # write the lockfile to stdout
by generate-api-file -o public.lock        # write to another path
by generate-api-file --python-version 3.10 # target a specific python version
by generate-api-file --project lib         # the project in lib, to lib/api.lock
```

`--python PATH` picks the project's environment or interpreter. see
[api-lock](features/api-lock.md) for the format and the workflow

## `by init`

```sh
by init my-app                      # a new application in my-app/
by init my-library --lib            # a new library
by init my-app --name shop          # a name other than the directory's
by init my-app --python-version 3.13 # target a specific python version
by init my-app --no-sync            # without creating its environment
by init my-app --no-git-merge       # without setting up git merges
by init --git-merge                 # set up git merges for the current project
```

writes a new project and creates its environment with `uv sync` (see
[packaging](packaging.md#starting-from-scratch)). it does not overwrite an existing
`pyproject.toml`. `--app` is the default

### git merges

in a git repository, `by init` can set up [`by merge-driver`](#by-merge-driver) as the
merge driver for the project's python files, basedpython files and `api.lock`. it asks
when run on a terminal. `--git-merge` and `--no-git-merge` answer without asking, and
without a terminal or a flag nothing is set up. in an existing project,
`by init --git-merge` sets up the merge driver and writes nothing else

it changes two things:

- the project's `.gitattributes` gets `merge=by` for `*.by`, `*.byi`, `*.py`, `*.pyi` and
    `api.lock`. commit this file
- the repository's git configuration gets `merge.by.name` and `merge.by.driver`. git
    does not share this configuration, so run `by init --git-merge` in each clone. linked
    work trees share it

git 2.44 or later is required. with an older git nothing is set up. `by init` also fails
if git still would not use the driver for one of these files

the driver is stored with the absolute path of the `by` that set it up. when that `by` is
missing or too old, git's own line merge is used instead, with a message on stderr. run
`by init --git-merge` again to replace an outdated driver. it changes nothing when the
driver is up to date

## `by merge-driver`

```sh
by merge-driver BASE OURS THEIRS MARKER_SIZE PATH [BASE_LABEL OURS_LABEL THEIRS_LABEL]
```

git runs this command for each file that both sides of a merge changed, once
[`by init --git-merge`](#git-merges) has set it up. it also runs for `git rebase` and
`git cherry-pick`, and for merges an editor starts through git

for `.by`, `.byi`, `.py` and `.pyi` files, it:

1. merges lines as `git merge` does, with the repository's `merge.conflictStyle`
1. resolves conflicts whose two sides change different things, such as imports or
    definitions that each side added
1. fixes the imports. it adds back an import the merged code needs, and drops one that a
    side removed and nothing uses. when the two sides import the same name from different
    places, the imports become a conflict and `by` prints the reason

the exit status is 0 only when no conflict is left. a remaining conflict is written as git
writes it. options passed with `git merge -X` do not reach a merge driver

an `api.lock` that both sides changed is always left conflicted, because it is generated
from the source. resolve the other files, then run the `by generate-api-file` command that
`by` prints. an `api.lock` that only one side changed is not passed to the driver and can
be out of date after the merge

an editor can resolve the same conflicts: see
[merges and diffs](features/editor.md#merges-and-diffs)

## `by restage`

```sh
by restage BUILD_DIR FILE...
```

for debuggers and scripts that apply an edit to a running program. for each edited project
file, it prints as JSON what the matching file in `BUILD_DIR` should now contain, with one
updated sourcemap for all of them. it writes nothing. name every file of one edit in the
same command
