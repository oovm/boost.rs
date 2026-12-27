# sparkle-runtime

`sparkle` 正式运行时内核：固定步时钟、相位管线、输入沿、脚本事件、命令提交与帧末刷新。

- `FixedClock` 用整数累加器按 `dt_ns * hz` 计算子步，避免浮点漂移，并支持每帧最大追帧步数。
- 相位顺序固定为 `Input → Systems → ScriptEvents → CommandCommit`（每个逻辑步）再 `FrameEnd → DrawPrepare`（每个视觉帧，含零步帧）。
- 权威状态只在 `World` 内修改。观察记录默认关闭，开启后按相位写入有界环形缓冲，不在下一步清空。
- 不依赖窗口、GPU、脚本 JIT 或 Node，桌面后端与无头驱动共用同一 `Runtime::frame` / 相位推进路径。