use std::{
    cell::RefCell, fs::{File, OpenOptions}, io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write}, ops::Range,
    os::windows::fs::OpenOptionsExt, sync::atomic::{AtomicU64, Ordering},
};

use media_types::Error;
use windows::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;

use super::{DecodeLimits, win};

pub(super) struct PcmSpool {
    file: RefCell<BufReader<File>>,
    frames: usize,
}

impl PcmSpool {
    pub(super) fn prepare(
        path: &str, rate: u32, limits: DecodeLimits, mut remaining: u64, cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, Error> {
        let mut writer = BufWriter::new(create_temp()?);
        let frames = win::decode_audio_blocks(path, rate, limits, cancelled, |bytes| {
            remaining = remaining.checked_sub(bytes.len() as u64)
                .ok_or_else(|| Error::io("temporary PCM exceeds the task disk budget"))?;
            writer.write_all(bytes)?;
            Ok(())
        })?;
        writer.flush()?;
        if cancelled() {
            return Err(Error::cancelled("temporary PCM preparation cancelled"));
        }
        let file = writer.into_inner().map_err(|e| e.into_error())?;
        Ok(Self { file: RefCell::new(BufReader::new(file)), frames })
    }

    pub(super) fn frame_count(&self) -> usize { self.frames }

    pub(super) fn byte_count(&self) -> u64 { self.frames as u64 * 8 }

    pub(super) fn read_frames(&self, range: Range<usize>) -> Result<Vec<[f32; 2]>, Error> {
        if range.start > range.end || range.end > self.frames {
            return Err(Error::invalid_input("audio frame range is outside the source"));
        }
        let mut out = Vec::new();
        out.try_reserve_exact(range.len()).map_err(|_| Error::invalid_input("audio frame range is too large"))?;
        let mut file = self.file.borrow_mut();
        file.seek(SeekFrom::Start((range.start as u64).checked_mul(8).ok_or_else(|| Error::invalid_input("audio offset overflows"))?))?;
        let mut bytes = [0; 8192];
        while out.len() < range.len() {
            let count = (range.len() - out.len()).min(bytes.len() / 8);
            let block = &mut bytes[..count * 8];
            file.read_exact(block)?;
            out.extend(block.as_chunks::<8>().0.iter().map(decode_frame));
        }
        Ok(out)
    }
}

pub(super) fn decode_frame(bytes: &[u8; 8]) -> [f32; 2] {
    let [a, b, c, d, e, f, g, h] = *bytes;
    [f32::from_le_bytes([a, b, c, d]), f32::from_le_bytes([e, f, g, h])]
}

fn create_temp() -> std::io::Result<File> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir();
    for _ in 0..128 {
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("openx-pcm-{}-{serial}.tmp", std::process::id()));
        match OpenOptions::new().read(true).write(true).create_new(true).custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0).open(path) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            result => return result,
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "could not create a unique PCM spool"))
}
