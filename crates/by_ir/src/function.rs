//! functions and modules
//!
//! a [`Function`] owns a flat register table and a list of blocks. registers are
//! declared once with a type, which is what makes the representation invariant
//! checkable: every write to a register must produce that register's type.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::mangle::mangle;
use crate::ops::{BlockId, Op, RegisterId, Terminator, Value};
use crate::rtype::RType;

/// who keeps the one object a computed parameter default is evaluated to
///
/// python evaluates such a default once, where the definition stands, and hands that
/// object to every call that omits the parameter — which is where the mutable-default
/// behaviour comes from. so something has to be holding it by the time a call arrives
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DefaultsHeldBy {
    /// this function's interpreted definition, which evaluated them while the fallback
    /// source ran and still holds them under its own name
    #[default]
    Twin,
    /// the receiver in slot zero.
    ///
    /// a *nested* function has no twin — it was never defined under a name of its own —
    /// so there would be nothing to hand the call to. instead the frame that made the
    /// closure evaluates each such default where the `def` stands and parks it in the
    /// environment the closure carries, which is that receiver
    Receiver,
}

/// the positional parameters, by index, that have no default though one before them has:
/// basedpython lets a required parameter follow a defaulted one, python does not, and the
/// interpreted definition declares it a default that stands for no argument at all
///
/// one place, because the lowering that refuses what such a parameter cannot be lowered for
/// and the boundary that hands a call omitting one to the interpreted definition are in
/// different crates
pub fn required_after_a_default(
    positional: usize,
    defaulted: impl Fn(usize) -> bool,
) -> Vec<usize> {
    let mut after_default = false;
    (0..positional)
        .filter(|&index| {
            let has_one = defaulted(index);
            let required = after_default && !has_one;
            after_default |= has_one;
            required
        })
        .collect()
}

/// the environment field a nested function's computed default for `parameter` is kept in
///
/// one place, because the frame that writes the field and the boundary that reads it are
/// in different crates and a name they disagree on is a field nothing ever fills. the
/// `$`s are what keep it apart from a captured name, the same way `$outer` and `$state`
/// are kept apart
pub fn receiver_default_field(function: &str, parameter: &str) -> String {
    format!("$default${function}${parameter}")
}

/// a declared register
#[derive(Debug, Clone, PartialEq)]
pub struct RegisterDecl {
    /// the source name, where the register came from one. generated temporaries
    /// carry `None` and print as `r<N>`
    pub name: Option<String>,
    pub ty: RType,
    /// whether this register only *borrows* its value, so the frame neither
    /// retains on the write nor releases at an exit.
    ///
    /// set by the borrow pass, which proves the value outlives every use. a
    /// borrowed register is not "held" for the purposes of the release sets
    pub borrowed: bool,
    /// whether some path reaches a read of this register without having written it.
    ///
    /// python answers that with `UnboundLocalError` rather than a value, so the
    /// register carries a byte saying whether it has been written and every read of it
    /// tests that byte first. set by the unbound-locals pass
    pub may_be_unassigned: bool,
}

impl RegisterDecl {
    /// the C variable holding whether this register has been written
    ///
    /// only a [maybe-unassigned](Self::may_be_unassigned) register has one
    pub fn presence(id: crate::ops::RegisterId) -> String {
        format!("by_u{}", id.0)
    }
}

/// a basic block: straight-line ops, then exactly one terminator
#[derive(Debug, Clone, PartialEq)]
pub struct BasicBlock {
    pub ops: Vec<Op>,
    pub terminator: Terminator,
    /// which registers an exit in this block must release, from the refcount
    /// pass.
    ///
    /// `None` means the analysis has not run, and the emitter falls back to
    /// releasing every refcounted register — the conservative answer. so a bug in
    /// the analysis degrades to extra work rather than to a leak
    pub owned_at_exit: Option<Vec<RegisterId>>,
    /// the `.by` byte offsets the block's code came from, when the frontend set
    /// them.
    ///
    /// a block is the finest granularity that survives the passes untouched — none
    /// of them merge, split or reorder blocks — which is why the span lives here
    /// and not on each op. codegen turns it into a `#line`
    ///
    /// `unswitch` *appends* blocks, which is a different thing: existing ids keep
    /// their meaning, and a copied block reports the source it was copied from,
    /// which is the source it still is
    pub range: Option<(u32, u32)>,
    /// where the block's first op was written, which a failing op names in its traceback
    /// entry until an [`Op::Line`] in the block says otherwise
    pub position: Option<crate::ops::Position>,
    /// where a *failing* operation in this block jumps.
    ///
    /// `None` is the function's own error exit. inside a `try` it is the handler,
    /// which is what makes exception edges real CFG edges rather than an implicit
    /// jump to one place
    pub error_target: Option<BlockId>,
}

impl BasicBlock {
    /// every block control can reach from here, the exception edge included
    ///
    /// an exception edge *is* a CFG edge, and a dataflow analysis that only follows
    /// terminators simply never visits a handler — which is a wrong answer, not a
    /// missing one
    pub fn successors(&self) -> Vec<BlockId> {
        let mut out = self.terminator.successors();
        out.extend(self.error_target);
        out
    }

    // only the crate's own tests build a block this way; every other producer fills
    // the fields directly as it lowers
    #[cfg(test)]
    pub(crate) fn new(terminator: Terminator) -> Self {
        Self {
            ops: Vec::new(),
            terminator,
            owned_at_exit: None,
            error_target: None,
            range: None,
            position: None,
        }
    }
}

/// how a function may be called
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallConvention {
    /// unboxed arguments, positional only, errors via a sentinel return
    Native,
    /// unboxed arguments, and cannot fail — no error path is emitted at all.
    /// selected when the checker proved the function's exception set is empty
    NativeInfallible,
}

impl CallConvention {
    pub fn can_fail(self) -> bool {
        matches!(self, Self::Native)
    }
}

/// a decorator expression, as much of one as module init can evaluate
///
/// python evaluates the expression where the `def` or the `class` stands, in the
/// enclosing frame. module-level code is not compiled — it runs from the interpreted
/// twin — so there is no native frame standing there, and the only moment left is
/// module init, once that twin has run the whole body and the native definition is in
/// the namespace.
///
/// that is faithful for an expression which is nothing but *reads*, and only for one.
/// a call would be made a second time, at the end of the module rather than where it
/// was written, and whatever it did on the way would happen twice — so `@lru_cache(512)`
/// has no variant here and declines instead
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decorator {
    /// a name, or a chain of attributes read off one: `functools.cache`
    ///
    /// the root resolves the way `LOAD_GLOBAL` resolves it, so a decorator defined in
    /// the module, imported into it, or a builtin all work; each attribute is then a
    /// plain `getattr`
    Path {
        root: String,
        attributes: Vec<String>,
        /// whether the decorator is known to hand back the very function it was given,
        /// having done nothing but write attributes onto it — `typing.override`,
        /// `typing.final`, `abc.abstractmethod`
        ///
        /// what such a decorator did is entirely in the function's `__dict__`, so a class
        /// can publish its compiled method with those attributes copied across instead of
        /// the function its body decorated — see [`ClassIr::installs_the_body_answer`]
        marks_only: bool,
    },
}

impl Decorator {
    /// a decorator written as a bare name — which is what every language *modifier*
    /// translates to
    pub fn name(name: impl Into<String>) -> Self {
        Self::Path {
            root: name.into(),
            attributes: Vec::new(),
            marks_only: false,
        }
    }

    /// the same decorator, known to only mark what it was handed — see
    /// [`Self::marks_only`]
    #[must_use]
    pub fn marking(self) -> Self {
        match self {
            Self::Path {
                root, attributes, ..
            } => Self::Path {
                root,
                attributes,
                marks_only: true,
            },
        }
    }

    /// whether this decorator hands back what it was given, having only written
    /// attributes onto it
    pub fn marks_only(&self) -> bool {
        match self {
            Self::Path { marks_only, .. } => *marks_only,
        }
    }

    /// the bare name this is, where it is one
    pub fn as_name(&self) -> Option<&str> {
        match self {
            Self::Path {
                root, attributes, ..
            } if attributes.is_empty() => Some(root),
            Self::Path { .. } => None,
        }
    }

    /// the name the resolution starts from, whatever shape the rest is
    pub fn root(&self) -> &str {
        match self {
            Self::Path { root, .. } => root,
        }
    }

    /// the same decorator, resolved from `root` rather than from the name it was written as
    #[must_use]
    pub fn rooted_at(self, root: impl Into<String>) -> Self {
        match self {
            Self::Path {
                attributes,
                marks_only,
                ..
            } => Self::Path {
                root: root.into(),
                attributes,
                marks_only,
            },
        }
    }

    /// the expression as written, which is also how codegen spells it: a python
    /// identifier holds no `.`, so the join is unambiguous to split again
    pub fn dotted(&self) -> String {
        match self {
            Self::Path {
                root, attributes, ..
            } if attributes.is_empty() => root.clone(),
            Self::Path {
                root, attributes, ..
            } => format!("{root}.{}", attributes.join(".")),
        }
    }
}

/// what python leaves in slot zero when a method is called through the class
///
/// the three conventions `type_add_methods` distinguishes, and the reason they cannot
/// be inferred from the parameter list: `def make(x)` under `@staticmethod` takes an
/// `x`, and the same source without it takes a receiver written `x`. a module-level
/// function is [`Instance`](Self::Instance) and nothing reads it there — the field
/// only means anything about a method
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Binding {
    /// slot zero holds the receiver: the ordinary method
    #[default]
    Instance,
    /// there is no receiver, and slot zero is the first written parameter
    Static,
    /// slot zero holds the *class* rather than an instance of it
    Class,
}

impl Binding {
    /// whether the boundary is handed slot zero outside the argument vector
    ///
    /// true for a class method as much as an instance one: `METH_CLASS` puts the class
    /// in `self`, which is the same slot in the same place
    pub fn takes_slot_zero_from_self(self) -> bool {
        matches!(self, Self::Instance | Self::Class)
    }

    /// the `METH_` flag this convention adds to a method table entry
    pub fn method_flag(self) -> Option<&'static str> {
        match self {
            Self::Instance => None,
            Self::Static => Some("METH_STATIC"),
            Self::Class => Some("METH_CLASS"),
        }
    }
}

/// a compiled function
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the lint guards against confusable positional arguments, and every one of \
              these is written by name"
)]
pub struct Function {
    /// the name as written in source, used for the python-visible surface
    pub name: String,
    /// the name python gives the frame this body runs in, which a traceback entry names
    ///
    /// the definition's own name, which [`Self::name`] stops being once a lowering
    /// renames the body — an accessor's `$get`, a generator's `$resume`, a private
    /// method's mangling — and `<lambda>` or `<genexpr>` for a body python gives no name
    pub frame_name: String,
    /// the number of leading registers that are parameters
    pub param_count: usize,
    pub ret: RType,
    pub convention: CallConvention,
    /// declarations for every register, parameters first
    pub registers: Vec<RegisterDecl>,
    pub blocks: Vec<BasicBlock>,
    /// whether the module's python namespace exposes this function
    pub exported: bool,
    /// the class this function is a method of, when it is one.
    ///
    /// it only affects the emitted symbol names: a method and a module-level
    /// function may share a python-visible name without colliding in C
    pub owner: Option<String>,
    /// whether the parameter after the named ones is `*args`, and whether the one
    /// after *that* is `**kwargs`.
    ///
    /// both hold a real python object the wrapper builds, so the body sees an ordinary
    /// `tuple` and `dict` — the packing is the boundary's job, not the body's
    pub vararg: bool,
    pub kwarg: bool,
    /// how many of the named parameters are *positional-only*, and how many of the
    /// trailing ones are *keyword-only*
    ///
    /// the two together say which run a caller may fill positionally, which is what
    /// the arity errors are phrased in terms of.
    ///
    /// both are counted from [`Self::params`]'s first entry, which includes a receiver
    /// — a boundary handed that receiver separately shifts them into the index space of
    /// the names it binds
    pub posonly: usize,
    pub kwonly: usize,
    /// the default for each parameter, `None` where it has none.
    ///
    /// only an immediate: a literal default is evaluated once in python and cannot
    /// change, so inlining it in the wrapper is exactly the same thing. a *computed*
    /// default would need a module-level slot evaluated at definition time
    pub defaults: Vec<Option<Value>>,
    /// the `.by` byte offsets of the definition, for `#line`
    pub range: Option<(u32, u32)>,
    /// the indices of parameters the boundary can only *sometimes* establish.
    ///
    /// python's `float` annotation admits an `int`, so a `double` parameter is not
    /// a promise the caller has to keep. rejecting the call would be wrong — it is
    /// legal python — and converting the argument would be a *different* program,
    /// so the wrapper hands the whole call to the interpreted definition, which is
    /// exactly the code the annotation describes.
    ///
    /// `.by` and `strict-float` opt out of the promotion, and the annotation still
    /// admits a subclass of `float`, whose operators and type a `double` does not
    /// carry — so every `double` parameter of a module-level function is one of these
    ///
    /// the operand of a `.by` operator dunder is one too. the interpreted definition
    /// tests it before its body runs and returns `NotImplemented` for one outside the
    /// parameter's domain, which is how python moves on to the other operand. that test
    /// is the one the parameter's representation makes, so the boundary hands on
    /// whatever it can't establish and the definition answers it
    ///
    /// the boundary tests each of these for a value its representation is made of
    pub deferring: Vec<usize>,
    /// the indices of parameters whose default is not an immediate.
    ///
    /// python evaluates a default once, at definition time — which is what makes a
    /// mutable one shared by every call. the interpreted definition already did
    /// that and holds the object, so a call that omits one of these parameters is
    /// handed to it rather than given a second object that no other call sees.
    ///
    /// the parameter is still *optional*: it is the value that is unavailable here,
    /// not the arity
    pub computed_defaults: Vec<usize>,
    /// who keeps the values for [`Self::computed_defaults`]
    pub defaults_held_by: DefaultsHeldBy,
    /// whether the defaults [`Self::twin_defaults`] names are basedpython's markers: a `.by`
    /// definition holds, for a default it re-evaluates per call and for a required
    /// parameter after a defaulted one, an object that stands for no argument at all.
    /// python's own computed default is a value, and a call handed it is the native's
    /// to answer
    pub defaults_are_markers: bool,
    /// decorators to apply, outermost first, after the native function is
    /// installed in the module namespace
    pub decorators: Vec<Decorator>,
    /// what python puts in slot zero when this method is reached through the class.
    ///
    /// `staticmethod` and `classmethod` are honoured by the method table entry rather
    /// than by [applying the decorator](Self::decorators) at init — the decorator is
    /// dropped where this says anything other than [`Binding::Instance`]
    pub binding: Binding,
    /// the coroutine this function is the body of, when it is one.
    ///
    /// an `async def` that never suspends gets a second emitted function holding the
    /// same body, which an `await` of it calls instead of building a coroutine that one
    /// `send` would finish. two things follow from that body being a coroutine's:
    ///
    /// - it is only ever reached from a call written against the coroutine's *name*, so
    ///   it is only the right call while that name still holds this module's definition.
    ///   one that declined, that a second `def` replaced, or that the module body
    ///   rebound is a different function, and the interpreted definition has to answer
    ///   for the `await` as well. so this one goes wherever that one goes
    /// - a `StopIteration` leaving it is pep 479's case. a coroutine raising one is
    ///   forging the exhaustion its own protocol reports, so python replaces it with
    ///   `RuntimeError` as the frame leaves — and a call that skipped the frame has to
    ///   do the same on its way out, or an `except StopIteration` around the `await`
    ///   would start catching what it never caught
    pub coroutine_body: Option<String>,
    /// the docstring, where the definition opens with one.
    ///
    /// python answers `f.__doc__` with the leading string literal of the body, and
    /// `typing._SpecialForm` is one of the callers that reads another function's:
    /// it takes `__doc__` off the `__getitem__` it is handed and makes it the form's.
    /// so this is not only documentation — a definition that loses it can change what
    /// a program computes.
    ///
    /// never holds a NUL. `ml_doc` is a `const char *` and python builds the string from
    /// it with `PyUnicode_FromString`, which stops at the first NUL, so a docstring with
    /// one in it has no faithful spelling in a method table — neither the truncation nor
    /// the `None` that stands in for an absent docstring is what the definition says. the
    /// frontend declines such a function outright rather than compile it to either
    pub doc: Option<String>,
    /// whether the body takes a weak reference of a value it cannot see the origin of
    ///
    /// an instance of a class [`ModuleIr::keeps_weak_references`] turns away cannot be
    /// weakly referenced, where python hands back a reference. `logging`'s
    /// `_addHandlerRef(handler)` is handed its target by whoever called it, and the
    /// `weakref.ref` is a whole function away from the `Handler.__init__` that would raise.
    ///
    /// so what one frame cannot settle is settled across the module's call graph
    /// instead: a frame that hands one of these an instance of such a class is the frame
    /// that declines, and declining it takes its class with it
    pub takes_a_weak_reference: bool,
    /// the classes this module lays out that the body takes a weak reference of an
    /// instance of, where it can see the instance's class
    ///
    /// whether that raises is a question about the finished module — see
    /// [`ModuleIr::keeps_weak_references`] — so the frontend records the class rather than
    /// answering
    pub weak_referents: Vec<String>,
    /// what python calls a *nested* function, which only a nested function has
    ///
    /// its receiver is the environment its captures live in, but python sees neither the
    /// environment nor a method of one: it sees a function, named by the frames it is
    /// written in. so such a function is published as a function object of its own over
    /// the environment, and its boundary takes the environment off that object and
    /// reports arity in its own name, counting no receiver
    pub nested: Option<NestedName>,
}

/// the names python gives a nested function — see [`Function::nested`]
#[derive(Debug, Clone, PartialEq)]
pub struct NestedName {
    /// `__name__`, which is `<lambda>` for a lambda
    pub name: String,
    /// `__qualname__`: `counter.<locals>.step`
    pub qualname: String,
    /// where the function's `__annotations__` come from, where it wrote any
    pub annotations: Option<NestedAnnotations>,
}

/// how a nested function answers `__annotations__`, and `__annotate__` from 3.14
///
/// the annotations python evaluates are the *interpreted* definition's, which for a `.by`
/// module is the transpiler's output: the source's own annotations may be written in syntax
/// that does not run as python at all. so they are evaluated by python, from that text,
/// over the values the enclosing frames hold for the names in them
#[derive(Debug, Clone, PartialEq)]
pub struct NestedAnnotations {
    /// the enclosing names the annotations read, in the order the reader lists their values
    pub names: Vec<String>,
    /// the method of the same environment that lists the values of `names`, where there are
    /// any
    pub reader: Option<String>,
    /// python source defining the function that evaluates the annotations, filled in once
    /// the interpreted twin exists — see `by_irbuild::annotations`
    pub factory: Option<String>,
    /// whether the factory only raises, because the twin could not say what the annotations
    /// are. such a function raises when its annotations are asked for, and never where its
    /// `def` stands, so a build that cannot answer the question breaks nothing that does not
    /// ask it
    pub refused: bool,
}

impl Function {
    /// a name unique within the module
    ///
    /// a method and a module-level function may share a python-visible name, so
    /// anything keyed per function — the call graph, say — has to qualify it
    pub fn qualified_name(&self) -> String {
        qualify(self.owner.as_deref(), &self.name)
    }

    /// the C identifier for the native entry point
    pub fn native_symbol(&self, module: &str) -> String {
        format!(
            "by_{}_{}{}",
            mangle(module),
            self.owner
                .as_deref()
                .map(|owner| format!("{}_", mangle(owner)))
                .unwrap_or_default(),
            mangle(&self.name)
        )
    }

    /// the C identifier for the python-facing wrapper
    pub fn wrapper_symbol(&self, module: &str) -> String {
        format!(
            "byw_{}_{}{}",
            mangle(module),
            self.owner
                .as_deref()
                .map(|owner| format!("{}_", mangle(owner)))
                .unwrap_or_default(),
            mangle(&self.name)
        )
    }

    /// whether any call can be handed to the interpreted definition
    pub fn defers(&self) -> bool {
        !self.deferring.is_empty() || !self.twin_defaults().is_empty()
    }

    /// the parameters whose default only the interpreted definition holds, by index
    ///
    /// a computed default, which python evaluated once where the definition stood, and a
    /// required parameter after a defaulted one, which basedpython allows and python does
    /// not: the definition declares a default for it that stands for no argument at all.
    /// a call that omits one of these is the definition's to answer — and so is one that
    /// hands it the very object the definition holds, where that is one of basedpython's
    /// [markers](Self::defaults_are_markers), as `BoundArguments.apply_defaults` hands it
    /// with a signature read off the definition
    pub fn twin_defaults(&self) -> Vec<usize> {
        if self.defaults_held_by != DefaultsHeldBy::Twin {
            return Vec::new();
        }
        let packed = usize::from(self.vararg) + usize::from(self.kwarg);
        let named = self.param_count.saturating_sub(packed);
        let positional = named.saturating_sub(self.kwonly);
        let required = required_after_a_default(positional, |index| {
            self.computed_defaults.contains(&index)
                || self.defaults.get(index).is_some_and(Option::is_some)
        });
        (0..named)
            .filter(|index| self.computed_defaults.contains(index) || required.contains(index))
            .collect()
    }

    /// whether the parameter at `index` is keyword-only
    pub fn is_keyword_only(&self, index: usize) -> bool {
        let packed = usize::from(self.vararg) + usize::from(self.kwarg);
        let named = self.param_count.saturating_sub(packed);
        index < named && index >= named.saturating_sub(self.kwonly)
    }

    /// the C identifier for the marker the interpreted definition holds for the parameter
    /// at `index`, one of [`Self::twin_defaults`] of a function whose
    /// [defaults are markers](Self::defaults_are_markers)
    pub fn twin_default_symbol(&self, module: &str, index: usize) -> String {
        format!("{}_d{index}", self.interpreted_symbol(module))
    }

    /// the environment field holding the value for the parameter at `index`, for a
    /// function whose defaults are [held by its receiver](DefaultsHeldBy::Receiver)
    ///
    /// derived from the two names rather than carried, so the frame that writes the
    /// field and the boundary that reads it cannot drift apart
    pub fn receiver_default_field(&self, index: usize) -> Option<String> {
        let parameter = self.params().get(index)?.name.as_deref()?;
        Some(receiver_default_field(&self.name, parameter))
    }

    /// the C identifier for the handle to this function's interpreted definition,
    /// which a deferring boundary calls instead of the native entry
    pub fn interpreted_symbol(&self, module: &str) -> String {
        // qualified by the class, for the same reason the compiled symbol is: a method
        // and a module-level function may share a python-visible name
        match &self.owner {
            Some(owner) => format!(
                "byi_{}_{}_{}",
                mangle(module),
                mangle(owner),
                mangle(&self.name)
            ),
            None => format!("byi_{}_{}", mangle(module), mangle(&self.name)),
        }
    }

    pub fn params(&self) -> &[RegisterDecl] {
        &self.registers[..self.param_count]
    }

    pub fn register(&self, id: RegisterId) -> Option<&RegisterDecl> {
        self.registers.get(id.index())
    }

    pub fn block(&self, id: BlockId) -> Option<&BasicBlock> {
        self.blocks.get(id.index())
    }

    /// the type of an operand: an immediate's own type, or the declared type of
    /// the register it names
    pub fn value_type(&self, value: &Value) -> Option<RType> {
        match value {
            Value::Register(id) => self.register(*id).map(|decl| decl.ty.clone()),
            other => other.immediate_type(),
        }
    }

    /// whether this function reaches into a class of this module's own, by name
    ///
    /// three places say so, and all three are needed. an operation may name a class
    /// outright — see `Op::named_classes`. a register may be *typed* as an instance
    /// of one, which is what licenses every direct field read the body then makes of
    /// it. and the return type is a register's type one frame along: a caller that
    /// takes the answer into an instance-typed register reads it as that struct.
    ///
    /// a tuple or an array of instances counts too, which is why the types are asked
    /// rather than matched — see [`RType::instance_classes`]
    pub fn names_class(&self, class: &str) -> bool {
        self.ret.instance_classes().contains(&class)
            || self
                .registers
                .iter()
                .any(|decl| decl.ty.instance_classes().contains(&class))
            || self.blocks.iter().any(|block| {
                block
                    .ops
                    .iter()
                    .any(|op| op.named_classes().contains(&class))
            })
    }

    /// the entry block, which is always block 0
    pub const fn entry() -> BlockId {
        BlockId(0)
    }
}

/// one attribute of a native class
#[derive(Debug, Clone, PartialEq)]
pub struct FieldDecl {
    pub name: String,
    pub ty: crate::rtype::RType,
    /// whether this is a closure environment's *shared* cell: a name more than one frame
    /// writes, which every one of them reads and writes here, and which starts unset. a
    /// capture that is only copied in is always set, so it is read without the test.
    /// a generator's state object holds a local some path reads before writing the same
    /// way, since a generator expression its body makes reads it from there
    pub cell: bool,
    /// the constructor's default for it, `None` where it has none
    ///
    /// only an immediate, for the same reason a parameter default is: it is
    /// evaluated once in python and cannot change, so inlining it is the same thing
    pub default: Option<crate::ops::Value>,
    /// whether an instance may not have this attribute at all.
    ///
    /// `__init__` assigns it on some paths and not others, which python answers with
    /// `AttributeError` on the paths that skipped it. the field is still laid out — it
    /// costs a byte beside it saying whether it was ever written
    pub optional: bool,
    /// the class whose body binds this name to a value of its own, where one does.
    ///
    /// `tag = None` standing beside a `self.tag = tag` in `__init__` — python answers
    /// such a read off the class where the instance has nothing of its own and off the
    /// instance where it has, and the byte [`optional`](Self::optional) costs is exactly
    /// what tells the two apart. so a defaulted field is always optional.
    ///
    /// it names the class rather than being a flag because that is what a subclass needs:
    /// the layout it inherits carries the name across, and the value itself stays in the
    /// one place the body that wrote it put it — so a subclass that binds nothing reads
    /// the base's value, and one that binds its own overrides it with its own
    pub defaulted_by: Option<String>,
}

impl FieldDecl {
    /// whether this field is one the compiler made up rather than one the source wrote
    ///
    /// every generated field carries a `$` — `$state`, `$outer`, `$park4` — and no python
    /// identifier can, which is what makes the question answerable from the name alone
    fn generated(&self) -> bool {
        self.name.contains('$')
    }

    /// whether an instance can be without this field
    ///
    /// every field a class declares can be: `C.__new__(C)` makes an instance `__init__`
    /// never ran on. what cannot is a field the compiler made up, which no instance of
    /// the class python can see ever lacks, and a closure's shared cell, whose own test
    /// for being unset is [`Self::cell`]
    pub fn tracks_absence(&self) -> bool {
        !self.cell && !self.generated()
    }

    /// whether this field keeps a byte beside it saying whether it has been written
    ///
    /// an [optional](Self::optional) field does, and so does any field whose
    /// representation has no value to spare for "absent" and is not a tagged `int`,
    /// whose error value is spare. an object's is `NULL`, which the allocation leaves
    pub fn has_presence_byte(&self) -> bool {
        self.optional
            || (self.tracks_absence()
                && !self.ty.is_object_reference()
                && self.ty != crate::rtype::RType::INT)
    }

    /// the C struct member this field is stored in
    ///
    /// prefixed, and unconditionally: a python attribute may be called `int`, `const`
    /// or `default`, and a struct member of that name is not C at all. a list of the
    /// reserved words would have to be kept correct against every C version and
    /// compiler extension forever; a prefix cannot collide with any of them
    ///
    /// the name is [mangled](crate::mangle::mangle), which keeps every two names apart:
    /// `$state` and a local called `_state` once both came out as `by_f__state`, and a
    /// generator taking a parameter of that name declared one struct member twice and
    /// failed the *build*. the prefix also says whether the name was generated, which is
    /// what reading the emitted struct wants to know
    pub fn member(&self) -> String {
        format!("{}{}", self.member_prefix("f"), mangle(&self.name))
    }

    /// the C struct member holding whether this field has been written
    ///
    /// only a field [with one](Self::has_presence_byte) has one. zero means absent, and
    /// `tp_alloc` zeroes the instance, so "never written" needs no constructor work
    pub fn presence(&self) -> String {
        format!("{}{}", self.member_prefix("p"), mangle(&self.name))
    }

    fn member_prefix(&self, kind: &str) -> String {
        let generated = if self.generated() { "g" } else { "" };
        format!("by_{generated}{kind}_")
    }
}

/// a `@property` getter and the `@name.setter`/`@name.deleter` that go with it,
/// lowered as one attribute
///
/// python builds one `property` object out of the pair and puts it in the class dict
/// under the name all of them were written as. an emitted type does the same, at module
/// init — so the pair stays one construct rather than becoming two entries in a method
/// table that would both answer to the one name, and everything that treats a property as
/// an object rather than as an attribute finds the object it is asking for.
///
/// each half names a [`Function`] in the class's own `methods`, which is where the
/// bodies live. they are kept out of the method table: the property is what the class
/// publishes under this name, and a table entry would put a second descriptor there
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyIr {
    /// the attribute python sees, already private-mangled
    pub name: String,
    /// the `@property` half. absent where the body wrote only a setter or a deleter,
    /// which python answers with `AttributeError` rather than a value
    pub getter: Option<String>,
    /// the `@name.setter` half, absent where assigning has to raise
    pub setter: Option<String>,
    /// the `@name.deleter` half, absent where `del` has to raise
    pub deleter: Option<String>,
}

impl PropertyIr {
    /// whether this property is where the method of that name went
    fn holds(&self, method: &str) -> bool {
        [&self.getter, &self.setter, &self.deleter]
            .into_iter()
            .flatten()
            .any(|half| half == method)
    }
}

/// what makes a class a generator or a coroutine
///
/// the two differ only in how python asks for the next step — `__await__` against
/// `__iter__` — so `coroutine` says nothing on its own and lives here rather than
/// beside it
#[derive(Debug, Clone, PartialEq)]
pub struct Resumption {
    /// the method that runs the next step
    pub method: String,
    /// which surface the state object presents to python
    pub surface: Surface,
    /// the `__qualname__` of the function whose frame this is, which python names the
    /// frame by when it reports one — a coroutine dropped without being awaited, say
    pub qualname: String,
    /// the suspensions made inside a `yield from` or an `await`, each with the field the
    /// iterator it delegates to is kept in. python's `throw` and `close` reach that
    /// iterator before the frame itself
    pub delegations: Vec<Delegation>,
    /// the suspensions no handler of the frame's own encloses, which `close` finishes
    /// without resuming the frame — see [`QuietClose`]
    pub quiet_closes: Vec<QuietClose>,
}

/// a suspension where `close` has nothing for the frame to run
///
/// `close` throws `GeneratorExit` in at the suspension, and where nothing between the
/// suspension and the frame's exit handles an exception — no `try`, no `with`, only the
/// loops whose parked iterators are let go of on the way out — the frame can only unwind
/// and finish. cpython's own `close` makes the same judgement and finishes such a frame
/// without raising anything into it. what the unwinding would have done is these fields
/// cleared, innermost first
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuietClose {
    /// the value `$state` holds while the frame is suspended there
    pub state: i64,
    /// the fields the unwinding writes `None` over, in the order it writes them
    pub clears: Vec<String>,
}

/// one suspension of a resumable frame that waits on an inner iterator
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delegation {
    /// the value `$state` holds while the frame is suspended there
    pub state: i64,
    /// the field of the state object holding the inner iterator
    pub field: String,
}

/// what a resumable frame looks like from python
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// `__iter__`/`__next__`
    Generator,
    /// `__await__`, and deliberately *not* iterable
    Coroutine,
    /// `__aiter__`/`__anext__`, where `__anext__` hands back an awaitable — the one
    /// surface whose two kinds of suspension mean different things
    AsyncGenerator,
}

/// what a class extends
///
/// the two cases differ in everything that matters to codegen — the layout, who builds
/// and frees the instance, and what `self` is — so they are one type rather than two
/// fields, and every consumer has to say which it means
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassBase {
    /// a class this module also emits.
    ///
    /// the subclass's struct begins with the base's fields, so a pointer to one is a
    /// valid pointer to the other, and the methods read fields at fixed offsets
    InModule(String),
    /// names resolved at module init — imports in the module dict, or builtins like
    /// `Exception`. more than one where the class has more than one base.
    ///
    /// nothing is known about their layout, so the subclass declares **none of its
    /// own**: `basicsize` is 0, the bases build and free the instance, and python works
    /// out the MRO and which of them owns the layout.
    ///
    /// a class this module emits may stand among them, so long as it lays nothing out.
    /// it brings no layout, so it changes none of the above — and it is in the module
    /// namespace by the time this class is built, so it resolves like any other name
    External(Vec<String>),
}

impl ClassBase {
    /// the in-module class whose *layout* this one extends, where it has one
    ///
    /// only the single-base form: a class standing beside names from outside takes its
    /// layout from outside too, so nothing here continues a struct
    pub fn in_module(&self) -> Option<&str> {
        match self {
            Self::InModule(name) => Some(name),
            Self::External(_) => None,
        }
    }

    /// the names to resolve at module init, where the bases are not ours
    pub fn external(&self) -> Option<&[String]> {
        match self {
            Self::External(names) => Some(names),
            Self::InModule(_) => None,
        }
    }

    /// every base written as a bare name, which is what a class this module emits looks
    /// like from here
    ///
    /// a dotted path is never one of ours, so only a bare name can be — and which of
    /// them the module actually emits is the caller's to decide, because only it knows
    /// what got a layout. it is what says a class is open: one another class here is
    /// built on has to be a heap type python can derive from, and it gives up the
    /// direct method call, because that other class may override
    pub fn plain_names(&self) -> impl Iterator<Item = &str> {
        let (single, many) = match self {
            Self::InModule(name) => (Some(name.as_str()), [].as_slice()),
            Self::External(paths) => (None, paths.as_slice()),
        };
        single.into_iter().chain(
            many.iter()
                .map(String::as_str)
                .filter(|path| !path.contains('.')),
        )
    }
}

/// a class compiled to a C extension type
///
/// the instance layout is a C struct, so an attribute is a field read at a
/// compile-time offset rather than two hash lookups. every field is assigned by
/// the generated `__init__`, which is what makes them *always defined* — no
/// bitfield and no per-read check
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the lint guards against confusable positional arguments, and every one of \
              these is written by name"
)]
pub struct ClassIr {
    pub name: String,
    /// whether a field, once the constructor has written it, cannot change again.
    ///
    /// only a `frozen data class`, and two things follow from it: no setters, the way
    /// `@dataclass(frozen=True)` has none, and — the part a type system is needed for
    /// — two reads of one field are a *single* read even across an arbitrary call
    pub immutable: bool,
    /// whether this is a closure environment: the object a frame's nested functions read
    /// their captures from, which a nested function reading its own name holds a cycle
    /// through, so the collector has to be able to walk it
    pub environment: bool,
    /// whether the class is emitted as a *mutable* heap type python can subclass and write
    /// to, rather than a sealed one
    ///
    /// one decision with two readers, taken once when the module's classes are first
    /// seen: the emitter sets `Py_TPFLAGS_BASETYPE` on exactly these, and lowering calls a
    /// method, runs a property half or reads a field with no lookup on exactly the others.
    /// a class the emitter made subclassable while lowering still called it directly
    /// ignored every override an interpreted subclass wrote
    pub mutable: bool,
    /// whether compiled code reaches this class's members under licences nothing checks at
    /// runtime: a method called, a property half run and a field read at its offset, each
    /// with no lookup at all
    ///
    /// that rests on the class being one nothing can subclass or write to once import is
    /// over. what the module body writes over a member *before* then lands on the twin and
    /// is carried to the type's dict, where none of those accesses looks — so module init
    /// leaves the whole module interpreted instead. see `By_BodyOutgrewClass`
    pub unchecked_licences: bool,
    /// whether the module's python namespace exposes this class.
    ///
    /// a closure environment is a real type with a real layout, but it is an
    /// implementation detail — nothing should be able to name it
    pub exported: bool,
    /// the class this one extends, where it has one
    pub base: Option<ClassBase>,
    /// whether the class has no `__init__` of its own — neither written nor generated
    ///
    /// then `object.__init__` is what rejects a call with arguments, and python names
    /// the *class* in that message rather than a method the class does not have
    pub inherited_init: bool,
    /// whether a generated constructor takes a parameter per field
    ///
    /// a `data class` is its annotations and each of them becomes one. every other
    /// generated constructor takes nothing and fills the fields from values the class
    /// body declared — a parameter for one of those would be a signature no source wrote
    pub fields_are_parameters: bool,
    /// whether this is a `data class`, whose members `@dataclass` generates.
    ///
    /// a generator's state object and a closure's environment also take a parameter per
    /// field, so [`fields_are_parameters`](Self::fields_are_parameters) does not answer
    /// this — and nothing python calls a dataclass member belongs on either of those.
    ///
    /// the twin is decorated with `@dataclass(slots=True)`, or with
    /// `@dataclass(frozen=True, slots=True)` where [`immutable`](Self::immutable) is set,
    /// and those two are the whole option matrix: a written `@dataclass(...)` declines
    /// because a decorator call cannot be moved to module init. so what the twin's class
    /// grows is settled, and the emitted type has to grow the same.
    ///
    /// below 3.13 a body naming `super` or `__class__` has its slots added by the
    /// transpiler's `_by_dataclass_slots` rather than by `slots=True`, which there leaves
    /// each method's `__class__` cell on the class it replaced. the class it makes is the
    /// same shape, and a half left to the twin then reaches the emitted type through the
    /// cell module init settles
    pub dataclass: bool,
    /// the names the class's `__slots__` declares, where it declares one: in its body, or
    /// — for a `data class` — through the `@dataclass(slots=True)` its twin carries, which
    /// declares the fields the class adds and no `__weakref__`.
    ///
    /// python reads a declaration as "this instance's attributes are exactly these names",
    /// and gives such an instance no `__dict__` — so a class that declares one is asking
    /// for the layout an emitted class has anyway, and one that does not is asking for a
    /// name it never mentioned to still have somewhere to go. a name declared here is held
    /// in a slot rather than in a dict any base gives the instance, so `vars()` leaves it
    /// out. `__weakref__` among them asks for the weak-reference list a class without
    /// `__slots__` is given anyway
    pub slots: Option<Vec<String>>,
    /// whether the class declares type parameters.
    ///
    /// they are erased in the *layout* — every `T` field is an object, whatever
    /// `T` turns out to be — but not in the namespace: `Box[int]` has to keep
    /// working, and a type built in C answers that through `__class_getitem__`
    pub generic: bool,
    /// class-level constants, by name.
    ///
    /// the *values* are not here: whatever the expression was, the interpreted
    /// definition already evaluated it at class-definition time, so module init
    /// copies each one across rather than computing it a second time. that also
    /// keeps the object identical between the two, which is what python's
    /// evaluate-once rule means
    pub constants: Vec<String>,
    /// the constants that are dunders filling a type slot, and so need one emitted.
    ///
    /// a name in `tp_dict` does not fill a slot: python reads `tp_repr` for `repr(x)`
    /// and never consults the name. so `__repr__ = _repr` needs a slot of its own that
    /// reaches the assigned value, or the class answers twice — the inherited slot for
    /// `repr(x)` and the assignment for `x.__repr__()`
    pub slot_aliases: Vec<SlotAlias>,
    pub fields: Vec<FieldDecl>,
    /// decorators to apply, outermost first, after the type is in the namespace.
    ///
    /// a construction resolves the class through that namespace, so it gets whatever
    /// the decorator produced — which is what makes decorating the *class* sound
    /// where decorating a construction site would not be
    pub decorators: Vec<Decorator>,
    /// methods, whose first parameter is the receiver
    pub methods: Vec<Function>,
    /// the `@property` pairs, each naming the methods holding its halves
    pub properties: Vec<PropertyIr>,
    /// how the class resumes, when it is a generator or a coroutine
    pub resume: Option<Resumption>,
    /// the keyword arguments the class header carries, in source order
    ///
    /// python passes these to the metaclass — `metaclass` itself picks the metaclass,
    /// and every other one reaches `__init_subclass__`. a type spec has nowhere to put
    /// them, so a class with any is built through its metaclass instead
    pub keywords: Vec<ClassKeyword>,
}

/// a dunder the class body *assigned* rather than defined, which fills a type slot
///
/// the value is not here for the same reason a constant's is not: the interpreted
/// definition evaluated it once, and module init copies that same object across. the
/// slot reaches it back out of the type's dict, so both `repr(x)` and `x.__repr__()`
/// answer with the one object the assignment named
#[derive(Debug, Clone, PartialEq)]
pub struct SlotAlias {
    /// the dunder written on the left of the assignment
    pub name: String,
    /// whether the body assigned `None`, which is how python says a type does not
    /// support the operation at all rather than naming something to call.
    ///
    /// only `__hash__` reaches this: it is the one slot with a standing value for
    /// "unsupported" (`PyObject_HashNotImplemented`), and every other dunder assigned
    /// `None` is declined
    pub unsupported: bool,
}

/// one `name=value` in a class header
#[derive(Debug, Clone, PartialEq)]
pub struct ClassKeyword {
    pub name: String,
    pub value: KeywordValue,
}

/// the value side of a class keyword
///
/// evaluated at class-definition time in the module scope, which at import is
/// exactly what the module namespace holds — so a name is resolved the way a base
/// is, and a literal is emitted where it stands
#[derive(Debug, Clone, PartialEq)]
pub enum KeywordValue {
    /// a name, or a chain of attributes on one
    Path(String),
    Bool(bool),
    None,
    Int(i64),
    Str(String),
}

impl ClassIr {
    /// the name module init starts from for each lookup in the module namespace its class
    /// header makes: each base out of this module, each keyword naming a value, and each
    /// decorator of the class's own. a dotted one is resolved from its root
    pub fn header_reads(&self) -> impl Iterator<Item = &str> {
        fn root(path: &str) -> &str {
            path.split('.').next().unwrap_or(path)
        }
        let bases = self
            .base
            .iter()
            .filter_map(ClassBase::external)
            .flatten()
            .map(|path| root(path));
        let keywords = self
            .keywords
            .iter()
            .filter_map(|keyword| match &keyword.value {
                KeywordValue::Path(path) => Some(root(path)),
                _ => None,
            });
        bases
            .chain(keywords)
            .chain(self.decorators.iter().map(Decorator::root))
    }

    /// whether python may assign to a field of this class
    ///
    /// an immutable one has no setters by definition, and a class nothing can name —
    /// a generator's state object, a closure environment — has no surface to put them
    /// on. those set neither flag for the same reason: they are not the *language's*
    /// classes
    pub fn writable(&self) -> bool {
        !self.immutable && self.exported
    }

    /// whether module init checks this class against what the module body did to it after
    /// its `class` statement, and leaves the whole module interpreted where it changed in
    /// a way the emitted type cannot answer for — see `By_BodyOutgrewClass`
    ///
    /// a decorated class is left out: its decorator is applied to the emitted type again,
    /// which rewrites the same names on it as it rewrote on the twin
    pub fn checked_after_the_body(&self) -> bool {
        self.exported && self.decorators.is_empty()
    }

    /// whether the twin's `class` statement records the class it bound, after its
    /// decorators, for module init to read the class against
    ///
    /// a `data class` is the one class whose twin is not what its statement built: the
    /// `@dataclass` the transpiler wrote makes it again and writes every dunder it
    /// generates, so the body the statement left says nothing about which of those the
    /// module body wrote over afterwards — and the class it built is not what its name
    /// holds, so it says nothing about whether the module body wrote over the name either
    pub fn records_what_it_bound(&self) -> bool {
        self.dataclass && self.exported
    }

    /// the methods python reaches by name, through the method table
    ///
    /// a property's accessors are reached through the `property` object instead. a table
    /// entry for one would put a `method_descriptor` in the type's dict under the
    /// property's own name, which is the one place the property itself has to be.
    ///
    /// `__new__` is left out for the same reason: it is published by *assigning* it onto
    /// the finished type, because that is the only thing that reaches the slot fixup a
    /// class statement runs and a type spec does not. a table entry would put a second
    /// descriptor under the same name, filled before the assignment and dropped by it
    ///
    /// a nested function is left out too: its environment is its receiver, but python
    /// never sees it as a method of one — see [`Function::nested`]. and so is the method
    /// a generator or coroutine resumes through, which only its own slots may call: from
    /// python it would run the frame with none of the bookkeeping a step does
    pub fn table_methods(&self) -> impl Iterator<Item = &Function> {
        self.methods.iter().filter(|method| {
            method.name != "__new__"
                && method.nested.is_none()
                && !self.resumes_through(method)
                && !self
                    .properties
                    .iter()
                    .any(|property| property.holds(&method.name))
        })
    }

    /// whether module init publishes the function the class body decorated under
    /// `method`'s name, rather than `method` itself
    ///
    /// a method's decorators run inside the class body, which the interpreted definition
    /// ran before anything of this module existed. applying them again to the compiled
    /// method would call each a second time, so init takes the body's answer instead —
    /// see `By_DecoratedMethod` — and the compiled body is emitted and never installed.
    /// only a class some `class` statement wrote has a body to take it from, and that is
    /// an exported one
    ///
    /// a method whose every decorator [only marks](Decorator::marks_only) what it was
    /// handed is the exception: those attributes are all the body's answer adds to the
    /// function, and init copies them onto the compiled method and installs that — see
    /// `By_MarkedMethod`
    ///
    /// a method whose name the class body binds again takes the body's answer whatever its
    /// decorators are, marks or none: python's class holds what the last binding left, and
    /// init copies that across as a class-level constant — see `Self::rebinds`
    pub fn installs_the_body_answer(&self, method: &Function) -> bool {
        self.exported
            && (self.rebinds(method)
                || (!method.decorators.is_empty() && self.marked_entry(method).is_none()))
    }

    /// whether the class body binds `method`'s name somewhere besides its `def`
    ///
    /// `m = other` under `def m`, `x = (m := other)`, or `m = other` above it: the name is
    /// then a class-level constant as well as a method, and the constant is what the body
    /// left under it
    fn rebinds(&self, method: &Function) -> bool {
        self.constants.contains(&method.name)
    }

    /// where `method` stands among [`Self::table_methods`], when it carries decorators and
    /// every one of them only marks what it was handed
    ///
    /// the table entry is what init publishes under the name with the marks copied on, so
    /// a method with no entry of its own keeps taking the body's answer
    pub fn marked_entry(&self, method: &Function) -> Option<usize> {
        if method.decorators.is_empty() || !method.decorators.iter().all(Decorator::marks_only) {
            return None;
        }
        self.table_methods()
            .position(|entry| entry.name == method.name)
    }

    /// whether `method` is the one this class's resumable frame steps through
    pub fn resumes_through(&self, method: &Function) -> bool {
        self.resume
            .as_ref()
            .is_some_and(|resume| resume.method == method.name)
    }

    /// the C identifier for the instance struct
    pub fn struct_name(&self, module: &str) -> String {
        format!("By_{}_{}", mangle(module), mangle(&self.name))
    }

    /// the C identifier for the type object — a static struct, or a pointer to a
    /// heap type when the class carries decorators
    pub fn type_name(&self, module: &str) -> String {
        format!("By_{}_{}_Type", mangle(module), mangle(&self.name))
    }
}

/// where a module's `.by` source lives, and where its lines start
///
/// enough for codegen to turn a byte offset into a `#line`, without carrying the
/// source text around
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineTable {
    pub path: String,
    /// the byte offset of each line's first character
    pub starts: Box<[u32]>,
}

impl LineTable {
    pub fn new(path: impl Into<String>, source: &str) -> Self {
        // a `.by` file past 4GiB would need a wider offset everywhere, starting
        // with the ast's own `TextSize`
        let mut starts = vec![0u32];
        starts.extend(
            source
                .bytes()
                .enumerate()
                .filter(|(_, byte)| *byte == b'\n')
                .filter_map(|(offset, _)| u32::try_from(offset).ok()?.checked_add(1)),
        );
        Self {
            path: path.into(),
            starts: starts.into_boxed_slice(),
        }
    }

    /// the 1-based line a byte offset falls on
    pub fn line(&self, offset: u32) -> usize {
        self.starts.partition_point(|start| *start <= offset)
    }
}

/// a module's worth of compiled functions
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleIr {
    /// the module's name — see [`ModuleName`] for why that is not one string
    pub name: ModuleName,
    pub functions: Vec<Function>,
    pub classes: Vec<ClassIr>,
    /// functions the compiler declined, with the reason. these fall back to the
    /// interpreted definition and are reported by `by compile --verbose`
    pub declined: Vec<Declined>,
    /// places where a gradual type entered a compiled signature.
    ///
    /// a gradual type no longer stops a function compiling — it lands on the
    /// widest representation — so `--no-any` cannot be answered by looking at
    /// what declined. it is answered from here
    pub gradual: Vec<GradualUse>,
    /// places that would have had an unboxed representation but for python's
    /// numeric promotion.
    ///
    /// nothing here stops a function compiling — it compiles to boxed arithmetic —
    /// so a decline message has nowhere to hang. this is the honest signal, and the
    /// moment someone wants to know `strict-float` exists
    pub promoted: Vec<PromotedPlace>,
    /// the `.by` source's line table, when the build knew it. codegen emits
    /// `#line` from it, so a compiler warning or a debugger points at the `.by`
    pub lines: Option<LineTable>,
    /// the module's transpiled python, executed in the extension's own namespace
    /// at import time.
    ///
    /// this is what makes coverage of the language total: module-level code runs,
    /// declined functions exist, and the natively compiled functions are then
    /// installed over the top of their interpreted definitions
    pub fallback_source: Option<String>,
    /// whether the module is written in basedpython, whose subscripts pass keywords:
    /// `c[k, flag=True]` is a call of `c.__getitem__`
    pub basedpython: bool,
    /// why a `.by` module has no [`Self::fallback_source`], where its transpile failed. such a
    /// module is not built
    pub untranspiled: Option<Untranspiled>,
    /// the same program, already compiled by the interpreter this artefact is
    /// being built for, when the build had one to ask.
    ///
    /// parsing a module the size of `argparse` costs milliseconds and reading a
    /// marshalled code object costs tens of microseconds, and every import pays
    /// the difference. it is a *cache* of [`Self::fallback_source`] and never a
    /// replacement for it — see [`FallbackCode`] for what an interpreter has to
    /// match before it may use one
    pub fallback_code: Option<FallbackCode>,
    /// the python forwarders this module publishes under its function names, when
    /// the build wrote any.
    ///
    /// a `PyCFunction` is not a descriptor, so a module publishing one hands out a
    /// callable that never receives a receiver when it is installed on a class —
    /// which is what `functools.total_ordering` does. the forwarders are real
    /// `function` objects, written into the interpreted twin's source so that the
    /// interpreter compiles them, and installed over the native objects at init
    pub shims: Option<ShimInstall>,
    /// whether module init ends by checking that what it installed is what it meant
    /// to install.
    ///
    /// on by default, and `by compile --no-verify-install` is the way off. a class
    /// that reports as compiled and then leaves its interpreted definition standing
    /// answers identically to the twin every sweep compares it against, so nothing
    /// else here can see one — see `By_VerifyClass` in the runtime header for the four
    /// questions it asks and why each of them is a wrong answer already shipped
    pub verify_install: bool,
    /// whether a call inside a cycle of native calls counts against python's recursion
    /// limit as well as against the stack.
    ///
    /// the stack is watched either way, so no setting lets a recursion run off the end of
    /// it — see `by_build::Options::follow_recursion_limit`
    pub follow_recursion_limit: bool,
}

/// why a module could not be transpiled
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Untranspiled {
    pub message: String,
    /// the byte offsets in the `.by` source of what it is about, where that is known
    pub range: Option<(u32, u32)>,
}

/// what the artefact has to do to publish a module's forwarders
///
/// the source that defines them is part of [`ModuleIr::fallback_source`] — this is
/// only the handle: the name module init calls, and the functions whose native
/// objects it is handed, in order
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShimInstall {
    /// the module-level name the installer is bound to while init runs. it is
    /// deleted again immediately, so nothing outside the import ever sees it
    pub installer: String,
    /// the module-level functions the installer publishes a forwarder for, in the
    /// order it expects their native objects
    pub functions: Vec<String>,
}

/// a module body compiled to a code object, and what an interpreter has to match
/// before it may run that code object rather than the source
///
/// both conditions are about the code object being *the same program* the source
/// would have compiled to on this interpreter. neither is a guess: they are the two
/// things cpython itself keys a `.pyc` on
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackCode {
    /// `marshal.dumps` of the module body's code object
    pub marshalled: Box<[u8]>,
    /// the bytecode magic number of the interpreter that wrote it.
    ///
    /// cpython bumps this whenever a code object stops meaning what it did, which
    /// is why an upgraded interpreter regenerates `.pyc` files instead of misreading
    /// them. an interpreter whose own magic differs falls back to the source
    pub magic: i64,
    /// the optimization level it was compiled at.
    ///
    /// `-O` takes `assert` out of the bytecode and `-OO` takes docstrings too, so
    /// source compiled at one level is a different program from the same source
    /// compiled at another. an interpreter running at a different level falls back
    /// to the source, which is what makes `python -O` still mean `-O` here
    pub optimize: i32,
}

/// a gradual type in a compiled signature
#[derive(Debug, Clone, PartialEq)]
pub struct GradualUse {
    pub function: String,
    /// the place, as a user would name it: a parameter name, or `return`
    pub place: String,
}

/// a representation python's numeric promotion cost a place
#[derive(Debug, Clone, PartialEq)]
pub struct PromotedPlace {
    pub function: String,
    /// the place, as a user would name it: a parameter name, a local, or `return`
    pub place: String,
    /// what it would have been, spelled the way the annotated report spells a type
    pub missed: RType,
}

/// a function the compiler lowered and emitted, and that no import of the module runs
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreached {
    /// the qualified name, as a decline names its function
    pub name: String,
    pub reason: String,
    pub range: Option<(u32, u32)>,
}

/// a function the compiler could not lower natively
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declined {
    pub name: String,
    pub reason: String,
    /// the byte offsets of the definition in the `.by` source, when the frontend
    /// knew them.
    ///
    /// a decline is the compiler's main output for the code it did *not* take, so
    /// it should point at that code the way any other diagnostic does
    pub range: Option<(u32, u32)>,
}

/// the docstring as python 3.13 and later store it, which is not the literal as written
///
/// from 3.13 the compiler *cleans* a docstring before it becomes `__doc__`: tabs are
/// expanded to eight-column stops, the first line loses its leading spaces outright, and
/// every line below it loses the indentation they all share. so the string the source
/// holds and the string `__doc__` answers with are two different strings, and a compiled
/// definition emitting the literal would disagree with its own interpreted twin about
/// every docstring written the way docstrings are usually written.
///
/// python 3.12 and earlier store the literal untouched, which is why codegen carries both
/// spellings and lets the interpreter's own version pick — see `BY_DOC` in `by.h`
pub fn cleaned_doc(raw: &str) -> String {
    let expanded = expand_tabs(raw);
    let mut lines = expanded.split('\n');
    // the first line is where the definition's own indentation is not, because the
    // opening quotes stand in front of it — so all of its leading spaces go, rather than
    // the shared amount
    let first = lines.next().unwrap_or_default().trim_start_matches(' ');
    let rest: Vec<&str> = lines.collect();

    // a line of nothing but spaces says nothing about the indentation the others share,
    // and counting it would drag the margin down to its own length
    let margin = rest
        .iter()
        .filter(|line| !line.chars().all(|ch| ch == ' '))
        .map(|line| line.len() - line.trim_start_matches(' ').len())
        .min()
        .unwrap_or(0);

    let mut out = String::with_capacity(expanded.len());
    out.push_str(first);
    for line in rest {
        out.push('\n');
        // *up to* the margin: a blank line with less indentation than it simply loses
        // what it has
        let leading = line.len() - line.trim_start_matches(' ').len();
        out.push_str(&line[leading.min(margin)..]);
    }
    out
}

/// `str.expandtabs()`, at python's default width of eight
///
/// the column is counted in characters and restarts at either `\n` or `\r`, which is
/// what python's own does — a docstring holding a lone `\r` is rare but it is not the
/// same string if the count carries across one
fn expand_tabs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut column = 0usize;
    for ch in text.chars() {
        if ch == '\t' {
            let width = 8 - column % 8;
            out.extend(std::iter::repeat_n(' ', width));
            column += width;
        } else {
            out.push(ch);
            column = if ch == '\n' || ch == '\r' {
                0
            } else {
                column + 1
            };
        }
    }
    out
}

/// the qualified name a `CallNative` target resolves to
pub fn qualify(owner: Option<&str>, name: &str) -> String {
    match owner {
        Some(owner) => format!("{owner}.{name}"),
        None => name.to_string(),
    }
}

/// a module-level definition whose decorators module init applies to the native one
///
/// python evaluates a decorator where the `def` or the `class` stands. the interpreted
/// twin is what stands there, so the twin evaluates it — and module init then evaluates
/// it a second time, over the native definition that replaces the twin's. the binding
/// the namespace ends up with is right either way, so what shows is not a wrong value
/// but a side effect that happened twice: a registry with two entries for one function.
///
/// the decorator is therefore taken out of the source the twin runs, and this is the one
/// description of which ones: it drives both that removal and the C that applies them, so
/// the two cannot come to disagree.
///
/// a module-level *function* and a module-level *class* are both here. a class the
/// module body still reaches before init has run does not get this far: it declines
/// instead, because between the twin's `class` statement and init the name holds an
/// undecorated definition, and whatever read it in that window keeps what it read
///
/// a *method* is deliberately not here, and its decorator still runs twice. it is not
/// only a side effect that would move: the class *construction* reads what a method
/// decorator wrote, and `ABCMeta` is the case — it computes `__abstractmethods__` from
/// the namespace the body left, so taking `@abstractmethod` out of the twin empties that
/// set on every class whose construction falls back to the interpreted definition. a
/// method's decorator has to be applied where the `def` stands, which means the answer
/// is to carry the *result* across rather than to move the decorator; see the module docs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitDecoration<'a> {
    /// the name as written, which is the name the twin's source binds it under
    pub name: &'a str,
    /// outermost first, the order they are written in
    pub decorators: &'a [Decorator],
}

impl ModuleIr {
    /// every module-level definition init decorates — see [`InitDecoration`]
    pub fn decorated_at_init(&self) -> impl Iterator<Item = InitDecoration<'_>> {
        // a closure environment is not in the namespace under any name, so there is no
        // entry to apply anything to — and it carries no decorator anyway
        let classes = self
            .classes
            .iter()
            .filter(|class| class.exported && !class.decorators.is_empty())
            .map(|class| InitDecoration {
                name: class.name.as_str(),
                decorators: &class.decorators,
            });
        // an unboxed edition is a second `Function` under a mangled name the namespace
        // never holds, and it carries the decorators of the function it is an edition
        // of. reaching for that name here would fail the import with a `NameError`
        let functions = self
            .functions
            .iter()
            .filter(|function| function.exported && !function.decorators.is_empty())
            .map(|function| InitDecoration {
                name: function.name.as_str(),
                decorators: &function.decorators,
            });
        classes.chain(functions)
    }

    /// whether an instance of `class` can be the target of a weak reference
    ///
    /// python gives a class a `__weakref__` unless every class in its layout declared
    /// `__slots__` without asking for one, and an emitted class keeps a weak-reference list
    /// on the same terms — so `weakref.ref`, `WeakSet`, `WeakKeyDictionary`, `finalize` and
    /// every other weak container reach one of its instances as they would the interpreted
    /// one's. a `data class` declares slots without one, as `@dataclass(slots=True)` does.
    ///
    /// the layout has to be this module's all the way down to `object`: a class standing on
    /// a base from outside takes that base's instance whole, and has no word of its own to
    /// keep the list in
    pub fn keeps_weak_references(&self, class: &ClassIr) -> bool {
        if !class.exported || class.environment || class.resume.is_some() {
            return false;
        }
        let mut current = class;
        let mut unslotted = false;
        // bounded by the class count: a base chain cannot visit one twice without being a
        // cycle, and a cycle here would otherwise hang rather than answer
        for _ in 0..=self.classes.len() {
            unslotted |= current
                .slots
                .as_ref()
                .is_none_or(|names| names.iter().any(|name| name == "__weakref__"));
            match &current.base {
                None => return unslotted,
                Some(ClassBase::External(_)) => return false,
                Some(ClassBase::InModule(name)) => {
                    match self.classes.iter().find(|other| other.name == *name) {
                        Some(next) => current = next,
                        None => return false,
                    }
                }
            }
        }
        false
    }

    /// whether `class` takes its instance layout from a base outside the module, which is
    /// where [`Self::keeps_weak_references`] turns away a class python would give a
    /// weak-reference list to
    pub fn takes_layout_from_outside(&self, class: &ClassIr) -> bool {
        let mut current = class;
        // bounded by the class count, for the reason `keeps_weak_references` gives
        for _ in 0..=self.classes.len() {
            match &current.base {
                None => return false,
                Some(ClassBase::External(_)) => return true,
                Some(ClassBase::InModule(name)) => {
                    match self.classes.iter().find(|other| other.name == *name) {
                        Some(next) => current = next,
                        None => return true,
                    }
                }
            }
        }
        true
    }

    /// every compiled function, methods included
    ///
    /// a pass that iterates `functions` alone silently skips every method, which
    /// is most of the code in a class-heavy module
    pub fn all_functions(&self) -> impl Iterator<Item = &Function> {
        self.functions
            .iter()
            .chain(self.classes.iter().flat_map(|class| class.methods.iter()))
    }

    /// whether module init builds `class` by calling its metaclass, whatever its bases turn
    /// out to resolve to
    ///
    /// a class with a base is built by whichever construction the running interpreter
    /// allows, and a type spec is refused wherever a base's metaclass is not `type`. three
    /// shapes settle that before anything runs:
    ///
    /// - a class keyword, which a spec has nowhere to put
    /// - a class of this module's standing beside a base from outside, a shape a spec
    ///   cannot work out
    /// - a class of this module's among its bases that writes a `metaclass` keyword, or
    ///   stands on one that does: the type it is built as is an instance of that metaclass
    ///
    /// a base from outside with a metaclass of its own — `abc.ABC` — sends a class the same
    /// way, and only the interpreter knows what such a name meant, so a class on one is not
    /// counted here. and a keyword is read as the metaclass it names without asking which:
    /// a class on one written `metaclass=type` is counted though a spec builds it
    fn built_through_its_metaclass(&self, class: &ClassIr) -> bool {
        let Some(base) = &class.base else {
            return false;
        };
        !class.keywords.is_empty()
            || (base.external().is_some() && base.plain_names().any(|name| self.emits(name)))
            || base
                .plain_names()
                .any(|name| self.writes_a_metaclass(name, &mut Vec::new()))
    }

    /// whether this module emits an exported class called `name`
    fn emits(&self, name: &str) -> bool {
        self.classes
            .iter()
            .any(|class| class.exported && class.name == name)
    }

    /// whether the exported class called `name`, or one of this module's classes it stands
    /// on, writes a `metaclass` keyword. `seen` is the walk so far, which a base cannot
    /// name twice in a module python could run
    fn writes_a_metaclass<'a>(&'a self, name: &'a str, seen: &mut Vec<&'a str>) -> bool {
        if seen.contains(&name) {
            return false;
        }
        seen.push(name);
        let Some(class) = self
            .classes
            .iter()
            .find(|class| class.exported && class.name == name)
        else {
            return false;
        };
        class
            .keywords
            .iter()
            .any(|keyword| keyword.name == "metaclass")
            || class.base.as_ref().is_some_and(|base| {
                base.plain_names()
                    .any(|base| self.writes_a_metaclass(base, seen))
            })
    }

    /// every compiled function no import of this module runs, in module order
    ///
    /// a method whose class installs the body's decorated function in its place — see
    /// [`ClassIr::installs_the_body_answer`] — is one. so is everything only such a method
    /// makes: a closure's body and a generator's frame are methods of a class nothing can
    /// name, reached solely through the frame that builds that class's instance, and a
    /// frame that never runs builds none.
    ///
    /// a property half of a class built through its metaclass
    /// (`Self::built_through_its_metaclass`) is one too. such a class is handed the
    /// `property` the interpreted body built, which is the object a `class` statement
    /// would have left under the name, and that is what the class keeps
    ///
    /// the answer is the functions those methods reach and nothing else reaches. a
    /// function this does not look at — one of a hidden class no frame is seen building —
    /// is left counted as it was, so what moves is exactly what the installed body answer
    /// takes out of reach
    pub fn unreached(&self) -> Vec<Unreached> {
        let hidden: HashMap<&str, &ClassIr> = self
            .classes
            .iter()
            .filter(|class| !class.exported)
            .map(|class| (class.name.as_str(), class))
            .collect();
        let by_name: HashMap<String, &Function> = self
            .all_functions()
            .map(|function| (function.qualified_name(), function))
            .collect();
        // what a function can run next: a method it calls directly, and every method of a
        // hidden class it names, since naming one is how a frame builds or reads it
        let reached_from = |function: &Function| -> Vec<String> {
            let mut next = Vec::new();
            for op in function.blocks.iter().flat_map(|block| &block.ops) {
                if let Op::CallNative { owner, callee, .. } = op {
                    next.push(qualify(owner.as_deref(), callee));
                }
                for class in op.named_classes() {
                    if let Some(class) = hidden.get(class) {
                        next.extend(class.methods.iter().map(Function::qualified_name));
                    }
                }
            }
            next
        };
        // every function reachable from `roots`, each with the root it was first reached
        // from
        let walk = |roots: Vec<(String, String)>| -> HashMap<String, String> {
            let mut seen: HashMap<String, String> = HashMap::new();
            let mut pending = roots;
            while let Some((name, root)) = pending.pop() {
                if seen.contains_key(&name) {
                    continue;
                }
                let Some(function) = by_name.get(&name) else {
                    continue;
                };
                pending.extend(
                    reached_from(function)
                        .into_iter()
                        .map(|next| (next, root.clone())),
                );
                seen.insert(name, root);
            }
            seen
        };
        let (mut rebound, mut carried) = (Vec::new(), Vec::new());
        let (mut shadowed, mut installed) = (Vec::new(), Vec::new());
        for function in &self.functions {
            installed.push(function.qualified_name());
        }
        for class in self.classes.iter().filter(|class| class.exported) {
            let through_metaclass = self.built_through_its_metaclass(class);
            for method in &class.methods {
                let name = method.qualified_name();
                if class.rebinds(method) {
                    rebound.push(name.clone());
                }
                let a_carried_half = through_metaclass
                    && class
                        .properties
                        .iter()
                        .any(|property| property.holds(&method.name));
                if a_carried_half {
                    carried.push(name.clone());
                }
                if a_carried_half || class.installs_the_body_answer(method) {
                    shadowed.push((name.clone(), name));
                } else {
                    installed.push(name);
                }
            }
        }
        let live = walk(
            installed
                .into_iter()
                .map(|name| (name, String::new()))
                .collect(),
        );
        let dead = walk(shadowed);
        self.all_functions()
            .filter_map(|function| {
                let name = function.qualified_name();
                let root = dead.get(&name).filter(|_| !live.contains_key(&name))?;
                let reason = if *root == name && carried.contains(&name) {
                    "a half of a property on a class built by calling its metaclass, which is handed the `property` the interpreted definition built and keeps it".to_string()
                } else if *root == name && rebound.contains(&name) {
                    "its name is bound again in the class body, so the class holds what that binding left and this one is never installed".to_string()
                } else if *root == name {
                    "decorated in the class body, so the class holds the function the interpreted definition decorated and this one is never installed".to_string()
                } else {
                    format!("only `{root}` reaches this, and `{root}` is never installed")
                };
                Some(Unreached {
                    name,
                    reason,
                    range: function.range,
                })
            })
            .collect()
    }

    pub fn all_functions_mut(&mut self) -> impl Iterator<Item = &mut Function> {
        self.functions.iter_mut().chain(
            self.classes
                .iter_mut()
                .flat_map(|class| class.methods.iter_mut()),
        )
    }

    pub fn new(name: impl Into<ModuleName>) -> Self {
        Self {
            name: name.into(),
            functions: Vec::new(),
            classes: Vec::new(),
            declined: Vec::new(),
            gradual: Vec::new(),
            promoted: Vec::new(),
            lines: None,
            fallback_source: None,
            basedpython: false,
            untranspiled: None,
            fallback_code: None,
            shims: None,
            verify_install: true,
            follow_recursion_limit: true,
        }
    }

    /// the C identifier for the module's init function — see [`ModuleName::init_symbol`]
    ///
    /// a name with none is refused by the build before its C reaches a compiler, and the
    /// bare prefix stands in for it here
    pub fn init_symbol(&self) -> String {
        self.name
            .init_symbol()
            .unwrap_or_else(|| "PyInit_".to_string())
    }
}

/// a module's name, in the forms a build needs
///
/// they are different things, and conflating them is what made a class in
/// `tkinter/m.py` answer `__module__ == "m"`. only the dotted name is stored, so
/// they cannot drift apart: the shorter ones are derived from it on demand
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ModuleName {
    dotted: String,
    /// whether the name belongs to a package's `__init__` rather than to a plain
    /// module
    ///
    /// the dotted name cannot say, and the difference decides which file the
    /// artefact is written to: `a.b` is `a/b.py` for one and `a/b/__init__.py`
    /// for the other
    is_package: bool,
}

impl ModuleName {
    /// a plain module — one written in a file named after its own last component
    pub fn new(dotted: impl Into<String>) -> Self {
        Self {
            dotted: dotted.into(),
            is_package: false,
        }
    }

    /// a package, written in the `__init__` inside the directory the name spells
    ///
    /// `dotted` is the package's own name, not its `__init__`'s: `a/b/__init__.py`
    /// is the module `a.b`, because that is what python imports it as and what a
    /// class written in it reports as its `__module__`
    pub fn package(dotted: impl Into<String>) -> Self {
        Self {
            dotted: dotted.into(),
            is_package: true,
        }
    }

    /// the name python imports the module as, dots and all
    ///
    /// this is what a type's `tp_name` carries: cpython splits `tp_name` at its
    /// last dot to answer `__module__` and `__name__`, so a class in the module
    /// `tkinter.m` needs the whole of it to say where it came from.
    ///
    /// it is also what every emitted C identifier is prefixed with, once the
    /// mangling has turned the dots into underscores — two modules of the same
    /// name in different packages then get different symbols
    pub fn dotted(&self) -> &str {
        &self.dotted
    }

    /// the last dotted component — the module's own name inside its package
    ///
    /// this is cpython's rule rather than ours: cpython derives the init function
    /// it looks up from the last component of the *spec* name, so an extension
    /// imported as `tkinter.m` has to export `PyInit_m` however deep the package
    /// goes, and a package imported as `tkinter.sub` exports `PyInit_sub` even
    /// though its file is called `__init__`
    ///
    /// it is emphatically **not** the file name — see [`Self::relative_path`]
    pub fn last_component(&self) -> &str {
        self.dotted.rsplit('.').next().unwrap_or(&self.dotted)
    }

    /// the name of the init function cpython looks up when it loads the extension, or
    /// `None` where that name is no C identifier, so that no emitted function can have it
    ///
    /// it is cpython's rule (`get_encoded_name` in `importdl.c`), which is why it is not
    /// [mangled](crate::mangle::mangle). an ascii name follows `PyInit_`, any other is
    /// spelled in punycode after `PyInitU_`, and in both a `-` is written `_`: `a-b` is
    /// looked up as `PyInit_a_b` and `naïve` as `PyInitU_nave_6pa`. nothing else is replaced,
    /// so a module named `a b` is looked up as `PyInit_a b`
    pub fn init_symbol(&self) -> Option<String> {
        let name = self.last_component();
        let symbol = if name.is_ascii() {
            format!("PyInit_{name}")
        } else {
            format!("PyInitU_{}", idna::punycode::encode_str(name)?)
        }
        .replace('-', "_");
        symbol
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
            .then_some(symbol)
    }

    /// where the module's file belongs inside an output tree, given the suffix the
    /// file carries (`".c"`, or the interpreter's extension suffix)
    ///
    /// the tree has to mirror the module tree, because that is the only layout
    /// python will import these back under: `a.b.c` is only reachable as
    /// `a/b/c<suffix>`. a flat directory can offer nothing but the last component,
    /// which is both unimportable as a package member and a collision — two
    /// members of one package ending in the same component overwrite each other.
    ///
    /// a package is the case the dotted name alone gets wrong: `a.b` as a package
    /// is the *directory* `a/b`, and its file is the `__init__` inside it
    pub fn relative_path(&self, suffix: &str) -> PathBuf {
        let mut directories: Vec<&str> = self
            .dotted
            .split('.')
            // an empty component would contribute nothing to the path but would
            // shift which component names the file, so it is dropped rather than
            // joined
            .filter(|component| !component.is_empty())
            .collect();
        // a package's last component names the directory holding its `__init__`; a
        // plain module's names the file itself
        let stem = if self.is_package {
            "__init__"
        } else {
            directories.pop().unwrap_or_default()
        };
        let mut path: PathBuf = directories.into_iter().collect();
        path.push(format!("{stem}{suffix}"));
        path
    }
}

impl From<&str> for ModuleName {
    fn from(dotted: &str) -> Self {
        Self::new(dotted)
    }
}

impl From<String> for ModuleName {
    fn from(dotted: String) -> Self {
        Self::new(dotted)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::ops::BlockId;

    fn function() -> Function {
        Function {
            posonly: 0,
            kwonly: 0,
            defaults: Vec::new(),
            vararg: false,
            kwarg: false,
            range: None,
            name: "add".to_string(),
            frame_name: "add".to_string(),
            param_count: 2,
            ret: RType::INT,
            convention: CallConvention::NativeInfallible,
            registers: vec![
                RegisterDecl {
                    borrowed: false,
                    name: Some("a".to_string()),
                    ty: RType::INT,
                    may_be_unassigned: false,
                },
                RegisterDecl {
                    borrowed: false,
                    name: Some("b".to_string()),
                    ty: RType::INT,
                    may_be_unassigned: false,
                },
            ],
            blocks: vec![BasicBlock::new(Terminator::Return(Value::Register(
                RegisterId(0),
            )))],
            exported: true,
            owner: None,
            decorators: Vec::new(),
            deferring: Vec::new(),
            computed_defaults: Vec::new(),
            defaults_held_by: DefaultsHeldBy::Twin,
            defaults_are_markers: false,
            binding: Binding::Instance,
            coroutine_body: None,
            doc: None,
            takes_a_weak_reference: false,
            weak_referents: Vec::new(),
            nested: None,
        }
    }

    /// an unboxed edition is a second `Function` under a mangled name, carrying the
    /// decorators of the function it is an edition of. the namespace never binds that
    /// name, so a decorator applied to it at init would raise `NameError` and take the
    /// whole import with it
    #[test]
    fn a_definition_the_namespace_does_not_bind_is_not_decorated_at_init() {
        let mut module = ModuleIr::new("m");
        let mut exported = function();
        exported.decorators = vec![Decorator::name("mark")];
        let mut edition = exported.clone();
        edition.name = "add$arr0l".to_string();
        edition.exported = false;
        module.functions = vec![exported, edition];
        let named: Vec<&str> = module
            .decorated_at_init()
            .map(|decoration| decoration.name)
            .collect();
        assert_eq!(named, ["add"]);
    }

    #[test]
    fn symbols_are_c_identifiers() {
        let f = function();
        assert_eq!(f.native_symbol("pkg.mod"), "by_10pkgZ2e_mod_3add");
        assert_eq!(f.wrapper_symbol("pkg.mod"), "byw_10pkgZ2e_mod_3add");
    }

    /// a function whose name spells a class's and a method's with `_` between is not that
    /// method, and the two once shared every symbol and failed the build
    #[test]
    fn a_method_and_a_function_spelled_alike_have_their_own_symbols() {
        let mut spelled_alike = function();
        spelled_alike.name = "A_b".to_string();
        let mut method = function();
        method.name = "b".to_string();
        method.owner = Some("A".to_string());
        for symbol in [
            Function::native_symbol,
            Function::wrapper_symbol,
            Function::interpreted_symbol,
        ] {
            assert_ne!(symbol(&spelled_alike, "m"), symbol(&method, "m"));
        }
    }

    #[test]
    fn the_init_symbol_uses_only_the_last_component() {
        // cpython looks up PyInit_<last component of the spec name>
        let module = ModuleIr::new("pkg.sub.mod");
        assert_eq!(module.init_symbol(), "PyInit_mod");
        assert_eq!(ModuleIr::new("mod").init_symbol(), "PyInit_mod");
    }

    /// each of these was read off the `ImportError` cpython raises for an extension without
    /// the function it looks up, or off its `importdl.c`
    #[test]
    fn the_init_symbol_is_the_one_cpython_derives_from_the_name() {
        for (name, symbol) in [
            ("pkg.0001_initial", Some("PyInit_0001_initial")),
            ("a-b", Some("PyInit_a_b")),
            ("my-app.x", Some("PyInit_x")),
            ("naïve", Some("PyInitU_nave_6pa")),
            ("٣x", Some("PyInitU_x_eqc")),
            ("a b", None),
            ("é b", None),
        ] {
            assert_eq!(
                ModuleName::new(name).init_symbol().as_deref(),
                symbol,
                "{name}"
            );
        }
    }

    /// a package's file is called `__init__`, but cpython still derives the init
    /// symbol from the last component of the name it is imported under — so the
    /// symbol and the file name disagree, and only for a package
    #[test]
    fn a_packages_init_symbol_is_named_after_the_package_not_its_file() {
        let module = ModuleIr::new(ModuleName::package("pkg.sub"));
        assert_eq!(module.init_symbol(), "PyInit_sub");
        assert_eq!(
            module.name.relative_path(".so"),
            Path::new("pkg/sub/__init__.so")
        );
    }

    /// the two halves a module name has to keep apart: what python imports the
    /// module as, and the shorter name cpython's loader uses
    #[test]
    fn a_module_name_keeps_its_dotted_form_and_its_last_component() {
        let name = ModuleName::new("pkg.sub.mod");
        assert_eq!(name.dotted(), "pkg.sub.mod");
        assert_eq!(name.last_component(), "mod");

        // a top-level module is the same string twice, which is why the two were
        // conflated for so long
        let alone = ModuleName::new("mod");
        assert_eq!(alone.dotted(), "mod");
        assert_eq!(alone.last_component(), "mod");
    }

    /// the artefact tree is the module tree: a name is only importable back from
    /// the path its dots spell out
    #[test]
    fn a_module_name_spells_out_the_path_its_artefact_is_written_to() {
        assert_eq!(
            ModuleName::new("pkg.sub.mod").relative_path(".c"),
            Path::new("pkg/sub/mod.c")
        );
        assert_eq!(
            ModuleName::package("pkg.sub").relative_path(".c"),
            Path::new("pkg/sub/__init__.c")
        );
        assert_eq!(
            ModuleName::new("mod").relative_path(".c"),
            Path::new("mod.c")
        );
        assert_eq!(
            ModuleName::package("pkg").relative_path(".cpython-313-darwin.so"),
            Path::new("pkg/__init__.cpython-313-darwin.so")
        );
    }

    /// two members of one package can share a last component, and a flat output
    /// directory would give them the same file — this is the collision the tree
    /// layout removes
    #[test]
    fn two_package_members_sharing_a_last_component_take_different_paths() {
        assert_ne!(
            ModuleName::new("pkg.dup").relative_path(".so"),
            ModuleName::new("pkg.sub.dup").relative_path(".so")
        );
    }

    #[test]
    fn params_are_the_leading_registers() {
        let f = function();
        assert_eq!(f.params().len(), 2);
        assert_eq!(f.params()[1].name.as_deref(), Some("b"));
    }

    #[test]
    fn value_type_reads_registers_and_immediates() {
        let f = function();
        assert_eq!(
            f.value_type(&Value::Register(RegisterId(1))),
            Some(RType::INT)
        );
        assert_eq!(f.value_type(&Value::Float(1.0)), Some(RType::FLOAT));
        // an out-of-range register has no type rather than panicking
        assert_eq!(f.value_type(&Value::Register(RegisterId(9))), None);
    }

    #[test]
    fn out_of_range_lookups_return_none() {
        let f = function();
        assert!(f.register(RegisterId(9)).is_none());
        assert!(f.block(BlockId(9)).is_none());
        assert!(f.block(Function::entry()).is_some());
    }

    #[test]
    fn only_the_fallible_convention_can_fail() {
        assert!(CallConvention::Native.can_fail());
        assert!(!CallConvention::NativeInfallible.can_fail());
    }

    /// every pair here was read off cpython, by compiling a `def` whose body is the
    /// literal on the left and printing the `__doc__` it produced. 3.13, 3.14 and 3.15
    /// all answer the right-hand side; 3.12 answers the left-hand side unchanged, which
    /// is the whole reason both spellings are carried
    #[test]
    fn a_docstring_is_cleaned_the_way_python_cleans_one() {
        for (raw, cleaned) in [
            ("plain", "plain"),
            ("", ""),
            ("   ", ""),
            ("\n", "\n"),
            ("one\n", "one\n"),
            // tabs go to eight-column stops, counted from the start of the line
            ("a\tb", "a       b"),
            ("\ttabfirst", "tabfirst"),
            // the first line loses every leading space, the rest lose what they share
            (
                "  leading spaces on first line\n    second",
                "leading spaces on first line\nsecond",
            ),
            ("first\n    second\n    third", "first\nsecond\nthird"),
            ("first\n  two\n      six\n", "first\ntwo\n    six\n"),
            (
                "first\nnomargin\n    indented",
                "first\nnomargin\n    indented",
            ),
            // a line of nothing but spaces says nothing about the shared indentation,
            // and is emptied rather than counted
            ("first\n\n    second", "first\n\nsecond"),
            ("first\n   \n    second", "first\n\nsecond"),
            (
                "\n    leading newline\n    more\n    ",
                "\nleading newline\nmore\n",
            ),
            // the tab expansion happens first, so a tab-indented line has eight spaces
            // to compare against a space-indented one
            ("first\n\tsecond\n\tthird", "first\nsecond\nthird"),
            (
                "first\n    second\n\ttab-indented",
                "first\nsecond\n    tab-indented",
            ),
            // trailing spaces are nobody's indentation and stay
            (
                "trailing spaces   \n    second   ",
                "trailing spaces   \nsecond   ",
            ),
            // lines are separated by `\n` alone, so a `\r` is content the line before
            // it keeps — it only resets the column the tabs are counted in
            ("first\r\n    second", "first\r\nsecond"),
            // only an ascii space is indentation
            (
                "first\n \u{a0} nbsp indent\n  plain",
                "first\n\u{a0} nbsp indent\n plain",
            ),
        ] {
            assert_eq!(cleaned_doc(raw), cleaned, "cleaning {raw:?}");
        }
    }
}

#[cfg(test)]
mod line_table_tests {
    use super::LineTable;

    #[test]
    fn an_offset_maps_to_its_one_based_line() {
        let source = "a
bb

ccc";
        let table = LineTable::new("m.by", source);
        assert_eq!(table.line(0), 1);
        assert_eq!(table.line(2), 2);
        // the blank line, and the line after it
        assert_eq!(table.line(5), 3);
        assert_eq!(table.line(6), 4);
        // one past the end still answers, rather than panicking
        assert_eq!(table.line(u32::try_from(source.len()).unwrap_or(0)), 4);
    }

    #[test]
    fn a_source_with_no_newline_is_one_line() {
        let table = LineTable::new("m.by", "just this");
        assert_eq!(table.line(0), 1);
        assert_eq!(table.line(8), 1);
    }

    #[test]
    fn an_empty_source_still_answers() {
        let table = LineTable::new("m.by", "");
        assert_eq!(table.line(0), 1);
    }
}
