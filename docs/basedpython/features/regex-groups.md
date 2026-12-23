# regex group types

when a regular expression is a string literal, the type of a match follows from the capture groups
in the pattern:

```py
import re

def f(text: str):
    if m := re.match("(a)(b)?", text):
        reveal_type(m[1])  # str
        reveal_type(m[2])  # str | None
        reveal_type(m.groups())  # tuple[str, str | None]
```

group 2 is optional in the pattern, so it can be `None`

this applies to `.py` files as well as `.by` files

## compiled patterns

a compiled pattern keeps its groups. so do the matches of `match`, `fullmatch`, `search` and
`finditer`, and the match passed to a replacement function in `sub` and `subn`:

```py
import re

p = re.compile(r"(?P<key>\w+)=(?P<value>.*)")

def f(line: str):
    if m := p.search(line):
        reveal_type(m.group("key"))  # str
        reveal_type(m.groupdict())  # a `TypedDict` with the items 'key' and 'value'

    re.sub("(a)(b)?", lambda m: str(m.groups()), line)  # `m.groups()` is `tuple[str, str | None]`
```

## types

for the pattern `"(a)(b)?"`:

| expression           | type                            |
| -------------------- | ------------------------------- |
| `m[0]`, `m.group(0)` | `str`                           |
| `m[1]`, `m.group(1)` | `str`                           |
| `m[2]`, `m.group(2)` | `str \| None`                   |
| `m.group(1, 2)`      | `tuple[str, str \| None]`       |
| `m.groups()`         | `tuple[str, str \| None]`       |
| `m.groups(0)`        | `tuple[str, str \| Literal[0]]` |
| `re.findall(...)`    | `list[tuple[str, str]]`         |
| `re.split(...)`      | `list[str \| None]`             |

- `findall` gives an empty string for a group that did not match, so its elements are never `None`
- `groupdict()` is a `TypedDict` of the named groups, or `dict[str, str | None]` when there are none
- a `bytes` pattern gives `bytes`

## optional groups

| pattern          | group         |
| ---------------- | ------------- |
| `(a)`            | always set    |
| `(a)+`           | always set    |
| `(?:(a))`        | always set    |
| `(?=(a))`        | always set    |
| `(a)?`           | optional      |
| `(a)*`           | optional      |
| `(a){0,3}`       | optional      |
| `(a)\|(b)`       | both optional |
| `(?!(a))`        | optional      |
| `(?(1)(a)\|(b))` | both optional |

verbose mode is taken into account, from the `flags` argument (`re.X` or `re.VERBOSE`) or from `(?x)`
in the pattern

## patterns that are not literals

when the pattern or its flags are not known, every group is `str | None`:

```py
import re

def f(pattern: str, text: str):
    if m := re.match(pattern, text):
        reveal_type(m.group(1))  # str | None
```

## errors

an invalid pattern, and a group that does not exist, are reported as `invalid-regex`:

```py
import re

re.compile("(")  # error: missing ), unterminated subpattern at position 0

def f(text: str):
    if m := re.match("(a)(b)", text):
        m.group(3)  # error: No such group: 3
```

the group is checked in `m[3]`, `m.group(3)`, `m.start(3)`, `m.end(3)` and `m.span(3)`, and by name
in `m.group("name")`

a pattern is checked by the rules of the target python version:

- a letter or digit after a backslash has to be a known escape. `\q` is an error, and so is `\z`
    before python 3.14
- a `bytes` pattern cannot have `\u`, `\U` or `\N`
- a backreference has to name a group that is already closed
- the name in `\N{...}` has to exist in the unicode version of that python:

```py
import re

re.compile(r"\N{EM  DASH}")  # error: undefined character name 'EM  DASH' at position 0
```

a character name is not checked when it is derived from the code point, such as
`CJK UNIFIED IDEOGRAPH-4E00`, or when the target is newer than python 3.15

a pattern with syntax that the type checker does not support is neither reported nor used for types
