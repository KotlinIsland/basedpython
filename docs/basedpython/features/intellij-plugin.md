# the intellij plugin

the basedpython plugin adds support for `.by` files to PyCharm and IntelliJ IDEA: checking, completion,
navigation, refactoring, running, testing and debugging

to install it, search for `basedpython` in *Settings | Plugins | Marketplace*. the plugin includes `by`,
`buff` and `bpd`, so nothing else has to be installed

## requirements

- IntelliJ IDEA, PyCharm or another JetBrains IDE, version 2026.3 (build 263.7307) or later
- a paid licence. in a free tier the IDE disables the plugin until a subscription is activated

## installing from disk

the [marketplace page](https://plugins.jetbrains.com/plugin/33922-basedpython) installs the build for your
operating system and CPU. to install without the marketplace, download the zip for your platform from the
[releases](https://github.com/KotlinIsland/basedpython-intellij/releases) and use
*Settings | Plugins | ⚙ | Install Plugin from Disk*

## which `by` is used

the plugin uses the first `by` and `buff` it finds in:

1. the path set in *Settings | Languages & Frameworks | basedpython*
1. a `.venv` in the project directory or one above it
1. the virtual environment of the project's python interpreter
1. `~/.basedpython/bin`, where *Download Prebuilt by Binaries* puts them
1. the plugin itself
1. `PATH`

a project that [installs basedpython](../getting-started.md#installation) therefore uses the version it
pins. a run configuration can choose one of these under *Environment*, and then fails when it is not
there

## which files it applies to

a project is a basedpython project when its top directory has an `api.lock`, a `basedpython.toml`, a
`.by` or `.byi` file, or a `pyproject.toml` that mentions basedpython. in another python project, a banner
offers to use basedpython for its python files

in PyCharm, `.py` files are highlighted by the Python plugin, also in a basedpython project. to change
that, use *Treat .py and .pyi as basedpython* in the settings. `by` checks them either way

## editing

- everything in [editor support](editor.md): diagnostics, completion, inlay hints, navigation, rename and
    refactorings
- formatting, import sorting and lint fixes with [`buff`](linter.md), also on save
- each kind of inlay hint can be shown always, never, or only while a key is held (`Ctrl+Alt` by default)
- [language injection](language-injection.md)
- docstrings shown as formatted text, with *Render documentation comments*
- live templates, surround with, *New | basedpython File*, and a *New Project* wizard

## running and testing

- run configurations for `by run`, `by build` and `by check`, with gutter icons on `main` and on
    `if __name__ == "__main__":`
- a [`main`](main-function.md) with parameters asks for its arguments in a form
- pytest, with results in the test tree, gutter icons on each test and *Rerun Failed Tests*
- *Run with Coverage*
- *Build Project* runs `by build` and lists the diagnostics in the Build tool window
- *basedpython Console* runs [`by repl`](repl.md). `Alt+Shift+E` sends the selection to it
- `by run` configurations can run in Docker, over SSH and in WSL

## debugging

breakpoints, stepping, variables and evaluation work in `.by` files. see
[debugging](debugger.md#in-pycharm-and-intellij)

## project tools

- the *basedpython Environment* tool window shows the environment and the dependencies the project
    declares, and adds, removes and syncs them. *Set Up* creates a missing environment. it uses uv, and
    installs it when it is missing
- *Modules*, in the settings, lists the members of a uv workspace, and creates, changes, renames and
    removes them
- the *basedpython Tasks* tool window lists and runs the hooks of `.pre-commit-config.yaml` and
    `lefthook.yml`, and the aliases of `[tool.pyprojectx.aliases]`
- *Tools | basedpython* has *Transpile .by to .py*, *Reverse Transpile .py to .by*, *Generate api.lock*,
    *Diff api.lock*, *Check Project* and *Explain Rule...*
- in the IDE's terminal, the commands and options of `by` complete, and so do module and rule names
- *Go to Related* jumps between a `.by` file and the `.py` generated from it

## settings

*Settings | Languages & Frameworks | basedpython* has the paths of `by` and `buff`, extra arguments, the
features to turn on or off, inlay hints, tests and the debugger

| setting                       | where                                                          |
| ----------------------------- | -------------------------------------------------------------- |
| fixes on save                 | *Settings \| Tools \| Actions on Save*                         |
| imports added while typing    | *Settings \| Editor \| General \| Auto Import*                 |
| colours                       | *Settings \| Editor \| Color Scheme \| basedpython*            |
| severity of each rule of `by` | *Settings \| Editor \| Inspections \| basedpython \| by rules* |
