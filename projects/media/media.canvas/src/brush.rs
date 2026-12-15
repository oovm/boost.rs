//! Round brushes and stroke stamping.

use geometry::Rgba;
use media_image::Frame;

/// Whether a stamp adds light or replaces paint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BrushMode {
    #[default]
    Paint,
    Erase,
    Add,
}

/// A soft round brush.
#[derive(Clone, Copy, Debug)]
pub struct Brush {
    /// Radius in pixels.
    pub radius: f32,
    /// 0 is a hard disc, 1 is a wide falloff.
    pub hardness: f32,
    pub color: Rgba,
    /// 0..1 per stamp.
    pub flow: f32,
    pub mode: BrushMode,
}

impl Brush {
    #[must_use]
    pub fn round(radius: f32, color: Rgba) -> Self {
        Self { radius: radius.max(0.5), hardness: 0.6, color, flow: 1.0, mode: BrushMode::Paint }
    }

    #[must_use]
    pub fn soft(radius: f32, color: Rgba) -> Self {
        Self { hardness: 0.15, ..Self::round(radius, color) }
    }

    #[must_use]
    pub fn eraser(radius: f32) -> Self {
        Self { mode: BrushMode::Erase, ..Self::round(radius, Rgba([0, 0, 0, 255])) }
    }

    /// Stamps one dab at `(cx, cy)`.
    pub fn stamp(&self, frame: &mut Frame, cx: f32, cy: f32) {
        let radius = self.radius.max(0.5);
        let x0 = (cx - radius).max(0.0) as u32;
        let y0 = (cy - radius).max(0.0) as u32;
        let x1 = ((cx + radius) as u32).min(frame.width.saturating_sub(1));
        let y1 = ((cy + radius) as u32).min(frame.height.saturating_sub(1));
        let inner = radius * (1.0 - self.hardness.clamp(0.0, 1.0));
        for y in y0..=y1 {
            for x in x0..=x1 {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let distance = (dx * dx + dy * dy).sqrt();
                if distance > radius {
                    continue;
                }
                // Soft edge between `inner` and `radius`.
                let falloff = if distance <= inner { 1.0 } else { ((radius - distance) / (radius - inner).max(1e-3)).clamp(0.0, 1.0) };
                let gain = falloff * self.flow.clamp(0.0, 1.0);
                if gain <= 0.001 {
                    continue;
                }
                let index = ((y * frame.width + x) * 4) as usize;
                match self.mode {
                    BrushMode::Paint => {
                        let alpha = self.color.0[3] as f32 / 255.0 * gain;
                        for k in 0..3 {
                            let src = self.color.0[k] as f32;
                            let dst = frame.pixels[index + k] as f32;
                            frame.pixels[index + k] = (dst + (src - dst) * alpha) as u8;
                        }
                        frame.pixels[index + 3] = 255;
                    }
                    BrushMode::Erase => {
                        frame.pixels[index + 3] = (frame.pixels[index + 3] as f32 * (1.0 - gain)) as u8;
                    }
                    BrushMode::Add => {
                        for k in 0..3 {
                            let added = self.color.0[k] as f32 * gain;
                            frame.pixels[index + k] = (frame.pixels[index + k] as f32 + added).min(255.0) as u8;
                        }
                        frame.pixels[index + 3] = 255;
                    }
                }
            }
        }
    }

    /// Stamps along a polyline with a fixed spacing.
    pub fn stroke(&self, frame: &mut Frame, points: &[[f32; 2]]) {
        self.stroke_progress(frame, points, 1.0);
    }

    /// 沿折线画到 `fraction` 的比例。
    ///
    /// `1.0` 与 [`Brush::stroke`] 逐像素一致；`0.0` 不落笔；中间值按弧长
    /// 截断，供绘画过程回放逐帧展开一笔。比例只影响这一笔的长度，笔尖、
    /// 间距与叠加顺序都不变。
    pub fn stroke_progress(&self, frame: &mut Frame, points: &[[f32; 2]], fraction: f32) {
        if points.is_empty() || !fraction.is_finite() || fraction <= 0.0 {
            return;
        }
        let fraction = fraction.min(1.0);
        let spacing = (self.radius * 0.33).max(0.75);
        let mut total = 0.0_f32;
        for pair in points.windows(2) {
            let dx = pair[1][0] - pair[0][0];
            let dy = pair[1][1] - pair[0][1];
            total += (dx * dx + dy * dy).sqrt();
        }
        let target = total * fraction;
        self.stamp(frame, points[0][0], points[0][1]);
        let mut walked = 0.0_f32;
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            let length = (dx * dx + dy * dy).sqrt();
            if length <= f32::EPSILON {
                continue;
            }
            if walked >= target {
                return;
            }
            // 当前段只画到剩余弧长为止；整段走完时与旧算法完全同点。
            let portion = (target - walked).min(length);
            let steps = ((portion / spacing).ceil() as u32).max(1);
            for step in 1..=steps {
                let along = portion * step as f32 / steps as f32;
                let t = along / length;
                self.stamp(frame, a[0] + dx * t, a[1] + dy * t);
            }
            walked += length;
        }
    }
}

