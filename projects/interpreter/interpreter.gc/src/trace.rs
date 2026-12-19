use crate::{
    heap::{ObjectHeap, ObjectPayload},
    mark,
    value::{ObjectId, Value},
};

/// 将值中的堆引用标灰并入队（已标记则跳过）。
pub(crate) fn enqueue_value_gray(value: &Value, marked: &mut [bool], gray: &mut Vec<ObjectId>) {
    for id in value.heap_ids() {
        mark::enqueue(id, marked, gray);
    }
}

pub(crate) fn visit_edges(heap: &ObjectHeap, id: ObjectId, visit: &mut dyn FnMut(ObjectId)) {
    let mut visit_value = |value: &Value| value.heap_ids().for_each(&mut *visit);
    let Some(payload) = heap.get(id)
    else {
        return;
    };
    match payload {
        ObjectPayload::LayoutObject { slots, .. } => {
            for value in slots {
                visit_value(value);
            }
        }
        ObjectPayload::Coroutine(state) => {
            visit_value(&state.yielded_value);
            for value in &state.locals {
                visit_value(value);
            }
            for value in &state.operand_stack {
                visit_value(value);
            }
        }
    }
}
