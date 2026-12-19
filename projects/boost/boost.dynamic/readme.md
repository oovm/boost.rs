# boost-dynamic

Boost 自有的动态库加载最小封装，替代外部 `libloading`：

- Windows 使用 `LoadLibraryW` / `GetProcAddress` / `FreeLibrary`；
- Unix 使用 `dlopen` / `dlsym` / `dlclose`。

只覆盖 Boost 硬件后端和语言原生测试用到的 `Library::new`、`Library::get` 与
`Symbol` 解引用子集；不暴露外部库的泛型扩展接口。
