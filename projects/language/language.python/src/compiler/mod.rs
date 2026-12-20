//! Python 独立语言前端（AST → HIR → MIR → 解释器）。
//!
//! 本模块不依赖 Valkyrie、Lua 或 TypeScript 的前端/IR；用于作为 Boost
//! 公共基础设施的正则项，专门冲击任意精度整数、引用容器、负索引与
//! 动态真值假设。

pub(crate) mod hir;
pub(crate) mod mir;
pub mod provider;
pub mod residual;
pub mod runtime;
pub mod specialize;
pub mod target;

pub use provider::{
    PYTHON_EXCEPTION_LAYOUT_ID, PYTHON_LIST_LAYOUT_ID, PYTHON_OBJECT_LAYOUT_ID, PYTHON_RANGE_LAYOUT_ID, PythonOvmProvider,
};
pub use runtime::{BigInt, PythonError, PythonInterpreter, PythonValue, run_function};
pub use target::{
    PYTHON_PROVIDER_SYMBOLS, PythonOvmArtifact, PythonTarget, PythonTargetArtifact, PythonTargetBuiltin, PythonTargetConst,
    PythonTargetFunction, PythonTargetOp,
    PythonTargetPlan, TargetDispatchFailure, build_target_plan, dispatch_residual, dispatch_residual_to_ovm, lower_plan_to_ovm,
    specialize_to_ovm,
};
