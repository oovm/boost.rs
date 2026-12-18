//! 音频设备播放：平台无关的游标规划与 Windows waveOut 后端。
//!
//! 播放头只用设备实际呈现的位置校准：`PlaybackStatus::position_frame` 来自
//! `waveOutGetPosition` 返回的已播放字节数换算，不读取墙上时钟；`buffered_frames`
//! 是已写入设备缓冲但尚未呈现的领先帧数，不能计入当前播放头。
//! 区间循环、暂停保持与跳转后的旧缓冲清空都在游标与设备层完成。

use std::time::Duration;

use media_types::Error;

/// 播放会话的逻辑状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackState {
    /// 尚未开始或已停止。
    Stopped,
    /// 设备正在呈现采样。
    Playing,
    /// 已暂停，已提交缓冲保持原位。
    Paused,
    /// 非循环播放已走完所有采样，等待停止或跳转。
    Finished,
}

/// 源帧坐标下的区间循环，`end` 为开区间。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoopRange {
    /// 循环起点帧（含）。
    pub start: usize,
    /// 循环终点帧（不含）。
    pub end: usize,
}

impl LoopRange {
    /// 校验循环区间落在源帧总数内且非空。
    ///
    /// # Errors
    /// `start >= end`、`end > total_frames` 或区间为空时返回 `invalid_input`。
    pub fn new(start: usize, end: usize, total_frames: usize) -> Result<Self, Error> {
        if start >= end || end > total_frames {
            return Err(Error::invalid_input(format!(
                "loop range {start}..{end} must sit inside 0..{total_frames} with start < end"
            )));
        }
        Ok(Self { start, end })
    }

    fn span(self) -> (usize, usize) {
        (self.start, self.end)
    }
}

/// 源帧只有一个游标：决定每次设备缓冲要搬运哪些源帧，负责区间回绕与结束判定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaybackCursor {
    total_frames: usize,
    frame: usize,
    loop_range: Option<(usize, usize)>,
    finished: bool,
}

impl PlaybackCursor {
    /// 从 `start_frame` 开始建立游标，可选一个区间循环。
    ///
    /// # Errors
    /// `start_frame >= total_frames` 或循环区间非法时返回 `invalid_input`。
    pub fn new(total_frames: usize, start_frame: usize, loop_range: Option<LoopRange>) -> Result<Self, Error> {
        if total_frames == 0 || start_frame >= total_frames {
            return Err(Error::invalid_input(format!(
                "start frame {start_frame} must sit inside 0..{total_frames}"
            )));
        }
        let loop_range = loop_range.map(LoopRange::span).transpose_range(total_frames)?;
        let mut cursor = Self { total_frames, frame: start_frame, loop_range, finished: false };
        if cursor.loop_range.is_some_and(|(_, end)| cursor.frame >= end) {
            cursor.frame = cursor.loop_range.expect("checked").0;
        }
        Ok(cursor)
    }

    /// 当前即将搬运的源帧。
    #[must_use]
    pub fn position(&self) -> usize {
        self.frame
    }

    /// 是否已经走到非循环末尾。
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// 当前循环区间。
    #[must_use]
    pub fn loop_range(&self) -> Option<(usize, usize)> {
        self.loop_range
    }

    /// 更换或取消循环区间；取消后从当前帧继续到源帧末尾。
    ///
    /// # Errors
    /// 区间非法时返回 `invalid_input`。
    pub fn set_loop(&mut self, loop_range: Option<LoopRange>) -> Result<(), Error> {
        self.loop_range = loop_range.map(LoopRange::span).transpose_range(self.total_frames)?;
        if self.loop_range.is_some_and(|(_, end)| self.frame >= end) {
            self.frame = self.loop_range.expect("checked").0;
        }
        self.finished = false;
        Ok(())
    }

    /// 跳到指定源帧；开启循环时若落在循环终点之后则回到循环起点。
    ///
    /// # Errors
    /// 目标帧超出源帧范围时返回 `invalid_input`。
    pub fn seek(&mut self, frame: usize) -> Result<(), Error> {
        if frame >= self.total_frames {
            return Err(Error::invalid_input(format!("seek frame {frame} must sit inside 0..{}", self.total_frames)));
        }
        self.frame = frame;
        if self.loop_range.is_some_and(|(_, end)| self.frame >= end) {
            self.frame = self.loop_range.expect("checked").0;
        }
        self.finished = false;
        Ok(())
    }

    /// 取下最多 `frames` 个源帧号；循环时自动回绕，非循环末尾返回不足一帧的余量。
    #[must_use]
    pub fn next_chunk(&mut self, frames: usize) -> Vec<usize> {
        let mut out = Vec::with_capacity(frames);
        if self.finished || frames == 0 {
            return out;
        }
        while out.len() < frames {
            if let Some((start, end)) = self.loop_range {
                if self.frame >= end {
                    self.frame = start;
                }
            }
            else if self.frame >= self.total_frames {
                self.finished = true;
                break;
            }
            out.push(self.frame);
            self.frame += 1;
            if self.frame >= self.total_frames {
                if let Some((start, _)) = self.loop_range {
                    self.frame = start;
                }
                else {
                    self.finished = true;
                    break;
                }
            }
        }
        out
    }
}

trait TransposeRange {
    fn transpose_range(self, total_frames: usize) -> Result<Option<(usize, usize)>, Error>;
}

impl TransposeRange for Option<(usize, usize)> {
    fn transpose_range(self, total_frames: usize) -> Result<Option<(usize, usize)>, Error> {
        match self {
            None => Ok(None),
            Some((start, end)) => Ok(Some(LoopRange::new(start, end, total_frames)?.span())),
        }
    }
}

/// 已呈现位置相对设备缓冲领先量的状态快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaybackStatus {
    /// 逻辑播放状态。
    pub state: PlaybackState,
    /// 设备已呈现的源帧位置。
    pub position_frame: usize,
    /// 源帧总数。
    pub total_frames: usize,
    /// 当前循环区间。
    pub loop_range: Option<LoopRange>,
    /// 已写入设备但尚未呈现的领先帧数。
    pub buffered_frames: usize,
    /// 非循环播放是否已经走完。
    pub finished: bool,
    /// 设备线程记录的最近一次错误。
    pub error: Option<String>,
}

impl PlaybackStatus {
    /// 组合当前状态。
    #[must_use]
    pub fn new(
        state: PlaybackState,
        position_frame: usize,
        total_frames: usize,
        loop_range: Option<LoopRange>,
        buffered_frames: usize,
        finished: bool,
        error: Option<String>,
    ) -> Self {
        Self { state, position_frame, total_frames, loop_range, buffered_frames, finished, error }
    }
}

fn advance_position(position: usize, delta: usize, total_frames: usize, loop_range: Option<(usize, usize)>) -> usize {
    if delta == 0 {
        return position;
    }
    let mut position = position;
    let mut remaining = delta;
    while remaining > 0 {
        if let Some((start, end)) = loop_range {
            if position >= end {
                position = start + (position - end) % (end - start);
            }
            let room = end - position;
            if remaining < room {
                position += remaining;
                remaining = 0;
            }
            else {
                remaining -= room;
                position = start + remaining % (end - start);
                remaining = 0;
            }
        }
        else {
            let room = total_frames.saturating_sub(position);
            if remaining >= room {
                position = total_frames;
                remaining = 0;
            }
            else {
                position += remaining;
                remaining = 0;
            }
        }
    }
    position
}

/// 混音输出到设备的 PCM16 编码器，便于把 `AudioTimeline` 的浮点采样交给播放器。
#[must_use]
pub fn encode_interleaved_pcm16(samples: &[f32], channels: u16) -> Vec<i16> {
    samples
        .iter()
        .map(|sample| {
            let clamped = if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 };
            (clamped * 32_767.0).round() as i16
        })
        .collect::<Vec<_>>()
        .chunks(channels.max(1) as usize)
        .flat_map(|frame| frame.iter().copied())
        .collect()
}

#[cfg(windows)]
mod platform {
    use std::sync::Arc;
    use std::sync::mpsc::{Receiver, Sender};
    use std::thread::JoinHandle;

    use windows::Win32::Media::Audio::{
        CALLBACK_NULL, HWAVEOUT, WAVE_FORMAT_PCM, WAVEHDR, WAVEFORMATEX, WAVE_MAPPER, WHDR_DONE, waveOutClose, waveOutGetNumDevs,
        waveOutGetPosition, waveOutOpen, waveOutPause, waveOutPrepareHeader, waveOutReset, waveOutRestart, waveOutUnprepareHeader,
        waveOutWrite,
    };
    use windows::Win32::Media::{MMTIME, TIME_BYTES};
    use windows::core::PSTR;

    use super::{Duration, Error, LoopRange, PlaybackCursor, PlaybackState, PlaybackStatus, advance_position};

    /// 本机可用的 waveOut 输出设备数。
    #[must_use]
    pub fn device_count() -> u32 {
        unsafe { waveOutGetNumDevs() }
    }

    enum Command {
        Pause,
        Resume,
        Seek(usize),
        SetLoop(Option<LoopRange>),
        Stop,
    }

    struct Slot {
        header: WAVEHDR,
        buffer: Vec<i16>,
        submitted: bool,
        prepared: bool,
    }

    struct Device {
        handle: HWAVEOUT,
        slots: Vec<Slot>,
    }

    impl Device {
        fn open(sample_rate: u32, channels: u16, chunk_frames: usize) -> Result<Self, Error> {
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: channels,
                nSamplesPerSec: sample_rate,
                nAvgBytesPerSec: sample_rate * channels as u32 * 2,
                nBlockAlign: channels * 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let mut handle = HWAVEOUT(std::ptr::null_mut());
            let result = unsafe { waveOutOpen(Some(&mut handle as *mut HWAVEOUT), WAVE_MAPPER, &format, None, None, CALLBACK_NULL) };
            if result != 0 || handle.is_invalid() {
                return Err(Error::media(format!("waveOutOpen failed with code {result}")));
            }
            let mut slots = Vec::with_capacity(2);
            for _ in 0..2 {
                slots.push(Slot {
                    header: WAVEHDR::default(),
                    buffer: vec![0i16; chunk_frames * channels as usize],
                    submitted: false,
                    prepared: false,
                });
            }
            Ok(Self { handle, slots })
        }

        fn fill_and_submit(
            &mut self,
            slot_index: usize,
            pcm: &[i16],
            channels: usize,
            cursor: &mut PlaybackCursor,
            chunk_frames: usize,
        ) -> Result<usize, Error> {
            let frames = cursor.next_chunk(chunk_frames);
            if frames.is_empty() {
                return Ok(0);
            }
            if slot_index >= self.slots.len() {
                return Ok(0);
            }
            let slot = &mut self.slots[slot_index];
            if slot.prepared {
                let result = unsafe { waveOutUnprepareHeader(self.handle, &mut slot.header, std::mem::size_of::<WAVEHDR>() as u32) };
                if result != 0 {
                    return Err(Error::media(format!("waveOutUnprepareHeader failed with code {result}")));
                }
                slot.prepared = false;
            }
            for (target_frame, source_frame) in frames.iter().enumerate() {
                let source = source_frame * channels;
                let target = target_frame * channels;
                slot.buffer[target..target + channels].copy_from_slice(&pcm[source..source + channels]);
            }
            slot.header.lpData = PSTR(slot.buffer.as_mut_ptr().cast());
            slot.header.dwBufferLength = (frames.len() * channels * 2) as u32;
            slot.header.dwBytesRecorded = 0;
            slot.header.dwFlags = 0;
            slot.header.dwLoops = 0;
            slot.header.lpNext = std::ptr::null_mut();
            slot.header.reserved = 0;
            let result = unsafe { waveOutPrepareHeader(self.handle, &mut slot.header, std::mem::size_of::<WAVEHDR>() as u32) };
            if result != 0 {
                return Err(Error::media(format!("waveOutPrepareHeader failed with code {result}")));
            }
            slot.prepared = true;
            let result = unsafe { waveOutWrite(self.handle, &mut slot.header, std::mem::size_of::<WAVEHDR>() as u32) };
            if result != 0 {
                return Err(Error::media(format!("waveOutWrite failed with code {result}")));
            }
            slot.submitted = true;
            Ok(frames.len())
        }

        fn reset(&mut self) -> Result<(), Error> {
            let result = unsafe { waveOutReset(self.handle) };
            if result != 0 {
                return Err(Error::media(format!("waveOutReset failed with code {result}")));
            }
            for slot in &mut self.slots {
                if slot.prepared {
                    let result = unsafe { waveOutUnprepareHeader(self.handle, &mut slot.header, std::mem::size_of::<WAVEHDR>() as u32) };
                    if result != 0 {
                        return Err(Error::media(format!("waveOutUnprepareHeader failed with code {result}")));
                    }
                    slot.prepared = false;
                }
                slot.submitted = false;
            }
            Ok(())
        }

        fn pause(&self) -> Result<(), Error> {
            let result = unsafe { waveOutPause(self.handle) };
            if result != 0 { Err(Error::media(format!("waveOutPause failed with code {result}"))) } else { Ok(()) }
        }

        fn resume(&self) -> Result<(), Error> {
            let result = unsafe { waveOutRestart(self.handle) };
            if result != 0 { Err(Error::media(format!("waveOutRestart failed with code {result}"))) } else { Ok(()) }
        }

        fn played_bytes(&self) -> Option<u32> {
            let mut time = MMTIME { wType: TIME_BYTES, ..MMTIME::default() };
            let result = unsafe { waveOutGetPosition(self.handle, &mut time, std::mem::size_of::<MMTIME>() as u32) };
            if result == 0 && time.wType == TIME_BYTES {
                Some(unsafe { time.u.cb })
            }
            else {
                None
            }
        }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            for slot in &mut self.slots {
                if slot.prepared {
                    unsafe {
                        let _ = waveOutUnprepareHeader(self.handle, &mut slot.header, std::mem::size_of::<WAVEHDR>() as u32);
                    }
                    slot.prepared = false;
                }
            }
            unsafe {
                let _ = waveOutClose(self.handle);
            }
        }
    }

    /// 持有设备线程与命令通道的原生播放器。
    pub struct AudioPlayer {
        commands: Sender<Command>,
        shared: Arc<std::sync::Mutex<PlaybackStatus>>,
        thread: Option<JoinHandle<()>>,
    }

    impl AudioPlayer {
        /// 把混音采样交给默认 waveOut 设备播放。
        ///
        /// # Errors
        /// 采样不是有限立体声 PCM、起点/循环区间非法、或设备打开失败。
        pub fn start(
            pcm: &[i16],
            channels: u16,
            sample_rate: u32,
            start_frame: usize,
            loop_range: Option<LoopRange>,
        ) -> Result<Self, Error> {
            if channels != 2 {
                return Err(Error::invalid_input(format!("device playback expects stereo output, got {channels} channels")));
            }
            if sample_rate == 0 || sample_rate > 192_000 {
                return Err(Error::invalid_input(format!("device playback needs a sane sample rate, got {sample_rate}")));
            }
            if pcm.len() % channels as usize != 0 {
                return Err(Error::invalid_input("device playback expects whole interleaved frames"));
            }
            let total_frames = pcm.len() / channels as usize;
            let cursor = PlaybackCursor::new(total_frames, start_frame, loop_range)?;
            let chunk_frames = ((sample_rate as usize) / 20).clamp(256, 4_800);
            let shared_pcm = Arc::new(pcm.to_vec());
            let shared = Arc::new(std::sync::Mutex::new(PlaybackStatus::new(
                PlaybackState::Playing,
                start_frame,
                total_frames,
                loop_range,
                0,
                false,
                None,
            )));
            let (command_tx, command_rx) = std::sync::mpsc::channel();
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let thread_shared = Arc::clone(&shared);
            let handle = std::thread::Builder::new()
                .name("media-audio-waveout".to_owned())
                .spawn(move || {
                    run_device(shared_pcm, channels, sample_rate, chunk_frames, cursor, thread_shared, command_rx, ready_tx);
                })
                .map_err(|error| Error::media(format!("failed to start the audio device thread: {error}")))?;
            match ready_rx.recv() {
                Ok(Ok(())) => {}
                Ok(Err(message)) => {
                    let _ = handle.join();
                    return Err(Error::media(message));
                }
                Err(_) => {
                    let _ = handle.join();
                    return Err(Error::media("the audio device thread stopped before opening the device"));
                }
            }
            Ok(Self { commands: command_tx, shared, thread: Some(handle) })
        }

        /// 当前播放状态快照。
        #[must_use]
        pub fn status(&self) -> PlaybackStatus {
            self.shared.lock().map_or_else(
                |_| PlaybackStatus::new(PlaybackState::Stopped, 0, 0, None, 0, false, Some("playback status lock was poisoned".to_owned())),
                |status| status.clone(),
            )
        }

        /// 暂停并保持已提交缓冲。
        ///
        /// # Errors
        /// 命令通道已关闭时返回 `media`。
        pub fn pause(&self) -> Result<(), Error> {
            self.commands.send(Command::Pause).map_err(|_| Error::media("the audio device thread is gone"))
        }

        /// 从暂停处续播。
        ///
        /// # Errors
        /// 命令通道已关闭时返回 `media`。
        pub fn resume(&self) -> Result<(), Error> {
            self.commands.send(Command::Resume).map_err(|_| Error::media("the audio device thread is gone"))
        }

        /// 清空旧缓冲并跳到指定源帧继续。
        ///
        /// # Errors
        /// 命令通道已关闭时返回 `media`。
        pub fn seek(&self, frame: usize) -> Result<(), Error> {
            self.commands.send(Command::Seek(frame)).map_err(|_| Error::media("the audio device thread is gone"))
        }

        /// 更换或取消区间循环。
        ///
        /// # Errors
        /// 命令通道已关闭时返回 `media`。
        pub fn set_loop(&self, loop_range: Option<LoopRange>) -> Result<(), Error> {
            self.commands.send(Command::SetLoop(loop_range)).map_err(|_| Error::media("the audio device thread is gone"))
        }

        /// 停止播放并等待设备线程关闭设备。
        ///
        /// # Errors
        /// 命令通道已关闭时忽略并返回 `Ok`。
        pub fn stop(mut self) -> Result<(), Error> {
            self.shutdown();
            Ok(())
        }

        fn shutdown(&mut self) {
            let _ = self.commands.send(Command::Stop);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    impl Drop for AudioPlayer {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_device(
        pcm: Arc<Vec<i16>>,
        channels: u16,
        sample_rate: u32,
        chunk_frames: usize,
        mut cursor: PlaybackCursor,
        shared: Arc<std::sync::Mutex<PlaybackStatus>>,
        commands: Receiver<Command>,
        ready: Sender<Result<(), String>>,
    ) {
        let mut device = match Device::open(sample_rate, channels, chunk_frames).map_err(|error| error.message.clone()) {
            Ok(device) => device,
            Err(message) => {
                let _ = ready.send(Err(message));
                return;
            }
        };
        let total_frames = pcm.len() / channels as usize;
        let mut state = PlaybackState::Playing;
        let mut position = cursor.position();
        let mut presented_total: u64 = 0;
        let mut written_total: u64 = 0;
        let mut last_bytes: u32 = 0;
        let mut loop_range = cursor.loop_range().map(|(start, end)| LoopRange { start, end });
        let mut error: Option<String> = None;
        let channels_usize = channels as usize;
        let mut initial_failed: Option<String> = None;
        for slot_index in 0..device.slots.len() {
            match device.fill_and_submit(slot_index, &pcm, channels_usize, &mut cursor, chunk_frames) {
                Ok(count) => {
                    written_total += count as u64;
                }
                Err(failure) => {
                    initial_failed = Some(failure.message);
                    break;
                }
            }
        }
        if let Some(message) = initial_failed {
            let _ = ready.send(Err(message));
            return;
        }
        let _ = ready.send(Ok(()));
        let mut closing = false;
        while !closing {
            loop {
                match commands.try_recv() {
                    Ok(Command::Pause) => {
                        if state == PlaybackState::Playing {
                            if let Err(failure) = device.pause() {
                                error = Some(failure.message);
                            }
                            state = PlaybackState::Paused;
                        }
                    }
                    Ok(Command::Resume) => {
                        if state == PlaybackState::Paused {
                            if let Err(failure) = device.resume() {
                                error = Some(failure.message);
                            }
                            state = PlaybackState::Playing;
                        }
                    }
                    Ok(Command::Seek(frame)) => match cursor.seek(frame) {
                        Ok(()) => {
                            match device.reset() {
                                Ok(()) => {
                                    position = cursor.position();
                                    presented_total = 0;
                                    written_total = 0;
                                    last_bytes = 0;
                                    state = PlaybackState::Playing;
                                    if let Err(failure) = device.resume() {
                                        error = Some(failure.message);
                                    }
                                    for slot_index in 0..device.slots.len() {
                                        match device.fill_and_submit(slot_index, &pcm, channels_usize, &mut cursor, chunk_frames) {
                                            Ok(count) => written_total += count as u64,
                                            Err(failure) => error = Some(failure.message),
                                        }
                                    }
                                }
                                Err(failure) => error = Some(failure.message),
                            }
                        }
                        Err(failure) => error = Some(failure.message),
                    },
                    Ok(Command::SetLoop(range)) => match cursor.set_loop(range) {
                        Ok(()) => {
                            loop_range = cursor.loop_range().map(|(start, end)| LoopRange { start, end });
                            if state == PlaybackState::Finished && loop_range.is_some() {
                                if let Ok(()) = device.reset() {
                                    cursor = PlaybackCursor::new(total_frames, cursor.position(), loop_range).unwrap_or(cursor);
                                    position = cursor.position();
                                    presented_total = 0;
                                    written_total = 0;
                                    last_bytes = 0;
                                    state = PlaybackState::Playing;
                                    for slot_index in 0..device.slots.len() {
                                        match device.fill_and_submit(slot_index, &pcm, channels_usize, &mut cursor, chunk_frames) {
                                            Ok(count) => written_total += count as u64,
                                            Err(failure) => error = Some(failure.message),
                                        }
                                    }
                                }
                            }
                        }
                        Err(failure) => error = Some(failure.message),
                    },
                    Ok(Command::Stop) => {
                        closing = true;
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        closing = true;
                        break;
                    }
                }
            }
            if closing {
                break;
            }
            if !cursor.is_finished() {
                for slot_index in 0..device.slots.len() {
                    let done = device.slots[slot_index].submitted && (device.slots[slot_index].header.dwFlags & WHDR_DONE) != 0;
                    if device.slots[slot_index].submitted && !done {
                        continue;
                    }
                    match device.fill_and_submit(slot_index, &pcm, channels_usize, &mut cursor, chunk_frames) {
                        Ok(count) => {
                            written_total += count as u64;
                        }
                        Err(failure) => error = Some(failure.message),
                    }
                }
            }
            else {
                for slot in &device.slots {
                    if slot.submitted && (slot.header.dwFlags & WHDR_DONE) == 0 {
                        // 等待最后一帧播完。
                        continue;
                    }
                }
            }
            if state == PlaybackState::Playing {
                if let Some(bytes) = device.played_bytes() {
                    let bytes_per_frame = channels as u32 * 2;
                    let played_frames = (bytes / bytes_per_frame) as u64;
                    if played_frames >= presented_total {
                        let delta = played_frames - presented_total;
                        if delta > 0 {
                            position = advance_position(position, delta as usize, total_frames, cursor.loop_range());
                            presented_total = played_frames;
                            last_bytes = bytes;
                        }
                    }
                    else {
                        last_bytes = bytes;
                    }
                }
            }
            let drained = device.slots.iter().all(|slot| !slot.submitted || (slot.header.dwFlags & WHDR_DONE) != 0);
            if state == PlaybackState::Playing && cursor.is_finished() && drained {
                state = PlaybackState::Finished;
            }
            let buffered = written_total.saturating_sub(presented_total);
            if let Ok(mut status) = shared.lock() {
                *status = PlaybackStatus::new(
                    state,
                    position.min(total_frames),
                    total_frames,
                    loop_range,
                    buffered as usize,
                    state == PlaybackState::Finished,
                    error.clone(),
                );
            }
            let _ = last_bytes;
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = device.reset();
    }

    /// 把浮点混音采样编码为交织立体声 PCM16，再启动设备播放。
    ///
    /// # Errors
    /// 同 [`AudioPlayer::start`]。
    pub fn start_mixed(
        samples: &[f32],
        channels: u16,
        sample_rate: u32,
        start_frame: usize,
        loop_range: Option<LoopRange>,
    ) -> Result<AudioPlayer, Error> {
        if channels != 2 || samples.len() % 2 != 0 {
            return Err(Error::invalid_input("device playback expects interleaved stereo samples"));
        }
        let pcm = super::encode_interleaved_pcm16(samples, channels);
        AudioPlayer::start(&pcm, channels, sample_rate, start_frame, loop_range)
    }
}

#[cfg(windows)]
pub use platform::{AudioPlayer, device_count, start_mixed};

#[cfg(not(windows))]
mod platform {
    use super::{Error, LoopRange, PlaybackState, PlaybackStatus};

    /// 本机可用的输出设备数（非 Windows 平台当前为 0）。
    #[must_use]
    pub fn device_count() -> u32 {
        0
    }

    /// 非 Windows 平台尚未提供设备后端。
    ///
    /// # Errors
    /// 总是返回 `unsupported`。
    pub fn start_mixed(
        _samples: &[f32],
        _channels: u16,
        _sample_rate: u32,
        _start_frame: usize,
        _loop_range: Option<LoopRange>,
    ) -> Result<AudioPlayer, Error> {
        Err(Error::unsupported("device playback is only implemented on Windows"))
    }

    /// 非 Windows 平台的占位播放器，与 Windows 后端保持同一可调用形状。
    ///
    /// 该平台没有设备后端，因此除 `status` 报告能力缺失外，每个控制调用都
    /// 显式返回 `unsupported`，绝不假播。
    pub struct AudioPlayer;

    impl AudioPlayer {
        /// 总是返回 `unsupported`。
        ///
        /// # Errors
        /// 总是返回 `unsupported`。
        pub fn start(_pcm: &[i16], _channels: u16, _sample_rate: u32, _start_frame: usize, _loop_range: Option<LoopRange>) -> Result<Self, Error> {
            Err(Error::unsupported("device playback is only implemented on Windows"))
        }

        /// 能力缺失的状态快照：停止位、无进度，`error` 说明平台未实现。
        #[must_use]
        pub fn status(&self) -> PlaybackStatus {
            PlaybackStatus::new(
                PlaybackState::Stopped,
                0,
                0,
                None,
                0,
                false,
                Some("device playback is only implemented on Windows".to_owned()),
            )
        }

        /// 总是返回 `unsupported`。
        ///
        /// # Errors
        /// 总是返回 `unsupported`。
        pub fn pause(&self) -> Result<(), Error> {
            Err(Error::unsupported("device playback is only implemented on Windows"))
        }

        /// 总是返回 `unsupported`。
        ///
        /// # Errors
        /// 总是返回 `unsupported`。
        pub fn resume(&self) -> Result<(), Error> {
            Err(Error::unsupported("device playback is only implemented on Windows"))
        }

        /// 总是返回 `unsupported`。
        ///
        /// # Errors
        /// 总是返回 `unsupported`。
        pub fn seek(&self, _frame: usize) -> Result<(), Error> {
            Err(Error::unsupported("device playback is only implemented on Windows"))
        }

        /// 总是返回 `unsupported`。
        ///
        /// # Errors
        /// 总是返回 `unsupported`。
        pub fn set_loop(&self, _loop_range: Option<LoopRange>) -> Result<(), Error> {
            Err(Error::unsupported("device playback is only implemented on Windows"))
        }

        /// 没有设备线程需要收尾，直接返回 `Ok`。
        ///
        /// # Errors
        /// 无设备可停止，恒为 `Ok`。
        pub fn stop(self) -> Result<(), Error> {
            Ok(())
        }
    }
}

#[cfg(not(windows))]
pub use platform::{AudioPlayer, device_count, start_mixed};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_walks_plain_ranges_to_finish() {
        let mut cursor = PlaybackCursor::new(12, 0, None).expect("a cursor");
        assert_eq!(cursor.next_chunk(5), vec![0, 1, 2, 3, 4]);
        assert_eq!(cursor.next_chunk(5), vec![5, 6, 7, 8, 9]);
        assert_eq!(cursor.next_chunk(5), vec![10, 11]);
        assert!(cursor.is_finished());
        assert!(cursor.next_chunk(4).is_empty());
    }

    #[test]
    fn cursor_wraps_inside_a_loop_range_and_after_seek() {
        let range = LoopRange::new(4, 8, 16).expect("a loop");
        let mut cursor = PlaybackCursor::new(16, 2, Some(range)).expect("a cursor");
        assert_eq!(cursor.next_chunk(4), vec![2, 3, 4, 5]);
        assert_eq!(cursor.next_chunk(4), vec![6, 7, 4, 5]);
        cursor.seek(10).expect("seek wraps past loop end");
        assert_eq!(cursor.position(), 4);
        assert_eq!(cursor.next_chunk(3), vec![4, 5, 6]);
        cursor.set_loop(None).expect("loop cleared");
        cursor.seek(14).expect("seek near end");
        assert_eq!(cursor.next_chunk(4), vec![14, 15]);
        assert!(cursor.is_finished());
    }

    #[test]
    fn presented_position_advances_with_loop_wrap() {
        assert_eq!(advance_position(0, 6, 12, None), 6);
        assert_eq!(advance_position(10, 5, 12, None), 12);
        assert_eq!(advance_position(2, 8, 16, Some((4, 8))), 6);
        assert_eq!(advance_position(7, 1, 16, Some((4, 8))), 4);
        assert_eq!(advance_position(1, 20, 16, Some((4, 8))), 5);
    }

    #[test]
    fn invalid_ranges_and_rates_are_refused() {
        assert!(LoopRange::new(5, 5, 16).is_err());
        assert!(LoopRange::new(0, 17, 16).is_err());
        assert!(PlaybackCursor::new(0, 0, None).is_err());
        assert!(PlaybackCursor::new(4, 4, None).is_err());
        assert!(start_mixed(&[0.0; 8], 1, 48_000, 0, None).is_err());
        assert!(start_mixed(&[0.0; 8], 2, 0, 0, None).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn wave_out_plays_silence_and_tracks_presented_frames() {
        if device_count() == 0 {
            return;
        }
        let sample_rate = 48_000;
        let frames = sample_rate as usize / 2;
        let samples = vec![0.0f32; frames * 2];
        let player = start_mixed(&samples, 2, sample_rate, 0, None).expect("a waveOut device opens");
        let started = std::time::Instant::now();
        let mut reached = 0usize;
        while started.elapsed() < Duration::from_millis(1_500) {
            let status = player.status();
            if status.position_frame >= 2_000 {
                reached = status.position_frame;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(reached >= 2_000, "device presented frames: {:?}", player.status());
        player.pause().expect("pauses");
        std::thread::sleep(Duration::from_millis(60));
        let paused = player.status();
        std::thread::sleep(Duration::from_millis(100));
        let later = player.status();
        assert!(
            later.position_frame <= paused.position_frame + 2_400,
            "pause holds the presented frame: {paused:?} -> {later:?}"
        );
        player.resume().expect("resumes");
        player.seek(12_000).expect("seeks");
        let sought_at = std::time::Instant::now();
        let mut sought = player.status();
        while sought_at.elapsed() < Duration::from_millis(600) && sought.position_frame < 12_000 {
            std::thread::sleep(Duration::from_millis(10));
            sought = player.status();
        }
        assert!(sought.position_frame >= 12_000, "seek moves the presented frame: {sought:?}");
        player.stop().expect("stops");
    }
}
