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

pub use bitmap::Bitmap;
pub use decode::{DecodeError, DecodeLimits, DecodedImage, Orientation, decode, decode_bmp, decode_dds, decode_exr, decode_jpeg, decode_png, decode_psd, decode_tga};
pub use fit::Fit;
pub use frame::Frame;
pub use hdr::{Framebuffer, FramebufferEncoding};
