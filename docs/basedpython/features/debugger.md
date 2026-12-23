# debugging

a `.by` program is debugged at its `.by` lines. `breakpoint()` needs nothing installed:

```by
data class Point:
    x: int
    y: int

def norm(p: Point) -> int:
    breakpoint()
    return p.x * p.x + p.y * p.y

print(norm(Point(3, 4)))
```

```console
$ by run main
> /app/main.by(6)norm()
-> breakpoint()
(Pdb) p p
Point(x=3, y=4)
(Pdb) n
> /app/main.by(7)norm()
-> return p.x * p.x + p.y * p.y
(Pdb) c
25
```

this is python's own `pdb`. tracebacks, warnings and `inspect` use the `.by` file and line too. code
that the transpiler adds has no `.by` line, and is reported at line 0

for breakpoints in an editor, use [pycharm or intellij](#in-pycharm-and-intellij)

## in pycharm and intellij

with [the intellij plugin](intellij-plugin.md), set a breakpoint in the gutter of a `.by` file and
press Debug on a `by run` or test configuration. stepping, frames, variables and evaluation use the
`.by` sources. breakpoints work in the project's `.py` files too

a `by build` or `by check` configuration runs no program, so it cannot be debugged

there are two debuggers to choose from, under *Settings | Languages & Frameworks | basedpython*:

|                                 | [`bpd`](#bpd) (default)             | `debugpy`                       |
| ------------------------------- | ----------------------------------- | ------------------------------- |
| installing                      | bundled with the plugin             | `uv add --dev debugpy`          |
| python                          | 3.13 or later                       | the versions `debugpy` supports |
| a `.by` changed since the build | refused, naming the file            | the lines can be wrong          |
| exception breakpoints           | any exception, or one class         | any exception                   |
| data breakpoints                | yes, a stop when a value is written | no                              |
| attach to a running process     | python 3.14 or later                | no                              |
| child processes                 | yes, except on windows              | no                              |
| *Reset Frame*                   | yes                                 | no                              |
| hot reload                      | yes                                 | no                              |
| data flow                       | yes                                 | no                              |
| recompositions                  | yes                                 | no                              |

when `debugpy` is missing, the session names the interpreter that could not import it and offers to
install it

- **log points** log an expression instead of stopping. press `Ctrl+Alt+F8`, or turn on *Breakpoints Over
    Line Numbers* in the gutter's right-click menu, under *Appearance*, and click between two line
    numbers. Alt+Enter on a `print(…)` offers to replace it with a log point
- **exception breakpoints** are under *Breakpoints | basedpython Exceptions*. *On termination* is on and
    *On raise* is off. under `bpd`, *+* adds one for an exception class and its subclasses
- **Reset Frame** runs a stopped frame again from its first line. it works on any frame of the stack.
    side effects are not undone, and a `with` the frame was in does not call `__exit__`
- **hot reload** replaces the code of the running process after you edit a file, from the toolbar that
    appears. every change has to be inside the body of a function that keeps its arguments, and none of
    the changed functions may be running. otherwise nothing in the file is replaced
- **data flow** shows, while stopped, whether the branches below the current line will be `true` or
    `false`, and greys out the code that will not run
- **recompositions** are for [basedpython-ui](../frameworks/basedpython-ui.md) programs. the *basedpython
    Recompositions* tool window lists each composable that ran and the state write, argument or parent
    that caused it

## `bpd`

[`bpd`](https://github.com/KotlinIsland/basedpython-debugger) is a debugger for python and basedpython.
it is an early release, on pypi as `basedpython-debugger`. the plugin bundles it. to use it without the
plugin:

```sh
uv add --dev basedpython-debugger
```

it needs cpython 3.13 or later, so `uv add` refuses it in a project whose `requires-python` allows an
older version. `bpd doctor` reports whether an interpreter can be debugged:

```console
$ bpd doctor python3.14
interpreter  python3.14
executable   /usr/local/bin/python3.14
version      3.14.10 (cpython), minimum is 3.13.0
build        gil
extension    .cpython-314-darwin.so
PEP 669      `sys.monitoring` present
PEP 768      available

this interpreter can be debugged
attaching to an already running process is available: `bpd attach <pid>`
```

| command      | what it does                                                               |
| ------------ | -------------------------------------------------------------------------- |
| `bpd launch` | runs a program under the debugger, without a user interface                |
| `bpd attach` | attaches to a running process and shows where its threads are              |
| `bpd dap`    | runs a debug adapter for an editor, on stdin and stdout or `--listen PORT` |
| `bpd mcp`    | runs an MCP server, for an ai agent                                        |
| `bpd doctor` | reports whether an interpreter can be debugged                             |
| `bpd cache`  | shows the files that `bpd` has cached, and deletes them                    |

`bpd` refuses a build that is older than its source, because the lines would be wrong. run `by build`
again:

```console
$ bpd launch --python python3.13 build/main.py
error: the basedpython build this program runs out of cannot be mapped
  caused by: the basedpython build in `build` is stale: `/app/main.by` has changed since it was transpiled. every line the map reports about it would be wrong with total confidence, so bpd will not report one. transpile again and debug the build that comes out
```

vs code and `nvim-dap` can use `bpd dap` too. the vs code extension for `bpd` is not in the marketplace:
load it from `editors/vscode/` of a checkout of the `bpd` repository. the basedpython extension for vs
code has no debugger

## from another debugger

`by run --launcher PATH` starts the program through another program, such as a debugger. the launcher is
run as `PATH <interpreter> <runner> MODULE [ARGS...]` (see
[debuggers](../cli-reference.md#debuggers)). with this as `debug.sh`, and the `breakpoint()` removed
from `main.by`:

```sh
#!/bin/sh
python="$1"
shift
exec bpd launch --python "$python" "$@"
```

```console
$ by run --launcher ./debug.sh main
25
```

to stop at breakpoints, a launcher passes the same arguments to `bpd dap` in its `launch` request:

```json
{ "program": "<runner>", "args": ["main"], "python": "<interpreter>" }
```

breakpoints name the `.by` file as their source, and the stack is that of the program, without the
runner's frames

## compiled modules

debug a program without `--compiled`. a debugger cannot stop inside a [compiled](compilation.md) function
or step through it. a `breakpoint()` in one stops in the generated function that calls it, where the
arguments can be read:

```by
def add(a: int, b: int) -> int:
    breakpoint()
    return a + b
```

```console
$ by run --compiled main
> <by native forwarder>(30)add()
(Pdb) p a
1
```

the frames that called it are shown as usual. a traceback through a compiled function has its `.by` file
and line

## debugging the generated python

to step through the generated python, build it and debug that:

```console
$ by build
$ python -m pdb build/main.py
> /app/build/main.py(1)<module>()
-> from dataclasses import dataclass
```

the plugin's *Debug .by (pdb)* action does the same
