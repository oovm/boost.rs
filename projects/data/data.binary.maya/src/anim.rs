//! Source `animCurve` and dependency-graph evaluation for Maya rig rotation and position channels.

use std::collections::{HashMap, HashSet};

use crate::{MayaAnimCurve, MayaDocument, MayaNurbsCurve};

type Mat4 = [[f64; 4]; 4];
type Mat3 = [[f64; 3]; 3];

fn ident() -> Mat4 {
    let mut m = [[0.0; 4]; 4];
    for i in 0..4 {
        m[i][i] = 1.0;
    }
    m
}

fn mm(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [[0.0; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            out[i][j] = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn inv_rot(m4: &Mat4) -> Mat4 {
    let mut out = ident();
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = m4[j][i];
        }
    }
    out
}

fn mv(m: &Mat4, v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn v_add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn v_sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn v_mul(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn v_dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn v_cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn v_len(a: [f64; 3]) -> f64 {
    v_dot(a, a).sqrt()
}
fn v_norm(a: [f64; 3]) -> [f64; 3] {
    let l = v_len(a);
    if l > 1e-12 {
        [a[0] / l, a[1] / l, a[2] / l]
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn cols_to_m(c1: [f64; 3], c2: [f64; 3], c3: [f64; 3]) -> Mat4 {
    [
        [c1[0], c2[0], c3[0], 0.0],
        [c1[1], c2[1], c3[1], 0.0],
        [c1[2], c2[2], c3[2], 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn ro_axes(ro: i32) -> [char; 3] {
    match ro {
        1 => ['y', 'z', 'x'],
        2 => ['z', 'x', 'y'],
        3 => ['x', 'z', 'y'],
        4 => ['y', 'x', 'z'],
        5 => ['z', 'y', 'x'],
        _ => ['x', 'y', 'z'],
    }
}

fn rot_ax(ax: char, deg: f64) -> Mat4 {
    let r = deg.to_radians();
    let (c, s) = (r.cos(), r.sin());
    let mut m = ident();
    match ax {
        'x' => {
            m[1][1] = c;
            m[1][2] = -s;
            m[2][1] = s;
            m[2][2] = c;
        }
        'y' => {
            m[0][0] = c;
            m[0][2] = s;
            m[2][0] = -s;
            m[2][2] = c;
        }
        _ => {
            m[0][0] = c;
            m[0][1] = -s;
            m[1][0] = s;
            m[1][1] = c;
        }
    }
    m
}

fn euler_m(deg: [f64; 3], ro: i32) -> Mat4 {
    let mut m = ident();
    for ax in ro_axes(ro) {
        let v = deg[match ax {
            'x' => 0,
            'y' => 1,
            _ => 2,
        }];
        m = mm(&rot_ax(ax, v), &m);
    }
    m
}

fn quat_from_rot(m4: &Mat4) -> [f64; 4] {
    let (r00, r01, r02) = (m4[0][0], m4[0][1], m4[0][2]);
    let (r10, r11, r12) = (m4[1][0], m4[1][1], m4[1][2]);
    let (r20, r21, r22) = (m4[2][0], m4[2][1], m4[2][2]);
    let tr = r00 + r11 + r22;
    let (mut x, mut y, mut z, mut w);
    if tr > 0.0 {
        let s = (tr + 1.0).max(1e-12).sqrt() * 2.0;
        w = 0.25 * s;
        x = (r21 - r12) / s;
        y = (r02 - r20) / s;
        z = (r10 - r01) / s;
    } else if r00 > r11 && r00 > r22 {
        let s = (1.0 + r00 - r11 - r22).max(1e-12).sqrt() * 2.0;
        w = (r21 - r12) / s;
        x = 0.25 * s;
        y = (r01 + r10) / s;
        z = (r02 + r20) / s;
    } else if r11 > r22 {
        let s = (1.0 + r11 - r00 - r22).max(1e-12).sqrt() * 2.0;
        w = (r02 - r20) / s;
        x = (r01 + r10) / s;
        y = 0.25 * s;
        z = (r12 + r21) / s;
    } else {
        let s = (1.0 + r22 - r00 - r11).max(1e-12).sqrt() * 2.0;
        w = (r10 - r01) / s;
        x = (r02 + r20) / s;
        y = (r12 + r21) / s;
        z = 0.25 * s;
    }
    let n = (x * x + y * y + z * z + w * w).sqrt().max(1.0);
    x /= n;
    y /= n;
    z /= n;
    w /= n;
    [x, y, z, w]
}

fn quat_avg(qs: &[[f64; 4]], ws: &[f64]) -> [f64; 4] {
    if qs.is_empty() {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let mut acc = [0.0; 4];
    let q0 = qs[0];
    for (q, &w) in qs.iter().zip(ws.iter()) {
        if w <= 0.0 {
            continue;
        }
        let s = if q[0] * q0[0] + q[1] * q0[1] + q[2] * q0[2] + q[3] * q0[3] >= 0.0 { 1.0 } else { -1.0 };
        for i in 0..4 {
            acc[i] += w * s * q[i];
        }
    }
    let n = (acc[0] * acc[0] + acc[1] * acc[1] + acc[2] * acc[2] + acc[3] * acc[3]).sqrt();
    let n = if n != 0.0 { n } else { 1.0 };
    [acc[0] / n, acc[1] / n, acc[2] / n, acc[3] / n]
}

fn rot_from_quat(q: [f64; 4]) -> Mat4 {
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - z * w), 2.0 * (x * z + y * w), 0.0],
        [2.0 * (x * y + z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - x * w), 0.0],
        [2.0 * (x * z - y * w), 2.0 * (y * z + x * w), 1.0 - 2.0 * (x * x + y * y), 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn mm3(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn t3(m: &Mat3) -> Mat3 {
    let mut out = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = m[j][i];
        }
    }
    out
}

fn solve3(a: &Mat3, b: &[f64; 3]) -> [f64; 3] {
    let mut aug = [[0.0; 4]; 3];
    for i in 0..3 {
        for j in 0..3 {
            aug[i][j] = a[i][j];
        }
        aug[i][3] = b[i];
    }
    for col in 0..3 {
        let mut piv = col;
        for r in (col + 1)..3 {
            if aug[r][col].abs() > aug[piv][col].abs() {
                piv = r;
            }
        }
        aug.swap(col, piv);
        if aug[col][col].abs() < 1e-12 {
            aug[col][col] += 1e-6;
        }
        let div = aug[col][col];
        for j in 0..4 {
            aug[col][j] /= div;
        }
        for r in 0..3 {
            if r != col {
                let f = aug[r][col];
                for j in 0..4 {
                    aug[r][j] -= f * aug[col][j];
                }
            }
        }
    }
    [aug[0][3], aug[1][3], aug[2][3]]
}

fn mat_to_euler(r_in: &Mat4, order: i32) -> [f64; 3] {
    let mut r = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            r[i][j] = r_in[i][j];
        }
    }
    let axes = ro_axes(order);
    let mut x = [0.0f64; 3];
    let get_m = |x: &[f64; 3]| -> Mat3 {
        let m0 = to3(&rot_ax(axes[0], x[0].to_degrees()));
        let m1 = to3(&rot_ax(axes[1], x[1].to_degrees()));
        let m2 = to3(&rot_ax(axes[2], x[2].to_degrees()));
        mm3(&m2, &mm3(&m1, &m0))
    };
    for _ in 0..30 {
        let m = get_m(&x);
        let e = mm3(&t3(&m), &r);
        let tr = e[0][0] + e[1][1] + e[2][2];
        let theta = ((tr - 1.0) * 0.5).clamp(-1.0, 1.0).acos();
        if theta < 1e-13 {
            break;
        }
        let wx = e[2][1] - e[1][2];
        let wy = e[0][2] - e[2][0];
        let wz = e[1][0] - e[0][1];
        let sn = (wx * wx + wy * wy + wz * wz).sqrt();
        let w = if sn < 1e-12 { [0.0, 0.0, 0.0] } else { [wx * theta / sn, wy * theta / sn, wz * theta / sn] };
        let m0 = to3(&rot_ax(axes[0], x[0].to_degrees()));
        let m1 = to3(&rot_ax(axes[1], x[1].to_degrees()));
        let b0 = unit_vec(axes[0]);
        let b1 = mv3(&t3(&m0), unit_vec(axes[1]));
        let b2 = mv3(&t3(&mm3(&m1, &m0)), unit_vec(axes[2]));
        let a = [[b0[0], b1[0], b2[0]], [b0[1], b1[1], b2[1]], [b0[2], b1[2], b2[2]]];
        let dx = solve3(&a, &w);
        let mut step = 1.0;
        for _ in 0..8 {
            let cand = [x[0] + step * dx[0], x[1] + step * dx[1], x[2] + step * dx[2]];
            let ec = mm3(&t3(&get_m(&cand)), &r);
            let tc = ((ec[0][0] + ec[1][1] + ec[2][2] - 1.0) * 0.5).clamp(-1.0, 1.0).acos();
            if tc <= theta || step < 0.01 {
                x = cand;
                break;
            }
            step *= 0.5;
        }
    }
    let mut deg = [0.0; 3];
    for (k, ax) in axes.iter().enumerate() {
        deg[match ax {
            'x' => 0,
            'y' => 1,
            _ => 2,
        }] = x[k].to_degrees();
    }
    deg
}

fn to3(m: &Mat4) -> Mat3 {
    let mut out = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = m[i][j];
        }
    }
    out
}

fn unit_vec(ax: char) -> [f64; 3] {
    match ax {
        'x' => [1.0, 0.0, 0.0],
        'y' => [0.0, 1.0, 0.0],
        _ => [0.0, 0.0, 1.0],
    }
}

fn mv3(m: &Mat3, v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn long_to_short(a: &str) -> &str {
    match a {
        "rotateX" => "rx",
        "rotateY" => "ry",
        "rotateZ" => "rz",
        "rotate" => "r",
        "translateX" => "tx",
        "translateY" => "ty",
        "translateZ" => "tz",
        "translate" => "t",
        "scaleX" => "sx",
        "scaleY" => "sy",
        "scaleZ" => "sz",
        "scale" => "s",
        "rotateOrder" => "ro",
        "jointOrient" => "jo",
        "jointOrientX" => "jox",
        "jointOrientY" => "joy",
        "jointOrientZ" => "joz",
        "output" => "o",
        "input" => "i",
        "constraintRotate" => "cr",
        "constraintRotateX" => "crx",
        "constraintRotateY" => "cry",
        "constraintRotateZ" => "crz",
        "constraintRotateOrder" => "cro",
        "constraintJointOrient" => "cjo",
        "constraintTranslate" => "ct",
        "constraintTranslateX" => "ctx",
        "constraintTranslateY" => "cty",
        "constraintTranslateZ" => "ctz",
        "target" => "tg",
        "targetRotate" => "tr",
        "targetRotateOrder" => "tro",
        "targetJointOrient" => "tjo",
        "targetParentMatrix" => "tpm",
        "targetWeight" => "tw",
        "targetOffsetRotate" => "tor",
        "targetOffsetTranslate" => "tot",
        "targetTranslate" => "tt",
        "targetRotatePivot" => "trp",
        "targetRotateTranslate" => "trt",
        "offset" => "o",
        "offsetX" => "ox",
        "offsetY" => "oy",
        "offsetZ" => "oz",
        "worldUpType" => "wut",
        "worldUpMatrix" => "wum",
        "worldUpVector" => "wu",
        "aimVector" => "a",
        "upVector" => "u",
        "useOldOffsetCalculation" => "uooc",
        "parameter" => "pr",
        "turnOnPercentage" => "top",
        "inputCurve" => "ic",
        "position" => "p",
        "positionX" => "px",
        "positionY" => "py",
        "positionZ" => "pz",
        "arcLength" => "al",
        "point1" => "p1",
        "point2" => "p2",
        "startPoint" => "sp",
        "endPoint" => "ep",
        "inMatrix1" => "im1",
        "inMatrix2" => "im2",
        "restTranslate" => "rst",
        "restRotate" => "rsrr",
        "parentInverseMatrix" => "pim",
        "worldMatrix" => "wm",
        "parentMatrix" => "pm",
        "rotatePivot" => "rp",
        "rotatePivotTranslate" => "rpt",
        "input1" => "i1",
        "input2" => "i2",
        "inputValue" => "v",
        "min" => "n",
        "max" => "m",
        "oldMin" => "on",
        "oldMax" => "om",
        "minimum" => "mn",
        "maximum" => "mx",
        "inputR" => "ipr",
        "inputG" => "ipg",
        "inputB" => "ipb",
        "operation" => "op",
        "conversionFactor" => "cf",
        "attributesBlender" => "ab",
        "blender" => "b",
        "preInfinity" => "pre",
        "postInfinity" => "pst",
        "tangentType" => "tan",
        _ => a,
    }
}

/// Normalize an authored Maya attribute path (short or long spelling, compound or indexed) to short segments.
pub fn normalize_attr(a: &str) -> String {
    let mut parts = Vec::new();
    for seg in a.split('.') {
        if let Some(open) = seg.find('[') {
            let head = &seg[..open];
            let tail = &seg[open..];
            parts.push(format!("{}{}", long_to_short(head), tail));
        } else {
            parts.push(long_to_short(seg).to_owned());
        }
    }
    parts.join(".")
}

fn is_constraint_kind(kind: &str) -> bool {
    matches!(kind, "parentConstraint" | "orientConstraint" | "aimConstraint" | "pointConstraint")
}

fn is_time_curve_kind(kind: &str) -> bool {
    matches!(kind, "animCurveTA" | "animCurveTL" | "animCurveTU")
}

/// Clamped knot vector rebuilt from `.cc`'s distinct knots and degree.
fn full_knots(deg: usize, knots: &[f64]) -> Vec<f64> {
    let kmin = knots[0];
    let kmax = *knots.last().unwrap_or(&kmin);
    let mut full_k = Vec::with_capacity(2 * (deg + 1) + knots.len().saturating_sub(2));
    full_k.extend(std::iter::repeat(kmin).take(deg + 1));
    if knots.len() > 2 {
        full_k.extend_from_slice(&knots[1..knots.len() - 1]);
    }
    full_k.extend(std::iter::repeat(kmax).take(deg + 1));
    full_k
}

/// Homogeneous de Boor evaluation of one clamped B-spline (4 channels: wx, wy, wz, w).
fn deboor4(deg: usize, full_k: &[f64], ctrl: &[[f64; 4]], u: f64) -> [f64; 4] {
    let n = ctrl.len();
    if n == 0 || full_k.len() < n + deg + 1 || deg > n {
        return ctrl.first().copied().unwrap_or([0.0; 4]);
    }
    let uu = u.max(full_k[deg]).min(full_k[full_k.len() - 1] - 1e-9);
    let mut k = deg;
    for j in deg..n {
        if full_k[j] <= uu && uu < full_k[j + 1] {
            k = j;
            break;
        }
    }
    let mut d: Vec<[f64; 4]> = ctrl[(k - deg)..=k].to_vec();
    for r in 1..=deg {
        for j in (r..d.len()).rev() {
            let ik = j + k - deg;
            let den = full_k[ik + deg - r + 1] - full_k[ik];
            let a = if den.abs() > 1e-12 { (uu - full_k[ik]) / den } else { 0.0 };
            for c in 0..4 {
                d[j][c] = (1.0 - a) * d[j - 1][c] + a * d[j][c];
            }
        }
    }
    d[deg]
}

/// Homogeneous control net of a curve: `[wx, wy, wz, w]` per control vertex.
fn homogeneous_cvs(curve: &MayaNurbsCurve) -> Vec<[f64; 4]> {
    curve
        .cvs
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let w = curve.weights.get(i).copied().unwrap_or(1.0);
            [p[0] * w, p[1] * w, p[2] * w, w]
        })
        .collect()
}

/// Derivative B-spline control net (`C1[i] = deg * (C[i+1] - C[i]) / (K[i+deg+1] - K[i+1])`),
/// together with its trimmed knot vector and degree (NURBS Book A3.2).
fn derivative_net(deg: usize, full_k: &[f64], ctrl: &[[f64; 4]]) -> (usize, Vec<f64>, Vec<[f64; 4]>) {
    let n = ctrl.len();
    if deg == 0 || n < 2 || full_k.len() < n + deg + 1 {
        return (0, full_k.to_vec(), Vec::new());
    }
    let mut out = Vec::with_capacity(n - 1);
    for i in 0..n - 1 {
        let den = full_k[i + deg + 1] - full_k[i + 1];
        let s = if den.abs() > 1e-12 { deg as f64 / den } else { 0.0 };
        out.push([
            s * (ctrl[i + 1][0] - ctrl[i][0]),
            s * (ctrl[i + 1][1] - ctrl[i][1]),
            s * (ctrl[i + 1][2] - ctrl[i][2]),
            s * (ctrl[i + 1][3] - ctrl[i][3]),
        ]);
    }
    let trimmed = full_k[1..full_k.len() - 1].to_vec();
    (deg - 1, trimmed, out)
}

/// Curve-local point of a NURBS curve (rational or not) at parameter `u`.
fn curve_position(curve: &MayaNurbsCurve, u: f64) -> [f64; 3] {
    if curve.cvs.is_empty() || curve.knots.len() < 2 {
        return [0.0; 3];
    }
    let full_k = full_knots(curve.degree, &curve.knots);
    let h = deboor4(curve.degree, &full_k, &homogeneous_cvs(curve), u);
    if h[3].abs() > 1e-12 { [h[0] / h[3], h[1] / h[3], h[2] / h[3]] } else { [h[0], h[1], h[2]] }
}

/// Curve-local point, first derivative and second derivative at `u` (rational quotient rule).
fn curve_derivatives(curve: &MayaNurbsCurve, u: f64) -> ([f64; 3], [f64; 3], [f64; 3]) {
    if curve.cvs.is_empty() || curve.knots.len() < 2 {
        return ([0.0; 3], [0.0; 3], [0.0; 3]);
    }
    let deg = curve.degree;
    let full_k = full_knots(deg, &curve.knots);
    let h0 = homogeneous_cvs(curve);
    if full_k.len() < h0.len() + deg + 1 {
        return (curve.cvs[0], [0.0; 3], [0.0; 3]);
    }
    let h = deboor4(deg, &full_k, &h0, u);
    let w = if h[3].abs() > 1e-12 { h[3] } else { 1.0 };
    let c = [h[0] / w, h[1] / w, h[2] / w];
    if deg == 0 {
        return (c, [0.0; 3], [0.0; 3]);
    }
    let (d1, k1, c1) = derivative_net(deg, &full_k, &h0);
    let hd1 = deboor4(d1, &k1, &c1, u);
    let c1v = [(hd1[0] - hd1[3] * c[0]) / w, (hd1[1] - hd1[3] * c[1]) / w, (hd1[2] - hd1[3] * c[2]) / w];
    if deg < 2 {
        return (c, c1v, [0.0; 3]);
    }
    let (d2, k2, c2) = derivative_net(d1, &k1, &c1);
    let hd2 = deboor4(d2, &k2, &c2, u);
    let c2v = [
        (hd2[0] - 2.0 * hd1[3] * c1v[0] - hd2[3] * c[0]) / w,
        (hd2[1] - 2.0 * hd1[3] * c1v[1] - hd2[3] * c[1]) / w,
        (hd2[2] - 2.0 * hd1[3] * c1v[2] - hd2[3] * c[2]) / w,
    ];
    (c, c1v, c2v)
}

/// Polyline arc length of a curve from its start knot up to parameter `u`.
fn curve_arc_len_to(curve: &MayaNurbsCurve, u: f64, segments: usize) -> f64 {
    let kmin = curve.knots[0];
    let kmax = *curve.knots.last().unwrap_or(&kmin);
    let uu = u.max(kmin).min(kmax);
    if uu <= kmin || segments == 0 {
        return 0.0;
    }
    let mut prev = curve_position(curve, kmin);
    let mut total = 0.0;
    for i in 1..=segments {
        let ui = kmin + (uu - kmin) * i as f64 / segments as f64;
        let p = curve_position(curve, ui);
        total += v_len(v_sub(p, prev));
        prev = p;
    }
    total
}

fn curve_arc_len(curve: &MayaNurbsCurve, segments: usize) -> f64 {
    let kmax = *curve.knots.last().unwrap_or(&curve.knots[0]);
    curve_arc_len_to(curve, kmax, segments)
}

/// Evaluate a Maya `animCurve*` keyframe curve at `t` (in scene frame units for time curves).
///
/// Supports constant/linear pre- and post-infinity (`pre`/`pst`), cycle (3) and cycleWithOffset (4),
/// linear, cycle and cycleWithOffset, stepped (5), step-next (17), fixed (1) with explicit `kix`/`kox`
/// slopes, flat (3), linear (2), spline (9), auto (18) and general Hermite tangent modes.
pub fn eval_anim_curve(c: &MayaAnimCurve, t: f64) -> f64 {
    let keys = &c.keys;
    let n = keys.len();
    if n == 0 {
        return 0.0;
    }
    let (t0, v0) = keys[0];
    let (t1, v1) = keys[n - 1];
    let mut has_off = false;
    let mut lin: Option<(f64, f64, f64, f64)> = None;
    let mut extra_off = 0.0f64;
    let mapped = if t < t0 {
        let pre = c.pre.unwrap_or(0);
        if pre == 1 && n > 1 {
            let (ta, va) = keys[0];
            let (tb, vb) = keys[1];
            lin = Some((ta, va, tb, vb));
            t
        } else if pre == 3 || pre == 4 {
            let span = t1 - t0;
            if span > 1e-9 {
                let k = ((t - t0) / span).floor();
                extra_off = if pre == 4 { k * (v1 - v0) } else { 0.0 };
                has_off = pre == 4;
                t - k * span
            } else {
                t0
            }
        } else {
            t0
        }
    } else if t > t1 {
        let pst = c.pst.unwrap_or(0);
        if pst == 1 && n > 1 {
            let (ta, va) = keys[n - 2];
            let (tb, vb) = keys[n - 1];
            lin = Some((ta, va, tb, vb));
            t
        } else if pst == 3 || pst == 4 {
            let span = t1 - t0;
            if span > 1e-9 {
                let k = ((t - t0) / span).floor();
                extra_off = if pst == 4 { k * (v1 - v0) } else { 0.0 };
                has_off = pst == 4;
                t - k * span
            } else {
                t1
            }
        } else {
            t1
        }
    } else {
        t
    };
    if let Some((ta, va, tb, vb)) = lin {
        if (tb - ta).abs() > 1e-12 {
            return va + (vb - va) * (t - ta) / (tb - ta);
        }
        return va;
    }
    let offset = if has_off { extra_off } else { 0.0 };
    if mapped <= t0 {
        return v0 + offset;
    }
    if mapped >= t1 {
        return v1 + offset;
    }
    let (mut lo, mut hi) = (0usize, n - 1);
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if keys[mid].0 <= mapped {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let (ta, va) = keys[lo];
    let (tb, vb) = keys[hi];
    let dt = tb - ta;
    if dt <= 1e-12 {
        return vb + offset;
    }
    let s = (mapped - ta) / dt;
    let dv = vb - va;
    let secant = dv / dt;
    let kit_of = |idx: usize| c.kit.get(&idx).copied().or(c.tan).unwrap_or(18);
    let kot_of = |idx: usize| c.kot.get(&idx).copied().or(c.tan).unwrap_or(18);
    let secant_prev = |idx: usize| -> Option<f64> {
        if idx == 0 {
            return None;
        }
        let (pa, pva) = keys[idx - 1];
        let (pb, pvb) = keys[idx];
        if pb > pa {
            Some((pvb - pva) / (pb - pa))
        } else {
            Some(0.0)
        }
    };
    let secant_next = |idx: usize| -> Option<f64> {
        if idx + 1 >= n {
            return None;
        }
        let (pa, pva) = keys[idx];
        let (pb, pvb) = keys[idx + 1];
        if pb > pa {
            Some((pvb - pva) / (pb - pa))
        } else {
            Some(0.0)
        }
    };
    let tangent_val = |idx: usize, is_out: bool, which_type: i32| -> f64 {
        if which_type == 1 {
            let kx = if is_out { c.kox.get(&idx) } else { c.kix.get(&idx) };
            let ky = if is_out { c.koy.get(&idx) } else { c.kiy.get(&idx) };
            if let (Some(kx), Some(ky)) = (kx, ky) {
                if kx.abs() > 1e-12 {
                    return (ky - keys[idx].1) / kx;
                }
            }
            return 0.0;
        }
        if which_type == 3 {
            return 0.0;
        }
        if which_type == 2 {
            if is_out {
                return secant_next(idx).unwrap_or(secant);
            }
            return secant_prev(idx).unwrap_or(secant);
        }
        if which_type == 5 || which_type == 17 {
            return 0.0;
        }
        if which_type == 9 {
            let sp = secant_prev(idx);
            let sn = secant_next(idx);
            if sp.is_none() {
                return sn.unwrap_or(0.0);
            }
            if sn.is_none() {
                return sp.unwrap_or(0.0);
            }
            if idx == 0 {
                return sp.unwrap_or(0.0);
            }
            if idx == n - 1 {
                return sn.unwrap_or(0.0);
            }
            let dt_prev = keys[idx].0 - keys[idx - 1].0;
            let dt_next = keys[idx + 1].0 - keys[idx].0;
            let (sp, sn) = (sp.unwrap_or(0.0), sn.unwrap_or(0.0));
            return (sp * dt_prev + sn * dt_next) / (dt_prev + dt_next);
        }
        if which_type == 18 {
            let (Some(sp), Some(sn)) = (secant_prev(idx), secant_next(idx)) else { return 0.0; };
            if sp * sn <= 0.0 || sp.abs() < 1e-12 || sn.abs() < 1e-12 {
                return 0.0;
            }
            let dt_prev = keys[idx].0 - keys[idx - 1].0;
            let dt_next = keys[idx + 1].0 - keys[idx].0;
            let w1 = 2.0 * dt_next + dt_prev;
            let w2 = dt_next + 2.0 * dt_prev;
            let m = (w1 * sp + w2 * sn) / (w1 + w2);
            let cap = 3.0 * sp.abs().min(sn.abs()) * if sp > 0.0 { 1.0 } else { -1.0 };
            return m.min(cap);
        }
        let sp = secant_prev(idx);
        let sn = secant_next(idx);
        if sp.is_none() {
            return sn.unwrap_or(0.0);
        }
        if sn.is_none() {
            return sp.unwrap_or(0.0);
        }
        (sp.unwrap_or(0.0) + sn.unwrap_or(0.0)) * 0.5
    };

    let to_type = kot_of(lo);
    let ti_type = kit_of(hi);
    if kit_of(hi) == 17 || to_type == 17 {
        return vb + offset;
    }
    if to_type == 5 {
        return va + offset;
    }
    if to_type == 2 {
        return va + s * dv + offset;
    }
    let mut m0 = tangent_val(lo, true, to_type);
    let mut m1 = tangent_val(hi, false, ti_type);
    if (to_type == 10 || ti_type == 10) && dv.abs() < 0.05 {
        m0 = secant;
        m1 = secant;
    }
    let h00 = 2.0 * s * s * s - 3.0 * s * s + 1.0;
    let h10 = s * s * s - 2.0 * s * s + s;
    let h01 = -2.0 * s * s * s + 3.0 * s * s;
    let h11 = s * s * s - s * s;
    h00 * va + h10 * dt * m0 + h01 * vb + h11 * dt * m1 + offset
}

/// World-space evaluated pose sample for a list of requested nodes at one frame time.
#[derive(Debug, Clone, PartialEq)]
pub struct MayaAnimFrameSample {
    /// Evaluated frame time in scene frame units (`currentUnit -t`).
    pub frame: f64,
    /// Column-vector world rotation matrices (`m[row][col]`, translation column zero) in requested node order.
    pub world_rotations: Vec<[[f64; 4]; 4]>,
    /// World positions in scene linear units (for example centimetres) in requested node order.
    pub world_positions: Vec<[f64; 3]>,
}

/// Diagnostics collected during one frame evaluation: cycles and unimplemented node/attribute evaluations.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MayaAnimDiagnostics {
    /// Node names involved in detected dependency cycles (sorted, deduplicated).
    pub cycles: Vec<String>,
    /// Unevaluated node kinds or attributes formatted as `kind:nodeName.attr` (sorted, deduplicated).
    pub unsupported: Vec<String>,
}

/// Neutral evaluator for source Maya `animCurve` channels, utility nodes, constraints and NURBS point queries.
///
/// Constructed once per [`MayaDocument`] and reusable across frames. Frame evaluation runs on a
/// dedicated scoped thread with a large stack so deep rig DAGs do not exhaust host stacks (for example
/// on an N-API main thread). Unsupported kinds/attributes and dependency cycles are reported per frame
/// in [`MayaAnimDiagnostics`] and yield `0.0` / identity locally rather than panicking.
pub struct MayaAnimEvaluator<'a> {
    doc: &'a MayaDocument,
    slot_of_index: HashMap<i64, usize>,
    parent: Vec<Option<usize>>,
    by_name: HashMap<&'a str, usize>,
    inputs: HashMap<(usize, String), Vec<(usize, String)>>,
    input_key_order: Vec<(usize, String)>,
    attr_values: Vec<HashMap<String, Vec<f64>>>,
    curves: HashMap<usize, &'a MayaAnimCurve>,
    nurbs: HashMap<usize, &'a MayaNurbsCurve>,
    pc_slots: HashMap<usize, Vec<usize>>,
    cn_of: HashMap<usize, usize>,
    fps: f64,
}

impl<'a> MayaAnimEvaluator<'a> {
    /// Build lookup indices for curves, links, numeric attributes, parent DAG links and constraint slots.
    pub fn new(doc: &'a MayaDocument) -> Self {
        let n = doc.nodes.len();
        let mut slot_of_index = HashMap::with_capacity(n);
        let mut by_full: HashMap<String, usize> = HashMap::with_capacity(n);
        let mut by_name = HashMap::with_capacity(n);
        for (i, node) in doc.nodes.iter().enumerate() {
            slot_of_index.entry(node.index).or_insert(i);
            let full = match &node.parent {
                Some(p) if !p.is_empty() => format!("{p}|{}", node.name),
                _ => format!("|{}", node.name),
            };
            by_full.entry(full).or_insert(i);
        }
        for (i, node) in doc.nodes.iter().enumerate() {
            by_name.entry(node.name.as_str()).or_insert(i);
        }
        let mut parent = vec![None; n];
        for (i, node) in doc.nodes.iter().enumerate() {
            if let Some(p) = &node.parent {
                if let Some(&idx) = by_full.get(p.as_str()) {
                    parent[i] = Some(idx);
                }
            }
        }
        let mut inputs: HashMap<(usize, String), Vec<(usize, String)>> = HashMap::new();
        let mut input_key_order = Vec::new();
        for l in &doc.attr_links {
            let (Some(&dst), Some(&src)) = (slot_of_index.get(&l.dst), slot_of_index.get(&l.src)) else {
                continue;
            };
            let key = (dst, normalize_attr(&l.dst_attr));
            if !inputs.contains_key(&key) {
                input_key_order.push(key.clone());
            }
            inputs.entry(key).or_default().push((src, normalize_attr(&l.src_attr)));
        }
        let mut attr_values: Vec<HashMap<String, Vec<f64>>> = vec![HashMap::new(); n];
        for (i, node) in doc.nodes.iter().enumerate() {
            for (k, v) in &node.attr_values {
                let nk = normalize_attr(k);
                attr_values[i].entry(nk).or_insert_with(|| v.clone());
            }
        }
        let mut curves = HashMap::new();
        for c in &doc.anim_curves {
            if let Some(&slot) = slot_of_index.get(&c.node) {
                curves.entry(slot).or_insert(c);
            }
        }
        let mut nurbs = HashMap::new();
        for (i, node) in doc.nodes.iter().enumerate() {
            if let Some(c) = &node.nurbs_curve {
                nurbs.insert(i, c);
            }
        }
        let mut pc_slot_sets: HashMap<usize, Vec<usize>> = HashMap::new();
        for ((dst, da), _) in &inputs {
            if let Some(rest) = da.strip_prefix("tg[") {
                if let Some(end) = rest.find(']') {
                    if let Ok(slot) = rest[..end].parse::<usize>() {
                        pc_slot_sets.entry(*dst).or_default().push(slot);
                    }
                }
            }
        }
        let mut pc_slots = HashMap::new();
        for (k, mut v) in pc_slot_sets {
            v.sort_unstable();
            v.dedup();
            pc_slots.insert(k, v);
        }

        // Match constraint -> constrained node resolution from link order.
        let mut cn_of: HashMap<usize, usize> = HashMap::new();
        for key in &input_key_order {
            let (dst, da) = (key.0, &key.1);
            if da == "rx" {
                if let Some(Some(&(src0, _))) = inputs.get(key).map(|vals| vals.first()) {
                    if matches!(doc.nodes[src0].kind.as_str(), "parentConstraint" | "orientConstraint") {
                        cn_of.entry(src0).or_insert(dst);
                    }
                }
            }
        }
        for pc in 0..n {
            if !is_constraint_kind(&doc.nodes[pc].kind) || cn_of.contains_key(&pc) {
                continue;
            }
            let cro_key = (pc, "cro".to_owned());
            if let Some(vals) = inputs.get(&cro_key).filter(|v| !v.is_empty()) {
                cn_of.insert(pc, vals[0].0);
                continue;
            }
            for key in &input_key_order {
                if let Some(vals) = inputs.get(key) {
                    if !vals.is_empty() && vals[0].0 == pc && (key.1 == "rx" || key.1 == "tx") {
                        cn_of.insert(pc, key.0);
                        break;
                    }
                }
            }
        }

        let fps = if doc.frames_per_second.is_finite() && doc.frames_per_second > 0.0 {
            doc.frames_per_second
        } else {
            24.0
        };
        Self { doc, slot_of_index, parent, by_name, inputs, input_key_order, attr_values, curves, nurbs, pc_slots, cn_of, fps }
    }

    /// Scene frame rate from `currentUnit -t` (default `24.0` when missing).
    pub fn frames_per_second(&self) -> f64 {
        self.fps
    }

    /// Resolve a scene node by its plain node name (first match in file order).
    pub fn node_index_by_name(&self, name: &str) -> Option<i64> {
        self.by_name.get(name).map(|&i| self.doc.nodes[i].index)
    }

    /// Kind string of a scene node identified by its `MayaNode.index`.
    pub fn node_kind(&self, node: i64) -> Option<&'a str> {
        self.slot_of_index.get(&node).map(|&i| self.doc.nodes[i].kind.as_str())
    }

    /// Evaluate requested node indices at scene frame `frame` (same unit as curve key times).
    ///
    /// Returned vectors are in the same order and length as `nodes`. Unknown node indices return
    /// identity rotation and zero position at their entry.
    pub fn evaluate_frame(&self, frame: f64, nodes: &[i64]) -> (MayaAnimFrameSample, MayaAnimDiagnostics) {
        let slots: Vec<Option<usize>> = nodes.iter().map(|n| self.slot_of_index.get(n).copied()).collect();
        let run = |s: &[Option<usize>]| {
            let mut ctx = FrameCtx::new(self, frame);
            let mut rots = Vec::with_capacity(s.len());
            let mut poss = Vec::with_capacity(s.len());
            for &slot in s {
                match slot {
                    Some(u) => {
                        rots.push(ctx.world_rot(Some(u)));
                        poss.push(ctx.world_pos(Some(u)));
                    }
                    None => {
                        rots.push(ident());
                        poss.push([0.0, 0.0, 0.0]);
                    }
                }
            }
            (MayaAnimFrameSample { frame, world_rotations: rots, world_positions: poss }, ctx.finish_diag())
        };
        let fallback = || {
            let mut ctx = FrameCtx::new(self, frame);
            let mut rots = Vec::with_capacity(slots.len());
            let mut poss = Vec::with_capacity(slots.len());
            for &slot in &slots {
                match slot {
                    Some(u) => {
                        rots.push(ctx.world_rot(Some(u)));
                        poss.push(ctx.world_pos(Some(u)));
                    }
                    None => {
                        rots.push(ident());
                        poss.push([0.0, 0.0, 0.0]);
                    }
                }
            }
            (MayaAnimFrameSample { frame, world_rotations: rots, world_positions: poss }, ctx.finish_diag())
        };
        std::thread::scope(|s| {
            match std::thread::Builder::new().stack_size(32 * 1024 * 1024).spawn_scoped(s, || run(&slots)) {
                Ok(handle) => handle.join().unwrap_or_else(|_| fallback()),
                Err(_) => fallback(),
            }
        })
    }
}

struct FrameCtx<'a, 'd> {
    ev: &'a MayaAnimEvaluator<'d>,
    t: f64,
    world_rot_cache: HashMap<usize, Mat4>,
    local_rot_cache: HashMap<usize, Mat4>,
    scalar_cache: HashMap<(usize, String, Option<usize>), f64>,
    channel_cache: HashMap<(usize, String), f64>,
    tchannel_cache: HashMap<(usize, usize), f64>,
    pos_cache: HashMap<usize, [f64; 3]>,
    aim_cache: HashMap<usize, (Mat4, Mat4)>,
    active_world: HashSet<usize>,
    active_local: HashSet<usize>,
    active_scalar: HashSet<(usize, String, Option<usize>)>,
    active_pos: HashSet<usize>,
    active_aim: HashSet<usize>,
    cycles: HashSet<String>,
    unsupported: HashSet<String>,
}

impl<'a, 'd> FrameCtx<'a, 'd> {
    fn new(ev: &'a MayaAnimEvaluator<'d>, t: f64) -> Self {
        Self {
            ev,
            t,
            world_rot_cache: HashMap::new(),
            local_rot_cache: HashMap::new(),
            scalar_cache: HashMap::new(),
            channel_cache: HashMap::new(),
            tchannel_cache: HashMap::new(),
            pos_cache: HashMap::new(),
            aim_cache: HashMap::new(),
            active_world: HashSet::new(),
            active_local: HashSet::new(),
            active_scalar: HashSet::new(),
            active_pos: HashSet::new(),
            active_aim: HashSet::new(),
            cycles: HashSet::new(),
            unsupported: HashSet::new(),
        }
    }

    fn finish_diag(self) -> MayaAnimDiagnostics {
        let mut cycles: Vec<String> = self.cycles.into_iter().collect();
        let mut unsupported: Vec<String> = self.unsupported.into_iter().collect();
        cycles.sort();
        unsupported.sort();
        MayaAnimDiagnostics { cycles, unsupported }
    }

    fn mark_cycle(&mut self, node: usize) {
        self.cycles.insert(self.ev.doc.nodes[node].name.clone());
    }

    fn mark_unsupported(&mut self, node: usize, attr: &str) {
        let n = &self.ev.doc.nodes[node];
        self.unsupported.insert(format!("{}:{}.{}", n.kind, n.name, attr));
    }

    fn links(&self, node: usize, attr: &str) -> &[(usize, String)] {
        self.ev.inputs.get(&(node, attr.to_owned())).map(Vec::as_slice).unwrap_or(&[])
    }

    fn av(&self, node: usize, key: &str) -> Option<&[f64]> {
        self.ev.attr_values[node].get(key).map(Vec::as_slice)
    }

    fn av_first(&self, node: usize, key: &str, default: f64) -> f64 {
        self.av(node, key).and_then(|v| v.first().copied()).unwrap_or(default)
    }

    fn eval_src0(&mut self, srcs: &[(usize, String)], comp: Option<usize>) -> f64 {
        if let Some(&(s, ref sa)) = srcs.first() {
            self.eval_scalar(s, sa, comp)
        } else {
            0.0
        }
    }

    fn world_rot(&mut self, node: Option<usize>) -> Mat4 {
        let Some(node) = node else { return ident(); };
        if let Some(&m) = self.world_rot_cache.get(&node) {
            return m;
        }
        if self.active_world.contains(&node) {
            self.mark_cycle(node);
            return ident();
        }
        self.active_world.insert(node);
        let p = self.ev.parent[node];
        let rp = self.world_rot(p);
        let lr = self.local_rot_matrix(node);
        let r = mm(&rp, &lr);
        self.active_world.remove(&node);
        self.world_rot_cache.insert(node, r);
        r
    }

    fn local_ro(&mut self, node: usize) -> i32 {
        let srcs = self.links(node, "ro").to_vec();
        if !srcs.is_empty() {
            return self.eval_src0(&srcs, None).round() as i32;
        }
        self.av_first(node, "ro", 0.0).round() as i32
    }

    fn pc_cro(&mut self, pc: usize) -> i32 {
        let srcs = self.links(pc, "cro").to_vec();
        if !srcs.is_empty() {
            return self.eval_src0(&srcs, None).round() as i32;
        }
        self.av_first(pc, "cro", 0.0).round() as i32
    }

    fn channel(&mut self, node: usize, ch: &str, default: f64) -> f64 {
        if let Some(&v) = self.channel_cache.get(&(node, ch.to_owned())) {
            return v;
        }
        let (comp_idx, comp_parent) = match ch {
            "rx" => (0, "r"),
            "ry" => (1, "r"),
            "rz" => (2, "r"),
            "jox" => (0, "jo"),
            "joy" => (1, "jo"),
            "joz" => (2, "jo"),
            _ => (0, "r"),
        };
        let mut srcs = self.links(node, ch).to_vec();
        let mut matched_comp = false;
        if srcs.is_empty() {
            srcs = self.links(node, comp_parent).to_vec();
            matched_comp = !srcs.is_empty();
        }
        let v = if !srcs.is_empty() {
            let (s, ref sa) = srcs[0];
            let sk = self.ev.doc.nodes[s].kind.as_str();
            if sk.starts_with("animCurve") {
                if let Some(c) = self.ev.curves.get(&s).copied().filter(|c| !c.keys.is_empty()) {
                    eval_anim_curve(c, self.t)
                } else {
                    default
                }
            } else {
                let san = normalize_attr(sa);
                let use_comp = if san == "r" || san == "jo" || (san == "cr" && matched_comp) { Some(comp_idx) } else { None };
                self.eval_scalar(s, &san, use_comp)
            }
        } else if let Some(av) = self.av(node, ch) {
            av.first().copied().unwrap_or(default)
        } else if let Some(av) = self.av(node, comp_parent) {
            av.get(comp_idx).copied().unwrap_or(default)
        } else {
            default
        };
        let v = if v.is_finite() { v } else { 0.0 };
        self.channel_cache.insert((node, ch.to_owned()), v);
        v
    }

    fn t_channel(&mut self, node: usize, ci: usize) -> f64 {
        if let Some(&v) = self.tchannel_cache.get(&(node, ci)) {
            return v;
        }
        let ch = ["tx", "ty", "tz"][ci.min(2)];
        let mut srcs = self.links(node, ch).to_vec();
        if srcs.is_empty() {
            srcs = self.links(node, "t").to_vec();
        }
        let v = if !srcs.is_empty() {
            let (s, ref sa) = srcs[0];
            let sk = self.ev.doc.nodes[s].kind.as_str();
            if sk.starts_with("animCurve") {
                if let Some(c) = self.ev.curves.get(&s).copied().filter(|c| !c.keys.is_empty()) {
                    eval_anim_curve(c, self.t)
                } else {
                    0.0
                }
            } else {
                let san = normalize_attr(sa);
                let use_comp = if matches!(san.as_str(), "t" | "ct" | "o" | "p" | "tt") { Some(ci) } else { None };
                self.eval_scalar(s, &san, use_comp)
            }
        } else if let Some(av) = self.av(node, ch) {
            av.first().copied().unwrap_or(0.0)
        } else if let Some(av) = self.av(node, "t") {
            av.get(ci).copied().unwrap_or(0.0)
        } else {
            0.0
        };
        self.tchannel_cache.insert((node, ci), v);
        v
    }

    fn local_t(&mut self, node: usize) -> [f64; 3] {
        [self.t_channel(node, 0), self.t_channel(node, 1), self.t_channel(node, 2)]
    }

    fn world_pos(&mut self, node: Option<usize>) -> [f64; 3] {
        let Some(node) = node else { return [0.0; 3]; };
        if let Some(&p) = self.pos_cache.get(&node) {
            return p;
        }
        if self.active_pos.contains(&node) {
            self.mark_cycle(node);
            return [0.0; 3];
        }
        self.active_pos.insert(node);
        let p = self.ev.parent[node];
        let pp = self.world_pos(p);
        let rp = self.world_rot(p);
        let tl = self.local_t(node);
        let out = v_add(pp, mv(&rp, tl));
        self.active_pos.remove(&node);
        self.pos_cache.insert(node, out);
        out
    }

    fn weight(&mut self, pc: usize, slot: usize) -> f64 {
        let wattr = format!("w{slot}");
        let srcs = self.links(pc, &wattr).to_vec();
        if !srcs.is_empty() {
            return self.eval_src0(&srcs, None);
        }
        self.av_first(pc, &wattr, 1.0)
    }

    fn target_vec(&mut self, pc: usize, slot: usize, base: &str, default: [f64; 3]) -> [f64; 3] {
        let mut out = [0.0; 3];
        let comp_key = format!("tg[{slot}].{base}");
        let comp_srcs = self.links(pc, &comp_key).to_vec();
        for i in 0..3 {
            let es_key = format!("{comp_key}[{i}]");
            let es = self.links(pc, &es_key).to_vec();
            if !es.is_empty() {
                out[i] = self.eval_src0(&es, None);
            } else if !comp_srcs.is_empty() {
                let (s0, ref sa0) = comp_srcs[0];
                let san = normalize_attr(sa0);
                let c = if matches!(
                    san.as_str(),
                    "r" | "cr" | "tr" | "tor" | "tjo" | "t" | "tt" | "trt" | "tot" | "rp" | "trp"
                ) {
                    Some(i)
                } else {
                    None
                };
                out[i] = self.eval_scalar(s0, &san, c);
            } else if let Some(sv) = self.av(pc, &comp_key) {
                out[i] = sv.get(i).copied().unwrap_or(default[i]);
            } else {
                out[i] = default[i];
            }
        }
        out
    }

    fn pc_target_world_rot(&mut self, pc: usize, slot: usize) -> Mat4 {
        let tr = self.target_vec(pc, slot, "tr", [0.0; 3]);
        let tro_srcs = self.links(pc, &format!("tg[{slot}].tro")).to_vec();
        let tro = if !tro_srcs.is_empty() {
            self.eval_src0(&tro_srcs, None).round() as i32
        } else {
            self.av_first(pc, &format!("tg[{slot}].tro"), 0.0).round() as i32
        };
        let tjo = self.target_vec(pc, slot, "tjo", [0.0; 3]);
        let tpm_srcs = self.links(pc, &format!("tg[{slot}].tpm")).to_vec();
        let t_node = tpm_srcs.first().map(|x| x.0);
        let r_parent_w = self.world_rot(t_node.and_then(|tn| self.ev.parent[tn]));
        let mut r_w_t = mm(&mm(&r_parent_w, &euler_m(tr, tro)), &euler_m(tjo, tro));
        if self.ev.doc.nodes[pc].kind == "parentConstraint" {
            let tor = self.target_vec(pc, slot, "tor", [0.0; 3]);
            r_w_t = mm(&r_w_t, &euler_m(tor, tro));
        } else {
            let mut off = self.av(pc, "o").or_else(|| self.av(pc, "of")).or_else(|| self.av(pc, "offset")).map(|s| [s.first().copied().unwrap_or(0.0), s.get(1).copied().unwrap_or(0.0), s.get(2).copied().unwrap_or(0.0)]).unwrap_or([0.0; 3]);
            let mut off_srcs = self.links(pc, "o").to_vec();
            if off_srcs.is_empty() {
                off_srcs = self.links(pc, "of").to_vec();
            }
            if off_srcs.is_empty() {
                off_srcs = self.links(pc, "offset").to_vec();
            }
            if !off_srcs.is_empty() {
                let (s0, ref sa0) = off_srcs[0];
                let san = normalize_attr(sa0);
                for i in 0..3 {
                    off[i] = self.eval_scalar(s0, &san, Some(i));
                }
            }
            r_w_t = mm(&r_w_t, &euler_m(off, tro));
        }
        r_w_t
    }

    fn pc_world_rot(&mut self, pc: usize) -> Mat4 {
        let slots = self.ev.pc_slots.get(&pc).cloned().unwrap_or_default();
        if slots.is_empty() {
            return ident();
        }
        let mut qs = Vec::new();
        let mut ws = Vec::new();
        for s in slots {
            qs.push(quat_from_rot(&self.pc_target_world_rot(pc, s)));
            ws.push(self.weight(pc, s).max(0.0));
        }
        rot_from_quat(quat_avg(&qs, &ws))
    }

    fn constrained_local_total(&mut self, pc: usize) -> Mat4 {
        let cn = self.ev.cn_of.get(&pc).copied();
        let p_cn = cn.and_then(|c| self.ev.parent[c]);
        let r_p = self.world_rot(p_cn);
        mm(&inv_rot(&r_p), &self.pc_world_rot(pc))
    }

    fn local_rot_matrix(&mut self, node: usize) -> Mat4 {
        if let Some(&m) = self.local_rot_cache.get(&node) {
            return m;
        }
        if self.active_local.contains(&node) {
            self.mark_cycle(node);
            return ident();
        }
        self.active_local.insert(node);
        let mut out = None;
        let rx_s = self.links(node, "rx").to_vec();
        if !rx_s.is_empty() && rx_s[0].1 == "crx" && self.ev.doc.nodes[rx_s[0].0].kind == "aimConstraint" {
            let (_, r_loc_tot) = self.aim_world_rot(rx_s[0].0);
            out = Some(r_loc_tot);
        }
        if out.is_none() {
            let ry_s = self.links(node, "ry");
            let rz_s = self.links(node, "rz");
            if !rx_s.is_empty() && !ry_s.is_empty() && !rz_s.is_empty() {
                let sx: Vec<usize> = rx_s.iter().filter(|(_, sa)| sa == "crx").map(|x| x.0).collect();
                let sy: Vec<usize> = ry_s.iter().filter(|(_, sa)| sa == "cry").map(|x| x.0).collect();
                let sz: Vec<usize> = rz_s.iter().filter(|(_, sa)| sa == "crz").map(|x| x.0).collect();
                if !sx.is_empty() && !sy.is_empty() && !sz.is_empty() && sx[0] == sy[0] && sx[0] == sz[0] {
                    let pc = sx[0];
                    if matches!(self.ev.doc.nodes[pc].kind.as_str(), "parentConstraint" | "orientConstraint") {
                        out = Some(self.constrained_local_total(pc));
                    }
                }
            }
        }
        let r = out.unwrap_or_else(|| {
            let ro = self.local_ro(node);
            let jo = [self.channel(node, "jox", 0.0), self.channel(node, "joy", 0.0), self.channel(node, "joz", 0.0)];
            let rv = [self.channel(node, "rx", 0.0), self.channel(node, "ry", 0.0), self.channel(node, "rz", 0.0)];
            mm(&euler_m(rv, ro), &euler_m(jo, ro))
        });
        self.active_local.remove(&node);
        self.local_rot_cache.insert(node, r);
        r
    }

    fn target_point_w(&mut self, pc: usize, slot: usize) -> [f64; 3] {
        let tpm_srcs = self.links(pc, &format!("tg[{slot}].tpm")).to_vec();
        let t_node = tpm_srcs.first().map(|x| x.0);
        let tt = self.target_vec(pc, slot, "tt", [0.0; 3]);
        let trt = self.target_vec(pc, slot, "trt", [0.0; 3]);
        let off_local = v_add(tt, trt);
        let (pp, rp) = if let Some(tn) = t_node {
            let p = self.ev.parent[tn];
            (self.world_pos(p), self.world_rot(p))
        } else {
            ([0.0; 3], ident())
        };
        v_add(pp, mv(&rp, off_local))
    }

    fn constraint_target_pos_w(&mut self, pc: usize) -> [f64; 3] {
        let slots = self.ev.pc_slots.get(&pc).cloned().unwrap_or_default();
        let mut acc = [0.0; 3];
        let mut wsum = 0.0;
        for s in slots {
            let w = self.weight(pc, s).max(0.0);
            let p = self.target_point_w(pc, s);
            acc = v_add(acc, v_mul(p, w));
            wsum += w;
        }
        if wsum <= 1e-12 {
            let rst = self.av(pc, "rst").map(|r| [r.first().copied().unwrap_or(0.0), r.get(1).copied().unwrap_or(0.0), r.get(2).copied().unwrap_or(0.0)]).unwrap_or([0.0; 3]);
            return rst;
        }
        v_mul(acc, 1.0 / wsum)
    }

    fn point_ct(&mut self, pc: usize, ci: usize) -> f64 {
        let cn = self.ev.cn_of.get(&pc).copied();
        let mut pw = self.constraint_target_pos_w(pc);
        let mut off = [0.0; 3];
        let o_src = self.links(pc, "o").to_vec();
        for i in 0..3 {
            let es = self.links(pc, &format!("o[{i}]")).to_vec();
            if !es.is_empty() {
                off[i] = self.eval_src0(&es, None);
            } else if !o_src.is_empty() {
                let (s0, ref sa0) = o_src[0];
                let san = normalize_attr(sa0);
                off[i] = self.eval_scalar(s0, &san, Some(i));
            } else if let Some(ov) = self.av(pc, "o") {
                off[i] = ov.get(i).copied().unwrap_or(self.av_first(pc, ["ox", "oy", "oz"][i], 0.0));
            } else {
                off[i] = self.av_first(pc, ["ox", "oy", "oz"][i], 0.0);
            }
        }
        let cop = self.av_first(pc, "cop", 1.0);
        pw = v_add(pw, v_mul(off, cop));
        let Some(cn) = cn else { return pw[ci]; };
        let p_cn = self.ev.parent[cn];
        let pp = self.world_pos(p_cn);
        let rp = self.world_rot(p_cn);
        let loc = mv(&inv_rot(&rp), v_sub(pw, pp));
        loc[ci]
    }

    fn parent_ct(&mut self, pc: usize, ci: usize) -> f64 {
        let slots = self.ev.pc_slots.get(&pc).cloned().unwrap_or_default();
        let cn = self.ev.cn_of.get(&pc).copied();
        let mut acc = [0.0; 3];
        let mut wsum = 0.0;
        for s in slots {
            let w = self.weight(pc, s).max(0.0);
            let tpm_srcs = self.links(pc, &format!("tg[{s}].tpm")).to_vec();
            let t_node = tpm_srcs.first().map(|x| x.0);
            let tt = self.target_vec(pc, s, "tt", [0.0; 3]);
            let trt = self.target_vec(pc, s, "trt", [0.0; 3]);
            let tot = self.target_vec(pc, s, "tot", [0.0; 3]);
            let (pp, rp) = if let Some(tn) = t_node {
                let p = self.ev.parent[tn];
                (self.world_pos(p), self.world_rot(p))
            } else {
                ([0.0; 3], ident())
            };
            let pw_t = v_add(pp, mv(&rp, v_add(tt, trt)));
            let rw_t = self.pc_target_world_rot(pc, s);
            let p_s = v_add(pw_t, mv(&rw_t, tot));
            acc = v_add(acc, v_mul(p_s, w));
            wsum += w;
        }
        if wsum <= 1e-12 {
            let rst = self.av(pc, "rst").map(|r| r.get(ci).copied().unwrap_or(0.0)).unwrap_or(0.0);
            return rst;
        }
        let pw = v_mul(acc, 1.0 / wsum);
        let Some(cn) = cn else { return pw[ci]; };
        let p_cn = self.ev.parent[cn];
        let pp = self.world_pos(p_cn);
        let rp = self.world_rot(p_cn);
        let loc = mv(&inv_rot(&rp), v_sub(pw, pp));
        loc[ci]
    }

    fn vec_param(&mut self, pc: usize, base: &str, short_c: [&str; 3], default: [f64; 3]) -> [f64; 3] {
        let mut out = [0.0; 3];
        let comp_src = self.links(pc, base).to_vec();
        for i in 0..3 {
            let mut es = self.links(pc, short_c[i]).to_vec();
            if es.is_empty() {
                es = self.links(pc, &format!("{base}[{i}]")).to_vec();
            }
            if !es.is_empty() {
                out[i] = self.eval_src0(&es, None);
            } else if !comp_src.is_empty() {
                let (s0, ref sa0) = comp_src[0];
                let san = normalize_attr(sa0);
                out[i] = self.eval_scalar(s0, &san, Some(i));
            } else if let Some(bv) = self.av(pc, base).filter(|bv| bv.len() > i) {
                out[i] = bv[i];
            } else {
                out[i] = self.av_first(pc, short_c[i], default[i]);
            }
        }
        out
    }

    fn aim_world_rot(&mut self, pc: usize) -> (Mat4, Mat4) {
        if let Some(&m) = self.aim_cache.get(&pc) {
            return m;
        }
        if self.active_aim.contains(&pc) {
            self.mark_cycle(pc);
            return (ident(), ident());
        }
        self.active_aim.insert(pc);
        let cn = self.ev.cn_of.get(&pc).copied();
        let p_cn = self.world_pos(cn);
        let slots = self.ev.pc_slots.get(&pc).cloned().unwrap_or_default();
        let mut acc = [0.0; 3];
        let mut wsum = 0.0;
        for s in slots {
            let tw_src = self.links(pc, &format!("tg[{s}].tw")).to_vec();
            let w = if !tw_src.is_empty() {
                self.eval_src0(&tw_src, None).max(0.0)
            } else {
                self.weight(pc, s).max(0.0)
            };
            let p = self.target_point_w(pc, s);
            acc = v_add(acc, v_mul(p, w));
            wsum += w;
        }
        let p_tgt = if wsum > 1e-12 { v_mul(acc, 1.0 / wsum) } else { p_cn };
        let d = v_sub(p_tgt, p_cn);
        let e1_w = if v_len(d) > 1e-9 { v_norm(d) } else { [1.0, 0.0, 0.0] };
        let a_loc = self.vec_param(pc, "a", ["ax", "ay", "az"], [1.0, 0.0, 0.0]);
        let u_loc = self.vec_param(pc, "u", ["ux", "uy", "uz"], [0.0, 1.0, 0.0]);
        let wu = self.vec_param(pc, "wu", ["wux", "wuy", "wuz"], [0.0, 1.0, 0.0]);
        let wut = self.av_first(pc, "wut", 3.0).round() as i32;
        let up_w = if wut == 3 {
            wu
        } else if wut == 2 {
            let wum_src = self.links(pc, "wum").to_vec();
            let rw_up = if !wum_src.is_empty() { self.world_rot(Some(wum_src[0].0)) } else { ident() };
            // Maya transforms worldUpVector in worldUpObject space via row-vector plug math (v * M),
            // which corresponds to multiplying by M^T in column-vector math.
            mv(&inv_rot(&rw_up), wu)
        } else if wut == 0 {
            [0.0, 1.0, 0.0]
        } else if v_len(wu) > 1e-9 {
            wu
        } else {
            [0.0, 1.0, 0.0]
        };

        let e1_s = v_norm(a_loc);
        let u_s_perp = v_sub(u_loc, v_mul(e1_s, v_dot(u_loc, e1_s)));
        let e2_s = if v_len(u_s_perp) > 1e-9 { v_norm(u_s_perp) } else { [0.0, 1.0, 0.0] };
        let e3_s = v_cross(e1_s, e2_s);

        let mut up_w_perp = v_sub(up_w, v_mul(e1_w, v_dot(up_w, e1_w)));
        if v_len(up_w_perp) < 1e-8 {
            up_w_perp = v_sub(u_loc, v_mul(e1_w, v_dot(u_loc, e1_w)));
        }
        if v_len(up_w_perp) < 1e-8 {
            let cands = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
            let best = cands.into_iter().min_by(|a, b| v_dot(*a, e1_w).abs().partial_cmp(&v_dot(*b, e1_w).abs()).unwrap_or(std::cmp::Ordering::Equal)).unwrap_or([1.0, 0.0, 0.0]);
            up_w_perp = v_sub(best, v_mul(e1_w, v_dot(best, e1_w)));
        }
        let e2_w = v_norm(up_w_perp);
        let e3_w = v_cross(e1_w, e2_w);

        let bs = cols_to_m(e1_s, e2_s, e3_s);
        let bw = cols_to_m(e1_w, e2_w, e3_w);
        let w_base = mm(&bw, &inv_rot(&bs));

        let o_loc = self.vec_param(pc, "o", ["ox", "oy", "oz"], [0.0; 3]);
        let ro = self.pc_cro(pc);
        let uooc = self.av_first(pc, "uooc", 0.0).round() as i32;
        let w = if uooc != 0 { w_base } else { mm(&w_base, &euler_m(o_loc, ro)) };

        let p_cn_p = cn.and_then(|c| self.ev.parent[c]);
        let rp_cn = self.world_rot(p_cn_p);
        let r_local_tot = mm(&inv_rot(&rp_cn), &w);
        self.active_aim.remove(&pc);
        self.aim_cache.insert(pc, (w, r_local_tot));
        (w, r_local_tot)
    }

    fn distance_point(&mut self, node: usize, mat_key: &str, short_base: &str, long_base: &str) -> [f64; 3] {
        if !mat_key.is_empty() {
            let msrcs = self.links(node, mat_key).to_vec();
            if let Some(&(s0, _)) = msrcs.first() {
                if matches!(self.ev.doc.nodes[s0].kind.as_str(), "transform" | "joint") {
                    return self.world_pos(Some(s0));
                }
            }
        }
        let mut out = [0.0; 3];
        for ci in 0..3 {
            let suf = ["x", "y", "z"][ci];
            let keys = [format!("{short_base}{suf}"), format!("{short_base}[{ci}]"), format!("{short_base}.{suf}")];
            let kref: Vec<&str> = keys.iter().map(|s| s.as_str()).collect();
            out[ci] = self.in_scalar(node, &kref, 0.0, ci, Some(short_base));
        }
        // Compound vector link directly on the plug (e.g. `ep` <- `t` or `w`).
        for key in [short_base, long_base] {
            let srcs = self.links(node, key).to_vec();
            if let Some(&(s0, ref sa0)) = srcs.first() {
                let sa = normalize_attr(sa0);
                match sa.as_str() {
                    "w" | "wm" => return self.world_pos(Some(s0)),
                    "t" => {
                        if matches!(self.ev.doc.nodes[s0].kind.as_str(), "transform" | "joint") {
                            return self.local_t(s0);
                        }
                    }
                    _ => {}
                }
            }
        }
        out
    }

    fn in_scalar(&mut self, node: usize, keys: &[&str], default: f64, comp_idx_fallback: usize, attr_prefix: Option<&str>) -> f64 {
        for k in keys {
            let srcs = self.links(node, k).to_vec();
            if !srcs.is_empty() {
                return self.eval_src0(&srcs, None);
            }
        }
        for k in keys {
            if let Some(av) = self.av(node, k) {
                if av.is_empty() {
                    continue;
                }
                if attr_prefix == Some(*k) && comp_idx_fallback < av.len() {
                    return av[comp_idx_fallback];
                }
                return av[0];
            }
        }
        if let Some(ap) = attr_prefix {
            if let Some(av) = self.av(node, ap) {
                if comp_idx_fallback < av.len() {
                    return av[comp_idx_fallback];
                }
            }
        }
        default
    }

    fn indexed_in(&mut self, node: usize, prefix: &str, idx: usize, default: f64) -> f64 {
        let k = format!("{prefix}[{idx}]");
        let srcs = self.links(node, &k).to_vec();
        if !srcs.is_empty() {
            return self.eval_src0(&srcs, None);
        }
        let comp_srcs = self.links(node, prefix).to_vec();
        if !comp_srcs.is_empty() {
            let (s0, ref sa0) = comp_srcs[0];
            let san = normalize_attr(sa0);
            return self.eval_scalar(s0, &san, Some(idx));
        }
        if let Some(av) = self.av(node, &k).filter(|v| !v.is_empty()) {
            return av[0];
        }
        if let Some(av) = self.av(node, prefix).filter(|v| idx < v.len()) {
            return av[idx];
        }
        default
    }

    fn eval_scalar(&mut self, node: usize, attr: &str, comp: Option<usize>) -> f64 {
        let key = (node, attr.to_owned(), comp);
        if let Some(&v) = self.scalar_cache.get(&key) {
            return v;
        }
        if self.active_scalar.contains(&key) {
            self.mark_cycle(node);
            return 0.0;
        }
        self.active_scalar.insert(key.clone());
        let v = self.compute_scalar(node, attr, comp);
        self.active_scalar.remove(&key);
        let v = if v.is_finite() { v } else { 0.0 };
        self.scalar_cache.insert(key, v);
        v
    }

    fn compute_scalar(&mut self, node: usize, attr: &str, comp: Option<usize>) -> f64 {
        // Indexed array outputs (`curveInfo.cp[2]`, `kn[0]`, `wt[1]`) address one entry of an
        // array plug; reuse the component slot as the array index.
        if let Some(open) = attr.rfind('[') {
            if attr.ends_with(']') {
                if let Ok(idx) = attr[open + 1..attr.len() - 1].parse::<usize>() {
                    let base = &attr[..open];
                    return self.eval_scalar(node, base, comp.or(Some(idx)));
                }
            }
        }
        let kind = self.ev.doc.nodes[node].kind.as_str();
        if matches!(kind, "transform" | "joint") {
            if matches!(attr, "rx" | "ry" | "rz" | "jox" | "joy" | "joz") {
                return self.channel(node, attr, 0.0);
            }
            if attr == "r" || attr == "cr" {
                let vals = [self.channel(node, "rx", 0.0), self.channel(node, "ry", 0.0), self.channel(node, "rz", 0.0)];
                return vals[comp.unwrap_or(0).min(2)];
            }
            if attr == "jo" {
                let vals = [self.channel(node, "jox", 0.0), self.channel(node, "joy", 0.0), self.channel(node, "joz", 0.0)];
                return vals[comp.unwrap_or(0).min(2)];
            }
            if matches!(attr, "tx" | "ty" | "tz") {
                return self.t_channel(node, match attr { "tx" => 0, "ty" => 1, _ => 2 });
            }
            if attr == "t" {
                let vals = self.local_t(node);
                return vals[comp.unwrap_or(0).min(2)];
            }
            if attr == "ct" {
                let vals = [self.point_ct(node, 0), self.point_ct(node, 1), self.point_ct(node, 2)];
                return vals[comp.unwrap_or(0).min(2)];
            }
            let srcs = self.links(node, attr).to_vec();
            if !srcs.is_empty() {
                return self.eval_src0(&srcs, comp);
            }
            if let Some(av) = self.av(node, attr) {
                if !av.is_empty() {
                    let idx = comp.filter(|&c| c < av.len()).unwrap_or(0);
                    return av[idx];
                }
            }
            return 0.0;
        }
        if kind.starts_with("animCurve") {
            if let Some(c) = self.ev.curves.get(&node).copied().filter(|c| !c.keys.is_empty()) {
                if is_time_curve_kind(kind) {
                    return eval_anim_curve(c, self.t);
                }
                let iv = self.in_scalar(node, &["i"], 0.0, 0, None);
                return eval_anim_curve(c, iv);
            }
            return 0.0;
        }
        if kind == "unitConversion" {
            let iv = self.in_scalar(node, &["i"], 0.0, 0, None);
            let cf_srcs = self.links(node, "cf").to_vec();
            let cf = if !cf_srcs.is_empty() { self.eval_src0(&cf_srcs, None) } else { self.av_first(node, "cf", 1.0) };
            return iv * cf;
        }
        if kind == "multiplyDivide" {
            let op = self.av_first(node, "op", 1.0).round() as i32;
            let ci = comp.unwrap_or_else(|| match attr { "oy" => 1, "oz" => 2, _ => 0 });
            let suf = ["x", "y", "z"][ci.min(2)];
            let v1 = self.in_scalar(node, &[&format!("i1[{ci}]"), &format!("i1{suf}")], 0.0, ci, Some("i1"));
            let v2 = self.in_scalar(node, &[&format!("i2[{ci}]"), &format!("i2{suf}")], 1.0, ci, Some("i2"));
            return match op {
                0 => v1,
                2 => if v2.abs() > 1e-12 { v1 / v2 } else { 0.0 },
                3 => v1.powf(v2),
                _ => v1 * v2,
            };
        }
        if kind == "plusMinusAverage" {
            let op = self.av_first(node, "op", 1.0).round() as i32;
            let idxs = self.indexed_keys(node, "i1");
            let vals: Vec<f64> = idxs.iter().map(|&i| self.indexed_in(node, "i1", i, 0.0)).collect();
            if vals.is_empty() {
                return 0.0;
            }
            return match op {
                2 => vals[1..].iter().fold(vals[0], |r, &x| r - x),
                3 => vals.iter().sum::<f64>() / vals.len() as f64,
                _ => vals.iter().sum(),
            };
        }
        if kind == "blendWeighted" {
            let idxs = self.indexed_keys(node, "i");
            let mut total = 0.0;
            for i in idxs {
                total += self.indexed_in(node, "i", i, 0.0) * self.indexed_in(node, "w", i, 1.0);
            }
            return total;
        }
        if kind == "blendTwoAttr" {
            let ab = self.in_scalar(node, &["ab"], 0.0, 0, None);
            let i0 = self.indexed_in(node, "i", 0, 0.0);
            let i1 = self.indexed_in(node, "i", 1, 0.0);
            return (1.0 - ab) * i0 + ab * i1;
        }
        if kind == "reverse" {
            let m = match attr {
                "ox" => "ix",
                "oy" => "iy",
                "oz" => "iz",
                "o" => ["ix", "iy", "iz"][comp.unwrap_or(0).min(2)],
                _ => "ix",
            };
            return 1.0 - self.in_scalar(node, &[m], 0.0, 0, None);
        }
        if kind == "clamp" {
            let ci = comp.unwrap_or(0).min(2);
            let suf = ["r", "g", "b"][ci];
            let mn_d = self.av(node, "mn").and_then(|v| v.get(ci).copied()).unwrap_or(0.0);
            let mx_d = self.av(node, "mx").and_then(|v| v.get(ci).copied()).unwrap_or(1.0);
            let mn = self.in_scalar(node, &[&format!("mn{suf}"), "mn"], mn_d, 0, None);
            let mx = self.in_scalar(node, &[&format!("mx{suf}"), "mx"], mx_d, 0, None);
            let iv = self.in_scalar(node, &[&format!("ip{suf}"), "ip"], 0.0, 0, None);
            return mn.max(mx.min(iv));
        }
        if kind == "setRange" {
            let ci = comp.unwrap_or_else(|| match attr { "oy" => 1, "oz" => 2, _ => 0 }).min(2);
            let s = ["x", "y", "z"][ci];
            let cst = |ctx: &mut Self, k: &str, dflt: f64| -> f64 {
                ctx.av(node, k).and_then(|a| if a.is_empty() { None } else { a.get(ci).copied().or_else(|| a.first().copied()) }).unwrap_or(dflt)
            };
            let vd = cst(self, "v", 0.0);
            let nd = cst(self, "n", 0.0);
            let md = cst(self, "m", 1.0);
            let ond = cst(self, "on", 0.0);
            let omd = cst(self, "om", 1.0);
            let val = self.in_scalar(node, &[[ "vx", "vy", "vz" ][ci], "v"], vd, 0, None);
            let mn = self.in_scalar(node, &[&format!("n{s}"), "n"], nd, 0, None);
            let mx = self.in_scalar(node, &[&format!("m{s}"), "m"], md, 0, None);
            let on = self.in_scalar(node, &[&format!("on{s}"), "on"], ond, 0, None);
            let om = self.in_scalar(node, &[&format!("om{s}"), "om"], omd, 0, None);
            return if (om - on).abs() < 1e-12 { mn } else { mn + ((val - on) / (om - on)) * (mx - mn) };
        }
        if kind == "blendColors" {
            // Maya's `blendColors.blender` defaults to 0.5.
            let b = self.in_scalar(node, &["b"], 0.5, 0, None);
            let ci = comp.unwrap_or_else(|| match attr { "opg" => 1, "opb" => 2, _ => 0 }).min(2);
            let c1 = self.in_scalar(node, &[["c1r", "c1g", "c1b"][ci]], 0.0, 0, None);
            let c2 = self.in_scalar(node, &[["c2r", "c2g", "c2b"][ci]], 0.0, 0, None);
            return c1 * (1.0 - b) + c2 * b;
        }
        if kind == "distanceBetween" && (attr == "d" || attr == "distance") {
            let p1 = self.distance_point(node, "im1", "p1", "point1");
            let p2 = self.distance_point(node, "im2", "p2", "point2");
            return v_len(v_sub(p1, p2));
        }
        if kind == "distanceDimShape" && (attr == "dist" || attr == "distance") {
            let sp = self.distance_point(node, "", "sp", "startPoint");
            let ep = self.distance_point(node, "", "ep", "endPoint");
            return v_len(v_sub(ep, sp));
        }
        if kind == "pointOnCurveInfo" {
            let vec_component = |attr: &str| -> Option<usize> {
                match attr {
                    "px" | "nx" | "tx" | "cx" => Some(0),
                    "py" | "ny" | "ty" | "cy" => Some(1),
                    "pz" | "nz" | "tz" | "cz" => Some(2),
                    _ => None,
                }
            };
            let is_pos = matches!(attr, "p" | "px" | "py" | "pz" | "position");
            let is_tan = matches!(attr, "t" | "tangent" | "tx" | "ty" | "tz");
            let is_nor = matches!(attr, "n" | "normal" | "nx" | "ny" | "nz");
            let is_cen = matches!(attr, "c" | "curvatureCenter" | "cx" | "cy" | "cz");
            let is_cur = matches!(attr, "curvature" | "rc");
            let is_rad = matches!(attr, "curvatureRadius");
            let is_arc = attr == "al" || attr == "arcLength";
            let is_par = attr == "pr" || attr == "parameter";
            if is_pos || is_tan || is_nor || is_cen || is_cur || is_rad || is_arc || is_par {
                let ic = self.links(node, "ic").to_vec();
                let cidx = ic.first().map(|x| x.0);
                let prs = self.links(node, "pr").to_vec();
                let mut u = if !prs.is_empty() { self.eval_src0(&prs, None) } else { self.av_first(node, "pr", 0.0) };
                let tops = self.links(node, "top").to_vec();
                let top_v = if !tops.is_empty() { self.eval_src0(&tops, None) } else { self.av_first(node, "top", 0.0) };
                if let Some(curve) = cidx.and_then(|c| self.ev.nurbs.get(&c).copied()) {
                    if top_v > 0.5 {
                        u = curve.knots[0] + u * (curve.knots[curve.knots.len() - 1] - curve.knots[0]);
                    }
                    let uk = u.max(curve.knots[0]).min(*curve.knots.last().unwrap_or(&curve.knots[0]));
                    let (local_p, d1, d2) = curve_derivatives(curve, uk);
                    // `.cc` control vertices are curve-local: apply curve parent transform for worldSpace queries.
                    let shape_node = cidx.unwrap_or(node);
                    let parent_node = self.ev.parent[shape_node];
                    let wp = self.world_pos(parent_node);
                    let wr = self.world_rot(parent_node);
                    let pos = v_add(wp, mv(&wr, local_p));
                    let wd1 = mv(&wr, d1);
                    let wd2 = mv(&wr, d2);
                    let speed = v_len(wd1);
                    let unit_t = if speed > 1e-12 { v_mul(wd1, 1.0 / speed) } else { [0.0; 3] };
                    let bend = v_sub(wd2, v_mul(unit_t, v_dot(wd2, unit_t)));
                    let bend_len = v_len(bend);
                    let unit_n = if bend_len > 1e-12 { v_mul(bend, 1.0 / bend_len) } else { [0.0; 3] };
                    let kappa = if speed > 1e-12 { bend_len / (speed * speed) } else { 0.0 };
                    // Straight or inflection points have zero curvature; report a large finite radius like Maya.
                    let radius = if kappa > 1e-12 { 1.0 / kappa } else { 1.0e12 };
                    if is_cur {
                        return kappa;
                    }
                    if is_rad {
                        return radius;
                    }
                    if is_arc {
                        return curve_arc_len_to(curve, uk, 256);
                    }
                    if is_par {
                        return uk;
                    }
                    let (v3, ci) = if is_pos {
                        (pos, vec_component(attr).or(comp.map(|c| c.min(2))).unwrap_or(0))
                    } else if is_tan {
                        (unit_t, vec_component(attr).unwrap_or(0))
                    } else if is_nor {
                        (unit_n, vec_component(attr).unwrap_or(0))
                    } else {
                        (v_add(pos, v_mul(unit_n, radius)), vec_component(attr).unwrap_or(0))
                    };
                    return v3[ci.min(2)];
                }
                self.mark_unsupported(node, "ic");
                return 0.0;
            }
        }
        if kind == "curveInfo" {
            if matches!(attr, "al" | "arcLength") {
                let ic = self.links(node, "ic").to_vec();
                let cidx = ic.first().map(|x| x.0);
                if let Some(curve) = cidx.and_then(|c| self.ev.nurbs.get(&c).copied()) {
                    return curve_arc_len(curve, 512);
                }
                self.mark_unsupported(node, "ic");
                return 0.0;
            }
            if matches!(attr, "kn" | "knots" | "wt" | "weights" | "cp" | "controlPoints" | "xv" | "yv" | "zv" | "xValue" | "yValue" | "zValue") {
                let ic = self.links(node, "ic").to_vec();
                let cidx = ic.first().map(|x| x.0);
                if let Some(curve) = cidx.and_then(|c| self.ev.nurbs.get(&c).copied()) {
                    let idx = comp.unwrap_or(0);
                    if matches!(attr, "kn" | "knots") {
                        let fk = full_knots(curve.degree, &curve.knots);
                        return fk.get(idx).copied().unwrap_or(0.0);
                    }
                    if matches!(attr, "wt" | "weights") {
                        return curve.weights.get(idx).copied().unwrap_or(1.0);
                    }
                    // `controlPoints`/`xValue`/`yValue`/`zValue` are world-space control vertex values.
                    if let Some(local_p) = curve.cvs.get(idx) {
                        let shape_node = cidx.unwrap_or(node);
                        let parent_node = self.ev.parent[shape_node];
                        let wp = self.world_pos(parent_node);
                        let wr = self.world_rot(parent_node);
                        let world_p = v_add(wp, mv(&wr, *local_p));
                        let ci = match attr {
                            "xv" | "xValue" => 0,
                            "yv" | "yValue" => 1,
                            "zv" | "zValue" => 2,
                            // A double3 array entry coerced to scalar yields its x component.
                            _ => 0,
                        };
                        return world_p[ci];
                    }
                    return 0.0;
                }
                self.mark_unsupported(node, "ic");
                return 0.0;
            }
        }
        if matches!(kind, "pointConstraint" | "parentConstraint") && matches!(attr, "ctx" | "cty" | "ctz") {
            let ci = match attr { "ctx" => 0, "cty" => 1, _ => 2 };
            return if kind == "pointConstraint" { self.point_ct(node, ci) } else { self.parent_ct(node, ci) };
        }
        if kind == "aimConstraint" {
            if matches!(attr, "crx" | "cry" | "crz") {
                let cn = self.ev.cn_of.get(&node).copied();
                let (_, r_loc_tot) = self.aim_world_rot(node);
                let jo = if let Some(c) = cn { [self.channel(c, "jox", 0.0), self.channel(c, "joy", 0.0), self.channel(c, "joz", 0.0)] } else { [0.0; 3] };
                let ro = if let Some(c) = cn { self.local_ro(c) } else { self.pc_cro(node) };
                let r_cr = mm(&r_loc_tot, &inv_rot(&euler_m(jo, ro)));
                let mut vals = mat_to_euler(&r_cr, ro);
                if self.av_first(node, "uooc", 0.0).round() as i32 != 0 {
                    let off = self.vec_param(node, "o", ["ox", "oy", "oz"], [0.0; 3]);
                    for i in 0..3 {
                        vals[i] += off[i];
                    }
                }
                return vals[match attr { "crx" => 0, "cry" => 1, _ => 2 }];
            }
            if matches!(attr, "w0" | "w1" | "w2" | "w3") {
                let s = attr[1..].parse::<usize>().unwrap_or(0);
                return self.weight(node, s);
            }
        }
        if is_constraint_kind(kind) {
            if matches!(attr, "crx" | "cry" | "crz") {
                let vals = mat_to_euler(&self.constrained_local_total(node), self.pc_cro(node));
                return vals[match attr { "crx" => 0, "cry" => 1, _ => 2 }];
            }
            if matches!(attr, "w0" | "w1" | "w2" | "w3") {
                let s = attr[1..].parse::<usize>().unwrap_or(0);
                return self.weight(node, s);
            }
            let srcs = self.links(node, attr).to_vec();
            if !srcs.is_empty() {
                return self.eval_src0(&srcs, comp);
            }
            if let Some(sv) = self.av(node, attr).filter(|v| !v.is_empty()) {
                return sv[0];
            }
            self.mark_unsupported(node, attr);
            return 0.0;
        }
        self.mark_unsupported(node, attr);
        0.0
    }

    fn indexed_keys(&self, node: usize, prefix: &str) -> Vec<usize> {
        let head = format!("{prefix}[");
        let mut set = HashSet::new();
        for key in &self.ev.input_key_order {
            if key.0 == node {
                if let Some(rest) = key.1.strip_prefix(&head) {
                    if let Some(end) = rest.find(']') {
                        if let Ok(idx) = rest[..end].parse::<usize>() {
                            set.insert(idx);
                        }
                    }
                }
            }
        }
        for k in self.ev.attr_values[node].keys() {
            if let Some(rest) = k.strip_prefix(&head) {
                if let Some(end) = rest.find(']') {
                    if let Ok(idx) = rest[..end].parse::<usize>() {
                        set.insert(idx);
                    }
                }
            }
        }
        let mut out: Vec<usize> = set.into_iter().collect();
        out.sort_unstable();
        out
    }
}
