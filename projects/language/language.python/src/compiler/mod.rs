//! Python 独立语言前端（AST → HIR → MIR → 解释器）。
//!
//! 本模块不依赖 Valkyrie、Lua 或 TypeScript 的前端/IR；用于作为 Boost
//! 公共基础设施的正则项，专门冲击任意精度整数、引用容器、负索引与
//! 动态真值假设。

pub(crate) mod hir;
pub(crate) mod mir;
pub mod residual;
pub mod runtime;
pub mod specialize;

pub use runtime::{BigInt, PythonError, PythonInterpreter, PythonValue, run_function};
