"""the helpers basedpython's emitted python calls at run time

a build writes this file beside the modules it emits, and each module imports
the names it calls. a transpile with nowhere to write it pastes the definitions
it needs in instead. `runtime.rs` slices them out by name, and nothing here is
imported by hand
"""


# --- sealed classes -------------------------------------------------------
# a subclass adds itself to the tuple of each sealed class it directly derives
# from, as its class statement runs. only a sealed class has a tuple of its own,
# since a subclass of one inherits the attribute


def _by_sealed_member(_cls):
    # a class statement in a function runs per call, and each run is the same member, so the
    # tuple doesn't grow and the classes of earlier runs can be collected
    _name = (_cls.__module__, _cls.__qualname__)
    for _base in _cls.__bases__:
        if "__sealed_members__" in vars(_base):
            _base.__sealed_members__ = tuple(
                _member
                for _member in _base.__sealed_members__
                if (_member.__module__, _member.__qualname__) != _name
            ) + (_cls,)


# --- abstract members -----------------------------------------------------
# an abstract member is one a subclass implements, and the class mixed in after the declaring one
# may be what does: in `class E(D, Impl)` python finds `D.foo` first and never reaches
# `Impl.foo`. so an abstract member is read through the class the access starts from, as the
# first definition after the declaring class in that class's mro that isn't abstract itself. the
# declaring class's own ancestors are skipped: what one of those defines, the abstract member
# declares again, so it is not an implementation. with no definition found, the member's own body
# is what runs


def _by_abstract(member):
    if _by_is_data_descriptor(member):
        return _ByAbstractData(member)
    return _ByAbstract(member)


class _ByAbstract:
    __slots__ = ("member", "name", "candidates", "__weakref__")
    __isabstractmethod__ = True

    def __init__(self, member):
        self.member = member
        self.name = None
        self.candidates = None

    def __set_name__(self, owner, name):
        if self.name is not None:
            # bound under a second name, `alias = method`, which reads through to the
            # implementation of that name
            alias = _by_abstract(self.member)
            setattr(owner, name, alias)
            alias.__set_name__(owner, name)
            return
        # python makes these two class methods when they are plain functions, and only sees
        # this wrapper, so it does what python would
        if name in ("__init_subclass__", "__class_getitem__") and type(self.member) is type(
            _by_abstract
        ):
            self.member = classmethod(self.member)
        self.name = name
        # the classes that may implement the member, per class it is read through: the ones
        # after the declaring class in that class's mro that the declaring class doesn't
        # inherit from. kept by the class's identity, since a metaclass may make classes
        # compare equal, and with the mro it was worked out from, since assigning `__bases__`
        # makes a new one
        self.candidates = {}
        set_name = getattr(type(self.member), "__set_name__", None)
        if set_name is not None:
            set_name(self.member, owner, name)

    @property
    def __wrapped__(self):
        return self.member

    @property
    def __doc__(self):
        return self.member.__doc__

    def __getattr__(self, name):
        # this wrapper's own state isn't the member's: a copy is made without running
        # `__init__`, and reading the member it doesn't have yet would ask for it again
        if name in _ByAbstract.__slots__:
            raise AttributeError(name)
        # a property's `.setter`, `.getter` and `.deleter` make a new property, which is just
        # as abstract
        attribute = getattr(self.member, name)
        if name in ("setter", "getter", "deleter"):
            return lambda accessor: _by_abstract(attribute(accessor))
        return attribute

    def _implementation(self, cls):
        mro = cls.__mro__
        cached = self.candidates.get(id(cls))
        if cached is not None and cached[0]() is cls and cached[1] is mro:
            candidates = cached[2]
        else:
            import weakref

            # the declaring class is the one holding this member, not the one `__set_name__`
            # was given: a class can be handed a member another class body made
            at = next(
                (index for index, klass in enumerate(mro) if klass.__dict__.get(self.name) is self),
                None,
            )
            if at is None:
                candidates = ()
            else:
                ancestry = mro[at].__mro__
                candidates = tuple(
                    klass
                    for klass in mro[at + 1 :]
                    if not any(klass is ancestor for ancestor in ancestry)
                )
            self.candidates[id(cls)] = (weakref.ref(cls), mro, candidates)
        name = self.name
        for klass in candidates:
            found = klass.__dict__.get(name, _by_abstract)
            if found is not _by_abstract and not getattr(found, "__isabstractmethod__", False):
                return found
        return self.member

    def __get__(self, instance, owner=None):
        found = self._implementation(type(instance) if owner is None else owner)
        get = getattr(type(found), "__get__", None)
        return found if get is None else get(found, instance, owner)


class _ByAbstractData(_ByAbstract):
    # an abstract property, which is a data descriptor, so it comes before the instance's own
    # attributes. an implementation that isn't one, a plain class attribute, leaves the value on
    # the instance, as python does when nothing ahead of it is a data descriptor
    __slots__ = ()
    __doc__ = _ByAbstract.__dict__["__doc__"]

    def __get__(self, instance, owner=None):
        if instance is not None:
            found = self._implementation(type(instance))
            if not _by_is_data_descriptor(found):
                values = getattr(instance, "__dict__", None)
                if values is not None and self.name in values:
                    return values[self.name]
        return _ByAbstract.__get__(self, instance, owner)

    def __set__(self, instance, value):
        found = self._implementation(type(instance))
        set_ = getattr(type(found), "__set__", None)
        if set_ is not None:
            set_(found, instance, value)
        elif found is self.member:
            raise AttributeError(
                f"'{type(instance).__name__}' object attribute '{self.name}' is read-only"
            )
        else:
            _by_instance_values(instance, self.name)[self.name] = value

    def __delete__(self, instance):
        found = self._implementation(type(instance))
        delete = getattr(type(found), "__delete__", None)
        if delete is not None:
            delete(found, instance)
        elif found is self.member:
            raise AttributeError(
                f"'{type(instance).__name__}' object attribute '{self.name}' is read-only"
            )
        else:
            values = _by_instance_values(instance, self.name)
            if self.name not in values:
                raise AttributeError(self.name)
            del values[self.name]


def _by_is_data_descriptor(value):
    kind = type(value)
    return hasattr(kind, "__set__") or hasattr(kind, "__delete__")


def _by_instance_values(instance, name):
    values = getattr(instance, "__dict__", None)
    if values is None:
        raise AttributeError(
            f"'{type(instance).__name__}' object has no attribute '{name}' to assign to"
        )
    return values


# --- protocols ------------------------------------------------------------
# a `protocol` is a base made for the checker: a value is one by its members, which no runtime test
# sees, and `is` tests a value against one member by member. this base marks a class a protocol and
# records its members, as `typing.Protocol` does, and does nothing else: it has no metaclass and
# takes no part in making an instance. which classes are protocols is read off the marker every
# copy of the base carries, so a protocol built on another package's copy of this runtime is one


class _ByProtocol:
    __slots__ = ()
    __by_protocol_base__ = True
    _is_protocol = True
    # what each protocol is given below, which isn't one of its members. named here, since
    # what a copy of the base defines is what a protocol's members leave out
    __by_protocol_attrs__ = __protocol_attrs__ = frozenset()

    def __init_subclass__(cls, **kwargs):
        super().__init_subclass__(**kwargs)
        # a protocol names a copy of this base. a class that names only protocols implements
        # them
        cls._is_protocol = any(
            base.__dict__.get("__by_protocol_base__", False) for base in cls.__bases__
        )
        if cls._is_protocol:
            # `typing.get_protocol_members` reads the one, and the other is this runtime's own,
            # which a `typing` metaclass recomputing the first leaves alone
            cls.__by_protocol_attrs__ = cls.__protocol_attrs__ = _by_protocol_own_attrs(cls)


def _by_protocol_own_attrs(klass):
    # the members of a protocol made on the runtime's base: what `typing` would collect, less
    # what any package's copy of the base defines, where `typing` only knows to pass over
    # `typing.Protocol`
    import typing
    return frozenset(typing._get_protocol_attrs(klass)).difference(
        *(
            base.__dict__
            for base in klass.__mro__
            if base.__dict__.get("__by_protocol_base__", False)
        )
    )


# --- typed dict literals --------------------------------------------------
# a dict literal type is a `TypedDict` closed to every key it does not name, or open to more of
# one type, which a class says with `closed=` or `extra_items=`. `typing.TypedDict` takes those
# from 3.15 (PEP 728), and a module for an older python makes its classes on `_ByTypedDict`
# instead. the class is still made by `typing.TypedDict`, so whatever tells a `TypedDict` by its
# metaclass, `typing.is_typeddict` among them, still does, and its instances are plain dicts. it
# is then given what 3.15 records: `__closed__`, true for a closed class and None otherwise, and
# `__extra_items__` where extra items were given a type. a closed class has no
# `__extra_items__`, since the `NoExtraItems` 3.15 gives it is no such thing before 3.15. below
# 3.13, which records which keys are read-only, it is given that none is, since a dict literal
# type has no way to say one is


class _ByTypedDictMeta(type):
    def __new__(cls, name, bases, namespace, closed=None, **options):
        # `_ByTypedDict` itself is made as the runtime is imported, before the program's modules
        # run, which have to be the first to import a module of the standard library's the
        # project has one of its own of
        if not bases:
            return super().__new__(cls, name, bases, namespace)
        import types
        import typing

        extra = {"__extra_items__": options.pop("extra_items")} if "extra_items" in options else {}
        made = types.new_class(
            name,
            tuple(typing.TypedDict if isinstance(base, cls) else base for base in bases),
            options,
            lambda body: body.update(namespace),
        )
        made.__closed__ = closed
        for attribute, value in extra.items():
            setattr(made, attribute, value)
        if "__readonly_keys__" not in vars(made):
            made.__readonly_keys__ = frozenset()
            made.__mutable_keys__ = made.__required_keys__ | made.__optional_keys__
        return made


class _ByTypedDict(metaclass=_ByTypedDictMeta):
    pass


# --- runtime type-soundness checks ---------------------------------------
# inserted where ty accepts a value on an annotation-level claim it cannot
# verify: a generic call's result, a projection out of a specialized container,
# a loop element, an annotated assignment, a return, an argument


# what a value the checker reads as a class may hold: a class, or a specialization of one, for
# which python has no class. `list[int]` is a `types.GenericAlias`, and `Sequence[int]` a
# `typing._GenericAlias`
class _ByClassValue(type):
    def __instancecheck__(cls, value):
        return isinstance(value, type) or isinstance(getattr(value, "__origin__", None), type)


class _by_class_value(metaclass=_ByClassValue):
    pass


_by_class_value.__name__ = "type"


# a range, `LiteralRange[start, stop]`: the exact ints from `start` up to `stop`, with `None` for an
# open end. a `bool` is not one, nor an instance of an `int` subclass, as neither is to the checker.
# it is what a value the checker reads as a range is checked against, what a type argument solved
# to a range records, and what a written `LiteralRange[start, stop]` evaluates to
class _ByIntRange(type):
    __by_int_range__ = True

    def __instancecheck__(cls, value):
        return (
            type(value) is int
            and (cls.start is None or cls.start <= value)
            and (cls.stop is None or value < cls.stop)
        )


_by_int_ranges = {}


# the same range is the same object, so `A[LiteralRange[0, 3]]` is one alias wherever it is made
def _by_int_range(start, stop):
    found = _by_int_ranges.get((start, stop))
    if found is None:
        # a class pickles as the name it is found under, and a range is found under none, so it
        # pickles as the call that makes it. pickle asks `copyreg` before it treats an instance of
        # a metaclass as a class, which it never asks the metaclass's `__reduce__` about. told
        # `copyreg` as a range is made rather than as the runtime is imported: the program's
        # modules are the first to import a module of the standard library's, which the project
        # can have one of its own of
        __import__("copyreg").pickle(
            _ByIntRange, lambda cls: (_by_int_range, (cls.start, cls.stop))
        )
        name = f"LiteralRange[{start}, {stop}]"
        found = _by_int_ranges.setdefault(
            (start, stop), _ByIntRange(name, (), {"start": start, "stop": stop})
        )
    return found


# what `from _basedpython_extensions import LiteralRange` binds: `LiteralRange[0, 3]` evaluates to the range
# itself, so `get_type_hints` tells one range from another, and a type argument written as a range
# records it. a range of one value is that value's literal type, as it is to the checker
class _ByLiteralRange:
    def __class_getitem__(cls, ends):
        if not (
            type(ends) is tuple
            and len(ends) == 2
            and all(end is None or type(end) is int for end in ends)
        ):
            raise TypeError("LiteralRange takes a start and a stop, each an int or None")
        start, stop = ends
        if start is not None and stop is not None and stop - start == 1:
            return _by_lit(start)
        return _by_int_range(start, stop)


def _soundness_check(_v, _t):
    if not isinstance(_v, _t):
        raise TypeError(
            f"type soundness violation: expected {getattr(_t, '__name__', _t)}, "
            f"got {type(_v).__name__}"
        )
    return _v


def _soundness_iter(_it, _t):
    for _x in _it:
        yield _soundness_check(_x, _t)


async def _soundness_aiter(_it, _t):
    async for _x in _it:
        yield _soundness_check(_x, _t)


# a check in a function on a class the module binds further down, or only on some
# paths. every binding the module makes of each of `_names` binds the class the check
# names, so once they are all bound `_target` builds the target the checker named, and
# `_check` is made against it; before then the value passes unchecked. the names are
# looked up in the globals of the module the check is written in, which the lambda
# `_target` carries
def _soundness_once_bound(_names, _v, _check, _target, *_rest):
    _globals = _target.__globals__
    # a deferred `from` import is bound once its statement has run, which its
    # module's `_LazyFrom` knows, and is in the namespace only once something has
    # read it. the `_LazyFrom` is the module's `__getattr__`'s receiver, asked by
    # what it holds rather than by its class: this check is often pasted in by
    # another pass than the import's, and each paste has a class of its own
    _deferred = getattr(getattr(_globals.get("__getattr__"), "__self__", None), "__by_from__", {})
    for _name in _names:
        if _name not in _globals and _deferred.get(_name) is None:
            return _v
    return _check(_v, _target(), *_rest)


# --- checked casts ---------------------------------------------------------
# `value cast! T` verifies at run time and raises on a mismatch; `value cast? T`
# yields None instead. the predicate forms serve any target the parametric
# engine below can decide — a reified-cell comparison (`T == int`), an
# `__orig_class__` probe, a structural protocol check, or a disjunction of those
# across a union's arms. their predicate is a lambda, so the value is evaluated
# exactly once (as `_v`) and referenced from inside the test


def _checked_cast(_v, _t):
    if not isinstance(_v, _t):
        raise TypeError(
            f"cast to {getattr(_t, '__name__', _t)} failed: value is {type(_v).__name__}"
        )
    return _v


def _try_cast(_v, _t):
    return _v if isinstance(_v, _t) else None


def _checked_cast_pred(_v, _pred):
    if not _pred(_v):
        raise TypeError(f"cast failed: value is {type(_v).__name__}")
    return _v


def _try_cast_pred(_v, _pred):
    return _v if _pred(_v) else None


# --- optional values -------------------------------------------------------
# `T?` is a type, not a wrapper, so this class exists for the few places the
# emitted code needs one at run time: `Some(x)`, a force-unwrap, a spelled-out
# cast target. two present values are equal when what they wrap is, so
# `xs.remove(1)` on a `list[int??]` finds the `Some(1)` that `xs.append(1)` stored


class Optional:
    def __init__(self, value):
        self.value = value

    def __class_getitem__(cls, item):
        return cls

    def __eq__(self, other):
        if isinstance(other, Optional):
            return self.value == other.value
        return NotImplemented

    def __hash__(self):
        return hash((Optional, self.value))

    def __repr__(self):
        return f"Some({self.value!r})"


def _force_unwrap(_v):
    if _v is None:
        raise RuntimeError("force-unwrap of absent value")
    if isinstance(_v, BaseException):
        raise RuntimeError("force-unwrap of absent value") from _v
    return _v


# --- parameter defaults ----------------------------------------------------
# a default re-evaluated per call has no value until a call evaluates it, so the
# signature holds a marker in its place and the body tests for it. each default has
# a marker of its own, bound at module level under a name of the transpiler's, and
# the body's guard tests for that one object. its `repr` is the default as
# basedpython reads it, which is what `inspect.signature` shows; `<required>` stands
# for a parameter python cannot declare required where it stands. a marker handed
# back as an argument, as `apply_defaults` hands it, is the argument not given
#
# a marker reduces to the name it is bound under, so a pickled one is read back from
# that name, and a copy of one — which `copy` makes through the same reduction — is
# the marker itself. a tool that copies or pickles a signature's defaults hands back
# the object the guard tests for


class _by_default:
    def __init__(self, source, module, name):
        self._by_source = source
        self.__module__ = module
        self._by_name = name

    def __repr__(self):
        if self._by_source is None:
            return "<required>"
        return f"<default: {self._by_source}>"

    def __reduce__(self):
        return self._by_name


# --- effects, entry points and loop capture --------------------------------


# a clause naming a reified type parameter is passed as `_resolve`, a lambda
# building the test from the parameters' runtime values, beside the constant
# ceiling. `_own` names the guarded function's own parameters, read off the
# specialization its `generic` was called through; `_receiver` names its class's,
# read off the instance the method was called on — the one the specialization
# was bound to, or else the first argument. a parameter of an enclosing reified
# function is neither: the lambda closes over it where the guard is evaluated.
# whenever a value cannot be read, the guard tests the ceiling
def _by_raises(_allowed, _name, _resolve=None, _own=(), _receiver=()):
    import functools
    import inspect

    def _target(_generic, _args):
        if _resolve is None:
            return _allowed
        try:
            _values = []
            if _own:
                _bound = _bind_type_params(
                    _generic.fn.__type_params__,
                    _generic.args or (),
                    _generic.fields or {},
                    _generic.fn.__name__,
                )
                _values.extend(_bound[_param] for _param in _own)
            if _receiver:
                _instance = None if _generic is None else _generic.instance
                _owner = _args[0] if _instance is None else _instance
                _values.extend(_type_argument(_owner, _param) for _param in _receiver)
        except (TypeError, KeyError, IndexError):
            # a parameter nothing answered for: what the declaration says without
            # it is the ceiling. binding the type arguments and reading one off a
            # receiver raise `TypeError`, a parameter the specialization left
            # unbound `KeyError`, and a method called with no receiver `IndexError`
            return _allowed
        # the lambda only reads the values and the names the module binds, so
        # anything it raises is a lowering that names something wrong, and is not
        # mistaken for a value nothing answered for
        return _resolve(*_values)

    def _check(_exc, _generic, _args):
        if not _by_isinstance(_exc, _target(_generic, _args), _allowed):
            raise AssertionError(
                f"{_name} raised {type(_exc).__name__}, which its `raises` clause does not include"
            ) from _exc

    # a generator is driven by hand rather than with `yield from`, so the guard
    # sees what is thrown in at a `yield`: one that comes back out unchanged is
    # the caller's exception passing through, not one the generator raised
    def _wrap(_shape, _call, _generic):
        if inspect.isasyncgenfunction(_shape):
            @functools.wraps(_shape)
            async def _wrapper(*_args, **_kwargs):
                _gen = _call(*_args, **_kwargs)
                _thrown = None
                try:
                    _value = await _gen.__anext__()
                    while True:
                        try:
                            _sent = yield _value
                        except BaseException as _exc:
                            _thrown = _exc
                            _value = await _gen.athrow(_exc)
                        else:
                            _thrown = None
                            _value = await _gen.asend(_sent)
                except StopAsyncIteration:
                    return
                except BaseException as _exc:
                    if _exc is not _thrown:
                        _check(_exc, _generic, _args)
                    raise
        elif inspect.iscoroutinefunction(_shape):
            @functools.wraps(_shape)
            async def _wrapper(*_args, **_kwargs):
                try:
                    return await _call(*_args, **_kwargs)
                except BaseException as _exc:
                    _check(_exc, _generic, _args)
                    raise
        elif inspect.isgeneratorfunction(_shape):
            @functools.wraps(_shape)
            def _wrapper(*_args, **_kwargs):
                _gen = _call(*_args, **_kwargs)
                _thrown = None
                try:
                    _value = next(_gen)
                    while True:
                        try:
                            _sent = yield _value
                        except BaseException as _exc:
                            _thrown = _exc
                            _value = _gen.throw(_exc)
                        else:
                            _thrown = None
                            _value = _gen.send(_sent)
                except StopIteration as _stop:
                    return _stop.value
                except BaseException as _exc:
                    if _exc is not _thrown:
                        _check(_exc, _generic, _args)
                    raise
        else:
            @functools.wraps(_shape)
            def _wrapper(*_args, **_kwargs):
                try:
                    return _call(*_args, **_kwargs)
                except BaseException as _exc:
                    _check(_exc, _generic, _args)
                    raise
        return _wrapper

    def _decorate(_fn):
        # a reified generic is specialized after it is decorated (`f[int](…)`),
        # so the guard has to keep answering the subscript, and it reads the
        # type arguments off the specialization that subscript produces
        if getattr(_fn, "__by_generic__", False):
            return _by_guarded_generic(_fn, _wrap)
        return _wrap(_fn, _fn, None)

    return _decorate


def _by_isinstance(_value, _target, _fallback):
    # a type argument is whatever the caller wrote, and `isinstance` refuses a
    # subscripted generic. the shallow test is its origin, the way `list[str]`
    # is tested as `list`, and past that the ceiling
    try:
        return isinstance(_value, _target)
    except TypeError:
        pass
    try:
        return isinstance(_value, _by_runtime_classes(_target))
    except TypeError:
        return isinstance(_value, _fallback)


def _by_runtime_classes(_target):
    import typing

    if isinstance(_target, tuple):
        return tuple(_by_runtime_classes(_member) for _member in _target)
    return typing.get_origin(_target) or _target


class _by_guarded_generic:
    # a guarded reified generic: still subscriptable, still a descriptor, and
    # documented by the function it wraps
    __doc__ = property(lambda self: self._by_inner.__doc__)

    def __reduce_ex__(self, protocol):
        return self._by_inner.__reduce_ex__(protocol)

    def __init__(self, _inner, _wrap):
        self._by_inner = _inner
        self._by_wrap = _wrap
        self._by_call = None

    def __repr__(self):
        return repr(self._by_inner)

    def __getattr__(self, _name):
        if _name in ("_by_inner", "_by_wrap", "_by_call"):
            raise AttributeError(_name)
        return getattr(self._by_inner, _name)

    def __get__(self, _obj, _objtype=None):
        return _by_guarded_generic(self._by_inner.__get__(_obj, _objtype), self._by_wrap)

    def __getitem__(self, /, *_items, **_fields):
        return _by_guarded_generic(
            self._by_inner.__getitem__(*_items, **_fields), self._by_wrap
        )

    def __call__(self, /, *_args, **_kwargs):
        # the wrapper's shape comes from the function this specialization holds,
        # so it is built once for it rather than once per call
        if self._by_call is None:
            _inner = self._by_inner
            self._by_call = self._by_wrap(_inner.fn, _inner, _inner)
        return self._by_call(*_args, **_kwargs)


def _by_main_args(_fn, _params, _extra=None):
    import argparse

    _parser = argparse.ArgumentParser(description=_fn.__doc__)
    for _i, (_name, _type, _kind, _required, _choices) in enumerate(_params):
        _flags = [f"--{_name.replace('_', '-')}"]
        if "_" in _name:
            _flags.append(f"--{_name}")
        if _type is None:
            _parser.add_argument(*_flags, dest=f"o{_i}", action="store_true", default=None)
            _parser.add_argument(
                *[f"--no-{_flag[2:]}" for _flag in _flags],
                dest=f"o{_i}",
                action="store_false",
                default=None,
            )
            continue
        if _kind != "keyword":
            _parser.add_argument(
                f"p{_i}",
                metavar=_name,
                nargs="?",
                type=_type,
                default=None,
                choices=_choices,
            )
        _parser.add_argument(
            *_flags,
            dest=f"o{_i}",
            metavar=_name.upper(),
            type=_type,
            default=None,
            choices=_choices,
        )
    if _extra is None:
        _parsed = vars(_parser.parse_args())
        _rest = []
    else:
        _namespace, _rest = _parser.parse_known_args()
        _parsed = vars(_namespace)
        # `parse_known_args` hands back what it did not recognise as it was
        # written, so the vararg's own annotation is what converts it
        _rest = [_extra(_value) for _value in _rest]
    _args = []
    _kwargs = {}
    _omitted = None
    for _i, (_name, _type, _kind, _required, _choices) in enumerate(_params):
        _value = _parsed.get(f"o{_i}")
        _positional = _parsed.get(f"p{_i}")
        if _value is not None and _positional is not None:
            _parser.error(f"argument {_name}: given both positionally and as an option")
        if _value is None:
            _value = _positional
        if _value is None:
            if _required:
                _parser.error(f"the following arguments are required: {_name}")
            if _kind == "positional":
                _omitted = _name
            continue
        if _kind == "positional":
            if _omitted is not None:
                _parser.error(f"argument {_name}: cannot be given without {_omitted}")
            _args.append(_value)
        else:
            _kwargs[_name] = _value
    for _value in _rest:
        if _omitted is not None:
            _parser.error(f"argument {_value}: cannot be given without {_omitted}")
        _args.append(_value)
    return _args, _kwargs


def _by_loop_bind(**_by_values):
    from types import CellType, FunctionType

    def _by_rebind(_by_fn):
        _by_code = _by_fn.__code__
        _by_bound = FunctionType(
            _by_code,
            _by_fn.__globals__,
            _by_fn.__name__,
            _by_fn.__defaults__,
            tuple(
                CellType(_by_values[_by_name]) if _by_name in _by_values else _by_cell
                for _by_name, _by_cell in zip(_by_code.co_freevars, _by_fn.__closure__ or ())
            ),
        )
        _by_bound.__kwdefaults__ = _by_fn.__kwdefaults__
        _by_bound.__qualname__ = _by_fn.__qualname__
        _by_bound.__doc__ = _by_fn.__doc__
        _by_bound.__dict__.update(_by_fn.__dict__)
        if hasattr(_by_fn, "__annotate__"):
            _by_bound.__annotate__ = _by_fn.__annotate__
        else:
            _by_bound.__annotations__ = _by_fn.__annotations__
        if hasattr(_by_fn, "__type_params__"):
            _by_bound.__type_params__ = _by_fn.__type_params__
        return _by_bound
    return _by_rebind


# --- string templates and graphemes ----------------------------------------


# a t-string field's source text, as the interpreter running it reports one
#
# a lowered field's text keeps the whitespace before the `=`, conversion, format spec
# or `}` that ends the field, which is what python reports from 3.14.8 on. 3.14.0 to
# 3.14.7 dropped it (python/cpython#154719), so there it is dropped here too, or a
# lowered field would report different text from an untouched field beside it. an
# interpreter older than 3.14 has no t-strings and so no form of its own, and keeps
# the newer one
def _by_field_text(_text):
    from sys import version_info

    if (3, 14) <= version_info < (3, 14, 8):
        return _text.rstrip()
    return _text


# PEP 750 `Template` / `Interpolation` polyfill for runtimes before 3.14
#
# matches the `string.templatelib` shape a tag relies on: `Template.strings`
# is the literal segments (always one more than the interpolations),
# `Template.interpolations` is the replacement fields, and `Template.values`
# is their evaluated values. iterating a `Template` yields the segments and
# interpolations interleaved in source order, the same as the stdlib type
#
# the lowering builds every `_Interpolation` with its field's source text in the form
# python 3.14.8 reports, which `_by_field_text` matches to the interpreter
class _Interpolation:
    def __init__(self, value, expression, conversion=None, format_spec=""):
        self.value = value
        self.expression = _by_field_text(expression)
        self.conversion = conversion
        self.format_spec = format_spec


class _Template:
    def __init__(self, *args):
        strings = []
        interpolations = []
        if not args or isinstance(args[-1], _Interpolation):
            args = (*args, "")
        pending = ""
        for arg in args:
            if isinstance(arg, _Interpolation):
                strings.append(pending)
                pending = ""
                interpolations.append(arg)
            else:
                pending += arg
        strings.append(pending)
        self.strings = tuple(strings)
        self.interpolations = tuple(interpolations)

    @property
    def values(self):
        return tuple(i.value for i in self.interpolations)

    def __iter__(self):
        for index, string in enumerate(self.strings):
            if string:
                yield string
            if index < len(self.interpolations):
                yield self.interpolations[index]


# a `t"..."` the author wrote, carrying the text the author wrote for each of its
# fields rather than the text this file was lowered to
#
# `Interpolation.expression` is the source of the field, which python reads off the
# compiled file — `t"{a!}"` would hand a reader `_force_unwrap(a)`. `_exprs` runs
# parallel to the fields: a string is the author's own text for that field, and
# `None` a field nothing lowered, which keeps the interpolation python built and so
# stays byte-identical to what python would have reported
#
# the author's text is written as python 3.14.8 reports it, which `_by_field_text`
# matches to the interpreter running it
#
# the import is made here rather than at the top of the file because this module is
# shared with runtimes that have no `string.templatelib`. only a t-string can reach
# this helper, and a t-string needs 3.14
def _by_template(_t, _exprs):
    from string.templatelib import Interpolation, Template

    _strings = _t.strings
    _parts = []
    for _index, _field in enumerate(_t.interpolations):
        _parts.append(_strings[_index])
        _expr = _exprs[_index]
        _parts.append(
            _field
            if _expr is None
            else Interpolation(
                _field.value,
                _by_field_text(_expr),
                _field.conversion,
                _field.format_spec,
            )
        )
    _parts.append(_strings[-1])
    return Template(*_parts)


def _by_graphemes(_text):
    try:
        import regex as _regex
    except ImportError as _err:
        raise ImportError(
            "basedpython's grapheme string surface (character_count / first / last / "
            "characters / character_at / ...) needs the 'regex' package: uv add regex"
        ) from _err
    return _regex.findall(r"\X", _text)


def _by_prefix(_text, _n):
    return "".join(_by_graphemes(_text)[:max(0, _n)])


def _by_suffix(_text, _n):
    _g = _by_graphemes(_text)
    return "".join(_g[max(0, len(_g) - _n):])


# --- class-level properties and reified generics ---------------------------


# binds supplied type arguments onto a type-parameter list, shared by the
# function wrapper and the class specializer
#
# a `TypeVarTuple` takes, as a tuple, the whole run of positional arguments
# the fixed parameters around it don't claim, so `[int, str, bool]` on
# `[T, *Args]` binds `T = int` and `Args = (str, bool)`. a type argument is
# given by name to a parameter a call through a base reaches by name, one the
# base wrote after a bare `*`, or as a field of a keyword-variadic `**Kwargs`,
# which takes every keyword when there is one and binds their mapping
# (`f[foo=int]` → `Kwargs = {'foo': int}`). either way it is spelled
# `f.__getitem__(...)` in the lowered python, since subscripts take no
# keywords, and it occupies no positional slot. neither does a parameter
# written after a bare `*`, which `keyword_only` names since `__type_params__`
# doesn't say. a type argument the source gave a positional parameter by name
# is written at its position by the transpiler. an omitted slot, or one given `_ByTypeDefault`, is filled from
# its pep 696 default, read off the parameter list itself; an unfilled
# `TypeVarTuple` or `**Kwargs` binds empty, and any other slot is simply left
# out for the caller to answer for. over-specializing a parameter list with no
# variadic raises
def _bind_type_params(params, supplied, fields, owner, keyword_only=()):
    from typing import ParamSpec, TypeVarTuple
    pack = next((p for p in params if isinstance(p, ParamSpec)), None)
    named = {}
    if pack is None:
        by_name = {p.__name__: p for p in params}
        for name, value in fields.items():
            if isinstance(by_name.get(name), (type(None), TypeVarTuple)):
                raise TypeError(f"{owner} has no type parameter {name!r} to give by name")
            named[name] = value
    slots = [
        p
        for p in params
        if p is not pack and p.__name__ not in named and p.__name__ not in keyword_only
    ]
    variadic = next(
        (i for i, p in enumerate(slots) if isinstance(p, TypeVarTuple)), None
    )
    if variadic is None:
        if len(supplied) > len(slots):
            raise TypeError(
                f"too many type arguments for {owner}: "
                f"expected {len(slots)}, got {len(supplied)}"
            )
        bound = dict(zip((p.__name__ for p in slots), supplied))
    else:
        trailing = slots[variadic + 1:]
        packed = tuple(supplied[variadic:len(supplied) - len(trailing)])
        bound = dict(zip((p.__name__ for p in slots[:variadic]), supplied))
        if packed:
            bound[slots[variadic].__name__] = packed
        bound.update(
            zip(
                (p.__name__ for p in trailing),
                supplied[variadic + len(packed):],
            )
        )
    bound.update(named)
    bound = {name: value for name, value in bound.items() if value is not _ByTypeDefault}
    if pack is not None and fields:
        bound[pack.__name__] = dict(fields)
    for param in params:
        name = param.__name__
        if name in bound:
            continue
        has_default = getattr(param, "has_default", None)
        if has_default is not None and has_default():
            bound[name] = param.__default__
        elif isinstance(param, TypeVarTuple):
            bound[name] = ()
        elif param is pack:
            bound[name] = {}
    return bound


# the names of `params` where each takes one type argument by position, and `None` where one
# is variadic or only given by name, which leaves `_bind_type_params` to say what goes where
def _by_positional_names(params, keyword_only):
    from typing import ParamSpec, TypeVarTuple
    if keyword_only or any(isinstance(p, (ParamSpec, TypeVarTuple)) for p in params):
        return None
    return tuple(p.__name__ for p in params)


# what `types` calls `FunctionType` and `CellType`. a reified function is rebuilt on every
# call, and an import there costs as much as the rebuilding
_by_function_type = type(_by_positional_names)
_by_cell_type = type((lambda _x: lambda: _x)(None).__closure__[0])


# what `types` calls `MethodType`, for the same reason: a method is made on every read of one
_by_method_type = type(classmethod(_by_positional_names).__get__(None, object))


# what a class holds for an attribute typed as reading back the value itself: where the
# value has a `__get__` that would answer something else, such as a function's, a
# `staticmethod` hands it back to an instance and to the class alike. what can't be called
# is how the class stores the attribute, as a slot is, and not its value
def _by_nobind(value):
    import functools
    if isinstance(value, staticmethod) or not callable(value):
        return value
    # `partial` binds from python 3.14, and 3.13 warns that it will
    if hasattr(type(value), "__get__") or isinstance(value, functools.partial):
        return staticmethod(value)
    return value


# the same for the attributes a class body binds, once every other decorator has run: a
# dataclass takes its defaults out of the class and puts them back. a name the class
# doesn't hold is one its body didn't reach, or one it keeps elsewhere
def _by_nobind_members(*names):
    def finish(cls):
        if isinstance(cls, type):
            for name in names:
                if name in cls.__dict__:
                    value = cls.__dict__[name]
                    # python wraps a function of either name as it makes the class
                    if name in ("__class_getitem__", "__init_subclass__") and isinstance(value, classmethod):
                        held = _by_nobind(value.__func__)
                    else:
                        held = _by_nobind(value)
                    if held is not value:
                        type.__setattr__(cls, name, held)
        return cls
    return finish


# the same for a write to an attribute of a class: it stands in for the class as the
# target, so the write happens where and as often as the statement makes it. a write to
# `Box[int]` is one to `Box`, and any other object that turns out not to be a class has
# nothing bound out of it
def _by_nobind_class(target):
    return _by_class_target(target, _by_nobind)


def _by_class_target(target, hold):
    if not isinstance(target, type) and not isinstance(getattr(target, "__origin__", None), type):
        return target
    return _ByClassTarget(target, hold)


class _ByClassTarget:
    __slots__ = ("_by_target", "_by_hold")
    def __init__(self, target, hold):
        object.__setattr__(self, "_by_target", target)
        object.__setattr__(self, "_by_hold", hold)
    def __getattribute__(self, name):
        return getattr(object.__getattribute__(self, "_by_target"), name)
    def __setattr__(self, name, value):
        target = object.__getattribute__(self, "_by_target")
        for kind in type(target).__mro__:
            if name in kind.__dict__:
                # the metaclass takes the write, so the class isn't what holds the value
                if hasattr(type(kind.__dict__[name]), "__set__"):
                    return setattr(target, name, value)
                break
        setattr(target, name, object.__getattribute__(self, "_by_hold")(value))


# what a class holds for an attribute typed as reading back a method, where python would make
# none of the value. it answers for the value in everything else, as some code looks for what
# it wants in the `__dict__` of the class: a test runner, `abc`, `doctest`
class _ByBound:
    __slots__ = ("_by_function",)
    def __init__(self, function):
        object.__setattr__(self, "_by_function", function)
    def __getattribute__(self, name):
        if name == "__get__":
            return object.__getattribute__(self, name)
        return getattr(object.__getattribute__(self, "_by_function"), name)
    def __setattr__(self, name, value):
        setattr(object.__getattribute__(self, "_by_function"), name, value)
    def __delattr__(self, name):
        delattr(object.__getattribute__(self, "_by_function"), name)
    def __eq__(self, other):
        return object.__getattribute__(self, "_by_function") == other
    def __hash__(self):
        return hash(object.__getattribute__(self, "_by_function"))
    def __repr__(self):
        return repr(object.__getattribute__(self, "_by_function"))
    def __get__(self, instance, owner=None):
        function = object.__getattribute__(self, "_by_function")
        return function if instance is None else _by_method_type(function, instance)
    def __call__(self, /, *args, **kwargs):
        return object.__getattribute__(self, "_by_function")(*args, **kwargs)


# whether a read through an instance makes no method of `value`: its type has no `__get__`, or
# is one of python's own whose `__get__` never binds. an object with a `__get__` of its own knows what it
# binds, which can be more than itself
def _by_never_binds(value):
    import functools
    import sys
    get = getattr(type(value), "__get__", None)
    return (
        get is None
        or isinstance(value, (_by_method_type, staticmethod))
        # python 3.13 has one that only warns
        or (sys.version_info < (3, 14) and get == getattr(functools.partial, "__get__", None))
    )


def _by_hold_bound(value):
    if isinstance(value, staticmethod):
        # one can't be called before python 3.10
        return _ByBound(value.__func__)
    return _ByBound(value) if callable(value) and _by_never_binds(value) else value


# the same for one typed as reading back a method of the class
def _by_hold_class_bound(value):
    import functools
    if isinstance(value, classmethod):
        # before python 3.13 it reads through the `__get__` of what it holds
        held = value.__func__
        never = getattr(type(held), "__get__", None) is not None and _by_never_binds(held)
        return classmethod(_by_hold_bound(held)) if never else value
    if isinstance(value, staticmethod) or (callable(value) and _by_never_binds(value)):
        return classmethod(_by_hold_bound(value))
    # these bind the instance alone
    binds_instance = (_by_function_type, functools.partial, type(functools.lru_cache(_by_hold_bound)))
    return classmethod(value) if isinstance(value, binds_instance) else value


def _by_finish_members(names, hold):
    import enum
    def finish(cls):
        if isinstance(cls, type):
            # python has made members of an enum of the values that don't bind
            members = cls.__members__ if isinstance(cls, enum.EnumMeta) else ()
            for name in names:
                if name in cls.__dict__ and name not in members:
                    value = cls.__dict__[name]
                    held = hold(value)
                    if held is not value:
                        type.__setattr__(cls, name, held)
        return cls
    return finish


# finish a class once its body and other decorators have run, as `_by_nobind_members` does, so
# that each name reads as a method of the instance, and off the class as the value itself
def _by_bind_members(*names):
    return _by_finish_members(names, _by_hold_bound)


# the same for a name that reads as a method of the class, through an instance or not
def _by_bind_class_members(*names):
    return _by_finish_members(names, _by_hold_class_bound)


# the target of a write of one class's method to another, as `_by_nobind_class` is of a write to
# an attribute that doesn't bind
def _by_bind_class(target):
    return _by_class_target(target, _by_hold_bound)


class _by_static_property:
    def __init__(self, fget):
        self._fget = fget
    def __get__(self, instance, owner=None):
        return self._fget(owner if owner is not None else type(instance))


# the `generic` wrapper, for a function that reifies its type parameters
#
# `f[int]` produces a specialized `generic` carrying `args=(int,)`; calling it
# rebuilds the function with a closure whose type-parameter cells hold the
# type arguments. a cell is known by the type parameter it holds, so unrelated cells
# (captured locals, `__class__`) survive. parameter defaults, kwonly defaults and the
# qualname carry over to the rebuilt function
#
# the supplied arguments are mapped onto the parameters by
# `_bind_type_params`, so `f()` works when every reified parameter
# carries a pep 696 default; a slot that binding leaves empty and the body
# reads raises `TypeError` at the call. the wrapper is also a descriptor:
# `__get__` captures the receiver so a reified *method* (`obj.m[int]()`) binds
# `self` like an ordinary method. attribute access falls through to the
# wrapped function, keeping introspection (`f.__name__`, `f.__doc__`) working
#
# `declared` gives what the type-parameter list can't say at runtime. `optional`
# names a parameter the body only writes into a specialization it records
# (`A[T](t)`): a call the transpiler has no spelling for is still legal there,
# so the slot is left alone and the cell keeps the `TypeVar` itself.
# `keyword_only` names the parameters written after a bare `*`, which are only
# ever given by name
#
# a call reached through a subscript binds nothing again: the specialization keeps what
# `__getitem__` bound. one whose parameters `_by_positional_names` doesn't name binds per
# call, since a `**Kwargs` binds a mapping, and each call gets one of its own
class generic:
    # what tells another lowering's wrapper that this is a reified generic and
    # not the plain function it forwards to — the `raises` guard has to keep the
    # specialization subscript working
    __by_generic__ = True
    __doc__ = property(lambda self: self.fn.__doc__)

    def __init__(self, fn, args=None, instance=None, fields=None, optional=(), keyword_only=()):
        self.fn = fn
        self.args = args
        self.instance = instance
        self.fields = fields
        self.optional = optional
        self.keyword_only = keyword_only
        # the parameters `_by_positional_names` was asked of beside its answer, in a list every
        # copy of this wrapper shares, and what the type arguments bind, where that is kept
        self._by_names = [None]
        self._by_bound = None
        # the name of the type parameter each free variable of the function reads, where it is one,
        # shared by every copy of this wrapper too
        self._by_cells = [None]

    @classmethod
    def declared(cls, *, optional=(), keyword_only=()):
        return lambda fn: cls(fn, optional=optional, keyword_only=keyword_only)

    # a copy of this wrapper holding `args`, `instance` and `fields`
    def _with(self, args, instance, fields):
        made = generic(self.fn, args, instance, fields, self.optional, self.keyword_only)
        made._by_names = self._by_names
        made._by_cells = self._by_cells
        return made

    # the type parameter each cell of the function's closure holds, by name, and `None` for any
    # other cell. a cell is known by the parameter in it, not by the name of its variable: python
    # mangles a private `__T` written in a class there, and not in `__type_params__`
    def _parameters_read(self):
        fn = self.fn
        known = self._by_cells[0]
        if known is not None:
            return known
        named = {id(param): param.__name__ for param in fn.__type_params__}
        read = []
        for cell in fn.__closure__ or ():
            try:
                read.append(named.get(id(cell.cell_contents)))
            # a variable of an enclosing function that isn't bound yet
            except ValueError:
                read.append(None)
        self._by_cells[0] = read
        return read

    # what `items` and `fields` bind, and whether it can be kept for every call
    def _bind(self, items, fields):
        fn = self.fn
        params = fn.__type_params__
        known = self._by_names[0]
        if known is None or known[0] is not params:
            known = (params, _by_positional_names(params, self.keyword_only))
            self._by_names[0] = known
        names = known[1]
        if names is not None and not fields and len(items) == len(names):
            bound = {}
            for name, item in zip(names, items):
                if item is _ByTypeDefault:
                    break
                bound[name] = item
            else:
                return bound, True
        bound = _bind_type_params(params, items, fields, fn.__name__, self.keyword_only)
        return bound, names is not None

    def __repr__(self):
        return f"<generic {self.fn!r}>"

    # the function can't be pickled, since its name holds this rather than it. this can, by that name
    def __reduce_ex__(self, protocol):
        fn = self.fn
        place = (fn.__module__, fn.__qualname__)
        try:
            _by_generic_named(*place)
        except (AttributeError, ImportError) as error:
            import pickle
            raise pickle.PicklingError(f"Can't pickle {self!r}: {error}") from error
        items = self.args
        return (
            _by_generic_named,
            (
                *place,
                self.instance,
                None if items is None else tuple(map(_by_pickled, items)),
                None if self.fields is None else {name: _by_pickled(t) for name, t in self.fields.items()},
            ),
        )

    def __getattr__(self, name):
        if name in ("fn", "optional", "keyword_only", "_by_names", "_by_bound", "_by_cells"):
            raise AttributeError(name)
        return getattr(self.fn, name)

    def __get__(self, obj, objtype=None):
        if obj is None:
            return self
        made = self._with(self.args, obj, self.fields)
        made._by_bound = self._by_bound
        return made

    def __getitem__(self, /, *items, **fields):
        if self.args is not None or self.fields is not None:
            raise TypeError("type arguments already specified")
        if len(items) == 1 and isinstance(items[0], tuple):
            items = items[0]
        # reject a bad arity here, not at the call
        bound, kept = self._bind(items, fields)
        made = self._with(items, self.instance, fields)
        if kept:
            made._by_bound = bound
        return made

    def __call__(self, /, *args, **kwargs):
        fn = self.fn
        code = fn.__code__
        values = self._by_bound
        if values is None:
            values, _ = self._bind(self.args or (), self.fields or {})
        read = self._parameters_read()
        for name in read:
            if name is not None and name not in values and name not in self.optional:
                # a synthesized parameter stands for an erased union the user
                # never spelled, so naming it would leak the lowering
                if name.startswith("__by_erased"):
                    raise TypeError(
                        f"{fn.__name__}() cannot tell which specialization it was "
                        f"given: the argument's type arguments are erased at "
                        f"runtime, and the call site did not record them"
                    )
                raise TypeError(f"{fn.__name__}() missing a type argument for {name!r}")
        closure = tuple([
            cell if name is None
            else _by_cell_type(values[name]) if name in values
            else _by_cell_type(_ByNotRecorded)
            for name, cell in zip(read, fn.__closure__ or ())
        ])
        temp_fn = _by_function_type(code, fn.__globals__, fn.__name__, fn.__defaults__, closure)
        temp_fn.__kwdefaults__ = fn.__kwdefaults__
        temp_fn.__qualname__ = fn.__qualname__
        if self.instance is not None:
            return temp_fn(self.instance, *args, **kwargs)
        return temp_fn(*args, **kwargs)


# what a pickled reified function is read back from
def _by_generic_named(module, qualified, instance=None, items=None, fields=None):
    import importlib
    found = importlib.import_module(module)
    for part in qualified.split("."):
        found = getattr(found, part)
    if instance is not None:
        found = found.__get__(instance, type(instance))
    if items is not None or fields is not None:
        found = found.__getitem__(items or (), **(fields or {}))
    return found


# a type argument written at the position of a parameter the source gave nothing, which takes
# that parameter's default: `f[U=int]` on `def f[T = bytes, U = str]` is `f[_ByTypeDefault, int]`.
# the default is read off the function the call reaches, as an omitted trailing one is
class _ByTypeDefault:
    pass


# what the cell of a forwarded type parameter holds when the call supplied nothing for it. a
# value built with it, `Box[_ByNotRecorded](t)`, records nothing, and being a module-level class
# it can still be pickled, which the `TypeVar` left in the cell could not be
class _ByNotRecorded:
    pass


# `origin[args]` for a class the checker knows as generic but whose runtime may
# have no subscript: a c type only has one if cpython wrote it by hand. a
# `types.GenericAlias` is what the subscript would have been
def _by_subscript(origin, *args):
    args = args[0] if len(args) == 1 else args
    if hasattr(origin, "__class_getitem__") or hasattr(type(origin), "__getitem__"):
        return origin[args]
    from types import GenericAlias
    return GenericAlias(origin, args)


# `origin[args]` read as a type, for a class that answers a subscript for itself: whatever its
# metaclass `__getitem__` or `__class_getitem__` returns, `U[int]` in `x is U[int]` is the type
def _by_specialization(origin, *args):
    from types import GenericAlias
    return GenericAlias(origin, args[0] if len(args) == 1 else args)


# a bare call of what may be a plain function, with no specialization to take: an override
# of a method that forwards its type parameters may forward none, and one arm of a union may
# have none, or may have been given its own already. an instance is called through the
# `__call__` of its class
def _by_specialized(callee, /, *items, **fields):
    if getattr(getattr(type(callee), "__call__", None), "__by_generic__", False) is True:
        callee = callee.__call__
    if (
        getattr(callee, "__by_generic__", False) is True
        and callee.args is None
        and callee.fields is None
    ):
        return callee.__getitem__(*items, **fields)
    return callee


# a call that solves its type parameters differently for each alternative of a union argument.
# `pick` is given `callee` and the arguments, and answers the callee as the alternative they are
# specializes it, or `None` where they record too little to tell
def _by_inherited_init(init, self, args, kwargs):
    if getattr(init, "__objclass__", None) is object and type(self).__new__ is not object.__new__:
        # `__new__` took the arguments, and `object.__init__` refuses them from a class that
        # overrides it
        init()
    else:
        init(*args, **kwargs)

def _by_overloaded(callee, pick):
    def call(*args, **kwargs):
        chosen = pick(callee, *args, **kwargs)
        if chosen is None:
            first = callee[0] if isinstance(callee, tuple) else callee
            name = getattr(first, "__name__", None) or repr(first)
            raise TypeError(
                f"{name}() cannot tell which specialization it was given: the arguments "
                f"are none of the types the call was checked against"
            )
        return chosen(*args, **kwargs)
    return call


# --- conformance registry --------------------------------------------------
# a module declaring `extension str(Show)` registers the conformance when it is
# imported, and every module that tests one reads the same registry


# the runtime a conformance needs: the registry, the per-member lookup, the
# `is`-test, and the two dispatchers (a method is fetched and called by the
# parentheses that already follow the access; a data member is read)
#
# three things here are load-bearing and were each a bug before:
#
# - **the registry is per *process*, not per module.** a module-level `{}` would
#   be private to whichever copy of these helpers ran — and a transpile with
#   nowhere to write this file pastes them into each module that needs them, so
#   there can be several. it is parked in `sys.modules` instead, which is the one
#   namespace every module already shares
# - **the lookup is per *member*.** walking the MRO for the first class with
#   *any* table would let a base's conformance beat a subclass's own method —
#   the same object answering two ways depending on its static type. whichever
#   comes first in the MRO wins: a table entry for this member, or a class that
#   defines it
# - **a conformance registers under every interface it implies.** conforming to
#   `Loud(Show)` conforms to `Show`, and a receiver typed as `Show` looks up
#   under `Show`
def _by_registry():
    # one registry per process: a module that pasted these helpers in has a copy
    # of its own, and a conformance registered through any copy has to be
    # visible to all of them. `sys.modules` is the namespace they already share.
    # imported inside the function so the lazy-import pass has no statement to
    # rewrite
    import sys
    module = sys.modules.get("_by_conformance_registry")
    if module is None:
        module = type(sys)("_by_conformance_registry")
        module.table = {}
        sys.modules["_by_conformance_registry"] = module
    return module.table

_by_conformances = _by_registry()

def _by_conform(interface, cls, witness):
    # conforming to an interface conforms to everything it derives, so a
    # receiver typed as a supertype finds the same witness
    for base in getattr(interface, "__mro__", (interface,)):
        if base is object or getattr(base, "__module__", None) == "typing":
            continue
        _by_conformances.setdefault(base, {}).setdefault(cls, {}).update(witness)

def _by_witness_entry(value, interface, name):
    table = _by_conformances.get(interface)
    if table is None:
        return None
    for cls in type(value).__mro__:
        witness = table.get(cls)
        if witness is not None and name in witness:
            return witness[name]
        # a class that defines the member itself answers it, and beats any
        # conformance registered further up the mro
        if name in cls.__dict__:
            return None
    return None

def _by_conforms(value, interface, members=None):
    table = _by_conformances.get(interface)
    if table is not None:
        for cls in type(value).__mro__:
            if cls in table:
                return True
    if members is None:
        return isinstance(value, interface)
    return all(hasattr(value, name) for name in members)

def _by_witness(value, interface, name):
    function = _by_witness_entry(value, interface, name)
    if function is None:
        return getattr(value, name)
    return lambda *args, **kwargs: function(value, *args, **kwargs)

def _by_witness_class(value, interface, name):
    function = _by_witness_entry(value, interface, name)
    if function is None:
        return getattr(value, name)
    owner = value if isinstance(value, type) else type(value)
    return lambda *args, **kwargs: function(owner, *args, **kwargs)

def _by_witness_get(value, interface, name):
    function = _by_witness_entry(value, interface, name)
    if function is None:
        return getattr(value, name)
    return function(value)


# --- parametric type tests -------------------------------------------------
# the one engine behind `is`, `cast` and the deep soundness checks: given a
# value and an alias, decide whether the value really is that specialization


def _by_type_param_defaults(args):
    # a class records its generic bases *unsubstituted* — `class L[T = Never]
    # (list[T])` stores `list[T]`, never `list[Never]` — so a type parameter
    # left at its pep 696 default resolves to that default rather than staying a
    # bare TypeVar that matches nothing
    resolved = []
    substituted = False
    for arg in args:
        has_default = getattr(arg, "has_default", None)
        if has_default is not None and has_default():
            resolved.append(arg.__default__)
            substituted = True
        else:
            resolved.append(arg)
    return tuple(resolved) if substituted else args

def _by_alias(value):
    # a reified generic class specializes to a *subclass*, which records the
    # alias it stands for; anything else already is what it says it is. read
    # from the class's own dict, so an ordinary subclass of a specialization is
    # not mistaken for one
    if isinstance(value, type):
        return value.__dict__.get("__orig_class__", value)
    return value

def _by_subst(annotation, mapping):
    # replace type parameters with the arguments bound to them, rebuilding
    # nested aliases (`list[dict[str, T]]` with `T = int` → `list[dict[str, int]]`)
    annotation = _by_alias(annotation)
    try:
        if annotation in mapping:
            return mapping[annotation]
    except TypeError:
        pass
    if isinstance(annotation, _ByProjection):
        return _by_project(annotation.__by_variance__, _by_subst(annotation.__by_projected__, mapping))
    # what a literal lists are its values, and a value is no type to replace
    if _by_literal_args(annotation) is not None:
        return annotation
    args = getattr(annotation, "__args__", ())
    if not args:
        return annotation
    replaced = []
    for arg in args:
        # a `*Ts` becomes the run of arguments it stands for
        pack = _by_unpacked(arg)
        try:
            run = mapping.get(pack)
        except TypeError:
            run = None
        if isinstance(run, tuple):
            replaced.extend(run)
        else:
            replaced.append(_by_subst(arg, mapping))
    replaced = tuple(replaced)
    return annotation if replaced == args else _by_rebuilt(annotation, replaced)

def _by_rebuilt(alias, args):
    # `alias` with `args` for its arguments, which each kind of alias takes in a shape of its own
    import typing
    from collections.abc import Callable
    from types import GenericAlias
    origin = getattr(alias, "__origin__", None)
    if _by_union_args(alias) is not None:
        return typing.Union[args]
    if hasattr(alias, "copy_with"):
        return alias.copy_with(args)
    if origin is Callable:
        params = ... if args[:-1] == (Ellipsis,) else list(args[:-1])
        return Callable[params, args[-1]]
    # a reified class's specialization is a class. anything else that subscripts is asked nothing:
    # a class may answer a subscript for itself with whatever it likes
    if getattr(origin, "__by_reified_class__", False):
        return origin[args]
    return GenericAlias(origin, args)

def _by_unpacked(element):
    # what a `*` in a list of type arguments unpacks, `*Ts` or `*tuple[int, ...]`, and `None` for
    # an argument that isn't one
    import typing
    if getattr(element, "__unpacked__", False):
        return element
    if getattr(element, "__origin__", None) is getattr(typing, "Unpack", _by_absent):
        return element.__args__[0]
    return None

def _by_variadic_index(klass):
    # the position of the `*Ts` among `klass`'s type parameters, which takes a run of arguments
    import typing
    variadic = getattr(typing, "TypeVarTuple", ())
    return next(
        (index for index, param in enumerate(_by_type_params(klass)) if isinstance(param, variadic)),
        None,
    )

def _by_type_params(klass):
    # a class the pep 695 polyfill wrote declares its parameters through
    # `Generic[...]`, which records them in `__parameters__` and leaves
    # `__type_params__` empty, or absent before 3.12. the class of a function has the
    # attribute too, as the descriptor each function reads its own through
    params = getattr(klass, "__type_params__", ()) or getattr(klass, "__parameters__", ())
    return params if isinstance(params, tuple) else ()

def _by_param_mapping(params, args):
    # each of `params` with what `args` binds it to, a `*Ts` with the run it takes
    import typing
    variadic = getattr(typing, "TypeVarTuple", ())
    mapping = {}
    for index, param in enumerate(params):
        if isinstance(param, variadic):
            end = len(args) - (len(params) - index - 1)
            mapping[param] = tuple(args[index:end])
            for later, arg in zip(params[index + 1:], args[end:]):
                mapping[later] = arg
            return mapping
        if index < len(args):
            mapping[param] = args[index]
    return mapping

def _by_tuple_element(args):
    # what a tuple listing `args` specializes its base with: any of its elements
    import typing
    elements = tuple(element for element, _ in _by_tuple_parts(args))
    return typing.Union[elements] if elements else typing.NoReturn

def _by_bound_forward(annotation, module, readers=None):
    # `annotation` with each forward reference in it saying whose name it is. a base is written
    # with one saying nothing, and is said for by the class it is a base of
    import typing
    if isinstance(annotation, str):
        return annotation if isinstance(annotation, _ByForwardName) else _ByForwardName(annotation, module, readers)
    if isinstance(annotation, typing.ForwardRef):
        name = annotation.__forward_arg__
        if isinstance(name, _ByForwardName) or getattr(annotation, "__forward_module__", None) is not None:
            return annotation
        return typing.ForwardRef(_ByForwardName(name, module, readers))
    if isinstance(annotation, _ByProjection):
        inner = _by_bound_forward(annotation.__by_projected__, module, readers)
        return annotation if inner is annotation.__by_projected__ else _by_project(annotation.__by_variance__, inner)
    if _by_literal_args(annotation) is not None:
        return annotation
    args = getattr(annotation, "__args__", ())
    if not args:
        return annotation
    replaced = tuple(_by_bound_forward(arg, module, readers) for arg in args)
    # what was bound is equal to what wasn't, by design
    if all(new is old for new, old in zip(replaced, args)):
        return annotation
    return _by_rebuilt(annotation, replaced)

def _by_specialize(alias, origin, depth=0):
    # the arguments with which `alias` satisfies `origin`, resolved *down the
    # declared base chain* rather than assumed to line up positionally. a base
    # that fixes or reorders its arguments is then followed faithfully:
    # `class Odd[T](list[int])` is a `list[int]` whatever `T` is, and
    # `class Swap[A, B](dict[B, A])` specializes `dict` in the other order. `None` when it
    # doesn't reach `origin`, or reaches it with arguments nothing says
    if depth > 16:
        return None
    alias = _by_type_normal(alias)
    klass = getattr(alias, "__origin__", alias)
    if not isinstance(klass, type):
        return None
    import typing
    args = getattr(alias, "__args__", None)
    row = _by_told_row(klass)
    params = _by_type_params(klass)
    if args is None:
        if row is not None:
            args = _by_told_defaults(row)
        else:
            defaulted = _by_type_param_defaults(params)
            if defaulted is not params:
                args = defaulted
    if klass is origin:
        return args
    if issubclass(klass, tuple):
        if klass is not tuple:
            elements, known = _by_tuple_args(alias)
            if known and elements is not None and hasattr(klass, "_fields"):
                return _by_specialize(tuple[elements], origin, depth + 1)
        elif args is not None:
            # the arguments of a tuple are its elements. its base has one
            args = (_by_tuple_element(args),)
    if row is not None:
        for base in row[3]:
            try:
                told = _by_told_type(base, () if args is None else args)
            except IndexError:
                # a parameter of a class written with no arguments
                continue
            found = _by_specialize(told, origin, depth + 1)
            if found is not None:
                return found
        return None
    mapping = _by_param_mapping(params, args or ())
    bases = klass.__dict__.get("__orig_bases__")
    if bases is None:
        # a class inheriting only plain classes records no `__orig_bases__`
        bases = getattr(klass, "__bases__", ())
    for base in bases:
        base = _by_bound_forward(base, klass.__module__)
        found = _by_specialize(_by_subst(base, mapping) if mapping else base, origin, depth + 1)
        if found is not None:
            return found
    if _by_is_typed_dict(klass):
        from collections.abc import Mapping
        return _by_specialize(Mapping[str, object], origin, depth + 1)
    # the declared bases don't reach `origin`: a builtin registered as a *virtual*
    # subclass of an abc (`list` for `Sequence`) has no base to walk. its
    # arguments do line up positionally once membership is established. this runs
    # only after resolution has failed, so it applies to the already-resolved base
    # (`list[int]`), never to a subclass that fixes or reorders arguments
    if args and isinstance(origin, type) and _by_declared_as(klass, origin):
        return args
    return None

def _by_declared_as(klass, origin):
    # whether `klass` was declared to be an `origin`, by a base or by registering with a
    # class that is one. an abc's `__subclasshook__` admits whatever has the methods, which
    # says nothing about the arguments: `enumerate[int]` has `__next__`, and is an
    # `Iterator[tuple[int, int]]`
    if origin in klass.__mro__:
        return True
    pending = [origin]
    while pending:
        abc = pending.pop()
        try:
            if "__subclasshook__" not in abc.__dict__ and issubclass(klass, abc):
                return True
            pending.extend(type.__subclasses__(abc))
        except TypeError:
            # a protocol `issubclass` refuses shows nothing
            pass
    return False

def _by_recorded_alias(value):
    # the specialization `value` records, if it records one. a function that
    # forwards a type parameter and was called with no type argument for it still
    # builds `A[T](…)`, and an alias with a parameter left in it says nothing
    reified = getattr(value, "__orig_class__", None)
    if getattr(reified, "__parameters__", ()) or _by_mentions_not_recorded(reified):
        return None
    return reified

def _by_mentions_not_recorded(alias):
    return alias is _ByNotRecorded or any(
        _by_mentions_not_recorded(arg) for arg in getattr(alias, "__args__", ())
    )

def _by_generic_args(value, origin):
    # an explicit `A[int]()` records its specialization on the instance;
    # otherwise the class itself is the starting point and any pep 696 defaults
    # stand in for the arguments it was constructed with
    reified = _by_recorded_alias(value)
    found = _by_specialize(reified if reified is not None else type(value), origin)
    return [found] if found is not None else []

def _by_topped(t):
    # the `X` of a `Top[X]`, the type of every specialization `X` could be, or `None` for a type
    # that is no `Top`
    return t.__args__[0] if getattr(getattr(t, "__origin__", None), "__by_top__", False) else None

def _by_test_target(t):
    # what a value is tested against. an `Any` in a target fits every argument, so a value is a
    # `Top[X]` exactly where it is an `X`. that is so of a value alone: `L[int]` is an `L[Any]` as
    # an argument of an invariant parameter too, and is no `Top[L[Any]]` there
    t = _by_type_normal(t)
    topped = _by_topped(t)
    return t if topped is None else _by_type_normal(topped)

def _parametric_is(value, alias, variances):
    alias = _by_test_target(alias)
    origin = getattr(alias, "__origin__", alias)
    target_args = getattr(alias, "__args__", ())
    # what a class is an instance of says nothing of `type`'s argument: the class itself does
    if origin is type and target_args:
        return isinstance(value, type) and _by_is_sub(value, target_args[0])
    if not isinstance(value, origin):
        return False
    # a tuple's arguments are its elements, however many of them the target lists
    if origin is tuple and hasattr(alias, "__args__"):
        recorded = _by_recorded_alias(value)
        if recorded is None and _by_tuple_args(type(value)) == (None, True):
            return _by_tuple_value_is(value, alias)
        return _by_tuple_is_sub(recorded if recorded is not None else type(value), alias, None)
    # a `*Ts` takes a run of arguments of any length, so only a class without one has as many
    # arguments as it has parameters
    fixed = _by_variadic_index(origin) is None
    if fixed and len(target_args) != len(variances):
        return False
    # `Sequence[*]` is `Sequence[object]`, which every sequence is, whatever it recorded
    if fixed and all(map(_by_asks_nothing, target_args, variances)):
        return True
    # the base of a tuple is specialized with what its elements are, as a tuple's own target is
    if type(value) is tuple and variances == (1,):
        mapped = _by_specialize(tuple[_ByUnseen], origin)
        if mapped == (_ByUnseen,):
            return all(_by_cell_is(element, target_args[0]) for element in value)
    return any(
        _by_arguments_ok(origin, reified_args, target_args, variances)
        for reified_args in _by_generic_args(value, origin)
    )

def _by_asks_nothing(argument, variance):
    # whether every type argument fits `argument`, for a parameter that varies as `variance` says
    argument = _by_type_normal(argument)
    return (variance == 1 and argument is object) or (variance == 2 and _by_is_never(argument))

def _by_tuple_value_is(value, alias):
    # a tuple records no arguments, but its elements are there to ask
    elements = tuple((element, False) for element in value)
    return _by_parts_ok(elements, _by_tuple_parts(alias.__args__), _by_cell_is)

def _by_cell_is(value, cell):
    # `value is T`, for a reified `T`. the cell holds whatever the call supplied, and
    # `isinstance` refuses `None` and a subscripted class outright
    import typing
    cell = _by_test_target(cell)
    if cell is type(None):
        return value is None
    if _by_is_sentinel(cell):
        return value is cell
    if cell is typing.Any:
        return True
    if _by_is_never(cell):
        return False
    if isinstance(cell, _ByProjection):
        return _by_cell_is(value, cell.__by_projected__)
    if _by_union_args(cell) is not None:
        return any(_by_cell_is(value, arm) for arm in _by_union_args(cell))
    values = _by_literal_args(cell)
    if values is not None:
        return any(type(value) is type(member) and value == member for member in values)
    conjuncts = _by_intersection_args(cell)
    if conjuncts is not None:
        return all(_by_cell_is(value, conjunct) for conjunct in conjuncts)
    # a protocol `isinstance` can't be asked about is asked as the target in place is, of the
    # annotations of the value's class
    origin = getattr(cell, "__origin__", cell)
    if getattr(origin, "_is_protocol", False) and (
        hasattr(cell, "__args__") or not getattr(origin, "_is_runtime_protocol", False)
    ):
        attrs = _by_protocol_attrs(origin)
        if not all(hasattr(value, name) for name in attrs):
            return False
        try:
            return _by_protocol_is(value, _by_protocol_members(cell, attrs))
        except TypeError:
            # what no annotation says is left to the members being there
            return True
    if not hasattr(cell, "__args__"):
        try:
            return isinstance(value, cell)
        except TypeError:
            # a `NewType`, a `TypedDict` or a `LiteralString`: nothing about a value says it is one
            return False
    args = cell.__args__
    return _parametric_is(value, cell, _by_told_variance(cell.__origin__, len(args)))

def _parametric_is_lenient(value, alias, variances):
    # the checked-cast form: a value that records no reification has no
    # arguments to check, so the base class test is the whole guarantee. this is
    # what keeps `[1, 2] cast list[int]` legal while still rejecting a value
    # whose recorded arguments contradict the target
    alias = _by_test_target(alias)
    origin = getattr(alias, "__origin__", alias)
    if not isinstance(value, origin):
        return False
    if not _by_generic_args(value, origin):
        return True
    return _parametric_is(value, alias, variances)


# --- structural protocol tests ---------------------------------------------


_by_proto_missing = object()

def _by_member_annotation(klass, name):
    try:
        import typing
        hints = typing.get_type_hints(klass)
    except Exception:
        hints = None
    if hints is not None and name in hints:
        return hints[name]
    for base in klass.__mro__:
        annotations = base.__dict__.get("__annotations__", {})
        if name in annotations:
            return annotations[name]
    return _by_proto_missing

def _by_literal_members(values):
    return {(type(value), value) for value in values}

# a string a lowering writes into an f-string's replacement field below python 3.12 where no
# quote can hold it, as its code points: such a field holds neither a backslash nor the quote of
# an f-string around it, and one nested in f-strings of both quotes holds no quote at all
def _by_text(*points):
    return "".join(map(chr, points))

# a bytes literal, where `_by_text` writes a string: the same field holds no quote for it either
def _by_data(*values):
    return bytes(values)

# a literal type argument (`A[True]` specializes `T` to `Literal[True]`), spelled as a call so that
# it needs no import of its own. a string written below python 3.12 comes as its code points: it
# may be going into an f-string's replacement field, which can hold neither a backslash nor the
# f-string's own quote. the same literal is the same object, which `typing`'s own bounded cache
# doesn't promise
_by_literals = {}

def _by_lit(*values, text=None, data=None):
    if text is not None:
        values += ("".join(map(chr, text)),)
    if data is not None:
        values += (bytes(data),)
    key = tuple((type(value), value) for value in values)
    literal = _by_literals.get(key)
    if literal is None:
        import typing
        literal = _by_literals.setdefault(key, typing.Literal[values])
    return literal

def _by_literal_args(t):
    import typing
    return typing.get_args(t) if typing.get_origin(t) is typing.Literal else None

# --- subtyping between runtime types --------------------------------------
# what `_parametric_is` asks of each type argument: the checker's relation, over the objects
# the runtime holds. the variance of a class is the checker's as well, and the runtime learns it
# from `_by_variance`, which a transpiled class wears as a decorator. a class no transpiled
# module defines is told where one subscripts it, since nothing else names it
#
# a use-site projection is a fact about one type argument rather than about the class, so it is
# in the argument: `Box[out object]` is `Box[_by_out(object)]`, which is its own alias, the one
# `typing` caches, and no `Box[object]` can be mistaken for it. everything else the relation reads
# is already in the alias, a forwarded cell included: `Out[T]` evaluates to what `T` holds


def _by_variance_registry():
    # one per process, as the conformance registry is and for the same reason. weak, since a
    # class written in a function is a new class on each call
    import sys
    module = sys.modules.get("_by_variance_registry")
    if module is None:
        import weakref

        module = type(sys)("_by_variance_registry")
        module.table = weakref.WeakKeyDictionary()
        sys.modules["_by_variance_registry"] = module
    return module.table

def _by_variance(*codes):
    # one code per type parameter: 0 invariant, 1 covariant, 2 contravariant, 3 bivariant
    def told(cls):
        try:
            _by_variance_registry()[cls] = codes
        except Exception:
            # a decorator beneath this one may have replaced the class with what no weak
            # reference can hold, or its metaclass may refuse to hash it, and neither is for a
            # class statement to fail over
            pass
        return cls
    return told

# what a stub says of a class is in no object the runtime holds: `class str(Sequence[str])` is a `str`
# whose `__bases__` is `(object,)`. whatever writes the helpers for a program writes these for each
# class of a stub the program reads as a type, and each class those derive from, as one row each:
# the class, a default or `...` for each of its type parameters (`None` if it has none), the members
# it declares if the checker reads it as a protocol (`None` if not), its bases, what each parameter
# varies by (`None` if none does), and the signatures of the members a protocol may ask about, as
# `(name, ways)`. a `name` that is `None` in the stub has `ways` of `None`, and one it can't say more
# of has `()`. a row whose class ends in `()` holds the ways of calling the class instead
#
# a row is data, so that nothing is evaluated until a test asks, and each name is read as what it
# means in the module the stub describes. a class is `"module:qualified.name"`. a type is a class, an
# `int` for a type parameter of the row's class, `-1` for `Self`, `None`, a tuple of a class and its
# arguments, a tuple `("|", ...)` of a union's arms or `("=", ...)` of a literal's values. what can't
# be spelled is `"?"`, which names nothing
#
# each way of calling is `(required, params, rest, returned)`: how many of `params` must be given,
# the type of each positional parameter, that of a `*args` or `None`, and the type returned
def _by_told_registry():
    # one per process, as the conformance registry is and for the same reason. a row is pending
    # until the class it describes can be looked up, which a module imported lazily can't be yet
    import sys
    import _thread
    module = sys.modules.get("_by_told_registry")
    if module is None:
        module = type(sys)("_by_told_registry")
        module.pending = {}
        module.rows = {}
        module.constructors = {}
        module.lock = _thread.allocate_lock()
        sys.modules.setdefault("_by_told_registry", module)
        module = sys.modules["_by_told_registry"]
    return module

_by_told_rows = _by_told_registry()

# a class a stub has that nothing at runtime is: it is a subtype of nothing else
class _ByUnseen:
    pass

def _by_told(*rows):
    pending = _by_told_rows.pending
    for row in rows:
        pending[row[0]] = row

def _by_told_class(path):
    # the class `path` names, `None` if there is none yet, and `False` if there never will be: what
    # is there is no class, or a module that has finished loading doesn't have it. a module's
    # namespace is read rather than asked, since its `__getattr__` may do anything, and a module
    # imported lazily isn't made to load by a test of something else
    import sys
    module, _, qualified = path.partition(":")
    found = sys.modules.get(module)
    if found is None:
        return None
    try:
        for part in qualified.split("."):
            within = found
            found = object.__getattribute__(within, "__dict__").get(part, _by_absent)
            if found is _by_absent:
                if type(within).__name__ == "_LazyModule":
                    return None
                spec = object.__getattribute__(within, "__dict__").get("__spec__")
                return None if getattr(spec, "_initializing", False) else False
        if isinstance(found, type):
            return found
        # what `typing` calls a class of `collections.abc`
        origin = object.__getattribute__(found, "__origin__")
        return origin if isinstance(origin, type) else False
    except Exception:
        return False

def _by_told_settle():
    # a row waits for its class, and once that has been looked up it is done with
    registry = _by_told_rows
    if not registry.pending:
        return
    with registry.lock:
        for path, row in registry.pending.copy().items():
            ways = path.endswith("()")
            found = _by_told_class(path[:-2] if ways else path)
            if found is None:
                continue
            if found is not False:
                try:
                    (registry.constructors if ways else registry.rows)[found] = row
                except Exception:
                    # a metaclass that refuses to hash its class has nothing to be looked up by
                    pass
            # gone from here only once it can be found there, for a thread that takes an empty
            # table as settled
            registry.pending.pop(path, None)

def _by_told_row(klass):
    _by_told_settle()
    try:
        return _by_told_rows.rows.get(klass)
    except Exception:
        return None

def _by_told_defaults(row):
    # the arguments a class told about has when it is written with none, if they all have one
    params = row[1]
    if not params or any(param is Ellipsis for param in params):
        return None
    return tuple(_by_told_type(param, ()) for param in params)

def _by_told_type(part, args):
    # the type `part` stands for, with `args` for the parameters of the class it is about, and for
    # `Self` when it ends with one
    import typing
    from types import GenericAlias
    if part is None:
        return type(None)
    if part is Ellipsis:
        return Ellipsis
    if isinstance(part, int):
        return args[part]
    if isinstance(part, str):
        found = _by_told_class(part)
        return found if isinstance(found, type) else _ByUnseen
    head = part[0]
    if head == "=":
        return typing.Literal[part[1:]]
    arguments = tuple(_by_told_type(element, args) for element in part[1:])
    if head == "|":
        return typing.Union[arguments]
    found = _by_told_class(head)
    return GenericAlias(found, arguments) if isinstance(found, type) else _ByUnseen

def _by_told_ways(ways, args):
    # the ways of calling something told about, read as types: `None` for one that says too little
    # to read, as a parameter of a class written with no arguments does
    read = []
    for required, params, rest, returned in ways:
        try:
            read.append((
                required,
                tuple(_by_told_type(param, args) for param in params),
                None if rest is None else _by_told_type(rest, args),
                _by_told_type(returned, args),
            ))
        except IndexError:
            pass
    return read

def _by_signature_ways(function, constructs=None):
    # the ways of calling `function`, a method with a receiver or the constructor of what
    # `constructs` is, by its annotations. what no annotation says is `Any`, as it is to a checker
    import inspect, typing
    try:
        overloads = typing.get_overloads(function)
    except AttributeError:
        # below 3.11, or something written in c
        overloads = ()
    ways = []
    for way in overloads or (function,):
        try:
            hints = typing.get_type_hints(way)
        except Exception:
            hints = dict(getattr(way, "__annotations__", {}))
        try:
            parameters = list(inspect.signature(way).parameters.values())[1:]
        except (TypeError, ValueError):
            continue
        required, params, rest = 0, [], None
        for parameter in parameters:
            hint = hints.get(parameter.name, typing.Any)
            if parameter.kind in (parameter.POSITIONAL_ONLY, parameter.POSITIONAL_OR_KEYWORD):
                params.append(hint)
                if parameter.default is parameter.empty:
                    required = len(params)
            elif parameter.kind == parameter.VAR_POSITIONAL:
                rest = hint
            elif parameter.kind == parameter.KEYWORD_ONLY and parameter.default is parameter.empty:
                # a call with positional arguments alone isn't one of these
                break
        else:
            ways.append((
                required,
                tuple(params),
                rest,
                hints.get("return", typing.Any) if constructs is None else constructs,
            ))
    return ways

def _by_told_variance(origin, count):
    # the code of each of `count` type arguments of `origin`. the checker told the runtime or
    # it did not: what a class that was never told answers is what its parameters declare,
    # which for a class no transpiled module wrote is `TypeVar(covariant=True)` read back, and
    # for a pep 695 parameter of one, whose variance only a checker can infer, is invariant
    try:
        codes = _by_variance_registry().get(origin)
    except Exception:
        codes = None
    if codes is None:
        row = _by_told_row(origin)
        codes = None if row is None else row[4]
    params = _by_type_params(origin)
    if codes is None and row is not None and row[1]:
        codes = (0,) * len(row[1])
    if codes is None:
        codes = tuple(
            1 if getattr(param, "__covariant__", False)
            else 2 if getattr(param, "__contravariant__", False)
            else 0
            for param in params
        )
    if len(codes) == count:
        return codes
    # a `*Ts` stands for the run of arguments it absorbs, each varying as it does
    import typing
    variadic = getattr(typing, "TypeVarTuple", ())
    for index, param in enumerate(params):
        if isinstance(param, variadic) and len(codes) == len(params) and len(params) <= count + 1:
            return codes[:index] + codes[index:index + 1] * (count - len(params) + 1) + codes[index + 1:]
    return (0,) * count

# what `out T` and `in T` are at runtime, as a type argument
class _ByProjection(type):
    types = {}

    def __call__(cls, *args, **kwargs):
        return cls.__by_projected__(*args, **kwargs)




def _by_project(variance, inner):
    # memoized as `_by_lit` is, so the same projection is the same type argument and `typing`
    # hands back the same alias for it
    key = (variance, inner, getattr(inner, "__by_module__", None))
    try:
        projection = _ByProjection.types.get(key)
    except TypeError:
        # what a metadata wrapper holds need not hash, and the type it wraps is what is projected
        key = (variance, _by_type_normal(inner), getattr(inner, "__by_module__", None))
        projection = _ByProjection.types.get(key)
    if projection is None:
        # how a projection pickles, told `copyreg` as one is made rather than as the runtime is
        # imported: the program's modules are the first to import a module of the standard
        # library's, which the project can have one of its own of
        __import__("copyreg").pickle(
            _ByProjection,
            lambda projection: (
                _by_project,
                (projection.__by_variance__, projection.__by_projected__),
            ),
        )
        written = inner.__qualname__ if isinstance(inner, type) else repr(inner)
        keyword = {1: "out", 2: "in"}[variance]
        projection = _ByProjection(
            f"{keyword} {written}",
            (),
            {"__by_variance__": variance, "__by_projected__": inner, "__module__": "builtins"},
        )
        projection = _ByProjection.types.setdefault(key, projection)
    return projection

def _by_out(inner):
    return _by_project(1, inner)

def _by_in(inner):
    return _by_project(2, inner)

# a forward reference is a string, and nothing in `"F"` says whose `F` it is. this one does, and is
# otherwise the same string, in whatever `typing` makes of it, so that what reads the alias it is
# in reads what the same alias holds where it says nothing. a name a function binds comes with what
# reads it from there, since no module has it
class _ByForwardName(str):
    def __new__(cls, name, module=None, readers=None):
        self = super().__new__(cls, name)
        self.__by_module__ = module
        self.__by_readers__ = readers
        return self

    # what a function's local name reads can't outlive the call, and pickling is what it would be for
    def __reduce__(self):
        return (_ByForwardName, (str(self), self.__by_module__))

def _by_forward_ref_reduce(ref):
    # python compiles a forward reference as it makes it, and can't pickle what that made
    import typing
    return (typing.ForwardRef, (ref.__forward_arg__,), None)

def _by_forward(specialization, module, /, **readers):
    # a specialization whose type arguments python evaluates before what they name is bound,
    # which a test reads once it is
    import copyreg
    import typing
    copyreg.pickle(typing.ForwardRef, _by_forward_ref_reduce)
    return _by_bound_forward(specialization, module, readers)

def _by_forward_value(ref):
    # what a forward reference names now, or `_by_absent` if that can't be read yet, or can't be
    # read at all
    import sys
    import typing
    name = ref.__forward_arg__ if isinstance(ref, typing.ForwardRef) else ref
    module = sys.modules.get(
        getattr(name, "__by_module__", None) or getattr(ref, "__forward_module__", None)
    )
    if module is None:
        return _by_absent
    readers = getattr(name, "__by_readers__", None)
    local = {}
    for bound, reader in (readers or {}).items():
        try:
            local[bound] = reader()
        except NameError:
            return _by_absent
    try:
        return eval(str(name), vars(module), local)
    except Exception:
        return _by_absent

def _by_type_normal(t, keep_top=False):
    # what a type stands for once what only spells it is gone: an alias, a metadata wrapper, the
    # `None` that means `NoneType`, a forward reference, a reified class's specialization. each
    # step strictly opens one, so the bound only stops an alias that is its own value.
    # `list[*]` is every list, which is what the `list[Any]` of its `Top[list[Any]]` says of a
    # value. only as the subtype does it differ, and `keep_top` asks for it as it is
    import typing
    for _ in range(64):
        if t is None:
            return type(None)
        if isinstance(t, (str, typing.ForwardRef)):
            named = _by_forward_value(t)
            if named is _by_absent:
                return t
            t = named
            continue
        origin = getattr(t, "__origin__", None)
        if hasattr(t, "__metadata__"):
            t = origin
        elif hasattr(origin, "__value__"):
            t = _by_subst(origin.__value__, dict(zip(origin.__type_params__, t.__args__)))
        elif hasattr(t, "__value__"):
            t = t.__value__
        elif _by_alias(t) is not t:
            t = _by_alias(t)
        elif not keep_top and getattr(origin, "__by_top__", False):
            # asked of the class rather than by identity, as `_by_intersection_args` asks
            t = t.__args__[0]
        else:
            return t
    return t

# an argument that could be any type, and which one is not known: what each `Any` of a
# `Top[list[Any]]` is where the top is the subtype. nothing but a gradual type fits it, and it
# fits only what every type does
class _by_some: ...

def _by_opened(t):
    # the subtype `t` with a `Top` around it opened, each `Any` in it a `_by_some`
    if not getattr(getattr(t, "__origin__", None), "__by_top__", False):
        return t
    import typing
    from types import GenericAlias
    inner = _by_subst(_by_type_normal(t), {typing.Any: _by_some})
    origin = getattr(inner, "__origin__", None)
    args = getattr(inner, "__args__", ())
    if origin is tuple or not any(arg is Ellipsis for arg in args):
        return inner
    # a parameter list of `...` is any parameter list. a tuple's `...` is its run
    return GenericAlias(origin, tuple(_by_some if arg is Ellipsis else arg for arg in args))

def _by_intersection_args(t):
    # asked of the class rather than by identity: a module with nowhere to import this file from
    # has its own copy of it
    origin = getattr(t, "__origin__", None)
    return t.__args__ if getattr(origin, "__by_intersection__", False) else None

def _by_union_args(t):
    import types
    import typing
    if isinstance(t, getattr(types, "UnionType", ())) or typing.get_origin(t) is typing.Union:
        return t.__args__
    return None

def _by_is_sentinel(t):
    # a PEP 661 sentinel, the builtin's or the `typing_extensions` one, is the one value of the
    # type it names. a module that made the latter has loaded `typing_extensions`
    import builtins
    import sys
    classes = tuple(
        c
        for c in (
            getattr(builtins, "sentinel", None),
            getattr(sys.modules.get("typing_extensions"), "Sentinel", None),
        )
        if isinstance(c, type)
    )
    return isinstance(t, classes)

def _by_is_never(t):
    import typing
    return t is typing.NoReturn or t is getattr(typing, "Never", typing.NoReturn)

def _by_finite_members(t):
    # the values a class holds, where it is the same type as the union of their literal types
    import enum
    if t is bool:
        return (True, False)
    if isinstance(t, type) and issubclass(t, enum.Enum):
        return tuple(t)
    return None

def _by_int_range_ends(t):
    # the `(start, stop)` of a range, asked of its metaclass rather than by identity: a module with
    # nowhere to import this file from has its own copy of it
    return (t.start, t.stop) if getattr(type(t), "__by_int_range__", False) else None

def _by_int_range_is_sub(start, stop, b, seen):
    # whether the exact ints from `start` up to `stop` are all in `b`: they are where an exact int
    # is, and otherwise the ranges and int literals among the arms of `b` cover them between them
    if _by_is_sub(int, b, seen):
        return True
    covers = []
    for arm in _by_union_args(b) or (b,):
        arm = _by_type_normal(arm)
        ends = _by_int_range_ends(arm)
        values = _by_literal_args(arm)
        if ends is not None:
            covers.append(ends)
        elif values is not None:
            covers.extend((value, value + 1) for value in values if type(value) is int)
    # an open start sorts first, as it lies below every int
    covers.sort(key=lambda ends: (ends[0] is not None, ends[0] or 0))
    # the least value not covered yet, which is `None` while nothing below every int is
    at = start
    for lower, upper in covers:
        if stop is not None and at is not None and at >= stop:
            return True
        if lower is not None and (at is None or lower > at):
            return False
        if upper is None:
            return True
        at = upper if at is None else max(at, upper)
    return stop is not None and at is not None and at >= stop

def _by_value_is_sub(value, b, seen):
    import typing
    arms = _by_union_args(b)
    if arms is not None:
        return any(_by_value_is_sub(value, _by_type_normal(arm), seen) for arm in arms)
    if _by_int_range_ends(b) is not None:
        return isinstance(value, b)
    values = _by_literal_args(b)
    if values is not None:
        return (type(value), value) in _by_literal_members(values)
    if b is getattr(typing, "LiteralString", _by_absent):
        return type(value) is str
    return _by_is_sub(type(value), b, seen)

def _by_is_typed_dict(klass):
    import typing
    return getattr(typing, "is_typeddict", lambda _: False)(klass)

def _by_has_ancestor(klass, target, depth=0):
    # whether `target` is among the classes `klass` derives from, as the checker reads them. a
    # class told about has the bases its stub says. a `TypedDict` is a `Mapping[str, object]`,
    # whatever the runtime's mro says
    if klass is target:
        return True
    if depth > 32:
        return False
    row = _by_told_row(klass)
    if row is not None:
        bases = [_by_told_class(base if isinstance(base, str) else base[0]) for base in row[3]]
    elif _by_is_typed_dict(klass):
        from collections.abc import Mapping
        bases = [
            base
            for base in getattr(klass, "__orig_bases__", ())
            if _by_is_typed_dict(base)
        ] + [Mapping]
    else:
        bases = klass.__bases__
    return any(
        isinstance(base, type) and _by_has_ancestor(base, target, depth + 1)
        for base in bases
    )

def _by_told_member_ways(row, alias, args, name):
    # how a member a stub declares is called: `_by_absent` if the row doesn't say
    for member, ways in row[5]:
        if member == name:
            if ways is None:
                return None
            if not args:
                args = _by_told_defaults(row) or ()
            return _by_told_ways(ways, (*args, alias))
    return _by_absent

def _by_member_ways(alias, name):
    # how a member of `alias` is called: its ways, `()` if what it is can't be said, and `None` if
    # it has no such member or the stub says it is `None`
    klass = getattr(alias, "__origin__", alias)
    args = getattr(alias, "__args__", ())
    # the arguments of a tuple are its elements, and its parameter is any of them
    if klass is tuple and hasattr(alias, "__args__"):
        args = (_by_tuple_element(args),)
    row = _by_told_row(klass)
    if row is not None:
        told = _by_told_member_ways(row, alias, args, name)
        if told is not _by_absent:
            return told
    # what an instance has, which a metaclass's members aren't
    owner = next((base for base in klass.__mro__ if name in base.__dict__), None)
    if owner is None or owner.__dict__[name] is None:
        return None
    # what `object` gives every class says nothing of this one
    if row is not None or owner is object:
        return ()
    owned = _by_told_row(owner)
    if owned is not None:
        told = _by_told_member_ways(owned, alias, _by_specialize(alias, owner) or (), name)
        return () if told is _by_absent else told
    function = owner.__dict__[name]
    ways = _by_signature_ways(getattr(function, "__func__", function))
    mapping = _by_param_mapping(_by_type_params(klass), args)
    if not mapping:
        return ways
    return [
        (required, tuple(_by_subst(p, mapping) for p in params), None if rest is None else _by_subst(rest, mapping), _by_subst(returned, mapping))
        for required, params, rest, returned in ways
    ]

def _by_way_fits(way, params, returned, seen):
    # whether calling `way` can stand for a call taking `params` and returning `returned`, with
    # `params` of `Ellipsis` for one that takes anything
    required, way_params, rest, way_returned = way
    if not _by_is_sub(way_returned, returned, seen):
        return False
    if params is Ellipsis:
        return True
    if len(params) < required or (rest is None and len(params) > len(way_params)):
        return False
    return all(
        _by_is_sub(param, way_params[index] if index < len(way_params) else rest, seen)
        for index, param in enumerate(params)
    )

def _by_told_protocol_is(a, b, attrs, seen):
    # whether `a` has the members a protocol of a stub declares, of the types the stub says
    for name in attrs:
        have = _by_member_ways(a, name)
        if have is None:
            return False
        for required, params, rest, returned in _by_member_ways(b, name) or ():
            if have and not any(_by_way_fits(way, params, returned, seen) for way in have):
                return False
    return True

def _by_protocol_attrs(klass):
    # the members `klass` declares if the checker reads it as a protocol, which a class of the
    # standard library may be only in its stub, and `None` if it doesn't
    row = _by_told_row(klass)
    if row is not None:
        return None if row[2] is None else frozenset(row[2])
    if not getattr(klass, "_is_protocol", False):
        return None
    own = klass.__dict__.get("__by_protocol_attrs__")
    if own is not None:
        return own
    attrs = getattr(klass, "__protocol_attrs__", None)
    if attrs is None:
        import typing
        attrs = typing._get_protocol_attrs(klass)
    return frozenset(attrs)

def _by_protocol_members(protocol, attrs):
    # `attrs`, in the form `_by_protocol_is` reads, as far as the annotations of `protocol` say what
    # each is: a parameter is contravariant and a return covariant, and a data member is invariant
    # unless it is read-only
    import inspect, typing
    klass = getattr(protocol, "__origin__", protocol)
    mapping = _by_param_mapping(_by_type_params(klass), getattr(protocol, "__args__", ()))
    expected = lambda hint: _by_subst(hint, mapping) if mapping else hint
    members = []
    for name in attrs:
        member = getattr(klass, name, None)
        if isinstance(member, property):
            member = member.fget
            try:
                hints = typing.get_type_hints(member)
            except Exception:
                continue
            if "return" in hints:
                members.append(("attr", name, expected(hints["return"]), 1))
        elif callable(member):
            try:
                hints = typing.get_type_hints(member)
                parameters = list(inspect.signature(member).parameters.values())[1:]
            except Exception:
                continue
            if all(p.name in hints for p in parameters) and "return" in hints:
                members.append((
                    "method",
                    name,
                    [(expected(hints[p.name]), 2) for p in parameters],
                    (expected(hints["return"]), 1),
                ))
        else:
            annotation = _by_member_annotation(klass, name)
            if annotation is not _by_proto_missing:
                members.append(("attr", name, expected(annotation), 0))
    return members

def _by_class_has_members(a, b, attrs):
    # whether the class `a` has the members `attrs` of the protocol `b`, of the types they are
    # where each says what that is
    if not all(
        getattr(a, name, None) is not None
        or _by_member_annotation(a, name) is not _by_proto_missing
        for name in attrs
    ):
        return False
    # a class of a stub has no annotations to compare, and what none says is left to the member
    # being there
    import typing
    def annotated(member):
        found = getattr(a, member[1], None)
        try:
            return callable(found) and bool(typing.get_type_hints(found)) if member[0] == "method" \
                else _by_member_annotation(a, member[1]) is not _by_proto_missing
        except Exception:
            return False
    members = [member for member in _by_protocol_members(b, attrs) if annotated(member)]
    try:
        return _by_protocol_class_is(a, members, hasattr)
    except TypeError:
        return True

def _by_class_is_sub(a, b):
    # a class relates to another through the bases the checker reads, and to a protocol through
    # its members. being registered with an abc is something the runtime says and the checker
    # doesn't, so a class with no `__subclasshook__` of its own only has what derives from it
    if _by_has_ancestor(a, b):
        return True
    attrs = _by_protocol_attrs(b)
    if attrs is None and (_by_told_row(b) is not None or "__subclasshook__" not in b.__dict__):
        return False
    # a protocol has the members it declares, and not whatever every object has
    declared = _by_protocol_attrs(a)
    if declared is not None:
        return attrs is not None and attrs <= declared
    if attrs is None:
        try:
            return issubclass(a, b)
        except TypeError:
            return False
    try:
        if not issubclass(a, b):
            return False
    except TypeError:
        # a protocol that isn't runtime checkable, or one with data members
        pass
    if _by_told_row(b) is not None:
        return _by_told_protocol_is(a, b, attrs, None)
    return _by_class_has_members(a, b, attrs)

def _by_tuple_parts(args):
    # a tuple's elements in order, each with whether it is an unbounded run of that element
    if args == ((),):
        return ()
    if len(args) == 2 and args[1] is Ellipsis:
        return ((args[0], True),)
    parts = []
    for element in args:
        unpacked = _by_unpacked(element)
        if getattr(unpacked, "__origin__", None) is tuple:
            parts.extend(_by_tuple_parts(unpacked.__args__))
        else:
            parts.append((element, False))
    return tuple(parts)

def _by_tuple_args(a):
    # the arguments a tuple type lists, and whether it lists them at all: only `tuple` itself
    # says nothing, and it is a tuple of any length of anything. a class the runtime can't map is `None`
    origin = getattr(a, "__origin__", a)
    if origin is tuple:
        return getattr(a, "__args__", None), True
    fields = getattr(origin, "_fields", None)
    if fields is not None:
        import typing
        try:
            hints = typing.get_type_hints(origin)
            mapping = dict(zip(_by_type_params(origin), getattr(a, "__args__", ())))
            return tuple(_by_subst(hints[field], mapping) for field in fields), True
        except (KeyError, NameError, TypeError):
            return None, False
    args = _by_specialize(a, tuple)
    return args, args is not None

def _by_elements_ok(actual, expected, is_sub):
    # whether a list of elements, either of which may hold unbounded runs, fits another
    return _by_parts_ok(_by_tuple_parts(actual), _by_tuple_parts(expected), is_sub)

def _by_parts_ok(actual, expected, is_sub):
    # whether every list of elements that `actual`'s parts stand for is one `expected`'s do.
    # what has been read of `actual` can have reached several places in `expected`, as a run may
    # end before any element it takes
    fits = {}

    def takes(index, place):
        key = index, place
        if key not in fits:
            fits[key] = is_sub(actual[index][0], expected[place][0])
        return fits[key]

    def skipping_runs(places):
        reached = set()
        for place in places:
            reached.add(place)
            while place < len(expected) and expected[place][1]:
                place += 1
                reached.add(place)
        return frozenset(reached)

    start = 0, skipping_runs((0,))
    seen, pending = {start}, [start]
    while pending:
        index, places = pending.pop()
        if index == len(actual):
            if len(expected) not in places:
                return False
            continue
        after = skipping_runs(
            place if expected[place][1] else place + 1
            for place in places
            if place < len(expected) and takes(index, place)
        )
        # a run may have no more elements, or one more of them
        states = ((index + 1, places), (index, after)) if actual[index][1] else ((index + 1, after),)
        for state in states:
            if state not in seen:
                seen.add(state)
                pending.append(state)
    return True

def _by_tuple_is_sub(a, b, seen):
    origin = getattr(a, "__origin__", a)
    if not (isinstance(origin, type) and issubclass(origin, tuple)):
        return False
    a_args, known = _by_tuple_args(a)
    if not known:
        return False
    if a_args is None:
        if origin is not tuple:
            return False
        a_args = (_by_some, Ellipsis)
    return _by_elements_ok(a_args, b.__args__, lambda x, y: _by_is_sub(x, y, seen))

def _by_callable_is_sub(a, b, seen):
    from collections.abc import Callable
    if getattr(a, "__origin__", a) is not Callable:
        return False
    # `Callable` on its own is `(...) -> object`
    a_args = getattr(a, "__args__", (_by_some, object))
    a_params, a_return = a_args[:-1], a_args[-1]
    b_params, b_return = b.__args__[:-1], b.__args__[-1]
    if not _by_is_sub(a_return, b_return, seen):
        return False
    # nothing says how a `(...) -> R` is called, so it has no parameters to give another
    if a_params == (_by_some,):
        return b_params == (Ellipsis,)
    if a_params == (Ellipsis,) or b_params == (Ellipsis,):
        return True
    return len(a_params) == len(b_params) and all(
        _by_is_sub(y, x, seen) for x, y in zip(a_params, b_params)
    )

def _by_class_call_is_sub(a, b, seen):
    # what calling a class is, is its constructor: as its annotations say, or as a stub says for a
    # class with no annotations to read. `type` and `type[object]` could be any class, and the
    # checker reads calling one as it would calling something it knows nothing of
    args = getattr(a, "__args__", ())
    target = _by_type_normal(args[0]) if args else object
    if target is object:
        return True
    arms = _by_union_args(target)
    if arms is not None:
        return all(_by_class_call_is_sub(type[arm], b, seen) for arm in arms)
    klass = getattr(target, "__origin__", target)
    if not isinstance(klass, type):
        return False
    b_params, b_return = b.__args__[:-1], b.__args__[-1]
    params = Ellipsis if b_params == (Ellipsis,) else b_params
    return any(_by_way_fits(way, params, b_return, seen) for way in _by_constructor_ways(klass, target))

def _by_constructor_ways(klass, target):
    # the ways of calling `klass`, `target` being what it is specialized to
    import typing
    _by_told_settle()
    args = getattr(target, "__args__", ())
    try:
        told = _by_told_rows.constructors.get(klass)
    except Exception:
        told = None
    if told is not None:
        row = _by_told_row(klass)
        if not args and row is not None:
            args = _by_told_defaults(row) or ()
        return _by_told_ways(told[1], (*args, target))
    function = klass.__init__ if klass.__init__ is not object.__init__ else klass.__new__
    if function is object.__new__:
        return [(0, (), None, target)]
    ways = _by_signature_ways(function, target)
    # a parameter nothing specialized is what any call can solve it to
    params = _by_type_params(klass)
    mapping = _by_param_mapping(params, args)
    for param in params:
        mapping.setdefault(param, typing.Any)
    return [
        (required, tuple(_by_subst(p, mapping) for p in way_params), None if rest is None else _by_subst(rest, mapping), returned)
        for required, way_params, rest, returned in ways
    ]

def _by_is_sub(a, b, seen=None):
    # whether `a` is a subtype of `b`. this has the checker's answer wherever the runtime holds
    # what the checker read, and says no where it doesn't: a test has to earn its `True`
    if seen is None:
        try:
            return _by_is_sub(a, b, ())
        except RecursionError:
            # nesting no stack can hold, or an alias that grows each time it is opened
            return False
    import typing
    a = _by_opened(_by_type_normal(a, keep_top=True))
    b = _by_type_normal(b)
    # a parameter list of `...` is to a parameter list as `Any` is to a type
    gradual = (typing.Any, Ellipsis)
    if any(a is unchecked or b is unchecked for unchecked in gradual) or _by_is_never(a):
        return True
    if b is _by_some:
        return False
    if a is b or b is object:
        return True
    if _by_is_never(b):
        return False
    # the parameter list of a `ParamSpec`, where `...` is any list as `Any` is any type
    if a is Ellipsis or b is Ellipsis:
        return True
    topped = _by_topped(b)
    if topped is not None:
        a_topped = _by_topped(a)
        return a_topped == topped if a_topped is not None else _by_is_sub(a, topped, seen)
    # coming back to a pair still being answered means a recursive alias has been followed
    # all the way round with nothing saying no
    pair = (id(a), id(b))
    if pair in seen:
        return True
    seen += (pair,)
    arms = _by_union_args(a)
    if arms is not None:
        return all(_by_is_sub(arm, b, seen) for arm in arms)
    conjuncts = _by_intersection_args(b)
    if conjuncts is not None:
        return all(_by_is_sub(a, conjunct, seen) for conjunct in conjuncts)
    values = _by_literal_args(a)
    if values is not None:
        return all(_by_value_is_sub(value, b, seen) for value in values)
    conjuncts = _by_intersection_args(a)
    if conjuncts is not None:
        return any(_by_is_sub(conjunct, b, seen) for conjunct in conjuncts)
    ends = _by_int_range_ends(a)
    if ends is not None:
        return _by_int_range_is_sub(*ends, b, seen)
    if a is getattr(typing, "LiteralString", _by_absent):
        return _by_is_sub(str, b, seen)
    arms = _by_union_args(b)
    if arms is not None and any(_by_is_sub(a, arm, seen) for arm in arms):
        return True
    if arms is not None or _by_literal_args(b) is not None:
        members = _by_finite_members(a)
        return members is not None and all(_by_value_is_sub(value, b, seen) for value in members)
    supertype = getattr(a, "__supertype__", None)
    if supertype is not None:
        return _by_is_sub(supertype, b, seen)
    a_origin = getattr(a, "__origin__", a)
    b_origin = getattr(b, "__origin__", b)
    if not (isinstance(a_origin, type) and isinstance(b_origin, type)):
        return a == b
    if not hasattr(b, "__args__"):
        return _by_class_is_sub(a_origin, b_origin)
    from collections.abc import Callable
    if b_origin is tuple:
        return _by_tuple_is_sub(a, b, seen)
    if b_origin is Callable:
        if a_origin is type:
            return _by_class_call_is_sub(a, b, seen)
        return _by_callable_is_sub(a, b, seen)
    if b_origin is type:
        # `type` is covariant for the language rather than for any parameter it declares, and
        # says nothing of its own when it is written with no argument
        if a_origin is not type:
            return False
        a_class = a.__args__[0] if hasattr(a, "__args__") else object
        return _by_is_sub(a_class, b.__args__[0], seen)
    mapped = _by_specialize(a, b_origin)
    args = b.__args__
    if mapped is None:
        if _by_is_bare_generic(a, a_origin) and _by_class_is_sub(a_origin, b_origin):
            # `list` on its own is `list[*]`, so what it holds could be anything
            unknown = (_by_some,) * len(args)
            return _by_arguments_ok(b_origin, unknown, args, _by_told_variance(b_origin, len(args)), seen)
        attrs = _by_protocol_attrs(b_origin)
        if attrs is None:
            return False
        if _by_told_row(b_origin) is not None:
            return _by_told_protocol_is(a, b, attrs, seen)
        return _by_class_has_members(a_origin, b, attrs)
    if _by_arguments_ok(b_origin, mapped, args, _by_told_variance(b_origin, len(args)), seen):
        return True
    # a class that derives from a protocol is one by its members as well, and a member needn't
    # mention the parameter
    attrs = _by_protocol_attrs(b_origin)
    return attrs is not None and _by_told_row(b_origin) is not None and _by_told_protocol_is(a, b, attrs, seen)

def _by_arguments_ok(origin, actual, expected, codes, seen=None):
    # whether the type arguments `actual` fit `expected`, as the parameters of `origin` vary, a
    # code each for `expected`. a `*Ts` takes the run the other parameters leave, and either
    # side may leave that open
    params = _by_type_params(origin)
    # `typing` spells a run as the arguments it is (`V[int, str]`), so a run of other than one
    # argument is told apart from a parameter each by its length alone
    if (
        not any(_by_unpacked(argument) is not None for argument in (*actual, *expected))
        and len(actual) == len(expected) == len(codes)
    ):
        return all(
            _by_variance_ok(x, y, code, seen) for x, y, code in zip(actual, expected, codes)
        )
    index = _by_variadic_index(origin)
    if index is None:
        return False
    declared = _by_told_variance(origin, len(params))
    after = len(params) - index - 1
    if min(len(actual), len(expected)) < index + after:
        return False
    ends = (
        all(_by_variance_ok(x, y, code, seen) for x, y, code in zip(actual[:index], expected[:index], declared))
        and all(
            _by_variance_ok(x, y, code, seen)
            for x, y, code in zip(actual[len(actual) - after:], expected[len(expected) - after:], declared[index + 1:])
        )
    )
    return ends and _by_elements_ok(
        actual[index:len(actual) - after],
        expected[index:len(expected) - after],
        lambda x, y: _by_variance_ok(x, y, declared[index], seen),
    )

def _by_is_bare_generic(a, origin):
    # a generic class with no arguments has any at all. a class that only inherits from a
    # generic one has whatever its stub fixes them to, which the runtime can't see
    if hasattr(a, "__args__"):
        return False
    # a stub says which of the two a class is: `collections.abc.Sequence` inherits what makes it
    # subscriptable, and has a parameter of its own
    row = _by_told_row(origin)
    if row is not None:
        return bool(row[1])
    own = origin.__dict__
    return "__class_getitem__" in own or bool(own.get("__parameters__") or own.get("__type_params__"))

def _by_projected_variance(declared, source, target):
    # how an argument relates once each side's projection has had its say, `None` for not at
    # all. a declared variance already covers anything a projection could say
    if declared != 0:
        return declared
    if target is None:
        return 0 if source is None else None
    return target if source is None or source == target else None

def _by_variance_ok(actual, expected, variance, seen=None):
    # 0 invariant, 1 covariant (actual <: expected), 2 contravariant (expected <: actual),
    # 3 bivariant (any)
    # a `list[*]` stays one, as which side of the relation it is on is not settled yet
    actual, expected = _by_type_normal(actual, keep_top=True), _by_type_normal(expected, keep_top=True)
    source = target = None
    if isinstance(actual, _ByProjection):
        source, actual = actual.__by_variance__, actual.__by_projected__
    if isinstance(expected, _ByProjection):
        target, expected = expected.__by_variance__, expected.__by_projected__
    variance = _by_projected_variance(variance, source, target)
    if variance is None:
        return False
    if variance == 3:
        return True
    if variance == 1:
        return _by_is_sub(actual, expected, seen)
    if variance == 2:
        return _by_is_sub(expected, actual, seen)
    return _by_is_sub(actual, expected, seen) and _by_is_sub(expected, actual, seen)

def _by_method_matches(klass, name, params, ret):
    method = getattr(klass, name, None)
    if not callable(method):
        return False
    import inspect, typing
    try:
        signature = inspect.signature(method)
        hints = typing.get_type_hints(method)
    except Exception:
        return False
    import sys

    # a marker is the object its module binds under the name it carries. no attribute
    # of its own says so — a class of the program's may define any of them — and a
    # value is read without assuming it has any of them
    def marker_source(value):
        try:
            module = sys.modules.get(value.__module__)
            if module is None or getattr(module, value._by_name) is not value:
                return False, None
            return True, value._by_source
        except Exception:
            return False, None

    # a required parameter after a default carries a marker in place of a default
    def has_default(p):
        if p.default is inspect.Parameter.empty:
            return False
        marker, source = marker_source(p.default)
        return not (marker and source is None)

    positional = [
        p for p in signature.parameters.values()
        if p.kind in (inspect.Parameter.POSITIONAL_ONLY, inspect.Parameter.POSITIONAL_OR_KEYWORD)
    ]
    # drop the receiver (`self` / `cls`) an unbound method still carries
    positional = positional[1:]
    if len(positional) < len(params):
        return False
    # extra positional parameters the protocol doesn't supply must be optional,
    # else a caller matching the protocol would fail to provide them
    for p in positional[len(params):]:
        if not has_default(p):
            return False
    # likewise any required keyword-only parameter would break a protocol call
    for p in signature.parameters.values():
        if p.kind == inspect.Parameter.KEYWORD_ONLY and p.default is inspect.Parameter.empty:
            return False
    for (expected, variance), p in zip(params, positional):
        if p.name in hints:
            actual = hints[p.name]
        elif not has_default(p):
            return False
        elif marker_source(p.default)[0]:
            if variance == 3:
                continue
            # the default is evaluated per call, so the signature holds a marker
            # and nothing at runtime records the type the checker read off the
            # default. the marker's own type would answer for it, wrongly
            raise TypeError(
                "cannot check `" + klass.__qualname__ + "." + name + "` against a "
                + "parameterized protocol: parameter `" + p.name + "` has no "
                + "annotation, and its default is evaluated per call, so nothing "
                + "records its type at runtime. annotate it"
            )
        else:
            # a reified default gives the parameter's inferred type at runtime
            actual = type(p.default)
        if not _by_variance_ok(actual, expected, variance):
            return False
    if ret is not None:
        expected, variance = ret
        if "return" not in hints or not _by_variance_ok(hints["return"], expected, variance):
            return False
    return True

# a parametric test against a *protocol* target
# (`value is A[int]`). a protocol's instances never record which
# specialization they satisfy, so `__orig_class__` can't answer it — but
# basedpython reifies annotations, so the value's class is checked
# structurally: each protocol member's reified annotation must match the
# member's specialized type. `members` is a list of kind-tagged tuples:
#
# - `("attr", name, expected_type, variance)` — a data member, checked against
#   the value class's annotation for `name`
# - `("method", name, [(type, variance), …], return_or_None)` — a method
#   member, whose parameters (contravariant) and return (covariant) are checked
#   against the value method's reified parameter/return annotations; a
#   parameter with no annotation but a default falls back to `type(default)`
#
# `variance` is a code the transpiler picks per argument (0 invariant → equality, 1
# covariant → subtype, 2 contravariant → supertype, 3 bivariant → any).
# annotations are read with `typing.get_type_hints` (resolving string
# annotations and inherited members), falling back to a raw `__mro__` walk
def _by_protocol_is(value, members):
    return _by_protocol_class_is(type(value), members, lambda _, name: hasattr(value, name))

def _by_protocol_class_is(klass, members, has):
    for member in members:
        kind = member[0]
        if kind == "attr":
            _, name, expected, variance = member
            actual = _by_member_annotation(klass, name)
            if actual is _by_proto_missing:
                # the member is *there*, it just carries no annotation any
                # runtime can read — python records nothing for a `self.a: int`
                # written inside `__init__`. answering `False` would contradict
                # the checker, which accepts that class as satisfying the
                # protocol, so refuse to answer rather than answer wrongly
                if has(klass, name):
                    raise TypeError(
                        "cannot check `" + klass.__qualname__ + "." + name
                        + "` against a parameterized protocol: its type is declared "
                        + "inside a method, and only a class-level annotation "
                        + "survives to runtime. declare it in the class body"
                    )
                return False
            if not _by_variance_ok(actual, expected, variance):
                return False
        else:
            _, name, params, ret = member
            if not _by_method_matches(klass, name, params, ret):
                return False
    return True


# --- template literal types ------------------------------------------------


# matches a value against a template literal type — a pattern such as
# `f"a{int}b"`, whose type is the set of strings it can produce
#
# the regular expression comes from the checker, which builds it from the same
# reading of the pattern's holes that decides the static answer, so the test
# accepts exactly the strings the type contains. a non-`str` value is not one
# of them
def _by_pattern_is(value, pattern):
    import re

    return isinstance(value, str) and re.fullmatch(pattern, value) is not None


# --- deep soundness checks -------------------------------------------------
# a specialized target validates its base class always, and its reified type
# arguments when the value carries them (`__orig_class__`, stamped by `A[int](…)`).
# a value with no reification passes the argument check — its parameters are not
# available to check, leaving the base `isinstance` as the guarantee


def _soundness_parametric(_v, _alias, _variances):
    _alias = _by_alias(_alias)
    _origin = getattr(_alias, "__origin__", _alias)
    if not isinstance(_v, _origin):
        raise TypeError(
            f"type soundness violation: expected {getattr(_origin, '__name__', _origin)}, "
            f"got {type(_v).__name__}"
        )
    # a type is a subtype of itself however its parameters vary. the same specialization is
    # nearly always the same object, as a class is subscripted through a cache
    if getattr(_v, "__orig_class__", None) is _alias:
        return _v
    if _by_recorded_alias(_v) is not None and not _parametric_is(_v, _alias, _variances):
        raise TypeError(
            f"type soundness violation: expected {_alias}, got {_v.__orig_class__}"
        )
    return _v


def _soundness_iter_p(_it, _alias, _variances):
    for _x in _it:
        yield _soundness_parametric(_x, _alias, _variances)


async def _soundness_aiter_p(_it, _alias, _variances):
    async for _x in _it:
        yield _soundness_parametric(_x, _alias, _variances)


# --- reified class generics ------------------------------------------------
# `A[int]` is a memoized subclass that records its arguments, so an instance
# can be asked what it was specialized to


_by_absent = object()


# the `generic_class` decorator, for a class that reifies its type parameters
#
# it replaces the class's `__class_getitem__`, so `A[int]` no longer builds a
# `typing` alias but a memoized subclass of `A` carrying the type arguments —
# which is what makes them readable from `__new__` and `__init__` onwards,
# where an `__orig_class__` stamp applied after construction is not yet there.
# being a real subclass also keeps `isinstance(a, A)` and `class B(A[int])`
# working, neither of which survives an alias standing in for a class; the
# specialization declares an empty `__slots__` so a slotted class stays slotted,
# and `__init_subclass__` is held back for it, since it is the same class with
# its arguments fixed rather than a subclass the program wrote
#
# each specialization composes what it binds with what its bases already bound
# and substitutes through them, so `class B[U](A[list[U]])` specialized as `B[int]`
# answers `T` with `list[int]` and not with `list[U]`. what is bound is keyed by the
# parameter itself, since a subclass's parameter may share the name of the one it
# fills in. `__orig_class__` is carried as a class attribute, which is where the alias
# would have put it, so every reader of a runtime specialization — `_parametric_is`
# included — sees the same thing it saw before
#
# `_type_argument` answers one read. it takes the receiver rather than the
# class so a `classmethod` can pass `cls` and everything else `self`, and the
# class the read is written in, whose parameter it names. it raises rather than
# returning something the parameter would otherwise still name — whether because
# nothing specialized the class or because a base's argument was never filled in
def generic_class(cls):
    cls.__class_getitem__ = classmethod(_specialize)
    cls.__by_reified_class__ = True
    return cls


# a class written with keywords for its metaclass, which nothing records and a specialization
# can't be given again. the specialization is the same class with its arguments fixed, so it
# is built past the metaclass's own `__new__` and `__init__`
def generic_class_with_keywords(cls):
    cls.__by_class_keywords__ = True
    return generic_class(cls)


def _specialize(cls, item):
    from types import GenericAlias
    from typing import TypeVar, TypeVarTuple

    args = item if isinstance(item, tuple) else (item,)
    if "__by_type_arguments__" in cls.__dict__:
        raise TypeError(f"{cls.__name__} is already specialized")
    cache = cls.__dict__.get("__by_specializations__")
    if cache is None:
        cache = {}
        cls.__by_specializations__ = cache
    try:
        made = cache.get(args)
    except TypeError:
        # `Annotated[int, []]` cannot be hashed, and compares all the same
        made = next((made for key, made in cache.get(_by_absent, ()) if key == args), None)
    if made is not None:
        return made
    params = cls.__type_params__
    named = _bind_type_params(params, args, {}, cls.__name__)
    own = {}
    for param in params:
        if param.__name__ not in named:
            raise TypeError(
                f"too few type arguments for {cls.__name__}: "
                f"no argument for {param.__name__!r}"
            )
        own[param] = named[param.__name__]
    bound = {}
    for base in reversed(cls.__mro__):
        bound.update(base.__dict__.get("__by_type_arguments__") or {})
    bound = {param: _by_bound_through(value, own) for param, value in bound.items()}
    bound.update(own)
    namespace = {
        "__by_type_arguments__": bound,
        "__orig_class__": GenericAlias(cls, args),
        # the specialization declares nothing of its own, so a slotted class
        # stays slotted instead of gaining a `__dict__` here
        "__slots__": (),
        "__reduce_ex__": _by_reduce_specialized,
    }
    # a specialization is the same class with its arguments fixed, not a
    # subclass the program wrote, so the hook that greets a subclass must not
    # run for it: it would be handed neither the class keywords the definition
    # was given nor a class anybody declared
    saved = cls.__dict__.get("__init_subclass__", _by_absent)
    cls.__init_subclass__ = classmethod(lambda cls, **kwargs: None)
    try:
        if getattr(cls, "__by_class_keywords__", False):
            from abc import ABCMeta
            maker = ABCMeta if issubclass(type(cls), ABCMeta) else type
            made = maker.__new__(type(cls), cls.__name__, (cls,), namespace)
        else:
            made = type(cls)(cls.__name__, (cls,), namespace)
    finally:
        if saved is _by_absent:
            del cls.__init_subclass__
        else:
            cls.__init_subclass__ = saved
    made.__module__ = cls.__module__
    made.__qualname__ = cls.__qualname__
    try:
        # two threads may both have made it, and only one of them can be the class
        return cache.setdefault(args, made)
    except TypeError:
        cache.setdefault(_by_absent, []).append((args, made))
        return made


def _by_bound_through(value, own):
    # a pack is a tuple of type arguments rather than a type, and a keyword-variadic one a mapping
    if isinstance(value, tuple):
        return tuple(_by_subst(element, own) for element in value)
    if isinstance(value, dict):
        return {name: _by_subst(element, own) for name, element in value.items()}
    return _by_subst(value, own)


def _by_names_a_parameter(value):
    from typing import TypeVar, TypeVarTuple
    if isinstance(value, (tuple, list)):
        return any(map(_by_names_a_parameter, value))
    # a class holds the parameters it declares rather than any it is left with
    if isinstance(value, type):
        return False
    return isinstance(value, (TypeVar, TypeVarTuple)) or bool(getattr(value, "__parameters__", ()))


def _type_argument(owner, name):
    import sys
    cls = owner if isinstance(owner, type) else type(owner)
    value = _by_absent
    # the read is written in the method calling this, which says whose parameter it names. the
    # class is not asked for by `__class__`: that needs a cell a metaclass has to carry through
    # to `type.__new__`, and `NamedTuple` is one that doesn't
    frame = sys._getframe(1)
    written_in, _, _ = frame.f_code.co_qualname.rpartition(".")
    module = frame.f_globals.get("__name__")
    declaring = tuple(
        klass for klass in cls.__mro__
        if klass.__qualname__ == written_in and klass.__module__ == module
    )
    for klass in declaring + cls.__mro__:
        param = next(
            (param for param in getattr(klass, "__type_params__", ()) if param.__name__ == name),
            None,
        )
        if param is not None:
            # each base that specializes it says what, nearest first: a class deriving two
            # specializations is what each of them makes it
            value = param
            for base in cls.__mro__:
                bound = base.__dict__.get("__by_type_arguments__")
                if bound is not None and param in bound:
                    value = bound[param]
                    break
            break
    # a bare class stands for the defaults of the parameters it leaves open
    has_default = getattr(value, "has_default", None)
    if has_default is not None and has_default():
        value = value.__default__
    # `__init_subclass__` runs as a subclass is defined, where what it gives the parameter is all
    # there is to say of it, even if that is a parameter of its own: `class C[U](Box[U])`
    if value is not _by_absent and frame.f_code.co_name == "__init_subclass__":
        return value
    # a value still naming a type parameter is a base's argument that nothing
    # filled in, which means the instance came from the bare class
    if value is _by_absent or _by_names_a_parameter(value):
        raise TypeError(
            f"{cls.__name__} has no type argument for {name!r}: it was not "
            f"constructed from a specialization"
        )
    return value


# `pickle` looks a class up by name, and no name holds a specialization: `A[int]` calls itself `A`,
# and `A` is another class. so what is pickled has `_ByPickledClass` where it has a specialization,
# which is read back as the subscript it was made by. nothing can say how a class itself pickles
# without a metaclass, and a metaclass of its own would conflict with whatever a subclass of the
# specialization derives from as well
class _ByPickledClass:
    def __init__(self, target):
        self.__by_class__ = target

    # standing where a `__reduce__` puts the class's call, and `copy` calls that without pickling
    def __call__(self, *args, **kwargs):
        return self.__by_class__(*args, **kwargs)

    def __reduce__(self):
        target = self.__by_class__
        if isinstance(target, type):
            alias = target.__dict__["__orig_class__"]
            return (_by_rebuild_pickled, (alias.__origin__, tuple(map(_by_pickled, alias.__args__))))
        arms = _by_union_args(target)
        if arms is not None:
            return (_by_rebuild_pickled, (None, tuple(map(_by_pickled, arms))))
        return (_by_rebuild_pickled, (target.__origin__, tuple(map(_by_pickled, target.__args__))))


def _by_rebuild_pickled(origin, args):
    if origin is None:
        import typing
        return typing.Union[args]
    return origin[args]


def _by_holds_specialization(t):
    if isinstance(t, type):
        return "__by_type_arguments__" in t.__dict__
    if _by_literal_args(t) is not None:
        return False
    return any(map(_by_holds_specialization, getattr(t, "__args__", ())))


def _by_pickled(t):
    return _ByPickledClass(t) if _by_holds_specialization(t) else t


def _by_newobj(cls, *args):
    # `copyreg.__newobj__`, which `pickle` won't take with anything but the class for its first
    # argument. `copy` calls this with what `pickle` would have read back from it
    cls = getattr(cls, "__by_class__", cls)
    return cls.__new__(cls, *args)


def _by_newobj_ex(cls, args, kwargs):
    cls = getattr(cls, "__by_class__", cls)
    return cls.__new__(cls, *args, **kwargs)


def _by_reduce_specialized(self, protocol):
    import copyreg
    reduce = next(
        klass.__dict__["__reduce_ex__"]
        for klass in type(self).__mro__
        if "__reduce_ex__" in klass.__dict__
        and klass.__dict__["__reduce_ex__"] is not _by_reduce_specialized
    )
    reduced = reduce(self, protocol)
    if not isinstance(reduced, tuple):
        return reduced
    call, args = reduced[0], reduced[1]
    if call is copyreg.__newobj__:
        call = _by_newobj
    elif call is copyreg.__newobj_ex__:
        call = _by_newobj_ex
    return (_by_pickled(call), tuple(map(_by_pickled, args)), *reduced[2:])


# --- lazy imports ----------------------------------------------------------
# below python 3.15 there is no `lazy` keyword, so an import is rewritten to a
# call. a module import becomes `_lazy_module`, which binds the real module and
# runs its body on first attribute access
#
# a `from` import binds nothing where it is written. the module holds one
# `_LazyFrom` whose `__dict__` is the module's own namespace, the statement
# registers its names with it (`_lazy_from`), and every read of an imported
# name is written as a read off it. a name already in the namespace is a plain
# dict hit; a missing one is resolved from its module, stored in the namespace
# and returned, so from its first use on the name is the real object, exactly
# as PEP 810 makes it. sharing the namespace is also what keeps patching
# working: `mock.patch("app.svc.fetch")` writes `app.svc`'s namespace, which is
# what every read in `app.svc` looks in first
#
# the module's `__getattr__` and `__dir__` serve the names nothing has read yet
# to other modules: `from app.svc import fetch`, `app.svc.fetch`, `dir(app.svc)`


import builtins as _by_builtins, sys as _by_sys
import _thread as _by_thread
# a relative import names its module against the package doing the importing,
# which only that module knows, so it hands `__package__` in
def _lazy_module(name, package=None):
    import importlib as _by_il, importlib.util as _by_iu

    if package is not None:
        name = _by_iu.resolve_name(name, package)
    mod = _by_sys.modules.get(name)
    if mod is not None:
        return mod
    if "." in name:
        return _by_il.import_module(name)
    spec = _by_iu.find_spec(name)
    if spec is not None and spec.loader is None and spec.submodule_search_locations is not None:
        # a namespace package, whose spec has no loader until it is imported. it has no body
        # whose running could be deferred, so importing it now runs nothing
        return _by_il.import_module(name)
    if spec is None or spec.loader is None:
        raise ModuleNotFoundError(f"No module named {name!r}", name=name)
    spec.loader = _by_iu.LazyLoader(spec.loader)
    mod = _by_iu.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return _by_sys.modules.setdefault(name, mod)


# the names a module's deferred `from` imports bind. `names` is every one of them,
# so a read of one whose statement has not run yet is what python's global lookup
# gives — the builtin of that name, or a `NameError` — while any other attribute is
# an `AttributeError`, as tools that walk a module's namespace probing what they
# find expect. no deferred name begins with two underscores, so none can be
# mistaken for an attribute of the holder itself
class _LazyFrom:
    __slots__ = ("__dict__", "__by_from__", "__by_resolving__")

    def __init__(self, namespace, names):
        self.__dict__ = namespace
        self.__by_from__ = dict.fromkeys(names)
        self.__by_resolving__ = set()

    def __getattr__(self, name):
        source = self.__by_from__.get(name)
        if source is None:
            if name in self.__by_from__:
                # `if PY2: from itertools import izip as zip` leaves `zip` the
                # builtin where the import did not run. the builtins are the ones
                # the module runs with, a module or its dict
                b = self.__dict__.get("__builtins__", _by_builtins)
                b = b if isinstance(b, dict) else b.__dict__
                if name in b:
                    return b[name]
                error = NameError(f"name {name!r} is not defined")
                # `NameError.name` arrived in 3.10, and this polyfill runs on 3.9
                error.name = name
                raise error
            raise AttributeError(name)
        # while a name resolves, the module's own `__getattr__` does not answer for
        # it: `from . import helper` in a package's `__init__` reads `helper` off the
        # package, which is this module, and has to fall through to importing the
        # submodule rather than resolve itself again
        key = (name, _by_thread.get_ident())
        self.__by_resolving__.add(key)
        try:
            value = _lazy_from_value(*source)
        finally:
            self.__by_resolving__.discard(key)
        self.__dict__[name] = value
        return value

    # the module's `__getattr__`: a deferred name another module reads before
    # this one has
    def __by_getattr__(self, name):
        if (
            self.__by_from__.get(name) is None
            or (name, _by_thread.get_ident()) in self.__by_resolving__
        ):
            raise AttributeError(
                f"module {self.__dict__.get('__name__')!r} has no attribute {name!r}"
            )
        return getattr(self, name)

    # the module's `__dir__`
    def __by_dir__(self):
        names = set(self.__dict__)
        names.update(name for name, source in self.__by_from__.items() if source is not None)
        return sorted(names)


# what `from mod import attr` binds, read as python's import machinery reads it
def _lazy_from_value(mod, attr):
    import importlib as _by_il, importlib.util as _by_iu

    # the module is needed now, so it is imported as an ordinary import would, and
    # whatever its body raises is the import's error, an `AttributeError` included
    m = _by_sys.modules.get(mod)
    if m is None:
        m = _by_il.import_module(mod)
    else:
        # one another import made lazily runs its body on its first attribute read
        m.__dict__
    try:
        return getattr(m, attr)
    except AttributeError:
        pass
    name = getattr(m, "__name__", mod)
    # a package's submodule nothing has imported yet: `urllib/__init__.py` never
    # imports `parse`, and cpython binds it because `__import__` is handed a
    # fromlist, which imports it. a submodule that does not exist is the name
    # missing; a module its body cannot import is the error that body raised
    if hasattr(m, "__path__"):
        submodule = name + "." + attr
        try:
            _by_il.import_module(submodule)
        except ModuleNotFoundError as error:
            if error.name != submodule or (
                submodule in _by_sys.modules and _by_sys.modules[submodule] is None
            ):
                raise
        try:
            return getattr(m, attr)
        except AttributeError:
            pass
        value = _by_sys.modules.get(submodule)
        if value is not None:
            return value
    # the error is the one the statement itself raises: a `from x import y` that
    # fails is something programs catch and report, and its wording, down to the
    # module's file and whether the module may shadow a library of the same name,
    # changes between python versions and turns on the interpreter's own startup
    # path. the module is loaded and the name is missing, so running the statement
    # now raises it, and the traceback is dropped so that the report doesn't say
    # where the statement was run
    namespace = {}
    try:
        exec(f"from {mod} import {attr} as value", namespace)
    except ImportError as error:
        failure = error
    else:
        return namespace["value"]
    raise failure.with_traceback(None)


# a `from` import: registers each name it binds, as `{bound: imported}`, with the
# module's `_LazyFrom`. a relative import names its module against the package
# doing the importing, which only that module knows, so it hands `__package__` in
# one in no package, a script or a top-level module, fails at the statement, as
# python fails it
#
# a value the name already holds is from before the statement ran — a reload runs
# the module again over the namespace it had — and the statement replaces it
def _lazy_from(lazy, mod, names, package=None):
    import importlib as _by_il, importlib.util as _by_iu

    if mod.startswith("."):
        if not package:
            raise ImportError("attempted relative import with no known parent package")
        mod = _by_iu.resolve_name(mod, package)
    for bound, attr in names.items():
        lazy.__dict__.pop(bound, None)
        lazy.__by_from__[bound] = (mod, attr)


# a type-only marker for the names of `ty_extensions` and `_basedpython_extensions` that are only
# types. it supports the type-expression operations the language allows on them and nothing else


class _TyExtMarker:
    def __class_getitem__(cls, k): return cls


# `static_assert` holds at check time, and a false condition raises at run time too, even where
# python runs with assertions off
def _by_static_assert(condition, msg=None):
    if not condition:
        raise AssertionError() if msg is None else AssertionError(msg)


# `@ignorable_return_value` and `@must_use_return_value` say how a caller may treat a result,
# which only the checker reads, so each hands back what it decorates
def _by_return_value_marker(declaration, /):
    return declaration


# `A & B` is a type a test can be asked about, so what it is made of is kept
class _ByIntersection:
    __by_intersection__ = True

    def __class_getitem__(cls, k):
        from types import GenericAlias
        return GenericAlias(cls, k)


# `Top[X]` is a generic alias, which keeps `X` as its argument and unpacks as an alias does:
# `*args: *Top[tuple[int, Any]]`
class _ByTop:
    __by_top__ = True

    def __class_getitem__(cls, k):
        from types import GenericAlias
        return GenericAlias(cls, k)


# `Character` is a concrete `str` subclass, so the grapheme accessors build real
# instances and `isinstance(x, Character)` works. class *identity* is what that
# tests, and a module that pastes the definition in rather than importing it
# would get a class of its own — so the class is interned in a `sys.modules`
# registry and the first definer wins


def _by_character_class():
    import sys

    registry = sys.modules.setdefault("_by_character_registry", type(sys)("_by_character_registry"))
    if not hasattr(registry, "Character"):
        # a transpile lowers these on any string, but a python module reads them off the class.
        # a `Character` is one grapheme, so it is its own first and last
        class Character(str):
            __slots__ = ()

            @property
            def character_count(self):
                return 1

            @property
            def first(self):
                return self

            @property
            def last(self):
                return self

        # it is found under `Character` in the module that defined it, which is how pickle finds it
        Character.__qualname__ = "Character"
        # another thread may have defined it since, and the first definition is the one kept
        return vars(registry).setdefault("Character", Character)
    return registry.Character


# `CallSite` is the identity of a call, which a `context` parameter of its type is filled
# with. a site one package made is handed to another, which may test it with `isinstance`, so
# the class is interned in a `sys.modules` registry, as `Character` is, and the first definer
# wins


def _by_call_site_class():
    import sys

    registry = sys.modules.setdefault("_by_call_site_registry", type(sys)("_by_call_site_registry"))
    if not hasattr(registry, "CallSite"):

        class CallSite:
            __slots__ = (
                "file",
                "start_line",
                "start_column",
                "end_line",
                "end_column",
                "name",
                "key",
                "parent",
                "_children",
            )

            # what `here` built for each position it was called from, by the identity of the
            # code object and the instruction. each entry holds the code object, which keeps the
            # identity from being reused while the entry stands, as equal code objects of two
            # files would be under equality
            _here = {}

            def __init__(self, file, start_line, start_column, end_line, end_column, name, key, /):
                self.file = file
                self.start_line = start_line
                self.start_column = start_column
                self.end_line = end_line
                self.end_column = end_column
                self.name = name
                self.key = key
                self.parent = None
                self._children = {}

            def at(self, child, /):
                found = self._children.get(child)
                if found is None:
                    found = CallSite(
                        child.file,
                        child.start_line,
                        child.start_column,
                        child.end_line,
                        child.end_column,
                        child.name,
                        _fnv(f"{self.key}\0{child.key}"),
                    )
                    found.parent = self
                    found = self._children.setdefault(child, found)
                return found

            @property
            def location(self):
                site = self
                while site.parent is not None:
                    site = site.parent
                return site

            @classmethod
            def here(cls):
                frame = sys._getframe(1)
                code = frame.f_code
                position = (id(code), frame.f_lasti)
                entry = cls._here.get(position)
                if entry is not None and entry[0] is code:
                    return entry[1]
                # a frame records the columns of each instruction from python 3.11 on, and only
                # its line before that, which leaves both columns 0
                start_line = end_line = frame.f_lineno
                start_column = end_column = 0
                positions = getattr(code, "co_positions", None)
                if positions is not None:
                    for index, (first, last, start, end) in enumerate(positions()):
                        if index == frame.f_lasti // 2:
                            if first is not None and last is not None:
                                start_line, end_line = first, last
                            if start is not None and end is not None:
                                start_column = _characters(code.co_filename, start_line, start) + 1
                                end_column = _characters(code.co_filename, end_line, end) + 1
                            break
                described = f"{code.co_filename}\0{start_line}\0{start_column}\0{end_line}\0{end_column}"
                found = cls(
                    code.co_filename,
                    start_line,
                    start_column,
                    end_line,
                    end_column,
                    None,
                    _fnv(described),
                )
                return cls._here.setdefault(position, (code, found))[1]

            # a site is its identity, so a copy of one is the site itself, and a site can't be
            # pickled, which would make another
            def __copy__(self):
                return self

            def __deepcopy__(self, memo, /):
                return self

            def __reduce__(self):
                raise TypeError(
                    "a CallSite can't be pickled: a site is the identity of a call, which an"
                    " unpickled copy would not have"
                )

            def __repr__(self):
                place = f"{self.file}:{self.start_line}:{self.start_column}"
                name = "" if self.name is None else f" {self.name}"
                parent = "" if self.parent is None else f" in {self.parent!r}"
                return f"<CallSite {place}{name}{parent}>"

        # the 64-bit FNV-1a hash of `text`'s UTF-8
        def _fnv(text):
            key = 0xCBF29CE484222325
            for byte in text.encode():
                key = ((key ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
            return key

        # how many characters of line `line` of `file` its first `offset` UTF-8 bytes are, which
        # is `offset` where the source isn't there to read
        def _characters(file, line, offset):
            import linecache

            text = linecache.getline(file, line).encode()
            if len(text) < offset:
                return offset
            return len(text[:offset].decode(errors="replace"))

        # it is found under `CallSite` in the module that defined it, which is how pickle finds it
        CallSite.__qualname__ = "CallSite"
        # another thread may have defined it since, and the first definition is the one kept
        return vars(registry).setdefault("CallSite", CallSite)
    return registry.CallSite


# --- the generated `__all__` -----------------------------------------------
# a module that does not bind `__all__` itself is given one, listing every name it
# binds itself. a name it may not have bound once it has run, one bound under an
# `if` or deleted somewhere, is listed only once the module is found to hold it,
# and so is each name a `from x export *` that ran re-exports: `from m import *`
# raises for a name `__all__` lists that `m` lacks


# records under `record`, in the module that calls it, the names `from <name> import *`,
# written `level` dots deep there, has just bound: what that module's `__all__` lists,
# or else every name in its namespace that does not start with `_`. a basedpython module
# with no `__all__` bound yet is one still running, which imported this one, and its
# namespace holds the names its lowering binds alongside its own: it is read through
# `exports`, every name the module exports, of which it holds the ones it has bound so far
#
# the calling module's namespace is read off its frame rather than handed in, since a
# name it reads it under could be one the star import just bound
def _by_star_export(record, name, level, exports=None):
    import sys

    namespace = sys._getframe(1).f_globals
    module = __import__(name, namespace, None, ("*",), level)
    exported = getattr(module, "__all__", None)
    if exported is None:
        held = vars(module)
        if exports is None:
            exported = [n for n in held if not n.startswith("_")]
        else:
            exported = [n for n in exports if n in held]
    namespace.setdefault(record, []).extend(exported)


# each of `names`, then of the names the star exports that ran recorded under `record`,
# that the module calling it has bound and `listed` does not list yet: one it holds, or
# one a `from` import the lazy-import polyfill deferred has bound, which the module
# serves through its `_LazyFrom` until something reads it
def _by_exported_names(listed, names, record=None):
    import sys

    namespace = sys._getframe(1).f_globals
    deferred = getattr(getattr(namespace.get("__getattr__"), "__self__", None), "__by_from__", None)
    deferred = deferred if isinstance(deferred, dict) else {}
    seen = set(listed)
    found = []
    for name in (*names, *namespace.pop(record, ())):
        if name not in seen and (name in namespace or deferred.get(name) is not None):
            seen.add(name)
            found.append(name)
    return found


# --- discarded returns -----------------------------------------------------
# the adapter a callable is wrapped in where the site declared one returning
# `None` and the callable returns something else — basedpython's coercion to
# `None`, which the checker resolves as a conversion route
#
# a bare closure would throw the result away just as well. it would also stop
# comparing equal to the callable it wraps, and python deregisters callbacks by
# value all the time — `observers.remove(cb)`, `atexit.unregister(cb)`,
# `signal.disconnect(cb)`. delegating `__eq__` and `__hash__` is what keeps a
# wrapped callback removable; delegating everything else through `__getattr__`
# is what keeps `cb.__name__` answering for a framework that reads it


class _by_discard:
    __slots__ = ("__wrapped__",)

    def __init__(self, fn):
        self.__wrapped__ = fn

    def __call__(self, *args, **kwargs):
        self.__wrapped__(*args, **kwargs)

    def __getattr__(self, name):
        if name == "__wrapped__":
            raise AttributeError(name)
        return getattr(self.__wrapped__, name)

    def __eq__(self, other):
        if isinstance(other, _by_discard):
            other = other.__wrapped__
        return self.__wrapped__ == other

    def __hash__(self):
        return hash(self.__wrapped__)


# --- raise expression ------------------------------------------------------
# `f(raise E)` raises partway through evaluating an expression, and python has no
# expression that does that, so the arguments here are the ones `raise` was written
# with. `raise` with none re-raises what is being handled, which a call can still see


def _by_raise(*raised):
    if not raised:
        raise
    if len(raised) == 1:
        raise raised[0]
    raise raised[0] from raised[1]


def _by_no_case_matched():
    # a statement expression's `match` the checker found exhaustive, reached with a value it
    # ruled out. nothing else would say so: the name the value was to be read from is just unbound
    raise TypeError("no case of this `match` matched, though the checker found it exhaustive")


# --- match statement -------------------------------------------------------
# below 3.10 there is no `match`, so one is lowered to an `if`/`elif` chain and
# these answer the questions the chain cannot ask in an expression
#
# `_by_match_miss` stands for "this pattern did not match" where `None` would be
# ambiguous — a subject really can hold `None`


_by_match_miss = object()

# the sequence types are looked up on first use and kept, rather than imported
# when this module loads: `array` and `collections.abc` are of no interest to a
# program with no sequence pattern in it
_by_match_seq_types = None


# python decides "is a sequence" by a type flag rather than by an ABC, and sets
# it on a handful of builtins that register no ABC of their own. str, bytes and
# bytearray carry the flag's opposite: they are sequences everywhere else, and
# never match a sequence pattern
def _by_match_seq(subject):
    global _by_match_seq_types
    if _by_match_seq_types is None:
        import array
        from collections.abc import Sequence

        _by_match_seq_types = (list, tuple, range, memoryview, array.array, Sequence)
    return isinstance(subject, _by_match_seq_types) and not isinstance(
        subject, (str, bytes, bytearray)
    )


def _by_match_map(subject):
    from collections.abc import Mapping

    return isinstance(subject, Mapping)


def _by_match_key(subject, key):
    try:
        return subject[key]
    except KeyError:
        return _by_match_miss


def _by_match_rest(subject, matched):
    return {key: value for key, value in subject.items() if key not in matched}


# a handful of builtins take one positional sub-pattern that matches the subject
# itself, in place of reading `__match_args__`
_by_match_self = (bool, bytearray, bytes, dict, float, frozenset, int, list, set, str, tuple)


def _by_match_args(cls, subject, count):
    if cls in _by_match_self:
        if count > 1:
            raise TypeError(f"{cls.__name__}() accepts 1 positional sub-pattern ({count} given)")
        return (subject,)
    args = getattr(cls, "__match_args__", ())
    if not isinstance(args, tuple):
        raise TypeError(f"{cls.__name__}.__match_args__ must be a tuple (got {type(args).__name__})")
    if count > len(args):
        raise TypeError(f"{cls.__name__}() accepts {len(args)} positional sub-patterns ({count} given)")
    values = []
    for name in args[:count]:
        if not isinstance(name, str):
            raise TypeError(f"__match_args__ elements must be strings (got {type(name).__name__})")
        try:
            values.append(getattr(subject, name))
        except AttributeError:
            return _by_match_miss
    return tuple(values)


def _by_match_attr(subject, name):
    try:
        return getattr(subject, name)
    except AttributeError:
        return _by_match_miss


# --- slotted dataclasses below python 3.10 -----------------------------------
# a `data class` is a slotted dataclass, and `dataclass(slots=True)` is new in
# 3.10. this is what that option does, to a class `dataclass` has already
# processed: a class cannot take `__slots__` once it exists, so an identical one
# is made with them, its fields' class-level defaults left out (`dataclass` has
# them already) and every zero-argument `super()` pointed at it


def _by_dataclass_getstate(self):
    import dataclasses
    return [getattr(self, f.name) for f in dataclasses.fields(self)]


def _by_dataclass_setstate(self, state):
    import dataclasses
    for f, value in zip(dataclasses.fields(self), state):
        # a frozen dataclass refuses a plain assignment
        object.__setattr__(self, f.name, value)


def _by_dataclass_slots_of(cls):
    slots = cls.__dict__.get("__slots__")
    if slots is None:
        found = []
        if getattr(cls, "__weakrefoffset__", -1) != 0:
            found.append("__weakref__")
        if getattr(cls, "__dictoffset__", -1) != 0:
            found.append("__dict__")
        return found
    if isinstance(slots, str):
        return [slots]
    if hasattr(slots, "__next__"):
        raise TypeError(f"Slots of '{cls.__name__}' cannot be determined")
    return list(slots)


def _by_dataclass_class_cell(f, old, new):
    if f is None:
        return False
    try:
        index = f.__code__.co_freevars.index("__class__")
    except ValueError:
        return False
    cell = f.__closure__[index]
    try:
        contents = cell.cell_contents
    except ValueError:
        return False
    if contents is old:
        cell.cell_contents = new
        return True
    return False


def _by_dataclass_slots(cls):
    import dataclasses, inspect, types
    if "__slots__" in cls.__dict__:
        raise TypeError(f"{cls.__name__} already specifies __slots__")
    namespace = dict(cls.__dict__)
    field_names = tuple(f.name for f in dataclasses.fields(cls))
    inherited = set()
    for base in cls.__mro__[1:-1]:
        inherited.update(_by_dataclass_slots_of(base))
    namespace["__slots__"] = tuple(name for name in field_names if name not in inherited)
    for name in field_names:
        namespace.pop(name, None)
    namespace.pop("__dict__", None)
    namespace.pop("__weakref__", None)
    qualname = getattr(cls, "__qualname__", None)
    new = type(cls)(cls.__name__, cls.__bases__, namespace)
    if qualname is not None:
        new.__qualname__ = qualname
    if cls.__dataclass_params__.frozen:
        if "__getstate__" not in namespace:
            new.__getstate__ = _by_dataclass_getstate
        if "__setstate__" not in namespace:
            new.__setstate__ = _by_dataclass_setstate
    for member in new.__dict__.values():
        # a static or class method keeps its function where 3.10 and later let
        # `unwrap` find it
        if isinstance(member, (staticmethod, classmethod)):
            member = member.__func__
        member = inspect.unwrap(member)
        if isinstance(member, types.FunctionType):
            if _by_dataclass_class_cell(member, cls, new):
                break
        elif isinstance(member, property):
            if (
                _by_dataclass_class_cell(member.fget, cls, new)
                or _by_dataclass_class_cell(member.fset, cls, new)
                or _by_dataclass_class_cell(member.fdel, cls, new)
            ):
                break
    return new
