"""The return value markers, for a python module to import.

basedpython reports a call whose result is thrown away (`unused-return-value`).
These decorators say otherwise for one declaration, as they do in a `.by` file,
where they need no import:

    from basedpython.markers import ignorable_return_value

    @ignorable_return_value
    def save(record: Record) -> int:
        ...

Each hands back what it decorates, unchanged, so a decorated function runs as
it did without the decorator.
"""

from __future__ import annotations

from typing import TypeVar

__all__ = ["ignorable_return_value", "must_use_return_value"]

_Declaration = TypeVar("_Declaration")


def ignorable_return_value(declaration: _Declaration, /) -> _Declaration:
    """The result of a call to this function may be thrown away.

    On a class it marks every method the class body defines, and constructing
    the class. `must_use_return_value` puts one member back.
    """
    return declaration


def must_use_return_value(declaration: _Declaration, /) -> _Declaration:
    """The result of a call to this function must be used.

    A call is reported when its result is thrown away unless something says
    otherwise, so this says something new only where a call would otherwise go
    unreported: inside a class marked `ignorable_return_value`, and on a
    function that hands back what it was given, which is otherwise judged by
    what it was given.
    """
    return declaration
