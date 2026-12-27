# sparkle-ecs

`sparkle` 实体、组件存储、资源与系统调度的基础所有者。

- `Entity` 为槽位加世代句柄，销毁后旧句柄失效。
- `HandleStore<T>` 以 `sparkle-types` 的 `ResourceHandle` 作为唯一键类型，支持跨包直接传递资源句柄。
- 仅依赖 `sparkle-types`，无窗口、GPU、脚本 JIT 或 Node 强制依赖。
