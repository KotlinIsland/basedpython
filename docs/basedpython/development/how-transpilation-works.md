# how transpilation works

basedpython transpiles `.by` source files into standard Python. the pipeline is
deterministic — a single AST-rewrite pass followed by a few text normalization
phases and a final verification step, no convergence loop

## pipeline

```text
source (.by)
  │
  ├─ phase 0  AST rewrite (ast_driver::run_against_source)
  │     ├─ strip use-site variance keywords (`out`/`in`) up front
  │     ├─ parse via ruff_python_parser (the unified parser accepts `.by` syntax)
  │     ├─ build a SemanticModel — the project db when available (cross-module
  │     │  type info), else a single-file in-memory db. a pre-pass that rewrote
  │     │  the source doesn't cost the project: the db is rebuilt over the
  │     │  rewritten text (see "the phase-0 database" below)
  │     ├─ run AstPasses: mutate the AST in place (coalesce, cast, typeof,
  │     │  sentinel, mutable-defaults, …)
  │     ├─ run TypeAwarePasses: read the SemanticModel and emit text edits
  │     │  (intersection, callable, generics, literal-types, anon-NT, …)
  │     └─ splice it together: re-emit the nodes the AST passes changed, apply
  │        text edits (ruff-style first-wins overlap skip, composed inside the
  │        nodes both touch), emit hoisted class defs, prepend
  │        required imports and the runtime helpers the emitted code calls
  │        (see "the runtime" below), append `__all__` epilogue
  │
  ├─ phase 1  lowering preamble
  │     └─ optionally prepend `from __future__ import annotations`
  │        (`inject_future_annotations`, off by default)
  │
  ├─ phase 2  import redirect
  │     └─ rewrite `from typing import X` to `from typing_extensions import X`
  │        when X is not yet stdlib at the configured min Python version
  │
  ├─ phase 2b  synthesized-type cleanup
  │     └─ re-run the synthesized-type lowerings on the post-lowering output to
  │        catch a typed dict, anonymous named tuple or inline protocol copied
  │        verbatim by other transforms (e.g. the PEP-695 polyfill). bounded to a
  │        few iterations. an output that spells no anonymous named tuple and no
  │        inline protocol is passed over after a parse, without a db or any type
  │        inference: the checker makes an anonymous named tuple type only from
  │        such a form, so no plain tuple in it can need constructing as one
  │
  ├─ phase 2c  lazy-import marking
  │     └─ lower imports to the `lazy` keyword (3.15+) or a runtime polyfill
  │
  ├─ phase 2d  version polyfill
  │     └─ rewrite syntax the target python cannot parse. today that is the
  │        `match` statement, lowered to an `if`/`elif` chain for a target below
  │        3.10, and a bracketless `except`, whose types are parenthesized for a
  │        target below 3.14. it runs over the *finished* python rather than over
  │        `.by`, so a `match` an earlier lowering generated is lowered by the
  │        same code as one the author wrote
  │
  └─ phase 3  syntax verification
        ├─ parse the final output as `.py` — any parse error aborts with a
        │  source-annotated diagnostic (the span is mapped back to `.by`). a
        │  python parse rejects every basedpython-only form, so this is also
        │  what catches one a transform failed to lower
        ├─ reject a call to one of the transpiler's own runtime helpers that the
        │  module never got. a transform emits the call and records the need in
        │  two different places, and forgetting the second half produces python
        │  that parses, checks, and raises `NameError` the first time the lowered
        │  line runs
        └─ parse it again *as the target version* and report any construct that
           version cannot parse. the first check asks whether the output is
           python at all; this one asks whether it is python the declared floor
           can run, so syntax no polyfill covers is a diagnostic instead of a
           `SyntaxError` at import time in generated code. which kinds of
           syntax a lowering removes is stated once, by
           `UnsupportedSyntaxErrorKind::is_lowered_by_basedpython`; the parser
           holds a `.by` file to its target for every other kind, so a checker
           reports what this check would refuse. a basedpython form written as
           syntax of its own is a kind in that list too: a destructuring
           pattern is written as a `match`, and is held to where one runs.
           then run python's compile-time checks over it, on every version
           from the floor on: python parses an assignment expression in a
           comprehension's iterable, a parameter named twice, a capture that
           makes the remaining `case`s unreachable, and refuses to compile them
```

entry points in `crates/by_transforms/src/lib.rs`:

- `transpile(source, config) -> Result<String, String>` — single-file (stdin,
    tests); type-aware passes see only this file
- `transpile_typed(db, file, config, rebuild)` — uses an existing project db so
    type-aware passes resolve cross-module types (the CLI path for
    `by transpile`, `by build` and `by run`)
- `transpile_typed_with_map(db, file, config, rebuild)` — also returns a line
    table for traceback rewriting and diagnostic mapping

## the runtime

the emitted python calls helpers of its own: `_lazy_module` for a lowered
import, `_parametric_is` for a runtime type test, `_by_loop_bind` for a closure
that captures a loop binding by value. they live in
`crates/by_transforms/src/runtime/_by_runtime.py`, and `runtime.rs` slices them
out by name

a transform names the helpers the code it emits calls, through the typed
constants in `runtime.rs`. what each of those calls in turn is read out of its
body, so a helper brings the rest of what it needs along

what a stub says of a class is in no object a test can read, so the checker writes it out as data,
one row per class a module reads as a type (`types/told_classes.rs`), and `_by_told` takes the rows.
a module's transpile hands its rows back rather than writing them. what writes the helpers for a
tree writes every module's rows at the end of each copy. a module with its helpers pasted in holds
the rows itself, the whole tree's when it is transpiled with one, and only if what it pastes reads
them, which is to say only if it tests something. `by restage` has a running program whose copy has
already run, so a module that reads a class the copy doesn't hold says so itself

`Config::runtime_module` decides how a module gets them:

- `by build`, `by run` and `by compile` stage a tree of their own. they write
    `_by_runtime.py` into each package they stage — a directory with an
    `__init__`, or one below a package root holding a basedpython module, which
    the build writes an empty `__init__.py` — and each module imports what it
    calls from its package's copy
- in a `by build` or `by compile` tree, a module at a module root gets the
    definitions pasted in. a copy at the root would be a top-level module, which
    a second basedpython wheel built by another version overwrites on install
- so does a module in a directory that is not a package, a `scripts/` folder
    beside `src/` say, which has no import that works both when it is run and
    when it is imported
- a tree `by run` stages is run and thrown away, and nothing installs it, so
    neither reason holds there: `by run` writes one copy, at the tree's root, and
    every module imports from it, which the runner finds by its name whatever
    `sys.path` holds. a package's copy would not do: a file run by its path runs
    as a script, with its own directory at the head of `sys.path`, so the modules
    beside it are imported under names its package is no part of. a helper then
    runs from a file of its own, at its real lines, where a definition pasted
    into a module would be lines with no `.by` line behind them, which a
    traceback and a debugger can only call line 0. the tree's `_by_build.json`
    says which layout it has, as `runtimeAtRoot`, so a re-stage writes a module
    as the build did
- `by transpile <file>` and the language server's `by/transpile` answer with one
    module's text, and `by transpile <dir>` writes into the source tree itself,
    where a file with no `.by` beside it would read as a module the author wrote.
    all three paste the definitions in

both renderings are slices of the same text. the lazy-import pass leaves the
runtime import eager: the polyfill runs on it, and a deferred helper would be an
attribute read on every use

below 3.15 the lazy-import pass asks ty which `from` imports it can defer
(`SemanticModel::deferrable_from_imports`, run over the output itself, so it sees
every name an earlier lowering wrote). an import qualifies when it is the only
binding its name has anywhere in the module, and the answer carries every read
that reaches it; the pass writes each of those reads through the module's
`_LazyFrom`, whose `__dict__` is the module's namespace

`_by_runtime.py` is excluded from this repository's own ruff configuration.
reformatting it rewrites transpiled output, and the isort rule would put a
`from __future__ import annotations` at the top of every module that gets a
helper pasted into it

## names the lowerings write

a lowering writes names of its own into the module: a temporary, a `TypeVar` the
generics polyfill declares, and the typing constructs it spells a type with —
`Union`, `Callable`, `Literal`, `final`, `functools.partial` and the rest. each is
chosen through `WrittenNames` (`transforms/repeated_underscore.rs`), so the names
cannot collide with the module's own:

- a binding the lowering writes (`fresh`) takes a name the module spells nowhere,
    and none a runtime helper is bound under
- a typing name (`imported`, `import_from`) keeps its own spelling unless the
    module binds that name to something else, and is imported under a fresh name
    when it does. a module that binds it only by importing the very same thing —
    `from typing import Literal` beside a lowered `1 | 2` — reads the lowering's
    already. a star import binds names unseen, so a module with one gets a fresh
    name for every typing name. a runtime helper keeps its name, so a star import
    of one the output is given is reported as `transpile-refused`, as any other
    binding of it is
- a builtin (`builtin`) is the same: `isinstance`, `staticmethod`, `type` keep
    their names unless the module binds them anywhere — a parameter named `type`
    counts — and are then imported from `builtins` under a fresh name, which the
    driver binds once it sees the output read it
- a module-level `private` symbol is emitted under `_name` unless the module, a
    runtime helper or another lowering already has that name, and then under a
    fresh one (`PrivateNames`). every other fresh name stays clear of the ones it
    chose

```by
Union = "mine"
x = list[int?]
```

```python
# generated python, for 3.9
from typing import Union as Union2
Union = "mine"
x = list[Union2[int, None]]
```

a keyword the parser stands up as a name — the `final` of `final class` — binds
nothing, so a module that writes one still gets `@final`

## the phase-0 database

three pre-passes run before phase 0 and can rewrite the source: erased-union
reification, context-sensitive name qualification, and enum lowering. phase 0
re-parses its input and binds `inferred_type` to those exact node identities, so
its database has to hold the *rewritten* text, not the project file's

that would leave phase 0 with a single-file in-memory db — no search paths, no
sibling modules — and every `TypeAwarePass` silently declining to lower, so an
enum declared anywhere in a file would break a lookup elsewhere in it. instead
the caller supplies a `RebuildProject`: a way to build a second database over the
same project, into which the rewritten source is served for this one file via
`File::source_text_override`. the project's metadata, search paths and sibling
files stay; only the file being transpiled reads differently

the rebuilt database must be a *new* one rather than a clone — salsa handles
cloned from one database share storage, so the override would be visible through
the caller's own db. a caller with no project (a bare unit test) passes `None`
and gets the single-file db: correct, just blind past the file

## passes

`ast_driver` runs two kinds of pass against the parsed module:

- **`AstPass`** — mutates the AST in place via the
    [`Transformer`](https://docs.rs/ruff_python_ast) protocol. the driver tracks
    which top-level statements changed, and re-emits only the nodes in them the
    pass changed, through `ruff_python_codegen` (basedpython mode). a node it made
    carries no source range; a node it kept carries its own, and that is how the
    two are told apart
- **`TypeAwarePass`** — reads the shared `SemanticModel` and emits sub-statement
    text edits keyed by `TextRange`. it never mutates the AST, because
    `inferred_type` binds to the exact parsed node identities

a typed dict literal, an anonymous named tuple type and an inline protocol each
lower to a class, and each can be the type of another's field, so their classes
are named before any pass runs, in one walk that names a type only once every type
inside it has its class (`transforms/synthesized_types.rs`). each class body is
printed through one type-expression lowerer that writes the classes named so far,
and the classes are declared in the order they were named, so each comes after
every class it reads. the passes lowering each kind write those names, and every
other pass that prints a type expression whole is handed them alongside the
symbolic folds and the template literal types, as `type_substitutions`

order matters: passes that target the same offset rely on a fixed sequence
(e.g. `type_is` before `identity_swap`, `coalesce` before `none_chain`). the
ordered lists live in `run_against_source`. a complete list of transforms is at
`crates/by_transforms/src/transforms/mod.rs`; each module's `///` docs describe
the rewrite it performs

## stubs

a `.byi` transpiles to a `.pyi`, which a checker reads and python never runs.
whether a file is a stub is read off the file itself by `transpile_typed`, since
`by build` hands every source it stages the one config

a pass whose output exists only for running — a runtime check, an entry point,
reification, a quoted forward reference — says so through `runtime_only`, and the
driver leaves it out of a stub. a pass that lowers syntax never does: left out,
its construct would reach the `.pyi` as something python cannot parse. the few
passes that do both keep the declaration and drop the rest themselves: a stub
keeps its imports eager, declares an enum's variants without attaching them, and
keeps a mutable default without its guard

## splicing

after the passes run, the driver assembles the output in one pass:

1. hoisted statements (synthesized class defs inserted before the statement that
    needs them)
1. a template for each node an AST pass changed. it is printed from the syntax
    tree with every node below it that kept its source range as a placeholder,
    and each placeholder passes that node's source through — so a conversion, a
    quoted forward reference or an extension call a `TypeAwarePass` lowered inside
    it is applied there, where printing the statement whole would have dropped it.
    whether a node changed is read by printing it the same way from the parse and
    comparing, with the names it spells as the source spelled them: a node whose
    one change is a name, a parameter a repeated `_` numbered, re-emits only that
    name, and a compound statement whose one change is the statements of a suite
    re-emits only that suite — its header keeps its source, where the parser
    stands up what python has no spelling for (a modifier as a decorator,
    `init(...)` as a `def __init__`, a `raises` clause) and the passes that lower
    it edit that source. a suite written on the line of its clause (`def f(): x`)
    is re-emitted as a block below it, since it has no line of its own to keep. a node a pass builds by parsing text of its own has to forget the
    ranges into that text, or they would name source they did not come from.
    between two nodes it passes through, a template keeps the source wherever it
    prints the same tokens there — the comments, the blank lines, the layout of a
    signature, and the edits other passes made in that text — and elsewhere keeps
    the comments ahead of the first token it prints differently and after the
    last, where it breaks the line too. a comment between two tokens it prints
    differently has no line of its own in the output, and is not kept. what a
    template prints is indented by the step its node's own source indents its
    blocks by, since a file may indent one block by two spaces and another by four
1. sub-statement text edits, applied with ruff-style first-wins overlap skip —
    a wider edit wins over a narrower one nested inside it, and a template
    applies the edits inside the source it passes through. the splice records
    every edit it writes out, and one it leaves out has been lost — whatever the
    wider edit prints there stands in for that source, however it spells it —
    and is a transpile error, unless the wider edit accounts for it: it deletes
    what it covers, it writes the same thing at the same span, one pass wrote
    both, or its pass declares that it writes the lost edit's lowering itself
    (`TypeAwarePass::subsumes`, a list of `Lowering`s). a changed node accounts
    for nothing, and a lowering no pass declares is refused wherever another
    edit covers it, so a new lowering that lands inside a construct some pass
    writes itself fails the transpile until that pass takes it on. an edit a
    later pass withdrew is not spliced at all: that pass writes it out in a
    replacement of its own, as the generics polyfill does with the edits inside
    an alias value, bound or default it writes as a `TypeAliasType` or `TypeVar`
    call
1. `required_imports` prepended (deduped, `from`-imports merged)
1. `__all__` epilogue appended for `export`/`public` modifiers

## source maps

`transpile_typed_with_map` returns a line table (`output line → .by line`,
`None` for generated lines), composed from the phase-0 table plus the count of
generated preamble lines. a line appended after the body is charged to the source
it runs for, when one place in the source asks for it: each line of the
[`__main__` guard](../features/main-function.md#the-guards-line) is charged to the
line `main` is defined on, and the `__all__` an `export` adds a name to is
generated. it powers `by run`'s traceback rewriting and the
`.by` source span on transpiler-error diagnostics. the table is line-level only;
the byte-accurate, bidirectional design is in
[sourcemaps](sourcemaps.md)

## running a program in place

`by run` stages the project into a temporary tree and runs the program out of it,
carrying what the program wrote there back to the project when it ends.
`by run --in-place` runs it against the project's own directories instead, with
nothing to carry back, and the staged tree and the write-back go once it covers what
they do. it is the same check and the same transpile as a staged run; what differs is
where the python goes and how the program finds it

the transpiled modules go to a cache outside the project (`by_stage::run_cache`),
under the user cache directory `by` shares with ty, in
`basedpython-run/<project>`, `<project>` the root's directory name and a digest of
its canonical path:

- `objects/ab/cdef….py` is one module's transpile, named by the sha-256 of its `.by`
    path and its python. the path is in the name because the map has one entry for
    each object, naming the `.by` its frames are at. a run that transpiles a module
    as an earlier run did reads the earlier run's object, checks it against its
    name, and writes it only when it is missing or damaged. `objects/ab/cdef….so`,
    with the interpreter's suffix, is one module's extension, for `--compiled`, see
    below
- `runs/<digest>/` is what one run needs beside its modules: the runner
    (`_by_runner.py`, the one a staged tree has), the map, `_by_project.py`, the
    runtime's one copy, the pytest and coverage.py plugins, the `boot/` a python
    the program starts gets the import support from, the python half of a `by repl`
    session (`_by_repl.py`), the record of what the modules
    were transpiled with (`_by_run.json`), and the list of the objects the map and
    `_by_project.py` name.
    it is named by the sha-256 of those files as they would be written at a fixed
    path, since the map names its neighbours by their absolute paths, so an unchanged
    project runs out of the directory its last run made. its `retranspiled/` holds,
    named as the objects are, the transpile of each `.by` saved while a program ran
    out of it, and beside each, with `.json` for `.py`, the answer `by retranspile`
    gave for it, which last as long as the run directory does
- `locks/<digest>` is held shared by each `by` running a program out of that run
    directory, and its modification time is when it last started one. `lock` is the
    project's: held shared by a run while it writes into the cache, and exclusively
    by garbage collection
- everything is written whole under `tmp/` and renamed to its name, so a name holds
    a whole entry or nothing, and two runs that write one name write the same bytes

a run that can take the project's lock exclusively collects the garbage before it
writes: what is under `tmp/`, every run directory but the 8 that most recently
started a program and those still locked, every object no run directory left lists,
and the cache of any other project that has started no run for 30 days, down to its
lock file. a run directory is renamed under `tmp/` before it is removed, so a crash
never leaves part of one under its name

the runner tells the two modes apart by `_by_project.py`'s `IN_PLACE`. in place,
`by run` starts it with `--path DIR` for each of the project's directories that go at
the head of `sys.path` (`by_stage::run_module::search_path`): every module root for a
module, as the staged tree's root merges them, and for a script its own directory,
then the directory at the same place below each other module root, which the tree
would have merged into it. the runner puts them where python put its own directory,
and puts a path hook in front of python's, which answers for every directory holding
a `.by` module, a package with an `__init__.by` or a directory package with a
`_ByDirectoryFinder`: python's own `FileFinder`, which also finds

- a package with an `__init__.by`, then one with python's own initializer, then a
    directory the checker reads as a package without an initializer
    (`_by_project.py`'s `PACKAGES`, from `by_stage::packages::directory_packages`),
    as a regular package whose initializer is empty and whose `__file__` names it
- a `.by` module, ahead of python's own modules of that name, of which only an
    extension module can be there: `by_stage::staging::lay_out_modules` refuses a
    `.by` and a `.py` of one module, as the staging does

a `.by` module's loader is `_ByModuleLoader`, whose path is the `.by`: `__file__`,
the spec's origin and `importlib.resources` are the project's. its code is the
object compiled by `_by_code` at the `.by`'s lines, the same compile a staged module
gets, and it writes no bytecode. a `.py` module is python's, loaded from where it is.
`pkgutil.iter_importer_modules` is told how to list what a `_ByDirectoryFinder`
finds, the `.by` modules and packages among a directory's python ones, since it would
otherwise list a `FileFinder`'s, which `_ByDirectoryFinder` is to everything that asks

### a python the program starts

a python the program starts gets the import support through the environment it
inherits, which is the only thing every way of starting one passes on. the runner
puts the run directory's `boot/` at the head of the program's `PYTHONPATH`, followed by
the project's module roots (`_by_project.py`'s `ROOTS`), the module tree a module of
the program runs with. python's `site` imports the first `sitecustomize` on
`sys.path`, and `PYTHONPATH`'s entries come before the environment's, so a child imports
`boot/sitecustomize.py`, which only imports `_by_boot` beside it. `_by_boot`

- loads `_by_project`, `_by_sourcemap` and the runner out of the run directory above
    it, by their paths, and calls the runner's `install_in_child`: the path hook and
    `pkgutil`'s listing as the program has them, and the finder of by's own modules.
    `sys.path` is python's, and the excepthook too, since a `.by` module's frames are
    at its lines already. a python older than the one the modules were transpiled for
    cannot run them and gets none of it
- then runs the next `sitecustomize` on `sys.path` after `boot/`, the environment's
    own, which this one displaced, as `sitecustomize`. only one after it: one ahead of
    it would have been imported in its place, and has run. `_by_boot` is a module of
    its own so that it runs once: a `sitecustomize` that runs the one it displaced, as
    a debugger's does, finds `boot/sitecustomize.py` ahead of it and runs it again, and
    its `import _by_boot` is then python's import of a module it has

the bootstrap is in the run directory, so a child of a run finds that run's map, and
lasts as long as the run directory does. a child started with `-E` or `-I` ignores
`PYTHONPATH`, and one with `-S` imports no `sitecustomize`: each gets what python
gives it, as it gets nothing of any other customisation of the environment. its cost
is that of importing the runner, once in each python the program starts

a python started to run a `.by` by its path, `python app.by` and the spawn start
method's `runpy.run_path` of the program's `__main__`, asks the path hooks about the
file before it reads it as python, as it does to run a zip file. the path hook answers
for a `.by` of the map with a `_ByScriptFinder`, whose `__main__` is the `.by` and
whose other names are its directory's, so python runs the transpile as `__main__` at
the `.by`'s lines, with the file at the head of `sys.path` and a `__spec__` named
`__main__`, as a zip file's

### a `.by` saved while the program runs

`_ByModuleLoader` checks the `.by` against the digest its entry was transpiled from each
time it loads the module, on an import and on a reload. one saved since is transpiled
again by the `by` that transpiled the run (`_by_project.py`'s `BY`), as
`by retranspile RUN_DIR FILE` (`by_stage::retranspile`). it reads what the run was
transpiled with from `_by_run.json`, which also records the python environment the
project was checked against and the directories of the `PYTHONPATH` it was checked
with, so that whatever environment asks, the module is checked in the run's. it checks
the module out of the project as it is now with the gate `by run` uses, transpiles it
as a re-stage does (`by_stage::restage::transpile_for_running`), and writes it to the
run directory's `retranspiled/`. it answers the entry as the map's tables spell it, which the runner
adds to them, so the module runs the new transpile at the `.by`'s new lines, and a
frame of it names them. the answer, the line `by retranspile` prints, is also written
whole beside the transpile, named as it is with `.json` for `.py`, because the runner
passes it to nothing else: a debugger reading the run directory can learn there of a
module the program had transpiled again by itself, as it was reloaded, and check the
answer as it checks an entry of the map. an editor's language server answers
`by/retranspile` (see [the editor](../features/editor.md#reloading-a-module-of-a-program-run-in-place))
as `by retranspile` answers, for a client reloading a module into the program
without starting `by` itself. a file that is not one of the modules the run was transpiled
with (`_by_run.json` lists them), as a `.by` added since is not, is refused, since the
program imports nothing of it out of the map, and so is every file asked about a
directory with no `_by_run.json`. a module that does not check, or a `by` that is not
the build that transpiled the run, is refused: the module runs its last transpile, at the lines
of its python, and the runner says why once for what the `.by` holds. `_by_run.json`
records the stamps the run was given and not those it worked out for itself, which
`BUILT_AT` makes different for every run: `by retranspile` works those out again, for a
module transpiled out of the project as it is then

### pytest and coverage.py

pytest finds a test module by file name, and the project has no `.py` for a `.by`: a
staged run gave it the transpile at the same place in the tree. in place, the pytest
plugin a staged tree has (`_by_pytest`, loaded through the `_by_pytest-0.dist-info`
entry point beside it) answers for the `.by` files itself, asking pytest's own rules
about the `.py` a build writes for each, at its path with `.py` for `.by`, so that a run
in place collects, rewrites and imports what a staged run does:

- `pytest_collect_file` collects a `.by` of the map named on the command line or
    matching `python_files`, as pytest's own hook collects a `.py`. its node is pytest's
    `Module` at the `.by`, so its node id is the `.by`'s
- `compile_like` tells the runner, beside how pytest's assertion rewriter compiles a
    module, whether it would: `_ByModuleLoader` asks each rewriter in `sys.meta_path`,
    with its `_should_rewrite` about the `.py`, or its session's `isinitpath` about the
    `.by` named on the command line, and compiles the module as it does, which
    `_by_code` moves to the `.by`'s lines as it does every module
- pytest imports a test module or a `conftest` by the name its packages give it, and
    a package is a directory with an `__init__.py` to it. the plugin replaces pytest's
    `resolve_package_path` with its own rule, under which a directory the program
    imports as a package (`is_package_in_place`) is one too, as the build's
    `__init__.py` makes it one
- pytest looks for a `conftest.py` alone. the plugin wraps the plugin manager's
    `_loadconftestmodules`: after pytest's own search of a directory and its parents,
    it imports each `conftest.by` among them with pytest's `_importconftest`, and puts
    it with that directory's conftests in pytest's order, from the outermost in.
    pytest knows a conftest's fixtures are for its directory by the name it is
    registered under, so a `conftest.by` is registered under its `conftest.py`'s

the plugin is loaded in each python started with the program's environment, which is
how pytest-xdist's workers get it. `--coverage` measures the program as a staged run
does: the runner's `_start_coverage` and `_write_coverage` are shared, and the report
drops what ran out of the project's part of the run cache, as a staged one drops what
ran out of the tree

### `--compiled`

`by run --in-place --compiled` builds an extension of each `.by` module the program can
import by a name, with the build a staged `--compiled` run uses
(`by_build::prepare_lowered`, the lowering `by_build::build_lowered` finishes), into the
cache's `objects/`, beside the transpiles. an extension is named by the sha-256 of
everything it is a function of (`by_build::Prepared::identity`: the runtime header, the
C, which holds the module's name and its `.by` path, and the compiler's command), with
the interpreter's own suffix, so a run that would build what an earlier run built takes
the earlier run's extension and runs no compiler. one that is missing is compiled in a
directory of its own under `tmp/` and renamed into place, and the run directory lists it
with the transpiles, so garbage collection keeps it as long as a run directory lists it

an extension names its types after the module it was built as, and a class's
`__module__` is read off its type's name, so a module has to be built as the name the
program imports it under, or `pickle` and anything else that imports a class by its
`__module__` finds nothing there. that name is the `.by`'s path below the nearest
directory of the run's search path holding it: the directories at the head of
`sys.path`, where python looks a top-level name up. the nearest, since each of them is
the root of a module tree rather than a package of another: `src/pkg/m.by` is `pkg.m`
with both the project root and `src` on the search path, as the staged tree, which
merges them, and the checker read it. a module that has no such name, one outside every
directory of the search path, and the module that runs as `__main__`, which takes a code
object, are not built

`_by_project.py`'s `EXTENSIONS` gives each module built its name, its extension and the
digest of the `.by` it was built from. the path hook's finder gives a `.by` module
imported under that name, whose `.by` still has that digest, `_ByExtensionLoader`: a
`_ByModuleLoader` whose module is the extension, created and executed as python's own
extension loader does it, from a spec naming the extension. its path is the `.by`, so the
module's `__file__` and its spec's origin are the project's, and its code, which `runpy`
asks for, is the module's transpile. a module imported under another name, and one whose
`.by` was saved since, gets `_ByModuleLoader`, which transpiles a saved module again:
it runs its transpile until the next run, which builds its extension as it is then.
building it as it is loaded would run the C compiler inside an import of the program, or
of each child that imports it, and a reload of an extension cannot run its new code:
python loads an extension module's shared library once for each process. a python the
program starts finds the extensions through the same path hook

### `by repl --in-place`

a session in place is checked and transpiled into the run cache as a program is, by
`stage_in_place`, which `by run --in-place` shares: the run directory holds `_by_repl.py`,
the python half of a session, beside the runner, and the session starts it with the
search path as the runner is started, `--path DIR` for each directory: every module root
for a session that starts in no module, or in a module named, and for one that starts in a
file given by its path, that file's directory and the directories after it, as for a
script. `_by_repl.py` gives itself the import support with the runner's
`_install_in_place`, so the session imports the project's modules where they are, and
so does a python it starts, through the run directory's `boot/`. the module a session
starts in runs as `__main__` from the session's own transpile of it, as it does in a
staged session. nothing is carried back when the session ends

### what in place covers

each flag and behaviour of `by run` and `by repl`, and what a run in place makes of it,
for the staged tree, the write-back and `--in-build` to go once it covers them all:

| `by run` / `by repl`                                                                          | in place                                                                                                                                     |
| --------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| the check gate, `--min-version`, `--python`, the lowering flags (`--soundness`, `--stamp`, …) | as staged: `prepare_run` is shared                                                                                                           |
| `by run MODULE`, a package's `__main__`, `run.main`                                           | as staged: `python -m` semantics, the module roots at the head of `sys.path`                                                                 |
| `by run path/to/file`                                                                         | as staged: script semantics, the file's own directory first, then the same place below each other module root                                |
| program arguments, the working directory, the exit code, signals                              | as staged                                                                                                                                    |
| `__file__`, `__path__`, `importlib.resources`, data files beside a module                     | the project's own, where staged gives a copy in the tree (data files, `__path__`) and the project file (`__file__`)                          |
| what the program writes                                                                       | lands in the project: no write-back, so nothing is kept in a tree or noted                                                                   |
| `__pycache__`                                                                                 | python's own, beside a `.py` of the project; none for a `.by`                                                                                |
| a `.by` and a `.py` of one module                                                             | refused, as staged                                                                                                                           |
| a directory the checker reads as a package without an `__init__`                              | a regular package with an empty initializer, as the staged tree's `__init__.py` makes it                                                     |
| tracebacks, chained exceptions, warnings, `inspect`                                           | as staged: at the `.by`'s lines, each module compiled there by `_by_code`                                                                    |
| a python the program starts (`subprocess`, spawn, forkserver, autoreloaders)                  | imports the project's modules through `boot/`; staged children cannot                                                                        |
| a child started with `-E`, `-I`, `-S` or without `PYTHONPATH`                                 | what python gives it, as staged                                                                                                              |
| `pkgutil.iter_modules`, django management commands                                            | lists `.by` modules                                                                                                                          |
| a `.by` saved while the program runs                                                          | transpiled again as it is next imported or reloaded (`by retranspile`); staged runs the stale copy                                           |
| a `.by` added while the program runs                                                          | not imported, as staged                                                                                                                      |
| `--compiled`                                                                                  | extensions in the run cache, each built as the name the program imports it under; staged names them by their path in the tree                |
| `--coverage`                                                                                  | as staged; the run cache is left out of the report as the tree is                                                                            |
| `--profile`                                                                                   | as staged                                                                                                                                    |
| `--launcher`                                                                                  | as staged                                                                                                                                    |
| `--notes`                                                                                     | as staged; there are no write-back notes                                                                                                     |
| `--in-build`                                                                                  | refused with `--in-place`: there is no tree to run in. what it was for, a program given the project's files, is pytest's collection of `.by` |
| pytest: collection, node ids, `--lf`, `conftest.by`, assertion rewriting, xdist               | `.by` node ids, run where they are; an `__init__.by`'s `setup_module` does not run and `--doctest-modules` reads no `.by`                    |
| a debugger's reload of a saved module (`by restage` into the tree)                            | `by retranspile` into the run directory, for the runner or, as `by/retranspile`, an editor; the debugger and the plugin still stage          |
| the language server's run lens and `experimental` flags                                       | the lens starts a staged `by run`; `initialize` names `inPlace` among the flags of `run` and `repl`                                          |
| `by repl`                                                                                     | `--in-place`: the project's modules where they are, children import them, nothing carried back                                               |
| `by repl --module MODULE`, `--module path/to/file`                                            | as staged, with the project's directory of a file at the head of `sys.path`                                                                  |
| `by repl --session-file`, `--events`, ctrl-c                                                  | as staged: they are the session's, not the tree's                                                                                            |

a `.by` module added while the program runs is not imported in either, since the path
hook answers for the modules of the map, as the staged tree holds those alone

## reverse transforms

basedpython also supports reverse transpilation — converting standard Python
back into basedpython syntax. see [reverse transforms](reverse-transforms.md)
for details
