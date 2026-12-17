//! 程序化曲面生成：三次贝塞尔曲线、沿路径的管、锥形发束与椭球。
//!
//! 曲线采样、截面标架、封口与绕序都在中立核心一次实现；生成的闭合体按
//! 有向体积朝外，与编辑核心共用同一套稳定顶点和面身份。

use geometry::{Vec3, add3, cross3, dot3, length3, normalize3, scale3, sub3};
use media_types::Error;

use crate::Mesh;

/// 三次贝塞尔曲线上参数 `t` 处的点。
///
/// # Errors
/// 控制点或参数不是有限数为 `invalid_input`。
pub fn bezier_point(control: [Vec3; 4], t: f32) -> Result<Vec3, Error> {
    if !control.iter().all(|point| point.iter().all(|value| value.is_finite())) {
        return Err(Error::invalid_input("bezier: control points must be finite"));
    }
    if !t.is_finite() {
        return Err(Error::invalid_input(format!("bezier: t {t} is not a finite number")));
    }
    let u = 1.0 - t;
    let w0 = u * u * u;
    let w1 = 3.0 * u * u * t;
    let w2 = 3.0 * u * t * t;
    let w3 = t * t * t;
    Ok(add3(
        add3(scale3(control[0], w0), scale3(control[1], w1)),
        add3(scale3(control[2], w2), scale3(control[3], w3)),
    ))
}

/// 管状曲面的生成选项。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TubeOptions {
    /// 截面边数。
    pub sides: u32,
    /// 第二截面轴相对第一轴的缩放；1 为圆管。
    pub aspect: f32,
    /// 截面第一轴滚转参考；与切线平行时会退回 X 轴。
    pub up: Vec3,
    /// 是否封闭起点。
    pub cap_start: bool,
    /// 是否封闭终点。
    pub cap_end: bool,
}

impl Default for TubeOptions {
    fn default() -> Self {
        Self { sides: 8, aspect: 1.0, up: [0.0, 0.0, 1.0], cap_start: true, cap_end: true }
    }
}

fn finite_vec(vector: Vec3) -> bool {
    vector.iter().all(|value| value.is_finite())
}

fn signed_volume(positions: &[Vec3], faces: &[Vec<u32>]) -> f32 {
    let mut volume = 0.0f64;
    for face in faces {
        for index in 1..face.len().saturating_sub(1) {
            let a = positions[face[0] as usize];
            let b = positions[face[index] as usize];
            let c = positions[face[index + 1] as usize];
            volume += f64::from(dot3(a, cross3(b, c))) / 6.0;
        }
    }
    volume as f32
}

fn closed_mesh(positions: Vec<Vec3>, mut faces: Vec<Vec<u32>>) -> Result<Mesh, Error> {
    if signed_volume(&positions, &faces) < 0.0 {
        for face in &mut faces {
            face.reverse();
        }
    }
    Mesh::from_indexed(&positions, &faces)
}

/// 沿中心线生成一根带封口的管；每个路径点给一个截面半宽。
///
/// 截面标架取 `side = normalize(up × tangent)`，第二轴取
/// `normalize(tangent × side)`；闭合体按有向体积统一朝外。
///
/// # Errors
/// 路径少于两点、路径与半径数量不符、标准差不正、截面选项不合格或路径含
/// 重合的相邻点为 `invalid_input`。
pub fn tube(points: &[Vec3], half_widths: &[f32], options: TubeOptions) -> Result<Mesh, Error> {
    if points.len() < 2 {
        return Err(Error::invalid_input("tube: needs at least two path points"));
    }
    if half_widths.len() != points.len() {
        return Err(Error::invalid_input(format!(
            "tube: {} path points need {} half widths, got {}",
            points.len(),
            points.len(),
            half_widths.len()
        )));
    }
    if !(3..=64).contains(&options.sides) {
        return Err(Error::invalid_input(format!(
            "tube: sides {} is outside [3, 64]",
            options.sides
        )));
    }
    if !(options.aspect.is_finite() && options.aspect > 0.0) {
        return Err(Error::invalid_input(format!(
            "tube: aspect {} must be finite and greater than zero",
            options.aspect
        )));
    }
    if !finite_vec(options.up) {
        return Err(Error::invalid_input("tube: up must be finite"));
    }
    for (index, point) in points.iter().enumerate() {
        if !finite_vec(*point) {
            return Err(Error::invalid_input(format!("tube: path point {index} must be finite")));
        }
    }
    for (index, width) in half_widths.iter().enumerate() {
        if !(width.is_finite() && *width > 0.0) {
            return Err(Error::invalid_input(format!(
                "tube: half width {width} at point {index} must be finite and greater than zero"
            )));
        }
    }
    let sides = options.sides as usize;
    let mut positions: Vec<Vec3> = Vec::with_capacity(points.len() * sides + 2);
    for (index, point) in points.iter().enumerate() {
        let previous = points[index.saturating_sub(1)];
        let next = points[(index + 1).min(points.len() - 1)];
        let tangent = normalize3(sub3(next, previous))
            .ok_or_else(|| Error::invalid_input(format!("tube: path has a repeated point at index {index}")))?;
        let cross = cross3(options.up, tangent);
        let side = if length3(cross) < 1e-5 {
            [1.0, 0.0, 0.0]
        }
        else {
            normalize3(cross).unwrap_or([1.0, 0.0, 0.0])
        };
        let other = normalize3(cross3(tangent, side)).unwrap_or([0.0, 1.0, 0.0]);
        let width = half_widths[index];
        for around in 0..sides {
            let angle = std::f32::consts::TAU * around as f32 / sides as f32;
            let offset = add3(
                scale3(side, angle.cos() * width),
                scale3(other, angle.sin() * width * options.aspect),
            );
            positions.push(add3(*point, offset));
        }
    }
    let mut faces: Vec<Vec<u32>> = Vec::new();
    for index in 0..points.len() - 1 {
        for around in 0..sides {
            let next_around = (around + 1) % sides;
            faces.push(vec![
                (index * sides + around) as u32,
                (index * sides + next_around) as u32,
                ((index + 1) * sides + next_around) as u32,
                ((index + 1) * sides + around) as u32,
            ]);
        }
    }
    if options.cap_start {
        let center = positions.len() as u32;
        positions.push(points[0]);
        for around in 0..sides {
            faces.push(vec![center, ((around + 1) % sides) as u32, around as u32]);
        }
    }
    if options.cap_end {
        let center = positions.len() as u32;
        positions.push(points[points.len() - 1]);
        let base = (points.len() - 1) * sides;
        for around in 0..sides {
            faces.push(vec![center, (base + around) as u32, (base + (around + 1) % sides) as u32]);
        }
    }
    closed_mesh(positions, faces)
}

/// 生成一个经纬网格椭球，中心与三轴半长以毫米给出。
///
/// # Errors
/// 半径不为正、行列数越界或非有限输入为 `invalid_input`。
pub fn ellipsoid(center: Vec3, radii: Vec3, rows: u32, columns: u32) -> Result<Mesh, Error> {
    if !finite_vec(center) || !finite_vec(radii) {
        return Err(Error::invalid_input("ellipsoid: center and radii must be finite"));
    }
    if radii.iter().any(|value| *value <= 0.0) {
        return Err(Error::invalid_input(format!("ellipsoid: radii {radii:?} must all be greater than zero")));
    }
    if !(2..=64).contains(&rows) || !(3..=128).contains(&columns) {
        return Err(Error::invalid_input(format!(
            "ellipsoid: rows {rows} in [2, 64] and columns {columns} in [3, 128] are required"
        )));
    }
    let row_count = rows as usize - 1;
    let columns = columns as usize;
    let mut positions: Vec<Vec3> = Vec::with_capacity(row_count * columns + 2);
    for row in 1..rows {
        let phi = std::f32::consts::PI * row as f32 / rows as f32;
        let y = phi.cos();
        let ring = phi.sin();
        for column in 0..columns {
            let angle = std::f32::consts::TAU * column as f32 / columns as f32;
            positions.push([
                center[0] + angle.sin() * radii[0] * ring,
                center[1] + y * radii[1],
                center[2] + angle.cos() * radii[2] * ring,
            ]);
        }
    }
    let top = positions.len() as u32;
    positions.push([center[0], center[1] + radii[1], center[2]]);
    let bottom = positions.len() as u32;
    positions.push([center[0], center[1] - radii[1], center[2]]);
    let mut faces: Vec<Vec<u32>> = Vec::new();
    for row in 0..row_count.saturating_sub(1) {
        for column in 0..columns {
            let next = (column + 1) % columns;
            faces.push(vec![
                (row * columns + column) as u32,
                (row * columns + next) as u32,
                ((row + 1) * columns + next) as u32,
                ((row + 1) * columns + column) as u32,
            ]);
        }
    }
    for column in 0..columns {
        let next = (column + 1) % columns;
        faces.push(vec![top, column as u32, next as u32]);
        let base = (row_count - 1) * columns;
        faces.push(vec![bottom, (base + next) as u32, (base + column) as u32]);
    }
    closed_mesh(positions, faces)
}

/// 生成沿三次贝塞尔中心线收束的扁平发束或带状体。
///
/// 半径按平滑步进在 `width * taper_start` 与 `width * taper_end` 之间插值，
/// 截面是 `thickness / width` 扁平比的 8 边管。
///
/// # Errors
/// 步数越界、宽度、厚度或收束系数不为正、控制点或选项非有限为 `invalid_input`。
pub fn strand(
    control: [Vec3; 4],
    steps: u32,
    width: f32,
    thickness: f32,
    taper_start: f32,
    taper_end: f32,
    up: Vec3,
) -> Result<Mesh, Error> {
    if !(1..=1024).contains(&steps) {
        return Err(Error::invalid_input(format!("strand: steps {steps} is outside [1, 1024]")));
    }
    if !(width.is_finite() && width > 0.0) || !(thickness.is_finite() && thickness > 0.0) {
        return Err(Error::invalid_input("strand: width and thickness must be finite and greater than zero"));
    }
    if !(taper_start.is_finite() && taper_start > 0.0) || !(taper_end.is_finite() && taper_end > 0.0) {
        return Err(Error::invalid_input("strand: taper start and end must be finite and greater than zero"));
    }
    let mut points = Vec::with_capacity(steps as usize + 1);
    let mut radii = Vec::with_capacity(steps as usize + 1);
    for step in 0..=steps {
        let t = step as f32 / steps as f32;
        points.push(bezier_point(control, t)?);
        let eased = t * t * (3.0 - 2.0 * t);
        radii.push(width * (taper_start + (taper_end - taper_start) * eased));
    }
    tube(
        &points,
        &radii,
        TubeOptions { sides: 8, aspect: thickness / width, up, cap_start: true, cap_end: true },
    )
}

/// 沿三次贝塞尔中心线按给定步数采样并生成管，回答网格与中心线采样点。
///
/// `radii` 必须恰好有 `steps + 1` 项，顺序与 `t = 0..=1` 对齐。
///
/// # Errors
/// 步数越界、半径数量不符或步长越界、半径不为正、截面选项不合格为 `invalid_input`。
pub fn bezier_tube(
    control: [Vec3; 4],
    steps: u32,
    radii: &[f32],
    options: TubeOptions,
) -> Result<(Mesh, Vec<Vec3>), Error> {
    if !(1..=1024).contains(&steps) {
        return Err(Error::invalid_input(format!("bezier tube: steps {steps} is outside [1, 1024]")));
    }
    if radii.len() != steps as usize + 1 {
        return Err(Error::invalid_input(format!(
            "bezier tube: {steps} steps need {} radii, got {}",
            steps + 1,
            radii.len()
        )));
    }
    let mut points = Vec::with_capacity(steps as usize + 1);
    for step in 0..=steps {
        points.push(bezier_point(control, step as f32 / steps as f32)?);
    }
    let mesh = tube(&points, radii, options)?;
    Ok((mesh, points))
}

/// 椭圆截面轮廓的一行：高度、X 半径、Z 半径与 Z 中心偏移，单位毫米。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProfileRow {
    /// 高度。
    pub y: f32,
    /// X 方向半径。
    pub rx: f32,
    /// Z 方向半径。
    pub rz: f32,
    /// Z 中心偏移。
    pub zc: f32,
}

/// 椭圆轮廓网格的生成选项。
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileGridOptions {
    /// 采样行数；零表示直接使用轮廓键本身。
    pub rows: u32,
    /// 沿高度方向的角度列表（弧度），从 +Z 朝 +X 量：`x = sin(a)·rx`、`z = cos(a)·rz + zc`。
    pub angles: Vec<f32>,
    /// 是否把最后一列接回第一列。
    pub closed_u: bool,
    /// 首尾是否用极点中心封口；需要闭合的列。
    pub caps: bool,
    /// 极点沿 Y 轴向外偏移的距离，单位毫米。
    pub cap_offset: f32,
    /// 是否按有向体积统一朝外。
    pub orient: bool,
}

/// 用 Catmull-Rom 插值把轮廓键重采样成给定行数；行数等于键数时原样返回。
///
/// # Errors
/// 键少于两行、数值非有限、半径不为正或高度不严格递增为 `invalid_input`。
pub fn sample_profile(keys: &[ProfileRow], rows: u32) -> Result<Vec<ProfileRow>, Error> {
    if keys.len() < 2 {
        return Err(Error::invalid_input("profile grid: at least two profile keys are required"));
    }
    for (index, key) in keys.iter().enumerate() {
        if ![key.y, key.rx, key.rz, key.zc].iter().all(|value| value.is_finite()) {
            return Err(Error::invalid_input(format!("profile grid: profile key {index} must be finite")));
        }
        if key.rx <= 0.0 || key.rz <= 0.0 {
            return Err(Error::invalid_input(format!(
                "profile grid: profile key {index} radii must be greater than zero"
            )));
        }
        if index > 0 && key.y <= keys[index - 1].y {
            return Err(Error::invalid_input(format!(
                "profile grid: profile height at key {index} must be above the previous key"
            )));
        }
    }
    let count = if rows == 0 { keys.len() } else { rows as usize };
    if count < 2 {
        return Err(Error::invalid_input(format!("profile grid: rows {count} must be at least two")));
    }
    if count == keys.len() {
        return Ok(keys.to_vec());
    }
    let mut sampled = Vec::with_capacity(count);
    for index in 0..count {
        let t = index as f32 / (count - 1) as f32 * (keys.len() - 1) as f32;
        let segment = (t.floor() as usize).min(keys.len() - 2);
        let local = t - segment as f32;
        let p0 = keys[segment.saturating_sub(1)];
        let p1 = keys[segment];
        let p2 = keys[segment + 1];
        let p3 = keys[(segment + 2).min(keys.len() - 1)];
        let channel = |a: f32, b: f32, c: f32, d: f32| {
            0.5 * (2.0 * b + (-a + c) * local + (2.0 * a - 5.0 * b + 4.0 * c - d) * local * local
                + (-a + 3.0 * b - 3.0 * c + d) * local * local * local)
        };
        sampled.push(ProfileRow {
            y: channel(p0.y, p1.y, p2.y, p3.y),
            rx: channel(p0.rx, p1.rx, p2.rx, p3.rx),
            rz: channel(p0.rz, p1.rz, p2.rz, p3.rz),
            zc: channel(p0.zc, p1.zc, p2.zc, p3.zc),
        });
    }
    Ok(sampled)
}

/// 由椭圆轮廓键生成曲面网格：逐行采样轮廓并沿给定角度成面。
///
/// 列角度决定截面采样；闭合列可再加两级极点封口。轮廓不保存为模型，
/// 只由调用方的参数配方给出控制数据。
///
/// # Errors
/// 轮廓、角度或选项不合格，或封口用在未闭合的列上时为 `invalid_input`。
pub fn profile_grid(keys: &[ProfileRow], options: &ProfileGridOptions) -> Result<Mesh, Error> {
    let rows = sample_profile(keys, options.rows)?;
    if options.angles.len() < 2 || (options.closed_u && options.angles.len() < 3) {
        return Err(Error::invalid_input(format!(
            "profile grid: {} angles is too few for a {} ring",
            options.angles.len(),
            if options.closed_u { "closed" } else { "open" }
        )));
    }
    if !options.angles.iter().all(|value| value.is_finite()) {
        return Err(Error::invalid_input("profile grid: angles must be finite"));
    }
    if !(options.cap_offset.is_finite() && options.cap_offset >= 0.0) {
        return Err(Error::invalid_input(format!(
            "profile grid: cap offset {} must be finite and non-negative",
            options.cap_offset
        )));
    }
    if options.caps && !options.closed_u {
        return Err(Error::invalid_input("profile grid: caps need a closed column ring"));
    }
    let columns = options.angles.len();
    let mut positions: Vec<Vec3> = Vec::with_capacity(rows.len() * columns + 2);
    for row in &rows {
        for angle in &options.angles {
            positions.push([
                angle.sin() * row.rx,
                row.y,
                angle.cos() * row.rz + row.zc,
            ]);
        }
    }
    let mut faces: Vec<Vec<u32>> = Vec::new();
    let across = if options.closed_u { columns } else { columns - 1 };
    for row in 0..rows.len() - 1 {
        for column in 0..across {
            let next = (column + 1) % columns;
            faces.push(vec![
                (row * columns + column) as u32,
                (row * columns + next) as u32,
                ((row + 1) * columns + next) as u32,
                ((row + 1) * columns + column) as u32,
            ]);
        }
    }
    if options.caps {
        let bottom = positions.len() as u32;
        let first = rows[0];
        positions.push([0.0, first.y - options.cap_offset, first.zc]);
        for column in 0..columns {
            let next = (column + 1) % columns;
            faces.push(vec![bottom, next as u32, column as u32]);
        }
        let top = positions.len() as u32;
        let last = rows[rows.len() - 1];
        positions.push([0.0, last.y + options.cap_offset, last.zc]);
        let base = (rows.len() - 1) * columns;
        for column in 0..columns {
            let next = (column + 1) % columns;
            faces.push(vec![top, (base + column) as u32, (base + next) as u32]);
        }
    }
    if options.orient {
        return closed_mesh(positions, faces);
    }
    Mesh::from_indexed(&positions, &faces)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        (0..3).all(|axis| (a[axis] - b[axis]).abs() < 1e-4)
    }

    #[test]
    fn a_cubic_bezier_hits_the_control_endpoints_and_midpoint() {
        let control = [[0.0, 0.0, 0.0], [0.0, 10.0, 0.0], [10.0, 10.0, 0.0], [10.0, 0.0, 0.0]];
        assert!(close(bezier_point(control, 0.0).expect("a point"), control[0]));
        assert!(close(bezier_point(control, 1.0).expect("a point"), control[3]));
        assert!(close(bezier_point(control, 0.5).expect("a point"), [5.0, 7.5, 0.0]));
        assert!(bezier_point(control, f32::NAN).unwrap_err().message.contains("finite"));
    }

    #[test]
    fn a_tube_has_two_caps_and_faces_point_outward() {
        let path = [[0.0, 0.0, 0.0], [0.0, 10.0, 0.0]];
        let mesh = tube(&path, &[2.0, 2.0], TubeOptions::default()).expect("a tube");
        assert_eq!(mesh.vertex_count(), 8 * 2 + 2, "two octagon rings and two cap centres");
        assert_eq!(mesh.face_count(), 8 + 16, "eight sides and two fans");
        let facts = mesh.diagnose(1e-5);
        assert!(facts.is_closed_body(), "caps close the body");
        let volume = signed_volume(
            &mesh.vertices().map(|vertex| vertex.position).collect::<Vec<_>>(),
            &mesh.faces().map(|face| face.vertices.iter().map(|id| id.0).collect()).collect::<Vec<_>>(),
        );
        assert!(volume > 0.0, "the closed body faces outward: {volume}");
        let flat = tube(&path, &[2.0, 1.0], TubeOptions { sides: 4, aspect: 0.25, ..TubeOptions::default() })
            .expect("a flat square tube");
        assert_eq!(flat.vertex_count(), 10);
        let error = tube(&path, &[2.0], TubeOptions::default()).unwrap_err();
        assert!(error.message.contains("half widths"), "{}", error.message);
        let error = tube(&[[0.0, 0.0, 0.0], [0.0, 0.0, 0.0]], &[1.0, 1.0], TubeOptions::default()).unwrap_err();
        assert!(error.message.contains("repeated"), "{}", error.message);
    }

    #[test]
    fn an_ellipsoid_is_closed_and_reaches_every_extreme() {
        let mesh = ellipsoid([10.0, 20.0, 30.0], [4.0, 5.0, 6.0], 8, 12).expect("an ellipsoid");
        let facts = mesh.diagnose(1e-5);
        assert!(facts.is_closed_body(), "poles close the spheroid");
        let positions: Vec<Vec3> = mesh.vertices().map(|vertex| vertex.position).collect();
        let mut max = [f32::NEG_INFINITY; 3];
        let mut min = [f32::INFINITY; 3];
        for point in &positions {
            for axis in 0..3 {
                max[axis] = max[axis].max(point[axis]);
                min[axis] = min[axis].min(point[axis]);
            }
        }
        assert!(close(min, [6.0, 15.0, 24.0]), "{min:?}");
        assert!(close(max, [14.0, 25.0, 36.0]), "{max:?}");
        let error = ellipsoid([0.0; 3], [1.0, 0.0, 1.0], 8, 12).unwrap_err();
        assert!(error.message.contains("radii"), "{}", error.message);
    }

    #[test]
    fn a_strand_tapers_from_width_to_end_and_a_bezier_tube_answers_its_centreline() {
        let control = [[0.0, 0.0, 0.0], [0.0, 10.0, 0.0], [10.0, 10.0, 0.0], [10.0, 0.0, 0.0]];
        let mesh = strand(control, 6, 2.0, 1.0, 1.0, 0.25, [0.0, 0.0, 1.0]).expect("a strand");
        assert_eq!(mesh.vertex_count(), 7 * 8 + 2);
        let facts = mesh.diagnose(1e-5);
        assert!(facts.is_closed_body(), "the caps close the strand");
        let (_, samples) =
            bezier_tube(control, 6, &[1.0; 7], TubeOptions::default()).expect("a bezier tube");
        assert_eq!(samples.len(), 7);
        assert!(close(samples[0], control[0]));
        assert!(close(samples[3], [5.0, 7.5, 0.0]), "{:?}", samples[3]);
        let error = bezier_tube(control, 6, &[1.0; 3], TubeOptions::default()).unwrap_err();
        assert!(error.message.contains("radii"), "{}", error.message);
    }

    #[test]
    fn profile_grid_samples_keys_and_builds_closed_or_open_surfaces() {
        let keys = [
            ProfileRow { y: -100.0, rx: 20.0, rz: 22.0, zc: 0.0 },
            ProfileRow { y: 0.0, rx: 40.0, rz: 42.0, zc: -2.0 },
            ProfileRow { y: 100.0, rx: 15.0, rz: 18.0, zc: -4.0 },
        ];
        assert_eq!(sample_profile(&keys, 3).expect("keys as sampled"), keys.to_vec());
        let sampled = sample_profile(&keys, 5).expect("five rows");
        assert_eq!(sampled.len(), 5);
        assert!((sampled[0].y + 100.0).abs() < 1e-4 && (sampled[4].y - 100.0).abs() < 1e-4);
        assert!(sampled[2].rx > 39.0 && sampled[2].rx < 41.0, "{:?}", sampled[2]);

        let angles: Vec<f32> = (0..12).map(|index| std::f32::consts::TAU * index as f32 / 12.0).collect();
        let closed = profile_grid(
            &keys,
            &ProfileGridOptions { rows: 5, angles: angles.clone(), closed_u: true, caps: true, cap_offset: 4.0, orient: true },
        )
        .expect("a closed profile grid");
        assert_eq!(closed.vertex_count(), 5 * 12 + 2);
        assert_eq!(closed.face_count(), 4 * 12 + 2 * 12);
        assert!(closed.diagnose(1e-5).is_closed_body(), "caps close the grid");

        let open = profile_grid(
            &keys,
            &ProfileGridOptions { rows: 0, angles: angles[0..7].to_vec(), closed_u: false, caps: false, cap_offset: 0.0, orient: false },
        )
        .expect("an open profile grid");
        assert_eq!(open.vertex_count(), 3 * 7);
        assert_eq!(open.face_count(), 2 * 6);
        let error = profile_grid(
            &keys,
            &ProfileGridOptions { rows: 0, angles: angles[0..7].to_vec(), closed_u: false, caps: true, cap_offset: 0.0, orient: false },
        )
        .unwrap_err();
        assert!(error.message.contains("closed"), "{}", error.message);
        let error = profile_grid(
            &[ProfileRow { y: 10.0, rx: 10.0, rz: 10.0, zc: 0.0 }, ProfileRow { y: 5.0, rx: 10.0, rz: 10.0, zc: 0.0 }],
            &ProfileGridOptions { rows: 0, angles: angles[0..4].to_vec(), closed_u: true, caps: false, cap_offset: 0.0, orient: false },
        )
        .unwrap_err();
        assert!(error.message.contains("above"), "{}", error.message);
    }
}
