# `str`ings and `Character`s

a grapheme cluster is what a reader sees as one character, and it can be several code
points. python's `str` works in code points. basedpython adds members to `str` that work in
grapheme clusters:

```by
def f(s: str):
    print(s.character_count, s.reversed, s.prefix(3))
```

`character_count` counts grapheme clusters, and `len` counts code points:

```by
flag = "🇺🇸"           # "\U0001F1FA\U0001F1F8"
flag.character_count  # 1
len(flag)             # 2

facepalm = "🤦🏼‍♂️"       # face + skin tone + zwj + male sign + variation selector
facepalm.character_count  # 1
len(facepalm)             # 5
```

## installing `regex`

splitting a string into grapheme clusters uses the
[`regex`](https://pypi.org/project/regex/) package, so a program that uses these members
needs it at runtime:

```sh
uv add regex
```

without it, they raise `ImportError`. see [credits](../credits.md#regex) for its licence

## members

| member                            | result                | notes                                                              |
| --------------------------------- | --------------------- | ------------------------------------------------------------------ |
| `s.character_count`               | `int`                 | number of grapheme clusters                                        |
| `s.first`, `s.last`               | `Character \| None`   | `None` when the string is empty                                    |
| `s.characters`                    | `Sequence[Character]` | every grapheme cluster                                             |
| `s.character_at(i)`               | `Character`           | `i` may be negative. raises `IndexError` when out of range         |
| `s.reversed`                      | `str`                 | reversed by grapheme cluster, where `s[::-1]` reverses code points |
| `s.drop_first()`, `s.drop_last()` | `str`                 | all but the first or last grapheme cluster                         |
| `s.prefix(n)`, `s.suffix(n)`      | `str`                 | the first or last `n`, or all of them when there are fewer         |
| `s.unicode_scalars`               | `Iterator[str]`       | the code points                                                    |

with `s = "a🇺🇸é"`, which is three grapheme clusters and four code points:

```by
s.character_count  # 3
s.characters       # ['a', '🇺🇸', 'é']
s.character_at(1)  # '🇺🇸'
s.reversed         # 'é🇺🇸a'
s.prefix(2)        # 'a🇺🇸'
s.suffix(1)        # 'é'
```

python's own string operations are unchanged and work in code points: `len(s)`, `s[i]`,
`s[i:j]`, `for c in s`, `reversed(s)` and `s.count(sub)`, which counts occurrences of a
substring

the members are available on `str` and its subclasses. an attribute of the same name on another
type is not affected

## transpilation

| basedpython         | transpiled python                                  |
| ------------------- | -------------------------------------------------- |
| `s.character_count` | `len(_by_graphemes(s))`                            |
| `s.first`           | `(Character(_by_graphemes(s)[0]) if s else None)`  |
| `s.last`            | `(Character(_by_graphemes(s)[-1]) if s else None)` |
| `s.characters`      | `[Character(c) for c in _by_graphemes(s)]`         |
| `s.character_at(i)` | `Character(_by_graphemes(s)[i])`                   |
| `s.reversed`        | `"".join(_by_graphemes(s)[::-1])`                  |
| `s.drop_first()`    | `"".join(_by_graphemes(s)[1:])`                    |
| `s.drop_last()`     | `"".join(_by_graphemes(s)[:-1])`                   |
| `s.prefix(n)`       | `_by_prefix(s, n)`                                 |
| `s.suffix(n)`       | `_by_suffix(s, n)`                                 |
| `s.unicode_scalars` | `iter(s)`                                          |

`_by_graphemes`, `_by_prefix` and `_by_suffix` are helpers that the transpiler adds. when the
string is the result of a call, the call is evaluated once

reverse transpiling leaves these expressions as they are

## the `Character` type

`Character` is a subclass of `str` that holds one grapheme cluster. `first`, `last`,
`character_at` and `characters` return it:

```by
from basedpython_extensions import Character

def first_grapheme(s: str) -> Character:
    return s.character_at(0)

def first_code_point(s: str) -> Character:
    return s[0]                # error: `s[0]` is a `str`
```

the type checker knows that it is one grapheme cluster:

| operation                     | type         | why                        |
| ----------------------------- | ------------ | -------------------------- |
| `c.character_count`           | `Literal[1]` | one grapheme cluster       |
| `len(c)`                      | `int`        | can be several code points |
| `c.first`, `c.last`           | `Character`  | `c` itself                 |
| `c[i]`, `iter(c)`             | `str`        | a code point               |
| `c + c`, `c * n`, `c.upper()` | `str`        | can be longer than one     |

a string literal is assignable to `Character` when it is one grapheme cluster:

```by
a: Character = "a"    # ok
flag: Character = "🇺🇸"  # ok
b: Character = "ab"   # error: two grapheme clusters
c: Character = ""     # error: empty
```

so is the result of indexing a literal: `"hello"[0]` is `"h"`

### assigning a literal

assigning to a name annotated `Character` makes the value a `Character` at runtime:

```by
x: Character = "a"       # transpiles to `x: Character = Character("a")`
print(type(x).__name__)  # Character
```

this only happens when the annotation is `Character` itself. with
`x: Character | None = "a"` the value stays a `str`

## iterating a `Character` is reported

iterating over a `Character` gives its code points. the `iteration-over-character` rule warns
about it in a `for` loop, a comprehension, a splat and `yield from`:

```by
def f(c: Character):
    for x in c:  # warning: iteration over a `Character`
        ...
```

## scope

in a type, `Character` needs no import. as a value, such as in `isinstance(x, Character)`, import
it with `from basedpython_extensions import Character`. a local definition named `Character` takes
precedence

every module of a program uses the same `Character` class, so
`isinstance(x, Character)` works on a value made in another module
