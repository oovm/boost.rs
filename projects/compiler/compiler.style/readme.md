# compiler.style

把 SCSS 源文本求值为 CSS；纯标准库实现，不依赖外部样式编译器。

- 覆盖变量与词法作用域、`!default`/`!global`、嵌套与 `&`、选择器列表、插值 `#{}`、注释、声明与 `@media`/`@supports`/`@keyframes`/`@font-face` 等 at-rule。
- 覆盖 `@mixin`/`@include`/`@content`、`@if`/`@else if`/`@else`、`@each`、`@for`、`@while`、`@extend`、`@import`/`@use`/`@forward` 与内置颜色、数值、列表/map、字符串函数。
- 导入解析由调用方实现 [`Importer`] 提供，Boost 层不绑定具体文件系统布局；无法解析的导入、未定义变量或不支持的语法显式报错，不产出半份 CSS。
