//! the operations BIR is built from
//!
//! BIR is a three-address register machine: every operation reads [`Value`]s and
//! writes at most one [`RegisterId`]. blocks carry a list of [`Op`]s and end in
//! exactly one [`Terminator`] — keeping the terminator out of the op list means
//! "every block is terminated" is true by construction rather than by check.

use std::collections::BTreeSet;

use crate::rtype::RType;

/// index of a register within a [`Function`](crate::function::Function)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RegisterId(pub usize);

/// index of a block within a [`Function`](crate::function::Function)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId(pub usize);

impl RegisterId {
    pub fn index(self) -> usize {
        self.0
    }
}

impl BlockId {
    pub fn index(self) -> usize {
        self.0
    }
}

/// an operand: either a register or an immediate
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Register(RegisterId),
    /// an integer immediate, small enough for the tagged representation
    Int(i64),
    /// an integer immediate at machine width — a literal has no representation of
    /// its own, and this is the one a `fixed` register wants
    Fixed(i64),
    Float(f64),
    Bool(bool),
    /// a comparison result written directly, which a `bool` cannot stand in for
    /// because the two are different representations
    Bit(bool),
    None,
    /// a string literal, interned into a module static by the emitter
    Str(String),
    /// a bytes literal, built once into a module static by the emitter
    ///
    /// `bytes` has no representation of its own, so this is an `object` — what it
    /// buys is that the constant exists at all, not that operations on it are
    /// cheaper than the protocol's
    Bytes(Box<[u8]>),
}

impl Value {
    pub fn register(id: RegisterId) -> Self {
        Self::Register(id)
    }

    /// the type of an immediate, or `None` for a register (whose type comes from
    /// the function's register table)
    pub fn immediate_type(&self) -> Option<RType> {
        match self {
            Self::Register(_) => None,
            Self::Int(_) => Some(RType::INT),
            Self::Fixed(_) => Some(RType::fixed(crate::rtype::IntWidth::I64)),
            Self::Float(_) => Some(RType::FLOAT),
            Self::Bool(_) => Some(RType::BOOL),
            Self::Bit(_) => Some(RType::BIT),
            Self::None => Some(RType::NONE),
            Self::Str(_) => Some(RType::STR),
            Self::Bytes(_) => Some(RType::OBJECT),
        }
    }

    /// whether a place of `ty` holds this immediate as the very object python holds, so
    /// that writing it there — as a default, say — changes nothing a program can see
    ///
    /// an `object` place holds every immediate, boxed. any other place holds only the
    /// immediates of its own representation, and an `int` place a `bool` as well, which
    /// it keeps as the object itself. `x: float = 1` does not qualify: the `int` written
    /// into a double reads back as `1.0`, where python goes on holding the `int`
    pub fn stands_as_itself_in(&self, ty: &RType) -> bool {
        match self {
            Self::Register(_) => false,
            Self::Bool(_) | Self::Bit(_) if *ty == RType::INT => true,
            _ => *ty == RType::OBJECT || self.immediate_type().as_ref() == Some(ty),
        }
    }
}

/// whether an operation is the augmented form
///
/// python offers the left operand of `a += b` a chance to perform the operation *on
/// itself* before falling back to the binary one, and what it hands back is what `a`
/// is rebound to — so returning `self` and returning a fresh object are both correct
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mutation {
    Fresh,
    InPlace,
}

/// what a concatenation of two `str` registers stands for
///
/// the two look alike and are not the same operation. python joins the pieces of an
/// f-string without asking either piece anything, while `a + b` asks the operands'
/// `__add__` and `__radd__` — which are the interpreter's own concatenation only when
/// both operands are exact `str`s, and a subclass's own methods otherwise
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Concatenation {
    /// the pieces of an f-string
    Join,
    /// `a + b`, or `a += b` where the mutation is in place
    Operator(Mutation),
}

/// arithmetic operators, over both tagged integers and doubles
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    FloorDiv,
    Mod,
    TrueDiv,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

impl BinOp {
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::FloorDiv => "//",
            Self::Mod => "%",
            Self::TrueDiv => "/",
            Self::Pow => "**",
            Self::BitAnd => "&",
            Self::BitOr => "|",
            Self::BitXor => "^",
            Self::Shl => "<<",
            Self::Shr => ">>",
        }
    }

    /// whether the operation can fail for otherwise-valid operands, which is what
    /// decides if the caller needs an error check after it
    pub const fn can_fail(self) -> bool {
        // `**` can raise on a negative exponent of an int, and a shift on a
        // negative count
        matches!(
            self,
            Self::FloorDiv | Self::Mod | Self::TrueDiv | Self::Pow | Self::Shl | Self::Shr
        )
    }
}

/// comparison operators, producing a [`Bit`](crate::rtype::Primitive::Bit)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
        }
    }
}

/// the `!s` / `!r` / `!a` conversion on an f-string interpolation
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Conversion {
    None,
    Str,
    Repr,
    Ascii,
}

impl Conversion {
    /// the `BY_CONV_*` constant the runtime switches on
    pub const fn c_name(self) -> &'static str {
        match self {
            Self::None => "BY_CONV_NONE",
            Self::Str => "BY_CONV_STR",
            Self::Repr => "BY_CONV_REPR",
            Self::Ascii => "BY_CONV_ASCII",
        }
    }
}

/// unary operators
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    Neg,
    Not,
    Invert,
    /// `+x`: an `int`'s or an object's `__pos__`, which an exact `int` answers with
    /// itself and a `Counter`, say, with a copy that drops what is not positive
    Pos,
    /// `operator.index(x)` of an `int`: the exact `int` it stands for, which is how
    /// `range` reads its bounds. an `int` subclass is copied by value, and no method of
    /// its own is asked
    Index,
}

/// which lookup a [`Op::LicenceHolds`] re-asks
///
/// the two go through different halves of python's attribute machinery, so they are
/// different questions even though the licence behind them is the same shape
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LicenceKind {
    /// `receiver.member(...)` reached without the object protocol. the lookup consults
    /// the instance as well as the type, because a method is a non-data descriptor and
    /// a value stored on the instance wins
    Method,
    /// `a + b` handed straight to the body of `member` on both operands' class. python
    /// does not look an operator up by name: it calls the slot of the operands' type, and
    /// an emitted type's slots are fixed when it is made, so the receiver's class is the
    /// whole of what an operator's lookup can answer differently
    Operator,
    /// a `@property` half reached without the descriptor protocol. a `property` is a
    /// data descriptor, so the lookup is on the type alone — and it stops at the
    /// descriptor rather than calling a half, since calling one would run a body the
    /// program is already running
    Accessor,
    /// a field read or written at its offset in the layout rather than through the
    /// descriptor the class publishes for it. like a property, the descriptor is a data
    /// descriptor, so the lookup is on the type alone. a read is answered by the class's
    /// `tp_getattro` and a write by its `tp_setattro`, so `write` says which of the two the
    /// skipped lookup went through
    Field { write: bool },
    /// which attribute the positional sub-pattern at `index` of a class pattern names,
    /// settled from the class's `__match_args__` when the module was compiled. `src` is
    /// the class the pattern names, as the pattern evaluated it, and `member` the field
    /// the position was resolved to. `index` counts back from the end when it is
    /// negative, and `count` is how many positional sub-patterns the pattern has
    MatchPosition { index: i64, count: i64 },
}

/// the class an [`Op::IsExactly`] asks about
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExactClass {
    Int,
    Str,
    Bytes,
}

impl ExactClass {
    /// the test python's own headers make of it
    pub const fn c_check(self) -> &'static str {
        match self {
            Self::Int => "PyLong_CheckExact",
            Self::Str => "PyUnicode_CheckExact",
            Self::Bytes => "PyBytes_CheckExact",
        }
    }

    /// the name builtins holds the class under
    pub const fn name(self) -> &'static str {
        match self {
            Self::Int => "int",
            Self::Str => "str",
            Self::Bytes => "bytes",
        }
    }

    /// the class builtins holds under `name`
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "int" => Self::Int,
            "str" => Self::Str,
            "bytes" => Self::Bytes,
            _ => return None,
        })
    }
}

/// which error class a [`Op::RaiseStandard`] raises
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StandardError {
    TypeError,
    ValueError,
    ZeroDivisionError,
    AssertionError,
    RuntimeError,
    IndexError,
    KeyError,
    NotImplementedError,
    StopIteration,
    OverflowError,
    AttributeError,
}

impl StandardError {
    pub const fn c_name(self) -> &'static str {
        match self {
            Self::TypeError => "PyExc_TypeError",
            Self::ValueError => "PyExc_ValueError",
            Self::ZeroDivisionError => "PyExc_ZeroDivisionError",
            Self::AssertionError => "PyExc_AssertionError",
            Self::RuntimeError => "PyExc_RuntimeError",
            Self::IndexError => "PyExc_IndexError",
            Self::KeyError => "PyExc_KeyError",
            Self::NotImplementedError => "PyExc_NotImplementedError",
            Self::StopIteration => "PyExc_StopIteration",
            Self::OverflowError => "PyExc_OverflowError",
            Self::AttributeError => "PyExc_AttributeError",
        }
    }

    /// the builtin name a user writes, for matching a `raise` target
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "TypeError" => Self::TypeError,
            "ValueError" => Self::ValueError,
            "ZeroDivisionError" => Self::ZeroDivisionError,
            "AssertionError" => Self::AssertionError,
            "RuntimeError" => Self::RuntimeError,
            "IndexError" => Self::IndexError,
            "KeyError" => Self::KeyError,
            "NotImplementedError" => Self::NotImplementedError,
            "StopIteration" => Self::StopIteration,
            "OverflowError" => Self::OverflowError,
            "AttributeError" => Self::AttributeError,
            _ => return None,
        })
    }
}

/// a straight-line operation
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// `dest = src`, with no representation change
    Assign { dest: RegisterId, src: Value },
    /// arithmetic on tagged integers
    ///
    /// an `int` register may hold a subclass behind the pointer, and python offers such a
    /// left operand of `x += y` its own `__iadd__` first. an exact `int` has no in-place
    /// methods, so `mutation` only ever changes what the slow path asks
    IntBinary {
        dest: RegisterId,
        op: BinOp,
        lhs: Value,
        rhs: Value,
        mutation: Mutation,
    },
    /// arithmetic on unboxed doubles
    ///
    /// the left operand may be an `int` instead, tagged or a machine integer: python
    /// asks an `int` on the left first, so the operation is its method's — the double
    /// arithmetic for an exact `int`, and the subclass's own for anything else
    FloatBinary {
        dest: RegisterId,
        op: BinOp,
        lhs: Value,
        rhs: Value,
    },
    /// comparison of tagged integers
    IntCompare {
        dest: RegisterId,
        op: CmpOp,
        lhs: Value,
        rhs: Value,
    },
    /// arithmetic through the abstract object protocol, for `object` operands
    ObjectBinary {
        dest: RegisterId,
        op: BinOp,
        lhs: Value,
        rhs: Value,
        mutation: Mutation,
    },
    /// comparison through the abstract object protocol, as a condition: the truth of
    /// whatever the comparison answered
    ObjectCompare {
        dest: RegisterId,
        op: CmpOp,
        lhs: Value,
        rhs: Value,
    },
    /// comparison through the abstract object protocol, as a value: whatever object the
    /// comparison method answered, which need not be a `bool`
    ObjectRichCompare {
        dest: RegisterId,
        op: CmpOp,
        lhs: Value,
        rhs: Value,
    },
    /// comparison of two `str`s, which the type of the operands settles
    ///
    /// the abstract protocol exists to find *whose* comparison to run, and a pair
    /// of exact `str`s answers that without looking: it is `str`'s own. a subclass
    /// may have said otherwise, so the emitted form still checks the exact type and
    /// falls back to [`Self::ObjectCompare`] when it does not hold
    StrCompare {
        dest: RegisterId,
        op: CmpOp,
        lhs: Value,
        rhs: Value,
    },
    /// python truthiness of an object, which a user `__bool__` can make fail
    Truthy { dest: RegisterId, src: Value },
    /// comparison of unboxed doubles
    FloatCompare {
        dest: RegisterId,
        op: CmpOp,
        lhs: Value,
        rhs: Value,
    },
    /// negation or logical not
    Unary {
        dest: RegisterId,
        op: UnaryOp,
        operand: Value,
    },
    /// a call to another compiled function, by name, using the native convention
    CallNative {
        dest: Option<RegisterId>,
        /// the class the callee is a method of, when it is one.
        ///
        /// a method of an emitted class is final by construction — the static type
        /// object does not set `Py_TPFLAGS_BASETYPE`, and a base class declines —
        /// so naming it here is enough to reach it directly, with no vtable
        owner: Option<String>,
        callee: String,
        args: Vec<Value>,
    },
    /// give an unboxed value an object representation
    Box { dest: RegisterId, src: Value },
    /// take an object apart into an unboxed representation. this is a *narrowing*
    /// and so is checked — it raises `TypeError` if the object does not have the
    /// expected type
    Unbox {
        dest: RegisterId,
        src: Value,
        /// the type being unboxed to, which is the destination register's type
        to: RType,
        /// whether a test standing over this operation has already asked the very
        /// question the check would ask, so that the narrowing is a change of static
        /// type and nothing else
        ///
        /// nothing that *lowers* an unbox ever claims this: a lowering can see the
        /// test it wrote a line ago and not the pass that moved it. it is set by
        /// `by_opt`'s `proved_narrowings`, which finds the test for itself and gives
        /// the proof up again at the first operation that could run python
        proved: bool,
        /// the soundness check the transpiled build makes on this value, where this
        /// narrowing's own test is the check: an element unboxed out of a `list[float]`
        /// passed the unbox's test, so nothing else asks
        ///
        /// a refusal is then python's own. the module's `_soundness_check` is handed the
        /// object and the target spelled here, and it raises from its own frame, which
        /// holds the object for as long as anything holds the exception — see
        /// [`Op::CheckSound`]
        check: Option<SoundSpelling>,
    },
    /// `lhs <op> rhs` where `lhs` is a double and `rhs` is any object, for the
    /// case where the checker has said the result is a `float`
    ///
    /// the object is *tested* rather than the double boxed to meet it: an exact
    /// float is the only type whose value a double already holds, and anything
    /// else goes through the object protocol exactly as it would have. what that
    /// saves is the `PyFloatObject` allocated to hold a value already in a
    /// register — the allocation that made a running sum over a `list[float]`
    /// slower than the interpreter
    FloatObjectBinary {
        dest: RegisterId,
        op: BinOp,
        lhs: Value,
        rhs: Value,
    },
    /// `isinstance(src, class)`
    IsInstance {
        dest: RegisterId,
        src: Value,
        class: Value,
    },
    /// the soundness check the transpiled build makes where a value whose type
    /// nothing verified meets a declared one: python's `isinstance(src, target)`,
    /// raising `TypeError: type soundness violation: expected …, got …` when the
    /// answer is no. `src` is handed on untouched either way
    ///
    /// an answer that only python can give, and a refusal, are the module's own
    /// `_soundness_check`'s: python's check is a call of it, and its frame, which the
    /// traceback keeps, holds the value it refused until the exception is let go of
    CheckSound { src: Value, target: SoundTarget },
    /// whether every one of `names` is bound in the module's namespace, asked as the
    /// transpiled build's `_soundness_once_bound` asks it before making a soundness check on
    /// a class the module may not have bound yet: a name is bound where the namespace holds
    /// it, or where it is a deferred `from` import whose statement has run. what it costs
    /// and what it may run is in `By_OnceBound`
    OnceBound {
        dest: RegisterId,
        names: Vec<String>,
    },
    /// the attribute a class pattern names, or the *missing* answer
    ///
    /// a missing attribute is no match rather than an error, so this has a third
    /// answer beyond a value and a failure — see [`Op::IsMissing`]
    MatchAttr {
        dest: RegisterId,
        subject: Value,
        /// the attribute by name, for a keyword sub-pattern
        name: Option<String>,
        /// the class and position, for a positional one — which names its
        /// attribute through `__match_args__` at runtime
        class: Option<Value>,
        /// which of `__match_args__` to read. counted from the front, or — for a
        /// sub-pattern basedpython wrote after a `*_` — from the back, as a
        /// negative index python's own list indexing would read the same way.
        /// only the runtime knows how long `__match_args__` is, so only it can
        /// resolve the second form
        index: i64,
        count: i64,
    },
    /// whether a call on `src` may go straight to the body this module emitted for
    /// `class`'s `method`, rather than through the object protocol
    ///
    /// the two questions are one test because a call site is licensed by both and by
    /// neither alone: `src` has to be *exactly* a `class` — a subclass written in the
    /// interpreter has a body of its own — and `class` has to still answer `method`
    /// with what was compiled, which a rebinding after import undoes. what each
    /// question costs at runtime is in `By_MethodStands`
    MethodStands {
        dest: RegisterId,
        src: Value,
        class: String,
        method: String,
    },
    /// whether `name` resolves, through the module namespace and then builtins, to the
    /// interpreter's own builtin of that name
    ///
    /// a few builtins have a native lowering, and python calls whatever the name
    /// resolves to when the call runs — a module attribute written from outside, which
    /// is what `mock.patch("mod.len")` does, or a patched `builtins`. so the native
    /// path is taken only where this answers yes. it resolves the name itself and keeps
    /// no reference, because the answer is asked in loops and the object is only
    /// wanted where it is not the builtin. what it costs at runtime is in
    /// `By_BuiltinStands`
    BuiltinStands { dest: RegisterId, name: String },
    /// whether a loop may be run as the copy of itself that asks none of its
    /// [`Self::BuiltinStands`] questions about `builtins` and none of its
    /// [`Self::ResolveFunction`] questions about `functions` again, and reads each register
    /// of `exact` as the builtin its representation names
    ///
    /// asked once on the way into the loop. every one of `builtins` has to resolve to the
    /// builtin, every one of `functions` has to still stand for its native entry, and every one of `exact` has to hold exactly an `int` where it is tagged, a
    /// `str` where it is a `str` and a `list` where it is anything else, and not a subclass — neither of which anything but python code can undo, and the copy leaves
    /// for the loop as written wherever it reaches an operation that can run python. so
    /// the answer is a bit and never an error: a lookup that fails answers no, and the loop
    /// as written asks it again where python would and raises what python raises. a build
    /// on which another thread can write a namespace while this one runs answers no
    LoopGuardsHold {
        dest: RegisterId,
        builtins: Vec<String>,
        functions: Vec<String>,
        exact: Vec<Value>,
    },
    /// what a call to the module function `name` has to go through where its native
    /// entry may not stand in for the function object, read where python reads the name
    ///
    /// python calls whatever function object the name holds when the call is made, and
    /// binds a missing argument from the defaults that object holds then, so the native
    /// entry with its compiled defaults is only the same call while the object is the
    /// one this module published and nothing about it has been reassigned. while that
    /// holds this is NULL and costs one load; otherwise it is the object under the name,
    /// resolved as a global read is, which raises `NameError` for a name bound nowhere —
    /// see `By_ResolveFunction`
    ResolveFunction { dest: RegisterId, name: String },
    /// what [`Self::ResolveFunction`] answers where `name` is known to still stand for its
    /// native entry: nothing to call
    ///
    /// written where a loop or a function was entered through a test that the function
    /// stands and nothing since can have run python — see `by_opt`'s `guard_loops`. every
    /// read of the register afterwards is the read it would have been
    FunctionStood { dest: RegisterId, name: String },
    /// whether the call [`Self::ResolveFunction`] read `src` for may go straight to the
    /// native entry: the read found nothing to call, and nothing the arguments did since
    /// has moved the function
    FunctionStands {
        dest: RegisterId,
        src: Value,
        name: String,
    },
    /// the object a call [`Self::FunctionStands`] turned away goes through: the one
    /// [`Self::ResolveFunction`] read, or the function this module published under the
    /// name where the read found it still standing
    FunctionCallee {
        dest: RegisterId,
        src: Value,
        name: String,
    },
    /// whether a read or a write of `name` on `src` may go straight to the property
    /// half this module emitted for `class`, rather than round the descriptor protocol
    ///
    /// the same two questions [`Op::MethodStands`] asks, and for the same reasons: `src`
    /// has to be *exactly* a `class`, since an interpreted subclass may override a half,
    /// and `class` has to still answer `name` with the pair that was compiled. a
    /// `property` is a *data* descriptor, so there is no third question about the
    /// instance — what it holds under the name is never what a lookup answers with
    AccessorStands {
        dest: RegisterId,
        src: Value,
        class: String,
        name: String,
    },
    /// whether `field` of `src` may be read and written at its offset in `class`'s layout
    ///
    /// the questions [`Op::AccessorStands`] asks, about the descriptor a field publishes:
    /// `src` has to be *exactly* a `class`, since an interpreted subclass may answer the
    /// name with a property or take over `__getattribute__` or `__setattr__`, and `class`
    /// has to still answer the name with the field's own descriptor. only a class
    /// something can extend or change needs asking
    FieldStands {
        dest: RegisterId,
        src: Value,
        class: String,
        field: String,
    },
    /// re-ask, against the receiver in hand, the lookup one licensed direct call
    /// skipped — and abort naming `class` and `member` when the answer is not the body
    /// that call is about to run
    ///
    /// a *licence* is a compile-time decision that a call may go straight to a compiled
    /// body. some rest on nothing at runtime at all: a class the emitter laid out as a
    /// static type refuses both subclassing and `setattr`, so the compiler concludes no
    /// override and no rebinding can exist and emits the call bare. the others stand
    /// behind [`Op::MethodStands`] or [`Op::AccessorStands`], which are a type-pointer
    /// comparison and a cached version tag — cheap stand-ins for the lookup, not the
    /// lookup.
    ///
    /// either way the licence is a claim nothing checks, and a licence that is wrong is
    /// a wrong answer with nothing to report it: an override that stops being seen, a
    /// rebinding nothing notices. this op is the claim asked out loud. it is emitted
    /// only under the re-check mode, since a lookup per call is the whole cost the
    /// licence exists to avoid
    LicenceHolds {
        /// the receiver the licensed call is about to run a body on — or, for
        /// [`LicenceKind::MatchPosition`], the class the pattern names
        src: Value,
        /// the emitted class the licence named, which `src` has to be *exactly* an
        /// instance of, or for [`LicenceKind::MatchPosition`] has to be
        class: String,
        /// the method, property or field the call reaches
        member: String,
        kind: LicenceKind,
    },
    /// whether `src`'s own dict holds `method`, so that the body this module emitted
    /// for `class` is *not* what an attribute lookup would answer with
    ///
    /// a method is a non-data descriptor, so a value stored on the instance under the
    /// same name wins over the class's entry: `a.double = f` makes `a.double()` call
    /// `f`. that is the one thing a call on a class python can neither subclass nor
    /// rebind still has to ask, and the answer cannot be settled at import — nothing
    /// about a class says whether one of its instances has been written to
    ///
    /// where `class`'s instances keep no dict of their own there is nowhere to write
    /// such a value, and the question is answered `false` when the C is written
    DictShadows {
        dest: RegisterId,
        src: Value,
        class: String,
        method: String,
    },
    /// whether a class pattern's lookup found nothing
    IsMissing { dest: RegisterId, src: Value },
    /// an element or a slice of a sequence a `match` case is taking apart
    ///
    /// counted from the *end* where a star pattern has made the front index
    /// unknowable, and producing a list for the star itself
    MatchSlice {
        dest: RegisterId,
        sequence: Value,
        /// where the star's own elements begin
        start: i64,
        /// how many fixed elements follow it
        after: i64,
        /// whether this is the star's list, or the single element at `after`
        rest: bool,
    },
    /// `lhs <op> rhs` with one side a proven double and the other an object that
    /// can only be an int or a float
    ///
    /// the object is *tested* rather than the double boxed to reach it, and a
    /// value that fails the test takes the object protocol — which is what keeps
    /// `1.5 < 10**400` exact, since python compares an int against a float without
    /// converting either
    FloatObjectCompare {
        dest: RegisterId,
        op: CmpOp,
        lhs: Value,
        rhs: Value,
    },
    /// `map[key]` for a mapping pattern, or the *missing* answer
    MatchKey {
        dest: RegisterId,
        map: Value,
        key: Value,
    },
    /// the dict a mapping pattern's `**rest` binds
    MatchRest {
        dest: RegisterId,
        map: Value,
        /// the keys the pattern named, as a tuple
        keys: Value,
    },
    /// `__aenter__` on `manager`, or `__aexit__` when `exception` is present
    ///
    /// both hand back an *awaitable* rather than an answer, so the caller awaits
    /// what comes back — which is the whole difference from the synchronous pair
    AsyncContext {
        dest: RegisterId,
        manager: Value,
        /// the `__aexit__` [`Self::BindExit`] looked up where the block was entered,
        /// present exactly when `exception` is
        exit: Option<Value>,
        exception: Option<Value>,
    },
    /// `__aiter__` on `src`, or `__anext__` when `next`
    ///
    /// separate from an ordinary method call because `async for` reports an object
    /// it cannot iterate, where an attribute lookup reports a missing attribute
    AsyncIter {
        dest: RegisterId,
        src: Value,
        next: bool,
    },
    /// whether `src` has the shape a mapping pattern matches
    IsMapping { dest: RegisterId, src: Value },
    /// `type(src) is class`, for a class python builds itself
    IsExactly {
        dest: RegisterId,
        src: Value,
        class: ExactClass,
    },
    /// whether `src` is laid out as `class` is, which a read at one of its offsets needs
    ///
    /// the type itself answers, never `__class__`: an object may claim a class it was not
    /// made by, and `isinstance` believes it. so where python's own test has already said
    /// yes, this is what says which way the attributes can be read
    HoldsLayout {
        dest: RegisterId,
        src: Value,
        class: String,
    },
    /// whether `src` has the shape a sequence pattern matches
    ///
    /// the interpreter's own test: a type flagged as a sequence, which `str`,
    /// `bytes` and `bytearray` are deliberately not — so `case [a, b]:` never
    /// takes a two-character string apart
    IsSequence { dest: RegisterId, src: Value },
    /// `value in container`, or `not in` when negated
    ///
    /// the container protocol, which is `__contains__` where a type has one and a
    /// scan otherwise — so it is not expressible as a comparison
    Contains {
        dest: RegisterId,
        value: Value,
        container: Value,
        negated: bool,
    },
    /// `lhs is rhs`, or `is not` when negated
    ///
    /// identity, not equality: it compares the pointers and asks nothing of the
    /// objects, which is what makes it the test `case None:` uses and what keeps a
    /// type with its own `__eq__` from answering for it
    Identity {
        dest: RegisterId,
        lhs: Value,
        rhs: Value,
        negated: bool,
    },
    /// widen an integer to a float, the way python's numeric tower does
    ///
    /// this is the conversion `float.__add__` performs on an `int` operand before
    /// adding, so a mixed pair lowered as a double operation *is* the operation
    /// rather than an approximation of it. an integer too large to be a float
    /// raises `OverflowError`, exactly as python does
    IntToFloat { dest: RegisterId, src: Value },
    /// give a machine integer its tagged representation, where it is proven to lie inside
    /// the short range
    ///
    /// a [`Self::Box`] of a machine integer tests the range and builds an object where it
    /// is outside, and the merge of those two arms hides from the C compiler everything it
    /// knew about the value — that a counter is never negative, say, which is what lets a
    /// `//` or `%` of it drop its sign fix-ups. inside a loop duplicated behind a narrowed
    /// bound, the guard that has just held is the proof, and this is written instead
    TagShort { dest: RegisterId, src: Value },
    /// build a fixed-length tuple from its elements
    TupleBuild {
        dest: RegisterId,
        items: Vec<Value>,
        /// which items hand their register's reference over rather than having one
        /// taken for them, by index into `items`. an index missing from it retains, so
        /// the empty set is the plain build every lowering makes
        moves: BTreeSet<usize>,
    },
    /// unpack a value into a fixed-length tuple, the way an assignment target list
    /// does. `starred` is the slot that collects the surplus into a list
    ///
    /// the destination is a tuple rather than one register per target because an op
    /// has exactly one destination — a second would be invisible to liveness
    Unpack {
        dest: RegisterId,
        src: Value,
        starred: Option<usize>,
    },
    /// a call whose arguments are a tuple and a dict rather than a fixed list —
    /// what `f(*args, **kwargs)` needs, because the binding happens at runtime
    CallUnpacked {
        dest: RegisterId,
        callee: Value,
        args: Value,
        kwargs: Option<Value>,
    },
    /// merge everything `source` holds into a display under construction — what a
    /// `*` or a `**` in one does. `mapping` is the `**` form
    Extend {
        dest: RegisterId,
        container: Value,
        source: Value,
        mapping: bool,
    },
    /// merge the mapping a `**` names into the keywords of a call to `callee`
    ///
    /// not the `**` of a display: a call refuses a keyword given twice, where a display
    /// keeps the later value, and both refusals name the callee
    MergeKeywords {
        dest: RegisterId,
        container: Value,
        source: Value,
        callee: Value,
    },
    /// build an unboxed array from its elements — a `list` display whose elements
    /// are stored in a buffer of their own rather than as a `PyObject *` each
    ArrayNew { dest: RegisterId, items: Vec<Value> },
    /// read one element, bounds-checked the way a `list` index is
    ArrayGet {
        dest: RegisterId,
        array: Value,
        index: Value,
    },
    /// write one element. `dest` is the status bit, as for every checked write
    ArraySet {
        dest: RegisterId,
        array: Value,
        index: Value,
        value: Value,
    },
    /// how many elements it holds, which is a field read and cannot fail.
    ///
    /// the destination decides the representation: a tagged `int` where the length
    /// reaches source code, a fixed width where the lowering made the counter itself
    ArrayLen { dest: RegisterId, array: Value },
    /// how many elements it holds, read on the way into a loop that only appends to it
    /// into the register that counts them while the loop runs, with where the elements
    /// are and how many fit beside it — see [`Self::ArrayPush`]
    ArrayHoldLength { dest: RegisterId, array: Value },
    /// read one element at an index already known to be in range, so it needs no
    /// check.
    ///
    /// either the compiler owns the counter — a `for` over an array, where it is a
    /// machine integer — or a loop guard *proved* a source counter, where it is the
    /// tagged one that loop advances. an index neither covers takes [`Self::ArrayGet`]
    ArrayRead {
        dest: RegisterId,
        array: Value,
        index: Value,
    },
    /// append one, growing the buffer when it is full
    ///
    /// a growth moves the elements and never the header, so the register, and every other
    /// one holding the same list, still holds it afterwards. with `length`,
    /// the number of elements is the machine register it names rather than the buffer's
    /// own header, and the append advances that register in place: a loop that only
    /// appends keeps the count to itself, and writes it back with
    /// [`Self::ArrayStoreLength`] before anything reads the buffer again. the register is
    /// the one an [`Self::ArrayHoldLength`] filled, which keeps where the elements are and
    /// how many fit beside it, and a growth refreshes those
    ArrayPush {
        dest: RegisterId,
        array: Value,
        value: Value,
        length: Option<Value>,
    },
    /// write a count kept in a machine register back into the buffer's header
    ArrayStoreLength { array: Value, length: Value },
    /// `del container[index]`
    DeleteItem {
        dest: RegisterId,
        container: Value,
        index: Value,
    },
    /// `del receiver.name`
    DeleteAttr {
        dest: RegisterId,
        receiver: Value,
        name: String,
    },
    /// a `tuple` from anything iterable, which is how a starred tuple display is
    /// built: the pieces go into a list, and the list becomes the tuple
    ToTuple { dest: RegisterId, src: Value },
    /// read one element of a fixed-length tuple
    TupleGet {
        dest: RegisterId,
        src: Value,
        index: usize,
    },
    /// a call to a name the compilation unit does not own: resolved through the
    /// module namespace then builtins, and invoked with the python convention
    CallPython {
        dest: RegisterId,
        callee: String,
        args: Vec<Value>,
    },
    /// the module a `from` statement reads names off
    ///
    /// `__import__(name, globals, NULL, fromlist, level)`. the fromlist is what makes
    /// the importer resolve a *submodule* of that name, and the globals are what a
    /// relative import resolves its package from — the module dict has the
    /// `__name__` and `__package__` the interpreter would have read off the frame
    ImportModule {
        dest: RegisterId,
        name: String,
        fromlist: Box<[String]>,
        level: u32,
    },
    /// one name off an imported module
    ///
    /// not a plain attribute read: a name the module does not have is an
    /// `ImportError`, which is what a guarded lazy import catches
    ImportFrom {
        dest: RegisterId,
        module: Value,
        name: String,
    },
    /// `with EXPR`: the manager's `__enter__`
    Enter { dest: RegisterId, manager: Value },
    /// the `__exit__` — or with `is_async`, the `__aexit__` — a `with` calls on its way
    /// out, looked up as the block is entered and before `__enter__` runs, which is where
    /// python binds it: a class rebinding the method while the block runs does not
    /// change which one the block calls
    BindExit {
        dest: RegisterId,
        manager: Value,
        is_async: bool,
    },
    /// `__exit__`, on the normal path or with a live exception.
    ///
    /// `dest` is a bit: set when the exception was *suppressed*, so the caller
    /// re-raises when it is clear
    ExitContext {
        dest: RegisterId,
        manager: Value,
        /// what [`Self::BindExit`] looked up where the block was entered
        exit: Value,
        /// the live exception, or `None` on the normal path
        exception: Value,
    },
    /// the iterator a delegation drives: `iter(x)` or `x.__await__()`
    DelegateIter {
        dest: RegisterId,
        src: Value,
        /// `await` uses `__await__`; `yield from` uses the iteration protocol
        awaitable: bool,
    },
    /// one step of a delegation: send a value in, and report which of the three
    /// outcomes happened.
    ///
    /// the destination is a fixed `(object, bit)` tuple rather than two registers,
    /// because [`Self::dest`] reports *one* — a second destination would be invisible
    /// to liveness, and a register that is never killed is never released either
    DelegateStep {
        dest: RegisterId,
        inner: Value,
        sent: Value,
    },
    /// raise a standard error carrying a value.
    ///
    /// `assert cond, msg` is the shape that needs it: the message is a value rather
    /// than a literal, so the instance has to be built from it
    RaiseWith { error: StandardError, value: Value },
    /// a resumable frame has run to its end, handing back `value`.
    ///
    /// this is the *finish* of a generator or coroutine frame, and it is deliberately
    /// not a raise. python reports a finish as `StopIteration(value)`, but building
    /// that exception is only one of the two faces a finish has: the send slot
    /// (`am_send`) answers `PYGEN_RETURN` with the value itself and no exception at
    /// all. leaving the choice to codegen means the frame stores the value and the
    /// consumer decides, instead of every finish paying for an exception that is
    /// usually taken apart again immediately.
    ///
    /// keeping it apart from [`Self::RaiseStandard`] is the *correctness* half. a
    /// body that writes `raise StopIteration` has raised an exception, which python
    /// eventually converts to `RuntimeError` (pep 479) — it has not finished the
    /// frame with a value. the two lower to different operations here so that no
    /// later stage has to guess which was meant from the error class
    FinishFrame { value: Value },
    /// read a shared closure cell: a field that starts unset.
    ///
    /// unlike [`Self::GetField`] this can fail — reading a cell before anything
    /// wrote it is `UnboundLocalError`, which is what python does and what keeps a
    /// zeroed field from reading back as a valid value
    GetCell {
        dest: RegisterId,
        receiver: Value,
        class: String,
        field: String,
        /// whether the reading frame *closes over* the name rather than owning it,
        /// which is the difference between `NameError` and `UnboundLocalError`
        free: bool,
    },
    /// allocate an instance of an emitted class from its field values
    ///
    /// used for a closure environment: the values are copied in where the `def`
    /// runs, which is why only captures that cannot change afterwards are accepted
    NewInstance {
        dest: RegisterId,
        class: String,
        /// one entry per field, in layout order. `None` leaves the field *unset*,
        /// which is how a shared closure cell starts
        fields: Vec<Option<Value>>,
    },
    /// make the function object a nested function's name is bound to
    ///
    /// the body is a method of the environment class, and the function object holds
    /// the environment it hands that method as its receiver
    MakeClosure {
        dest: RegisterId,
        class: String,
        method: String,
        env: Value,
    },
    /// read a name this frame does not bind: the module namespace, then builtins.
    ///
    /// resolved on every read for the same reason a call is — a module global may
    /// be rebound, and python would see it
    LoadGlobal { dest: RegisterId, name: String },
    /// the `slice` object `a[i:j:k]` subscripts with
    ///
    /// deliberately *not* a [`Self::CallPython`] of the name `slice`, which is what
    /// this used to be. `str(n)` is a name in the source and resolving it through the
    /// namespace is right; a slice is written as punctuation and python builds it from
    /// the `BUILD_SLICE` instruction, never touching a name. `ast` defines a class of
    /// its own called `slice`, and the name lookup found *that* — so `self._source[i:]`
    /// inside its unparser built a deprecated AST node instead of a slice, and raised
    ///
    /// the three bounds are objects, `None` where the source left the bound out
    MakeSlice {
        dest: RegisterId,
        lower: Value,
        upper: Value,
        step: Value,
    },
    /// the `Ellipsis` singleton, which is what `...` evaluates to
    ///
    /// the same rule as [`Self::MakeSlice`]: `...` is punctuation rather than a name,
    /// so python loads the singleton as a constant and a module binding `Ellipsis` —
    /// `ast` binds one — cannot change what it means
    LoadEllipsis { dest: RegisterId },
    /// the module namespace itself, which is what `globals()` answers with
    ///
    /// the builtin cannot be called for it. `globals()` reads the *calling* frame's
    /// namespace, and a compiled function pushes no frame — so it would answer with
    /// whatever frame happens to be underneath, which is the caller's, in another
    /// module. reading one gave `None` for a name the module plainly binds, and
    /// `globals()["x"] = 1` bound `x` in the caller instead.
    ///
    /// the dict this reaches is the same one [`Self::LoadGlobal`] and
    /// [`Self::StoreGlobal`] reach, so a write through it is visible at once to the
    /// rest of the module and to the interpreted twin, exactly as python's is
    ModuleDict { dest: RegisterId },
    /// `warnings.warn(message, category, stacklevel)` with the context supplied rather
    /// than counted off frames
    ///
    /// `warn` blames the frame of whoever called it, and a compiled function pushes
    /// none — so the count starts one frame further out than the source meant. the one
    /// missing frame is this function's own, and everything python would have read off
    /// it is known: the file and the line come from the module's line table, and
    /// `__name__` and `__warningregistry__` are read out of the module namespace at the
    /// call. at a stack level of one that frame is the one blamed, and those four are
    /// the whole answer; above one the blamed frame is further out, and the runtime
    /// walks the real frames from the one this function would have stood on.
    ///
    /// a compiled function *below* this one is still a frame python would have counted
    /// and this cannot see. a caller in the same module is turned down for that when
    /// the module is pruned; one reached through a value or from another module is a
    /// frame an interpreted definition of this function would lose just the same
    Warn {
        dest: RegisterId,
        message: Value,
        /// the `category` the call wrote, when it wrote one. left out means python's
        /// own defaulting applies, which the runtime helper reproduces
        category: Option<Value>,
        /// the `stacklevel` the call wrote, as python counts it: one is the warning's
        /// own frame. a level at or below one is held at one, which is what `warn`'s
        /// own walk does with it
        stacklevel: u32,
        /// the byte offset the call is written at, which codegen turns into a line
        /// number through the same table the `#line` directives come from
        offset: u32,
    },
    /// bind a name in the module namespace: what an assignment under a `global`
    /// declaration does
    ///
    /// the other half of [`Self::LoadGlobal`], and it has to reach the same place. a
    /// register write is private to the frame, where python's binding is the module's
    /// — visible at once to every other reader, the interpreted twin included
    StoreGlobal {
        /// the status of the store, zero on success
        dest: RegisterId,
        name: String,
        value: Value,
    },
    /// unbind a name in the module namespace: `del x` under a `global x`
    ///
    /// a name that is not bound is a `NameError`, which is not what deleting from a
    /// dict raises — see `By_DeleteGlobal`
    DeleteGlobal { dest: RegisterId, name: String },
    /// unbind a local: `del x` where `x` is a register
    ///
    /// the unbound state is the byte the unbound-locals pass gives a register that
    /// some path may read before writing — set by every write, tested by every read.
    /// `del` puts it back to zero, so afterwards a read raises `UnboundLocalError`
    /// with python's own wording, a second `del` raises the same, and a later write
    /// binds the name again.
    ///
    /// the target is a `RegisterId` rather than a `Value` on purpose: this is a
    /// *place* and not a value, and a pass that substitutes an immediate into an
    /// operand would otherwise quietly retarget the unbinding. it is `dest` so that
    /// everything renumbering registers reaches it, and [`Self::unbinds`] is what
    /// tells the analyses that it is read as well as written
    DeleteLocal { dest: RegisterId },
    /// the type object of a class this module emits, by identity rather than by name
    ///
    /// a class decorator replaces the *namespace* entry, and a module may rebind the
    /// name outright — so a namespace read answers with whatever is there now. this
    /// answers with the class the `class` statement made, which is what python's own
    /// `__class__` cell holds
    LoadClass { dest: RegisterId, class: String },
    /// a call to a callable held in a register — a parameter, a local, anything
    /// that is a *value* rather than a name to resolve
    CallValue {
        dest: RegisterId,
        callee: Value,
        args: Vec<Value>,
    },
    /// a call through the function object a direct call to a module function was
    /// turned away from — see [`Self::FunctionStands`]
    ///
    /// the same call as [`Self::CallValue`], with keywords: the last `keywords.len()`
    /// arguments are passed under those names. it is the rare arm of a hot call, so it
    /// is written to cost that call nothing, where a call through a value is written
    /// to be fast itself
    CallThrough {
        dest: RegisterId,
        callee: Value,
        args: Vec<Value>,
        keywords: Vec<String>,
    },
    /// `receiver.name(args)` through the object protocol
    CallMethod {
        dest: RegisterId,
        receiver: Value,
        name: String,
        args: Vec<Value>,
    },
    /// `receiver.field` as a direct struct read, for a receiver whose class the
    /// compiler emitted. no hash lookup and no descriptor
    GetField {
        dest: RegisterId,
        receiver: Value,
        class: String,
        field: String,
    },
    /// raise `AttributeError` unless `receiver` has `field`
    ///
    /// an instance made by `__new__` without `__init__` has none of the fields
    /// `__init__` would have given it, and a field read at a compile-time offset would
    /// read what the allocation left there. so a read that nothing proves assigned is
    /// preceded by this, and [`Self::GetField`] itself stays a plain load. once a field
    /// is written nothing can take it away again — only a field `__init__` might leave
    /// out can be deleted, and that one's read tests for itself — which is what lets a
    /// later pass drop the ones an earlier write or test already answered
    RequireField {
        receiver: Value,
        class: String,
        field: String,
    },
    /// the read of a local, where python evaluates its name
    ///
    /// python raises `UnboundLocalError` as it evaluates the name of a local holding
    /// nothing, before anything to its right is evaluated. an operation tests the locals it
    /// takes, and in `j + h()` that is after `h()` has run. this stands where the name is
    /// evaluated, and is kept only for a local some path leaves unbound — see
    /// [`crate::unbound_locals::mark`]. it does nothing where the local is bound
    RequireBound { src: Value },
    /// whether `receiver` has `field`, as [`Self::RequireField`] asks it, for a
    /// question that has an answer other than raising: a class pattern naming an
    /// attribute the instance lacks does not match
    FieldIsSet {
        dest: RegisterId,
        receiver: Value,
        class: String,
        field: String,
    },
    /// `receiver.field = value` as a direct struct write
    SetField {
        receiver: Value,
        class: String,
        field: String,
        value: Value,
        /// whether the store takes over the reference `value`'s register holds and
        /// leaves the register empty, rather than retaining one of its own. set where
        /// the store is the register's last read
        moves: bool,
        /// whether the instance is already known to have the field, so a field with a
        /// byte saying whether it has been written need not be told again. set where an
        /// earlier write or test of the same field of the same object proves it
        present: bool,
    },
    /// leave a cell of an emitted class unset, letting go of what it held, so the next
    /// read of it raises as a read of a name with no value does. the cell an
    /// `except ... as e` binds is unbound this way where its handler ends
    UnsetCell {
        receiver: Value,
        class: String,
        field: String,
    },
    /// `receiver.name`
    GetAttr {
        dest: RegisterId,
        receiver: Value,
        name: String,
    },
    /// `receiver.name = value`
    SetAttr {
        /// a bit register that is 2 on failure, so the error check has somewhere
        /// to look
        dest: RegisterId,
        receiver: Value,
        name: String,
        value: Value,
    },
    /// `receiver.name` through the object protocol, narrowed to the representation `dest`
    /// holds — the arm a licensed field or property read takes where the licence does not
    /// stand
    ///
    /// the same as a [`Self::GetAttr`] of an object and a [`Self::Unbox`] of what it answered,
    /// done as one call the C keeps out of line. the arm is the rare one of a test asked on
    /// every trip, and as two operations it gave the function a register, a retain, a
    /// release and two error tests of its own — enough that the C compiler stopped writing
    /// an accessor out in place at all
    ReadAttribute {
        dest: RegisterId,
        receiver: Value,
        name: String,
    },
    /// `receiver.name = value` through the object protocol, with `value` boxed the way its
    /// representation boxes — the write [`Self::ReadAttribute`] is the read of. `dest` is the
    /// status bit, 2 on failure
    WriteAttribute {
        dest: RegisterId,
        receiver: Value,
        name: String,
        value: Value,
    },
    /// a list display, from already-boxed elements
    ///
    /// `moves` names the items that hand their register's reference over rather than
    /// having one taken for them, by index — see [`Self::TupleBuild`], whose `moves`
    /// means the same thing. a list and a tuple write their elements with a store that
    /// takes a reference over, which is what makes the handover possible; a set and a
    /// dict insert through a call that takes a reference of its own, so there is nothing
    /// for them to be handed
    BuildList {
        dest: RegisterId,
        items: Vec<Value>,
        moves: BTreeSet<usize>,
    },
    /// a set display
    BuildSet { dest: RegisterId, items: Vec<Value> },
    /// a tuple display
    BuildTuple {
        dest: RegisterId,
        items: Vec<Value>,
        moves: BTreeSet<usize>,
    },
    /// a dict display, as alternating keys and values
    BuildDict { dest: RegisterId, pairs: Vec<Value> },
    /// `container[index]`
    GetItem {
        dest: RegisterId,
        container: Value,
        /// an object, or an integer register — an integer index stays in its
        /// register on the fast path rather than being boxed for the lookup
        index: Value,
    },
    /// `k in d` answered by the very lookup `d[k]` would go on to make
    ///
    /// a membership test and the read that follows it hash the same key and walk
    /// the same table, and on a histogram loop that pair is most of the running
    /// time. this asks the table once and reports both answers in one register: a
    /// new reference to the value where the key is there, and null where it is
    /// not. failure is null with an exception set, the same three outcomes
    /// [`Self::IterNext`] has and tested the same way
    ///
    /// asking once is a *runtime*-checked fact rather than a static one, because
    /// both things it would take to make asking twice observable are ordinary
    /// python. a dict subclass may have overridden `__contains__` or
    /// `__getitem__`, and a key may have a `__hash__` that counts how often it is
    /// called — so the single probe is taken only for an exact dict keyed by an
    /// exact `str`, and everything else goes through the protocol twice, in the
    /// order it would have: `__contains__`, and then `__getitem__` only where that
    /// said yes
    DictFind {
        dest: RegisterId,
        container: Value,
        key: Value,
    },
    /// `s[i]` where the container is a `str` and the index an integer
    ///
    /// a character of a `str` is a `str`, so this writes its own representation and
    /// the check the general form needs on the way back is not needed here. a
    /// subclass may have overridden `__getitem__` and may hand back anything at all,
    /// so the emitted form checks the exact type and falls back to the protocol —
    /// and to that check — when it does not hold
    StrGetItem {
        dest: RegisterId,
        container: Value,
        index: Value,
    },
    /// `s[i] <op> c`, where `s` is a `str` and `c` a `str` of exactly one code point
    ///
    /// a `str` compares by code point, so a right-hand side of one code point makes
    /// the whole comparison a question about the character's code point — and an
    /// exact `str` holds its code points directly. the character never has to become
    /// a `str` of its own, which is the entire cost of a scan that only ever asks
    /// what a character *is*
    ///
    /// the emitted form still reads an object where it has to: a subclass may have
    /// overridden `__getitem__` and may hand back any `str` at all, and an index out
    /// of range still has to raise. both take the same route [`Self::StrGetItem`]
    /// would, so neither the answer nor the `IndexError` moves
    StrItemCompare {
        dest: RegisterId,
        op: CmpOp,
        container: Value,
        index: Value,
        /// the one-character right-hand side, which is exactly one code point by
        /// being a `char` at all
        character: char,
    },
    /// `container[index] = value`, with a bit result so failure has a home
    SetItem {
        dest: RegisterId,
        container: Value,
        index: Value,
        value: Value,
    },
    /// one f-string interpolation: a conversion, then a format spec
    Format {
        dest: RegisterId,
        value: Value,
        /// `None` means no spec at all
        spec: Option<Value>,
        conversion: Conversion,
    },
    /// take the pending exception out of the thread state. a null result means
    /// nothing was set, which the handler block tests with `IsNull`
    FetchException { dest: RegisterId },
    /// whether a fetched exception matches a class, or any class in a tuple of them
    ///
    /// the class is an ordinary operand rather than a builtin name, so a user-defined
    /// exception, a tuple handler and a *shadowed* builtin all take the same path
    ExceptionMatches {
        dest: RegisterId,
        value: Value,
        class: Value,
    },
    /// enter an `except` block: mark the caught exception as the one being handled,
    /// and hand back whatever was being handled before
    PushHandled { dest: RegisterId, value: Value },
    /// leave one, putting back what [`Self::PushHandled`] handed over
    PopHandled { value: Value },
    /// let go of what a register holds, and leave it empty
    ///
    /// the value is always a register the frame owns. emptying it is what lets every
    /// later release of the same register — the one each exit makes, and the one a
    /// write makes of the value it replaces — find nothing rather than release twice
    ///
    /// a non-empty `path` lets go of one reference inside a fixed-length tuple instead:
    /// the element it names, following elements outermost first. only that one is
    /// emptied, and the rest of the tuple goes on holding what it holds
    Release { value: Value, path: Box<[usize]> },
    /// `dest = src`, or one element of it, taking over the reference `src` holds
    /// there rather than retaining one of its own, and leaving that place empty
    ///
    /// a copy or an element read that is the last thing to read its source place
    /// becomes one of these, and the release that would have followed it goes: the
    /// value is handed along, so nothing is let go of and nothing is retained. the
    /// empty place is what every later release of it finds
    Move {
        dest: RegisterId,
        src: Value,
        path: Box<[usize]>,
    },
    /// `raise <exception>`, optionally `from <cause>`
    ///
    /// the general form. a class is instantiated, an instance raised as it is
    RaiseObject {
        exception: Value,
        cause: Option<Value>,
    },
    /// put a fetched exception back, for an unmatched handler or a bare re-raise
    Reraise { value: Value },
    /// put a fetched exception back as it leaves a generator's frame, which is a
    /// re-raise that pep 479 has something to say about: a `StopIteration` becomes the
    /// `RuntimeError` python makes of one, with the original as its cause.
    ///
    /// only a generator expression built at once needs it, where the loop the
    /// generator's frame would have run stands in the frame around it instead
    LeaveGenerator { value: Value },
    /// `iter(o)`
    ///
    /// `cursor` names a machine-integer register the loop keeps its position in, and
    /// asks for the walked-by-index form: an *exact* list is its own iterator, held
    /// in `dest` the way a real iterator would be, and everything else still gets one
    /// from `iter(o)`. see [`Self::IterNext`], which has to agree with this about
    /// which form it is in — the two are only ever built as a pair
    GetIter {
        dest: RegisterId,
        src: Value,
        cursor: Option<RegisterId>,
    },
    /// one step of an iterator. a null result means exhausted *or* failed, which
    /// the emitted error check distinguishes with `PyErr_Occurred`
    ///
    /// with a `cursor`, a step over an exact list is a bounds test and a load rather
    /// than a call through `tp_iternext`. the cursor register is read and written in
    /// place, which is why it is not a `dest`: the step's destination is the element.
    ///
    /// the list's length is read again every step, because that is what cpython's own
    /// list iterator does — a list appended to under a `for` keeps feeding it, and one
    /// popped from ends it early. a length taken once at the top would quietly
    /// disagree with the interpreter about both
    IterNext {
        dest: RegisterId,
        iter: Value,
        cursor: Option<RegisterId>,
    },
    /// whether an object register is null, as a bit. this is how an exhausted
    /// iterator is tested, so it must not itself be treated as an error
    IsNull { dest: RegisterId, src: Value },
    /// the value an exception carries when it is a `StopIteration`, and null when `src` is
    /// anything else. it asks and raises nothing: a delegation reads an exception thrown
    /// in at its suspension through this, to tell the inner iterator finishing from an
    /// error
    StopIterationValue { dest: RegisterId, src: Value },
    /// the ops that follow were written at `position`, until the next of these
    ///
    /// python names the line of the instruction that raised in a traceback, and one
    /// statement can span several lines. so rather than a span per op, which every pass
    /// would have to carry, a block records where its first op was written, and the
    /// frontend writes one of these wherever the line changes after that. it does nothing,
    /// reads nothing and cannot fail — codegen reads it back to say which line a failing
    /// op's traceback entry names
    Line { position: Position },
    /// the length of a sized object, as a tagged int
    Len { dest: RegisterId, src: Value },
    /// concatenate two strings
    StrConcat {
        dest: RegisterId,
        lhs: Value,
        rhs: Value,
        /// whether the operation takes over the left operand's register, leaving it
        /// holding nothing.
        ///
        /// a `str` grows in place only for its *sole* owner, so a concatenation that
        /// leaves the register owning one too can never be anything but a copy —
        /// which is what makes a chain of them quadratic. handing the reference over
        /// is what puts the count at one.
        ///
        /// only `by_opt`'s `str_append` pass sets this, and only for a register
        /// nothing reads again — the error edge included, so a failure that empties
        /// the register cannot be observed either
        consumes_lhs: bool,
        concatenation: Concatenation,
    },
    /// `str(n)` where `n` is a tagged integer
    ///
    /// this is a [`Self::CallPython`] of the name `str` and nothing more: the name is
    /// resolved through the module namespace on every trip, so a module that rebinds
    /// `str` — in its own source or through a write to `globals()` — is obeyed exactly
    /// as it was before. what is different is only what happens once the resolution
    /// has answered with the builtin.
    ///
    /// the general form has to give the integer an object representation to pass it,
    /// and `str` of that object then formats it through a writer — two allocations to
    /// produce a handful of ascii digits that were already in a register. the digits
    /// are written straight into one string instead.
    ///
    /// only `by_opt`'s `str_of_int` pass produces this
    StrOfInt { dest: RegisterId, value: Value },
    /// `lhs + str(n)` where `n` is a tagged integer
    ///
    /// this is a [`Self::StrOfInt`] and the [`Self::StrConcat`] that reads it, done
    /// as one thing. separately they allocate twice — the digits get a string of
    /// their own, and then the concatenation allocates the answer and copies both
    /// halves into it — when the length of the answer was settled before either
    /// allocation happened. so the digits are written where they end up.
    ///
    /// the name `str` is still resolved through the module namespace on every trip
    /// and the resolution is still compared rather than assumed, exactly as
    /// [`Self::StrOfInt`] describes; and when it does not answer with the builtin,
    /// what the digits become is still checked to be a `str` before it is
    /// concatenated, because the module's own `str` may return anything at all.
    ///
    /// there is no `consumes_lhs` here because the pass that produces this runs
    /// after `str_append`, and declines any concatenation that pass has already
    /// claimed. an accumulation keeps its in-place append, which is the cheaper
    /// shape of the two.
    ///
    /// only `by_opt`'s `str_concat_int` pass produces this
    StrConcatInt {
        dest: RegisterId,
        lhs: Value,
        value: Value,
        /// whether this is `lhs += str(n)`, which asks a subclass's `__iadd__` first
        mutation: Mutation,
    },
    /// raise a standard error with a fixed message
    RaiseStandard {
        error: StandardError,
        message: String,
    },
}

impl Op {
    /// every class of this module's own that the operation reaches into
    ///
    /// a class whose storage is appended past a base's instance can only be reached
    /// through the type the emitter builds for it, at an offset no other type has —
    /// so before a module may leave such a class unbuilt and keep the rest of itself
    /// compiled, it has to know that nothing compiled would have read one. these are
    /// the operations that would: the six that name a class outright, the direct call
    /// to one of its methods, and the narrowing whose destination type is an instance.
    ///
    /// deliberately written without a catch-all arm. an operation added later with a
    /// class in it is then a compile error here rather than an operation that quietly
    /// answers "none" and lets a class be left out from under it
    pub(crate) fn named_classes(&self) -> Vec<&str> {
        match self {
            Self::GetCell { class, .. }
            | Self::NewInstance { class, .. }
            | Self::MakeClosure { class, .. }
            | Self::LoadClass { class, .. }
            | Self::GetField { class, .. }
            | Self::RequireField { class, .. }
            | Self::FieldIsSet { class, .. }
            | Self::HoldsLayout { class, .. }
            | Self::SetField { class, .. }
            | Self::UnsetCell { class, .. } => vec![class.as_str()],
            // a method reached directly rather than through the type, which only a
            // class the emitter laid out has
            Self::CallNative { owner, .. } => owner.as_deref().into_iter().collect(),
            // the class the licence named, which is one this module emitted
            Self::LicenceHolds { class, .. } => vec![class.as_str()],
            Self::Unbox { to, .. } => to.instance_classes(),
            Self::Assign { .. }
            | Self::RequireBound { .. }
            | Self::IntBinary { .. }
            | Self::FloatBinary { .. }
            | Self::IntCompare { .. }
            | Self::ObjectBinary { .. }
            | Self::ObjectCompare { .. }
            | Self::ObjectRichCompare { .. }
            | Self::StrCompare { .. }
            | Self::Truthy { .. }
            | Self::FloatCompare { .. }
            | Self::Unary { .. }
            | Self::Box { .. }
            | Self::FloatObjectBinary { .. }
            | Self::IsInstance { .. }
            | Self::CheckSound { .. }
            | Self::MatchAttr { .. }
            | Self::MethodStands { .. }
            | Self::BuiltinStands { .. }
            | Self::OnceBound { .. }
            | Self::LoopGuardsHold { .. }
            | Self::ResolveFunction { .. }
            | Self::FunctionStood { .. }
            | Self::FunctionStands { .. }
            | Self::FunctionCallee { .. }
            | Self::AccessorStands { .. }
            | Self::FieldStands { .. }
            | Self::DictShadows { .. }
            | Self::IsMissing { .. }
            | Self::MatchSlice { .. }
            | Self::FloatObjectCompare { .. }
            | Self::MatchKey { .. }
            | Self::MatchRest { .. }
            | Self::AsyncContext { .. }
            | Self::AsyncIter { .. }
            | Self::IsMapping { .. }
            | Self::IsExactly { .. }
            | Self::IsSequence { .. }
            | Self::Contains { .. }
            | Self::Identity { .. }
            | Self::IntToFloat { .. }
            | Self::TagShort { .. }
            | Self::TupleBuild { .. }
            | Self::Unpack { .. }
            | Self::CallUnpacked { .. }
            | Self::Extend { .. }
            | Self::MergeKeywords { .. }
            | Self::ArrayNew { .. }
            | Self::ArrayGet { .. }
            | Self::ArraySet { .. }
            | Self::ArrayLen { .. }
            | Self::ArrayHoldLength { .. }
            | Self::ArrayRead { .. }
            | Self::ArrayPush { .. }
            | Self::ArrayStoreLength { .. }
            | Self::DeleteItem { .. }
            | Self::DeleteAttr { .. }
            | Self::ToTuple { .. }
            | Self::TupleGet { .. }
            | Self::CallPython { .. }
            | Self::ImportModule { .. }
            | Self::ImportFrom { .. }
            | Self::Enter { .. }
            | Self::BindExit { .. }
            | Self::ExitContext { .. }
            | Self::DelegateIter { .. }
            | Self::DelegateStep { .. }
            | Self::RaiseWith { .. }
            | Self::FinishFrame { .. }
            | Self::LoadGlobal { .. }
            | Self::MakeSlice { .. }
            | Self::LoadEllipsis { .. }
            | Self::ModuleDict { .. }
            | Self::Warn { .. }
            | Self::StoreGlobal { .. }
            | Self::DeleteGlobal { .. }
            | Self::DeleteLocal { .. }
            | Self::CallValue { .. }
            | Self::CallThrough { .. }
            | Self::CallMethod { .. }
            | Self::GetAttr { .. }
            | Self::SetAttr { .. }
            | Self::ReadAttribute { .. }
            | Self::WriteAttribute { .. }
            | Self::BuildList { .. }
            | Self::BuildSet { .. }
            | Self::BuildTuple { .. }
            | Self::BuildDict { .. }
            | Self::GetItem { .. }
            | Self::DictFind { .. }
            | Self::StrGetItem { .. }
            | Self::StrItemCompare { .. }
            | Self::SetItem { .. }
            | Self::Format { .. }
            | Self::FetchException { .. }
            | Self::ExceptionMatches { .. }
            | Self::PushHandled { .. }
            | Self::PopHandled { .. }
            | Self::Release { .. }
            | Self::Move { .. }
            | Self::RaiseObject { .. }
            | Self::Reraise { .. }
            | Self::LeaveGenerator { .. }
            | Self::GetIter { .. }
            | Self::IterNext { .. }
            | Self::IsNull { .. }
            | Self::StopIterationValue { .. }
            | Self::Line { .. }
            | Self::Len { .. }
            | Self::StrConcat { .. }
            | Self::StrOfInt { .. }
            | Self::StrConcatInt { .. }
            | Self::RaiseStandard { .. } => Vec::new(),
        }
    }

    /// the register this operation *unbinds*, if any
    ///
    /// [`Self::dest`] answers "which register does this leave a new value in", and
    /// `del x` is the one operation for which that is the wrong question: it leaves
    /// its destination holding nothing, and it *reads* it on the way — both to answer
    /// whether the name was bound and to release what it held. so every analysis that
    /// asks what an operation reads has to ask this too, or it concludes the value was
    /// dead at the `del` and hands the reference away underneath it
    pub fn unbinds(&self) -> Option<RegisterId> {
        match self {
            Self::DeleteLocal { dest } => Some(*dest),
            _ => None,
        }
    }

    /// the position register a `for` loop keeps its cursor in, if it is walking an
    /// exact list by index
    ///
    /// it is read and written by the same operation, so it is neither a [`Self::dest`]
    /// nor one of the [`Self::operands`] — which means anything walking a function's
    /// registers has to ask for it separately or it will look dead
    pub fn loop_cursor(&self) -> Option<RegisterId> {
        match self {
            Self::GetIter { cursor, .. } | Self::IterNext { cursor, .. } => *cursor,
            _ => None,
        }
    }

    /// the loop cursor, mutably — see [`Op::loop_cursor`]
    pub fn loop_cursor_mut(&mut self) -> Option<&mut RegisterId> {
        match self {
            Self::GetIter { cursor, .. } | Self::IterNext { cursor, .. } => cursor.as_mut(),
            _ => None,
        }
    }

    /// the register this operation writes, if any
    pub fn dest(&self) -> Option<RegisterId> {
        match self {
            Self::Assign { dest, .. }
            | Self::Move { dest, .. }
            | Self::Contains { dest, .. }
            | Self::AsyncContext { dest, .. }
            | Self::AsyncIter { dest, .. }
            | Self::FloatObjectCompare { dest, .. }
            | Self::MatchKey { dest, .. }
            | Self::MatchRest { dest, .. }
            | Self::IsMapping { dest, .. }
            | Self::IsExactly { dest, .. }
            | Self::HoldsLayout { dest, .. }
            | Self::MatchAttr { dest, .. }
            | Self::MethodStands { dest, .. }
            | Self::BuiltinStands { dest, .. }
            | Self::OnceBound { dest, .. }
            | Self::LoopGuardsHold { dest, .. }
            | Self::ResolveFunction { dest, .. }
            | Self::FunctionStood { dest, .. }
            | Self::FunctionStands { dest, .. }
            | Self::FunctionCallee { dest, .. }
            | Self::AccessorStands { dest, .. }
            | Self::FieldStands { dest, .. }
            | Self::DictShadows { dest, .. }
            | Self::IsMissing { dest, .. }
            | Self::MatchSlice { dest, .. }
            | Self::IsInstance { dest, .. }
            | Self::IsSequence { dest, .. }
            | Self::Identity { dest, .. }
            | Self::FloatObjectBinary { dest, .. }
            | Self::IntToFloat { dest, .. }
            | Self::TagShort { dest, .. }
            | Self::IntBinary { dest, .. }
            | Self::FloatBinary { dest, .. }
            | Self::IntCompare { dest, .. }
            | Self::ObjectBinary { dest, .. }
            | Self::ObjectCompare { dest, .. }
            | Self::ObjectRichCompare { dest, .. }
            | Self::StrCompare { dest, .. }
            | Self::Truthy { dest, .. }
            | Self::FloatCompare { dest, .. }
            | Self::Unary { dest, .. }
            | Self::Box { dest, .. }
            | Self::Unbox { dest, .. }
            | Self::TupleBuild { dest, .. }
            | Self::Len { dest, .. }
            | Self::StrOfInt { dest, .. }
            | Self::StrConcatInt { dest, .. }
            | Self::CallPython { dest, .. }
            | Self::ImportModule { dest, .. }
            | Self::ImportFrom { dest, .. }
            | Self::CallValue { dest, .. }
            | Self::CallThrough { dest, .. }
            | Self::LoadGlobal { dest, .. }
            | Self::MakeSlice { dest, .. }
            | Self::LoadEllipsis { dest }
            | Self::ModuleDict { dest }
            | Self::Warn { dest, .. }
            | Self::StoreGlobal { dest, .. }
            | Self::DeleteGlobal { dest, .. }
            | Self::DeleteLocal { dest }
            | Self::LoadClass { dest, .. }
            | Self::NewInstance { dest, .. }
            | Self::GetCell { dest, .. }
            | Self::Enter { dest, .. }
            | Self::BindExit { dest, .. }
            | Self::ExitContext { dest, .. }
            | Self::DelegateIter { dest, .. }
            | Self::DelegateStep { dest, .. }
            | Self::MakeClosure { dest, .. }
            | Self::CallMethod { dest, .. }
            | Self::GetField { dest, .. }
            | Self::FieldIsSet { dest, .. }
            | Self::GetAttr { dest, .. }
            | Self::SetAttr { dest, .. }
            | Self::ReadAttribute { dest, .. }
            | Self::WriteAttribute { dest, .. }
            | Self::BuildList { dest, .. }
            | Self::BuildSet { dest, .. }
            | Self::BuildTuple { dest, .. }
            | Self::BuildDict { dest, .. }
            | Self::GetItem { dest, .. }
            | Self::DictFind { dest, .. }
            | Self::StrGetItem { dest, .. }
            | Self::StrItemCompare { dest, .. }
            | Self::SetItem { dest, .. }
            | Self::Format { dest, .. }
            | Self::FetchException { dest, .. }
            | Self::ExceptionMatches { dest, .. }
            | Self::GetIter { dest, .. }
            | Self::IterNext { dest, .. }
            | Self::IsNull { dest, .. }
            | Self::StopIterationValue { dest, .. }
            | Self::StrConcat { dest, .. }
            | Self::TupleGet { dest, .. }
            | Self::Unpack { dest, .. }
            | Self::ToTuple { dest, .. }
            | Self::ArrayNew { dest, .. }
            | Self::ArrayGet { dest, .. }
            | Self::ArraySet { dest, .. }
            | Self::ArrayLen { dest, .. }
            | Self::ArrayHoldLength { dest, .. }
            | Self::ArrayRead { dest, .. }
            | Self::DeleteItem { dest, .. }
            | Self::DeleteAttr { dest, .. }
            | Self::ArrayPush { dest, .. }
            | Self::Extend { dest, .. }
            | Self::MergeKeywords { dest, .. }
            | Self::CallUnpacked { dest, .. }
            | Self::PushHandled { dest, .. } => Some(*dest),
            Self::CallNative { dest, .. } => *dest,
            Self::RaiseStandard { .. }
            | Self::RaiseWith { .. }
            | Self::FinishFrame { .. }
            | Self::RaiseObject { .. }
            | Self::PopHandled { .. }
            | Self::Release { .. }
            | Self::ArrayStoreLength { .. }
            | Self::Reraise { .. }
            | Self::LeaveGenerator { .. }
            | Self::LicenceHolds { .. }
            | Self::RequireField { .. }
            | Self::RequireBound { .. }
            | Self::CheckSound { .. }
            | Self::Line { .. }
            | Self::SetField { .. }
            | Self::UnsetCell { .. } => None,
        }
    }

    /// the register this operation writes, mutably
    ///
    /// the mirror of [`Self::dest`], arm for arm. a pass that redirects a write
    /// asks this one and asks [`Self::dest`] to decide whether it may — the two
    /// covering different operations would let a redirect silently not happen
    pub fn dest_mut(&mut self) -> Option<&mut RegisterId> {
        match self {
            Self::Assign { dest, .. }
            | Self::Move { dest, .. }
            | Self::Contains { dest, .. }
            | Self::AsyncContext { dest, .. }
            | Self::AsyncIter { dest, .. }
            | Self::FloatObjectCompare { dest, .. }
            | Self::MatchKey { dest, .. }
            | Self::MatchRest { dest, .. }
            | Self::IsMapping { dest, .. }
            | Self::IsExactly { dest, .. }
            | Self::HoldsLayout { dest, .. }
            | Self::MatchAttr { dest, .. }
            | Self::MethodStands { dest, .. }
            | Self::BuiltinStands { dest, .. }
            | Self::OnceBound { dest, .. }
            | Self::LoopGuardsHold { dest, .. }
            | Self::ResolveFunction { dest, .. }
            | Self::FunctionStood { dest, .. }
            | Self::FunctionStands { dest, .. }
            | Self::FunctionCallee { dest, .. }
            | Self::AccessorStands { dest, .. }
            | Self::FieldStands { dest, .. }
            | Self::DictShadows { dest, .. }
            | Self::IsMissing { dest, .. }
            | Self::MatchSlice { dest, .. }
            | Self::IsInstance { dest, .. }
            | Self::IsSequence { dest, .. }
            | Self::Identity { dest, .. }
            | Self::FloatObjectBinary { dest, .. }
            | Self::IntToFloat { dest, .. }
            | Self::TagShort { dest, .. }
            | Self::IntBinary { dest, .. }
            | Self::FloatBinary { dest, .. }
            | Self::IntCompare { dest, .. }
            | Self::ObjectBinary { dest, .. }
            | Self::ObjectCompare { dest, .. }
            | Self::ObjectRichCompare { dest, .. }
            | Self::StrCompare { dest, .. }
            | Self::Truthy { dest, .. }
            | Self::FloatCompare { dest, .. }
            | Self::Unary { dest, .. }
            | Self::Box { dest, .. }
            | Self::Unbox { dest, .. }
            | Self::TupleBuild { dest, .. }
            | Self::Len { dest, .. }
            | Self::StrOfInt { dest, .. }
            | Self::StrConcatInt { dest, .. }
            | Self::CallPython { dest, .. }
            | Self::ImportModule { dest, .. }
            | Self::ImportFrom { dest, .. }
            | Self::CallValue { dest, .. }
            | Self::CallThrough { dest, .. }
            | Self::LoadGlobal { dest, .. }
            | Self::MakeSlice { dest, .. }
            | Self::LoadEllipsis { dest }
            | Self::ModuleDict { dest }
            | Self::Warn { dest, .. }
            | Self::StoreGlobal { dest, .. }
            | Self::DeleteGlobal { dest, .. }
            | Self::DeleteLocal { dest }
            | Self::LoadClass { dest, .. }
            | Self::NewInstance { dest, .. }
            | Self::GetCell { dest, .. }
            | Self::Enter { dest, .. }
            | Self::BindExit { dest, .. }
            | Self::ExitContext { dest, .. }
            | Self::DelegateIter { dest, .. }
            | Self::DelegateStep { dest, .. }
            | Self::MakeClosure { dest, .. }
            | Self::CallMethod { dest, .. }
            | Self::GetField { dest, .. }
            | Self::FieldIsSet { dest, .. }
            | Self::GetAttr { dest, .. }
            | Self::SetAttr { dest, .. }
            | Self::ReadAttribute { dest, .. }
            | Self::WriteAttribute { dest, .. }
            | Self::BuildList { dest, .. }
            | Self::BuildSet { dest, .. }
            | Self::BuildTuple { dest, .. }
            | Self::BuildDict { dest, .. }
            | Self::GetItem { dest, .. }
            | Self::DictFind { dest, .. }
            | Self::StrGetItem { dest, .. }
            | Self::StrItemCompare { dest, .. }
            | Self::SetItem { dest, .. }
            | Self::Format { dest, .. }
            | Self::FetchException { dest, .. }
            | Self::ExceptionMatches { dest, .. }
            | Self::GetIter { dest, .. }
            | Self::IterNext { dest, .. }
            | Self::IsNull { dest, .. }
            | Self::StopIterationValue { dest, .. }
            | Self::StrConcat { dest, .. }
            | Self::TupleGet { dest, .. }
            | Self::Unpack { dest, .. }
            | Self::ToTuple { dest, .. }
            | Self::ArrayNew { dest, .. }
            | Self::ArrayGet { dest, .. }
            | Self::ArraySet { dest, .. }
            | Self::ArrayLen { dest, .. }
            | Self::ArrayHoldLength { dest, .. }
            | Self::ArrayRead { dest, .. }
            | Self::DeleteItem { dest, .. }
            | Self::DeleteAttr { dest, .. }
            | Self::ArrayPush { dest, .. }
            | Self::Extend { dest, .. }
            | Self::MergeKeywords { dest, .. }
            | Self::CallUnpacked { dest, .. }
            | Self::PushHandled { dest, .. } => Some(dest),
            Self::CallNative { dest, .. } => dest.as_mut(),
            Self::RaiseStandard { .. }
            | Self::RaiseWith { .. }
            | Self::FinishFrame { .. }
            | Self::RaiseObject { .. }
            | Self::PopHandled { .. }
            | Self::Release { .. }
            | Self::ArrayStoreLength { .. }
            | Self::Reraise { .. }
            | Self::LeaveGenerator { .. }
            | Self::LicenceHolds { .. }
            | Self::RequireField { .. }
            | Self::RequireBound { .. }
            | Self::CheckSound { .. }
            | Self::Line { .. }
            | Self::SetField { .. }
            | Self::UnsetCell { .. } => None,
        }
    }

    /// every operand this operation reads
    pub fn operands(&self) -> Vec<&Value> {
        match self {
            Self::LoopGuardsHold { exact, .. } => exact.iter().collect(),
            Self::CheckSound { src, target } => {
                std::iter::once(src).chain(target.classes()).collect()
            }
            Self::AsyncContext {
                manager,
                exit: Some(exit),
                exception: Some(exception),
                ..
            } => vec![manager, exit, exception],
            Self::Assign { src, .. }
            | Self::Move { src, .. }
            | Self::Box { src, .. }
            | Self::MethodStands { src, .. }
            | Self::FunctionStands { src, .. }
            | Self::FunctionCallee { src, .. }
            | Self::AccessorStands { src, .. }
            | Self::FieldStands { src, .. }
            | Self::LicenceHolds { src, .. }
            | Self::RequireBound { src }
            | Self::DictShadows { src, .. }
            | Self::IsMissing { src, .. }
            | Self::IsMapping { src, .. }
            | Self::IsExactly { src, .. }
            | Self::HoldsLayout { src, .. }
            | Self::AsyncIter { src, .. }
            | Self::AsyncContext {
                manager: src,
                exception: None,
                ..
            }
            | Self::AsyncContext {
                manager: src,
                exit: None,
                ..
            }
            | Self::BindExit { manager: src, .. }
            | Self::MatchAttr {
                subject: src,
                class: None,
                ..
            }
            | Self::MatchSlice { sequence: src, .. }
            | Self::IsSequence { src, .. }
            | Self::IntToFloat { src, .. }
            | Self::TagShort { src, .. }
            | Self::Unbox { src, .. }
            | Self::Truthy { src, .. }
            | Self::Len { src, .. }
            | Self::StrOfInt { value: src, .. }
            | Self::GetIter { src, .. }
            | Self::IsNull { src, .. }
            | Self::StopIterationValue { src, .. }
            | Self::TupleGet { src, .. }
            | Self::Unpack { src, .. }
            | Self::ToTuple { src, .. } => vec![src],
            Self::MatchKey {
                map: lhs, key: rhs, ..
            }
            | Self::MatchRest {
                map: lhs,
                keys: rhs,
                ..
            }
            | Self::MatchAttr {
                subject: lhs,
                class: Some(rhs),
                ..
            }
            | Self::IsInstance {
                src: lhs,
                class: rhs,
                ..
            }
            | Self::Identity { lhs, rhs, .. }
            | Self::Contains {
                value: lhs,
                container: rhs,
                ..
            }
            | Self::FloatObjectBinary { lhs, rhs, .. }
            | Self::FloatObjectCompare { lhs, rhs, .. }
            | Self::IntBinary { lhs, rhs, .. }
            | Self::FloatBinary { lhs, rhs, .. }
            | Self::IntCompare { lhs, rhs, .. }
            | Self::ObjectBinary { lhs, rhs, .. }
            | Self::ObjectCompare { lhs, rhs, .. }
            | Self::ObjectRichCompare { lhs, rhs, .. }
            | Self::StrCompare { lhs, rhs, .. }
            | Self::StrConcat { lhs, rhs, .. }
            | Self::StrConcatInt {
                lhs, value: rhs, ..
            }
            | Self::FloatCompare { lhs, rhs, .. } => vec![lhs, rhs],
            Self::Unary { operand, .. } => vec![operand],
            Self::CallNative { args, .. } | Self::CallPython { args, .. } => args.iter().collect(),
            Self::CallValue { callee, args, .. } | Self::CallThrough { callee, args, .. } => {
                let mut all = vec![callee];
                all.extend(args.iter());
                all
            }
            Self::NewInstance { fields, .. } => fields.iter().flatten().collect(),
            Self::MakeClosure { env, .. } => vec![env],
            Self::GetCell { receiver, .. } => vec![receiver],
            Self::IterNext { iter, .. } => vec![iter],
            Self::CallMethod { receiver, args, .. } => {
                let mut all = vec![receiver];
                all.extend(args.iter());
                all
            }
            Self::GetAttr { receiver, .. }
            | Self::ReadAttribute { receiver, .. }
            | Self::GetField { receiver, .. }
            | Self::RequireField { receiver, .. }
            | Self::FieldIsSet { receiver, .. }
            | Self::UnsetCell { receiver, .. } => vec![receiver],
            Self::ImportFrom { module, .. } => vec![module],
            Self::SetField {
                receiver, value, ..
            } => vec![receiver, value],
            Self::SetAttr {
                receiver, value, ..
            }
            | Self::WriteAttribute {
                receiver, value, ..
            } => vec![receiver, value],
            Self::StoreGlobal { value, .. } => vec![value],
            Self::TupleBuild { items, .. }
            | Self::BuildList { items, .. }
            | Self::BuildSet { items, .. }
            | Self::BuildTuple { items, .. } => items.iter().collect(),
            Self::BuildDict { pairs, .. } => pairs.iter().collect(),
            Self::DictFind {
                container,
                key: index,
                ..
            }
            | Self::GetItem {
                container, index, ..
            }
            | Self::StrGetItem {
                container, index, ..
            }
            | Self::StrItemCompare {
                container, index, ..
            } => vec![container, index],
            Self::SetItem {
                container,
                index,
                value,
                ..
            } => vec![container, index, value],
            Self::Format { value, spec, .. } => match spec {
                Some(spec) => vec![value, spec],
                None => vec![value],
            },
            Self::RaiseStandard { .. }
            | Self::FetchException { .. }
            | Self::LoadGlobal { .. }
            | Self::BuiltinStands { .. }
            | Self::OnceBound { .. }
            | Self::ResolveFunction { .. }
            | Self::FunctionStood { .. }
            | Self::LoadEllipsis { .. }
            | Self::ModuleDict { .. }
            | Self::DeleteGlobal { .. }
            | Self::DeleteLocal { .. }
            | Self::LoadClass { .. }
            | Self::ImportModule { .. }
            | Self::Line { .. } => Vec::new(),
            Self::Warn {
                message, category, ..
            } => match category {
                Some(category) => vec![message, category],
                None => vec![message],
            },
            Self::Enter { manager, .. } => vec![manager],
            Self::ExitContext {
                manager,
                exit,
                exception,
                ..
            } => vec![manager, exit, exception],
            Self::DelegateIter { src, .. } => vec![src],
            Self::DelegateStep { inner, sent, .. } => vec![inner, sent],
            Self::ArrayNew { items, .. } => items.iter().collect(),
            Self::ArrayGet { array, index, .. } | Self::ArrayRead { array, index, .. } => {
                vec![array, index]
            }
            // the *value* is read as much as the array and the index are. leaving it out
            // meant nothing that asks an op what it reads could see it — the liveness a
            // renumbering pass runs, and the verifier's own read check, both missed it
            Self::ArraySet {
                array,
                index,
                value,
                ..
            } => vec![array, index, value],
            Self::MakeSlice {
                lower, upper, step, ..
            } => vec![lower, upper, step],
            Self::ArrayLen { array, .. } | Self::ArrayHoldLength { array, .. } => vec![array],
            Self::DeleteItem {
                container, index, ..
            } => vec![container, index],
            Self::DeleteAttr { receiver, .. } => vec![receiver],
            Self::ArrayPush {
                array,
                value,
                length,
                ..
            } => [array, value].into_iter().chain(length.as_ref()).collect(),
            Self::ArrayStoreLength { array, length } => vec![array, length],
            Self::Extend {
                container, source, ..
            } => vec![container, source],
            Self::MergeKeywords {
                container,
                source,
                callee,
                ..
            } => vec![container, source, callee],
            Self::CallUnpacked {
                callee,
                args,
                kwargs,
                ..
            } => match kwargs {
                Some(kwargs) => vec![callee, args, kwargs],
                None => vec![callee, args],
            },
            Self::ExceptionMatches { value, class, .. } => vec![value, class],
            Self::RaiseObject { exception, cause } => match cause {
                Some(cause) => vec![exception, cause],
                None => vec![exception],
            },
            Self::Reraise { value }
            | Self::LeaveGenerator { value }
            | Self::PushHandled { value, .. }
            | Self::PopHandled { value }
            | Self::Release { value, .. }
            | Self::FinishFrame { value }
            | Self::RaiseWith { value, .. } => vec![value],
        }
    }

    /// every operand this operation reads, mutably
    ///
    /// the mirror of [`Self::operands`]. a pass that substitutes one register for
    /// another needs it, and doing it by hand per op kind is how a new op gets
    /// silently skipped
    pub fn operands_mut(&mut self) -> Vec<&mut Value> {
        match self {
            Self::LoopGuardsHold { exact, .. } => exact.iter_mut().collect(),
            Self::CheckSound { src, target } => {
                std::iter::once(src).chain(target.classes_mut()).collect()
            }
            Self::AsyncContext {
                manager,
                exit: Some(exit),
                exception: Some(exception),
                ..
            } => vec![manager, exit, exception],
            Self::Assign { src, .. }
            | Self::Move { src, .. }
            | Self::Box { src, .. }
            | Self::MethodStands { src, .. }
            | Self::FunctionStands { src, .. }
            | Self::FunctionCallee { src, .. }
            | Self::AccessorStands { src, .. }
            | Self::FieldStands { src, .. }
            | Self::LicenceHolds { src, .. }
            | Self::RequireBound { src }
            | Self::DictShadows { src, .. }
            | Self::IsMissing { src, .. }
            | Self::IsMapping { src, .. }
            | Self::IsExactly { src, .. }
            | Self::HoldsLayout { src, .. }
            | Self::AsyncIter { src, .. }
            | Self::AsyncContext {
                manager: src,
                exception: None,
                ..
            }
            | Self::AsyncContext {
                manager: src,
                exit: None,
                ..
            }
            | Self::BindExit { manager: src, .. }
            | Self::MatchAttr {
                subject: src,
                class: None,
                ..
            }
            | Self::MatchSlice { sequence: src, .. }
            | Self::IsSequence { src, .. }
            | Self::IntToFloat { src, .. }
            | Self::TagShort { src, .. }
            | Self::Unbox { src, .. }
            | Self::Truthy { src, .. }
            | Self::Len { src, .. }
            | Self::StrOfInt { value: src, .. }
            | Self::GetIter { src, .. }
            | Self::IsNull { src, .. }
            | Self::StopIterationValue { src, .. }
            | Self::TupleGet { src, .. }
            | Self::Unpack { src, .. }
            | Self::ToTuple { src, .. } => vec![src],
            Self::MatchKey {
                map: lhs, key: rhs, ..
            }
            | Self::MatchRest {
                map: lhs,
                keys: rhs,
                ..
            }
            | Self::MatchAttr {
                subject: lhs,
                class: Some(rhs),
                ..
            }
            | Self::IsInstance {
                src: lhs,
                class: rhs,
                ..
            }
            | Self::Identity { lhs, rhs, .. }
            | Self::Contains {
                value: lhs,
                container: rhs,
                ..
            }
            | Self::FloatObjectBinary { lhs, rhs, .. }
            | Self::FloatObjectCompare { lhs, rhs, .. }
            | Self::IntBinary { lhs, rhs, .. }
            | Self::FloatBinary { lhs, rhs, .. }
            | Self::IntCompare { lhs, rhs, .. }
            | Self::ObjectBinary { lhs, rhs, .. }
            | Self::ObjectCompare { lhs, rhs, .. }
            | Self::ObjectRichCompare { lhs, rhs, .. }
            | Self::StrCompare { lhs, rhs, .. }
            | Self::StrConcat { lhs, rhs, .. }
            | Self::StrConcatInt {
                lhs, value: rhs, ..
            }
            | Self::FloatCompare { lhs, rhs, .. } => vec![lhs, rhs],
            Self::Unary { operand, .. } => vec![operand],
            Self::CallNative { args, .. } | Self::CallPython { args, .. } => {
                args.iter_mut().collect()
            }
            Self::CallValue { callee, args, .. } | Self::CallThrough { callee, args, .. } => {
                let mut all = vec![callee];
                all.extend(args.iter_mut());
                all
            }
            Self::NewInstance { fields, .. } => fields.iter_mut().flatten().collect(),
            Self::MakeClosure { env, .. } => vec![env],
            Self::GetCell { receiver, .. } => vec![receiver],
            Self::IterNext { iter, .. } => vec![iter],
            Self::CallMethod { receiver, args, .. } => {
                let mut all = vec![receiver];
                all.extend(args.iter_mut());
                all
            }
            Self::GetAttr { receiver, .. }
            | Self::ReadAttribute { receiver, .. }
            | Self::GetField { receiver, .. }
            | Self::RequireField { receiver, .. }
            | Self::FieldIsSet { receiver, .. }
            | Self::UnsetCell { receiver, .. } => vec![receiver],
            Self::ImportFrom { module, .. } => vec![module],
            Self::SetField {
                receiver, value, ..
            } => vec![receiver, value],
            Self::SetAttr {
                receiver, value, ..
            }
            | Self::WriteAttribute {
                receiver, value, ..
            } => vec![receiver, value],
            Self::StoreGlobal { value, .. } => vec![value],
            Self::TupleBuild { items, .. }
            | Self::BuildList { items, .. }
            | Self::BuildSet { items, .. }
            | Self::BuildTuple { items, .. } => items.iter_mut().collect(),
            Self::BuildDict { pairs, .. } => pairs.iter_mut().collect(),
            Self::DictFind {
                container,
                key: index,
                ..
            }
            | Self::GetItem {
                container, index, ..
            }
            | Self::StrGetItem {
                container, index, ..
            }
            | Self::StrItemCompare {
                container, index, ..
            } => vec![container, index],
            Self::SetItem {
                container,
                index,
                value,
                ..
            } => vec![container, index, value],
            Self::Format { value, spec, .. } => match spec {
                Some(spec) => vec![value, spec],
                None => vec![value],
            },
            Self::RaiseStandard { .. }
            | Self::FetchException { .. }
            | Self::LoadGlobal { .. }
            | Self::BuiltinStands { .. }
            | Self::OnceBound { .. }
            | Self::ResolveFunction { .. }
            | Self::FunctionStood { .. }
            | Self::LoadEllipsis { .. }
            | Self::ModuleDict { .. }
            | Self::DeleteGlobal { .. }
            | Self::DeleteLocal { .. }
            | Self::LoadClass { .. }
            | Self::ImportModule { .. }
            | Self::Line { .. } => Vec::new(),
            Self::Warn {
                message, category, ..
            } => match category {
                Some(category) => vec![message, category],
                None => vec![message],
            },
            Self::Enter { manager, .. } => vec![manager],
            Self::ExitContext {
                manager,
                exit,
                exception,
                ..
            } => vec![manager, exit, exception],
            Self::DelegateIter { src, .. } => vec![src],
            Self::DelegateStep { inner, sent, .. } => vec![inner, sent],
            Self::ArrayNew { items, .. } => items.iter_mut().collect(),
            Self::ArrayGet { array, index, .. } | Self::ArrayRead { array, index, .. } => {
                vec![array, index]
            }
            // the *value* is read as much as the array and the index are. leaving it out
            // meant nothing that asks an op what it reads could see it — the liveness a
            // renumbering pass runs, and the verifier's own read check, both missed it
            Self::ArraySet {
                array,
                index,
                value,
                ..
            } => vec![array, index, value],
            Self::MakeSlice {
                lower, upper, step, ..
            } => vec![lower, upper, step],
            Self::DeleteItem {
                container, index, ..
            } => vec![container, index],
            Self::DeleteAttr { receiver, .. } => vec![receiver],
            Self::ArrayLen { array, .. } | Self::ArrayHoldLength { array, .. } => vec![array],
            Self::ArrayPush {
                array,
                value,
                length,
                ..
            } => [array, value].into_iter().chain(length.as_mut()).collect(),
            Self::ArrayStoreLength { array, length } => vec![array, length],
            Self::Extend {
                container, source, ..
            } => vec![container, source],
            Self::MergeKeywords {
                container,
                source,
                callee,
                ..
            } => vec![container, source, callee],
            Self::CallUnpacked {
                callee,
                args,
                kwargs,
                ..
            } => match kwargs {
                Some(kwargs) => vec![callee, args, kwargs],
                None => vec![callee, args],
            },
            Self::ExceptionMatches { value, class, .. } => vec![value, class],
            Self::RaiseObject { exception, cause } => match cause {
                Some(cause) => vec![exception, cause],
                None => vec![exception],
            },
            Self::Reraise { value }
            | Self::LeaveGenerator { value }
            | Self::PushHandled { value, .. }
            | Self::PopHandled { value }
            | Self::Release { value, .. }
            | Self::FinishFrame { value }
            | Self::RaiseWith { value, .. } => vec![value],
        }
    }
}

/// what an [`Op::CheckSound`] tests its value against: the second argument of the
/// `isinstance` the transpiled build makes
#[derive(Debug, Clone, PartialEq)]
pub enum SoundTarget {
    /// a class, already resolved the way the transpiled build's name for it resolves
    Class(Value),
    /// `type(None)`
    NoneType,
    /// any one of several, tried in order, as `isinstance` tries a tuple's
    AnyOf(Vec<SoundTarget>),
}

/// a soundness check's target as the transpiled build spells it: the second argument
/// `_soundness_check` is handed, evaluated only where a narrowing standing in for the
/// check refuses
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoundSpelling {
    /// a class, read as the name resolves in the module's namespace and then its
    /// builtins, with an attribute read for each `.`
    Class(String),
    /// `type(None)`
    NoneType,
    /// a tuple of them, which `isinstance` tries in order
    AnyOf(Vec<SoundSpelling>),
}

impl SoundTarget {
    /// every class this target reads, in the order `isinstance` tries them
    pub(crate) fn classes(&self) -> Vec<&Value> {
        match self {
            Self::Class(class) => vec![class],
            Self::NoneType => Vec::new(),
            Self::AnyOf(parts) => parts.iter().flat_map(Self::classes).collect(),
        }
    }

    /// [`Self::classes`], mutably
    fn classes_mut(&mut self) -> Vec<&mut Value> {
        match self {
            Self::Class(class) => vec![class],
            Self::NoneType => Vec::new(),
            Self::AnyOf(parts) => parts.iter_mut().flat_map(Self::classes_mut).collect(),
        }
    }
}

/// where lowered code was written — see [`Op::Line`]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    /// the byte offset in the source
    pub offset: u32,
    /// whether the code runs as the body of a generator expression drained where it
    /// stands, in the frame around it. python runs that body in a frame of its own, named
    /// `<genexpr>`, and its traceback entry comes before the frame's
    pub generator_expression: bool,
}

/// how a block ends. a block has exactly one, so control flow is total
#[derive(Debug, Clone, PartialEq)]
pub enum Terminator {
    Goto(BlockId),
    Branch {
        cond: Value,
        then_block: BlockId,
        else_block: BlockId,
    },
    Return(Value),
    /// narrow a tagged `int` to a machine integer, taking `otherwise` when it does
    /// not fit
    ///
    /// the test and the narrowing are one terminator because they cannot be told
    /// apart: `dest` holds a value only on the `fits` edge, and there is no failure
    /// to report on the other — a bound too large for a machine integer is an
    /// ordinary `int` that the general path handles. writing it as an operation
    /// would mean an unchecked narrowing whose safety lived in a dominating test the
    /// verifier cannot see
    NarrowShort {
        dest: RegisterId,
        src: Value,
        fits: BlockId,
        otherwise: BlockId,
    },
    /// add or subtract two machine integers, taking `overflows` when the result does not
    /// fit the machine word
    ///
    /// a loop counter is a machine integer only inside a copy of its loop, and a step that
    /// leaves the word leaves the copy for the loop as written, which carries on in python's
    /// arithmetic. so the overflow is an edge rather than a failure, and like
    /// [`Self::NarrowShort`] `dest` holds a value only on the `fits` edge
    MachineStep {
        dest: RegisterId,
        op: BinOp,
        lhs: Value,
        rhs: Value,
        fits: BlockId,
        overflows: BlockId,
    },
    /// control cannot reach here. emitted after a raise, and after a body the
    /// checker proved diverges
    Unreachable,
}

impl Terminator {
    /// the blocks control can transfer to
    pub fn successors(&self) -> Vec<BlockId> {
        match self {
            Self::Goto(target) => vec![*target],
            Self::Branch {
                then_block,
                else_block,
                ..
            } => vec![*then_block, *else_block],
            Self::NarrowShort {
                fits, otherwise, ..
            } => vec![*fits, *otherwise],
            Self::MachineStep {
                fits, overflows, ..
            } => vec![*fits, *overflows],
            Self::Return(_) | Self::Unreachable => Vec::new(),
        }
    }

    /// the register this terminator writes, on the edge that writes one
    pub fn dest(&self) -> Option<RegisterId> {
        self.written_on_edge().map(|(dest, _)| dest)
    }

    /// the register this terminator writes, and the one edge it holds a value on
    pub(crate) fn written_on_edge(&self) -> Option<(RegisterId, BlockId)> {
        match self {
            Self::NarrowShort { dest, fits, .. } | Self::MachineStep { dest, fits, .. } => {
                Some((*dest, *fits))
            }
            Self::Goto(_) | Self::Branch { .. } | Self::Return(_) | Self::Unreachable => None,
        }
    }

    /// every operand this terminator reads
    pub fn operands(&self) -> Vec<&Value> {
        match self {
            Self::Branch { cond, .. } => vec![cond],
            Self::Return(value) | Self::NarrowShort { src: value, .. } => vec![value],
            Self::MachineStep { lhs, rhs, .. } => vec![lhs, rhs],
            Self::Goto(_) | Self::Unreachable => Vec::new(),
        }
    }

    /// every operand this terminator reads, mutably
    pub fn operands_mut(&mut self) -> Vec<&mut Value> {
        match self {
            Self::Branch { cond, .. } => vec![cond],
            Self::Return(value) | Self::NarrowShort { src: value, .. } => vec![value],
            Self::MachineStep { lhs, rhs, .. } => vec![lhs, rhs],
            Self::Goto(_) | Self::Unreachable => Vec::new(),
        }
    }

    /// every edge this terminator can take, mutably
    pub fn successors_mut(&mut self) -> Vec<&mut BlockId> {
        match self {
            Self::Goto(target) => vec![target],
            Self::Branch {
                then_block,
                else_block,
                ..
            } => vec![then_block, else_block],
            Self::NarrowShort {
                fits, otherwise, ..
            } => vec![fits, otherwise],
            Self::MachineStep {
                fits, overflows, ..
            } => vec![fits, overflows],
            Self::Return(_) | Self::Unreachable => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dest_and_operands_agree_with_the_op_shape() {
        let op = Op::IntBinary {
            dest: RegisterId(2),
            op: BinOp::Add,
            lhs: Value::Register(RegisterId(0)),
            rhs: Value::Int(1),
            mutation: Mutation::Fresh,
        };
        assert_eq!(op.dest(), Some(RegisterId(2)));
        assert_eq!(op.operands().len(), 2);
    }

    #[test]
    fn a_raise_writes_nothing_and_reads_nothing() {
        let op = Op::RaiseStandard {
            error: StandardError::ValueError,
            message: "bad".to_string(),
        };
        assert_eq!(op.dest(), None);
        assert!(op.operands().is_empty());
    }

    /// every shape that reaches into a class of this module's own, asked one at a time
    ///
    /// the six that carry a class name, the direct call to one of its methods, and the
    /// narrowing whose destination is an instance. a shape missing from here is a class
    /// that could be left unbuilt from under a live reader — see `declines_on_its_own`
    /// in `by_codegen_c`
    #[test]
    fn every_shape_that_reaches_into_a_class_names_it() {
        let held = Value::Register(RegisterId(0));
        let reaching = [
            Op::GetCell {
                dest: RegisterId(1),
                receiver: held.clone(),
                class: "Held".to_string(),
                field: "cell".to_string(),
                free: false,
            },
            Op::NewInstance {
                dest: RegisterId(1),
                class: "Held".to_string(),
                fields: Vec::new(),
            },
            Op::MakeClosure {
                dest: RegisterId(1),
                class: "Held".to_string(),
                method: "step".to_string(),
                env: held.clone(),
            },
            Op::LoadClass {
                dest: RegisterId(1),
                class: "Held".to_string(),
            },
            Op::GetField {
                dest: RegisterId(1),
                receiver: held.clone(),
                class: "Held".to_string(),
                field: "tag".to_string(),
            },
            Op::SetField {
                receiver: held.clone(),
                class: "Held".to_string(),
                field: "tag".to_string(),
                value: Value::Int(1),
                moves: false,
                present: false,
            },
            Op::CallNative {
                owner: Some("Held".to_string()),
                dest: None,
                callee: "step".to_string(),
                args: Vec::new(),
            },
            Op::Unbox {
                dest: RegisterId(1),
                src: held,
                to: RType::Instance {
                    class: "Held".to_string(),
                    exact: true,
                },
                proved: false,
                check: None,
            },
        ];
        for op in reaching {
            assert_eq!(op.named_classes(), vec!["Held"], "{op:?}");
        }
    }

    /// and a shape that only ever reaches a class through a name the namespace resolves
    /// names none of them. that is what lets a module go on calling a class it left
    /// unbuilt: the lookup answers with the interpreted definition, which is what the
    /// name means from then on
    #[test]
    fn a_name_resolved_through_the_namespace_reaches_into_no_class() {
        let op = Op::LoadGlobal {
            dest: RegisterId(1),
            name: "Held".to_string(),
        };
        assert!(op.named_classes().is_empty());
        let op = Op::CallMethod {
            dest: RegisterId(1),
            receiver: Value::Register(RegisterId(0)),
            name: "step".to_string(),
            args: Vec::new(),
        };
        assert!(op.named_classes().is_empty());
    }

    #[test]
    fn a_void_call_has_no_destination() {
        let op = Op::CallNative {
            owner: None,
            dest: None,
            callee: "f".to_string(),
            args: vec![Value::Int(1)],
        };
        assert_eq!(op.dest(), None);
        assert_eq!(op.operands().len(), 1);
    }

    #[test]
    fn only_the_branching_terminators_have_successors() {
        assert_eq!(Terminator::Goto(BlockId(1)).successors(), vec![BlockId(1)]);
        assert_eq!(
            Terminator::Branch {
                cond: Value::Bool(true),
                then_block: BlockId(1),
                else_block: BlockId(2),
            }
            .successors(),
            vec![BlockId(1), BlockId(2)]
        );
        assert!(Terminator::Return(Value::None).successors().is_empty());
        assert!(Terminator::Unreachable.successors().is_empty());
    }

    #[test]
    fn division_can_fail_and_addition_cannot() {
        assert!(BinOp::FloorDiv.can_fail());
        assert!(BinOp::Mod.can_fail());
        assert!(!BinOp::Add.can_fail());
        assert!(!BinOp::Mul.can_fail());
    }
}
