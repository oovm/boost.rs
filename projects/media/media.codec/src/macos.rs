//! macOS codecs through the frameworks that ship with the system, using
//! hand-written `extern "C"` bindings — no third-party binding crate.
//!
//! Encoding: NV12 frames become `420v` CoreVideo pixel buffers and go
//! through a VideoToolbox `VTCompressionSession` to H.264; the length-prefixed
//! NAL stream and the `avcC` parameter sets derived from the keyframe feed
//! the crate's own MP4 muxer. Audio stays on the portable PCM path.
//!
//! Decoding: still images go through ImageIO (`CGImageSource`) into RGBA8,
//! video frames through `AVAssetImageGenerator`, and audio through an
//! `AVAssetReader` track output that asks AVFoundation for interleaved
//! stereo float32 at the caller's rate. The two AVFoundation paths speak
//! Objective-C through `objc_msgSend`, so no binding crate enters the graph.
//!
//! AVFoundation does not open the portable backend's `jpeg` sample entry, so
//! a JPEG delivery is read through the muxer's own sample table and each
//! frame is decoded by ImageIO — the same system decoder that handles still
//! images. MJPEG decoding is therefore system-provided, never third-party.

use core::ffi::c_void;

use media_image::Bitmap;
use media_types::Error;

use crate::decode::{DecodeLimits, TrajectoryBasis, VideoTrajectory};
use data_binary_mp4::mp4::{AudioParams, Muxer, VideoParams};

fn mp4_error(error: data_binary_mp4::Error) -> Error {
    Error { code: error.code, message: error.message, context: Vec::new() }
}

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
/// `kCFNumberSInt32Type` — a signed 32-bit integer. The enum values are not
/// contiguous with the integer widths, so this must stay `3`; feeding a float
/// type here turns bitrate, frame rate and sample rate into denormals.
const KCF_NUMBER_SINT32: u32 = 3;
const KCF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
/// `kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big` — RGBA byte order.
const BITMAP_INFO_RGBA8: u32 = 1 | (4 << 16);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFRef);
    fn CFStringCreateWithCString(alloc: CFRef, cstr: *const i8, encoding: u32) -> CFRef;
    fn CFNumberCreate(alloc: CFRef, number_type: u32, value_ptr: *const c_void) -> CFRef;
    fn CFURLCreateWithFileSystemPath(alloc: CFRef, path: CFRef, style: u32, is_directory: u8) -> CFRef;
    fn CFDataCreate(alloc: CFRef, bytes: *const u8, length: isize) -> CFRef;
    /// Borrowed singletons; never released.
    static kCFBooleanTrue: CFRef;
    static kCFBooleanFalse: CFRef;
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
    fn CGImageSourceCreateWithData(data: CFRef, options: CFRef) -> CFRef;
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
    }
    else {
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
    time_base: media_types::TimeBase,
    silent: bool,
}

impl MacEncoder {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        out: &std::path::Path,
        width: u32,
        height: u32,
        time_base: media_types::TimeBase,
        bitrate: u32,
        sample_rate: u32,
        with_audio: bool,
        required: Option<&str>,
    ) -> Result<Self, Error> {
        if width == 0 || height == 0 || width % 2 == 1 || height % 2 == 1 {
            return Err(Error::invalid_input(format!("macos: frame {width}x{height} must be non-zero and even for 4:2:0")));
        }
        if time_base.numerator() == 0 || time_base.denominator() == 0 {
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
        // session; the property keys are stable documented strings. The frame
        // rate hint is the rounded integer — the exact rational clock rides on
        // every frame's presentation timestamp below.
        let fps_rounded = ((u64::from(time_base.numerator()) * 2 + u64::from(time_base.denominator())) / (2 * u64::from(time_base.denominator()))) as i32;
        let property_result: Result<(), Error> = unsafe {
            (|| -> Result<(), Error> {
                for (key, value) in [
                    ("AvgBitRate", bitrate.max(1) as i32),
                    ("ExpectedFrameRate", fps_rounded.max(1)),
                    ("MaxKeyFrameInterval", (fps_rounded.max(1) * 10).max(1)),
                ] {
                    let key = cf_string(key)?;
                    let number = CFNumberCreate(core::ptr::null_mut(), KCF_NUMBER_SINT32, &value as *const i32 as *const c_void);
                    if number.is_null() {
                        CFRelease(key);
                        return Err(Error::media("macOS could not build an encoder property number"));
                    }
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
            VideoParams { fourcc: *b"avc1", width: width as u16, height: height as u16, timescale: time_base.numerator(), entry_children: Vec::new() },
            audio,
        ) {
            Ok(muxer) => muxer,
            Err(error) => {
                unsafe {
                    VTCompressionSessionInvalidate(session);
                    drop(Box::from_raw(state));
                }
                return Err(mp4_error(error));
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

        Ok(Self { session, state, muxer, width, height, time_base, silent: !with_audio })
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
        let timescale = self.time_base.numerator();
        for frame in frames {
            // The encoder echoes the frame duration in its own timescale; map it
            // to the track timescale, falling back to the exact denominator.
            let duration = if frame.duration.timescale > 0 && frame.duration.value >= 0 {
                (frame.duration.value * i64::from(timescale) / i64::from(frame.duration.timescale)) as u32
            }
            else {
                self.time_base.denominator()
            };
            self.muxer.write_video_sample(&frame.data, duration.max(1), frame.sync).map_err(mp4_error)?;
        }
        Ok(())
    }

    pub fn write_video(&mut self, nv12: &[u8], frame: u32) -> Result<(), Error> {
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

            // The presentation timestamp and duration carry the exact rational
            // clock: frame N sits at N·denominator ticks on a numerator timescale.
            let pts = CMTime::make(i64::from(frame) * i64::from(self.time_base.denominator()), self.time_base.numerator() as i32);
            let duration = CMTime::make(i64::from(self.time_base.denominator()), self.time_base.numerator() as i32);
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
        self.muxer.write_audio_sample(&bytes, frames).map_err(mp4_error)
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
        let close = self.muxer.finish().map_err(mp4_error);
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
    fn msg_send_bool(obj: *mut c_void, sel: *mut c_void) -> i8;
    #[link_name = "objc_msgSend"]
    fn msg_send_void1(obj: *mut c_void, sel: *mut c_void, a: *mut c_void);
    #[link_name = "objc_msgSend"]
    fn msg_send_id_usize(obj: *mut c_void, sel: *mut c_void, index: usize) -> *mut c_void;
    #[link_name = "objc_msgSend"]
    fn msg_send_id_error(obj: *mut c_void, sel: *mut c_void, a: *mut c_void, error: *mut CFRef) -> *mut c_void;
    #[link_name = "objc_msgSend"]
    fn msg_send_dictionary(class: *mut c_void, sel: *mut c_void, objects: *const CFRef, keys: *const CFRef, count: usize) -> *mut c_void;
    #[link_name = "objc_msgSend"]
    fn msg_send_cstr(obj: *mut c_void, sel: *mut c_void) -> *const i8;
    #[link_name = "objc_msgSend"]
    fn msg_send_cgimage(obj: *mut c_void, sel: *mut c_void, time: CMTime, actual_time: *mut CMTime, error: *mut *mut c_void) -> CFRef;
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
/// Decodes a frame of `path` covering `seconds`.
pub fn decode_video_frame(path: &str, seconds: f64, limits: DecodeLimits) -> Result<Bitmap, Error> {
    MacVideo::open(path)?.frame_at(seconds, limits)
}

/// An opened video file.
///
/// A portable delivery has its sample table read once and its frames decoded
/// by ImageIO; every other file goes through AVFoundation. The portable
/// backend muxes JPEG samples under a `jpeg` sample entry that AVFoundation
/// refuses to open, while the frames themselves are ordinary JPEGs — so the
/// muxer's table says where a frame starts and the system image decoder turns
/// it into RGBA, with no third-party demuxer or codec involved.
pub(crate) struct MacVideo {
    path: String,
    portable: Option<data_binary_mp4::mp4read::VideoTrack>,
}

impl MacVideo {
    pub(crate) fn open(path: &str) -> Result<Self, Error> {
        let portable = data_binary_mp4::mp4read::read_video_track(std::path::Path::new(path)).ok().filter(|track| &track.fourcc == b"jpeg");
        if portable.as_ref().is_some_and(|track| track.width == 0 || track.height == 0) {
            return Err(Error::media(format!("video {path} declares a zero frame size")));
        }
        Ok(Self { path: path.to_string(), portable })
    }

    pub(crate) fn frame_at(&mut self, seconds: f64, limits: DecodeLimits) -> Result<Bitmap, Error> {
        if let Some(track) = &self.portable {
            let path = std::path::Path::new(&self.path);
            let index = track.sample_at(seconds);
            let bytes = track.read_sample(path, index).map_err(mp4_error)?;
            return decode_jpeg_sample(&bytes, path, limits);
        }
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let result = decode_video_frame_inner(&self.path, seconds, limits);
            objc_autoreleasePoolPop(pool);
            result
        }
    }

    /// Reads the portable sample table as the video track's index.
    ///
    /// The AVFoundation path exposes no frame table here, so it reports unknown
    /// instead of clamping the last frame.
    pub(crate) fn probe(&self) -> Result<VideoTrajectory, Error> {
        let Some(track) = &self.portable
        else {
            return Ok(VideoTrajectory::unknown());
        };
        if track.durations.is_empty() {
            return Ok(VideoTrajectory::unknown());
        }
        let timescale = track.timescale.max(1) as f64;
        let total: u64 = track.durations.iter().map(|d| u64::from(*d)).sum();
        let last_index = track.durations.len() - 1;
        let last_duration = track.durations[last_index] as f64 / timescale;
        let last_pts = track.durations[..last_index].iter().map(|d| u64::from(*d)).sum::<u64>() as f64 / timescale;
        Ok(VideoTrajectory {
            frame_count: Some(track.samples.len() as u64),
            frame_rate: None,
            first_pts: Some(0.0),
            last_pts: Some(last_pts),
            last_duration: Some(last_duration),
            span_seconds: Some(total as f64 / timescale),
            basis: TrajectoryBasis::ContainerIndex,
        })
    }
}

/// Decodes one JPEG sample with ImageIO.
fn decode_jpeg_sample(bytes: &[u8], path: &std::path::Path, limits: DecodeLimits) -> Result<Bitmap, Error> {
    if bytes.is_empty() {
        return Err(Error::media(format!("video {} has an empty frame", path.display())));
    }
    unsafe {
        let data = CFDataCreate(core::ptr::null_mut(), bytes.as_ptr(), bytes.len() as isize);
        if data.is_null() {
            return Err(Error::media(format!("macOS could not copy a frame of {}", path.display())));
        }
        let source = CGImageSourceCreateWithData(data, core::ptr::null_mut());
        CFRelease(data);
        if source.is_null() {
            return Err(Error::media(format!("ImageIO could not read a frame of {}", path.display())));
        }
        let image = CGImageSourceCreateImageAtIndex(source, 0, core::ptr::null_mut());
        CFRelease(source);
        if image.is_null() {
            return Err(Error::media(format!("ImageIO could not decode a frame of {}", path.display())));
        }
        let label = path.display().to_string();
        rgba_from_cg_image(image, &label, limits)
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

    // The generator resolves the video track itself. Asking `-tracks` first is
    // both an extra round trip and a synchronous property that newer SDKs no
    // longer populate; a missing track surfaces as the decode error below.
    let generator_class = ns_class("AVAssetImageGenerator")?;
    let allocated = msg_send_id(generator_class, ns_selector("alloc")?);
    let generator = msg_send_id1(allocated, ns_selector("initWithAsset:")?, asset);
    if generator.is_null() {
        return Err(Error::media(format!("AVFoundation could not create an image generator for {path}")));
    }
    // Honour the rotation the container declares, so the frame matches playback.
    msg_send_void_bool(generator, ns_selector("setAppliesPreferredTrackTransform:")?, 1);

    let time = CMTime::make((seconds.max(0.0) * 600.0).round() as i64, 600);
    let image =
        msg_send_cgimage(generator, ns_selector("copyCGImageAtTime:actualTime:error:")?, time, core::ptr::null_mut(), core::ptr::null_mut());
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

// ---------------------------------------------------------------------------
// Audio import through AVAssetReader.
//
// A track output is asked for interleaved float32 stereo at the caller's rate,
// so AVFoundation does the decoding, channel mapping and resampling and this
// module only copies sample frames out of the `AudioBufferList`.
// ---------------------------------------------------------------------------

/// `kAudioFormatLinearPCM` ('lpcm')
const AUDIO_FORMAT_LINEAR_PCM: u32 = 0x6c70_636d;
/// `kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment`
const AUDIO_ALIGNMENT_FLAG: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioBuffer {
    number_channels: u32,
    data_byte_size: u32,
    data: *mut c_void,
}

/// `AudioBufferList` with room for the stereo pair a non-interleaved output
/// would use. The declared layout is `{ UInt32, AudioBuffer[1] }`; the extra
/// slots only make the allocation big enough, and the count is what matters.
#[repr(C)]
struct AudioBufferList {
    buffer_count: u32,
    buffers: [AudioBuffer; 4],
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sample: CFRef,
        buffer_list_size_out: *mut usize,
        buffer_list: *mut AudioBufferList,
        buffer_list_size: usize,
        block_buffer_structure_allocator: CFRef,
        block_buffer_block_allocator: CFRef,
        flags: u32,
        block_buffer_out: *mut CFRef,
    ) -> i32;
    fn CMSampleBufferInvalidate(sample: CFRef);
}

/// Decodes the first audio track to interleaved stereo f32 at `sample_rate`.
pub fn decode_audio(path: &str, sample_rate: u32, limits: DecodeLimits) -> Result<Vec<[f32; 2]>, Error> {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let result = decode_audio_inner(path, sample_rate, limits);
        objc_autoreleasePoolPop(pool);
        result
    }
}

/// Reads a PCM/float WAV in-tree when its declared rate already matches.
///
/// `None` means "not a WAV this module can finish", so the caller keeps the
/// AVFoundation fallback for compressed containers and rate conversion.
fn read_wav_frames(path: &str, sample_rate: u32, limits: DecodeLimits) -> Result<Option<Vec<[f32; 2]>>, Error> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return Ok(None),
    };
    let parsed = data_binary_wav::parse_wav_pcm16(&bytes)
        .map(|wav| (wav.sample_rate, wav.frames))
        .or_else(|| data_binary_wav::parse_wav_f32(&bytes).map(|wav| (wav.sample_rate, wav.frames)))
        .or_else(|| data_binary_wav::parse_wav_pcm24(&bytes).map(|wav| (wav.sample_rate, wav.frames)));
    let Some((rate, frames)) = parsed
    else {
        return Ok(None);
    };
    if rate != sample_rate {
        return Ok(None);
    }
    if frames.len() > limits.max_audio_frames {
        return Err(Error::invalid_input(format!("audio {path} exceeds the {} frame decode limit", limits.max_audio_frames)));
    }
    Ok(Some(frames))
}

unsafe fn decode_audio_inner(path: &str, sample_rate: u32, limits: DecodeLimits) -> Result<Vec<[f32; 2]>, Error> {
    if sample_rate == 0 {
        return Err(Error::invalid_input("macos: audio sample rate must be positive"));
    }
    // A WAV is a RIFF container this crate already parses; handing one to
    // `AVAssetReaderTrackOutput` raises an Objective-C exception on newer SDKs,
    // and that cannot unwind through Rust. Decode the PCM payload in-tree when
    // the declared rate already matches the request.
    if let Some(frames) = read_wav_frames(path, sample_rate, limits)? {
        return Ok(frames);
    }
    let path_string = cf_string(path)?;
    let url = CFURLCreateWithFileSystemPath(core::ptr::null_mut(), path_string, 0, 0);
    CFRelease(path_string);
    if url.is_null() {
        return Err(Error::invalid_input(format!("macos: could not build a URL for {path:?}")));
    }
    let asset = msg_send_id2(ns_class("AVURLAsset")?, ns_selector("URLAssetWithURL:options:")?, url, core::ptr::null_mut());
    CFRelease(url);
    if asset.is_null() {
        return Err(Error::media(format!("AVFoundation could not open {path}")));
    }

    let media_type = cf_string("soun")?;
    let tracks = msg_send_id1(asset, ns_selector("tracksWithMediaType:")?, media_type);
    CFRelease(media_type);
    if tracks.is_null() || msg_send_usize(tracks, ns_selector("count")?) == 0 {
        return Err(Error::media(format!("audio {path} has no audio track")));
    }
    let track = msg_send_id_usize(tracks, ns_selector("objectAtIndex:")?, 0);

    let allocated = msg_send_id(ns_class("AVAssetReader")?, ns_selector("alloc")?);
    let mut reader_error: CFRef = core::ptr::null_mut();
    let reader = msg_send_id_error(allocated, ns_selector("initWithAsset:error:")?, asset, &mut reader_error);
    if reader.is_null() {
        let detail = if reader_error.is_null() { String::new() } else { unsafe { description_of(reader_error) } };
        return Err(Error::media(format!("AVAssetReader could not open {path}{detail}")));
    }

    let settings = match track_output_settings(sample_rate) {
        Ok(settings) => settings,
        Err(error) => {
            msg_send_void(reader, ns_selector("release")?);
            return Err(error);
        }
    };
    let allocated = msg_send_id(ns_class("AVAssetReaderTrackOutput")?, ns_selector("alloc")?);
    let output = msg_send_id2(allocated, ns_selector("initWithTrack:outputSettings:")?, track, settings);
    if output.is_null() {
        msg_send_void(reader, ns_selector("release")?);
        return Err(Error::media(format!("AVFoundation could not open the audio track of {path}")));
    }
    // `addOutput:` retains the output, so the local reference goes away.
    msg_send_void1(reader, ns_selector("addOutput:")?, output);
    msg_send_void(output, ns_selector("release")?);

    if msg_send_bool(reader, ns_selector("startReading")?) == 0 {
        msg_send_void(reader, ns_selector("release")?);
        return Err(Error::media(format!("AVAssetReader refused to start reading {path}")));
    }

    let mut out: Vec<[f32; 2]> = Vec::new();
    loop {
        let sample = msg_send_id(reader, ns_selector("copyNextSampleBuffer")?);
        if sample.is_null() {
            break;
        }
        let result = append_audio_buffer(sample, &mut out, limits, path);
        CMSampleBufferInvalidate(sample);
        CFRelease(sample);
        result?;
    }
    msg_send_void(reader, ns_selector("release")?);
    Ok(out)
}

/// Builds the dictionary that asks a track output for interleaved stereo f32.
///
/// The keys are plain strings and the values are `CFNumber`/`CFBoolean`
/// (toll-free bridged to `NSNumber`), so no AVFoundation constant has to be
/// imported as a data symbol.
unsafe fn track_output_settings(sample_rate: u32) -> Result<CFRef, Error> {
    let keys = [
        cf_string("AVFormatIDKey")?,
        cf_string("AVSampleRateKey")?,
        cf_string("AVNumberOfChannelsKey")?,
        cf_string("AVLinearPCMBitDepthKey")?,
        cf_string("AVLinearPCMIsFloatKey")?,
        cf_string("AVLinearPCMIsNonInterleaved")?,
    ];
    let values = [
        cf_number(AUDIO_FORMAT_LINEAR_PCM as i32),
        cf_number(sample_rate as i32),
        cf_number(2),
        cf_number(32),
        unsafe { kCFBooleanTrue },
        unsafe { kCFBooleanFalse },
    ];
    // `dictionaryWithObjects:forKeys:count:` raises an Objective-C exception
    // on a nil value, which cannot unwind through Rust; refuse before the call.
    if values[..4].iter().any(|value| value.is_null()) {
        for key in keys {
            CFRelease(key);
        }
        for value in &values[..4] {
            if !value.is_null() {
                CFRelease(*value);
            }
        }
        return Err(Error::media("macOS could not build the audio output settings"));
    }
    let dictionary = msg_send_dictionary(
        ns_class("NSDictionary")?,
        ns_selector("dictionaryWithObjects:forKeys:count:")?,
        values.as_ptr(),
        keys.as_ptr(),
        keys.len(),
    );
    // The dictionary retains what it keeps; the booleans are borrowed.
    for key in keys {
        CFRelease(key);
    }
    for value in [values[0], values[1], values[2], values[3]] {
        CFRelease(value);
    }
    if dictionary.is_null() {
        return Err(Error::media("macOS could not build the audio output settings"));
    }
    Ok(dictionary)
}

fn cf_number(value: i32) -> CFRef {
    unsafe { CFNumberCreate(core::ptr::null_mut(), KCF_NUMBER_SINT32, &value as *const i32 as *const c_void) }
}

/// Copies one decoded sample buffer's frames into `out`.
unsafe fn append_audio_buffer(sample: CFRef, out: &mut Vec<[f32; 2]>, limits: DecodeLimits, path: &str) -> Result<(), Error> {
    let mut list =
        AudioBufferList { buffer_count: 0, buffers: [AudioBuffer { number_channels: 0, data_byte_size: 0, data: core::ptr::null_mut() }; 4] };
    let mut needed = 0usize;
    let mut block: CFRef = core::ptr::null_mut();
    let status = unsafe {
        CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sample,
            &mut needed,
            &mut list,
            core::mem::size_of::<AudioBufferList>(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            AUDIO_ALIGNMENT_FLAG,
            &mut block,
        )
    };
    if status != 0 {
        if !block.is_null() {
            CFRelease(block);
        }
        return Err(Error::media(format!("macOS could not read an audio buffer from {path}: status {status}")));
    }

    let result = match list.buffer_count {
        0 => Ok(()),
        1 => {
            let buffer = list.buffers[0];
            if buffer.data.is_null() || buffer.data_byte_size == 0 {
                Ok(())
            }
            else {
                let bytes = unsafe { std::slice::from_raw_parts(buffer.data.cast::<u8>(), buffer.data_byte_size as usize) };
                push_interleaved(bytes, out, limits, path)
            }
        }
        _ => {
            let left = list.buffers[0];
            let right = list.buffers[1];
            if left.data.is_null() || right.data.is_null() {
                Ok(())
            }
            else {
                let left = unsafe { std::slice::from_raw_parts(left.data.cast::<f32>(), left.data_byte_size as usize / 4) };
                let right = unsafe { std::slice::from_raw_parts(right.data.cast::<f32>(), right.data_byte_size as usize / 4) };
                push_planar(left, right, out, limits, path)
            }
        }
    };
    // The block buffer owns the sample memory the slices above pointed into.
    if !block.is_null() {
        CFRelease(block);
    }
    result
}

fn push_interleaved(bytes: &[u8], out: &mut Vec<[f32; 2]>, limits: DecodeLimits, path: &str) -> Result<(), Error> {
    for chunk in bytes.as_chunks::<8>().0 {
        if out.len() >= limits.max_audio_frames {
            return Err(Error::invalid_input(format!("audio {path} exceeds the {} frame decode limit", limits.max_audio_frames)));
        }
        out.push([f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]), f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]])]);
    }
    Ok(())
}

fn push_planar(left: &[f32], right: &[f32], out: &mut Vec<[f32; 2]>, limits: DecodeLimits, path: &str) -> Result<(), Error> {
    for (l, r) in left.iter().zip(right) {
        if out.len() >= limits.max_audio_frames {
            return Err(Error::invalid_input(format!("audio {path} exceeds the {} frame decode limit", limits.max_audio_frames)));
        }
        out.push([*l, *r]);
    }
    Ok(())
}

/// Human-readable form of the `NSError` an initializer handed back.
unsafe fn description_of(error: CFRef) -> String {
    let text = unsafe { msg_send_id(error, sel_registerName(c"description".as_ptr())) };
    if text.is_null() {
        return String::new();
    }
    let utf8 = unsafe { msg_send_cstr(text, sel_registerName(c"UTF8String".as_ptr())) };
    if utf8.is_null() {
        return String::new();
    }
    format!(": {}", unsafe { std::ffi::CStr::from_ptr(utf8) }.to_string_lossy())
}
