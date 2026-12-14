# plotter-svg

Plotter 唯一的 SVG 写出内核。数值格式化、XML 转义、颜色 CSS、属性装配、
图元与文档结构只在这里维护一份。

`plotter-scene`（文档场景 `DisplayScene`）与 `plotter.renderer.svg`
（绘图场景 `plotter-view::Scene`）都通过本 crate 序列化 SVG；
领域策略（语义 ID、主题、投影、深度排序）留在各自的调用方。
