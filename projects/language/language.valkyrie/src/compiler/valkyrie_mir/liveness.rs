//! Live SSA values before instructions and terminators in validated MIR.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use compiler_types::semantic_ids::MirValueId;

use super::{ValkyrieMirBlock, ValkyrieMirBlockId, ValkyrieMirFunction, ValkyrieMirInstruction};

type LiveSet = BTreeSet<MirValueId>;

/// The point before a reachable MIR instruction or terminator executes.
pub enum MirLivePoint<'a> {
    /// Before any inputs are read or results written.
    Instruction(&'a ValkyrieMirInstruction),
    /// Before a control transfer and its operand reads.
    Terminator,
}

/// Visit live values only at points selected by the consumer of validated MIR.
///
/// The target selects its own safepoints and maps these value identities to
/// physical locations. This analysis says nothing about representation, roots,
/// or the lifetime of an owner behind an interior pointer.
pub fn visit_live_values(
    function: &ValkyrieMirFunction,
    mut selected: impl FnMut(ValkyrieMirBlockId, &MirLivePoint<'_>) -> bool,
    mut visit: impl FnMut(ValkyrieMirBlockId, MirLivePoint<'_>, &BTreeSet<MirValueId>),
) {
    let mut pending = vec![function.entry];
    let mut order = Vec::new();
    let mut predecessors = BTreeMap::<_, Vec<_>>::new();
    let mut reachable = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if !reachable.insert(id) {
            continue;
        }
        order.push(id);
        function.blocks[&id].terminator.visit_successors(|target| {
            predecessors.entry(target).or_default().push(id);
            pending.push(target);
        });
    }

    // Each entry set excludes the block's own parameters: they are defined
    // by the incoming edge (or by the caller for the entry block). A Jump's
    // arguments are reads at that terminator, even for unused parameters.
    let mut live_in: BTreeMap<_, _> = order.iter().map(|id| (*id, LiveSet::new())).collect();
    let mut work: VecDeque<_> = order.iter().rev().copied().collect();
    let mut queued = reachable;
    while let Some(id) = work.pop_front() {
        queued.remove(&id);
        let block = &function.blocks[&id];
        let mut live = live_at_terminator(block, &live_in);
        for instruction in block.instructions.iter().rev() {
            transfer(instruction, &mut live);
        }
        for (parameter, _) in &block.parameters {
            live.remove(parameter);
        }
        if live != live_in[&id] {
            live_in.insert(id, live);
            for predecessor in predecessors.get(&id).into_iter().flatten() {
                if queued.insert(*predecessor) {
                    work.push_back(*predecessor);
                }
            }
        }
    }

    for id in order {
        let block = &function.blocks[&id];
        let mut live = live_at_terminator(block, &live_in);
        let point = MirLivePoint::Terminator;
        if selected(id, &point) {
            visit(id, point, &live);
        }
        for instruction in block.instructions.iter().rev() {
            transfer(instruction, &mut live);
            let point = MirLivePoint::Instruction(instruction);
            if selected(id, &point) {
                visit(id, point, &live);
            }
        }
    }
}

fn live_at_terminator(block: &ValkyrieMirBlock, live_in: &BTreeMap<ValkyrieMirBlockId, LiveSet>) -> LiveSet {
    let mut live = LiveSet::new();
    block.terminator.visit_successors(|target| live.extend(live_in[&target].iter().copied()));
    block.terminator.visit_inputs(|value| {
        live.insert(value);
    });
    live
}

fn transfer(instruction: &ValkyrieMirInstruction, live: &mut LiveSet) {
    for value in &instruction.results {
        live.remove(value);
    }
    instruction.operation.visit_inputs(|value| {
        live.insert(value);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::valkyrie_mir::{ValkyrieMirCallee, ValkyrieMirEffectKind, ValkyrieMirOperation, ValkyrieMirTerminator};
    use compiler_types::{
        TypeId,
        semantic_ids::{InstructionId, ItemInstanceId},
    };

    #[test]
    fn loop_carries_only_live_values_across_calls() {
        use ValkyrieMirOperation as Op;
        use ValkyrieMirTerminator as End;
        let [entry, header, body, exit, unreachable] = [0, 1, 2, 3, 4].map(ValkyrieMirBlockId);
        let [initial, keep, callee, carried, condition, next, result] = [0, 1, 2, 3, 4, 5, 6].map(|n| MirValueId::from_index(n).unwrap());
        let ty = TypeId::from_index(0).unwrap();
        let block = |id, parameters: Vec<MirValueId>, instructions, terminator| ValkyrieMirBlock {
            id,
            parameters: parameters.into_iter().map(|value| (value, ty)).collect(),
            instructions,
            terminator,
        };
        let instruction =
            |id, output, operation| ValkyrieMirInstruction { id: InstructionId::from_index(id).unwrap(), results: vec![output], operation };
        let invoke = |argument| Op::Invoke { callee: ValkyrieMirCallee::Value(callee), arguments: vec![argument] };
        let function = ValkyrieMirFunction {
            instance: ItemInstanceId::from_index(0).unwrap(),
            parameters: vec![(initial, ty), (keep, ty), (callee, ty)],
            parameter_names: Vec::new(),
            return_type: ty,
            value_types: [initial, keep, callee, carried, condition, next, result].map(|value| (value, ty)).into(),
            entry,
            blocks: [
                block(entry, vec![initial, keep, callee], vec![], End::Jump { target: header, arguments: vec![initial] }),
                block(
                    header,
                    vec![carried],
                    vec![instruction(0, condition, invoke(carried))],
                    End::Branch { condition, then_target: body, else_target: exit },
                ),
                block(body, vec![], vec![instruction(1, next, invoke(carried))], End::Jump { target: header, arguments: vec![next] }),
                block(exit, vec![], vec![instruction(2, result, invoke(keep))], End::Return { value: Some(result) }),
                block(unreachable, vec![], vec![], End::Unreachable),
            ]
            .into_iter()
            .map(|block| (block.id, block))
            .collect(),
        };
        let mut points = BTreeMap::new();
        visit_live_values(
            &function,
            |_, _| true,
            |block, point, live| {
                let instruction = match point {
                    MirLivePoint::Instruction(instruction) => Some(instruction.id),
                    _ => None,
                };
                points.insert((block, instruction), live.clone());
            },
        );
        let point = |block, index: Option<u32>| &points[&(block, index.and_then(InstructionId::from_index))];
        assert_eq!(point(entry, None), &LiveSet::from([initial, keep, callee]));
        assert_eq!(point(header, Some(0)), &LiveSet::from([keep, callee, carried]));
        assert_eq!(point(header, None), &LiveSet::from([keep, callee, carried, condition]));
        assert_eq!(point(body, Some(1)), &LiveSet::from([keep, callee, carried]));
        assert_eq!(point(body, None), &LiveSet::from([keep, callee, next]));
        assert_eq!(point(exit, Some(2)), &LiveSet::from([keep, callee]));
        assert_eq!(point(exit, None), &LiveSet::from([result]));
        assert!(!points.contains_key(&(unreachable, None)));
    }

    #[test]
    fn resume_parameter_is_defined_after_the_effect() {
        let [entry, resume] = [0, 1].map(ValkyrieMirBlockId);
        let [payload, resumed] = [0, 1].map(|n| MirValueId::from_index(n).unwrap());
        let ty = TypeId::from_index(0).unwrap();
        let function = ValkyrieMirFunction {
            instance: ItemInstanceId::from_index(0).unwrap(),
            parameters: vec![(payload, ty)],
            parameter_names: Vec::new(),
            return_type: ty,
            value_types: [(payload, ty), (resumed, ty)].into(),
            entry,
            blocks: [
                (
                    entry,
                    ValkyrieMirBlock {
                        id: entry,
                        parameters: vec![(payload, ty)],
                        instructions: vec![],
                        terminator: ValkyrieMirTerminator::PerformEffect {
                            effect: ValkyrieMirEffectKind::Await,
                            payload: Some(payload),
                            resume_target: resume,
                        },
                    },
                ),
                (
                    resume,
                    ValkyrieMirBlock {
                        id: resume,
                        parameters: vec![(resumed, ty)],
                        instructions: vec![],
                        terminator: ValkyrieMirTerminator::Return { value: Some(resumed) },
                    },
                ),
            ]
            .into(),
        };
        visit_live_values(
            &function,
            |_, point| matches!(point, MirLivePoint::Terminator),
            |block, _, live| {
                assert_eq!(live, &LiveSet::from([if block == entry { payload } else { resumed }]));
            },
        );
    }
}
