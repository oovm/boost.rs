//! 体素格编辑的贡献记录（54 · A2）。
//!
//! 每条涂色或清除是一条带 `目标格` 的 [`PatchContribution`]，而非直接改写
//! 输入快照。停用较早贡献不会让后续贡献失效；影响集按作用域与目标格计算，
//! 只改一格不会波及同一场景的其它格或另一份冻结格。

use std::collections::BTreeMap;

use geometry::Rgba;
use media_semantics::{ChannelKey, ImpactSet, PatchContribution, PatchId, PatchTable, TargetKey};
use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::input::{MaterialSpec, paint_source};
use crate::mesh::VoxelGrid;

fn error_of(error: impl std::fmt::Display) -> Error {
    Error::invalid_input(format!("voxel patches: {error}"))
}

/// 一次体素格编辑的领域载荷；作用位置由贡献的目标键给出。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum VoxelPatch {
    /// 按二选一色源涂一格。
    Paint {
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        material: Option<String>,
    },
    /// 清除一格。
    Clear,
}

/// 一个 Work/场景作用域内的体素贡献表。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoxelPatches {
    scope: String,
    table: PatchTable<VoxelPatch>,
}

impl Default for VoxelPatches {
    fn default() -> Self {
        Self::new("voxel").expect("default scope is non-empty")
    }
}

impl VoxelPatches {
    /// 新建一个作用域（通常是 Work 身份）的贡献表。
    ///
    /// # Errors
    /// 空作用域返回 `invalid_input`。
    pub fn new(scope: impl Into<String>) -> Result<Self, Error> {
        let scope = scope.into();
        if scope.trim().is_empty() {
            return Err(Error::invalid_input("voxel patches: scope must not be empty"));
        }
        Ok(Self { scope, table: PatchTable::new() })
    }

    /// 作用域名。
    #[must_use]
    pub fn scope(&self) -> &str {
        &self.scope
    }

    /// 底层贡献表。
    #[must_use]
    pub fn table(&self) -> &PatchTable<VoxelPatch> {
        &self.table
    }

    /// 某格的稳定目标键：`{scope}/cell/x,y,z`。
    ///
    /// # Errors
    /// 作用域为空时返回 `invalid_input`。
    pub fn cell_target(&self, at: [i32; 3]) -> Result<TargetKey, Error> {
        TargetKey::try_new(format!("{}/cell/{},{},{}", self.scope, at[0], at[1], at[2])).map_err(error_of)
    }

    fn channel() -> Result<ChannelKey, Error> {
        ChannelKey::try_new("voxel.cell").map_err(error_of)
    }

    /// 追加一条涂色贡献，返回其稳定身份。
    ///
    /// # Errors
    /// 目标键或贡献分配失败，或色源不是恰好一个时返回 `invalid_input`。
    pub fn paint(&mut self, at: [i32; 3], color: Option<&str>, material: Option<&str>) -> Result<PatchId, Error> {
        if color.is_some() == material.is_some() {
            return Err(Error::invalid_input(format!(
                "voxel patch at [{}, {}, {}]: needs exactly one of color or material",
                at[0], at[1], at[2]
            )));
        }
        self.table
            .add(
                self.cell_target(at)?,
                Self::channel()?,
                VoxelPatch::Paint { color: color.map(str::to_owned), material: material.map(str::to_owned) },
            )
            .map_err(error_of)
    }

    /// 追加一条清除贡献。
    ///
    /// # Errors
    /// 目标键或贡献分配失败时返回 `invalid_input`。
    pub fn clear(&mut self, at: [i32; 3]) -> Result<PatchId, Error> {
        self.table.add(self.cell_target(at)?, Self::channel()?, VoxelPatch::Clear).map_err(error_of)
    }

    /// 停用一条贡献；后续贡献继续生效。
    ///
    /// # Errors
    /// 未知身份返回 `invalid_input`。
    pub fn disable(&mut self, id: PatchId) -> Result<bool, Error> {
        self.table.disable(id).map_err(error_of)
    }

    /// 重新启用一条贡献。
    ///
    /// # Errors
    /// 未知身份返回 `invalid_input`。
    pub fn enable(&mut self, id: PatchId) -> Result<bool, Error> {
        self.table.enable(id).map_err(error_of)
    }

    /// 移除一条贡献并返回完整记录，供 [`VoxelPatches::restore`] 撤销。
    ///
    /// # Errors
    /// 未知身份返回 `invalid_input`。
    pub fn remove(&mut self, id: PatchId) -> Result<PatchContribution<VoxelPatch>, Error> {
        self.table.remove(id).map_err(error_of)
    }

    /// 按原身份、顺序与启停状态恢复贡献。
    ///
    /// # Errors
    /// 身份或顺序冲突时返回 `invalid_input`。
    pub fn restore(&mut self, contribution: PatchContribution<VoxelPatch>) -> Result<(), Error> {
        self.table.restore(contribution).map_err(error_of)
    }

    /// 把一条贡献重绑到另一格，载荷不变。
    ///
    /// # Errors
    /// 未知身份返回 `invalid_input`。
    pub fn rebind(&mut self, id: PatchId, at: [i32; 3]) -> Result<TargetKey, Error> {
        self.table.rebind(id, self.cell_target(at)?).map_err(error_of)
    }

    /// 与另一份贡献表比较，只报告有效结果变化的格。
    #[must_use]
    pub fn diff(&self, before: &Self) -> ImpactSet {
        self.table.diff(&before.table)
    }

    /// 当前启用贡献涉及的全部目标通道。
    #[must_use]
    pub fn active_impact(&self) -> ImpactSet {
        self.table.active_impact()
    }

    /// 在一份基格上按提交顺序合成全部启用贡献；冻结的基格不被修改。
    ///
    /// # Errors
    /// 目标键不可解析、色源非法或材质表非法时返回 `invalid_input`。
    pub fn apply(&self, base: &VoxelGrid, materials: &[MaterialSpec]) -> Result<(VoxelGrid, ImpactSet), Error> {
        let resolved = resolve_materials(materials)?;
        let mut grid = base.clone();
        for contribution in self.table.enabled() {
            let at = parse_cell(&contribution.target).ok_or_else(|| {
                Error::invalid_input(format!("voxel patches: malformed cell target `{}`", contribution.target.as_str()))
            })?;
            match &contribution.payload {
                VoxelPatch::Paint { color, material } => {
                    let (paint, emit) = paint_source(color, material, &resolved, "voxel patch cell ")?;
                    if emit {
                        grid.set_emissive(at, paint);
                    }
                    else {
                        grid.set(at, paint);
                    }
                }
                VoxelPatch::Clear => {
                    grid.remove(at);
                }
            }
        }
        Ok((grid, self.table.active_impact()))
    }
}

fn resolve_materials(materials: &[MaterialSpec]) -> Result<BTreeMap<String, (Rgba, bool)>, Error> {
    let mut resolved = BTreeMap::new();
    for (index, material) in materials.iter().enumerate() {
        if material.name.trim().is_empty() {
            return Err(Error::invalid_input(format!("material {index} needs a non-empty name")));
        }
        let color = geometry::parse(&material.color)
            .ok_or_else(|| Error::invalid_input(format!("material `{}` color '{}' is invalid", material.name, material.color)))?;
        if resolved.insert(material.name.clone(), (color, material.emit)).is_some() {
            return Err(Error::invalid_input(format!("material `{}` is declared twice", material.name)));
        }
    }
    Ok(resolved)
}

fn parse_cell(target: &TargetKey) -> Option<[i32; 3]> {
    let (_, cell) = target.as_str().split_once("/cell/")?;
    let mut parts = cell.split(',');
    let x = parts.next()?.parse().ok()?;
    let y = parts.next()?.parse().ok()?;
    let z = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some([x, y, z])
}