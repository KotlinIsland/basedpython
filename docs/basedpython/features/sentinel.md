# sentinel

basedpython adds a `sentinel` statement for declaring named sentinel objects:

```by
sentinel MISSING
```

transpiles to:

```python
MISSING = sentinel("MISSING")
```

for a target of python 3.15 or later, where `sentinel` is a builtin. an older
target gets [a polyfill](#polyfill)

## syntax

`sentinel NAME` declares a module-level sentinel. the form is a soft keyword
followed by a single identifier and a newline. the identifier becomes the
sentinel name (used both as the python variable and as the string passed to
`sentinel(...)`)

```by
sentinel MISSING
sentinel UNSET
```

## scope

`sentinel` is a soft keyword: in any other position (`sentinel = 5`,
`sentinel(...)`) it parses as a regular identifier

## polyfill

python 3.15 ships [PEP 661](https://peps.python.org/pep-0661/)'s builtin
`sentinel`. for a target before 3.15, `typing_extensions.Sentinel` is used
instead, so `typing_extensions` 4.14 or later has to be installed where the
program runs:

```python
from typing_extensions import Sentinel

MISSING = Sentinel("MISSING")
```

from `typing_extensions` 4.16 the polyfill reprs as `MISSING`, as the builtin
does, and pickling or copying it gives back the same object. 4.14 and 4.15
repr it as `<MISSING>` and cannot pickle or copy it
