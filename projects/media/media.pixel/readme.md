# media.pixel

索引像素画：调色板 `Palette`（默认 16 色暖色表与 hex 解析）、索引画布 `PixelCanvas`（line/rect/flood/replace 与最近邻放大）、sprite spec 重放入口 `render_sprite`、逐帧精灵表 `render_sheet` 与图块场景 `render_scene`。

| 入口 | 内容 |
|------|------|
| `render_sprite` | 单帧：尺寸、调色板、操作序列与导出倍率 |
| `render_sheet` | 多帧：每帧独立调色板，按网格排成一张精灵表并回报格子位置与帧率 |
| `render_scene` | 图块场景：一份调色板、可复用图块库与自下而上的层，按格摆放后导出 |
| `PixelProject` | 可往返工程：索引按十六进制串存盘，调色板与图层显示属性一并保存，读回来就是同一张图 |

- 编辑全程停留在 `Vec<u8>` 索引域，RGBA 展开只发生在导出边界（`to_bitmap` 产出 `media.image` 存储）。
- 0 号索引为透明索引；越界读回 0、越界写静默——flood 的回绕邻居推进依赖这对合同，不可单方面改成报错。
- 非法 hex 颜色是显式 `invalid_input` 错误（吸收自 OpenPixel 时的唯一有意修正）；调色板槽位越界写与未知索引读保持各自的既有语义。
- 只依赖 `media.types` 与 `media.image`；PNG 等编码归 `media.codec`，由调用侧组合，本 crate 不导入。
