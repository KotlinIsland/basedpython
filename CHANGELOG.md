# Changelog

ruff's changelog, from before basedpython forked it, is in [`changelogs/`](https://github.com/KotlinIsland/basedpython/tree/main/changelogs)

## 0.0.10

```sh
uv add --dev "basedpython>=0.0.10"
```

everything in [0.0.10-b1](https://github.com/KotlinIsland/basedpython/releases/tag/0.0.10-b1) is new to
pypi too

### one command

- `buff` is gone: basedpython is
    [one command](https://kotlinisland.github.io/basedpython/cli-reference/#ruff-and-ty), `by`, and
    `basedpython` is the same command under its full name, so `uvx basedpython` runs it. `buff check`
    is now `by lint`, and `buff format` is `by format`. `by ruff` and `by ty` take the whole command
    line of ruff and of ty
- `[tool.basedpython]` configures
    [linting and formatting](https://kotlinisland.github.io/basedpython/configuration/#linting-and-formatting)
    too, with ruff's `lint` and `format` tables, `line-length` and `indent-width`. in a project that
    has it, `[tool.ruff]` and `[tool.ty]` are ignored as a whole, with a warning, where `[tool.ty]`
    was joined with it option by option. it is also read over a `ty.toml` beside it, which took
    precedence before
- [`by server`](https://kotlinisland.github.io/basedpython/features/linter/#linting-and-formatting-in-an-editor)
    lints and formats beside checking types, so an editor runs one server
- `by explain rule` explains the rules of the type checker and of the linter. its json is a list
- the [git hooks](https://kotlinisland.github.io/basedpython/getting-started/#git-hooks) `buff-check`
    and `buff-format` are now `by-lint` and `by-format`

### language

- [only `dynamic` leaves a type unchecked](https://kotlinisland.github.io/basedpython/features/explicit-gradual/)
    in a `.by` file. `(...) -> R` is any callable that returns `R`, which can't be called, and the
    unchecked one is `Callable[dynamic, R]`. `tuple[int, ...]`, `(int, ...) -> R` and
    `Callable[..., R]` are errors. a generic with no arguments, `xs: list`, is `list[*]`, and the
    unchecked one is `list[dynamic]`
- a tuple keeps [any number of runs](https://kotlinisland.github.io/basedpython/features/tuple-types/#several-runs),
    `(*: int, *: str)`, in the order they are written, where they were merged into one, and a subscript
    takes a run as `*=T` or `**=T`
- `_` in a type is a [hole](https://kotlinisland.github.io/basedpython/features/type-holes/), which
    is inferred
- a parameter specification takes its parameter list as one type argument, `A[(int, str)]`, where
    `A[int, str]` is now an error
- the body of a [`type def`](https://kotlinisland.github.io/basedpython/features/type-def/) is type
    checked, asks the checker about its arguments, as in `X <= Y` and `X.members`, and can return any
    type
- a [call type](https://kotlinisland.github.io/basedpython/features/symbolic-type-ops/#call-types)
    takes keyword arguments, `*Bs` and `**P`
- an [attribute typed as a callable](https://kotlinisland.github.io/basedpython/features/callable-attributes/)
    reads as that callable on an instance too, where python would make a method of it, and a
    decorated method binds whatever its decorator returned. one that can't take the instance is the
    new `missing-method-receiver`
- `class let x = 1` and `class var x = 1` may leave out the type
- a modifier that means nothing on a parameter is reported by `by check`, where only transpiling
    refused it

### type checking

- the new [`invalid-descriptor-override`](https://kotlinisland.github.io/basedpython/features/descriptor-overrides/)
    reports a `__get__` that gives something other than what the base class promises
- an exit method is read by the
    [truthiness of its return type](https://kotlinisland.github.io/basedpython/features/exceptions/#with-statements),
    as python reads it, so one that returns `True` swallows every exception.
    `analysis.truthy-exit-suppression = false` turns this off
- an argument of a function cached with `functools.cache` or `lru_cache` has to be hashable
- `functools.partial` of a union, a lambda passed to one and an argument converted for one are checked
    against every member
- a call whose argument is a union is solved for each of its types where that gives a better answer
- a function written in C, as `size = len` in a class body, doesn't bind the instance it is read
    through
- a class declared `abstract` can't be constructed even where it has no abstract method
- [`basedpython_extensions`](https://kotlinisland.github.io/basedpython/features/basedpython-extensions/)
    is the module of the typing features basedpython adds, as `UnsafeUnion` and `LiteralRange`, which
    were imported from `ty_extensions`, and the return value markers and `required_init`, which were in
    `basedpython.markers`. it is a distribution of its own, `basedpython-extensions`, released apart
    from this one. a `.by` file needs neither for the names that are in scope in it

### django

- the names in [database functions, `Window` and `OuterRef()`](https://kotlinisland.github.io/basedpython/frameworks/django/#queries),
    and in the expressions of a model's indexes and constraints, are checked
- the lookups and transforms after a field are checked against those django answers for its class, so
    `filter(title__startwith="a")` is `invalid-field-lookup`
- field names complete in the keywords of `filter()` and the other queryset methods, in `Q`, and in
    the strings that name a field, with the lookups after them
- a setting assigned more than once is read as python runs the module, where it turned template
    diagnostics off

### pytest

- a fixture is read through `@override`, `@final` and `@abstractmethod`
- `request` may be annotated `SubRequest` in a fixture and `TopRequest` in a test, and a parameter may
    be annotated with a type variable
- an alias of a fixture, two fixtures one name may hold, and a fixture that other code sets on the
    module are read as pytest reads them, with fewer false reports of a missing or cyclic fixture
- pytest 9.2 is supported

### playwright

- [playwright support](https://kotlinisland.github.io/basedpython/frameworks/playwright/): an
    assertion that doesn't wait for the page is `non-retrying-assertion`, with a fix to the `expect`
    that does, and a selector playwright can't parse is `invalid-playwright-selector`

### editor

- [completion](https://kotlinisland.github.io/basedpython/features/editor/#names-that-are-not-imported)
    offers the members an extension in a module not yet imported would add, and imports it
- a long signature is broken over lines in a hover
- `it` in a block has a type where the callee is overloaded

### linting and formatting

- the formatter keeps the comments of a cast, a property, a named tuple and a declaration without a
    body where they are, and no longer dedents a string in an implicit concatenation, which changed
    its value
- an import that a class body reads before it binds the name itself is no longer `unused-import`

### transpiling and building

- a project with a `[tool.maturin]` table has its
    [rust extension](https://kotlinisland.github.io/basedpython/packaging/#a-rust-extension) compiled
    by `uv build`, into a wheel for the platform and python it was built with
- [`build.soundness`](https://kotlinisland.github.io/basedpython/features/soundness/#in-a-build) sets
    the runtime soundness checks a wheel is built with
- packaging a project installs its `dependencies` for the build, so `uv build`, `uv sync` and
    `pip install` work where there is no `.venv` yet, and only an error in a `.by` file the wheel
    ships [fails the build](https://kotlinisland.github.io/basedpython/packaging/#what-a-build-is-checked-against).
    an active environment other than the project's own is no longer used. projects that depend on
    each other are [built without isolation](https://kotlinisland.github.io/basedpython/packaging/#building-without-isolation)
- a wheel depends on `typing_extensions` wherever its lowering imports it
- a wheel and a source distribution leave out `.DS_Store` and `Thumbs.db`
- a call of a [reified generic](https://kotlinisland.github.io/basedpython/features/types-at-runtime/#reified-type-parameters-of-a-function)
    function is about four times faster, and so is one whose result has its type arguments checked.
    it is given its type arguments however it is reached, as through an optional chain or a union
- `x is list[*]` transpiles, and a test of a class with only some of its arguments written, as
    `D[str, *]`, tests those, where it was always false
- `x cast! 1` compares with the value, where it raised for `1`
- a property with an accessor block and an initial value sets the value on each instance, where a
    class with some constructors shared it
- `class let a: dict[int, A] = {}`, whose type names its own class or one further down, transpiles for
    python 3.10 to 3.13
- `by transpile DIR` keeps a file that holds something else, names it and exits with 1. `--overwrite`
    replaces it
- a project `by init` writes has basedpython as a development dependency and a `.gitignore`

### compiling

- a compiled class over a builtin takes attributes and weak references as python's does, and a
    compiled exception keeps its fields in `__dict__`, so `copy` and `pickle` keep them
- a module whose name `import` can't spell, as a django migration, is compiled beside its python

## 0.0.10-b1

```sh
uv add --dev "basedpython>=0.0.10b1" --index basedpython=https://kotlinisland.github.io/basedpython/simple/
```

a pre-release, on [basedpython's own package index](https://kotlinisland.github.io/basedpython/getting-started/#pre-releases-and-other-architectures)
and not on pypi. uv and pip pass over it unless a pre-release is asked for, as the version above asks

### language

- [generic callable types](https://kotlinisland.github.io/basedpython/features/callable/#generic-callable-types):
    `f: [T](t: T) -> T` is generic over `T`, which each call of `f` solves afresh
- a [call in a type position](https://kotlinisland.github.io/basedpython/features/symbolic-type-ops/#call-types)
    is the type the call returns, so `-> Fn(A)` in
    `def apply[A, Fn: (A) -> object](fn: Fn, a: A) -> Fn(A)` is what calling `fn` with `a` gives, and
    `apply(len, "abc")` is `Literal[3]`
- a `context` parameter of type [`CallSite`](https://kotlinisland.github.io/basedpython/features/call-sites/)
    is filled at each call with an object that stands for the call as it is written, the same one
    every time the call runs
- a callable type declares
    [`context` parameters](https://kotlinisland.github.io/basedpython/features/context-parameters/#callable-types)
    as a `def` does, `(int, context level: str) -> str`, and a call through a value of it fills them
- [`required init`](https://kotlinisland.github.io/basedpython/features/required-init/) promises that
    every subclass can be built with its class's constructor arguments, so `type(a)(...)` and
    `dataclasses.replace(a, ...)` are safe. a subclass that breaks it is
    `incompatible-constructor-override`
- [`a?!`](https://kotlinisland.github.io/basedpython/features/optional-chaining/#force-unwraps-inside-a-chain)
    force-unwraps through an optional chain: `None` where `a` is `None`, and otherwise what `a!` gives
- a [wrapped optional](https://kotlinisland.github.io/basedpython/features/optional-types/) is the
    union of `None` and its present case, so `int??` is `Some[int | None] | None` and `x is None`
    narrows it, and a value reaching a `T?` or an `int??` is
    [wrapped in `Some(…)`](https://kotlinisland.github.io/basedpython/features/conversions/#the-present-case-of-a-wrapped-optional)
    where it is assigned, returned or passed
- [exception tracking](https://kotlinisland.github.io/basedpython/features/exceptions/#generators-and-context-managers)
    follows what generators and context managers do with an exception thrown in to them, callable
    types take a [`raises` clause](https://kotlinisland.github.io/basedpython/features/exceptions/#callable-types),
    and `python-exception-tracking` tracks python files too
- a type predicate can say
    [what each result means](https://kotlinisland.github.io/basedpython/features/type-is/#else),
    `-> value is OSError else value is not FileNotFoundError`

### type checking

- an [`is` type test](https://kotlinisland.github.io/basedpython/features/types-at-runtime/#type-tests)
    always runs, where one the checker had settled was lowered to `True` or `False`. one that always
    holds is `redundant-type-test`, and `x is list[int]`, which nothing at runtime can answer, is
    `erased-type-check`
- the new `analysis.narrow-unstable` says whether a test or an assignment narrows an attribute, a
    subscript or a name something else may rebind
- the new [`non-terminating-function`](https://kotlinisland.github.io/basedpython/features/non-terminating-functions/)
    warning reports a function that declares a return type but has a `while` loop that is never left
- `b!` on a value that is never absent is the new `redundant-force-unwrap` warning
- [fluid specializations](https://kotlinisland.github.io/basedpython/features/fluid-specializations/#class-attributes)
    reach a collection a class body binds, so `middleware = []` is typed by what the class's methods
    put in it, and a subclass's rebinding is checked against that type
- a value stored by a constructor, as `xs` in `Box(xs)`, no longer widens apart from the object that
    holds it
- a [type parameter nothing uses](https://kotlinisland.github.io/basedpython/features/variance/#an-unused-type-parameter-is-bivariant)
    is bivariant, and marked unused in the editor
- a discarded call that picks which of its arguments to hand back, as `f(a, b)` with
    `def f[T](t: T, t2: T) -> T`, is `unused-return-value`
- a `NewType`, `TypeVar`, enum or other functional definition in a class body is named by its
    classes, `"A.B.N"`, the name pickle finds it by. `analysis.qualified-class-attribute-names` turns
    this off

### django

- the new `invalid-setting-value` reports a
    [setting](https://kotlinisland.github.io/basedpython/frameworks/django/#settings) django refuses:
    `ALLOWED_HOSTS = "*"`, a `STATIC_URL` without its last slash, an `AUTH_USER_MODEL` without its app,
    and a dotted path, as in `MIDDLEWARE` or `INSTALLED_APPS`, that names nothing python can import
- a read of `settings.DEBUG` goes to the settings module's assignment and is found as a reference
    of it, go to declaration goes to django's default, the settings django defines complete in the
    settings module, and the dotted paths in it complete and go to what they name
- renaming a django setting is refused, as django and its apps read it by its name
- a template is checked only where django's own engine renders it, so a jinja template is no longer
    reported for its tags and filters
- the [endpoints](https://kotlinisland.github.io/basedpython/features/editor/#endpoints-and-django-structure) an editor
    lists have the routes of rest framework routers, and the http methods each route answers
- one admin registration that can't be read no longer leaves every `ModelAdmin` of the project
    without its model

### pytest

- a [fixture method](https://kotlinisland.github.io/basedpython/frameworks/pytest/#fixtures-and-dependency-injection)
    that overrides a base class's fixture is checked by what it provides, and one of a generic class
    provides what the class a test is collected under specializes it to
- a test pytest collects only through a module that imports it is checked against what it is passed
    there, and the new `untyped-fixture-request`, off by default, reports its unannotated parameters
- a decorated fixture provides what calling the decorated function gives, and is left untyped where
    that may be a generator or a coroutine
- a `staticmethod` or `classmethod` fixture is typed
- a missing fixture is reported under pytest before 8.4 as it is from 8.4
- the tests named by a pattern that a `pytest_configure` hook adds to `python_functions`,
    `python_classes` or `python_files` are collected
- the lens above a test names the project's own autouse fixtures, and counts each plugin's

### editor

- an editor can name the project's [source roots](https://kotlinisland.github.io/basedpython/features/editor/#source-roots),
    and the command line takes them as
    [`--source-root`](https://kotlinisland.github.io/basedpython/cli-reference/#source-roots)
- attributes complete after `?.`

### transpiling and building

- a cast that checks nothing is lowered to its value, where it was a call of `typing.cast`
- `uv build` of a src-layout project that has a `.DS_Store` or a `.gitignore` both beside `src/` and
    in it no longer fails

### other changes

- the wheels are smaller: `buff` runs inside the `by` beside it rather than carrying its own copy
    of the code they share
- the wheels and release archives are built with the release profile's link-time optimization, so
    `by check` takes less time
- the sdist leaves out the tests
- includes upstream ruff and ty as of astral-sh/ruff ad3cef08bc34, ruff 0.17.8

## 0.0.9

```sh
uv add --dev "basedpython>=0.0.9"
```

basedpython is now beta

### language

- [a basedpython module exports what it binds](https://kotlinisland.github.io/basedpython/features/export-imports/#what-a-module-exports):
    a module that binds no `__all__` of its own is given one, listing every module-level name it
    binds itself that isn't `private` and doesn't start with `_`. a name it only imports is no
    export, one it re-exports is, and a name it may not bind, under an `if` or a `try`, is added as
    the module binds it, so `from m import *` never meets a name the module lacks. a module that
    binds `__all__` itself keeps it
- [`from x export *`](https://kotlinisland.github.io/basedpython/features/export-imports/#star-exports)
    re-exports each name its star import binds, where `from x import *` exports none
- `export` is no longer a declaration modifier: writing one is a syntax error naming `public`, and
    `public` now also spells `public type X = V`
- a [`sentinel A`](https://kotlinisland.github.io/basedpython/features/sentinel/) binds `A` to the
    sentinel, where it was reported as `unresolved-reference`: at module level and in a class body
    `A` is the sentinel's own type, usable as a value, a default and in an annotation (`int | A`),
    and `x is A` narrows both ways. it is lowered to the builtin `sentinel("A")` of PEP 661 when
    the target is python 3.15 or later

### type checking

- a discarded call whose result is a type variable solved from its arguments is
    [judged by those arguments](https://kotlinisland.github.io/basedpython/features/unused-return-value/#functions-that-return-their-argument),
    so `fixed(x)` is silent and `fixed(f())` is `unused-return-value` where `f()` alone would be
- the new [`ignorable-return-value` and `must-use-return-value`](https://kotlinisland.github.io/basedpython/features/unused-return-value/#functions-from-a-package)
    lists in `[tool.ty.analysis]` mark a function, method, class, module or package of another
    project, and `@ignorable_return_value` and `@must_use_return_value` can be imported at runtime
    from the new `basedpython.markers`
- `unused-return-value` has
    [a quick fix](https://kotlinisland.github.io/basedpython/features/unused-return-value/#the-quick-fix)
    that marks the declaration ignorable, with the decorator or in the configuration file
- the [standard library](https://kotlinisland.github.io/basedpython/features/unused-return-value/#the-standard-library)
    marks the fresh copies it makes must-use, as `copy.copy`, `dataclasses.replace`, `pathlib`'s
    path derivations, `min` and `max`
- iterating a value narrowed by truthiness yields the lengths that truthiness allows, so
    `*parent, leaf = parts` under `if parts:` is no longer
    [`refutable-unpacking`](https://kotlinisland.github.io/basedpython/features/refutable-unpacking/)
- each `for` clause of a comprehension is a loop of its own, so a later clause, a filter or the
    element reads what a `:=` bound on an earlier pass
- [fluid specializations](https://kotlinisland.github.io/basedpython/features/fluid-specializations/#uses-in-nested-scopes)
    count uses in nested scopes and, for an instance attribute, in the other methods of its class,
    so `fut = Future()` widens to `Future[int]` from a lambda that gives it its result

### django

- a [`ModelAdmin` written without its model](https://kotlinisland.github.io/basedpython/frameworks/django/#views-forms-and-admins)
    is read at the models the registrations that run as django is set up name it for, an admin
    registered for two models at their union, where it was `missing-type-argument` with `Unknown`
    members
- a row of an annotated queryset has an attribute for each name `annotate()` added, typed as
    django resolves the expression's `output_field` where that is certain, as `int` for `Count()`,
    and `in_bulk()` gives rows with them
- a row has the attribute a `Prefetch(..., to_attr=...)` given to `prefetch_related()` sets
- a row of `values_list(*fields, named=True)` is the named tuple django makes of the fields
- the keys of `extra(select={...})` are names `order_by()`, `values()` and the rest take, and
    attributes of every row, and `extra()` returns a queryset of its receiver's model, so what is
    called after it is checked
- the source of an aggregate given as a string, as `Sum("pages")`, is checked as an `F()` of it is
- a list in a `ModelAdmin`'s `fields`, or in a `fieldsets` entry, is read as django reads it, and
    `fields` is read beside an empty `fieldsets`
- a tag library bound to more than one name is read through each

### editor

- [`buff/rules`, `buff/linters` and `buff/configOptions`](https://kotlinisland.github.io/basedpython/features/linter/#rules-and-options-in-an-editor)
    answer every rule with its documentation, every linter and every `[tool.ruff]` option, and
    `by/rules` answers each rule's documentation
- the rules of a [`# ty: ignore[...]` or a `# type: ignore[...]`](https://kotlinisland.github.io/basedpython/features/editor/#quick-fixes)
    complete and show their documentation on hover, and the codes of a `# noqa:` complete in
    `buff server`
- inside the subscript of a generic,
    [its type parameters](https://kotlinisland.github.io/basedpython/features/kw-subscript/#editor-support)
    complete as keywords and get signature help, go to definition, hover, find references and
    rename

### linting

- a basedpython optional type `T?` is read as `T | None` by the rules that read unions and
    optionals, as PYI016, PYI036, FBT001, ANN401, RUF012 and RUF013

### compiling

- `by compile` builds a `.by` that has a `.byi` beside it, writing the `.byi` as the extension's
    `.pyi`, where it refused the pair as two modules

### other changes

- [getting started](https://kotlinisland.github.io/basedpython/getting-started/#git-hooks)
    documents the basedpython-prek hooks

## 0.0.8

```sh
uv add --dev "basedpython>=0.0.8"
```

### language

- [`eager` imports](https://kotlinisland.github.io/basedpython/features/lazy-imports/#eager-imports):
    an import written `eager` runs where it is written, rather than when a name it binds is first
    read, for an import that is run for what it does, as PySide6's
    `from __feature__ import snake_case, true_property`. with
    [`lazy-imports = false`](https://kotlinisland.github.io/basedpython/features/lazy-imports/#turning-lazy-imports-off)
    every import not written `lazy` runs that way. an `eager` import is never reported as unused

### type checking

- a tuple, a list, a set or a frozenset satisfies a protocol whose `__contains__` takes `object`,
    as numpy's `ArrayLike` asks of a default like `(0.4, 0.8)`
- a call of a method whose parameter is `Overlapping[Key]` asks that the argument be one its body
    can take, so a key of a `dict` and an element of a `set` or a `frozenset` must be `Hashable`
- a union holding an `Overlapping` marker keeps its members, so `Overlapping[K] | None` accepts
    `None`
- an explicit `return-type-inference` or `infer-unannotated-signatures` wins over `sound-types`,
    where it had no effect while `sound-types` was on, as it is under the default preset
- a method that never returns, called on a local bound from a call, ends the branch, as
    `parser.exit()` does for `parser = argparse.ArgumentParser()`

### django

- more of what django refuses in a
    [model's definition](https://kotlinisland.github.io/basedpython/frameworks/django/#model-definition-checks)
    is `invalid-model-definition`: a relation to a model of an app that isn't installed, a relation
    naming an abstract model by a string, and a relation whose reverse accessor or query name
    clashes with a name of the model it points at or of another relation to it
- a `JSONField`, `ArrayField` or `HStoreField` whose default is neither `None` nor callable, as
    `default=[]`, is reported as `shared-field-default`, a warning
- an aggregate django can't name given to `annotate()`, `alias()` or `aggregate()` positionally, as
    `Count("*")`, one given a `filter` or `Sum(F("price") + 1)`, is reported as
    `unnamed-aggregate`, as is a keyword argument given the name django gives a positional one
- the name a positional aggregate is given, as `shelf__count` for `annotate(Count("shelf"))`, and
    an annotation whose name holds `__` can be filtered and ordered by
- `None` as the value of a lookup other than `exact` and `iexact`, as `filter(pages__gt=None)`, is
    `invalid-field-lookup`, the automatic key's lookups included
- a relation takes only the lookups django registers on one, so `shelf__iexact` and
    `shelf__range` are `invalid-field-lookup`, and a lookup past a forward many-to-many field is read
    on the model it points at
- `prefetch_related()` through a manager `as_manager()` or `from_queryset()` makes is checked
- the automatic key is assigned what the class `DEFAULT_AUTO_FIELD` or the app's
    `default_auto_field` names takes
- a `ModelAdmin`'s `list_display_links`, `fields` and the `fields` of its `fieldsets` are checked,
    as is a many-to-many field with a through model of its own named in them
- a function connected to a signal that takes no `**kwargs` is reported as
    `invalid-signal-receiver`
- a drf `SerializerMethodField` whose method its serializer doesn't have is reported as
    `invalid-serializer-field`
- a route without a name is checked against its view, and the route names the editor and the
    [route checks](https://kotlinisland.github.io/basedpython/frameworks/django/#template-and-route-names)
    read are read from `urlpatterns` as `reverse()` reads them. a `{% url %}` naming a route of the
    admin, as `{% url 'admin:index' %}`, is no longer `unresolved-route`
- a template tag or filter a library registers twice is checked against its last registration
- hovering a model field shows its column, whether it is `null`, its default, its help text and
    what an instance reads it as, and hovering a setting shows django's default for it and whether
    the project sets it

### transpiling

- `X[*]` is lowered wherever a type holds it: a typed dict literal, an inline protocol, a callable
    or tuple type, an intersection and a type parameter's bound, and `*tuple[int, *]` unpacks at
    python 3.11

### other changes

- `--output-format` `github`, `junit` and `sarif` name basedpython, where they named ty
- includes upstream ruff and ty as of astral-sh/ruff 91da9cefa4ea

## 0.0.7

```sh
uv add --dev "basedpython>=0.0.7"
```

### language

- [anonymous functions](https://kotlinisland.github.io/basedpython/features/anonymous-functions/):
    a `def` without a name can be written where a value is expected, as
    `let a = def (x: int) -> int:` followed by its body, and its value is the function. its header
    says everything a named `def` can: parameters, a return type, `raises`, type parameters and
    `async`

### type checking

- [integer range types](https://kotlinisland.github.io/basedpython/features/range-types/):
    `LiteralRange[start, stop]` is the set of exact ints from `start` up to `stop`. iterating
    `range(...)` produces one, arithmetic and comparisons fold through them, ordering comparisons,
    `==` and `in range(...)` narrow by them, growing ranges widen soundly in loops, and a value
    declared as one is checked by its class and its ends at runtime
- `range` is generic in its elements, `range[out Element: int = int]`, so `range(10)` is a
    `range[LiteralRange[0, 10]]` and a generic call, indexing, slicing and `reversed` keep them
- a `.py` float literal is its own literal type and float arithmetic folds as cpython computes it,
    under the new [`float-literal-types`](https://kotlinisland.github.io/basedpython/features/float-literals/#in-python-files)
    option, on under the `strict` preset and off under `ty-compatible`
- a literal operation that raises, as `1 / 0`, a modulo by zero or a negative shift count, is
    `Never` under the new
    [`precise-raising-literal-operations`](https://kotlinisland.github.io/basedpython/features/precise-raising-literal-operations/)
    option, on by default and off under `ty-compatible`. a `.by` file always infers `Never`
- under the `strict` preset `strict-generic-narrowing` is on, so `isinstance(x, Foo)` on an
    `object` [narrows to `Foo[*]`](https://kotlinisland.github.io/basedpython/features/star-projection/#narrowing)
    rather than `Foo[Unknown]`, and a `.py` file shows the projection as `Foo[*]` too
- `X[*]` on a variable's annotation is `Top[X[Any]]`, as on a parameter's
- a [generator expression over a known number of items](https://kotlinisland.github.io/basedpython/features/tuple-types/#generator-expressions)
    yields that many, while nothing can have advanced it: `tuple(str(x) for x in (1, 2, 3))` is
    `(str, str, str)`
- a function unpacking a keyword-variadic pack, `def f(**kwargs: **Kwargs)`, is assignable to the
    arrow `(**Kwargs) -> int` that unpacks it
- a function stored in a dataclass field is read back unbound
- a comparison operand the same comparison rebinds, as `x` in `x < (x := 100)`, is not narrowed
- every operand of a boolean operation read as a type in a `.by` file, `1 or 2` or `A and B`, is
    reachable and checked, and a declared alias, a `TypeForm` argument or a value returned as a
    `TypeForm` spelled that way is lowered as a type
- a loop of a few `or`s and `and`s in a `.by` file no longer infers `Unknown` for what its body
    binds, and narrowing through a long `try` body of them is no longer lost
- `a = b = if c:` with a suite that declares a name no longer panics the checker

### django

- [what django refuses in a model's definition](https://kotlinisland.github.io/basedpython/frameworks/django/#model-definition-checks)
    is reported as `invalid-model-definition`: an `on_delete` of `SET_NULL` or `SET_DEFAULT` the
    field can't take, a relation to an abstract model, and a name a model's `Meta` binds that isn't
    one of its options. calling an abstract model is `abstract-class-instantiation`. a field a
    model inherits from an abstract one is checked on the model that inherits it
- a [generic view or model form written without its model](https://kotlinisland.github.io/basedpython/frameworks/django/#views-forms-and-admins),
    a bare `DetailView`, `ListView`, `UpdateView`, `CreateView`, `DeleteView` or `ModelForm`, is
    read at the model django reads off the class, rather than with `Unknown` members
- every string naming a model's fields is read by one resolver, with hover, go to definition and
    completion inside it, and find references and rename of a field include the strings, the
    lookup keywords, a `Q`'s keywords and a to-one relation's `<name>_id`. rename and references
    can start from inside such a string, and go to definition answers on the members django adds
    to a model, as `book.author_id`, `author.book_set` and `get_color_display()`
- more of what django raises is reported: the keywords of a `Q` given to `filter()`, `exclude()`,
    `get()`, `annotate()` or `alias()`, an `in` or `range` lookup given a value django can't
    iterate, a negative queryset index or slice as `negative-queryset-index`, a non-editable field
    named by a model form, the keys of `get_or_create()`'s and `update_or_create()`'s `defaults`,
    `bulk_create()`'s, `in_bulk()`'s and `dates()`'s field names, a name `only()` or `defer()` is
    given past a field that is no relation, `values_list()` given `flat` with `named` or with more
    than one field, and a `-` prefix outside an ordering
- a change to the query of a sliced queryset, as `Book.objects.all()[:5].filter(...)`, `.delete()`
    or `.order_by(...)`, is reported as `sliced-queryset-change`
- the `Q`s an expression holds, as `Count("shelf", filter=Q(...))` or `When(Q(...), then=1)`, are
    checked as lookups and renamed with the fields they name
- a lookup takes what the field's own preparation of its value takes, as `filter(active="t")` or
    `filter(count=Decimal("1.5"))`. a pattern lookup, as `startswith`, takes any value, and a
    `contains` or `contained_by` on a `JSONField`, `ArrayField` or `HStoreField` takes what the
    field takes
- `_meta.get_field("title")` is the field django gives for the name, and a name it raises
    `FieldDoesNotExist` for is `invalid-field-lookup`
- a model's `_default_manager` and `_base_manager` are the managers django gives, rather than
    `Manager[Self]`
- a manager has the `QuerySet` methods django copies onto it that its stub leaves out, as
    `fetch_mode()`
- renaming a field rewrites `get_<name>_display()`, `get_next_by_<name>()` and
    `get_previous_by_<name>()`, wherever a string names them, as a drf serializer's `Meta.fields`
    or an admin's `list_display`, and a relation's attname in a drf serializer's `Meta.fields`
- the endpoints view reads `urlpatterns` as `reverse()` does, so a list built with `*`, `+` or
    `static(...)`, one imported from another module, and a view class's own `as_view()` give
    their endpoints
- a model form's or filterset's `Meta.fields` may name only a field it declares beside the model's,
    and a `Meta` deriving from another names the other's model
- the options of an abstract model's `Meta` are checked for the models that inherit them
- a model field's types are read as the installed django-stubs declare them, 6.1.3's type parameter
    defaults and constructor overloads included, and django-stubs 6.1's managers and `objects` are
    read as django gives them
- discarding the result of a method django marks `alters_data`, as `Item.objects.create(...)`, is
    not an `unused-return-value`
- a lookup on a `UUIDField` takes an `int`, as django prepares it
- a model binding another field to the name of an abstract parent's field is no longer
    `incompatible-attribute-override`
- `by/djangoStructure` gives a relation named by a string, and a many-to-many field, its type
- the whole project is read whatever paths `by check` names, and a python file is checked for
    django only where django is installed

### pytest

- [a test or a fixture is typed where it is written](https://kotlinisland.github.io/basedpython/frameworks/pytest/#tests-that-run-in-several-places):
    its body sees the fixtures, marks and `params` of its module, the classes it is defined in, the
    conftests above it and the plugins, and
    [what pytest passes it wherever else it runs](https://kotlinisland.github.io/basedpython/frameworks/pytest/#tests-that-run-in-several-places)
    is checked as `inconsistent-fixture-type`, or `unverifiable-fixture-type` where the source is
    not read. this covers each parameter, a fixture's `request.param` and
    `request.getfixturevalue("name")`
- an unannotated fixture provides what it returns, or what it yields for a generator fixture, a
    fixture declared abstract provides its written return type, and an asynchronous fixture
    provides what anyio awaits from it under pytest 9
- a test set up with an abstract fixture with a trivial body is reported as
    `abstract-method-call`
- a test parametrized with values not written out, as an enum class, takes the iterable's element
    type, and a test's values are read through pytest-asyncio 1.4 and 1.5
- the plugin layer reads `--noconftest`, `--confcutdir`, conflicting entry points, project plugin
    modules and `pytest_fixture_setup` wrappers as pytest does
- pytest's checks are reported from the check pass, and pytest support never ties a project's
    checking into one salsa cycle
- what pytest passes a test is not checked where pytest never collects it, beside a test whose
    collection fails in the same module or class

### transpiling

- `X[*]` holding a type variable tuple below python 3.12, as `tuple[*Ts, *]`, and an `X[*]` inside
    another, as `dict[*, list[*]]`, are lowered, where they were a transform conflict

### editor

- [`by/optionsSchema`](https://kotlinisland.github.io/basedpython/features/editor/#settings)
    answers the json schema of the options, and the `pyproject.toml` tables they are read from, for
    an editor to edit them as a form
- [`buff/formatSample`](https://kotlinisland.github.io/basedpython/features/linter/#formatting-in-an-editor)
    formats a sample of code as `buff` would format the open document named, to preview the
    project's style

### compilation

- an extension is compiled again whenever anything it was compiled from differs, its C, the
    runtime header, the compiler or its command, which `<extension>.built-from` records beside it
- `by compile` takes `--output-format` and `TY_OUTPUT_FORMAT`, printing one document of every
    diagnostic for a format meant for a program
- a compiled class keeps more of what its module put on it: a property as the very object the
    module made, a value put on it after its `class` statement, annotations holding a class of the
    module inside `list[...]` or `|`, `typing`'s special forms, and a tuple or frozenset as one
    copy keeping its class
- a nested generator's computed default is filled from its environment, and one with a required
    parameter after a defaulted one is declined as a nested function is
- a value a soundness check refuses lives as long as python keeps it

### other changes

- a panic, and a fix that introduces a syntax error or never settles, asks for an issue on
    basedpython's issue tracker rather than ty's

## 0.0.6

```sh
uv add --dev "basedpython>=0.0.6"
```

### django

- a [template or route named in python](https://kotlinisland.github.io/basedpython/frameworks/django/#template-and-route-names)
    that django would not find is reported where it is written, as `unresolved-template` and
    `unresolved-route`: a template given to `render()`, `get_template()`, a `TemplateResponse` or a
    view's `template_name`, a route given to `reverse()`, `redirect()` or `resolve_url()`, a
    `RedirectView`'s `pattern_name` and a login url of `django.contrib.auth`, its settings
    included. the arguments a route is reversed with are checked against its pattern and every
    pattern it is included under. each call is told by the function it calls, whatever it is
    imported as, and a name is reported only where everything django would search is written out
- a template django would refuse to compile is reported where the mistake is written: an
    `{% endblock %}` naming another block, a block named twice, an `{% else %}`, `{% elif %}` or
    `{% empty %}` out of place, arguments a filter or a tag does not take, django's own, its
    `i18n`, `static`, `l10n`, `tz` and `cache` libraries' and a library's `simple_tag`,
    `inclusion_tag` and `simple_block_tag`, an expression django cannot read, and a `{% load %}`
    of a word no library has the name of. blocks are paired, and an unknown tag or filter is
    looked for, the way django's own parser does it
- a tag library's tags and filters are read whether it registers them as decorators or by calling
    `Library`'s methods, as `register.filter("shout", shout)` does
- a template directory written as an f-string, as `f"{BASE_DIR}/templates"`, is read
- the field names of `select_related()`, `prefetch_related()`, `distinct()`, `update()`,
    `bulk_update()`, `save(update_fields=...)`, `refresh_from_db(fields=...)`, a model's
    `Meta.indexes`, `Meta.unique_together` and `Meta.constraints`, and a `ModelAdmin`'s options are
    checked as django checks them
- a queryset carries the names `annotate()`, `alias()` and `values()` add to it, and a filtered
    relation's, so `order_by()`, a lookup or `values()` naming one is accepted, and an annotation
    named as a field of the model is reported
- `pk`, the automatic `id` and a foreign key's `<name>_id` take what their field takes, in a
    lookup, `create()`, the constructor and an assignment, and a property with a setter is a
    constructor keyword
- a field an abstract model's child removes, as `username = None`, is not a field of the child
- a queryset method a class of the project overrides is left alone, through a manager and a
    related manager too

### pytest

- each value a `parametrize` mark passes is typed as the value of a binding of its own, and
    checked against an annotated parameter as an assignment to the annotation is, so `[1, 2]`
    passed to a `list[float]` is accepted
- a fixture is looked up by asking only the bindings whose syntax may give it the requested name,
    which makes a cold go to definition on a fixture such as `monkeypatch` much faster
- a fixture pytest fails a test for as it sets it up is reported: `fixture-scope-mismatch` where
    a fixture requests one of a narrower scope, `cyclic-fixture-dependency` at each request of a
    cycle of fixtures, and `missing-request-param` where `request.param` is read and nothing passes
    the fixture a parameter
- a call of a fixture, which fails the test, is reported as `direct-fixture-call` where it
    certainly runs

### editor

- the [tests of a project](https://kotlinisland.github.io/basedpython/features/editor/#tests)
    are collected while `by check` reports errors, and a `.by` module that cannot be read, parsed
    or transpiled is collected as pytest collects a `.py` python cannot compile
- [`by/collectTests`](https://kotlinisland.github.io/basedpython/features/editor/#tests)
    collects a project's tests again on request, `collecting` is `true` from the moment a
    collection is due until its result is served, and `by/testItemsChanged` is sent as a
    collection becomes due and whenever one ends

### other changes

- the package requires python 3.9, and has its own summary, keywords and classifiers
- the runner keeps a module spec when run as a script, so python 3.15 no longer warns
    `Module globals is missing a __spec__.loader` when pytest formats a collection error

## 0.0.5

```sh
uv add --dev "basedpython>=0.0.5"
```

### pytest

- under `BY_TEST_REPORTER=teamcity`, an
    [IDE's test runner](https://kotlinisland.github.io/basedpython/features/editor/#tests)
    is sent each finished test and subtest as a `byTestReport`: its outcome, phase, duration and
    parameters, the exception it failed with, every exception chained to it and an exception
    group's members, the frames pytest shows of each, which are a library's and which the test's,
    with their arguments and, under `--showlocals`, locals, pytest's explanation of the assertion,
    what was captured of it, what its teardown raised after it failed, and why a test was
    skipped, xfailed or xpassed and where its skip was raised. each test's report is in its own
    messages, and pytest's terminal output keeps only what is of no test
- a failed `==` says where its right side is written in the test's own file, the `.by` of a
    `.by` test, with the actual value as a python literal that reads back as exactly that value,
    so an IDE can write the actual value over the expected one. it says too whether the right side
    is a literal, and whether the assertion is in the test itself and inside a loop, where it may
    have failed with another value. the standard `actual` and `expected` of a `==` of builtin
    values are written as the assertion failed, before a `finally` of the test can change them
- a frame of a function the transpiler wrote or renamed says what it stands for in the `.by`, the
    block of a trailing lambda or a property accessor, `init`, a `private` method or a helper of
    the transpiler's own, with the `.by`'s name of it and of the function around it, and
    `_by_sourcemap.py` records the same for a debugger
- the session is sent before the first test, its python, pytest, plugins, rootdir, configfile and
    arguments, and under pytest-xdist how many workers it starts and how many `-n` asked for
- the messages reach the IDE intact under a c locale and through an output python does not encode
    as utf-8, a non-strict xpass's reason is its message, a subtest is named by its own part of
    pytest's heading, and a record `log_cli` writes after a subtest was reported keeps its phase

### django

- `Model.pk` is a property: read through the class it is a `property`, read through an instance
    it is the type of the primary key field, a custom key such as a `UUIDField` among them, and an
    assignment to it accepts what the key field accepts

### editor

- the [inferred variance hint](https://kotlinisland.github.io/basedpython/features/variance/#inlay-hints)
    is shown in a `.py` file too, without the edit that writes it, as python has no variance keyword

### types

- a collection display as a default of a parameter whose annotation names a type variable
    [initialises it](https://kotlinisland.github.io/basedpython/features/parameter-defaults/) as
    any other default does: `[1]` against `list[T]` is a `list[int]`, which a call solving `T` to
    `int` falls back on and a call solving it otherwise is reported for, where the default itself
    was reported as a `list[T | int]`

### transpiling

- a module whose `match` is polyfilled for a target below python 3.10 keeps the columns its
    sourcemap maps back to the `.by`, where it lost every one

### other changes

- the variance keywords, `in`, `out` and `in out`, are rejected in a `.py` file, and `out` is read
    as one only before a name, so a type parameter can be named `out`
- includes upstream ruff and ty as of astral-sh/ruff 093cb1419f82

## 0.0.4

```sh
uv add --dev "basedpython>=0.0.4"
```

### `by run` and `by repl`

- [`by run`](https://kotlinisland.github.io/basedpython/by-run/) and `by repl` run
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
- unittest's discovery, and so `manage.py test` and `python -m unittest discover`, finds a `.by`
    test module where the built program finds its `.py`, in the program and in every python it
    starts, where it passed having run none of them
- a module of the project named as one of the standard library's is the project's, as the
    checker reads it, in the program and in every python it starts. under `--coverage`,
    coverage.py and every module it imports stay imported from the environment, so a project
    module named as one of those is the environment's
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
- a traceback keeps the frames of a hand-written `.py` entry above the first `.by` frame, where
    `main.py` calling into a failing `.by` module lost `main.py`'s lines

### pytest

- the fixtures of installed plugins resolve, from pytest's own plugins, the `pytest11` entry
    points, a `-p` in `addopts` and a `pytest_plugins`, so pytest-django's `client` and
    pytest-mock's `mocker` take the types they declare and go to their definitions rather than
    being reported as [`unknown-fixture`](https://kotlinisland.github.io/basedpython/frameworks/pytest/#fixtures-and-dependency-injection).
    `-p no:<name>` and `--disable-plugin-autoload` in the configuration are read, and a plugin
    whose module does not resolve provides no fixture, as pytest fails to load it
- a fixture is looked up as pytest looks it up: in the conftests pytest loads for its
    configuration, a `conftest.by` among them, through a test class, its bases and the classes it
    is nested in before the module, among the fixtures a test module or conftest imports, and
    under every class and module pytest may collect a test in, so a test collected more than once
    takes what any of them gives it. a name parametrized directly shadows every fixture of its name
- an async fixture provides what pytest-asyncio awaits from it, in auto mode or declared with
    `@pytest_asyncio.fixture`, or what anyio's plugin awaits from it, a fixture returning an
    iterator without yielding provides the iterator, and a fixture's own type variables are
    unknown in what it provides
- an unannotated parameter a `parametrize` mark passes directly takes the union of the types of
    the values the mark passes it, and an annotated one is checked against each of them as
    `invalid-fixture-type`. a name passed with `indirect` takes the type of the fixture that
    receives it, whose `request.param` takes the types of its `params` and of the values tests pass
    its name indirectly
- the test methods of a collected `Test*` class are typed and checked like test functions, and
    which tests pytest collects is read from the configuration it finds: `python_files`,
    `python_classes`, `python_functions`, `testpaths`, `norecursedirs`, and a function's or class's
    `__test__`
- only the parameters pytest asks the fixtures for are checked: not one with a default, the
    receiver of a fixture method or what a `mock.patch` decorator fills. a decorator typed as giving
    back the function it is applied to is read through, and any other decorator leaves the test's
    parameters unchecked
- a fixture's name in a `usefixtures` mark or a `request.getfixturevalue` call is read as a
    parameter of that name is: a name pytest finds no fixture of is reported as `unknown-fixture`,
    a `getfixturevalue` call only where its `FixtureLookupError` certainly fails the test, and
    `request.getfixturevalue("x")` returns what the fixture provides, or a directly parametrized
    name's values
- `unknown-fixture` reports a request only where it certainly runs, and leaves unreported what a
    `pytest_generate_tests` hook that only parametrizes names it spells may supply, the names an
    f-string fixture name may match, a fixture a function declares and binds later, and a binding
    that may hold a fixture under pytest before 8.4. it reports a name a test imports from where it
    is bound to something that is not a fixture
- `invalid-parametrize` checks a mark's names against the fixtures pytest computes the test uses,
    and reports whatever else pytest refuses of a `parametrize` mark as it collects a test, for the
    test's own marks, its classes' and its module's, and a mark applied to a fixture
- a mark pytest refuses by its name as it imports a test module, a mark no marker is registered
    for under strict markers, a misspelling of `parametrize` or a name starting with `_`, is
    reported as [`unknown-mark`](https://kotlinisland.github.io/basedpython/frameworks/pytest/#marks)
- go to definition, hover and find references follow the fixture the checker types a parameter
    by, and work from a `usefixtures` or `getfixturevalue` string and from a name a `parametrize`
    mark passes with `indirect`. a fixture's usage count counts the tests and fixtures that ask for
    it, and a test or an autouse fixture has none
- [renaming a fixture](https://kotlinisland.github.io/basedpython/features/editor/#rename)
    renames every request that finds it, parameters with their uses and strings alike, from its
    `def`, a request or its `name=`, and refuses, saying why, a rename that would change what any
    request is given
- completion offers the fixtures a parameter, a `usefixtures` mark, a `getfixturevalue` call or
    an `indirect` name may ask for, with their types, a test's parametrized names at its parameters
    and its parameters in a mark's names, and after `pytest.mark.` the markers a run of the module
    registers, whose registration hover shows and go to definition goes to
- the `fixtureParameterTypes` inlay hint shows the type pytest passes an unannotated parameter,
    a fixture's or a `parametrize` mark's values, and `parametrizeArgumentNames` names each value of
    a mark's parameter sets with the name the mark passes it by
- a code lens above each test shows the
    [autouse fixtures](https://kotlinisland.github.io/basedpython/features/editor/#tests)
    pytest sets up for it, and goes to them
- [`by/testItems`](https://kotlinisland.github.io/basedpython/features/editor/#tests)
    answers from pytest's own collection by default: the server runs `by collect-tests` as it
    starts, when a test file, a conftest or the pytest configuration changes and on a save, never
    in an untrusted workspace, and tells the client of a new answer with `by/testItemsChanged`. each
    file says whether its tests are pytest's or read from the text, with `collectionUnavailable`
    saying why, a file edited since is `unsaved`, and a collector that failed is an error item
    with a one-line summary. the `testCollection` setting, or a request's, chooses `static` instead
- `by/testItems` lists the cases of a parametrized test as its children, each at the parameter set
    it came from, with pytest-asyncio 1.4 and 1.5 too. read from the text, a module or class pytest
    fails to collect is an error in place of its tests, and an error pytest raises applying a
    `parametrize` mark is at the call that made it
- pytest collects a `.by` test module where it is, under its `.by` node id, with
    `--doctest-modules` and the `setup_module` of an `__init__.by` too, in each of its import
    modes. running pytest needs pytest 8.0 or later, and an older one is refused, saying so
- under pytest-xdist `BY_TEST_REPORTER=teamcity` reports each test a worker runs, which named no
    test there. each message says which test or suite it is of by a `nodeId`, so that tests running
    at once are told apart, a file run in two goes is one suite, and an assertion comparing what
    cannot be written, a side whose `repr` raises or half a surrogate pair, fails its own test
    rather than ending the run
- a `by run pytest` that names its tests by node id, as an editor runs them, asks pytest-xdist
    for no more workers than it names node ids, and for none when it names one, so a test debugged
    alone runs where the debugger is
- [`by run --coverage`](https://kotlinisland.github.io/basedpython/frameworks/pytest/#running-tests)
    measures every python the program starts, pytest-xdist's workers among them, and the processes
    multiprocessing forks off
- an error pytest reports, of a test module, a conftest or a package's `setup_module`, leaves out
    the frames of by's pytest plugin, as pytest alone reports it

### `by build` and `by compile`

- [`by build`](https://kotlinisland.github.io/basedpython/cli-reference/#by-build) mirrors the
    project file for file: `src/app/main.by` lands at `build/src/app/main.py`, and a `templates/`
    or `manage.py` at the project root at the top of `build/`, so `__file__`-relative paths,
    resource readers, metadata scans and scripts find in the built program what they find in the
    project. `build/_by_launch.py`, plain python the build writes, starts the program with the
    project's search paths on `sys.path` in the order the checker reads them, as `by run` does,
    and `_by_build.json` records the tree's `layout` and its `searchPath`. `by compile` writes
    each extension beside the python of its module
- [`shadowed-first-party-module`](https://kotlinisland.github.io/basedpython/features/packages/#modules-that-python-resolves-differently)
    reports a name python takes from elsewhere once the project is laid out as a mirror: one the
    project root, which python searches first for a module run from it, provides for another
    module than the checker reads, one python imports as it starts, as `os` imports `stat`, a
    relative import python resolves otherwise in a module of two nested
    roots, and a module the build leaves out. it reports an import in code the checker takes for
    unreachable too, but not one under `if TYPE_CHECKING:`, and `by build` and `by run` refuse
    what it reports. two module roots providing one name are not reported where python, searching
    them in the checker's order, takes the one the checker reads
- [`unshippable-first-party-module`](https://kotlinisland.github.io/basedpython/features/packages/#a-name-a-wheel-installs-differently)
    asks the same of a project packaged with `basedpython.build` as a wheel installs it: a package
    two packaging roots provide, one named as a module of the standard library's, one another
    distribution of the environment installs too, and an import, in a module the wheel ships, of
    one it does not ship. `uv build` refuses to package what it reports, and a namespace package
    the project declares at the top of a packaging root is shipped
- an [editable install](https://kotlinisland.github.io/basedpython/packaging/#editable-installs)
    imports what a wheel of the project installs, where the wheel installs it, from `build/`,
    through an import hook its `.pth` runs, so a top-level `helpers.py` of the project is not the
    environment's `helpers`. `by check` of another project with the install in its environment
    resolves the same names
- a basedpython source an ignore file hides is no part of the project, and an import of one is
    reported as of one the configuration excludes
- `by compile` checks the files it is given as `by check` checks its arguments, rather than the
    whole project, and reports each diagnostic once
- `by compile` and `by run --compiled` lower each module out of the whole project, at the version
    of the interpreter the extension is built for, so a name another module defines is seen
    through as the interpreted build sees it, and a definition is compiled only where it does
    what the interpreted python does, and otherwise left to its interpreted definition
- a [compiled](https://kotlinisland.github.io/basedpython/features/compilation/) module answers
    as python does in many more places: a loop's closures and its `range` counter, the order a
    walrus rebinds an operand in, an unbound local or `except ... as` name, a list a loop appends
    to, a subscript of a compiled generic class, a class another module derives from, a class
    method filling a type slot, and `obj.__dict__` replaced or deleted

### django

- a `manage.py` lens runs the command in place, so what it writes, a migration among it, lands in
    the project as it writes it. it runs through `by run` whatever the project's sources, where a
    project with no `.by` source ran on python
- a relation declared in one module gives its
    [reverse accessor](https://kotlinisland.github.io/basedpython/frameworks/django/#reverse-accessors)
    and lookup name to a model of another, read from the modules the settings module's installed
    apps import as django is set up, and a name a model lacks is reported only where every
    installed app can be read
- a relation's `to` written as a string, `"self"`, `"Author"` or `"library.Author"`, points at
    the model django resolves, a string `through` too, and a relation to the model itself gives it
    its own reverse accessor. a related name with `%(app_label)s` is formatted with the app's
    label, and a field class's keywords are read through the constructors that hand them on
- the model [`AUTH_USER_MODEL`](https://kotlinisland.github.io/basedpython/frameworks/django/#the-user-model)
    names is the user model wherever django-stubs spell it: `get_user_model()`, `request.user`
    and `ForeignKey(settings.AUTH_USER_MODEL)`
- a manager `as_manager()` or `from_queryset()` makes is the class django makes, with the
    queryset's methods, a manager read through a model is of that model, a queryset or manager
    class written without its model is generic over it, and a lookup through one whose model is
    a type variable is checked against the variable
- without django-stubs, a model has what `ModelBase` gives it, `objects`, `_meta`,
    `DoesNotExist` and its `<field>_id` columns
- a model inheriting from a concrete one has the parent link django adds, `place_ptr`, a model
    gets the fields of its abstract bases as django copies them, a `Meta` option a stub leaves
    unsaid is read from django's source, and a value read while a class statement runs sees what
    the models created before it added
- a lookup spans a reverse relation by its query name, a generic relation, and a relation to a
    proxy model, and a parent's parent links are left out of its children's lookups
- a drf declared field is no longer checked against `Field`'s attributes, a concrete model's
    `Meta` is no longer reported as an attribute override, and only a concrete model's
    `Meta.ordering` is checked
- [`by/djangoStructure`](https://kotlinisland.github.io/basedpython/features/editor/#endpoints-and-django-structure)
    answers a django project's structure as django sees it as it sets the project up, for an
    editor's structure view: its apps, models with their fields and relations, admin, views and
    templates, forms, serializers, signal receivers, management commands and databases
- [`by/testItems`](https://kotlinisland.github.io/basedpython/frameworks/django/#running-tests)
    names what runs a file's tests, `manage.py test` in a django project without pytest-django,
    and lists the tests django's runner collects there, and `by run manage test` reports the
    run to an IDE's test runner with `BY_TEST_REPORTER=teamcity`, as a run of pytest does

### editor

- a completion in a class body offers an
    [override](https://kotlinisland.github.io/basedpython/features/editor/#overrides-and-special-methods) as the
    whole declaration *override methods* writes, its types imported and its body selected, and
    the [special methods](https://kotlinisland.github.io/basedpython/features/editor/#overrides-and-special-methods)
    the class does not have yet, `__exit__`, `__iter__`, `__add__` and the rest
- in a `.py` file, `enum`, `dataclass` and `protocol` complete to the
    [class python writes](https://kotlinisland.github.io/basedpython/features/editor/#completions)
    for each, with its imports
- an auto-import taken on a file's first line no longer loses its import in intellij
- the language server follows workspace folders the client adds and removes: an open document
    moves to the project now holding it, a client that starts the server before it has a folder
    no longer gets its working directory as a second workspace, and a `by check` in a folder added
    later finds the server holding it
- a document's diagnostics pushed to a client that does not pull them are worked out off the
    main loop, so the server answers other requests meanwhile and an edit cancels the check

### types

- [`analysis.lexical-return-callable-typevars`](https://kotlinisland.github.io/basedpython/features/lexical-return-callable-typevars/)
    keeps a type variable that only a returned callable mentions on the function, off by default
- [`super[...]`](https://kotlinisland.github.io/basedpython/features/super/) given a choice
    between classes, `super[A if c else B]`, is reported as taking a single class
- a `cast` to a template literal type, a symbolic operation or a literal the source wrote is
    folded and checked as the same type written anywhere else: `cast('a' + 'b', v)` is
    `cast(Literal['ab'], v)`
- a string literal is disjoint from a template literal type only when the template cannot
    produce it, so an overload taking `f"v{int}"` is chosen for `"v1"`, and
    `non-literal-typed-dict-key` takes a template key as a string of unknown value
- a fluid collection widens by the value a subscript store puts in it, and a use that is not
    valid even under the widened specialization is an error and widens nothing
- `__class__` resolves in a function nested in a method, and `nonlocal __class__` there is valid
- an import is attributed to the distribution of the module it runs, not of the stubs that type
    it, so `django` with `django-stubs` in a dependency group is no longer reported as undeclared
    by the [dependency lints](https://kotlinisland.github.io/basedpython/features/dependencies/)
- the methods of `typing.IO` answer with the class's own type: `BinaryIO.read()` is `bytes` and
    `TextIO.readline()` is `str`, where each method declared a type variable of its own that no
    call solved, and was `Never`

### transpiling

- a template literal type, or a folded type, inside an f-string replacement field is written as
    the [`str` or `Literal[...]`](https://kotlinisland.github.io/basedpython/features/template-literal-types/)
    it means below python 3.12 too, its strings taking the quote the field can hold, and
    `by check` reports a string no quote there can hold
- a line of a dedented string that starts inside a
    [replacement field](https://kotlinisland.github.io/basedpython/features/dedent-strings/#replacement-fields)
    is left as it is, a string written with `\r\n` line endings is dedented and holds `\n` as
    python reads it, and a triple-quoted python string reverses to a basedpython one holding the
    same text
- a construct written inside a property accessor body is lowered, where the transpile refused it
- below python 3.12 a type parameter is renamed by the binding a name reads rather than its text,
    and a polyfilled alias, a generic decorator `def` and a type written inside another lowering
    name the parameters the polyfill declares
- an operand a lowering copies keeps the parentheses it needs, so `(v := x) is not None` no
    longer runs as `(v := x is not None)`, and a cast of a parenthesized target is valid python
- an anonymous named tuple field of a type python refuses at runtime, `map[int]`, is written as a
    string, a template literal type with any type in its holes is written, and a `let` or `final`
    declaration whose value converts transpiles
- `by transpile` checks the output at the version it transpiles for, so `--min-version 3.12`
    accepts the syntax 3.12 reads

### other changes

- `by build`, `by run`, `by transpile`, `by compile` and the language server set the project up
    as `by check` does, with the user-level configuration and the uv workspace, and hide the
    diagnostics a baseline suppresses as `by check` does
- a project rooted at a uv workspace root that configures no `environment.root` searches each
    member's `src`, `<name>/<name>` and `python` directories after its own roots
- a PEP 723 script's `[tool.basedpython]` or `[tool.ty]` table replaces the project's
    [configuration](https://kotlinisland.github.io/basedpython/configuration/) for that script,
    rather than layering over it
- a lazily imported namespace package imports as python imports it
- the api lockfile describes an anonymous named tuple by its fields, names included
- the formatter no longer drops the `class` keyword and name of a `.by` class decorated by a
    function named `build_def`, and the linter no longer takes a class decorated by a function
    named `enum_class` for an enum
- includes upstream ruff and ty as of astral-sh/ruff c2a50c313ca6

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

- [`by run`](https://kotlinisland.github.io/basedpython/by-run/) takes the path of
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

- a [predicate](https://kotlinisland.github.io/basedpython/features/type-is/#inferred-predicates)
    or [assertion](https://kotlinisland.github.io/basedpython/features/type-is/#inferred-predicates)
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
    [checked casts](https://kotlinisland.github.io/basedpython/features/cast/#cast-raise-on-a-mismatch)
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

- **types that say more**: [intersections](https://kotlinisland.github.io/basedpython/features/type-operators/#intersections),
    [negations](https://kotlinisland.github.io/basedpython/features/type-operators/#negations), [tuple](https://kotlinisland.github.io/basedpython/features/tuple-types/)
    and [callable](https://kotlinisland.github.io/basedpython/features/callable/) type literals,
    [typed dict literals](https://kotlinisland.github.io/basedpython/features/typed-dict-literal/),
    [template literal types](https://kotlinisland.github.io/basedpython/features/template-literal-types/) and
    [inline protocols](https://kotlinisland.github.io/basedpython/features/inline-protocol/)
- **computation in types**: [match types](https://kotlinisland.github.io/basedpython/features/match-types/),
    [`type def` type functions](https://kotlinisland.github.io/basedpython/features/type-def/) and
    [symbolic arithmetic](https://kotlinisland.github.io/basedpython/features/symbolic-type-ops/) in type parameters
- **generics**: [bound ranges](https://kotlinisland.github.io/basedpython/features/bound-ranges/),
    [type mappings](https://kotlinisland.github.io/basedpython/features/type-constraints/),
    [safe variance](https://kotlinisland.github.io/basedpython/features/safe-variance/), and type parameters that survive
    to runtime through [reified generics](https://kotlinisland.github.io/basedpython/features/types-at-runtime/#reified-type-parameters-of-a-function)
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
    [`by run`](https://kotlinisland.github.io/basedpython/by-run/) transpiles and runs a module in one step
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
    an outline and [refactorings](https://kotlinisland.github.io/basedpython/features/refactorings/) such as moving a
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

- `raise` can be [written as an expression](https://kotlinisland.github.io/basedpython/features/statement-expressions/#raise-return-break-and-continue)
    anywhere a value can, as in `table.get(key) ?? raise KeyError(key)`
- a `match` over a sealed class's subclasses is exhaustive, closed over the
    [workspace](https://kotlinisland.github.io/basedpython/features/sealed-classes/#where-a-sealed-class-can-be-subclassed)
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
