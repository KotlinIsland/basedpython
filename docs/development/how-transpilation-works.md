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

- `by build` and `by compile` stage a tree of their own. they write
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
- what `by run` transpiles is run and thrown away, and nothing installs it, so
    neither reason holds there: `by run` writes one copy, beside the runner in its
    run directory, and every module imports from it, which the runner finds by its
    name whatever `sys.path` holds. a package's copy would not do: a file run by
    its path runs as a script, with its own directory at the head of `sys.path`, so
    the modules beside it are imported under names its package is no part of. a
    helper then runs from a file of its own, at its real lines, where a definition
    pasted into a module would be lines with no `.by` line behind them, which a
    traceback and a debugger can only call line 0. the record of the run,
    `_by_run.json`, says which layout it has, as `runtimeAtRoot`, so a module
    transpiled again is written as the run's were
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
    name for every typing name. a fresh name starts with `_`, which a star import binds
    only from a module whose own `__all__` lists it, and which no generated `__all__`
    lists. a runtime helper keeps its name, so a star import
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
from typing import Union as _Union
Union = "mine"
x = list[_Union[int, None]]
```

a keyword the parser stands up as a name — the `final` of `final class` — binds
nothing, so a module that writes one still gets `@final`

## the phase-0 database

four pre-passes run before phase 0 and can rewrite the source: erased-union
reification, context-sensitive name qualification, enum lowering, and moving a
statement that lowers to several onto a line of its own (`if c: break x`), so that
a pass can write them in the block the statement belongs to. phase 0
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

a type that is printed whole, inside an arrow, a tuple type or a synthesized class, is
printed through that one lowerer (`callable.rs`), whatever pass prints it. it has an
arm for every form that holds a type, so the types inside are lowered however deep
they are, and only what holds none is copied from the source. a value inside a type,
the operand of a `typeof`, the metadata of an `Annotated` or of a decorated type, is
copied with the types written in it lowered, as they are in any other value. the tests in
`ast_driver.rs` put each lowering's type in each of those forms in each pass that
declares it writes it, broken over lines and beside another, and put it in each part of a
construct that a declaring pass copies

a name that is written as another — a type parameter the generics polyfill declares, a
symbol a visibility keyword renames — is decided by the binding the checker finds for that
one read of it, ahead of every pass (`transforms/name_rewrites.rs`). each is an edit of the
name alone, the lowerer writes the same names in what it prints, and nothing renames a name
it finds in text: a local class, a lambda's parameter or a nested generic's own type
parameter that is spelled like an outer type parameter is another binding. a type that moves
to module scope, into a class or a string declared there, reads a type parameter by the name
module scope has for it, the polyfill's or `C.__type_params__[0]`

a type written into a string is written on one line and without its comments, since python
compiles the string by itself, outside whatever brackets let the source break it. a class a
synthesized type is named as holds each type as it is printed from the expression python
reads in it, so two spellings of one type that differ in their layout, their parentheses or
the grouping of a union are one class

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
    what it covers, it writes the same thing at the same span, or its pass
    declares that it writes the lost edit's lowering itself
    (`TypeAwarePass::subsumes`, a list of `Lowering`s). the wider edit is the
    nearest one that writes text of its own for that source, rather than passing
    it through, even if it was left out too: a pass may write some of a construct
    elsewhere, as an anonymous named tuple's class is declared ahead of the
    module. that one then has to be accounted for in turn. a changed node accounts
    for nothing, and a lowering no pass declares is refused wherever another
    edit covers it, so a new lowering that lands inside a construct some pass
    writes itself fails the transpile until that pass takes it on. an edit a
    later pass withdrew is not spliced at all: that pass writes it out in a
    replacement of its own, as the generics polyfill does with the edits inside
    an alias value, bound or default it writes as a `TypeAliasType` or `TypeVar`
    call
1. `required_imports` prepended (deduped, `from`-imports merged)
1. `__all__` epilogue appended for a module that binds none itself (see
    [module exports](../basedpython/features/export-imports.md))

## source maps

`transpile_typed_with_map` returns a line table (`output line → .by line`,
`None` for generated lines), composed from the phase-0 table plus the count of
generated preamble lines. a line appended after the body is charged to the source
it runs for, when one place in the source asks for it: each line of the
[`__main__` guard](../basedpython/features/main-function.md#the-guards-line) is charged to the
line `main` is defined on, and the generated `__all__` is charged to no line. it powers `by run`'s traceback rewriting and the
`.by` source span on transpiler-error diagnostics. the table is line-level only;
the byte-accurate, bidirectional design is in
[sourcemaps](sourcemaps.md)

## running a program in place

`by run` runs a program against the project's own directories: it checks and
transpiles the project as `by build` does, but writes the python outside the project,
and has the program find a `.by` module's transpile where python would look for the
module. what the program writes lands in the project, where python puts it, and what
python derives from a module, its `__file__` and its package's `__path__`, is the
project's. `by repl` runs a session the same way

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
    (`_by_runner.py`), the map, `_by_project.py`, the
    runtime's one copy, the pytest and coverage.py plugins, the `boot/` a python
    the program starts gets the import support from, the python half of a `by repl`
    session (`_by_repl.py`), the record of what the modules
    were transpiled with (`_by_run.json`), and the list of the objects the map and
    `_by_project.py` name.
    it is named by the sha-256 of those files as they would be written at a fixed
    path, since the map names its neighbours by their absolute paths, so an unchanged
    project runs out of the directory its last run made. its `retranspiled/` holds,
    named as the objects are, the transpile of each `.by` saved or added while a
    program ran out of it, and beside each, with `.json` for `.py`, the answer
    `by retranspile` gave for it, which last as long as the run directory does. its
    `_by_check.json` is what the last check `by retranspile` made found, see below.
    `objects/ab/cdef….so` has the digest of what was built beside it, with `.sha256`
    after its name, and one that does not hold it is built again
- `locks/<digest>` is held shared by each `by` running a program out of that run
    directory and by every python running the program, the program's own and each it
    starts, which `_by_boot` takes it in before it reads anything else of the run
    directory, and its modification time is when it last started one. a python that
    runs this interpreter again in its place with the environment it has, as `os.execv`
    and every `os.exec*` given no environment do, and with nothing that keeps it from
    importing the run's `boot` — `-E`, `-I` or `-S` among the options python reads before
    what it runs, or a `PYTHONPATH` without `boot` — hands it the descriptor it holds the
    lock through (named in `_BY_RUN_LOCK`, which it puts in the process's environment for
    that exec alone), so the run directory is held until that one ends, and the python
    takes the descriptor over rather than opening a second. `_by_boot` puts its own
    `os.execv` in `os` (`_by_boot.execv`), through which every `os.exec*` given no
    environment runs a program, on every python by supports: the interpreter's signature,
    read through `__wrapped__`, its name, which pickles as `os.execv`, a call the
    interpreter's would refuse refused by it, and its errors, and an exec that fails takes
    the descriptor back. no other process inherits the descriptor: another program run in
    its place, one given an environment of the program's, which nothing is added to, and
    one a python starts, which takes the lock itself if it is one of the program's. on
    windows, where an exec starts a new process, and the lock a process took is released
    as it ends whatever handles it passed on, nothing is handed over, and the python run in
    its place takes the lock as it starts. one that closes the descriptor, as a daemon closing every descriptor it
    inherited does, takes the lock again before it next reads a module out of the cache:
    from then on it holds the run directory, unless the cache collected it meanwhile,
    when the python reads what the cache still holds of it, and a module it holds
    nothing of is an `ImportError` saying so
- `lock` is the project's: held shared by a run while it writes into the cache, and by
    `by retranspile` while it writes into a run directory, and exclusively by garbage
    collection
- everything is written whole under `tmp/` and renamed to its name, so a name holds
    a whole entry or nothing, and two runs that write one name write the same bytes

a run that can take the project's lock exclusively collects the garbage before it
writes: what is under `tmp/`, every run directory but the 8 that most recently
started a program and those still locked, every object no run directory left lists,
and the cache of any other project that has started no run for 30 days and none of
whose run directories is locked, down to its lock file. a run directory is renamed
under `tmp/` before it is removed, so a crash never leaves part of one under its
name, and only while garbage collection holds its lock exclusively: a python that
takes the lock looks for the run directory once it holds it, so it either keeps the
directory or finds it gone, and then imports nothing of the program's

`by run` starts the runner with `--path DIR` for the directory at the head of `sys.path`:
the project root for a module, as `python -m` run there has, and for a script its own
directory. the runner puts it where python put its own directory, and the project's search
paths after the `PYTHONPATH` entries it was started with: `_by_project.py`'s `EXTRA_PATHS`,
the extra paths of the project's configuration, ahead of them, and its `ROOTS`, the module
roots, behind them, in the order the checker reads them, with an editable install left where
its `.pth` puts it among the installed packages, as the launcher of a build's mirror of the project puts them. what the build
would lay out comes from the build's own staging, in a tree that is never written
(`by_stage::staging::lay_out_modules`, `InPlaceLayout`): `_by_project.py`'s `DIRECTORIES`
holds every project directory the build lays out, and `MODULES` every project file laid out
as a module. which entries of `sys.path` are the `PYTHONPATH`'s is told by their paths, as
python spells them (`_by_boot.python_path`), and not by how many there are: python puts one
that is named twice there once, and a debugger can have moved one. what by's own code
imports comes from the installation's directories (`_by_boot.installed`): the standard
library's, which python says where they are, whatever the `PYTHONPATH` names, then the
installed packages', the ones `site` says and the entries `sys.path` holds after the standard
library's, without the program's search paths, one of which an editable install's `.pth` puts
among them. they are taken once, before the program runs. the runner reads `_by_project` and `_by_sourcemap` by their paths, which it
finds on `sys.path` only while python puts its directory at the head. it puts a path
hook in front of python's, which serves every project directory the build lays out,
wherever `sys.path` holds it, with a `_ByProjectFinder`: a `_ByDirectoryFinder` that
takes what it finds only where the build lays it out, a module file of `MODULES` or a
`.by` added since the run started that `by` answered is one of the program, a package or a
portion of a namespace package of `DIRECTORIES`, or a directory made since the run started
that `by` answers the build lays out. a python the program starts is given the search paths
through its `PYTHONPATH`, behind the run's `boot/`. a
`_ByDirectoryFinder`: python's own `FileFinder`, which also finds

- a package with an `__init__.by`, then one with python's own initializer, then a
    directory the checker reads as a package without an initializer
    (`_by_project.py`'s `PACKAGES`, from `by_stage::packages::directory_packages`),
    as a regular package whose initializer is empty and whose `__file__` names it
- a `.by` module, ahead of python's own modules of that name, of which only an
    extension module can be there: `by_stage::staging::lay_out_modules` refuses a
    `.by` and a `.py` of one module, as a build does, and a module of the project
    named as one of by's own the runner finds by name, `_by_runtime` among them, or
    `_by_boot`, which every python the program starts imports
- a `.by` the map has no entry for, added since the run started, which `by` transpiles
    as it transpiles a module saved since (see below), and a directory python would
    make a namespace package of that holds a basedpython module the map has no entry
    for, which `by retranspile` answers whether the checker reads as a package without
    an initializer. the checker reads a directory as one only when it holds a
    basedpython module, and the run read each it had an entry for, so a directory
    holding none it has no entry for is the namespace package portion python makes of it,
    which a module of its name later on `sys.path` is imported ahead of, without asking.
    the runner looks for one below the directory as the checker does: through the
    directories named as a package could be, not through a link to one nor into a
    build's output, counting each file named as a module. what it read of each directory
    is kept for as long as the directory's modification time is the one it read, as
    python's own finder keeps what it read of a directory, and `importlib.invalidate_caches()`
    forgets it: a python reads a directory again only once something in it changed

every python of the program imports the runner as it starts, and the program imports a
module of the standard library's as it would were there no runner: as the project's own
where the checker reads one of that name. so the runner puts nothing into `sys.modules`
but by's own modules, those python imported as it started, the interpreter's built-in ones,
which no file on `sys.path` stands in for, and python's import system itself
(`_frozen_importlib` and `_frozen_importlib_external`, which it uses in place of
`importlib`'s), and one module more, `warnings`: python reports what compiling a module warns
of through the `warnings` the process has, which `_by_code` catches to move to the `.by`, and
whose filters are the process's, so it is the one module of the standard library's a project
module of its name loses to. python imports it itself as it starts when given `-W`,
`PYTHONWARNINGS` or `-X dev`. nothing the runner imports holds a second copy of a module with
state of the process's:

- what the import support uses as it answers an import, it imports privately (`_privately`):
    from the installation's directories, and left out of `sys.modules` with each
    module it imported, as it is loaded. those are leaves, which import none but the
    interpreter's own modules: `opcode`, which `_instructions` reads a class body's bytecode
    with in place of `dis`, `_json`, which `_from_json` and `_to_json` read and write json
    with in place of `json`, and the sha-256 of `_hashlib`, or `_sha2` or `_sha256` where it
    has none, in place of `hashlib`
- `by retranspile` is run by `_run_by` with the calls `subprocess` runs a program with,
    `os.posix_spawn`, and `_winapi.CreateProcess` on windows, its standard error read on a
    thread of `_thread`'s, rather than through `subprocess`, which imports `threading`,
    `signal`, `locale`, `selectors` and the rest. it inherits no descriptor but its standard
    ones, as `subprocess` closes the rest, and the environment the process has, as
    `subprocess` passes it on, where `os.posix_spawn` takes it, from python 3.13 on, and the
    program's `os.environ` before it
- what by's code spawns, reads, closes and starts a thread with are the interpreter's own
    calls, of `posix` or `nt` and of `_thread`, taken as `_by_boot` loads, before the
    program runs (`_by_boot.native`): a program can put its own in `os` and `_thread`, as
    gevent's and eventlet's monkey patching do, which defer a close until a loop of theirs
    runs, or start a greenlet nothing switches to
- the sourcemap is unpacked without `re`
- an exception the program does not catch is reported by python's own excepthook
    (`sys.__excepthook__`), given a traceback the runner left its own frames out of, and
    those that ran before the program's first (`_trimmed`, relinking `tb_next`), in each
    exception chained to it too: `traceback` is imported as python imports it to report
    one, from python 3.13 on, and never before. `_by_runner.format_exception`, which the
    pytest plugin and a session report an error with, imports it as they do. the modules
    the lock is taken with are imported privately by the first `hold()`, as the python
    starts. `pkgutil` is told how to
    list a `_ByDirectoryFinder`'s modules once the program imports it (`_ByFinder`), and
    `_ByFinder.find_distributions` makes a distribution with the `importlib.metadata` that
    asks for it
- `--profile` imports `ast`, `cProfile` and `pathlib` privately, which hold no state of the
    process's, and `--coverage` imports coverage.py from the installation and keeps it in
    `sys.modules`, with what it imports, which it imports itself by name as it runs and
    measures the program's threads through

measured on python 3.13, a python the program starts imports 36 modules where it imported 81,
and starts in 24ms where it started in 32ms: python alone imports 27 and starts in 11ms

a `.by` module's loader is `_ByModuleLoader`, whose path is the `.by`: `__file__`,
the spec's origin and `importlib.resources` are the project's. its code is the
object compiled by `_by_code` at the `.by`'s lines, named as its `__file__` is, and it
writes no bytecode. the runner, run as a script, names itself `_by_runner`, the module
every python the program starts imports it as, so a spec pickles across them. a `.py` module is python's, loaded from where it is.
`pkgutil.iter_importer_modules` is told how to list what a `_ByDirectoryFinder`
finds, the `.by` modules and packages among a directory's python ones, since it would
otherwise list a `FileFinder`'s, which `_ByDirectoryFinder` is to everything that asks

a module the program imports that the build leaves out, or lays out under another
name, is refused (`ty_module_resolver::shadowed_imports`, asked by
`by_stage::staging::lay_out_modules` and reported by the checker). a module saved since
the run started whose source python could not compile is not transpiled: one the parser
finds an error in, one with syntax the python it targets does not have that the lowering
keeps, as python reports both as it compiles a module
(`by_transforms::first_source_syntax_error`), and one that is not utf-8, which the checker
reads a `.by` as, a coding declaration or none. `by retranspile` answers the digest of
its source, the class of python's exception it is — `IndentationError` for the parser's
errors of indentation, `TabError` for an indentation its tabs and spaces measure in
different orders, `SyntaxError` for the rest, a table from the parser's kinds of error —
and where the error is, worded as the parser words it, which python words otherwise; a
null byte is python's own refusal of the source, at no place in it. its loader,
`_ByUnparsedLoader`, raises that exception as its code, which python's loader of a `.py` raises as it compiles one. python leaves
out of the traceback the frames of its import machinery that called its own compile, and
the runner's traceback leaves out those that called by's loader. a source saved since is
asked of `by` as one added is, and `by retranspile` answers one it finds does not parse
with where its error is (`Retranspile::Unparsed`), which `_ask_by` adds to `_UNPARSED`: a module added,
imported by a computed name, or saved with a source that does not parse raises its
`SyntaxError` as it is imported or reloaded. the language server's `by/retranspile`, which a
debugger reloading a saved module asks, answers such a module as a refusal, with the parser's
error among its diagnostics (`Retranspile::refusing_unparsed`): there is no transpile to swap
in. a transpile refused for any other reason is the
transpiler's, and refuses the run, as for any module of the program

### a python the program starts

a python the program starts gets the import support through the environment it
inherits, which is the only thing every way of starting one passes on. the runner
puts the run directory's `boot/` at the head of the program's `PYTHONPATH`. python's
`site` imports the first `sitecustomize` on `sys.path`, and `PYTHONPATH`'s entries come
before the environment's, so a child imports `boot/sitecustomize.py`, which imports
`_by_boot` beside it and calls its `boot()`. `_by_boot`

- takes the run directory's lock shared, and keeps it for as long as the python lives,
    then loads `_by_project`, `_by_sourcemap` and the runner out of the run directory
    above it, by their paths, and calls the runner's `install_in_child`: the path hook
    and `pkgutil`'s listing as the program has them, which serve the tree wherever
    python puts a directory of it on the python's `sys.path`, and the finder of by's own
    modules. the rest of `sys.path` is python's, and
    the excepthook too, since a `.by` module's frames are at its lines already. a python
    older than the one the modules were transpiled for cannot run them and gets none of
    it
- then runs the next `sitecustomize` on `sys.path` after `boot/` as python's `site`
    left it, before the project's directories were put among it: the environment's own, which
    this one displaced, as `sitecustomize`, and never one of the project's, as none runs
    in the program. only one after it: one ahead of it would have been imported in its
    place, and has run. `boot()` does this once in a python: a `sitecustomize` that runs
    the one it displaced, as a debugger's does, finds `boot/sitecustomize.py` ahead of it
    and runs it again

the bootstrap is in the run directory, so a child of a run finds that run's map, and
lasts as long as the run directory does, which the lock each python holds keeps. a
child started with `-E` or `-I` ignores `PYTHONPATH`, and one with `-S` imports no
`sitecustomize`: each gets what python gives it, as it gets nothing of any other
customisation of the environment. its cost is that of importing the runner, once in
each python the program starts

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
`by retranspile RUN_DIR FILE…` (`by_stage::retranspile`), asked once for it and every
other module of the map saved since. it reads what the run was transpiled with from
`_by_run.json`, which also records the python environment the project was checked
against, the directories of the `PYTHONPATH` it was checked with, and every other
environment variable reading the project asked for as the run started, with what it was:
the user's configuration directory, `TY_UV`, a variable a configuration value names. each
is asked of the system the project and its db are read through
(`ruff_db::system::OsSystem::env_vars_read`), the user's configuration directory among
them, and pinned as it was, so that whatever environment asks, and whatever the program
has set since, the program is checked in the run's. a check `by retranspile` keeps in the
run directory is answered again only while every file it looked up holds what it held, the
files the user's configuration is looked for in among them. it checks the whole program out
of the project as it is now with the gate `by run` uses, since a module that checks on
its own can break one importing it, transpiles the module as a re-stage does
(`by_stage::restage::transpile_for_running`), and writes it to the run directory's
`retranspiled/`, holding the project's lock and the run directory's while it writes. it answers the entry as the map's tables spell it, which the runner
adds to them, so the module runs the new transpile at the `.by`'s new lines, and a
frame of it names them. the answer, the line `by retranspile` prints, is also written
whole beside the transpile, named as it is with `.json` for `.py`, because the runner
passes it to nothing else: a debugger reading the run directory can learn there of a
module the program had transpiled again by itself, as it was reloaded, and check the
answer as it checks an entry of the map. an editor's language server answers
`by/retranspile` (see [the editor](editor-protocol.md#reloading-a-module-of-a-program-run-in-place))
as `by retranspile` answers, for a client reloading a module into the program
without starting `by` itself. a `.by` added since the run started is transpiled the same
way, and its answer names the directories above it the checker reads as packages; a file
that is not one of the project's `.by` sources is refused, and so is every file asked
about a directory that is not a run directory of the cache, before anything is read. a
module the program does not check with, or a `by` that is not the build that transpiled
the run, is refused: the module runs its last transpile, at the lines of its python, and
the runner says why once for what the `.by` holds.

what a check found is kept in the run directory's `_by_check.json`: every path the db
looked up, the check and the transpiles alike, with what it found there, a file's
digest, a directory's names or nothing, and the project's `.by` sources and stamps but
those read off the clock, beside the errors that kept the program from running and each
module transpiled. while every one of those is as it was, a check again would find what
this one found, so `by retranspile` answers from it and checks nothing: each python of a
program a reloader restarts after a save asks of the same modules. a type function answers
for what python finds as it runs. the python itself is among those paths, and so is a module
the checker resolved itself, as one that its body imports. what else python reads is not, a
module that such a module imports in turn among it, so a check after that alone has changed
finds what the last one found until a source is saved. nothing is kept of a check or a
transpile in which a python gave no answer, as when it takes too long. `_by_run.json`
records the stamps the run was given and not those it worked out for itself, which
`BUILT_AT` makes different for every run: `by retranspile` works those out again, for a
module transpiled out of the project as it is then

### pytest and coverage.py

pytest finds a test module by file name, and the project has no `.py` for a `.by`. the
pytest plugin of the run directory (`_by_pytest`, loaded through the
`_by_pytest-0.dist-info` entry point beside it, which the runner's finder of by's own
modules hands to `importlib.metadata`) answers for the `.by` files itself, asking
pytest's own rules about the `.py` a build writes for each, at its path with `.py` for
`.by`, so that pytest collects, rewrites and imports what it would of a build's output:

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
- under `--import-mode=importlib` pytest imports a module itself, and each package
    holding it first: by the spec a finder of `sys.meta_path` answers for its path, or
    the one `spec_from_file_location` makes of the file by its suffix, which knows no
    `.by`. while pytest imports a module of the program, the plugin puts a finder at the
    head of `sys.meta_path` that answers its name with the program's spec of it
    (`module_spec_at`). pytest imports a package by its `__init__.py`, and one without by
    its directory, a namespace package's: the plugin has it import a package of the
    program by its directory, its `__init__.by` among them, and takes the program's spec
    of the package as the directory's (`package_directory`)
- pytest names a doctest example's line by the line doctest found its docstring's
    quotes on and the line of the docstring's value it is on, which start on one line in
    python, and not in a dedented `.by` docstring. `_ByDoctestModule` reads the literal
    python reads the value from in the module's transpile, finds where each line of the
    value starts in it, and moves the example to the `.by` line of the text there, which
    the dedent copies from the `.by` (`project_line`)
- pytest looks for a `conftest.py` alone. the plugin wraps the plugin manager's
    `_loadconftestmodules`: after pytest's own search of a directory and its parents,
    it imports each `conftest.by` among them with pytest's `_importconftest`, and puts
    it with that directory's conftests in pytest's order, from the outermost in.
    pytest knows a conftest's fixtures are for its directory by the name it is
    registered under, so a `conftest.by` is registered under its `conftest.py`'s

the plugin is loaded in each python started with the program's environment, which is
how pytest-xdist's workers get it. a run whose every argument is a node id
(`_named_tests`) asks pytest-xdist for no more workers than it has node ids, and for none
when it has one: the plugin cuts a number given to `-n` in a wrapper of
`pytest_cmdline_main`, before pytest-xdist's own turns it into workers, and what
`pytest_xdist_auto_num_workers` answers for `auto` and `logical`, as VS Code's test runner
does, so the run is the one `-n` with that number makes

`--coverage` measures the program with the runner's `_start_coverage` and
`_write_coverage`, and every python the program starts with the import support with
`_measure_child`, told where to write through `_BY_COVERAGE` and which configuration to
read through `_BY_COVERAGE_CONFIG`, as coverage.py tells a subprocess through
`COVERAGE_PROCESS_START`. each writes its own file beside the program's, and `by run`
reports them together, dropping what ran out of the project's part of the run cache. a
configuration whose `concurrency` holds `multiprocessing` is not given to coverage.py with
it: coverage.py would start a second measurement in each process `multiprocessing` starts,
writing a data file of its own and pausing the first. `_measure_processes` writes what such
a process measured as its run ends instead

### unittest's discovery

unittest's loader, which `manage.py test` and `unittest discover` find tests with, never
asks python's import system what modules there are. it lists a directory, takes each file
named `*.py` that matches its pattern, and goes into a directory that has an
`__init__.py`, then imports what it found by name. the imports find a `.by` wherever they
are made, and the listing never names one. it has no hook to answer it through, as
pytest has `pytest_collect_file` for each file of a directory, and a path hook has
nothing to answer either, since none of it is an import

so what it reads of the project is answered as it is in a build. once the program has
imported `unittest.loader`, `_ByFinder` hands it to `_tell_discovery`, which puts
`_AS_BUILT` in place of the module's `os`: `listdir` names each `.by` module of the
program as its `.py`, `isfile` knows that `.py`, and the `__init__.py` of a package that
has an `__init__.by` or that the checker reads as one without an initializer, and
`abspath` answers the `.py` for a module's `__file__`. what the build leaves out is not
there: a module or a package the project excludes, which no import of the program finds.
everything else is `os`'s. whether a file is a module is what an import of it goes by, the
run's record of what the build lays out and leaves out, and for one added since the run
started, `by`'s answer. the pattern, the names, and what a package's `load_tests` is
handed are then unittest's own, and a test is found in place exactly where it is in the
built program

it is the loader rather than django's runner that is told, since every runner that uses
unittest's discovery calls it: a project's own `TEST_RUNNER`, `--testrunner`, `unittest`'s
command line, and each python the program starts. a runner that lists directories itself
is told nothing. the workers of a `--parallel` run discover nothing and import what they
are handed. two more modules are told the same for the files they read themselves:
`unittest.main`, which is given a file by its path, and `django.test.runner`, which looks
for the directory above the packages a path on its command line is in

the view is an object of its own rather than `os`, so code that reaches for
`unittest.loader.os` finds one that is no module, and replaces a name of the view's alone

### django's test runner

nothing of by's is in a run of `manage.py test` unless `BY_TEST_REPORTER` is set. then,
once the program has imported `django.core.management.commands.test`, the module of the
command, `_ByFinder` hands it to the run directory's `_by_django`, which replaces the
`get_runner` the command reads its runner with. where that answers `DiscoverRunner`
itself, the command is given a subclass of it, `_ReportingRunner`, and any other class
is left alone:

- `get_resultclass` answers a subclass of the result class django would use, so that of
    `--debug-sql` and `--pdb` still does what it does, and reports each outcome as it is
    added
- what a failed `assertEqual` compared is kept as unittest writes it into the assertion's
    message, while the run has `_common_shorten_repr` and `pprint` of `unittest.case` keep
    what they write. nothing is written again: a value can change before the failure is
    reported, and writing it can be seen by the test. it is the failure's when the frame
    that wrote it is one of the failure's traceback
- what a test writes is taken where the stream is written to: the `write` and `flush` of
    `sys.stdout` and `sys.stderr` are replaced for the run, rather than the streams, which
    a logging handler configured before the run holds. unittest's runner is given the
    stream underneath, so what it writes stays its own. a write the stream would refuse,
    closed, detached, or given text it cannot encode, is refused as it would be
- the messages are written to a duplicate of the stream's descriptor, which a test that
    closes or replaces the stream leaves open. a process forked of the run's reports
    nothing
- every entry of the report keeps what goes wrong in it from the run

the messages are `_by_teamcity`'s, which `_by_pytest` writes its own with, and so are the
ids of what they are about. whichever of the two reports takes `BY_TEST_REPORTER` out of
the environment as its run begins, so a run a test starts is asked for nothing, and one
that reports nothing leaves it, so a project's own runner that runs pytest is reported by
pytest. `_by_pytest` puts it back as its run ends, and tells each of pytest-xdist's workers
through its `workerinput`

### `--compiled`

`by run --compiled` builds an extension of each `.by` module the program can import by a
name, with the build `by compile` uses (`by_build::prepare_lowered`, the lowering
`by_build::build_lowered` finishes), into the
cache's `objects/`, beside the transpiles. an extension is named by the sha-256 of
everything it is a function of (`by_build::Prepared::identity`: the runtime header, the
C, which holds the module's name and its `.by` path, the compiler's command, and what the
compiler it runs says when asked its version), with the interpreter's own suffix, so a
run that would build what an earlier run built takes the earlier run's extension and runs
no compiler. one that is missing, or does not hold the digest kept beside it, is compiled
in a directory of its own under `tmp/` and written into place, synced to the disk before
it is renamed, and the run directory lists it and its digest with the transpiles, so
garbage collection keeps it as long as a run directory lists it

an extension names its types after the module it was built as, and a class's
`__module__` is read off its type's name, so a module has to be built as the name the
program imports it under, or `pickle` and anything else that imports a class by its
`__module__` finds nothing there. that name is the `.by`'s path below the nearest
directory of the run's search path holding it: the directories at the head of
`sys.path`, where python looks a top-level name up. the nearest, since each of them is
the root of a module tree rather than a package of another: `src/pkg/m.by` is `pkg.m`
with both the project root and `src` on the search path, as a build's output, which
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

### `by repl`

a session is checked and transpiled into the run cache as a program is, by
`stage_in_place`, which `by run` shares: the run directory holds `_by_repl.py`,
the python half of a session, beside the runner, and the session starts it with the
search path as the runner is started, `--path DIR` for each directory: none for a
session that starts in no module, or in a module named, and for one that starts in a
file given by its path, that file's directory and the directories after it, as for a
script. `_by_repl.py` gives itself the import support with the runner's
`_install_in_place`, so the session imports the project's modules where they are, and
so does a python it starts, through the run directory's `boot/`. the module a session
starts in runs as `__main__` from the session's own transpile of it

### what a run in place does

each flag and behaviour of `by run` and `by repl`, and what a run in place makes of it:

| `by run` / `by repl`                                                                          | what it does                                                                                                               |
| --------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| the check gate, `--min-version`, `--python`, the lowering flags (`--soundness`, `--stamp`, …) | as `by build` checks and lowers, but for `build.soundness`, on the program's interpreter: `prepare_run`                    |
| `by run MODULE`, a package's `__main__`, `run.main`                                           | `python -m` semantics, the project's directories on `sys.path` where the checker reads them                                |
| a project with no `.by` source                                                                | runs as one with any: nothing is transpiled, and a `.by` added while it runs is                                            |
| `by run path/to/file`                                                                         | script semantics, the file's own directory first, then the project's directories where the checker reads them              |
| program arguments, the working directory, the exit code, signals                              | the program's, in the directory `by run` was run in                                                                        |
| `__file__`, `__path__`, `importlib.resources`, data files beside a module                     | the project's own                                                                                                          |
| what the program writes                                                                       | lands in the project, where python puts it                                                                                 |
| `__pycache__`                                                                                 | python's own, beside a `.py` of the project; none for a `.by`                                                              |
| a `.by` and a `.py` of one module, a module named as one of by's own                          | refused                                                                                                                    |
| a directory the checker reads as a package without an `__init__`                              | a regular package with an empty initializer, as a build's `__init__.py` makes it                                           |
| tracebacks, chained exceptions, warnings, `inspect`                                           | at the `.by`'s lines, each module compiled there by `_by_code`                                                             |
| a python the program starts (`subprocess`, spawn, forkserver, autoreloaders)                  | imports the project's modules through `boot/`                                                                              |
| a child started with `-E`, `-I`, `-S` or without `PYTHONPATH`                                 | what python gives it                                                                                                       |
| `pkgutil.iter_modules`, django management commands                                            | lists `.by` modules                                                                                                        |
| a `.by` saved while the program runs                                                          | transpiled again as it is next imported or reloaded (`by retranspile`)                                                     |
| a `.by` added while the program runs                                                          | imported, transpiled as one saved since is                                                                                 |
| `--compiled`                                                                                  | extensions in the run cache, each built as the name the program imports it under                                           |
| `--coverage`, `--profile`                                                                     | each `.by` module at its lines; the run cache is left out                                                                  |
| `--launcher`                                                                                  | starts the runner, `--path DIR` for each directory at the head of `sys.path`                                               |
| `--notes`                                                                                     | the notes of a coverage report or profile that was not written                                                             |
| `--in-place`                                                                                  | taken, doing nothing more, for the editors that pass it                                                                    |
| `--in-build`                                                                                  | refused: there is no tree to run in. what it was for, a program given the project's files, is pytest's collection of `.by` |
| pytest: collection, node ids, `--lf`, `conftest.by`, assertion rewriting, xdist, doctests     | `.by` node ids, run where they are; an `__init__.by`'s `setup_module` runs and `--doctest-modules` reads a `.by`           |
| a debugger's reload of a saved module                                                         | `by retranspile` into the run directory, for the runner, a debugger or, as `by/retranspile`, an editor                     |
| the language server's run lens and `experimental` flags                                       | the lens starts `by run`; `initialize` names `inPlace` among the flags of `run` and `repl`                                 |
| `by repl --module MODULE`, `--module path/to/file`                                            | as `by run` runs one, with the project's directory of a file at the head of `sys.path`                                     |
| `by repl --session-file`, `--events`, ctrl-c                                                  | the session's                                                                                                              |

a program is not run out of a copy of the project, as `by build`'s output is run: a
package's `__path__` would be its directory in the copy, so django would write a
migration there, where the project never sees it, and a python the program starts, as
runserver's autoreloader starts one, would run outside the copy without the project's
`.by` modules. a copy is what `by build` writes, and `by restage` reloads a module into
a program run out of one

## reverse transforms

basedpython also supports reverse transpilation — converting standard Python
back into basedpython syntax. see [reverse transforms](reverse-transforms.md)
for details
