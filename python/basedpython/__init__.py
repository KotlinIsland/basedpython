"""basedpython — a python-like language that builds into python wheels.

The tool itself is the `basedpython` executable this distribution installs,
which `by` is a shorter name for. What lives here is the build backend, so that a basedpython project
can name it in `[build-system]`:

    [build-system]
    requires = ["basedpython"]
    build-backend = "basedpython.build"

The typing features a python module imports at run time are the separate
`basedpython-extensions` distribution.
"""

from __future__ import annotations
