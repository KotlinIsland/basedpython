# features

the basedpython language reference. each feature has a page covering its syntax,
what is checked, and the python it transpiles to

!!! tip "new here?"

    [getting started](../getting-started.md) installs `by` and walks a `.by`
    file through to running python

features marked *experimental* are off until a project
[turns them on](../configuration.md#experimental-features), and may change or be removed

## python compatibility

some python source means something different in a `.by` file

<div class="by-index" markdown>

- [differences from python](differences-from-python.md): every construct that
    differs

</div>

## runtime compatibility

code the transpiler adds to the python it writes

<div class="by-index" markdown>

- [polyfills](polyfills.md): write modern python, run it on older versions
- [runtime type-soundness checks](soundness.md)
- [basedpython-extensions](basedpython-extensions.md): basedpython's typing features for a
    python module at run time

</div>

## project-level

features that apply to a project rather than to a file

<div class="by-index" markdown>

- [api lockfile (`api.lock`)](api-lock.md)
- [declared dependencies](dependencies.md): imports checked against
    `pyproject.toml`, and a quick fix that declares them
- [editor support](editor.md): postfix templates, completions, inlay hints
    and the outline
- [refactorings](refactorings.md): inline, extract, move and others
- [the intellij plugin](intellij-plugin.md): `.by` support in PyCharm and
    IntelliJ IDEA
- [debugging](debugger.md): breakpoints and stepping at `.by` lines, and `bpd`
- [language injection](language-injection.md): mark which language a string
    contains
- [linting](linter.md): the `BY` rules, and how ruff's own rules read `.by`
    source
- [unused imports](unused-imports.md): report imports that nothing uses, including
    imports of extensions
- [packages without `__init__.by`](packages.md): below `src/`, a directory
    holding a module is a package, and the build writes its `__init__.py`
- [the project server](project-server.md): `by check` reusing the results
    of a running language server
- [the repl](repl.md): an interactive session in basedpython, checked as one
    module
- [native compilation](compilation.md): `by compile` builds native extension
    modules

</div>

## standard library

where basedpython's standard library stubs differ from typeshed's

<div class="by-index" markdown>

- [typeshed improvements](typeshed.md): covariant mapping keys, optional `re`
    groups, precise `functools.cache` and others

</div>

## enhancements that also apply to python

type checking with no new syntax, which applies to `.by` and `.py` files alike

<div class="by-index" markdown>

- [fluid specializations](fluid-specializations.md)
- [sound types](sound-types.md): infer precise types instead of gradual ones
- [modules checked against their stubs](stub-checking.md): a module's body is checked
    against its stub
- [precise unsolved type variables](precise-unsolved-typevars.md): an unsolved type variable is
    `Never`, not `Unknown`
- [precise raising literal operations](precise-raising-literal-operations.md): `1 / 0` is `Never`,
    not `float`
- [lexical return callable type variables](lexical-return-callable-typevars.md): a type variable
    only a returned callable mentions still belongs to the function
- [regex group types](regex-groups.md): a match's groups are typed from its pattern
- [boolean conditions](conditions.md): report a condition that is always true or false, or that
    treats two different values alike
- [refutable unpacking](refutable-unpacking.md): report `a, b = ...` over a value of
    unknown length
- [unused return value](unused-return-value.md): report a call whose result is discarded
- [non-terminating functions](non-terminating-functions.md): report a return type on a
    function that never returns
- [string formatting](string-formatting.md): check format specs, and report values
    with no `__str__` or `__format__` of their own
- [operator dispatch](operator-dispatch.md): check a dunder's operand, which python passes
    whatever its type
- [descriptor overrides](descriptor-overrides.md): report a subclass's `__get__` that changes what
    an attribute typed as its base reads as

</div>

## type system

type syntax, and how types are interpreted

<div class="by-index" markdown>

- [tuple type literals](tuple-types.md)
- [callable arrow syntax](callable.md)
- [callable attributes](callable-attributes.md): a class attribute typed as a callable is never
    turned into a method
- [implicit receivers (`int.() -> str`)](implicit-receivers.md)
- [intersection, union and negation types](type-operators.md): `A & B`, `A or B` and `not T`
- [unsafe unions](unsafe-union.md)
- [`dynamic` type](dynamic.md)
- [explicit gradual types](explicit-gradual.md)
- [type holes (`list[_]`)](type-holes.md)
- [`typeof` keyword](typeof.md)
- [star projections (`X[*]`)](star-projection.md)
- [strict `float` and `complex`](no-number-promotions.md)
- [infinity and nan float literals](float-literals.md)
- [literal type promotion](literal-types.md)
- [template literal types](template-literal-types.md)
- [integer range types (`LiteralRange[start, stop]`)](range-types.md): the bounds of an `int`, from
    `range(...)`, arithmetic and comparisons
- [use-site type modifiers (`literal T`, `final T`)](type-modifiers.md)
- [symbolic operations in types](symbolic-type-ops.md)
- [match types](match-types.md)
- [`type def` type functions](type-def.md)
- [typed dict literals](typed-dict-literal.md)
- [anonymous named tuple types](anonymous-named-tuple.md)
- [inline protocol types](inline-protocol.md)
- [optional types (`T?`)](optional-types.md)
- [automatic forward references](forward-references.md)
- [implicit typing imports](implicit-typing.md)
- [typed lambda](typed-lambda.md)
- [implicit overload stubs](overloads.md)
- [type narrowing predicates](type-is.md)

</div>

## generics

type parameters, their bounds and variance, and their values at runtime

<div class="by-index" markdown>

- [generics](generics.md)
- [`some` parameters](some-parameters.md)
- [type parameter constraints](type-constraints.md): `T in (int, str)`
- [type parameter bound ranges](bound-ranges.md)
- [bounds on a variadic pack](pack-bounds.md)
- [attribute types (`T.a`)](attribute-types.md)
- [`TypedDict` and `Self` in type parameters](typeddict-self-bounds.md)
- [keyword-variadic packs](keyword-variadic.md)
- [type parameter separators](type-param-separators.md)
- [variance](variance.md)
- [safe variance](safe-variance.md)
- [overlapping](overlapping.md)
- [explicit generic call sites](generic-calls.md)
- [defaults that initialise type parameters](parameter-defaults.md)
- [types at runtime](types-at-runtime.md): recorded type arguments, `x is Box[int]`, and type
    parameters used as values

</div>

## declarations

the forms a class, function or binding can take

<div class="by-index" markdown>

- [modifiers](modifiers.md)
- [visibility](visibility.md): `private` and `protected`
- [block scoping](block-scoping.md)
- [based enums (`enum class`)](enums.md)
- [sealed classes](sealed-classes.md)
- [module api enforcement (`implements`)](module-api.md) *experimental*
- [init method shorthand](init-method.md)
- [required init](required-init.md)
- [properties](properties.md)
- [empty declarations](empty-declarations.md)
- [main function](main-function.md)
- [build stamps](build-stamps.md) *experimental*
- [`sentinel` declarations](sentinel.md)
- [decorator keyword](decorator-keyword.md)
- [decorated function parameters](decorated-parameters.md)
- [decorating anything](decorate-anything.md)
- [inherited parameter types](inherited-parameter-types.md)
- [inherited default values](inherited-defaults.md)
- [inferred base type arguments](inferred-base-arguments.md)

</div>

## expressions and statements

syntax inside a function body

<div class="by-index" markdown>

- [context-sensitive resolution](context-sensitive-resolution.md): `a: Color = Red`
- [type tests and identity (`is` / `===` / `!==`)](identity-swap.md)
- [optional chaining (`?.`)](optional-chaining.md)
- [none-coalesce operator (`??`)](none-coalesce.md)
- [postfix await (`.await`)](await-attribute.md)
- [casts (`cast` / `cast!` / `cast?`)](cast.md)
- [`super` keyword](super.md)
- [tuple member access (`expr.N`)](tuple-index.md)
- [keyword arguments in subscripts](kw-subscript.md)
- [flexible keyword argument names](flexible-keyword-names.md): `f(a.b=1, "x-y"=2)`
- [destructuring](destructuring.md): `let`, and patterns in every binding position
- [destructuring with `if let`](if-let.md)
- [starred wildcards in class patterns](class-pattern-star.md): `case A(x, *_, y)`
- [statement expressions](statement-expressions.md)
- [anonymous functions](anonymous-functions.md): `let f = def (x: int) -> int:`
- [trailing lambda blocks](trailing-lambdas.md)
- [unpack syntax](unpack-syntax.md)
- [mutable default arguments](mutable-defaults.md)
- [unique loop bindings](unique-loop-bindings.md): a closure captures the value of its own iteration
- [dedented triple-quoted strings](dedent-strings.md)
- [custom string tags](string-tags.md)
- [strings and characters](character.md): grapheme-aware `str` api
- [repeated `_` parameters](repeated-underscore.md)
- [lazy imports](lazy-imports.md)
- [module exports](export-imports.md): the generated `__all__`, `from x export y` and
    `from x export *`
- [static resources](static-resources.md): `import "data/config.yaml" as config`
- [extensions](extensions.md): add members to an existing type, and declare that
    it conforms to an existing protocol
- [conversions (`__from__` / `__into__` / `__of__`)](conversions.md): also covers
    passing a callable that returns a value where one returning `None` is expected
- [frozen container displays](frozen-displays.md): `{1}` for a `frozenset`
- [context parameters](context-parameters.md)
- [call sites (`CallSite`)](call-sites.md): a `context` parameter filled with where the
    call is written, for reporting the caller's line or keying state by the call
- [local lifetimes (`local` / `once`)](local-lifetimes.md)
- [exception tracking (`raises`)](exceptions.md)

</div>

## formatting

how the formatter lays basedpython out

<div class="by-index" markdown>

- [assignment alignment](assignment-alignment.md): line up the `=` of consecutive assignments

</div>
