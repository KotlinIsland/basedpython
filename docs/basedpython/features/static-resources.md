# static resources

a json, toml or yaml file can be imported by its path. its contents become a typed value:

```yaml
# data/config.yaml
a:
    b:
        - 1
        - 2
```

```by
import "data/config.yaml" as config

config.a.b[1]  # 2
```

the file is read when the program is built, and its contents are written into the module:

```python
from typing import Final


class config:
    class a:
        b: Final = (1, 2)
```

the program does not read the file when it runs, and does not need a yaml or toml library

## what a document becomes

- a mapping becomes a class, and its keys become attributes
- a sequence becomes a tuple
- any other value keeps its literal type

```json
{ "name": "ty", "port": 8080, "ratio": 0.5, "debug": true, "missing": null, "ports": [80, 443] }
```

```by
import "settings.json" as settings

reveal_type(settings.name)     # "ty"
reveal_type(settings.port)     # 8080
reveal_type(settings.ratio)    # 0.5
reveal_type(settings.debug)    # True
reveal_type(settings.missing)  # None

settings.ports[7]     # error: index-out-of-bounds
settings.port = 9000  # error: invalid-assignment, every value is `Final`
```

the document does not have to be a mapping. for a `ports.json` that contains `[80, 443]`:

```by
import "ports.json" as ports

ports[0]  # 80
```

## the import

the path is relative to the file that imports it. it is written with `/` on every platform, and
cannot be absolute:

```by
import "data/config.yaml" as config
import "../shared/defaults.toml" as defaults
```

the `as` clause is required. a resource cannot be imported in the same statement as a module, or
with a [`lazy import`](lazy-imports.md)

## keys that cannot be attributes

these keys are left out of the value, and the import is reported (`unusable-resource-key`):

- a key that is not a valid name in python, such as `build-backend` or `class`
- a key that starts with `__` or `_by_`
- `Final`

```json
{ "build-backend": "hatchling.build", "root": "." }
```

```by
import "pyproject.json" as project  # warning: unusable-resource-key

project.root           # "."
project.build_backend  # error: missing-attribute
```

## formats

| extension        | notes                                                      |
| ---------------- | ---------------------------------------------------------- |
| `.json`          | an integer that does not fit in 64 bits is read as a float |
| `.toml`          | a date or time is read as a string                         |
| `.yaml` / `.yml` | one document per file, and every key has to be a string    |

a yaml alias is replaced by the value of its anchor. when a key is written twice in json or yaml, the last value is used

## errors

| diagnostic                | when                                                                                       |
| ------------------------- | ------------------------------------------------------------------------------------------ |
| `invalid-static-resource` | the file does not exist, is in another format or cannot be parsed, or the path is absolute |
| `unusable-resource-key`   | a key cannot be used as an attribute                                                       |

a program with an `invalid-static-resource` cannot be built

## limitations

- each module that imports a file gets its own copy. the values are equal, but the classes are not
    the same object
- converting python back to basedpython does not turn the classes back into an import
- in an editor, going to the definition of a value opens the file, but not at the line of the key
