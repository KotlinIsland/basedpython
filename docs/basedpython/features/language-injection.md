# language injection

a comment can mark the language that is written inside a string. the
[PyCharm and IntelliJ plugin](intellij-plugin.md) then highlights, checks and completes the text in that
language:

```by
# language=javascript
script = "const total = items.length"
```

the language is the word after `language=`, and it has to be one that the IDE has. a string with a
language the IDE does not have stays an ordinary string

the marker applies to the statement below it. it can also be at the end of a statement, and then it
applies to that statement only:

```by
query = "select name from users"  # language=sql
```

above a `def`, it applies to the signature and not to the body

## marking a parameter

a parameter can be marked with `Annotated`, so that every string passed to it has the language:

```by
from typing import Annotated

def evaluate(source: Annotated[str, "language=javascript"]): ...

evaluate("const total = items.length")
```

the type of the parameter is still `str`

a function that passes its own parameter straight on to a marked one is covered too, also when the
functions are in different modules:

```by
from typing import Annotated

def evaluate(source: Annotated[str, "language=javascript"]): ...

def evaluate_twice(source: str):
    evaluate(source)
    evaluate(source)

evaluate_twice("const total = items.length")   # javascript
```

this does not work when the function assigns to the parameter, or uses it in a nested function. the
language is followed through at most 8 calls

## regular expressions

the pattern of a `re` function, such as `re.compile` or `re.sub`, is a regular expression without a
marker:

```by
import re

word = re.compile(r"(?P<word>\w+)")   # PythonRegExp
```

- renamed imports work, such as `from re import sub as replace`
- a pattern passed through another function is found as described [above](#marking-a-parameter)
- in an IDE without python's own dialect of regular expressions, `PythonRegExp` is highlighted as a
    general regular expression

a literal that is passed directly to a `re` function is also checked by the type checker, with the rule
`invalid-regex`. the plugin then hides the IDE's own errors for that pattern, so a mistake is reported
once

## what the language applies to

- the indentation that a triple-quoted string [removes](dedent-strings.md) is removed from the text too

- in a string with escapes, the language applies to the resulting text. `"\n"` is a newline

- adjacent literals are one text. their indentation is kept, because such a string is not
    [dedented](dedent-strings.md):

    ```by
    # language=sql
    query = "select name" " from users"
    ```

- f-strings and bytes are never injected

- a string marked `basedpython` is highlighted, and the type checker does not check it
