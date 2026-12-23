# dedented triple-quoted strings

a triple-quoted string that opens with a newline has its indentation removed:

```by
def doc():
    return """
        hello
          world
        """
```

its value is `"hello\n  world"`. the indent that every line shares is removed, and so are the
first and last newlines

the type checker uses the same value, including for regular expressions and the names in
`__all__`

## which strings are dedented

a string is dedented when

- the string is triple-quoted (`"""` or `'''`)
- the opening quote is immediately followed by a newline (`"""\n`)
- the closing quotes are on a line of their own

this applies to plain strings, raw strings, f-strings and t-strings. bytes literals and
strings that are part of an implicit concatenation are not dedented

## the closing quotes

the closing quotes cannot be indented further than the content. this is a syntax error:

```by
text = """
  asdf
    """  # error: closing `"""` is indented more than the content
```

they can be indented less than the content, which makes no difference to the value

## replacement fields

the code in a replacement field of an f-string or t-string is not changed, and its
indentation does not count towards the shared indent. a triple-quoted string inside a field
is dedented by the same rules:

```by
values = [1, 2]
message = f"""
    total: {sum(
        values
    )}
    note: {"""
        nested
          text
        """}
    """
```

`message` is `"total: 3\nnote: nested\n  text"`

## transpilation

interpolations are kept:

```by
greet = f"""
    hello {name}
    """
```

transpiles to:

```python
greet = f"""\
hello {name}\
"""
```

a raw string is written as a plain string with the same value:

```by
pattern = r"""
    \d+ "units"
    """
```

transpiles to:

```python
pattern = """\
\\d+ \"units\"\
"""
```

## line continuations

a `\` at the end of a line joins it to the next line, after that line's indent is removed. on
the last line of the content it is a syntax error, except in a raw string

## `textwrap.dedent`

the result differs from `textwrap.dedent`, which keeps the first and last newlines.
`textwrap.dedent("\n    a\n    ")` is `"\na\n"`, and the same text as a dedented string is `"a"`
