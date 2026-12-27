# unused imports

`by check` reports an import in a `.by` file that is not used, as `unused-import`. `by check --fix` removes it:

```by
import json  # warning: `json` imported but unused
from enum import Enum

class Colour(Enum):
    RED = 1
```

## extensions

an import is also used when the file needs an [extension](extensions.md) or a conformance from that module:

```by
# colours.by
from enum import Enum

extension Enum:
    let lower_name: str
        get() = self.name.lower()
```

```by
# main.by
import colours  # ok, `lower_name` comes from here
from enum import Enum

class Colour(Enum):
    RED = 1

def describe(colour: Colour) -> str:
    return colour.lower_name
```

the module is needed when the file uses:

- a member of the extension, also by its bare name in a [receiver block](implicit-receivers.md)
- an [operator](extensions.md#operators) or a [conversion](extensions.md#conversions) of the extension
- a conformance, to pass a value as a protocol or to use the members of a protocol extension
- a [type test](extensions.md#the-type-test) that depends on a conformance

every import of the module counts, so `import colours`, `import colours.extra` and `from colours import something` are
all used in that case. an import inside a function counts for the whole file

## names in the output

an import is used when the generated python needs the name, although the source does not mention it. examples are:

- the enum of a bare `Red` or `case Red:`
- the classes in a type that is tested, by a [type test](types-at-runtime.md#type-tests), a [checked cast](cast.md#cast-raise-on-a-mismatch),
    [`raises`](exceptions.md) or a [soundness check](soundness.md)
- the type arguments of a [reified](types-at-runtime.md#reified-type-parameters-of-a-function) call

for `type AB = A | B`, the test `x is AB` uses `A` and `B`

## what is not reported

- an import in the body of a class
- an import of a `global` or `nonlocal` name
- a re-export: `import a as a`, `from a import b as b`, [`from a export b`](export-imports.md) or a name in `__all__`
- `from __future__ import ...`
- anything in a file with a syntax error

a name in an annotation counts as used, also when the import comes later or is in an `if TYPE_CHECKING:` block. a string
in an annotation does not, because it is a [literal type](literal-types.md)

when a name is imported twice and is not used in between, the first import is reported

## imports without a fix

these are reported, but `--fix` does not remove them:

- an import in the `__init__.by` of a package, because it could be a re-export
- an import in a `try` that handles `ImportError`, because it could be a test for whether the module is installed. use
    `importlib.util.find_spec` for that

## in an editor

`by server` has a code action, `source.optimizeImports.by`, that removes the unused imports of a `.by` file and sorts the
others. *Optimize Imports* in the intellij plugin uses it. to run it when a file is saved in vs code:

```json
{
  "[python]": {
    "editor.codeActionsOnSave": {
      "source.optimizeImports.by": "explicit"
    }
  }
}
```

it removes the imports that `--fix` does, also when the rule is off. it keeps an import that the `required-imports` option
of [`by lint`](linter.md) asks for

## suppressing

to keep an import that is not used, ignore the rule on that line:

```by
import side_effects  # ty: ignore[unused-import]
```

`by check --add-ignore` adds the comment to every import that is reported. to turn the rule off for some files, use a
[per-path override](../configuration.md#per-path-overrides)

## `F401`

the `F401` rule of [`by lint`](linter.md) does not check `.by` and `.byi` files, because it cannot see which extensions are
used. in those files:

- `# noqa: F401` has no effect, and `RUF100` reports it when it is enabled
- the code action `source.optimizeImports.ruff` sorts the imports and does not remove any
- the `lint.pyflakes.allowed-unused-imports` option does not apply
