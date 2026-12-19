# boost-error

`#[derive(boost_error::Error)]`：Boost 工作区自有的错误类型派生宏，只覆盖仓内
实际使用的 thiserror 子集，移除对外部 `thiserror` 的依赖。

支持的属性：

- `#[error("...")]`：消息字面量；元组字段用 `{0}`、`{1}`，命名字段用 `{field}`，
  支持 `:?`、`:#010x` 等标准格式说明符。
- `#[error(transparent)]`：Display 与 source 转发给唯一字段。
- 字段上的 `#[from]`：生成 `From<字段类型>`，同时作为错误 source。
- 字段上的 `#[source]`：声明错误 source。

只支持带字段的枚举；其它形态在编译期报告错误。
