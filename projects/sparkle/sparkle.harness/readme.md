# sparkle-harness

`sparkle` 无头测试、观察、回放、调试、报告与多游戏调度库。定位是「实验层」：执行、唯一时钟、步数、追帧上限、相位顺序、脚本调度与退出语义归 `sparkle-runtime`，本 crate 只管理虚拟时间组织、输入、断言、证据与失败包。

## 合同

- 执行路径：`HeadlessDriver` 只经 `Runtime::begin_frame` / `Runtime::run_next_phase` 推进，不创建窗口、不初始化 GPU、不实现第二套 ECS 或时钟。
- 相位顺序：逻辑步内为 `Input -> Systems -> ScriptEvents -> CommandCommit`，视觉帧末为 `FrameEnd -> DrawPrepare`。零步帧仍执行 `FrameEnd` 与 `DrawPrepare`。
- 输入：按键、指针、轴与产品命令按逻辑步（1 起始）在 `Systems` 之前交付；原始输入与产品命令不得混用；输入恰好交付一次。
- 观测：`Inspectors` 把稳定字段名映射到从权威 `World` 读取的类型化 `ProbeValue`；每个相位记录一条观测，进入有界环形缓冲并统计丢弃数。
- 断言：按步提交后字段、结束时字段、退出码与无运行失败四类；失败给出按步、相位、字段的首次差异与失败现场包。
- 回放：录制实际交付输入与逐相位观测，新运行时回放后线性扫描首次差异，不对非单调差异二分。
- 调试：在安全点（相位边界）暂停，支持步、相位、脚本事件、字段变化与脚本错误断点，单步推进一个逻辑步，恢复不重复交付输入。
- 报告：`passed`、`assertion_failed`、`crashed`、`timed_out`、`blocked`、`unsupported`、`skipped`、`cancelled` 互斥，输出紧凑 JSON。失败现场包内嵌完整用例规格、实际交付输入与逐相位观测，可直接用于复跑、首差比较与调试现场恢复。
- 失败恢复：`recording_from_report_json` 从失败报告恢复会话录制，`replay_from_report_json` 重放并定位首次差异，`debug_session_from_report` 用恢复的输入建立断点与单步会话；身份不一致时拒绝调试或报告 `blocked`。
- 能力边界：`run_scenario` 支持 `sim` 与 `frame`；`audio`、`desktop`、`device`、`install` 明确返回 `unsupported`，不伪造成功。`TestMode::Offscreen` 通过 `run_offscreen_scenario`（二维）或 `run_scene3d_scenario`（正式三维 `ResidentScene`）执行真实 GPU 读回；无可用 GPU 时显式失败，不得当作通过。
- 离屏证据：二维与三维捕获记录都绑定设备身份、连续 `submit_seq`/`readback_seq`、渲染前后一致的 `AuthoritativeSnapshot` 与可选 PNG；三维还同时读回颜色、对象 ID 与深度三目标摘要，缺探针、空画面、陈旧提交、未知对象 ID 或深度/ID 不一致均判失败。旧 `Offscreen3dScene` 设备探针不作为正式三维场景渲染合同。
- 三维材质：`Scene3dGeometry` 可带每顶点 UV，`Scene3dMaterial` 可带 RGBA8 纹理（重复线性采样，与 `rgba` 相乘）与 `0..=1` 的 alpha cutoff；校验拒绝 UV 数量不匹配、非法 cutoff、空纹理或字节数不符，DX12 后端上传纹理、建 SRV 堆与静态采样器并逐材质绑定。
- 清单：`Catalog` 读取 `sparkle.harness.catalog/v1` 产品清单，只导入清单不导入产品库；校验重复身份、空套件、未声明模式与未知依赖，默认只规划无设备批处理模式。
- 协议：调度器为每个任务写 `sparkle.harness.protocol/v1` 请求文件，worker 以 `--request <path>` 接收并先校验协议版本。版本不兼容的任务在启动子进程前直接报告 `unsupported`。用例可声明 `env:` 或 `file:` 前置输入，缺失时报告 `blocked`。
- 零窗口外部观测：Windows 上 `WindowObserver` 在独立线程安装进程外 WinEvent 钩子，按进程树过滤并记录创建、显示、隐藏与销毁事件，覆盖隐藏、瞬时与子进程窗口；其他平台明确返回 `unsupported`，不把进程自报计数当作零窗口证明。
- 命令层：`cli` 模块解析 `spark test`、`spark debug`、`spark replay`、`spark diff` 的参数并执行：`test --catalog` 走清单与调度器，`test --game` 走场景解析器，`debug/replay/diff` 从失败报告恢复现场；支持紧凑 JSON 输出与 0 成功/1 失败/2 参数错误退出码语义。现有 `spark` 可执行入口接线待接入。

## 模块

- `scenario`：产品与用例身份、测试模式、能力声明、帧计划、输入通道与期望。
- `driver`：无头驱动、相位推进、观测采集、场景报告入口。
- `observe`：类型化探针值、探针集合、相位观测记录与帧级权威状态快照。
- `offscreen` / `scene3d`：二维与正式三维无窗口离屏场景、GPU 提交身份、权威快照绑定与三目标证据。
- `offscreen3d`：旧三维设备探针（深度/对象 ID 合同测试）；不替代 `scene3d` 正式场景。
- `replay`：录制、回放与首次差异。
- `debug`：断点、单步与只读检查。
- `report`：结论状态、断言结果、失败现场包与 JSON 输出。
- `schedule`：依赖顺序、有界队列槽位、独立子进程隔离、超时终止、失败现场保存与汇总报告。
- `catalog`：产品清单解析、校验、任务展开与按清单启动 worker。
- `protocol`：版本化 worker 请求的序列化、解析与兼容性校验。
- `window`：Windows 进程树外窗口事件观察器，以及非 Windows 的显式不支持返回。
- `cli`：`spark` 子命令参数解析、场景解析器约定、调度/调试/回放/差分执行与结构化输出。

## 调度

`run_schedule` 通过 `WorkerLauncher` 为每个任务构造独立子进程命令。CPU 无头队列默认 4 槽，离屏 GPU 队列每设备 1 槽，实机专项队列默认 0 槽（不启动窗口）。单个任务崩溃或超时由调度器回收并合成结构化报告，不影响其他任务。成功任务只保留摘要并清理临时报告，失败任务把报告保存在工作目录的 `failures/` 下。

任务可声明前置依赖；前置未通过时下游显式 `skipped`。`select_affected` 按共享组件筛选受影响游戏，共享运行时变更时返回全量任务。

`src/bin/sparkle-harness-worker.rs` 是调度器测试与消费方使用的内部 worker 入口，不是独立用户程序。正式用户入口仍为 `spark` 命令及其子命令。

## 验证

```text
cargo test -p sparkle-runtime -p sparkle-harness --locked
```

- `sparkle-runtime`：输入步数与沿计数、30/60/144 Hz 组织下权威结果一致、零步帧、一帧多步、追帧丢弃、同刻按放、混用拒绝、脚本事件、退出与相位记录。
- `sparkle-harness`：通过/断言失败/阻塞/不支持报告、观测相位与容量、失败包内嵌可复跑规格、输入与观测并支持重放和断点调试恢复、录制回放首次差异、各类断点与单步、依赖与槽位、清单校验与协议版本拒绝、百任务容量验收（96 通过 + 1 断言失败 + 1 崩溃 + 1 超时 + 1 阻塞，窗口 0，遗留子进程 0，丢失报告 0，峰值并发不超过 4）。
- 窗口外部观测（Windows）：隐藏、可见、短时窗口与 PowerShell 子进程窗口均由进程外观察器记录；非 Windows 返回不支持。
- 命令层：四类子命令参数解析与非法参数拒绝；直接场景测试通过/断言失败与报告落盘；失败报告恢复调试断点/单步/字段检查、回放、截断重放与同版本/漂移版本首差；`test --catalog` 经真实 worker 执行并按失败返回非零退出码。
- 离屏与三维统一：真实 DX12 下二维 127×73 非对齐读回与 PNG 连续提交；正式三维 `ResidentScene` 以 64×48 三角形夹具验证近实例颜色/对象 ID/深度胜出、PNG 与权威快照绑定；负例覆盖空白画面、深度/ID 不一致、未知对象 ID、设备身份不符、陈旧/未配对序号、缺探针与旧二维场景冒充三维。