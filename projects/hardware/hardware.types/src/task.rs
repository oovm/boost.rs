use std::collections::BTreeMap;

use crate::{
    ids::{ShaderId, TaskId},
    objective::{Objective, Priority},
};

#[derive(Debug, Clone, PartialEq, Eq, data_model::ToData, data_model::FromData)]
pub enum TaskKind {
    Raster,
    Dispatch,
    /// Write a constant into a buffer (CPU reference path).
    Fill,
    MatMul,
    RtTrace,
    Copy,
    Custom(String),
}

/// Grid / tile sizing strategy. Backends may auto-tune when set to `Auto`.
#[derive(Debug, Clone, PartialEq, Default, data_model::ToData, data_model::FromData)]
pub enum Dispatch {
    #[default]
    Auto,
    Explicit {
        x: u32,
        y: u32,
        z: u32,
    },
}

#[derive(Debug, Clone, PartialEq, data_model::ToData, data_model::FromData)]
pub struct TaskNode {
    pub id: TaskId,
    pub kind: TaskKind,
    pub shader: ShaderId,
    pub params: BTreeMap<String, ParamValue>,
    pub dispatch: Dispatch,
    pub objective: Objective,
    pub priority: Priority,
}

#[derive(Debug, Clone, PartialEq, data_model::ToData, data_model::FromData)]
#[serde(untagged)]
pub enum ParamValue {
    Bool(bool),
    I64(i64),
    F64(f64),
    Str(String),
    /// 序列化的通用 UCF 程序正文及其绑定指纹。
    Program {
        version: u32,
        hash: u64,
        body: String,
    },
}
