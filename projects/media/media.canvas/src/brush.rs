//! Round brushes and stroke stamping.

use geometry::Rgba;
use media_image::Frame;
use media_types::Error;

/// Whether a stamp adds light or replaces paint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BrushMode {
    #[default]
    Paint,
    Erase,
    Add,
    /// 涂抹：把笔尖中心已有的颜色带进这一下覆盖的区域。
    Smudge,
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
    /// 纸面颗粒强度 `0..=1`：按画布坐标的确定性哈希削弱每个像素的覆盖。
    pub grain: f32,
    /// 湿边强度 `0..=1`：靠近笔尖边缘的一圈更浓。
    pub edge: f32,
}

impl Brush {
    #[must_use]
    pub fn round(radius: f32, color: Rgba) -> Self {
        Self { radius: radius.max(0.5), hardness: 0.6, color, flow: 1.0, mode: BrushMode::Paint, grain: 0.0, edge: 0.0 }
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
        self.stamp_radius(frame, cx, cy, self.radius.max(0.5));
    }

    /// 用一个显式半径盖章，笔刷自己的半径不参与。
    ///
    /// 半径下限仍是 `0.5`：压力为零时笔尖收细但不消失，否则一笔的起点会
    /// 没有任何像素，回放看起来像断了一截。
    fn stamp_radius(&self, frame: &mut Frame, cx: f32, cy: f32, radius: f32) {
        let radius = radius.max(0.5);
        // 涂抹先取笔尖中心的颜色，再落这一下：写之前采样，结果与遍历顺序无关。
        if self.mode == BrushMode::Smudge {
            let (sx, sy) = (cx as u32, cy as u32);
            if sx >= frame.width || sy >= frame.height {
                return;
            }
            let offset = ((sy * frame.width + sx) * 4) as usize;
            let sampled = [frame.pixels[offset], frame.pixels[offset + 1], frame.pixels[offset + 2], frame.pixels[offset + 3]];
            if sampled[3] == 0 {
                return;
            }
            self.stamp_with_color(frame, cx, cy, radius, Rgba(sampled));
            return;
        }
        self.stamp_with_color(frame, cx, cy, radius, self.color);
    }

    /// 用给定颜色落这一下；涂抹与普通上色共用同一条绘制路径。
    fn stamp_with_color(&self, frame: &mut Frame, cx: f32, cy: f32, radius: f32, color: Rgba) {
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
                // 纸面颗粒按画布坐标取值：同一位置每次重放得到同一颗粒。
                let texture = if self.grain > 0.0 { 1.0 - self.grain.clamp(0.0, 1.0) * grain01(x, y) } else { 1.0 };
                // 湿边：靠近边缘的一圈额外加浓，最多 1.5 倍再截到 1。
                let rim = if self.edge > 0.0 && radius > 1.5 {
                    let rim_start = inner.max(radius * 0.75);
                    if distance > rim_start {
                        let t = (distance - rim_start) / (radius - rim_start).max(1e-3);
                        1.0 + self.edge.clamp(0.0, 1.0) * t * t * 1.5
                    }
                    else {
                        1.0
                    }
                }
                else {
                    1.0
                };
                let gain = (falloff * self.flow.clamp(0.0, 1.0) * texture * rim).min(1.0);
                if gain <= 0.001 {
                    continue;
                }
                let index = ((y * frame.width + x) * 4) as usize;
                match self.mode {
                    BrushMode::Paint | BrushMode::Smudge => {
                        let alpha = color.0[3] as f32 / 255.0 * gain;
                        for k in 0..3 {
                            let src = color.0[k] as f32;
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
        self.walk(points, fraction, |x, y, _, _| self.stamp(frame, x, y));
    }

    /// 沿折线画一整笔，每个点带一个笔压。
    ///
    /// 压力只改变笔尖半径：落点、间距与叠加顺序都与不带压力的同一笔相同，
    /// 所以 `1.0` 的压力列与 [`Brush::stroke`] 逐像素一致。
    ///
    /// # Errors
    /// 压力个数与点数不一致、或某个值非有限/越出 `0..=1`，都是
    /// `invalid_input`。
    pub fn stroke_pressed(&self, frame: &mut Frame, points: &[[f32; 2]], pressures: &[f32]) -> Result<(), Error> {
        self.stroke_pressed_progress(frame, points, pressures, 1.0)
    }

    /// 与 [`Brush::stroke_progress`] 相同的逐帧展开，只是每个点带笔压。
    ///
    /// 段内压力按参数线性插值；压力 `p` 把半径缩到
    /// `radius * (0.2 + 0.8 * p)`，因此零压力仍留一个细尖而不是空笔。
    ///
    /// # Errors
    /// 与 [`Brush::stroke_pressed`] 相同，且错误在任何像素落笔之前返回。
    pub fn stroke_pressed_progress(&self, frame: &mut Frame, points: &[[f32; 2]], pressures: &[f32], fraction: f32) -> Result<(), Error> {
        validate_pressures(points.len(), pressures)?;
        self.walk(points, fraction, |x, y, index, t| {
            // 单点笔画只有起点那一下，没有下一段可插值。
            let next = pressures.get(index + 1).copied().unwrap_or(pressures[index]);
            let pressure = pressures[index] + (next - pressures[index]) * t;
            self.stamp_radius(frame, x, y, self.radius * (0.2 + 0.8 * pressure));
        });
        Ok(())
    }

    /// 沿折线按固定间距落笔，把每个落点交给 `plot`。
    ///
    /// `plot` 收到落点坐标、所属段的起点下标与段内参数 `t`；起点那一下
    /// 用下标 `0` 与 `t = 0`。间距只由笔刷半径决定，与压力无关。
    fn walk(&self, points: &[[f32; 2]], fraction: f32, mut plot: impl FnMut(f32, f32, usize, f32)) {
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
        plot(points[0][0], points[0][1], 0, 0.0);
        let mut walked = 0.0_f32;
        for (index, pair) in points.windows(2).enumerate() {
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
                plot(a[0] + dx * t, a[1] + dy * t, index, t);
            }
            walked += length;
        }
    }
}

/// 画布坐标上的确定性颗粒，落在 `0..=1`。
///
/// 用整数哈希而不是随机数：同一坐标在任何一次重放里都得到同一颗，画布纹理
/// 才不会逐帧闪动。
fn grain01(x: u32, y: u32) -> f32 {
    let mut h = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    (h & 0xFFFF) as f32 / 65535.0
}

/// 校验压力列：长度必须与点列一一对应，每个值必须有限且落在 `0..=1`。
///
/// 回放要在重放任何一笔之前用它整体校验时间轴，画笔本身也用它挡住非法
/// 输入；两处共用同一份判定，不各自解释「压力」。
///
/// # Errors
/// 数量不符或任一值越界都是 `invalid_input`。
pub fn validate_pressures(points: usize, pressures: &[f32]) -> Result<(), Error> {
    if pressures.len() != points {
        return Err(Error::invalid_input(format!("pressure count {} does not match the {points} points of the stroke", pressures.len())));
    }
    if let Some(index) = pressures.iter().position(|pressure| !pressure.is_finite() || !(0.0..=1.0).contains(pressure)) {
        return Err(Error::invalid_input(format!("pressure {} at point {index} must be finite and within 0..=1", pressures[index])));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Frame {
        Frame::new(32, 16)
    }

    fn ink(frame: &Frame) -> usize {
        frame.pixels.chunks_exact(4).filter(|pixel| pixel[3] > 0).count()
    }

    fn ink_in_columns(frame: &Frame, from: u32, to: u32) -> usize {
        let mut count = 0;
        for y in 0..frame.height {
            for x in from..to {
                if frame.pixels[((y * frame.width + x) * 4 + 3) as usize] > 0 {
                    count += 1;
                }
            }
        }
        count
    }

    fn line() -> Vec<[f32; 2]> {
        vec![[2.0, 8.0], [30.0, 8.0]]
    }

    fn brush() -> Brush {
        Brush { hardness: 1.0, ..Brush::round(6.0, Rgba([255, 255, 255, 255])) }
    }

    #[test]
    fn full_pressure_reproduces_the_plain_stroke() {
        let mut plain = frame();
        brush().stroke(&mut plain, &line());
        let mut pressed = frame();
        brush().stroke_pressed(&mut pressed, &line(), &[1.0, 1.0]).unwrap();
        assert_eq!(pressed.pixels, plain.pixels, "整笔满压就是普通一笔");
        assert!(ink(&plain) > 0);
    }

    #[test]
    fn a_taper_thins_the_stroke_toward_the_end() {
        let mut plain = frame();
        brush().stroke(&mut plain, &line());
        let mut tapered = frame();
        brush().stroke_pressed(&mut tapered, &line(), &[1.0, 0.0]).unwrap();
        let near = ink_in_columns(&tapered, 0, 8);
        let far = ink_in_columns(&tapered, 24, 32);
        assert!(near > far, "起笔宽、收笔窄：{near} > {far}");
        assert!(ink(&tapered) < ink(&plain), "同一路径下更细的一笔覆盖更少像素");
        assert!(far > 0, "零压力仍留一个细尖，笔触不会断掉");
    }

    #[test]
    fn pressure_never_moves_the_pen() {
        let mut plain = frame();
        brush().stroke(&mut plain, &line());
        let mut pressed = frame();
        brush().stroke_pressed(&mut pressed, &line(), &[0.5, 0.5]).unwrap();
        let lit = |frame: &Frame| (0..32 * 16).filter(|index| frame.pixels[index * 4 + 3] > 0).collect::<Vec<_>>();
        let plain_pixels = lit(&plain);
        for pixel in lit(&pressed) {
            assert!(plain_pixels.contains(&pixel), "压力只改笔尖尺寸，落点仍在原笔画内");
        }
    }

    #[test]
    fn a_partial_fraction_reveals_the_pressed_stroke_by_arc_length() {
        let points = line();
        let pressures = [1.0, 0.2];
        let mut nothing = frame();
        brush().stroke_pressed_progress(&mut nothing, &points, &pressures, 0.0).unwrap();
        assert_eq!(ink(&nothing), 0, "比例为零不落笔");
        let mut half = frame();
        brush().stroke_pressed_progress(&mut half, &points, &pressures, 0.5).unwrap();
        let mut whole = frame();
        brush().stroke_pressed_progress(&mut whole, &points, &pressures, 1.0).unwrap();
        let mut direct = frame();
        brush().stroke_pressed(&mut direct, &points, &pressures).unwrap();
        assert!(ink(&half) > 0 && ink(&half) < ink(&whole));
        assert_eq!(whole.pixels, direct.pixels, "比例 1.0 与整笔一致");
        assert_eq!(ink_in_columns(&half, 22, 32), 0, "半程还没走到右半");
    }

    #[test]
    fn a_pressure_list_must_cover_every_point_with_finite_values() {
        let mut target = frame();
        let points = line();
        let short = brush().stroke_pressed(&mut target, &points, &[1.0]).err().expect("short list");
        assert!(short.message.contains("pressure count"), "{short}");
        let long = brush().stroke_pressed(&mut target, &points, &[1.0, 1.0, 1.0]).err().expect("long list");
        assert!(long.message.contains("pressure count"), "{long}");
        let high = brush().stroke_pressed(&mut target, &points, &[1.0, 1.5]).err().expect("above one");
        assert!(high.message.contains("0..=1"), "{high}");
        let nan = brush().stroke_pressed(&mut target, &points, &[f32::NAN, 1.0]).err().expect("nan");
        assert!(nan.message.contains("finite"), "{nan}");
        assert_eq!(ink(&target), 0, "非法压力在落笔之前就被拒绝");
        // 单点笔画不走任何线段，只有起点那一下。
        let mut dot = frame();
        brush().stroke_pressed(&mut dot, &[[4.0, 4.0]], &[0.5]).unwrap();
        assert!(ink(&dot) > 0);
    }

    fn painted(brush: Brush) -> Frame {
        let mut frame = frame();
        for pixel in frame.pixels.chunks_exact_mut(4) {
            pixel.copy_from_slice(&[0, 0, 0, 255]);
        }
        brush.stamp(&mut frame, 16.0, 8.0);
        frame
    }

    #[test]
    fn grain_and_wet_edge_default_to_the_plain_stamp() {
        let plain = brush();
        let defaulted = Brush { grain: 0.0, edge: 0.0, ..plain };
        assert_eq!(painted(plain).pixels, painted(defaulted).pixels, "零参数不改变笔触");
    }

    #[test]
    fn grain_breaks_up_the_stamp_deterministically() {
        let solid = painted(brush());
        let textured = painted(Brush { grain: 0.9, ..brush() });
        assert_ne!(solid.pixels, textured.pixels, "颗粒改变覆盖");
        assert_eq!(textured.pixels, painted(Brush { grain: 0.9, ..brush() }).pixels, "同一坐标的颗粒可重放");
        let white = |frame: &Frame| frame.pixels.chunks_exact(4).filter(|pixel| pixel[0] == 255).count();
        assert!(white(&textured) < white(&solid), "满覆盖像素变少：{} < {}", white(&textured), white(&solid));
    }

    #[test]
    fn a_wet_edge_strengthens_the_rim_only() {
        let soft = Brush { hardness: 0.2, edge: 0.0, ..brush() };
        let plain = painted(soft);
        let rimmed = painted(Brush { edge: 1.0, ..soft });
        let centre = ((8 * 32 + 16) * 4) as usize;
        assert_eq!(plain.pixels[centre], rimmed.pixels[centre], "中心不变");
        let rim = ((8 * 32 + 21) * 4) as usize;
        assert!(rimmed.pixels[rim] > plain.pixels[rim], "{} > {}", rimmed.pixels[rim], plain.pixels[rim]);
    }

    #[test]
    fn a_smudge_drags_the_colour_under_the_dab() {
        let mut canvas = frame();
        for y in 0..canvas.height {
            for x in 0..8 {
                let offset = ((y * canvas.width + x) * 4) as usize;
                canvas.pixels[offset..offset + 4].copy_from_slice(&[255, 0, 0, 255]);
            }
        }
        let smudge = Brush { mode: BrushMode::Smudge, ..brush() };
        let mut smudged = Frame::new(32, 16);
        smudged.pixels.copy_from_slice(&canvas.pixels);
        smudge.stamp(&mut smudged, 7.0, 8.0);
        let right = ((8 * 32 + 10) * 4) as usize;
        assert_eq!(smudged.pixels[right + 3], 255, "右侧被带上颜色");
        assert!(smudged.pixels[right] > 100 && smudged.pixels[right + 1] == 0, "带上的是红色：{:?}", &smudged.pixels[right..right + 4]);
        let mut again = Frame::new(32, 16);
        again.pixels.copy_from_slice(&canvas.pixels);
        smudge.stamp(&mut again, 7.0, 8.0);
        assert_eq!(again.pixels, smudged.pixels, "涂抹逐字节可重放");
    }

    #[test]
    fn a_smudge_over_empty_paint_does_nothing() {
        let smudge = Brush { mode: BrushMode::Smudge, ..brush() };
        let mut canvas = frame();
        smudge.stamp(&mut canvas, 16.0, 8.0);
        assert_eq!(ink(&canvas), 0, "笔尖下方没有颜色就不落笔");
    }
}
