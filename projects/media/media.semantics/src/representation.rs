//! 派生表示与缓存（54 · A6）。
//!
//! 网格、实例表、纹理、深度、整数 ID、阴影与预览都是源定义、修订与观察
//! 票据的派生物，不是新的源真相。缓存按 `(目标键, 表示种类)` 索引，修订或
//! 观察票据不一致的旧条目不会被返回；[`ImpactSet`] 只作废受影响目标。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{ImpactSet, ObservationTicketId, TargetKey};

/// 派生表示的种类；与领域源数据严格分开。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RepresentationKind {
    /// 三角网格或顶点缓冲。
    Mesh,
    /// 实例表（变换与引用）。
    InstanceTable,
    /// 纹理/图像。
    Texture,
    /// 深度缓冲。
    Depth,
    /// 整数拾取 ID 缓冲。
    IntegerId,
    /// 阴影图或阴影通道。
    Shadow,
    /// CPU 预览计划。
    Preview,
}

/// 缓存键：目标 + 表示种类。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RepresentationKey {
    /// 源目标键。
    pub subject: TargetKey,
    /// 表示种类。
    pub kind: RepresentationKind,
}

impl RepresentationKey {
    /// 构造键。
    #[must_use]
    pub fn new(subject: TargetKey, kind: RepresentationKind) -> Self {
        Self { subject, kind }
    }
}

/// 一条派生缓存记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheEntry<V> {
    /// 产生该表示的源修订。
    pub revision: u32,
    /// 产生该表示的观察票据；`None` 表示与观察无关的纯源派生。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<ObservationTicketId>,
    /// 后端名，例如 `cpu` 或 `d3d12`。
    pub backend: String,
    /// 派生载荷。
    pub value: V,
}

/// 按修订与票据校验的派生缓存；不持有源定义。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DerivedCache<V> {
    entries: BTreeMap<RepresentationKey, CacheEntry<V>>,
}

impl<V> Default for DerivedCache<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V> DerivedCache<V> {
    /// 空缓存。
    #[must_use]
    pub fn new() -> Self {
        Self { entries: BTreeMap::new() }
    }

    /// 写入或替换一条派生表示，返回旧条目。
    pub fn insert(
        &mut self,
        key: RepresentationKey,
        entry: CacheEntry<V>,
    ) -> Option<CacheEntry<V>> {
        self.entries.insert(key, entry)
    }

    /// 读取与给定修订和后端匹配的条目；修订不符视为未命中，不返回旧数据。
    #[must_use]
    pub fn get(&self, key: &RepresentationKey, revision: u32, backend: &str) -> Option<&CacheEntry<V>> {
        self.entries
            .get(key)
            .filter(|entry| entry.revision == revision && entry.backend == backend)
    }

    /// 按影响集作废缓存：只移除受影响目标上的条目，其它目标与冻结副本不受影响。
    ///
    /// 若影响集列出了派生失效键 `{target}/{kind}`，也一并命中。
    pub fn invalidate(&mut self, impact: &ImpactSet) -> usize {
        let before = self.entries.len();
        let derived: Vec<&String> = impact.derived().collect();
        self.entries.retain(|key, _| {
            if impact.contains_target(&key.subject) {
                return false;
            }
            !derived.iter().any(|name| name.as_str() == format!("{}/{}", key.subject.as_str(), kind_name(key.kind)))
        });
        before - self.entries.len()
    }

    /// 当前条目数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 清空全部条目。
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

fn kind_name(kind: RepresentationKind) -> &'static str {
    match kind {
        RepresentationKind::Mesh => "mesh",
        RepresentationKind::InstanceTable => "instance-table",
        RepresentationKind::Texture => "texture",
        RepresentationKind::Depth => "depth",
        RepresentationKind::IntegerId => "integer-id",
        RepresentationKind::Shadow => "shadow",
        RepresentationKind::Preview => "preview",
    }
}