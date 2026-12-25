# the runtime model

what a compiled module looks like once it is loaded, and how it coexists with
interpreted code

## the object model

three kinds of class can appear in a compiled module:

| kind       | when                                                 | representation                                |
| ---------- | ---------------------------------------------------- | --------------------------------------------- |
| **native** | the default                                          | a C extension type, fixed layout              |
| **tagged** | a `sealed` / `enum class` hierarchy that stays local | a discriminant plus a payload union           |
| **boxed**  | general multiple inheritance, dynamic bases          | an ordinary python class built at module init |

### native classes

a native class is a static `PyTypeObject` with a C struct instance layout:

```c
typedef struct {
    PyObject_HEAD
    CPyTagged x;          // int
    double    y;          // float — unboxed, see optimizations.md
    PyObject *name;       // str
} PointObject;
```

attribute access is a field read at a compile-time offset, not two dict lookups.
this is the same trade `__slots__` makes, and basedpython already emits
`slots=True` for [`data class`](../../basedpython/features/modifiers.md), so for the most
common class form the semantics are unchanged

#### what the layout is made of

the fields are the attributes the class body is seen to give the receiver:

- one every path through `__init__` assigns is a plain field
- one only some paths assign, or that only a later method assigns, takes a
    presence byte beside it, so a read that comes too early answers
    `AttributeError` the way python does
- a name `__slots__` declares that nothing assigns is that same optional field

the shape of the *statement* does not come into it. `self.a, self.b = pair()`,
`for self.item in xs`, `with open(p) as self.file`, `self.a = self.b = v` and
`self.total += 1` each give the instance an attribute exactly as `self.a = v`
does, and every one of them is a field. a write the pass could not read declines
rather than falling back to `PyObject_SetAttr`: a field write is an offset and a
dict write is not, and the compiler is not entitled to pick the second because it
failed to read the first.

two names can never be fields, because what they stand for is not storage of the
instance's own: `__dict__` is the instance namespace and `__weakref__` is support
a type spec does not add. a class that reads or writes either is left to its
interpreted definition, and so is one whose attribute name is only known at
runtime, which is what a `setattr` on the receiver is.

a class over `type` has no fields at all. an instance of it is a class, and what one of
its methods assigns on the receiver goes through `type`'s own `__setattr__` into that
class's namespace, where the class's instances read it too; python does not let such a
class declare `__slots__` either. so a metaclass assigning on its receiver, as
`cls.tag = name` in its `__init__` does, is left to its interpreted definition, and one
that assigns nothing there is compiled

#### the dict beside the layout

the layout is not the whole instance. python lets a program give an object a name
its class never mentioned — `o.brand_new = 7` — and an instance that was only its
layout raised there, in the middle of a working program, where the interpreted
twin stored the value. so an emitted class keeps an instance dict beside its
layout, and the two divide the work: a declared field is read at its offset and
never goes near the dict, and the dict holds only what the layout has no room
for.

`__slots__` decides which classes take one, because it is python's own way of
saying an instance's attributes are exactly the declared ones — a class that
writes it is asking for precisely the bare layout, and giving it a dict anyway
would be the *opposite* divergence: accepting what the interpreted twin refuses.
python asks the whole chain rather than one class, so a `__slots__` over a base
that declares none still has the dict that base gave the instance.

a `data class` declares its slots without writing them: its twin is
`@dataclass(slots=True)`, which names each field the class adds and asks for neither a
dict nor a weak-reference list. so the emitted class takes neither unless a base gives
one, publishes the same `__slots__`, and refuses `p.extra = 5` and `vars(p)` as python
does. a slot stays out of the dict a base gave the instance, as python keeps it, so
`vars()` does not name it and `copy` and `pickle` are handed it beside the dict.

a class over a base from outside the module, such as a builtin, has what a `class` statement
would add to that base: a dict where the base has none, and weak references where the base
has none and its instances are all one size:

```python
class Row(list):
    pass


class Pair(tuple):
    pass


Row().note = 1
weakref.ref(Row())
Pair().note = 1
weakref.ref(Pair())  # TypeError: cannot create weak reference to 'Pair' object
```

what the base has is only known once the module runs, so module init reads it off the base and
asks for the rest as it builds the type, on every python version. an attribute the class assigns in its own `__init__`
is a field, and `vars()`, `copy` and `pickle` name it beside the rest.

over a base with a dict of its own the fields are kept in that dict and nowhere else, as python
keeps them. every exception is such a base, and so are `OrderedDict`, `SimpleNamespace`,
`ModuleType`, `staticmethod` and `classmethod`. the base's own code reads that dict where it lies:
`BaseException.__reduce__` hands it to `copy` and `pickle`, and `SimpleNamespace` prints and
compares it, so a field held anywhere else would be missing from both:

```python
class Failed(Exception):
    def __init__(self, code: int):
        super().__init__(code)
        self.code = code


e = Failed(3)
vars(e)  # both: {'code': 3}
e.code = 4
copy.copy(e).code  # both: 4
```

what such a class costs is the speed of a field. each read and write in compiled code goes
through the attribute, as python's does, where a field of another class is at a fixed offset.
the class has no descriptor for the field either, so nothing checks a value another module
writes there: `e.code = "text"` is taken, as python takes it, and compiled code reading
`e.code` as an `int` afterwards raises `TypeError`. a name the class declares in `__slots__`
is held in a slot of the layout, as python holds it.

the dict of a class that owns its layout is a **managed** one, which python keeps in the pre-header — so the
struct, its base's prefix and every offset a compiled function reads are
untouched. what it costs is allocation: the pre-header and the two words a
collected type carries grow every instance, and a dict of arbitrary values has to
be one the collector can reach. that is four extra words, which for a two-field
class is a doubling — `alloc` went 7.38x → 5.62x against cpython and `objects`
17.23x → 12.48x, both about a quarter. `fields`, `methods` and `generic` do not
move at all: a declared field is read and written at the offset it always was,
and the interpreted side still reaches it through a data descriptor, which wins
over the dict. `inherit` and `dot` were observed not to move either, but that was
before their inputs were built outside the timed region, so the observation is
against a row that no longer measures the same work.

it is only allocation, so `__slots__` gets all of it back — the same source built
with the declaration times identically to the same source built before the dict
existed. the cost is not the tracking either: untracking every instance the
moment its constructor returns moved neither benchmark, which is what says the
four words are the whole of it.

nothing below python 3.13 publishes a way to walk or release a managed dict, so
there such a class is built exactly as it was before dicts existed and refuses the
new attribute again. a class whose *generated* code cannot run without a dict
is not left to that. `@dataclass` writes an `__init__` that assigns one attribute
per annotation, and that is ordinary python assuming an ordinary instance, so on
a bare layout every one of those assignments falls off and `E(3)` raises. the
module holding such a class refuses to install anything at all below 3.13, so its
dict is present whatever is running. that is also why a decline never rests on the
widened dict: a refusal that held on 3.12 and not on 3.13 would be a wrong answer
on one of them.

`__dict__` names the whole of an instance's state, layout fields included. a
mapping naming only what the layout had no room for would be an empty answer where
the interpreted class gives a full one, so publishing one is what the refusal used
to protect against — and it is why the published mapping is not merely the overflow
dict.

the layout stays the storage and a published `__dict__` is a real `dict` that every
write to the instance updates, so a reference held across a later write cannot go
stale, and `isinstance(vars(o), dict)` holds for the code that tests it. the mapping
is installed in the instance's dict word, which is what lets python's own attribute
machinery put a stray name straight into it. a field write pays one test of that word,
and so does a field read of a class something extends, which compiled code reads at its
offset only where the word holds no dict naming the field otherwise than the layout — see
[an instance's `__class__` reassigned](#an-instances-__class__-reassigned). an instance
whose word holds a dict, a mapping handed out or one holding a stray name, pays a lookup of
the field's name in it besides, which is several times what the read costs without one,
and still about half of a read through the attribute. a read of a class nothing extends
pays nothing.

one difference is loud: `type(vars(o))` names the mapping rather than `dict`.

the other is that `o.__dict__ = d` copies `d` rather than installing it, because the
layout is the storage. the copy is python's replacement in every other respect: the
object lets go of everything it held, a mapping held from before goes on saying what
the object held, the names stand in the order `d` holds them, and `d` is read as a dict,
so none of a subclass's own methods run. what tells the two apart is `d` itself, held
afterwards:

```python
d = {"k": 1}
o.__dict__ = d
o.__dict__ is d  # python: True; compiled: False
d["k"] = 2
o.k  # python: 2; compiled: 1
o.n = 3
"n" in d  # python: True; compiled: False
```

a subclass of `dict` is the same case: `type(o.__dict__)` names the mapping rather than
the subclass, so its methods do not run for `o.__dict__[k] = v` where python's would.
python's attribute access asks none of them, so `o.k` and `o.k = v` agree. installing `d`
would mean the object's fields living in a mapping that anything can write to without
the object seeing it, which is the cost the layout exists to avoid.

an entry naming a field is a write of that field, so a value the field's declared type
does not hold is refused with `TypeError`, as any write of the field refuses it, where
python's replacement takes it. the object is then left as it was.

`del o.__dict__` lets go of the dict as python's does: every attribute is gone, a read
of a field raises `AttributeError` and a write sets it again.

a field is deleted as python deletes an attribute — `del o.f` from this module or from any
other, `del o.__dict__[f]` or `o.__dict__.clear()` — because every field has the state an
instance `__init__` never ran on is in, and a delete puts it back there. a read then
raises `AttributeError` in python's words, and a later write sets the field again. a
compiled function that has seen a field asks again once python code can have run, since
that code may have deleted it. a clear lets go of what it removed only once every name is
gone, as python's does, so a `__del__` that runs then finds the object already cleared.

the invariant is checked once more where every attribute write passes, rather
than only where the fields are worked out: a write of a name nothing in the
receiver's layout chain holds declines instead of reaching for the dynamic form.

method dispatch has three speeds, chosen statically:

| receiver                                 | dispatch                                |
| ---------------------------------------- | --------------------------------------- |
| a `final` class, or a devirtualized call | a direct C call                         |
| a `sealed` base                          | a switch on the tag, then a direct call |
| anything else in the unit                | a vtable index                          |
| anything outside the unit                | `PyObject_GetAttr` + call               |

the vtable is a per-class array of function pointers laid out so that a subclass
extends its base's table, giving constant-time dispatch with no hashing

### traits, and multiple inheritance

full multiple inheritance does not have a fixed-offset layout, so it is not
supported for native classes. the supported subset:

- single inheritance from another native class
- any number of **trait** bases — classes with no instance layout of their own.
    a `protocol class` with only methods is a trait by construction, and
    basedpython uses protocols where python would reach for a mixin
- the non-native bases mypyc allows (`object`, `dict`, `BaseException` and its
    common subclasses)

trait method calls go through a small per-trait dispatch table. a class that
needs anything else becomes a **boxed class** and loses the layout optimizations
but keeps working

### how a type is built at import

a class on bases outside the module has three constructions open to it, and which
one applies is settled at import rather than when the C is written — only the
running interpreter knows what a base name resolved to. the bases are put through
`__mro_entries__` first, which is what a `class` statement does before anything
else, and then:

| construction                           | when                                       | what it costs                          |
| -------------------------------------- | ------------------------------------------ | -------------------------------------- |
| `PyType_FromSpecWithBases`             | every base's metaclass is `type`           | nothing — the slots are this module's  |
| `meta(name, bases, namespace, **kwds)` | anything else, if the class adds no fields | the instance layout, and slot dispatch |
| the interpreted definition             | a class with fields that cannot use a spec | the compiled methods go unused         |

a spec gives the type it builds `type` for a metaclass, so a base with any other
one is a conflict python rejects; and a spec has nowhere to put a class keyword.
`PyType_FromMetaclass` is not a way around either, because it refuses a metaclass
that overrides `__new__` — which `ABCMeta` does.

calling the metaclass is the general construction, and the methods go **in the
namespace it is handed** rather than onto the finished type. both halves of that
matter. `type.__new__` runs the same slot fixup a class statement does, so a
`__repr__` written in the class body fills `tp_repr` with no adapter of ours — and
every other dunder python knows comes with it. and a metaclass that reads the
namespace, such as an `ABCMeta` deciding which of the base's abstract methods this
class left abstract, sees what the class actually defines.

what it gives up is the layout: how big an instance is becomes the metaclass's
answer, so a class with fields of its own has nowhere to keep them and declines.
a method **decorator** is the other limit — it is applied to the finished type,
after the metaclass has already decided, so a class with one keeps the spec

a **class-level constant** is the same limit reached from the other side. its
value comes from the interpreted definition, which evaluated it at class
definition time, and module init copies it onto the finished type — which keeps
the object identical between the two builds, and under `type` is exactly right.
a metaclass that *makes* something of what the body wrote never sees it: an
`EnumType` handed a memberless namespace declares no members, and the copy then
lands them in the type's dict behind its back, so `FlagBoundary.STRICT` answers
while `_member_names_` is empty. feeding the interpreted twin's finished
attributes into the namespace instead does not rescue it either, because the
metaclass would build *new* members and every reference the module body already
took would still name the old ones. so a class with any constant keeps the spec,
and falls back to the interpreted definition where the bases deny it one

the module body has already made every class once, and `type.__new__` hands each class it
makes to the first `__init_subclass__` up its mro, so the one run python makes of that hook
was handed the class the module body made. neither construction of ours can stand in for
it. calling the metaclass makes the class a **second time** and runs the hook again, so a
hook that keeps a registry would hold two classes, the first of them not the one the module
publishes. a spec runs **no** hook, so a hook that kept the class it was handed, in a
registry, a `weakref.WeakSet` or by its `id`, would hold a class the module no longer
publishes. so a class a base's `__init_subclass__` is handed, other than `object`'s, is
left to the definition the module body made, which is the class the hook's one run was
given. where the hook is written in the same module the build turns the class down,
whichever construction it would have had; where it comes from anywhere else, a class the
metaclass builds asks at import what the bases turned out to be and hands the interpreted
definition back

### what a method decorator is handed

a class body hands a decorator the **function** it defined, and a python function
carries a `__dict__`. `abc.abstractmethod` is the shape that depends on it: it
writes `__isabstractmethod__` onto its argument and hands that same object back.
a compiled method is a method descriptor, which takes no attributes at all, so
handing one straight to a decorator would raise where the interpreted twin does
not — the substitution, rather than the decorator, is what would fail.

so a decorated method is handed the descriptor with a `__dict__` on it: callable,
binding, and writable, which is the whole of what a decorator asks of a function.
only a *decorated* method is wrapped — an ordinary one keeps the descriptor and
the direct call. a method's decorators are then folded onto that one object and
the result written once, so the type never holds a half-decorated method, which
is also what a class body does

a class whose construction fell back to the interpreted definition is skipped: the
`def`s the fallback ran already carry their decorators, and applying them a second
time would wrap twice

### how many times a decorator runs

python evaluates a decorator **once**, where the definition stands. the twin is
what stands there, so the twin evaluates it — and module init then evaluates the
same decorator a second time over the native definition that replaced the twin's.
the name each definition ends up bound to is right either way, so nothing shows
but the side effect: `@register` puts two entries in its registry, `@count_them`
counts one function twice

for a module-level **function** and a module-level **class** the decorator is
therefore blanked out of the source the twin runs, so init's is the only
evaluation. blanking rather than cutting keeps every line where it was, which is
what a traceback through the twin quotes

that leaves a window: from the twin's `def` or `class` to the moment init reaches
it, the name holds a definition nothing has decorated yet. only the module's own
body can look — everything else runs after init — so a definition whose name that
body reads **declines** rather than be compiled and decorated twice. the reads
followed are the ones the body makes as it runs, plus, transitively, everything
held behind any definition it names: `TABLE = f()` reads directly,
`def g(): return f()` called at import reads just the same. an annotation counts
only where python evaluates one, so a module with
`from __future__ import annotations` may name a class in a signature freely

a **method's** decorator cannot be blanked the same way. it is not only a side
effect that would move: the class construction itself reads what the decorator
wrote, and `ABCMeta` is the case — it computes `__abstractmethods__` from the
namespace the body left, so taking `@abstractmethod` out of the twin empties that
set on every class whose construction falls back to the interpreted definition.

so the decorated method is carried *across* from the twin instead of being
decorated again. a method's decorators run **inside** the class body, which means
the body already holds the decorator's answer, and taking it is what makes the
single evaluation the only one. the rule is one rule rather than a branch: **take
the body's answer where there is one, apply the decorators where there is not** —
and the second case is not a second application, because the double is *caused* by
a body having run them, and a class with no interpreted `class` statement never
ran any

the price is that such a method is the interpreted one: a decorator is handed
whatever the body gave it, and there is no way to hand it the native method
without calling it again. an undecorated method is untouched and stays native,
which is where a compiled class's speed lives. `type(C.g)` then answers
`function`, which is also what python answers — so the change removed a second
divergence rather than adding one

the exception is a decorator known to do nothing but mark what it is handed:
`typing.override`, `typing.final` and `abc.abstractmethod`, their
`typing_extensions` spellings, and the `override`, `final` and `abstract`
modifiers the transpiler writes out as them. each hands back the very function
it was given with one attribute written onto it, so the body's answer differs
from a fresh `def` only in its `__dict__`. the compiled method takes a copy of
that dict and is installed in its place, so an idiomatic override is compiled,
answers `__override__` as python's does, and is reached by the same direct
dispatch an undecorated method is. which decorator it is comes from what the
decorator expression resolves to, never from how it is spelled: a module's own
`def override(f)` is an arbitrary decorator like any other. on a class built by
calling its metaclass, the body's marked function is still what goes into the
namespace — so `ABCMeta` counts an `@abstractmethod` exactly as it does off a
`class` statement — and the compiled method replaces it on the finished type

a method whose name the class body binds a second time takes the body's answer
too, with or without decorators. `m = other` below `def m`, `x = (m := other)`
anywhere in the body, and `m = other` *above* `def m` all leave python's class
holding what the last binding left — `other` for the first two, the `def`'s own
function for the third — and that object is copied across the way a class-level
constant is, so the class answers with it and a call through a typed receiver
looks the name up instead of calling the compiled `def`. `m = n`, naming a
sibling method, therefore publishes the compiled `n` under both names. a dunder
the body binds again declines instead, because its type slot is filled from the
`def` whatever the dict ends up holding

the report counts such a method where it runs. its body is still lowered and
emitted, and it used to be counted as compiled with it; `--annotate`, the
decline count `by compile` prints and `require-native` now all list it as left
to the interpreted definition, along with the closures and generator frames only
it makes, since a frame that never runs builds none of them

### boxed classes and interpreted fallbacks

a construct with no native lowering is not a compile error. the module emits its
transpiled python source as a string constant, `exec`s it during module init,
and stores the resulting object in the module namespace. compiled callers reach
it through the `python` calling convention

this is what makes [total language coverage](plan.md#coverage-escape-hatches)
achievable on day one: an unsupported decorator, an exotic metaclass, or a
feature we have not lowered yet costs speed in that one place and nothing
anywhere else

a class left to the interpreted definition takes its base with it. the
interpreted `class` statement builds on whatever the base name resolves to, which
is the type this module emitted — and that is a subclass an emitted type cannot
have: its static type object refuses to be a base at all, and the direct method
call reads that refusal as proof no override exists. so a base an interpreted
class extends is left interpreted too, and `by compile --verbose` names the
subclass that caused it

#### when one class's refusal is the whole module's

a class that keeps its fields **past a base's instance** is the one shape with no
second construction to try. the storage is appended by the type spec, and the only
way to reach it is an offset into an instance that spec's type allocates — so
every compiled read and write of a field is a read of a layout the interpreted
definition does not have. its instances stop where the base's do, and the write
lands past the end of the object.

the spec can refuse. the base may be a heap type, whose deallocator picks what to
chain to from `Py_TYPE(self)` and comes straight back to ours; or carry a
metaclass, which a spec has no way to give the type it builds; or keep its
`__dict__` at an offset the appended layout has no room for. module init builds
these before it installs anything of its own precisely so that it can give up
there — the interpreted definition has already built the whole module, and leaving
it standing is a module that is merely slow rather than a mixture that is wrong.

but that refusal is only *necessary* where some compiled code that **still runs**
would have read one of these instances. so the question is not asked of one class
at a time: module init works out the largest family of classes it could leave
interpreted together, and refuses only where even that is not enough. a class in
that family is installed behind a test of every class it reaches, and where one of
them refused, none of them is installed — the whole family keeps the definitions
the module body built, and every compiled function in the module goes on standing.

a class is out of the family, and its refusal is the module's again, when
something outside the family reaches into it. what counts as reaching is
deliberately wide, because missing one costs a wrong answer or a segfault where an
extra one costs only the whole-module refusal that was already the answer:

- any operation naming the class — a construction, a field read or write, a cell,
    a closure, the class object itself, a direct call to one of its methods
- any register, return or field **typed** as an instance of it
- any class **naming it as a base**. that reference is read while the other class's
    type is built, whether or not an instance of either is ever made, so it holds
    however little else runs

the wait a class in the family is installed behind is transitive, for the reason
that makes an outside reader fatal in the first place: one compiled method calls
another's emitted body directly, with no type object in between. so installing a
class whose method calls a method that reads a class that stood down is as wrong as
reading it directly.

the base relation is followed **both** ways. a class left interpreted while its
base's emitted type took the base's name is standing on an orphaned copy of it, and
`isinstance` answers False against that name where python answers True with nothing
reported — so a whole inheritance family goes in or out together.

a generator method's state object and a nested function's closure environment are
each a class of their own. a state object holds the `self` it was made from, and an
environment holds it where a function nested in the method reads a name from further up
than the method — and holding it names the class exactly as any other reader would.
neither is in the namespace
under any name and neither is built by anything but the methods of the class it
belongs to, so where that class has no type they are never constructed: they are
part of the family rather than a reason to refuse.

`asyncio.unix_events` is the shape this is for. `_UnixSubprocessTransport` stands
on a heap base from another module and can never be built, and
`_UnixSelectorEventLoop._make_subprocess_transport` names it — so it used to take
`PidfdChildWatcher`, `_UnixDefaultEventLoopPolicy` and every compiled function in
the module down with it. the two event-loop classes stand on heap bases of their
own and cannot be built either, so the family stands down and the rest of the
module compiles.

what is **not** recovered is a module that cannot answer for its own classes at
all. `logging.handlers` writes fourteen handlers on `logging`'s own heap types, and
none of them installs — but the reason is `DatagramHandler.__init__` writing
`self.closeOnError`, a field its base declares, through the dynamic form. that is
the guard above, and while a module holds one the whole-module answer stands
however little else reads the class

#### the twin arrives compiled

parsing that source is most of what importing a compiled module costs — a
stdlib-sized module is milliseconds of it, enough that a compiled module could
import slower than the `.py` it came from. so the build asks the target
interpreter to compile the twin once and embeds the code object beside the
source. an import reads that instead: `argparse` goes from 6.6ms to 0.31ms and
`_pydecimal` from 11.2ms to 0.52ms

a code object is only good for the interpreter that wrote it, so the artefact
records two things about the one that did and the runtime checks both before
using it:

- the **bytecode magic**, cpython's own answer to the same question — it is what
    makes an upgraded interpreter regenerate a `.pyc` rather than misread one.
    handing 3.14 a code object 3.13 wrote segfaults the process, so this is not a
    tidiness check
- the **optimization level**, because `-O` takes `assert` out of the bytecode and
    `-OO` takes docstrings too. the twin has always been compiled by the importing
    interpreter, so `python -O` has always meant `-O` for it, and a code object
    compiled at the build's level would quietly stop meaning that

either mismatch sends the import back to the source, which is slower and is the
same program. a code object that passes both checks and then will not read is a
broken artefact rather than a mismatched one, and fails the import

## integers

`int` is `CPyTagged`: a pointer-sized word where an even value is a small
integer shifted left by one, and an odd value is a tagged `PyLongObject *`.
arithmetic is a fast path plus an overflow branch into the boxed path.
arbitrary precision is preserved

where a [range proves it](optimizations.md#ranges-from-the-type-system), an
integer is a plain `int8_t`…`int64_t` with no tag and no overflow branch. this
is the representation the numeric loops actually want, and the annotations that
select it are ordinary basedpython

### `bool` and `int` subclasses

a short is always an exact `int`. a `bool`, or an instance of any other `int`
subclass, is held behind the pointer as the object itself, whatever its value — so
the pointer means "an exact `int` too wide to be short, or a subclass", never just
"too wide". that is what keeps python's answers:

```python
class Id(int):
    def __repr__(self) -> str:
        return f"Id({int(self)})"

def first(xs: list[int]) -> int:
    return xs[0]

first([True])   # True, not 1
first([Id(5)])  # Id(5), not 5
```

and every operation on such a value is its type's own method: `+`, `-`, `==`, `<`,
`hash`, `repr`, `str`, a format, `-x`, `+x`, `~x`, truthiness (`__bool__`, never
`!= 0`), and an `int` on the left of a mixed `int`/`float` operation. a short never
reaches any of them, so the fast paths are unchanged. a counted `range` reads its
bounds through `operator.index`, which copies a subclass to the plain `int` of its
value, as `range` itself does

mypyc narrows every `int` to its value at the boundary and so answers `1` and `5`
above; this compiler used to do the same

an augmented assignment asks for the in-place method first, as python does. `int`
and `bool` have no in-place methods, so `x += 1` is the plain operator's fast path
while both sides are shorts, and only the slow path offers the left operand its
`__iadd__` — or `__isub__`, `__imul__` and the rest — before its `__add__`:

```python
class Acc(int):
    def __add__(self, other: int) -> "Acc":
        return Acc(int(self) + other)

    def __iadd__(self, other: int) -> "Acc":
        return Acc(int(self) + 2 * other)

def bump(xs: list[int]) -> int:
    x = xs[0]
    x += 1          # Acc.__iadd__, as in python: Acc(3)
    return x

bump([Acc(1)])
```

`//=`, `%=`, `**=`, `<<=` and `>>=` ask whether the left operand is an exact `int`
before they take the plain operator's path, which is one more test on a short

such a value can have a `__del__`, so it is let go of when python lets go of it. a
tuple of `int`s nothing reads goes on holding its elements until python's would have
gone, and lets them go last to first; a name an element was taken out of a tuple into
holds it for as long as the name does:

```python
def ints(f) -> tuple[int, int]:
    return f(1), f(2)


def discarded(f) -> None:
    ints(f)         # the second element's `__del__` runs first, as in python


def kept(f) -> int:
    head, part = split(f)
    total = part + 1
    log("kept")     # `part`'s `__del__` runs after this, as in python
    return total
```

the tuple is held as the struct of its elements rather than as an object, so holding it
allocates nothing. what it still costs is a reference taken and given back per element:
the `tuples` benchmark, which builds `pair = (whole, part)` in its loop and reads only
the elements, retires 15% more instructions for it (10.2M to 11.7M a call), and `pairs`
2.4% more. no other benchmark's compiled functions changed

## floats, strings, tuples

- **`float`** is an unboxed `double` wherever it is not stored in an
    `object`-typed slot. `.by`'s
    [exact float typing](../../basedpython/features/no-number-promotions.md) means no
    int-check guards
- **`str`** stays a `PyUnicodeObject`, with direct access to its internal
    representation for length, indexing, and comparison. grapheme-level
    operations go to the rust segmenter
    ([intrinsics](optimizations.md#intrinsics))
- **`Character`** is a `str` subclass at the boundary, but a register holding one
    inside compiled code may be a `u32` code point plus a cluster length, boxed
    only when it escapes
- **fixed-length tuples** are unboxed C structs. `(count: int, total: int)` — an
    [anonymous named tuple](../../basedpython/features/anonymous-named-tuple.md) — is two
    machine words in registers, not an allocation. variable-length `tuple[T, ...]`
    stays a real tuple object

## reference counting

BIR is written with **ownership as a property of each register**, with one
exception: **a parameter is borrowed**. the caller keeps ownership of an argument
for the duration of the call, so a native call site needs no retain and the
callee must not release a parameter on the way out.

> ⚠️ this was learned the hard way. releasing arguments in *both* the python
> wrapper and the callee's cleanup is a double-release that survives almost every
> test, because the caller usually holds its own reference to what it passed. it
> is fatal for a temporary — `f([1, 2])` segfaults — and silent for `f(1)`,
> because a small int is unrefcounted.

the exception has an exception: a parameter the body *reassigns* would have its
incoming value released by that write, so such a parameter is retained on entry
and released like any other register.

the refcount pass (pass 18) inserts the operations. the pass is not a heuristic — it
is a dataflow analysis over ownership, and the verifier rejects a function whose
paths are not balanced

three refinements over the baseline:

- **borrowed registers.** a register that provably lives no longer than an owning
    one holds no reference. mypyc infers these locally; a `local` parameter
    declares one that survives the call boundary
    ([escape analysis](optimizations.md#escape-analysis-that-crosses-calls))
- **immortals.** `None`, `True`, `False`, small ints and interned literals are
    immortal in cpython 3.12+, so their `IncRef` is a no-op the emitter drops
- **stack-allocated values** have no refcount at all
    ([stack allocation](optimizations.md#stack-allocation))

### free-threaded builds

`IncRef` / `DecRef` are abstract in BIR; the emitter picks the discipline for
the build being targeted. on a free-threaded build, a value proven thread-local
by `local` keeps biased (non-atomic) refcounting, and a `frozen` value can be
immortalized outright. the analysis that decides this is the same escape
analysis used for stack allocation, so free-threading support is mostly a
lowering choice rather than a second body of work — provided the abstraction is
taken now, which is why [technology](technology.md#free-threading-is-a-design-constraint-now-not-a-migration-later)
insists on it

## exceptions

the model is cpython's: raise sets the thread's current exception and the callee
returns an error value; the caller checks and propagates

what basedpython adds is that the check is *typed*
([error-path elision](optimizations.md#error-path-elision)):

| callee's `raises` set | after the call                                   |
| --------------------- | ------------------------------------------------ |
| `Never`               | nothing emitted                                  |
| a single class        | one sentinel test, one known handler target      |
| a union               | one sentinel test, then a switch on the tag      |
| `...`                 | today's behaviour — test and generic propagation |

`try` / `except` / `finally` lower to explicit CFG edges in pass 17. `finally`
blocks are duplicated along each exit path rather than implemented with a
saved-state trampoline, which is what lets the C compiler optimize the normal
path without the exceptional one weighing on it

### tracebacks

a compiled frame is not a python frame, so a naive traceback would skip it.
python adds an entry for each frame an exception is raised in or passes through, and
a compiled function adds the same entry on the path its failure takes: the file, the
function and the line the failing operation was written on. the entry is cold — the
code object behind it is built the first time an exception passes that point and
kept, and only the frame it hangs off is made each time — so a function that does not
raise pays nothing for it. putting back an exception the frame already holds, as a
bare `raise` does, adds no entry, as in python

`by run` already rewrites tracebacks from transpiled `.py` lines back to `.by`
lines. compiled frames carry `.by` lines directly, so the same rendering path
serves both and the user sees no difference

## module initialization

a compiled module's `PyInit_` function, in order:

1. create the module object (multi-phase init, PEP 489)
1. create native type objects and populate vtables
1. run any `exec`'d [interpreted fallbacks](#boxed-classes-and-interpreted-fallbacks)
1. execute module-level statements as compiled code
1. publish the module namespace

module-level `let` bindings are [`Final`](../../basedpython/features/modifiers.md), so they
are early-bound: a reference from a compiled function reads a static slot rather
than doing a namespace lookup

a non-`let` module global keeps late binding, and a builtin is late-bound too — a
module that rebinds `str` is obeyed. so is a call to one of the module's own functions,
which goes straight to its native entry only while the name still holds the function the
module published, and while nothing about that function has been reassigned. each call site remembers what its name last
resolved to, and re-derives it whenever any namespace has been written to since,
which a dict watcher on those namespaces is what says. so the binding is still
looked up rather than assumed, and looking it up again is what a rebinding costs
rather than what every read costs

the builtins a compiled function falls back to are the ones the module it was
defined in was imported with, which is where python looks too — a caller standing
in a builtins namespace of its own does not redirect it

from python 3.15 an [import that waits for its first read](../../basedpython/features/lazy-imports.md)
is python's own `lazy import`, and a module's namespace holds a placeholder under the name
until something reads it. a compiled read that finds one has the interpreter read the name
in that namespace. so what is imported, when, what replaces the placeholder and what a
failed or circular import raises are python's own answers. the frame python would show for
that read is the compiled function's, but code that walks the frames *while* the import
runs finds one more, for the read itself:

```python
# in the module being imported, on 3.15
import sys

sys._getframe(1).f_code.co_filename  # python: the file of the reader; compiled: '<string>'
```

a call reads what it calls before it works out the arguments where that name is one an
import binds, since that read is what can import it. an attribute is read off its owner
after the arguments, as every compiled method call reads it: `pkg.area(size())` imports
`pkg` first, and what `pkg` itself holds lazily under `area` once `size()` has run

installing a native definition writes over the name the fallback left behind,
which is that definition only while nothing rebound it. the singleton idiom
rebinds it:

```python
class _not_given:
    def __repr__(self):
        return '<not given>'

_not_given = _not_given()
```

the name holds an *instance* by the time init runs, so putting the class back
there is a wrong answer rather than a missing one. a definition whose name the
module body binds again afterwards is declined and stays interpreted. a binding
that comes *before* it is the ordinary forward declaration, which the definition
itself overwrites

### what else was holding the twin

installing a type over the name its twin left behind fixes that one name. it does
not fix anything *else* that captured the twin while the fallback body ran — and
by then the body has run in full, so plenty has.

the twin and its replacement are different objects, so every one of those holders
is stale, and the failure is silent: the value still works, it is just not the
object the name now means. an identity test is where it shows up.

```python
class Empty: pass

def f(ann=Empty):
    return ann is Empty       # python says True
```

the default was evaluated where the `def` stands — inside the fallback body,
before the type existed — so it held the twin, while `Empty` in the body reads the
name and gets the replacement. this is what made a compiled `inspect` render
`Signature()` as `() -> _empty`.

so the substitution is made everywhere a twin can still be held:

| holder                                        | when it is moved                              |
| --------------------------------------------- | --------------------------------------------- |
| a module-level name bound to the twin         | `By_RemapTwinAliases`                         |
| a class-level constant                        | `By_CopyClassConstant`, as the class is built |
| an attribute carried across                   | `By_AdoptTwinAttributes`                      |
| a retained interpreted definition's defaults  | `By_RemapTwinDefaults`, one call per handle   |
| a declined class's own methods and attributes | the same walk, one step in                    |

an instance the body built with one of those classes is moved too: an instance of the
emitted type is allocated without running a constructor, and the state the twin's
instance holds is handed over field by field, the way `object.__setattr__` writes it —
past any `__setattr__` the class wrote, so a `frozen data class` moves like any other.
the move is remembered, so every holder of the one instance ends up holding the one
replacement. a key of a dict moves the same way, and the dict is keyed again in the order
it held its keys, so a table the body built answers a key the compiled class makes:

```python
frozen data class Pair:
    x: int
    y: int


ORIGIN: Final = Pair(0, 0)
TABLE = {Pair(1, 2): "a"}

isinstance(ORIGIN, Pair)  # both: True
TABLE[Pair(1, 2)]  # both: "a"
```

a member of a set moves too. one whose replacement hashes as it did takes its own entry,
so the set iterates in the order it did. where one hashes differently — an instance hashed
on its identity — the set is built again from its members and iterates in whatever order
that gives, as python's did in the order the members' addresses gave it. a subclass of
`dict` or `set` moves the same way where every write it has is its base's own.

a subclass of `list`, `dict`, `set` or `bytearray` is written in place as well: its instance
dict is settled as any dict is, beside what it holds as its base, so a name on the instance
naming a class of the module names the compiled class. a `__slots__` entry of a subclass of
any of these, or of `tuple` or `frozenset`, is settled the same way, and so is a field a
subclass written in C names, as `defaultdict` names its `default_factory`:

```python
class Ten:
    pass


Registry = type("Registry", (dict,), {})
registry = Registry()
registry.owner = Ten


class Konst:
    r = registry


Konst.r is registry  # both: True
Konst.r.owner is Ten  # both: True
```

an instance of a `list`, `dict`, `set` or `bytearray` subclass the module compiles is settled
in place the same way, and stays an instance of the interpreted class. a copy of the compiled
class could hold what it holds, but a mutable object is one object to everything holding it,
and a holder settling cannot reach — a bound method, a weak reference, a `memoryview` — would
go on holding the original while the module's names moved to the copy, so a write through one
would not be seen through the other. every holder agrees on the one object instead, and only
its class tells:

```python
class Tags(set):
    pass


tags = Tags({Ten})
add = tags.add
add(2)

Ten in tags  # both: True
2 in tags  # both: True
type(tags) is Tags  # python: True; compiled: False
```

an instance of a class built at runtime over such a compiled subclass stays the instance the
body made in the same way, with what it holds settled in place

a `frozenset` is written in place where every member keeps its hash, which is all its own hash
is made of, so every holder sees the move. where one does not — an instance hashed on its
identity, a class — it cannot be written, and is settled as a copy the way a tuple is, below:
the copy is remembered, so a module-level name holding the frozenset is rebound to it and a
class body that took the same one takes the same copy. membership is then asked of members
hashed as they are now:

```python
class Ten:
    pass


ten = Ten()
FS = frozenset({ten})


class Konst:
    f = FS


Konst.f is FS  # both: True
ten in FS  # both: True
```

a frozenset in a tuple, a tuple in a frozenset and a frozenset in a frozenset are each one copy,
so they agree with each other and with the names holding them. a subclass written in python is
settled as its own class, as a tuple subclass is below, with `frozenset.__new__(cls, members)`,
and an instance of a frozenset subclass the module compiles is moved onto the compiled class.
one declaring `__slots__` keeps state past its members and its dict, so one holding something
that moved is left as the body made it.

a tuple cannot be written at all, so one holding something that moved — an instance, a
class, a function the module replaced — is settled as a copy. the copy is remembered the way
a moved instance is, so a module-level name holding the tuple is rebound to it and a class
body that took the same tuple takes the same copy:

```python
class Ten:
    pass


KINDS = (Ten, int)


class Konst:
    kinds = KINDS


Konst.kinds is KINDS  # both: True
isinstance(Ten(), KINDS)  # both: True
```

the copy is of the tuple's own class. a subclass written in python holds its items and its
instance dict and nothing else, so the dict is settled in place, and only an item that moved
makes a new instance: `tuple.__new__(cls, items)`, handed what the old one's dict held. that
is what the class's own `__new__` ends up calling, without running a constructor a second
time or needing to know its arguments, so a `namedtuple`, whose `__new__` takes the items one
by one, comes out a `namedtuple`. an instance of a tuple subclass the module compiles is moved
onto the compiled class the same way, whether an item moved or not.

what can still tell is anything holding the tuple, or a frozenset that was copied, that is not
settled — an object of a class from outside the module, say. it goes on holding the original, items and all, so its `is`
against the module's name answers False where python's answers True, and so does an `id()`
taken while the body ran:

```python
NS = types.SimpleNamespace(kinds=KINDS)

NS.kinds is KINDS  # python: True; compiled: False
```

a tuple subclass written in C may keep fields past its items — `time.struct_time` keeps the
ones it does not index — so it cannot be made again from them, and one holding something
that moved is left as the body made it. one holding nothing that moved is the instance itself,
so a tuple holding it beside a class of the module is still settled:

```python
STAMP = time.struct_time((Ten, 2, 3, 4, 5, 6, 7, 8, 9))

STAMP[0] is Ten  # python: True; compiled: False
```

what is still left as the body left it is a key of a dict, or a member of a set, whose class
writes one of its own — `OrderedDict` keeps its order in a list beside the table, and a
write past that would leave the two disagreeing. those still hold the interpreted class's
instance:

```python
ORDERED = OrderedDict({Pair(1, 2): "a"})

ORDERED[Pair(1, 2)]  # python: "a"; compiled: KeyError
```

a type the body wrote with type arguments, or as a union, is left as the body made it as
well. python has no way to write one, and none to find everything that holds one or is keyed
on it, so a name rebound to another would stop agreeing with the rest. what holds one goes on
agreeing with everything else the body gave it to, and it names the interpreted class:

```python
class Box[T]:
    pass


class Circle:
    pass


class Square:
    pass


IntBox = Box[int]
Shape = Circle | Square
KINDS = (IntBox, int)

KINDS[0] is IntBox  # both: True
IntBox is Box[int]  # python: True; compiled: False
isinstance(IntBox(), Box)  # python: True; compiled: False
isinstance(Circle(), Shape)  # python: True; compiled: False
```

a `type` statement evaluates what it names when it is first read, so one the body does not
read itself names the compiled classes, and so does a type a compiled function evaluates.

a class's annotations are the exception. the mapping is carried whole or not at all, so
leaving a type in it as the body made it would leave the class with no `__annotations__`.
each such type is made again instead, with the compiled classes in place of the interpreted
ones — a `typing` alias by the recipe it pickles with, `list[Circle]` by subscripting and
`Circle | None` with `|` — so an annotation names what the module's names do. the one it
holds is then not the object a module-level name for the same type holds, and does not equal
it either, since that one still names the interpreted class:

```python
from typing import Optional


class Circle:
    pass


MaybeCircle = Optional[Circle]


class Holder:
    shape: Optional[Circle]
    alias: MaybeCircle


Holder.__annotations__["shape"] == Optional[Circle]  # both: True
Holder.__annotations__["alias"] is MaybeCircle  # python: True; compiled: False
```

a special form, a type variable, a `NewType` or a `type` statement's alias defined at the
top of a module is held as itself, being the very object its name holds. an annotation
with no known way into what it holds still leaves its class with no `__annotations__`,
whether or not it holds a class of the module: a type variable defined in a class body is
one, and so is an `Annotated` whose metadata is an instance of a class

from python 3.15 the annotations of a class can name what a lazy import binds, and making
them again at import would import it there. a class whose annotations name one nothing has
read yet is left to work them out when it is first asked, as python does. each name in them
means then what the module's names do, so one written through a module-level alias
is the alias itself, and still names the interpreted class

a `property` cannot be written, and a copy of one is not the same value: it would lose the
name a class body gave it, which its no-setter error quotes, and whether its doc came off
the getter. so a compiled class holds the very `property` the body made, and a getter or
setter the body defined at module level stays the interpreted definition the `property` was
handed. the two call the same way, so only `is` against the function's name differs, as it
does through the module's own name for the `property`:

```python
def _get(self) -> int:
    return 1


shown = property(_get)


class Box:
    value = shown


Box.__dict__["value"] is shown  # both: True
Box.value.fget is _get  # python: True; compiled: False
```

a `property` holding a class or an instance the module replaced cannot keep it, and its
class holds a copy holding the replacement instead, which does not have the name a class
body gave the original

a value with no known way into what it holds — a `functools.partial`, a lock, an instance
of a class from another module, a `property` subclass — is kept as the body made it, in a
class body and in an attribute the module body put on the class afterwards alike. it agrees
with every other holder of it, and one that holds a class of the module through what it
cannot be walked into names the interpreted class:

```python
import functools


class Target:
    pass


class Box:
    pass


make = functools.partial(dict, kind=Target)
Box.make = make

Box.make is make  # both: True
Box.make.keywords["kind"] is Target  # python: True; compiled: False
```

so is an instance of one of the module's classes that the emitted layout cannot hold, such
as one built through `__new__` whose `__init__` never ran: it is not moved, and a class it
was put on holds the instance of the interpreted class, as the module's own name does

### what the body wrote over a definition's name

installing a definition is only right while its name still holds what the definition
made. a write the source spells out — `f = g`, `del f` — is seen at build time and the
definition stays interpreted. a write through the namespace object is not:
`globals()["f"] = g`, `globals().update(...)`, a helper handed `globals()`, an `exec`, a
star import of an accelerator module — `operator`'s trailing `from _operator import *` is
the shape. so init asks the name itself, once the body has run:

- a function is published only where its name still holds the function its `def` made,
    told apart by its code object, which is a constant of the module's own. one the body
    wrote over keeps what was written, and every compiled call of it goes through the name
- a class is installed only where its name still holds the class its statement built. one
    the body wrote over leaves the **whole module** as its interpreted definition built it,
    because compiled code reaches a class without going through its name

```python
def f(n: int) -> int:
    return n + 1


def call(n: int) -> int:
    return f(n)


globals()["f"] = lambda n: n - 100

call(1)  # both: -99
```

### checking that what was installed is what was reported

init ends by asking the finished namespace what is in it. for every class the
module publishes:

- the name holds the emitted type, and not the interpreted definition still
    sitting behind it. a class the module decorated is exempt: a decorator is
    arbitrary python handed the class and may publish anything
- `__bases__` holds, by identity, the type this module emitted for each base it
    emitted itself
- `_abc_impl` is the twin's own object, where the twin had one
- every name in the class's method table answers as a descriptor rather than as
    a `function`. a `function` there is the interpreted definition

a failure raises `ImportError` naming the class. it is not a warning, because
each of those is a wrong answer the program has simply not reached yet — a class
standing on an orphaned copy of its base answers `isinstance` False where python
answers True, and a type with an empty registry answers `issubclass(dict, Mapping)` False.

a class the module **stood down** is none of those. the layout guard above
leaves a class interpreted
where installing it would be wrong, and a construction that could not be rebuilt
hands the interpreted definition back to stand as the class — in both cases the
name holding that definition is the answer, not a defect, and the check records
it rather than raising.

the one construction that cannot be handed back alone is a class on a base the module
emitted, beside one from outside or beside a second base of its own — `class ConvertingDict(dict, ConvertingMixin)` in `logging.config`. it is built by calling its
metaclass, and from 3.12 python refuses to lay out a `dict` and a class of ours as one
instance, as it refuses two classes of ours. the definition handed back stands on the
interpreted copy of the base while the base's name already means the emitted type, so
the import stands the **whole module** down there instead: before anything has been
decorated or adopted, every name it installed is given back its interpreted definition,
and the module runs as the interpreted one. whether the bases can be laid out as one is
the interpreter's own rule over whatever their names hold at import, so the build cannot
know it beforehand.

recording is the other half, and it is what the check is for. `--annotate` says
which classes a module *meant* to compile; it cannot say which ones an import
stood a type under, and for most of this project's life the report was read as
though it could. so every published class writes a row — `installed`,
`interpreted`, or `twin` — to the file named by the `BY_INSTALL_CENSUS`
environment variable, and a build that compares those rows against the report is
holding the report to what ran. `scripts/native-sweeps/installcensus.sh` does
exactly that over the corpus.

a property is recorded on its own, as `Class.name` with `property-compiled` or
`property-interpreted`. a class on a base from outside whose metaclass is not
`type` — `class X(abc.ABC)` — installs, but it is built by calling that metaclass,
which is handed the interpreted `property` and keeps it, so the halves the report
counts compiled never run. what the base's name meant is only known at import,
which is why the report cannot say so and the census does.

the check runs once per module at import, never per call, and
`by compile --no-verify-install` leaves it out.

## interoperating with interpreted code

the boundary is symmetric and both directions are guarded

**calling out** — into the stdlib, a third-party package, or an interpreted
module — uses the `python` convention: box the arguments, call, then check the
result against its declared type. that check is not new machinery; it is the
`generic-calls` / `returns` [soundness check](../../basedpython/features/soundness.md) the
transpiled build already inserts. the pleasant consequence is that a wrong
typeshed annotation produces the same `TypeError` in both builds

**being called in** — from interpreted code — enters through the generated
`python` wrapper, which unboxes arguments and checks each against its parameter
type before the native body runs. that is the `parameters` soundness position

**subclassing across the boundary** is off by default: an interpreted class
cannot inherit a native class unless the class opts in, because the subclass
would not have the fixed layout. opting in keeps the native layout for native
callers and falls back to attribute lookup for the interpreted subclass

**pickle and copy** need `__init__` to be callable, or an explicit opt-in, for
the same reason mypyc does — the fixed layout must be initialized. a
`data class` satisfies this automatically

## where compiled code differs from python

each of these is a tradeoff made on purpose, and each names the shape of program
that can tell the two builds apart

### a module function rebound from outside

a compiled call to a function the same module defines goes straight to its native entry
while the name holds the function the module published, and through whatever the name
holds once it does not, so a function rebound, deleted or patched from another module
reaches the module's own compiled callers:

```python
def add(a: int, b: int) -> int:
    return a + b


def run(n: int) -> int:
    total = 0
    i = 0
    while i < n:
        total = add(total, i)
        i = i + 1
    return total


# from another module
from unittest import mock

with mock.patch.object(mod, "add", lambda a, b: 7):
    mod.run(3)  # 7 on both
```

the question costs a load and a test on each such call, which is most of what a call
with a one-line body costs — `calls` takes 43% more instructions than a build that does
not ask — and a write to any name in the module costs a few dozen instructions more,
where the module is told which name it was. `bind-functions-early = true` in the
project's `[tool.ty.compile]` table makes the closed-world assumption instead: a compiled
caller goes on calling the function the module was compiled with, so a program that
rebinds, deletes or patches one of the module's functions, or reassigns its `__code__` or
its defaults, can tell. a call made from python still reaches whatever the name holds, and
the function's own python entry still binds from the defaults it holds:

```python
# built with `bind-functions-early = true`
mod.add = lambda a, b: 100
mod.add(1, 2)  # 100 on both
mod.run(3)  # python: 100; compiled: 3

del mod.add
mod.run(3)  # python: NameError; compiled: 3
```

a call that hands over a list the caller holds as a buffer cannot be made through a
replacement, for the reason a rebound `len` cannot be handed one, and raises
`RuntimeError` the same way:

```python
def count(xs: list[bool]) -> int:
    out = 0
    i = 0
    while i < len(xs):
        if xs[i]:
            out = out + 1
        i = i + 1
    return out


def built(n: int) -> int:
    xs = [i % 2 == 0 for i in range(n)]
    return count(xs)


# from another module
mod.count = lambda xs: len(xs)
mod.built(3)  # python: 3; compiled: RuntimeError
```

a list is handed over as a buffer only to a parameter whose elements are unboxed. in a `.py`
module built without `strict-float`, `float` admits an `int`, so a `list[float]` parameter
holds `int | float` and is handed a `list`, and the replacement is called with it

### a rebound `len` and a list held as a buffer

a list of unboxed values that never leaves its function is held as a buffer
rather than as a `list`. `len` of it is a field read while `len` names the
builtin; a module that rebinds the name has what it rebound called instead, as
python does. a buffer has no `list` to hand over, though, and building one would
be a copy that the replacement could tell apart from the list python would have
passed, by identity or by writing to it. so that one call raises `RuntimeError`
instead:

```python
def total(n: int) -> float:
    xs = [i * 0.5 for i in range(n)]
    out = 0.0
    j = 0
    while j < len(xs):
        out = out + xs[j]
        j = j + 1
    return out


# from another module
mod.len = lambda xs: 1
mod.total(3)  # python: 0.0; compiled: RuntimeError
```

### how deep a recursion goes

a compiled call pushes a C frame rather than a python one, so a compiled module counts
the frames python would have pushed itself, against the interpreter's own recursion
limit: on a call that goes round a cycle of compiled calls, on a compiled method, dunder
or nested function the interpreter calls, and on each step of a compiled generator or
coroutine. a recursion raises `RecursionError` at the depth python raises it, and
`sys.setrecursionlimit` reaches it.

a C frame lives on the thread's stack, where a python frame lives on the heap, so the
stack is watched as well, and a compiled recursion raises `RecursionError` once three
quarters of the stack is used, whatever the limit says. a program that raises the
limit far enough can tell:

```python
def depth(n: int) -> int:
    if n == 0:
        return 0
    return depth(n - 1) + 1


# from another module
import sys

sys.setrecursionlimit(10**7)
mod.depth(500_000)  # python: 500000; compiled: RecursionError
```

a compiled call that goes round no cycle of compiled calls is not counted: it can only
be as deep as the module is long, and counting every call would put a cost on every
call. so a recursion reached through one reaches the limit one frame later for each
such call in front of it:

```python
def nested_depth(n: int) -> int:
    def inner(k: int) -> int:
        if k == 0:
            return 0
        return inner(k - 1) + 1

    return inner(n)  # this call is not counted


# from another module
sys.setrecursionlimit(100)
mod.nested_depth(98)  # python: RecursionError; compiled: 98
```

a construction counts the frame of the `__init__` it runs, as python's does, a generated one
included — made by compiled code, where it goes round a cycle of compiled calls, as any call
is. on 3.11 it also counts python's call of the type, which that version counts against the
same limit. from 3.13 python also specialises a construction a call site makes often, where
the class has no metaclass or `__new__` of its own and its `__init__` is a plain python
function given every argument by position — and, on 3.13, where its instances keep their
attributes inline — and the specialised form takes a second frame for the return from
`__init__`. a compiled class is never constructed that way, and neither is a class written
on one the module extends, so a recursion that goes round through such a construction
reaches the limit a level later for each one. that includes an `__init__` that builds
another instance of its own class, which python specialises once the call inside it is warm:

```python
class Node:
    def __init__(self, f: Callable[[int], int], n: int) -> None:
        self.v = f(n)


# from another module, on 3.13 or later
def down(n):
    return 0 if n == 0 else mod.Node(down, n - 1).v + 1


sys.setrecursionlimit(100)
down(40)  # python: RecursionError; compiled: 40
```

python's own answer moves with how warm the call site is and with how the call is spelled —
`mod.Node(down, n=n - 1)` is not specialised, and counts the one frame — so there is no
one depth to match

`==` and `!=` are one more such call. where the left operand's type has no comparison of
its own, python's answer is whatever the right operand's type says, and a compiled module
asks that type directly instead of going through `PyObject_RichCompare` — which leaves out
the recursion entry that function makes. that entry is against the C stack rather than the
frame count, so it is not what stops a recursion at the limit: a recursion through `__eq__`
stops at the same depth with the same message either way. what it costs is one level of
headroom, once, in a program that has raised the limit far enough for the stack to be the
thing that runs out. measured on 3.13 and 3.14, a recursion through `__eq__` reaches within
one level of the depth the same recursion reaches when the comparison is made to go the
long way round.

counting costs most on a body that does little but recurse — half again the
instructions of a plain `fib` — so `follow-recursion-limit = false` in the project's
`[tool.ty.compile]` table leaves the count out and watches the stack alone. a compiled
recursion then runs until the stack is close to running out, and a program that lowers
the limit, or catches `RecursionError` at a depth it expects, can tell:

```python
sys.setrecursionlimit(100)
mod.depth(200)  # python: RecursionError; compiled with the count off: 200
```

neither setting lets a recursion crash the process

### a function's defaults edited in place

python binds a missing argument from the function object's `__defaults__` and
`__kwdefaults__` as each call is made. a compiled module function is told when either is
reassigned, or its `__code__` is, and from then on every call to it — from python or from
compiled code — goes through the function object and the interpreted definition, given
the defaults the function holds then. an edit made *inside* the `__kwdefaults__` dict is
not a reassignment and nothing reports it, so until the function has been told of one the
defaults it was compiled with go on standing in:

```python
def scaled(a: int, *, scale: int = 1) -> int:
    return a * scale


# from another module
mod.scaled.__kwdefaults__["scale"] = 10
mod.scaled(2)  # python: 20; compiled: 2

mod.scaled.__kwdefaults__ = {"scale": 10}
mod.scaled(2)  # 20 on both, and every edit to that dict is seen from here on
```

watching the dict itself would put a test on every call for a program that almost never
edits it. a function compiled from a module is also published as a closure over its
native entry, so a `__code__` it is given has to close over as many names:
`mod.scaled.__code__ = (lambda a: a).__code__` raises `ValueError` where python takes it

what tells the function is a function watcher, and cpython hands a watcher every function
in the process rather than the ones it cares about. so once a compiled module that watches
its functions has been imported, each function python makes and frees anywhere — a lambda
or a nested `def` made on every pass of a loop, in any module — costs about 70 more
instructions on 3.13 and about 140 more on 3.14, whether or not it is ever edited

python 3.11 has no watchers, and a free-threaded build registers none, so there each
compiled call reads the name and compares the function's `__code__`, `__defaults__` and
`__kwdefaults__` with the objects it was published with. that is a lookup per call, and a
free-threaded build asks it on every trip round a loop as well, since another thread can
rebind the name while the loop runs. the answers are the watchers' but for one shape: a
function given back the very dict it was published with finds it standing again, where the
watchers keep it moved, so an edit made inside that dict meanwhile is not seen:

```python
original = mod.scaled.__kwdefaults__
mod.scaled.__kwdefaults__ = {"scale": 3}
original["scale"] = 10
mod.scaled.__kwdefaults__ = original
mod.scaled(2)  # python: 20; compiled with watchers: 20; compiled without: 2
```

### a field is an attribute of its class

an emitted instance keeps its fields in its layout, and python reaches a field there
through a descriptor the class publishes under the field's name, as it reaches a slot.
so the class answers for a name python's class only holds on its instances:

```python
class Cell:
    def __init__(self, v: int) -> None:
        self.v = v


hasattr(Cell, "v")  # python: False; compiled: True
"v" in vars(Cell)  # python: False; compiled: True, a `getset_descriptor`
```

an instance answers the same either way. a descriptor is the one place a generic attribute
read finds a field held outside a dict, so taking them away would mean a read of every
attribute going through a lookup of the class's own

### the order `vars()` names an instance's attributes in

python's instance dict names each attribute in the order it was last added: a name written
again keeps its place, and one deleted and written again moves to the end. a compiled
instance keeps its fields in its layout, so `vars()`, `__getstate__` and the state `copy`
and `pickle` take name the fields the instance holds first, in the order its class lays
them out, and every other name after them, in the order the dict holds them. the two agree
for an instance whose fields were each first written before any other name and in that
order, as an `__init__` assigning them writes them, and differ wherever a field arrived
later:

```python
class Base:
    def __init__(self) -> None:
        self.x = 1
        self.y = 2


# from another module
o = mod.Base()
del o.x
o.x = 3
list(vars(o))  # python: ['y', 'x']; compiled: ['x', 'y']

o = mod.Base.__new__(mod.Base)
o.extra = 1
o.x = 3
list(vars(o))  # python: ['extra', 'x']; compiled: ['x', 'extra']


class Sub(mod.Base):
    def __init__(self) -> None:
        self.extra = 0
        super().__init__()


list(vars(Sub()))  # python: ['extra', 'x', 'y']; compiled: ['x', 'y', 'extra']
```

a `__dict__` handed out is a mapping of its own, which takes each change from then on in
python's order: with `d = vars(o)` held before `del o.x`, `list(d)`, `vars(o)` and the
copied and pickled state are `['y', 'x']` as python's are. what it starts from is the order
above. keeping python's order everywhere would mean every write of a field asking whether
the field was absent, and where it was, whether the instance holds a later field or any
other name, and handing the instance such a mapping where it does, which would then be
told about every write after

### the name python's messages give a class with a dunder field

python's own messages name a class by the name its `class` statement gave it —
`'Box' object is not callable`, `cannot unpack non-iterable Box object` — and a compiled
class answers the same. a class that writes a field spelled as a dunder is the exception:
it is built as a static type, which carries its module in the name those messages print,
since that name is where a static type's `__module__` is read from. its `__module__`,
`repr` and pickling are python's:

```python
class Tagged:
    def __init__(self, v: int) -> None:
        self.__tag__ = v


mod.Tagged(1)()  # python: TypeError: 'Tagged' object is not callable; compiled: TypeError: 'mod.Tagged' object is not callable
```

a static type is what keeps the dunder a field: a class built the other way reads its
`__module__` and `__doc__` out of its own dict, where such a field's descriptor would stand

### a method is not a `function`

a class holds each method it compiled as a `by.method_descriptor` rather than a
`function`, so `isinstance(C.read, types.FunctionType)` is `False`, and its type is named
`method_descriptor` where python's is named `function`. it binds as a function does, and
what a function says about its `def` — `__module__`, `__qualname__`, `__doc__`,
`__defaults__`, `__kwdefaults__`, `__code__`, `__globals__` and the annotations — is the
interpreted definition's, so `inspect.signature`, `typing.get_type_hints` and
`functools.wraps` read the answers python gives. what it does not answer is
`__closure__`, whose cells would belong to the interpreted definition's class rather than
the compiled one, and an attribute written onto it is kept without changing what a call
runs:

```python
class Scale:
    def get(self, k: int = 3) -> int:
        return k


# from another module
mod.Scale.get.__closure__  # python: None; compiled: AttributeError
mod.Scale.get.__defaults__ = (10,)
mod.Scale().get()  # python: 10; compiled: 3
```

### a dunder a slot answers

a dunder python calls through a type slot — `__init__`, `__eq__`, `__len__` and the rest
— is not one of those methods. the class holds the `wrapper_descriptor` cpython makes for
the slot, which is what `object.__init__` is too, so it says nothing about the `def` it was
compiled from: it has no `__annotations__`, `__defaults__` or `__code__`, its `__doc__` is
the slot's own rather than the docstring, and what reads those reads the slot's own
description instead. `inspect.signature` of the class itself finds no signature at all:

```python
class Point:
    def __init__(self, x: int, y: int = 0) -> None:
        self.x = x
        self.y = y


# from another module
mod.Point.__init__.__annotations__  # python: {'x': int, 'y': int, 'return': None}; compiled: AttributeError
mod.Point.__init__.__doc__  # python: None; compiled: 'Initialize self.  See help(type(self)) for accurate signature.'
typing.get_type_hints(mod.Point.__init__)  # python: {'x': int, 'y': int, 'return': NoneType}; compiled: {}
inspect.signature(mod.Point.__init__)  # python: (self, x: int, y: int = 0) -> None; compiled: (self, /, *args, **kwargs)
inspect.signature(mod.Point)  # python: (x: int, y: int = 0) -> None; compiled: ValueError
```

publishing a method in the slot's place would answer the first three, but cpython then
stops giving the slot to an interpreted subclass, which makes every construction through
one slower, and `inspect.signature(mod.Point)` would answer `(*args, **kwargs)` rather
than raise. answering the class's signature through a `__signature__` of its own would ignore
what the caller asked for: `inspect.signature(mod.Point, eval_str=True)` would hand back
the annotations a `from __future__ import annotations` module left as strings

### one module object for the whole process

a compiled module keeps its namespace, and every memo of a name in it, in state
the whole process shares, so it can stand behind one module object and no more.
importing it again in the same interpreter hands back the module the first import
made, as importing a C extension that keeps no per-module state does. python would
build a second module and run its body again:

```python
import sys
import mod

del sys.modules["mod"]
import mod as again

again is mod  # python: False; compiled: True
```

importing it in a second interpreter — a subinterpreter, legacy or isolated — is
refused with an `ImportError`, since there is no second copy of that state to give
it:

```python
import _interpreters
import mod

sub = _interpreters.create("legacy")
_interpreters.exec(sub, "import mod")  # python: imports; compiled: ImportError
```

### a generator is not python's `generator`

a compiled generator, coroutine or async generator is an object of a type of its
own, named after the function it belongs to, rather than an instance of python's
`generator`, `coroutine` or `async_generator`. it answers every step python's does —
`next`, `send`, `throw`, `close`, `await`, `async for`, running `finally` blocks when
it is closed, collected or dropped — but it carries none of the introspection a
frame object gives python's:

```python
import inspect
from collections.abc import Iterator


def counted(n: int) -> Iterator[int]:
    yield n


g = counted(1)
type(g).__name__  # python: 'generator'; compiled: 'counted$gen'
inspect.isgenerator(g)  # python: True; compiled: False
g.gi_frame  # python: a frame; compiled: AttributeError
```

the same holds for `gi_running`, `gi_code`, `gi_yieldfrom`, `cr_frame`, `cr_await`,
`ag_frame`, and the object's own `__name__` and `__qualname__`. a message python words
after the type's name names the compiled type instead, so
`type(g)()` refuses with `cannot create 'mod.counted$gen' instances` where python
says `cannot create 'generator' instances`

### the three-argument `throw` through an interpreted generator

a compiled frame suspended in `yield from` or `await` hands a `throw` on to the
iterator it is waiting on, as python does. python hands a generator or coroutine of
its own the arguments of the deprecated `throw(type, value, traceback)` form without
calling its `throw` method, which would warn about the deprecated form a second
time. a compiled frame cannot reach that generator any other way, so it builds the
exception out of the three arguments and hands the generator that one exception.
the generator builds the same exception itself when it is the frame that takes the
throw, so the two builds differ only where it is waiting on something in turn — an
iterator with a `throw` of its own is then handed one argument rather than three:

```python
# an interpreted module
class Inner:
    def __iter__(self):
        return self

    def __next__(self):
        return 1

    def throw(self, *args):
        return len(args)


def middle():
    yield from Inner()


# the compiled module
def outer(make: Callable[[], Iterator[object]]) -> Iterator[object]:
    yield from make()


g = outer(middle)
next(g)
g.throw(ValueError, ValueError("x"), None)  # python: 3; compiled: 1
```

for the same reason, arguments the exception cannot be built from — a traceback
argument that is not a traceback, say — are refused at the compiled frame, where
python hands them on unchecked to whatever the interpreted generator is waiting on

### a traceback entry's frame

a traceback through compiled code names the same files, functions and lines python's
does, but the frame each compiled entry hangs off was made for the entry rather than
being the frame the function ran in. its code object has no bytecode, so it carries no
column positions and a formatted traceback prints no `~~^^` markers under the line;
the frame holds no locals; and its code object's `co_firstlineno` is the entry's own
line and `co_qualname` its bare name:

```python
import traceback

try:
    mod.parse("")
except ValueError as e:
    tb = e.__traceback__.tb_next
    tb.tb_frame.f_locals  # python: {'text': '', ...}; compiled: {}
    traceback.print_exception(e)  # python underlines the failing call; compiled does not
```

### writing onto a class nothing extends

a class the module neither extends nor decorates, with no base and no written `__new__`,
is emitted as an immutable type, which is what lets a call reach its compiled methods
directly. python writes to a class through its type, and an immutable type refuses a
write, a replacement or a `del` of an attribute with `TypeError` — so a class written to
once the module has been imported, from a function of its own or from another module,
raises where python's class takes the write. what the module body writes after the
`class` statement lands on the interpreted definition while the module is still being
built, and the compiled class carries it:

```python
class Sealed:
    def read(self) -> int:
        return 1


Sealed.early = lambda self: 2  # both: carried onto the compiled class


def patch() -> None:
    Sealed.late = lambda self: 3


# from another module, once this one is imported
mod.patch()  # python: None; compiled: TypeError: cannot set 'late' attribute of immutable type
mod.Sealed.other = 5  # python: stored; compiled: TypeError
del mod.Sealed.read  # python: deleted; compiled: TypeError
```

a class the module extends, or one the source decorates, is a mutable type and takes the
write as python's does

what the module body writes *over* something the compiled class already answers is not
carried, though. a call, a property read or a field access on such a class goes straight
to the compiled body with no lookup — nothing can change what the class answers once init
is over — so a value the body wrote over a method, a property or a field, or a `del` of
one, would sit in the type's dict where none of those accesses looks. the compiled code
reading the class is fixed by the time the body has run, so the whole module is left as
its interpreted definition built it instead:

```python
class Sealed:
    def read(self) -> int:
        return 1


def call(s: Sealed) -> int:
    return s.read()


Sealed.read = lambda self: 2  # the module runs interpreted: call(Sealed()) is 2 in both
```

a dunder is the same on every class, extended or not: it is what a type slot answers, and
the compiled type's slot is its compiled body. `C.__len__ = f` written in the module body
declines `C` where it is written, and `setattr(C, "__len__", f)`, or a helper the body
calls, is seen once the body has run and leaves the whole module interpreted. a write the
compiled class does answer for — a name the `class` statement never wrote, a class-level
constant, or a method of a class the module extends — is carried, and the module stays
compiled. `type(mod.Other.method).__name__` for a class nothing wrote to tells the two
apart: `function` where the module was left interpreted, `method_descriptor` where it was
not

a `data class` is read the same way, against the class its statement bound rather than the
body the statement wrote: `@dataclass` makes the class again, writing every dunder it
generates and a slot for every field, so what counts as written afterwards is what differs
from the class the decorator handed back. `setattr(Point, "__repr__", f)` after a
`data class Point`, or a write over one of its fields, leaves the module interpreted, and
what the decorator wrote itself does not

### a name written onto a class over a field

python keeps what `__init__` assigns in the instance's dict, where a class holds nothing
under the name. an emitted class keeps it in its layout instead, and reaches it through a
descriptor in the type's dict: the class that lays the field out publishes it, and a class
over that one reaches the same descriptor through its base, as python reaches an instance
attribute through no class at all. so whatever a class comes to hold under a field's name
stands where python's class holds nothing, and once the module body has run, init reads
each class for it:

- a data descriptor — a `property`, or anything else with a `__set__` — over a field a base
    of the module's own lays out is carried onto the class and honoured. compiled code
    reaches a field at its offset only after asking the instance's type, and an instance
    whose type answers the name with anything but the field's own descriptor is read and
    written through the attribute, as python reads and writes it. it is the same whatever
    wrote it: an assignment or a `setattr` in the module body, a class decorator, a
    metaclass's `__prepare__` or `__init__`, an `__init_subclass__` or a `__set_name__`. a
    metaclass whose `__init__` assigns on the class it makes is interpreted, as [what the
    layout is made of](#what-the-layout-is-made-of) says, so a class it makes after import,
    by being called, holds what it assigned too
- anything else, and anything at all over a field the class lays out itself, leaves the
    whole module interpreted

```python
class Base:
    def __init__(self) -> None:
        self.x = 1


class Sub(Base): ...


Sub.x = property(lambda self: 10, lambda self, v: None)  # carried: `Sub().x` is 10 in both
# where the module writes this instead
Base.x = property(lambda self: 10)  # the module runs interpreted
```

the instance's `vars()`, and the state `copy` and `pickle` take from it, name a field only
where the instance holds one, as python's dict does: a field a subclass's `property` took
the write for is left out, and one written before a `property` was put over it is kept. a
write python makes past a value the class holds under the name that is no data descriptor
lands in the instance's dict, as python's does, and that entry is what a read of the field
answers, and what `vars()` names where the layout puts the field, until a write reaching
the field's own descriptor again takes its place

a class decorator moved to module init is not read with the rest: init applies it to the
emitted type itself rather than reading what it did to the interpreted one, so a plain
value it puts over a field reaches the type, and the module stays compiled. python's write
in `__init__` then lands in the instance's dict beside the layout, as it does in python's,
and reads, `vars()` and the state `copy` and `pickle` take answer as python's do:

```python
def default_x(cls):
    cls.x = 0
    return cls


@default_x  # the last statement of its module, so the decorator runs at module init
class Sub(Base):
    def __init__(self) -> None:
        super().__init__()  # `Base.__init__` assigns `self.x`
        self.y = 2


# from another module
vars(mod.Sub())  # both: {'x': 1, 'y': 2}
```

once the module has been imported, a class another class extends takes a write as python's
does, and a data descriptor written onto it, or onto a class over it, is honoured the same
way: `Base.x = property(...)` from another module reaches every instance of `Base` and of
the classes over it. a plain value is not. written over a field after import, it stands
where python looks in the instance's dict, and an instance already holding the field
answers with the value rather than its own, or, read by compiled code expecting the
field's type, raises `TypeError` where the value is not one. an instance made afterwards
keeps the field in its dict beside the layout and answers as python's does:

```python
# from another module, once `mod` has been imported
o = mod.Base()
mod.Base.x = 5
o.x  # python: 1; compiled: 5
mod.Base().x  # both: 1
```

### a class another module derives from

a class another module of the project derives from is emitted as a mutable type, which
python can derive from, and the other module's class is built on it once this module has
been imported. the build reads every module's `import` and `class` statements to find
those, and leaves such a class to its interpreted definition where what derives from it
could not stand on the emitted type: where it names another base beside it, or binds the
name of one of its fields, and where the other module can run while this one is still
being imported, since a class built then stands on the interpreted definition the emitted
type goes on to replace. `from pkg import *` counts as importing each submodule
`pkg`'s `__all__` names, and an import under `typing`'s own `TYPE_CHECKING` as one python
never runs, where a `TYPE_CHECKING` the module binds to anything else counts as running.
a class whose base the checker types as `type[Base]` or `Any` — `class Sub(pick())`, or a
base held under a name annotated `Any` — is read for the class that base names where it
names one

three ways of writing those two names are not read. a `TYPE_CHECKING` bound from another
scope through `global`, and `typing.TYPE_CHECKING = True` written anywhere, leave the test
reading as `typing`'s own, so an import under it that python does run is left out; and an
`__all__` written through `globals()` rather than by assignment is read as naming nothing,
so a star import of that package counts none of the submodules it names. where the import
left out runs while this module is still being imported, and builds a class over one of
this module's, that class stands on the interpreted definition, as below:

```python
# pkg/a.py
from typing import TYPE_CHECKING


class Base: ...


def enable() -> None:
    global TYPE_CHECKING
    TYPE_CHECKING = True


enable()
if TYPE_CHECKING:
    import pkg.b  # python imports `pkg.b` here, and builds `Sub` over the interpreted `Base`
```

a module imported by anything but a statement — `importlib.import_module`, `__import__`,
`exec` — is not read. where such an import runs while this module is still being imported
and builds a class over one of this module's, that class stands on the interpreted
definition, and nothing reports it:

```python
# pkg/a.py
import importlib


class Base: ...


importlib.import_module("pkg.b")


# pkg/b.py
from pkg.a import Base


class Sub(Base): ...


# from another module
isinstance(pkg.b.Sub(), pkg.a.Base)  # python: True; compiled: False
```

and a class made by a call rather than a statement — `type(name, bases, ns)`,
`types.new_class` — is not read either. it derives from whatever type the name holds: one
nothing derives from is immutable and refuses to be a base, and a mutable one takes it. a
`property` in such a class's namespace named for a field is honoured, as one in a class
statement's is — see [a name written onto a class over a
field](#a-name-written-onto-a-class-over-a-field):

```python
class Root:
    def __init__(self, x: int) -> None:
        self.x = x


class Kid(Root): ...


class Lone:
    pass


# from another module
type("L", (mod.Lone,), {})  # python: a class; compiled: TypeError: type 'Lone' is not an acceptable base type
P = type("P", (mod.Root,), {"x": property(getter, setter)})
vars(P(1))  # both: what the setter stored, and no `x`
```

### an instance's `__class__` reassigned

python moves an instance to another class with `o.__class__ = Other` wherever the two lay
their instances out alike, and two classes written in python with no `__slots__` always do.
a compiled class lays its instances out itself, and python decides the move against that
layout:

- two classes the module extends that share a base and add no field to it are laid out
    alike, and the move is taken. a call compiled against the base asks the instance's type
    before it reaches a method directly, so it answers as the class the instance now has
- a class and its own base, or a subclass that adds a field, are laid out apart, and the
    move is refused with python's
    `__class__ assignment: 'Base' object layout differs from 'Circle'`
- a class the module neither extends nor decorates is an immutable type — see
    [writing onto a class nothing extends](#writing-onto-a-class-nothing-extends) — and
    python refuses to move an instance to or from one, with
    `__class__ assignment only supported for mutable types or ModuleType subclasses`

```python
class Base:
    def name(self) -> str:
        return "base"


class Circle(Base):
    def name(self) -> str:
        return "circle"


class Shape(Base):
    def name(self) -> str:
        return "shape"


class Lone:
    pass


# from another module
c = mod.Circle()
c.__class__ = mod.Shape  # both: c.name() is "shape"
c.__class__ = mod.Base  # python: moved; compiled: TypeError
mod.Lone().__class__ = mod.Base  # python: moved; compiled: TypeError
```

where python refuses too — an instance of a class written in python moved to `int` — the
two refuse with the same words. the refusal is what keeps a method reached directly working
on the layout its class was compiled with

a class python derives from a compiled one at run time lays its instances out as its base
does, so the move between the two is taken either way, and the instance keeps its dict. a
write python made past a value the derived class held under a field's name is in that
dict rather than in the layout, as [a name written onto a class over a
field](#a-name-written-onto-a-class-over-a-field) says, and once the instance is moved onto
the compiled class its reads answer with that entry, as python's do. compiled code reads
and writes a field at its offset only where the instance's dict holds nothing under the
field's name, or is a `__dict__` handed out naming the very value the layout holds, and
otherwise goes through the field's descriptor, which answers with the entry:

```python
# from another module
R = type("R", (mod.Base,), {})
o = R()
R.x = 0
o.put(5)  # lands in o's dict: `R.x` stands ahead of the field
o.__class__ = mod.Base
o.get()  # both: 5
```

### the `__new__` a class with an unset field publishes

a compiled class with an `int` field that may not have been set publishes a `__new__` of
its own, which hands a subclass made outside the module the allocator that marks the field
unset. python's class has none, so `C.__new__` is `object.__new__`, and the entry answers
as that does: it is a builtin bound to `object`, with its docstring and signature, and it
refuses what `object.__new__` refuses, in the same words. what can tell the two apart is
the entry itself:

```python
class Box:
    def __init__(self, v: int) -> None:
        self.v = v


# from another module
"__new__" in vars(mod.Box)  # python: False; compiled: True
mod.Box.__new__ is object.__new__  # python: True; compiled: False
```

### an interpreted subclass whose `__init_subclass__` does not chain up

a compiled class keeps an `int` field unboxed, and a field no `__init__` has set holds a
value no `int` can have. the class's allocator writes that value, and a class made by a
`class` statement or `type(...)` is given python's generic allocator instead of its
base's. so the compiled class publishes an `__init_subclass__` that hands every subclass
its allocator as the subclass is made, and then goes on up the chain as a written one
calling `super().__init_subclass__(**kwargs)` does. that entry is in the class's own
dict, where python's class has none:

```python
class Root:
    pass


class Made(Root):
    def __init__(self) -> None:
        self.count = 1


# from another module
"__init_subclass__" in vars(mod.Made)  # python: False; compiled: True
```

a subclass that writes an `__init_subclass__` of its own and does not call
`super().__init_subclass__()` keeps the hook from its own subclasses. one of those gets
the allocator from the first instance built through the compiled class's `__new__`, and
until then an unset `int` field on an instance `object.__new__(cls)` built reads as `0`:

```python
# from another module
class Quiet(mod.Made):
    def __init_subclass__(cls) -> None:
        pass


class Below(Quiet):
    pass


object.__new__(Below).count  # python: AttributeError; compiled: 0
```

a compiled class that writes an `__init_subclass__` of its own publishes it as the
`classmethod` python's class holds, but over a builtin rather than the function the class
body wrote. where the class's allocation is one that marks a field absent, its own or a
base's, that one entry also hands the allocator on and then runs the written body rather
than going on up the chain:

```python
class Made:
    def __init__(self) -> None:
        self.count = 1

    def __init_subclass__(cls, n: int = 0) -> None:
        pass


# from another module
type(vars(mod.Made)["__init_subclass__"].__func__).__name__
# python: 'function'; compiled: 'builtin_function_or_method'
mod.Made.__init_subclass__.__qualname__
# python: 'Made.__init_subclass__'; compiled: '__init_subclass__'
```

### an interpreted subclass that names a class beside a compiled generic one

python has `Generic` among the bases of a class that declares type parameters, and a compiled
one has not. it publishes a `__class_getitem__` and an `__init_subclass__` in place of
`Generic`'s, and each works out from the bases of the class python derived where `Generic`
would have stood among them. two things are out of its reach. a class named ahead of it that
has `Generic` for a base is found, with `Generic` behind it, before anything named between the
two:

```python
class Failed[T](Exception):
    pass


# from another module
class Mix:
    def __class_getitem__(cls, item):
        return "mix"


class Interpreted[T]:
    pass


class Own(Interpreted, Mix, mod.Failed):
    pass


Own[int]  # python: 'mix'; compiled: TypeError
```

and an `__init_subclass__` that python finds between the last compiled generic class and
`Generic` may go on to `Generic`'s or not, which is known only as it runs. the class it is
handed is given no type parameters of its own, and answers with its base's:

```python
# from another module
class Hooked:
    def __init_subclass__(cls):
        super().__init_subclass__()


class Own(mod.Failed, Hooked, Exception):
    pass


Own.__parameters__  # python: (); compiled: (T,)
```

### a value nothing verified, with its soundness check turned off

the interpreted build checks a value whose type nothing verified where it meets a
declared type — an `Any`, a generic call's result, an element read out of a container —
and a compiled module makes each of those [soundness checks](../../basedpython/features/soundness.md)
in the same place, against the same classes, raising the same `TypeError`. a check the
value's own representation already proves is not made again: an element unboxed out of a
`list[int]` passed the unbox's own test, and one that fails it is refused by the module's
`_soundness_check`, as the interpreted build refuses it.
`--soundness` turns positions off for both builds, and a value held as an `object` — a
return handed back as one, an optional, a container, an instance of a class the module
does not lay out — then goes unchecked in both.

what no position turns off is the test a compiled module needs to hold a value at all. a
local, a parameter or a field declared `int`, `float`, `bool` or `str`, or as an instance
of a class the module lays out, holds that representation, so a value that is not one
raises `TypeError` there where the interpreted build goes on holding it:

```python
# built with `--soundness none`
from typing import Any


def held(v: Any) -> object:
    a: int = v
    return a


held("x")  # python: "x"; compiled: TypeError
```

a name a class pattern binds from such a field is held the same way. `isinstance` believes
an object's `__class__`, so an object claiming a class it was not made by matches that
class's pattern and has its attributes looked up, and one holding something else under
a field the class keeps as an `int` raises where python binds it:

```python
class Point:
    def __init__(self, x: int) -> None:
        self.x = x


class Claims:
    __class__ = property(lambda self: Point)
    x = "five"


def read(v: object) -> object:
    match v:
        case Point(x=x):
            return x
    return None


read(Claims())  # python: "five"; compiled: TypeError
```

### a refused value and the frame that refused it

python makes a soundness check by calling `_soundness_check`, and a refusal is raised from
that function's frame. the traceback keeps the frame, and the frame holds the value it
refused, so the value lives as long as anything holds the exception: to the end of the
handler for a bare `except`, and for as long as a name, `sys.exc_info()` or a later
exception's `__context__` keeps it. a compiled check refuses through the same function,
the module's own `_soundness_check`, so the value is let go of at the same moment, and the
traceback has the same entry, its frame holding `_v` and `_t`:

```python
class Noted:
    def __del__(self) -> None:
        log.append("del")


class Fresh(list[float]):
    def __getitem__(self, i):
        return Noted()


def first(xs: list[float]) -> float:
    try:
        return xs[0]
    except TypeError:
        log.append("refused")
        return 0.0


first(Fresh([0.0]))  # python and compiled: ["refused", "del"]
```

where answering the check runs python, an `__instancecheck__` of the class's own or an
object's own `__class__`, the helper is what asks, so it runs once, as in python, and a
check that passes there costs the helper's call, as it does in python. a check that an
unboxed representation stands in for still decides by the object's type alone, as the
section above describes, and calls the helper only to refuse: where the helper answers
that the object is an instance after all, the refusal is raised anyway. what still differs:

- in a build of a single file the helper is the module's interpreted twin, whose code is
    compiled from the source the module embeds, so its entry names the file `<string>` and
    quotes no line, where python names the module's `.py`, or the package's `_by_runtime.py`
- a check on each element a loop draws is made inside `_soundness_iter` in python, and a
    check on a class the module may not have bound yet inside `_soundness_once_bound`. a
    compiled check refuses through `_soundness_check` alone, so the traceback has no entry
    for either
- a narrowing that stands in for a check python makes only once the class is bound does not
    wait for the class, so it refuses with no entry for the helper, letting go of the value
    before the handler runs
- a check on a function's own parameter, the opt-in `parameters` position, where the
    parameter is held as an `int`, `float`, `bool` or `str`, or as an instance of a class the
    module lays out, is the narrowing the compiled function's python-facing wrapper makes,
    which refuses with neither the function's entry nor the helper's, and lets go of the
    argument when the caller does:

```python
# built with `--soundness all`
def entry(n: int) -> int:
    return n + 1


try:
    entry(Noted())
except TypeError:
    log.append("refused")
# python: ["refused", "del"]; compiled: ["del", "refused"]
```

### a complex power held where a `float` is declared

python's `**` gives a complex number for a negative base to a fractional power, and the
checker types `float ** float` as `Any` for that reason. a compiled `**` that could answer
with one is python's own, through the object protocol. a place declared `float` holds an
unboxed double, though, so storing a complex answer there raises `TypeError` where python
stores it:

```python
def root(a: float) -> float:
    x: float = a**0.5
    return x


root(-4.0)  # python: (1.2246467991473532e-16+2j); compiled: TypeError
```

an augmented assignment is not one of these: `x **= 0.5` binds the power's result, and the
local is chosen to hold whatever that can be

### a `float` subclass read into a place declared `float`

a place declared `float` holds an unboxed double, and a double has nothing to point at: an
`int` subclass is kept behind the tagged word's pointer (see
[`bool` and `int` subclasses](#bool-and-int-subclasses)), but a `float` has no such arm. so
an instance of a `float` subclass read out of an object into such a place is narrowed to
its value, and it loses its type and every method it overrides:

```python
class Money(float):
    def __add__(self, other: float) -> "Money":
        return Money(float(self) + other)


def first(xs: list[float]) -> float:
    return xs[0]


def bump(xs: list[float]) -> float:
    return xs[0] + 1.0


first([Money(1.0)])  # python: Money(1.0); compiled: 1.0
bump([Money(1.0)])  # python: Money(2.0); compiled: 2.0
```

the places that narrow are every read of a `float` out of an object: a list, tuple or dict
element, a loop over one, an unpacking, a comprehension that rebuilds one, a call's result,
an attribute, a field of a class the module lays out, and a method's or a nested function's
parameter. a module-level function's parameter does not: its boundary tests each call and
hands one passing a subclass to the interpreted definition

`numpy.float64` is a `float` subclass, and the commonest one: its arithmetic is the same
IEEE arithmetic, so a compiled answer has the same value and is a `float` where python's is a
`numpy.float64`

holding each such read as an object instead was priced with a `.py` module built without
`strict-float`, whose `float` places are `int | float` and held that way, against the same
module with it, in instructions retired: `dot` 5.5x, `prefix` 10x, `objects` 7.7x, `generic`
15x and `comp` 1.17x, where `mandel`, `mandel_inline` and `calls`, which read no float out of
an object, are unchanged. without `strict-float` a place is only held as an object until
it meets a `float` in an arithmetic operation, which unboxes it there

### what a closure keeps alive

python gives each name a closure captures a cell of its own, so a closure keeps alive the
values of the names it reads and nothing else. a compiled frame keeps every name its
closures capture in one environment they all share, so a closure keeps alive what its
siblings captured too, and a lambda made inside a generator holds the generator's whole
state. no value changes; what can tell is a finalizer or a weak reference, which sees the
release later:

```python
class Big:
    pass


def pair(big: Big):
    small = 1

    def a() -> int:
        return small

    def b() -> Big:
        return big

    return a


def gen(big: Big):
    small = 1
    yield lambda: small


# from another module
import gc, weakref

big = Big()
alive = weakref.ref(big)
kept = pair(big)  # or `next(gen(big))`
del big
gc.collect()
alive() is not None  # python: False; compiled: True, for as long as `kept` lives
```

a cell for each captured name would close this, and that is a different shape for every
closure a compiled frame makes

### a nested function's closure

python gives each name a nested function captures a cell, and answers `f.__closure__` with
a tuple of them, or `None` where it captures nothing. a compiled nested function keeps the
names its frame's closures capture in one environment they share — see
[what a closure keeps alive](#what-a-closure-keeps-alive) — and has no cells to hand over.
cells made for the asking would hold the values the names have when they are made, and a
later write to the name, or to a cell's `cell_contents`, would not reach the other. so one
that captures nothing answers `None`, as python's does, and one that captures a name has no
`__closure__` at all:

```python
def outer(k: int):
    def inner(x: int) -> int:
        return x + k

    return inner


# from another module
mod.outer(1).__closure__  # python: (<cell ...>,); compiled: AttributeError
inspect.getclosurevars(mod.outer(1))  # python: ClosureVars(nonlocals={'k': 1}, ...); compiled: TypeError
```

`inspect.getclosurevars` refuses any compiled function, which is not a `types.FunctionType`

### a frozen field written through `object.__setattr__`

python's `frozen data class` refuses a write in `__setattr__` and leaves each field
writable underneath it, and compiled code reads a frozen field once and keeps the answer
across any call. so a field is written through `object.__setattr__` only while the
instance does not have it yet, which is how `copy` and `pickle` restore one onto an
instance `__new__` made. a second write raises where python stores it:

```python
frozen data class Fixed:
    n: int


f = Fixed(1)
object.__setattr__(f, "n", 2)  # python: stored; compiled: AttributeError: attribute 'n' of 'Fixed' objects is not writable
object.__delattr__(f, "n")  # python: deleted; compiled: the same AttributeError
```

### the state of an instance that holds slots

python pickles an instance holding slots through `object.__getstate__`, which first checks
that the instance is no bigger than a dict, a weak-reference list and one word a slot, and
refuses it otherwise. an emitted instance can be bigger without holding more: a base keeps
the words a subclass keeps its dict and weak references in whether or not it uses them,
and a field that may be absent keeps a byte. such a class — where it neither reduces itself
nor hands `__new__` arguments, which is the one path python checks — publishes a
`__getstate__` of its own that answers exactly what python's does, so `copy` and `pickle`
agree. what can tell the two apart is the class's own dict, and pickling protocols 0 and 1,
which python refuses for any class with `__slots__` and no `__getstate__` of its own:

```python
data class Point:
    x: int


class Loose(Point):
    pass


"__getstate__" in Point.__dict__  # python: False; compiled: True
pickle.dumps(Point(1), protocol=1)  # python: TypeError; compiled: pickled
```

### a nested function's annotations

a compiled nested function answers `__annotations__`, `__type_params__` and, from 3.14,
`__annotate__` with what python evaluates from the interpreted definition's annotations,
over the values the enclosing frames hold for the names in them. `inspect.signature` and
`typing.get_type_hints` read those, `__code__`, `__defaults__` and `__kwdefaults__`, and
answer as they do for the interpreted definition. what can still tell the two apart:

```python
def outer(kind: type):
    def inner(y: kind) -> kind:
        return y

    return inner


f = outer(int)
```

- on 3.13 the annotations are evaluated when they are first asked for, as 3.14 does, over
    the values the enclosing names held where the `def` stood. an annotation that raises or
    has an effect does so at that first read rather than at the `def`, and never where
    `__annotations__` is written before it is read — see below
- on 3.13 a name the annotations read from an enclosing frame that nothing has bound yet
    raises `NameError` naming a free variable, where python raises `UnboundLocalError`
- the closure holds the enclosing names its annotations read, as a 3.14 `__annotate__`
    does, so on 3.13 a value the enclosing frame binds to one of them after the `def` lives
    as long as the closure, and the value each held at the `def` lives until the annotations
    are first read
- on 3.14 `f.__annotate__` is made from the values the enclosing names hold when it is
    read, and is a new function each time: a name rebound between reading it and calling it
    is seen with its earlier value, and `f.__annotate__ is f.__annotate__` is `False`
- an annotation that reads a type parameter of an enclosing function
    (`def outer[T](): def inner(x: T)`) where the module does not compile annotations as
    strings, or that names a private name inside a class, raises `RuntimeError` when the
    annotations are asked for
- `__defaults__` and `__kwdefaults__` can be read and not written, and `__code__` is the
    interpreted definition's code object, which the compiled function does not run

what is said of 3.13 here holds of 3.11 and 3.12 as well, where a function has no
`__type_params__` at all

evaluating the annotations where the `def` stands is a python call, which made a closure
with annotations cost about 3,400 more instructions to make on 3.13 than one without —
the price of a `def` inside a loop. what the `def` takes now is the values alone, so an
annotation with an effect shows when it runs:

```python
def note(label: str) -> type:
    print(label)
    return int


def outer():
    def inner(y: note("y")) -> None:
        pass

    return inner


f = outer()  # python 3.13: prints `y`; compiled: prints nothing
f.__annotations__  # compiled: prints `y`
```

### python 3.11 and 3.12

a compiled module answers as the interpreter it was built for answers, on every supported
version — 3.11, 3.12, 3.13 and 3.14. where python itself changed between them, the
generated `==` of a data class, the wording of an error, how an async generator's
awaitables refuse a second caller, a `throw` into a delegation, it is the running
version's rule that is followed. what is left is listed here.

a class that keeps fields of its own past a base's instance is built by appending
storage to that base's layout, and the way to ask where appended storage is, PEP 697,
is 3.12's. below 3.12 such a class has no construction, and the module holding it stands
down whole at import: every class and function in it is the interpreted definition, and
it answers as python does, at python's speed:

```python
class Failure(Exception):
    def __init__(self, reason: str) -> None:
        Exception.__init__(self, reason)
        self.reason = reason  # a field past `Exception`'s instance


def count(xs: list[int]) -> int:
    return len(xs)  # on 3.11, interpreted along with `Failure`
```

python 3.11 counts a call into a builtin against the recursion limit, on every call site
the interpreter has not yet specialised, where 3.12 counts it against the C stack alone.
a compiled module takes the frames python's own functions, methods and `==` take, and
none for its calls into builtins, so a recursion that goes round through one — a key
function, a callback, `functools.reduce` — reaches the limit later on 3.11 than python
does from a cold call site:

```python
import functools


def fold(n: int) -> int:
    if n == 0:
        return 0
    return functools.reduce(lambda acc, x: acc + fold(x), [n - 1], 1)


# from another module, on 3.11
sys.setrecursionlimit(100)
mod.fold(33)  # python: RecursionError; compiled: 33
```

python's own answer moves with how warm the call site is, so there is no one depth to
match; counting each such call would put a cost on every call into a builtin

a dunder python calls through a type slot is held as the slot's wrapper — see
[a dunder a slot answers](#a-dunder-a-slot-answers) — and calling one by name,
`Base.__init__(self, …)`, `super().__init__(…)` or `Node.__len__(n)`, is a call into that
builtin, which 3.11 counts. the compiled body counts the frame python's `def` would have
pushed as well, so on 3.11 a recursion that goes round through such a call reaches the
limit a level earlier than python's for each one:

```python
class Node:
    def __init__(self, f: Callable[[int], int], n: int) -> None:
        self.v = f(n)


# from another module, on 3.11
def down(n):
    node = mod.Node.__new__(mod.Node)
    mod.Node.__init__(node, down, n - 1) if n else None
    return node.v + 1 if n else 0


sys.setrecursionlimit(100)
down(40)  # python: 40; compiled: RecursionError
```

a data class's `==` compares two tuples of its fields below 3.13, and a tuple finds two
identical objects equal without asking them. a `float` field is kept as a number rather
than as the object it was given, so two instances sharing one NaN object are unequal
where python finds the one object in both. a field of any other type is kept as its
object, and an instance compared with itself is equal on both:

```python
frozen data class Reading:
    value: float


# from another module, on 3.11 or 3.12
nan = float("nan")
mod.Reading(nan) == mod.Reading(nan)  # python: True; compiled: False
```

## debugging and inspection

- **`#line` directives** in the generated C point at `.by` source. gdb, lldb,
    `perf`, and the sanitizers all show basedpython lines and let you set
    breakpoints on them. the [sourcemaps](../sourcemaps.md) infrastructure
    already computes the mapping
- **`by compile --annotate`** writes an HTML view of each function: the `.by`
    source, the optimized BIR, and the emitted C, side by side, with a note at
    each point where an optimization was *not* applied and why. this is the
    single most useful tool for a user asking "why is this still slow", and
    mypyc's equivalent is one of its better-liked features
- **`by compile --emit=bir`** dumps textual BIR, which is also the snapshot
    format for the IR tests
- symbols are named from the qualified source name, so a profile reads like the
    program
