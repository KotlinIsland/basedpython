<!-- WARNING: This file is auto-generated (cargo dev generate-all). Update the doc comments on the 'Options' struct in 'crates/ty_project/src/metadata/options.rs' if you want to change anything here. -->

# Configuration
## `baseline`

Path to the JSON file that records existing lint diagnostics for this project.
Relative paths are resolved against the project root. Use `ty check --update-baseline`
to create or update the file.

Diagnostic baselines are in preview. The file format may change between ty releases.

**Default value**: `null`

**Type**: `str`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty]
    baseline = "ty-baseline.json"
    ```

=== "ty.toml"

    ```toml
    baseline = "ty-baseline.json"
    ```

---

## `format`

Configures `by format`. These are the options of
[ruff's `format` table](https://docs.astral.sh/ruff/settings/#format).

Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
has no effect in a `ty.toml` or a `[tool.ty]`.

**Default value**: `{...}`

**Type**: `dict`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.format]
    quote-style = "single"
    ```

=== "ty.toml"

    ```toml
    [format]
    quote-style = "single"
    ```

---

## `indent-width`

How many spaces a level of indentation is, for `by format` and for the width of a tab.

Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
has no effect in a `ty.toml` or a `[tool.ty]`.

**Default value**: `4`

**Type**: `int`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty]
    indent-width = 2
    ```

=== "ty.toml"

    ```toml
    indent-width = 2
    ```

---

## `line-length`

How long a line may be: the width `by format` wraps lines to, and the length the lint rules
about long lines allow.

Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
has no effect in a `ty.toml` or a `[tool.ty]`.

**Default value**: `88`

**Type**: `int`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty]
    line-length = 120
    ```

=== "ty.toml"

    ```toml
    line-length = 120
    ```

---

## `lint`

Configures `by lint`. These are the options of
[ruff's `lint` table](https://docs.astral.sh/ruff/settings/#lint).

Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
has no effect in a `ty.toml` or a `[tool.ty]`.

**Default value**: `{...}`

**Type**: `dict`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.lint]
    select = ["E", "F", "I"]
    ```

=== "ty.toml"

    ```toml
    [lint]
    select = ["E", "F", "I"]
    ```

---

## `rules`

Configures the enabled rules and their severity.

The keys are either rule names or `all` to set a default severity for all rules.
See [the rules documentation](https://ty.dev/rules) for a list of all available rules.

Valid severities are:

* `ignore`: Disable the rule.
* `warn`: Enable the rule and create a warning diagnostic.
* `error`: Enable the rule and create an error diagnostic.

By default, ty exits with code 1 if it emits any warning or error diagnostics.
Set `terminal.error-on-warning` to `false` to exit with code 0 if all diagnostics have `warning` severity.

If the same table specifies both a rule's current name and an alias, the current name takes precedence.

**Default value**: `{...}`

**Type**: `dict[RuleName | "all", "ignore" | "warn" | "error"]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.rules]
    possibly-unresolved-reference = "warn"
    division-by-zero = "ignore"
    ```

=== "ty.toml"

    ```toml
    [rules]
    possibly-unresolved-reference = "warn"
    division-by-zero = "ignore"
    ```

---

## `type-checking-preset`

The defaults that `rules` and `analysis` start from.

A preset decides which diagnostics exist and which of them are enabled, and it supplies
the default for every `analysis` option. Both tables are still read, and both still win
over the preset, so a preset is a starting point rather than a straitjacket.

* `strict`: every diagnostic is enabled, and every analysis option that buys soundness
  is on. This is the default.
* `ty-compatible`: the defaults of [ty](https://github.com/astral-sh/ty), which
  basedpython is built on. basedpython's own diagnostics and analysis options are off,
  so that a project reports what ty itself would report. A diagnostic that doesn't exist
  in ty can't be enabled under this preset, not even with `rules = { all = "error" }`.

Defaults to `strict`.

**Default value**: `strict`

**Type**: `"strict" | "ty-compatible"`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty]
    type-checking-preset = "ty-compatible"
    ```

=== "ty.toml"

    ```toml
    type-checking-preset = "ty-compatible"
    ```

---

## `analysis`

### `allowed-unresolved-imports`

A list of module glob patterns for which `import-not-found` and
`missing-module-member` diagnostics should be suppressed.
For `from pkg import name`, ty matches against `pkg` if the module cannot be resolved,
and against `pkg.name` if the module resolves but the name cannot be imported.

Details on supported glob patterns:
- `*` matches zero or more characters except `.`. For example, `foo.*` matches `foo.bar` but
  not `foo.bar.baz`; `foo*` matches `foo` and `foobar` but not `foo.bar` or `barfoo`; and `*foo`
  matches `foo` and `barfoo` but not `foo.bar` or `foobar`.
- `**` matches any number of module components (e.g., `foo.**` matches `foo`, `foo.bar`, etc.)
- Prefix a pattern with `!` to exclude matching modules

When multiple patterns match, later entries take precedence.

Glob patterns can be used in combinations with each other. For example, to suppress errors for
any module where the first component contains the substring `test`, use `*test*.**`.

**Default value**: `[]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Suppress errors for all `test` modules except `test.foo`
    allowed-unresolved-imports = ["test.**", "!test.foo"]
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Suppress errors for all `test` modules except `test.foo`
    allowed-unresolved-imports = ["test.**", "!test.foo"]
    ```

---

### `bivariant-private-attributes`

Whether a private attribute leaves an inferred type parameter bivariant. This is a
basedpython feature.

A private (single-underscore or name-mangled) member is invisible to external observers, so
it cannot be used to distinguish two specializations of its class, and therefore cannot
constrain the class's variance:

```python
class A[T]:
    _t: T
```

With this option enabled, `T` is inferred bivariant: nothing on `A`'s public surface
mentions `T`, so `A[int]` and `A[object]` are mutually assignable. As soon as a public
member mentions `T`, that member drives the inference as usual.

When set to `false`, a private attribute is instead treated as immutable-but-readable,
which constrains the type parameter to covariance.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Let private attributes constrain inferred variance to covariance
    bivariant-private-attributes = false
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Let private attributes constrain inferred variance to covariance
    bivariant-private-attributes = false
    ```

---

### `bivariant-unused-type-parameters`

Whether a type parameter that nothing in its generic mentions is inferred bivariant. This
is a basedpython feature.

```python
class A[T]:
    x: int
```

No member of `A` mentions `T`, so nothing can tell `A[int]` and `A[str]` apart, and each is
assignable to the other.

When set to `false`, such a type parameter is inferred covariant, as the typing spec's
variance inference reports it.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Infer a type parameter nothing mentions as covariant
    bivariant-unused-type-parameters = false
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Infer a type parameter nothing mentions as covariant
    bivariant-unused-type-parameters = false
    ```

---

### `block-scoped-declarations`

Whether a `let` or `var` declaration written inside a block binds its name for
that block only. This is a basedpython feature.

Python has no block scopes: a name bound anywhere in a function is a local of
that whole function, and the python a `.by` file lowers to keeps it that way. So
this is a rule the checker enforces rather than something the emitted code does:

```by
if flag:
    let a = 1

print(a)  # error: `a` is not in scope here
```

Only the binding keyword scopes a name to its block. A plain `a = 1` binds for
the whole enclosing function or module, as it does in python.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Let a `let` or `var` in a block be visible for the rest of the scope
    block-scoped-declarations = false
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Let a `let` or `var` in a block be visible for the rest of the scope
    block-scoped-declarations = false
    ```

---

### `checked-operator-operands`

Whether an operator dunder of a `.py` class is checked against what python hands it. This
is a basedpython feature.

Python calls `__add__`, `__eq__` and the other operator dunders with whatever the other
operand is, and an operand outside the domain of the parameter's annotation is read as
handed back with `NotImplemented`, so that python moves on to the other operand:

```python
class Money:
    def __add__(self, other: "Money") -> "Money":
        if not isinstance(other, Money):
            return NotImplemented
        return Money()
```

With this enabled, `other` is also typed as whatever falls outside `Money` until the body
tests it, a body that returns a value or raises for an operand it never tested is
reported as [`unguarded-operand`](rules.md#unguarded-operand), and a `return
NotImplemented` reached with an operand inside the domain means the operation can move on
with that operand too. An operand of a class that may share a subclass with `Money` may be
inside the domain, so the operation may be this method's answer as well as the other
operand's.

When set to `false`, the body sees the annotation, as if python only ever passed it what
it says, and dispatch takes every `.py` dunder at its word that it hands back an operand
that isn't assignable to the domain. A `.by` dunder is lowered with the test, and is
unaffected.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Read a `.py` operator dunder's operand as its annotation
    checked-operator-operands = false
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Read a `.py` operator dunder's operand as its annotation
    checked-operator-operands = false
    ```

---

### `dependency-groups`

The requirement groups the matching files may import from.

`project` names `[project].dependencies`, an extra or a PEP 735 dependency group
is named by its own name, and `*` names every group.

When this is unset, a file may import from every group unless it is part of what
the project ships — the modules named by `shipped-modules` — in which case it may
import only `project` and the extras. Nothing the project ships can import a
dependency group, because nothing installs one alongside the project.

**Default value**: `null`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    [[tool.ty.overrides]]
    include = ["tests/**"]

    [tool.ty.overrides.analysis]
    dependency-groups = ["project", "dev", "test"]
    ```

=== "ty.toml"

    ```toml
    [analysis]
    [[overrides]]
    include = ["tests/**"]

    [overrides.analysis]
    dependency-groups = ["project", "dev", "test"]
    ```

---

### `disable-fluid-specializations`

Whether to disable "fluid specializations", a basedpython feature that widens the
inferred generic specialization of an unannotated binding flow-sensitively based on
its later uses in the same scope.

When set to `true`, each unannotated binding keeps the specialization it was inferred
with at its creation site; later uses no longer widen or lock it.

Defaults to `false`, and to `true` under the `ty-compatible` type checking preset.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Turn off fluid specializations
    disable-fluid-specializations = true
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Turn off fluid specializations
    disable-fluid-specializations = true
    ```

---

### `explicit-gradual`

Whether only a type written as `Any` is gradual in a python file. This is a basedpython
feature, and always on in a `.by` file.

The typing spec reads several other forms as gradual, so a checker accepts anything for
them. With this on, each says what it spells:

- **`Callable[..., R]`** is the type of every callable returning `R`. Nothing is known about
  its parameters, so it can't be called. `Callable[Any, R]` is the gradual form.
- **`*args: Any, **kwargs: Any`** takes any arguments, each unchecked, so a function that
  takes fewer can't stand in for it. `*args: *Any, **kwargs: Unpack[Any]` is the gradual
  form.
- **`basedpython_extensions.Repeating[T]`** is any number of `T`, as an element of a tuple type or
  a type argument. `*Any` is a run of unknown length, and `tuple[int, ...]` is an error.
- **A generic without its arguments**, as in `x: list`, is the type of every
  specialization of it. `list[Any]` is the gradual form.

The setting of the module that declares a type decides how the type is read, wherever it
is used.

Defaults to `false`.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Only `Any` is gradual
    explicit-gradual = true
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Only `Any` is gradual
    explicit-gradual = true
    ```

---

### `exported-dependencies`

The dependencies this project hands to its own users.

A library whose interface is partly made of another distribution's types — one that
returns numpy arrays, or takes a pydantic model — can say so, and then a project
that depends on this one may import those distributions without declaring them
itself.

Only what the project already depends on can be exported, and the claim only
travels one link: exporting a distribution does not export whatever *it* depends
on, unless that distribution exports it in turn.

This is written into the `by.typed` marker when the project is built, because that
is what its users have — a `pyproject.toml` is not installed with the package.

**Default value**: `null`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    exported-dependencies = ["numpy"]
    ```

=== "ty.toml"

    ```toml
    [analysis]
    exported-dependencies = ["numpy"]
    ```

---

### `float-literal-types`

Whether a float literal in a `.py` file is inferred as a literal type of its own. This is a
basedpython feature.

```python
reveal_type(1.5)  # 1.5
reveal_type(1 / 2)  # 0.5
reveal_type(-1.5)  # -1.5
reveal_type(float("inf"))  # inf
```

Arithmetic over literals folds to the float python computes, and an operation that raises
at runtime, such as `1.0 / 0` or `10.0 ** 400`, is not folded. Where an inferred type is
widened, as a class attribute or a list element is, a float literal widens as far as
`float` does in the module doing the widening, wherever the literal was written: to
`int | float` under the typing spec's numeric special case.
A float literal type still cannot be written in a `.py` annotation, since `Literal[1.5]`
is not a literal type python's typing accepts.

When set to `false`, a float literal in a `.py` file is inferred as `float`. A `.by` file
infers float literals either way.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Infer a `.py` float literal as `float`
    float-literal-types = false
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Infer a `.py` float literal as `float`
    float-literal-types = false
    ```

---

### `ignorable-return-value`

A list of declarations whose result may be thrown away without an
[`unused-return-value`](rules.md#unused-return-value) report, as if each were decorated
with `@ignorable_return_value`.

This is for declarations that can't be decorated, such as those of a third-party package.
An entry is a dotted name, written the way it is imported: a function or method
(`requests.post`, `requests.Session.get`), a class, standing for its constructor and the
methods its body defines, or a module or package, standing for everything declared in it.
A name a package re-exports is found where the package exports it, so `requests.post`
names the function `requests.api` defines. An entry that names nothing is reported as an
`unresolved-declaration-name` warning.

The most specific marking of a declaration decides: one of the function itself, then of
the class that defines it, then of its module, innermost package first. A decorator and an
entry naming the same declaration, or the same class or module, are read together, and
`must-use-return-value` wins over this list there, as `@must_use_return_value` does over
`@ignorable_return_value` on one declaration.

**Default value**: `[]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Calling `requests.post` for its side effect is expected
    ignorable-return-value = ["requests.post"]
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Calling `requests.post` for its side effect is expected
    ignorable-return-value = ["requests.post"]
    ```

---

### `implicit-object-repr-exempt-types`

A list of classes never reported as an
[`implicit-object-repr`](rules.md#implicit-object-repr).

A class deriving from one of these is exempt too, so listing a base opts out a whole
hierarchy.

Entries are qualified class names (`decimal.Decimal`). A class in `builtins` may also be
spelled bare (`int`).

**Default value**: `[]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Never report a bare `Thread` or `Lock`
    implicit-object-repr-exempt-types = ["threading.Thread", "threading.Lock"]
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Never report a bare `Thread` or `Lock`
    implicit-object-repr-exempt-types = ["threading.Thread", "threading.Lock"]
    ```

---

### `implicit-object-repr-report-types`

A list of classes whose stub is taken at its word when looking for an
[`implicit-object-repr`](rules.md#implicit-object-repr).

A stub normally settles nothing, because it omits `__str__` and `__repr__` whether or not
the runtime class has them — `int` declares neither and still prints as a number. For a
class listed here the omission counts as real, the same way it would for a class written
in source, so a value of that class is reported unless the stub does declare one.

Defaults to the two whose bare repr is seen most often: `types.FunctionType`, which prints
`<function f at 0x...>`, and `builtins.type`, which prints `<class 'C'>`.

Entries are qualified class names (`decimal.Decimal`). A class in `builtins` may also be
spelled bare (`int`).

**Default value**: `["types.FunctionType", "builtins.type"]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Also report a bare module object
    implicit-object-repr-report-types = ["types.FunctionType", "type", "types.ModuleType"]
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Also report a bare module object
    implicit-object-repr-report-types = ["types.FunctionType", "type", "types.ModuleType"]
    ```

---

### `infer-unannotated-signatures`

Whether a function's unannotated parameters are given the types its body determines. This is
a basedpython feature.

Python's gradual guarantee makes an unannotated parameter say nothing: it accepts anything.
That is the largest remaining source of `Unknown` in an otherwise typed project, and it
silently swallows real mistakes. With this enabled, each unannotated parameter opens an
anonymous type parameter named after it — the same hole `some` spells by hand — bounded by
everything the function requires of it: the promoted type of its default, the members its
body reads and calls, the parameters it is forwarded into, and any `assert` at the top of the
body. Naming the hole is what keeps what a call passes in connected to what it gets back, so
`def ident(x): return x` is inferred as the identity function.

A missing return type is recovered separately, by `return-type-inference`.
`sound-types = true` implies `true`, unless this option is set in the same table or in one
that takes precedence over it.

Nothing is invented from a use this analysis cannot read, so such a parameter stays gradual
and its body keeps type-checking exactly as it did. An explicit annotation always wins, and
so does anything an overload group or an overridden base method already supplies.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Leave an unannotated function gradual
    infer-unannotated-signatures = false
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Leave an unannotated function gradual
    infer-unannotated-signatures = false
    ```

---

### `lexical-return-callable-typevars`

Whether a type variable that only appears in a function's returned callable stays bound to
the function, as it is written.

```python
def counter[T]() -> Callable[[T], T]:
    state: list[T] = []

    def remember(t: T) -> T:
        if state:
            return state[0]
        state.append(t)
        return t

    return remember
```

`T` belongs to `counter`: one call of `counter` makes one `remember`, and every call of that
`remember` shares the one `state`. By default, `T` is instead moved onto the returned
callable, which then reads as the generic `[T](T) -> T` — mypy's reading. That is unsound
here: it accepts `remember(1)` followed by `remember("a") + "b"`, where the second call
returns the `int` the first one stored.

When set to `true`, `T` stays on `counter` as it is written. A call that solves `T`, such as
one assigned to a `Callable[[int], int]`, then reports the second call. A call that leaves
`T` unsolved returns the gradual `(Unknown) -> Unknown`, which reports nothing. This applies
to `.py` and `.by` files alike.

Third-party decorator factories are commonly written for mypy's reading:
`def route(rule: str) -> Callable[[F], F]` relies on `F` moving onto the returned callable.
With this enabled, a function decorated with such a factory declared in a module this
applies to has type `Unknown`.

Defaults to `false`.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Keep a type variable that only a returned callable mentions on the function
    lexical-return-callable-typevars = true
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Keep a type variable that only a returned callable mentions on the function
    lexical-return-callable-typevars = true
    ```

---

### `lexical-return-callable-typevars-in-typeshed`

Whether [`lexical-return-callable-typevars`](#lexical-return-callable-typevars) also applies
to the standard library's stubs.

typeshed is written for the reading that moves the type variable onto the returned
callable. `unittest.skip(reason)` is declared to return a `Callable[[F], F]` that relies on
it, so under the lexical reading a function decorated with `@unittest.skip("...")` would
lose its type. A stub resolved from the standard library search path — the bundled
typeshed or a custom one set with `environment.typeshed` — therefore keeps that reading
unless this is set to `true` as well as `lexical-return-callable-typevars`. On its own it
has no effect.

The bundled typeshed matches no `overrides` pattern, so for it this is read from the
project-wide `analysis` table.

Defaults to `false`.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Read typeshed's returned callables lexically too
    lexical-return-callable-typevars-in-typeshed = true
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Read typeshed's returned callables lexically too
    lexical-return-callable-typevars-in-typeshed = true
    ```

---

### `must-use-return-value`

A list of declarations whose result must be used, as if each were decorated with
`@must_use_return_value`: a call that throws it away is reported as an
[`unused-return-value`](rules.md#unused-return-value) even when the declaration's class
or module is marked ignorable, or when it hands back what it was given.

Entries are named as for [`ignorable-return-value`](#ignorable-return-value).

**Default value**: `[]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Everything `fluent` declares may be discarded, except what `build` returns
    ignorable-return-value = ["fluent"]
    must-use-return-value = ["fluent.Builder.build"]
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Everything `fluent` declares may be discarded, except what `build` returns
    ignorable-return-value = ["fluent"]
    must-use-return-value = ["fluent.Builder.build"]
    ```

---

### `narrow-unstable`

Which unstable places a test or an assignment narrows.

A test narrows the place it reads for the code it guards, and an assignment narrows the
place it binds for the code after it. Either is sound only while the place still holds the
value it was narrowed to. A local variable keeps it, and so does a name declared `Final` or
`let`. An attribute or a subscript may be changed by any call between the narrowing and the
read, as may a local that a nested function rebinds through `nonlocal`, and a module-level
name may be rebound by any function through `global`. A nested function's free variable
keeps its value when the enclosing function doesn't bind it again after defining the nested
function, nor in a loop; otherwise the enclosing function may rebind it while the nested one
runs, as a generator or a coroutine that resumes, or on another thread. A list, set or dict
comprehension and a class body run where they are written, so they read the enclosing
function's locals as the function does.

An attribute may change between a test and the read, and between an assignment and the
read:

```python
def f(a: A) -> int:
    if a.x is not None:
        reset(a)  # may set `a.x` back to `None`
        return a.x
    return 0

def g(a: A) -> int | None:
    a.x = 1
    reset(a)
    return a.x  # not `1`: `reset` may have set it back to `None`
```

- `"all"`: every place narrows, stable or not.
- `"module-names"`: of the unstable places, only module-level names narrow.
- `"none"`: only stable places narrow. Copy an attribute into a local to narrow it:
  `x = a.x`, or `let x = a.x` in a `.by` file.

An attribute that doesn't narrow reads the type its class declares, or, where the class
declares none, the type inferred from every assignment to it. A subscript that doesn't
narrow reads what `__getitem__` returns. A name that doesn't narrow reads the type it has
across all of its bindings, as another module sees it: the type it is declared with, or
else every binding of it combined. Under `"none"`, that holds for a module-level name read
at module level too:

```python
x = None
x = f()
x.attr  # `x` is `None` or what `f` returns, here as in any function that reads it
```

Defaults to `"all"`.

**Default value**: `"all"`

**Type**: `"all" | "module-names" | "none"`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Narrow locals, `let` names and module-level names, but not attributes,
    # subscripts or locals a nested function rebinds through `nonlocal`
    narrow-unstable = "module-names"
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Narrow locals, `let` names and module-level names, but not attributes,
    # subscripts or locals a nested function rebinds through `nonlocal`
    narrow-unstable = "module-names"
    ```

---

### `overlapping-condition-assume-truthy-instances`

Whether an instance with no `__bool__` and no `__len__` counts as always truthy when
looking for an [`overlapping-condition`](rules.md#overlapping-condition).

Such an instance is only *ambiguously* truthy — a subclass may define `__bool__` — so by
default it is a falsy member of `if not x` just as `False` is. Enabling this assumes the
class means what it looks like it means, which drops the reports for `if not x` over an
instance or a `False` sentinel. (`truthiness-test-of-none-union`, which reports a `None`
sentinel, always makes this assumption.)

Defaults to `false`.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # `if not x` over a `Foo | None` only selects `None`
    overlapping-condition-assume-truthy-instances = true
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # `if not x` over a `Foo | None` only selects `None`
    overlapping-condition-assume-truthy-instances = true
    ```

---

### `overlapping-condition-exempt-types`

A list of classes whose values do not count as a distinct member of an
[`overlapping-condition`](rules.md#overlapping-condition).

`if not x` over a `str | Literal[False]` selects both an empty `str` and `False`, and is
reported because the branch cannot tell them apart. Listing `str` here says that conflating
an empty `str` with anything else is fine, so only `False` is left and the condition is
accepted.

Entries are qualified class names (`decimal.Decimal`). A class in `builtins` may also be
spelled bare (`int`).

**Default value**: `[]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Accept a falsy `int` or `str` sharing a branch with another member
    overlapping-condition-exempt-types = ["int", "str"]
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Accept a falsy `int` or `str` sharing a branch with another member
    overlapping-condition-exempt-types = ["int", "str"]
    ```

---

### `precise-raising-literal-operations`

Whether an operation on literal operands that raises at runtime is inferred as `Never`.
This is a basedpython feature.

```python
reveal_type(1 / 0)  # Never
reveal_type(1 << -1)  # Never
reveal_type(10.0 ** 400)  # Never
```

Only operands with literal types count: `x / 0` with `x: int` may reach a subclass's
`__truediv__`, so it keeps its ordinary type. A float operation needs float literal types,
which a `.py` file has under `float-literal-types`. An operation that returns a value with
no literal type, such as a nan, still widens.

When set to `false`, an operation that raises falls back to the type it would produce were
it to return, such as `float` for `1 / 0`. A `.by` file infers `Never` either way.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Infer `1 / 0` as `float`
    precise-raising-literal-operations = false
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Infer `1 / 0` as `float`
    precise-raising-literal-operations = false
    ```

---

### `precise-unsolved-typevars`

Whether a type variable that a call leaves unsolved is solved to `Never`. This is a
basedpython feature.

A call can leave a type variable entirely unsolved, because no argument mentions it:

```python
def f[T]() -> T: ...

a = f()
```

`Never` is the precise answer here: no value ever reaches that position, so nothing the
call returns can be observed at type `T`. When set to `false`, the type variable falls back
to the gradual `Unknown` instead, which silences any error that would follow from the call
site.

This applies where the type variable is an output. Where it is instead written through or
passed back in — the element of an invariant `list[T]`, the parameter of a returned
`Callable[[T], R]` — `Never` would say that nothing can ever be put there, so an invariant
or contravariant occurrence keeps the gradual `Unknown`.

A PEP 696 default (`def f[T = str]()`) always takes priority, and a `ParamSpec`,
`TypeVarTuple` or keyword-variadic pack is unaffected because `Never` is not a valid
solution for one.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Solve an unsolved type variable to `Unknown` rather than `Never`
    precise-unsolved-typevars = false
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Solve an unsolved type variable to `Unknown` rather than `Never`
    precise-unsolved-typevars = false
    ```

---

### `python-exception-tracking`

Whether the exceptions raised in the project's python files are tracked, as they are in
basedpython files. This is a basedpython feature. A dependency's python is not tracked:
a call into it raises nothing, as a call into a stub does.

Python has no `raises` clause, so a python function's exception set is what its body
raises. Tracking it means a basedpython caller sees what a call into python code can raise,
and a `with` statement in a python file knows which exceptions its context manager can
swallow — so the code after it is reachable only when the manager may swallow what its
body raised:

```python
from contextlib import contextmanager

@contextmanager
def ignore_type_errors():
    try:
        yield
    except TypeError:
        pass

def f():
    with ignore_type_errors():
        raise TypeError
    print("reached")  # reachable, since the manager swallows the `TypeError`
```

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset, where a
context manager suppresses exceptions only when its exit method returns `bool`.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Track exceptions in basedpython files only
    python-exception-tracking = false
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Track exceptions in basedpython files only
    python-exception-tracking = false
    ```

---

### `qualified-class-attribute-names`

Whether a functional typing definition in a class body is expected to be named by the
classes it stands in. This is a basedpython feature.

pickle finds a class attribute by its path from the module, so that is the name the
factory is expected to be passed:

```python
class Config:
    UserId = NewType("Config.UserId", int)
    T = TypeVar("Config.T")

    class Inner:
        MISSING = sentinel("Config.Inner.MISSING")
```

The path runs back to the nearest function or the module: pickle finds nothing among a
function's locals, so a definition in a function is expected to be named by its own name,
and one in a class the function defines by that class's path. A name the class body
declares `global` or `nonlocal` binds elsewhere and is expected unqualified, and so is an
enum given a `qualname`. It applies to
[`mismatched-newtype-name`](rules.md#mismatched-newtype-name),
[`mismatched-typevar-name`](rules.md#mismatched-typevar-name),
[`mismatched-paramspec-name`](rules.md#mismatched-paramspec-name),
[`mismatched-typevartuple-name`](rules.md#mismatched-typevartuple-name),
[`mismatched-type-alias-name`](rules.md#mismatched-type-alias-name),
[`mismatched-typeddict-name`](rules.md#mismatched-typeddict-name),
[`mismatched-enum-name`](rules.md#mismatched-enum-name) and
[`mismatched-sentinel-name`](rules.md#mismatched-sentinel-name).

When set to `false`, the definition is expected to be named by the variable alone, and a
sentinel by the variable alone or qualified by its classes. A `.by` file expects the
qualified name either way, as that is the name its lowering writes.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Expect `N = NewType("N", int)` in a class body
    qualified-class-attribute-names = false
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Expect `N = NewType("N", int)` in a class body
    qualified-class-attribute-names = false
    ```

---

### `replace-imports-with-any`

A list of module glob patterns whose imports should be replaced with `typing.Any`.

Unlike `allowed-unresolved-imports`, this setting replaces the module's type information
with `typing.Any` even if the module can be resolved. Import diagnostics are
unconditionally suppressed for matching modules.

- Prefix a pattern with `!` to exclude matching modules

When multiple patterns match, later entries take precedence.

Glob patterns can be used in combinations with each other. For example, to suppress errors for
any module where the first component contains the substring `test`, use `*test*.**`.

When multiple patterns match, later entries take precedence.

**Default value**: `[]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Replace all pandas and numpy imports with Any
    replace-imports-with-any = ["pandas.**", "numpy.**"]
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Replace all pandas and numpy imports with Any
    replace-imports-with-any = ["pandas.**", "numpy.**"]
    ```

---

### `respect-type-ignore-comments`

Whether ty should respect `type: ignore` comments.

When set to `false`, `type: ignore` comments are treated like any other normal
comment and can't be used to suppress ty errors (you have to use `ty: ignore` instead).

Setting this option can be useful when using ty alongside other type checkers or when
you prefer using `ty: ignore` over `type: ignore`.

Defaults to `true`.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Disable support for `type: ignore` comments
    respect-type-ignore-comments = false
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Disable support for `type: ignore` comments
    respect-type-ignore-comments = false
    ```

---

### `return-type-inference`

This setting controls when ty infers return types for functions without an explicit
return type annotation.

- `"never"`: Do not infer return types. Unannotated functions will have a return type of
  `Unknown`, apart from what an overload group supplies.
- `"always"`: A missing return type is taken from the method the function overrides, when
  that method has one, declared or inferred, and otherwise from the body: the union of what
  it returns, plus `None` when control can also fall off the end. An empty body returns
  `None`, a body that always raises returns `Never`, and a generator returns a generator.

An explicit annotation always wins, and so does anything an overload group supplies. Lambda
functions are not affected by this setting and their return type will always be inferred.
`sound-types = true` implies `"always"`, unless this option is set in the same table or in
one that takes precedence over it.

Defaults to `"always"`, and to `"never"` under the `ty-compatible` type checking preset.

Functions in stubs and `if TYPE_CHECKING` blocks are never considered for return type
inference.

**Default value**: `"always"`

**Type**: `"never" | "always"`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    return-type-inference = "always"
    ```

=== "ty.toml"

    ```toml
    [analysis]
    return-type-inference = "always"
    ```

---

### `shipped-modules`

The top-level modules the project ships.

Defaults to the module named after `[project].name`: a project named `my-lib`
ships `my_lib`. Only a project that ships several unrelated modules, or one whose
module is not named after it, needs to say.

**Default value**: `null`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    shipped-modules = ["foo", "foo_plugins"]
    ```

=== "ty.toml"

    ```toml
    [analysis]
    shipped-modules = ["foo", "foo_plugins"]
    ```

---

### `sound-types`

Whether to infer sound (non-gradual) types wherever a precise type is available. This is a
basedpython feature.

Python's gradual guarantee requires a type checker to fall back to a gradual type whenever
an annotation is missing, even when a precise type could be inferred. In a fully typed
project that is pure boilerplate: it forces an annotation to be written for something the
checker already knows. When set to `true`, this option deliberately breaks the gradual
guarantee and uses the precise type instead. It affects:

- **Unannotated parameters**: each one opens an anonymous type parameter named after it,
  bounded by everything the function requires of it — the promoted type of its default, the
  members its body reads and calls, the parameters it is forwarded into, and any `assert` at
  the top of the body. So `def f(a=1)` rejects a `str` at a call site, and
  `def ident(x): return x` is inferred as the identity function. A lambda parameter with a
  default takes that default's promoted type directly.
- **Unannotated return types**: the union of what the body returns, plus `None` when control
  can fall off the end. An empty body returns `None` and a body that always raises returns
  `Never`; a generator returns a generator.
- **Unannotated methods that override a base method**: the parameter and return types are
  inherited from the overridden method, including from `Protocol` members and
  `abstractmethod` declarations.
- **Bare `ClassVar` annotations**: `x: ClassVar = 1` declares `int` rather than the union of
  `Unknown` and the inferred type.
- **Empty collection literals**: `[]` has element type `Never`, so passing one to a generic
  call solves from it precisely instead of leaking `Unknown`.

An explicit annotation always takes priority over any of the above.

The first three are the options `infer-unannotated-signatures` and `return-type-inference`. A
table that turns this on turns them on too, unless it sets them itself or a table that takes
precedence over it does. `sound-types = false` does not turn them off.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Fall back to a gradual type wherever an annotation is missing
    sound-types = false
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Fall back to a gradual type wherever an annotation is missing
    sound-types = false
    ```

---

### `strict-equality-semantics`

Configure ty's behavior regarding type inference and narrowing of equality
checks.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

With this option disabled, ty makes various assumptions about equality checks that
match the intuitions of most Python programmers, but may not be fully sound in all
situations. Leaving it enabled makes ty conservative about those assumptions, making it
less likely to infer `Literal[True]` or `Literal[False]` as the result of an
equality check. This has various effects on type checking, including fewer type
narrowing opportunities and more conservative assumptions regarding control flow.

One such unsound assumption is narrowing an object `x` of type `str` to `Literal["a"]`
after an `if x == "a"` check. This is unsound because a subclass of `str` with value
`"a"` will (by default) compare equal to `"a"`, but will not be of type `Literal["a"]`:

```pycon
>>> # `Literal["a"]` can only be inhabited by instances of exactly `str`, not
>>> # subclasses, but str subclasses compare equal by default:
>>> class StringSubclass(str): ...
...
>>> StringSubclass("a") == "a"
True
>>>
>>> # This also applies to `StrEnum`s:
>>> from enum import StrEnum
>>> class MyEnum(StrEnum):
...     A = "a"
...
>>> MyEnum.A == "a"
True
```

This option prevents the unsound narrowing of `x` to `Literal["a"]`, and instead keeps
it as `str`:

```python
from typing import Literal

def parse(value: str) -> Literal["a"] | None:
    # with `strict-equality-semantics` enabled, no narrowing will occur here,
    # and an error will be emitted on the `return` statement.
    if value == "a":
        return value
    return None
```

Another assumption ty makes by default is that subclasses will never override `__eq__` or
`__ne__`. This allows ty to narrow the following union based on an equality check, despite
the fact that an instance of a subclass of `Foo` could compare equal to `None`, and it's
perfectly valid to pass an instance of a subclass into the `x` parameter of this function:

```python
def narrow(x: Foo | None, other: Foo) -> None:
    if x == other:
        # with this option enabled, `x` still has type `Foo | None` here,
        # since it is legal to subclass `Foo` and override its `__eq__` method.
        reveal_type(x)
```

Many operations in Python implicitly call `__eq__` under the hood, and this option
impacts those too. For example, it also impacts narrowing from `in` checks, and narrowing
in `match` statements that use value patterns:

```python
def narrow_in(x: Foo | None, other: list[Foo]) -> None:
    if x in other:
        # with this option enabled, `x` still has type `Foo | None` here,
        # since the `in` operator implicitly calls `__eq__` on each element of `other`.
        reveal_type(x)


def narrow_match(x: str) -> None:
    match x:
        case "a":
            # with this option enabled, `x` still has type `str` here,
            # since this `case` branch will be taken by any object that compares
            # equal to `"a"`, including subclasses of `str`.
            reveal_type(x)
```

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Preserve broad builtin types instead of narrowing them to literals
    strict-equality-semantics = true
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Preserve broad builtin types instead of narrowing them to literals
    strict-equality-semantics = true
    ```

---

### `strict-float`

Whether `float` and `complex` annotations mean *only* themselves. This is a
basedpython feature.

The typing spec's special case says an `int` is acceptable wherever a `float` is
asked for, so `x: float` really declares `int | float`. A `.by` file opts out of
that already; this makes the same model available to a `.py` one, per module.

It is not only a checking question. The wider annotation is why a `.py`
`list[float]` cannot be laid out as an unboxed buffer and a `.py` class cannot
have `double` fields, so `by compile` reads this to choose a representation.

Defaults to `false`.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # `float` means float, so a numeric module compiles to unboxed doubles
    strict-float = true
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # `float` means float, so a numeric module compiles to unboxed doubles
    strict-float = true
    ```

---

### `strict-generic-narrowing`

Whether ty should use strict narrowing for unspecialized generic classes in
`isinstance()` and `issubclass()` checks, `match` class patterns, and `TypeIs` checks.

When enabled, ty narrows to the top materialization of the class. For example,
`isinstance(value, list)` narrows a value of type `object` to `list[*]` (the top
materialization `Top[list[Unknown]]`), representing the (infinite) union of all possible
`list` specializations. Iterating
over the list would yield values of type `object`.

When disabled, ty uses gradual generic narrowing, preserving compatible type
arguments from the original type where possible. For example,
`isinstance(value, list)` narrows a value of type `Sequence[int]` to `list[int]`.
If no specialization is available, the same check narrows a value of type `object`
to `list[Unknown]`; items of any type can then be appended to the list. Class
patterns such as `case list():` follow the same behavior.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Narrow an unspecialized generic class to its `Unknown` specialization
    strict-generic-narrowing = false
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Narrow an unspecialized generic class to its `Unknown` specialization
    strict-generic-narrowing = false
    ```

---

### `truthy-exit-suppression`

Whether a context manager swallows an exception wherever its exit method's return type may
be truthy. This is a basedpython feature.

Python swallows the exception in flight when `__exit__` returns something truthy, so a
return type that is always truthy always swallows, one that is always falsy never does, and
any other may. `Any` is taken to swallow nothing:

```python
class Ignore:
    def __enter__(self) -> None: ...
    def __exit__(self, *args: object) -> bool | None:
        return True

def f():
    with Ignore():
        raise ValueError
    return 1  # reachable, since the manager may swallow the `ValueError`
```

When set to `false`, the typing specification's rule applies: only an exit method returning
exactly `bool` or `Literal[True]` can swallow, and `bool | None` is taken to swallow nothing.

The setting covers the exit methods declared in the project's own files. One declared in a
dependency follows what the dependency was built with, which its `by.typed` records, and the
typing specification's rule when it has no such record. The standard library follows the
typing specification's rule.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.analysis]
    # Take `-> bool | None` to swallow nothing
    truthy-exit-suppression = false
    ```

=== "ty.toml"

    ```toml
    [analysis]
    # Take `-> bool | None` to swallow nothing
    truthy-exit-suppression = false
    ```

---

## `build`

### `exclude`

Files to keep out of the build output.

The syntax is the same as `src.exclude`, and paths are anchored to the
project root. Excluding a `.by` file keeps its transpiled output out of
the build as well.

**Default value**: `null`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.build]
    exclude = [
        "tests",
        "**/*.snapshot",
    ]
    ```

=== "ty.toml"

    ```toml
    [build]
    exclude = [
        "tests",
        "**/*.snapshot",
    ]
    ```

---

### `include`

Files to carry into the build output verbatim, in addition to the ones
that are there by default.

`by build` mirrors the whole module tree: a `.by` file is transpiled, and
every other file — a hand-written `.py`, a `py.typed` marker, a template,
a data file — is copied to the same place in the output. `include` is for
the files that sit *outside* a module root and still belong in the build,
such as a data directory next to `src`.

The syntax is the same as `src.include`, and paths are anchored to the
project root. `exclude` takes precedence over `include`.

**Default value**: `null`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.build]
    include = [
        "assets",
    ]
    ```

=== "ty.toml"

    ```toml
    [build]
    include = [
        "assets",
    ]
    ```

---

### `soundness`

The runtime soundness checks the built python holds.

The value is `"default"`, `"all"`, which adds the `parameters` checks, `"none"`, or a
list of the positions to check: `"generic-calls"`, `"projections"`, `"iterations"`,
`"assignments"`, `"returns"`, `"arguments"` and `"parameters"`.

This applies to wheels, editable installs, `by build` and `by compile`. `--soundness` on
the command line takes precedence. `by run` doesn't read it, so a project that ships
without the checks still runs with them there.

**Default value**: `"default"`

**Type**: `"default" | "all" | "none" | list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.build]
    soundness = "none"
    ```

=== "ty.toml"

    ```toml
    [build]
    soundness = "none"
    ```

---

### `sources`

Whether the build output carries the `.by` sources alongside the python
they were transpiled into, with a `by.typed` marker naming them as the
authoritative surface.

This is what lets one basedpython project depend on another: a downstream
python project reads the transpiled `.py` and is served perfectly, while a
downstream basedpython project reads the `.by` and keeps the declarations
that have no python spelling — `extension` blocks, `raises` clauses,
read-only `let`, sum types.

Enabled by default. Turn it off to ship python only.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.build]
    sources = false
    ```

=== "ty.toml"

    ```toml
    [build]
    sources = false
    ```

---

### `version-from`

The module to read `__version__` from, when `[project]` declares
`dynamic = ["version"]`.

This is read when a wheel or a source distribution is built, not by the
checker: a version has to be settled before the packaging backend sees the
project, and the place it lives is a `.by` module that backend cannot
read.

The value is a path relative to the project root.

**Default value**: `null`

**Type**: `str`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.build]
    version-from = "src/app/__init__.by"
    ```

=== "ty.toml"

    ```toml
    [build]
    version-from = "src/app/__init__.by"
    ```

---

### `wheel-versions`

The python versions to build a wheel for, one wheel each.

`by build --wheels` builds one wheel per version listed and tags each for
the python it was lowered to, so an installer hands every interpreter the
best wheel it can use. A python with no wheel of its own takes the newest
one below it.

Defaults to every version from the one the project targets up to the
newest this release knows about — which is what `requires-python` already
says the project supports, so most projects need not set this. List them
explicitly to ship fewer.

**Default value**: `null`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.build]
    wheel-versions = ["3.9", "3.13"]
    ```

=== "ty.toml"

    ```toml
    [build]
    wheel-versions = ["3.9", "3.13"]
    ```

---

## `compile`

### `bind-functions-early`

Whether a compiled call to a function defined in the same module goes straight to
the function the module was compiled with.

Python calls whatever the name holds when the call is made, so by default a compiled
module asks, on each such call, whether the name still holds the function it
published and whether that function's `__code__`, `__defaults__` and
`__kwdefaults__` are still the ones it was published with. A function rebound,
deleted or patched from outside the module — `mock.patch("app.helper")` included —
then reaches the module's own compiled code, as it reaches python's.

Turning this on skips the question, which is worth the most on code that makes many
small calls. A compiled caller then goes on calling the function the module was
compiled with whatever the name holds, so a program that rebinds, deletes or patches
one of the module's functions, or reassigns its `__code__` or defaults, can tell the
difference. Calls made from python still reach whatever the name holds.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.compile]
    bind-functions-early = true
    ```

=== "ty.toml"

    ```toml
    [compile]
    bind-functions-early = true
    ```

---

### `follow-recursion-limit`

Whether a compiled recursion counts its calls against python's recursion limit.

A compiled call pushes no python frame, so the build counts one wherever the
interpreter would have: on a call that goes round a cycle of compiled calls, on a
compiled method or dunder the interpreter calls, and on each step of a compiled
generator. With the count on, `sys.setrecursionlimit` reaches compiled code and a
recursion raises `RecursionError` at the depth python raises it.

Turning it off saves the count on each of those calls, which is most of what a
deep recursion costs, and a compiled recursion then runs until the stack is close
to running out instead. A program that lowers the recursion limit, or catches
`RecursionError` at a particular depth, can tell the difference.

Either way the stack itself is watched, and a recursion too deep for it raises
`RecursionError` rather than crashing.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.compile]
    follow-recursion-limit = false
    ```

=== "ty.toml"

    ```toml
    [compile]
    follow-recursion-limit = false
    ```

---

## `editor`

### `common-aliases`

The modules a name is a common alias of, keyed by the alias.

A file that writes `np.` before importing anything almost always means numpy, because `np`
is what numpy is conventionally imported as. The editor completes such a name as the module
it names, and accepting one of those completions writes the `import numpy as np` that makes
the name real.

This adds aliases of your own to the ones ty already knows; an entry whose alias ty knows
replaces it. An alias for a module the project does not have is never offered, so an entry
for a module nobody installed costs nothing.

Defaults to `{}`, which leaves ty's own aliases as they are.

**Default value**: `{}`

**Type**: `dict[str, str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.editor.common-aliases]
    npt = "numpy.typing"
    ```

=== "ty.toml"

    ```toml
    [editor.common-aliases]
    npt = "numpy.typing"
    ```

---

## `environment`

### `extra-paths`

User-provided paths that should take first priority in module resolution.

This is an advanced option that should usually only be used for first-party or third-party
modules that are not installed into your Python environment in a conventional way.
Use the `python` option to specify the location of your Python environment.

This option is similar to mypy's `MYPYPATH` environment variable and pyright's `stubPath`
configuration setting.

**Default value**: `[]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.environment]
    extra-paths = ["./shared/my-search-path"]
    ```

=== "ty.toml"

    ```toml
    [environment]
    extra-paths = ["./shared/my-search-path"]
    ```

---

### `namespace-packages`

Directories below a package root that stay namespace packages.

A directory named here keeps python's meaning whatever it holds: it is a namespace
package, which python assembles from every directory of that name on the search path, as
it does a plugin directory several distributions add to. `by build` writes it no
`__init__.py`. A directory below it holding a module is still a package of its own.

A directory with an initializer of its own is a regular package either way.

**Default value**: `[]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.environment]
    namespace-packages = ["src/acme/plugins"]
    ```

=== "ty.toml"

    ```toml
    [environment]
    namespace-packages = ["src/acme/plugins"]
    ```

---

### `package-roots`

The module roots below which a directory holding a basedpython module is a package
without an `__init__.by`.

Below a package root, a directory holding a basedpython module, at any depth, is a
regular package, and `by build` writes it the empty `__init__.py` python needs. Anywhere
else, a directory needs an initializer of its own to be a regular package, as in python,
so `tests/` and `scripts/` beside `src/` stay folders of modules.

Each entry has to be a module root (see `root`). For a project without a `src/` layout,
name the project root, `"."`. The linter reads this setting too, so the two agree on
which directories are packages. Scripts with inline metadata have no package roots by
default, as they have no module roots. Where neither this setting nor `root` is set, the
`src` directory of each uv workspace member (see `root`) that has one is a package root
too.

**Default value**: `["src"]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.environment]
    package-roots = ["."]
    ```

=== "ty.toml"

    ```toml
    [environment]
    package-roots = ["."]
    ```

---

### `python`

Path to your project's Python environment or interpreter.

ty uses the `site-packages` directory of your project's Python environment
to resolve third-party (and, in some cases, first-party) imports in your code.

This can be a path to:

- A Python interpreter, e.g. `.venv/bin/python3`
- A virtual environment directory, e.g. `.venv`
- A system Python [`sys.prefix`] directory, e.g. `/usr`

If you're using a project management tool such as uv, you should not generally need to
specify this option, as commands such as `uv run` will set the `VIRTUAL_ENV` environment
variable to point to your project's virtual environment. Otherwise, ty looks for an
activated child Conda or Pixi environment, a `.venv` directory in the project root, then
an activated base Conda environment, in that order. ty skips Conda and Pixi environments
that contain no Python interpreter. If none of these environments are found, ty looks for
a `python3` or `python` binary in `PATH`.

Scripts with inline metadata use their own Python environment. They can use an explicitly
configured environment, an activated environment, or an environment selected by the editor.
Unlike projects, they do not automatically use a `.venv` directory.

[`sys.prefix`]: https://docs.python.org/3/library/sys.html#sys.prefix

**Default value**: `null`

**Type**: `str`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.environment]
    python = "./custom-venv-location/.venv"
    ```

=== "ty.toml"

    ```toml
    [environment]
    python = "./custom-venv-location/.venv"
    ```

---

### `python-platform`

Specifies the target platform that will be used to analyze the source code.
If specified, ty will understand conditions based on comparisons with `sys.platform`, such
as are commonly found in typeshed to reflect the differing contents of the standard library across platforms.
If `all` is specified, ty will assume that the source code can run on any platform.

If no platform is specified, ty will use the current platform:
- `win32` for Windows
- `darwin` for macOS
- `android` for Android
- `ios` for iOS
- `linux` for everything else

**Default value**: `<current-platform>`

**Type**: `"win32" | "darwin" | "android" | "ios" | "linux" | "all" | str`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.environment]
    # Tailor type stubs and conditionalized type definitions to windows.
    python-platform = "win32"
    ```

=== "ty.toml"

    ```toml
    [environment]
    # Tailor type stubs and conditionalized type definitions to windows.
    python-platform = "win32"
    ```

---

### `python-version`

Specifies the version of Python that will be used to analyze the source code.
The version should be specified as a string in the format `M.m` where `M` is the major version
and `m` is the minor (e.g. `"3.7"` or `"3.12"`).
If a version is provided, ty will generate errors if the source code makes use of language features
that are not supported in that version.

ty officially supports type checking code that targets Python 3.10 and later. Python 3.7
through 3.9 can still be selected, but ty may produce false positives or false negatives for
standard-library APIs because its bundled stubs do not fully describe those versions.

If a version is not specified, ty will try the following techniques in order of preference
to determine a value:
1. Check for the `project.requires-python` setting in a `pyproject.toml` file
   and use the minimum version from the specified range
2. Try to infer the version from the configured or automatically discovered Python environment.
   This will often be either a project-local `.venv` or a system interpreter on `PATH`.
3. Fall back to the default value (see below)

A script uses its inline `environment.python-version` first, then `requires-python`.
It falls back to the project's version if it has no inline `[tool.ty]` table.

For some language features, ty can also understand conditionals based on comparisons
with `sys.version_info`. These are commonly found in typeshed, for example,
to reflect the differing contents of the standard library across Python versions.

**Default value**: `"3.15"`

**Type**: `"3.7" | "3.8" | "3.9" | "3.10" | "3.11" | "3.12" | "3.13" | "3.14" | "3.15"`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.environment]
    python-version = "3.12"
    ```

=== "ty.toml"

    ```toml
    [environment]
    python-version = "3.12"
    ```

---

### `root`

The root paths of the project, used for finding first-party modules.

Accepts a list of directory paths searched in priority order (first has highest priority).

If left unspecified, ty will try to detect common project layouts and initialize `root` accordingly.
The project root (`.`) is always included. Additionally, the following directories are included
if they exist and are not packages (i.e. they do not contain `__init__.py` or `__init__.pyi` files):

* `./src`
* `./<project-name>` (if a `./<project-name>/<project-name>` directory exists)
* `./python`

With uv workspace discovery enabled (`TY_UV`), a project rooted at a uv workspace's root
also includes each workspace member's layout directories, by the same rules, after its
own roots and in the order uv lists the members: the member's `src`, `<member-name>`
and `python` directories. A member's own directory is not included.

Scripts with inline metadata have no first-party roots by default because they are
single-file programs. Set `root = ["."]` in the script's `[tool.ty.environment]` table
to import sibling modules.

**Default value**: `null`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.environment]
    # Multiple directories (priority order)
    root = ["./src", "./lib", "./vendor"]
    ```

=== "ty.toml"

    ```toml
    [environment]
    # Multiple directories (priority order)
    root = ["./src", "./lib", "./vendor"]
    ```

---

### `typeshed`

Optional path to a "typeshed" directory on disk for us to use for standard-library types.
If this is not provided, we will fallback to our vendored typeshed stubs for the stdlib,
bundled as a zip file in the binary

**Default value**: `null`

**Type**: `str`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.environment]
    typeshed = "/path/to/custom/typeshed"
    ```

=== "ty.toml"

    ```toml
    [environment]
    typeshed = "/path/to/custom/typeshed"
    ```

---

## `experimental`

Features that are still being designed, and are off unless the project asks
for them by name.

An experimental feature may change or be withdrawn without the deprecation
period a stable one gets. Opting in says you would rather have it than that
guarantee.

### `build-stamps`

Whether a `build:` block declares build stamps.

`build:` declares the values a build settles when it produces the artifact
— the commit it was built from, the time it was built at — and each is read
as `build.NAME` at the type it declares. With this off the block still
parses and still lowers, so a program that reads a stamp keeps working, but
writing one is reported: nothing settles a stamp the project has not asked
for, so it would silently stand for its default, or for nothing.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.experimental]
    # let the program read the commit it was built from
    build-stamps = true
    ```

=== "ty.toml"

    ```toml
    [experimental]
    # let the program read the commit it was built from
    build-stamps = true
    ```

---

### `module-api`

Whether an `implements` declaration is enforced.

`implements Backend` obliges the module that writes it to answer the
protocol, and a `for` clause in a package's `__init__` imposes the same
obligation on the modules its patterns name. With this off the declaration
still parses and still lowers, but nothing is checked against it — and a
declaration written anyway is reported, rather than quietly doing nothing.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.experimental]
    # hold every module in `backends` to the `Backend` protocol
    module-api = true
    ```

=== "ty.toml"

    ```toml
    [experimental]
    # hold every module in `backends` to the `Backend` protocol
    module-api = true
    ```

---

## `lowering`

### `compatibility`

Whether the transpiled python is written for other python tools to read.

A `protocol` is a base made for the type checker, and by default it lowers onto
basedpython's own runtime base: one that marks the class a protocol and records its
members, has no metaclass, and does nothing else. It is not `typing.Protocol`, so
another checker reading the python doesn't see a protocol there, and a `protocol`
can't extend a `typing` one.

With `compatibility`, a `protocol` lowers onto `typing.Protocol`, which every checker
reads and which mixes with other `typing` protocols. That is also the base
`runtime_checkable` takes, so it accepts a `protocol` only with `compatibility`.

A library's build records this in the `by.typed` marker it ships, so a project that
depends on the library reads its `protocol`s as they were built.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.lowering]
    compatibility = true
    ```

=== "ty.toml"

    ```toml
    [lowering]
    compatibility = true
    ```

---

### `float-literals`

How a float or complex literal type is spelled in the transpiled python.

basedpython reads `a: 1.5` as a literal type, and python has no spelling for one:
PEP 586 admits only `None`, `int`, `bool`, `str`, `bytes` and enum members into
`Literal[...]`.

* `nominal` (the default) writes the type the literal is one of — `a: 1.5` becomes
  `a: float`, `a: 2j` becomes `a: complex`. The precision is lost, and every checker
  that reads the output accepts it.
* `literal` keeps the literal, writing `a: Literal[1.5]`. The precision survives and
  the output still runs, because `typing` does not check what it is handed — but a
  checker reading it reports the argument as invalid.

**Default value**: `"nominal"`

**Type**: `"nominal" | "literal"`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.lowering]
    float-literals = "literal"
    ```

=== "ty.toml"

    ```toml
    [lowering]
    float-literals = "literal"
    ```

---

### `lazy-imports`

Whether an import is deferred until a name it binds is first used.

By default every module-level `import` and `from ... import` of a `.by` file is
lowered lazily: with the PEP 810 `lazy` keyword on python 3.15 and later, and through
basedpython's runtime before that.

With `false`, an import runs where it is written, as python runs one. An import
written `lazy` is still deferred, and one written `eager` runs where it is written
either way.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.lowering]
    lazy-imports = false
    ```

=== "ty.toml"

    ```toml
    [lowering]
    lazy-imports = false
    ```

---

## `overrides`

Configuration override that applies to specific files based on glob patterns.

An override allows you to apply different rule configurations to specific
files or directories. Multiple overrides can match the same file, with
later overrides take precedence. Override rules take precedence over global
rules for matching files.

For example, to relax enforcement of rules in test files:

```toml
[[tool.ty.overrides]]
include = ["tests/**", "**/test_*.py"]

[tool.ty.overrides.rules]
missing-attribute = "warn"
```

Or, to ignore a rule in generated files but retain enforcement in an important file:

```toml
[[tool.ty.overrides]]
include = ["generated/**"]
exclude = ["generated/important.py"]

[tool.ty.overrides.rules]
missing-attribute = "ignore"
```


### `exclude`

A list of file and directory patterns to exclude from this override.

Patterns follow a syntax similar to `.gitignore`.
Exclude patterns take precedence over include patterns within the same override.

If not specified, defaults to `[]` (excludes no files).

**Default value**: `null`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    exclude = [
        "generated",
        "*.proto",
        "tests/fixtures/**",
        "!tests/fixtures/important.py"  # Include this one file
    ]
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    exclude = [
        "generated",
        "*.proto",
        "tests/fixtures/**",
        "!tests/fixtures/important.py"  # Include this one file
    ]
    ```

---

### `format`

Configures `by format`. These are the options of
[ruff's `format` table](https://docs.astral.sh/ruff/settings/#format).

Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
has no effect in a `ty.toml` or a `[tool.ty]`.

**Default value**: `{...}`

**Type**: `dict`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.format]
    quote-style = "single"
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.format]
    quote-style = "single"
    ```

---

### `include`

A list of file and directory patterns to include for this override.

The `include` option follows a similar syntax to `.gitignore` but reversed:
Including a file or directory will make it so that it (and its contents)
are affected by this override.

If not specified, defaults to `["**"]` (matches all files).

**Default value**: `null`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = [
        "src",
        "tests",
    ]
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = [
        "src",
        "tests",
    ]
    ```

---

### `indent-width`

How many spaces a level of indentation is, for `by format` and for the width of a tab.

Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
has no effect in a `ty.toml` or a `[tool.ty]`.

**Default value**: `4`

**Type**: `int`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    indent-width = 2
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    indent-width = 2
    ```

---

### `line-length`

How long a line may be: the width `by format` wraps lines to, and the length the lint rules
about long lines allow.

Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
has no effect in a `ty.toml` or a `[tool.ty]`.

**Default value**: `88`

**Type**: `int`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    line-length = 120
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    line-length = 120
    ```

---

### `lint`

Configures `by lint`. These are the options of
[ruff's `lint` table](https://docs.astral.sh/ruff/settings/#lint).

Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
has no effect in a `ty.toml` or a `[tool.ty]`.

**Default value**: `{...}`

**Type**: `dict`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.lint]
    select = ["E", "F", "I"]
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.lint]
    select = ["E", "F", "I"]
    ```

---

### `rules`

Rule overrides for files matching the include/exclude patterns.

These rules will be merged with the global rules, with override rules
taking precedence for matching files. You can set rules to different
severity levels or disable them entirely.

**Default value**: `{...}`

**Type**: `dict[RuleName | "all", "ignore" | "warn" | "error"]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.rules]
    possibly-unresolved-reference = "ignore"
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.rules]
    possibly-unresolved-reference = "ignore"
    ```

---

## `overrides.analysis`

#### `allowed-unresolved-imports`

A list of module glob patterns for which `import-not-found` and
`missing-module-member` diagnostics should be suppressed.
For `from pkg import name`, ty matches against `pkg` if the module cannot be resolved,
and against `pkg.name` if the module resolves but the name cannot be imported.

Details on supported glob patterns:
- `*` matches zero or more characters except `.`. For example, `foo.*` matches `foo.bar` but
  not `foo.bar.baz`; `foo*` matches `foo` and `foobar` but not `foo.bar` or `barfoo`; and `*foo`
  matches `foo` and `barfoo` but not `foo.bar` or `foobar`.
- `**` matches any number of module components (e.g., `foo.**` matches `foo`, `foo.bar`, etc.)
- Prefix a pattern with `!` to exclude matching modules

When multiple patterns match, later entries take precedence.

Glob patterns can be used in combinations with each other. For example, to suppress errors for
any module where the first component contains the substring `test`, use `*test*.**`.

**Default value**: `[]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Suppress errors for all `test` modules except `test.foo`
    allowed-unresolved-imports = ["test.**", "!test.foo"]
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Suppress errors for all `test` modules except `test.foo`
    allowed-unresolved-imports = ["test.**", "!test.foo"]
    ```

---

#### `bivariant-private-attributes`

Whether a private attribute leaves an inferred type parameter bivariant. This is a
basedpython feature.

A private (single-underscore or name-mangled) member is invisible to external observers, so
it cannot be used to distinguish two specializations of its class, and therefore cannot
constrain the class's variance:

```python
class A[T]:
    _t: T
```

With this option enabled, `T` is inferred bivariant: nothing on `A`'s public surface
mentions `T`, so `A[int]` and `A[object]` are mutually assignable. As soon as a public
member mentions `T`, that member drives the inference as usual.

When set to `false`, a private attribute is instead treated as immutable-but-readable,
which constrains the type parameter to covariance.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Let private attributes constrain inferred variance to covariance
    bivariant-private-attributes = false
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Let private attributes constrain inferred variance to covariance
    bivariant-private-attributes = false
    ```

---

#### `bivariant-unused-type-parameters`

Whether a type parameter that nothing in its generic mentions is inferred bivariant. This
is a basedpython feature.

```python
class A[T]:
    x: int
```

No member of `A` mentions `T`, so nothing can tell `A[int]` and `A[str]` apart, and each is
assignable to the other.

When set to `false`, such a type parameter is inferred covariant, as the typing spec's
variance inference reports it.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Infer a type parameter nothing mentions as covariant
    bivariant-unused-type-parameters = false
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Infer a type parameter nothing mentions as covariant
    bivariant-unused-type-parameters = false
    ```

---

#### `block-scoped-declarations`

Whether a `let` or `var` declaration written inside a block binds its name for
that block only. This is a basedpython feature.

Python has no block scopes: a name bound anywhere in a function is a local of
that whole function, and the python a `.by` file lowers to keeps it that way. So
this is a rule the checker enforces rather than something the emitted code does:

```by
if flag:
    let a = 1

print(a)  # error: `a` is not in scope here
```

Only the binding keyword scopes a name to its block. A plain `a = 1` binds for
the whole enclosing function or module, as it does in python.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Let a `let` or `var` in a block be visible for the rest of the scope
    block-scoped-declarations = false
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Let a `let` or `var` in a block be visible for the rest of the scope
    block-scoped-declarations = false
    ```

---

#### `checked-operator-operands`

Whether an operator dunder of a `.py` class is checked against what python hands it. This
is a basedpython feature.

Python calls `__add__`, `__eq__` and the other operator dunders with whatever the other
operand is, and an operand outside the domain of the parameter's annotation is read as
handed back with `NotImplemented`, so that python moves on to the other operand:

```python
class Money:
    def __add__(self, other: "Money") -> "Money":
        if not isinstance(other, Money):
            return NotImplemented
        return Money()
```

With this enabled, `other` is also typed as whatever falls outside `Money` until the body
tests it, a body that returns a value or raises for an operand it never tested is
reported as [`unguarded-operand`](rules.md#unguarded-operand), and a `return
NotImplemented` reached with an operand inside the domain means the operation can move on
with that operand too. An operand of a class that may share a subclass with `Money` may be
inside the domain, so the operation may be this method's answer as well as the other
operand's.

When set to `false`, the body sees the annotation, as if python only ever passed it what
it says, and dispatch takes every `.py` dunder at its word that it hands back an operand
that isn't assignable to the domain. A `.by` dunder is lowered with the test, and is
unaffected.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Read a `.py` operator dunder's operand as its annotation
    checked-operator-operands = false
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Read a `.py` operator dunder's operand as its annotation
    checked-operator-operands = false
    ```

---

#### `dependency-groups`

The requirement groups the matching files may import from.

`project` names `[project].dependencies`, an extra or a PEP 735 dependency group
is named by its own name, and `*` names every group.

When this is unset, a file may import from every group unless it is part of what
the project ships — the modules named by `shipped-modules` — in which case it may
import only `project` and the extras. Nothing the project ships can import a
dependency group, because nothing installs one alongside the project.

**Default value**: `null`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["tests/**"]

    [tool.ty.overrides.analysis]
    dependency-groups = ["project", "dev", "test"]
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["tests/**"]

    [overrides.analysis]
    dependency-groups = ["project", "dev", "test"]
    ```

---

#### `disable-fluid-specializations`

Whether to disable "fluid specializations", a basedpython feature that widens the
inferred generic specialization of an unannotated binding flow-sensitively based on
its later uses in the same scope.

When set to `true`, each unannotated binding keeps the specialization it was inferred
with at its creation site; later uses no longer widen or lock it.

Defaults to `false`, and to `true` under the `ty-compatible` type checking preset.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Turn off fluid specializations
    disable-fluid-specializations = true
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Turn off fluid specializations
    disable-fluid-specializations = true
    ```

---

#### `explicit-gradual`

Whether only a type written as `Any` is gradual in a python file. This is a basedpython
feature, and always on in a `.by` file.

The typing spec reads several other forms as gradual, so a checker accepts anything for
them. With this on, each says what it spells:

- **`Callable[..., R]`** is the type of every callable returning `R`. Nothing is known about
  its parameters, so it can't be called. `Callable[Any, R]` is the gradual form.
- **`*args: Any, **kwargs: Any`** takes any arguments, each unchecked, so a function that
  takes fewer can't stand in for it. `*args: *Any, **kwargs: Unpack[Any]` is the gradual
  form.
- **`basedpython_extensions.Repeating[T]`** is any number of `T`, as an element of a tuple type or
  a type argument. `*Any` is a run of unknown length, and `tuple[int, ...]` is an error.
- **A generic without its arguments**, as in `x: list`, is the type of every
  specialization of it. `list[Any]` is the gradual form.

The setting of the module that declares a type decides how the type is read, wherever it
is used.

Defaults to `false`.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Only `Any` is gradual
    explicit-gradual = true
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Only `Any` is gradual
    explicit-gradual = true
    ```

---

#### `exported-dependencies`

The dependencies this project hands to its own users.

A library whose interface is partly made of another distribution's types — one that
returns numpy arrays, or takes a pydantic model — can say so, and then a project
that depends on this one may import those distributions without declaring them
itself.

Only what the project already depends on can be exported, and the claim only
travels one link: exporting a distribution does not export whatever *it* depends
on, unless that distribution exports it in turn.

This is written into the `by.typed` marker when the project is built, because that
is what its users have — a `pyproject.toml` is not installed with the package.

**Default value**: `null`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    exported-dependencies = ["numpy"]
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    exported-dependencies = ["numpy"]
    ```

---

#### `float-literal-types`

Whether a float literal in a `.py` file is inferred as a literal type of its own. This is a
basedpython feature.

```python
reveal_type(1.5)  # 1.5
reveal_type(1 / 2)  # 0.5
reveal_type(-1.5)  # -1.5
reveal_type(float("inf"))  # inf
```

Arithmetic over literals folds to the float python computes, and an operation that raises
at runtime, such as `1.0 / 0` or `10.0 ** 400`, is not folded. Where an inferred type is
widened, as a class attribute or a list element is, a float literal widens as far as
`float` does in the module doing the widening, wherever the literal was written: to
`int | float` under the typing spec's numeric special case.
A float literal type still cannot be written in a `.py` annotation, since `Literal[1.5]`
is not a literal type python's typing accepts.

When set to `false`, a float literal in a `.py` file is inferred as `float`. A `.by` file
infers float literals either way.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Infer a `.py` float literal as `float`
    float-literal-types = false
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Infer a `.py` float literal as `float`
    float-literal-types = false
    ```

---

#### `ignorable-return-value`

A list of declarations whose result may be thrown away without an
[`unused-return-value`](rules.md#unused-return-value) report, as if each were decorated
with `@ignorable_return_value`.

This is for declarations that can't be decorated, such as those of a third-party package.
An entry is a dotted name, written the way it is imported: a function or method
(`requests.post`, `requests.Session.get`), a class, standing for its constructor and the
methods its body defines, or a module or package, standing for everything declared in it.
A name a package re-exports is found where the package exports it, so `requests.post`
names the function `requests.api` defines. An entry that names nothing is reported as an
`unresolved-declaration-name` warning.

The most specific marking of a declaration decides: one of the function itself, then of
the class that defines it, then of its module, innermost package first. A decorator and an
entry naming the same declaration, or the same class or module, are read together, and
`must-use-return-value` wins over this list there, as `@must_use_return_value` does over
`@ignorable_return_value` on one declaration.

**Default value**: `[]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Calling `requests.post` for its side effect is expected
    ignorable-return-value = ["requests.post"]
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Calling `requests.post` for its side effect is expected
    ignorable-return-value = ["requests.post"]
    ```

---

#### `implicit-object-repr-exempt-types`

A list of classes never reported as an
[`implicit-object-repr`](rules.md#implicit-object-repr).

A class deriving from one of these is exempt too, so listing a base opts out a whole
hierarchy.

Entries are qualified class names (`decimal.Decimal`). A class in `builtins` may also be
spelled bare (`int`).

**Default value**: `[]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Never report a bare `Thread` or `Lock`
    implicit-object-repr-exempt-types = ["threading.Thread", "threading.Lock"]
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Never report a bare `Thread` or `Lock`
    implicit-object-repr-exempt-types = ["threading.Thread", "threading.Lock"]
    ```

---

#### `implicit-object-repr-report-types`

A list of classes whose stub is taken at its word when looking for an
[`implicit-object-repr`](rules.md#implicit-object-repr).

A stub normally settles nothing, because it omits `__str__` and `__repr__` whether or not
the runtime class has them — `int` declares neither and still prints as a number. For a
class listed here the omission counts as real, the same way it would for a class written
in source, so a value of that class is reported unless the stub does declare one.

Defaults to the two whose bare repr is seen most often: `types.FunctionType`, which prints
`<function f at 0x...>`, and `builtins.type`, which prints `<class 'C'>`.

Entries are qualified class names (`decimal.Decimal`). A class in `builtins` may also be
spelled bare (`int`).

**Default value**: `["types.FunctionType", "builtins.type"]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Also report a bare module object
    implicit-object-repr-report-types = ["types.FunctionType", "type", "types.ModuleType"]
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Also report a bare module object
    implicit-object-repr-report-types = ["types.FunctionType", "type", "types.ModuleType"]
    ```

---

#### `infer-unannotated-signatures`

Whether a function's unannotated parameters are given the types its body determines. This is
a basedpython feature.

Python's gradual guarantee makes an unannotated parameter say nothing: it accepts anything.
That is the largest remaining source of `Unknown` in an otherwise typed project, and it
silently swallows real mistakes. With this enabled, each unannotated parameter opens an
anonymous type parameter named after it — the same hole `some` spells by hand — bounded by
everything the function requires of it: the promoted type of its default, the members its
body reads and calls, the parameters it is forwarded into, and any `assert` at the top of the
body. Naming the hole is what keeps what a call passes in connected to what it gets back, so
`def ident(x): return x` is inferred as the identity function.

A missing return type is recovered separately, by `return-type-inference`.
`sound-types = true` implies `true`, unless this option is set in the same table or in one
that takes precedence over it.

Nothing is invented from a use this analysis cannot read, so such a parameter stays gradual
and its body keeps type-checking exactly as it did. An explicit annotation always wins, and
so does anything an overload group or an overridden base method already supplies.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Leave an unannotated function gradual
    infer-unannotated-signatures = false
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Leave an unannotated function gradual
    infer-unannotated-signatures = false
    ```

---

#### `lexical-return-callable-typevars`

Whether a type variable that only appears in a function's returned callable stays bound to
the function, as it is written.

```python
def counter[T]() -> Callable[[T], T]:
    state: list[T] = []

    def remember(t: T) -> T:
        if state:
            return state[0]
        state.append(t)
        return t

    return remember
```

`T` belongs to `counter`: one call of `counter` makes one `remember`, and every call of that
`remember` shares the one `state`. By default, `T` is instead moved onto the returned
callable, which then reads as the generic `[T](T) -> T` — mypy's reading. That is unsound
here: it accepts `remember(1)` followed by `remember("a") + "b"`, where the second call
returns the `int` the first one stored.

When set to `true`, `T` stays on `counter` as it is written. A call that solves `T`, such as
one assigned to a `Callable[[int], int]`, then reports the second call. A call that leaves
`T` unsolved returns the gradual `(Unknown) -> Unknown`, which reports nothing. This applies
to `.py` and `.by` files alike.

Third-party decorator factories are commonly written for mypy's reading:
`def route(rule: str) -> Callable[[F], F]` relies on `F` moving onto the returned callable.
With this enabled, a function decorated with such a factory declared in a module this
applies to has type `Unknown`.

Defaults to `false`.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Keep a type variable that only a returned callable mentions on the function
    lexical-return-callable-typevars = true
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Keep a type variable that only a returned callable mentions on the function
    lexical-return-callable-typevars = true
    ```

---

#### `lexical-return-callable-typevars-in-typeshed`

Whether [`lexical-return-callable-typevars`](#lexical-return-callable-typevars) also applies
to the standard library's stubs.

typeshed is written for the reading that moves the type variable onto the returned
callable. `unittest.skip(reason)` is declared to return a `Callable[[F], F]` that relies on
it, so under the lexical reading a function decorated with `@unittest.skip("...")` would
lose its type. A stub resolved from the standard library search path — the bundled
typeshed or a custom one set with `environment.typeshed` — therefore keeps that reading
unless this is set to `true` as well as `lexical-return-callable-typevars`. On its own it
has no effect.

The bundled typeshed matches no `overrides` pattern, so for it this is read from the
project-wide `analysis` table.

Defaults to `false`.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Read typeshed's returned callables lexically too
    lexical-return-callable-typevars-in-typeshed = true
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Read typeshed's returned callables lexically too
    lexical-return-callable-typevars-in-typeshed = true
    ```

---

#### `must-use-return-value`

A list of declarations whose result must be used, as if each were decorated with
`@must_use_return_value`: a call that throws it away is reported as an
[`unused-return-value`](rules.md#unused-return-value) even when the declaration's class
or module is marked ignorable, or when it hands back what it was given.

Entries are named as for [`ignorable-return-value`](#ignorable-return-value).

**Default value**: `[]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Everything `fluent` declares may be discarded, except what `build` returns
    ignorable-return-value = ["fluent"]
    must-use-return-value = ["fluent.Builder.build"]
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Everything `fluent` declares may be discarded, except what `build` returns
    ignorable-return-value = ["fluent"]
    must-use-return-value = ["fluent.Builder.build"]
    ```

---

#### `narrow-unstable`

Which unstable places a test or an assignment narrows.

A test narrows the place it reads for the code it guards, and an assignment narrows the
place it binds for the code after it. Either is sound only while the place still holds the
value it was narrowed to. A local variable keeps it, and so does a name declared `Final` or
`let`. An attribute or a subscript may be changed by any call between the narrowing and the
read, as may a local that a nested function rebinds through `nonlocal`, and a module-level
name may be rebound by any function through `global`. A nested function's free variable
keeps its value when the enclosing function doesn't bind it again after defining the nested
function, nor in a loop; otherwise the enclosing function may rebind it while the nested one
runs, as a generator or a coroutine that resumes, or on another thread. A list, set or dict
comprehension and a class body run where they are written, so they read the enclosing
function's locals as the function does.

An attribute may change between a test and the read, and between an assignment and the
read:

```python
def f(a: A) -> int:
    if a.x is not None:
        reset(a)  # may set `a.x` back to `None`
        return a.x
    return 0

def g(a: A) -> int | None:
    a.x = 1
    reset(a)
    return a.x  # not `1`: `reset` may have set it back to `None`
```

- `"all"`: every place narrows, stable or not.
- `"module-names"`: of the unstable places, only module-level names narrow.
- `"none"`: only stable places narrow. Copy an attribute into a local to narrow it:
  `x = a.x`, or `let x = a.x` in a `.by` file.

An attribute that doesn't narrow reads the type its class declares, or, where the class
declares none, the type inferred from every assignment to it. A subscript that doesn't
narrow reads what `__getitem__` returns. A name that doesn't narrow reads the type it has
across all of its bindings, as another module sees it: the type it is declared with, or
else every binding of it combined. Under `"none"`, that holds for a module-level name read
at module level too:

```python
x = None
x = f()
x.attr  # `x` is `None` or what `f` returns, here as in any function that reads it
```

Defaults to `"all"`.

**Default value**: `"all"`

**Type**: `"all" | "module-names" | "none"`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Narrow locals, `let` names and module-level names, but not attributes,
    # subscripts or locals a nested function rebinds through `nonlocal`
    narrow-unstable = "module-names"
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Narrow locals, `let` names and module-level names, but not attributes,
    # subscripts or locals a nested function rebinds through `nonlocal`
    narrow-unstable = "module-names"
    ```

---

#### `overlapping-condition-assume-truthy-instances`

Whether an instance with no `__bool__` and no `__len__` counts as always truthy when
looking for an [`overlapping-condition`](rules.md#overlapping-condition).

Such an instance is only *ambiguously* truthy — a subclass may define `__bool__` — so by
default it is a falsy member of `if not x` just as `False` is. Enabling this assumes the
class means what it looks like it means, which drops the reports for `if not x` over an
instance or a `False` sentinel. (`truthiness-test-of-none-union`, which reports a `None`
sentinel, always makes this assumption.)

Defaults to `false`.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # `if not x` over a `Foo | None` only selects `None`
    overlapping-condition-assume-truthy-instances = true
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # `if not x` over a `Foo | None` only selects `None`
    overlapping-condition-assume-truthy-instances = true
    ```

---

#### `overlapping-condition-exempt-types`

A list of classes whose values do not count as a distinct member of an
[`overlapping-condition`](rules.md#overlapping-condition).

`if not x` over a `str | Literal[False]` selects both an empty `str` and `False`, and is
reported because the branch cannot tell them apart. Listing `str` here says that conflating
an empty `str` with anything else is fine, so only `False` is left and the condition is
accepted.

Entries are qualified class names (`decimal.Decimal`). A class in `builtins` may also be
spelled bare (`int`).

**Default value**: `[]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Accept a falsy `int` or `str` sharing a branch with another member
    overlapping-condition-exempt-types = ["int", "str"]
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Accept a falsy `int` or `str` sharing a branch with another member
    overlapping-condition-exempt-types = ["int", "str"]
    ```

---

#### `precise-raising-literal-operations`

Whether an operation on literal operands that raises at runtime is inferred as `Never`.
This is a basedpython feature.

```python
reveal_type(1 / 0)  # Never
reveal_type(1 << -1)  # Never
reveal_type(10.0 ** 400)  # Never
```

Only operands with literal types count: `x / 0` with `x: int` may reach a subclass's
`__truediv__`, so it keeps its ordinary type. A float operation needs float literal types,
which a `.py` file has under `float-literal-types`. An operation that returns a value with
no literal type, such as a nan, still widens.

When set to `false`, an operation that raises falls back to the type it would produce were
it to return, such as `float` for `1 / 0`. A `.by` file infers `Never` either way.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Infer `1 / 0` as `float`
    precise-raising-literal-operations = false
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Infer `1 / 0` as `float`
    precise-raising-literal-operations = false
    ```

---

#### `precise-unsolved-typevars`

Whether a type variable that a call leaves unsolved is solved to `Never`. This is a
basedpython feature.

A call can leave a type variable entirely unsolved, because no argument mentions it:

```python
def f[T]() -> T: ...

a = f()
```

`Never` is the precise answer here: no value ever reaches that position, so nothing the
call returns can be observed at type `T`. When set to `false`, the type variable falls back
to the gradual `Unknown` instead, which silences any error that would follow from the call
site.

This applies where the type variable is an output. Where it is instead written through or
passed back in — the element of an invariant `list[T]`, the parameter of a returned
`Callable[[T], R]` — `Never` would say that nothing can ever be put there, so an invariant
or contravariant occurrence keeps the gradual `Unknown`.

A PEP 696 default (`def f[T = str]()`) always takes priority, and a `ParamSpec`,
`TypeVarTuple` or keyword-variadic pack is unaffected because `Never` is not a valid
solution for one.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Solve an unsolved type variable to `Unknown` rather than `Never`
    precise-unsolved-typevars = false
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Solve an unsolved type variable to `Unknown` rather than `Never`
    precise-unsolved-typevars = false
    ```

---

#### `python-exception-tracking`

Whether the exceptions raised in the project's python files are tracked, as they are in
basedpython files. This is a basedpython feature. A dependency's python is not tracked:
a call into it raises nothing, as a call into a stub does.

Python has no `raises` clause, so a python function's exception set is what its body
raises. Tracking it means a basedpython caller sees what a call into python code can raise,
and a `with` statement in a python file knows which exceptions its context manager can
swallow — so the code after it is reachable only when the manager may swallow what its
body raised:

```python
from contextlib import contextmanager

@contextmanager
def ignore_type_errors():
    try:
        yield
    except TypeError:
        pass

def f():
    with ignore_type_errors():
        raise TypeError
    print("reached")  # reachable, since the manager swallows the `TypeError`
```

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset, where a
context manager suppresses exceptions only when its exit method returns `bool`.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Track exceptions in basedpython files only
    python-exception-tracking = false
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Track exceptions in basedpython files only
    python-exception-tracking = false
    ```

---

#### `qualified-class-attribute-names`

Whether a functional typing definition in a class body is expected to be named by the
classes it stands in. This is a basedpython feature.

pickle finds a class attribute by its path from the module, so that is the name the
factory is expected to be passed:

```python
class Config:
    UserId = NewType("Config.UserId", int)
    T = TypeVar("Config.T")

    class Inner:
        MISSING = sentinel("Config.Inner.MISSING")
```

The path runs back to the nearest function or the module: pickle finds nothing among a
function's locals, so a definition in a function is expected to be named by its own name,
and one in a class the function defines by that class's path. A name the class body
declares `global` or `nonlocal` binds elsewhere and is expected unqualified, and so is an
enum given a `qualname`. It applies to
[`mismatched-newtype-name`](rules.md#mismatched-newtype-name),
[`mismatched-typevar-name`](rules.md#mismatched-typevar-name),
[`mismatched-paramspec-name`](rules.md#mismatched-paramspec-name),
[`mismatched-typevartuple-name`](rules.md#mismatched-typevartuple-name),
[`mismatched-type-alias-name`](rules.md#mismatched-type-alias-name),
[`mismatched-typeddict-name`](rules.md#mismatched-typeddict-name),
[`mismatched-enum-name`](rules.md#mismatched-enum-name) and
[`mismatched-sentinel-name`](rules.md#mismatched-sentinel-name).

When set to `false`, the definition is expected to be named by the variable alone, and a
sentinel by the variable alone or qualified by its classes. A `.by` file expects the
qualified name either way, as that is the name its lowering writes.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Expect `N = NewType("N", int)` in a class body
    qualified-class-attribute-names = false
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Expect `N = NewType("N", int)` in a class body
    qualified-class-attribute-names = false
    ```

---

#### `replace-imports-with-any`

A list of module glob patterns whose imports should be replaced with `typing.Any`.

Unlike `allowed-unresolved-imports`, this setting replaces the module's type information
with `typing.Any` even if the module can be resolved. Import diagnostics are
unconditionally suppressed for matching modules.

- Prefix a pattern with `!` to exclude matching modules

When multiple patterns match, later entries take precedence.

Glob patterns can be used in combinations with each other. For example, to suppress errors for
any module where the first component contains the substring `test`, use `*test*.**`.

When multiple patterns match, later entries take precedence.

**Default value**: `[]`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Replace all pandas and numpy imports with Any
    replace-imports-with-any = ["pandas.**", "numpy.**"]
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Replace all pandas and numpy imports with Any
    replace-imports-with-any = ["pandas.**", "numpy.**"]
    ```

---

#### `respect-type-ignore-comments`

Whether ty should respect `type: ignore` comments.

When set to `false`, `type: ignore` comments are treated like any other normal
comment and can't be used to suppress ty errors (you have to use `ty: ignore` instead).

Setting this option can be useful when using ty alongside other type checkers or when
you prefer using `ty: ignore` over `type: ignore`.

Defaults to `true`.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Disable support for `type: ignore` comments
    respect-type-ignore-comments = false
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Disable support for `type: ignore` comments
    respect-type-ignore-comments = false
    ```

---

#### `return-type-inference`

This setting controls when ty infers return types for functions without an explicit
return type annotation.

- `"never"`: Do not infer return types. Unannotated functions will have a return type of
  `Unknown`, apart from what an overload group supplies.
- `"always"`: A missing return type is taken from the method the function overrides, when
  that method has one, declared or inferred, and otherwise from the body: the union of what
  it returns, plus `None` when control can also fall off the end. An empty body returns
  `None`, a body that always raises returns `Never`, and a generator returns a generator.

An explicit annotation always wins, and so does anything an overload group supplies. Lambda
functions are not affected by this setting and their return type will always be inferred.
`sound-types = true` implies `"always"`, unless this option is set in the same table or in
one that takes precedence over it.

Defaults to `"always"`, and to `"never"` under the `ty-compatible` type checking preset.

Functions in stubs and `if TYPE_CHECKING` blocks are never considered for return type
inference.

**Default value**: `"always"`

**Type**: `"never" | "always"`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    return-type-inference = "always"
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    return-type-inference = "always"
    ```

---

#### `shipped-modules`

The top-level modules the project ships.

Defaults to the module named after `[project].name`: a project named `my-lib`
ships `my_lib`. Only a project that ships several unrelated modules, or one whose
module is not named after it, needs to say.

**Default value**: `null`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    shipped-modules = ["foo", "foo_plugins"]
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    shipped-modules = ["foo", "foo_plugins"]
    ```

---

#### `sound-types`

Whether to infer sound (non-gradual) types wherever a precise type is available. This is a
basedpython feature.

Python's gradual guarantee requires a type checker to fall back to a gradual type whenever
an annotation is missing, even when a precise type could be inferred. In a fully typed
project that is pure boilerplate: it forces an annotation to be written for something the
checker already knows. When set to `true`, this option deliberately breaks the gradual
guarantee and uses the precise type instead. It affects:

- **Unannotated parameters**: each one opens an anonymous type parameter named after it,
  bounded by everything the function requires of it — the promoted type of its default, the
  members its body reads and calls, the parameters it is forwarded into, and any `assert` at
  the top of the body. So `def f(a=1)` rejects a `str` at a call site, and
  `def ident(x): return x` is inferred as the identity function. A lambda parameter with a
  default takes that default's promoted type directly.
- **Unannotated return types**: the union of what the body returns, plus `None` when control
  can fall off the end. An empty body returns `None` and a body that always raises returns
  `Never`; a generator returns a generator.
- **Unannotated methods that override a base method**: the parameter and return types are
  inherited from the overridden method, including from `Protocol` members and
  `abstractmethod` declarations.
- **Bare `ClassVar` annotations**: `x: ClassVar = 1` declares `int` rather than the union of
  `Unknown` and the inferred type.
- **Empty collection literals**: `[]` has element type `Never`, so passing one to a generic
  call solves from it precisely instead of leaking `Unknown`.

An explicit annotation always takes priority over any of the above.

The first three are the options `infer-unannotated-signatures` and `return-type-inference`. A
table that turns this on turns them on too, unless it sets them itself or a table that takes
precedence over it does. `sound-types = false` does not turn them off.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Fall back to a gradual type wherever an annotation is missing
    sound-types = false
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Fall back to a gradual type wherever an annotation is missing
    sound-types = false
    ```

---

#### `strict-equality-semantics`

Configure ty's behavior regarding type inference and narrowing of equality
checks.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

With this option disabled, ty makes various assumptions about equality checks that
match the intuitions of most Python programmers, but may not be fully sound in all
situations. Leaving it enabled makes ty conservative about those assumptions, making it
less likely to infer `Literal[True]` or `Literal[False]` as the result of an
equality check. This has various effects on type checking, including fewer type
narrowing opportunities and more conservative assumptions regarding control flow.

One such unsound assumption is narrowing an object `x` of type `str` to `Literal["a"]`
after an `if x == "a"` check. This is unsound because a subclass of `str` with value
`"a"` will (by default) compare equal to `"a"`, but will not be of type `Literal["a"]`:

```pycon
>>> # `Literal["a"]` can only be inhabited by instances of exactly `str`, not
>>> # subclasses, but str subclasses compare equal by default:
>>> class StringSubclass(str): ...
...
>>> StringSubclass("a") == "a"
True
>>>
>>> # This also applies to `StrEnum`s:
>>> from enum import StrEnum
>>> class MyEnum(StrEnum):
...     A = "a"
...
>>> MyEnum.A == "a"
True
```

This option prevents the unsound narrowing of `x` to `Literal["a"]`, and instead keeps
it as `str`:

```python
from typing import Literal

def parse(value: str) -> Literal["a"] | None:
    # with `strict-equality-semantics` enabled, no narrowing will occur here,
    # and an error will be emitted on the `return` statement.
    if value == "a":
        return value
    return None
```

Another assumption ty makes by default is that subclasses will never override `__eq__` or
`__ne__`. This allows ty to narrow the following union based on an equality check, despite
the fact that an instance of a subclass of `Foo` could compare equal to `None`, and it's
perfectly valid to pass an instance of a subclass into the `x` parameter of this function:

```python
def narrow(x: Foo | None, other: Foo) -> None:
    if x == other:
        # with this option enabled, `x` still has type `Foo | None` here,
        # since it is legal to subclass `Foo` and override its `__eq__` method.
        reveal_type(x)
```

Many operations in Python implicitly call `__eq__` under the hood, and this option
impacts those too. For example, it also impacts narrowing from `in` checks, and narrowing
in `match` statements that use value patterns:

```python
def narrow_in(x: Foo | None, other: list[Foo]) -> None:
    if x in other:
        # with this option enabled, `x` still has type `Foo | None` here,
        # since the `in` operator implicitly calls `__eq__` on each element of `other`.
        reveal_type(x)


def narrow_match(x: str) -> None:
    match x:
        case "a":
            # with this option enabled, `x` still has type `str` here,
            # since this `case` branch will be taken by any object that compares
            # equal to `"a"`, including subclasses of `str`.
            reveal_type(x)
```

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Preserve broad builtin types instead of narrowing them to literals
    strict-equality-semantics = true
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Preserve broad builtin types instead of narrowing them to literals
    strict-equality-semantics = true
    ```

---

#### `strict-float`

Whether `float` and `complex` annotations mean *only* themselves. This is a
basedpython feature.

The typing spec's special case says an `int` is acceptable wherever a `float` is
asked for, so `x: float` really declares `int | float`. A `.by` file opts out of
that already; this makes the same model available to a `.py` one, per module.

It is not only a checking question. The wider annotation is why a `.py`
`list[float]` cannot be laid out as an unboxed buffer and a `.py` class cannot
have `double` fields, so `by compile` reads this to choose a representation.

Defaults to `false`.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # `float` means float, so a numeric module compiles to unboxed doubles
    strict-float = true
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # `float` means float, so a numeric module compiles to unboxed doubles
    strict-float = true
    ```

---

#### `strict-generic-narrowing`

Whether ty should use strict narrowing for unspecialized generic classes in
`isinstance()` and `issubclass()` checks, `match` class patterns, and `TypeIs` checks.

When enabled, ty narrows to the top materialization of the class. For example,
`isinstance(value, list)` narrows a value of type `object` to `list[*]` (the top
materialization `Top[list[Unknown]]`), representing the (infinite) union of all possible
`list` specializations. Iterating
over the list would yield values of type `object`.

When disabled, ty uses gradual generic narrowing, preserving compatible type
arguments from the original type where possible. For example,
`isinstance(value, list)` narrows a value of type `Sequence[int]` to `list[int]`.
If no specialization is available, the same check narrows a value of type `object`
to `list[Unknown]`; items of any type can then be appended to the list. Class
patterns such as `case list():` follow the same behavior.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Narrow an unspecialized generic class to its `Unknown` specialization
    strict-generic-narrowing = false
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Narrow an unspecialized generic class to its `Unknown` specialization
    strict-generic-narrowing = false
    ```

---

#### `truthy-exit-suppression`

Whether a context manager swallows an exception wherever its exit method's return type may
be truthy. This is a basedpython feature.

Python swallows the exception in flight when `__exit__` returns something truthy, so a
return type that is always truthy always swallows, one that is always falsy never does, and
any other may. `Any` is taken to swallow nothing:

```python
class Ignore:
    def __enter__(self) -> None: ...
    def __exit__(self, *args: object) -> bool | None:
        return True

def f():
    with Ignore():
        raise ValueError
    return 1  # reachable, since the manager may swallow the `ValueError`
```

When set to `false`, the typing specification's rule applies: only an exit method returning
exactly `bool` or `Literal[True]` can swallow, and `bool | None` is taken to swallow nothing.

The setting covers the exit methods declared in the project's own files. One declared in a
dependency follows what the dependency was built with, which its `by.typed` records, and the
typing specification's rule when it has no such record. The standard library follows the
typing specification's rule.

Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [[tool.ty.overrides]]
    include = ["src"]

    [tool.ty.overrides.analysis]
    # Take `-> bool | None` to swallow nothing
    truthy-exit-suppression = false
    ```

=== "ty.toml"

    ```toml
    [[overrides]]
    include = ["src"]

    [overrides.analysis]
    # Take `-> bool | None` to swallow nothing
    truthy-exit-suppression = false
    ```

---

## `project-manager`

### `project`

The project manager to use for discovering the project's workspace and Python environment.

This setting is in preview and may change between ty releases.

- With `"none"` (the default), ty discovers the project and Python environment itself.
- With `"uv"`, ty uses [uv](https://docs.astral.sh/uv/) to discover the workspace root,
  Python environment, and dependency metadata. The environment must already be synchronized;
  ty does not install project dependencies. uv may update the lockfile. This requires
  uv 0.13.2 or newer.

An explicit `TY_UV` takes precedence over this setting. If your editor marks the workspace
as untrusted, ty discovers the project without running uv.

**Default value**: `"none"`

**Type**: `"uv" | "none"`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.project-manager]
    project = "uv"
    ```

=== "ty.toml"

    ```toml
    [project-manager]
    project = "uv"
    ```

---

### `script`

The project manager to use for scripts with PEP 723 inline metadata.

This setting is in preview and may change between ty releases.

- With `"none"` (the default), ty looks for imported packages in your Python environment.
  Install any third-party packages the script needs in that environment.
- With `"uv"`, each script gets its own Python environment. ty uses
  [uv](https://docs.astral.sh/uv/) to install the script's declared dependencies there
  and resolves imports from that environment. This requires uv 0.13.2 or newer.

If a script has an inline `[tool.ty]` table, its `project-manager.script` setting
takes precedence. Otherwise, the script inherits the project's value.

When checking untrusted code with `ty check`, pass `--config 'project-manager.script="none"'`
to disable script synchronization. To disable both script synchronization and uv workspace
discovery, set the `TY_UV` environment variable to `off`. `TY_UV` takes precedence over
`--config`. If your editor marks the workspace as untrusted, ty disables both automatically.

`uv check` sets `TY_UV=1`, so it always enables script synchronization.

**Default value**: `"none"`

**Type**: `"uv" | "none"`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.project-manager]
    script = "uv"
    ```

=== "ty.toml"

    ```toml
    [project-manager]
    script = "uv"
    ```

---

## `run`

### `main`

The module `by run` executes when no module is given on the command line.

This is the project's entry point: with it set, `by run` alone transpiles the project and
runs `python -m <main>`, exactly as if the module had been named on the command line. A
module named explicitly always wins.

The value is a module path, not a file path — `app.cli`, not `app/cli.by`.

Defaults to `null`, in which case `by run` requires a module argument.

**Default value**: `null`

**Type**: `str`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.run]
    main = "app.cli"
    ```

=== "ty.toml"

    ```toml
    [run]
    main = "app.cli"
    ```

---

## `src`

### `exclude`

A list of file and directory patterns to exclude from type checking.

Patterns follow a syntax similar to `.gitignore`:

- `./src/` matches only a directory
- `./src` matches both files and directories
- `src` matches files or directories named `src`
- `*` matches any (possibly empty) sequence of characters (except `/`).
- `**` matches zero or more path components when it forms a whole component. For example,
  `src/**/test.py` matches both `src/test.py` and `src/unit/test.py`. In `b**`, the stars
  match only within one component. The `**` must end the component, so `**a` is invalid.
  More than two consecutive stars are also invalid.
- `?` matches one UTF-8 byte except `/`. For example, `?.py` matches `a.py`, and
  `??.py` matches `é.py` because `é` takes two bytes.
- A bracket expression matches one byte from a set or range. For example, `[abc]` matches
  `a`, `b`, or `c`, and `[0-9]` matches an ASCII digit. An unclosed bracket is invalid.
- `!pattern` negates a pattern (undoes the exclusion of files that would otherwise be excluded)

Relative patterns start at the project root. `src` matches only `<project_root>/src`,
while `**/src` matches at any depth. A leading `/`, as in `/src`, denotes an absolute path.

By default, ty excludes commonly ignored directories:

- `**/.bzr/`
- `**/.direnv/`
- `**/.eggs/`
- `**/.git/`
- `**/.git-rewrite/`
- `**/.hg/`
- `**/.mypy_cache/`
- `**/.nox/`
- `**/.pants.d/`
- `**/.pytype/`
- `**/.ruff_cache/`
- `**/.svn/`
- `**/.tox/`
- `**/.venv/`
- `**/__pypackages__/`
- `**/_build/`
- `**/buck-out/`
- `**/dist/`
- `**/node_modules/`
- `**/venv/`

and the files Finder and Windows Explorer write into the directories they show, so that
`by build` ships none:

- `**/.DS_Store`
- `**/Thumbs.db`

You can override any default exclude by using a negated pattern. For example,
to re-include `dist` use `exclude = ["!dist"]`, or `exclude = ["!**/dist/"]` to
re-include every `dist` directory rather than only the one at the project root, and
`exclude = ["!**/.DS_Store"]` to re-include every `.DS_Store`.

A negated pattern can only re-include something that is still walked, so it cannot
reach into a directory that is itself excluded. `exclude = ["!dist/generated.py"]`
re-includes nothing, because the walk stops at `dist`. Re-include the directory
first: `exclude = ["!**/dist/", "**/dist/**", "!**/dist/generated.py"]`

**Default value**: `null`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.src]
    exclude = [
        "generated",
        "*.proto",
        "tests/fixtures/**",
        "!tests/fixtures/important.py"  # Include this one file
    ]
    ```

=== "ty.toml"

    ```toml
    [src]
    exclude = [
        "generated",
        "*.proto",
        "tests/fixtures/**",
        "!tests/fixtures/important.py"  # Include this one file
    ]
    ```

---

### `exclude-scripts`

Whether to exclude files containing PEP 723 inline script metadata.

ty checks scripts passed explicitly on the command line unless you use `--force-exclude`.

**Default value**: `false`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.src]
    exclude-scripts = true
    ```

=== "ty.toml"

    ```toml
    [src]
    exclude-scripts = true
    ```

---

### `include`

A list of files and directories to check. The `include` option
follows a similar syntax to `.gitignore` but reversed:
Including a file or directory will make it so that it (and its contents)
are type checked.

- `./src/` matches only a directory
- `./src` matches both files and directories
- `src` matches a file or directory named `src`
- `*` matches any (possibly empty) sequence of characters (except `/`).
- `**` matches zero or more path components when it forms a whole component. For example,
  `src/**/test.py` matches both `src/test.py` and `src/unit/test.py`. In `b**`, the stars
  match only within one component. The `**` must end the component, so `**a` is invalid.
  More than two consecutive stars are also invalid.
- `?` matches one UTF-8 byte except `/`. For example, `?.py` matches `a.py`, and
  `??.py` matches `é.py` because `é` takes two bytes.
- A bracket expression matches one byte from a set or range. For example, `[abc]` matches
  `a`, `b`, or `c`, and `[0-9]` matches an ASCII digit. An unclosed bracket is invalid.

Relative patterns start at the project root. `src` matches only `<project_root>/src`,
while `**/src` matches at any depth. A leading `/`, as in `/src`, denotes an absolute path.

`exclude` takes precedence over `include`.

**Default value**: `null`

**Type**: `list[str]`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.src]
    include = [
        "src",
        "tests",
    ]
    ```

=== "ty.toml"

    ```toml
    [src]
    include = [
        "src",
        "tests",
    ]
    ```

---

### `respect-ignore-files`

Whether to automatically exclude files that are ignored by `.ignore`,
`.gitignore`, `.git/info/exclude`, and global `gitignore` files.
Enabled by default.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.src]
    respect-ignore-files = false
    ```

=== "ty.toml"

    ```toml
    [src]
    respect-ignore-files = false
    ```

---

## `terminal`

### `error-on-warning`

Use exit code 1, even if all diagnostics only had `warning` severity.

Defaults to `true`.

**Default value**: `true`

**Type**: `bool`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.terminal]
    # Exit with code 0 if all diagnostics had `warning` severity.
    error-on-warning = false
    ```

=== "ty.toml"

    ```toml
    [terminal]
    # Exit with code 0 if all diagnostics had `warning` severity.
    error-on-warning = false
    ```

---

### `output-format`

The format to use for printing diagnostic messages.

Defaults to `full`.

**Default value**: `full`

**Type**: `full | concise | github | gitlab | junit | sarif`

**Example usage**:

=== "pyproject.toml"

    ```toml
    [tool.ty.terminal]
    output-format = "concise"
    ```

=== "ty.toml"

    ```toml
    [terminal]
    output-format = "concise"
    ```

---

