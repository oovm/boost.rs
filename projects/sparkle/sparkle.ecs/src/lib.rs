//! `sparkle-ecs`（唯一所有者 `sparkle-ecs`）：Archetype 连续存储、查询、Resource、系统调度。
//!
//! **Component** 为纯数据；系统为纯逻辑。界面树属于独立的 widget 领域 crate，不进本 crate。

#![forbid(missing_docs)]

mod handle_store;
pub use handle_store::HandleStore;
use std::{
    any::{Any, TypeId},
    collections::HashMap,
};

/// 任意 `'static + Send + Sync` 类型均可作 Component。
pub trait Component: Clone + Send + Sync + 'static {}
impl<T: Clone + Send + Sync + 'static> Component for T {}

/// 可变查询的借用冲突。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryBorrowError {
    /// 两个可变查询项是同一个组件类型，无法同时提供两个可变借用。
    AliasedComponent,
}

impl std::fmt::Display for QueryBorrowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AliasedComponent => f.write_str("mutable query aliases the same component type"),
        }
    }
}

impl std::error::Error for QueryBorrowError {}

/// 稳定实体 ID：低 32 位槽位，高 32 位世代。
///
/// 销毁后槽位可复用但世代递增，旧句柄 [`World::is_alive`] 为 false。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Entity(u64);

impl Entity {
    fn new(index: u32, generation: u32) -> Self {
        Self(((generation as u64) << 32) | u64::from(index))
    }

    /// 槽位索引（低 32 位）；同一槽位可跨世代复用。
    pub fn index(self) -> u32 {
        self.0 as u32
    }

    /// 世代号（高 32 位）；每次销毁后该槽位世代 `wrapping_add(1)`。
    pub fn generation(self) -> u32 {
        (self.0 >> 32) as u32
    }

    /// 打包为原始 `u64`（存档/网络用）；布局同内部表示。
    pub fn to_bits(self) -> u64 {
        self.0
    }

    /// 从 [`Self::to_bits`] 还原；不校验是否仍存活。
    pub fn from_bits(bits: u64) -> Self {
        Self(bits)
    }
}

#[derive(Clone, Copy)]
struct EntityLoc {
    archetype: u32,
    row: u32,
}

struct Column {
    data: Box<dyn Any + Send + Sync>,
    swap_remove: fn(&mut dyn Any, usize),
    /// 从 src[row] 取出并追加到 dst 末尾（两列同为 `Vec<T>`）。
    take_push: fn(&mut dyn Any, usize, &mut dyn Any),
    /// 深拷贝列数据（供 `World::clone` / 事务候选状态使用）。
    clone_data: fn(&dyn Any) -> Box<dyn Any + Send + Sync>,
}

impl Clone for Column {
    fn clone(&self) -> Self {
        Self {
            data: (self.clone_data)(self.data.as_ref()),
            swap_remove: self.swap_remove,
            take_push: self.take_push,
            clone_data: self.clone_data,
        }
    }
}

fn clone_column<T: Component>(any: &dyn Any) -> Box<dyn Any + Send + Sync + 'static> {
    let v: Vec<T> = any.downcast_ref::<Vec<T>>().expect("克隆列").clone();
    Box::new(v)
}

impl Column {
    fn new<T: Component>() -> Self {
        Self {
            data: Box::new(Vec::<T>::new()),
            swap_remove: |any, row| {
                any.downcast_mut::<Vec<T>>().expect("列类型").swap_remove(row);
            },
            take_push: |src, row, dst| {
                // 不变式：src/dst 为不同 `Vec<T>`，无别名。
                let s = src.downcast_mut::<Vec<T>>().expect("源列");
                let d = dst.downcast_mut::<Vec<T>>().expect("目标列");
                let v = s.swap_remove(row);
                d.push(v);
            },
            clone_data: clone_column::<T>,
        }
    }

    fn vec<T: Component>(&self) -> &Vec<T> {
        self.data.downcast_ref::<Vec<T>>().expect("列类型")
    }

    fn vec_mut<T: Component>(&mut self) -> &mut Vec<T> {
        self.data.downcast_mut::<Vec<T>>().expect("列类型")
    }
}

#[derive(Clone)]
struct Archetype {
    type_ids: Vec<TypeId>,
    entities: Vec<Entity>,
    columns: Vec<Column>,
    col_of: HashMap<TypeId, usize>,
}

impl Archetype {
    fn empty() -> Self {
        Self { type_ids: Vec::new(), entities: Vec::new(), columns: Vec::new(), col_of: HashMap::new() }
    }

    fn with_types(ids: Vec<TypeId>, ctors: Vec<fn() -> Column>) -> Self {
        let mut col_of = HashMap::with_capacity(ids.len());
        let mut columns = Vec::with_capacity(ctors.len());
        for (i, (id, ctor)) in ids.iter().copied().zip(ctors).enumerate() {
            col_of.insert(id, i);
            columns.push(ctor());
        }
        Self { type_ids: ids, entities: Vec::new(), columns, col_of }
    }

    fn len(&self) -> usize {
        self.entities.len()
    }
}

/// 资源表（每类型至多一份，按 [`TypeId`] 索引）。
#[derive(Default)]
pub struct Resources {
    map: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl Resources {
    /// 插入或覆盖类型 `T` 的唯一实例。
    pub fn insert<T: Send + Sync + 'static>(&mut self, value: T) {
        self.map.insert(TypeId::of::<T>(), Box::new(value));
    }

    /// 取出并移除类型 `T`；不存在则 `None`。
    pub fn remove<T: Send + Sync + 'static>(&mut self) -> Option<T> {
        self.map.remove(&TypeId::of::<T>()).and_then(|b| b.downcast::<T>().ok().map(|b| *b))
    }

    /// 只读借用类型 `T` 的资源。
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.map.get(&TypeId::of::<T>()).and_then(|b| b.downcast_ref::<T>())
    }

    /// 可变借用类型 `T` 的资源。
    pub fn get_mut<T: Send + Sync + 'static>(&mut self) -> Option<&mut T> {
        self.map.get_mut(&TypeId::of::<T>()).and_then(|b| b.downcast_mut::<T>())
    }
}

/// ECS 世界：实体、Archetype 存储与 [`Resources`]。
pub struct World {
    archetypes: Vec<Archetype>,
    locations: Vec<Option<EntityLoc>>,
    generations: Vec<u32>,
    free: Vec<u32>,
    archetype_index: HashMap<Vec<TypeId>, usize>,
    ctors: HashMap<TypeId, fn() -> Column>,
    /// 全局单例资源表（与实体组件分离）。
    pub resources: Resources,
}

impl Default for World {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for World {
    /// 深拷贝实体、世代、Archetype 列与槽位复用表；资源表不随世界克隆（由调用方显式重建）。
    fn clone(&self) -> Self {
        Self {
            archetypes: self.archetypes.clone(),
            locations: self.locations.clone(),
            generations: self.generations.clone(),
            free: self.free.clone(),
            archetype_index: self.archetype_index.clone(),
            ctors: self.ctors.clone(),
            resources: Resources::default(),
        }
    }
}

impl std::fmt::Debug for World {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("World")
            .field("entities", &self.entity_count())
            .field("archetypes", &self.archetypes.len())
            .field("slots", &self.locations.len())
            .field("free", &self.free.len())
            .finish()
    }
}

impl World {
    /// 创建空世界：仅含无组件 Archetype（索引 0）。
    pub fn new() -> Self {
        let mut world = Self {
            archetypes: vec![Archetype::empty()],
            locations: Vec::new(),
            generations: Vec::new(),
            free: Vec::new(),
            archetype_index: HashMap::new(),
            ctors: HashMap::new(),
            resources: Resources::default(),
        };
        world.archetype_index.insert(Vec::new(), 0);
        world
    }

    fn register_ctor<T: Component>(&mut self) {
        self.ctors.entry(TypeId::of::<T>()).or_insert(Column::new::<T>);
    }

    fn ensure_archetype(&mut self, types: Vec<TypeId>) -> usize {
        if let Some(&idx) = self.archetype_index.get(&types) {
            return idx;
        }
        let ctors: Vec<fn() -> Column> = types.iter().map(|t| *self.ctors.get(t).expect("Component 构造器未注册")).collect();
        let idx = self.archetypes.len();
        self.archetypes.push(Archetype::with_types(types.clone(), ctors));
        self.archetype_index.insert(types, idx);
        idx
    }

    fn alloc_entity(&mut self) -> Entity {
        if let Some(index) = self.free.pop() {
            let generation = self.generations[index as usize];
            Entity::new(index, generation)
        }
        else {
            let index = self.locations.len() as u32;
            self.locations.push(None);
            self.generations.push(1);
            Entity::new(index, 1)
        }
    }

    fn set_loc(&mut self, entity: Entity, loc: EntityLoc) {
        self.locations[entity.index() as usize] = Some(loc);
    }

    fn invalidate(&mut self, entity: Entity) {
        let i = entity.index() as usize;
        self.locations[i] = None;
        self.generations[i] = self.generations[i].wrapping_add(1);
        self.free.push(entity.index());
    }

    /// 句柄是否仍指向存活实体（槽位占用且世代匹配）。
    pub fn is_alive(&self, entity: Entity) -> bool {
        let i = entity.index() as usize;
        matches!(self.locations.get(i), Some(Some(_))) && self.generations.get(i).copied() == Some(entity.generation())
    }

    /// 当前存活实体个数（遍历槽位，O(n)）。
    pub fn entity_count(&self) -> usize {
        self.locations.iter().filter(|l| l.is_some()).count()
    }

    /// [`Self::entity_count`] 的 `u64` 形式，便于与统计/遥测字段对齐。
    pub fn entity_count_hint(&self) -> u64 {
        self.entity_count() as u64
    }

    /// 生成无组件实体，落入空 Archetype。
    pub fn spawn_empty(&mut self) -> Entity {
        let entity = self.alloc_entity();
        let row = self.archetypes[0].len() as u32;
        self.archetypes[0].entities.push(entity);
        self.set_loc(entity, EntityLoc { archetype: 0, row });
        entity
    }

    /// 生成仅含单个组件 `T` 的实体。
    pub fn spawn<T: Component>(&mut self, component: T) -> Entity {
        self.register_ctor::<T>();
        let entity = self.alloc_entity();
        let types = vec![TypeId::of::<T>()];
        let arch_idx = self.ensure_archetype(types);
        let row = self.archetypes[arch_idx].len() as u32;
        {
            let arch = &mut self.archetypes[arch_idx];
            arch.entities.push(entity);
            arch.columns[0].vec_mut::<T>().push(component);
        }
        self.set_loc(entity, EntityLoc { archetype: arch_idx as u32, row });
        entity
    }

    /// 生成同时含不同类型 `A`、`B` 的实体（Archetype 键按 [`TypeId`] 排序）。
    ///
    /// # Panics
    ///
    /// `A` 与 `B` 为同一类型时，在修改世界之前拒绝创建。
    pub fn spawn2<A: Component, B: Component>(&mut self, a: A, b: B) -> Entity {
        assert_ne!(TypeId::of::<A>(), TypeId::of::<B>(), "spawn2 requires two distinct component types");
        self.register_ctor::<A>();
        self.register_ctor::<B>();
        let entity = self.alloc_entity();
        let mut types = vec![TypeId::of::<A>(), TypeId::of::<B>()];
        types.sort_unstable();
        let arch_idx = self.ensure_archetype(types);
        let row = self.archetypes[arch_idx].len() as u32;
        {
            let arch = &mut self.archetypes[arch_idx];
            arch.entities.push(entity);
            let ia = arch.col_of[&TypeId::of::<A>()];
            let ib = arch.col_of[&TypeId::of::<B>()];
            arch.columns[ia].vec_mut::<A>().push(a);
            arch.columns[ib].vec_mut::<B>().push(b);
        }
        self.set_loc(entity, EntityLoc { archetype: arch_idx as u32, row });
        entity
    }

    /// 销毁实体并释放槽位；已死或无效句柄返回 `false`。
    pub fn despawn(&mut self, entity: Entity) -> bool {
        if !self.is_alive(entity) {
            return false;
        }
        let loc = self.locations[entity.index() as usize].unwrap();
        let swapped = self.swap_remove_row(loc.archetype as usize, loc.row as usize);
        if let Some(moved) = swapped {
            self.set_loc(moved, EntityLoc { archetype: loc.archetype, row: loc.row });
        }
        self.invalidate(entity);
        true
    }

    /// 删除行；若发生交换则返回被换入该行的实体。
    fn swap_remove_row(&mut self, arch_idx: usize, row: usize) -> Option<Entity> {
        let arch = &mut self.archetypes[arch_idx];
        let last = arch.entities.len() - 1;
        arch.entities.swap_remove(row);
        for col in &mut arch.columns {
            (col.swap_remove)(col.data.as_mut(), row);
        }
        if row < last { Some(arch.entities[row]) } else { None }
    }

    /// 只读取组件；实体已死或缺少 `T` 时返回 `None`。
    pub fn get<T: Component>(&self, entity: Entity) -> Option<&T> {
        if !self.is_alive(entity) {
            return None;
        }
        let loc = self.locations[entity.index() as usize]?;
        let arch = &self.archetypes[loc.archetype as usize];
        let col = *arch.col_of.get(&TypeId::of::<T>())?;
        arch.columns[col].vec::<T>().get(loc.row as usize)
    }

    /// 可变取组件；实体已死或缺少 `T` 时返回 `None`。
    pub fn get_mut<T: Component>(&mut self, entity: Entity) -> Option<&mut T> {
        if !self.is_alive(entity) {
            return None;
        }
        let loc = self.locations[entity.index() as usize].unwrap();
        let arch = &mut self.archetypes[loc.archetype as usize];
        let col = *arch.col_of.get(&TypeId::of::<T>())?;
        arch.columns[col].vec_mut::<T>().get_mut(loc.row as usize)
    }

    /// 插入或覆盖组件 `T`：已有则原地写，否则迁移到含 `T` 的 Archetype。
    ///
    /// 实体已死返回 `false`；成功写入返回 `true`。
    pub fn insert<T: Component>(&mut self, entity: Entity, value: T) -> bool {
        if !self.is_alive(entity) {
            return false;
        }
        if self.get::<T>(entity).is_some() {
            *self.get_mut::<T>(entity).unwrap() = value;
            return true;
        }
        self.register_ctor::<T>();
        let loc = self.locations[entity.index() as usize].unwrap();
        let src_idx = loc.archetype as usize;
        let row = loc.row as usize;
        let mut new_types = self.archetypes[src_idx].type_ids.clone();
        new_types.push(TypeId::of::<T>());
        new_types.sort_unstable();
        let dst_idx = self.ensure_archetype(new_types);
        self.migrate(entity, src_idx, row, dst_idx, Some(value));
        true
    }

    /// 移除组件 `T` 并返回原值；已死或本无 `T` 则 `None`（会迁移 Archetype）。
    pub fn remove<T: Component>(&mut self, entity: Entity) -> Option<T> {
        if !self.is_alive(entity) {
            return None;
        }
        let loc = self.locations[entity.index() as usize].unwrap();
        let src_idx = loc.archetype as usize;
        let row = loc.row as usize;
        if !self.archetypes[src_idx].col_of.contains_key(&TypeId::of::<T>()) {
            return None;
        }
        let mut new_types = self.archetypes[src_idx].type_ids.clone();
        new_types.retain(|t| *t != TypeId::of::<T>());
        let dst_idx = self.ensure_archetype(new_types);
        self.migrate_except::<T>(entity, src_idx, row, dst_idx)
    }

    fn migrate<T: Component>(&mut self, entity: Entity, src_idx: usize, row: usize, dst_idx: usize, new_value: Option<T>) {
        let src_types = self.archetypes[src_idx].type_ids.clone();
        let dst_row = self.archetypes[dst_idx].len() as u32;

        for tid in &src_types {
            let src_col = self.archetypes[src_idx].col_of[tid];
            let dst_col = self.archetypes[dst_idx].col_of[tid];
            // 分属不同 archetype，列缓冲无别名。
            let (src_arch, dst_arch) = two_mut(&mut self.archetypes, src_idx, dst_idx);
            let take = src_arch.columns[src_col].take_push;
            take(src_arch.columns[src_col].data.as_mut(), row, dst_arch.columns[dst_col].data.as_mut());
        }

        if let Some(v) = new_value {
            let dst = &mut self.archetypes[dst_idx];
            let ic = dst.col_of[&TypeId::of::<T>()];
            dst.columns[ic].vec_mut::<T>().push(v);
        }

        self.archetypes[dst_idx].entities.push(entity);

        let swapped = {
            let src = &mut self.archetypes[src_idx];
            let last = src.entities.len() - 1;
            src.entities.swap_remove(row);
            // 各列已在 take_push 中 swap_remove(row)
            if row < last { Some(src.entities[row]) } else { None }
        };
        if let Some(moved) = swapped {
            self.set_loc(moved, EntityLoc { archetype: src_idx as u32, row: row as u32 });
        }
        self.set_loc(entity, EntityLoc { archetype: dst_idx as u32, row: dst_row });
    }

    fn migrate_except<T: Component>(&mut self, entity: Entity, src_idx: usize, row: usize, dst_idx: usize) -> Option<T> {
        let skip = TypeId::of::<T>();
        let src_types = self.archetypes[src_idx].type_ids.clone();
        let dst_row = self.archetypes[dst_idx].len() as u32;
        let mut taken = None;

        for tid in &src_types {
            let src_col = self.archetypes[src_idx].col_of[tid];
            if *tid == skip {
                let src = &mut self.archetypes[src_idx];
                taken = Some(src.columns[src_col].vec_mut::<T>().swap_remove(row));
                continue;
            }
            let dst_col = self.archetypes[dst_idx].col_of[tid];
            let (src_arch, dst_arch) = two_mut(&mut self.archetypes, src_idx, dst_idx);
            let take = src_arch.columns[src_col].take_push;
            take(src_arch.columns[src_col].data.as_mut(), row, dst_arch.columns[dst_col].data.as_mut());
        }

        self.archetypes[dst_idx].entities.push(entity);
        let swapped = {
            let src = &mut self.archetypes[src_idx];
            let last = src.entities.len() - 1;
            src.entities.swap_remove(row);
            if row < last { Some(src.entities[row]) } else { None }
        };
        if let Some(moved) = swapped {
            self.set_loc(moved, EntityLoc { archetype: src_idx as u32, row: row as u32 });
        }
        self.set_loc(entity, EntityLoc { archetype: dst_idx as u32, row: dst_row });
        taken
    }

    /// 迭代所有含 `T` 的实体（Archetype 顺序，返回 `(entity, &T)`）。
    pub fn iter<T: Component>(&self) -> impl Iterator<Item = (Entity, &T)> + '_ {
        let tid = TypeId::of::<T>();
        self.archetypes
            .iter()
            .filter_map(move |arch| {
                let col = *arch.col_of.get(&tid)?;
                let values = arch.columns[col].vec::<T>();
                Some(arch.entities.iter().copied().zip(values.iter()))
            })
            .flatten()
    }

    /// 遍历所有含 `T` 的实体，只读回调 `(entity, &T)`。
    pub fn for_each<T: Component>(&self, mut f: impl FnMut(Entity, &T)) {
        let tid = TypeId::of::<T>();
        for arch in &self.archetypes {
            let Some(&col) = arch.col_of.get(&tid)
            else {
                continue;
            };
            let vec = arch.columns[col].vec::<T>();
            for (i, &e) in arch.entities.iter().enumerate() {
                f(e, &vec[i]);
            }
        }
    }

    /// 遍历同时含 `A` 与 `B` 的实体，只读回调 `(entity, &A, &B)`。
    ///
    /// 两个只读借用允许指向同一列，因此 `A` 与 `B` 可以是相同类型。
    pub fn for_each2<A: Component, B: Component>(&self, mut f: impl FnMut(Entity, &A, &B)) {
        let first_type = TypeId::of::<A>();
        let second_type = TypeId::of::<B>();
        for archetype in &self.archetypes {
            let (Some(&first_column), Some(&second_column)) = (archetype.col_of.get(&first_type), archetype.col_of.get(&second_type))
            else {
                continue;
            };
            let first_values = archetype.columns[first_column].vec::<A>();
            let second_values = archetype.columns[second_column].vec::<B>();
            for (row, &entity) in archetype.entities.iter().enumerate() {
                f(entity, &first_values[row], &second_values[row]);
            }
        }
    }

    /// 遍历所有含 `T` 的实体，可变回调 `(entity, &mut T)`。
    pub fn for_each_mut<T: Component>(&mut self, mut f: impl FnMut(Entity, &mut T)) {
        let tid = TypeId::of::<T>();
        for arch in &mut self.archetypes {
            let Some(&col) = arch.col_of.get(&tid)
            else {
                continue;
            };
            let n = arch.entities.len();
            let entities = arch.entities.clone();
            let vec = arch.columns[col].vec_mut::<T>();
            for i in 0..n {
                f(entities[i], &mut vec[i]);
            }
        }
    }

    /// 遍历同时含 `A` 与 `B` 的实体；`A`/`B` 同类型时跳过该 Archetype。
    pub fn for_each2_mut<A: Component, B: Component>(&mut self, f: impl FnMut(Entity, &mut A, &mut B)) {
        let _ = self.try_for_each2_mut::<A, B>(f);
    }

    /// 遍历两个不同组件的可变列，类型相同时在调用回调前报告借用冲突。
    pub fn try_for_each2_mut<A: Component, B: Component>(&mut self, mut f: impl FnMut(Entity, &mut A, &mut B)) -> Result<(), QueryBorrowError> {
        let ta = TypeId::of::<A>();
        let tb = TypeId::of::<B>();
        if ta == tb {
            return Err(QueryBorrowError::AliasedComponent);
        }
        for arch in &mut self.archetypes {
            if !arch.col_of.contains_key(&ta) || !arch.col_of.contains_key(&tb) {
                continue;
            }
            let ia = arch.col_of[&ta];
            let ib = arch.col_of[&tb];
            let n = arch.entities.len();
            let entities = arch.entities.clone();
            let (a_slice, b_slice) = if ia < ib {
                let (left, right) = arch.columns.split_at_mut(ib);
                (left[ia].vec_mut::<A>().as_mut_slice(), right[0].vec_mut::<B>().as_mut_slice())
            }
            else {
                let (left, right) = arch.columns.split_at_mut(ia);
                (right[0].vec_mut::<A>().as_mut_slice(), left[ib].vec_mut::<B>().as_mut_slice())
            };
            for i in 0..n {
                f(entities[i], &mut a_slice[i], &mut b_slice[i]);
            }
        }
        Ok(())
    }
}

fn two_mut<T>(slice: &mut [T], i: usize, j: usize) -> (&mut T, &mut T) {
    assert!(i != j);
    if i < j {
        let (left, right) = slice.split_at_mut(j);
        (&mut left[i], &mut right[0])
    }
    else {
        let (left, right) = slice.split_at_mut(i);
        (&mut right[0], &mut left[j])
    }
}

/// 系统：读写集供未来并行调度；当前顺序执行。
pub trait System: Send {
    /// 调试用名称；默认 `"system"`。
    fn name(&self) -> &str {
        "system"
    }
    /// 在给定 [`World`] 上执行一帧逻辑。
    fn run(&mut self, world: &mut World);
    /// 声明只读触及的组件/资源 [`TypeId`] 列表（并行预留；当前可为空）。
    fn reads(&self) -> &[TypeId] {
        &[]
    }
    /// 声明可写触及的组件/资源 [`TypeId`] 列表（并行预留；当前可为空）。
    fn writes(&self) -> &[TypeId] {
        &[]
    }
}

/// 函数式系统包装：把 `FnMut(&mut World)` 适配为 [`System`]。
pub struct FunctionSystem<F> {
    name: &'static str,
    f: F,
}

impl<F> FunctionSystem<F>
where
    F: FnMut(&mut World) + Send,
{
    /// 用静态名称与闭包构造；`name` 供调试与调度日志。
    pub fn new(name: &'static str, f: F) -> Self {
        Self { name, f }
    }
}

impl<F> System for FunctionSystem<F>
where
    F: FnMut(&mut World) + Send,
{
    fn name(&self) -> &str {
        self.name
    }

    fn run(&mut self, world: &mut World) {
        (self.f)(world);
    }
}

/// 顺序调度器（并行接口预留：按 reads/writes 分桶）。
#[derive(Default)]
pub struct Schedule {
    systems: Vec<Box<dyn System>>,
}

impl Schedule {
    /// 空调度表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一个系统；返回 `self` 以便链式注册。
    pub fn add_system<S: System + 'static>(&mut self, system: S) -> &mut Self {
        self.systems.push(Box::new(system));
        self
    }

    /// 以闭包形式追加系统（内部包成 [`FunctionSystem`]）。
    pub fn add_fn(&mut self, name: &'static str, f: impl FnMut(&mut World) + Send + 'static) -> &mut Self {
        self.add_system(FunctionSystem::new(name, f))
    }

    /// 按注册顺序依次 `run` 全部系统。
    pub fn run(&mut self, world: &mut World) {
        for sys in &mut self.systems {
            sys.run(world);
        }
    }

    /// 已注册系统个数。
    pub fn len(&self) -> usize {
        self.systems.len()
    }

    /// 是否尚未注册任何系统。
    pub fn is_empty(&self) -> bool {
        self.systems.is_empty()
    }

    /// 将 `other` 中已注册系统按顺序追加到本表末尾（用于相位表压平）。
    pub fn merge(&mut self, other: Schedule) {
        self.systems.extend(other.systems);
    }
}

