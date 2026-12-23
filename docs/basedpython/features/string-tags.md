# custom string tags

a name written directly before a string literal, without a space, calls that function with the
string as a [`Template`](https://docs.python.org/3/library/string.templatelib.html):

```by
query = sql"select * from {table} where id = {id}"
```

transpiles to:

```python
query = sql(t"select * from {table} where id = {id}")
```

the tag can be any callable that accepts a `Template`. the type of the expression is the return type
of the call:

```by
from string.templatelib import Template

def sql(template: Template) -> str:
    return "?".join(template.strings)

sql"select {1}"  # "select ?"
```

the function always receives a `Template`, including when the string has no `{}` in it

## which names can be a tag

every name except the string prefixes of python:

| written                 | is a                   |
| ----------------------- | ---------------------- |
| `f"x"`, `rb"x"`, `t"x"` | string, as in python   |
| `ff"x"`, `sql"x"`       | call of `ff` and `sql` |

to use a function called `f` as a tag, call it: `f(t"x")`

a tag cannot be combined with a prefix. `sqlr"..."` is a call of `sqlr`, and escapes such as `\n` are
always processed

## attributes

a tag can be an attribute:

```by
doc.text"hello {who}"
```

transpiles to:

```python
doc.text(t"hello {who}")
```

in a [trailing lambda](trailing-lambdas.md) with an [implicit receiver](implicit-receivers.md), a
method of the receiver can be used as a tag without naming the receiver:

```by
root.div:
    text"hello {who}"
```

## older python versions

template strings were added in python 3.14 ([PEP 750](https://peps.python.org/pep-0750/)). for an
older target the function receives a [polyfill](polyfills.md) with the same `strings` and
`interpolations`. `string.templatelib` cannot be imported there, so the parameter cannot be annotated
as a `Template`
