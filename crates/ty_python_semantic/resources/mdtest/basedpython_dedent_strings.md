# dedented triple-quoted strings

A lone triple-quoted string that opens with a newline and closes on a line of its own is dedented:
the transpiler strips the indent its lines share, and drops the opening newline and the line the
closing quotes sit on. Its value is the text that is left, so that is the literal we infer.

## the value is the dedented text

```by
def f():
    text = """
        hello
          world
        """
    reveal_type(text)  # revealed: "hello\n  world"
```

A blank line keeps only its newline, however much whitespace it was written with.

```by
text = """
    a

    b
    """
reveal_type(text)  # revealed: "a\n\nb"
```

Escapes are read from the dedented text, and a raw string keeps its backslashes.

```by
escaped = """
    \t(\
    x
    """
reveal_type(escaped)  # revealed: "\t(x"

raw = r"""
    \d+
    """
reveal_type(raw)  # revealed: "\\d+"
```

## f-strings

The literal text of an f-string is dedented the same way.

```by
def f(name: str):
    # revealed: "hello\n  there"
    reveal_type(f"""
        hello
          there
        """)
```

## replacement fields

```toml
[environment]
python-version = "3.12"
```

A replacement field is code. A line that starts inside one continues the field rather than starting
a line of the string's text, so nothing is stripped from it, and a string nested in the field keeps
the text it was written with.

```by
kept = f"""
    x {'''p
        q'''} y
    """
reveal_type(kept)  # revealed: "x p\n        q y"
assert kept == "x p\n        q y"
```

A dedented string nested in a field is dedented by its own lines.

```by
nested = f"""
    outer {"""
        inner
          more
        """} end
    """
reveal_type(nested)  # revealed: "outer inner\n  more end"
assert nested == "outer inner\n  more end"
```

A line that starts inside a field plays no part in the indent the lines of text share, however
shallow it is.

```by
shallow = f"""
    a {'''x
  y'''} b
    """
reveal_type(shallow)  # revealed: "a x\n  y b"
assert shallow == "a x\n  y b"
```

The literal text of a raw f-string keeps its backslashes, while a string nested in one of its fields
reads its own escapes and quotes.

```by
raw = rf"""
    \d {'''it's
      "\t"'''}
    """
reveal_type(raw)  # revealed: "\\d it's\n      \"\t\""
assert raw == "\\d it's\n      \"\t\""
```

Code in a field can span lines, and what a lowering makes of it is kept.

```by
class A:
    b: int = 3

def describe(a: A | None) -> str:
    return f"""
        value {a?.
            b} end
        """

assert describe(A()) == "value 3 end"
assert describe(None) == "value None end"
```

## t-strings

```toml
[environment]
python-version = "3.14"
```

So is the literal text of a t-string: its `strings` are read from the dedented text.

```by
from string.templatelib import Template

def greet(name: str) -> Template:
    return t"""
        hello {name}
          there
        """

assert greet("you").strings == ("hello ", "\n  there")
```

## strings that are not dedented

A string written on the line of its opening quotes, a string whose lines share no indent, a bytes
literal and a string written as several adjacent literals are all left as written.

```by
inline = """one line"""
reveal_type(inline)  # revealed: "one line"

unindented = """
a
"""
reveal_type(unindented)  # revealed: "\na\n"

data = b"""
    a
    """
reveal_type(data)  # revealed: b"\n    a\n    "

joined = """
    a
    """ "b"
reveal_type(joined)  # revealed: "\n    a\n    b"
```

## strings a dedent cannot read

The closing quotes set the depth the content is written at, so content written shallower than them
has no consistent dedent, and we reject the string.

```by
# error: [invalid-syntax] "is indented more than the content of the triple-quoted string"
text = """
  a
    """
```

A `\` ending the last line would continue the string past the newline before the closing quotes,
which is the newline the dedent drops, so we reject that too. A raw string has no line continuation,
and keeps its backslash.

```by
# error: [invalid-syntax] "a line continuation cannot end the last line of a dedented string, whose newline the dedent drops"
text = """
    a\
    """

# error: [invalid-syntax]
formatted = f"""
    a\
    """

raw = r"""
    a\
    """
reveal_type(raw)  # revealed: "a\\"
```

## a dedented name in `__all__`

`__all__` holds what the program does, so a name written in a dedented string is exported.

`exporter.by`:

```by
def f(): ...
def g(): ...

__all__ = ["""
    f
    """]
```

```by
from exporter import *

f()
g()  # error: [unresolved-reference]
```
