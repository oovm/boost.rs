//! Spine curve evaluation (linear, stepped, and absolute-coordinate cubic Bezier).

use crate::model::{SpineCurve, SpineCurveFrame};

/// Solves cubic Bezier parameter `u` for a target `x` via bisection in `[0, 1]`.
/// Bisection is stable even for non-uniform control point spacing.
pub fn solve_bezier_u(x: f32, x0: f32, cx1: f32, cx2: f32, x3: f32) -> f32 {
    if (x3 - x0).abs() < 1e-9 {
        return 0.0;
    }
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    for _ in 0..24 {
        let mid = 0.5 * (lo + hi);
        let bx = cubic(mid, x0, cx1, cx2, x3);
        if (bx - x).abs() < 1e-6 {
            return mid;
        }
        if x < x0 {
            // Handle reversed x segment defensively.
            if bx > x {
                lo = mid;
            } else {
                hi = mid;
            }
        } else if bx < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

#[inline]
fn cubic(u: f32, p0: f32, p1: f32, p2: f32, p3: f32) -> f32 {
    let t = 1.0 - u;
    t * t * t * p0 + 3.0 * t * t * u * p1 + 3.0 * t * u * u * p2 + u * u * u * p3
}

/// Evaluates a single-component value segment with absolute control points.
pub fn eval_segment(time: f32, t1: f32, v1: f32, t2: f32, v2: f32, curve: &SpineCurve, value_index: usize) -> f32 {
    match curve {
        SpineCurve::Linear => {
            let span = t2 - t1;
            if span.abs() < 1e-9 {
                return v1;
            }
            let p = ((time - t1) / span).clamp(0.0, 1.0);
            v1 + (v2 - v1) * p
        }
        SpineCurve::Stepped => v1,
        SpineCurve::Bezier(controls) => {
            let [cx1, cy1, cx2, cy2] = controls.get(value_index).copied().unwrap_or([t1, v1, t2, v2]);
            let u = solve_bezier_u(time, t1, cx1, cx2, t2);
            cubic(u, v1, cy1, cy2, v2)
        }
    }
}

/// Samples all channel values of a multi-component curve frame list at `time`.
/// `components` specifies how many values each frame holds (e.g. 1 for rotate, 4 for rgba).
pub fn sample_curve_frames(frames: &[SpineCurveFrame], time: f32, components: usize) -> Vec<f32> {
    if frames.is_empty() {
        return Vec::new();
    }
    if time <= frames[0].time || frames.len() == 1 {
        return frames[0].values.iter().take(components).copied().collect();
    }
    let last = &frames[frames.len() - 1];
    if time >= last.time {
        return last.values.iter().take(components).copied().collect();
    }
    let mut idx = 0usize;
    for i in 0..frames.len() - 1 {
        if frames[i + 1].time > time {
            idx = i;
            break;
        }
        idx = i;
    }
    let a = &frames[idx];
    let b = &frames[idx + 1];
    (0..components)
        .map(|c| {
            let v1 = a.values.get(c).copied().unwrap_or(0.0);
            let v2 = b.values.get(c).copied().unwrap_or(0.0);
            eval_segment(time, a.time, v1, b.time, v2, &a.curve, c)
        })
        .collect()
}

/// Computes deform interpolation percent in `[0, 1]` from current frame to next frame.
/// Stepped yields 0 (current frame holds), linear yields linear fraction, bezier yields `By(u)`
/// of the `(t1, 0) -> (t2, 1)` percent curve with control points `(cx1, cy1), (cx2, cy2)`.
pub fn deform_percent(time: f32, t1: f32, t2: f32, curve: &SpineCurve) -> f32 {
    if time <= t1 {
        return 0.0;
    }
    if time >= t2 {
        return 1.0;
    }
    let span = t2 - t1;
    if span.abs() < 1e-9 {
        return 1.0;
    }
    match curve {
        SpineCurve::Linear => ((time - t1) / span).clamp(0.0, 1.0),
        SpineCurve::Stepped => 0.0,
        SpineCurve::Bezier(controls) => {
            let [cx1, cy1, cx2, cy2] = controls.first().copied().unwrap_or([t1, 0.0, t2, 1.0]);
            let u = solve_bezier_u(time, t1, cx1, cx2, t2);
            cubic(u, 0.0, cy1, cy2, 1.0)
        }
    }
}

/// Samples a deform frame's position array at `time` by interpolating adjacent frames by percent.
pub fn sample_deform_positions(frames: &[crate::model::SpineDeformFrame], time: f32) -> Vec<f32> {
    if frames.is_empty() {
        return Vec::new();
    }
    if time <= frames[0].time || frames.len() == 1 {
        return frames[0].positions.clone();
    }
    let last = &frames[frames.len() - 1];
    if time >= last.time {
        return last.positions.clone();
    }
    let mut idx = 0usize;
    for i in 0..frames.len() - 1 {
        if frames[i + 1].time > time {
            idx = i;
            break;
        }
        idx = i;
    }
    let a = &frames[idx];
    let b = &frames[idx + 1];
    let p = deform_percent(time, a.time, b.time, &a.curve);
    a.positions
        .iter()
        .zip(b.positions.iter())
        .map(|(va, vb)| va + (vb - va) * p)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_stepped_and_bezier_values() {
        let frames = vec![
            SpineCurveFrame { time: 0.0, values: vec![0.0, 10.0], curve: SpineCurve::Bezier(vec![[0.25, 5.0, 0.75, 5.0], [0.25, 5.0, 0.75, 5.0]]) },
            SpineCurveFrame { time: 1.0, values: vec![10.0, 0.0], curve: SpineCurve::Linear },
        ];
        let mid = sample_curve_frames(&frames, 0.5, 2);
        assert!((mid[0] - 5.0).abs() < 1e-3, "bezier symmetric midpoint should be ~5, got {}", mid[0]);
        assert!((mid[1] - 5.0).abs() < 1e-3);
        assert_eq!(eval_segment(0.25, 0.0, 0.0, 1.0, 10.0, &SpineCurve::Stepped, 0), 0.0);
        assert_eq!(eval_segment(0.25, 0.0, 0.0, 1.0, 10.0, &SpineCurve::Linear, 0), 2.5);
    }
}
