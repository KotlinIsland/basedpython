# Changelog

ruff's changelog, from before basedpython forked it, is in [`changelogs/`](https://github.com/KotlinIsland/basedpython/tree/main/changelogs)

## unreleased

### `by run` and `by repl`

- [`by run`](https://kotlinisland.github.io/basedpython/cli-reference/#by-run) and `by repl` run
    the program in place, against the project's own directories: each `.by` module is imported
    from its transpile at its `.by` lines, with its `__file__` and `__path__` the project's, and a
    `.py` module from where it is. what the program writes lands where it writes it, so nothing is
    written back, and `--notes` says nothing of its own about a write
- the transpiles are kept in a run cache in the user cache directory, outside the project, shared
    by runs that transpile a module alike. a project keeps what its 8 most recently started runs
    and every run still going need, and the cache of a project that has not run for 30 days is
    collected. every python running a program out of the cache keeps what it runs out of there, a
    child that outlives the program among them
- the program and every python it starts import the project's modules as plain python does
    with the project's search paths on `PYTHONPATH`: its extra paths, the `PYTHONPATH` it was
    started with and its module roots, in the order the checker reads them, behind the directory
    python puts first, the project root for a module run and a script's own directory for a file
    run by its path, which `by run` checks the program's imports against
- a `.by` saved while the program runs is transpiled again as a module is next imported from it,
    or reloaded, when the program checks with it as `by run` would check it: an edit that breaks a
    module importing it keeps the transpile it had. a `.by` added while the program runs is
    imported too, as django's autoreloader imports a view file just written. `by retranspile`
    does this for the program, and the language server answers `by/retranspile` as it does
- pytest collects a `.by` test module where it is, under its `.by` node id, with
    `--doctest-modules` and the `setup_module` of an `__init__.by` too, in each of its import
    modes. running pytest needs pytest 8.0 or later, and an older one is refused, saying so
- under pytest-xdist `BY_TEST_REPORTER=teamcity` reports each test a worker runs, which named no
    test there. each message says which test or suite it is of by a `nodeId`, so that tests running
    at once are told apart, a file run in two goes is one suite, and an assertion comparing what
    cannot be written, a side whose `repr` raises or half a surrogate pair, fails its own test
    rather than ending the run
- a module of the project named as one of the standard library's is the project's, as the
    checker reads it, in the program and in every python it starts. under `--coverage`, coverage.py and every module
    it imports stay imported from the environment, so a project module named as one of those is
    the environment's
- a module the program imports that the build leaves out, as one the configuration excludes, is
    reported as `shadowed-first-party-module`, and refused by `by run` as by `by build`
- `--in-build`, which ran the program in a staged copy of the project, is refused, saying what
    replaces it, and `--in-place` is taken as what `by run` and `by repl` always do
- `by command-line-flags` prints the flags this `by` takes, for an editor that starts one on a run
    target
- a project with no `.by` source runs as python runs it, where it was refused with
    `no .by files found`: a django project written in python runs `by run manage.py migrate`,
    its tests and `runserver`, and a `.by` added while it runs is imported. `by build` builds such
    a project too, as `by compile` does

### `by build` and `by compile`

- [`by build`](https://kotlinisland.github.io/basedpython/cli-reference/#by-build) mirrors the
    project file for file: `src/app/main.by` lands at `build/src/app/main.py`, and a `templates/`
    or `manage.py` at the project root at the top of `build/`, so `__file__`-relative paths,
    resource readers, metadata scans and scripts find in the built program what they find in the
    project. `build/_by_launch.py`, plain python the build writes, starts the program with the
    project's search paths on `sys.path` in the order the checker reads them, as `by run` does,
    and `_by_build.json` records the tree's `layout` and its `searchPath`. `by compile` writes
    each extension beside the python of its module, and an editable install's `.pth` names the
    module roots of `build/` in the order the checker reads them
- `shadowed-first-party-module` reports a name python takes from elsewhere once the project is
    laid out as a mirror: one the project root, which python searches first for a module run
    from it, provides for another module than the checker reads. two module roots providing one
    name are no longer reported where python, searching them in the checker's order, takes the
    one the checker reads
- `unshippable-first-party-module` asks the same of a project packaged with `basedpython.build`
    as a wheel installs it: a package two packaging roots provide, one named as a module of the
    standard library's, and an import, in a module the wheel ships, of one it does not ship.
    `uv build` refuses to package what it reports

### django

- a `manage.py` lens runs the command in place, so what it writes, a migration among it, lands in
    the project as it writes it. it runs through `by run` whatever the project's sources, where a
    project with no `.by` source ran on python

## 0.0.3

```sh
uv add --dev "basedpython>=0.0.3"
```

### stubs

- a module with a stub is [checked against it](https://kotlinisland.github.io/basedpython/features/stub-checking/):
    what the stub declares for a parameter, a return type, a module variable or a class attribute
    the module leaves unannotated is its declared type in the module's own body, and
    `missing-runtime-member`, `incompatible-stub-signature`, `incompatible-stub-attribute`,
    `incompatible-stub-bases` and `missing-stub-member` report where the two disagree
- a stub's types are read in terms of the runtime module it describes, so a class the stub defines
    is the module's class of the same name
- a package with a `by.typed` marker is typed by its `.byi`, as its `.by` is already the source,
    rather than by the `.pyi` derived from it
- an editor can show a stub and its module side by side, declaration by declaration, with
    `by/documentCounterparts`
- the on-disk copy of the vendored stubs is named after their contents, so a new `by` no longer
    opens an older one's copy for go-to-definition

### `by run` and `by repl`

- [`by run`](https://kotlinisland.github.io/basedpython/cli-reference/#by-run) takes the path of
    a file as well as a module name: `by run app/cli.by` runs `app.cli` inside its package, and
    `by run manage.py check` runs a `.py` file as python runs a script. `by repl --module` takes a
    path with the same meaning
- what the program writes into the staged tree is written back to the project: a new file, or a
    changed copy of a file still holding what was staged. a file the program deleted, renamed away
    or replaced is kept and reported, and nothing in `__pycache__` is written back
- `--notes PATH` writes what `by run` says after the program ends to `PATH` as json lines, so the
    program's own last line ends the output
- an uncaught exception prints every exception chained to it, as python does, and its traceback
    leaves out every frame of `by`'s own runner
- the program gets the `__main__` namespace python gives a script
- a module `importlib.reload` compiles after its `.by` was saved over is compiled where it is

### django

- a [`manage.py` lens](https://kotlinisland.github.io/basedpython/frameworks/django/#running-management-commands)
    in a project with a `.by` source runs through `by run`, so the command sees the `.by` models and
    what it writes is written back
- a lens runs the `manage.py` it was offered for, so two django workspaces each run their own,
    and is refused in a workspace the editor does not trust

### narrowing

- a [predicate](https://kotlinisland.github.io/basedpython/features/type-is/#a-predicate-that-was-never-written-down)
    or [assertion](https://kotlinisland.github.io/basedpython/features/type-is/#an-assertion-that-was-never-written-down)
    recovered from a function's body narrows in `.py` files too, and its hint shows the place it narrows
- recovery no longer narrows through a `break` out of a `finally`, a non-`def` override, a
    decorator, or a `TypeIs` about another place

### editor

- every inlay hint whose label is source carries the edit that writes it, and a tooltip where it
    has more to say. `by/inlayHintCatalog` lists every kind of hint with a live example
- no completions are offered inside a number literal

### other changes

- a directory below a package root holding a basedpython module is a
    [regular package](https://kotlinisland.github.io/basedpython/features/packages/) without an
    `__init__.by`
- a type test at the end of a comparison chain, `x < 1 is int`, is rejected rather than lowered to
    `x < False`, and the linter no longer reports python's identity-comparison rules on a type test
- a checked `.py` operator dunder declares the `NotImplemented` it returns, as a `.by` one does
- an override in a vendored stub takes no default from the method it overrides

## 0.0.2

```sh
uv add --dev "basedpython>=0.0.2"
```

### operator dispatch

[operator dispatch](https://kotlinisland.github.io/basedpython/features/operator-dispatch/) follows python's own rule:
an operation falls back past a dunder only for an operand outside its parameter's runtime domain

- a `.by` operator dunder tests its operand before its body runs, and returns `NotImplemented`
    outside the parameter's domain
- a `.py` operator dunder is checked against the operand python hands it: the body sees what's
    outside the domain, and a `NotImplemented` inside the domain falls back
- `NotImplemented` is typed: a written `NotImplementedType` return falls back, and `.by` declares it
- an `__eq__` or `__ne__` override may narrow its operand, or declare `NotImplementedType`
- an operand that may share a subclass with a dunder's domain may reach it, so the operation may be
    either side's answer; an exact, final or disjoint-base operand stays outside
- a subclass's reflected dunder answers as its ancestor's own dunder does, and a class's `__gt__`
    as its own `__lt__` unless the class is final
- a subclass's in-place dunder answers as its ancestor's binary dunder does, and an operator dunder
    override takes only what the overridden dunder takes. `invalid-reflected-dunder` is now
    `invalid-operator-override`

### protocols

- a `protocol` lowers onto basedpython's own protocol base rather than `typing.Protocol`;
    [`lowering.compatibility`](https://kotlinisland.github.io/basedpython/features/modifiers/) restores `typing.Protocol`.
    `runtime_checkable` is reported, and the two kinds of protocol don't mix
- a built package's `by.typed` records whether it was lowered with `lowering.compatibility`, and a
    project reads that package's protocols as it was built

### other changes

- an abstract method is implemented by a class mixed in later in the mro, so `class E(D, Impl)` is
    implemented by `Impl`
- `by init` creates the project's environment with `uv sync`, and the `main.by` template no longer
    calls `main()`
- the docs carry basedpython's logo and palette, show the python `by` writes beside the landing
    page's example, and unfurl into a social card when shared

## 0.0.1

the first stable release of basedpython: a python-like language with sum types, extensions,
optional chaining and a type system that knows what your code means, transpiled to plain python
any python tool can read. it ships as the `basedpython` package, with two executables: `by`, the
type checker, transpiler and project driver, and `buff`, the linter and formatter

```sh
uv add --dev "basedpython>=0.0.1"
```

[getting started](https://kotlinisland.github.io/basedpython/getting-started/) takes about five minutes. the
[feature reference](https://kotlinisland.github.io/basedpython/features/) has a page for everything below

### why try it

- **plain python out the other end**: `by build` writes ordinary `.py` files, so pytest, mypy,
    ruff and the rest of your stack keep working
- **write for the newest python, ship for the oldest**: [polyfills](https://kotlinisland.github.io/basedpython/features/polyfills/)
    lower new syntax to run on the interpreters your users have
- **a type checker that is useful on plain python too**: built on ty, with
    [sound types](https://kotlinisland.github.io/basedpython/features/sound-types/) in place of gradual ones and
    [framework support](https://kotlinisland.github.io/basedpython/frameworks/) for pydantic, sqlalchemy, pytest and
    django
- **native speed when you want it**: [`by compile`](https://kotlinisland.github.io/basedpython/features/compilation/) builds
    the same source into CPython extension modules
- **tooling from day one**: a language server, a formatter, a linter and an
    [intellij plugin](https://kotlinisland.github.io/basedpython/features/intellij-plugin/)

### the language

`.by` keeps almost all of python's meaning; [differences from python](https://kotlinisland.github.io/basedpython/features/differences-from-python/)
lists every place it does not

- **data and variants**: [`enum class`](https://kotlinisland.github.io/basedpython/features/enums/) sum types with payloads,
    [sealed classes](https://kotlinisland.github.io/basedpython/features/sealed-classes/) with exhaustive `match`, and
    [`sentinel`](https://kotlinisland.github.io/basedpython/features/sentinel/) declarations
- **expressions**: [optional chaining](https://kotlinisland.github.io/basedpython/features/optional-chaining/) (`?.`),
    [none-coalesce](https://kotlinisland.github.io/basedpython/features/none-coalesce/) (`??`),
    [statement expressions](https://kotlinisland.github.io/basedpython/features/statement-expressions/)
    (`x = match y:`), [destructuring](https://kotlinisland.github.io/basedpython/features/destructuring/) and
    [`if let`](https://kotlinisland.github.io/basedpython/features/if-let/),
    [trailing lambda blocks](https://kotlinisland.github.io/basedpython/features/trailing-lambdas/), and
    [checked casts](https://kotlinisland.github.io/basedpython/features/checked-cast/)
- **declarations**: [modifiers and visibility](https://kotlinisland.github.io/basedpython/features/modifiers/),
    [block scoping](https://kotlinisland.github.io/basedpython/features/block-scoping/),
    [properties](https://kotlinisland.github.io/basedpython/features/properties/) that read like declarations, an
    [init method shorthand](https://kotlinisland.github.io/basedpython/features/init-method/), and a
    [`main` function](https://kotlinisland.github.io/basedpython/features/main-function/) whose parameters are its command
    line
- **extending what exists**: [extensions](https://kotlinisland.github.io/basedpython/features/extensions/) add members to
    an existing type and declare its conformance to a protocol, and
    [conversions](https://kotlinisland.github.io/basedpython/features/conversions/) (`__from__`, `__into__`, `__of__`) say
    how one type becomes another
- **effects**: [exception tracking](https://kotlinisland.github.io/basedpython/features/exceptions/) (`raises`),
    [local lifetimes](https://kotlinisland.github.io/basedpython/features/local-lifetimes/) (`local`, `once`) and
    [context parameters](https://kotlinisland.github.io/basedpython/features/context-parameters/)
- **imports and resources**: [lazy imports](https://kotlinisland.github.io/basedpython/features/lazy-imports/),
    [`from x export y`](https://kotlinisland.github.io/basedpython/features/export-imports/) and
    [static resources](https://kotlinisland.github.io/basedpython/features/static-resources/)
    (`import "config.yaml" as config`)

### the type system

- **types that say more**: [intersections](https://kotlinisland.github.io/basedpython/features/intersection/),
    [negations](https://kotlinisland.github.io/basedpython/features/not-type/), [tuple](https://kotlinisland.github.io/basedpython/features/tuple-types/)
    and [callable](https://kotlinisland.github.io/basedpython/features/callable/) type literals,
    [typed dict literals](https://kotlinisland.github.io/basedpython/features/typed-dict-literal/),
    [template literal types](https://kotlinisland.github.io/basedpython/features/template-literal-types/) and
    [inline protocols](https://kotlinisland.github.io/basedpython/features/inline-protocol/)
- **computation in types**: [match types](https://kotlinisland.github.io/basedpython/features/match-types/),
    [`type def` type functions](https://kotlinisland.github.io/basedpython/features/type-def/) and
    [symbolic arithmetic](https://kotlinisland.github.io/basedpython/features/symbolic-type-ops/) in type parameters
- **generics**: [bound ranges](https://kotlinisland.github.io/basedpython/features/bound-ranges/),
    [type mappings](https://kotlinisland.github.io/basedpython/features/type-mappings/),
    [safe variance](https://kotlinisland.github.io/basedpython/features/safe-variance/), and type parameters that survive
    to runtime through [reified generics](https://kotlinisland.github.io/basedpython/features/reified-generics/)
- **inference that narrows instead of shrugging**: [sound types](https://kotlinisland.github.io/basedpython/features/sound-types/),
    [precise unsolved type variables](https://kotlinisland.github.io/basedpython/features/precise-unsolved-typevars/),
    [inherited parameter types](https://kotlinisland.github.io/basedpython/features/inherited-parameter-types/) and
    [narrowing predicates](https://kotlinisland.github.io/basedpython/features/type-is/)
- **checks that work on `.py` as well**: [regex group types](https://kotlinisland.github.io/basedpython/features/regex-groups/),
    [boolean conditions](https://kotlinisland.github.io/basedpython/features/conditions/),
    [refutable unpacking](https://kotlinisland.github.io/basedpython/features/refutable-unpacking/),
    [unused return values](https://kotlinisland.github.io/basedpython/features/unused-return-value/) and
    [string formatting](https://kotlinisland.github.io/basedpython/features/string-formatting/)
- **a more honest standard library**: [typeshed improvements](https://kotlinisland.github.io/basedpython/features/typeshed/)
    such as covariant mapping keys and precise `functools.cache`
- **two presets**: `strict` and `ty-compatible`, chosen with
    [`type-checking-preset`](https://kotlinisland.github.io/basedpython/configuration/#the-preset)

### transpiling and running

- [`by build`](https://kotlinisland.github.io/basedpython/cli-reference/#by-build) transpiles a project to python, and
    [`by run`](https://kotlinisland.github.io/basedpython/cli-reference/#by-run) transpiles and runs a module in one step
- [runtime soundness checks](https://kotlinisland.github.io/basedpython/features/soundness/) guard each place an unchecked
    value enters a typed slot
- [`by repl`](https://kotlinisland.github.io/basedpython/features/repl/) is an interactive session in basedpython, and
    [debugging](https://kotlinisland.github.io/basedpython/features/debugger/) stops and steps at `.by` lines
- [`by transpile --reverse`](https://kotlinisland.github.io/basedpython/getting-started/#converting-python-to-basedpython)
    rewrites existing python into basedpython

### native compilation

[`by compile`](https://kotlinisland.github.io/basedpython/features/compilation/) builds modules into native CPython
extension modules for python 3.11 to 3.14, including the free-threaded builds. a function it cannot
compile keeps its interpreted definition, and `--verbose` says which and why

### editors

- the [language server](https://kotlinisland.github.io/basedpython/features/editor/) gives completions, inlay hints, hover,
    an outline and [refactorings](https://kotlinisland.github.io/basedpython/features/editor/#refactorings) such as moving a
    definition, extracting a superclass and changing a signature
- the [intellij plugin](https://kotlinisland.github.io/basedpython/features/intellij-plugin/) makes `.by` a first-class
    language in PyCharm and IntelliJ IDEA, with `by`, `buff` and the debugger bundled
- [`by check`](https://kotlinisland.github.io/basedpython/features/project-server/) answers from a running language server's
    warm state when there is one
- [`buff`](https://kotlinisland.github.io/basedpython/features/linter/) lints and formats `.by` with ruff's rules plus the
    `BY` rules, and [aligns consecutive assignments](https://kotlinisland.github.io/basedpython/features/assignment-alignment/)

### frameworks

[pydantic](https://kotlinisland.github.io/basedpython/frameworks/pydantic/), [sqlalchemy](https://kotlinisland.github.io/basedpython/frameworks/sqlalchemy/),
[pytest](https://kotlinisland.github.io/basedpython/frameworks/pytest/) and [django](https://kotlinisland.github.io/basedpython/frameworks/django/)
are modelled directly, so synthesized constructors, mapped columns and injected fixtures check like
ordinary code. the language server also understands
[django templates](https://kotlinisland.github.io/basedpython/frameworks/django-templates/), and
[basedpython-ui](https://kotlinisland.github.io/basedpython/frameworks/basedpython-ui/) is a compose-style ui library the
type checker knows

### packaging

- a project [builds into an ordinary wheel](https://kotlinisland.github.io/basedpython/packaging/) with `basedpython` as
    its build backend, or into [one wheel for each python](https://kotlinisland.github.io/basedpython/packaging/#a-wheel-for-each-python)
    it supports
- [`api.lock`](https://kotlinisland.github.io/basedpython/features/api-lock/) records a project's public api as a reviewable
    diff, and [declared dependencies](https://kotlinisland.github.io/basedpython/features/dependencies/) checks imports against
    `pyproject.toml`
- [`by init`](https://kotlinisland.github.io/basedpython/cli-reference/#by-init) starts an application or library, and sets
    up [git merges](https://kotlinisland.github.io/basedpython/cli-reference/#by-merge-driver) of the files `by` generates

### installing without python

each release on github carries a `basedpython-<target>` archive of `by` and `buff` for 17 targets,
with shell and powershell installers

### since 0.0.1b2

- `raise` can be [written as an expression](https://kotlinisland.github.io/basedpython/features/statement-expressions/#the-diverging-forms)
    anywhere a value can, as in `table.get(key) ?? raise KeyError(key)`
- a `match` over a sealed class's subclasses is exhaustive, closed over the
    [workspace](https://kotlinisland.github.io/basedpython/features/sealed-classes/#workspace-boundary)
- an unannotated parameter of an override takes its type from every method it
    [overrides](https://kotlinisland.github.io/basedpython/features/inherited-parameter-types/)
- a call to a function that asserts a variable of an enclosing scope narrows that variable
- reified type parameters are tested by the same subtype relation the checker uses, at every depth,
    and a type parameter reads as a type form, so `T()` without an `isinstance(T, type)` is an error
- an annotation written as a literal, `x: 1`, is the same type as `Literal[1]`
- the editor reports what stops a module that checks clean from transpiling, and offers an
    "invert boolean" refactoring and renames of the overrides, parameters and modules tied to a
    renamed symbol
- `by run` and `by repl` pass the signals that end a process on to the program
- a PEP 723 script's own `type-checking-preset` applies when a project override names the script
- `api.lock` is the same whatever order modules are found in
- windows paths in tracebacks and sourcemaps read `C:\...` rather than `\\?\C:\...`
- `by --version` reports basedpython's version
- the standalone archives and installers are published on the github release page
