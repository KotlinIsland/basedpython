//! letting a loop's target be its counter where nothing can tell the two apart
//!
//! a loop over `range` counts in a register of its own and binds its target to a copy of
//! it as the body is entered, because the two part company as soon as the body writes the
//! target or the program reads it after the last step:
//!
//! ```python
//! for i in range(4):
//!     out.append(i)
//!     i += 1          # the next item is still the range's
//! ```
//!
//! most loops do neither, and then the copy is a register, a store, and a second value
//! every pass over the loop has to follow. where no write of the one is made while the
//! value of the other is still to be read, the two are one register.

use std::collections::{BTreeSet, HashSet};

use by_ir::function::{Function, ModuleIr};
use by_ir::ops::{Op, RegisterId, Value};

use crate::liveness::{error_live, live_in, live_out, read_registers};

pub(crate) fn run(module: &mut ModuleIr) {
    for function in module.all_functions_mut() {
        merge_targets(function);
    }
}

fn merge_targets(function: &mut Function) {
    let bindings = bindings(function);
    if bindings.is_empty() {
        return;
    }
    let mut live = live_in(function, &read_registers);
    for (counter, target) in bindings {
        if interfere(function, &live, counter, target) {
            continue;
        }
        replace(function, counter, target);
        // the one register now holds whichever of the two was still to be read
        for block in &mut live {
            if block.remove(&counter) {
                block.insert(target);
            }
        }
    }
}

/// each loop's counter, with the target bound to it
///
/// a counter is a temporary stepped in place, and nothing but a counting loop makes one
fn bindings(function: &Function) -> Vec<(RegisterId, RegisterId)> {
    let temporary = |id: RegisterId| {
        id.index() >= function.param_count
            && function
                .register(id)
                .is_some_and(|decl| decl.name.is_none())
    };
    let ops = || function.blocks.iter().flat_map(|block| &block.ops);
    let counters: BTreeSet<RegisterId> = ops()
        .filter_map(|op| match op {
            Op::IntBinary {
                dest,
                lhs: Value::Register(stepped),
                ..
            } if dest == stepped && temporary(*dest) => Some(*dest),
            _ => None,
        })
        .collect();
    ops()
        .filter_map(|op| match op {
            Op::Assign {
                dest,
                src: Value::Register(counter),
            } if counters.contains(counter)
                && !temporary(*dest)
                && function.value_type(&Value::Register(*dest))
                    == function.value_type(&Value::Register(*counter)) =>
            {
                Some((*counter, *dest))
            }
            _ => None,
        })
        .collect()
}

/// whether some write of one of the two is made while the other is still to be read
///
/// the write that copies the counter into the target leaves the two holding one value, so
/// it is not such a write
fn interfere(
    function: &Function,
    live: &[HashSet<RegisterId>],
    counter: RegisterId,
    target: RegisterId,
) -> bool {
    function.blocks.iter().any(|block| {
        if block
            .terminator
            .dest()
            .is_some_and(|dest| dest == counter || dest == target)
        {
            return true;
        }
        let error_live = error_live(block, live);
        let mut after = live_out(block, live);
        block.ops.iter().rev().any(|op| {
            after.extend(error_live.iter().copied());
            let written = op.dest().into_iter().chain(op.unbinds());
            let clobbers = written.into_iter().any(|written| {
                let other = match written {
                    _ if written == counter => target,
                    _ if written == target => counter,
                    _ => return false,
                };
                after.contains(&other) && !copies(op, counter, target)
            });
            if let Some(dest) = op.dest() {
                after.remove(&dest);
            }
            after.extend(read_registers(op));
            clobbers
        })
    })
}

/// whether `op` copies `counter` into `target`
fn copies(op: &Op, counter: RegisterId, target: RegisterId) -> bool {
    matches!(op, Op::Assign { dest, src: Value::Register(src) } if *dest == target && *src == counter)
}

/// make `target` the register `counter` was
fn replace(function: &mut Function, counter: RegisterId, target: RegisterId) {
    for block in &mut function.blocks {
        block.ops.retain(|op| !copies(op, counter, target));
        for op in &mut block.ops {
            if let Some(dest) = op.dest_mut()
                && *dest == counter
            {
                *dest = target;
            }
            for operand in op.operands_mut() {
                if *operand == Value::Register(counter) {
                    *operand = Value::Register(target);
                }
            }
        }
        for operand in block.terminator.operands_mut() {
            if *operand == Value::Register(counter) {
                *operand = Value::Register(target);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use by_ir::builder::FunctionBuilder;
    use by_ir::function::{Function, ModuleIr};
    use by_ir::ops::{BinOp, CmpOp, Mutation, Op, RegisterId, Terminator, Value};
    use by_ir::print::print_function;
    use by_ir::rtype::RType;

    /// `for i in range(n): <body>`, then `return <after>`, once the pass has run
    fn counted(
        body: impl FnOnce(&mut FunctionBuilder, RegisterId),
        after: impl FnOnce(RegisterId, RegisterId) -> RegisterId,
    ) -> (Function, RegisterId) {
        let mut builder = FunctionBuilder::new("f", RType::INT);
        let n = builder.param("n", RType::INT);
        let target = builder.local("i", RType::INT);
        let counter = builder.temp(RType::INT);
        let more = builder.temp(RType::BIT);
        let [header, inside, exit] = [(); 3].map(|()| builder.new_block());
        builder.assign(counter, Value::Int(0));
        builder.terminate(Terminator::Goto(header));
        builder.switch_to(header);
        builder.push(Op::IntCompare {
            dest: more,
            op: CmpOp::Lt,
            lhs: Value::Register(counter),
            rhs: Value::Register(n),
        });
        builder.terminate(Terminator::Branch {
            cond: Value::Register(more),
            then_block: inside,
            else_block: exit,
        });
        builder.switch_to(inside);
        builder.assign(target, Value::Register(counter));
        body(&mut builder, target);
        builder.push(Op::IntBinary {
            dest: counter,
            op: BinOp::Add,
            lhs: Value::Register(counter),
            rhs: Value::Int(1),
            mutation: Mutation::Fresh,
        });
        builder.terminate(Terminator::Goto(header));
        builder.switch_to(exit);
        builder.terminate(Terminator::Return(Value::Register(after(n, target))));
        let mut module = ModuleIr::new("app");
        module.functions.push(builder.finish());
        super::run(&mut module);
        (module.functions.remove(0), counter)
    }

    fn uses(function: &Function, register: RegisterId) -> bool {
        function.blocks.iter().any(|block| {
            block.ops.iter().any(|op| {
                op.dest() == Some(register) || op.operands().contains(&&Value::Register(register))
            })
        })
    }

    #[test]
    fn a_target_only_the_body_reads_is_the_counter() {
        let (function, counter) = counted(|_, _| {}, |n, _| n);
        let text = print_function(&function);
        assert!(!uses(&function, counter), "{text}");
        assert!(text.contains("i = i + 1"), "{text}");
    }

    #[test]
    fn a_target_the_body_writes_is_not_the_counter() {
        let (function, counter) = counted(
            |builder, target| builder.assign(target, Value::Int(7)),
            |n, _| n,
        );
        assert!(uses(&function, counter), "{}", print_function(&function));
    }

    #[test]
    fn a_target_the_body_deletes_is_not_the_counter() {
        let (function, counter) = counted(
            |builder, target| builder.push(Op::DeleteLocal { dest: target }),
            |n, _| n,
        );
        assert!(uses(&function, counter), "{}", print_function(&function));
    }

    #[test]
    fn a_target_read_after_the_loop_is_not_the_counter() {
        // the counter leaves the loop one step past the last item
        let (function, counter) = counted(|_, _| {}, |_, target| target);
        assert!(uses(&function, counter), "{}", print_function(&function));
    }
}
