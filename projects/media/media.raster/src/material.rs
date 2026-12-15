//! 表面材质：程序化纹理法线 + 线性光方向光着色。
//!
//! 这是“画面缺少力量感”的直接答案之一：纯色块加线性渐变读起来像 PPT，
//! 而材质感来自三件物理上正确的事——
//! 1. 着色在**线性光**下进行（复用 `geometry::srgb_to_linear` 合同），
//!    明暗过渡才是感知平滑的；
//! 2. 法线由确定性程序高度场微分得到，粗粝、磨损、纸纹共享同一噪声合同；
//! 3. 高光形状由粗糙度与金属度控制，金属高光染上基色、非金属保持光源色。
//!
//! 变换顺序合同：解码 → 着色 → 钳位 → 编码。任何宿主不得在编码值上
//! 直接乘光照系数。

use geometry::{Rgba, linear_to_srgb, srgb_to_linear};
use media_image::Frame;
use media_types::{Error, hash};

/// 表面材质参数。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Material {
    /// 0 = 镜面，1 = 完全漫反射。
    pub roughness: f32,
    /// 0 = 介电质（白色高光），1 = 金属（高光染基色）。
    pub metallic: f32,
    /// 自发光强度：不受光照影响的基色比例。
    pub emissive: f32,
    /// 程序纹理强度（法线扰动幅度）。
    pub grain: f32,
    /// 纹理尺度：每多少像素一个特征。
    pub scale: f32,
}

impl Default for Material {
    fn default() -> Self {
        Self { roughness: 0.55, metallic: 0.0, emissive: 0.0, grain: 0.0, scale: 24.0 }
    }
}

/// 方向光。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light {
    /// 水平方位角（弧度）。
    pub azimuth: f32,
    /// 仰角（弧度）：0 掠射，π/2 正面。
    pub elevation: f32,
    /// 光照强度（线性倍率）。
    pub intensity: f32,
}

impl Default for Light {
    fn default() -> Self {
        Self { azimuth: -0.6, elevation: 0.9, intensity: 1.0 }
    }
}

/// 三维向量小工具（f32 足够着色精度）。
type Vec3 = [f32; 3];

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize(v: Vec3) -> Vec3 {
    let len = dot(v, v).sqrt().max(1e-9);
    [v[0] / len, v[1] / len, v[2] / len]
}

/// 确定性 value noise：格点哈希 + smoothstep 插值。
fn value_noise(x: f32, y: f32, seed: u32) -> f32 {
    let (xi, yi) = (x.floor(), y.floor());
    let (tx, ty) = (x - xi, y - yi);
    let corner = |ix: f32, iy: f32| {
        let h = hash(hash(seed).wrapping_add((ix as i64 as u32).wrapping_mul(73_856_093)) ^ (iy as i64 as u32).wrapping_mul(19_349_663));
        h as f32 / u32::MAX as f32
    };
    let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
    let (u, v) = (smooth(tx), smooth(ty));
    let a = corner(xi, yi);
    let b = corner(xi + 1.0, yi);
    let c = corner(xi, yi + 1.0);
    let d = corner(xi + 1.0, yi + 1.0);
    (a + (b - a) * u) * (1.0 - v) + (c + (d - c) * u) * v
}

/// 三倍频 fbm 高度场，值域约 0..=1。
fn height(x: f32, y: f32, seed: u32) -> f32 {
    let mut sum = 0.0;
    let mut amp = 0.55;
    let mut freq = 1.0;
    for _ in 0..3 {
        sum += amp * value_noise(x * freq, y * freq, seed.wrapping_mul(31).wrapping_add((freq * 7.0) as u32));
        freq *= 2.13;
        amp *= 0.5;
    }
    sum
}

/// 高度场有限差分法线。`grain` 控制扰动幅度。
fn surface_normal(x: f32, y: f32, seed: f32, scale: f32, grain: f32) -> Vec3 {
    if grain <= 0.0 {
        return [0.0, 0.0, 1.0];
    }
    let step = 1.0 / scale.max(2.0);
    let h = |px: f32, py: f32| height(px / scale, py / scale, seed as u32);
    let dx = (h(x + step * scale, y) - h(x - step * scale, y)) * grain * 2.4;
    let dy = (h(x, y + step * scale) - h(x, y - step * scale)) * grain * 2.4;
    normalize([-dx, -dy, 1.0])
}

/// 对帧的矩形区域做材质着色。`rect` 为 `[x, y, w, h]`，越界部分裁剪。
///
/// 合同：输入与输出都是 sRGB 存储字节；着色算术全程在线性光进行。
///
/// # Errors
/// 帧存储非法、区域起点越界或参数非有限时报 `invalid_input`；
/// 不修改任何像素。
pub fn shade_region(frame: &mut Frame, rect: [u32; 4], base: Rgba, material: &Material, light: &Light, seed: u32) -> Result<(), Error> {
    let finite = [material.roughness, material.metallic, material.emissive, material.grain, material.scale, light.azimuth, light.elevation, light.intensity]
        .iter()
        .all(|value| value.is_finite());
    if !finite
        || frame.pixels.len() != (frame.width as usize) * (frame.height as usize) * 4
        || rect[0] >= frame.width || rect[1] >= frame.height
        || !(0.0..=1.0).contains(&material.roughness) || !(0.0..=1.0).contains(&material.metallic)
        || !(0.0..=1.0).contains(&material.emissive) || !(0.0..=1.0).contains(&material.grain) || material.scale < 2.0
        || light.intensity < 0.0 || !(-1.0..=1.0).contains(&light.elevation.sin())
    {
        return Err(Error::invalid_input("material shading needs finite in-range parameters and a valid frame"));
    }
    let [x0, y0, w, h] = rect;
    let (x1, y1) = (x0.saturating_add(w).min(frame.width), y0.saturating_add(h).min(frame.height));
    let base_lin = [srgb_to_linear(f64::from(base.0[0]) / 255.0) as f32, srgb_to_linear(f64::from(base.0[1]) / 255.0) as f32, srgb_to_linear(f64::from(base.0[2]) / 255.0) as f32];
    let (ce, se) = (light.elevation.cos(), light.elevation.sin());
    let direction = normalize([light.azimuth.cos() * ce, light.azimuth.sin() * ce, se]);
    // Blinn 半向量：视线固定为 +z（正交 2D 面）。
    let half = normalize([direction[0], direction[1], direction[2] + 1.0]);
    let shininess = 4.0 + 96.0 * (1.0 - material.roughness);
    let ambient = 0.22;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = (y as usize * frame.width as usize + x as usize) * 4;
            // 完全透明的像素保持透明：着色只改颜色通道，不伪造覆盖。
            if frame.pixels[i + 3] == 0 {
                continue;
            }
            let normal = surface_normal(x as f32, y as f32, seed as f32, material.scale, material.grain);
            let diffuse = dot(normal, direction).max(0.0);
            let lit = ambient + (1.0 - ambient) * diffuse * light.intensity;
            let spec = dot(normal, half).max(0.0).powf(shininess) * (1.0 - material.roughness * 0.72) * light.intensity;
            let mut out = [0.0_f32; 3];
            for c in 0..3 {
                let spec_tint = 1.0 + material.metallic * (base_lin[c] / 1.0 - 1.0);
                out[c] = base_lin[c] * (lit + material.emissive) + spec * spec_tint * (1.0 - material.metallic) + spec * material.metallic * base_lin[c];
            }
            for c in 0..3 {
                frame.pixels[i + c] = (linear_to_srgb(f64::from(out[c].clamp(0.0, 1.0))) * 255.0).round() as u8;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat_frame(w: u32, h: u32, color: Rgba) -> Frame {
        let mut frame = Frame::new(w, h);
        frame.pixels = color.0.iter().flat_map(|&c| std::iter::once(c)).cycle().take((w * h * 4) as usize).collect();
        frame
    }

    fn pixel(frame: &Frame, x: u32, y: u32) -> [u8; 3] {
        let i = (y as usize * frame.width as usize + x as usize) * 4;
        [frame.pixels[i], frame.pixels[i + 1], frame.pixels[i + 2]]
    }

    fn luma(v: [u8; 3]) -> f32 {
        (v[0] as f32 + v[1] as f32 + v[2] as f32) / 3.0
    }

    #[test]
    fn shading_orders_decode_light_then_encode() {
        // 中灰 128（线性 ≈0.216）在 0.5 强度正面光下：
        // lit = 0.22 + 0.78*0.5 ≈ 0.61 → 线性 0.132 → sRGB ≈ 110。
        // 关键合同是“先解码再乘光”，编码值直乘会得到完全不同的数。
        let mut frame = flat_frame(4, 4, Rgba([128, 128, 128, 255]));
        let light = Light { azimuth: 0.0, elevation: std::f32::consts::FRAC_PI_2, intensity: 0.5 };
        shade_region(&mut frame, [0, 0, 4, 4], Rgba([128, 128, 128, 255]), &Material::default(), &light, 7).unwrap();
        let value = luma(pixel(&frame, 2, 2));
        let naive = 128.0 * 0.5;
        assert!((value - naive).abs() > 20.0, "linear-light shading must not equal code-space scaling (got {value})");
        // 线性合同下的确定值：0.216*0.61 + spec(0.30) → 编码 ≈ 176。
        assert!(value > 165.0 && value < 188.0, "linear shade landed on {value}");
    }

    #[test]
    fn light_direction_moves_the_termintor() {
        let material = Material { roughness: 0.5, grain: 0.0, ..Material::default() };
        let front = Light { azimuth: 0.0, elevation: 1.4, intensity: 1.0 };
        let grazing = Light { azimuth: 0.0, elevation: 0.05, intensity: 1.0 };
        let back = Light { azimuth: 0.0, elevation: -0.9, intensity: 1.0 };
        let mut a = flat_frame(2, 2, Rgba([200, 60, 40, 255]));
        let mut b = flat_frame(2, 2, Rgba([200, 60, 40, 255]));
        let mut c = flat_frame(2, 2, Rgba([200, 60, 40, 255]));
        shade_region(&mut a, [0, 0, 2, 2], Rgba([200, 60, 40, 255]), &material, &front, 1).unwrap();
        shade_region(&mut b, [0, 0, 2, 2], Rgba([200, 60, 40, 255]), &material, &grazing, 1).unwrap();
        shade_region(&mut c, [0, 0, 2, 2], Rgba([200, 60, 40, 255]), &material, &back, 1).unwrap();
        let (fa, fb, fc) = (luma(pixel(&a, 0, 0)), luma(pixel(&b, 0, 0)), luma(pixel(&c, 0, 0)));
        assert!(fa > fb, "front light {fa} should beat grazing {fb}");
        assert!(fb > fc, "grazing {fb} should beat back light {fc}");
        assert!(fc > 0.0);
    }

    #[test]
    fn emissive_defies_the_dark() {
        let material = Material { roughness: 0.5, emissive: 0.8, ..Material::default() };
        let dark = Light { azimuth: 0.0, elevation: -1.0, intensity: 0.0 };
        let mut frame = flat_frame(2, 2, Rgba([220, 220, 220, 255]));
        shade_region(&mut frame, [0, 0, 2, 2], Rgba([220, 220, 220, 255]), &material, &dark, 1).unwrap();
        let value = luma(pixel(&frame, 0, 0));
        assert!(value > 200.0, "emissive surface stays bright without light, got {value}");
    }

    #[test]
    fn metallic_tints_its_specular() {
        // 近正面角 + 低粗糙：高光可见。金色金属的高光偏红黄，白色介电质不偏。
        let light = Light { azimuth: 0.0, elevation: 1.2, intensity: 1.0 };
        let mut metal = flat_frame(2, 2, Rgba([230, 180, 40, 255]));
        let mut paint = flat_frame(2, 2, Rgba([230, 180, 40, 255]));
        let base = Material { roughness: 0.05, ..Material::default() };
        shade_region(&mut metal, [0, 0, 2, 2], Rgba([230, 180, 40, 255]), &Material { metallic: 1.0, ..base }, &light, 1).unwrap();
        shade_region(&mut paint, [0, 0, 2, 2], Rgba([230, 180, 40, 255]), &Material { metallic: 0.0, ..base }, &light, 1).unwrap();
        let m = pixel(&metal, 0, 0);
        let p = pixel(&paint, 0, 0);
        // 金属高光染基色：蓝通道显著低于白高光。
        assert!((p[2] as i32 - m[2] as i32) > 12, "metallic specular should stay tinted: metal {m:?} vs paint {p:?}");
    }

    #[test]
    fn grain_adds_deterministic_structure() {
        let base = Material { roughness: 0.6, grain: 0.8, scale: 6.0, ..Material::default() };
        let light = Light { azimuth: 0.7, elevation: 0.8, intensity: 1.0 };
        let mut a = flat_frame(24, 24, Rgba([160, 160, 170, 255]));
        let mut b = flat_frame(24, 24, Rgba([160, 160, 170, 255]));
        let mut smooth = flat_frame(24, 24, Rgba([160, 160, 170, 255]));
        shade_region(&mut a, [0, 0, 24, 24], Rgba([160, 160, 170, 255]), &base, &light, 42).unwrap();
        shade_region(&mut b, [0, 0, 24, 24], Rgba([160, 160, 170, 255]), &base, &light, 42).unwrap();
        shade_region(&mut smooth, [0, 0, 24, 24], Rgba([160, 160, 170, 255]), &Material { grain: 0.0, ..base }, &light, 42).unwrap();
        assert_eq!(a.pixels, b.pixels, "same seed must render byte-identical");
        let variance = |frame: &Frame| {
            let mean = (0..24 * 24).map(|i| luma(pixel(frame, i % 24, i / 24))).sum::<f32>() / 576.0;
            (0..24 * 24).map(|i| (luma(pixel(frame, i % 24, i / 24)) - mean).powi(2)).sum::<f32>() / 576.0
        };
        assert!(variance(&a) > variance(&smooth) * 4.0, "grain must add structure: {} vs {}", variance(&a), variance(&smooth));
        assert!(variance(&smooth) < 1.0, "flat material stays flat");
    }

    #[test]
    fn transparent_pixels_stay_transparent() {
        let mut frame = Frame::new(2, 1);
        frame.pixels = vec![0, 0, 0, 0, 200, 100, 50, 255];
        shade_region(&mut frame, [0, 0, 2, 1], Rgba([200, 100, 50, 255]), &Material::default(), &Light::default(), 1).unwrap();
        assert_eq!(&frame.pixels[..4], &[0, 0, 0, 0], "clear pixels are never painted by shading");
        assert_eq!(frame.pixels[7], 255);
    }

    #[test]
    fn invalid_inputs_leave_the_frame_untouched() {
        let mut frame = flat_frame(4, 4, Rgba([10, 20, 30, 255]));
        let before = frame.pixels.clone();
        let material = Material::default();
        let light = Light::default();
        assert!(shade_region(&mut frame, [8, 0, 2, 2], Rgba([0, 0, 0, 255]), &material, &light, 1).is_err());
        assert!(shade_region(&mut frame, [0, 0, 2, 2], Rgba([0, 0, 0, 255]), &Material { roughness: f32::NAN, ..material }, &light, 1).is_err());
        assert!(shade_region(&mut frame, [0, 0, 2, 2], Rgba([0, 0, 0, 255]), &material, &Light { intensity: -1.0, ..light }, 1).is_err());
        assert_eq!(frame.pixels, before);
    }
}
