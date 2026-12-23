# native compilation

`by compile` builds modules into native CPython extension modules, which are imported like the python
they replace

given `hot.by`:

```by
def total(n: int) -> int:
    result = 0
    for i in range(n):
        result += i * i
    return result
```

compile it and import it:

```console
$ by compile hot.by
/app/hot.by -> /app/build/hot.cpython-313-darwin.so

compiled 1 module(s)
$ PYTHONPATH=build python -c "import hot; print(hot.__file__, hot.total(10))"
/app/build/hot.cpython-313-darwin.so 285
```

a function that cannot be compiled is left as python, so the module still works. see
[code it cannot compile](#code-it-cannot-compile)

## what it writes

`by compile` writes everything [`by build`](../cli-reference.md#by-build) writes, and the extensions
as well. `build/`, in the project root, holds the whole project as importable python, with an
extension beside each compiled module. in a project that also has a `main.by`,
`by compile hot.by` leaves:

```text
build/
├── .by-manifest
├── _by_build.json
├── _by_launch.py
├── _by_sourcemap.py
├── by.h
├── hot.by
├── hot.c
├── hot.cpython-313-darwin.so
├── hot.cpython-313-darwin.so.built-from
├── hot.py
├── main.by
├── main.py
└── pyproject.toml
```

the tree has the same layout as the project, so `src/pkg/sub/dup.by` is written to
`build/src/pkg/sub/dup.cpython-313-darwin.so`. run the program with `build/_by_launch.py`, as for
`by build`. python imports an extension in preference to a `.py` file, so here `hot` is native and
`main` is interpreted

`-o DIR` writes to another directory

each run removes files from the previous run that it does not write itself. an extension is compiled
again when its generated C, `by.h`, the C compiler or its flags have changed, and is otherwise reused

## choosing what to compile

```sh
by compile                 # every .by and .py file in the project
by compile hot.by          # hot is native, every other module is interpreted
by compile a.by b.by       # a and b are native
```

the arguments are file paths, of `.by` or `.py` files. the whole project is checked and transpiled
whichever files are named

`by compile a.by` followed by `by compile b.by` leaves only `b` native. name every file you want
compiled in one run

### file names

a module whose name is not a valid identifier, such as the django migration
`shop/migrations/0001_initial.py`, compiles like any other.
`importlib.import_module("shop.migrations.0001_initial")` finds its extension

these files stay interpreted, and the command names each one with the reason:

- a file with a `.` in its name before the extension, such as `a.b.py`
- a file whose name has a space, or ascii punctuation other than `_` and `-`, such as `a b.py`
- a file below a directory that `import` cannot name, such as `my-app/`. if `my-app/` has its own
    `pyproject.toml`, run `by compile` inside it

## running it

`by run --compiled` compiles what the program imports, and runs it. with this `main.by`:

```by
from hot import total

print(total(10))
```

```console
$ by run --compiled main
285
```

the module being run is always interpreted. `--compiled` cannot be combined with `--coverage`

## code it cannot compile

a function or class that cannot be compiled keeps its interpreted definition, and runs at python's
speed. module-level code is always interpreted. `--verbose` lists what was left interpreted, and why.
add this to `hot.by`:

```by
def run_code(source: str) -> object:
    return eval(source)
```

```console
$ by compile hot.by --verbose
/app/hot.by -> /app/build/hot.cpython-313-darwin.so
info[declined]: `run_code` was left to its interpreted definition
 --> hot.by:7:1
  |
7 | / def run_code(source: str) -> object:
8 | |     return eval(source)
  | |_______________________^ `eval` with no namespace of its own runs in the calling frame's, and a compiled function pushes none

Found 1 diagnostic

compiled 1 module(s)
1 function(s) left to the interpreted definition
```

`--require-native` fails when any function is left interpreted:

```console
$ by compile hot.by --require-native
by failed
  Cause: could not compile /app/hot.by
  Cause: `require-native` is on and 1 function(s) were left interpreted:
  run_code: `eval` with no namespace of its own runs in the calling frame's, and a compiled function pushes none
```

`--no-any` fails when a compiled signature contains `dynamic`, which compiles to slower code. add this
as `loose.by`:

```by
def loose(x: dynamic) -> dynamic:
    return x
```

```console
$ by compile loose.by --no-any
by failed
  Cause: could not compile /app/loose.by
  Cause: `no-any` is on and 2 place(s) in this module have a gradual type:
  loose: `x` is gradual
  loose: `return` is gradual
```

either failure exits 2 and writes no extension for that module

a type error in the project does not stop the build. the extensions are written, and the command exits
1, as `by build` does

## how a compiled module differs

a compiled module behaves like the python it replaces, except for the differences below. `Point` in
the examples is a compiled `data class Point` with a field `x: int`

classes:

- a compiled class cannot be subclassed from outside the project. a class made in a python shell or
    by another package raises `TypeError: type 'Point' is not an acceptable base type`. a class that
    another module of the project subclasses is compiled so that it can be
- a compiled class that no class in the project extends, and that has no decorator, cannot be changed
    after the import. assigning or deleting an attribute of the class raises `TypeError`. attributes
    of its instances can be added as usual
- a method is not a `types.FunctionType`

arguments and values:

- a compiled function, method or `data class` constructor checks the types of its arguments, so
    `Point("a")` raises `TypeError`
- an instance of a `float` subclass becomes a plain `float` where a `float` is declared, and loses its
    own methods
- `is` on a tuple of fixed length, a small `int` or an interned `str` can give either result

functions:

- `f.__code__` is not the code of the function's body. `f.__wrapped__` is the interpreted definition,
    and `inspect.signature` reads it
- a generator or coroutine has its own type. `inspect.isgenerator` returns `False` for it, and it has
    no `gi_frame`, `cr_frame` or similar attributes
- a recursion raises `RecursionError` when it has used most of the thread's stack, even if
    `sys.setrecursionlimit` allows more

a traceback through a compiled function has its `.by` file and line, without column positions. a
debugger does not stop inside one, see [debugging](debugger.md#compiled-modules)

### running tests

the `__file__` of a compiled module is its extension. a test runner that finds a test by its `.py`
file and then imports the extension reports that the two do not match:

- `python -m unittest discover` and django's `manage.py test` fail with
    `module incorrectly imported from`. name the module instead: `python -m unittest pkg.test_it` or
    `manage.py test shop.tests`
- `pytest` fails with `ImportPathMismatchError`. `pytest --import-mode=importlib` runs each test file
    from its `.py`, with the compiled modules that it imports

another way is to leave the tests interpreted, by
[naming the files to compile](#choosing-what-to-compile)

## configuration

the flags are listed in [the cli reference](../cli-reference.md#by-compile). two project options turn off
a behaviour of python to make compiled code faster:

```toml
[tool.basedpython.compile]
bind-functions-early = true
follow-recursion-limit = false
```

| option                   | default | effect                                                                                                                                              |
| ------------------------ | ------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `bind-functions-early`   | `false` | when `true`, replacing a function of the module, as `mock.patch("hot.helper")` does, does not affect calls made by compiled code in the same module |
| `follow-recursion-limit` | `true`  | when `false`, compiled recursion ignores `sys.setrecursionlimit`, and raises `RecursionError` when the stack is nearly used up                      |

## python versions

a native build needs python 3.11 or later. 3.11 through 3.14 are supported, as are the free-threaded
builds of 3.13 and 3.14

```console
$ PYTHON=python3.10 by compile hot.by
by failed
  Cause: a native build needs python 3.11 or later, and `python3.10` is python 3.10
```

the interpreter is the one `by run` would use, [chosen the same way](../cli-reference.md#by-run):
the project's environment first, and `PYTHON` only where the project has none. its development
headers have to be available, as does the C compiler it reports it was built with, which is the one
`by compile` uses

an extension works on the interpreter version it was built for. another version imports the `.py`
beside it instead
