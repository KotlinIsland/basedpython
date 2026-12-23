# editor support

`by server` is a language server. it gives an editor completions, inlay hints, hover,
navigation, refactorings, rename, quick fixes and diagnostics for `.by` files, and for python files
too

typing `.print` after an expression offers a completion that rewrites it:

```by
xs = [1, 2, 3]
xs.print        # becomes `print(xs)`
```

most of this page works in any editor that speaks the language server protocol. features marked
*plugin* need [the PyCharm and IntelliJ plugin](intellij-plugin.md)

a file's extension decides whether it is basedpython or python, also for a file that is not saved
yet, such as `untitled:console.by`. without an extension, the language selected in the editor decides

settings are in the `ty` section of the editor's configuration, as in
`"ty.completions.autoImport": false`. all of them are listed under [settings](#settings)

## completions

accepting a function or class writes its parentheses, with the cursor between them, or after them when
there are no parameters. `ty.completions.completeFunctionParentheses` turns this off

| where                                                             | what is offered                                                                                               |
| ----------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| start of a statement                                              | the keywords that are valid there, such as `async def` and `data class`                                       |
| module level of a `.by` file                                      | `main` and `async main`, a whole [entry point](main-function.md), and [`decorator def`](decorator-keyword.md) |
| start of a statement in a python file                             | `enum`, `dataclass` and `protocol`, each a class with its imports                                             |
| after `.`                                                         | attributes, [extension](extensions.md) members and postfix templates                                          |
| after `.` on an awaitable in `async def`                          | [`await`](await-attribute.md)                                                                                 |
| a type                                                            | type words such as `literal`, `final`, `some` and `typeof`                                                    |
| before a [type parameter](generics.md)                            | `in`, `out`, `in out`, `overlapping` and `reified`                                                            |
| a `case` that matches an [enum](enums.md), and after `x: Color =` | the members, without the enum's name                                                                          |
| `d[""]`                                                           | the keys of a `TypedDict`, or of the dict display that `d` was assigned                                       |
| `{` in a plain string                                             | names. accepting one makes the string an f-string                                                             |
| inside `# ty: ignore[`                                            | the rules, with their documentation                                                                           |

a string is not turned into an f-string when it is a docstring, a `case` pattern, a `str.format`
template or part of a type. other braces in the string become replacement fields too

*smart completion* (*plugin*) only lists what fits the expected type: for the argument of
`draw(shape: Shape)`, the variables that hold a `Shape`, `Shape` and its subclasses, and the functions
that return one

### postfix templates

a template replaces the whole expression before the `.`. it is only offered where the expression's
type fits, or where the type is unknown:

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
| `.let` `.var`                       | a binding                                             | `.by` files               |

the templates from `.return` down are statements, so they are only offered when the expression is the
whole statement. no template is offered in a type or after `?.`. `ty.completions.postfixTemplates` turns
the templates off

### overrides and special methods

in a class body of a `.by` file, typing the start of an inherited member's name offers the whole
override, with the types it needs imported:

```by
from abc import ABC

class A:
    def greet(self, name: str) -> str:
        return name

class B(A):
    # typing `gre` offers this
    override def greet(self, name: str) -> str:
        return super.greet(name)
```

- after `def` the rest of the declaration is offered, in python files too. in a `.by` file the
    modifiers the override needs, such as `override` or `async`, are added before the `def`
- special methods the class does not have yet are offered in both languages, with the caret left in
    the body. `__ex` completes to
    `def __exit__(self, exc_type: type[BaseException]?, exc_value: BaseException?, traceback: TracebackType?):`.
    a python file gets `T | None` for `T?`, and `-> None`. a stub file gets no body

### names that are not imported

a name from another module is offered too, and accepting it writes the import. so is a member of an
unimported name: `Shape.` offers the members of a `Shape` that another module defines

- what you type has to match the start of a word in the name. `ret` offers `NoReturn` but not
    `secrets`
- a name that two modules define is offered once for each. a class that several modules re-export is
    offered once
- a name from a package that the project gets only through another dependency, and does not declare,
    is not offered
- common aliases complete without an import: `np.` offers the members of numpy, and accepting one
    writes `import numpy as np`. this needs the module to be installed and the name to be free

to add an alias, or replace a built-in one, put it in the project's
[configuration](../configuration.md):

```toml
[tool.ty.editor.common-aliases]
geo = "shapes.geometry"
```

`ty.completions.importStyle` chooses how a module is first imported. a module that the file already
imports from is imported the way the file does it

| `importStyle`      | import                         | completes to       |
| ------------------ | ------------------------------ | ------------------ |
| `"from"` (default) | `from inspect import walktree` | `walktree`         |
| `"module"`         | `import inspect`               | `inspect.walktree` |

an added import goes where `buff check --select I --fix` would sort it, with the project's isort
settings. in a notebook it goes in the cell that uses the name. `ty.completions.autoImport` turns off
the completions that add an import

## inlay hints

every kind of hint has a setting, `ty.inlayHints.<name>`. all are on by default:

| setting                      | shows                                                                                 |
| ---------------------------- | ------------------------------------------------------------------------------------- |
| `variableTypes`              | the type of a variable without an annotation                                          |
| `callArgumentNames`          | the parameter each positional argument fills                                          |
| `parametrizeArgumentNames`   | the name a pytest `parametrize` mark passes each value by                             |
| `inferredRaises`             | the [exceptions](exceptions.md) a `def` raises without declaring them                 |
| `inferredVariance`           | the [variance](variance.md) of a type parameter                                       |
| `inferredReification`        | `reified` on a type parameter that the body reifies                                   |
| `inferredOverride`           | `override` on a method that overrides without the modifier                            |
| `inferredReads`              | the observables a `def` reads while composing (basedpython-ui)                        |
| `parameterStability`         | `unstable` on a composable's parameter that cannot be compared (basedpython-ui)       |
| `derivedDependencies`        | what a `derived(...)` computation depends on (basedpython-ui)                         |
| `inferredInvalidations`      | the composables and `derived` values that a state write runs again (basedpython-ui)   |
| `callTypeArguments`          | the type arguments of a generic call                                                  |
| `typeArgumentNames`          | the type parameter that a positional type argument fills                              |
| `numericPromotions`          | the types that numeric promotion adds to `float` and `complex`                        |
| `revealedTypes`              | what a `reveal_type` call reveals                                                     |
| `implicitParameters`         | the `it` of a [trailing lambda](trailing-lambdas.md)                                  |
| `implicitSelf`               | the `self` of an [`init(...)`](init-method.md)                                        |
| `lambdaParameterTypes`       | the type of a `lambda` parameter without an annotation                                |
| `inheritedParameterTypes`    | the type a parameter takes from the method it overrides                               |
| `inheritedParameterDefaults` | the [default](inherited-defaults.md) a parameter takes from that method               |
| `returnTypes`                | the return type of a `def` without one                                                |
| `inferredParameterTypes`     | the `some` bound that a parameter without an annotation gets from the body            |
| `fixtureParameterTypes`      | the type of what [pytest](../frameworks/pytest.md) passes to a parameter              |
| `inferredBaseTypeArguments`  | the type arguments that a generic base gets from the class's overrides                |
| `propertyTypes`              | the type of a [property](properties.md) without one                                   |
| `implicitArguments`          | the [context arguments](context-parameters.md) of a call                              |
| `enumValues`                 | the implicit value of an [enum](enums.md) member                                      |
| `stubTypes`                  | an annotation or base class that only the module's stub has                           |
| `stubOnlyMembers`            | a member that only the module's stub has, on lines of its own                         |
| `templateBindingTypes`       | the type of a `{% for %}` variable in a [template](../frameworks/django-templates.md) |
| `resolvedTemplates`          | the file that a template's `{% extends %}` refers to                                  |

`typeArgumentNames` also changes the other hints of a `.by` file. with it on, a type is shown as
`dict[Key=str, Value=int]`, and with it off as `dict[str, int]`

assignments lined up by hand stay lined up when hints are drawn between them (*plugin*)

## hover

hovering a name shows its kind and dotted name, its type or signature, and its docstring. a decorated
function is shown as the source declares it, with its decorators. when the decorators change its type,
that type is shown first

*type info* (*plugin*) shows the type of each expression around the caret or selection, from the
smallest to the whole statement

## navigation

| action                  | goes to                                                                        |
| ----------------------- | ------------------------------------------------------------------------------ |
| go to definition        | the declaration. on the class in a call, the `__init__` or `__new__` that runs |
| go to type definition   | the class of the value                                                         |
| go to implementation    | the subclasses of a class, or the methods that override a method               |
| find references         | every use in the project                                                       |
| type hierarchy          | the base classes and subclasses                                                |
| call hierarchy          | the callers of a function, and what it calls                                   |
| workspace symbols       | any symbol in the project                                                      |
| go to super (*plugin*)  | the members that a member overrides                                            |
| go to test (*plugin*)   | the tests that call a function or class, or a place for a new test             |
| test subject (*plugin*) | the functions and classes of the project that a test calls                     |

- a class that inherits its constructor from `object` has no `__init__` to go to, so go to definition
    goes to the class
- a workspace symbol query can be dotted: `Shape.describe` finds `describe` in the class `Shape`. each
    part matches any letters of the name in order
- a test's subjects are what it calls. file names are not considered
- find usages in the plugin groups the results: imports, `isinstance` checks, type hints, base
    classes, writes and reads

the plugin shows a count of usages, subclasses and overrides above each class, function and method.
imports are not counted. tests, autouse fixtures and dunder methods have no usage count

## reading and selecting

- **outline**: a [property](properties.md) is one entry, and an attribute that a method assigns on
    `self` is listed as a field. inherited members can be shown (*plugin*)
- **folding**: imports, `# region` to `# endregion`, runs of comments, docstrings, functions, classes,
    other blocks, call arguments, and strings and collections that span lines
- **extend selection**: grows from a word to the string or element, the element with its comma, the
    contents of the brackets, the statement, the body, and the whole definition
- **highlighting**: names are coloured by what they refer to. with the cursor on a keyword, the
    keywords that belong to it are highlighted, such as the `elif` and `else` of an `if` or the
    `return`s of a `def`
- [language injection](language-injection.md) highlights other languages inside strings (*plugin*)

## typing

typing the `:` of an `elif`, `else`, `except`, `finally` or `case` moves the line out to the statement
it continues. the editor's format-on-type setting has to be on:

```text
for item in items:
    if item:
        handle(item)
        else:   # moved out to the `if` when the `:` is typed
```

it moves to the innermost open statement that can take the clause, and it is never moved further in

these need the plugin:

- **complete current statement** closes open strings and brackets, adds the `:` of a header and the
    `()` of a `def`, and starts the next line at the right indentation. `print(len("a` becomes
    `print(len("a"))`
- **docstring stub**: Enter after `"""` at the top of a function writes a section for its parameters,
    and one for what it returns or yields. the format is reStructuredText, google, numpy or plain, and
    without a chosen one it follows the other docstrings of the file
- **paste**: code pasted from another module can bring the imports it needs. names that are already
    bound where it is pasted are left alone

## refactorings

a refactoring keeps the behaviour of the program, or it is refused with the reason. an editor may leave
a refused one out of its menu instead of showing why

| refactoring                                   | where                                                                 |
| --------------------------------------------- | --------------------------------------------------------------------- |
| inline variable                               | a variable that is assigned once, on the assignment or any read of it |
| extract variable                              | a selected expression, or one around the caret                        |
| introduce constant                            | an expression made of literals. it moves to the top of the module     |
| introduce parameter                           | an expression made of literals, in a function                         |
| introduce attribute                           | an expression in a method                                             |
| extract function                              | selected statements. from a method, they become a method              |
| add return annotation                         | a `def` without a return type                                         |
| convert to or from `data class`               | the header of a class, in `.by` files                                 |
| put on separate lines or one line             | a list of arguments, parameters or elements                           |
| invert `if`                                   | an `if` with an `else`                                                |
| apply De Morgan's law                         | an `and` or `or`                                                      |
| convert quotes                                | a string or bytes literal                                             |
| convert loop to comprehension                 | a loop that fills an empty list, set or dict                          |
| invert boolean                                | a boolean variable or parameter, or a function that returns `bool`    |
| move (*plugin*)                               | a function, class or variable at the top level of a module            |
| pull members up, push members down (*plugin*) | the members of a class                                                |
| extract superclass (*plugin*)                 | the members of a class                                                |
| change signature (*plugin*)                   | a function or method                                                  |
| unwrap or remove (*plugin*)                   | a block or a clause of one                                            |

### inline and extract

inlining adds parentheses only where they are needed. inlining `square` here writes
`math.pi * radius ** 2`:

```python
import math

def area(radius: float) -> float:
    square = radius ** 2
    return math.pi * square
```

these are refused when moving the expression could change what the program does:

- inlining: a value that could have changed or has effects is only inlined into a single read in the
    next statement. arithmetic and comparisons on literals and on `final` numbers and strings can be
    inlined anywhere
- extracting a variable: an expression that runs more than once or not always, such as a loop's
    condition, the right side of an `and` or the body of a lambda, or one that runs after something
    with effects
- introducing a constant or parameter: anything but literals and operations on them that cannot raise
- introducing an attribute: a class with `__slots__`, a frozen data class, an enum, a named tuple, a
    protocol or a `TypedDict`, and static, class and decorated methods
- extracting a function: statements that contain `return`, `yield`, `global`, `nonlocal` or `del`,
    a `break` or `continue` of a loop outside them, or a variable that is not assigned on every path

part of a chain can be extracted when grouping it differently gives the same result: `b + c` of
`a + b + c` for integers and strings, but not for floats

### rewrites

```python
# before
out = []
for i in items:
    if i > 1:
        out.append(i * 2)

# after converting the loop to a comprehension
out = [i * 2 for i in items if i > 1]
```

```python
# before
if not a or b is None:
    first()
else:
    second()

# after inverting the `if`
if a and b is not None:
    second()
else:
    first()
```

- **add return annotation** is refused when part of the return type is unknown
- **to a data class** is refused for an enum, a class that is already a dataclass, one with its own
    `__slots__`, one with a method that assigns an attribute the class does not declare, and one that
    calls `super()` without arguments. **from a data class** is refused when a default is a
    `field(...)` call
- **separate lines or one line** is refused when the list contains a comment
- **invert `if`** is refused for an `if` with an `elif`. a comparison of floats becomes
    `not (x > 1)`, because `x <= 1` differs for `nan`
- **invert `if`** and **De Morgan's law** are refused when a comment in the condition would be lost.
    De Morgan's law is also refused when the value of the expression is used, unless it is a `bool`
- **convert quotes** is refused for a raw string that contains the new quote
- **loop to comprehension** is refused when the loop has an `else`, a `yield` or a comment that would
    be lost, reads the collection it fills, or is in a class body, and when the loop variable is used
    outside the loop

inverting a boolean renames it, and changes every use in the project to match:

```python
# before
ready = True
if ready and x:
    ready = check()
print(not ready)

# after
not_ready = False
if not not_ready and x:
    not_ready = not check()
print(not_ready)
```

it is refused for:

- attributes, methods and the parameters of methods
- values that are not a `bool`, and names that are unpacked into, augmented or used as a loop target
- a parameter that a call passes by position or unpacking
- a function that is `async`, a generator, defined twice, or used other than by calling it
- a name that is listed in `__all__`, imported under another name, or printed by `f"{name=}"`

### move

moving a definition takes its decorators and the comments above it along, adds the imports it needs,
and updates every reference in the project:

```python
# shapes/util.py
import math

RATE = 2

def area(r):
    return math.pi * r * r * RATE
```

```python
# shapes/geometry.py, after moving `area` into it
import math
from shapes.util import RATE

def area(r):
    return math.pi * r * r * RATE
```

it is refused when:

- the definition reads a private name of its module, such as `_SECRET`
- the two modules would import each other
- the target already has the name, or binds a name or builtin that the definition reads to something
    else
- the definition, or a name it reads, is bound more than once in the module
- the definition assigns a `global`, or reads `__name__` or `__file__`
- one module is `.by` and the other is python

### pull up, push down and extract a superclass

pulling up moves members, or a base class such as a mixin, to a superclass in the project. pushing down
copies members into each subclass that does not define them. `override` is added and removed where the
move requires it. extracting a superclass creates it from the chosen members:

```python
class Shape: ...

# before
class Square(Shape):
    SIDES = 4

    def area(self): ...
```

```python
class Shape: ...

# after extracting `SIDES` into `Polygon`
class Polygon(Shape):
    SIDES = 4


class Square(Polygon):
    def area(self): ...
```

| refused for           | when                                                                                                                                                    |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| all three             | a `__private` member, or a method that reads `__class__`                                                                                                |
| pull up and push down | a member that could not move between the modules (see [move](#move))                                                                                    |
| pull up               | the member uses an attribute the superclass does not have, or the superclass already has the member                                                     |
| pull up               | another class would then inherit a different member, or no method resolution order would exist                                                          |
| pull up               | the member calls `super()` and the class has other bases                                                                                                |
| push down             | the member is used through the class itself, or nothing subclasses the class                                                                            |
| extract superclass    | a member uses an attribute that stays behind                                                                                                            |
| extract superclass    | a generic class, an enum, a `Protocol`, `NamedTuple` or `TypedDict`, a class with keywords other than `metaclass`, or an attribute of a decorated class |

### change signature

parameters can be added, removed, reordered, renamed, and given other kinds, defaults and annotations.
the function's name and return type can change too. every call in the project is rewritten:

```python
# `box(width, height=1, *, scale=1.0)` becomes `box(height, width, *, scale=1.0)`
box(2, 3)                    # box(3, 2)
box(2, height=3, scale=2.0)  # box(width=2, height=3, scale=2.0)
```

it is refused, with the file and line of the call where there is one, when:

- a call unpacks `*args` or `**kwargs` into the function, or the function is used without being called,
    unless every existing call stays valid
- a call would lose an argument that may have effects, or has nothing to pass for a new parameter
    without a default
- the body still reads a removed parameter, or already uses the name of a new one
- the method overrides another or is overridden
- the function is overloaded, defined more than once, or replaced by its decorator

### unwrap and remove

unwrapping replaces an `if`, `for`, `while`, `try` or `with` with one of its bodies. removing deletes an
`elif`, `else`, `except` or `finally`. unlike the other refactorings, these change what the program does.
they are refused when:

- a loop's body has a `break` or `continue`
- a `try` would be left without an `except` or `finally`
- the body of a `try` with a `finally` can `return`, `raise`, `break` or `continue`

## override and implement members

the plugin's *override methods* and *implement methods* list the inherited methods and write the chosen
ones:

```by
from abc import ABC
from pathlib import Path

class Shape(ABC):
    abstract def area(self) -> float
    def save(self, to: Path): ...

class Square(Shape):
    # written by the editor
    override def area(self) -> float:
        ...

    override def save(self, to: Path):
        super.save(to)
```

the body of an abstract method is `...`, which the checker reports until you write it. the declarations get the modifiers and type arguments they need, and types are imported. `final` and
`private` methods and constructors are not listed. it works in `.by` files

## rename

renaming a symbol changes its declaration and every use in the project

- a name that is not an identifier or is a keyword is refused, and so is renaming a builtin or
    something declared outside the project
- renaming a method also offers to rename the methods that override it, renaming a parameter offers the
    same parameter in overriding methods, and renaming a class offers to rename a module named after it.
    these offers need an editor that can show optional edits
- renaming a [pytest fixture](../frameworks/pytest.md#in-an-editor) changes the parameters and strings
    that request it

renaming or moving a file or directory in the editor updates the imports of its modules:

```by
import alpha.util
import alpha.util as util
from alpha.util import thing
from alpha import util
from .util import thing
```

- uses of the module's name in the code are updated too, such as `alpha.util.thing()`
- a module named in a string, such as `importlib.import_module("alpha.util")`, is not changed
- an import that would need a different statement is not changed. moving `alpha.util` to `beta.util`
    does this to `from alpha import util`. these are only listed in the server's log

## quick fixes

- **import a name**: an unresolved name gets a fix for each module that has it. the plugin can add the
    import as you type when there is only one
- **ignore a diagnostic**: `Ignore '<rule>' for this line` writes `# ty: ignore[<rule>]` at the end of
    the line, and `Ignore '<rule>' in this file` writes it at the top of the file. a comment that is
    already there gets the rule added. inside the brackets, rule names complete, and hovering one shows its documentation. in a
    `# type: ignore[...]` comment, the rules complete with the prefix `ty:`
- **declare a dependency**: an import of an undeclared package can be added to `pyproject.toml`, or
    installed with uv (see [dependencies](dependencies.md))
- **mark a return value** as safe to ignore, on an
    [`unused-return-value`](unused-return-value.md) warning

## diagnostics

`ty.diagnosticMode` chooses which files are checked:

| `diagnosticMode` | reports                           |
| ---------------- | --------------------------------- |
| `openFilesOnly`  | the files that are open (default) |
| `workspace`      | every file of the project         |
| `off`            | nothing                           |

`workspace` uses more memory. it also lets `by check` reuse the results through
[the project server](project-server.md)

a file without errors is also transpiled, and what stops that is reported as `by build` reports it:

| code                | reported when                                            |
| ------------------- | -------------------------------------------------------- |
| `transpile-refused` | the module cannot be transpiled                          |
| `invalid-syntax`    | the resulting python is not valid for the target version |
| `internal-error`    | the transpiler failed because of a bug in it             |

```by
from typing import Optional  # error: [transpile-refused]

x = Some(3)
print(x!)
```

these are only reported for open files

### unreachable code

code that can never run is faded, and hovering it shows why. it is a hint with the code
`unreachable-code`, which is not a rule: no configuration or `# ty: ignore` comment turns it off

| message                                                                              | cause                                                                             |
| ------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------- |
| `Code is always unreachable`                                                         | a `return`, `raise`, `continue` or a call that never returns comes before it      |
| `Code is unreachable` and `This may depend on your current environment and settings` | a python version, platform or `TYPE_CHECKING` branch, or a type that rules it out |

a call that never returns also ends the statement it is in, so the parts that would run after it are
faded:

```python
def f():
    print(exit())   # `print(` and `)` are faded: `print` is never called
    return          # faded
```

- only a call that the statement always makes counts. a call in the right side of an `and` or `or`, a
    branch of a conditional expression, the body of a lambda or comprehension, an `assert`, or the test
    of an `if` or `while` does not
- the called function has to be declared to return `Never`, or have a body that never completes. a
    generic call whose result happens to be `Never` does not count when it is inside a larger expression

## tests

the plugin's test tree, gutter icons and results use the tests that the language server finds

| `ty.testCollection`  | tests come from                                                                      |
| -------------------- | ------------------------------------------------------------------------------------ |
| `"pytest"` (default) | pytest, which collects them in the background when the server starts and after saves |
| `"static"`           | the text of the test files. no project code runs                                     |

- collecting with pytest imports the test modules and `conftest` files. it never runs in a workspace the
    editor does not trust
- it needs pytest 8.0 or later. when pytest cannot collect, the tests are read from the text and the
    editor is told why
- a file that fails to import is shown with its error. the other files are still collected
- collecting writes nothing to the project: caches, coverage data and reports are switched off or
    written elsewhere

tests read from the text can lack things that only pytest knows. a parametrized test lists its cases
only when they are written out as literals, no hook or plugin can change them, and pytest is 9.1 or
later

a code lens above a test names the autouse fixtures that run for it, as described in
[pytest support](../frameworks/pytest.md#in-an-editor)

### which runner is used

tests in a django project run with `manage.py test`, and all others with pytest. a django project uses
pytest when one of these sets django up for it:

- pytest-django is installed, or declared in `pyproject.toml`
- `DJANGO_SETTINGS_MODULE` is set in the pytest configuration
- a `conftest` calls `django.setup`

a directory below `manage.py` that has its own pytest configuration, or a `pyproject.toml` that declares
pytest, also uses pytest

## endpoints and django structure

the plugin lists the project's HTTP routes in its *Endpoints* view, and the apps, models, admin classes,
views, forms, signal receivers and commands of a [django](../frameworks/django.md) project

- routes come from FastAPI applications and routers, with the prefixes of
    `include_router`, and from the `urlpatterns` that `ROOT_URLCONF` reaches
- a route is left out when its path, prefix or method is not a constant string
- parts of a django project that depend on a setting whose value cannot be determined may be missing

## merges and diffs

the plugin's merge tool resolves these conflicts:

| conflict                                                                                     | result                                                              |
| -------------------------------------------------------------------------------------------- | ------------------------------------------------------------------- |
| both sides changed imports                                                                   | the imports of both, sorted, without those that either side removed |
| both sides added functions or classes                                                        | all of them                                                         |
| both sides added elements to a list, set, tuple, dict or decorator list, in different places | all of them                                                         |
| the sides differ only in formatting                                                          | yours                                                               |

everything else is left to you, including elements that both sides added in the same place, a name that
the two sides bind differently, and imports next to a comment

after a merge, imports that the code still needs are added again, and imports that nothing uses any more
are removed. when the two sides import a needed name from different places, you are asked which to use

a diff can ignore changes to imports and formatting

git can merge the same way without an editor: see [`by init --git-merge`](../cli-reference.md#by-init)
and [`by merge-driver`](../cli-reference.md#by-merge-driver). this needs git 2.44 or later

## source roots

`ty.sourceRoots` lists extra directories to import from. the plugin sends the directories marked as
source roots in the IDE:

```json
{ "ty.sourceRoots": ["lib"] }
```

- they are searched after the project's own roots, so a project module wins over one of the same name
- a relative path is relative to the workspace folder. a path that is not a directory is skipped
- a script with inline metadata (`# /// script`) does not use them
- a change needs a restart of the server

modules in a source root are not part of the project:

- `by build --wheels` does not ship them, and an import of one from a shipped module is reported as
    `unshippable-first-party-module`
- a directory that is outside the project or excluded from it is reported as
    `shadowed-first-party-module`, because the program cannot import from it
- an [`api.lock`](api-lock.md) that names a type from one can be reported as `stale-api-lock`

on the command line, use [`--source-root`](../cli-reference.md#source-roots). to add a root for everyone
who works on the project, set `environment.root` in the [configuration](../configuration.md)

## settings

| setting                                      | default           | what it does                                                      |
| -------------------------------------------- | ----------------- | ----------------------------------------------------------------- |
| `ty.diagnosticMode`                          | `"openFilesOnly"` | which files are [checked](#diagnostics)                           |
| `ty.showSyntaxErrors`                        | `true`            | report syntax errors                                              |
| `ty.completions.autoImport`                  | `true`            | complete names that are not imported                              |
| `ty.completions.importStyle`                 | `"from"`          | how a completion [imports](#names-that-are-not-imported) a module |
| `ty.completions.completeFunctionParentheses` | `true`            | write the parentheses of a call                                   |
| `ty.completions.postfixTemplates`            | `true`            | offer [postfix templates](#postfix-templates)                     |
| `ty.inlayHints.<name>`                       | `true`            | show a kind of [inlay hint](#inlay-hints)                         |
| `ty.testCollection`                          | `"pytest"`        | where the list of [tests](#tests) comes from                      |
| `ty.sourceRoots`                             | none              | extra directories to [import from](#source-roots)                 |
| `ty.configuration`                           | none              | project options that override the configuration file              |
| `ty.configurationFile`                       | none              | the configuration file to use                                     |
| `ty.disableLanguageServices`                 | `false`           | turn off everything but diagnostics                               |

`logLevel`, `logFile` and `untrustedWorkspace` are read when the server starts, so an editor passes them
as initialization options
