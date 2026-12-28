# the language server's protocol for editors

how an editor plugin talks to the `by` language server: the requests, capabilities and message formats beyond the language server protocol

## which dialect a document is

a document is basedpython or python by its path's extension, whatever the uri's
scheme: `untitled:console-1.by` and `vscode-vfs://github/app/main.by` are
basedpython, as `app/main.by` is, and `untitled:script.py` is python. a path
with no extension that says — an editor's `untitled:Untitled-1` — is the
language the editor opened it in: `basedpython` (or `by`) is basedpython, and
`python` is python

## postfix templates

writing `.` after an expression offers a set of templates that rewrite the
whole expression rather than reading as attribute access. accepting `.print`
on `xs` replaces `xs.print` with `print(xs)`:

```by
xs.print        # → print(xs)
```

| template                            | rewrites `x` into                                     | offered for               |
| ----------------------------------- | ----------------------------------------------------- | ------------------------- |
| `.print`                            | `print(x)`                                            |                           |
| `.not`                              | `not x`                                               |                           |
| `.type` `.repr` `.str` `.len`       | `type(x)`, `repr(x)`, `str(x)`, `len(x)`              | `.len`: what has a length |
| `.list` `.set` `.tuple` `.dict`     | `list(x)`, `set(x)`, `tuple(x)`, `dict(x)`            |                           |
| `.isinstance`                       | `isinstance(x, object)`                               |                           |
| `.par`                              | `(x)`                                                 |                           |
| `.compl` `.comps` `.compg` `.compd` | a list, set, generator or dict comprehension over `x` | what can be iterated      |
| `.return` `.raise` `.yield`         | `return x`, `raise x`, `yield x`                      |                           |
| `.if` `.while`                      | an `if` or a `while` on `x`                           |                           |
| `.ifn` `.ifnn`                      | `if x is None:`, `if x is not None:`                  | what may be `None`        |
| `.with`                             | `with x as name:`                                     | a context manager         |
| `.for` `.iter`                      | a `for` loop over `x`                                 | what can be iterated      |
| `.fore` `.itere` `.enum`            | `for index, item in enumerate(x):`                    | what can be iterated      |
| `.match`                            | a `match`                                             |                           |
| `.let` `.var`                       | a binding                                             |                           |

these are PyCharm's python templates, under its names, less `cast` and
`main`. one that needs something of `x` is offered only where `x`'s type has
it, and on an expression whose type says nothing, any. the templates from
`.return` down are statements, so they are only offered where the expression is
the whole statement — `f(xs.print)` offers `.print` but not `.for`. the ones
that open a suite or need a name to bind place the cursor for you, when your
editor supports snippets

each is a completion labelled with its name, `for`, and the detail `postfix`,
whose `textEdit` replaces the whole `x.for` and whose `filterText` is that text

a statement that opens a suite continues on a line indented one level past the
line it is written on. an editor indents each new line of a completion as the
line it is accepted on, so the text says only the one level; an editor whose
client says it inserts a completion's text as it is
(`completion.insertTextMode: asIs`) gets the line's own indentation written in
too, and one that can be told per completion is told
(`insertTextMode: adjustIndentation`)

`.let` and `.var` spell basedpython bindings; the rest are valid python and are
offered in `.py` files too

set `ty.completions.postfixTemplates` to `false` (or
`completions.postfixTemplates` in the initialization options, for a client that
does not answer `workspace/configuration` with it) to be offered none of them.
`.await` is not a template but syntax, and is offered either way

## completions

every completion carries a `textEdit` saying what it replaces: what is typed of
the name before the cursor, `car` in `f"{car`, all of a string literal before
the cursor, `slow-mo` in `"slow-mo`, and more where a completion stands for more,
as a postfix template does for the expression it rewrites. so an editor never
works out the range from its own idea of a word, which inside an f-string is the
whole string token, against which nothing would match. what is typed is matched
against the name, so a completion labelled with more than its name carries the
name as its `filterText`: `inspect.walktree`, which `completions.importStyle`
`module` writes, matches `walktre`

### smart completion

an editor's smart, type-matching completion asks `by/smartCompletion`, which
takes what `textDocument/completion` takes and answers a completion list of the
same items, kept to those that fit the type the position expects: an argument
expects its parameter's type, a `return` what its function declares it returns,
the value of a declared assignment the declared type, and a `case` pattern the
subject's. a value fits when its type is assignable to the expected one, and a
class or a function when calling it makes such a value, so on `draw(` for a
`draw(shape: Shape)` the list is the variables holding a `Shape`, `Shape` and
its subclasses, and the functions returning one. a completion of type `Any` or
`Unknown`, a function that never returns and a keyword argument's name fit
nothing for certain, and nothing is imported. of nested positions the innermost
decides: in `x: int = len(` it is `len`'s parameter. the answer is `null` where
the position expects no type the source states, or `Any`

### unimported names

a name the file has not imported is offered for import only when what you have
typed starts where one of its words does — at its start, after a `_`, a `.` or
any other character that is not a letter or a digit, at an upper-case letter that
follows a lower-case one, at the last of a run of capitals that a lower-case letter
follows (`set` offers `HTTPServer`), or at a letter that follows a digit (`sum`
offers `md5sum`) — and the rest follows in order. `ret` offers `reveal_type` and `NoReturn` to import, but not
`secrets` or `urlretrieve`, which merely contain the letters, and which would
otherwise crowd out `return` and the names in scope

a name the file has not imported still completes past the dot. `Asdf.` offers
the members of the `Asdf` an import would bind, and accepting one writes that
import:

```py
from mod import Asdf

Asdf.name
```

a module reads the same way — `mod.` offers what `import mod` reaches — and a
longer chain follows every step, so `mod.Asdf.` lands on those same members. a
package's submodules are among what it offers, and a submodule is imported from
its package, since `import pkg.sub` binds `pkg` rather than the `sub` the file
wrote:

```py
from pkg import sub

sub.Asdf
```

a name that two modules each define of their own is two offers, one per module,
each carrying its own import. one class that several modules re-export is a
single offer, since the copies would differ only by an import you cannot see

a name the file already binds means what the file says it means and gets
nothing, and a chain that starts from anything but a name — `Asdf().` — has no
name for an import to bind. as with any auto-import, the name has to be one you
have begun to write: a bare `mod.` in a file that never imported `mod` offers
nothing, because every symbol spelled `mod` anywhere would qualify

like the aliases above, these are auto-imports, and turning off
`ty.completions.autoImport` turns them off too

how an auto-import brings in a name from a module the file imports nothing from yet
is `ty.completions.importStyle` (`completions.importStyle` in the initialization
options): `"from"`, the default, writes `from inspect import walktree` and
completes `walktree`; `"module"` writes `import inspect` and completes
`inspect.walktree`. a module the file already imports is imported from the way the
file does it, whichever is set — a name from a module imported with `import` is
written through it, and one from a module with a `from ... import` is added to that
statement. how imports are sorted, grouped and split is not an editor setting: it
is the project's isort configuration, which `by lint` reads and fixes

an import any of these write — a completion's, an unresolved name's quick fix's, a
pasted name's, an inlay hint's, or that of a quick fix the type checker offers with a
diagnostic, such as the `typing` import of `reveal_type` — goes where `by lint --select I --fix` would put
it, so adding one never leaves the block unsorted. it joins its section of the file's first block of
imports (future, standard library, third party, first party, local, or the
sections the configuration defines) in the order isort sorts that section, with a
blank line around a section the block did not have yet, and a member added to an
existing `from` import is listed where isort orders the members. a new statement,
and a `from` import a new member makes too long, is wrapped to the line length as
isort wraps it, a section new to the block gets the heading `import-heading`
configures for it, and two members of a module the file does not import yet become
one `from` import:

```py
import json
import sys
from collections import OrderedDict

import attr
```

`math` is imported between `json` and `sys`, `Path` below the `collections`
import, `defaultdict` as `from collections import OrderedDict, defaultdict`, and
`attrs` below `attr`. the configuration is the one `by lint` uses for the file, so
`force-sort-within-sections`, `from-first`, `known-first-party`, `section-order`,
`no-lines-before`, `lines-between-types`, `force-single-line` and the rest apply
as they do there. the import has to run before the name it binds is used, so a
file whose imports all come after that point, or that has none, still gets it at
the top, below a docstring and any `from __future__` import, followed by the blank
lines isort writes after a block. `by lint` sorts each cell
of a notebook on its own, so in a notebook the block an import joins, and the top it
otherwise goes at, are those of the cell the name is used in

### callables

accepting a completion for anything callable writes its parentheses and leaves
the caret between them, ready for the first argument — or after them, when the
callable takes no arguments at all, as `cart.total()` does for
`def total(self) -> int`. one whose parameters are all optional still leaves the
caret inside. set `ty.completions.completeFunctionParentheses` to `false` (or
`completions.completeFunctionParentheses` in the initialization options, for a
client that does not answer `workspace/configuration` with it) to insert the
bare name instead

## inlay hints

each kind of hint can be turned off on its own through the
`ty.inlayHints.<name>` setting your editor passes to the server. all default to
on

| setting                      | shows                                                                                         |
| ---------------------------- | --------------------------------------------------------------------------------------------- |
| `variableTypes`              | the type of a variable the source does not annotate                                           |
| `callArgumentNames`          | the parameter each positional argument fills                                                  |
| `parametrizeArgumentNames`   | the name a pytest `parametrize` mark passes each value by                                     |
| `inferredRaises`             | the [exception set](../basedpython/features/exceptions.md) of an undeclared `def`             |
| `inferredVariance`           | the [variance](../basedpython/features/variance.md) inferred for a type parameter             |
| `inferredReification`        | `reified` on a parameter the body reifies                                                     |
| `inferredOverride`           | `override` on a method that overrides without saying so                                       |
| `inferredReads`              | the observables a `def` reads while composing (basedpython-ui)                                |
| `parameterStability`         | `unstable` on a composable parameter the runtime cannot compare                               |
| `derivedDependencies`        | what a `derived(...)` computation depends on                                                  |
| `inferredInvalidations`      | the composables and `derived` values a state write re-runs                                    |
| `callTypeArguments`          | the type arguments inferred for a generic call                                                |
| `typeArgumentNames`          | the parameter a positional type argument fills                                                |
| `numericPromotions`          | the arms numeric promotion adds to `float` and `complex`                                      |
| `revealedTypes`              | what a `reveal_type` call reveals, and what it narrowed                                       |
| `implicitParameters`         | a [trailing lambda](../basedpython/features/trailing-lambdas.md)'s `it`                       |
| `implicitSelf`               | the `self` an [`init(...)`](../basedpython/features/init-method.md) binds                     |
| `lambdaParameterTypes`       | the type of an unannotated `lambda` parameter                                                 |
| `inheritedParameterTypes`    | the type a parameter takes from the method it overrides                                       |
| `inheritedParameterDefaults` | the [default](../basedpython/features/inherited-defaults.md) it takes from that method        |
| `returnTypes`                | the return type of a `def` that leaves it out                                                 |
| `inferredParameterTypes`     | the `some` bound an unannotated parameter takes from its body                                 |
| `fixtureParameterTypes`      | the type of what pytest passes a parameter: a fixture's or the values of a `parametrize` mark |
| `inferredBaseTypeArguments`  | the type arguments a generic base takes from its overrides                                    |
| `propertyTypes`              | the type a [property](../basedpython/features/properties.md) leaves to its accessors          |
| `implicitArguments`          | the [context arguments](../basedpython/features/context-parameters.md) a call fills           |
| `enumValues`                 | the value an [enum](../basedpython/features/enums.md) member takes implicitly                 |
| `stubTypes`                  | an annotation or bases the module's stub declares and it lacks                                |
| `stubOnlyMembers`            | a member only the stub declares, drawn as lines of their own                                  |
| `templateBindingTypes`       | a django template `{% for %}` binding's element type                                          |
| `resolvedTemplates`          | the file a django `{% extends %}` name resolves to                                            |

every hint also carries its setting's name as `data.kind` —
`{"kind": "revealedTypes"}` — so an editor can show each kind in its own way,
or only while a key is held, without telling kinds apart by their text. lsp's
own `kind` is only `Type` or `Parameter`, and a revealed `list[int]` and a
call's `[int]` differ by a bracket

a `stubOnlyMembers` hint is not drawn inline but as whole lines of its own,
which its `data` says with a placement beside the kind —
`{"kind": "stubOnlyMembers", "placement": "below"}` — the side of the line
holding the hint's position the lines go on. its label is the member as the
stub writes it, every line indented as it would be written there

a hint is shown or hidden by its own setting alone, but one setting also
changes what other hints say: in a `.by` file, `typeArgumentNames` names the
type arguments of the types that `variableTypes` and `callTypeArguments` hints
show, so `x = identity({"a": 1})` is hinted `: dict[Key=str, Value=int]` with it
on and `: dict[str, int]` with it off

### keeping a hand-aligned block aligned

a hint takes up room. drawn after the name, it pushes the rest of the line along
and a column of `=` the author lined up by hand stops being one:

```by
let a     = [1, 2]      # let a: list[int]     = [1, 2]
let basdf = 1           # unchanged: a hint for a bare literal is suppressed
```

the editor cannot repair that by narrowing the hint, because the padding the
author wrote can be narrower than the hint that displaced it. restoring the
column means widening the other lines too, and `basdf` is the line that has to
move — the line with no hint to hang the answer off. so the server answers which
lines were meant to be read together, with `by/alignmentGroups`:

```json
{
  "textDocument": { "uri": "file:///src/main.by" },
  "range": {
    "start": { "line": 0, "character": 0 },
    "end": { "line": 1, "character": 13 }
  },
  "tabSize": 4
}
```

`tabSize` is required. whether two `=` share a column depends on it as soon as a
tab comes before either, and it is the client's setting rather than anything the
source says, so there is no value the server could assume

the reply is the blocks whose lines the range reaches. `gapStart` is where the
padding before the `=` begins and `gapEnd` is the `=` itself, so the difference
between them is the room the author left:

```json
[
  {
    "members": [
      {
        "gapStart": { "line": 0, "character": 5 },
        "gapEnd": { "line": 0, "character": 10 },
        "gapStartColumn": 5,
        "gapEndColumn": 10
      },
      {
        "gapStart": { "line": 1, "character": 9 },
        "gapEnd": { "line": 1, "character": 10 },
        "gapStartColumn": 9,
        "gapEndColumn": 10
      }
    ]
  }
]
```

`gapStart` and `gapEnd` are positions, counted in the negotiated encoding's code
units. `gapStartColumn` and `gapEndColumn` are display columns, counted the way a
fixed-width editor lays the line out — a wide character takes two, a combining
mark none, and a tab reaches the next multiple of `tabSize`. those are the
numbers the grouping itself was decided by, and the ones to lay hints out in

a block is a run of assignments that are siblings in one suite, unseparated by a
blank line, already sharing a column, and padded — at least one of them written
with two or more spaces before its `=`. that last condition is what keeps
ordinary code out: `x = 1` over `y = 2` shares a column only because the names
are the same length, and padding those apart would be injecting space the author
never wrote

how wide anything ends up is the editor's to decide, because only the editor
knows which hints are on screen at a given instant — a kind can be switched off,
and push-to-hint draws a hint only while a key is held. what displaces a line is
every hint drawn on it at or before `gapEnd` added together, which is more than
one hint when the line unpacks: `a, b = 1, 2` is hinted after `a` and again
after `b`

a block is reported whole even when the range reaches only one of its lines,
since the column is sized against every line at once

## outline

a [property](../basedpython/features/properties.md) is one member in the source, so it is one entry in
the outline — not the getter, backing field and setter it lowers into. enum
variants and an extension's methods appear under their declarations

an attribute a method assigns on its receiver, `self.radius = radius`, is a
field of the class, listed after the members the class body declares. the first
assignment is its declaration, and a name the class body declares already is not
listed again

a `def` decorated `@property`, `@cached_property` or `@functools.cached_property`
is a property, and its `@diameter.setter` or `@diameter.deleter` is the same
property given another accessor, not a second member. each document symbol's
`detail` is what the source writes beside the name, on one line and printed
from the syntax tree rather than copied from the source: a function's
parameters and return annotation, `(self, radius: float) -> None`, and a class's
bases, `(Shape)`

### inherited members

a structure view that shows a class's inherited members asks
`by/documentInheritedMembers` with the document, once for all its classes. the
answer is every class of the outline, nested ones too, in source order, each by
the `selectionRange` of its name and with the `members` it inherits: what each
class of its method resolution order declares, as that class's outline has it,
attributes a method assigns on `self` among them, from the first class to
declare the name, and none the class declares itself. `object`'s are there,
last. each member is a document symbol of its superclass's file, with its
`name`, `kind`, `detail` (absent where the symbol has none), `range` and
`selectionRange`, the `uri` of that file, and the superclass as `containerName`
and its module as `containerModule`, absent for a superclass in a file no module
is imported from:

```json
[
  {
    "selectionRange": { "start": { "line": 27, "character": 6 }, "end": { "line": 27, "character": 12 } },
    "members": [
      {
        "name": "describe", "kind": 6, "detail": "(self) -> str",
        "containerName": "Shape", "containerModule": "shapes.base",
        "uri": "file:///src/shapes/base.by",
        "range": { "start": { "line": 23, "character": 4 }, "end": { "line": 24, "character": 57 } },
        "selectionRange": { "start": { "line": 23, "character": 8 }, "end": { "line": 23, "character": 16 } }
      }
    ]
  }
]
```

the answer depends on every file the classes inherit from, and the server
announces no change to it: a client asks again after any document of the
workspace changes. it is `null` for a notebook and a template

## workspace symbols

`workspace/symbol` gives each python symbol the module and the classes it is
declared in as its `containerName`, `shapes.base.Circle` for the method `area`
of `Circle`, so that the three `area`s of a class hierarchy can be told apart.
the attributes a method assigns on `self` are found as fields of their class

a query with dots in it is a qualified name. its last part is matched against
the symbol's name and the parts before it against what the symbol is declared
in: `Shape.describe` finds `describe` in the class `Shape`, and `base.Sq` the
class `Square` of the module `shapes.base`. every part matches the way a whole
query does, as a subsequence of its letters. the last part before the name
matches what the symbol is directly in, and each part before that something
further out. a name with dots of its own, like a template's `base.html`, takes as
many of the query's parts as it has

## folding

`textDocument/foldingRange` gives every range a kind saying what it folds, so
that an editor can fold some kinds from the start, and the text to show in its
place when that says more than an ellipsis. the kinds LSP defines go to every
client; the others are basedpython's own, and go to a client that lists them in
`textDocument.foldingRange.foldingRangeKind.valueSet`

| kind         | folds                                                                     | folded to                    |
| ------------ | ------------------------------------------------------------------------- | ---------------------------- |
| `imports`    | a run of imports                                                          | `import ...`                 |
| `region`     | `# region <name>` through its `# endregion`                               | the name                     |
| `comment`    | a run of comments on lines of their own                                   |                              |
| `docstring`  | a module's, class's or function's docstring                               | `"""Its first line..."""`    |
| `function`   | a function's body, and its signature when that spans lines                |                              |
| `class`      | a class's body                                                            |                              |
| `string`     | any other string literal spanning lines                                   | `"""..."""`, with its prefix |
| `collection` | the inside of a list, tuple, set or dict display, or of a comprehension   |                              |
| `annotation` | a parameter's or variable's annotation, or what a `def` returns or raises |                              |

a client that does not list a kind of basedpython's own is told a docstring is a
`comment`, and is told no kind for the others. an annotation is the one range
that can lie on a single line: it is sent only to a client that lists the
`annotation` kind and does not set `lineFoldingOnly`, and not when it begins on the
line a block fold starts on, where it would put a second fold on that line. the text to fold to is sent
to a client that sets `foldingRange.collapsedText`. other blocks — an `if`, a
loop, a `with`, a `try` — and the arguments of a call fold with no kind

## refactorings

the server offers refactorings as code actions. each is worked out from what the
checker reads the file to mean, not from its text: inlining `x` replaces the reads
of that variable, never a same-named parameter of another function, an attribute
`obj.x` or a keyword argument `f(x=1)`

a refactoring either keeps the program meaning what it meant or is refused, and a
refusal says why. an editor that asks for refactorings explicitly shows the reason;
one that asks while the caret moves is only offered what applies

| refactoring             | kind                                   | offered on                           |
| ----------------------- | -------------------------------------- | ------------------------------------ |
| inline variable         | `refactor.inline.variable`             | a variable assigned once             |
| extract variable        | `refactor.extract.variable`            | a selected expression                |
| introduce constant      | `refactor.extract.constant`            | a selected expression of literals    |
| introduce parameter     | `refactor.extract.parameter`           | an expression of literals in a `def` |
| introduce attribute     | `refactor.extract.field`               | a selected expression in a method    |
| extract function        | `refactor.extract.function`            | selected statements                  |
| add return annotation   | `refactor.rewrite.returnAnnotation`    | a `def` header with no `->`          |
| convert to data class   | `refactor.rewrite.toDataClass`         | a class header                       |
| convert from data class | `refactor.rewrite.fromDataClass`       | a `data class` header                |
| put on separate lines   | `refactor.rewrite.splitList`           | a list not yet one element a line    |
| put on one line         | `refactor.rewrite.joinList`            | a list spread over several lines     |
| invert `if` condition   | `refactor.rewrite.invertIf`            | an `if` with an `else`               |
| apply De Morgan's law   | `refactor.rewrite.deMorgan`            | an `and` or an `or`                  |
| convert quotes          | `refactor.rewrite.flipQuotes`          | a string or bytes literal            |
| loop to comprehension   | `refactor.rewrite.loopToComprehension` | a loop filling an empty collection   |
| invert boolean          | `refactor.rewrite.invertBoolean`       | a boolean variable, parameter, `def` |

an extraction makes up a name, which its user will want to choose. once its
action is resolved, its `data` says where the name is: `rename`, a `uri` and a
`range` in the document as the action's edit leaves it, at the place the
rewritten code uses the name, where the selection was. an editor applies the
edit and starts renaming there, as TypeScript's refactorings hand over a
rename location:

```json
{ "data": { "rename": { "uri": "file:///src/shapes.by", "range": { "start": { "line": 13, "character": 21 }, "end": { "line": 13, "character": 30 } } } } }
```

inverting a boolean gives a variable, a parameter or a function the opposite
meaning under a name that says so, and keeps every use meaning what it meant, as
PyCharm's *Invert Boolean* does for a `.py`. it is offered on a variable assigned
`True` or `False`, a parameter defaulting to one, and a `def` declared `-> bool`,
asked about on the declaration or, for a variable, on any use in its file. it
reads every module of the project to answer, so a client asking as the caret
moves, with the trigger kind `Automatic`, is not offered it. the new name is
`not_` before the old one, or the old one without its `not_`, and is the made-up
name its `data` hands back for renaming:

```by
ready = True            # not_ready = False
if ready and x:         # if not not_ready and x:
    ready = check()     #     not_ready = not check()
print(not ready)        # print(not_ready)
```

every read is negated, or loses its `not`; every value it is given is negated,
a `True` or a `False` by flipping it; a parameter's default and the values calls
pass it by keyword are negated; a function returns the negation of each value
and each call of it is negated. its uses in other modules are rewritten too, and
an import of it is only renamed. it is refused where a use could not be kept
meaning the same: a binding that is not an assignment of a value of its own (an
unpacking, an augmented assignment, a loop's target), a value that is not a
`bool`, whose negation keeps its truth and loses the value, a write to an
attribute, an attribute of a class, a method or a method's parameter, whose
overrides would have to change with it, a parameter some call may pass by
position or by unpacking, a function used other than by calling it, an `async`
function, whose call is a coroutine, a function defined more than once, each
with returns and parameters of its own, a function with a `return` of no value
or a `yield`, an import under another name, whose reads are no use of the name,
one use inside another, and a rewrite that would lose a comment

inlining is offered on the variable's assignment and on any of its reads alike, and
replaces every read either way. the value is parenthesised only where python
would read it otherwise: inlining `square = radius ** 2` into `math.pi * square`
writes `math.pi * radius ** 2`, and `x = a - b` into `c - x` writes
`c - (a - b)`

moving an expression can change when it runs, so that is what most refusals are
about. a value made of names and literals, and of python's own operators over
builtin numbers and strings — `'hello ' + name` of a `str` — is the same value
wherever it is evaluated, and is inlined into every read. any other value is only
inlined into a single read in the very next
statement, with nothing that could observe the move evaluated before it; an
expression is only extracted above its statement when it runs exactly once each
time the statement does — not in a loop condition, a conditional branch, a lambda
or after a call

```by
while queue.pending():  # extracting `queue.pending()` is refused: it runs every iteration
    queue.pop()
```

what could observe the move is asked of the checker rather than read off the
spelling. an operator of python's own over builtin numbers and strings — `+`, `-`
and `*` over numbers python does not convert to compute them, `+` joining strings,
the bitwise operators over integers, comparisons — runs no code of the program's
and cannot raise, and nor does reading a module's attribute. an operand counts as
a builtin number or string only where the checker knows it is exactly one: a
literal, a `final` type such as `final int`, or a `bool`. a plain `int` or `str`
may be an instance of a subclass, whose operators are the program's own, so a
declared `int` is not enough. so in `scale * math.pi * radius ** 2` the power can
be extracted where `scale` is a `final float` in a `.by` file. in python a `float`
also admits an `int`, and an `int` meeting a `float` or a `complex` is not taken
to be quiet, since one too large for it raises `OverflowError` (`10**400 + 0.5`);
nor is repeating a string, which raises it for a count too large for an index.
reading an attribute of an instance is not taken to be quiet, since it may be a
property; nor are `/`, `//`, `%` and `**`, which raise for some operands

a selection may be a run of operands that python groups otherwise: `a + b + c` is
`(a + b) + c`, so `b + c` is no expression of it, and extracting it evaluates
`a + (b + c)`. that is offered when the operator is associative over what the
operands are — `+`, `*` and the bitwise operators over integers, `+` over strings
or over byte strings — and not over floats, which round differently grouped the
other way

with nothing selected, a client that asks for `refactor.extract` kinds explicitly
(`triggerKind: Invoked` and `only` given) is offered an extraction for each
expression around the caret, innermost first, the same expressions
[type info](#type-info) lists less a bare name. each action's title names the
expression — `` Extract variable `value` from `len(items) + 1` `` — and its
`data.range` is the expression's range, for an editor that lets its user pick one
and highlights it; when none can be extracted, the innermost one's refusal is the
answer. a client asking as the caret moves is offered no extraction at a caret

adding a return annotation writes the return type the checker infers, importing
what it names. it is refused when that type is partly `Unknown` — `x + y` of two
unannotated parameters — since `Unknown` is no type a program can name, and the
rest of the union would claim more than the body says. an inlay hint's
double-click edit follows the same rule

introducing a parameter adds `name=expression` to the parameters of the function
the expression is in — last, or before a `**` parameter — and reads the parameter
where the expression was, so every call goes on passing what it passed. a default
is evaluated once, when the `def` runs, so this is offered only for what a constant
can be made of

introducing an attribute assigns `self.name = expression` above the statement in the
method and reads `self.name` where the expression was, by whatever name the method's
first parameter has. the name is one the class does not already have, its own or
inherited, and it is refused where an instance takes no new attribute: a class with
`__slots__` in its MRO, a frozen data class, an enum, a named tuple, a protocol or a
`TypedDict`, and in a class method or a static method — `__new__`,
`__init_subclass__` and `__class_getitem__` included — or a decorated method,
whose first parameter need not be the instance

extracting statements from a method makes a method of the same class, called
through the receiver. what the statements read from the function becomes a
parameter, and what they assign that is read afterwards is returned

a constant goes further than a variable: it is bound at the top of the module, so
it is evaluated as the module loads whether or not the expression would have been
evaluated at all. only an expression made of literals that cannot raise is
hoisted, and whether an operation over literals raises is asked of the checker
rather than read off its spelling — `60 * 60 * 24` is offered because ty folds it
to `86400`, while `1 / 0` and `1 + "a"` are not offered at all

a client that can resolve a code action's edit gets the action without one, and the
edit is computed when the action is chosen — against the document version it was
offered for, and refused as content modified if the document changed since. this
defers sending the edit, not working it out: whether a refactoring applies is
decided by working out the rewrite, so the actions a `textDocument/codeAction`
reply offers have each been computed to answer it. send `only` to narrow that —
a request that does not ask for `refactor` kinds does no refactoring work at all

inverting an `if` negates its condition and swaps its body with its `else`'s. a
negation takes off a `not`, swaps `and` and `or` by De Morgan's law, and flips a
comparison's operator only where that means the same: `is`, `is not`, `in` and
`not in` always, `==` and `!=` between python's own numbers, strings and bytes, and
the orderings between its integers, strings or bytes — `not x > 1` is not
`x <= 1` for a float that is `nan`, so a float's comparison is written
`not (x > 1)`. inverting an `if` and De Morgan's law are refused where a comment
in the condition would be lost. De Morgan's law rewrites `not (a or b)` as `not a and not b`, and
`a and b` as `not (not a or not b)` where only the truth of it is read — an `if`, a
`while`, an `assert` or a `not` — or where it is a `bool` already, since `a and b`
otherwise evaluates to `a` or `b`. converting a string's quotes escapes the new
quote where it appears and unescapes the old one, and is refused for a raw string
holding the new quote, which cannot be escaped. a loop that only adds to a
collection made empty right above it — a list's `append`, a set's `add`, a dict's
item assignment, under at most one `if` — becomes a comprehension, refused where
the loop's variable is read anywhere outside the loop that the loop's binding may
reach — above it on a later round, in a function, or as `del` (a comprehension
leaves it unbound) — or is declared `global` or `nonlocal`, where the loop reads
what it builds, where a function that reads the collection may be called while the
loop builds it, where it has an `else`, in a class body, where it adds what a
`yield` evaluates to or assigns its variable or its iterable with a walrus, which
python does not allow in a comprehension, where it has a comment the comprehension
would not keep, where it calls `super()` without arguments before python 3.12, and
for a dict whose key and value could both have effects, which a comprehension
evaluates in the other order

putting a list on separate lines, or on one, rewrites the innermost list with
brackets of its own around the caret — a call's arguments, a definition's
parameters, a display's elements — and only the text between its elements. an
element is a node of the parse, so a lambda among the arguments keeps its commas.
a split list ends with a comma, which tells a formatter it is meant to stay split,
and a joined one loses it unless it is a tuple of one. a list with a comment in it
is refused, since joining would put what follows the comment inside it

### moving a definition

a module's top-level function, class or variable moves to another module of the
project with `by/moveSymbol`, which a code action could not be: the user picks the
target. the definition is cut with its decorators and the comments directly above
it and appended to the target, and what it reads from its old module comes with
it — an import it uses is written in the target too, and dropped from the old module
when nothing else there uses it and no other module imports it from there, and another of the old module's names is imported
from there:

```py
# shapes/util.py                       # shapes/geometry.py, after moving `area`
import math                            import math

RATE = 2                               from shapes.util import RATE

def area(r):                           def area(r):
    return math.pi * r * r * RATE          return math.pi * r * r * RATE
```

every reference in the project follows it: `from shapes.util import area` imports
it from `shapes.geometry` (or, among other names, loses it to a new import),
`shapes.util.area` reads `shapes.geometry.area` with `import shapes.geometry` added,
a module that reached it through `from shapes.util import *` imports it by name, an
`__all__` that listed it moves it, and the old module imports it back when it still
uses it. each import added goes where the project's isort configuration sorts it

the move is refused, with the reason, when the program would not run as before:

- the definition reads a name private to its module, `_SECRET`, which nothing
    outside the module is meant to import — make it public, or move it too
- the two modules would import each other, which python cannot load: the old module
    still uses the definition and the definition reads the old module's names, or the
    target imports the old module already
- the target binds the name already, or binds a name the definition reads to
    something else
- the name is bound more than once in its module
- the definition assigns a name of its module through `global`, which would name
    the target's once moved
- the definition reads a name its module binds more than once, which an import
    would see only as it was when imported
- the definition reads an attribute of its module object, `__name__` or
    `__file__`, which would be the target's
- the definition reads a builtin the target binds to something else
- the modules are not the same kind of file: basedpython does not move into python,
    nor python into basedpython, which reads it differently

`by/prepareMoveSymbol` takes `textDocument` and `position` — in a top-level
definition's name, in a reference to one, or anywhere else in a top-level
definition, its body included, which is then the one moved — and answers `{name, kind, module, uri, range}`: the name, `function`, `class` or `variable`, the dotted name of the module
it is defined in, and its name's range in the file `uri`, which need not be the
document asked about; `null` where there is nothing to move. `by/moveSymbol` takes
the same and `target`, the URI of an existing `.py` or `.by` file of the project,
and answers `{edit, warnings}`, a
`WorkspaceEdit` of `changes` to every file the move changes and the references it
left as they were, each with its file and line, or `{refused, warnings}`, the reason
nothing is moved. two edits at one position of a file apply in the order listed

an editor moving into a new module creates it first and reports it with the
protocol's `workspace/didCreateFiles`, which the server registers for every
`.py`, `.pyi`, `.by` and `.byi` file and every folder, before it asks: the server
answers from the file system as it last read it, so without the notification a
module made where it had found nothing is refused as a file that does not exist.
`workspace/didChangeWatchedFiles` reporting it `Created` does the same

### pulling members up and pushing them down

a class's members — a method, with the accessors or overloads that share its name,
or a class attribute — move into one of the project's classes it inherits from
with `by/pullMembersUp`, or into the project's classes that name it as a base with
`by/pushMembersDown`, a copy into each that does not define the member itself. each
moves with its decorators and the comments above it, reindented for the body it
lands in: attributes before the methods, methods after them, in the order they
were written

a base the class statement names — a mixin, say — is pulled up the same way, out
of the class's bases and into the end of the superclass's, as python's own pull
members up offers it. it is refused unless the superclass and every class of the
project below it still find every name they found in the class they found it in,
python can still order each one's bases, the class still reaches the superclass
without the base, and the base is bound at the top of the module above the
superclass, which is in the class's module

either is refused, with the reason, where the program would no longer mean what it
meant:

- pulled up, a member that reads an attribute of `self` the superclass does not
    have — which the superclass's other subclasses would miss — unless that is pulled
    up with it; that calls `super()` from a class whose one base is not the
    superclass; that a class below the superclass would then find in another class
    than it does, by its method resolution order — another subclass that finds it
    in a mixin or above the superclass, or the class itself in a class it finds
    before the superclass; that reads, where the class body evaluates it — a value,
    a default, a decorator — a name the class body binds that is not pulled with it,
    or a name bound after the superclass is defined; or that the superclass has
    already
- pushed down, a member something reads off the class itself, or off what may be an
    instance of the class rather than of a subclass — another of the class's methods,
    through `self`, included — or of a class nothing in the project subclasses
- a name-mangled `__member`, whose name depends on the class it is written in, a
    method that reads `__class__`, which is the class it is written in, a member that
    reads a name one class finds in a scope around it — a function it is defined in,
    say — and the other finds elsewhere, and, between modules, a member that reads one
    of its module's own names that the other module would have to import from a module
    that imports it, or for any reason a moved
    function is refused for between modules ([moving a definition](#moving-a-definition)):
    a `global` write, a name its module binds more than once, a private name, an
    attribute of its module object, a builtin or a name the other module binds to
    something else. the imports a member reads go with it

`override` follows the move. a method pulled up where nothing above has its name
overrides nothing there, so it loses the modifier, and the methods of that name
below the superclass now override it and gain one — `override def` in basedpython,
`@override` with its import in python. a method pushed down keeps it only where
something above still has the name, and a subclass's own method of that name loses
it once nothing above has the name

`by/prepareMoveMembers` takes `textDocument` and `position` (anywhere in a class)
and answers `{class, members, superclasses, subclasses}`: the class and the classes
of the project above it, nearest first, and below it, each `{name, qualifiedName, uri, range}` with `range` its name; and its members, each `{name, kind, detail, range}`,
`kind` one of `method`, `classmethod`, `staticmethod`, `property` and `attribute`,
or `base` for a base the class statement names, as it writes it,
`detail` how the member reads in a list — a method or property as its name and its
parameters as written, on one line, `fetch(self, key: str)`, an attribute as its name;
`null` outside a class. `by/pullMembersUp` takes the same position, `members`, the
names of the members to move, `bases`, the bases to move, each as listed with kind
`base`, and `target`, a superclass's `qualifiedName`; a request without `bases`
names its bases among `members`, each read by the kind `by/prepareMoveMembers` lists
it with, and a name listed as both is refused. `by/pushMembersDown`
takes the position and `members`. both answer as `by/moveSymbol` does,
`{edit, warnings}` or `{refused, warnings}`

### extracting a superclass

`by/extractSuperclass` makes a new class, directly above a class in its module,
that takes the class's bases and the members named, and makes the new class the
class's one base:

```py
class Square(Shape):
    SIDES = 4

    def area(self): ...
```

with `SIDES` extracted into `Polygon`, becomes

```py
class Polygon(Shape):
    SIDES = 4


class Square(Polygon):
    def area(self): ...
```

the new class sits right after the class in its method resolution order, so a moved
member is found where it was found and `super()` in a moved method starts where it
started. it is refused, with the reason, for a member that reads an attribute of
`self` the new class would not have (one the class's own methods assign, or a member
left behind), a name-mangled member, a method that reads `__class__`, which would
be the new class, an attribute of a decorated class (a data
class's field, say), a generic class, a class whose base python treats specially —
`Protocol`, `NamedTuple`, `TypedDict`, `Generic`, an enum — a class that passes a
keyword other than `metaclass` when it is made, a name that is not an
identifier or is a keyword, and a name the module binds already. it takes `textDocument`, `position` (anywhere in the class),
`members`, the names to move, as `by/prepareMoveMembers` lists them, and `name`,
and answers as `by/moveSymbol` does

### changing a signature

`by/changeSignature` gives a function a new parameter list — parameters added,
removed, reordered, renamed, given or stripped of defaults or annotations, moved
between kinds — and rewrites every call of it in the project to pass them. it can
rename the function too, wherever the project refers to it, imports included, and
give it a new return annotation. each call is bound the
way python binds it, its positional arguments to the positional parameters and its
keywords by name, and written again for the new list: by position while the
parameters still line up, by keyword after that, a keyword staying a keyword, and
keywords in the order the call wrote them. a new parameter is passed the `value`
given, or left to its default. a renamed parameter is renamed where the body reads
it and where calls pass it by keyword, and a method's calls through an instance and
through its class keep their receiver. calls through a name an import gives the
function, `from m import area as a`, are rewritten too. where the new order would
evaluate an argument before one written before it and either could change what
the other does, the call passes them by keyword in the order it wrote them

```py
def area(width, height=1, *, scale=1.0): ...      # (height, width, *, scale=1.0)

area(2, 3)                                        # area(3, 2)
area(2, height=3, scale=2.0)                      # area(width=2, height=3, scale=2.0)
```

it is refused, with the file and line, where a call cannot be rewritten to mean what
it meant: a call that unpacks `*args` or `**kwargs` into the function, unless every
existing call stays valid as it is (a parameter added with a default after the others
leaves them all alone; one added before `**kwargs` does not, since it could take a
keyword); an argument the change would drop when evaluating it could have an
effect; an argument whose order of evaluation cannot be kept because it is only
taken by position; a keyword a call passes into `**kwargs` that a parameter of the
new list would take; a call with nothing to pass for a
parameter without a default; the function used other than called, unless every call
stays valid. and where the result would not be python, or not the same program: a
removed parameter the body still reads, a parameter without a default after one with
a default, two of one name, kinds out of order, or a method another class of the
project overrides or that overrides another's, whose signatures would part. a new
name that is not an identifier, is a keyword or is bound already in the scope the
function is defined in is refused, and so is a default, a value or an annotation that is not one expression
where it is written. also refused are a new parameter name the body already binds
or reads from outside the function, a function its decorators bind to something
other than itself, and one defined more than once where it is defined, as an
`@overload` set is

`by/prepareChangeSignature` takes `textDocument` and `position` — in a function's
name or parameters, or in a name that refers to it — and answers `{name, uri, range, parameters, returns}`, `returns` its return annotation as the source writes it or `null`, and its parameters each `{name, kind, default, annotation}` with `kind`
one of `positionalOnly`, `positionalOrKeyword`, `variadic` (`*args`), `keywordOnly`
and `variadicKeyword` (`**kwargs`), and `default` and `annotation` as the source
writes them; a method's `self` or `cls` is not listed and stays as it is.
`by/changeSignature` takes the same position, `name?`, the function's new name, absent
to keep it, `parameters`, the whole new list in order, each
`{name, oldName?, kind, default?, annotation?, value?}`, and `returns?`: `oldName` the
parameter it was, absent for a new one; `default` written as source, absent for
none; `annotation` and `returns` written as source, `null` to remove the one there
is, and absent to keep it (none, for a new parameter); `value` what each call passes
a new one. it answers as `by/moveSymbol` does, `{edit, warnings}` or
`{refused, warnings}`

## unwrap and remove

`by/unwrap` answers what an editor's *unwrap/remove* offers around a range, innermost
first: each `if`, loop, `try` or `with` around it can be replaced by one of its
suites, dedented to where the statement stood, and each `elif`, `else`, `except` or
`finally` the range is in can be removed. a `try` unwraps into the path that raises
nothing — its suite, then its `else`, then its `finally`

these change what a program does, which is what they are asked for, so they are
not refused for that. they are refused when the result would not say what it seems
to: a loop whose body `break`s or `continue`s does not unwrap, since the jump would
leave some other loop or none, a `try` keeps an `except` or a `finally`, and a
`try` with a `finally` does not unwrap when its suite can `return`, `raise`,
`break` or `continue`, since the `finally` would no longer run after it. comments
after a kept suite's last statement go with the suite

each option comes with the range it rewrites and the ranges of it that stay, for an
editor to mark the one selected, and its edits are many small ones — the header
deleted, each line of a kept suite dedented — so the caret stays where it was in
the text. the lines of a string literal that spans several lines are left as they
are, because their indentation is part of the string

## semantic tokens

the legend `initialize` answers with, in its order — a token's type and
modifiers are sent as positions in these lists. the names LSP defines are used
where one fits; the others are basedpython's own

| token type        | what it is                                                                                                      |
| ----------------- | --------------------------------------------------------------------------------------------------------------- |
| `namespace`       | a module                                                                                                        |
| `class`           | a class, or a type alias                                                                                        |
| `parameter`       | a parameter, and the name a keyword argument is passed by                                                       |
| `selfParameter`   | a method's `self`                                                                                               |
| `clsParameter`    | a class method's `cls`                                                                                          |
| `variable`        | a variable or an attribute                                                                                      |
| `property`        | a property                                                                                                      |
| `function`        | a function                                                                                                      |
| `method`          | a method                                                                                                        |
| `keyword`         | a keyword spelled like a name (`var`, `let`, `typeof`), and a directive of a format spec or a `strftime` format |
| `string`          | a string literal                                                                                                |
| `number`          | a number literal                                                                                                |
| `decorator`       | a decorator's name                                                                                              |
| `builtinConstant` | `None`, `True`, `False`                                                                                         |
| `typeParameter`   | a type parameter                                                                                                |
| `comment`         | a comment in a django template                                                                                  |
| `operator`        | punctuation in a django template or in a script's `# /// script` metadata                                       |
| `regexp`          | a date or time in a script's `# /// script` metadata                                                            |
| `punctuation`     | a bracket, a comma, a colon, a semicolon or a dot in unreachable code, for a client that asks; see below        |

| modifier          | the token is                                                                       |
| ----------------- | ---------------------------------------------------------------------------------- |
| `definition`      | where the name is defined, rather than used                                        |
| `readonly`        | a name written as a constant, `MAX_SIZE`, or a property with no setter             |
| `async`           | the name of an `async def` where it is defined                                     |
| `documentation`   | a docstring (on a `string`)                                                        |
| `defaultLibrary`  | a name the `builtins` module defines — `print`, `len`, `str` — or a django builtin |
| `functionScope`   | a name bound in the scope of a function, a lambda or a comprehension               |
| `annotation`      | part of a type expression                                                          |
| `dunder`          | a dunder name, `__init__` or `__name__`                                            |
| `keywordArgument` | the name a keyword argument is passed by, `scale` in `total(scale=2.0)`            |
| `unreachable`     | inside code reported as unreachable, for a client that asks; see below             |

`functionScope` marks a parameter or a local, as against a module global or a
class attribute. it is the binding that decides, not where the name is written:
a global read inside a function is not marked, a `nonlocal` name is, and an
assignment expression in a comprehension at the top of a module binds a global.
a `def` or a class nested in a function is a local too, and its name is marked
where it is declared as well as where it is used. an editor that colours each
local by its name ("rainbow" highlighting) reads it off this modifier

a name is a `method` where the `def` it names is made in a class body, wherever
the name is used: `field` called in a dataclass's body is a `function`, the one
`dataclasses` defines

`annotation` marks every token of a type expression: a parameter's or a
variable's annotation, what a function returns or raises, a type alias's value,
a type parameter's bound or default, and an argument the checker reads as a type,
as `cast(list[int], x)` does its first. a default value is not one. `dunder`
marks a dunder wherever it is defined or read; a name that only starts with
underscores is not one

three experimental client capabilities, each `true` or left out, change which
tokens are sent, for an editor that draws something else in their place:

| capability                                      | changes                                                                                                                                              |
| ----------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| `experimental.languageInjection`                | leaves out the `string` token of a fragment `by/injections` reports, which the editor highlights in the fragment's language                          |
| `experimental.unreachableWithoutSemanticTokens` | leaves out every token inside a range reported as [unreachable code](#unreachable-code)                                                              |
| `experimental.unreachableSemanticTokenModifier` | marks every token inside a range reported as unreachable code with the modifier `unreachable`, and adds one for each part of that code that had none |

the ranges the last two act on are exactly the ranges of the unreachable-code
hints, the parts of a statement included — in `print(exit())` they are
`print(` and `)`, and `exit` is left as it is. both are honoured by
`textDocument/semanticTokens/full` and `textDocument/semanticTokens/range`; the
server offers no delta requests

`unreachableWithoutSemanticTokens` is for an editor that greys unreachable code
with a colour of the same weight as a token's, where the token's colour would
otherwise win: of an unreachable `print(1)` only the parentheses would be grey

`unreachableSemanticTokenModifier` is for an editor that fades unreachable code
in its own colours, and finds the colour of a token by its type and the fading
by the modifier. so that every character of the code can be faded, a part that
has no token otherwise gets one: a keyword such as `return` a `keyword`, an
operator an `operator`, a comment a `comment`, a name a `variable`, and a
bracket, a comma, a colon, a semicolon or a dot a `punctuation`, which is
basedpython's own type, since none of them is an operator. a client that asks
for both gets the marks

an editor that fades the code over the tokens it already has, as VS Code does,
asks for neither

## keyword highlighting

`textDocument/documentHighlight` on a keyword answers the keywords that belong
with it rather than the occurrences of a symbol: the `elif`s and `else` of an
`if`, the `except`, `else` and `finally` of a `try`, the `return`s of a `def`.
the pairing is read off the parse tree, so `match = 1` is an assignment and
nothing lights up on it. a position that is not a keyword is answered the way it
always was

## typing a clause

a clause that continues a compound statement — `elif`, `else`, `except`,
`finally`, a further `case` — belongs at the indentation of the clause it
continues, and an editor starts a new line at the indentation of the body it
closes. the server advertises `textDocument/onTypeFormatting` with `:` as its
trigger, and answers the `:` that finishes such a header with the edit that
moves the clause out:

```by
for item in items:
    if item:
        handle(item)
        else:   # typed here, moved out to the `if` when the `:` goes in
```

the statement it moves to is the innermost one still open above the line that
can take that clause next and is not indented deeper than the line already is.
a clause is only ever moved out, so an `else:` typed at the loop's column stays
with the loop, and an `if` that already has its `else` is passed over. which
statements are open is read from a parse of the text above the line alone,
since the clause itself is a syntax error until it is where it belongs. a `:`
that does not end the header — in a slice, a dict or a lambda — and
`case: int = 1`, an annotated variable called `case`, are answered with no edit

## completing a statement

`by/completeStatement` finishes the statement at a position and starts the line
after it, which is what an editor's *complete current statement* does:

```json
{
  "textDocument": { "uri": "file:///src/main.by" },
  "position": { "line": 1, "character": 10 },
  "options": { "tabSize": 4, "insertSpaces": true },
  "textHash": "…"
}
```

a single-quoted string left open on the line is closed, the brackets left open
on it are closed innermost first, a clause header gets its `:` — and a `def`
its `()` — and a clause that continues a compound statement is moved out the
way typing its `:` moves it. a statement carried on to lines below that parse,
such as a call spread over several lines, is completed where it ends rather
than on the line asked about; a bracket the following lines do not close is
closed where it was left open. the new line goes inside the suite a header
opens, at the indentation of the suite's statements when it has some already
and one level deeper than the header otherwise, and after any other statement
at the statement's own indentation. `options` says what one level is, the way
`textDocument/onTypeFormatting` does: `tabSize` spaces, or a tab

the reply is the edits, against the document as it was asked about, and where
the caret goes in the document as the edits leave it:

```json
{
  "edits": [
    {
      "range": {
        "start": { "line": 1, "character": 10 },
        "end": { "line": 1, "character": 10 }
      },
      "newText": "):\n        "
    }
  ],
  "caret": { "line": 2, "character": 8 }
}
```

like the other document requests it takes `textHash`, and it is `null` when
language services are off

## writing a docstring

typing `"""` and Enter at the top of a function's body leaves an empty docstring,
and an editor asks `by/docstringStub` with a position inside it for the stub to
fill it with:

```json
{
  "textDocument": { "uri": "file:///src/shapes.by" },
  "position": { "line": 2, "character": 11 },
  "format": "google"
}
```

the answer replaces the whole literal, quotes and prefix kept, and says where the
caret goes in the document once `newText` is in it — the summary line, which is
written indented and empty:

```json
{
  "range": { "start": { "line": 2, "character": 8 }, "end": { "line": 2, "character": 14 } },
  "newText": "\"\"\"\n        \n\n        Args:\n            item:\n\n        Returns:\n        \"\"\"",
  "caret": { "line": 3, "character": 8 }
}
```

the stub lists every parameter but a method's receiver — the instance or class
a method is passed, and the class `__new__` is — with `*args` and `**kwargs`, and
says what the function hands back: `Yields` for a generator, `Returns` when its
annotation is something other than `None`, `NoReturn` or `Never`, or with no
annotation when it returns a value. `format` is `rest` (`:param item:`),
`google`, `numpy` or `plain` (the summary alone); without one, the format is the
one the file's other docstrings are written in, and reStructuredText, as PyCharm
writes by default, when none of them says. the answer is `null` anywhere that is
not inside a triple-quoted docstring of a function holding nothing but whitespace
on a line of its own

## rules

each diagnostic names the rule it is reported under as its `code`,
`unresolved-reference`. an editor that gives every rule an entry of its own, an
inspection whose severity its user can change, asks `by/rules`, with no
parameters, for the rules before any diagnostic arrives. the answer is every
rule, by name, each with its one-line `summary`, its `defaultLevel` (`ignore`,
`warn` or `error`), the level it has when the configuration names no other, its
`status` (`stable`, `preview` or `deprecated`) and its `documentation`, the
markdown `by explain rule` prints for it:

```json
[
  {
    "name": "unresolved-reference",
    "summary": "detects references to names that are not defined",
    "defaultLevel": "error",
    "status": "stable",
    "documentation": "# unresolved-reference\n\nDefault level: error | Stable (since 0.0.1-alpha.1)\n\n## What it does\n..."
  }
]
```

a removed rule is left out. rules have no categories. the linter's rules, `F401`
among them, are listed by [`by/lintRules`](#the-linters-rules)

`by/explainRule` answers the `documentation` of one rule of either. its `name` is
the name of a rule, or the code of one of the linter's. `unused-import` is a rule of
both: the name is the type checker's, and `F401` the linter's. the answer has the
rule's `name`, its `code` where it has one, its `summary` and its `documentation`,
and is `null` when nothing has that name

## options

an editor that edits a project's [configuration](../basedpython/configuration.md) as a
form, a field to each option, asks `by/optionsSchema`, with no parameters, for
what the options may hold. the answer's `schema` is a draft-07 json schema of
them, the one published as `ty.schema.json`: its `properties` are the top-level
options, most of them groups such as `environment` and `rules`, each option with
its type, its description and, for a choice, its values, and the types they
share are `definitions` its `$ref`s point to. `rules` lists every rule with its
documentation. `tables` are the `pyproject.toml` tables the options are read
from, in precedence order. cut down to one rule, it reads:

```json
{
  "schema": {
    "$schema": "http://json-schema.org/draft-07/schema#",
    "title": "Options",
    "type": "object",
    "properties": {
      "rules": { "anyOf": [{ "$ref": "#/definitions/Rules" }, { "type": "null" }] }
    },
    "definitions": {
      "Rules": {
        "type": "object",
        "properties": {
          "unresolved-reference": {
            "title": "detects references to names that are not defined",
            "default": "error",
            "oneOf": [{ "$ref": "#/definitions/Level" }]
          }
        }
      }
    }
  },
  "tables": ["tool.basedpython", "tool.ty"]
}
```

where both tables set an option, the first table's value is the one taken, and
so is its level for a rule both set, but a list both set, `extra-paths` say, is
joined, the second table's entries before the first's. a `basedpython.toml` or
`ty.toml` holds the same options at its top level, and one beside the
`pyproject.toml` takes the place of both its tables. the schema is generated
from the options of the `by` answering, so it is never behind it, and a
parameter it does not know is ignored

## source roots

an editor whose project model marks directories as source roots, as an IDE's
"sources root" does, sends their paths as the `sourceRoots` setting
(`ty.sourceRoots` in a workspace's configuration). imports resolve from them as
first-party modules, as they do from the project's own roots, so with `lib` a
source root, `from helper import helper` finds `lib/helper.py`:

```json
{ "sourceRoots": ["/home/me/project/lib"] }
```

they add to the project's roots rather than replace them: to those
`environment.root` names, or, where it names none, to those its layout gives,
its `src`, its own directory and its uv workspace members' layout directories.
they come after them, so a module the project's own roots hold shadows one of
the same name in a source root. a directory that is already a root keeps its
place, and a path that is empty or no directory is skipped. a relative path is
relative to the workspace folder, or, for a workspace that is a single file, to
that file's directory. a PEP 723 script takes none of them, as it takes none of
the project's roots

the list in the initialization options applies to every workspace, and a
workspace's configuration adds to it rather than replacing it, its own roots
searched ahead of the initialization options'. the server reads both once, when
it sets a workspace up, so a change to the source roots takes a restart of the
server, or the workspace folder removed and added again, and so does a source
root that was no directory then and is one now

a source root's modules are the checker's, not the project's own: a wheel holds
only what the project's own roots do, so an import from a source root in a
module the wheel ships is reported as `unshippable-first-party-module`, and
`api.lock` describes the project's own modules alone, as `by generate-api-file`,
which takes no source root, writes it. what one of them takes from a source root,
an annotation naming a source root's class, is read with the source root by the
server and as unresolved by `by generate-api-file`, so the two lockfiles differ in
those lines, and the server reports the other's as `stale-api-lock`: an api that
reaches into a directory belongs in `environment.root`. a source root inside an
excluded directory holds nothing the build lays out, so each import from it is
reported as `shadowed-first-party-module`

the commands the server starts itself are given them as `--source-root`, which
[every command that reads the project's modules](../basedpython/cli-reference.md#source-roots)
takes: the test collection, and a django command a lens runs. an editor that starts
`by` itself, for a run configuration or a console, passes them the same way, so the
program has them on its `PYTHONPATH` as the check had them. a source root outside
the project is resolved from like one inside it, but the build lays out only the
project, so a program has none of its modules, and each import from it is reported
as `shadowed-first-party-module`, as one from a configured root outside the project
is

`initialize` answers `"sourceRoots": true` under `experimental` from a `by` that
takes the setting, and one from before it warns of an unknown option. the answer
comes after the initialization options are sent, so an editor that has not
started this `by` before sends the source roots in the workspace's
configuration, which the server asks for once it has answered

## a console's input

a console running [`by repl`](../basedpython/features/repl.md) asks `by/inputStatus`, with the text
typed so far as `text`, whether enter runs it or starts another line of it. the
answer's `status` is `complete`, `incomplete` — a compound statement whose body
could still go on, an open bracket, an unterminated triple-quoted string, a line
continued with `\` — or `invalid`, input no further line can make valid, which
runs to report why. it is the answer `by repl` gives itself for the lines it
reads, and needs no document open

## what `by` takes on its command line

an editor starts `by` itself for some things — a console's `by repl`, a run
configuration's `by run` — and has to know which of their flags the `by` it has
takes. the language server is that `by`, so `initialize` answers it under
`experimental`, rather than the editor running `by` to read its `--help`: each
command by name, and each flag the editor can start it with by its long name in
camelCase, `true`

```json
{
  "build": { "sourceRoot": true },
  "check": { "sourceRoot": true },
  "collect-tests": { "sourceRoot": true },
  "compile": { "sourceRoot": true },
  "export-environment": {
    "installedAt": true,
    "map": true,
    "python": true,
    "sourceRoot": true,
    "unless": true
  },
  "repl": {
    "events": true,
    "eventsHost": true,
    "eventsInterrupt": true,
    "eventsSession": true,
    "inPlace": true,
    "module": true,
    "sessionFile": true,
    "sourceRoot": true
  },
  "restage": { "sourceRoot": true },
  "run": {
    "coverage": true,
    "inPlace": true,
    "launcher": true,
    "notes": true,
    "profile": true,
    "sourceRoot": true
  },
  "transpile": { "sourceRoot": true }
}
```

`sessionFile` is `--session-file`, `sourceRoot` is
[`--source-root`](../basedpython/cli-reference.md#source-roots), and `inPlace` is `--in-place`: a `by` that names
it runs every program, and every session, against the project's own directories (see
[running a program in place](how-transpilation-works.md#running-a-program-in-place)),
taking the flag, which does nothing more, for the editors that pass it, and its server
answers [`by/retranspile`](#reloading-a-module-of-a-program-run-in-place). the names after
`events` are what [`--events`](#by-repl-in-an-editor) does beyond what a `by` that names `events`
alone has it do: it takes a host before the port, is asked to interrupt the session, which is
not named on windows, and sends the session's source. a flag that is
not named — or an answer with no `experimental` at all, from a `by` before this — is one this `by` does not
take

an editor that starts a `by` other than the one its language server is — on a
remote machine, in a container — asks that `by` instead, with
`by command-line-flags`, which prints the same json on one line. a `by` from
before the command refuses it, which says the same as an answer that names no flag

### checking a project that runs on another machine

an editor whose project runs in a container, over ssh or in wsl runs its language server itself,
where the packages the project imports are not installed. the `by` where the project runs packs
them, in that machine's copy of the project:

```sh
by export-environment --out /tmp/packed \
    --installed-at /home/me/.cache/editor/env \
    --map /app=/home/me/project
```

the command starts the interpreter of the project's environment to ask it where it is installed, and
that environment can be one that the project brings. so an editor runs it, like `by run` and `by repl`,
only for a project it trusts

it writes two files to `--out`, whose text is the source of what the project imports. they are as
readable as any file made there, so a directory made for them, with each one above it that is not
there, is for its owner alone to enter. one that exists keeps its mode: who may enter it is for whoever
made it to say. `environment.json` says what the environment is:

```json
{
  "fingerprint": "5b1e…",
  "changed": true,
  "python": "/usr/local/bin/python3",
  "prefix": "/usr/local",
  "pythonVersion": "3.14",
  "pythonPlatform": "linux"
}
```

and `environment.zip` is the environment. the editor unpacks it at the path it gave as
`--installed-at`, and gives its language server that directory as `environment.python` and
`pythonPlatform` as `environment.python-platform`. the project is then checked against what it has
where it runs, and *go to definition* reaches the source of its packages and of the standard library

- the environment is the one `by run` would run the project on there, with `--python` and
    `--source-root` as `by run` takes them. `pythonPlatform` is the project's
    [`python-platform`](../basedpython/configuration.md), or that machine's when the project sets none.
    `pythonVersion` is the interpreter's own. where neither the project nor the environment's files
    say which version to check for, `by check` there takes its default and the editor's takes this

- `--installed-at` and the second half of each `--map` are absolute paths of the editor's
    machine, as its system writes them: `C:\Users\me\env` is one, whatever runs the command

- `--map FROM=TO` says that the editor's `TO` holds the files of `FROM`. a package installed
    editable from there is read out of the editor's copy, so an edit is seen as it is made. one
    installed from anywhere else is packed. so is a directory above `FROM` that an editable install
    or `PYTHONPATH` names, with what is below `FROM` in it: a module of the project that is imported
    by its path from there, as `svc.models` from the directory that holds `svc`, is read from what is
    packed, and an edit is seen through that import only after the next export. the option is
    repeatable. a `FROM` can have a `=` in it: the one that separates the two is the one an absolute path of the
    editor's machine follows, and a `--map` that has several of those is refused. a `FROM` that is
    no directory there is warned about

- an editable install of a basedpython project is read from the project's `build` directory, which
    [`by build`](../basedpython/packaging.md) writes: the editor's copy has to have been built as well

- of a directory that is packed since an editable install or `PYTHONPATH` names it, only what the
    checker reads is packed, as the rest of it can be anything, secrets among it:

    - the modules an import can name, the `py.typed` and `by.typed` beside them, and what `by build`
        writes of a build (`.by-manifest`, `_by_build.json`)
    - the `entry_points.txt` of a `.dist-info` or `.egg-info` directory at its top
    - each file that a basedpython module there imports as a
        [static resource](../basedpython/features/static-resources.md)
    - all that is in the `templates` and `static` directories of the installed django apps, which the
        django checks look names up in, but for bytecode and environments

    nothing hidden is one of these, but for `.by-manifest`, and nor is what the directory is only on the
    way to. a directory that holds none of them is there with nothing in it, as it can be imported as a
    namespace. a resource, template or static file larger than 16 MB is left out with a warning, and so
    is a resource that is imported from outside the directory. 20,000 directories are looked into, the
    ones nearest the top first, but for another one that is searched, which comes before the rest, and
    those that links lead to, which come last. that there are more is warned about. where the project is
    below the directory, its own are packed too, and not counted, and are what an import by their path
    from the directory reads

- a directory on `PYTHONPATH` there is part of the environment, and read from the editor's copy or
    packed as an editable install is. a directory outside the project that its configuration names,
    in `environment.extra-paths` or `environment.typeshed`, is not, and has to be on the editor's
    machine too, at the path the configuration has. the same goes for one that the `DIRS` or
    `STATICFILES_DIRS` of django's settings names

- `--unless FINGERPRINT` is the `fingerprint` of the environment the editor has. when that is
    still what there is, `changed` is `false`, and nothing is packed. the fingerprint is made
    of the names, sizes and times of the files, of where the links lead, and of the paths the
    command is given, so another `--installed-at` is another environment. it is not made of what the
    files hold: one rewritten with as many bytes, and given the time it had, is taken for the same

- installed packages and the standard library are packed with all they hold but bytecode and hidden
    directories. a hidden file is left out too where it is a link, or in a package that is one, which can
    lead into a repository. a binary file of theirs, and an extension module anywhere, is packed with nothing in it, as
    all that is asked of one is whether it is there

- an environment inside another directory is left out: one that holds a `pyvenv.cfg`, or conda's
    `conda-meta`, and a `bin` or `Scripts`. what is installed editable from inside such an environment
    is packed, in a mapped directory too, since the editor's copy is without it

- a file is left out with a warning when it cannot be read, or when the editor's machine could not
    hold its name. so is one whose name differs from another's beside it only in case, whatever
    that machine is, since a path does not say whether its disk tells the two apart

- a symbolic link is packed as what it leads to, so a package that only a link names is there by
    that name. links can lead back to where they are, so one that is reached only through another is
    packed once, and left out with a warning after that, as is one that leads to a directory that
    holds it

- a directory that an editable install or `PYTHONPATH` names can hold the project, as `/` does. the
    links there lead to all of the machine, those of each process in `/proc` among them, so none of
    these is followed into a directory that is looked into itself, as that one is, or to one that
    holds such a directory, and none twice to the same one: a package or a template that only such a
    link names is not found. one warning names the first and says how many more there are

unpack each environment into an empty directory: a file that is gone from the environment is not
in the archive to say so

there is no interpreter in an unpacked environment, and nothing is run on another in its place. a
[type function](../basedpython/features/type-def.md#execution) that an annotation applies is reported
as not evaluated and read as its declared return type. a call that solves its arguments is reported
too, and is `Unknown`. one that gets them from a type parameter of a class, a type alias or type
arguments that are written out is `Unknown` without a report. `by run` and the
[collection of tests](#tests-and-what-they-test) say that the environment holds none. the editor runs
those where the project runs

### completing `by` in a terminal

an editor that completes `by` typed in its terminal asks `by/commandLine`, with
no parameters, for the whole command line: every command and argument `--help`
shows, described from the parser `by` parses its own arguments with, so the
answer is always the command line of the `by` the server is. a command has its
`name`, its `aliases`, its one-line `help`, its `options`, its `positionals` and
its `subcommands`, each a command again:

```json
{
  "name": "run",
  "aliases": [],
  "help": "Transpile and run a module with `python -m <module>`.",
  "options": [
    { "long": "python", "short": null, "aliases": [], "help": "…",
      "value": { "name": "PATH", "kind": "path", "hint": "any" }, "repeatable": false },
    { "long": "compiled", "short": null, "aliases": [], "help": "…",
      "value": null, "repeatable": false }
  ],
  "positionals": [
    { "help": "…", "value": { "name": "MODULE", "kind": "module" },
      "required": false, "repeatable": false, "trailing": false },
    { "help": "…", "value": { "name": "ARGS", "kind": "text" },
      "required": false, "repeatable": true, "trailing": true }
  ],
  "subcommands": []
}
```

an option with no `value` is a flag. a positional that is `trailing` takes
everything after it, options included: after `by run`'s module, those are the
arguments of the program it runs, which `by` does not interpret. a value's
`kind` says how to complete it:

- `module` — a module of the project by its dotted name: each `module` of the
    `modules` `by/runModules` answers for the project the terminal is in
- `rule` — a rule by its name, each `name` `by/rules` answers, or `all`
- `lintRule` — a rule of the linter by its code, a prefix of its code or its name, each `code`
    and `name` `by/lintRules` answers
- `path`, with a `hint` of `any`, `file`, `directory` or `executable` — a path,
    which the editor completes from the file system
- `choice` — one of its `choices`, each a `name` and its `help`
- `text` — anything, which nothing completes

no argument of `by`'s own takes a test id: the node ids `by/testItems` answers
are pytest's, which a program `by run` runs is handed among its own arguments

## suppressing a diagnostic

every diagnostic has two quick fixes that silence it rather than fix it.
*ignore for this line* writes `# ty: ignore[<rule>]` at the end of its line,
and *ignore in this file* writes it on a line of its own at the top of the
file, before any code, which suppresses the rule throughout the file. a
suppression already there takes the rule instead of a second comment being
written, and a `#!` line stays first. ty has no suppression that covers one
function or one class, so neither does the editor

writing the rules of a `# ty: ignore[...]` or a `# type: ignore[...]` by hand,
completion offers each rule whose name starts with what is written of it, right
after the `[` or a `,` every rule, each with its default level and its
documentation, the markdown `by explain rule` prints for it. a
`# type: ignore[...]` is read only for the codes prefixed `ty:`, the others
being another checker's, so there each rule is offered as `ty:` and its name,
and none is where `respect-type-ignore-comments` is off.
hovering a rule the comment names shows that documentation. nothing else in a
comment completes but [the codes of a `# noqa:`](#the-linters-rules):

```python
x = y  # ty: ignore[unresolved-ref‸
```

completes to `unresolved-reference`

## hover

a hover opens with what the name is: its kind and the dotted name it is
reached by from outside its module, `method shapes.base.Circle.area`. the kinds
are `module`, `class`, `function`, `method`, `property`, `attribute` (a name a
class body binds, or one a method assigns on `self`), `variable`, `parameter`,
`type parameter` and `type alias`. a name local to a function has only its own
name, and so does a parameter or a type parameter

a decorated `def` is shown as its source writes it, its decorators over its own
signature and with its own docstring:

```by
@functools.cache
def discount(self, x: int) -> int
```

and the docstring is the def's, not that of the type its decorators bind the name
to. when that type is not the def's own function, which for a decorator returning
a wrapper of its own is `def wrapper(*args, **kwargs)`, it is shown first, before
the def as written. that holds wherever the name is hovered, a call of it included,
except a use of a property, which reads the property's value

a signature or a type too wide to read on one line is broken at its brackets, as
the formatter breaks one:

```by
def contextmanager[**Parameters, Element, Raised, MaySuppressed, Suppressed](
    func: (**Parameters) -> Iterator[Element] raises (
        Raised | Yield[Suppresses=Suppressed, MaySuppress=MaySuppressed]
    )
) -> (
    (**Parameters) -> _GeneratorContextManager[
        Element, None, None, Raised, MaySuppressed, Suppressed
    ]
)
```

in a docstring, a block indented by four spaces or more under a paragraph, with a
blank line between them, is shown as code when it is python: when it parses, with
each placeholder such as `<arguments>` read as a name, and does something, as a
call, an assignment or a `def` does. words that only happen to parse, such as
`red, green, blue` or `timeout (float)`, stay prose, and what is indented under a
list item or a reST directive is its body. a block inside more than three others
that are prose stays prose too

## a diagnostic's message as markdown

a diagnostic's message is plain text, with each signature it quotes on one line.
an editor that sets the client capability `experimental.diagnosticMarkdown` to
`true` gets such a message as markdown too, as `markdown` in the diagnostic's
`data`, with the signatures laid out in a block of code as a hover lays one out.
a message that quotes no signature has no `markdown`

## what a name declares

an editor's *copy reference* copies a declaration's dotted name, and a search
for usages names what it searched for. both ask `by/declaration`, with the
position of a name where it is declared or where it is used:

```json
{
  "textDocument": { "uri": "file:///src/main.by" },
  "position": { "line": 3, "character": 16 }
}
```

and the answer is what the name declares, or refers to, and where:

```json
{
  "kind": "method",
  "name": "area",
  "qualifiedName": "shapes.base.Circle.area",
  "originSelectionRange": {
    "start": { "line": 3, "character": 14 },
    "end": { "line": 3, "character": 18 }
  },
  "uri": "file:///src/shapes/base.by",
  "range": {
    "start": { "line": 4, "character": 4 },
    "end": { "line": 5, "character": 26 }
  },
  "selectionRange": {
    "start": { "line": 4, "character": 8 },
    "end": { "line": 4, "character": 12 }
  }
}
```

`kind` is one of the kinds a hover names. `qualifiedName` is the module's
dotted name, each class the declaration is made in, and the name; an attribute
a method assigns on `self` is the class's, `shapes.base.Circle.radius`. it is
`null` for a name local to a function, a parameter, a type parameter, and a
declaration in a file no module is imported from. `originSelectionRange` is the
name at the position, `range` the whole declaration and `selectionRange` its
name. a called class is the class, not the `__init__` the call runs, and a
decorated `def` is the `def`. the answer is `null` where there is no name, and
for a name whose definitions declare different things

## what each usage does

an editor's *find usages* groups the usages of a name by what each does with
it, as PyCharm's Python groups them: the imports of a class apart from its uses
as a base and in annotations. a `Location` has nowhere to say that, so
`by/references` takes what `textDocument/references` takes, a position and
`context.includeDeclaration`, and answers the same references in the same
order, each with its `kind`:

```json
[
  { "uri": "file:///src/shapes/util.by", "range": { "start": { "line": 0, "character": 31 }, "end": { "line": 0, "character": 36 } }, "kind": "import" },
  { "uri": "file:///src/shapes/util.by", "range": { "start": { "line": 3, "character": 25 }, "end": { "line": 3, "character": 30 } }, "kind": "typeHint" }
]
```

| kind          | the reference is                                                                                                                                                                               |
| ------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `import`      | in an `import` or `from ... import` statement                                                                                                                                                  |
| `isinstance`  | among the classes an `isinstance` call tests against: its second argument, or in a tuple there                                                                                                 |
| `typeHint`    | in a type expression: an annotation, a return or `raises` annotation, a type alias's value, a type parameter's bound or default, or an argument a call takes as a type, such as `cast`'s first |
| `superclass`  | in the parentheses of a class's header, a base or a keyword such as `metaclass=`                                                                                                               |
| `write`       | binding the name: an assignment, an augmented assignment, a `del`, a `for` or `with` target                                                                                                    |
| `read`        | reading it, which calling it is                                                                                                                                                                |
| `declaration` | the name where it is declared, there with `includeDeclaration`                                                                                                                                 |

a reference is the first of these that holds, from the top, so an import is an
`import` although it binds the name, and of nested groups the nearest wins: a
class in `cast`'s first argument in a base list is a `typeHint`. the answer is
`null` where `textDocument/references` answers `null`

without `includeDeclaration`, both leave out only where the name is declared, in
the scope that declares it: its `def` or `class`, an annotation of it, or an
assignment no other assignment of it comes before. what binds it anywhere else
stays, as PyCharm's Python lists it: an import of it, an assignment to it
through its module or through an instance, from another method than the one
that declares the attribute, or from a function naming it `global`. an import
names the name without using it, so the [usage counts](#usage-counts) leave it
out; the writes are uses, and are counted

## type info

an editor's *type info* shows the type of an expression, and which expression
is meant depends on more than the name under the cursor: on `text` in
`len(text) + 1`, a reader may be asking about `text`, about `len(text)` or about
the sum. the editor asks `by/expressionTypes` with the selection, or an empty
range at the caret:

```json
{
  "textDocument": { "uri": "file:///src/main.by" },
  "range": {
    "start": { "line": 1, "character": 17 },
    "end": { "line": 1, "character": 17 }
  }
}
```

and the answer is every expression of the statement that contains the whole
range, innermost first, each with its `range`, its `type` as the document's
language spells it, on one line, and the same type `pretty`, written for a
reader:

```json
[
  { "range": { "start": { "line": 1, "character": 15 }, "end": { "line": 1, "character": 19 } }, "type": "str", "pretty": { "language": "python", "value": "str" } },
  { "range": { "start": { "line": 1, "character": 11 }, "end": { "line": 1, "character": 20 } }, "type": "int", "pretty": { "language": "python", "value": "int" } },
  { "range": { "start": { "line": 1, "character": 11 }, "end": { "line": 1, "character": 24 } }, "type": "int", "pretty": { "language": "python", "value": "int" } }
]
```

`pretty` is written as hover writes a type: a function's parameters one to a
line once there is more than one, and each signature of an overloaded function
after the one before, as the `def` it declares — so `print`, whose `type` is
`Overload[(*values: object, sep: str | None = " ", …) -> None, (…) -> None]`,
is

```python
def print(
    *values: object,
    sep: str | None = " ",
    end: str | None = "\n",
    file: SupportsWrite[str] | None = None,
    flush: Literal[False] = False
)
def print(
    *values: object,
    sep: str | None = " ",
    end: str | None = "\n",
    file: SupportsWriteAndFlush[str] | None = None,
    flush: bool
)
```

it is LSP's `MarkedString` in its `{ language, value }` form: `language` is
`python`, which the value can be highlighted as, or `xml` for a special type
such as `<special-form 'typing.Any'>`, which python highlighting renders poorly.
a type short enough for one line is the same in both

with a selection the first is the smallest expression containing it, which is
the selected one when the selection is exactly an expression. the targets a
value is unpacked into, `kind, _, size` in `kind, _, size = spec.partition(":")`,
are the tuple of what each is bound to, `(str, str, str)`, a starred one standing
for any number of its list's elements. an expression ty has no type for, such as
one inside a string annotation, is left out. the answer
is an empty list where the range is in no expression, a `def`'s name or a
keyword, and `null` when language services are off

## extend selection

`textDocument/selectionRange` grows a selection the way a reader reads the
code, not only node by node. on `"a"` in `xs = ["a", "b"]` the ranges are the
string's text, the string, `"a",` with its comma and the space after it, `"a", "b"` without the
brackets, the list, the assignment, and then the assignment's whole line. a
last element takes the comma before it, `, "b"`. a statement is offered as the
whole lines it is written on, indentation and newline included, when it shares
them with nothing but a comment, and the statements of a body are offered
together without their header, so a selection inside a method grows to the
method's body, then to the method with its decorators as whole lines, then to
the class

## go to declaration

`textDocument/definition` and `textDocument/declaration` on the name of a
called class go to the constructor the call runs: on `Circle` in `Circle(3)`,
the `__init__` (or `__new__`) that `Circle` writes, or that the base it
inherits one from writes. a call of a class is a call of its constructor, and
the constructor is where its parameters are. a class that writes none, and so
runs `object`'s, goes to the class. the class itself is always a
`textDocument/typeDefinition` away, and a rename or a search for references
from the same name is about the class

## go to super

`textDocument/implementation` on a method goes down, to the methods that
override it. a decorated override is its own `def`, not the function its
decorator returns, which a decorator like `logged`, returning a `wrapper` of its
own, defines somewhere else. `by/superMembers` goes up: given a position on the name a class
member is declared with — a `def` or a nested class, a name the class body
assigns, annotates or captures, or an import's alias — it answers the
superclass members that member overrides, each with its class, its file and the
name to land on. a class goes up with `by/mro`

`by/mro` takes a position on a class's name, where it is declared or used, as
`textDocument/prepareTypeHierarchy` does, and answers every class it inherits
from in python's lookup order, its method resolution order without itself:
`Shape`, `ABC`, `object` for `class Circle(Shape)` with `class Shape(ABC)`, and
a diamond's shared base after both its sides. each is a type hierarchy item as
`typeHierarchy/supertypes` answers one, which gives only the direct bases. the
answer is `null` where there is no class

what counts as an override is the override checks' own walk up the MRO, from
the class as it is written rather than as a decorator returns it. of what that
walk finds, a member goes to the nearest declaration along each branch, in MRO
order: a method overriding `B.f`, where `B.f` overrides `A.f`, goes to `B.f`,
and a class with two bases that each declare the method goes to both. the first
of them is the one `missing-override-decorator` names. a `private` member
overrides nothing, since it is emitted under a name of its own, and a member a
superclass synthesizes rather than writes — a dataclass's `__init__` — goes to
that superclass, marked `synthesized`. each is marked `abstract` when it is
abstract where it is declared — an `@abstractmethod`, or a protocol method with
no implementation — so that a member overriding it implements it. the answer is
`null` when no class member is declared at the position, and an empty list for
one that overrides nothing

an answer depends on more than the text of the document it is about: on every
file the document's classes inherit from, and the server announces no change to
it. a client that keeps one asks again after it opens, edits or closes any
document of the workspace, not only that one, and on
`workspace/inlayHint/refresh`, which the server sends, to a client that supports
it, after a change on disk or to the environment changes what it answers from

`by/documentSuperMembers` answers the same for a whole document in one request,
from the same code: every class member that overrides something, with its
class, the range of the name it is declared with, whether it is `abstract`
itself, and its `superMembers` as `by/superMembers` gives them. it is what an
editor asks to draw an "overrides" marker beside each member, on every pass over
the document. a property with `get` and `set` blocks is one member, listed once.
constructors and the methods they call — `__init__`, `__new__`,
`__post_init__`, `__init_subclass__` — are left out, since neither
`invalid-method-override` nor `missing-override-decorator` holds one to what it
overrides, and `by/superMembers` still answers one. like the other document
requests it takes `textHash`, and answers a document the client has not opened
from the file on disk

## usage counts

`by/documentUsageCounts` answers, for a whole document, how many places use
each of its declarations and how many classes subclass it or members override
it: what an editor draws above each one as "3 usages" or "2 overrides". the
declarations are the document's outline at the depth a reader scans a module
at — its classes and functions, and the methods and properties of those
classes. a dunder method such as `__eq__` is there for what overrides it, but
its usages are not counted, the language calling it rather than its name: it
has no `references`, even when they are asked for. a constructor and the
methods it calls, `__init__`, `__new__`, `__post_init__` and
`__init_subclass__`, are left out, as `by/documentSuperMembers` leaves them
out: a subclass's constructor takes what its own class needs, so it overrides
nothing and nothing overrides it. a module's dunder function is left out, and so
is an `extension` block, which names a class it does not declare

a test the file's runner collects has no `references` either: it is run, not
used. nor has a class it collects tests under, nor a method pytest collects
through a class deriving from the one it is written in, nor an autouse pytest
fixture, which pytest asks for on behalf of every test it serves. a fixture a
test asks for is counted by those requests, by every name it is registered
under: each parameter that names it, and each string naming it in a
`usefixtures` mark or a `request.getfixturevalue` call. what reads a test's parameter in its body
reads the test's own local, so it counts for neither

each declaration comes with its `name`, its `kind` (`class`, `function` or
`method`), its whole `range` from its first decorator, its `selectionRange` on
its name, and the counts named in the request's `counts`:

| count             | what it is                                                                                                  |
| ----------------- | ----------------------------------------------------------------------------------------------------------- |
| `references`      | the places `by/references` finds from the name, the declaration not among them, less those of kind `import` |
| `implementations` | of a class or a method, what `textDocument/implementation` finds from the name, less itself                 |

so the count is the number of places the click on it goes to, when a client
sends that request from the name, but for the imports: an import names the
declaration without using it, so *find usages* lists it and the count leaves it
out. every declaration has `abstract`, `true` for a
method with implementations that is an `@abstractmethod` or a protocol member
with no body, so that what overrides it implements it, and `false` otherwise. a count not named is not worked out

with `implementations` comes `implementors`, the places it counts, in the
order `textDocument/implementation` answers them, so that an editor can say
"is overridden in Circle, Square" without asking. each is a subclass of the
class, or a member overriding the method, with the `uri`, `range` and
`selectionRange` it is declared at and the class it is in: `className`, the
subclass itself or the class whose member overrides, absent for an
implementation in no class, and `qualifiedName`, that class's dotted name,
`shapes.base.Circle`, absent for a class local to a function or in a file no
module is imported from

```json
{
  "name": "area", "kind": "method", "implementations": 1, "abstract": true,
  "implementors": [
    {
      "className": "Circle", "qualifiedName": "shapes.base.Circle",
      "uri": "file:///src/shapes/base.by",
      "range": { "start": { "line": 32, "character": 4 }, "end": { "line": 34, "character": 41 } },
      "selectionRange": { "start": { "line": 33, "character": 8 }, "end": { "line": 33, "character": 12 } }
    }
  ]
}
```

each count is a search of the workspace, made for all the declarations of the
document in one pass: each file is read once, and searched for each declaration
whose name it holds. the searches run one at a time, on a thread of their own,
so however many a client has asked for, the requests someone is waiting on,
such as a hover or a completion, never queue behind them. a count the client
cancels stops where it is, its work in parallel included, so a client that asks
again on every edit and cancels the ask the edit made stale leaves no searches
running behind it

a count depends on every file of the workspace, and the server announces no
change to it: a client asks again after any document of the workspace changes,
and asks for every count it draws in one request. it is not a
`textDocument/codeLens`, since a client that draws lenses asks for them again
only when their own document changes. like the other document requests it takes
`textHash`

## tests and what they test

`by/testSubjects` and `by/subjectTests` answer an editor's *go to test subject*
and *go to test*. a test exercises what it calls, as call hierarchy sees a call:
a function or a method called by name or as an attribute, or a class
constructed. which declarations are tests is pytest's collection, or django's, as
`by/testItems` reports it. nothing goes by file names: `test_circle.by` tests
whatever it calls, wherever that is, and the tests of a class are found whatever
their files are called

`by/testSubjects` takes a position in a test, in a class tests are collected
under, or anywhere else in a module tests are collected from, standing for that
test, every test under the class, or every test in the module. it answers the
project's own functions, methods and classes those tests call, each once, in the
order they are first called: not what is declared in a test module or a
`conftest`, and nothing outside the project. each item has its `name` within its
module with the classes it is declared in (`Circle.area`), its `kind`, its
`module`, and its `uri`, `range` and `selectionRange`. the answer is `null` for
a document no test is collected from

`by/subjectTests` takes a position in a function, a method or a class, or
anywhere else in a module, which stands for every function and class it
declares; a class stands for itself and its methods. it answers the collected
tests that call it, as items named by their pytest node id after the file
(`TestCircle::test_radius`), by file and then in source order, and `newTest`,
where a test of it would go: `test_` and the last part of its module's name, in
the directory most of the project's test modules are in, or in `tests` under the
project root when there are none. a test module of that name there already is
the one, whether it is `.by` or `.py`; a new one is written in what the subject's
file is. `newTest` says whether that module `exists`, the `module` to import
from, the name to `import` (absent for a module, which a test imports whole), a
`testName` the module does not define already, and for a module that exists the
`importEdits` that import the name into it, none when it does already. `newTest`
is `null` for a test module, or a module with no name to import it by. like the
other document requests both take `textHash`, and with it answer a document the
client has not opened from the file on disk

`by/moduleName` takes the `uri` of a file or a directory and answers the dotted
name it is imported by, from the search path it is under: a src-layout
project's `src/shapes/circle.by` is `shapes.circle`, and `src/shapes` and
`src/shapes/__init__.by` are both `shapes`. it is `null` for a path no module is
imported from, and for a file that resolution would never reach

### running tests in an IDE

`by run pytest` reports to an IDE's test runner when `BY_TEST_REPORTER=teamcity`
is set: the pytest plugin `by run` puts beside its runner writes the run to standard
output as TeamCity service messages. each test's report is in its messages, and
pytest's own output keeps what is of no test: its header, the warnings summary of the
warnings no test raised, and the counts. no line of a test as it runs, with `-v` or
without, no section of a failure, error or captured output, and no short summary. a
plugin's own `pytest_runtest_logreport` that asks `pytest_report_teststatus` of a report is
answered no letter and no word, as pytest's line of the test is. each message is on a
line of its own, after a line break where pytest left a line open, as `--setup-show`
does. what it writes:

- `enteredTheMatrix` as the session starts, so a client knows the plugin is
    reporting before the first test, then `bySession`, the session as json, described
    below, `byWorkers` under pytest-xdist, the workers it starts, described below too, and
    `testCount` with how many tests were collected
- a file that failed to collect, a test module whose import raised, as a test of
    its own at the top level, named by its file: `testStarted`, `testFailed` with the
    error's line as `message`, the whole report as `details`, and `error='true'` and
    `outcome='error'`, as pytest counts it an error, and `testFinished`; a file skipped
    as a whole has `testIgnored` instead
- for each test, the suites it is in: its file, named by the project file it was
    transpiled from or copied out of relative to the project, `tests/test_calc.by`,
    and each class it is collected under, `TestGroup`, each opened before the first
    of its tests and closed after the last
- `testStarted` with the test's `name` as pytest gives it, `test_sum` or
    `test_add[1-2]`, its node id as `metainfo`, `tests/test_calc.py::test_sum`, which
    is what pytest is given to run it again, and `captureStandardOutput` `false`
    while pytest captures its output, which follows as `testStdOut` and
    `testStdErr`. every other section pytest captured of the test follows as
    `testStdErr` under pytest's title of it, `----- Captured log call -----` and the
    records logged as the test ran, and the warnings it raised under
    `----- warnings -----`, each as pytest writes it. each section is sent once, when a
    plugin runs the test again too. with `log_cli`, the live log of a test that runs in
    the pytest `by run` starts is sent with it as each record is logged, under
    `----- live log call -----` and pytest's title of each other phase, and the test's
    captured log of a phase is left out when the live log sent every record of it. a record
    logged in a subtest is the test's live log too, sent with the test as it is logged, in
    the phase the test is in, and so is one the test logs after a subtest: pytest's title of
    the phase is not followed by one of pytest's reporting of the subtest. a subtest's
    captured log is always sent with the subtest, as it is all that tells which records were
    logged in it, so with `log_cli` each of them is sent twice. a warning of a
    test the run stopped in is left to the warnings summary. a section is never sent in the
    message of what the test wrote to its standard error, which can hold a line like its
    heading: each is a `testStdErr` of its own, starting with its heading, and carries
    `bySection`, `log`, `warnings` or `live log`, or what pytest titled another section with,
    `Captured <what> <phase>`, `<what>`, and `phase`, `setup`, `call` or `teardown`, where it is
    of a phase. the live log is sent a record a message, the first of a phase starting with the
    heading, each marked. what the test wrote itself carries neither
- `testFailed` when any of its setup, call or teardown failed: the error's line as
    `message`, and pytest's report of the failure as `details`, every frame at its `.by`
    line. a test whose setup or teardown failed, and whose call did not fail first, is
    an error: its `message` is prefixed `error at setup:` or `error at teardown:`, and
    it carries `error='true'` and `outcome='error'`. a test whose call failed and whose
    teardown then failed too is its call's failure, with the teardown's report after
    it in `details`, under `_____ ERROR at teardown of test_x _____`. a test that
    passed where `xfail(strict=True)` expected it to fail has failed, with
    `XPASS(strict)` and the reason as `message`, and `outcome='xpassed'`. when the
    failure is an assertion that failed comparing two values with `==`, and that
    comparison is the one it made, it carries `type='comparisonFailure'`, `actual`,
    the left side, and `expected`, the right side, each a string as it is and
    anything else as `pprint` writes it. of two values made of the types `actualLiteral` is
    sent of, within its bounds, they are as the values were when the assertion failed, before a
    `finally` of the test could change them, but in a run with a plugin pytest calls
    `pytest_assertion_pass` of. any other value, as one of a class of the test's own, is written
    as the test is reported, after its `finally` ran, so that an assertion whose failure the
    test catches calls no `__repr__` of it: a `finally` that changed such a value shows it
    changed. an assertion
    that explained another comparison besides carries neither, as `assert a == b or c == d`
    and `assert str(a == b) == c`, and
    nor does one whose comparison failed at another operator, as `assert a == b < c` failing
    at the `<`
- `testIgnored` for a test skipped, with the reason, or failing as expected, with
    `expected failure:` and the reason, and `outcome='xfailed'`
- `byTestReport`, the test's report as json in `data`, described below
- `testFinished` with its `duration` in milliseconds, and, for a test that passed where
    `xfail` expected it to fail, `outcome='xpassed'` and the reason it was expected to as
    `message`

every attribute is written with teamcity's escapes, `|n` of a line feed and `|r` of a carriage
return among them, and every other control character below 0x20 but a tab, and every half of a
surrogate pair a str can hold, as teamcity's `|0x` escape of it: `|0x0000` of a nul, `|0x001b`
of an escape, `|0xdc80` of `"\udc80"`. no message holds a control character but a tab, and an
output python encodes as utf-8 is utf-8 whatever its error handler, as the `surrogateescape`
python takes in a c locale, which writes `"\udc80"` as the byte 0x80 itself. an output python
does not encode as utf-8, as with `PYTHONIOENCODING=latin-1`, is written in ascii, every other
character as teamcity's `|0x` escape of its utf-16, `|0x00e9` of `é` and `|0xd83d|0xde00`
of `😀`. so the messages read back as they were in any encoding that writes ascii as
ascii, as utf-8, latin-1 and cp1252 do, and in no other: an output in utf-16, utf-32 or an ebcdic
code page has no message an IDE reads. with `utf-8-sig`, python writes a byte order mark before
the first message. teamcity's escapes are of utf-16, so a str holding the two halves of a pair,
`"\ud83d\ude00"`, reads back as the character they make, `😀`.

under pytest-xdist, a test is reported with the text it made, as without workers, half a
surrogate pair among it, but for what pytest-xdist sends its own way: a warning holding half a
surrogate pair, `warnings.warn("\udc80")`, stops the worker that raised it, as it does in a
run with no reporter, and the tests left to that worker are not run

each subtest, of pytest's `subtests` fixture, of unittest's `subTest` or of
pytest-subtests, is a test of its own in its test: `testStarted` with `subtest='true'`,
named by its own part of pytest's heading of its report, what it was given,
`[item] (i=1)`, `(i=1)` or `[item]`, and `<subtest>` for one given nothing, with its test
as `parentNodeId` and its test's `locationHint`, and no `metainfo`, as it is run by
running its test. its output, its result and its `testFinished` follow as a test's do. a
test a subtest of which failed has failed, with `testFailed` and
`contains 1 failed subtest` as its `message` and no `details`, as pytest 9 fails one of
its `subtests` fixture: by fails it whichever runs its subtests, though pytest-subtests and
pytest's `subTest` of a unittest test pass it. a strict xpass's `testFailed` has no
`details` either, as its `message` says what pytest's report of it does

`byTestReport` is sent of each test and each subtest, with its `name` and `nodeId`, as the
message right before its `testFinished`. its `data` is a json object, for an IDE's card of the
test's failure. the json escapes `"`, `\` and each control character below 0x20 itself, as `\n`
and `\u0000`, and holds every other character as it is, half a surrogate pair among them, which
the attribute then escapes as every attribute is: `"\udc80"` is `|0xdc80` in it. it is read off
the report pytest made of the test: what it says of a value is what pytest wrote of it, and no
`__repr__`, `__str__` or comparison of the test's is called that pytest did not call reporting
it, but the `__repr__` of the values a failed test is parametrized with. what reading it takes of python's library, `open` and `compile` among it, is
held from before the run, so a test that patches `open` is reported as one that does not. a test
whose report could not be read, as one whose `__repr__` raised, `pytest.fail()` among what it
can raise, is sent none, and the run goes on, but for ctrl-c and `sys.exit()`, which stop it
there as they would anywhere else in pytest:

```json
{"outcome": "failed", "phase": "call", "durationMs": 0,
 "params": [{"names": ["n", "sq"], "id": "3-10"}],
 "paramReprs": {"n": "3", "sq": "10"},
 "exception": {"type": "AssertionError", "message": "assert (3 * 3) == 10",
               "explanation": ["assert (3 * 3) == 10"],
               "comparison": {"op": "==", "left": "9", "right": "10", "actualLiteral": "9",
                              "rightRange": {"file": "tests/test_square.py", "line": 7,
                                             "endLine": 7, "start": 20, "end": 22,
                                             "literal": false, "repeated": false,
                                             "inTest": true}}},
 "causes": [],
 "frames": [{"file": "tests/test_square.py", "line": 7, "function": "test_square",
             "library": false, "test": true, "args": {"n": "3", "sq": "10"}, "locals": {}}],
 "sections": {"log": [{"level": "WARNING", "logger": "app", "message": "cache miss",
                       "file": "tests/test_square.py", "line": 6}],
              "warnings": [{"category": "DeprecationWarning", "message": "old",
                            "file": "tests/test_square.py", "line": 5}]}}
```

- `outcome`: `passed`, `failed`, `error`, `skipped`, `xfailed` or `xpassed`, as the
    standard messages say it: a strict xpass is `xpassed`, and a setup or teardown error
    `error`. `phase`: `setup`, `call` or `teardown`, the phase that decided it, that of its
    first failed subtest for a test a subtest of which failed, `???` for a test pytest-xdist
    reports its worker died in, as pytest-xdist names that phase, and `null` for a test whose
    worker died with no report of it and one of which nothing was reported. of a test a
    plugin ran again, as pytest-rerunfailures does, they are of the last time it ran.
    `durationMs`: the `duration` of its `testFinished`
- `params`: the pieces of the bracket of the test's node id, one each time pytest
    parametrized the test, in the order they are in the bracket, which for stacked
    `@pytest.mark.parametrize` decorators is the one nearest the function first:
    `test_x[1-3]` of `parametrize("b", [3])` over `parametrize("a", [1, 2])` is
    `[{"names": ["a"], "id": "1"}, {"names": ["b"], "id": "3"}]`. each has `names`, the
    names the piece parametrizes the test by, `["n", "sq"]` for `parametrize("n, sq", ...)`
    and the fixture's name for a parametrized fixture, and `id`, the id pytest made of it,
    as `ids=` and `pytest.param(id=)` give it. a piece pytest passes the values of to
    fixtures, of `@pytest.fixture(params=...)` or of names `indirect=` gives, has
    `"fixture": true`. a piece's `id` holds the suffix pytest adds to make a duplicate
    unique, `a0`, and an id can hold a `-` of its own: the node id is the test's name, and
    the pieces are not to be read back out of it. empty for a test that is not
    parametrized, and `null` where it could not be told, as of a test a pytest-xdist worker
    died before reporting. a subtest has its test's
- `subtest`, of a subtest only: what it was given, as its heading, its `name`, writes it:
    `msg`, its message, `null` where its report holds none, as of a subtest given none and of
    one of unittest given one that is not a str, which pytest 9.0 and pytest-subtests drop, and
    `params`, the text the heading writes of each keyword it was given, by name, in the
    heading's order:
    `{"msg": "item", "params": {"i": "1", "word": "'a'"}}` of
    `subtests.test(msg="item", i=1, word="a")` and of `self.subTest("item", i=1, word="a")`,
    and `{"msg": null, "params": {}}` of a subtest given nothing. the text of a value is what
    the subtest's implementation wrote of it: pytest 9.1 and later the `saferepr` they made of
    it as the subtest ran, pytest 9.0 a `saferepr`, and pytest-subtests a `repr`, the names in
    their alphabetical order. under pytest-xdist, pytest 9.1 and later send a worker's text as
    a str, which the heading then writes as python writes a str, `"'1'"` of `i=1`. nothing is
    called of what a subtest was given to send it: each is read off the heading,
    `[<msg>] (<name>=<text>, ...)`. a message that is a str is written as it is, and pytest 9
    writes one that is not as python's `format` writes it. what the heading writes so that it
    reads more than one way is left out, as the `params` of `(a='x, b=1', b=2)`, which reads as
    `a='x` too: the keywords are read one way only where the heading writes `, <name>=` of each
    after the first once. so are the `params` of a subtest given a keyword whose name holds
    a `,` or a `=`, which only `**` can give, and a message the heading does not write, as
    pytest-subtests writes none that is not a str
- `properties`, of a test that has any: what was recorded of it, in order, each with its
    `name` and `value`, as `[{"name": "ticket", "value": "42"}]` of
    `record_property("ticket", 42)`. they are pytest's `user_properties`, which a plugin
    can add to as well: pytest-playwright writes the path of each file it kept of the test
    there, `playwright_screenshot`, `playwright_trace` and `playwright_video`, relative to
    the directory the run was started from where the file is inside it
- `paramReprs`, of a test that failed or errored only: the value of each name of `params`,
    a parametrized fixture's the value it was given, as pytest's `saferepr` writes it, cut at
    its length, as pytest writes them reporting the failure
- `reason`, of a test skipped, failing as expected, or passing where `xfail` expected it to
    fail, strict or not: the reason pytest holds of it, its text as the report holds it, but
    for what pytest writes before what it was given: the name of the type of what
    `pytest.skip()` raised, `Skipped:`, and a space before a skip's reason, as python writes an
    exception, `[NOTRUN]` and a space before the reason of `xfail(run=False)`, and `reason:`
    and a space, which pytest 8.0 to 8.3 write before what `pytest.xfail()` was given. each is
    left out only where the report holds the very text pytest wrote, and a reason a plugin
    writes over it is sent as it is. a skip's `reason` is what its `testIgnored`'s `message`
    says after `Skipped:` and a space, as pytest words it: `unconditional skip` of
    `@pytest.mark.skip` given none, `condition:`, a space and the string of `skipif` given a
    string, and `could not import ...` of `pytest.importorskip()`. it is left out of a test
    pytest holds no reason of, or an empty one, as `xfail` given none, of one whose reason is
    not a str, which the standard messages write as python's `str` writes it, and of any other
    test, as one that failed where `xfail(raises=...)` expected another exception
- `skippedAt`, of a skipped test: where pytest says the skip came from, its `file`, named
    as a frame's is, the `.by` of a `.by` test, and its 1-based `line`: the line that called
    `pytest.skip()` or `pytest.importorskip()`, in the test or a helper or fixture it called,
    and pytest's own where it called `pytest.skip()` itself, as of a `unittest.SkipTest`
    raised in a test that is not unittest's, and the first line of the test's own `def`, at
    its first decorator, for a skip of a mark, `pytestmark` among them, of unittest, and of a
    fixture as it is set up, which pytest puts at the test that asked for it. it has the
    `function` that place is of, named as a frame's is, where that is told exactly: the test's
    own function, where pytest put the skip at its `def`, and the function of the frame the
    skip was raised from, where pytest put it there. it has none where that frame is the code
    of a module or of the body of a class, or pytest's own code, as `skipRaisedAt` is left out
    of, nor where a plugin moved the place. that `function` is python's name of it, which for a
    function the transpiler wrote or renamed is the transpiler's, as `_trailing_lambda_0`:
    `skipRaisedAt` says what it stands for
- `skipRaisedAt`, of a skipped test: the frame its skip was raised from, as a frame of `frames`
    is told, its `file`, `line`, `function`, `library` and `test`, and what its function stands
    for where the transpiler wrote or renamed it, without `args` or `locals`.
    it is where pytest says the exception was raised, the deepest frame of its traceback
    `__tracebackhide__` does not hide, so of `pytest.importorskip()` the line that called it.
    where pytest puts the skip at the frame it was raised from it is where `skippedAt` is, as of
    a skip in the test, in a helper it called or in a fixture's teardown, and where pytest puts
    it at the test's `def` it is where it was raised, as of a fixture as it is set up or a
    class's `setup_class`. pytest 9 skips a test that raised an exception group of skips alone,
    as an `asyncio.TaskGroup` raises a skip of one of its tasks: its `skipRaisedAt` and
    `skippedAt`'s `function` are of the frame the group was raised from, where pytest puts the
    skip there, and the group has neither where pytest puts it at the test's `def`, as it has
    no one frame it was raised from. `skipRaisedAt` is left out where pytest raised the skip
    itself, its frame in pytest's own code, as of a `skip` or `skipif` mark, whose place is
    `skippedAt`, of a `unittest.SkipTest`, which pytest raises a skip of its own for, and of a
    group of skips two fixtures raised tearing down. it is left out too where pytest was
    answered of a frame what is no `bool`, `int` or `None`, or answered it both ways, as a
    `__tracebackhide__` that is a function can, which is not asked again
- `exception`: what the deciding phase raised, of a test that failed, errored or failed as
    expected, `null` otherwise: its `type`, as python names it, and what pytest's line of its
    failure says, its `message`, after the name of its type, and `explanation`, its lines,
    as pytest writes them under the line that raised it without the `E`. both follow `-v`
    as pytest's do, and `message` is `null` and `explanation` empty where pytest wrote no
    such line, as of a doctest or a fixture it could not find. pytest cuts its explanation of a
    comparison that runs past its limits, of lines and of characters, which a pytest that has
    them takes from `truncation_limit_lines` and `truncation_limit_chars`, a `0` of both turning
    the cut off, but with `-vv` or on CI. it ends the last line it keeps with `...` and adds a
    blank line and one saying `...Full output truncated`, which means nothing beside the full
    diff of `comparison`. `explanation` leaves those two lines out, and is then sent with
    `"truncated": true`, where the assertion that failed explained that one comparison and
    pytest's own cut cut it: what the assertion writes after the explanation follows the last
    line pytest kept, as the `)` of `assert (x and a == b)` does. `message`, `testFailed` and
    pytest's own output keep them, and so does `explanation` of an assertion that explained
    another comparison besides, as `assert a == b or c == d`, and of one a plugin's own cut, put
    in the place of pytest's, took part in, neither of which has `truncated`, as one pytest cut
    nothing of has none. `comparison` is there when
    the test's `testFailed` carries `type='comparisonFailure'`, and of a test that failed as
    expected where its `testFailed` would have: the two sides of the `==`
    as pytest's full diff wrote them, one item a line, so a line diff of them is a diff of
    their items, where pytest wrote one, with `-v` or on CI, each as pytest explained the
    failure, and otherwise as `actual` and `expected` are. they are text, not python: `9` is
    the int and the str alike, and a str is its very characters, half a surrogate pair among
    them, escaped as every attribute is. `actualLiteral` is the left side, the actual value,
    exactly: a python literal on one line that reads back as that very value, for an IDE to
    write over `rightRange`, `9` of the int and `'9'` of the str, and `'\udc80'` of a str
    holding half a surrogate pair and `'\\udc80'` of one holding its escape. it is the value
    as pytest explained the failure, before a `finally` of the test could change it. it is sent only of a value made of `int`,
    `float`, `complex`, `str`, `bytes`, `bool` and `None`, and tuples, lists, dicts and sets of
    them, each of that very type rather than a subclass, whose `repr` `ast.literal_eval` reads
    back as a value of the same types holding the same, as it reads `-0.0`, `(1+2j)` and
    `{1, 2}`. it is left out otherwise: of `nan` and `inf`, of a list holding itself, of a
    frozenset, of an empty set, whose text `set()` is a call of whatever `set` names where it
    is written, of a subclass, as of `int`, `str` or `dict`, which can write and compare itself
    its own way, of a value whose containers nest more than 100 deep, or that is made of more
    than 10,000 values, each container, key and item counted, of an int of more than 4300
    digits, and of a value whose literal is longer than 100,000 characters.
    `rightRange` is where the right side of that `==` is written, for an IDE to write the
    actual value over it: `file`, named as a frame's is, the `.by` of a `.by` test, `line` and
    `endLine`, the 1-based lines it starts and ends on, and `start` and `end`, the columns it
    starts at on `line` and ends before on `endLine`, counted from 0 in utf-16 code units, as
    an editor counts them, and `literal`, whether the right side is a literal, text holding no
    name or call that `ast.literal_eval` reads, as `5`, `-1`, `(1,)`, `"a"` and
    `{"a": [1, 2]}` are, and a name or a call, as `expected`, `int("5")` and `set()`, is not.
    it is whatever the right side is, a literal, a name or a call, and of a chained comparison
    it is the right side of the pair that failed, `2` of `assert 1 == 1 == 2`. `literal` is
    left out of a pair before the chain's last, whose right side is the next pair's left side
    too, which writing over it would change as well: `1` of `assert a == 1 == b` failing at
    `a == 1`. it is there only where it can be told exactly,
    and left out otherwise: of an assertion that is not `assert <left> == <right>` in the file
    of the test's own function, as one in a helper of another module, of a right side holding
    a `:=`, whose name writing over it would leave unbound, of a file whose code has changed
    since it was imported, and of a `.by` assertion any of the text of which, from the end of
    the left side to the end of the assertion's last line, the transpile wrote rather than
    copied from the `.by`, as `(x ?? 1)` on the right of `assert 1 == (x ?? 1)`, or in a
    `.by` that starts with a byte order mark or ends a line with a `\r` alone. a file saved
    since it was imported keeps it where its code is what ran, as when only a comment
    changed, and it is then where the right side is in the file as it is now. of a `.by`
    test, `literal` is told of the python the right side was transpiled to, and is left out
    where the `.by` writes it otherwise, as where the transpile wrote the type of an enum in
    front of a member the `.by` names alone, `Color.Red` of `Red` in `paint(Red)`.
    `repeated` is whether the assertion is in the body of a `for`, `async for` or `while`
    loop, so that it can have run more than once in the test, each time with its own actual
    value: a loop anywhere between the assertion and the test's function, or the module where
    the test's function is not around the assertion, as for a helper of the test's file. what
    is between them is counted through, an `if`, a `with`, a `try` or a `match`, a class, and a
    function or a lambda, as one defined in a loop's body runs each time the loop calls it. a
    loop's `else`, which runs once, is not a body of it, but an `else` in the body of another
    loop is in that loop. it is told of what the assertion is written in, and not of what calls
    it: an assertion in a helper the test calls in a loop is not repeated. of a `.by` test it is
    told of the python the `.by` is transpiled to, whose loops are those the `.by` writes, a
    `while` whose value is assigned among them, and the block of a trailing lambda, `once` or
    not, is a function, counted through as any other. it is left out where the test's function
    cannot be told in the file as it is now.
    `inTest` is whether the assertion is written in the test's own function: in its body, or in
    a function or a class defined in it, at any depth, rather than in a helper the test calls,
    another function of the test's file or a method of the test's class. it is told of what
    the assertion is written in, and not of what calls it: an assertion in a function defined
    in the test is in the test wherever it is called from. the test's own function is the one
    pytest runs as the test, whose frame `frames` marks `test`, which pytest finds through the
    `__wrapped__` `functools.wraps` sets and through a `functools.partial`: a unittest test's is
    its method, and a test whose decorator sets no `__wrapped__` is the function the decorator
    returned, so an assertion written in the decorated `def` is not in it, as `frames` says
    too. of a `.by` test it is told of the python the `.by` is transpiled to, and the block of
    a trailing lambda, `once` or not, is a function defined where the block is written. it is
    left out where `repeated` is
- `members`, in `exception` and in each entry of `causes`, of an exception group: pytest
    writes a group as python writes it, and these are the members python's text of it
    writes, in its order, each with its `type`, its `message`, what the text's line of it
    says after the name of its type, its notes with it, its `frames`, as python's text
    writes them, and `causes`, the exceptions the text writes chained to it, the innermost
    first, each as an entry of `causes` below. a member that is a group has its own
    `members`. `omittedMembers` beside `members` is how many members python left out after
    the first 15, as it writes `and 2 more exceptions`, and `0` otherwise.
    with `--tb=native` there are none, and neither are there before python 3.11, whose
    exception groups are the `exceptiongroup` package's. a group with a member python's text
    writes deeper than 10 groups in, which it cuts there, or whose class or a member's class
    overrides `exceptions`, has no `members` or `omittedMembers`, its `type`, `message` and
    `frames` sent as of any other group. members and frames are read off the very text pytest
    wrote into its report, never off another pytest wrote of the exception as the report was
    made, as for a plugin, and a group whose text in the report is none python was seen
    writing has neither. python's text reads what an exception was raised at, from and while
    handling as its class gives them, which a class can give by its own `__traceback__`,
    `__cause__` or `__context__`: of an exception whose class gives itself `__traceback__`,
    no frames are sent, and one it gives itself `__cause__` or `__context__` is sent with
    nothing chained to it by that
- `causes`: the exceptions chained to it as pytest reports them, in pytest's order, the
    innermost first: each with its `type`, `message` and `frames`, and `relation`, how the
    entry links to the next exception outward, the next entry, or `exception` for the last:
    `cause` where it is that exception's `__cause__`, raised `from` it, and `context` where
    it is that exception's `__context__`, the one it was raised while handling. a context
    `raise ... from None` hides is left out, as pytest leaves it out. pytest 9.2 writes the
    chain of a group as python writes it, and stops its own there: the causes of the group
    are then those python's text writes, each with what its line says as its `message`.
    python writes each exception once, so one that is also chained to a member is written
    with the member alone
- `frames`: the frames of the exception pytest's report holds, the deepest last, chosen as
    pytest chooses them, by its filter of a test's frames, `--full-trace` and its cut of a
    recursion: `file`, relative to the project when it is in it and the `.by` of a `.by`
    module, and its 1-based `line`; `function`; `library`, whether it is python's standard
    library, an installed package or by's own, as python names the file or with its links
    resolved; `test`, whether it is the test function's; `args`, the arguments pytest wrote
    of it, of a frame it writes in full only, as `--tb=auto` writes the first and the last
    and `--tb=long` each, and `{}` otherwise; and `locals`, the locals pytest wrote of it
    with `--showlocals`, and `{}` otherwise. each value is as pytest wrote it, cut where it
    cut it. with `--tb=native`, of which pytest's report holds python's text alone, there
    are none, and of a failure pytest reports no frame of, as `pytest.fail(pytrace=False)`
    asks, a doctest, or an item of a plugin's own that writes its failure itself, none either.
    of an exception group, and of a member, they are the frames python's text of it writes,
    with no `args` or `locals`, as python writes none: those of its traceback, but those
    pytest 9.2 leaves out of the text as it leaves them out of a test's report, and an older
    pytest those before the first it shows of the test's, and of a recursion the first three
    of each line it repeats, as python cuts it.
    a frame of a function the transpiler wrote or renamed, in a `.by` module, keeps python's
    name of it as its `function`, and says what it stands for in the `.by`: `generated`,
    `"block"` for a block the `.by` wrote that runs as a function of its own, the block of a
    trailing lambda or a property's `get` or `set`, `"renamed"` for a function the `.by` wrote
    that the transpiler writes again, under the name the `.by` gave it or another, `init`, a
    `private` or `protected` method, an extension's member or a `decorator def`, and
    `"helper"` for one of the transpiler's own, as the function a `decorator def` hands back;
    `byBlockOf`, of a block, the `.by`'s text of the call or construct it belongs to, `run` of
    the block of `run:`; `byName`, of a renamed function, the name the `.by` gave it, `init` of
    `__init__`; and `byFunction`, the name of the nearest function around it whose name the
    `.by` wrote, as the `.by` spells it. each is left out where the `.by` writes no text of it,
    and `byFunction` where no such function is around it. a frame of a function whose name, or
    `lambda`, the `.by` wrote has none of them. they are all left out of a frame of a module
    saved since the run started, and on python 3.10 and older of a lambda that shares its line
    with another standing for something else
- `teardown`, of a test whose call or setup failed and whose teardown then failed too, which
    is the failure of the earlier phase: what the teardown raised, its `testFailed`'s
    `details` after `_____ ERROR at teardown of test_x _____`, with its `type`, `message`,
    `explanation`, `frames` and `causes`, each as above, and of a group its `members`. it is
    left out of any other test, and where what the teardown raised could not be told, which
    leaves the rest of the report as it is
- `sections`: `log`, each record pytest's logging captured of the test, and `warnings`,
    each warning it raised. what the test wrote is its `testStdOut` and `testStdErr`. a
    subtest's `log` is empty, its log being sent as text

the `exception` of a test that raised a group of a `ValueError` and a `KeyError` it never
raised:

```json
{"type": "ExceptionGroup", "message": "many (2 sub-exceptions)",
 "explanation": ["ExceptionGroup: many (2 sub-exceptions)"],
 "members": [{"type": "ValueError", "message": "bad 1", "causes": [],
              "frames": [{"file": "tests/test_jobs.py", "line": 9, "function": "gather",
                          "library": false, "test": false, "args": {}, "locals": {}}]},
             {"type": "KeyError", "message": "'k'", "frames": [], "causes": []}],
 "omittedMembers": 0}
```

`bySession` is sent once, right after `enteredTheMatrix` and before the first test, with what
pytest's header of the session writes as a json object in `data`, escaped as `byTestReport`'s
is. under pytest-xdist it is sent by the pytest that started the workers. a session none of it
could be told of is sent none:

```json
{"python": {"version": "3.13.1", "implementation": "CPython",
            "executable": "/project/.venv/bin/python"},
 "pytest": {"version": "9.0.2"},
 "plugins": [{"name": "by-pytest", "version": "0"},
             {"name": "pytest-xdist", "version": "3.8.0"}],
 "rootdir": "/project", "configfile": "/project/pyproject.toml",
 "args": ["-n", "2", "tests"], "xdist": true}
```

- `python`: the python that runs pytest, its `version` and `implementation` as python's
    `platform` names them, and its `executable`
- `pytest`: its `version`
- `plugins`: each plugin of an installed distribution that pytest registered, its
    distribution's `name` and `version`, in the order of the `plugins:` line of pytest's
    header, which writes each without `pytest-`, `xdist-3.8.0`. a distribution of several
    plugins is there once, as it is in the header, and one whose every plugin is turned off,
    with `-p no:rerunfailures`, is not there. by's own, `by-pytest`, is among them
- `rootdir` and `configfile`: the absolute paths of the rootdir and of the configuration file
    pytest found, or was given with `-c`, and `configfile` is `null` where it found none
- `args`: the arguments pytest was given on its command line, as they were given, without
    `addopts` and `PYTEST_ADDOPTS`
- `xdist`: whether pytest-xdist runs the tests in workers, which it does not with `-n 0`,
    nor in a run that names one test, which runs it in no worker

`byWorkers` is sent once where pytest-xdist runs the tests in workers, by the pytest that starts
them, as it starts them: after `bySession` and before the first test, with a json object in
`data`, escaped as `bySession`'s is. `bySession` is sent before pytest-xdist knows how many it
starts, so they are sent in a message of their own:

```json
{"workers": 4, "asked": 16}
```

- `workers`: how many workers pytest-xdist starts, as its header's `created: 4/4 workers`
    counts them: as many as `-n` asks for, cut to `--maxprocesses`, or one for each worker
    the `--tx` options name, `--tx 2*popen` two
- `asked`: how many workers `-n` asked for, `-n auto` and `-n logical` as the number
    pytest-xdist turned them into, and a run that names its tests by node id as the number `by`
    cuts it to. it is left out of a run of `--tx` alone, which asks for none with `-n`

a run of no workers sends no `byWorkers`: one without pytest-xdist, one of `-n 0`, and one that
names one test. nor does one whose workers pytest-xdist could not set up, as one given a
`--px` without an `id`, which stops before it starts them

`enteredTheMatrix`, `bySession`, `byWorkers`, `byPlaywright` and `testCount` aside, each message has a
`nodeId`, the id of the one suite or test it is about, and the message that starts a suite or a
test has a `parentNodeId`, the id of the suite it is in, `0` at the top level, or of its test
for a subtest. an id is the pytest node id, followed by `#2`, `#3` and so on when an earlier
suite or test of the run had that id, as the second of two tests named alike has. a
subtest's id is its test's, followed by `[sub]` and its place among its test's subtests,
counted from 1: `tests/test_sub.py::test_sub[sub]1` is the first

a test that a plugin runs again before pytest moves on to the next, as
pytest-rerunfailures does, is reported once. a suite is finished once every test collected
in it has run. when a test in it runs again after that, the suite is started again under a
new id, and finished as the run ends. when a run is stopped, the test running then is not
finished, unless it had already failed, and neither are the suites it is in

under pytest-xdist several tests run at once, and the pytest that started the workers
reports them all, so a message is about the test its `nodeId` names rather than the test
started last. a test is started once its worker has set it up, and its result is written
once the worker has set up another, or has ended. a test whose worker died has failed,
unless a plugin reports the crash otherwise or has the test run again. a test whose worker
died setting it up is still at its own line, but a class it is the first test of is at its
file

a run of tests a test starts is the test's, and is not reported

every `locationHint` is `file://` and the absolute path of the project file, with
`:` and the 1-based line of the `def` or `class` for a test or a class. any other
value of `BY_TEST_REPORTER` is refused as a usage error

`by run manage test` reports the same way, beside what django's runner writes, when
the runner is django's own. a runner of the project's, named by `TEST_RUNNER` or
`--testrunner`, is left as it is, whatever it is a subclass of, and so is the runner
of a django older than 4.0. a run of tests a test starts is the test's, and is not reported.
the run goes as it would unreported: what a test writes is refused where its stream would
refuse it, and what cannot be reported is left out. what it writes:

- `enteredTheMatrix` as the run starts, before the databases are made, and
    `testCount` once the tests are loaded
- each message on a line of its own, which starts after a line break of the message's
    where something else can have left the stream inside a line, and in ascii, with every
    other character as teamcity's `|0x` escape of its utf-16, and every control character
    below 0x20 but a tab escaped so too, as pytest's are
- every other message with a `nodeId` and a `parentNodeId`, `0` for a file's, which
    is how the tree is built: django orders the tests by the kind of their class, and
    a parallel run reports a class at a time, so one file's tests are not together.
    the ids are those pytest would give, `polls/tests/test_greet.by::GreetTests::test_diff`,
    relative to the project, followed by `#2` and so on when an earlier one was the same,
    and the suites a file and the classes in it, as above
- `testStarted` with the test's method as its `name`, and as `metainfo` the node id to
    run it again by
- `testStdOut` and `testStdErr` with what is written to the standard streams while the
    test runs, a line at a time and as it is written, whoever writes it: a logging
    handler the settings configure writes as the test does. what a process the test
    starts writes, and what is written to the streams' file descriptors, is the run's,
    and so is what the tests of a `--parallel` run write. with `--buffer`, unittest
    keeps the output instead, and shows it in `details`
- `testFailed` with the error's line as `message` and unittest's traceback as
    `details`, every frame at its `.by` line, and `error='true'` for an error, which is
    any exception but a failed assertion. a failed `assertEqual`, or another of
    unittest's assertions that two values are equal, carries
    `type='comparisonFailure'`, `actual`, the first value, and `expected`, the second,
    each as unittest wrote it when the assertion failed, and two strings as they are. it
    carries neither for two sets, which unittest writes only what differs of, nor in a
    `--parallel` run, whose values are another process's. a test that failed
    more than once, in a subtest or a cleanup, is one failure with every traceback,
    a subtest's after what it was given, `(i=2)`
- `testIgnored` for a test skipped, with the reason, or failing as expected
- the failure of a `setUpClass`, `tearDownClass`, `setUpModule` or `tearDownModule` as a
    test of that name in the class or the file, which is its `metainfo`
- what could not be loaded, a module whose import raised or skipped, or a label naming
    nothing, as a test of the project's file it is in, and of none where that is no file of
    the project's

### running browser tests in a shared browser

with `BY_PLAYWRIGHT_ENDPOINT` set to the websocket address of a playwright server, as
`playwright run-server` prints it, `by run pytest` runs the tests of pytest-playwright in
that server's browser instead of launching one. an IDE that owns the server can then show,
highlight and pick elements in the page a test is using, also while the test is stopped at a
breakpoint. it applies to pytest-playwright-asyncio too, and not to the workers of pytest-xdist,
which launch browsers of their own: a server that shares one browser serves one client at a time

`by`'s language server answers `initialize` with `playwrightEndpoint` set to `true` under
`experimental` where its `by` reads the variable

pytest-playwright reads where to connect from its `connect_options` fixture. a project that
defines that fixture in a conftest, a test module or a plugin named in `pytest_plugins` still
decides it, whatever `BY_PLAYWRIGHT_ENDPOINT` says. with `BY_TEST_REPORTER=teamcity` too, a
`byPlaywright` message says which it was each time the fixture is set up, which is once before the
first browser unless the project's has a narrower scope or itself asks for the `connect_options` it
overrides. the last message before the browser starts is the one that holds:

- `connect='endpoint'`: the tests were given the address of `BY_PLAYWRIGHT_ENDPOINT`. where the
    connection fails, the test that needed the browser says why, as for a server of another
    version of playwright
- `connect='project'`: a fixture of the project's gave them something else, with its
    `locationHint`

a run in workers sends none, and its `bySession` has `xdist` set

### the tests pytest collects

`by/testItems` lists the tests pytest collects, as `by run pytest --collect-only` collects
them, so a `python_functions` pattern, a `pytest_generate_tests` hook or a test a
`pytest_collection_modifyitems` hook deselects is in it as pytest has it:

```json
{
  "files": [
    {
      "uri": "file:///p/tests/test_calc.by",
      "runner": "pytest",
      "source": "pytest",
      "tests": [
        {
          "kind": "function",
          "id": "test_add",
          "name": "test_add",
          "range": {"start": {"line": 3, "character": 0}, "end": {"line": 4, "character": 25}},
          "selectionRange": {"start": {"line": 3, "character": 4}, "end": {"line": 3, "character": 12}},
          "unittest": false,
          "children": []
        }
      ]
    }
  ],
  "collecting": false,
  "errors": []
}
```

a request with the `uri` of a file answers that file alone, its `tests` empty when it holds none,
and one without lists every file of every project that holds a test or failed to collect. a file
no project holds is in no file of the answer: its `files` is empty. every answer has `files`,
`collecting` and `errors`

the collection runs in the background, in the project's root, on the interpreter `by run` runs
on, with the project's `.by` modules imported where they are: as the server starts, once a
module of the project, a pytest configuration file or a file pytest collected from changes on
disk to hold other text than before, whether pytest collected from the module or not, a
directory that holds a module of the project is added or one holding a file pytest collected
from is removed, and once a file of the project is saved. so a `conftest` that writes a module
as it is imported, writing the same text each time, or makes a directory and removes it, does
not have the project collected over and over. a new test file that is no module, of a kind a
plugin collects, is listed by the next collection. each collection is of the whole project, a
burst of changes is one collection, and a collection asked for while another runs takes its
place, ending the one running and every process it started, as the server's own ending does,
but for a process that started a session of its own (`start_new_session=True`). it writes
nothing into the project: the collection ends as soon as pytest has collected, so nothing pytest
or a plugin does as a session finishes runs, such as writing a report or removing the snapshots
no test used, pytest's cache and coverage.py's data file go to a directory of its own, the junit
report, the log file and the `--debug` trace pytest writes, pytest-cov's measuring,
pytest-reportlog's log and pytest-html's report are switched off whatever the configuration asks
for, and pytest-xdist distributes nothing while tests are collected, so a `-n` the configuration
passes is left as it is

a request never waits for a collection. it answers from the last one to have finished once the
files' text is read, and before the first has finished it reads every file's tests from the text.
`collecting` is `true` from the moment a collection of a project the answer is of is asked for,
as it waits out a burst of changes and as it runs, until it has finished and the answer is from
it, whatever the last one found, one that could not collect, which `collectionUnavailable` tells,
among it. a directory added asks for a collection only if it still holds a module of the project
once the collection is due, and `collecting` counts that collection from then on. while the tests
are read from the text it is `false`, as nothing an answer is from is collected

`by/testItemsChanged` tells the client that the answer to `by/testItems` may have changed, its
`collecting` among it: for the file of its `uri`, or, with none, for every file. the server sends
it:

- as a project's `collecting` turns from `false` to `true`, which an answer about the project's
    files has as its own, and one about every file has while any project's is: once a collection
    of it becomes due while the tests are taken from pytest's collection, as a save, a change on
    disk, a workspace folder added or a `by/collectTests` asks for one, or once one only a
    directory added asked for starts. it is not sent again while one stays coming: a collection
    asked for again as one waits out a burst of changes, or one that takes the place of the one
    running, sends nothing as it is asked for. nor is it sent for a
    collection a `by/testItems` asks for, as one taking the tests to pytest's collection does,
    whose answer says it is coming, but for a project that answer is not of, as a request for one
    file takes every project to pytest's collection. it is sent once more after an answer that
    said no collection was coming, when one became due, or finished, before that answer was sent
- once a collection has finished, whether it changed the answer or not, so a client an answer
    told one was coming always sees it end, and once more after an answer that said one was
    coming, when it finished before that answer was sent
- once a collection an answer said was coming will not come, as one the tests being taken to
    the text ended
- once an edit, saved or not, changed the answer, as an edit of a file pytest collected makes the
    file `editedSinceCollected` and puts its tests at the declarations its text has

it has the `uri` of the file when the tests of that file were all that changed, and none when the
client should ask about the whole project again, as when a collection becomes due, or after one
that changed nothing. while the tests are read from the text, `collecting` stays `false`, so a
collection a `by/collectTests` asks for then is told of only as it ends. asking again asks for no
collection, so a client that asks each time it is told is told nothing more: for a save, it is
told a collection is coming, is answered with `collecting` `true`, is told the collection has
ended, and is answered with `collecting` `false`. a client is sent it only once it has been
answered about the tests, never before its first answer, nor before the answer to a
`by/testItems` that caused it. the one sent as a collection a `by/collectTests` waits for is
asked for, and the one sent as it ends, come before that request's answer (see
[collecting again](#collecting-again)). `initialize` says the server sends it, and takes
`testCollection` in a request, with `testItemsChanged` `true` under `experimental`

each file says where its tests are from as its `source`: `pytest`, or `static`, read from the
text by the server, which runs nothing. a file is one or the other, never both:

- in pytest's collection, a class or a test is at the declaration that starts on the line pytest
    has it at, whatever else the text declares under its name, and a case is at the parameter
    set it came from, wherever that is written, whatever a `pytest_generate_tests` hook does to
    other tests: `test_eq[2-3]` is at `(2, 3)`. the collection says which set that is where the
    one parametrization pytest made of the test was its own of a `parametrize` mark made in the
    case's `.py` file by a call of `pytest.mark.parametrize` that is given the mark's own
    arguments, none of them starred, and writes the sets out as a list or a tuple, which nothing
    changed since, on python 3.11 or later, which says where in a file the code it runs is. a
    `.by` module runs its transpiled python, whose places are not its text's. otherwise a case is
    at the parameter set the text has for it, and at none when the text has none, as for one a
    hook makes, one of a test a hook or a fixture's `params` parametrizes too, or one whose sets
    a hook changed. an item pytest has at no line of its file, and every item of a file that is
    `editedSinceCollected`, is at the declaration the text has for its node id. the ids and the order are
    pytest's: the files are in the order of their first tests, a file that only failed to collect
    after them, and a file read from the text after those, by its uri. within a file the tests are
    grouped under the classes they are collected in and the cases under their test, each group
    where its first item is, so where pytest interleaves them, as a parametrized fixture of a
    module's scope does, the cases of each test are in pytest's order under tests in the order of
    their first cases. an item whose node id is not its file's followed by `::`, as a plugin may
    make one, is in no file, and so not in the answer

- a file whose text differs from the text pytest collected from has `editedSinceCollected`
    `true`, whether the edit is saved or not, and still lists what was collected

- a file that failed to collect has an item of `kind` `error`, named by the file or the class
    that failed, with pytest's report as its `message`, its `summary` where pytest gives one,
    and as its `range` the line of the file the error was raised at, where there is one, or of
    an error pytest raised itself as it applied a `parametrize` mark, as of a name the test takes
    no argument for or an `indirect` name the mark does not parametrize, the call that made the
    mark, where that call is in the file, is given the mark's own arguments, none of them
    starred, and nothing changed the text since, on python 3.11 or later. an error the project's
    code raises as pytest reads the parameter sets, as a generator of them does, is at the line
    it was raised at. a `.by` module runs its transpiled python, whose places are not its text's.
    the report is as pytest alone makes it: by's own frames, through which `by run` imports a
    test module, loads a `conftest` or runs a package's `setup_module`, are left out as pytest
    leaves out a frame that sets `__tracebackhide__`, and taken for pytest's own where pytest
    leaves out its own, as its report of a `conftest` it cannot load starts after them. under
    `--fulltrace` and `--tb=native`, which show every frame, pytest's and by's are shown:

    ```json
    {
      "kind": "error",
      "name": "test_calc.py",
      "message": "tests/test_calc.py:3: in <module>\n    TOLERANCE = SETTINGS[\"tolerance\"]\n                ^^^^^^^^^^^^^^^^^^^^^\nE   KeyError: 'tolerance'",
      "summary": "KeyError: 'tolerance'",
      "range": {"start": {"line": 2, "character": 0}, "end": {"line": 3, "character": 0}},
      "selectionRange": {"start": {"line": 2, "character": 0}, "end": {"line": 3, "character": 0}},
      "unittest": false,
      "children": []
    }
    ```

    and for `@pytest.mark.parametrize("x", [1])` on the fourth line of `tests/test_noarg.py`,
    above a `def test_c():` that takes no `x`, as pytest 9 words it:

    ```json
    {
      "kind": "error",
      "name": "test_noarg.py",
      "message": "In tests/test_noarg.py::test_c: function uses no argument 'x'",
      "summary": "Failed: In tests/test_noarg.py::test_c: function uses no argument 'x'",
      "range": {"start": {"line": 3, "character": 1}, "end": {"line": 3, "character": 34}},
      "selectionRange": {"start": {"line": 3, "character": 1}, "end": {"line": 3, "character": 34}},
      "unittest": false,
      "children": []
    }
    ```

- a `.by` module that cannot be read, parsed or transpiled is collected as pytest collects a
    `.py` python cannot compile, and the rest of the project with it: importing it raises the
    error python raises for such a module, at its place in the `.by`, the parser's for one that
    does not parse, as `SyntaxError: Expected a parameter or the end of the parameter list`, a
    `SyntaxError` worded as by says why for one by refused to transpile, and what reading it
    raises for one that cannot be read. so a test module that is one, or that imports one as it
    is imported, is an error of its file, at the line it failed at, a `conftest.by` that is one
    stops pytest before it collects anything, and the test modules of a package whose
    `__init__.by` is one fail to import. a module that imports one only where a test runs is
    collected, and one pytest does not import, as one outside its `testpaths`, is in no file of
    the answer, though `by check` reports it

- an error's `summary` is what it was in one line, for a client to show where the whole
    `message` does not fit. it is what pytest's short test summary shows of the report after
    `ERROR <file> -`, and for a module that fails to import or to compile, of which that summary
    shows nothing, or an error that is a `SyntaxError`, the line python writes the error as, which
    pytest's report ends with, as `ModuleNotFoundError: No module named 'x'`. where there is no
    such line, as for a module that calls `pytest.skip` outside a test without
    `allow_module_level`, a module pytest imports as another of the same name, or a collector
    that gives its own report, there is no `summary`

- what failed to collect that is no file's, a directory, or what stopped pytest as it
    collected or once it had, such as a hook that raised, a `-k` it cannot read or an option
    `--strict-config` refuses, is in the answer's `errors`, beside what was collected, each with
    its `message`, and its `summary`, its `name` and the `uri` of its directory where it has
    them. the `summary` of a directory's error is as a file's, of a usage error, such as the `-k`
    or the option, the first line of pytest's error, and of an internal error, as a hook that
    raised, the line python writes its exception as

- read from the text, a file is what a run of pytest given no path, from the project's root as
    the collection is run, collects: an answer for every file leaves out a test module outside its
    `testpaths`, which such a run uses only when the project's root holds its configuration, or
    the paths its `addopts` gives, one below a directory its `norecursedirs` names, and one a
    `collect_ignore` or `collect_ignore_glob` of a `conftest.py`, or an `--ignore` or
    `--ignore-glob` of its `addopts`, leaves out, which a request for that file alone still
    answers, as a run given its path collects it. where `by check` proves pytest fails to collect
    a file, as `invalid-parametrize`, `marked-fixture` or `unknown-mark` reports, its tests are
    one item of `kind` `error` in their place, named by the file, with what `by check` says as
    its `message` and its `summary`, and where it says it as its `range`, and where it proves
    pytest fails to collect a class, the class is such an item, named by the class, after the
    other items collected where it is

- the tests of a file django's runner runs are read from the text (see
    [what runs a file's tests](#what-runs-a-files-tests))

when pytest cannot collect, the tests of every file are read from the text, and the answer says
why as `collectionUnavailable`: the interpreter cannot be found or cannot import pytest, its
pytest is older than 8.0, or pytest stopped before it collected anything, as an option it does not
take, a `conftest` that fails to import, or a plugin's `pytest_configure` that raises or calls
`pytest.exit` stops it, which it says with pytest's error first, without what pytest writes
before it, as
`pytest stopped before it collected anything: unrecognized arguments: --no-such-option`,
followed by the configuration file and root directory pytest names. when pytest collects nothing
as it is asked to, as `--markers` has it, the answer says so, with the exit code it ended with

an error `by check` reports stops no collection, in a `.by` module or a `.py` one, though `by run`
runs nothing of a project one of whose `.by` modules does not check, and a `.by` module that
cannot be transpiled is collected as one python cannot compile. collecting imports every test
module and `conftest`, which runs the project's code, so in a workspace the client does not trust
(`untrustedWorkspace`) nothing is ever collected, and the answer says so the same way

### what the collection wrote

`by/testCollectionOutput` answers what the last collection of a project to have finished wrote
and how it ran, whatever it found, for a client to show beside an error or a
`collectionUnavailable`. its `uri`, a file or a directory of the project, as `by/testItems` is
given a file, names the project whose root is the closest above it:

```json
{"uri": "file:///p/tests/test_calc.by"}
```

without it, or with no parameters at all, the answer is of the first project by its root, the one
project of a workspace of one folder, and for a `uri` no project holds it is `null`:

```json
{
  "command": ["/p/.venv/bin/by", "collect-tests", "--out", "/tmp/by-collect-x1/collected.json", "--until-stdin-closes", "--python", "/p/.venv"],
  "cwd": "/p",
  "exitCode": 0,
  "durationMs": 1234,
  "startedAt": "2026-12-06T10:15:30.123Z",
  "output": "tests/test_calc.by::test_add\n\n==================================== ERRORS ====================================\n...",
  "cut": false
}
```

- `command` is the command line the server ran, in `cwd`, the project's root, as its arguments,
    the program first. the file after `--out` is a temporary file of the server's, removed once it
    is read, and `--until-stdin-closes` has the collection end with the server, so it runs again by
    hand with a path of one's own after `--out` and without `--until-stdin-closes`. the server
    gives `--python` only for an environment the editor chose, and without it the interpreter is
    the one `by run` finds, from the project and the environment variables the server was started
    with. it collects as `pytest --collect-only -q --maxfail=0` in the project staged as `by run`
    stages it, with pytest's cache in a directory of its own
- `output` is everything the collection wrote, in the order it was written: by's own output as it
    staged the project, as `by check` writes what it reports, then what pytest and the project's
    code wrote on standard output and error, where pytest captures none of it, and pytest's report
    of what it collected, the errors among it, as a run of pytest ends with it. of more than
    256 KiB, the first 16 KiB and the last 240 KiB are kept, with one line between them,
    `… 123 bytes cut …`, and `cut` is `true`. neither part splits a character
- `exitCode` is the exit status of `by collect-tests`: `0` whenever it wrote what pytest
    collected, errors among it, or why the tests cannot be collected, which `by/testItems` tells,
    and another only where `by` itself failed. `durationMs` is how long it ran, and `startedAt`
    when it started, in RFC 3339
- a collection that could not be started has `output` saying why, and no `exitCode`,
    `durationMs` or `startedAt`. in a workspace the client does not trust, while the tests are to be
    pytest's, the answer is the one `collectionUnavailable` gives, with no `command` either

the answer is `null` before any collection of the project has finished, and is never part of
`by/testItems`

the client setting `testCollection` chooses where the tests are from: `"pytest"`, the default,
or `"static"`, which collects nothing but on request (see [collecting again](#collecting-again)).
a request's own `testCollection` comes before the setting,
and the tests stay where the latest request for every file took them from: from where it asked,
or from where the setting says when it did not ask. what the server collects and what it tells the
client of follow them, so a request for `"pytest"` has every project collected and kept
collected, and a later one that takes them to the text, asking for `"static"` or not asking while
the setting is `"static"`, ends every collection but one a `by/collectTests` waits for, and has
nothing collected until one takes them to pytest's collection again, but on request. before the
first request the setting says where they are
from. a request with a `uri` answers that file from where it asks, or from where the tests are
when it does not ask, and moves nothing, but for one that asks for `"pytest"` while the tests are
read from the text, which needs a collection and takes them to pytest's collection as a request
for every file would. so in a session whose setting is `"static"`, a request for one file asking
for `"pytest"` and a request for every file asking for nothing take the tests back and forth, and
each ends the collection the other started. the server never changes the setting

### collecting again

`by/collectTests` has pytest collect the tests again at once, as for a change the server does
not see, such as a package installed in the environment, and answers once that collection has
finished. its `uri`, a file or a directory, names the project whose root is the closest above it,
as for `by/testCollectionOutput`. without it, with `null` or `{}` as the parameters, or with no
parameters at all, every project is collected, where `by/testCollectionOutput` answers about the
first. any other field, or parameters that are not an object, such as `[]`, are refused with
`InvalidParams`:

```json
{"uri": "file:///p/tests/test_calc.by"}
```

the answer is what `by/testItems` answers for every file of the project, or of every project, with
the tests as pytest's collection has them, wherever the tests are taken from otherwise, and `null`
for a `uri` no project holds, for which nothing is collected:

```json
{
  "files": [
    {
      "uri": "file:///p/tests/test_calc.by",
      "runner": "pytest",
      "source": "pytest",
      "tests": [{"kind": "function", "id": "test_add", "name": "test_add", "unittest": false, "children": []}]
    }
  ],
  "collecting": false,
  "errors": []
}
```

- the collection starts at once, and ends the one running for the project, as a change does, with
    every process it started, so the answer is of the project as it was when the client asked:
    the request is answered once that collection, or one that took its place, has finished. a
    collection a change asks for after the request takes its place, as does the one a second
    request asks for, and each request is then answered from that one
- the request waits for as long as the collection runs, with no time limit: one whose collection
    never ends is answered only once the client cancels it, or the server shuts down
- `collecting` is `true` in an answer of `by/testItems` until the collection has finished, and the
    client is sent `by/testItemsChanged` as the collection is asked for, when none was coming, and
    as it finishes, as for any collection, both before the answer to the request. the answer's own
    `collecting` says whether another is coming already
- while the tests are read from the text, it is the one collection that runs, and it moves
    nothing: `by/testItems` goes on reading the text, with `collecting` `false`, so the client is
    sent `by/testItemsChanged` only as the collection finishes, the answer is where what it
    collected is told, and `by/testCollectionOutput` answers what it wrote. the tests being
    taken to the text, as by a request for `"static"`, leave it running while the request waits
    for it
- when pytest cannot collect, the answer reads every file's tests from the text and says why as
    `collectionUnavailable`, as `by/testItems` does. in a workspace the client does not trust
    nothing is collected, and the request is answered at once in the same way
- a client that cancels the request is answered with the error `RequestCanceled`, as for any
    request, and the request waits for nothing from then on. while the tests are taken from
    pytest's collection, the collection goes on, and `by/testItems` answers from it once it has
    finished. while they are read from the text, it is ended, unless another request waits for it
- the server shutting down ends the collection, and answers the request with the error
    `ServerCancelled`. when the server has too many requests queued to put the answer together
    once the collection has finished, it answers with the error `RequestFailed`, and the
    collection is kept, as for any other: `by/testItems` answers from it

`initialize` says the server answers it with `collectTests` `true` under `experimental`

### the autouse fixtures of a test

`textDocument/codeLens` gives each test pytest collects one lens, on the test's
first line, its decorators included, naming the autouse fixtures pytest sets up
for it: `autouse: freeze_time, reset_cache`. which those are is said in
[pytest support](../basedpython/frameworks/pytest.md#fixtures-and-dependency-injection).
its command is `editor.action.showReferences`, with the document, the lens's
position and the place each fixture is declared, in the order of the names, so
a client that knows that command goes to the one fixture or offers the several.
the fixtures are declared in other files, so when a change on disk changes what
the server answers from, it sends `workspace/codeLens/refresh` to a client that
supports it

### the cases of a parametrized test

```py
@pytest.mark.parametrize("x", [1, pytest.param(2, id="two")])
def test_x(x): ...
```

in `by/testItems`, a test pytest parametrizes has its cases as children, each of `kind`
`case`, named and identified as pytest names it, in the order pytest makes them. this is what
they are when the tests are read from the text, with `testCollection` `"static"`:

```json
{
  "kind": "case",
  "id": "test_x[two]",
  "name": "test_x[two]",
  "range": {"start": {"line": 0, "character": 34}, "end": {"line": 0, "character": 59}},
  "selectionRange": {"start": {"line": 0, "character": 34}, "end": {"line": 0, "character": 59}},
  "unittest": false,
  "children": []
}
```

nothing is run to find them: they are read from the test's `parametrize` marks, its class's
and its module's `pytestmark`, and the `params` of a fixture it uses, as pytest 9.1 and later
makes them, ids from `ids=` and `pytest.param(id=...)` included. `range` and
`selectionRange` are the parameter set a case comes from, and are left out when it comes from
more than one, as with stacked marks, from a fixture's `params`, or from a mark written in
another file

an id is made only of a value written out: a literal, an operation on literals, a name the
module binds once to one, or a class, function or enum member it defines. a value read through
a declaration, a `cast`, a call's return type, `TYPE_CHECKING`, the python version or platform,
or a name another module binds gives the test no cases, as what it holds when pytest runs may
not be what the checker says

a test lists no cases when they cannot be known without running pytest: a
`pytest_generate_tests` hook of a plugin, of a `conftest` serving its directory or of the
module, a `pytest_make_parametrize_id` hook of a plugin or of any `conftest`, ids made by a
callable, parameter sets made by code rather than written out, a `usefixtures` mark on a
parameter set, which fails the module, a decorator that may change the test, a mark or fixture
parametrizing with a scope wider than the function, whose cases pytest reorders across tests,
more than one parametrized fixture, or a pytest older than 9.1

pytest-asyncio's own `pytest_generate_tests` is read rather than run, for its releases 1.4 and
1.5: it parametrizes an `async` test only by the loop factories a
`pytest_asyncio_loop_factories` hook gives. with no such hook every test lists its cases, and with
one an `async` test pytest-asyncio runs lists none, while every other test still lists its own. any
other release of pytest-asyncio hides every case

what may have pytest-asyncio stop pytest collecting tests hides their cases too. an `asyncio` mark
on an `async` test given anything but a `loop_scope` naming a scope may fail the collection of the
test's module or class, and an asynchronous generator test pytest-asyncio runs fails it where
`filterwarnings` or a `-W` of `addopts` may make an error of the warning it issues: no test of such
a module lists its cases. a configuration whose `asyncio_default_fixture_loop_scope` or
`asyncio_default_test_loop_scope` is not one pytest-asyncio takes, or whose `asyncio_default_fixture_loop_scope` is
unset while the warning pytest-asyncio issues of that may be made an error, aborts the session, so
no test lists its cases under it

### what runs a file's tests

each file `by/testItems` answers has a `runner`: `django` for `manage.py test`, and
otherwise `pytest`, and a file of a django project has the uri of that project's
`manage.py` as its `manage`, whichever its runner is:

```json
{
  "files": [
    {
      "uri": "file:///p/backend/polls/tests.py",
      "runner": "django",
      "manage": "file:///p/backend/manage.py",
      "tests": []
    }
  ]
}
```

a django project is the directory of a script named `manage` that points
`DJANGO_SETTINGS_MODULE` at a module, and everything below it. there can be several, and
a file is in the nearest. its tests are django's to run where nothing sets django up for
pytest, which one of these does:

- pytest-django, installed in the environment the file is checked against, or declared by
    a `pyproject.toml` between the file and the root of the checked project, in its
    dependencies, an extra or a dependency group
- `DJANGO_SETTINGS_MODULE` in the pytest configuration nearest the file, which is
    pytest-django's option
- a `conftest` of the file's, in its directory or one above it up to the root of the
    checked project, that calls `django.setup`

and the tests of a directory below `manage.py`'s are pytest's where that directory has a
pytest configuration of its own, or a `pyproject.toml` that declares pytest

the tests listed are the ones that runner collects. django's collects the methods of
`unittest.TestCase` subclasses alone, of the files whose names match `test*.py`, the
`tests.py` that `startapp` writes among them, and a `.by` by the name of its `.py`. a
runner the `TEST_RUNNER` setting of the file's project names goes by another pattern
where its `__init__` writes one out: `self.pattern = "check_*.py"` once it has called
`super().__init__(...)`, or `super().__init__(pattern="check_*.py", ...)`. where it makes
the pattern in some other way, or does not extend django's, the default is gone by. a
test is listed where it is declared: a class lists none that it inherits, though it runs
them, and a file is listed whether or not a directory above it is a package, which only a
run that names it can reach it without

an item django's runner runs is one whose `unittest` is `true`. a class's is `false`: it
is its methods that are marked

## endpoints

`by/endpoints` answers an editor's endpoints view: every HTTP route the project
serves, from FastAPI and from django. it takes `{}` and answers a list, from every
project in the session, ordered by path and then by method, each

```json
{
  "framework": "fastapi",
  "methods": ["GET"],
  "path": "/v1/items/{item_id}",
  "handler": {
    "name": "app.items.read_item",
    "uri": "file:///project/app/items.by",
    "range": {"start": {"line": 6, "character": 0}, "end": {"line": 8, "character": 22}},
    "selectionRange": {"start": {"line": 7, "character": 4}, "end": {"line": 7, "character": 13}}
  },
  "declaration": {
    "uri": "file:///project/app/items.by",
    "range": {"start": {"line": 6, "character": 1}, "end": {"line": 6, "character": 25}}
  },
  "application": {
    "name": "app.main.app",
    "uri": "file:///project/app/main.by",
    "range": {"start": {"line": 4, "character": 0}, "end": {"line": 4, "character": 15}},
    "selectionRange": {"start": {"line": 4, "character": 0}, "end": {"line": 4, "character": 3}}
  }
}
```

`framework` is `fastapi` or `django`. `methods` are upper case, and empty for a
route that serves every method, as each of django's does. `path` is the whole
path, every prefix the route is mounted under included, with its parameters as
the route writes them, `{item_id}` or `<int:pk>`; a `re_path()` pattern is
joined to its prefixes with each part's `^` and `$` anchors dropped. `handler` is
the function, or for a django view built by `as_view()` the class, with its
qualified name as `name` (absent where it has none, as `application`'s may
be), its whole declaration as `range` and its name as
`selectionRange`; `declaration` is where the route is declared, the decorator
without its `@`, the `add_api_route(...)` or the `path(...)`; `application` is the
FastAPI application that serves it, or the urlconf module django starts at, and
is absent for a route on a router no application includes. a route served under
two applications, or mounted twice, is listed once for each path.

every part is read through what the code means. a FastAPI route is a decorator,
or an `add_api_route` call, that resolves to a method of `fastapi.FastAPI` or
`fastapi.APIRouter`, `get` to `trace` for that method and `api_route` for its
`methods=` (GET without it), however the application or router is named or
imported; a router's routes are mounted by an `include_router` handed the same
router, under the include's `prefix` and the router's own `APIRouter(prefix=)`,
through any number of routers between it and an application. a django route is
an entry of a urlconf module's `urlpatterns` that calls `django.urls.path` or
`re_path`, read from the module `ROOT_URLCONF` names, or, in a project whose
settings name none, from every module with `urlpatterns` that no other includes;
an `include()` is followed to the module a string names, a module object, a list
of patterns, or the patterns of a `(patterns, app_name)` pair. a path, a prefix
or a method that is not a string ty knows exactly — a literal, or a constant
holding one — leaves its route out rather than listing it at a path it may not
have, and so does a FastAPI router built somewhere other than where it is
assigned, and a route whose handler, declaration or application cannot be opened

## django structure

`by/djangoStructure` answers an editor's django structure view: each django project of
the session, with the apps it installs and what django makes of each. it takes `{}` and
answers `null` when no project has a settings module, and otherwise
`{"projects": [...]}`, one project for each `manage.py` that points
`DJANGO_SETTINGS_MODULE` at a settings module, or for the one settings module another
script names where no `manage.py` does:

```ts
type Symbol = { name: string; uri: string; range: Range; selectionRange: Range }

type DjangoProject = {
  settings: Symbol            // the settings module, by its dotted name
  urlconf?: Symbol            // the module ROOT_URLCONF names
  manage?: Symbol
  apps: DjangoApp[]           // INSTALLED_APPS, in their order
  commands: { name: string; app: string; help?: string; symbol?: Symbol }[]
  databases: { alias: string; engine: string; name?: string; host?: string; port?: string; user?: string; symbol?: Symbol }[]
  undecided?: string[]        // settings whose value can't be told in full: "INSTALLED_APPS"
}

type DjangoApp = {
  label: string               // "polls", "auth"
  name: string                // "polls", "django.contrib.auth"
  config?: Symbol
  module?: Symbol
  external: boolean
  models: { symbol: Symbol; abstract?: boolean; proxy?: boolean; fields: DjangoField[]; admins: Symbol[]; inAdmin?: boolean }[]
  admins: { symbol: Symbol; models: string[]; registered?: boolean; inline: boolean }[]
  views: { symbol: Symbol; kind: "function" | "class"; routes: string[]; templates?: Symbol[] }[]
  forms: Symbol[]
  serializers: Symbol[]
  receivers: { symbol: Symbol; signal: string; sender?: string }[]
  commands: Symbol[]          // management/commands/<name>.py, by command name
}

type DjangoField = {
  symbol: Symbol
  kind: string                // "CharField", "ForeignKey"
  type?: string               // "str", "Question"
  inheritedFrom?: string      // "app_label.Model" of the abstract model it is copied from
  relation?: { kind: "foreignKey" | "oneToOne" | "manyToMany"; target: string; targetSymbol?: Symbol; relatedName?: string }
}
```

every symbol is located as `by/endpoints` locates a handler: `range` the whole
declaration, `selectionRange` its name, and a module at its start. the apps are
`INSTALLED_APPS` in order, each resolved as django's `AppConfig.create` resolves its
entry: a package whose `apps` module holds one `AppConfig` subclass that does not say
`default = False`, or else one that says `default = True`, or the dotted path of a config
class; `label` and `name` are the config's. an app outside the project is `external`, and
lists its models only.

what django registers is what running its modules registers, so only the modules django
imports count, in the order it imports them: the settings module, each installed app's
module and its `apps` module, each app's `models` module, what each app config's `ready`
imports, the `admin` module of every installed app where the admin's autodiscovery runs
(`django.contrib.admin` installed with its default `AdminConfig`, or `admin.autodiscover()`
called), and last `ROOT_URLCONF`'s url tree, each with whatever it imports, `include("...")`
and `import_module("...")` among it. of each module, what python runs as it imports it is
read: its top level and its class bodies, not its function bodies, and code in a branch whose
test can't be told, a loop or an `except` clause may or may not run. a module of the
project's, or of an installed app's package, is read, each from the module python imports
rather than a stub beside it; a library's other modules are taken to register nothing with
django.

an app's models are the model classes the modules django runs make, in the order they run; a
model is listed under its `Meta.app_label`, or the app whose package holds it, and a model
another stands in for, as `auth.User` does where `AUTH_USER_MODEL` names another model
(its `Meta.swappable`), is not listed. `abstract` and `proxy` are left out where whether
django makes it so can't be told. its `fields` are those django gives it as its own, in
the order django keeps them, those copied from an abstract model first with
`inheritedFrom`; `type` is what reading the field off an instance gives, which only a
field class that says so declares (django-stubs do, django's own source does not). a
relation's `target` is the model its `to` argument names, a string such as `"self"` or
`"app_label.Model"` resolved as django resolves it, and `relatedName` is the accessor
django adds to the target, the default `<model>_set` included, an `%(app_label)s` in the
related name formatted with the model's app label, and left out for a hidden relation, a
symmetrical many-to-many to its own model, and an abstract model; it is the accessor the
checker gives the target. `admins` and `inAdmin` are what `admin.site` holds
once django is set up: each registration that runs, `@admin.register(...)` or
`site.register(...)`, with `site.unregister(...)` undoing one, a registration with another
site leaving it alone. `admin.site` is the `LazyObject` django makes it, so without
django-stubs a call of its `register` is read as the `register` of the site class the
admin app config's `default_site` names. `inAdmin` is left out where a registration that
may or may not run, or can't be read, may register the model, and an admin class says
`registered: false` only when every registration could be read and none registers it.

an app's views are the functions and classes a route of `ROOT_URLCONF`'s url tree reaches,
read as `by/endpoints` reads it, with every path that reaches each, and the templates it
renders: for a class, the `template_name` a route's `as_view(template_name=...)` gives it or
else its own, or where it overrides `get_template_names()`, the strings that returns; for a
function, its `render(request, "...")`, `render_to_string("...")` and
`TemplateResponse(request, "...")` in its own body; each found as the template loader finds
it, and `templates` left out where what a view renders can't be told. forms are the subclasses of django's `BaseForm`,
serializers those of rest framework's `BaseSerializer`, receivers the functions a
`@receiver(...)` or a `signal.connect(...)` that django runs connects, with the signal by its
name when it is django's own and its dotted path otherwise, and commands an app's
`management/commands` modules. the project's `commands` are every command `manage.py` runs, as django's
`get_commands` finds them, an app earlier in `INSTALLED_APPS` taking a name from a later one,
and `databases` are `DATABASES` as the settings write them, without a password; a sqlite
`name` is the file the settings build from `__file__` through `pathlib` or `os.path`.

every part is read through what the code means: a class's role is a base it inherits from,
a registration, a receiver or a render a call that resolves to django's own function or
method, whatever name it is imported as, and a setting the value running the settings
module gives it: assignments, `+=`, `list.append`, `extend`, `insert` and `remove`,
`dict.update`, item assignments, `from .base import *` and the other imports of the
project's own modules, a branch taken where the checker knows its test, and django's
default from `django.conf.global_settings` for a setting the module leaves alone. where
python may or may not run what changes a setting, or a setting's value is handed to code
that is not read, its value can't be told, and the setting is named in `undecided`: what is
read from it, such as the apps an `INSTALLED_APPS` holds besides one that can't be read or
found, may be missing some of it. what cannot be told is left out rather than guessed: an
app whose config cannot be decided, a model whose abstractness or app cannot be read, a
field django may or may not give a model, and a relation whose target is not a model or a
string naming one

an edit that lands while the structure is worked out has it worked out again on the edited
project, as a check of the workspace is, rather than answered with `content modified`

the first structure a server is asked for is worked out in a copy of the project read afresh,
open documents as the editor holds them, which works it out several times faster and is dropped
once it has answered. the server's own database starts working the structure out at the same
moment, in the background, and every later request is answered by it, sharing what it has worked
out so far, so that an answer after an edit reuses what the edit left standing

a structure worked out from what is saved is kept for a later server, which gives it, until its
own database has worked the structure out, rather than work it out again while every file, directory and missing module it was worked out from is as it
was, and `by`, the project's settings and the environment are the ones it was worked out with:
an edited module, a package installed, removed or edited, or a module created where it would
shadow one django imports each make it no answer. it is kept in the user cache directory `by`
shares with ty (`$XDG_CACHE_HOME/ty`, else `~/.cache/ty`, or `%LOCALAPPDATA%\ty\cache` on
windows), in `basedpython-answers`, never in the project: the 16 most recently used answers of
each project, and none of a project no server has kept or given one for in 30 days. delete
`basedpython-answers` to empty it

## merges and diffs

an editor's merge and diff tools compare versions of a file no document holds, so
these requests take texts, and an optional `uri` naming the file they are versions
of: its extension says how they are parsed (python without one), and the isort
configuration `by lint` reads for it sorts imports (the first project's root's
without one).

`by/resolveMergeConflicts` takes the merge's three versions, `base`, `ours` and
`theirs`, each a whole file, and `conflicts`, the lines each conflict spans in
each version, `{"base": {"start": 3, "end": 3}, "ours": {"start": 3, "end": 5}, "theirs": {"start": 3, "end": 4}}`, 0-based with `end` excluded. it answers, for
each conflict in order, the text that replaces its lines, or `null` where it
cannot be resolved. a conflict is read as what its lines hold in each version's
whole syntax tree, and is resolved only where the lines are in the same body or
display in all three versions, and the two sides' changes provably touch nothing
in common:

- import statements: every import either side added, without those either side
    removed, written as the isort configuration sorts and writes them. refused
    when both sides changed what one name is bound to differently, when the result
    binds one name to two things (`from a import x` and `from b import x`), when a
    side imports a name the other side binds elsewhere other than by an import of
    the same thing, when either side has a star import among them, and when a
    comment is among them
- functions and classes, methods among them, that each side added: each kept
    where it was added, at least two blank lines apart at the top level and one
    elsewhere. refused when a side changed or removed a statement or added
    anything else, or added a name the other side's version binds anywhere in that
    scope, in any form, or, in a class, assigns as an attribute anywhere in the
    file; a star import in that scope refuses too. what both sides added first or
    last in one place is kept once. definitions both sides added differently in
    one place are kept, ours first, only when running each binds its name and does
    nothing else: no decorator, no base class or class keyword, and every default
    and annotation a name or a literal
- elements of a list, set, tuple or dict display, or of a decorator list, that
    each side added in a different place: each kept where it was added. refused
    when both sides added different elements in one place, since a display
    evaluates and keeps its elements in order and decorators apply in order, so
    `__all__` entries both sides append are left to you, and when a side changed
    or removed one, two elements share a line, an element that would no longer be
    last has no comma after it, or both sides add one key of a dict
- sides whose statements or elements are the same syntax tree with the same
    comments, which differ only in formatting: ours

anything else is `null`: lines that are not whole statements or whole elements,
and two sides that changed one statement, as `LIMIT = 20` and `LIMIT = 30` did.

`by/reconcileMergeImports` takes the merge's three versions, `base`, `ours` and
`theirs`, `merged`, the file the merge wrote, and `markerSize`, the size of the
conflict markers it may still have (7, as git writes them, without one; at least
1), and answers `{"edits": [...], "choice": null}`: the text edits to `merged`
that make its module-level imports say what its code reads. a line merge can be
clean and still break a file: ours removes the last function reading `json` and
`import json` with it, theirs adds another function reading `json`, and git
writes, without a conflict, a file that reads `json` and does not import it. the
versions' imports say where each name comes from, and the type checker says what
`merged` reads:

- a name `merged` reads where nothing binds it, resolved as go to definition
    resolves it where it is read, is imported as the versions import it, where
    ours and theirs between them import it from exactly one place, or, where
    neither does, the base does. a parameter of another function binds nothing
    where module code reads the name. nothing is added where no version imports
    it, or where `merged` has a star import, which may bind it. a name `__all__`
    lists that the module does not bind counts as read
- an import a side removed that nothing in `merged` reads, as the type checker's
    `unused-import` decides it, is removed: a mention in a docstring or a comment
    is not a read, and in a python file an annotation in quotes is. imports no
    side removed stay, re-exports and imports for their side effects among them
- an added import goes where the isort configuration for the file sorts it, as
    the editor's other quick fixes add theirs, in the file's line ending; a removed
    one goes as `unused-import`'s fix removes it. no other line is written again,
    so imports a file keeps out of isort's order stay as they are

`merged` is read as a file of its project, so what its imports give it is what
the project gives it. where it still has conflicts, it is read as it would be
with each resolved to ours and with each resolved to theirs, so that whatever is
chosen has its imports, and only lines outside the conflicts are edited

where ours and theirs import a name `merged` needs from different places, or
`merged`'s imports bind one name to two things where no version bound it to both,
nothing here can say which the code means: the answer has no edits and a `choice`,
`{"name": "x", "imports": [{"version": "ours", "statements": [...]}, {"version": "base", ...}, {"version": "theirs", ...}], "position": {...}, "bindings": [...]}`:
each version's import statements binding the name, as it writes them with any
comment on their line, where in `merged` the import belongs, and the ranges of the
lines of `merged`'s import statements that bind that name and nothing else, which
whatever is chosen replaces. `merged`, or a version, that does not parse is
answered with no edits. [`by merge-driver`](../basedpython/cli-reference.md#by-merge-driver)
does the same for a merge git runs, where no merge window ever opens for a file
git merges cleanly

`by/gitMergeIntegration` takes `{"uri"?: "…", "enable"?: true}`, a file or
directory of the project asked about (the first project's without one), and
answers whether git merges it with [`by merge-driver`](../basedpython/cli-reference.md#by-merge-driver),
`{"enabled", "repository", "gitVersion", "gitSupported", "attributes", "missingAttributes", "driver", "driverFound", "driverCurrent"}`:
whether every path the driver is for is merged by a driver that is there,
whether the project is in a git work tree, the version of the git on the language
server's `PATH` as `git version` writes it, whether that git is 2.44 or later, the
first that gives a merge driver what `by merge-driver` needs, the uri of its
`.gitattributes`, the patterns git does not merge with the driver, the command
`merge.by.driver` runs (`null` where it is not set), whether the `by` it names is
there, and whether the command is the one setting up writes, with its fallback to
git's own line merge, rather than one an older `by` wrote. with `"enable": true`
it first sets the integration up as
[`by init --git-merge`](../basedpython/cli-reference.md#by-init) does, the driver naming the
`by` the language server is, and fails for a project outside a git work tree, for
a git older than 2.44, and where its `.gitattributes` is there but cannot be read.
it answers `null` without a project

`by/diffIgnoredRanges` takes `{"text": "…"}` and answers what a diff ignoring
imports and formatting may ignore in it, `{"imports": [...], "formatting": [...]}`,
each a list of ranges. `imports` is each import statement, wherever it is.
`formatting` is the text python's tokenizer discards without its being
significant: whitespace between two tokens of a logical line, the line breaks and
indentation of a line continued inside brackets or after a backslash, and blank
lines. the indentation a logical line starts with is not formatting, since it
says which block the line is in, and nor is anything inside an f-string or a
t-string, where `f"{x = }"` prints the spaces around its `=`. two texts that
differ only in what is ignored tokenize alike. a change that is formatting
across lines, as rewrapping a call is, is ignored only where each side's
whitespace is, which is as much as one text can say: whether two texts differ
only in formatting is a question about both, which `by/resolveMergeConflicts`
answers for a conflict

## override and implement members

an editor's *override methods* and *implement methods* ask twice: once for what
the class can override, to let its user pick, and once for the declarations of
the ones picked. a code action cannot carry that, since its edit is worked out
before anything is picked

`by/overridableMembers` takes a position in a class — its header, its body, or
an indented line below its last statement, where a new member would go — and
answers the class's name and the methods it inherits without defining them, in
MRO order of the superclass each comes from. each comes with that superclass and
its module, whether it is `abstract` where it is inherited from (what
`abstract-instantiation` counts as left unimplemented, so the ones *implement
methods* offers), whether it is a `method`, a `classMethod` or a `staticMethod`,
and its `signature`: the declaration that would be written, from its name on.
`object`'s methods are listed, last; a `final` or `private` method, and the
constructors and the methods they call, are not. the answer is `null` where
there is no class, and for a file that is not basedpython

`by/overrideMembers` takes the same position and the names picked, and answers
the edits that write their declarations, in the order they were listed:

```by
from pathlib import Path

class Square(Shape):
    side = 1.0

    override def area(self) -> float:
        ...

    override def save(self, to: Path):
        super.save(to)
```

each is declared `override`, with `class`, `static`, `async` or `protected` when
the method it overrides is — an async generator is not `async`, and returns the
generator its call makes — and with the signature the class inherits: a generic
superclass's type parameters filled in the way the class fills them, a method's
own type parameter renamed where it would hide one of the class's, an
overloaded method's overloads one declaration each. a type the file does not
reach yet is imported, and one it cannot name at all is left out, since a
parameter left unannotated takes the annotation of the one it overrides. a
default that is a value is left out of a method with a body for the same
reason, and one that is an expression is written as its base wrote it, with
each name in it imported, or written through its module where the file means
something else by it. the body
calls the method through `super`, or a static method, which has no `super`,
through its class's name; a method that is abstract has nothing to call, and
its body is `...`, which the checker reports until it is written. `-> None` is
not written

the declarations go after the statement the position is in or follows, or at the
end of the body for a position in the header, and replace a body that is only
`pass` or `...`. the answer's `selection` is the first declaration's body as a
range in the text the edits leave behind, which is where the user goes next. it
is `null` when none of the names is a method the class could override

## imports

an `unresolved-reference` is offered an import for every module with a member
of that name. when there is exactly one, its quick fix carries
`{"unambiguousImport": true}` in its `data`: nothing is left to choose, so an
editor may add it as the code is typed, the way IDEs add unambiguous imports on
the fly. `isPreferred` does not say this — every import that resolves a name is
preferred, since each properly fixes the diagnostic — and the mark changes
nothing for a client that does not read it

code copied from one module and pasted into another needs the imports it was
written against. `by/copiedImports` takes the copied text and the position in
the document it was copied from, one piece per caret, and answers each name the
text uses that the document's global scope binds there: `name`, the absolute
`module`, and the `member` imported from it, absent when the name is the module.
a name the text binds itself, a local of the scope it came from, and a builtin
are not answered. it takes the text rather than a range because a cut takes the
text out of the document, while the scope it was cut from still binds what its
names meant. `by/pastedImports` takes those imports, the document they were
pasted into and the range the paste now occupies, and answers the ones whose name
is not bound in the scope the paste landed in, with edits that add all of them.
a name bound there to something else is left alone, and so is an import of the
document's own module or of a module it cannot resolve. the edits of some of the
imports are not some of the edits — two imports from one module go into one
statement — so a client that lets its user choose asks again with the ones
chosen. both take `textHash`

## unreachable code

code that can never run is reported as a hint: one diagnostic per range, with
severity `4` (hint), the tag `1` (`Unnecessary`) and the code
`unreachable-code`, for an editor to grey out or fade. the code tells the hint
apart from an unused name's, which has none; it names the hint and no rule. the
type checker does not report unreachable code, so no configuration selects it,
`by/rules` does not list it, `by/explainRule` answers `null` for it, and a
`# ty: ignore[unreachable-code]` comment names an unknown rule rather than
hiding it. its message is `Code is always unreachable` where no environment could
reach it — after a `return`, a `raise`, a `continue`, or a call that never
returns — and
`Code is unreachable\nThis may depend on your current environment and settings`
where the environment or the types decide it, such as a `sys.version_info` or
`sys.platform` branch, `TYPE_CHECKING`, or a condition a type rules out

a call that never returns ends the flow where it is made, inside a larger
expression too. what the statement would have evaluated after it is reported as
well, in as many ranges as it takes, several on one line:

```python
def f():
    print(exit())   # `print(` and `)`: the call to `print` is never made
    return          # unreachable
```

a call whose arguments never finish being evaluated is never made, and its
callee is reported with its parentheses — `print(` in `print(exit())`,
`obj.method(` in `obj.method(exit())` — when the callee only looks something
up: a name, an attribute of one, or one subscripted with a constant or a name,
`handlers["k"](`. python looks it up before the arguments, but the lookup is
reported as part of the call it names, which is never made. a callee that calls
or computes something of its own, `f()` in
`f()(exit())` or `xs[i()]`, did that, and is not reported, nor is an argument
evaluated before the one that never returns, `a()` in `print(a(), exit())`.
the other parts reported are the operation each enclosing expression would have
performed with the call's value and the operands it would have evaluated next —
`+` and `+ b` in `x = a + exit() + b`, and `x =`, since the store is never made —
the keyword of a `return`, a `raise` or a `del`, and the header of a `for`, a
`with` or a `match` around the call. each range is trimmed of the whitespace
around it, and parentheses written around an operand stay with the operand. an
operand that is not a callee is never reported, even a lookup: `a` in
`a + exit()` and `d` in `d[exit()]` are values the program already has, and a
decorator is not reported, since a `def` or a `class` is not read this way

a call counts only where the statement certainly makes it: not in the right
operand of `and`, `or` or `??`, a branch of a conditional expression, a lambda's
body, anything of a comprehension but its first iterable, an optional chain past
its `?.`, an `assert`, or the test of an `if` or a `while`. a lambda's defaults
and the value of a `cast` count, since they are evaluated where they are
written. and a call inside a larger expression ends the flow only when its callee
says that it never returns — a function declared to return `Never` or whose body
never completes, or a value declared with a type whose call returns `Never`, as
the builtin `exit` is — not when a generic call's result is merely specialized to
`Never`

## a module that does not transpile

a document's diagnostics include what stops it being transpiled, as the
diagnostic `by build` and `by run` stop on. a refusal is about how a module
lowers rather than what it means, so the check has nothing to say about it:

```by
from typing import Optional  # error: [transpile-refused]

x = Some(3)
print(x!)
```

checks clean, and binds `Optional`, the name the runtime helper behind `Some`
is provided under. a star import binds what the module it imports exports, so
`from typing import *` is refused for the same module. the code is
`transpile-refused` for a module the transpiler
declines to lower, `invalid-syntax` for python it wrote that the target version
does not run, and `internal-error` for a transpiler that broke a contract of its
own. a failure about the python is put on the `.by` text it was copied from
where it was — the `a` of a `case a:` — and on the whole `.by` line it was
written for where the transpiler wrote it

it is asked only of a module the check reports no error in: the transpile of
one that does not check fails as often as not on what the check already
reported, and `by run` refuses such a module before it transpiles anything. a
transpile is answered once per change to the project, however often its
diagnostics are asked for. it is part of a document's diagnostics, pulled or
pushed, and not of the [whole project's](#the-whole-projects-diagnostics)

## what a module transpiles to

two requests answer about the python a `.by` module becomes, without a build:

| request                   | params                            | answers                                                        |
| ------------------------- | --------------------------------- | -------------------------------------------------------------- |
| `by/explainTranspilation` | `textDocument`                    | each basedpython construct the document uses, and its lowering |
| `by/transpileForBuild`    | `textDocuments`, `buildDirectory` | the files' new slots in a running build's tree, or why not     |

### explaining a transpilation

`by/explainTranspilation` answers a list, in source order, of what the document
writes that python does not have, read off the tree the transpiler parses — so a
`?.` inside a string or a comment is not one, and a `?` in a type is the optional
type rather than the operator:

```json
[
  { "construct": "null-safe access", "snippet": "user?.email", "line": 4,
    "explanation": "Lowered to a conditional that yields `None` when the receiver is `None`, and the attribute otherwise. A chain evaluates the receiver once." }
]
```

`construct` is a short name that stays the same from one release to the next:
`pattern match`, `data-class modifier`, `null-coalescing operator`,
`force unwrap`, `propagate operator`, `optional type` and `null-safe access`.
`snippet` is the source as written, `line` is one-based, and `explanation` is a
sentence for a reader. the answer is `null` for a document the server does not
hold

### re-staging files into a running build

a program run out of the tree `by build` or `by compile` wrote runs the
transpiled project and copies of its other files, so reloading an edit into the
running program means putting new bytes in that tree first. a program `by run`
runs is reloaded with [`by/retranspile`](#reloading-a-module-of-a-program-run-in-place)
instead. `by/transpileForBuild` computes the bytes — for the files of an
edit, against the warm project the server already holds rather than a whole new
build — and writes nothing: the client writes them, so that it can roll the
write back together with whatever it does next if that is refused

its params are `textDocuments`, every document of the edit (their open buffers
are what is transpiled), and `buildDirectory`, the tree the program runs out of,
which only whatever started the program knows. the answer is one of two shapes:

```json
{ "files": [ { "source": "/p/app/main.by", "generated": "/p/build/app/main.py",
               "content": "…", "byDigest": "…", "pyDigest": "…", "changed": true } ],
  "sourcemap": "…", "remap": true }
```

each of `files` is one document's slot: where its bytes go, the whole text to
write there, the sha-256 of the source and of that text, and whether writing it
changes the tree. a file the build copied rather than transpiled is answered the
same way, with its bytes. `sourcemap` is the whole new `_by_sourcemap.py`, every
transpiled file's entry moved in it, or `null` when the map is unchanged, as it is
for a set of copied files, and a client writes it with the files (see
[sourcemaps](sourcemaps.md)). `remap` says whether the map's line
tables moved, which a debugger holding them reads again. or:

```json
{ "refusals": [ { "file": "/p/app/main.by", "refused": "…", "diagnostics": ["…"] } ] }
```

every reason, one sentence each, about a file or, with `file` `null`, about the
tree: a tree built by another `by` or with `--compiled`, one with no sourcemap, a
file that is not one the build was made from, documents of different projects,
and a file that does not check, whose diagnostics come with it. a refusal is an
answer rather than an error, so that a client shows why the reload did nothing

### reloading a module of a program run in place

a program `by run` runs imports each `.by` module from its
transpile in a run directory in the run cache, so reloading a saved module into
it means transpiling the module again into that directory. `by/retranspile` does
it, as `by retranspile RUN_DIR FILE…` does, through the same code and with the
same gate, which checks the whole program with the module as `by run` checks it: with
the configuration, the python environment and the `PYTHONPATH` the run recorded, out
of the project as it is on disk. a `.by` added since the run started is transpiled the
same way. so its answer is the one
`by retranspile` prints, whatever environment the server was started in, and a
client reloading a module needs no `by` of its own to start

its params are `textDocuments`, every module of the reload (the files on disk are
what is transpiled, as the program would load them, so a client saves first), and
`runDirectory`, the run directory the program runs out of, which only whatever
started the program knows: the directory of the runner it started. the answer is
one entry for each document, in their order, as `by retranspile` prints them,
one a line:

```json
[
  { "source": "/p/app/views.by",
    "key": "/cache/ty/basedpython-run/p-1a2b…/runs/9f3e…/retranspiled/58/6a84….py",
    "byPath": "/p/app/views.by", "lines": "-,-,0,1,2", "columns": ";;0 19 2 0;…",
    "digests": { "by": "sha256:…", "py": "sha256:…" }, "packages": [] },
  { "source": "/p/.copies/views.by",
    "refused": "`/p/.copies/views.by` is not one of the project's `.by` sources",
    "diagnostics": [] }
]
```

an entry with a `key` is a module transpiled again: `key` is where its transpile
is, and the entry's key in each of the map's tables, `byPath` the `.by` as the map
names it, `lines`, `columns` and `digests` its entry of `SOURCEMAP`, `COLUMNS` and
`DIGESTS`, packed as the map packs them, and `packages` the directories above it the
checker reads as packages without an initializer, which a module added since can be
in. the transpile is in the
run directory, where nothing the program runs reads it until it is told to, and a
debugger tells it by adding the entry to the program's map. the answer is also
written beside the transpile, with `.json` for `.py`, as `by retranspile` writes
it (see [running a program in place](how-transpilation-works.md#a-by-saved-while-the-program-runs))

an entry with `refused` says why that module was not transpiled again, one
sentence, with `diagnostics` for a program that does not check with it. each module
is refused on its own when it is not one of the project's sources, and every module
is refused when the program does not check, when the directory is not one a
program run in place runs out of, when its run was transpiled by another `by`,
when a document is not a file on disk, and in an untrusted workspace, since
reading the project as `by run` does runs what `by run` runs, `git` among it

## the whole project's diagnostics

with `diagnosticMode` set to `workspace`, the server checks every file in the
project, open or not, and reports what it finds two ways:

| request                | answers                                                                |
| ---------------------- | ---------------------------------------------------------------------- |
| `workspace/diagnostic` | once something differs from the result ids sent — held open until then |
| `by/checkWorkspace`    | as soon as the check is done, whether or not anything differs          |

both take the same parameters and report the same thing, file by file, with an
unchanged report for a file whose result id still matches. `workspace/diagnostic`
is the one an editor keeps a problems list current with: it asks again as soon
as it is answered, and the server answers when an edit or a change on disk
changes something. `by/checkWorkspace` is for a client that asks once — an
inspection over the whole project, a batch run with no editor — and would
otherwise wait forever on a project with nothing wrong in it. it is refused,
rather than answered empty, when the diagnostic mode does not check the
workspace

they differ in how the report arrives. `workspace/diagnostic` streams it as
partial results when the client sends a `partialResultToken`, and reports
progress under the client's `workDoneToken`. `by/checkWorkspace` ignores both
tokens: its report comes whole, in the response, and its progress, when the
client supports `window/workDoneProgress`, comes under a token the server
creates

`by/checkWorkspace` can take a while to answer, for two reasons:

- an edit or a change on disk that lands while the workspace is being checked
    starts the check again, on the changed workspace. the answer describes the
    workspace as it was when a check finished, and a workspace that never stops
    changing is never answered
- while a PEP 723 script's environment is being set up for the first time, the
    workspace is not checked, and the request waits until the environment is
    there. the first setup installs the script's dependencies, so it can take as
    long as that does

## the program model

a run configuration, a test list and a "go to generated file" are all questions
about the project rather than about a position in a file, and each used to be an
editor's own guess at a layout the build decides. the server answers them
instead, from the same reading the transpiler and the checker use:

| request            | answers                                                                     |
| ------------------ | --------------------------------------------------------------------------- |
| `by/entryPoint`    | whether a module has a `main`, and the command line the transpiler gives it |
| `by/testItems`     | the tests pytest collects, with their node ids and their runner             |
| `by/runModules`    | the modules `by run` can be given, and the one `run.main` names             |
| `by/buildOutput`   | where a project's build writes, and which output came from which source     |
| `by/syntaxOutline` | a document's suites, clause keywords, declared names, lists and strings     |

`by/buildOutput` maps both ways: given a `.by` it names the file the build writes
it to, given a file in the build directory it names the source. the build mirrors
the project, so a src-layout project's `src/pkg/main.by` is `build/src/pkg/main.py`;
an editor asks rather than assembling the path, as only the build knows which
files it carries

an editor that runs the build itself, for a *build project* action, takes the
build's diagnostics from its output rather than reading them as prose:
`by build --output-format github`, or `TY_OUTPUT_FORMAT=github` in the build's
environment as `by check` reads it, prints each diagnostic on a line of its own,
with its file, place and severity as named fields, among the lines saying what
the build wrote. `by compile` takes the format the same way, for its check's and
its transpile's diagnostics and, under `--verbose`, each function left to its
interpreted definition

`by/syntaxOutline` answers one document whole, on every revision the client wants
to serve features from: it is what an editor needs to type in an
indentation-delimited language — which line opens a suite, where a compound
statement ends, what a string literal's escapes and interpolations are, and how
much indentation a triple-quoted string has stripped. each string part also says
where its *text* is: the runs of the file whose text, joined, is what the literal
holds — one per line of a dedented string, past the indentation, and around the
interpolations of an f-string. that is what an editor needs to put another
language into a string it was not told about, with a place in the file for every
character of the fragment. the outline also carries the name each `def` and
`class` declares, a `def`'s parameter names, and on a `def` a class body makes,
`method`: `instance`, `class` or `static`, what its first parameter is passed —
from `@staticmethod` and `@classmethod`, `static def` and `class def`, and the
methods python makes so by name, `__new__` static (it is handed its class
explicitly, as its first argument) and `__init_subclass__` and `__class_getitem__`
class methods; a plain function has none. beside it, `receiver` says what the
first parameter is, the `self` or `cls` an editor writes when the parameter
list is opened: `instance` or `class`, `class` for `__new__` too, and absent for
any other static method.

a line broken inside an expression needs the expression in brackets, or a
backslash, to go on parsing. `wrap` names the expression Enter may break by
wrapping it in parentheses: on a simple statement, its one expression — an
assignment's value (`=`, an augmented one or an annotated one), a `return`'s, an
expression statement, a `raise` with no `from`, an `assert` with no message, a
`type` alias's value; on a clause, its header's — the condition of `if`, `elif`
and `while`, the iterable of `for`, the subject of `match`. each of these means the
same in parentheses, so an editor breaking a line inside one, outside any bracket
already there, writes `(` before the range and `)` after it. a statement with two
expressions (`raise E from cause`, `assert x, message`) has none, and nor does an
expression whose parentheses are syntax or that is not one in python's sense — a
basedpython anonymous named tuple, a callable or protocol type, a statement used as
an expression, a starred expression. and it carries the elements of every
comma-separated list of two or more — what an editor moves an argument among, or
tracks a declaration being renamed by

`.by` test files are collected under the same names as python ones — `test_*.by`
and `*_test.by` — because a `.by` transpiles to the `.py` of the same stem, and
that is the file pytest sees

### asking about the text you have

a client that keeps an answer against its own revision of a document can say
which text a document request is about, by adding `textHash` to the request's
params: FNV-1a, 64 bits, over the text's UTF-16 code units with every line ending
counted as one `\n`, written as sixteen lowercase hex digits. for a notebook cell
that is the cell's own text. the request is then answered about that text and no
other. when the server already holds it — the open buffer, or for
`by/syntaxOutline`, `by/injections`, `by/superMembers`,
`by/documentSuperMembers`, `by/documentInheritedMembers`,
`by/documentUsageCounts`, `by/declaration`, `by/prepareMoveSymbol`,
`by/moveSymbol`, `by/testSubjects`, `by/subjectTests`, `by/transpile`,
`textDocument/semanticTokens/full` and `textDocument/documentSymbol` the file on
disk of a document the client has not opened — it answers at once; otherwise the
request waits for the `didOpen`, `didChange` or file write that brings the text,
and is answered with `ServerCancelled` if nothing has after ten seconds. so a
client need not know whether its `didOpen` has gone out before it asks, and an
answer never describes text it did not ask about. a request without `textHash` is
answered as before, and refused for a document that is not open

## debugger facts

while a program is stopped, an editor knows something no checker does: what the
names in the current frame actually hold. the server takes those readings and
answers what the code below the stop line will do, rather than what it could do

given a debugger stopped on line 5 holding `limit = 5`:

```by
def compute() -> int: ...

limit = compute()
# stopped here
if limit > 100:     # = false
    over = 1        # will not run
```

nothing in the source decides that branch — `compute()` returns an `int` and any
`int` is possible. the reading of `limit` is what settles it

this is the checker's ordinary reachability analysis, reading the file under one
extra assumption. it does not change the diagnostics you already see: a seeded
reading and an unseeded one are separate questions, and the ordinary one is what
the squiggles come from

the editor asks with a custom request, `by/dataFlowAt`:

```json
{
  "textDocument": { "uri": "file:///src/main.by" },
  "line": 5,
  "observations": [{ "name": "limit", "observed": "isInt", "text": "5" }]
}
```

`line` is one-based and is the line the program is stopped on. that line is
answered along with everything below it, on the footing that nothing on it has run
yet. that is for the client to see to. do not ask at a stop on an exception, since
the line did not finish and what follows it will not run. a caller's frame is
stopped partway through its line, so what the line has already changed can make an
answer about that line wrong. a comprehension on the line runs in the same frame, and
its variable is read there under a name the function may use too, so what was observed
of a name such a comprehension binds, or of an attribute of one, is not used.
a name may be a dotted path — `self.limit` — spelled as the source spells it

| `observed`     | carries                        | means                    |
| -------------- | ------------------------------ | ------------------------ |
| `isNone`       |                                | the value is `None`      |
| `isBool`       | `value`                        | exactly this `bool`      |
| `isInt`        | `text`, decimal                | exactly this integer     |
| `isFloat`      | `text`, as `repr` writes it    | exactly this float       |
| `isStr`        | `text`                         | exactly this string      |
| `isBytes`      | `bytes`, an array of numbers   | exactly these bytes      |
| `isExactly`    | `module`, `qualname`           | `type(value)` is this    |
| `isEnumMember` | `module`, `qualname`, `member` | this member of this enum |

the answer is a list of findings in source order, each with a `range`, a `kind`
and a `label` to draw:

| `kind`         | `range`                                | also    | `label`                               |
| -------------- | -------------------------------------- | ------- | ------------------------------------- |
| `condition`    | the condition                          | `taken` | `= true` or `= false`                 |
| `unreachable`  | the code that will not run             |         | `will not run`                        |
| `value`        | a read of a name or an attribute       | `value` | `discount = 0.0`                      |
| `raises`       | the `raise`, the `assert`, or the call |         | `will raise`, `will raise ValueError` |
| `neverReturns` | the call, or the `await` of one        |         | `never returns`                       |

`raises` and `neverReturns` say where the program will end up if it is let run:

```by
def check(broken: bool):
    # stopped here, with `broken` holding `True`
    if broken:              # = true
        raise ValueError    # will raise
    return 1                # will not run
```

a `raise` names its exception itself, so its label does not. an `assert` whose
test is false will raise `AssertionError`, unless the program runs without its
asserts, as under `python -O`, which the server is not told. a call names what it raises where
its exceptions are known, which takes a `raises` clause on a function or a body
that ends in a `raise` on every way through. any other call that never returns, such as
`sys.exit()`, is `neverReturns`, and so is the `await` of one, `await stop()`,
with or without a known exception. calling `stop()` without awaiting it returns

these two are answered only for code the program is certain to reach from the
stop line. a call is taken to return, and an operation, there or in what is called, to succeed, but nothing
is said past a condition that is not decided and may leave another way, inside
a loop that may not run, after a `while` that may not end, after a `yield`, past
an operation the checker finds an error in, whether or not a comment or a setting
hides it, or past anything that can raise in a `try` with `except` clauses or a
`with` that may swallow it, up to the end of that statement. what follows a `try`
is said on the footing that an exception leaving it altogether is as unexpected as
one of an operation outside. a `raise` that a
`try` catches is still reported, and so is what its handler goes on to raise
when the exception's class says which handler that is

a condition is decided here only by what the running program is known to hold:
what is written in it, what was observed, and what was assigned since from
those. an attribute, or a name another function rebinds, counts until something
may have run that changes it, such as a call or the read of another attribute.
so `self.connect()` followed by `assert self.connection is not None`
is not reported, and neither is a branch on `sys.version_info` or
`TYPE_CHECKING`. two members of an enum are told apart only where each value is
an integer, a string or a `bytes` that is written there, or `auto()`, as `B = True`
is another name for `A = 1`

the type of what a call is made on, of the arguments that choose an overload and
of a manager is believed for one of three reasons:

- the place is declared to be of that type, by an annotation or as a method of a class
- it is a local that no other function assigns, and what it holds was built on the way
    from the stop, or by a call that says what it makes, such as
    `parser = ArgumentParser()`
- it was observed, and nothing has run since that may have changed it

so after `self.handler = Quits()` in an `__init__`, `self.handler.stop()` is not
reported, since a subclass or anything else with the object may have put another
handler there. it is where `handler` is declared to be a `Quits`

anything that is not known to be harmless is taken to run code, which may raise and
may change what was observed:

- an operation, unless it is on plain values that are known
- the read of an attribute, a method too, since a subclass may make a property of it. a
    member of an enum, what was observed, and a function or class of a module of
    python's own are read without
- the first read of a name that a lazy import gives, as every import of basedpython
    does that is not `eager`. the server does not tell the first read from later ones
- a conversion basedpython writes, such as the call of `UserId.__from__` in
    `let id: UserId = text`. nobody wrote that call, so it is not taken to
    return either, and nothing is said past it

a lookup can fail as well: a name of an outer scope has a value for certain only
where a statement that always runs gives it one before the function is made, and
nothing deletes it

reading a property, or anything else with a `__get__`, runs code, whatever it
gives back and whether or not it was observed

some of what a program can do is not looked for, and a finding is wrong where it does:

- a name or a method that is called is taken to be its definition, so a test that patches
    `fail` with something that returns is not seen
- a subclass is taken to keep to what its base declares: a method to what it returns,
    `Never` too, as the `__exit__` of a manager that does not swallow, and an attribute to
    its type
- a call to a function that is not declared or known never to return is taken to return

a debugger names the line it stopped on, and not which code object. so nothing is
said of where the program will end up from a line that holds the body of a
`lambda`, a generator expression or a `def` written on one line, since the program
may be in that instead

a function whose return type is not written is known by its body, which is read
by the same rules as the code around the stop, and only where
that body is certain to be the one called: a function or an imported one with a
single definition and no decorator. a method or a callback is answered only when
it is declared to return `Never`, and one with a decorator that may replace it is not
answered at all, outside of a stub

unlike the others they do not depend on an observation. a `raise` straight below
the stop line is reported with none, because it is the stop that says the
program got there

an empty answer is the ordinary case. only readings the server can express as a
type decide anything, and only where nothing can have changed the name in
between:

- a binding at or below the stop line is the program's own assignment, and wins
    over a reading taken before it
- a name a loop around the stop line rebinds is refused, because the reading is
    true of this iteration and not of the next
- an observation applies only to the scope the program is actually stopped in.
    one frame's `limit` is not another's, and a name that scope does not itself
    bind — a global it only reads, an attribute it never assigns — is a value
    nothing in that scope can vouch for

### a value's type

a debugger names a value's type by its module and qualified name,
`type(value).__module__` and `__qualname__`: `shapes.base.Circle`, or
`shapes.base.Shape.Meta` for a class nested in another. `by/typeDeclaration`
takes `{"typeName": "shapes.base.Circle"}` and answers the class that names, as
`by/declaration` describes a declaration — `kind` (always `class`), `name`, its
`qualifiedName`, and `uri`, `range` and `selectionRange` — for an editor's *jump
to type source*. the name is resolved as an import of it would be: its first part
as a module of the project's environment, and each part after it as a member of
what came before, through submodules and re-exports, so `shapes.Circle`, where
`shapes/__init__` re-exports it, answers `shapes.base.Circle`. a class with a
source is answered at its source, and one with only a stub, as `builtins.list`,
at its stub, as is one whose module's source only imports it from where it is
implemented, as `collections` does `deque` from the C module `_collections`. the
answer is `null` for a name that reaches anything other than a
class, or nothing, as `make.<locals>.Local` does. a session of several projects
is answered from the first whose environment resolves it

## the expression under the cursor

a debugger's value tooltip, and *Evaluate Expression* or *Quick Evaluate* with
nothing selected, start from the expression the cursor is on. which expression
that is depends on the code rather than the characters: on `d` in
`a.b[c].d + compute(len(c))` it is `a.b[c].d`, on `b` it is `a.b`, and on `c`
it is `c`. the editor asks with `by/evaluatableExpression`:

```json
{
  "textDocument": { "uri": "file:///src/main.by" },
  "position": { "line": 1, "character": 19 },
  "calls": false
}
```

and the answer is the expression's `range`, or `null` where the position is not
on a name an expression ends with: a literal, an operator, a keyword, a comment,
or a name that a `def`, a class, an import or a keyword argument declares. a
parameter's name is the parameter. the program the debugger is stopped in is
python, so in a `.by` file an expression python would not read the same way,
like `user?.name`, is `null` too

`calls` says whether the expression may call anything, which is the difference
between hovering a name and asking for an evaluation. on `compute` the answer is
`compute` when it may not and `compute(len(c))` when it may, and a reference
whose value comes out of a call, like `make().d`, is answered only when it may.
reading an attribute or an item is answered either way, as every python
debugger's value tooltip does

## the locator at a position

an editor that [shares its browser](#running-browser-tests-in-a-shared-browser) with a test can
highlight in the page what a playwright locator in the source finds. it asks for the locator's
selector with `by/playwrightLocator`:

```json
{
  "textDocument": { "uri": "file:///tests/test_save.by" },
  "position": { "line": 3, "character": 34 },
  "testIdAttribute": "data-testid"
}
```

on `click` in `page.get_by_role("button", name="Save").first.click()` the answer is

```json
{
  "range": { "start": { "line": 3, "character": 4 }, "end": { "line": 3, "character": 49 } },
  "selector": "internal:role=button[name=\"Save\"i] >> nth=0"
}
```

the locator is the smallest expression at the position that is one, and on the name of a method that
finds nothing, what the method is called on. the selector is the one playwright's own locator holds.
a name assigned once is followed to what it is assigned, and a string, number or `re.compile` in it
is read where its value is known

`testIdAttribute` is the attribute `get_by_test_id` looks in, for a project that sets one, and is
`data-testid` where it is left out. the answer is `null` where the position is on no locator, and
for one only a run knows, as a parameter typed `Locator` is

## renaming what goes with a symbol

a rename (`textDocument/rename`) renames a symbol's declaration and every use of
it. beside that, as PyCharm does for a `.py` rename, it offers the renames that
usually go with it, for the user to choose:

| label                                     | offered when renaming   | renames                                                                     |
| ----------------------------------------- | ----------------------- | --------------------------------------------------------------------------- |
| `Rename overriding methods`               | a method                | each method that overrides it, and its uses, so it keeps overriding         |
| `Rename parameters of overriding methods` | a parameter of a method | the parameter of that name in each overriding method, keyword arguments too |
| `Rename module`                           | a module's class        | the module the class names, `animal.by` for `Animal`, and the imports of it |

a module is named after a class when its file's name is the class's but for
case; the new file is named the same way and put beside the old one, and none
is offered when a file of that name is there already

they are offered only to a client that says it takes them: one whose
`workspace.workspaceEdit` capability has `documentChanges: true` and a
`changeAnnotationSupport`. its rename is answered as `documentChanges`, a
`TextDocumentEdit` per file followed by a `RenameFile` for a module, which is
sent only when `resourceOperations` includes `rename`. the rename itself is
plain text edits, and each offered rename is a change annotation with
`needsConfirmation: true`, which its text edits — and its `RenameFile` — carry:

```json
{
  "documentChanges": [
    { "textDocument": { "uri": "file:///p/dog.by", "version": null },
      "edits": [
        { "range": { "start": { "line": 10, "character": 12 }, "end": { "line": 10, "character": 17 } },
          "newText": "talk" },
        { "range": { "start": { "line": 4, "character": 17 }, "end": { "line": 4, "character": 22 } },
          "newText": "talk", "annotationId": "override:0" } ] }
  ],
  "changeAnnotations": {
    "override:0": { "label": "Rename overriding methods",
                    "description": "`dog.Dog.speak`", "needsConfirmation": true }
  }
}
```

the identifiers are `override:<n>`, `parameter:<n>` and `module:<n>`, numbered
from 0 within each kind. the label is the kind, shared by every offer of it, so a
client that groups on labels shows one group per kind, and the description names
what one offer renames. a client applies the edits of the offers the user keeps
and leaves out the others; none of them touches an occurrence the rename itself
makes. a client without the capability gets the rename alone, as plain `changes`,
as before

### the offers as edits of their own

a client that cannot read change annotations — one whose protocol library takes
an annotated text edit for a plain one, as lsp4j does — asks for the offers on
their own, with the rename's own params:

| request           | params                                | answers                                      |
| ----------------- | ------------------------------------- | -------------------------------------------- |
| `by/renameOffers` | `textDocument`, `position`, `newName` | `[{ "id", "label", "description", "edit" }]` |

each offer is the one the annotated rename gives, with the same `id`, `label`
and `description`, and `edit` is a workspace edit of its own that makes it and
nothing else: plain `changes`, or for a module, `documentChanges` holding a
`TextDocumentEdit` per file and then the `RenameFile`, without annotations. the
rename itself is still `textDocument/rename`'s, asked of a client that leaves
out `changeAnnotationSupport` so that it is answered alone. a new name the
rename would refuse is refused with the same reason, and there is nothing to
offer, `[]`, where there is no python symbol to rename. both answers are made by
the same code, so they offer the same

every position in an offer's edit is one in the text before the rename, as the
rename's own edits are. so the edits of the rename and of the offers the user
keeps are one edit, to be merged and applied together. applied one after another
they would land in the wrong place wherever an earlier one changed the length of
a line, as the two `speak`s of `print(a.speak(), d.speak())` do when only `a`'s
is the rename's

## a rename's new name

an editor that asks for a new name can check it, and offer some, before the
rename is asked for:

| request                    | params                                | answers                                                 |
| -------------------------- | ------------------------------------- | ------------------------------------------------------- |
| `by/validateRenameName`    | `textDocument`, `position`, `newName` | `{ "valid": true }`, or `{ "valid": false, "message" }` |
| `by/renameNameSuggestions` | `textDocument`, `position`            | names the symbol could take, best first                 |

`by/validateRenameName` judges the name by the rule `textDocument/rename` refuses
it by, and gives the reason the rename would: a python symbol's new name is an
identifier that is not a keyword (`` `class` is a keyword ``), while a django
name is held to what django's own rename takes, which depends on the kind of
name it is. a symbol that cannot be renamed at all, such as a builtin, is
`valid: false` with the reason, whatever the name; where there is nothing to
rename the answer is `null`, as `textDocument/prepareRename`'s is

`by/renameNameSuggestions` names a symbol after what it holds: the class of its
value, as `http_request` and `request` for an `HttpRequest`, in the plural for a
list, set, frozenset or tuple of one (`users`), but not after a class of
`builtins` or `types`, which says what kind of value it is rather than what it
is for; and what its
value is computed by, as extracting a variable does, `user` for `get_user()`.
every suggestion is a name the rename takes, none is a word basedpython reads as
a keyword, and none is the name the symbol has

## renaming a pytest fixture

a pytest fixture is asked for by name, so renaming one renames its requests with
it, from any of them: the parameters and strings that ask for it, and a `name=`
string where it has one, as [pytest support](../basedpython/frameworks/pytest.md#fixtures-and-dependency-injection)
says. `textDocument/prepareRename` offers the fixture's name at each of them,
the range a request's string or parameter, and refuses a fixture the project
does not declare, or one that takes part in an override, whatever the new name.
`textDocument/rename` refuses a new name that would change what a request is
given, and `by/validateRenameName` answers `valid: false` with the same reason

## renaming a module

renaming `util.by` to `helpers.by` renames the module `alpha.util`, and every
`from alpha.util import thing` in the project now names a module that is not
there. an editor cannot find those on its own — it would have to resolve every
import against the same search paths the checker uses — so it asks first

the request is the protocol's own `workspace/willRenameFiles`, sent *before* the
file moves, and the answer is the edits that keep the project working. the
ordering is what makes the answer computable: the old path still holds the file,
so the module it is today can be resolved, and the new path is a path to read a
name out of

both a file and a *directory* are asked about, because renaming a directory
renames every module under it — the client sends only the directory, never its
contents

what gets rewritten:

```by
import alpha.util              # the dotted name
import alpha.util as util      # ... with an alias, which is left alone
from alpha.util import thing   # the module a symbol comes from
from alpha import util         # the module imported as a name
from .util import thing        # a relative import, after the dots
```

and the *uses* of a name an import binds, when that name changes.
`import alpha.util` binds `alpha`, so `alpha.util.thing()` in the body is part of
the rename too. those are found by asking what each expression is rather than by
matching text — a local called `util` in a file that also imports a module of
that name is not a reference to the module, and is not touched

a relative import inside a package that is being renamed as a whole comes out
unchanged, which is the truth: nothing about `from .util import thing` stops
working because its package was renamed around it

two things are deliberately not rewritten:

- **a module named as a string** — `importlib.import_module("alpha.util")`, an
    `INSTALLED_APPS` entry, an entry point in `pyproject.toml`. django's own
    module strings are handled by the django rename, and the rest are not
    distinguishable from any other string
- **an import that would have to change shape** — moving `alpha.util` to
    `beta.util` leaves `from alpha import util` needing a different statement,
    not a different word. those are reported in the server log rather than
    rewritten into something that does not mean the same thing

## injected fragments

a pattern handed to one of python's `re` functions is checked by basedpython
itself: its `invalid-regex` rule compiles it as `re` would, where the pattern is
a literal and the call's flags say whether it is verbose, and reports what `re`
would refuse. `by/injections` marks each such fragment
`"checked": true`, whatever decided its language, so an editor whose own regular
expression support reports errors too can leave them to basedpython there, and
report its own everywhere else. with `invalid-regex` turned off, nothing is
marked

## the api lockfile

the lockfile is generated code: any edit to the source can change it, not only a
merge. the language server (`by server`) generates it from the project as the
editor has it, unsaved edits included, and incrementally, so an editor can keep
it in step without running the command

- `by/apiLock` takes `{"uri"?: "…"}`, a file or directory of the project
    whose lockfile is asked for, the project the server analyses that file in
    (the first project's without one), and answers
    `{"uri", "text", "python", "exists", "staleLine"}`: where the project keeps
    its lockfile, the lockfile as the server generates it now, the target that
    lockfile is generated for as its `#python:` header names it, whether the
    project has an `api.lock`, and the line, 0-based, at which that `api.lock`
    first says something else, `null` where it is up to date or there is none.
    it answers `null` without a project, and fails where the project's
    `api.lock` cannot be read, not being utf-8 among other reasons, or names a
    python version `by` cannot read
- an `api.lock` the editor opens in the server, whatever language it calls it,
    has diagnostics like any other document, which the editor pulls
    (`textDocument/diagnostic`) or the server publishes
    (`textDocument/publishDiagnostics`): where it is stale, one warning,
    `stale-api-lock`, on the first line that differs, which says so where that
    is the format line of a lockfile in another format, and where it cannot be
    checked, one warning, `unreadable-api-lock`, on the `#python:` header naming
    a python version `by` cannot read. an edit to a module changes them, so 200
    ms after the last of a run of edits to a python or basedpython document, or
    after one is closed, which reads it from disk again, while another document is
    open, the server sends a client that supports it
    `workspace/diagnostic/refresh`, since not every editor acts on the
    `interFileDependencies` the server declares, and publishes again the
    diagnostics of every document the client does not pull
- `textDocument/codeAction` answers that diagnostic with the quick fix
    *Regenerate api.lock*, an edit rewriting the whole file as the server
    generates it

in each, the lockfile is generated for the target the project's `api.lock`
names, `#python:3.10` for one written by
`by generate-api-file --python-version 3.10`, so a lockfile kept for the lowest
python a library supports is checked and regenerated for that python; with no
`api.lock`, or `#python:default`, it is the version the project is checked
against. it is the same text the command writes for that target, byte for byte

## linting

`by server` reports what `by lint` does beside what `by check` does, in the same
answers: a document's diagnostics, the workspace's, and those it publishes. a
diagnostic of the linter has the `source` `by lint` and the rule's code as its
`code`, and one of the type checker has the `source` `ty`. it lints the files it
reports the type checker's diagnostics of, so with `diagnosticMode` at
`openFilesOnly` a file that is not open is not linted

a client turns linting off with the option `lint.enable`, and formatting with
`format.enable`, both `true` where they are not set:

```json
{ "lint": { "enable": false }, "format": { "enable": false } }
```

each diagnostic of the linter has a quick fix that writes a `# noqa` for it, and
one that fixes it where its rule can. the actions on a whole document are found by
their kind:

| kind                                 | what it does                                                                                |
| ------------------------------------ | ------------------------------------------------------------------------------------------- |
| `source.fixAll.by`                   | makes the safe fixes, the type checker's and then the linter's                              |
| `source.organizeImports.by`          | sorts the imports                                                                           |
| `source.optimizeImports.by`          | removes unused imports, and sorts what is left                                              |
| `source.formatAndOrganizeImports.by` | sorts the imports and formats. offered where a client asks for the kind by name             |
| `source.formatAndOptimizeImports.by` | removes unused imports, sorts and formats. offered where a client asks for the kind by name |
| `notebook.source.fixAll.by`          | `source.fixAll.by`, for every cell of a notebook, with the linter's fixes alone             |
| `notebook.source.organizeImports.by` | `source.organizeImports.by`, for every cell of a notebook                                   |

a client that resolves an action's `edit` is given it when the action is chosen

a fix that touches or overlaps another is left for the next time the action is chosen

`by ty server` neither lints nor formats: it checks types, as ty's server does. it still
answers the requests about the linter's rules and options. `by ruff server`
is ruff's language server. it reads ruff's configuration, names itself `ruff`, and
its kinds end in `.ruff`

## formatting in an editor

`by server` formats a document as `by format` does, the whole of it with
`textDocument/formatting` and a selection with `textDocument/rangeFormatting`,
which lays out again only the statements the range covers. the project's
configuration says how, and the `options` of the request, the editor's own tab
size among them, are not read. a document `by format` leaves out is not formatted

an editor that shows the project's code style, or draws its right margin
where `by format` wraps, asks `by/formatSettings` for a document:

```json
{ "textDocument": { "uri": "file:///src/main.by" } }
```

and is answered with the settings that document is formatted with, the overrides
for it included, spelled as the configuration spells them:

```json
{
  "lineLength": 100,
  "indentWidth": 4,
  "indentStyle": "space",
  "quoteStyle": "single",
  "lineEnding": "auto",
  "configurationFile": "file:///pyproject.toml"
}
```

`indentStyle` is `space` or `tab`, `quoteStyle` is `double`, `single` or
`preserve`, and `lineEnding` is `auto`, `lf`, `cr-lf` or `native`.
`configurationFile` is the project's configuration file the settings were read
from, and `null` when none configures the document. the answer is `null` for a
document that is not formatted

to preview that style, an editor asks `by/formatSample` to format a sample of
its own as a document would be:

```json
{
  "textDocument": { "uri": "file:///src/main.by" },
  "text": "def f(a):\n    return call(\"first\", \"second\")\n"
}
```

and is answered with the sample formatted, parsed as that document is, so as
basedpython for a `.by` document, and laid out with the settings
`by/formatSettings` answers for it. with `line-length = 30`, `indent-width = 2`
and `quote-style = "single"`:

```json
"def f(a):\n  return call(\n    'first', 'second'\n  )\n"
```

the sample stands in for the document's text, which is left as it is. a sample for
a notebook cell keeps the trailing newline it had or lacked, as formatting the
cell does, and a sample for a markdown document is markdown, whose python code
blocks are formatted. line endings are the ones `line-ending` names, and with
`auto` the sample's own. the answer is `null` for a document that is not formatted
and for a sample that does not parse

## the linter's rules

an editor that gives every rule an inspection of its own asks for the linter's
rules before any diagnostic arrives. it completes and documents
`[tool.basedpython]` from [`by/optionsSchema`](#options), which has the options of
the linter and the formatter too, and asks for ruff's own options where a project
is configured by `[tool.ruff]`. none of these takes parameters:

| request          | answers                                                          |
| ---------------- | ---------------------------------------------------------------- |
| `by/lintRules`   | every rule `by lint` reports under                               |
| `by/linters`     | the linters the rules come from, as `by ruff linter` lists them  |
| `by/ruffOptions` | every option and section of `[tool.ruff]`, as `by ruff config`'s |

`by/lintRules` answers each rule with the `code` a diagnostic carries, its `name`,
the `prefix` of its `linter` in `by/linters`, its one-line `summary`, whether a
`fix` is offered `always`, `sometimes` or `none`, its `status` (`stable`,
`preview` or `deprecated`), whether the default selection, the one with no
`select` in any configuration and preview off, reports it as `defaultSelected`,
and the `documentation` `by explain rule` prints for it. the `summary` is the first
of the messages the rule reports, with placeholders such as `{name}` left in:

```json
[
  {
    "code": "F401",
    "name": "unused-import",
    "linter": "F",
    "summary": "`{name}` imported but unused; consider using `importlib.util.find_spec` to test for availability",
    "fix": "sometimes",
    "status": "stable",
    "defaultSelected": true,
    "documentation": "# unused-import (F401)\n\nDerived from the **Pyflakes** linter.\n\n..."
  }
]
```

a removed rule is left out. a rule that has only a name, as the preview rule
`pytest-fixture-autouse`, has no `code` and no `linter`, and its diagnostics carry
its name, as every diagnostic does with preview's human-readable names on and
`output-prefer-rule-codes` off.
pycodestyle's codes start with `E` or `W` and pylint's with `PLC`, `PLE`, `PLR`
or `PLW`, so `by/linters` gives those two their `categories`, and pycodestyle's
own `prefix` is empty:

```json
[
  { "prefix": "F", "name": "Pyflakes", "url": "https://pypi.org/project/pyflakes/" },
  {
    "prefix": "",
    "name": "pycodestyle",
    "url": "https://pypi.org/project/pycodestyle/",
    "categories": [{ "prefix": "E", "name": "Error" }, { "prefix": "W", "name": "Warning" }]
  }
]
```

`by/ruffOptions` answers a list, each section right before what it holds,
each entry by its `name` dotted from the top of `[tool.ruff]`, or of a
`ruff.toml`, and of `kind` `section` or `field`. a section has its `doc`, and a
field its `doc`, `default`, `valueType` and the `example` TOML written in the
section's table, with its `scope` where the example is written in a table of its
own, and `deprecated`, with `since` and `message`, for an option no longer to be
used:

```json
[
  { "name": "lint", "kind": "section", "doc": "Configures how Ruff checks your code.\n\n..." },
  {
    "name": "lint.select",
    "kind": "field",
    "doc": "A list of rule codes or prefixes to enable. ...",
    "default": "See https://docs.astral.sh/ruff/default-rules/ or run `ruff check --show-settings --isolated`",
    "valueType": "list[RuleSelector]",
    "example": "# On top of the defaults, enable flake8-bugbear (`B`) and flake8-quotes (`Q`).\nextend-select = [\"B\", \"Q\"]"
  }
]
```

writing the codes of a `# noqa:`, or of a file-level `# ruff: noqa:` on a line
of its own, completion offers each code that starts with what is written of it,
right after the `:`, a `,` or the space after a code every code, each with the
rule's name and the documentation `by explain rule` prints for it, in a `.by` file as
in a python one. a code is written in capitals, as it is read: a lowercase word
starts the reason. hovering a code shows what its rule is. nothing completes
in the reason after the codes, nor in a `# ruff: ignore[...]`,
`# ruff: disable[...]` or `# ruff: enable[...]`:

```python
import os  # noqa: F40‸
```

offers `F401` to `F407`

in a `# ty: ignore[...]` comment, the type checker's rules complete (see
[quick fixes](../basedpython/features/editor.md#quick-fixes))

## `by repl` in an editor

an input can also be sent whole, framed as a terminal frames a paste: `ESC [200~` before it and
`ESC [201~` after it. the text between the two is one input whatever it holds, blank lines
inside a function body included, and runs when the closing marker arrives. this is how an
editor sends one

an editor's console runs `by repl` as a process and talks to it through its standard streams.
the language server lists the flags that its version of `by repl` takes, and what `--events` does,
under `experimental.repl` in its answer to `initialize`

- **sending.** each input is written to `by repl`'s standard input framed, as above, followed by
    a newline. a line for the program — what `input()` reads — is written as it is, unframed, and
    ends with a newline too. with `--events`, below, both are utf-8 whatever the locale of the
    session's machine or its `PYTHONIOENCODING` says, and `sys.stdin.encoding` is `utf-8`. what the
    session prints is in the encoding python gives its output, as without it

- **events.** over a pipe a console cannot tell whether `by repl` is waiting for an input or the
    program is reading standard input, and the two are sent differently. `--events PORT` has
    `by repl` tell it, on a connection of its own that program output cannot mix with: it
    connects to `PORT` on the loopback interface (`127.0.0.1`) before the session starts, or with
    `--events HOST:PORT` to an editor on another machine, and writes one line of json there for
    each event. `HOST` is a name or an address, an ipv6 one in brackets: `host.docker.internal`
    is the editor's machine to a session in one of docker desktop's containers. the first line is
    `{"token": T}`, where `T` is the value of `BY_REPL_EVENTS_TOKEN` in `by repl`'s environment
    (`null` when it is unset), for the console to know the connection is the session's; the
    program does not see the variable. nothing sent on the connection is encrypted. then:

    | event                                    | meaning                                                                                                                                                                                                                       |
    | ---------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
    | `{"reading": "input"}`                   | `by repl` waits for the next input: send one, framed                                                                                                                                                                          |
    | `{"reading": "input", "again": true}`    | `by repl` waits for the input that the last `{"reading": "input"}` asked for, after something else was waited for: send one, framed, unless one has been sent since that                                                      |
    | `{"reading": "continuation"}`            | an input sent unframed is not whole yet, and `by repl` waits for its next line                                                                                                                                                |
    | `{"reading": "program"}`                 | the program waits for more of standard input — in `input()`, `sys.stdin` or `sys.stdin.buffer` — and the next line is its own: send it unframed                                                                               |
    | `{"input": N, "framed": F, "source": T}` | an input has been given its number, `N` as in `<by-input-N>`. `F` is `true` when it came as one framed block, and `false` when it came a line at a time. `T` is what the input is, as it was sent                             |
    | `{"session": S}`                         | the session's source is `S` from now on, the text `--session-file` keeps in a file, for a console that cannot read a file of the session's machine: sent as the module `--module` names starts to run, and as each input does |
    | `{"finished": N, "ran": R}`              | input `N` has finished. `R` is `true` when it ran, which makes it part of the session even when it raised, and `false` when it did not: it was refused, or interrupted before it started                                      |

    `reading` is sent as something is about to be waited for: what has arrived already is read
    with no event, whether it is a line sent ahead or what the program left of one. a read of the
    program's that needs several lines, as `sys.stdin.read(6)` can, waits for each of them. a
    console sends one thing for each `reading` — a framed input, or one line for the program — and
    nothing for an `again` where it has sent the input already. so it never has two on their way, and
    no framed input of its is ever read by the program. what there is to know of that:

    - all that is sent ends with a newline. after a part of a line the rest of it is waited for,
        and no event says so
    - a wait for an input that an interrupt ends is not said again while nothing has arrived for
        it: what it asked for is still to come, or on its way
    - an interrupt drops an input whose continuation is waited for. the session says that it waits
        for a new one, with `{"reading": "input"}`, unless the line sent for the continuation has
        arrived by then, which it goes on with
    - an interrupt can end a wait of the program's, or for a continuation, with the line sent for
        it on its way. the session waits for an input by then and says so, and runs the line as
        one that is not framed when it arrives. where the line is only the start of an input, no
        continuation is said to be waited for: the framed input that was asked for is, and it is
        an input of its own
    - such a line can read standard input itself, once it runs as an input. what it reads is asked
        for as the program's, and only there can the framed input sent for the session be read by
        it. once it has finished, or an interrupt has ended that wait too, the session says
        `{"reading": "input", "again": true}` where the framed input has yet to come
    - an input sent for that wait has to be framed: a line that is not is taken for the one that
        was on its way, and the next wait for an input is not said. with a terminal as its standard
        input that is so even after a ctrl-c typed there, which drops the line, unless standard
        output is that terminal too: python reads such a line by itself, and the next wait is said
    - a signal handler of the program's that raises, as one for an alarm can, loses what arrives at
        that moment, as it does in python, and the next wait is not said then. a `SIGINT` does not
    - only what reads `sys.stdin` is known of, as `input()` at a terminal does not. a process the
        program starts that reads the standard input it inherits, or `os.read(0, …)`, waits for a
        line that no event asks for, and takes whatever arrives next. a thread of the program's
        that reads while the session waits for an input can take what is sent for either, and the
        session says that it waits for one once that read has ended. a framed input that one of
        these takes is no input of the session's, and has no `input` event. one that a process or
        `os.read(0, …)` takes after an interrupt has ended a wait is still taken to be on its way, and
        no other is asked for
    - standard input that is a file is never waited for, and bytes in it that are no text end the
        session, as they end python
    - on windows a pipe does not say whether something has arrived in it. a line sent ahead of
        its `reading` is read all the same, and can be asked for too

    `finished` comes before the `reading` that follows it, and what the session printed before one
    of these is in its pipes before it is sent. the connection closes when the session ends. a
    console reads to that close and then closes its end too, without waiting for the process to exit
    first: on windows `by repl` waits up to 2 seconds for it before it exits, and what the console
    has not read by then can be lost

    `input` is sent for every input that is given a number, in the order of the numbers, before
    anything is printed about the input and before its `finished`. a framed block is given one
    unless it is blank, and so is one whose `finished` says it did not run: one that an interrupt
    drops while it is being read, or that is no text in utf-8. what the program leaves unread runs
    as inputs that are not `framed`. the module `--module` names is no input of the console's, and
    has neither event

    a console finds which of its inputs a number is of by the `source`, and not by counting: an
    interrupt, or a program that reads one, can keep an input from ever being given a number. the
    `source` of a framed input is all there is between the markers, and that of another is its lines
    as they arrived, without the end of the last. of a line the program has read a part of, that is
    the rest. there is always one, also for an input that does not run:

    - one that is dropped while it is being read has as much of it as had been read by then, which
        is the start of what was sent
    - each byte that is no text in utf-8 is a `U+FFFD`
    - a line ends as it was sent, with `\n` or `\r\n`, but on windows, where python reads either, and
        a `\r` alone, as `\n`. a terminal makes a `\r` a `\n` too
    - an input that is dropped as its continuation is waited for is given no number, and has no event

    an event a console does not know is for a later one, and passed over. a console reads them all
    as they come: once more is unread than the connection holds the session waits, and after 30
    seconds of that it ends. an input that ends the session itself, as `sys.exit()` does, is
    followed by no `finished`, but by the connection closing

    the session ends with its standard input, and that ends with the console. a console that goes
    without closing it, as one whose session is in a container does, closes its end of the
    connection as it goes, which is the end of standard input too, for the session and for a
    program that reads `sys.stdin`. what has arrived by then is read first, and an input that is
    running goes on, so the session ends once it has finished. a console keeps its end open, then,
    for as long as it wants the session, and is sent nothing once it has closed it. what learns of
    it later, or not at all:

    - a session on windows, and one with a terminal as its standard input and output, that is
        waiting for an input already ends at the next one
    - a process the program starts, `os.read(0, …)`, `select` and `asyncio`, and `input()` where
        standard input and output are a terminal, read or wait for it by themselves, and it is as
        open as it was. so does a session that one of them takes a line from as it arrives
    - a read that gives up by itself, other than of a terminal or of what does not block, as one of
        a socket with a timeout does, waits until something arrives or the console goes
    - a connection that a network has lost is closed when the system finds out, which it does as
        it sends an event

- **interrupting.** a `SIGINT` sent to `by repl` outside a terminal interrupts the running input,
    which raises one `KeyboardInterrupt`, and the session goes on. a console that has no process to
    signal, with the session in a container or on another machine, writes `{"interrupt": true}` on
    a line of its own to the connection its events come on, which does the same. with either:

    - a process the input has started is not interrupted, as ctrl-c in a terminal interrupts one,
        and nor is the input while `os.system` waits for one
    - an input that is still being sent is dropped whole: the rest of it is read as far as its
        end, or the start of the next framed input, and is not run. its `finished` comes once it
        has been read
    - a session that is still starting, and has sent nothing but its token, ends
    - a session that was started ignoring `SIGINT`, as a shell's `&` starts a command, goes on
        ignoring it, and says so on standard error when it is asked to stop over its events

    a `SIGINT` sent to every process of the tree reaches the input twice, so a console sends it to
    `by repl` alone. in a terminal, a console's own included, `by repl` leaves a `SIGINT` to the
    terminal, which sends one to the input for the ctrl-c typed there: a console with a terminal
    writes that character to it, or asks over the connection. a session on windows takes no
    request, and `eventsInterrupt` is not among what its `by` says it takes

- **output.** the program's output, the printed values and the tracebacks are the process's
    standard output and standard error, as they are python's. prompts are written only when
    standard input is a terminal, so a console that reads a pipe shows none

- **enter.** whether enter runs the input or starts a new line is the language server's
    `by/inputStatus` request, given the input's text:

    ```json
    { "text": "def taxed(amount: float) -> float:\n" }
    ```

    ```json
    { "status": "incomplete" }
    ```

    `complete` — it can run; `incomplete` — it needs more lines: a compound statement whose body
    could still go on, an open bracket, an unterminated triple-quoted string, a line ending in
    `\`; `invalid` — no more lines can make it valid, and running it reports why. blank input,
    and input of comments only, is `complete`

- **completion.** `--session-file PATH` keeps `PATH` holding the session's source — the module
    it started in, if it started in one, then the inputs that ran, in order, each ending in a
    newline — from the moment the session starts. completion
    in the console is the language server's ordinary completion, asked of a document whose text
    is that file's followed by the input being typed, at the caret's offset past the file's
    length: the same module the session checks the input as, so what is offered is what the
    session has defined
