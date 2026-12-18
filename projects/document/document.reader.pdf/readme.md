# document-reader-pdf

PDF 页面的阅读渲染器：把一页内容流解释为 `plotter-scene` 的 `DisplayScene`，序列化为 SVG，同时输出每个文字段的精确几何（`TextRun`/`CharBox`），供阅读器做选区、搜索定位与批注锚点。

与 `document-renderer-pdf`（文档 → PDF 的输出后端）方向相反：本 crate 是 PDF → 场景/ SVG 的输入渲染。对象模型、流过滤器与页面树来自 `data-binary-pdf`；图像 XObject 的解码复用 `document-pdf::image_payload`。

## 能力边界（v1，诚实子集）

- 图形状态：`q/Q`、`cm`、线宽/虚线、`DeviceGray/RGB/CMYK/ICCBased` 颜色、`ExtGState` 的 `LW/D/CA/ca/Font`。
- 路径：`m l c v y re h`，绘制 `n S s f F f* B B* b b*`；`f*` 以 nonzero 近似并记入 loss。
- 裁剪：`W/W*` 矩形精确，非矩形取包围盒近似并记入 loss。
- 文字：`Tf/Tj/TJ/'/"/Td/TD/Tm/T*/TL/Tc/Tw/Tz/Tr`；简单字体支持 `WinAnsi/PDFDoc/Standard` 编码与 `/Differences` 常见字形名；`Type0 Identity-H` 依赖 `/ToUnicode` 还原 Unicode，缺失时跳过该字体文字并记 loss。渲染模式 3（隐形文字）仍输出几何，供扫描件搜索层使用。
- XObject：`Form` 递归（深度与环保护），`Image` 以 data URI 内嵌（JPEG 直通、Flate→PNG）。
- 不支持并记 loss：加密文档、`BI` 内联图像、Pattern/Separation/DeviceN 着色、Type0 非 Identity 编码。

每个跳过的能力都会出现在 `RenderedPage::losses`，渲染器从不伪造内容。
