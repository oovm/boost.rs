//! 贡献记录与影响集（54 · A2）。
//!
//! 一个 [`PatchContribution`] 是一次带目标与通道的修改，而不是快照字段：
//! 它可以停用、重新启用、移除、重绑目标，并在 `remove` 后按原身份与顺序
//! 恢复（撤销移除）。后来新增的贡献始终排在后面；停用较早的贡献不会让
//! 后续贡献失效。

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::SemanticsError;

fn patch_error(message: impl Into<String>) -> SemanticsError {
    SemanticsError::new(crate::SemanticsErrorCode::InvalidPatch, message)
}

/// 稳定目标键，例如 `material:0`、`cell/1,2,3`、`work:42`。
///
/// 目标键是贡献的作用域身份；领域适配器负责定义其语法，但同一目标的
/// 两次编辑必须得到同一个键，不能依赖数组下标或显示名。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TargetKey(String);

impl TargetKey {
    /// 构造目标键，拒绝空文本。
    ///
    /// # Errors
    /// 空目标键返回 `InvalidPatch`。
    pub fn try_new(text: impl Into<String>) -> Result<Self, SemanticsError> {
        let text = text.into();
        if text.trim().is_empty() {
            return Err(patch_error("a target key must not be empty"));
        }
        Ok(Self(text))
    }

    /// 键文本。
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 目标上的一个通道，例如 `material.color`、`voxel.cell`、`morph.weight`。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChannelKey(String);

impl ChannelKey {
    /// 构造通道键，拒绝空文本。
    ///
    /// # Errors
    /// 空通道键返回 `InvalidPatch`。
    pub fn try_new(text: impl Into<String>) -> Result<Self, SemanticsError> {
        let text = text.into();
        if text.trim().is_empty() {
            return Err(patch_error("a channel key must not be empty"));
        }
        Ok(Self(text))
    }

    /// 键文本。
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 贡献的稳定身份，单调分配且删除后不复用。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PatchId(u64);

impl PatchId {
    /// 原始编号。
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl std::fmt::Display for PatchId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "patch#{}", self.0)
    }
}

/// 一条贡献：带目标、通道、先后顺序、启停与领域载荷。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchContribution<P> {
    /// 稳定身份。
    pub id: PatchId,
    /// 作用目标。
    pub target: TargetKey,
    /// 作用通道。
    pub channel: ChannelKey,
    /// 提交顺序；合成时按此升序应用。
    pub sequence: u64,
    /// 是否参与合成；停用后记录仍在，可重新启用。
    pub enabled: bool,
    /// 领域载荷。
    pub payload: P,
}

/// 贡献日志：有序、可停用、可移除、可恢复、可重绑。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchTable<P> {
    next_id: u64,
    next_sequence: u64,
    entries: Vec<PatchContribution<P>>,
}

impl<P> Default for PatchTable<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P> PatchTable<P> {
    /// 空贡献表。
    #[must_use]
    pub fn new() -> Self {
        Self { next_id: 1, next_sequence: 1, entries: Vec::new() }
    }

    /// 追加一条启用的贡献。
    ///
    /// # Errors
    /// 身份或顺序耗尽时返回 `InvalidPatch`。
    pub fn add(&mut self, target: TargetKey, channel: ChannelKey, payload: P) -> Result<PatchId, SemanticsError> {
        let id = PatchId(self.next_id);
        let sequence = self.next_sequence;
        self.next_id = self.next_id.checked_add(1).ok_or_else(|| patch_error("patch identity exhausted"))?;
        self.next_sequence = self.next_sequence.checked_add(1).ok_or_else(|| patch_error("patch sequence exhausted"))?;
        self.entries.push(PatchContribution { id, target, channel, sequence, enabled: true, payload });
        Ok(id)
    }

    /// 停用一条贡献；记录保留，后续贡献不受影响。
    ///
    /// # Errors
    /// 未知身份返回 `InvalidPatch`。
    pub fn disable(&mut self, id: PatchId) -> Result<bool, SemanticsError> {
        let entry = self.entry_mut(id)?;
        Ok(std::mem::replace(&mut entry.enabled, false))
    }

    /// 重新启用一条贡献。
    ///
    /// # Errors
    /// 未知身份返回 `InvalidPatch`。
    pub fn enable(&mut self, id: PatchId) -> Result<bool, SemanticsError> {
        let entry = self.entry_mut(id)?;
        Ok(!std::mem::replace(&mut entry.enabled, true))
    }

    /// 移除一条贡献并把完整记录交给调用方，供 [`PatchTable::restore`] 撤销。
    ///
    /// # Errors
    /// 未知身份返回 `InvalidPatch`。
    pub fn remove(&mut self, id: PatchId) -> Result<PatchContribution<P>, SemanticsError> {
        let index = self.index_of(id).ok_or_else(|| patch_error(format!("no contribution {id}")))?;
        Ok(self.entries.remove(index))
    }

    /// 按原身份、原顺序与原启停状态恢复一条被移除的贡献。
    ///
    /// # Errors
    /// 身份已存在或与现有贡献顺序冲突时返回 `InvalidPatch`。
    pub fn restore(&mut self, contribution: PatchContribution<P>) -> Result<(), SemanticsError> {
        if self.index_of(contribution.id).is_some() {
            return Err(patch_error(format!("contribution {} already exists", contribution.id)));
        }
        if self.entries.iter().any(|entry| entry.sequence == contribution.sequence) {
            return Err(patch_error(format!("sequence {} already in use", contribution.sequence)));
        }
        self.next_id = self.next_id.max(contribution.id.0.saturating_add(1));
        self.next_sequence = self.next_sequence.max(contribution.sequence.saturating_add(1));
        self.entries.push(contribution);
        self.entries.sort_by_key(|entry| entry.sequence);
        Ok(())
    }

    /// 把一条贡献重绑到另一个目标；通道、载荷、顺序和启停保持不变。
    ///
    /// # Errors
    /// 未知身份返回 `InvalidPatch`。
    pub fn rebind(&mut self, id: PatchId, target: TargetKey) -> Result<TargetKey, SemanticsError> {
        let entry = self.entry_mut(id)?;
        Ok(std::mem::replace(&mut entry.target, target))
    }

    /// 按身份读取。
    #[must_use]
    pub fn get(&self, id: PatchId) -> Option<&PatchContribution<P>> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// 所有贡献，按提交顺序。
    pub fn iter(&self) -> impl Iterator<Item = &PatchContribution<P>> {
        self.entries.iter()
    }

    /// 启用的贡献，按提交顺序。
    pub fn enabled(&self) -> impl Iterator<Item = &PatchContribution<P>> {
        self.entries.iter().filter(|entry| entry.enabled)
    }

    /// 某一目标某一通道上启用的贡献，按提交顺序。
    pub fn enabled_for<'a>(
        &'a self,
        target: &'a TargetKey,
        channel: &'a ChannelKey,
    ) -> impl Iterator<Item = &'a PatchContribution<P>> + 'a {
        self.enabled().filter(move |entry| &entry.target == target && &entry.channel == channel)
    }

    /// 贡献总数（含停用）。
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否没有任何贡献。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn index_of(&self, id: PatchId) -> Option<usize> {
        self.entries.iter().position(|entry| entry.id == id)
    }

    fn entry_mut(&mut self, id: PatchId) -> Result<&mut PatchContribution<P>, SemanticsError> {
        let index = self.index_of(id).ok_or_else(|| patch_error(format!("no contribution {id}")))?;
        Ok(&mut self.entries[index])
    }
}

/// 一组受影响的目标通道及只读范围键。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactSet {
    targets: std::collections::BTreeMap<TargetKey, BTreeSet<ChannelKey>>,
    read_set: BTreeSet<String>,
    /// 需要作废的派生表示/观察缓存键。
    derived: BTreeSet<String>,
}

impl ImpactSet {
    /// 空影响集。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一个受影响的目标通道。
    pub fn record(&mut self, target: TargetKey, channel: ChannelKey) {
        self.targets.entry(target).or_default().insert(channel);
    }

    /// 记录一个只读依赖键；只读变化不会进入受影响目标。
    pub fn record_read(&mut self, key: impl Into<String>) {
        self.read_set.insert(key.into());
    }

    /// 记录一个需要作废的派生缓存键。
    pub fn invalidate(&mut self, key: impl Into<String>) {
        self.derived.insert(key.into());
    }

    /// 合并另一个影响集。
    pub fn merge(&mut self, other: &Self) {
        for (target, channels) in &other.targets {
            self.targets.entry(target.clone()).or_default().extend(channels.iter().cloned());
        }
        self.read_set.extend(other.read_set.iter().cloned());
        self.derived.extend(other.derived.iter().cloned());
    }

    /// 是否没有受影响目标与派生失效。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty() && self.derived.is_empty()
    }

    /// 受影响目标及其通道。
    pub fn targets(&self) -> impl Iterator<Item = (&TargetKey, &BTreeSet<ChannelKey>)> {
        self.targets.iter()
    }

    /// 某一目标是否受影响。
    #[must_use]
    pub fn contains_target(&self, target: &TargetKey) -> bool {
        self.targets.contains_key(target)
    }

    /// 只读依赖键。
    pub fn read_set(&self) -> impl Iterator<Item = &String> {
        self.read_set.iter()
    }

    /// 需要作废的派生缓存键。
    pub fn derived(&self) -> impl Iterator<Item = &String> {
        self.derived.iter()
    }
}

impl<P: PartialEq> PatchTable<P> {
    /// 当前启用贡献涉及的全部目标通道。
    #[must_use]
    pub fn active_impact(&self) -> ImpactSet {
        let mut impact = ImpactSet::new();
        for entry in self.enabled() {
            impact.record(entry.target.clone(), entry.channel.clone());
        }
        impact
    }

    /// 比较两份贡献表，只报告有效合成结果发生变化的 `(目标, 通道)`。
    ///
    /// 停用早期贡献但后续贡献仍给出相同最终结果时，对应目标通道不会进入
    /// 影响集；只改某一格只命中该格的目标键。
    #[must_use]
    pub fn diff(&self, before: &Self) -> ImpactSet {
        let mut impact = ImpactSet::new();
        let mut keys: BTreeSet<(&TargetKey, &ChannelKey)> = BTreeSet::new();
        keys.extend(self.enabled().map(|entry| (&entry.target, &entry.channel)));
        keys.extend(before.enabled().map(|entry| (&entry.target, &entry.channel)));
        for (target, channel) in keys {
            let now: Vec<&P> = self.enabled_for(target, channel).map(|entry| &entry.payload).collect();
            let then: Vec<&P> = before.enabled_for(target, channel).map(|entry| &entry.payload).collect();
            if now != then {
                impact.record(target.clone(), channel.clone());
            }
        }
        impact
    }
}