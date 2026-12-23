"""the python side of a `type def`: runs bodies, and asks the checker about the types they are given

each message is a line of json: the checker sends `eval`, and gets questions about types until the
`result`. an application made inside a body arrives as another `eval` while the body waits for the
answer to its question.

what a body changes in its process must not reach the next one: a patched module, an entry in a
cache of `typing`, a thread. so the process the checker starts runs no body. it forks one for each
application, which has everything imported that this one has, and passes messages on. where there is
no `fork`, a process is started for each application instead
"""

# ruff: file-ignore[module-import-not-at-top-of-file, catch-exception-or-base-exception]
from __future__ import annotations

import sys

# a module of the project may have the name of one of these. the body sees the directory it is
# run in, which python puts first
_search_path = list(sys.path)
sys.path[:] = [entry for entry in _search_path if entry]

import ast
import collections.abc
import contextlib
import inspect
import json
import linecache
import os
import threading
import traceback
import types
import typing

if hasattr(os, "fork"):
    import select
    import signal

sys.path[:] = _search_path

# the protocol keeps the original streams to itself: a body that reads stdin gets nothing, and
# what it or a program it starts prints goes to stderr
_REQUESTS = os.dup(0)
_REPLIES = os.dup(1)
_null = os.open(os.devnull, os.O_RDONLY)
os.dup2(_null, 0)
os.close(_null)
os.dup2(2, 1)

# each application inside another takes a handful of frames
sys.setrecursionlimit(max(sys.getrecursionlimit(), 10_000))

_UNION = getattr(types, "UnionType", None)
_FILE = "<type def "
_HERE = sys._getframe().f_code.co_filename


class _Rejected(Exception):
    """an application inside the body returned `TypeError(...)`"""


class _Failed(Exception):
    """the checker could not answer; the message is for the author, not a traceback"""


class _NotAType(TypeError):
    # the author sees the error python has for it
    __module__ = "builtins"
    __qualname__ = "TypeError"

    def __init__(self, value, reason=None):
        self.value = value
        self.reason = reason
        super().__init__(reason or f"{value!r} is not a type")


class _Line:
    """the messages of one application, as the process that runs it sends and receives them"""

    def __init__(self, requests, replies, marks_last):
        self.requests = os.fdopen(requests, "r", encoding="utf-8", newline="\n")
        self.replies = os.fdopen(replies, "w", encoding="utf-8", newline="\n")
        self.marks_last = marks_last
        self.process = os.getpid()
        # a body may ask from several threads, and each answer belongs to the question before it
        self.lock = threading.RLock()
        # a body may replace these
        self.dumps = json.JSONEncoder().encode
        self.loads = json.JSONDecoder().decode

    def send(self, message, last=False):
        # a body that forks leaves a second process running the code around it
        if os.getpid() != self.process:
            os._exit(0)
        mark = "!" if last and self.marks_last else ""
        self.replies.write(mark + self.dumps(message) + "\n")
        self.replies.flush()

    def receive(self):
        line = self.requests.readline()
        if not line:
            os._exit(0)
        return self.loads(line)


_line = None


# the checker reads json of at most 128 levels, one of which is the message itself
_READABLE_LEVELS = 120


def _is_readable(message):
    level = [message]
    for _ in range(_READABLE_LEVELS):
        level = [
            part
            for whole in level
            if isinstance(whole, (dict, list))
            for part in (whole.values() if isinstance(whole, dict) else whole)
        ]
        if not level:
            return True
    return False


def _readable(message):
    if not _is_readable(message):
        raise _Failed("it makes a type that is nested too deeply for the checker")
    return message


def _ask(question, **details):
    _readable(details)
    with _line.lock:
        _line.send({"op": question, **details})
        while True:
            message = _line.receive()
            op = message["op"]
            if op == "eval":
                _line.send(_evaluate(message))
            elif op == "answer":
                return message["value"]
            elif op == "rejected":
                raise _Rejected(message["message"])
            else:
                raise _Failed(message["message"])


def _names_a_type(value):
    try:
        _encode_type(value)
    except _NotAType:
        return False
    return True


def _is_a(value, kinds):
    """`isinstance`, without asking `value` for its `__class__`: an object of the body may run code
    for that, a stand-in for a class says that it is one, and `list[int]` gives the `__class__` of
    `list` below python 3.11
    """
    return issubclass(type(value), kinds)


def _shown_as(name):
    """names a class of this file in the errors python makes: `'type' object is not iterable`"""

    def rename(kind):
        kind.__module__ = "builtins"
        kind.__name__ = kind.__qualname__ = name
        return kind

    return rename


class TypeInfo:
    """a type, as the body of a `type def` sees it. every question is answered by the checker"""

    __module__ = "basedpython_extensions"
    __slots__ = ("_about", "_answers", "_id")

    # `TypeInfo[int]` in an annotation that is evaluated
    __class_getitem__ = classmethod(types.GenericAlias)

    def __init__(self, id):
        self._id = id
        self._about = None
        self._answers = {}

    @staticmethod
    def of(value):
        return value if _is_a(value, TypeInfo) else _made(_encode_type(value))

    def _get(self, key):
        if self._about is None:
            self._about = _ask("describe", type=self._id)
        return self._about[key]

    def _types(self, question):
        if question not in self._answers:
            answer = _ask(question, type=self._id)
            self._answers[question] = tuple(map(_argument, answer))
        return self._answers[question]

    def _relation(self, relation, other):
        return _related(relation, self, other)

    @property
    def kind(self):
        return self._get("kind")

    @property
    def name(self):
        return self._get("name")

    @property
    def module(self):
        return self._get("module")

    @property
    def qualname(self):
        return self._get("qualname")

    @property
    def literal(self):
        literal = self._get("literal")
        if literal is None:
            return None
        if literal["k"] == "enum":
            # an enum of the project is not imported here
            module, qualname, name = literal["v"]
            return _enum_member(self._id, module, qualname, name)
        return _decode_literal(literal)

    @property
    def args(self):
        if self.kind != "callable":
            return self._types("args")
        # what `typing.get_args` gives for a `Callable`
        if "args" not in self._answers:
            answer = _ask("args", type=self._id)
            parameters = answer["parameters"]
            if parameters is None:
                parameters = ...
            elif parameters == "dynamic":
                parameters = typing.Any
            else:
                parameters = list(map(_argument, parameters))
            self._answers["args"] = (parameters, TypeInfo(answer["returns"]))
        return self._answers["args"]

    @property
    def mro(self):
        return self._types("mro")

    @property
    def union_members(self):
        return self._types("union_members") if self.kind == "union" else None

    @property
    def members(self):
        if "members" not in self._answers:
            self._answers["members"] = _Members(self)
        return self._answers["members"]

    def is_subtype_of(self, other):
        return self._relation("subtype", other)

    def is_assignable_to(self, other):
        return self._relation("assignable", other)

    def is_equivalent_to(self, other):
        return self._relation("equivalent", other)

    def is_disjoint_from(self, other):
        return self._relation("disjoint", other)

    def __repr__(self):
        return self._get("display")

    def _ordered(self, symbol, other):
        if not _names_a_type(other):
            return NotImplemented
        return _type_operator(symbol, self, other)

    def __le__(self, other):
        return self._ordered("<=", other)

    def __ge__(self, other):
        return self._ordered(">=", other)

    def __lt__(self, other):
        return self._ordered("<", other)

    def __gt__(self, other):
        return self._ordered(">", other)

    def __eq__(self, other):
        # `typing` compares its arguments with forms that are not types on their own, like `Self`
        try:
            return self.is_equivalent_to(other)
        except (_NotAType, _Failed):
            return NotImplemented

    def __bool__(self):
        raise TypeError(
            f"`{self!r}` is a type, which is neither true nor false. compare it with `==` or "
            "`<=`, and combine types with `|`, `&` and `~`"
        )

    def __hash__(self):
        # an argument equals the class or value it stands for, so it has to hash as that does:
        # `X in {int, str}`, `{"a": 1}[X]`
        kind = self.kind
        if kind == "literal":
            return hash(self.literal)
        # the types that `type J = int | list[J]` is made of never end
        if self._get("recursive"):
            kind = "recursive"
        if kind == "union":
            members = self.union_members
            if all(member.kind == "class" for member in members):
                return hash(frozenset(map(_hashed_as, members)))
        elif kind == "class":
            hashed = _hashed_as(self)
            # `None` and `type(None)` are both the type of `None`, and `None` is how it is written
            return hash(None if hashed is type(None) else hashed)
        # python has several unequal objects for the rest, such as `Literal[1, 2]` and
        # `Literal[1] | Literal[2]`, and a set finds only the one that hashes the same
        raise TypeError(
            f"`{self!r}` cannot be looked up in a set or a dict. compare it with `==`, as "
            "`in` does for a tuple"
        )

    def __or__(self, other):
        if not _names_a_type(other):
            return NotImplemented
        return _type_operator("|", self, other)

    def __ror__(self, other):
        if not _names_a_type(other):
            return NotImplemented
        return _type_operator("|", other, self)

    def __and__(self, other):
        if not _names_a_type(other):
            return NotImplemented
        return _type_operator("&", self, other)

    def __rand__(self, other):
        if not _names_a_type(other):
            return NotImplemented
        return _type_operator("&", other, self)

    def __invert__(self):
        return _made({"k": "not", "v": _encode(self)})

    def __getitem__(self, arguments):
        if not isinstance(arguments, tuple):
            arguments = (arguments,)
        return _made({"k": "generic", "v": [_encode(self), *map(_encode, arguments)]})

    # iterating would otherwise go through `__getitem__` with 0, 1, 2 ...
    __iter__ = None

    # the constructors of `typing` accept an argument only if it is callable
    def __call__(self, *args, **kwargs):
        raise TypeError(f"`{self!r}` stands for a type here, and cannot be called")


# `basedpython_extensions` defines a `TypeInfo` too, for code to import. each of its classes is the
# first one its registry was given, so the one a body imports is this one
sys.modules["_by_type_info_registry"] = types.ModuleType("_by_type_info_registry")
sys.modules["_by_type_info_registry"].TypeInfo = TypeInfo


# what the program calls by a name the body cannot import: a type alias, or a form such as
# `list[int]`. it does what the object of the program does, and is a type nowhere else. these have
# no docstring, since the body would read it as the one of the class
@_shown_as("TypeAliasType")
class _StandIn:
    # iterating would otherwise go through `__getitem__` with 0, 1, 2 ...
    __iter__ = None

    def __init__(self, binding):
        self._stands_for = TypeInfo(binding["id"])
        # `list[int] | None` has no name
        for attribute, value in binding["names"].items():
            if value is not None:
                self.__dict__[attribute] = value

    def __repr__(self):
        names = self.__dict__
        written = names.get("__qualname__") or names.get("__name__")
        return written or repr(self._stands_for)

    def __eq__(self, other):
        return self._stands_for.__eq__(other)

    def __hash__(self):
        return hash(self._stands_for)

    def __reduce__(self):
        # copied as a class is: by name, which gives the same object
        return repr(self)

    def __or__(self, other):
        return typing.Union[self, other] if _joins_a_class(other) else NotImplemented

    def __ror__(self, other):
        return typing.Union[other, self] if _joins_a_class(other) else NotImplemented

    def __getitem__(self, arguments):
        if not isinstance(arguments, tuple):
            arguments = (arguments,)
        # the checker says whether they fit
        made = _made({"k": "generic", "v": [_encode(self), *map(_encode, arguments)]})
        found = _find(*self._path())
        if found is not None:
            with contextlib.suppress(TypeError):
                return found[arguments]
        return _Applied(self, arguments, made)

    def _path(self):
        return self.__dict__.get("__module__"), self.__dict__.get("__qualname__")

    def __getattr__(self, name):
        if name.startswith("__"):
            raise AttributeError(name)
        found = _ask("attribute", type=self._stands_for._id, name=name)
        if found is None:
            message = f"`{self!r}` stands for a type here, and has no `{name}`"
            if hasattr(TypeInfo, name):
                message += f". write `TypeInfo.of({self!r}).{name}`"
            raise AttributeError(message)
        value = self.__dict__[name] = _bind(found)
        return value

    # the constructors of `typing` accept an argument only if it is callable
    def __call__(self, *args, **kwargs):
        raise TypeError(f"`{self!r}` stands for a type here, and cannot be called")

    def __mro_entries__(self, bases):
        raise TypeError(f"`{self!r}` stands for a type here, and cannot be a base")


@_shown_as("type")
class _ClassStandIn(_StandIn):
    def __init__(self, binding):
        super().__init__(binding)
        written = binding["doc"]
        # python takes the indentation off a docstring since 3.13
        if written is not None and sys.version_info >= (3, 13):
            written = inspect.cleandoc(written)
        self.__doc__ = written

    def __hash__(self):
        try:
            return hash(self._stands_for)
        except TypeError:
            # `typing` hashes a class, whatever the type arguments it is short for
            return hash(_class_key(*self._path()))

    __eq__ = _StandIn.__eq__

    @property
    def __class__(self):
        return type

    # python follows these to answer `issubclass(Base, int)`
    @property
    def __bases__(self):
        answer = _ask("bases", type=self._stands_for._id)
        return tuple(map(_bind_base, answer)) or (object,)

    def __subclasscheck__(self, subclass):
        if not isinstance(subclass, type):
            raise TypeError("issubclass() arg 1 must be a class")
        return _related("subtype", subclass, self)

    def __instancecheck__(self, instance):
        kind = instance if _is_a(instance, _Member) else type(instance)
        return _related("subtype", kind, self)


class _Applied(types.GenericAlias):
    """a generic class or type alias of the program, with type arguments. it equals the type it
    names and is looked up as that, however it is written: `Pair[int]` is `Two[int, int]`
    """

    __slots__ = ("_stands_for",)

    def __new__(cls, origin, arguments, stands_for):
        applied = super().__new__(cls, origin, arguments)
        applied._stands_for = stands_for
        return applied

    def __eq__(self, other):
        return _type_of_applied(self).__eq__(other)

    # `GenericAlias` has one that compares how the two are written
    def __ne__(self, other):
        return not self == other

    def __hash__(self):
        try:
            return hash(_type_of_applied(self))
        except TypeError:
            # `typing` hashes one that cannot be looked up
            return hash((self.__origin__._path(), self.__args__))

    def __reduce__(self):
        return _apply, (self.__origin__, self.__args__)


def _type_of_applied(applied):
    # a `GenericAlias` reads an attribute from the class it is of
    read = object.__getattribute__
    return read(applied, "_stands_for")


def _apply(origin, arguments):
    return origin[arguments]


@_shown_as("Enum")
class _Member:
    """a member of an enum the body cannot import"""

    __slots__ = ("_path", "_stands_for")

    def __init__(self, id, path):
        self._stands_for = TypeInfo(id)
        self._path = path

    def __repr__(self):
        return repr(self._stands_for)

    # python follows this to answer `isinstance(Level.LOW, int)`
    @property
    def __class__(self):
        return self._python_enum({})

    def _python_enum(self, members):
        """an enum with the name and `members`, and what the enum inherits from python"""
        bases = _ask("bases", type=self._stands_for._id)
        bases = dict.fromkeys(_python_bases(map(_bind_base, bases)))
        return types.new_class(
            self._path[1].rpartition(".")[2],
            tuple(bases),
            {},
            lambda body: _fill(body, members),
        )

    def _python_member(self, *methods):
        """a member that does what this one does, for `methods` the enum has from python"""
        for method in methods:
            definer = _ask("definer", type=self._stands_for._id, name=method)
            if definer is not None and _find(*definer) is None:
                raise self._cannot_run(method)
        return self._python_enum({self.name: self.value})[self.name]

    def _cannot_run(self, method):
        return _Failed(
            f"`{self!r}` has a `{method}` of its own, which a type def cannot run. use its "
            "`value`"
        )

    def __str__(self):
        return str(self._python_member("__new__", "__str__"))

    def __format__(self, written):
        member = self._python_member("__new__", "__str__", "__format__")
        return format(member, written)

    def __getattr__(self, name):
        if name.startswith("__"):
            raise AttributeError(name)
        message = f"`{self!r}` is a member of an enum here, and has no `{name}`"
        if hasattr(TypeInfo, name):
            message += f". write `TypeInfo.of({self!r}).{name}`"
        raise AttributeError(message)

    @property
    def name(self):
        return self._path[-1]

    @property
    def value(self):
        answer = _ask("value", type=self._stands_for._id)
        if answer is None:
            value = self._stands_for.members["value"]
            raise _Failed(
                f"the checker only knows that the value of `{self!r}` is a `{value!r}`"
            )
        return _decode_value(answer)

    def __eq__(self, other):
        return self._stands_for.__eq__(other)

    def __hash__(self):
        # an enum with one member equals that member
        return hash(self._path[:2])

    def __bool__(self):
        truth = _ask("truth", type=self._stands_for._id)
        if truth is None:
            raise _Failed(f"the checker does not know whether `{self!r}` is true")
        return truth

    def _refuses(self, method, *operands):
        """what `method` gives for an operand it does not take. one it takes would run it"""
        if _ask(
            "accepts",
            type=self._stands_for._id,
            name=method,
            operands=[*map(_type_of_value, operands)],
        ):
            raise self._cannot_run(method)
        return NotImplemented

    def __lt__(self, other):
        return self._refuses("__lt__", other)

    def __le__(self, other):
        return self._refuses("__le__", other)

    def __gt__(self, other):
        return self._refuses("__gt__", other)

    def __ge__(self, other):
        return self._refuses("__ge__", other)

    def __or__(self, other):
        return self._refuses("__or__", other)

    def __ror__(self, other):
        return self._refuses("__ror__", other)

    def __and__(self, other):
        return self._refuses("__and__", other)

    def __rand__(self, other):
        return self._refuses("__rand__", other)

    def __invert__(self):
        self._refuses("__invert__")
        raise TypeError(f"bad operand type for unary ~: `{self!r}`")


def _fill(body, members):
    for name, value in members.items():
        body[name] = value


def _python_bases(bases):
    """the classes of python among `bases` and what those of the program inherit from"""
    for base in bases:
        if _is_a(base, _ClassStandIn):
            yield from _python_bases(base.__bases__)
        elif base is not object:
            yield base


def _type_of_value(value):
    """the type `value` has, where `_encode` gives the one it names"""
    if _is_plain(value) or _is_a(value, _Member):
        return _encode_type(value)
    # the checker knows no class made in the body, but knows what it inherits from
    known = filter(_names_a_type, type(value).__mro__)
    return _encode_type(next(known, object))


class _Unpacked:
    """the `*tuple[str, ...]` of `tuple[int, *tuple[str, ...]]`"""

    __hash__ = None

    def __init__(self, unpacked):
        self.unpacked = unpacked

    def __repr__(self):
        return f"*{self.unpacked!r}"


class _Members(collections.abc.Mapping):
    """the attributes of an instance of a type, by name"""

    def __init__(self, owner):
        self._owner = owner
        self._names = None
        self._found = {}

    def __getitem__(self, name):
        if name not in self._found:
            id = _ask("member", type=self._owner._id, name=name)
            if id is None:
                raise KeyError(name)
            self._found[name] = TypeInfo(id)
        return self._found[name]

    def __iter__(self):
        if self._names is None:
            self._names = _ask("member_names", type=self._owner._id)
        return iter(self._names)

    def __len__(self):
        return sum(1 for _ in self)


@_shown_as("type def")
class _TypeFunction:
    """another `type def`, applied with `[]` as in a type expression"""

    def __init__(self, id, name):
        self._id = id
        self._name = name

    def __repr__(self):
        return f"<type def {self._name}>"

    def __getitem__(self, arguments):
        if not isinstance(arguments, tuple):
            arguments = (arguments,)
        return TypeInfo(
            _ask("apply", function=self._id, arguments=[*map(_encode, arguments)])
        )

    __iter__ = None


@_shown_as("module")
class _Module:
    """a module of the project, read by the checker rather than imported"""

    def __init__(self, id, name):
        self.__dict__["_id"] = id
        self.__dict__["_name"] = name

    def __repr__(self):
        return f"<module {self._name!r} as the checker reads it>"

    def __getattr__(self, name):
        if name.startswith("__"):
            raise AttributeError(name)
        value = _bind(_ask("module_member", module=self._id, name=name))
        self.__dict__[name] = value
        return value


# what `int | value` takes. anything else python joins to a class does it by its own `__ror__`
_JOINED = tuple(
    filter(
        None, (type, types.GenericAlias, _UNION, getattr(typing, "TypeAliasType", None))
    )
)


def _joins_a_class(value):
    return value is None or _is_a(value, (*_JOINED, _StandIn))


def _class_key(module, qualname):
    """the class, or what the stand-in for one the body cannot import hashes as"""
    found = _find(module, qualname)
    return (module, qualname) if found is None else found


def _related(relation, left, right):
    return _ask(
        "relation",
        relation=relation,
        left=_encode_type(left),
        right=_encode_type(right),
    )


_MAKES = {"|": "union", "|=": "union", "&": "intersection", "&=": "intersection"}
_ORDERINGS = ("<", "<=", ">", ">=")


def _type_operator(symbol, left, right):
    """what `symbol` says of two types: `|` and `&` make one, and an ordering is subtyping"""
    if symbol in _MAKES:
        return _made(
            {"k": _MAKES[symbol], "v": [_encode_type(left), _encode_type(right)]}
        )
    if symbol in (">", ">="):
        left, right = right, left
    return _related("subtype", left, right) and (
        symbol in ("<=", ">=") or not _related("subtype", right, left)
    )


def _is_plain(value):
    """whether `value` is one a program computes with, which python alone decides about"""
    if type(value) is tuple:
        return all(map(_is_plain, value))
    return value is None or type(value) in (bool, int, str, bytes, float, complex)


def _was_refused(error):
    """whether python found no operator for the operands. an operator written in python that
    raises has a frame of its own
    """
    link = error.__traceback__.tb_next
    while link is not None:
        if link.tb_frame.f_globals is not globals():
            return False
        link = link.tb_next
    return True


def _are_types(left, right):
    return (
        (_is_a(left, TypeInfo) or _is_a(right, TypeInfo))
        and _names_a_type(left)
        and _names_a_type(right)
    )


def _is_on_types(error, left, right):
    """whether an operator python raised `error` for is the one on types"""
    return (
        _was_refused(error)
        and not (_is_plain(left) and _is_plain(right))
        and _names_a_type(left)
        and _names_a_type(right)
    )


def _is_type_inverted(error, value):
    return _was_refused(error) and _names_a_type(value)


# what the body calls for an operator. the function is compiled as if it was on the line of the
# operator, so that a warning the operator gives names that line, and `_traceback` leaves it out
_OPERATOR = "__by_operator_"
_ON_TYPES = """
def operate(left, right):
    if __by_are_types__(left, right):
        return __by_type_operator__({symbol!r}, left, right)
    try:
        {python}
    except TypeError as error:
        if not __by_is_on_types__(error, left, right):
            raise
    return __by_type_operator__({symbol!r}, left, right)
"""
_ON_VALUES = """
def operate(left, right):
    {python}
"""
_INVERTING = """
def operate(value):
    try:
        return ~value
    except TypeError as error:
        if not __by_is_type_inverted__(error, value):
            raise
    return ~__by_type_info__.of(value)
"""


def _operator(symbol, name, line):
    """the function `name` that does what `symbol` does on `line` of the body"""
    if symbol == "~":
        source = _INVERTING
    elif symbol in ("|=", "&="):
        source = _ON_TYPES.format(
            symbol=symbol, python=f"left {symbol} right; return left"
        )
    else:
        source = _ON_TYPES if symbol in ("|", "&", *_ORDERINGS) else _ON_VALUES
        source = source.format(symbol=symbol, python=f"return left {symbol} right")
    [function] = ast.parse(source).body
    function.name = name
    for node in ast.walk(function):
        if hasattr(node, "lineno"):
            node.lineno = node.end_lineno = line
            node.col_offset = node.end_col_offset = 0
    return function


class _Operand:
    """an operand of a chain of comparisons, with the operator written before it. python compares
    these with `<`, so what it evaluates, in which order and how often is what it does for the
    comparison as written
    """

    __slots__ = ("operate", "value")

    def __init__(self, value, operate=None):
        self.value = value
        self.operate = operate

    def __lt__(self, other):
        return other.operate(self.value, other.value)


class _InPlace:
    """the value of the target of a `|=` or `&=`"""

    __slots__ = ("operate", "value")

    def __init__(self, value, operate):
        self.value = value
        self.operate = operate

    def __ior__(self, other):
        return self.operate(self.value, other)

    __iand__ = __ior__


class _Attributes:
    """`owner` in `owner.name |= value`"""

    __slots__ = ("_by_operate", "_by_owner")

    def __init__(self, owner, operate):
        object.__setattr__(self, "_by_owner", owner)
        object.__setattr__(self, "_by_operate", operate)

    def __getattribute__(self, name):
        read = object.__getattribute__
        return _InPlace(
            getattr(read(self, "_by_owner"), name), read(self, "_by_operate")
        )

    def __setattr__(self, name, value):
        setattr(object.__getattribute__(self, "_by_owner"), name, value)


class _Items:
    """`owner` in `owner[key] |= value`"""

    __slots__ = ("operate", "owner")

    def __init__(self, owner, operate):
        self.owner = owner
        self.operate = operate

    def __getitem__(self, key):
        return _InPlace(self.owner[key], self.operate)

    def __setitem__(self, key, value):
        self.owner[key] = value


_MAKING = {ast.BitOr: "|", ast.BitAnd: "&"}
_COMPARING = {
    ast.Lt: "<",
    ast.LtE: "<=",
    ast.Gt: ">",
    ast.GtE: ">=",
    ast.Eq: "==",
    ast.NotEq: "!=",
    ast.Is: "is",
    ast.IsNot: "is not",
    ast.In: "in",
    ast.NotIn: "not in",
}


class _Operators:
    """rewrites the operators types have to calls of an `_operator`"""

    def __init__(self):
        self.functions = {}

    def rewrite(self, function):
        # a chain of operators is as deep as it is long, so nothing here recurses
        nodes = []
        pending = [function]
        while pending:
            nodes.append(pending.pop())
            pending.extend(self._evaluated(nodes[-1]))
        rewritten = {}
        for node in reversed(nodes):
            for field, value in ast.iter_fields(node):
                if isinstance(value, list):
                    value[:] = [rewritten.get(id(part), part) for part in value]
                elif id(value) in rewritten:
                    setattr(node, field, rewritten[id(value)])
            rewrite = getattr(self, "_rewrite_" + type(node).__name__, None)
            if rewrite is not None:
                rewritten[id(node)] = rewrite(node)
        if not self.functions:
            return
        # a class body looks a name up in the namespace its metaclass made, which may answer for
        # any name
        for node in nodes:
            if isinstance(node, ast.ClassDef):
                names = [function.name for function in self.functions.values()]
                names += ["__by_operand__", "__by_attributes__", "__by_items__"]
                start = 0 if ast.get_docstring(node, clean=False) is None else 1
                node.body.insert(
                    start, ast.copy_location(ast.Global(names), node.body[0])
                )

    def _evaluated(self, node):
        """the nodes in `node`, without its annotations. what is written there is a type
        expression, which the transpiler has lowered to one python can evaluate
        """
        if type(node).__name__ == "TypeAlias":
            return
        for field, value in ast.iter_fields(node):
            if field in ("annotation", "returns", "type_params"):
                continue
            for part in value if isinstance(value, list) else [value]:
                if isinstance(part, ast.AST):
                    yield part

    def _operator(self, at, symbol):
        key = (symbol, at.lineno)
        if key not in self.functions:
            name = f"{_OPERATOR}{len(self.functions)}__"
            self.functions[key] = _operator(symbol, name, at.lineno)
        return self._name(at, self.functions[key].name)

    def _name(self, at, name):
        return ast.copy_location(ast.Name(name, ast.Load()), at)

    def _call(self, at, function, *arguments):
        # python underlines what a traceback blames by these positions
        return ast.copy_location(ast.Call(function, list(arguments), []), at)

    def _rewrite_BinOp(self, node):
        symbol = _MAKING.get(type(node.op))
        if symbol is None:
            return node
        return self._call(node, self._operator(node, symbol), node.left, node.right)

    def _rewrite_UnaryOp(self, node):
        if not isinstance(node.op, ast.Invert):
            return node
        return self._call(node, self._operator(node, "~"), node.operand)

    def _rewrite_Compare(self, node):
        symbols = [_COMPARING[type(op)] for op in node.ops]
        if not any(symbol in _ORDERINGS for symbol in symbols):
            return node
        if len(symbols) == 1:
            operate = self._operator(node, symbols[0])
            return self._call(node, operate, node.left, node.comparators[0])

        def operand(value, *operate):
            wrap = self._name(value, "__by_operand__")
            return self._call(value, wrap, value, *operate)

        node.comparators = [
            operand(value, self._operator(value, symbol))
            for symbol, value in zip(symbols, node.comparators)
        ]
        node.left = operand(node.left)
        node.ops = [ast.Lt() for _ in symbols]
        return node

    def _rewrite_AugAssign(self, node):
        symbol = _MAKING.get(type(node.op))
        if symbol is None:
            return node
        operate = self._operator(node, symbol + "=")
        target = node.target
        if isinstance(target, ast.Name):
            read = self._name(target, target.id)
            value = self._call(node, operate, read, node.value)
            return ast.copy_location(ast.Assign([target], value), node)
        owner = (
            "__by_items__" if isinstance(target, ast.Subscript) else "__by_attributes__"
        )
        owner = self._name(target.value, owner)
        target.value = self._call(target.value, owner, target.value, operate)
        return node


def _compiled(source, filename):
    """the code of a program. the operators are only rewritten in the body: a function of the
    module that the body calls runs as it does in the module
    """
    program = ast.parse(source, filename)
    operators = _Operators()
    for statement in program.body:
        if (
            isinstance(statement, ast.FunctionDef)
            and statement.name == "__by_type_fn__"
        ):
            operators.rewrite(statement)
    if not operators.functions:
        return compile(source, filename, "exec", dont_inherit=True)
    program.body.extend(operators.functions.values())
    return compile(program, filename, "exec", dont_inherit=True)


def _made(expression):
    return TypeInfo(_ask("make", type=expression))


def _argument(answer):
    """a type argument: a type, the `...` of `tuple[int, ...]`, or an unpacked tuple"""
    if answer is None:
        return ...
    if isinstance(answer, dict):
        return _Unpacked(TypeInfo(answer["unpack"]))
    return TypeInfo(answer)


def _hashed_as(info):
    """a value that hashes as the python object the class `info` is written as"""
    if info.module == "builtins" and info.name == "NoneType":
        return type(None)
    arguments = info.args
    found = _find(info.module, info.qualname)
    # one protocol equals another that has the same members, whatever it is called
    if found is None and info._get("structural"):
        return "structural"
    named = _class_key(info.module, info.qualname)
    # `list` is a list of anything, `tuple` one of objects and `Sequence` a sequence of them. a
    # class that takes no arguments has none either, but `tuple[()]` is a tuple of nothing
    if info._get("bare") or (not arguments and found is not tuple):
        return named
    # an argument that has no hash is no reason to say that the class takes none
    hash(arguments)
    if found is not None:
        with contextlib.suppress(TypeError):
            return found[arguments]
    return types.GenericAlias(named, arguments)


def _by_fields(*fields):
    """a named tuple as basedpython writes one: `(id: int, name: str)`"""
    encoded = [
        [f"arg{index}" if name is None else name, _encode(value)]
        for index, (name, value) in enumerate(fields)
    ]
    return _made({"k": "fields", "v": encoded})


def _by_tuple(*elements):
    """a tuple as basedpython writes one with a run in it: `(int, *: str)`"""
    encoded = []
    for kind, value in elements:
        if kind == "one":
            encoded.append(_encode(value))
        elif kind == "any":
            encoded.append({"k": "unpack", "v": {"k": "tuple_of", "v": _encode(value)}})
        else:
            encoded.append({"k": "unpack", "v": _encode(value)})
    return _made({"k": "tuple", "v": encoded})


def _by_callable(parameters, returns):
    """a callable as basedpython writes one: `(a: int, *: str) -> bool`. `parameters` is `None`
    for `(...)`, which is any parameter list
    """
    if parameters is None:
        return _made({"k": "callable", "parameters": None, "returns": _encode(returns)})
    encoded = []
    for kind, name, value in parameters:
        if kind != "unpacked":
            encoded.append([kind, name, _encode(value)])
        # `*Xs` with the types of a `*Xs` parameter passes each
        elif name is None and type(value) is tuple:
            encoded.extend(["positional", None, _encode(element)] for element in value)
        else:
            encoded.append(["variadic", name, {"k": "unpack", "v": _encode(value)}])
    return _made({"k": "callable", "parameters": encoded, "returns": _encode(returns)})


def _by_unpacked(value):
    """what the `*` of `*value` unpacks. `*dynamic` is any number of types, which is unchecked"""
    return (_Unpacked(value),) if value is typing.Any else value


def _by_subscript(value, parameters, returns):
    """`value[parameters, returns]`. `typing` cannot tell the unchecked parameters of
    `Callable[dynamic, X]` from the one parameter of `Callable[[dynamic], X]`
    """
    if parameters is typing.Any and (
        value is typing.Callable or value is collections.abc.Callable
    ):
        return _made(
            {"k": "callable", "parameters": "dynamic", "returns": _encode(returns)}
        )
    return value[parameters, returns]


def _bind(binding):
    kind = binding["k"]
    if kind == "class":
        return _ClassStandIn(binding)
    if kind == "type":
        return _StandIn(binding)
    if kind == "member":
        return _enum_member(binding["id"], *binding["v"])
    if kind == "type_info":
        return TypeInfo
    if kind == "function":
        return _TypeFunction(binding["id"], binding["name"])
    return _Module(binding["id"], binding["name"])


def _bind_base(binding):
    names = binding.get("names", {})
    found = _find(names.get("__module__"), names.get("__qualname__"))
    return _bind(binding) if found is None else found


def _enum_member(id, module, qualname, name):
    enum = _find(module, qualname)
    return _Member(id, (module, qualname, name)) if enum is None else enum[name]


def _decode_literal(literal):
    kind, value = literal["k"], literal["v"]
    if kind == "int":
        return int(value)
    if kind == "bytes":
        return bytes(value)
    if kind == "float":
        return float(value)
    if kind == "complex":
        return complex(float(value[0]), float(value[1]))
    return value


def _decode_value(answer):
    kind, value = answer["k"], answer["v"]
    if kind == "tuple":
        return tuple(map(_decode_value, value))
    if kind == "named":
        return _bind_base(value)
    return _decode_literal(answer)


def _find(module, qualname):
    found = sys.modules.get(module)
    for part in (qualname or "").split("."):
        found = getattr(found, part, None)
    return found


def _encode_type(value):
    encoded = _encode(value)
    # an unpacked tuple is several arguments, not a type
    if encoded["k"] == "unpack":
        raise _NotAType(value)
    return encoded


def _encode(value):
    """what the checker is told a python value reads as among the arguments of a type"""
    if _is_a(value, TypeInfo):
        return {"k": "type", "v": value._id}
    if _is_a(value, (_StandIn, _Member)):
        return _encode(value._stands_for)
    if _is_a(value, _Applied):
        return _encode(_type_of_applied(value))
    if _is_a(value, _Unpacked):
        return {"k": "unpack", "v": _encode(value.unpacked)}
    if value is None or value is type(None):
        return {"k": "none"}
    if _is_a(value, typing.TypeVar):
        raise _NotAType(value)
    # python makes one of the `"a"` in `Optional["a"]`, where it expects a type. here it is a value
    if _is_a(value, typing.ForwardRef):
        return {"k": "str", "v": value.__forward_arg__}

    enum = sys.modules.get("enum")
    if enum is not None and _is_a(value, enum.Enum):
        owner = type(value)
        if _is_made_in_body(owner):
            raise _made_in_body(owner)
        return _found(value, "enum", _homes(owner), owner.__qualname__, value.name)

    # a value is its literal type, as `1` is in a type expression
    if type(value) is bool:
        return {"k": "bool", "v": value}
    if type(value) is int:
        return {"k": "int", "v": str(value)}
    if type(value) is str:
        return {"k": "str", "v": value}
    if type(value) is bytes:
        return {"k": "bytes", "v": list(value)}
    if type(value) is float:
        return {"k": "float", "v": repr(value)}
    if type(value) is complex:
        return {"k": "complex", "v": [repr(value.real), repr(value.imag)]}
    if type(value) is tuple:
        return {"k": "tuple", "v": [_encode(element) for element in value]}

    if _is_a(value, type):
        return _encode_class(value)

    # what python and `typing` make of types. nothing else is asked for an attribute, which an
    # object of the body may run code for
    if not _is_a(value, types.GenericAlias) and type(value).__module__ not in (
        "types",
        "typing",
        "typing_extensions",
    ):
        raise _NotAType(value)
    origin = typing.get_origin(value)
    if origin is not None:
        return _encode_form(value, origin, typing.get_args(value))
    # `Any` and `Never` below python 3.11, `LiteralString`, ...
    name = _form_name(value)
    if name is not None:
        return _found(value, "form", "typing", name)
    raise _NotAType(value)


def _form_name(value):
    if type(value).__module__ not in ("typing", "typing_extensions"):
        return None
    name = getattr(value, "_name", None)
    return name if isinstance(name, str) else None


_refusals = {}


def _found(value, kind, *path):
    """what the checker is told of `value`, which it looks up by name, if it finds a type there"""
    written = {"k": kind, "v": path}
    asked = repr(written)
    if asked not in _refusals:
        _refusals[asked] = _ask("refusal", type=written)
    if _refusals[asked] is not None:
        raise _NotAType(value, _refusals[asked])
    return written


def _encode_form(value, origin, arguments):
    # `typing.List` and the rest of the old names have the class they stand for as their origin.
    # `tuple[()]` has no arguments either
    if not arguments and not isinstance(value, types.GenericAlias):
        if origin is collections.abc.Callable:
            return {"k": "callable", "parameters": None, "returns": _encode(object)}
        return _encode(origin)
    if origin is typing.Literal:
        return {"k": "union", "v": [_encode(argument) for argument in arguments]}
    if origin is typing.Union or (_UNION is not None and origin is _UNION):
        return {"k": "union", "v": [_encode(argument) for argument in arguments]}
    if hasattr(value, "__metadata__"):
        return _encode(arguments[0] if origin is typing.Annotated else origin)
    if _form_name(origin) == "Unpack":
        return {"k": "unpack", "v": _encode(arguments[0])}
    if origin is tuple:
        if getattr(value, "__unpacked__", False):
            return {"k": "unpack", "v": _encode(tuple[arguments])}
        if len(arguments) == 2 and arguments[1] is ...:
            return {"k": "tuple_of", "v": _encode(arguments[0])}
        # `tuple[()]` has the argument `()` on python 3.10
        if arguments == ((),):
            arguments = ()
        return {"k": "tuple", "v": [_encode(argument) for argument in arguments]}
    if origin is type:
        return {"k": "class_of", "v": _encode(arguments[0])}
    if origin is collections.abc.Callable:
        *parameters, returns = arguments
        parameters = parameters[0] if parameters else ...
        if parameters is ...:
            accepted = None
        elif isinstance(parameters, list):
            accepted = [
                ["positional", None, _encode(parameter)] for parameter in parameters
            ]
        else:
            raise _NotAType(value)
        return {"k": "callable", "parameters": accepted, "returns": _encode(returns)}
    return {"k": "generic", "v": [_encode(origin), *map(_encode, arguments)]}


def _homes(value):
    """the modules a class can be found in: the one it says it is from, and the packages around
    that which export it. `pathlib.Path` says it is from `pathlib._local`, which no stub has
    """
    homes = [value.__module__]
    package = value.__module__
    while "." in package:
        package = package.rpartition(".")[0]
        if _find(package, value.__qualname__) is value:
            homes.append(package)
    return homes


def _is_made_in_body(value):
    return value.__module__.startswith(_FILE)


def _made_in_body(value):
    return _NotAType(
        value,
        f"`{value.__name__}` is a class made in the body, which the program does not have. "
        "only a named tuple made there is a type",
    )


def _encode_class(value):
    if not _is_made_in_body(value):
        return _found(value, "class", _homes(value), value.__qualname__)

    # a class the body made has no name the checker could find it by. a named tuple is its
    # fields, as `(id: int, name: str)` is
    fields = getattr(value, "_fields", None) if issubclass(value, tuple) else None
    if fields is None:
        raise _made_in_body(value)
    declared = typing.get_type_hints(value)
    return {
        "k": "fields",
        "v": [[name, _encode(declared.get(name, typing.Any))] for name in fields],
    }


def _traceback(error, filename):
    """the traceback from the body down, without the frames of this file"""
    formatted = traceback.TracebackException.from_exception(error)
    chained = [formatted]
    while chained:
        link = chained.pop()
        body = [frame.filename == filename for frame in link.stack]
        first = body.index(True) if True in body else 0
        link.stack = traceback.StackSummary.from_list(
            [
                frame
                for frame in link.stack[first:]
                if frame.filename != _HERE and not frame.name.startswith(_OPERATOR)
            ]
        )
        chained.extend(filter(None, (link.__cause__, link.__context__)))
    return "".join(formatted.format()).rstrip()


def _evaluate(message):
    filename = f"{_FILE}{message['name']}>"
    source = message["source"]
    namespace = {
        "__name__": filename,
        "__file__": message["file"],
        "__by_fields__": _by_fields,
        "__by_tuple__": _by_tuple,
        "__by_callable__": _by_callable,
        "__by_type_info__": TypeInfo,
        "__by_are_types__": _are_types,
        "__by_is_on_types__": _is_on_types,
        "__by_is_type_inverted__": _is_type_inverted,
        "__by_type_operator__": _type_operator,
        "__by_operand__": _Operand,
        "__by_attributes__": _Attributes,
        "__by_items__": _Items,
        "__by_subscript__": _by_subscript,
        "__by_unpacked__": _by_unpacked,
        "dynamic": typing.Any,
    }
    namespace.update(
        {name: _bind(binding) for name, binding in message["names"].items()}
    )
    arguments = [
        tuple(map(TypeInfo, argument))
        if isinstance(argument, list)
        else TypeInfo(argument)
        for argument in message["arguments"]
    ]
    # lets a traceback show the line that failed
    linecache.cache[filename] = (len(source), None, source.splitlines(True), filename)
    # `typing` looks up the module of a class made in the body, as `dataclass` does
    module = types.ModuleType(filename)
    module.__dict__.update(namespace)
    outer = sys.modules.get(filename)
    sys.modules[filename] = module
    try:
        exec(_compiled(source, filename), module.__dict__)
        result = module.__dict__["__by_type_fn__"](*arguments)
        if isinstance(result, TypeError):
            return {"op": "rejected", "message": str(result)}
        try:
            return {"op": "result", "type": _readable(_encode_type(result))}
        except _NotAType as unusable:
            returned = f"it returned {unusable.value!r}, which is not a type"
            return {"op": "failed", "message": unusable.reason or returned}
    except _Rejected as rejected:
        return {"op": "rejected", "message": str(rejected)}
    except _Failed as failed:
        return {"op": "failed", "message": str(failed)}
    except BaseException as error:
        return {"op": "failed", "message": _traceback(error, filename)}
    finally:
        if outer is None:
            sys.modules.pop(filename, None)
        else:
            sys.modules[filename] = outer


def _work(first, line):
    """runs one application, whose `eval` is `first`"""
    global _line
    _line = line
    _line.send(_evaluate(_line.loads(first)), last=True)


def _read_line(source):
    line = b""
    while not line.endswith(b"\n"):
        read = os.read(source, 65536)
        if not read:
            os._exit(0)
        line += read
    return line.decode("utf-8")


def _write(target, data):
    while data:
        data = data[os.write(target, data) :]


def _relay(child, requests, replies):
    """passes messages on until the application `child` runs has its result. says whether the
    process has ended and been waited for
    """
    unsent = b""
    ended = False
    while True:
        ready, _, _ = select.select([_REQUESTS, replies], [], [], 0 if ended else 0.5)
        # a program the body left running may keep the pipe open after the process has ended,
        # which may have written its result since
        if not ready and not ended:
            ended = os.waitpid(child, os.WNOHANG)[0] == child
            continue
        read = os.read(replies, 65536) if replies in ready else None
        if read == b"" or not ready:
            _write(_REPLIES, b'{"op": "exited"}\n')
            return ended
        if read:
            *lines, unsent = (unsent + read).split(b"\n")
            for line in lines:
                _write(_REPLIES, line.lstrip(b"!") + b"\n")
                if line.startswith(b"!"):
                    return ended
        if _REQUESTS in ready:
            read = os.read(_REQUESTS, 65536)
            # the checker is gone, or has waited long enough
            if not read:
                os.kill(child, signal.SIGKILL)
                os._exit(0)
            with contextlib.suppress(BrokenPipeError):
                _write(requests, read)


def _supervise():
    while True:
        first = _read_line(_REQUESTS)
        child_requests, requests = os.pipe()
        replies, child_replies = os.pipe()
        child = os.fork()
        if child == 0:
            try:
                for end in (_REQUESTS, _REPLIES, requests, replies):
                    os.close(end)
                _work(first, _Line(child_requests, child_replies, marks_last=True))
            finally:
                os._exit(0)
        os.close(child_requests)
        os.close(child_replies)
        ended = False
        try:
            ended = _relay(child, requests, replies)
        finally:
            if not ended:
                os.kill(child, signal.SIGKILL)
                os.waitpid(child, 0)
            os.close(requests)
            os.close(replies)


_forks = hasattr(os, "fork")
_ready = {"op": "ready", "version": list(sys.version_info[:2]), "again": _forks}
_write(_REPLIES, json.dumps(_ready).encode("utf-8") + b"\n")
if _forks:
    _supervise()
else:
    _work(_read_line(_REQUESTS), _Line(_REQUESTS, _REPLIES, marks_last=False))
