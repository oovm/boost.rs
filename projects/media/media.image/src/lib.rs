//! Image storage and format conversion.
//!
//! Owns the pixel buffers the media crates share: the decoded `Bitmap`, the
//! render target `Frame`, the layout `Fit` and the linear HDR `Framebuffer`.
//! Painting lives in `media.raster`, post-processing semantics in
//! `media.post-processing`, file encoding in `media.codec`.
#![warn(missing_docs)]

mod bitmap;
mod decode;
mod fit;
mod frame;
mod hdr;
mod sampler;
mod texture_cache;

pub use bitmap::Bitmap;
pub use decode::{DecodeError, DecodeLimits, DecodedImage, Orientation, decode, decode_bmp, decode_dds, decode_exr, decode_jpeg, decode_png, decode_psd, decode_tga};
pub use fit::Fit;
pub use frame::Frame;
pub use hdr::{Framebuffer, FramebufferEncoding};
pub use sampler::{AlphaEncoding, ColorInterpretation, MipSet, Sampler, WrapMode, linear_to_srgb_byte, srgb_byte_to_linear};
pub use texture_cache::{ResidentTexture, TextureCache, TextureCounters, TextureKey};
