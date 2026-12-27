//! 以 `sparkle-types::ResourceHandle` 为键的资源槽存储。唯一所有者：`sparkle-ecs`。

use sparkle_types::ResourceHandle;

struct Slot<T> {
    generation: u32,
    value: Option<T>,
}

/// 泛型资源句柄存储：键类型直接就是 `sparkle-types` 的 [`ResourceHandle`]。
///
/// 删除后槽位可复用但世代递增，旧句柄再查询或删除均返回 `None`。
pub struct HandleStore<T: Send + Sync + 'static> {
    slots: Vec<Slot<T>>,
    free: Vec<u32>,
}

impl<T: Send + Sync + 'static> Default for HandleStore<T> {
    fn default() -> Self {
        Self { slots: Vec::new(), free: Vec::new() }
    }
}

impl<T: Send + Sync + 'static> HandleStore<T> {
    /// 空存储。
    pub const fn new() -> Self {
        Self { slots: Vec::new(), free: Vec::new() }
    }

    /// 存入资源并返回世代句柄（所有权转入本存储，不复制内部 T）。
    pub fn insert(&mut self, value: T) -> ResourceHandle {
        if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index as usize];
            slot.value = Some(value);
            return ResourceHandle::from_parts(index, slot.generation);
        }
        let index = self.slots.len() as u32;
        self.slots.push(Slot { generation: 0, value: Some(value) });
        ResourceHandle::from_parts(index, 0)
    }

    /// 按句柄只读获取资源。
    pub fn get(&self, handle: ResourceHandle) -> Option<&T> {
        let slot = self.slots.get(handle.index() as usize)?;
        if slot.generation != handle.generation() {
            return None;
        }
        slot.value.as_ref()
    }

    /// 按句柄可变获取资源。
    pub fn get_mut(&mut self, handle: ResourceHandle) -> Option<&mut T> {
        let slot = self.slots.get_mut(handle.index() as usize)?;
        if slot.generation != handle.generation() {
            return None;
        }
        slot.value.as_mut()
    }

    /// 移除并取回资源所有权，递增槽位世代使旧句柄失效。
    pub fn remove(&mut self, handle: ResourceHandle) -> Option<T> {
        let slot = self.slots.get_mut(handle.index() as usize)?;
        if slot.generation != handle.generation() {
            return None;
        }
        let value = slot.value.take()?;
        slot.generation = slot.generation.wrapping_add(1);
        self.free.push(handle.index());
        Some(value)
    }
}
