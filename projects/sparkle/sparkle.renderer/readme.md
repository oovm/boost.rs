# sparkle-renderer

Sparkle 的渲染抽象层：2D/3D 绘制列表、相机与视锥、帧上下文、纹理 ID 缓存、粒子与 UI 批次、宿主运行时契约。本包不包含 GPU 或窗口后端；具体设备提交由后续 `sparkle-renderer-wgpu` 之类的后端消费。
