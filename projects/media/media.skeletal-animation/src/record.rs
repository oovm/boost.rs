//! 骨架的书面形式：关节按名字互相指认，搭成骨架时一次校验。
//!
//! 文档要保存的是「作者写了什么」，不是求值用的编号：父级按名字给出，顺序即
//! 编号顺序。`Skeleton` 的编号是关节在骨架里的位置且永不删除，所以保存用声明、
//! 载入用 [`Skeleton::from_records`] 重建一遍，任何一条不合格都整份拒绝。

use serde::{Deserialize, Serialize};

use geometry::Vec3;
use media_types::Error;

use crate::{Hinge, JointRole, Skeleton};

/// 一个关节的书面声明；父级按名字给出。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JointRecord {
    /// 作者面名字，一份骨架内唯一。
    pub name: String,
    /// 父关节名字；根关节没有。
    #[serde(default)]
    pub parent: Option<String>,
    /// 头部位置，骨架空间，单位毫米。
    pub head: Vec3,
    /// 尾部位置，骨架空间，单位毫米。
    pub tail: Vec3,
    /// 上方向提示，只要不平行于骨轴。
    pub up: Vec3,
    /// 变形骨还是辅助骨。
    #[serde(default)]
    pub role: JointRole,
    /// 局部静置空间里的铰链限位。
    #[serde(default)]
    pub hinge: Option<Hinge>,
}

impl Skeleton {
    /// 按书面声明搭出骨架，父级必须排在子级之前。
    ///
    /// # Errors
    /// 名字为空或重复、父级不存在或排在其后、骨长为零、上方向与骨轴平行、
    /// 铰链轴为零。
    pub fn from_records(records: &[JointRecord]) -> Result<Self, Error> {
        let mut skeleton = Self::new();
        for (index, record) in records.iter().enumerate() {
            let parent = match &record.parent {
                None => None,
                Some(name) => Some(skeleton.joint_by_name(name).ok_or_else(|| {
                    Error::invalid_input(format!(
                        "joint {index} `{}` names the parent `{name}`, which is not declared before it",
                        record.name
                    ))
                })?),
            };
            let id = skeleton.add_joint(&record.name, parent, record.head, record.tail, record.up)?;
            if let Some(joint) = skeleton.joints.get_mut(id.0 as usize) {
                joint.role = record.role;
            }
            if let Some(hinge) = record.hinge {
                skeleton.set_hinge(id, hinge.axis, hinge.low, hinge.high)?;
            }
        }
        Ok(skeleton)
    }

    /// 还原成书面声明，顺序即编号顺序，可直接保存或再编辑。
    #[must_use]
    pub fn records(&self) -> Vec<JointRecord> {
        self.joints()
            .iter()
            .map(|joint| JointRecord {
                name: joint.name.clone(),
                parent: joint.parent.and_then(|id| self.joint(id)).map(|parent| parent.name.clone()),
                head: joint.head,
                tail: joint.tail,
                up: joint.up,
                role: joint.role,
                hinge: joint.hinge,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str, parent: Option<&str>, head: Vec3, tail: Vec3) -> JointRecord {
        JointRecord { name: name.to_owned(), parent: parent.map(str::to_owned), head, tail, up: [0.0, 0.0, 1.0], role: JointRole::Deform, hinge: None }
    }

    #[test]
    fn a_recorded_skeleton_round_trips_through_its_records() {
        let mut skeleton = Skeleton::new();
        let root = skeleton.add_joint("root", None, [0.0, 0.0, 0.0], [0.0, 100.0, 0.0], [0.0, 0.0, 1.0]).expect("a root");
        let child = skeleton.add_joint("child", Some(root), [0.0, 100.0, 0.0], [0.0, 200.0, 0.0], [0.0, 0.0, 1.0]).expect("a child");
        skeleton.set_hinge(child, [1.0, 0.0, 0.0], -30.0, 30.0).expect("a hinge");
        let records = skeleton.records();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].parent, None);
        assert_eq!(records[1].parent.as_deref(), Some("root"), "a parent is saved by name");
        assert!(records[1].hinge.is_some(), "a hinge survives the trip");
        let rebuilt = Skeleton::from_records(&records).expect("the same skeleton");
        assert_eq!(rebuilt.records(), records, "编号与名字都不变");
        assert_eq!(rebuilt.len(), 2);
    }

    #[test]
    fn a_parent_declared_after_its_child_is_refused() {
        let records = [record("child", Some("root"), [0.0, 100.0, 0.0], [0.0, 200.0, 0.0]), record("root", None, [0.0, 0.0, 0.0], [0.0, 100.0, 0.0])];
        let error = Skeleton::from_records(&records).expect_err("the parent comes later");
        assert!(error.message.contains("not declared before it"), "{}", error.message);
        let broken = [record("a", None, [0.0, 0.0, 0.0], [0.0, 1.0, 0.0]), record("a", None, [0.0, 0.0, 0.0], [0.0, 1.0, 0.0])];
        let error = Skeleton::from_records(&broken).expect_err("a name has to be unique");
        assert!(error.message.contains("already exists"), "{}", error.message);
        let flat = [record("a", None, [0.0, 0.0, 0.0], [0.0, 0.0, 0.0])];
        let error = Skeleton::from_records(&flat).expect_err("a zero-length bone is not a bone");
        assert!(error.message.contains("zero-length"), "{}", error.message);
    }

    #[test]
    fn a_role_survives_the_round_trip() {
        let records = [JointRecord {
            role: JointRole::Helper,
            ..record("aim", None, [0.0, 0.0, 0.0], [0.0, 50.0, 0.0])
        }];
        let skeleton = Skeleton::from_records(&records).expect("a helper");
        assert_eq!(skeleton.joints()[0].role, JointRole::Helper, "an aim bone stays a helper");
    }
}
