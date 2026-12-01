//! 显示空间可分离盒模糊的唯一正式实现。
//!
//! 吸收自两条下游线路并逐值一致：显影配方的单次横纵两趟（短边 ×0.03）与特效栈
//! blur 的三轮横纵（短边 ×0.06）。二者共享同一单趟语义——clamp-to-edge、
//! u32 累加、对窗口跨度整除取均值、只动 RGB 三个通道、straight alpha 直通、
//! 每趟读旧快照写新帧。线性 HDR 的 3×3 金字塔盒是另一域的另一算子，不在此处。

use media_image::Frame;

/// 对 RGBA8 帧就地执行 `passes` 轮可分离盒模糊，每轮先横后纵各一趟。
///
/// `radius <= 0` 或 `passes == 0` 时是恒等直通。像素半径的换算与钳制由调用算子
/// 通过 [`crate::relative_radius`] 完成，本函数只消费像素半径。
pub fn display_box_blur(frame: &mut Frame, radius: i32, passes: u32) {
    if radius <= 0 || passes == 0 {
        return;
    }
    for _ in 0..passes {
        blur_pass(frame, radius, true);
        blur_pass(frame, radius, false);
    }
}

/// 单趟可分离盒模糊：`horizontal` 为真时沿行、否则沿列。
fn blur_pass(frame: &mut Frame, radius: i32, horizontal: bool) {
    let width = frame.width as i32;
    let height = frame.height as i32;
    let source = frame.pixels.clone();
    let span = radius * 2 + 1;
    for y in 0..height {
        for x in 0..width {
            let mut acc = [0u32; 3];
            for offset in -radius..=radius {
                let (sx, sy) = if horizontal { ((x + offset).clamp(0, width - 1), y) } else { (x, (y + offset).clamp(0, height - 1)) };
                let index = ((sy * width + sx) * 4) as usize;
                for k in 0..3 {
                    acc[k] += source[index + k] as u32;
                }
            }
            let index = ((y * width + x) * 4) as usize;
            for k in 0..3 {
                frame.pixels[index + k] = (acc[k] / span as u32) as u8;
            }
        }
    }
}

