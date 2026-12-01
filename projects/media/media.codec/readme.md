# media.codec

编解码汇聚点：各平台自带解码器（Windows 走 WIC / Media Foundation，macOS 走 ImageIO / AVFoundation / VideoToolbox，Linux 运行时 `dlopen` 系统 GStreamer）、portable 纯 Rust MP4 编码，以及 PNG 与 WAV 文件写出。

- 解码结果统一成 `media.image` 的 RGBA8 `Bitmap` 与按调用方请求采样率输出的立体声 float 采样。
- `write_png`、`write_wav` 与 `parse_wav_pcm16` 是唯一的图像 / 音频文件编码入口，raster 与 audio 不再内嵌编码。
- WAV 读取保留文件声明的采样率，供混音做输入合同校验，不做隐式重采样。
- 编码优先 AAC，本机没有 AAC 编码器时回落到 FLAC，不引入外部工具链。
- 路径必须绝对化：Media Foundation 不认相对路径。
- Linux 导入只用系统 GStreamer（`libgstreamer-1.0`、`libgstapp-1.0`），首次使用时 `dlopen`，不引入任何 Rust 依赖；缺少运行时时 `Capabilities` 如实报 `false`，编码仍走 portable 后端。
- macOS 的 AVFoundation 不认 portable 的 `jpeg` sample entry，因此视频帧先读 crate 自己写的 sample table，再把样本交给 ImageIO 解 JPEG；MJPEG 解码用的是系统能力，不是第三方解码器。
- 分层固定为 `MediaLibrary`（缓存/策略）→ `platform`（唯一接缝：打开视频、解图、解音频、能力探测）→ 每系统一个封装文件（`decode::win` / `macos` / `linux`）→ 系统库。新增平台只加一个封装文件和一个分派分支，调用方不感知底层框架。
