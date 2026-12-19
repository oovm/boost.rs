# media.svg

SVG 输入与光栅化：`rasterize_svg_rgba` 返回 RGBA8 像素，`rasterize_svg_png` 返回 PNG 字节。

- 解析 `svg`/`g` 继承、路径与基本图形、颜色、`transform`、`viewBox`；解析 `defs`、`use`、`clipPath`、`mask`、`symbol` 引用与线性/径向渐变，并检测引用环与渐变环。
- 渲染使用 4× 超采样抗锯齿；PNG 容器、压缩与校验和由 `data.binary.png` 负责，本 crate 不重复实现。
- 不支持的 SVG 元素或无法解析的引用显式报错，不静默产出空白或错误图像。
