//! Linux media import through the GStreamer runtime the desktop already ships.
//!
//! GStreamer is loaded with `dlopen` the first time it is needed, so this
//! crate gains no dependency and a host without GStreamer simply reports the
//! import capabilities as unavailable instead of failing to build or link.
//! Every call goes through the documented C ABI; nothing here binds to a
//! Rust crate.
//!
//! One pipeline shape serves every import. GStreamer parses the description
//! itself, the file location is set on the `filesrc` element directly (never
//! spliced into the parse string, so paths need no quoting), and the pipeline
//! ends in an `appsink`, which hands this module exactly one decoded buffer
//! at a time:
//!
//! * Images and video frames decode through `decodebin ! videoconvert` into
//!   RGBA. A frame at time `t` is requested with a flushing, accurate seek
//!   while the pipeline sits in PAUSED, and the sink's preroll is the frame
//!   at `t` — the same ask-for-a-time contract the macOS generator provides.
//! * Audio decodes through `audioconvert ! audioresample` into interleaved
//!   stereo f32 at the caller's rate and is drained until end of stream.

use core::ffi::{c_char, c_void};
use std::{
    ffi::{CStr, CString},
    ptr,
    sync::OnceLock,
};

use media_image::Bitmap;
use media_types::Error;

use crate::decode::DecodeLimits;

/// `RTLD_NOW`
const RTLD_NOW: i32 = 2;
/// `GST_STATE_NULL`
const STATE_NULL: u32 = 1;
/// `GST_STATE_PAUSED`
const STATE_PAUSED: u32 = 3;
/// `GST_STATE_PLAYING`
const STATE_PLAYING: u32 = 4;
/// `GST_STATE_CHANGE_FAILURE`
const STATE_CHANGE_FAILURE: u32 = 0;
/// `GST_STATE_CHANGE_ASYNC`
const STATE_CHANGE_ASYNC: u32 = 2;
/// `GST_FORMAT_TIME`
const FORMAT_TIME: u32 = 3;
/// `GST_SEEK_FLAG_FLUSH | GST_SEEK_FLAG_ACCURATE`
const SEEK_FLAGS: u32 = 1 | 4;
/// `GST_MAP_READ`
const MAP_READ: u32 = 1;
/// `GST_MESSAGE_EOS | GST_MESSAGE_ERROR`
const MESSAGE_EOS_OR_ERROR: u32 = 1 | 2;
/// How long a single pipeline step may wait before the host is told it hung.
const TIMEOUT: u64 = 5_000_000_000;

/// The object description shared by still images and video frames.
const FRAME_TAIL: &str = "decodebin ! videoconvert ! video/x-raw,format=RGBA ! appsink name=sink max-buffers=1 drop=true sync=false";

#[link(name = "dl")]
unsafe extern "C" {
    fn dlopen(file: *const c_char, mode: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
}

/// `GstMapInfo` — one mapped buffer view.
#[repr(C)]
struct GstMapInfo {
    memory: *mut c_void,
    flags: u32,
    data: *mut u8,
    size: usize,
    maxsize: usize,
}

/// `GError` — `GQuark domain`, `gint code`, `gchar *message`.
#[repr(C)]
struct GErrorRepr {
    domain: u32,
    code: i32,
    message: *mut c_char,
}

/// Every GStreamer entry point this module uses, resolved once.
struct Gst {
    /// Kept alive for the process lifetime; GStreamer must never be unloaded
    /// under threads it is still running. Stored as integers so the resolved
    /// table can live in a `static`.
    _handles: Vec<usize>,
    init: unsafe extern "C" fn(*mut i32, *mut *mut *mut c_char),
    parse_launch: unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> *mut c_void,
    bin_get_by_name: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    element_set_state: unsafe extern "C" fn(*mut c_void, u32) -> u32,
    element_get_state: unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32, u64) -> u32,
    element_seek_simple: unsafe extern "C" fn(*mut c_void, u32, u32, i64) -> i32,
    element_get_bus: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    bus_timed_pop_filtered: unsafe extern "C" fn(*mut c_void, u64, u32) -> *mut c_void,
    message_parse_error: unsafe extern "C" fn(*mut c_void, *mut *mut c_void, *mut *mut c_char),
    message_unref: unsafe extern "C" fn(*mut c_void),
    object_unref: unsafe extern "C" fn(*mut c_void),
    object_set: unsafe extern "C" fn(*mut c_void, *const c_char, ...),
    sample_get_buffer: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    sample_get_caps: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    sample_unref: unsafe extern "C" fn(*mut c_void),
    buffer_map: unsafe extern "C" fn(*mut c_void, *mut GstMapInfo, u32) -> i32,
    buffer_unmap: unsafe extern "C" fn(*mut c_void, *mut GstMapInfo),
    caps_get_structure: unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void,
    structure_get_int: unsafe extern "C" fn(*mut c_void, *const c_char, *mut i32) -> i32,
    app_sink_try_pull_sample: unsafe extern "C" fn(*mut c_void, u64) -> *mut c_void,
    app_sink_try_pull_preroll: unsafe extern "C" fn(*mut c_void, u64) -> *mut c_void,
    app_sink_is_eos: unsafe extern "C" fn(*mut c_void) -> i32,
    error_free: unsafe extern "C" fn(*mut c_void),
    g_free: unsafe extern "C" fn(*mut c_void),
    type_name_from_instance: unsafe extern "C" fn(*mut c_void) -> *const c_char,
}

impl Gst {
    /// Opens the GStreamer libraries and resolves the entry points.
    fn load() -> Result<Self, String> {
        let mut handles = Vec::new();
        for library in ["libgstreamer-1.0.so.0", "libgstapp-1.0.so.0", "libgobject-2.0.so.0", "libglib-2.0.so.0"] {
            let handle = unsafe { open_library(library) };
            if handle.is_null() {
                return Err(format!("{library} is not installed"));
            }
            handles.push(handle as usize);
        }
        let gst = unsafe {
            Self {
                _handles: handles.clone(),
                init: lookup(&handles, "gst_init")?,
                parse_launch: lookup(&handles, "gst_parse_launch")?,
                bin_get_by_name: lookup(&handles, "gst_bin_get_by_name")?,
                element_set_state: lookup(&handles, "gst_element_set_state")?,
                element_get_state: lookup(&handles, "gst_element_get_state")?,
                element_seek_simple: lookup(&handles, "gst_element_seek_simple")?,
                element_get_bus: lookup(&handles, "gst_element_get_bus")?,
                bus_timed_pop_filtered: lookup(&handles, "gst_bus_timed_pop_filtered")?,
                message_parse_error: lookup(&handles, "gst_message_parse_error")?,
                message_unref: lookup(&handles, "gst_message_unref")?,
                object_unref: lookup(&handles, "gst_object_unref")?,
                object_set: lookup(&handles, "g_object_set")?,
                sample_get_buffer: lookup(&handles, "gst_sample_get_buffer")?,
                sample_get_caps: lookup(&handles, "gst_sample_get_caps")?,
                sample_unref: lookup(&handles, "gst_sample_unref")?,
                buffer_map: lookup(&handles, "gst_buffer_map")?,
                buffer_unmap: lookup(&handles, "gst_buffer_unmap")?,
                caps_get_structure: lookup(&handles, "gst_caps_get_structure")?,
                structure_get_int: lookup(&handles, "gst_structure_get_int")?,
                app_sink_try_pull_sample: lookup(&handles, "gst_app_sink_try_pull_sample")?,
                app_sink_try_pull_preroll: lookup(&handles, "gst_app_sink_try_pull_preroll")?,
                app_sink_is_eos: lookup(&handles, "gst_app_sink_is_eos")?,
                error_free: lookup(&handles, "g_error_free")?,
                g_free: lookup(&handles, "g_free")?,
                type_name_from_instance: lookup(&handles, "g_type_name_from_instance")?,
            }
        };
        // `gst_init` is idempotent; passing no argv skips option parsing.
        unsafe { (gst.init)(ptr::null_mut(), ptr::null_mut()) };
        Ok(gst)
    }
}

unsafe fn open_library(name: &str) -> *mut c_void {
    let Ok(literal) = CString::new(name)
    else {
        return ptr::null_mut();
    };
    unsafe { dlopen(literal.as_ptr(), RTLD_NOW) }
}

/// Resolves one symbol from the first library that exports it.
unsafe fn lookup<T: Copy>(handles: &[usize], name: &str) -> Result<T, String> {
    let literal = CString::new(name).map_err(|_| format!("{name} is not a valid symbol name"))?;
    for handle in handles {
        let symbol = unsafe { dlsym(*handle as *mut c_void, literal.as_ptr()) };
        if !symbol.is_null() {
            // Every symbol below is a function pointer with the same width.
            return Ok(unsafe { core::mem::transmute_copy(&symbol) });
        }
    }
    Err(format!("GStreamer does not export {name}"))
}

static GST: OnceLock<Result<Gst, String>> = OnceLock::new();

fn gst() -> Result<&'static Gst, Error> {
    match GST.get_or_init(Gst::load) {
        Ok(gst) => Ok(gst),
        Err(reason) => Err(Error::unsupported(format!("media import needs the system GStreamer runtime: {reason}"))),
    }
}

/// Whether this host can import media through GStreamer right now.
///
/// Probed once: the libraries do not appear during a run, and a missing
/// runtime must be reported in [`crate::Capabilities`] before the first frame
/// rather than as a failure halfway through a render.
#[must_use]
pub fn gstreamer_available() -> bool {
    GST.get_or_init(Gst::load).is_ok()
}

/// Decodes a still image to RGBA8.
pub fn decode_image(path: &str, limits: DecodeLimits) -> Result<Bitmap, Error> {
    let pipeline = open_frame_pipeline(path)?;
    pipeline.preroll(TIMEOUT)?;
    let sample = pipeline.pull_preroll()?;
    sample_bitmap(pipeline.gst, sample, path, limits)
}

/// Decodes the video frame of `path` covering `seconds`.
///
/// The pipeline prerolls, then seeks; the preroll after the flush is exactly
/// the frame at `seconds`. Seeking backwards costs the same as forwards, and
/// the caller caches the result per frame.
pub fn decode_video_frame(path: &str, seconds: f64, limits: DecodeLimits) -> Result<Bitmap, Error> {
    let pipeline = open_frame_pipeline(path)?;
    pipeline.preroll(TIMEOUT)?;
    if seconds > 0.0 {
        pipeline.seek(seconds)?;
    }
    let sample = pipeline.pull_preroll()?;
    sample_bitmap(pipeline.gst, sample, path, limits)
}

/// An opened video file.
///
/// Every frame builds its own short pipeline, so the handle only remembers the
/// path. Keeping a pipeline across frames is a pure optimisation the seam
/// allows later without touching the callers.
pub(crate) struct LinuxVideo {
    path: String,
}

impl LinuxVideo {
    pub(crate) fn open(path: &str) -> Result<Self, Error> {
        Ok(Self { path: path.to_string() })
    }

    pub(crate) fn frame_at(&mut self, seconds: f64, limits: DecodeLimits) -> Result<Bitmap, Error> {
        decode_video_frame(&self.path, seconds, limits)
    }
}

/// Decodes the first audio stream to interleaved stereo f32 at `sample_rate`.
pub fn decode_audio(path: &str, sample_rate: u32, limits: DecodeLimits) -> Result<Vec<[f32; 2]>, Error> {
    let gst = gst()?;
    if sample_rate == 0 {
        return Err(Error::invalid_input("linux: audio sample rate must be positive"));
    }
    let tail = format!(
        "decodebin ! audioconvert ! audioresample ! audio/x-raw,format=F32LE,channels=2,rate={sample_rate} ! appsink name=sink sync=false"
    );
    let pipeline = Pipeline::open(gst, path, &tail)?;
    // Preroll first (the same startup the frame path uses), then let the
    // pipeline run: pulling before it settles starts the sink half-built.
    pipeline.preroll(TIMEOUT)?;
    let state = unsafe { (gst.element_set_state)(pipeline.element, STATE_PLAYING) };
    if state == STATE_CHANGE_FAILURE {
        return Err(pipeline.failure());
    }

    // A sink that stopped being an app sink between opening and the first
    // pull would otherwise only produce GStreamer criticals.
    let kind = unsafe { object_type_name(gst, pipeline.sink) };
    if kind != "GstAppSink" {
        return Err(Error::media(format!("linux: the audio sink became {kind}")));
    }

    let mut out: Vec<[f32; 2]> = Vec::new();
    loop {
        let sample = unsafe { (gst.app_sink_try_pull_sample)(pipeline.sink, TIMEOUT) };
        if sample.is_null() {
            if unsafe { (gst.app_sink_is_eos)(pipeline.sink) } != 0 {
                break;
            }
            return Err(pipeline.failure());
        }
        let result = unsafe { sample_audio(gst, sample, &mut out, limits, path) };
        unsafe { (gst.sample_unref)(sample) };
        result?;
    }
    Ok(out)
}

fn open_frame_pipeline(path: &str) -> Result<Pipeline<'static>, Error> {
    Pipeline::open(gst()?, path, FRAME_TAIL)
}

/// One parsed pipeline plus the `appsink` samples come out of.
struct Pipeline<'a> {
    gst: &'a Gst,
    element: *mut c_void,
    sink: *mut c_void,
}

impl<'a> Pipeline<'a> {
    /// Parses `filesrc ! <tail>`, pins the file location, and resolves the
    /// source and sink by name.
    fn open(gst: &'a Gst, path: &str, tail: &str) -> Result<Self, Error> {
        let description = format!("filesrc name=source ! {tail}");
        let text = CString::new(description).map_err(|_| Error::invalid_input("linux: pipeline description contains a NUL"))?;
        let mut parse_error: *mut c_void = ptr::null_mut();
        let element = unsafe { (gst.parse_launch)(text.as_ptr(), &mut parse_error) };
        if !parse_error.is_null() {
            let message = unsafe { take_gerror(gst, parse_error) };
            if !element.is_null() {
                unsafe { (gst.object_unref)(element) };
            }
            return Err(Error::media(format!("GStreamer rejected the pipeline: {message}")));
        }
        if element.is_null() {
            return Err(Error::media("GStreamer returned no pipeline"));
        }

        let sink = unsafe { (gst.bin_get_by_name)(element, c"sink".as_ptr()) };
        let source = unsafe { (gst.bin_get_by_name)(element, c"source".as_ptr()) };
        if sink.is_null() || source.is_null() {
            if !sink.is_null() {
                unsafe { (gst.object_unref)(sink) };
            }
            if !source.is_null() {
                unsafe { (gst.object_unref)(source) };
            }
            unsafe { (gst.object_unref)(element) };
            return Err(Error::media("GStreamer pipeline has no source or sink"));
        }

        // A pipeline whose tail is not an appsink would only fail later inside
        // GStreamer, so the element kind is checked once, here.
        let kind = unsafe { object_type_name(gst, sink) };
        if kind != "GstAppSink" {
            unsafe {
                (gst.object_unref)(source);
                (gst.object_unref)(sink);
                (gst.object_unref)(element);
            }
            return Err(Error::media(format!("GStreamer pipeline ends in {kind}, not an appsink")));
        }

        // The location is a property, not part of the parse string, so spaces
        // and quotes in a path need no escaping.
        match CString::new(path) {
            Ok(literal) => unsafe {
                (gst.object_set)(source, c"location".as_ptr(), literal.as_ptr(), ptr::null::<c_char>());
            },
            Err(_) => {
                unsafe {
                    (gst.object_unref)(source);
                    (gst.object_unref)(sink);
                    (gst.object_unref)(element);
                }
                return Err(Error::invalid_input("linux: media path contains a NUL byte"));
            }
        }
        // Both lookups are `transfer full`, so each holds a reference of its
        // own; the source is done once its location is set.
        unsafe { (gst.object_unref)(source) };
        Ok(Self { gst, element, sink })
    }

    /// Waits until the pipeline is ready to hand out its first frame.
    fn preroll(&self, timeout: u64) -> Result<(), Error> {
        let state = unsafe { (self.gst.element_set_state)(self.element, STATE_PAUSED) };
        if state == STATE_CHANGE_FAILURE {
            return Err(self.failure());
        }
        let result = unsafe { (self.gst.element_get_state)(self.element, ptr::null_mut(), ptr::null_mut(), timeout) };
        match result {
            STATE_CHANGE_FAILURE => Err(self.failure()),
            STATE_CHANGE_ASYNC => Err(Error::media("GStreamer did not preroll within the time limit")),
            _ => Ok(()),
        }
    }

    /// Seeks to `seconds`; the following preroll is the frame at that time.
    fn seek(&self, seconds: f64) -> Result<(), Error> {
        let position = (seconds.max(0.0) * 1e9) as i64;
        let ok = unsafe { (self.gst.element_seek_simple)(self.element, FORMAT_TIME, SEEK_FLAGS, position) };
        if ok == 0 {
            return Err(Error::media("GStreamer could not seek this file"));
        }
        let result = unsafe { (self.gst.element_get_state)(self.element, ptr::null_mut(), ptr::null_mut(), TIMEOUT) };
        if result == STATE_CHANGE_FAILURE {
            return Err(self.failure());
        }
        Ok(())
    }

    /// Pulls the frame the sink prerolled and returns it owned by the caller.
    fn pull_preroll(&self) -> Result<*mut c_void, Error> {
        let sample = unsafe { (self.gst.app_sink_try_pull_preroll)(self.sink, TIMEOUT) };
        if !sample.is_null() {
            return Ok(sample);
        }
        // Some decoders deliver the first buffer before the sink prerolls.
        let sample = unsafe { (self.gst.app_sink_try_pull_sample)(self.sink, TIMEOUT) };
        if sample.is_null() { Err(self.failure()) } else { Ok(sample) }
    }

    /// The pipeline's own error, or the end-of-stream note when it just ended.
    fn failure(&self) -> Error {
        unsafe {
            let bus = (self.gst.element_get_bus)(self.element);
            if bus.is_null() {
                return Error::media("GStreamer pipeline failed without a bus");
            }
            let message = (self.gst.bus_timed_pop_filtered)(bus, 0, MESSAGE_EOS_OR_ERROR);
            (self.gst.object_unref)(bus);
            if message.is_null() {
                return Error::media("GStreamer produced no frame");
            }
            let mut error: *mut c_void = ptr::null_mut();
            let mut debug: *mut c_char = ptr::null_mut();
            (self.gst.message_parse_error)(message, &mut error, &mut debug);
            // Only an ERROR message fills these in; an EOS leaves them null.
            let text =
                if error.is_null() { String::from("the stream ended before a frame was produced") } else { take_gerror(self.gst, error) };
            if !debug.is_null() {
                (self.gst.g_free)(debug.cast());
            }
            (self.gst.message_unref)(message);
            Error::media(format!("GStreamer: {text}"))
        }
    }
}

impl Drop for Pipeline<'_> {
    fn drop(&mut self) {
        unsafe {
            // Stopping a playing pipeline is asynchronous. The state has to
            // settle (its streaming threads join on the way down) before any
            // reference is released, or a thread can still touch the sink
            // while this handle takes it apart.
            (self.gst.element_set_state)(self.element, STATE_NULL);
            (self.gst.element_get_state)(self.element, ptr::null_mut(), ptr::null_mut(), TIMEOUT);
            (self.gst.object_unref)(self.sink);
            (self.gst.object_unref)(self.element);
        }
    }
}

/// The GType name of an object, used to reject a pipeline built wrongly.
unsafe fn object_type_name(gst: &Gst, object: *mut c_void) -> String {
    let name = unsafe { (gst.type_name_from_instance)(object) };
    if name.is_null() { String::from("an unknown object") } else { unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned() }
}

/// Reads a `GError` message and frees the error.
unsafe fn take_gerror(gst: &Gst, error: *mut c_void) -> String {
    let repr = unsafe { &*(error as *const GErrorRepr) };
    let text = if repr.message.is_null() {
        String::from("unknown GStreamer error")
    }
    else {
        unsafe { CStr::from_ptr(repr.message) }.to_string_lossy().into_owned()
    };
    unsafe { (gst.error_free)(error) };
    text
}

/// Copies one sampled RGBA frame into the renderer's bitmap and releases it.
fn sample_bitmap(gst: &Gst, sample: *mut c_void, path: &str, limits: DecodeLimits) -> Result<Bitmap, Error> {
    let result = unsafe { sample_bitmap_inner(gst, sample, path, limits) };
    unsafe { (gst.sample_unref)(sample) };
    result
}

unsafe fn sample_bitmap_inner(gst: &Gst, sample: *mut c_void, path: &str, limits: DecodeLimits) -> Result<Bitmap, Error> {
    let caps = unsafe { (gst.sample_get_caps)(sample) };
    if caps.is_null() {
        return Err(Error::media(format!("GStreamer produced a frame without caps: {path}")));
    }
    let structure = unsafe { (gst.caps_get_structure)(caps, 0) };
    if structure.is_null() {
        return Err(Error::media(format!("GStreamer frame has no structure: {path}")));
    }
    let mut width = 0i32;
    let mut height = 0i32;
    let sized = unsafe { (gst.structure_get_int)(structure, c"width".as_ptr(), &mut width) } != 0
        && unsafe { (gst.structure_get_int)(structure, c"height".as_ptr(), &mut height) } != 0;
    if !sized || width <= 0 || height <= 0 {
        return Err(Error::media(format!("GStreamer frame reports no size: {path}")));
    }
    let (width, height) = (width as usize, height as usize);
    if width * height > limits.max_pixels {
        return Err(Error::invalid_input(format!("frame {width}x{height} of {path}, above the decode limit")));
    }

    let buffer = unsafe { (gst.sample_get_buffer)(sample) };
    if buffer.is_null() {
        return Err(Error::media(format!("GStreamer sample has no buffer: {path}")));
    }
    let mut map = GstMapInfo { memory: ptr::null_mut(), flags: 0, data: ptr::null_mut(), size: 0, maxsize: 0 };
    if unsafe { (gst.buffer_map)(buffer, &mut map, MAP_READ) } == 0 {
        return Err(Error::media("GStreamer could not map the frame buffer"));
    }

    let row = width * 4;
    // `videoconvert` may pad rows; the buffer size over the frame height is
    // the stride it actually used.
    let pixels = unsafe { std::slice::from_raw_parts(map.data, map.size) };
    let stride = pixels.len() / height;
    let mut rgba = Vec::with_capacity(row * height);
    let mut failure = None;
    for y in 0..height {
        let start = y * stride;
        if stride < row || start.saturating_add(row) > pixels.len() {
            failure = Some(Error::media(format!("GStreamer frame is shorter than {width}x{height} RGBA")));
            break;
        }
        rgba.extend_from_slice(&pixels[start..start + row]);
    }
    unsafe { (gst.buffer_unmap)(buffer, &mut map) };
    match failure {
        Some(error) => Err(error),
        None => Ok(Bitmap::new(width as u32, height as u32, rgba)),
    }
}

/// Appends one interleaved stereo f32 audio sample buffer to `out`.
unsafe fn sample_audio(gst: &Gst, sample: *mut c_void, out: &mut Vec<[f32; 2]>, limits: DecodeLimits, path: &str) -> Result<(), Error> {
    let buffer = unsafe { (gst.sample_get_buffer)(sample) };
    if buffer.is_null() {
        return Err(Error::media(format!("GStreamer sample has no buffer: {path}")));
    }
    let mut map = GstMapInfo { memory: ptr::null_mut(), flags: 0, data: ptr::null_mut(), size: 0, maxsize: 0 };
    if unsafe { (gst.buffer_map)(buffer, &mut map, MAP_READ) } == 0 {
        return Err(Error::media("GStreamer could not map the audio buffer"));
    }
    let bytes = unsafe { std::slice::from_raw_parts(map.data, map.size) };
    let mut result = Ok(());
    for chunk in bytes.as_chunks::<8>().0 {
        if out.len() >= limits.max_audio_frames {
            result = Err(Error::invalid_input(format!("audio {path} exceeds the {} frame decode limit", limits.max_audio_frames)));
            break;
        }
        out.push([f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]), f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]])]);
    }
    unsafe { (gst.buffer_unmap)(buffer, &mut map) };
    result
}
