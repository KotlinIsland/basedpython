//! a builder for well-formed functions
//!
//! the builder exists so that constructing BIR does not require getting index
//! bookkeeping right by hand. it hands out typed [`RegisterId`]s and [`BlockId`]s
//! and refuses to finish a block twice, which removes the two mistakes that would
//! otherwise account for most verifier failures.

use crate::function::{BasicBlock, CallConvention, Decorator, Function, RegisterDecl};
use crate::ops::{BlockId, Op, Position, RegisterId, Terminator, Value};
use crate::rtype::RType;

/// builds one function
#[expect(
    clippy::struct_excessive_bools,
    reason = "the lint guards against confusable positional arguments, and every one of \
              these is written by name"
)]
pub struct FunctionBuilder {
    name: String,
    frame_name: String,
    param_count: usize,
    ret: RType,
    convention: CallConvention,
    exported: bool,
    owner: Option<String>,
    decorators: Vec<Decorator>,
    registers: Vec<RegisterDecl>,
    /// `None` until the block is sealed with a terminator
    blocks: Vec<Option<BasicBlock>>,
    pending: Vec<Vec<Op>>,
    current: BlockId,
    /// where a failing operation in a block sealed from now on should jump
    error_target: Option<BlockId>,
    /// the definition's own `.by` span
    range: Option<(u32, u32)>,
    /// the default for each parameter, `None` where it has none
    defaults: Vec<Option<Value>>,
    vararg: bool,
    kwarg: bool,
    deferring: Vec<usize>,
    computed_defaults: Vec<usize>,
    defaults_held_by: crate::function::DefaultsHeldBy,
    defaults_are_markers: bool,
    posonly: usize,
    kwonly: usize,
    /// per-block `.by` spans, parallel to `blocks`
    block_ranges: Vec<Option<(u32, u32)>>,
    doc: Option<String>,
    takes_a_weak_reference: bool,
    weak_referents: Vec<String>,
    /// where the ops pushed from here on were written: the byte offset, and the line the
    /// frontend worked out for it
    location: Option<(u32, u32)>,
    /// whether the ops pushed from here on run as a drained generator expression's body —
    /// see [`Op::Line`]
    generator_expression: bool,
    /// per block, where its first op was written
    block_positions: Vec<Option<Position>>,
    /// per block, the line of the last position recorded in it, and whether that was in
    /// a generator expression
    block_lines: Vec<Option<(u32, bool)>>,
}

impl FunctionBuilder {
    /// start a function. the entry block is created and made current
    pub fn new(name: impl Into<String>, ret: RType) -> Self {
        let name = name.into();
        Self {
            frame_name: name.clone(),
            name,
            param_count: 0,
            ret,
            convention: CallConvention::Native,
            exported: true,
            owner: None,
            decorators: Vec::new(),
            registers: Vec::new(),
            blocks: vec![None],
            pending: vec![Vec::new()],
            current: BlockId(0),
            error_target: None,
            range: None,
            defaults: Vec::new(),
            vararg: false,
            kwarg: false,
            deferring: Vec::new(),
            computed_defaults: Vec::new(),
            defaults_held_by: crate::function::DefaultsHeldBy::Twin,
            defaults_are_markers: false,
            posonly: 0,
            kwonly: 0,
            block_ranges: vec![None],
            doc: None,
            takes_a_weak_reference: false,
            weak_referents: Vec::new(),
            location: None,
            generator_expression: false,
            block_positions: vec![None],
            block_lines: vec![None],
        }
    }

    /// the name python gives the frame the body runs in — see [`Function::frame_name`]
    pub fn frame_name(&mut self, name: impl Into<String>) {
        self.frame_name = name.into();
    }

    /// say that the ops pushed from here on were written at `offset`, on `line`, and
    /// hand back the location this replaces so the caller can put it back
    ///
    /// the first op pushed into a block records it as the block's position, and an
    /// [`Op::Line`] is written ahead of a later op wherever that op's line differs from
    /// the last one its block recorded, so a run of ops from one line carries nothing
    /// however many expressions it was lowered from
    pub fn locate(&mut self, offset: u32, line: u32) -> Option<(u32, u32)> {
        self.location.replace((offset, line))
    }

    /// where the ops pushed from here on were written, as [`Self::locate`] last said
    pub fn location(&self) -> Option<(u32, u32)> {
        self.location
    }

    /// say whether the ops pushed from here on run as the body of a generator expression
    /// drained in this frame, handing back what this replaces
    pub fn in_generator_expression(&mut self, inside: bool) -> bool {
        std::mem::replace(&mut self.generator_expression, inside)
    }

    /// put back a location [`Self::locate`] handed out
    pub fn relocate(&mut self, location: Option<(u32, u32)>) {
        self.location = location;
    }

    /// record that the body takes a weak reference of a value it did not make itself —
    /// see [`Function::takes_a_weak_reference`]
    pub fn takes_a_weak_reference(&mut self) -> &mut Self {
        self.takes_a_weak_reference = true;
        self
    }

    /// record that the body takes a weak reference of an instance of `class` — see
    /// [`Function::weak_referents`]
    pub fn weakly_references(&mut self, class: &str) -> &mut Self {
        if !self.weak_referents.iter().any(|held| held == class) {
            self.weak_referents.push(class.to_string());
        }
        self
    }

    pub fn convention(&mut self, convention: CallConvention) -> &mut Self {
        self.convention = convention;
        self
    }

    pub fn exported(&mut self, exported: bool) -> &mut Self {
        self.exported = exported;
        self
    }

    /// decorators to apply at module init, outermost first
    pub fn decorators(&mut self, decorators: Vec<Decorator>) -> &mut Self {
        self.decorators = decorators;
        self
    }

    /// the docstring the definition opens with, where it has one
    ///
    /// must hold no NUL, which is the frontend's to establish — see [`Function::doc`]
    pub fn doc(&mut self, doc: Option<String>) -> &mut Self {
        self.doc = doc;
        self
    }

    /// declare a parameter. every parameter must be added before any local, since
    /// parameters are the leading registers
    pub fn param(&mut self, name: impl Into<String>, ty: RType) -> RegisterId {
        debug_assert_eq!(
            self.param_count,
            self.registers.len(),
            "parameters must be declared before locals"
        );
        self.param_count += 1;
        self.declare(Some(name.into()), ty)
    }

    /// declare a named local
    pub fn local(&mut self, name: impl Into<String>, ty: RType) -> RegisterId {
        self.declare(Some(name.into()), ty)
    }

    /// declare an unnamed temporary
    pub fn temp(&mut self, ty: RType) -> RegisterId {
        self.declare(None, ty)
    }

    fn declare(&mut self, name: Option<String>, ty: RType) -> RegisterId {
        let id = RegisterId(self.registers.len());
        self.registers.push(RegisterDecl {
            name,
            ty,
            borrowed: false,
            may_be_unassigned: false,
        });
        id
    }

    /// the type a register was declared with
    pub fn register_type(&self, id: RegisterId) -> Option<&RType> {
        self.registers.get(id.index()).map(|decl| &decl.ty)
    }

    /// reserve a block to be filled in later
    pub fn new_block(&mut self) -> BlockId {
        let id = BlockId(self.blocks.len());
        self.blocks.push(None);
        self.pending.push(Vec::new());
        self.block_ranges.push(None);
        self.block_positions.push(None);
        self.block_lines.push(None);
        id
    }

    /// make `block` current, so subsequent ops append to it
    pub fn switch_to(&mut self, block: BlockId) {
        self.current = block;
    }

    /// record where the definition came from, for `#line`
    pub fn at(&mut self, range: (u32, u32)) {
        self.range = Some(range);
    }

    /// the defaults, one entry per parameter
    pub fn defaults(&mut self, defaults: Vec<Option<Value>>) {
        self.defaults = defaults;
    }

    /// whether the trailing parameters are `*args` and `**kwargs`
    pub fn variadic(&mut self, vararg: bool, kwarg: bool) {
        self.vararg = vararg;
        self.kwarg = kwarg;
    }

    /// which parameters the boundary can only sometimes establish
    ///
    /// see [`Function::deferring`]
    pub fn deferring(&mut self, deferring: Vec<usize>) {
        self.deferring = deferring;
    }

    /// which parameters have a default only the interpreted definition holds
    ///
    /// see [`Function::computed_defaults`]
    pub fn computed_defaults(&mut self, computed: Vec<usize>) {
        self.computed_defaults = computed;
    }

    /// that the interpreted definition holds basedpython's markers for those defaults
    ///
    /// see [`Function::defaults_are_markers`]
    pub fn defaults_are_markers(&mut self, markers: bool) {
        self.defaults_are_markers = markers;
    }

    /// that those defaults are held by the receiver rather than by an interpreted twin
    ///
    /// see [`crate::function::DefaultsHeldBy::Receiver`]
    pub fn defaults_held_by_the_receiver(&mut self) {
        self.defaults_held_by = crate::function::DefaultsHeldBy::Receiver;
    }

    /// how many named parameters are positional-only, and how many keyword-only
    pub fn binding_kinds(&mut self, posonly: usize, kwonly: usize) {
        self.posonly = posonly;
        self.kwonly = kwonly;
    }

    /// record where the *current block's* code came from
    ///
    /// the first statement lowered into a block wins: a block is a run of
    /// straight-line code, and pointing at where it starts is what a `#line` is for
    pub fn block_at(&mut self, range: (u32, u32)) {
        if let Some(slot) = self.block_ranges.get_mut(self.current.index())
            && slot.is_none()
        {
            *slot = Some(range);
        }
    }

    pub fn current_block(&self) -> BlockId {
        self.current
    }

    /// whether the current block already has a terminator, which is how a builder
    /// caller knows a `return` made the rest of a statement list dead
    pub fn is_sealed(&self, block: BlockId) -> bool {
        self.blocks.get(block.index()).is_some_and(Option::is_some)
    }

    /// append an operation to the current block. ops added after the block is
    /// sealed are dropped, which is what makes emitting dead code harmless
    pub fn push(&mut self, op: Op) {
        if self.is_sealed(self.current) {
            return;
        }
        // a copy of a temporary or of an immediate cannot fail — only a named local can be
        // read unbound — and it is where a value computed on one line is stored by a
        // statement written on another. it takes no position of its own, so the value and
        // the store stay next to each other for the passes that fold the two into one
        let cannot_fail = matches!(
            &op,
            Op::Assign { src, .. }
                if !matches!(src, Value::Register(id)
                    if self.registers.get(id.index()).is_none_or(|decl| decl.name.is_some()))
        );
        if !cannot_fail
            && let Some((offset, line)) = self.location
            && let Some(last) = self.block_lines.get_mut(self.current.index())
            && *last != Some((line, self.generator_expression))
        {
            let position = Position {
                offset,
                generator_expression: self.generator_expression,
            };
            if last.is_none() {
                if let Some(slot) = self.block_positions.get_mut(self.current.index()) {
                    *slot = Some(position);
                }
            } else if let Some(ops) = self.pending.get_mut(self.current.index()) {
                ops.push(Op::Line { position });
            }
            *last = Some((line, self.generator_expression));
        }
        if let Some(ops) = self.pending.get_mut(self.current.index()) {
            ops.push(op);
        }
    }

    /// take back a narrowing that has only just been emitted, handing over what it
    /// was narrowing *from*
    ///
    /// a reader that only wants the object can use the source directly, because an
    /// [`Op::Unbox`] to an instance leaves both registers holding the same pointer.
    /// what it cannot do is leave the check unemitted — a value that is not of the
    /// narrowed class has to meet the same `TypeError` it met before — so the op
    /// comes back paired with its source, and the caller owes it a home on some path
    /// the receiver still reaches.
    ///
    /// two conditions make that safe to offer. the narrowing has to be the **last**
    /// op, which is what proves the two registers still hold the same value: nothing
    /// has run in between that could have written either. and its destination has to
    /// be **unnamed**, because the check lands on a path the value may not take — a
    /// named local written on one path alone is a register read before it is set
    pub fn take_last_narrowing(&mut self, dest: RegisterId) -> Option<(Op, Value)> {
        if self.is_sealed(self.current) {
            return None;
        }
        if self.registers.get(dest.index())?.name.is_some() {
            return None;
        }
        let ops = self.pending.get_mut(self.current.index())?;
        let source = match ops.last() {
            Some(Op::Unbox {
                dest: written,
                src,
                to: RType::Instance { .. },
                ..
            }) if *written == dest => src.clone(),
            _ => return None,
        };
        ops.pop().map(|op| (op, source))
    }

    /// the one operation that writes `dest`, or `None` where none does, or more than one,
    /// or a terminator does
    pub fn sole_writer_mut(&mut self, dest: RegisterId) -> Option<&mut Op> {
        if self
            .blocks
            .iter()
            .flatten()
            .any(|block| block.terminator.dest() == Some(dest))
        {
            return None;
        }
        let mut writers = self
            .blocks
            .iter_mut()
            .flatten()
            .flat_map(|block| block.ops.iter_mut())
            .chain(self.pending.iter_mut().flatten())
            .filter(|op| op.dest() == Some(dest));
        let writer = writers.next()?;
        writers.next().is_none().then_some(writer)
    }

    /// finish the current block. the first terminator wins, so a `return` inside
    /// an `if` arm is not overwritten by the arm's implicit jump
    pub fn terminate(&mut self, terminator: Terminator) {
        if self.is_sealed(self.current) {
            return;
        }
        let ops = self
            .pending
            .get_mut(self.current.index())
            .map(std::mem::take)
            .unwrap_or_default();
        if let Some(slot) = self.blocks.get_mut(self.current.index()) {
            *slot = Some(BasicBlock {
                range: None,
                position: None,
                ops,
                terminator,
                owned_at_exit: None,
                error_target: self.error_target,
            });
        }
    }

    /// route a failing operation to `target` instead of the function's error exit
    ///
    /// returns the previous target, so a caller can restore it
    pub fn set_error_target(&mut self, target: Option<BlockId>) -> Option<BlockId> {
        std::mem::replace(&mut self.error_target, target)
    }

    /// convenience: emit `dest = value`
    pub fn assign(&mut self, dest: RegisterId, src: Value) {
        self.push(Op::Assign { dest, src });
    }

    /// finish the function. any block left without a terminator is closed as
    /// unreachable rather than dropped, so block indices stay stable
    pub fn finish(self) -> Function {
        let blocks = self
            .blocks
            .into_iter()
            .zip(self.pending)
            .zip(self.block_ranges)
            .zip(self.block_positions)
            .map(|(((block, ops), range), position)| {
                let mut block = block.unwrap_or(BasicBlock {
                    ops,
                    terminator: Terminator::Unreachable,
                    owned_at_exit: None,
                    error_target: None,
                    range: None,
                    position: None,
                });
                block.range = range;
                block.position = position;
                block
            })
            .collect();
        Function {
            posonly: self.posonly,
            kwonly: self.kwonly,
            name: self.name,
            frame_name: self.frame_name,
            param_count: self.param_count,
            ret: self.ret,
            convention: self.convention,
            registers: self.registers,
            blocks,
            exported: self.exported,
            owner: self.owner,
            decorators: self.decorators,
            defaults: self.defaults,
            vararg: self.vararg,
            kwarg: self.kwarg,
            range: self.range,
            deferring: self.deferring,
            computed_defaults: self.computed_defaults,
            defaults_held_by: self.defaults_held_by,
            defaults_are_markers: self.defaults_are_markers,
            binding: crate::function::Binding::Instance,
            coroutine_body: None,
            doc: self.doc,
            takes_a_weak_reference: self.takes_a_weak_reference,
            weak_referents: self.weak_referents,
            nested: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{BinOp, Mutation};
    use crate::verify::verify;

    #[test]
    fn a_built_function_verifies() {
        let mut builder = FunctionBuilder::new("add", RType::INT);
        let a = builder.param("a", RType::INT);
        let b = builder.param("b", RType::INT);
        let sum = builder.temp(RType::INT);
        builder.push(Op::IntBinary {
            dest: sum,
            op: BinOp::Add,
            lhs: Value::Register(a),
            rhs: Value::Register(b),
            mutation: Mutation::Fresh,
        });
        builder.terminate(Terminator::Return(Value::Register(sum)));
        assert_eq!(verify(&builder.finish()), Ok(()));
    }

    #[test]
    fn the_first_terminator_wins() {
        let mut builder = FunctionBuilder::new("f", RType::INT);
        builder.terminate(Terminator::Return(Value::Int(1)));
        builder.terminate(Terminator::Return(Value::Int(2)));
        let function = builder.finish();
        assert_eq!(
            function.blocks[0].terminator,
            Terminator::Return(Value::Int(1))
        );
    }

    #[test]
    fn ops_after_a_terminator_are_dropped() {
        let mut builder = FunctionBuilder::new("f", RType::INT);
        let dead = builder.temp(RType::INT);
        builder.terminate(Terminator::Return(Value::Int(1)));
        builder.assign(dead, Value::Int(7));
        let function = builder.finish();
        assert!(function.blocks[0].ops.is_empty());
    }

    #[test]
    fn an_unterminated_block_becomes_unreachable_and_keeps_its_index() {
        let mut builder = FunctionBuilder::new("f", RType::INT);
        let orphan = builder.new_block();
        builder.terminate(Terminator::Return(Value::Int(1)));
        let function = builder.finish();
        assert_eq!(function.blocks.len(), 2);
        assert_eq!(orphan, BlockId(1));
        assert_eq!(function.blocks[1].terminator, Terminator::Unreachable);
        assert_eq!(verify(&function), Ok(()));
    }

    #[test]
    fn blocks_can_be_filled_out_of_order() {
        let mut builder = FunctionBuilder::new("pick", RType::INT);
        let c = builder.param("c", RType::BIT);
        let then_block = builder.new_block();
        let else_block = builder.new_block();
        builder.terminate(Terminator::Branch {
            cond: Value::Register(c),
            then_block,
            else_block,
        });
        // fill the second target first
        builder.switch_to(else_block);
        builder.terminate(Terminator::Return(Value::Int(0)));
        builder.switch_to(then_block);
        builder.terminate(Terminator::Return(Value::Int(1)));
        assert_eq!(verify(&builder.finish()), Ok(()));
    }

    #[test]
    fn register_types_are_readable_back() {
        let mut builder = FunctionBuilder::new("f", RType::INT);
        let a = builder.param("a", RType::FLOAT);
        assert_eq!(builder.register_type(a), Some(&RType::FLOAT));
        assert_eq!(builder.register_type(RegisterId(9)), None);
    }
}
