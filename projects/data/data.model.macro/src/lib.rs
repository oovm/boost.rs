//! `data-model` 类型映射派生宏。
//!
//! 提供 `ToData` / `FromData` 两个派生，读取既有的 `#[serde(...)]`（或 `#[data(...)]`）
//! 标注子集：`rename_all`、`rename_all_fields`、`rename`、`tag`、`content`、`untagged`、
//! `transparent`、`default`、`deny_unknown_fields`、`skip_serializing_if`、`skip`、
//! `skip_serializing`、`skip_deserializing`、`flatten`、`with`。
//!
//! 不支持的标注会直接报编译错误，避免静默改变线格式。

#![warn(missing_docs)]

mod attrs;
mod from_data;
mod rename;
mod to_data;

use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};

/// 派生 `data_model::ToData`。
#[proc_macro_derive(ToData, attributes(serde, data))]
pub fn derive_to_data(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    to_data::expand(&input).unwrap_or_else(|error| error.to_compile_error()).into()
}

/// 派生 `data_model::FromData`。
#[proc_macro_derive(FromData, attributes(serde, data))]
pub fn derive_from_data(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    from_data::expand(&input).unwrap_or_else(|error| error.to_compile_error()).into()
}
