# main function

a function named `main` at module level runs when the file is run as a program:

```by
def main():
    print("hello")
```

transpiles to:

```python
def main():
    print("hello")
if __name__ == "__main__":
    main()
```

## async

an `async def main` runs with `asyncio.run`:

```by
async def main():
    await serve()
```

transpiles to:

```python
import asyncio
async def main():
    await serve()
if __name__ == "__main__":
    asyncio.run(main())
```

## command-line arguments

the parameters of `main` are the command-line arguments of the program. each one can be given by
position or by name:

```by
def main(name: str):
    print(name)
```

```console
$ by run main asdf
asdf
$ by run main --name asdf
asdf
```

a parameter with a default is optional. an underscore in a name can be written as a dash:

```by
from pathlib import Path

def main(name: str, count: int = 1, out_dir: Path = Path("."), verbose: bool = False):
    """greet someone repeatedly"""
```

```console
$ by run main bob 3 /tmp --verbose
$ by run main --name bob --count 3 --out-dir /tmp --verbose
```

`by run main -- --help` prints the usage, with the docstring of `main` as the description

### types

| annotation                    | on the command line                                                   |
| ----------------------------- | --------------------------------------------------------------------- |
| `str`, `int`, `float`, `Path` | the value is converted to the type                                    |
| `bool`                        | a flag, `--verbose` or `--no-verbose`. it cannot be given by position |
| `"fast" \| "slow"`            | one of the values. `Literal["fast", "slow"]` is the same              |
| `T?` or `T \| None`           | the same as `T`                                                       |

a value that does not fit is reported before `main` runs:

```console
$ by run main bob notanint
python3 -m main: error: argument count: invalid int value: 'notanint'
```

a `bool` without a default is required, so one of the two flags has to be given

a parameter of any other type cannot be given on the command line, and keeps its default.
this includes a union of a type and a literal, such as `int | "auto"`. if such a parameter has
no default, `main` does not run automatically

### other arguments

`*rest` as the first parameter receives the arguments that do not match a parameter:

```by
def main(*rest: str, games: int = 1):
    print(games, rest)
```

```console
$ by run main --games 3 --LadderServer 127.0.0.1
3 ('--LadderServer', '127.0.0.1')
```

the values are converted to the type of `rest`. a misspelled flag also ends up in `rest`, and is
not reported

a `*rest` after another parameter, and `**kwargs`, receive nothing from the command line

a keyword-only parameter can only be given by name

## which function runs

only a function at module level counts. when there are several, the last one runs

`main` does not run automatically when:

- the module already calls it, with `if __name__ == "__main__":` or `main()` at module level
- it is marked `private`
- it has a required parameter that cannot be given on the command line

## the project entry point

`by run` without a module runs the one set in the configuration:

```toml
[tool.basedpython.run]
main = "app.cli"
```

see the [cli reference](../cli-reference.md#by-run)

## the guard's line

in a traceback, the line that calls `main` is shown as the line that defines it:

```by
let numbers: dict[str, int] = {}


def main():
    print(numbers["missing"])
```

```console
$ by run main
Traceback (most recent call last):
  File "/project/main.by", line 4, in <module>
    def main():
  File "/project/main.by", line 5, in main
    print(numbers["missing"])
          ~~~~~~~^^^^^^^^^^^
KeyError: 'missing'
```

for the same reason, a breakpoint on the `def main` line stops twice: when `main` is defined,
and when it is called

## completion

at module level, completing `main` writes the whole definition, unless the module already has
one
