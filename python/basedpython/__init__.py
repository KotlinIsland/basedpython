"""basedpython — a python-like language that builds into python wheels.

The tools themselves are the `by` and `buff` executables this distribution
installs. What lives here is the build backend, so that a basedpython project
can name it in `[build-system]`:

    [build-system]
    requires = ["basedpython"]
    build-backend = "basedpython.build"

and `basedpython.markers`, the decorators a python module imports to say
whether the result of a call may be thrown away, and what a subclass's
constructor must accept.
"""

from __future__ import annotations
