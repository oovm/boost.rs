//! macOS codecs through the frameworks that ship with the system, using
//! hand-written `extern "C"` bindings — no third-party binding crate.
//!
//! Encoding: NV12 frames become `420v` CoreVideo pixel buffers and go
//! through a VideoToolbox `VTCompressionSession` to H.264; the length-prefixed
//! NAL stream and the `avcC` parameter sets derived from the keyframe feed
//! the crate's own MP4 muxer. Audio stays on the portable PCM path.
//!
//! Decoding: still images go through ImageIO (`CGImageSource`) into RGBA8.
//! Video and audio import would need AVFoundation's Objective-C surface and
//! are honestly declared unsupported until that is contracted.

use core::ffi::c_void;

use media_image::Bitmap;
use media_types::Error;

use crate::{
    decode::DecodeLimits,
    mp4::{AudioParams, Muxer, VIDEO_TIMESCALE, VideoParams},
};

/// Opaque CoreFoundation / CoreVideo / VideoToolbox object reference.
type CFRef = *mut c_void;

/// `CMTime` — passed and returned by value across the C ABI.
#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

impl CMTime {
    const fn make(value: i64, timescale: i32) -> Self {
        Self { value, timescale, flags: 1, epoch: 0 }
    }
    /// `kCMTimeInvalid`
    const INVALID: CMTime = Self { value: 0, timescale: 1, flags: 0, epoch: 0 };
}

/// `CGRect` for `CGContextDrawImage`.
#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// `kCMVideoCodecType_H264` ('h264')
const CODEC_H264: u32 = 0x6832_3634;
/// `kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange` ('420v')
const FORMAT_420V: u32 = 0x3432_3076;
const KCF_NUMBER_SINT32: u32 = 5;
const KCF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
/// `kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big` — RGBA byte order.
const BITMAP_INFO_RGBA8: u32 = 1 | (4 << 16);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFRef);
    fn CFStringCreateWithCString(alloc: CFRef, cstr: *const i8, encoding: u32) -> CFRef;
    fn CFNumberCreate(alloc: CFRef, number_type: u32, value_ptr: *const c_void) -> CFRef;
    fn CFURLCreateWithFileSystemPath(alloc: CFRef, path: CFRef, style: u32, is_directory: u8) -> CFRef;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferCreate(alloc: CFRef, width: usize, height: usize, pixel_format: u32, attributes: CFRef, buffer_out: *mut CFRef) -> i32;
    fn CVPixelBufferRelease(buffer: CFRef);
    fn CVPixelBufferLockBaseAddress(buffer: CFRef, flags: u32) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: CFRef, flags: u32) -> i32;
    fn CVPixelBufferGetBaseAddressOfPlane(buffer: CFRef, plane: usize) -> *mut c_void;
    fn CVPixelBufferGetBytesPerRowOfPlane(buffer: CFRef, plane: usize) -> usize;
    fn CVPixelBufferGetHeightOfPlane(buffer: CFRef, plane: usize) -> usize;
    fn CVPixelBufferGetBaseAddress(buffer: CFRef) -> *mut c_void;
    fn CVPixelBufferGetDataSize(buffer: CFRef) -> usize;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTCompressionSessionCreate(
        alloc: CFRef,
        width: i32,
        height: i32,
        codec_type: u32,
        encoder_specification: CFRef,
        source_image_attributes: CFRef,
        destination_sample_buffer_attributes: CFRef,
        source_frame_tracker: CFRef,
        output_callback: VTCompressedOutputCallback,
        callback_ref_con: *mut c_void,
        output_callback_ref_con: *mut c_void,
        session_out: *mut CFRef,
    ) -> i32;
    fn VTCompressionSessionPrepareToEncodeFrames(session: CFRef) -> i32;
    fn VTCompressionSessionEncodeFrame(
        session: CFRef,
        image_buffer: CFRef,
        presentation_time_stamp: CMTime,
        duration: CMTime,
        frame_properties: CFRef,
        source_frame_ref: *mut c_void,
        info_flags_out: *mut u32,
    ) -> i32;
    fn VTCompressionSessionCompleteFrames(session: CFRef, until_presentation_time_stamp: CMTime) -> i32;
    fn VTCompressionSessionInvalidate(session: CFRef);
    fn VTSessionSetProperty(session: CFRef, key: CFRef, value: CFRef) -> i32;
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageSourceCreateWithURL(url: CFRef, options: CFRef) -> CFRef;
    fn CGImageSourceCreateImageAtIndex(source: CFRef, index: usize, options: CFRef) -> CFRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGImageGetWidth(image: CFRef) -> usize;
    fn CGImageGetHeight(image: CFRef) -> usize;
    fn CGImageRelease(image: CFRef);
    fn CGColorSpaceCreateDeviceRGB() -> CFRef;
    fn CGColorSpaceRelease(space: CFRef);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: CFRef,
        bitmap_info: u32,
    ) -> CFRef;
    fn CGContextDrawImage(context: CFRef, rect: CGRect, image: CFRef);
    fn CGContextRelease(context: CFRef);
}

/// `VTCompressedOutputCallback`.
type VTCompressedOutputCallback = extern "C" fn(
    callback_ref_con: *mut c_void,
    status: i32,
    source_frame_ref: *mut c_void,
    presentation_time_stamp: CMTime,
    presentation_duration: CMTime,
    output_pixel_buffer: CFRef,
    output_sample_buffer: *mut CFRef,
);

/// Whether this machine can create a VideoToolbox H.264 compression session.
///
/// A VM without an H.264 encoder reports `false` here, and [`crate::Encoder`]
/// then takes the portable path instead of failing halfway through a delivery.
/// The probe creates and tears down one session, so it is cached by the
/// caller.
#[must_use]
pub fn h264_encoder_available() -> bool {
    let mut session: CFRef = core::ptr::null_mut();
    let status = unsafe {
        VTCompressionSessionCreate(
            core::ptr::null_mut(),
            320,
            240,
            CODEC_H264,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            compressed_output,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            &mut session,
        )
    };
    if status == 0 && !session.is_null() {
        unsafe {
            VTCompressionSessionInvalidate(session);
            CFRelease(session);
        }
        true
    } else {
        false
    }
}

/// One compressed frame handed back by VideoToolbox.
struct EncodedFrame {
    data: Vec<u8>,
    duration: CMTime,
    sync: bool,
}

/// State the output callback writes into (owned by `MacEncoder`).
struct EncodeState {
    frames: Vec<EncodedFrame>,
    parameter_sets: Option<(Vec<u8>, Vec<u8>)>, // (SPS, PPS)
    error: Option<String>,
}

fn status_error(context: &str, status: i32) -> Error {
    Error::encode(format!("{context}: VideoToolbox status {status}"))
}

/// Creates an owned `CFString` (caller releases it).
fn cf_string(value: &str) -> Result<CFRef, Error> {
    let c = std::ffi::CString::new(value).map_err(|_| Error::invalid_input(format!("macos: {value:?} contains a NUL")))?;
    let s = unsafe { CFStringCreateWithCString(core::ptr::null_mut(), c.as_ptr(), KCF_STRING_ENCODING_UTF8) };
    if s.is_null() {
        return Err(Error::encode(format!("macos: could not create CFString {value:?}")));
    }
    Ok(s)
}

/// Parses VideoToolbox's compressed pixel buffer into one MP4 video sample:
/// every NAL prefixed with its 32-bit big-endian length. Also flags keyframes
/// (IDR) and captures the parameter sets for the `avcC`.
///
/// Layout: `u32 nal_count`, then per NAL `u32 length`, `u32 type`, payload.
unsafe fn parse_compressed(buffer: CFRef, duration: CMTime, state: &mut EncodeState) -> Result<(), Error> {
    let base = CVPixelBufferGetBaseAddress(buffer) as *const u8;
    let size = CVPixelBufferGetDataSize(buffer);
    if base.is_null() || size < 4 {
        return Err(Error::encode("macos: empty compressed pixel buffer"));
    }
    let read_u32 = |offset: usize| -> u32 {
        let mut bytes = [0u8; 4];
        bytes.copy_from_slice(unsafe { std::slice::from_raw_parts(base.add(offset), 4) });
        u32::from_be_bytes(bytes)
    };
    let count = read_u32(0);
    let mut offset = 4usize;
    let mut data = Vec::new();
    let mut sync = false;
    for _ in 0..count {
        if offset + 8 > size {
            return Err(Error::encode("macos: compressed NAL list exceeds the pixel buffer"));
        }
        let length = read_u32(offset) as usize;
        let nal_type = read_u32(offset + 4);
        offset += 8;
        if offset + length > size {
            return Err(Error::encode("macos: compressed NAL list exceeds the pixel buffer"));
        }
        let nal = unsafe { std::slice::from_raw_parts(base.add(offset), length) };
        data.extend_from_slice(&(length as u32).to_be_bytes());
        data.extend_from_slice(nal);
        match nal_type {
            5 => sync = true, // IDR slice
            7 | 8 => {
                let sets = state.parameter_sets.get_or_insert_with(|| (Vec::new(), Vec::new()));
                if nal_type == 7 {
                    sets.0 = nal.to_vec();
                }
                else {
                    sets.1 = nal.to_vec();
                }
            }
            _ => {}
        }
        offset += length;
    }
    state.frames.push(EncodedFrame { data, duration, sync });
    Ok(())
}

extern "C" fn compressed_output(
    callback_ref_con: *mut c_void,
    status: i32,
    _source_frame_ref: *mut c_void,
    _presentation_time_stamp: CMTime,
    presentation_duration: CMTime,
    output_pixel_buffer: CFRef,
    _output_sample_buffer: *mut CFRef,
) {
    unsafe {
        let state = &mut *(callback_ref_con as *mut EncodeState);
        if status != 0 {
            state.error = Some(format!("VideoToolbox output status {status}"));
            return;
        }
        if output_pixel_buffer.is_null() {
            return;
        }
        if let Err(error) = parse_compressed(output_pixel_buffer, presentation_duration, state) {
            state.error = Some(error.to_string());
        }
    }
}

/// Builds the `avcC` box (header included) from the parameter sets.
fn avc_c_box(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut body = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
    body.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    body.extend_from_slice(sps);
    body.push(1);
    body.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    body.extend_from_slice(pps);
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(b"avcC");
    out.extend_from_slice(&body);
    out
}

/// The VideoToolbox H.264 encoder for one output file.
pub struct MacEncoder {
    session: CFRef,
    state: *mut EncodeState,
    muxer: Muxer,
    width: u32,
    height: u32,
    fps: u32,
    silent: bool,
}

impl MacEncoder {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        out: &std::path::Path,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        sample_rate: u32,
        with_audio: bool,
        required: Option<&str>,
    ) -> Result<Self, Error> {
        if width == 0 || height == 0 || width % 2 == 1 || height % 2 == 1 {
            return Err(Error::invalid_input(format!("macos: frame {width}x{height} must be non-zero and even for 4:2:0")));
        }
        if fps == 0 {
            return Err(Error::invalid_input("macos: frame rate must be positive"));
        }
        match required {
            None | Some("pcm") => {}
            Some(name) => {
                return Err(Error::unsupported(format!(
                    "no system `{name}` audio encoder is wired up on macOS yet; the portable backend writes PCM (`pcm`) only"
                )));
            }
        }

        let state = Box::into_raw(Box::new(EncodeState { frames: Vec::new(), parameter_sets: None, error: None }));
        let mut session: CFRef = core::ptr::null_mut();
        let status = unsafe {
            VTCompressionSessionCreate(
                core::ptr::null_mut(),
                width as i32,
                height as i32,
                CODEC_H264,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                compressed_output,
                state as *mut c_void,
                core::ptr::null_mut(),
                &mut session,
            )
        };
        if status != 0 || session.is_null() {
            unsafe { drop(Box::from_raw(state)) };
            return Err(status_error("VTCompressionSessionCreate", status));
        }

        // Bitrate, frame rate and GOP are plain CFNumber properties on the
        // session; the property keys are stable documented strings.
        let property_result: Result<(), Error> = unsafe {
            (|| -> Result<(), Error> {
                for (key, value) in [
                    ("AvgBitRate", bitrate.max(1) as i32),
                    ("ExpectedFrameRate", fps as i32),
                    ("MaxKeyFrameInterval", (fps * 10).max(1) as i32),
                ] {
                    let key = cf_string(key)?;
                    let number = CFNumberCreate(core::ptr::null_mut(), KCF_NUMBER_SINT32, &value as *const i32 as *const c_void);
                    VTSessionSetProperty(session, key, number);
                    CFRelease(number);
                    CFRelease(key);
                }
                Ok(())
            })()
        };
        if property_result.is_err() {
            unsafe {
                VTCompressionSessionInvalidate(session);
                drop(Box::from_raw(state));
            }
            return Err(property_result.unwrap_err());
        }

        let audio = with_audio.then(|| AudioParams {
            fourcc: *b"sowt",
            sample_rate: sample_rate.max(1),
            channels: 2,
            bits: 16,
            entry_children: Vec::new(),
        });
        let muxer = match Muxer::open(
            out,
            VideoParams { fourcc: *b"avc1", width: width as u16, height: height as u16, entry_children: Vec::new() },
            audio,
        ) {
            Ok(muxer) => muxer,
            Err(error) => {
                unsafe {
                    VTCompressionSessionInvalidate(session);
                    drop(Box::from_raw(state));
                }
                return Err(error);
            }
        };

        let status = unsafe { VTCompressionSessionPrepareToEncodeFrames(session) };
        if status != 0 {
            unsafe {
                VTCompressionSessionInvalidate(session);
                drop(Box::from_raw(state));
            }
            return Err(status_error("VTCompressionSessionPrepareToEncodeFrames", status));
        }

        Ok(Self { session, state, muxer, width, height, fps, silent: !with_audio })
    }

    /// Moves every frame VideoToolbox has handed back into the container.
    fn drain_frames(&mut self) -> Result<(), Error> {
        let (frames, error) = unsafe {
            let state = &mut *self.state;
            (std::mem::take(&mut state.frames), state.error.take())
        };
        if let Some(message) = error {
            return Err(Error::encode(format!("macos: {message}")));
        }
        for frame in frames {
            let duration = if frame.duration.timescale > 0 && frame.duration.value >= 0 {
                (frame.duration.value * i64::from(VIDEO_TIMESCALE) / i64::from(frame.duration.timescale)) as u32
            }
            else {
                VIDEO_TIMESCALE / self.fps
            };
            self.muxer.write_video_sample(&frame.data, duration.max(1), frame.sync)?;
        }
        Ok(())
    }

    pub fn write_video(&mut self, nv12: &[u8], frame: u32, fps: u32) -> Result<(), Error> {
        let expected = (self.width * self.height * 3 / 2) as usize;
        if nv12.len() != expected {
            return Err(Error::encode(format!("NV12 buffer {} bytes, expected {expected}", nv12.len())));
        }
        let mut buffer: CFRef = core::ptr::null_mut();
        let status = unsafe {
            CVPixelBufferCreate(
                core::ptr::null_mut(),
                self.width as usize,
                self.height as usize,
                FORMAT_420V,
                core::ptr::null_mut(),
                &mut buffer,
            )
        };
        if status != 0 || buffer.is_null() {
            return Err(status_error("CVPixelBufferCreate", status));
        }
        unsafe {
            CVPixelBufferLockBaseAddress(buffer, 0);
            let w = self.width as usize;
            let h = self.height as usize;
            // Plane 0 is Y; plane 1 is the same interleaved UV NV12 already uses.
            let y_dst = CVPixelBufferGetBaseAddressOfPlane(buffer, 0).cast::<u8>();
            let y_stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0);
            for row in 0..h {
                std::ptr::copy_nonoverlapping(nv12.as_ptr().add(row * w), y_dst.add(row * y_stride), w);
            }
            let uv_dst = CVPixelBufferGetBaseAddressOfPlane(buffer, 1).cast::<u8>();
            let uv_stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 1);
            let uv_rows = CVPixelBufferGetHeightOfPlane(buffer, 1);
            for row in 0..uv_rows {
                std::ptr::copy_nonoverlapping(nv12.as_ptr().add(w * h + row * w), uv_dst.add(row * uv_stride), w);
            }
            CVPixelBufferUnlockBaseAddress(buffer, 0);

            let pts = CMTime::make(i64::from(frame), fps.max(1) as i32);
            let duration = CMTime::make(1, fps.max(1) as i32);
            let status = VTCompressionSessionEncodeFrame(
                self.session,
                buffer,
                pts,
                duration,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            );
            CVPixelBufferRelease(buffer);
            if status != 0 {
                return Err(status_error("VTCompressionSessionEncodeFrame", status));
            }
        }
        self.drain_frames()
    }

    pub fn write_audio(&mut self, pcm: &[i16], start_sample: u64) -> Result<(), Error> {
        let _ = start_sample;
        if self.silent {
            return Ok(());
        }
        if pcm.len() % 2 != 0 {
            return Err(Error::invalid_input(format!("macos: stereo PCM needs an even sample count, got {}", pcm.len())));
        }
        let bytes: Vec<u8> = pcm.iter().flat_map(|value| value.to_le_bytes()).collect();
        let frames = (pcm.len() / 2) as u32;
        self.muxer.write_audio_sample(&bytes, frames)
    }

    pub(super) fn audio_codec(&self) -> &'static str {
        if self.silent { "" } else { "pcm" }
    }

    pub fn finish(mut self) -> Result<(), Error> {
        let complete_status = unsafe { VTCompressionSessionCompleteFrames(self.session, CMTime::INVALID) };
        let mut result = self.drain_frames();
        if result.is_ok() && complete_status != 0 {
            result = Err(status_error("VTCompressionSessionCompleteFrames", complete_status));
        }
        if result.is_ok() {
            let parameter_sets = unsafe { (*self.state).parameter_sets.take() };
            result = match parameter_sets {
                Some((sps, pps)) if sps.len() >= 4 && !pps.is_empty() => {
                    self.muxer.set_video_entry_children(avc_c_box(&sps, &pps));
                    Ok(())
                }
                _ => Err(Error::encode("macos: VideoToolbox produced no usable parameter sets")),
            };
        }
        let close = self.muxer.finish();
        unsafe {
            VTCompressionSessionInvalidate(self.session);
            drop(Box::from_raw(self.state));
        }
        result.and(close)
    }
}

/// Decodes a still image through ImageIO into RGBA8.
///
/// EXIF orientation is applied by `CGImageSourceCreateImageAtIndex`'s
/// default handling of the display image, so the buffer matches what the
/// file says the picture looks like.
pub fn decode_image(path: &str, limits: DecodeLimits) -> Result<Bitmap, Error> {
    unsafe {
        let path_string = cf_string(path)?;
        let url = CFURLCreateWithFileSystemPath(core::ptr::null_mut(), path_string, 0, 0);
        CFRelease(path_string);
        if url.is_null() {
            return Err(Error::invalid_input(format!("macos: could not build a URL for {path:?}")));
        }
        let source = CGImageSourceCreateWithURL(url, core::ptr::null_mut());
        CFRelease(url);
        if source.is_null() {
            return Err(Error::media(format!("ImageIO could not open {path}")));
        }
        let image = CGImageSourceCreateImageAtIndex(source, 0, core::ptr::null_mut());
        CFRelease(source);
        if image.is_null() {
            return Err(Error::media(format!("ImageIO could not decode {path}")));
        }
        rgba_from_cg_image(image, path, limits)
    }
}

// ---------------------------------------------------------------------------
// Video import through AVFoundation.
//
// AVFoundation only ships an Objective-C surface, so the few messages this
// needs go through `objc_msgSend` with exact C signatures — the same approach
// as the VideoToolbox C calls above, and no binding crate.
// ---------------------------------------------------------------------------

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const i8) -> *mut c_void;
    fn sel_registerName(name: *const i8) -> *mut c_void;
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);

    #[link_name = "objc_msgSend"]
    fn msg_send_id(obj: *mut c_void, sel: *mut c_void) -> *mut c_void;
    #[link_name = "objc_msgSend"]
    fn msg_send_id1(obj: *mut c_void, sel: *mut c_void, a: *mut c_void) -> *mut c_void;
    #[link_name = "objc_msgSend"]
    fn msg_send_id2(obj: *mut c_void, sel: *mut c_void, a: *mut c_void, b: *mut c_void) -> *mut c_void;
    #[link_name = "objc_msgSend"]
    fn msg_send_void(obj: *mut c_void, sel: *mut c_void);
    #[link_name = "objc_msgSend"]
    fn msg_send_void_bool(obj: *mut c_void, sel: *mut c_void, value: i8);
    #[link_name = "objc_msgSend"]
    fn msg_send_usize(obj: *mut c_void, sel: *mut c_void) -> usize;
    #[link_name = "objc_msgSend"]
    fn msg_send_cgimage(
        obj: *mut c_void,
        sel: *mut c_void,
        time: CMTime,
        actual_time: *mut CMTime,
        error: *mut *mut c_void,
    ) -> CFRef;
}

/// Loads AVFoundation so its classes are registered before `objc_getClass`.
#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {}

fn ns_class(name: &str) -> Result<*mut c_void, Error> {
    let literal = std::ffi::CString::new(name).map_err(|_| Error::invalid_input(format!("macos: class name {name:?} is invalid")))?;
    let class = unsafe { objc_getClass(literal.as_ptr()) };
    if class.is_null() { Err(Error::media(format!("macos: AVFoundation class {name} is unavailable"))) } else { Ok(class) }
}

fn ns_selector(name: &str) -> Result<*mut c_void, Error> {
    let literal = std::ffi::CString::new(name).map_err(|_| Error::invalid_input(format!("macos: selector {name:?} is invalid")))?;
    Ok(unsafe { sel_registerName(literal.as_ptr()) })
}

/// Decodes the frame of `path` covering `seconds` through
/// `AVAssetImageGenerator`.
///
/// The generator decodes on demand, so seeking backwards is as cheap as
/// forwards; the caller caches the result per frame. A file without a video
/// track is an error, never a silent black frame.
pub fn decode_video_frame(path: &str, seconds: f64, limits: DecodeLimits) -> Result<Bitmap, Error> {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let result = decode_video_frame_inner(path, seconds, limits);
        objc_autoreleasePoolPop(pool);
        result
    }
}

unsafe fn decode_video_frame_inner(path: &str, seconds: f64, limits: DecodeLimits) -> Result<Bitmap, Error> {
    let path_string = cf_string(path)?;
    let url = CFURLCreateWithFileSystemPath(core::ptr::null_mut(), path_string, 0, 0);
    CFRelease(path_string);
    if url.is_null() {
        return Err(Error::invalid_input(format!("macos: could not build a URL for {path:?}")));
    }

    let asset_class = ns_class("AVURLAsset")?;
    let asset = msg_send_id2(asset_class, ns_selector("URLAssetWithURL:options:")?, url, core::ptr::null_mut());
    CFRelease(url);
    if asset.is_null() {
        return Err(Error::media(format!("AVFoundation could not open {path}")));
    }

    // `vide` is `AVMediaTypeVideo`; a CFString bridges to NSString here.
    let video_type = cf_string("vide")?;
    let tracks = msg_send_id1(asset, ns_selector("tracksWithMediaType:")?, video_type);
    CFRelease(video_type);
    if tracks.is_null() || msg_send_usize(tracks, ns_selector("count")?) == 0 {
        return Err(Error::media(format!("{path} has no video track")));
    }

    let generator_class = ns_class("AVAssetImageGenerator")?;
    let allocated = msg_send_id(generator_class, ns_selector("alloc")?);
    let generator = msg_send_id1(allocated, ns_selector("initWithAsset:")?, asset);
    if generator.is_null() {
        return Err(Error::media(format!("AVFoundation could not create an image generator for {path}")));
    }
    // Honour the rotation the container declares, so the frame matches playback.
    msg_send_void_bool(generator, ns_selector("setAppliesPreferredTrackTransform:")?, 1);

    let time = CMTime::make((seconds.max(0.0) * 600.0).round() as i64, 600);
    let image = msg_send_cgimage(generator, ns_selector("copyCGImageAtTime:actualTime:error:")?, time, core::ptr::null_mut(), core::ptr::null_mut());
    // `alloc`/`init` gave us ownership.
    msg_send_void(generator, ns_selector("release")?);
    if image.is_null() {
        return Err(Error::media(format!("macOS could not decode a frame at {seconds}s from {path}")));
    }
    rgba_from_cg_image(image, path, limits)
}

/// Copies a decoded `CGImage` into the renderer's own RGBA8 bitmap.
unsafe fn rgba_from_cg_image(image: CFRef, path: &str, limits: DecodeLimits) -> Result<Bitmap, Error> {
    let width = CGImageGetWidth(image);
    let height = CGImageGetHeight(image);
    if width == 0 || height == 0 {
        CGImageRelease(image);
        return Err(Error::media(format!("image {path} has zero size")));
    }
    if width * height > limits.max_pixels {
        CGImageRelease(image);
        return Err(Error::invalid_input(format!("image {path} is {width}x{height}, above the decode limit")));
    }
    let space = CGColorSpaceCreateDeviceRGB();
    let mut rgba = vec![0u8; width * height * 4];
    let context = CGBitmapContextCreate(rgba.as_mut_ptr().cast::<c_void>(), width, height, 8, width * 4, space, BITMAP_INFO_RGBA8);
    CFRelease(space);
    if context.is_null() {
        CGImageRelease(image);
        return Err(Error::media(format!("CoreGraphics could not create a bitmap context for {path}")));
    }
    CGContextDrawImage(context, CGRect { x: 0.0, y: 0.0, width: width as f64, height: height as f64 }, image);
    CGContextRelease(context);
    CGImageRelease(image);
    Ok(Bitmap::new(width as u32, height as u32, rgba))
}
