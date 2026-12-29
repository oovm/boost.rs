# sparkle-input

Sparkle 的帧输入公共包。它只描述输入状态，不依赖窗口后端、GPU 或脚本运行时：

- `Input`：键鼠持有态、帧边沿、鼠标位置/增量/滚轮、文本与 IME 预编辑，以及第一只手柄快照；
- `ActionMap`：动作名到多颗键、鼠标键或手柄按钮的映射；
- `GamepadFrame`、`MoveBindings` 与双摇杆读取辅助。

帧模型：宿主在每帧开始时调用 `Input::begin_frame` 清空边沿与瞬时量，再写入本帧事件；游戏系统在帧内只做只读查询。
