# media.audio

音轨计划与混音：mixer 消费中立的 `AudioPlan`（显式采样率、声道、时长、帧放置与音量），合成 pad / pluck BGM，渲染 `media.synthesis` 的八族音效，混入制作端交来的成品歌声、旁白与带 fade 的导入片段。

- 不认识场景：场景 `AudioSpec` 由调用方（render 层）lowering 成 `AudioPlan`。
- 音效算法不在本 crate：`SfxRequest` 只做「family 或 preset + 覆盖参数」的解析（`kind` 与 `preset` 同时给出是显式错误，未知名称是 `invalid_input`），渲染由 `media.synthesis` 完成。
- 乐器/节奏型同理：`InstrumentRequest` 与 `PatternRequest` 只解析名称与参数，渲染分别由 `media.synthesis::render_instrument` / `render_pattern` 完成；未知乐器、互斥的 preset/tracks、越界步表都是显式错误。
- 歌声制作不在本 crate：`VoicePlacement` 只带制作端（`media.voice`）按合同采样率渲染好的成品立体声帧与放置位置/轨音量，本 crate 不依赖 `media.voice`，更不携带其云端与密码依赖。
- 随机流唯一合同是 `media.digital-signal-processing::Rng`：`synth_plucks` 与全部音效共用，不存在第二套随机设施。
- 采样率与声道是输入合同：合成与写出之间不做隐式重采样，旁白采样率不符即报错。
- 旁白只留接口：给定 WAV 就混入，不生成语音。导入片段支持 `fade_in_frames` / `fade_out_frames` 线性淡入淡出（帧基，经 `TimeBase` 推导）。
- 歌曲分析也在此：`analysis::analyze_wav` / `analyze_mono` 把 PCM16、PCM24 或 float32 WAV 读成 `SongProfile`（BPM、拍偏移、每小节能量分段）。短时能量 → 起音强度 → 自相关测速 → 拍相位 → 按小节分段，全部确定性，无随机源、无训练模型；解码走 `media.codec`，其他容器显式拒绝。
