//! YUV 4:2:0 平面到 RGBA8 的格式转换。
//!
//! 支持 MPEG/studio（Y16→黑、Y235→白）与 JPEG/full（Y0→黑、Y255→白）两种色域，
//! 色度 4:2:0 最近邻上采样；这是 `media.image` 所拥有的图像格式转换职责。

/// YUV 亮度的色域范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum YuvRange {
    /// MPEG / studio swing：Y 16..=235，色度 16..=240。
    Mpeg,
    /// JPEG / full swing：Y 0..=255，色度 0..=255。
    Jpeg,
}

/// 单个 YUV 采样转为 RGB（整数近似，与 ITU-R BT.601 查表同族）。
pub fn yuv_to_rgb(y: u8, u: u8, v: u8, range: YuvRange) -> (u8, u8, u8) {
    let y = i32::from(y);
    let u = i32::from(u);
    let v = i32::from(v);
    match range {
        YuvRange::Mpeg => yuv_to_rgb_mpeg(y, u, v),
        YuvRange::Jpeg => yuv_to_rgb_jpeg(y, u, v),
    }
}

/// 将 Y/U/V 4:2:0 平面转成紧密排列的 RGBA8（行优先，每像素 4 字节）。
///
/// 返回长度为 `width * height * 4`；越界的平面读取按中性值补齐（Y=0、色度=128、
/// alpha=255）。`alpha` 为 `Some` 且尺寸足够时使用其平面，否则 alpha 全为 255。
pub fn yuv420_planes_to_rgba8(
    width: u32,
    height: u32,
    y: &[u8],
    u: &[u8],
    v: &[u8],
    alpha: Option<&[u8]>,
    range: YuvRange,
) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let uv_w = w / 2;
    let mut out = vec![0u8; w.saturating_mul(h).saturating_mul(4)];
    for row in 0..h {
        let y_row = row * w;
        let uv_row = (row / 2) * uv_w;
        for col in 0..w {
            let yi = y.get(y_row + col).copied().unwrap_or(0);
            let ui = u.get(uv_row + col / 2).copied().unwrap_or(128);
            let vi = v.get(uv_row + col / 2).copied().unwrap_or(128);
            let (r, g, b) = yuv_to_rgb(yi, ui, vi, range);
            let a = alpha.and_then(|plane| plane.get(y_row + col).copied()).unwrap_or(255);
            let o = (y_row + col) * 4;
            out[o] = r;
            out[o + 1] = g;
            out[o + 2] = b;
            out[o + 3] = a;
        }
    }
    out
}

#[inline]
fn clip_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[inline]
fn yuv_to_rgb_mpeg(y: i32, u: i32, v: i32) -> (u8, u8, u8) {
    let c = (y - 16) * 298;
    let d = u - 128;
    let e = v - 128;
    (
        clip_u8((c + 409 * e + 128) >> 8),
        clip_u8((c - 100 * d - 208 * e + 128) >> 8),
        clip_u8((c + 516 * d + 128) >> 8),
    )
}

#[inline]
fn yuv_to_rgb_jpeg(y: i32, u: i32, v: i32) -> (u8, u8, u8) {
    let d = u - 128;
    let e = v - 128;
    (
        clip_u8(y + ((359 * e + 128) >> 8)),
        clip_u8(y + ((-88 * d - 183 * e + 128) >> 8)),
        clip_u8(y + ((454 * d + 128) >> 8)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mpeg_y16_neutral_chroma_is_black() {
        let rgba = yuv420_planes_to_rgba8(1, 1, &[16], &[128], &[128], None, YuvRange::Mpeg);
        assert_eq!(rgba, vec![0, 0, 0, 255]);
    }

    #[test]
    fn jpeg_y16_is_lifted_grey() {
        let rgba = yuv420_planes_to_rgba8(1, 1, &[16], &[128], &[128], None, YuvRange::Jpeg);
        assert!(rgba[0] > 8);
    }

    #[test]
    fn chroma_is_upsampled_and_alpha_preserved() {
        let rgba = yuv420_planes_to_rgba8(2, 2, &[255; 4], &[128], &[128], Some(&[1, 2, 3, 4]), YuvRange::Jpeg);
        assert_eq!(rgba.len(), 16);
        assert_eq!(&rgba[0..4], &[255, 255, 255, 1]);
        assert_eq!(&rgba[12..16], &[255, 255, 255, 4]);
        assert_eq!(yuv_to_rgb(128, 128, 128, YuvRange::Jpeg), (128, 128, 128));
    }
}
