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

import collections.abc
import contextlib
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

    def __init__(self, value):
        self.value = value
        super().__init__(f"{value!r} is not a type")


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


def _ask(question, **details):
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


def _is_type_like(value):
    try:
        _encode(value)
    except _NotAType:
        return False
    return True


class TypeInfo:
    """a type, as the body of a `type def` sees it. every question is answered by the checker"""

    __slots__ = ("_about", "_answers", "_id", "_written")

    def __init__(self, id, written=None):
        self._id = id
        # how an operator made it, which says more than the type: `Box | None` takes every `Box`
        # in `X <= (Box | None)`, as `Box` does in `X <= Box`
        self._written = written
        self._about = None
        self._answers = {}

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
        return _ask(
            "relation", relation=relation, left=_encode(self), right=_encode(other)
        )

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
            enum = _find(module, qualname)
            return _EnumMember(self._id, literal["v"]) if enum is None else enum[name]
        return _decode_literal(literal)

    @property
    def args(self):
        if self.kind != "callable":
            return self._types("args")
        # what `typing.get_args` gives for a `Callable`
        if "args" not in self._answers:
            answer = _ask("args", type=self._id)
            parameters = answer["parameters"]
            self._answers["args"] = (
                ... if parameters is None else list(map(_argument, parameters)),
                TypeInfo(answer["returns"]),
            )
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

    def __le__(self, other):
        return self.is_subtype_of(other)

    def __ge__(self, other):
        return _ask(
            "relation", relation="subtype", left=_encode(other), right=_encode(self)
        )

    def __lt__(self, other):
        return self <= other and not self >= other

    def __gt__(self, other):
        return self >= other and not self <= other

    def __eq__(self, other):
        # `typing` compares its arguments with forms that are not types on their own, like `Self`
        try:
            return self.is_equivalent_to(other)
        except (_NotAType, _Failed):
            return NotImplemented

    def __hash__(self):
        # an argument equals the class or value it stands for, so it has to hash as that does:
        # `X in {int, str}`, `{"a": 1}[X]`
        kind = self.kind
        if kind == "literal":
            return hash(self.literal)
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
        if not _is_type_like(other):
            return NotImplemented
        return _made({"k": "union", "v": [_encode(self), _encode(other)]})

    def __ror__(self, other):
        if not _is_type_like(other):
            return NotImplemented
        return _made({"k": "union", "v": [_encode(other), _encode(self)]})

    def __and__(self, other):
        if not _is_type_like(other):
            return NotImplemented
        return _made({"k": "intersection", "v": [_encode(self), _encode(other)]})

    def __rand__(self, other):
        if not _is_type_like(other):
            return NotImplemented
        return _made({"k": "intersection", "v": [_encode(other), _encode(self)]})

    def __invert__(self):
        return _made({"k": "not", "v": _encode(self)})

    def __getitem__(self, arguments):
        if not isinstance(arguments, tuple):
            arguments = (arguments,)
        return _made({"k": "generic", "v": [_encode(self), *map(_encode, arguments)]})

    def __getattr__(self, name):
        if name.startswith("_"):
            raise AttributeError(name)
        found = _ask("attribute", type=self._id, name=name)
        if found is None:
            raise AttributeError(
                f"`{self!r}` stands for a type here, and has no `{name}`"
            )
        return _bind(found)

    # iterating would otherwise go through `__getitem__` with 0, 1, 2 ...
    __iter__ = None

    # the constructors of `typing` accept an argument only if it is callable
    def __call__(self, *args, **kwargs):
        raise TypeError(f"`{self!r}` stands for a type here, and cannot be called")


class _EnumMember(TypeInfo):
    """a member of an enum of the project"""

    __slots__ = ("_path",)

    def __init__(self, id, path):
        super().__init__(id)
        self._path = path

    @property
    def name(self):
        return self._path[-1]

    @property
    def value(self):
        return self.members["value"].literal

    def __hash__(self):
        return hash(tuple(self._path))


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


def _made(expression):
    return TypeInfo(_ask("make", type=expression), expression)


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
    given = [argument for argument in arguments if argument is not ...]
    # `list` is a list of anything, and `tuple[()]` is a tuple of nothing
    if all(repr(argument) == "Unknown" for argument in given) and (
        given or found is not tuple
    ):
        arguments = None
    if found is not None and arguments is None:
        return found
    if found is not None:
        # an argument that has no hash is no reason to say that the class takes none
        hash(arguments)
        try:
            return found[arguments]
        except TypeError:
            pass
    return (info.module, info.qualname, arguments)


def _by_fields(*fields):
    """a named tuple as basedpython writes one: `(id: int, name: str)`"""
    encoded = [
        [f"arg{index}" if name is None else name, _encode(value)]
        for index, (name, value) in enumerate(fields)
    ]
    return _made({"k": "fields", "v": encoded})


def _by_callable(parameters, returns):
    """a callable as basedpython writes one: `(a: int, *str) -> bool`"""
    if parameters is None:
        return _made({"k": "callable", "parameters": None, "returns": _encode(returns)})
    encoded = []
    for kind, name, value in parameters:
        # `*Xs` with the types of a `*Xs` parameter passes each, and `*int` any number of `int`s
        if kind == "variadic" and name is None and type(value) is tuple:
            encoded.extend(["positional", None, _encode(element)] for element in value)
        else:
            encoded.append([kind, name, _encode(value)])
    return _made({"k": "callable", "parameters": encoded, "returns": _encode(returns)})


def _bind(binding):
    kind = binding["k"]
    if kind == "type":
        return TypeInfo(binding["id"])
    if kind == "member":
        return _EnumMember(binding["id"], binding["v"])
    if kind == "function":
        return _TypeFunction(binding["id"], binding["name"])
    return _Module(binding["id"], binding["name"])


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


def _find(module, qualname):
    found = sys.modules.get(module)
    for part in (qualname or "").split("."):
        found = getattr(found, part, None)
    return found


def _encode(value):
    """what the checker is told a python value reads as in a type expression"""
    if isinstance(value, TypeInfo):
        return value._written or {"k": "type", "v": value._id}
    if isinstance(value, _Unpacked):
        return {"k": "unpack", "v": _encode(value.unpacked)}
    if value is None or value is type(None):
        return {"k": "none"}
    if isinstance(value, typing.TypeVar):
        raise _NotAType(value)

    enum = sys.modules.get("enum")
    if enum is not None and isinstance(value, enum.Enum):
        owner = type(value)
        return {"k": "enum", "v": [_homes(owner), owner.__qualname__, value.name]}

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

    origin = typing.get_origin(value)
    # `Generic` and `Protocol` are their own origins
    if origin is not None and origin is not value:
        return _encode_form(value, origin, typing.get_args(value))

    if isinstance(value, type):
        return _encode_class(value)

    # `Any` and `Never` below python 3.11, `LiteralString`, ...
    name = getattr(value, "_name", None)
    if type(value).__module__ in ("typing", "typing_extensions") and isinstance(
        name, str
    ):
        return {"k": "form", "v": ["typing", name]}

    raise _NotAType(value)


def _encode_form(value, origin, arguments):
    # `typing.List` and the rest of the old names have the class they stand for as their origin.
    # `tuple[()]` has no arguments either
    if not arguments and not isinstance(value, types.GenericAlias):
        if origin.__name__ == "Callable":
            return {"k": "callable", "parameters": None, "returns": _encode(typing.Any)}
        return _encode(origin)
    if origin is typing.Literal:
        return {"k": "union", "v": [_encode(argument) for argument in arguments]}
    if origin is typing.Union or (_UNION is not None and origin is _UNION):
        return {"k": "union", "v": [_encode(argument) for argument in arguments]}
    if hasattr(value, "__metadata__"):
        return _encode(arguments[0] if origin is typing.Annotated else origin)
    if getattr(origin, "_name", None) == "Unpack":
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
    if origin.__name__ == "Callable":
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


def _encode_class(value):
    module = value.__module__
    if not module.startswith(_FILE):
        return {"k": "class", "v": [_homes(value), value.__qualname__]}

    # a class the body made has no name the checker could find it by. a named tuple is its
    # fields, as `(id: int, name: str)` is
    fields = getattr(value, "_fields", None)
    if not issubclass(value, tuple) or fields is None:
        raise _Failed(
            f"`{value.__name__}` is a class made in the body, which the program does not have. "
            "only a named tuple made there is a type"
        )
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
            [frame for frame in link.stack[first:] if frame.filename != _HERE]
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
        "__by_callable__": _by_callable,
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
        exec(compile(source, filename, "exec", dont_inherit=True), module.__dict__)
        result = module.__dict__["__by_type_fn__"](*arguments)
        if isinstance(result, TypeError):
            return {"op": "rejected", "message": str(result)}
        try:
            return {"op": "result", "type": _encode(result)}
        except _NotAType as unusable:
            return {
                "op": "failed",
                "message": f"it returned {unusable.value!r}, which is not a type",
            }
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
    while True:
        ready, _, _ = select.select([_REQUESTS, replies], [], [], 0.5)
        read = os.read(replies, 65536) if replies in ready else None
        # a program the body left running may keep the pipe open after the process has ended
        ended = not ready and os.waitpid(child, os.WNOHANG)[0] == child
        if read == b"" or ended:
            _write(_REPLIES, b'{"op": "exited"}\n')
            return ended
        if read:
            *lines, unsent = (unsent + read).split(b"\n")
            for line in lines:
                _write(_REPLIES, line.lstrip(b"!") + b"\n")
                if line.startswith(b"!"):
                    return False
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
