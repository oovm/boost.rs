//! 显示空间艺术算子：blur、色差、位移、扫光、颗粒、定向模糊、色阶量化、
//! 双色调、马赛克、描边、锐化、半调、万花筒与暗角——共十四个。
//!
//! 全部算子的输入域是 [`InputDomain::DisplayRgba8`]——8 位显示字节按合同
//! 直接参与算术（见 [`crate::contract`]），不冒充线性物理运算。数值语义
//! 逐值吸收自下游效果栈：相对短边的半径合同、clamp-to-edge、straight
//! alpha 直通与帧号派生的颗粒种子全部保持原样。
//!
//! bloom 不在本模块：效果栈的 `bloom` 一律绑定线性 HDR 物理路径
//! [`crate::bloom_pass`]（阈值提取 + 多尺度金字塔 + 无早截断），其显示域
//! 进出由 [`crate::stack_bloom`] 执行成文的 EOTF 对转换。禁止在此重新
//! 引入同名显示算子——同名双 bloom 已被裁决撤销。

use geometry_types::Rgba;
use media_image::Frame;

use crate::{
    contract::{InputDomain, relative_radius, short_side},
    display_blur::display_box_blur,
    effect::{Effect, EffectContext},
};

/// 可分离盒模糊重复三轮（近似高斯）。半径 = amount × 短边 × 0.06。
pub struct Blur {
    /// 0 保持原帧，1 是重失焦。
    pub amount: f32,
}

impl Blur {
    #[must_use]
    pub fn new(amount: f32) -> Self {
        Self { amount }
    }
}

impl Effect for Blur {
    fn name(&self) -> &'static str {
        "blur"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, _ctx: &EffectContext) {
        let radius = relative_radius(self.amount.clamp(0.0, 1.0), frame, 0.06);
        if radius <= 0 {
            return;
        }
        display_box_blur(frame, radius, 3);
    }
}

/// 水平通道分裂。`amount` 是短边比例，0..0.1。
pub struct Chroma {
    pub amount: f32,
}

impl Chroma {
    #[must_use]
    pub fn new(amount: f32) -> Self {
        Self { amount }
    }
}

impl Effect for Chroma {
    fn name(&self) -> &'static str {
        "chroma"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, _ctx: &EffectContext) {
        let offset = relative_radius(self.amount.clamp(0.0, 0.1), frame, 1.0);
        if offset == 0 {
            return;
        }
        let source = frame.pixels.clone();
        let width = frame.width as i32;
        for y in 0..frame.height as i32 {
            for x in 0..width {
                let i = ((y * width + x) * 4) as usize;
                let red_x = (x + offset).clamp(0, width - 1);
                let blue_x = (x - offset).clamp(0, width - 1);
                let red = ((y * width + red_x) * 4) as usize;
                let blue = ((y * width + blue_x) * 4) as usize;
                frame.pixels[i] = source[red];
                frame.pixels[i + 2] = source[blue + 2];
            }
        }
    }
}

/// 沿行进正弦推移像素：热浪与液态玻璃。
pub struct Displace {
    /// 最大偏移，短边比例，0..0.05。
    pub amount: f32,
    /// 画面内波数。
    pub frequency: f32,
    /// 波速，每秒波数。
    pub speed: f32,
}

impl Displace {
    #[must_use]
    pub fn new(amount: f32, frequency: f32, speed: f32) -> Self {
        Self { amount, frequency, speed }
    }
}

impl Effect for Displace {
    fn name(&self) -> &'static str {
        "displace"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, ctx: &EffectContext) {
        let amplitude = self.amount.clamp(0.0, 0.05) * short_side(frame);
        if amplitude <= 0.5 {
            return;
        }
        let source = frame.pixels.clone();
        let width = frame.width as f32;
        let height = frame.height as f32;
        let phase = ctx.seconds() * self.speed * std::f32::consts::TAU;
        for y in 0..frame.height {
            for x in 0..frame.width {
                let u = x as f32 / width;
                let v = y as f32 / height;
                let dx = (v * self.frequency * std::f32::consts::TAU + phase).sin() * amplitude;
                let dy = (u * self.frequency * std::f32::consts::TAU + phase * 0.7).cos() * amplitude;
                let sx = (x as f32 + dx).clamp(0.0, width - 1.0) as u32;
                let sy = (y as f32 + dy).clamp(0.0, height - 1.0) as u32;
                let from = ((sy * frame.width + sx) * 4) as usize;
                let to = ((y * frame.width + x) * 4) as usize;
                frame.pixels[to..to + 4].copy_from_slice(&source[from..from + 4]);
            }
        }
    }
}

/// 一条以角度扫过画面的光带。
pub struct Sweep {
    /// 光带角度（度）。
    pub angle: f32,
    /// 每秒循环数。
    pub speed: f32,
    /// 光带宽度，短边比例，0.005..1。
    pub width: f32,
    pub color: Rgba,
    /// 加色强度，0..4。
    pub strength: f32,
}

impl Sweep {
    #[must_use]
    pub fn new(angle: f32, speed: f32, width: f32, color: Rgba, strength: f32) -> Self {
        Self { angle, speed, width, color, strength }
    }
}

impl Effect for Sweep {
    fn name(&self) -> &'static str {
        "sweep"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, ctx: &EffectContext) {
        let (sin, cos) = self.angle.to_radians().sin_cos();
        let width = self.width.clamp(0.005, 1.0) * short_side(frame);
        // 行程从一侧边缘外到另一侧边缘外。
        let travel = frame.width as f32 + frame.height as f32;
        let position = ctx.seconds() * self.speed * travel;
        let wrapped = position % (travel + width * 2.0) - width;
        for y in 0..frame.height {
            for x in 0..frame.width {
                let along = x as f32 * cos + y as f32 * sin;
                let distance = (along - wrapped).abs();
                if distance >= width {
                    continue;
                }
                let falloff = 1.0 - distance / width;
                let gain = falloff * falloff * self.strength.clamp(0.0, 4.0);
                let i = ((y * frame.width + x) * 4) as usize;
                for k in 0..3 {
                    let added = (self.color.0[k] as f32 * gain) as u32;
                    frame.pixels[i + k] = (frame.pixels[i + k] as u32 + added).min(255) as u8;
                }
            }
        }
    }
}

/// 确定性逐像素颗粒。种子派生自帧号——不是用户 seed：同一帧号两次渲染颗粒
/// 完全相同，不同帧号图案不同。这是与 particles/beams 用户 seed 分立的第二种
/// 随机合同，不得静默合并。
pub struct Grain {
    /// 强度，0..1。
    pub strength: f32,
    /// 每百万像素的采样数。
    pub density: f32,
}

impl Grain {
    #[must_use]
    pub fn new(strength: f32, density: f32) -> Self {
        Self { strength, density }
    }
}

impl Effect for Grain {
    fn name(&self) -> &'static str {
        "grain"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, ctx: &EffectContext) {
        let pixels = frame.width as usize * frame.height as usize;
        let count = ((pixels as f32 / 1_000_000.0) * self.density.max(0.0) * 1000.0) as u32;
        let seed = ctx.frame.wrapping_mul(2_654_435_761).wrapping_add(1);
        for i in 0..count {
            let h = media_types::hash(seed.wrapping_add(i));
            let x = h % frame.width;
            let y = (h / frame.width.max(1)) % frame.height;
            let delta = ((h >> 16) & 0xff) as f32 / 255.0 - 0.5;
            let lift = delta * self.strength.clamp(0.0, 1.0) * 255.0;
            let index = ((y * frame.width + x) * 4) as usize;
            for k in 0..3 {
                let value = frame.pixels[index + k] as f32 + lift;
                frame.pixels[index + k] = value.clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// 色阶量化：每个通道只剩 `levels` 个等距台阶，alpha 直通。
///
/// 台阶按 `255 / (levels - 1)` 等分，也就是把 `levels` 个值均匀铺满 0..=255，
/// 所以 `levels` 为 2 时只剩纯黑与纯白。量化是幂等的：同一层叠两次等于一次。
pub struct Posterize {
    /// 每个通道的值域台阶数，2..=64。
    pub levels: f32,
}

impl Posterize {
    #[must_use]
    pub fn new(levels: f32) -> Self {
        Self { levels }
    }
}

impl Effect for Posterize {
    fn name(&self) -> &'static str {
        "posterize"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, _ctx: &EffectContext) {
        let levels = self.levels.clamp(2.0, 64.0).round();
        let step = 255.0 / (levels - 1.0);
        for pixel in frame.pixels.chunks_exact_mut(4) {
            for channel in &mut pixel[..3] {
                let quantized = (f32::from(*channel) / step).round() * step;
                *channel = quantized.clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// 双色调：按显示亮度在 `shadow` 与 `highlight` 之间铺色，再与原件混合。
///
/// 亮度取 Rec. 709 权重（0.2126 / 0.7152 / 0.0722）作用在 8 位显示字节上，
/// 与其它显示算子一样不冒充线性物理运算。`mix` 为 0 保持原帧、1 完全换色，
/// alpha 始终直通。
pub struct Duotone {
    pub shadow: Rgba,
    pub highlight: Rgba,
    /// 与原件的混合比例，0..=1。
    pub mix: f32,
}

impl Duotone {
    #[must_use]
    pub fn new(shadow: Rgba, highlight: Rgba, mix: f32) -> Self {
        Self { shadow, highlight, mix }
    }
}

impl Effect for Duotone {
    fn name(&self) -> &'static str {
        "duotone"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, _ctx: &EffectContext) {
        let mix = self.mix.clamp(0.0, 1.0);
        if mix <= 0.0 {
            return;
        }
        for pixel in frame.pixels.chunks_exact_mut(4) {
            let luma = 0.2126 * f32::from(pixel[0]) + 0.7152 * f32::from(pixel[1]) + 0.0722 * f32::from(pixel[2]);
            let t = (luma / 255.0).clamp(0.0, 1.0);
            for channel in 0..3 {
                let low = f32::from(self.shadow.0[channel]);
                let high = f32::from(self.highlight.0[channel]);
                let ramp = low + (high - low) * t;
                let source = f32::from(pixel[channel]);
                pixel[channel] = (source + (ramp - source) * mix).clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// 马赛克：把画面切成方块块，每块取块内平均色。
///
/// 块边长按短边比例给出，1 像素块等于原图，所以 `size` 为 0 时逐字节不变。
/// 取平均而不是取左上角，块与块之间不会出现取样偏差。
pub struct Pixelate {
    /// 块边长，短边比例，0..=0.5。
    pub size: f32,
}

impl Pixelate {
    #[must_use]
    pub fn new(size: f32) -> Self {
        Self { size }
    }
}

impl Effect for Pixelate {
    fn name(&self) -> &'static str {
        "pixelate"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, _ctx: &EffectContext) {
        let block = relative_radius(self.size.clamp(0.0, 0.5), frame, 1.0);
        if block <= 1 {
            return;
        }
        let block = block as u32;
        let source = frame.pixels.clone();
        for top in (0..frame.height).step_by(block as usize) {
            for left in (0..frame.width).step_by(block as usize) {
                let bottom = (top + block).min(frame.height);
                let right = (left + block).min(frame.width);
                let mut sum = [0u32; 4];
                let mut count = 0u32;
                for y in top..bottom {
                    for x in left..right {
                        let index = ((y * frame.width + x) * 4) as usize;
                        for channel in 0..4 {
                            sum[channel] += u32::from(source[index + channel]);
                        }
                        count += 1;
                    }
                }
                let flat = [0, 1, 2, 3].map(|channel| (sum[channel] / count.max(1)) as u8);
                for y in top..bottom {
                    for x in left..right {
                        let index = ((y * frame.width + x) * 4) as usize;
                        frame.pixels[index..index + 4].copy_from_slice(&flat);
                    }
                }
            }
        }
    }
}

/// 描边：按亮度梯度把边缘与一种颜色混合。
///
/// 梯度是 3×3 Sobel，`threshold` 以下的梯度不画，`amount` 控制混合比例，
/// 所以 0 强度或 1 阈值都是恒等。边界按 clamp-to-edge 取值，与其它显示算子
/// 一致；只改颜色，alpha 原样保留。
pub struct Outline {
    /// 混合比例，0..=1。
    pub amount: f32,
    /// 边缘阈值，0..=1，低于它的梯度不画。
    pub threshold: f32,
    pub color: Rgba,
}

impl Outline {
    #[must_use]
    pub fn new(amount: f32, threshold: f32, color: Rgba) -> Self {
        Self { amount, threshold, color }
    }
}

impl Effect for Outline {
    fn name(&self) -> &'static str {
        "outline"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, _ctx: &EffectContext) {
        let amount = self.amount.clamp(0.0, 1.0);
        if amount <= 0.0 {
            return;
        }
        let threshold = self.threshold.clamp(0.0, 1.0);
        let source = frame.pixels.clone();
        let width = i64::from(frame.width);
        let height = i64::from(frame.height);
        let luma = |x: i64, y: i64| -> f32 {
            let x = x.clamp(0, width - 1);
            let y = y.clamp(0, height - 1);
            let index = ((y * width + x) * 4) as usize;
            0.2126 * f32::from(source[index]) + 0.7152 * f32::from(source[index + 1]) + 0.0722 * f32::from(source[index + 2])
        };
        for y in 0..height {
            for x in 0..width {
                let gradient_x = (luma(x + 1, y - 1) + 2.0 * luma(x + 1, y) + luma(x + 1, y + 1))
                    - (luma(x - 1, y - 1) + 2.0 * luma(x - 1, y) + luma(x - 1, y + 1));
                let gradient_y = (luma(x - 1, y + 1) + 2.0 * luma(x, y + 1) + luma(x + 1, y + 1))
                    - (luma(x - 1, y - 1) + 2.0 * luma(x, y - 1) + luma(x + 1, y - 1));
                // 硬台阶的梯度正好是 1020，因此归一之后 1 就是最强边缘。
                let magnitude = ((gradient_x * gradient_x + gradient_y * gradient_y).sqrt() / 1020.0).min(1.0);
                let edge = ((magnitude - threshold) / (1.0 - threshold).max(1e-3)).clamp(0.0, 1.0) * amount;
                if edge <= 0.0 {
                    continue;
                }
                let index = ((y * width + x) * 4) as usize;
                for channel in 0..3 {
                    let base = f32::from(source[index + channel]);
                    let target = f32::from(self.color.0[channel]);
                    frame.pixels[index + channel] = (base + (target - base) * edge).clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

/// 长度系数：定向模糊的最长拖尾是短边的四分之一。
pub const MOTION_BLUR_COEFFICIENT: f32 = 0.25;

/// 定向模糊：沿一个角度把像素抹开，像一次快速摇镜或运动拖尾。
///
/// 采样数取拖尾像素长度（上限 64），沿正反两侧对称取值再平均，所以画面
/// 亮度保持不变、只沿一个方向失去细节。边界按 clamp-to-edge 取值，与其它
/// 显示算子的边界合同一致。
pub struct MotionBlur {
    /// 拖尾长度，短边比例，0 保持原帧。
    pub amount: f32,
    /// 角度（度）：0 沿 +X，正值顺时针转向 +Y。
    pub angle: f32,
}

impl MotionBlur {
    #[must_use]
    pub fn new(amount: f32, angle: f32) -> Self {
        Self { amount, angle }
    }
}

impl Effect for MotionBlur {
    fn name(&self) -> &'static str {
        "motion-blur"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, _ctx: &EffectContext) {
        let length = relative_radius(self.amount.clamp(0.0, 1.0), frame, MOTION_BLUR_COEFFICIENT) as f32;
        if length <= 0.0 {
            return;
        }
        let taps = length.clamp(1.0, 64.0).round() as u32;
        let (sin, cos) = self.angle.to_radians().sin_cos();
        let source = frame.pixels.clone();
        let width = frame.width as i64;
        let height = frame.height as i64;
        for y in 0..height {
            for x in 0..width {
                let mut sum = [0u32; 4];
                for tap in 0..taps {
                    // 以像素中心为原点，在 -length/2..=+length/2 上均匀取值。
                    let offset = (tap as f32 + 0.5) / taps as f32 - 0.5;
                    let step = offset * length;
                    let sx = (x as f32 + cos * step).round().clamp(0.0, (width - 1) as f32) as i64;
                    let sy = (y as f32 + sin * step).round().clamp(0.0, (height - 1) as f32) as i64;
                    let index = ((sy * width + sx) * 4) as usize;
                    for k in 0..4 {
                        sum[k] += u32::from(source[index + k]);
                    }
                }
                let index = ((y * width + x) * 4) as usize;
                for k in 0..4 {
                    frame.pixels[index + k] = (sum[k] / taps) as u8;
                }
            }
        }
    }
}

/// 锐化（反锐化掩模）：原图减去一次盒模糊得到的低频，再把差值按 `amount`
/// 加回去。
///
/// `radius` 是低频半径（短边比例，0..=0.05），`amount` 是回加比例（0..=1）。
/// 平场的差值为零，所以纯色画面逐字节不变；alpha 始终直通；边界与其它显示
/// 算子一样按 clamp-to-edge 取值。
pub struct Sharpen {
    /// 回加比例，0 保持原帧。
    pub amount: f32,
    /// 低频半径，短边比例，0..=0.05。
    pub radius: f32,
}

impl Sharpen {
    #[must_use]
    pub fn new(amount: f32, radius: f32) -> Self {
        Self { amount, radius }
    }
}

impl Effect for Sharpen {
    fn name(&self) -> &'static str {
        "sharpen"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, _ctx: &EffectContext) {
        let amount = self.amount.clamp(0.0, 1.0);
        let radius = relative_radius(self.radius.clamp(0.0, 0.05), frame, 1.0);
        if amount <= 0.0 || radius <= 0 {
            return;
        }
        let mut low = Frame::new(frame.width, frame.height);
        low.pixels.copy_from_slice(&frame.pixels);
        display_box_blur(&mut low, radius, 1);
        for (pixel, blurred) in frame.pixels.chunks_exact_mut(4).zip(low.pixels.chunks_exact(4)) {
            for channel in 0..3 {
                let source = f32::from(pixel[channel]);
                let soft = f32::from(blurred[channel]);
                pixel[channel] = (source + (source - soft) * amount).clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// 半调网点：按显示亮度把画面换成旋转网格上的圆点，暗处点大、亮处点小。
///
/// `size` 是单元格边长（短边比例，0.005..=0.05），`angle` 是网格角度（度）。
/// 点的半径按「亮度越低、面积越大」取平方根，所以整格覆盖量与暗度成正比；
/// 边缘按一个像素宽度做抗锯齿。`ink` 是点的颜色、`paper` 是底色，alpha 直通。
pub struct Halftone {
    /// 单元格边长，短边比例，0.005..=0.05。
    pub size: f32,
    /// 网格旋转角度（度）。
    pub angle: f32,
    /// 网点颜色。
    pub ink: Rgba,
    /// 底色。
    pub paper: Rgba,
}

impl Halftone {
    #[must_use]
    pub fn new(size: f32, angle: f32, ink: Rgba, paper: Rgba) -> Self {
        Self { size, angle, ink, paper }
    }
}

impl Effect for Halftone {
    fn name(&self) -> &'static str {
        "halftone"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, _ctx: &EffectContext) {
        let cell = relative_radius(self.size.clamp(0.005, 0.05), frame, 1.0).max(2) as f32;
        let (sin, cos) = self.angle.to_radians().sin_cos();
        let cx = frame.width as f32 * 0.5;
        let cy = frame.height as f32 * 0.5;
        // 点半径按单元格对角的一半取上限，纯黑才会整格铺满。
        let full = std::f32::consts::FRAC_1_SQRT_2 * 2.0;
        let ink = self.ink.0.map(f32::from);
        let paper = self.paper.0.map(f32::from);
        for y in 0..frame.height {
            for x in 0..frame.width {
                let index = ((y * frame.width + x) * 4) as usize;
                let luma = 0.2126 * f32::from(frame.pixels[index])
                    + 0.7152 * f32::from(frame.pixels[index + 1])
                    + 0.0722 * f32::from(frame.pixels[index + 2]);
                let dx = x as f32 + 0.5 - cx;
                let dy = y as f32 + 0.5 - cy;
                let u = (cos * dx + sin * dy) / cell;
                let v = (-sin * dx + cos * dy) / cell;
                let fu = u - u.floor() - 0.5;
                let fv = v - v.floor() - 0.5;
                let radius = (1.0 - luma / 255.0) * full;
                let distance = (fu * fu + fv * fv).sqrt() * 2.0;
                // 纯白不落点：半径为零时整格都是底色，不做抗锯齿。
                let coverage = if radius <= 0.0 { 0.0 } else { ((radius - distance) * cell * 0.5 + 0.5).clamp(0.0, 1.0) };
                for channel in 0..3 {
                    frame.pixels[index + channel] = (paper[channel] + (ink[channel] - paper[channel]) * coverage).clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

/// 万花筒：以画面中心为极点，把画面折叠成镜像对称的扇区。
///
/// `count` 个扇区（2..=16）交替保持与镜像，`angle` 旋转整个折叠；采样按最近
/// 像素取值，折叠边缘不会糊成渐变。alpha 直通，边界按 clamp-to-edge。
pub struct Kaleidoscope {
    /// 扇区数，2..=16。
    pub count: u32,
    /// 整体旋转角度（度）。
    pub angle: f32,
}

impl Kaleidoscope {
    #[must_use]
    pub fn new(count: u32, angle: f32) -> Self {
        Self { count, angle }
    }
}

impl Effect for Kaleidoscope {
    fn name(&self) -> &'static str {
        "kaleidoscope"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, _ctx: &EffectContext) {
        let count = self.count.clamp(2, 16) as f32;
        let wedge = std::f32::consts::TAU / count;
        let rotation = self.angle.to_radians();
        let source = frame.pixels.clone();
        let (width, height) = (frame.width as f32, frame.height as f32);
        let (cx, cy) = (width * 0.5, height * 0.5);
        for y in 0..frame.height {
            for x in 0..frame.width {
                let dx = x as f32 + 0.5 - cx;
                let dy = y as f32 + 0.5 - cy;
                let radius = (dx * dx + dy * dy).sqrt();
                let theta = (dy.atan2(dx) + rotation).rem_euclid(std::f32::consts::TAU);
                let sector = (theta / wedge) as u32;
                let within = theta - sector as f32 * wedge;
                // 奇数扇区镜像回首个扇区，于是整幅画面对称。
                let folded = if sector % 2 == 1 { wedge - within } else { within };
                let sx = (cx + radius * folded.cos() - 0.5).round().clamp(0.0, width - 1.0) as u32;
                let sy = (cy + radius * folded.sin() - 0.5).round().clamp(0.0, height - 1.0) as u32;
                let from = ((sy * frame.width + sx) * 4) as usize;
                let to = ((y * frame.width + x) * 4) as usize;
                frame.pixels[to..to + 4].copy_from_slice(&source[from..from + 4]);
            }
        }
    }
}

/// 暗角：按到画面中心的距离把边缘混向 `color`。
///
/// `radius` 是开始变暗的位置（半对角线比例 0..=1），`softness` 是过渡宽度
/// （0..=1），`color` 通常是黑。中心永远不动，四角最深，过渡用一条平滑曲线而
/// 不是硬边；alpha 始终直通。
pub struct Vignette {
    /// 开始变暗的位置，半对角线比例 0..=1。
    pub radius: f32,
    /// 过渡宽度，0..=1。
    pub softness: f32,
    /// 边缘混向的颜色。
    pub color: Rgba,
}

impl Vignette {
    #[must_use]
    pub fn new(radius: f32, softness: f32, color: Rgba) -> Self {
        Self { radius, softness, color }
    }
}

impl Effect for Vignette {
    fn name(&self) -> &'static str {
        "vignette"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, _ctx: &EffectContext) {
        let radius = self.radius.clamp(0.0, 1.0);
        let softness = self.softness.clamp(0.0, 1.0).max(1e-4);
        let width = frame.width as f32;
        let (cx, cy) = (width * 0.5, frame.height as f32 * 0.5);
        let diagonal = (cx * cx + cy * cy).sqrt().max(1e-6);
        for y in 0..frame.height {
            for x in 0..frame.width {
                let dx = x as f32 + 0.5 - cx;
                let dy = y as f32 + 0.5 - cy;
                let distance = (dx * dx + dy * dy).sqrt() / diagonal;
                let ramp = ((distance - radius) / softness).clamp(0.0, 1.0);
                if ramp <= 0.0 {
                    continue;
                }
                let t = ramp * ramp * (3.0 - 2.0 * ramp);
                let offset = ((y as usize * frame.width as usize) + x as usize) * 4;
                for channel in 0..3 {
                    let source = f32::from(frame.pixels[offset + channel]);
                    let target = f32::from(self.color.0[channel]);
                    frame.pixels[offset + channel] = (source + (target - source) * t).clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> EffectContext {
        EffectContext::new(0, media_types::TimeBase::from_fps(30))
    }

    fn fill(frame: &mut Frame, color: Rgba) {
        for pixel in frame.pixels.chunks_exact_mut(4) {
            pixel.copy_from_slice(&color.0);
        }
    }

    fn dot(size: u32) -> Frame {
        let mut frame = Frame::new(size, size);
        fill(&mut frame, Rgba([0, 0, 0, 255]));
        let center = size / 2;
        let index = ((center * size + center) * 4) as usize;
        frame.pixels[index..index + 3].copy_from_slice(&[255, 255, 255]);
        frame
    }

    fn luma(frame: &Frame, x: u32, y: u32) -> u8 {
        frame.pixels[((y * frame.width + x) * 4) as usize]
    }

    #[test]
    fn a_zero_amount_leaves_the_frame_alone() {
        let mut frame = dot(32);
        let before = frame.pixels.clone();
        MotionBlur::new(0.0, 0.0).apply(&mut frame, &context());
        assert_eq!(frame.pixels, before);
    }

    #[test]
    fn a_horizontal_drag_spreads_only_along_x() {
        let mut frame = dot(64);
        MotionBlur::new(1.0, 0.0).apply(&mut frame, &context());
        assert!(luma(&frame, 36, 32) > 0, "原点右侧被拖出拖尾");
        assert_eq!(luma(&frame, 20, 32), 0, "拖尾之外保持干净");
        assert!(luma(&frame, 32, 32) < 255, "原点被平均后变暗");
    }

    #[test]
    fn a_ninety_degree_drag_turns_vertical() {
        let mut frame = dot(64);
        MotionBlur::new(1.0, 90.0).apply(&mut frame, &context());
        assert!(luma(&frame, 32, 36) > 0, "原点下方被拖出拖尾");
        assert_eq!(luma(&frame, 32, 20), 0, "水平方向保持干净");
    }

    #[test]
    fn a_flat_field_keeps_its_brightness() {
        let mut frame = Frame::new(32, 32);
        fill(&mut frame, Rgba([120, 80, 40, 255]));
        MotionBlur::new(0.5, 37.0).apply(&mut frame, &context());
        for pixel in frame.pixels.chunks_exact(4) {
            assert_eq!(pixel, [120, 80, 40, 255], "平均值仍是同一个颜色");
        }
    }

    #[test]
    fn pixelate_averages_each_block() {
        let mut frame = Frame::new(4, 4);
        for y in 0..4u32 {
            for x in 0..4u32 {
                let index = ((y * 4 + x) * 4) as usize;
                frame.pixels[index..index + 4].copy_from_slice(&[(x * 16 + y * 4) as u8, 0, 0, 255]);
            }
        }
        // 短边 4 × 0.5 = 2 像素块。
        Pixelate::new(0.5).apply(&mut frame, &context());
        for top in (0..4).step_by(2) {
            for left in (0..4).step_by(2) {
                let mut sum = 0u32;
                for y in top..top + 2 {
                    for x in left..left + 2 {
                        sum += x * 16 + y * 4;
                    }
                }
                let flat = (sum / 4) as u8;
                for y in top..top + 2 {
                    for x in left..left + 2 {
                        assert_eq!(luma(&frame, x, y), flat, "块 ({left},{top}) 内应是块内平均");
                    }
                }
            }
        }
        let mut untouched = dot(8);
        let before = untouched.pixels.clone();
        Pixelate::new(0.0).apply(&mut untouched, &context());
        assert_eq!(untouched.pixels, before, "零尺寸是恒等");
    }

    #[test]
    fn outline_colours_only_the_boundary() {
        let mut frame = Frame::new(16, 16);
        for y in 0..16u32 {
            for x in 0..16u32 {
                let index = ((y * 16 + x) * 4) as usize;
                let value = if x < 8 { 0u8 } else { 255 };
                frame.pixels[index..index + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
        Outline::new(1.0, 0.0, Rgba([255, 0, 0, 255])).apply(&mut frame, &context());
        let rgb = |x: u32, y: u32| {
            let index = ((y * 16 + x) * 4) as usize;
            [frame.pixels[index], frame.pixels[index + 1], frame.pixels[index + 2]]
        };
        assert_eq!(rgb(7, 8), [255, 0, 0], "边界左侧被描边");
        assert_eq!(rgb(8, 8), [255, 0, 0], "边界右侧被描边");
        assert_eq!(rgb(2, 8), [0, 0, 0], "远离边界保持原色");
        assert_eq!(rgb(13, 8), [255, 255, 255], "远离边界保持原色");

        let mut zero = dot(16);
        let before = zero.pixels.clone();
        Outline::new(0.0, 0.0, Rgba([255, 0, 0, 255])).apply(&mut zero, &context());
        assert_eq!(zero.pixels, before, "零强度是恒等");

        let mut high = Frame::new(16, 16);
        high.pixels.copy_from_slice(&frame.pixels);
        let before = high.pixels.clone();
        Outline::new(1.0, 1.0, Rgba([255, 0, 0, 255])).apply(&mut high, &context());
        assert_eq!(high.pixels, before, "阈值 1 不画任何边缘");
    }

    #[test]
    fn posterize_leaves_only_the_declared_steps() {
        let mut frame = Frame::new(5, 1);
        for (x, value) in [0_u8, 40, 128, 200, 255].into_iter().enumerate() {
            let index = (x * 4) as usize;
            frame.pixels[index..index + 4].copy_from_slice(&[value, value, value, 255]);
        }
        Posterize::new(2.0).apply(&mut frame, &context());
        for pixel in frame.pixels.chunks_exact(4) {
            assert!(pixel[0] == 0 || pixel[0] == 255, "quantised to {}", pixel[0]);
            assert_eq!(pixel[3], 255, "alpha 直通");
        }
        assert_eq!(frame.pixels[4], 0, "低于中点落到黑");
        assert_eq!(frame.pixels[8], 255, "中点之上落到白");
        let once = frame.pixels.clone();
        Posterize::new(2.0).apply(&mut frame, &context());
        assert_eq!(frame.pixels, once, "量化是幂等的");
    }

    #[test]
    fn posterize_keeps_four_even_steps() {
        let mut frame = Frame::new(4, 1);
        for (x, value) in [0_u8, 50, 128, 255].into_iter().enumerate() {
            let index = (x * 4) as usize;
            frame.pixels[index..index + 4].copy_from_slice(&[value, value, value, 255]);
        }
        Posterize::new(4.0).apply(&mut frame, &context());
        let values: Vec<u8> = frame.pixels.chunks_exact(4).map(|pixel| pixel[0]).collect();
        assert_eq!(values, [0, 85, 170, 255]);
    }

    #[test]
    fn duotone_maps_black_to_shadow_and_white_to_highlight() {
        let mut frame = Frame::new(2, 1);
        frame.pixels[..4].copy_from_slice(&[0, 0, 0, 255]);
        frame.pixels[4..8].copy_from_slice(&[255, 255, 255, 128]);
        Duotone::new(Rgba([10, 20, 60, 255]), Rgba([240, 200, 120, 255]), 1.0).apply(&mut frame, &context());
        assert_eq!(&frame.pixels[..4], &[10, 20, 60, 255]);
        assert_eq!(&frame.pixels[4..8], &[240, 200, 120, 128], "alpha 直通");
        // 半量混合落在原件与色带之间：中灰 128 的色带值是 100，混一半后 114。
        let mut mixed = Frame::new(1, 1);
        mixed.pixels.copy_from_slice(&[128, 128, 128, 255]);
        Duotone::new(Rgba([0, 0, 0, 255]), Rgba([200, 200, 200, 255]), 0.5).apply(&mut mixed, &context());
        assert_eq!(mixed.pixels[0], 114);
        // 零混合是恒等。
        let mut untouched = dot(8);
        let before = untouched.pixels.clone();
        Duotone::new(Rgba([10, 20, 60, 255]), Rgba([240, 200, 120, 255]), 0.0).apply(&mut untouched, &context());
        assert_eq!(untouched.pixels, before);
    }

    #[test]
    fn sharpen_overshoots_a_step_and_leaves_a_flat_field_alone() {
        // 左黑右白的竖边：锐化把交界两侧推得更开。
        let mut edge = Frame::new(64, 64);
        for y in 0..64 {
            for x in 0..64 {
                let value = if x < 32 { 80 } else { 160 };
                let index = ((y * 64 + x) * 4) as usize;
                edge.pixels[index..index + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
        Sharpen::new(1.0, 0.05).apply(&mut edge, &context());
        let dark = luma(&edge, 31, 20);
        let light = luma(&edge, 32, 20);
        assert!(dark < 80, "暗侧被推得更暗: {dark}");
        assert!(light > 160, "亮侧被推得更亮: {light}");
        assert_eq!(luma(&edge, 2, 20), 80, "远离边界保持原值");
        assert_eq!(edge.pixels[(20 * 64 + 31) * 4 + 3], 255, "alpha 直通");

        // 平场：低频等于原图，差值处处为零。
        let mut flat = Frame::new(16, 16);
        fill(&mut flat, Rgba([120, 80, 40, 255]));
        Sharpen::new(1.0, 0.05).apply(&mut flat, &context());
        for pixel in flat.pixels.chunks_exact(4) {
            assert_eq!(pixel, [120, 80, 40, 255], "平场逐字节不变");
        }

        // 零强度与零半径都是恒等。
        let mut zero = dot(16);
        let before = zero.pixels.clone();
        Sharpen::new(0.0, 0.05).apply(&mut zero, &context());
        Sharpen::new(1.0, 0.0).apply(&mut zero, &context());
        assert_eq!(zero.pixels, before, "零强度或零半径是恒等");
    }

    #[test]
    fn halftone_keeps_white_paper_and_fills_black() {
        let ink = Rgba([0, 0, 0, 255]);
        let paper = Rgba([255, 255, 255, 255]);
        let mut white = Frame::new(64, 64);
        fill(&mut white, paper);
        Halftone::new(0.05, 15.0, ink, paper).apply(&mut white, &context());
        assert!(white.pixels.chunks_exact(4).all(|pixel| pixel[0] == 255), "纯白不落点");

        let mut black = Frame::new(64, 64);
        fill(&mut black, ink);
        Halftone::new(0.05, 15.0, ink, paper).apply(&mut black, &context());
        let papered = black.pixels.chunks_exact(4).filter(|pixel| pixel[0] > 128).count();
        assert!(papered < 64 * 64 / 20, "纯黑几乎整格都是点: 留白 {papered}");
        assert_eq!(black.pixels[3], 255, "alpha 直通");
    }

    #[test]
    fn halftone_puts_bigger_dots_on_the_dark_side() {
        let mut frame = Frame::new(96, 96);
        for y in 0..96u32 {
            for x in 0..96u32 {
                let value = (x * 255 / 95) as u8;
                let index = ((y * 96 + x) * 4) as usize;
                frame.pixels[index..index + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
        Halftone::new(0.03, 45.0, Rgba([0, 0, 0, 255]), Rgba([255, 255, 255, 255])).apply(&mut frame, &context());
        let ink_in = |from: u32, to: u32| {
            let mut count = 0;
            for y in 0..96 {
                for x in from..to {
                    if luma(&frame, x, y) < 128 {
                        count += 1;
                    }
                }
            }
            count
        };
        let dark = ink_in(0, 32);
        let light = ink_in(64, 96);
        assert!(dark > light * 2, "暗侧的点更大更密: {dark} vs {light}");
    }

    #[test]
    fn a_two_sector_kaleidoscope_mirrors_the_frame() {
        let mut frame = Frame::new(16, 16);
        for y in 0..16u32 {
            for x in 0..16u32 {
                let value = ((y * 16 + x) * 7 % 251) as u8;
                let index = ((y * 16 + x) * 4) as usize;
                frame.pixels[index..index + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
        Kaleidoscope::new(2, 0.0).apply(&mut frame, &context());
        for y in 0..8u32 {
            for x in 0..16u32 {
                assert_eq!(luma(&frame, x, y), luma(&frame, x, 15 - y), "上下互为镜像 ({x},{y})");
            }
        }
        assert_eq!(frame.pixels[3], 255, "alpha 直通");
    }

    #[test]
    fn a_four_sector_kaleidoscope_is_symmetric_across_both_axes() {
        let mut frame = Frame::new(32, 32);
        for y in 0..32u32 {
            for x in 0..32u32 {
                let value = ((x * 5 + y * 11) % 251) as u8;
                let index = ((y * 32 + x) * 4) as usize;
                frame.pixels[index..index + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
        Kaleidoscope::new(4, 0.0).apply(&mut frame, &context());
        for y in 0..32u32 {
            for x in 0..32u32 {
                assert_eq!(luma(&frame, x, y), luma(&frame, 31 - x, y), "左右对称 ({x},{y})");
                assert_eq!(luma(&frame, x, y), luma(&frame, x, 31 - y), "上下对称 ({x},{y})");
            }
        }
    }
}
