//! 体素装配：中立 Definition / Use 身份接到体素领域（54 · A1）。
//!
//! [`VoxelSpec`] 仍是宿主线格式；本模块把“零件定义”和“一次摆放”分开：
//! 共享定义修订由 [`DefinitionCatalog`] 持有且不可变，摆放身份由 [`UseTable`]
//! 分配且删除后永不复用。求值时按使用身份顺序把每个使用展开为
//! [`VoxelInstance`] 再交给 [`VoxelSpec::grid`]，不另写一套展开规则。

use std::collections::BTreeMap;

use media_semantics::{
    DefinitionCatalog, DefinitionKey, DefinitionRef, MigrationReport, RunState, UseId, UseTable, diagnose,
};
use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::input::{EditSpec, MaterialSpec, VoxelEntry, VoxelInstance, VoxelSpec};
use crate::mesh::VoxelGrid;

fn unit_scale() -> [u32; 3] {
    [1, 1, 1]
}

/// 一次摆放的变换：平移、绕原点整 90 度旋转与每轴整数缩放。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoxelPlacement {
    /// 实例原点；缺省为零。
    #[serde(default)]
    pub at: [i32; 3],
    /// 每个轴绕原点旋转的 90 度圈数。
    #[serde(default)]
    pub turns: [u8; 3],
    /// 每轴整数缩放，缺省 1。
    #[serde(default = "unit_scale")]
    pub scale: [u32; 3],
}

impl Default for VoxelPlacement {
    fn default() -> Self {
        Self { at: [0; 3], turns: [0; 3], scale: unit_scale() }
    }
}

/// 一份不可变的体素零件内容。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoxelPart {
    /// 零件局部格。
    pub voxels: Vec<VoxelEntry>,
}

fn semantics_error(error: impl std::fmt::Display) -> Error {
    Error::invalid_input(format!("voxel assembly: {error}"))
}

/// 以中立身份持有的体素场景：共享零件定义 + 稳定使用身份 + 摆放。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoxelScene {
    /// 预览宽度；缺省沿用宿主合同。
    #[serde(default)]
    pub width: Option<u32>,
    /// 预览高度；缺省沿用宿主合同。
    #[serde(default)]
    pub height: Option<u32>,
    /// 预览背景；缺省沿用宿主合同。
    #[serde(default)]
    pub background: Option<String>,
    /// 直接落格的顶层体素。
    #[serde(default)]
    pub voxels: Vec<VoxelEntry>,
    /// 命名材质表。
    #[serde(default)]
    pub materials: Vec<MaterialSpec>,
    /// 网格操作（时间过滤仍由 [`VoxelSpec`] 执行）。
    #[serde(default)]
    pub edits: Vec<EditSpec>,
    /// 不可变零件定义的全部修订。
    pub catalog: DefinitionCatalog<VoxelPart>,
    /// 稳定使用表。
    pub uses: UseTable,
    /// 每个使用的摆放，按使用身份索引。
    #[serde(default)]
    pub placements: BTreeMap<String, VoxelPlacement>,
}

impl VoxelScene {
    /// 空场景。
    #[must_use]
    pub fn new() -> Self {
        Self {
            width: None,
            height: None,
            background: None,
            voxels: Vec::new(),
            materials: Vec::new(),
            edits: Vec::new(),
            catalog: DefinitionCatalog::new(),
            uses: UseTable::new(),
            placements: BTreeMap::new(),
        }
    }

    /// 把旧线格式 [`VoxelSpec`] 接入中立身份：每个内联实例发布为
    /// `inline/instance-{index}` 的定义修订 1，并获得新的稳定使用身份。
    ///
    /// # Errors
    /// 输入带非法定义键时返回 `invalid_input`。
    pub fn open(spec: VoxelSpec) -> Result<Self, Error> {
        let mut scene = Self {
            width: spec.width,
            height: spec.height,
            background: spec.background,
            voxels: spec.voxels,
            materials: spec.materials,
            edits: spec.edits,
            ..Self::new()
        };
        for (index, instance) in spec.instances.into_iter().enumerate() {
            let key = DefinitionKey::try_new(format!("inline/instance-{index}")).map_err(semantics_error)?;
            let reference = scene.catalog.publish(key, VoxelPart { voxels: instance.voxels }).map_err(semantics_error)?;
            let placement = VoxelPlacement { at: instance.at, turns: instance.turns, scale: instance.scale };
            scene.place(format!("instance {index}"), &reference, placement)?;
        }
        Ok(scene)
    }

    /// 发布一份新零件定义修订。
    ///
    /// # Errors
    /// 空定义键或修订溢出时返回 `invalid_input`。
    pub fn define(&mut self, key: &str, voxels: Vec<VoxelEntry>) -> Result<DefinitionRef, Error> {
        let key = DefinitionKey::try_new(key).map_err(semantics_error)?;
        self.catalog.publish(key, VoxelPart { voxels }).map_err(semantics_error)
    }

    /// 摆放一份已存在的定义修订，返回新的稳定使用身份。
    ///
    /// # Errors
    /// 定义修订不存在时拒绝，而不是猜测最近的修订。
    pub fn place(
        &mut self,
        name: impl Into<String>,
        reference: &DefinitionRef,
        placement: VoxelPlacement,
    ) -> Result<UseId, Error> {
        if self.catalog.get(reference).is_none() {
            return Err(Error::invalid_input(format!(
                "voxel assembly: unknown definition {} revision {}",
                reference.key,
                reference.revision.get()
            )));
        }
        let id = self.uses.insert(name, None, reference.clone()).map_err(semantics_error)?;
        self.placements.insert(id.get().to_string(), placement);
        Ok(id)
    }

    /// 复制一个使用：新的身份、同一父级与同一摆放，后续各自独立。
    ///
    /// # Errors
    /// 未知使用或身份耗尽时拒绝。
    pub fn duplicate(&mut self, id: UseId) -> Result<UseId, Error> {
        let copy = self.uses.duplicate(id).map_err(semantics_error)?;
        let placement = self.placements.get(&id.get().to_string()).copied().unwrap_or_default();
        self.placements.insert(copy.get().to_string(), placement);
        Ok(copy)
    }

    /// 只把 `id` 重绑到另一份定义修订；共享同一旧定义的其它使用保持不变。
    ///
    /// # Errors
    /// 未知使用或定义修订不存在时拒绝。
    pub fn rebind(&mut self, id: UseId, reference: &DefinitionRef) -> Result<(), Error> {
        if self.catalog.get(reference).is_none() {
            return Err(Error::invalid_input(format!(
                "voxel assembly: unknown definition {} revision {}",
                reference.key,
                reference.revision.get()
            )));
        }
        self.uses.rebind(id, reference.clone()).map_err(semantics_error)?;
        Ok(())
    }

    /// 删除一个叶子使用；身份退休、不复用，摆放一并删除。
    ///
    /// # Errors
    /// 未知使用或仍有子使用时拒绝。
    pub fn remove(&mut self, id: UseId) -> Result<(), Error> {
        self.uses.remove(id).map_err(semantics_error)?;
        self.placements.remove(&id.get().to_string());
        Ok(())
    }

    /// 检查所有使用是否指向存在的定义修订、是否落后于最新修订。
    #[must_use]
    pub fn diagnose(&self) -> MigrationReport {
        diagnose(&self.uses, &self.catalog)
    }

    /// 把当前使用展开成旧线格式求值输入；逐使用解析定义修订，不静默升级。
    ///
    /// # Errors
    /// 任一使用指向缺失的定义修订时返回 `invalid_input`。
    pub fn to_spec(&self) -> Result<VoxelSpec, Error> {
        let mut instances = Vec::with_capacity(self.uses.len());
        for record in self.uses.iter() {
            let entry = self.catalog.get(&record.definition).ok_or_else(|| {
                Error::invalid_input(format!(
                    "voxel assembly: use {} points at missing definition {} revision {}",
                    record.id,
                    record.definition.key,
                    record.definition.revision.get()
                ))
            })?;
            let placement = self.placements.get(&record.id.get().to_string()).copied().unwrap_or_default();
            instances.push(VoxelInstance {
                at: placement.at,
                turns: placement.turns,
                scale: placement.scale,
                voxels: entry.content.voxels.clone(),
            });
        }
        Ok(VoxelSpec {
            width: self.width,
            height: self.height,
            background: self.background.clone(),
            voxels: self.voxels.clone(),
            instances,
            materials: self.materials.clone(),
            edits: self.edits.clone(),
        })
    }

    /// 求值所有操作生效时的体素格。
    ///
    /// # Errors
    /// 与 [`VoxelSpec::grid`] 相同，另含缺失定义修订。
    pub fn grid(&self) -> Result<VoxelGrid, Error> {
        self.to_spec()?.grid()
    }

    /// 只让 `at <= seconds` 的操作生效时求值。
    ///
    /// # Errors
    /// 与 [`VoxelSpec::grid_at`] 相同，另含缺失定义修订。
    pub fn grid_at(&self, seconds: f32) -> Result<VoxelGrid, Error> {
        self.to_spec()?.grid_at(seconds)
    }

    /// 按显式 [`RunState`] 的时间检查点求值；纯观察，不推进状态或修改场景。
    ///
    /// # Errors
    /// 与 [`VoxelScene::grid_at`] 相同。
    pub fn grid_for_state(&self, state: &RunState) -> Result<VoxelGrid, Error> {
        self.grid_at(state.time.millis() as f32 / 1000.0)
    }
}

impl Default for VoxelScene {
    fn default() -> Self {
        Self::new()
    }
}
