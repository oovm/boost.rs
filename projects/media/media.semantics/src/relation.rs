//! 端口、对应、关系与约束组（54 · A3）。
//!
//! 关系只按显式端口与显式对应提交；系统不按名称相同、数组下标、屏幕坐标
//! 或相邻顺序猜测迁移。同一来源端口在同一关系种类下出现多个候选时，提交
//! 被拒绝并返回完整冲突清单，由调用方显式选择或重绑。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{SemanticsError, SemanticsErrorCode, TargetKey, UseId};

fn relation_error(code: SemanticsErrorCode, message: impl Into<String>) -> SemanticsError {
    SemanticsError::new(code, message)
}

/// 一个使用上的命名挂点/连接端口。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PortName(String);

impl PortName {
    /// 构造端口名，拒绝空文本。
    ///
    /// # Errors
    /// 空端口名返回 `InvalidPort`。
    pub fn try_new(text: impl Into<String>) -> Result<Self, SemanticsError> {
        let text = text.into();
        if text.trim().is_empty() {
            return Err(relation_error(SemanticsErrorCode::InvalidPort, "a port name must not be empty"));
        }
        Ok(Self(text))
    }

    /// 文本。
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 带所有者使用身份的端口地址。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PortAddress {
    /// 拥有该端口的使用。
    pub use_id: UseId,
    /// 端口名。
    pub port: PortName,
}

/// 已声明的端口表。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortTable {
    ports: BTreeMap<UseId, Vec<PortName>>,
}

impl PortTable {
    /// 空端口表。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 在一个使用上声明端口；重复声明同名端口是显式错误。
    ///
    /// # Errors
    /// 同一使用重复声明同名端口返回 `DuplicatePort`。
    pub fn declare(&mut self, use_id: UseId, port: PortName) -> Result<PortAddress, SemanticsError> {
        let list = self.ports.entry(use_id).or_default();
        if list.contains(&port) {
            return Err(relation_error(
                SemanticsErrorCode::DuplicatePort,
                format!("use {use_id} already declares port `{}`", port.as_str()),
            ));
        }
        list.push(port.clone());
        Ok(PortAddress { use_id, port })
    }

    /// 是否已声明该端口地址。
    #[must_use]
    pub fn contains(&self, address: &PortAddress) -> bool {
        self.ports.get(&address.use_id).is_some_and(|list| list.contains(&address.port))
    }

    /// 某个使用的端口，按声明顺序。
    #[must_use]
    pub fn ports_of(&self, use_id: UseId) -> &[PortName] {
        self.ports.get(&use_id).map_or(&[], Vec::as_slice)
    }
}

/// 对应身份。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CorrespondenceId(u64);

impl CorrespondenceId {
    /// 原始编号。
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl From<u64> for CorrespondenceId {
    fn from(raw: u64) -> Self {
        Self(raw)
    }
}

/// 一对显式元素对应。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CorrespondencePair {
    /// 来源元素编号（领域内索引，仅在本次对应内有意义）。
    pub source: u32,
    /// 目标元素编号。
    pub target: u32,
}

/// 两个端口之间的元素对应，例如表面覆盖的顶点或区域映射、格映射。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Correspondence {
    /// 稳定身份。
    pub id: CorrespondenceId,
    /// 来源端口。
    pub from: PortAddress,
    /// 目标端口。
    pub to: PortAddress,
    /// 显式对应对；迁移只信这张表，不按顺序推测。
    pub pairs: Vec<CorrespondencePair>,
}

/// 关系种类。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RelationKind {
    /// 挂点连接。
    Attach,
    /// 骨架绑定。
    Skeleton,
    /// 表面覆盖。
    SurfaceCover,
    /// 图案放置。
    PatternPlacement,
    /// 格映射。
    CellMapping,
    /// 其它显式声明的领域关系。
    Custom(String),
}

/// 稳定关系身份。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RelationId(u64);

impl RelationId {
    /// 原始编号。
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// 端口之间的一条显式关系。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relation {
    /// 稳定身份。
    pub id: RelationId,
    /// 关系种类。
    pub kind: RelationKind,
    /// 来源端口。
    pub from: PortAddress,
    /// 目标端口。
    pub to: PortAddress,
    /// 需要元素级对应时的显式对应身份。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correspondence: Option<CorrespondenceId>,
}

/// 同一来源端口的多个候选冲突清单。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationConflict {
    /// 是否出现多个候选。
    pub ambiguous: bool,
    /// 来源端口。
    pub from: PortAddress,
    /// 关系种类。
    pub kind: RelationKind,
    /// 已存在的全部候选关系。
    pub candidates: Vec<RelationId>,
}

/// 端口、对应与关系表。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationTable {
    ports: PortTable,
    correspondences: BTreeMap<CorrespondenceId, Correspondence>,
    relations: Vec<Relation>,
    next_correspondence: u64,
    next_relation: u64,
}

impl RelationTable {
    /// 空关系表。
    #[must_use]
    pub fn new() -> Self {
        Self { next_correspondence: 1, next_relation: 1, ..Self::default() }
    }

    /// 声明端口。
    ///
    /// # Errors
    /// 重复端口返回 `DuplicatePort`。
    pub fn declare_port(&mut self, use_id: UseId, port: PortName) -> Result<PortAddress, SemanticsError> {
        self.ports.declare(use_id, port)
    }

    /// 端口表。
    #[must_use]
    pub fn ports(&self) -> &PortTable {
        &self.ports
    }

    /// 登记显式对应；两个端口必须已声明。
    ///
    /// # Errors
    /// 端口未声明或编号耗尽时返回 `UnknownPort` / `InvalidPort`。
    pub fn add_correspondence(
        &mut self,
        from: PortAddress,
        to: PortAddress,
        pairs: Vec<CorrespondencePair>,
    ) -> Result<CorrespondenceId, SemanticsError> {
        self.require_port(&from)?;
        self.require_port(&to)?;
        let id = CorrespondenceId(self.next_correspondence);
        self.next_correspondence = self.next_correspondence.checked_add(1).ok_or_else(|| {
            relation_error(SemanticsErrorCode::InvalidPort, "correspondence identity exhausted")
        })?;
        self.correspondences.insert(id, Correspondence { id, from, to, pairs });
        Ok(id)
    }

    /// 读取对应。
    #[must_use]
    pub fn correspondence(&self, id: CorrespondenceId) -> Option<&Correspondence> {
        self.correspondences.get(&id)
    }

    /// 某一来源端口、某种关系下的全部候选。
    #[must_use]
    pub fn candidates(&self, from: &PortAddress, kind: &RelationKind) -> Vec<RelationId> {
        self.relations
            .iter()
            .filter(|relation| &relation.from == from && &relation.kind == kind)
            .map(|relation| relation.id)
            .collect()
    }

    /// 检查某来源端口在某种关系下是否不唯一。
    #[must_use]
    pub fn migration_conflict(&self, from: &PortAddress, kind: &RelationKind) -> MigrationConflict {
        let candidates = self.candidates(from, kind);
        MigrationConflict { ambiguous: candidates.len() > 1, from: from.clone(), kind: kind.clone(), candidates }
    }

    /// 提交一条关系。同一来源端口在同一关系种类下已有候选时拒绝，不覆盖也不猜测。
    ///
    /// # Errors
    /// - 端口未声明：`UnknownPort`；
    /// - 对应不存在或端口不匹配：`UnknownCorrespondence`；
    /// - 同来源同种类已有候选：`AmbiguousRelation`。
    pub fn connect(
        &mut self,
        kind: RelationKind,
        from: PortAddress,
        to: PortAddress,
        correspondence: Option<CorrespondenceId>,
    ) -> Result<RelationId, SemanticsError> {
        self.require_port(&from)?;
        self.require_port(&to)?;
        if let Some(id) = correspondence {
            let map = self.correspondences.get(&id).ok_or_else(|| {
                relation_error(SemanticsErrorCode::UnknownCorrespondence, format!("no correspondence #{id:?}"))
            })?;
            if map.from != from || map.to != to {
                return Err(relation_error(
                    SemanticsErrorCode::UnknownCorrespondence,
                    "correspondence does not join these two ports",
                ));
            }
        }
        let conflict = self.migration_conflict(&from, &kind);
        if !conflict.candidates.is_empty() {
            return Err(relation_error(
                SemanticsErrorCode::AmbiguousRelation,
                format!(
                    "port {} on {} already has {} candidate relation(s) of kind {:?}",
                    from.port.as_str(),
                    from.use_id,
                    conflict.candidates.len(),
                    kind
                ),
            ));
        }
        let id = RelationId(self.next_relation);
        self.next_relation = self.next_relation.checked_add(1).ok_or_else(|| {
            relation_error(SemanticsErrorCode::InvalidPort, "relation identity exhausted")
        })?;
        self.relations.push(Relation { id, kind, from, to, correspondence });
        Ok(id)
    }

    /// 唯一解析：返回唯一关系；零候选或多数候选都显式失败。
    ///
    /// # Errors
    /// 无候选返回 `UnknownRelation`；多候选返回 `AmbiguousRelation`。
    pub fn resolve_unique(&self, from: &PortAddress, kind: &RelationKind) -> Result<&Relation, SemanticsError> {
        let conflict = self.migration_conflict(from, kind);
        match conflict.candidates.as_slice() {
            [] => Err(relation_error(SemanticsErrorCode::UnknownRelation, "no relation candidate")),
            [only] => self.relations.iter().find(|relation| relation.id == *only).ok_or_else(|| {
                relation_error(SemanticsErrorCode::UnknownRelation, "candidate disappeared")
            }),
            _ => Err(relation_error(
                SemanticsErrorCode::AmbiguousRelation,
                format!("{} candidates require an explicit choice", conflict.candidates.len()),
            )),
        }
    }

    /// 显式重绑唯一关系的目标端口；不唯一时拒绝并保留冲突清单供 [`Self::migration_conflict`] 查询。
    ///
    /// # Errors
    /// 无候选或多候选时返回 `UnknownRelation` / `AmbiguousRelation`。
    pub fn rebind_unique(&mut self, from: &PortAddress, kind: &RelationKind, to: PortAddress) -> Result<RelationId, SemanticsError> {
        self.require_port(&to)?;
        let id = self.resolve_unique(from, kind)?.id;
        let relation = self.relations.iter_mut().find(|relation| relation.id == id).expect("resolved above");
        relation.to = to;
        Ok(id)
    }

    /// 迁移导入：保留旧数据里同来源同种类的候选，供随后显式消歧。
    ///
    /// 正常提交必须走 [`RelationTable::connect`]；本入口只用于把已存在的不唯一
    /// 旧关系原样载入，使 [`Self::migration_conflict`] 能列出完整候选清单。
    ///
    /// # Errors
    /// 端口未声明或编号耗尽时返回 `UnknownPort` / `InvalidPort`。
    pub fn import_candidate(
        &mut self,
        kind: RelationKind,
        from: PortAddress,
        to: PortAddress,
        correspondence: Option<CorrespondenceId>,
    ) -> Result<RelationId, SemanticsError> {
        self.require_port(&from)?;
        self.require_port(&to)?;
        let id = RelationId(self.next_relation);
        self.next_relation = self.next_relation.checked_add(1).ok_or_else(|| {
            relation_error(SemanticsErrorCode::InvalidPort, "relation identity exhausted")
        })?;
        self.relations.push(Relation { id, kind, from, to, correspondence });
        Ok(id)
    }

    /// 显式移除一条候选关系（消歧或删除连接）。
    ///
    /// # Errors
    /// 未知身份返回 `UnknownRelation`。
    pub fn retire(&mut self, id: RelationId) -> Result<Relation, SemanticsError> {
        let index = self
            .relations
            .iter()
            .position(|relation| relation.id == id)
            .ok_or_else(|| relation_error(SemanticsErrorCode::UnknownRelation, format!("no relation #{}", id.get())))?;
        Ok(self.relations.remove(index))
    }

    /// 所有关系。
    pub fn relations(&self) -> impl Iterator<Item = &Relation> {
        self.relations.iter()
    }

    fn require_port(&self, address: &PortAddress) -> Result<(), SemanticsError> {
        if self.ports.contains(address) {
            Ok(())
        } else {
            Err(relation_error(
                SemanticsErrorCode::UnknownPort,
                format!("port `{}` is not declared on {}", address.port.as_str(), address.use_id),
            ))
        }
    }
}

/// 约束组身份。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConstraintGroupId(u64);

impl ConstraintGroupId {
    /// 原始编号。
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// 一条约束：作用于一个目标键的领域规则载荷。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Constraint<C> {
    /// 被约束的目标。
    pub target: TargetKey,
    /// 领域规则载荷。
    pub rule: C,
}

/// 一组共同生效的约束（如绑定范围、放置约束、格域范围）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstraintGroup<C> {
    /// 稳定身份。
    pub id: ConstraintGroupId,
    /// 显示名；不作身份。
    pub name: String,
    /// 成员约束。
    pub constraints: Vec<Constraint<C>>,
}

/// 约束组表。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstraintTable<C> {
    groups: Vec<ConstraintGroup<C>>,
    next_id: u64,
}

impl<C> Default for ConstraintTable<C> {
    fn default() -> Self {
        Self::new()
    }
}

impl<C> ConstraintTable<C> {
    /// 空约束表。
    #[must_use]
    pub fn new() -> Self {
        Self { groups: Vec::new(), next_id: 1 }
    }

    /// 新建约束组。
    ///
    /// # Errors
    /// 身份耗尽时返回 `InvalidPort`。
    pub fn create_group(&mut self, name: impl Into<String>, constraints: Vec<Constraint<C>>) -> Result<ConstraintGroupId, SemanticsError> {
        let id = ConstraintGroupId(self.next_id);
        self.next_id = self.next_id.checked_add(1).ok_or_else(|| {
            relation_error(SemanticsErrorCode::InvalidPort, "constraint group identity exhausted")
        })?;
        self.groups.push(ConstraintGroup { id, name: name.into(), constraints });
        Ok(id)
    }

    /// 读取约束组。
    #[must_use]
    pub fn group(&self, id: ConstraintGroupId) -> Option<&ConstraintGroup<C>> {
        self.groups.iter().find(|group| group.id == id)
    }

    /// 全部约束组。
    pub fn groups(&self) -> impl Iterator<Item = &ConstraintGroup<C>> {
        self.groups.iter()
    }
}