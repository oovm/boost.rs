//! 形状场：按局部高斯核推动顶点的位移层。
//!
//! 高斯核采用峰值为 1 的标准定义：沿局部各轴以标准差 σᵢ 量度，σᵢ 必须
//! 有限且严格大于零，单位与位移坐标相同。权重为
//! `w = exp(−½ Σᵢ ((pᵢ − cᵢ)/σᵢ)²)`；σ 不是截断半径，作用范围由遮罩
//! 单独限制。位移强度（`displacement`）与权重分开指定，不乘概率密度
//! 归一化因子。多层按给定顺序执行，每层显式声明权重在静置位置还是当前
//! 位置取样。

use std::collections::{BTreeMap, BTreeSet};

use geometry::{Quat, Vec3, add3, length3, scale3, sub3};
use media_types::Error;

use crate::{Mesh, Morph, VertexId, VertexOffset};

/// 权重在哪个顶点位置上取样。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldBasis {
    /// 批次开始前的静置位置：同一批各层的权重互不依赖执行顺序。
    Rest,
    /// 本层执行时的当前位置：前一层移动顶点会改变后一层的权重。
    Current,
}

/// 作用范围遮罩，与高斯衰减相互独立。
#[derive(Clone, Debug, PartialEq)]
pub enum FieldMask {
    /// 所有活顶点。
    All,
    /// 只作用于列出的顶点 id；不存在的顶点或重复 id 是错误。
    Vertices {
        /// 适用顶点 id，按升序保存。
        vertices: Vec<VertexId>,
    },
    /// 只作用于取样位置落在盒内的顶点，边界包含在内；缺失的一侧不设限。
    Bounds {
        /// 最小角；省略表示负方向不设限。
        min: Option<Vec3>,
        /// 最大角；省略表示正方向不设限。
        max: Option<Vec3>,
    },
}

/// 对称规则。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Symmetry {
    /// 场只按声明的中心与位移作用。
    None,
    /// 沿局部 X = 0 平面再叠加一份镜像场：中心与位移的 X 分量取反，
    /// 遮罩与标准差不变。镜像场与原场完全相同时不重复叠加。
    MirrorX,
}

/// 一个高斯形状场。
#[derive(Clone, Debug, PartialEq)]
pub struct GaussianField {
    /// 局部空间中的高斯中心，单位毫米。
    pub center: Vec3,
    /// 每轴标准差，有限且严格大于零，单位毫米。
    pub sigma: Vec3,
    /// 权重为 1 时的位移，单位毫米。
    pub displacement: Vec3,
    /// 作用范围遮罩。
    pub mask: FieldMask,
    /// 取样基准。
    pub basis: FieldBasis,
    /// 权重阈值：只有严格大于该阈值的权重才影响顶点，取值在 `[0, 1)`。
    pub threshold: f32,
    /// 对称规则。
    pub symmetry: Symmetry,
}

/// 一层形状场执行后的影响摘要。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FieldReport {
    /// 实际发生位移的顶点数。
    pub affected: usize,
    /// 本层产生的最大位移长度，单位毫米；没有移动时为零。
    pub max_displacement: f32,
}

fn finite(vec: Vec3) -> bool {
    vec.iter().all(|value| value.is_finite())
}

fn check_sigma(sigma: Vec3) -> Result<(), Error> {
    for (axis, value) in ["x", "y", "z"].into_iter().zip(sigma) {
        if !(value.is_finite() && value > 0.0) {
            return Err(Error::invalid_input(format!(
                "shape field: sigma.{axis} must be finite and greater than zero, got {value}"
            )));
        }
    }
    Ok(())
}

/// 25 §2.1 的标准高斯核：σ 每轴有限且大于零，权重峰值为 1。
///
/// # Errors
/// 位移或标准差不是有限数，或任一轴标准差不大于零时为 `invalid_input`。
pub fn gaussian_weight(delta: Vec3, sigma: Vec3) -> Result<f32, Error> {
    if !finite(delta) {
        return Err(Error::invalid_input("shape field: displacement from center must be finite"));
    }
    check_sigma(sigma)?;
    Ok(kernel(delta, sigma))
}

fn kernel(delta: Vec3, sigma: Vec3) -> f32 {
    let mut sum = 0.0f64;
    for axis in 0..3 {
        let ratio = f64::from(delta[axis]) / f64::from(sigma[axis]);
        sum += ratio * ratio;
    }
    (-0.5 * sum).exp() as f32
}

fn contains(mask: &FieldMask, ids: Option<&BTreeSet<VertexId>>, id: VertexId, position: Vec3) -> bool {
    match mask {
        FieldMask::All => true,
        FieldMask::Vertices { .. } => ids.is_some_and(|ids| ids.contains(&id)),
        FieldMask::Bounds { min, max } => {
            if let Some(min) = min {
                if (0..3).any(|axis| position[axis] < min[axis]) {
                    return false;
                }
            }
            if let Some(max) = max {
                if (0..3).any(|axis| position[axis] > max[axis]) {
                    return false;
                }
            }
            true
        }
    }
}

fn validate_mask(mesh: &Mesh, mask: &FieldMask) -> Result<(), Error> {
    match mask {
        FieldMask::All => {}
        FieldMask::Vertices { vertices } => {
            let mut seen = BTreeSet::new();
            for id in vertices {
                if mesh.live_vertex(*id).is_none() {
                    return Err(Error::invalid_input(format!(
                        "shape field: mask names missing vertex {}",
                        id.0
                    )));
                }
                if !seen.insert(*id) {
                    return Err(Error::invalid_input(format!(
                        "shape field: mask lists vertex {} twice",
                        id.0
                    )));
                }
            }
        }
        FieldMask::Bounds { min, max } => {
            if min.is_none() && max.is_none() {
                return Err(Error::invalid_input("shape field: bounds mask needs min or max"));
            }
            if let Some(min) = min {
                if !finite(*min) {
                    return Err(Error::invalid_input("shape field: bounds min must be finite"));
                }
            }
            if let Some(max) = max {
                if !finite(*max) {
                    return Err(Error::invalid_input("shape field: bounds max must be finite"));
                }
            }
            if let (Some(min), Some(max)) = (min, max) {
                if (0..3).any(|axis| min[axis] > max[axis]) {
                    return Err(Error::invalid_input(format!(
                        "shape field: bounds min {min:?} is above max {max:?}"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn validate(mesh: &Mesh, field: &GaussianField) -> Result<(), Error> {
    if !finite(field.center) {
        return Err(Error::invalid_input("shape field: center must be finite"));
    }
    check_sigma(field.sigma)?;
    if !finite(field.displacement) {
        return Err(Error::invalid_input("shape field: displacement must be finite"));
    }
    if !(field.threshold.is_finite() && (0.0..1.0).contains(&field.threshold)) {
        return Err(Error::invalid_input(format!(
            "shape field: threshold {} is outside [0, 1)",
            field.threshold
        )));
    }
    validate_mask(mesh, &field.mask)
}

fn mirror_x(field: &GaussianField) -> GaussianField {
    let mut mirrored = field.clone();
    mirrored.center[0] = -mirrored.center[0];
    mirrored.displacement[0] = -mirrored.displacement[0];
    mirrored
}

/// 按顺序把一组形状场作用到网格上，并逐层回答受影响顶点数与最大位移。
///
/// 每一层先校验再执行；任何一层失败都会在写入前停止，已执行的层留在
/// 网格上。`Rest` 层始终按批次开始前的位置取样，`Current` 层按本层执行
/// 时看到的位置取样（前一层移动后的结果）。
///
/// # Errors
/// 场定义不合格、遮罩指向不存在或重复的顶点、或位移结果不是有限数为
/// `invalid_input`。
pub fn apply_fields(mesh: &mut Mesh, fields: &[GaussianField]) -> Result<Vec<FieldReport>, Error> {
    let rest: BTreeMap<VertexId, Vec3> = mesh.vertices().map(|vertex| (vertex.id, vertex.position)).collect();
    let mut reports = Vec::with_capacity(fields.len());
    for field in fields {
        validate(mesh, field)?;
        let mut copies = vec![field.clone()];
        if field.symmetry == Symmetry::MirrorX {
            let mirrored = mirror_x(field);
            if mirrored != *field {
                copies.push(mirrored);
            }
        }
        let ids: Option<BTreeSet<VertexId>> = match &field.mask {
            FieldMask::Vertices { vertices } => Some(vertices.iter().copied().collect()),
            _ => None,
        };
        let mut updates: Vec<(VertexId, Vec3)> = Vec::new();
        let mut max_displacement = 0.0f32;
        for vertex in mesh.vertices() {
            let sample = match field.basis {
                FieldBasis::Rest => rest.get(&vertex.id).copied().unwrap_or(vertex.position),
                FieldBasis::Current => vertex.position,
            };
            if !contains(&field.mask, ids.as_ref(), vertex.id, sample) {
                continue;
            }
            let mut displacement = [0.0f32; 3];
            for copy in &copies {
                let weight = kernel(sub3(sample, copy.center), copy.sigma);
                if weight > copy.threshold {
                    let offset = scale3(copy.displacement, weight);
                    displacement = add3(displacement, offset);
                }
            }
            if displacement == [0.0; 3] {
                continue;
            }
            let destination = add3(vertex.position, displacement);
            if !finite(destination) {
                return Err(Error::invalid_input(format!(
                    "shape field: vertex {} would leave the finite range",
                    vertex.id.0
                )));
            }
            if destination != vertex.position {
                max_displacement = max_displacement.max(length3(displacement));
                updates.push((vertex.id, destination));
            }
        }
        for (id, position) in &updates {
            mesh.set_position(*id, *position)?;
        }
        reports.push(FieldReport { affected: updates.len(), max_displacement });
    }
    Ok(reports)
}

/// 把一组形状场烘焙成一个形态目标：只记录确实移动的顶点。
///
/// 形态权重与名字沿用 [`Morph`] 的校验；偏移相对原网格的静置位置，按顶点
/// id 升序排列。`Rest` 与 `Current` 基准的含义与 [`apply_fields`] 相同。
///
/// # Errors
/// 场定义不合格或形态名字、权重不合格时为 `invalid_input`。
pub fn morph_from_fields(mesh: &Mesh, name: &str, weight: f32, fields: &[GaussianField]) -> Result<Morph, Error> {
    let mut scratch = mesh.clone();
    apply_fields(&mut scratch, fields)?;
    let mut offsets = Vec::new();
    for vertex in mesh.vertices() {
        let moved = scratch.position(vertex.id).unwrap_or(vertex.position);
        if moved != vertex.position {
            offsets.push(VertexOffset { vertex: vertex.id, offset: sub3(moved, vertex.position) });
        }
    }
    let morph = Morph { normal_offsets: Vec::new(), name: name.to_owned(), weight, offsets };
    crate::morph::validate(mesh, &morph)?;
    Ok(morph)
}

/// 把绕枢轴的一次刚体转动烘焙成形态目标：只记录确实移动的顶点。
///
/// 每个被遮罩选中的活顶点按右手定则绕 `axis` 转过 `degrees` 度，偏移是
/// 转动后的位置减去原位置；落在枢轴上或未移动的顶点不写入偏移表。
///
/// # Errors
/// 枢轴或角度不是有限数、轴为零或非有限、遮罩不合格，或形态名字、权重
/// 不合格时为 `invalid_input`。
pub fn morph_rotation(
    mesh: &Mesh,
    name: &str,
    weight: f32,
    pivot: Vec3,
    axis: Vec3,
    degrees: f32,
    mask: &FieldMask,
) -> Result<Morph, Error> {
    if !finite(pivot) {
        return Err(Error::invalid_input("rotation morph: pivot must be finite"));
    }
    if !degrees.is_finite() {
        return Err(Error::invalid_input("rotation morph: degrees must be finite"));
    }
    validate_mask(mesh, mask)?;
    let rotation = Quat::from_axis_angle(axis, degrees)
        .ok_or_else(|| Error::invalid_input("rotation morph: axis must be a finite non-zero vector"))?;
    let ids: Option<BTreeSet<VertexId>> = match mask {
        FieldMask::Vertices { vertices } => Some(vertices.iter().copied().collect()),
        _ => None,
    };
    let mut offsets = Vec::new();
    for vertex in mesh.vertices() {
        if !contains(mask, ids.as_ref(), vertex.id, vertex.position) {
            continue;
        }
        let local = sub3(vertex.position, pivot);
        let turned = rotation.rotate(local);
        let moved = add3(turned, pivot);
        if moved != vertex.position {
            offsets.push(VertexOffset { vertex: vertex.id, offset: sub3(moved, vertex.position) });
        }
    }
    let morph = Morph { normal_offsets: Vec::new(), name: name.to_owned(), weight, offsets };
    crate::morph::validate(mesh, &morph)?;
    Ok(morph)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(center: Vec3, sigma: Vec3, displacement: Vec3) -> GaussianField {
        GaussianField {
            center,
            sigma,
            displacement,
            mask: FieldMask::All,
            basis: FieldBasis::Rest,
            threshold: 0.0,
            symmetry: Symmetry::None,
        }
    }

    fn point_mesh(points: &[Vec3]) -> Mesh {
        let mut mesh = Mesh::new();
        for point in points {
            mesh.add_vertex(*point);
        }
        mesh
    }

    #[test]
    fn gaussian_kernel_matches_the_standard_definition() {
        let sigma = [10.0, 20.0, 30.0];
        let centre = gaussian_weight([0.0, 0.0, 0.0], sigma).expect("a valid kernel");
        assert!((centre - 1.0).abs() < 1e-6, "peak is one: {centre}");
        let one_axis = gaussian_weight([10.0, 0.0, 0.0], sigma).expect("a valid kernel");
        assert!((one_axis - (-0.5f32).exp()).abs() < 1e-5, "single axis at 1σ: {one_axis}");
        assert!((one_axis - 0.606531).abs() < 1e-5);
        let two_axes = gaussian_weight([10.0, 20.0, 0.0], sigma).expect("a valid kernel");
        assert!((two_axes - (-1.0f32).exp()).abs() < 1e-5, "two axes at 1σ each: {two_axes}");
        assert!((two_axes - 0.367879).abs() < 1e-5);
        for bad in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let error = gaussian_weight([0.0, 0.0, 0.0], [bad, 1.0, 1.0]).expect_err("σ must be finite and positive");
            assert!(error.message.contains("sigma.x"), "{}", error.message);
        }
    }

    #[test]
    fn a_gaussian_field_pushes_vertices_by_weight_and_respects_the_mask() {
        let mut mesh = Mesh::boxy([100.0, 100.0, 100.0]);
        let report = apply_fields(&mut mesh, &[field([0.0, 0.0, 0.0], [50.0, 50.0, 50.0], [0.0, 0.0, 10.0])])
            .expect("a field");
        assert_eq!(report[0].affected, 8);
        let expected = 10.0 * (-1.5f32).exp();
        assert!((report[0].max_displacement - expected).abs() < 1e-4, "{report:?}");
        let corner = mesh.position(VertexId(0)).expect("alive");
        let original = Mesh::boxy([100.0, 100.0, 100.0]).position(VertexId(0)).expect("alive");
        assert!((corner[2] - (original[2] + expected)).abs() < 1e-4, "corner moved by the kernel: {corner:?}");

        let mut top_only = Mesh::boxy([100.0, 100.0, 100.0]);
        let mut masked = field([0.0, 0.0, 0.0], [50.0, 50.0, 50.0], [0.0, 0.0, 10.0]);
        masked.mask = FieldMask::Bounds { min: Some([-60.0, 0.0, -60.0]), max: None };
        let report = apply_fields(&mut top_only, &[masked]).expect("a masked field");
        assert_eq!(report[0].affected, 4, "only the top corners are inside");
        let bottom = top_only.position(VertexId(0)).expect("alive");
        assert_eq!(bottom, Mesh::boxy([100.0, 100.0, 100.0]).position(VertexId(0)).expect("alive"));

        let mut one = Mesh::boxy([100.0, 100.0, 100.0]);
        let mut single = field([0.0, 0.0, 0.0], [50.0, 50.0, 50.0], [0.0, 0.0, 10.0]);
        single.mask = FieldMask::Vertices { vertices: vec![VertexId(0)] };
        let report = apply_fields(&mut one, &[single]).expect("a vertex mask");
        assert_eq!(report[0].affected, 1);
    }

    #[test]
    fn mirror_x_duplicates_the_field_on_both_sides_without_doubling_on_the_plane() {
        let mut mesh = point_mesh(&[[10.0, 0.0, 0.0], [-10.0, 0.0, 0.0]]);
        let mut mirrored = field([10.0, 0.0, 0.0], [10.0, 10.0, 10.0], [0.0, 0.0, 5.0]);
        mirrored.symmetry = Symmetry::MirrorX;
        let report = apply_fields(&mut mesh, &[mirrored]).expect("a mirrored field");
        assert_eq!(report[0].affected, 2);
        let left = mesh.position(VertexId(0)).expect("alive");
        let right = mesh.position(VertexId(1)).expect("alive");
        assert!((left[2] - right[2]).abs() < 1e-6, "both sides answer the same weight: {left:?} {right:?}");
        assert!(left[2] > 5.0, "the far kernel adds its own small tail: {left:?}");

        let mut single = point_mesh(&[[0.0, 0.0, 0.0]]);
        let mut centred = field([0.0, 0.0, 0.0], [10.0, 10.0, 10.0], [0.0, 0.0, 5.0]);
        centred.symmetry = Symmetry::MirrorX;
        apply_fields(&mut single, &[centred]).expect("a centred mirrored field");
        let moved = single.position(VertexId(0)).expect("alive");
        assert!((moved[2] - 5.0).abs() < 1e-6, "a field on the mirror plane is not doubled: {moved:?}");
    }

    #[test]
    fn threshold_and_invalid_fields_are_refused_or_ignored_as_declared() {
        let mut mesh = point_mesh(&[[50.0, 0.0, 0.0]]);
        let place = mesh.position(VertexId(0)).expect("alive");
        let weight = (-0.5f32).exp();
        let mut high = field([0.0, 0.0, 0.0], [50.0, 50.0, 50.0], [0.0, 0.0, 10.0]);
        high.threshold = weight + 0.01;
        let report = apply_fields(&mut mesh, &[high]).expect("a quiet field");
        assert_eq!(report[0].affected, 0, "weight below the threshold does not move");
        assert_eq!(mesh.position(VertexId(0)).expect("alive"), place);
        let mut low = field([0.0, 0.0, 0.0], [50.0, 50.0, 50.0], [0.0, 0.0, 10.0]);
        low.threshold = weight - 0.01;
        let report = apply_fields(&mut mesh, &[low]).expect("a loud field");
        assert_eq!(report[0].affected, 1);

        let mut bad = field([0.0, 0.0, 0.0], [0.0, 1.0, 1.0], [0.0, 0.0, 1.0]);
        assert!(apply_fields(&mut mesh, &[bad.clone()]).unwrap_err().message.contains("sigma.x"));
        bad.sigma = [1.0, -2.0, 1.0];
        assert!(apply_fields(&mut mesh, &[bad.clone()]).unwrap_err().message.contains("sigma.y"));
        bad.sigma = [1.0, 1.0, f32::NAN];
        assert!(apply_fields(&mut mesh, &[bad.clone()]).unwrap_err().message.contains("sigma.z"));
        bad.sigma = [1.0, 1.0, 1.0];
        bad.threshold = 1.0;
        assert!(apply_fields(&mut mesh, &[bad.clone()]).unwrap_err().message.contains("threshold"));
        bad.threshold = 0.0;
        bad.mask = FieldMask::Vertices { vertices: vec![VertexId(9)] };
        assert!(apply_fields(&mut mesh, &[bad.clone()]).unwrap_err().message.contains("missing vertex"));
        bad.mask = FieldMask::Bounds { min: None, max: None };
        assert!(apply_fields(&mut mesh, &[bad]).unwrap_err().message.contains("min or max"));
    }

    #[test]
    fn rest_and_current_bases_make_layer_order_explicit() {
        let step_one = field([0.0, 0.0, 0.0], [10.0, 10.0, 10.0], [10.0, 0.0, 0.0]);
        let mut second = field([10.0, 0.0, 0.0], [5.0, 5.0, 5.0], [0.0, 0.0, 5.0]);
        second.basis = FieldBasis::Current;
        let mut current = point_mesh(&[[0.0, 0.0, 0.0]]);
        apply_fields(&mut current, &[step_one.clone(), second.clone()]).expect("a current stack");
        let live = current.position(VertexId(0)).expect("alive");
        assert!((live[0] - 10.0).abs() < 1e-5 && (live[2] - 5.0).abs() < 1e-5, "{live:?}");

        let mut rest_second = second.clone();
        rest_second.basis = FieldBasis::Rest;
        let mut stayed = point_mesh(&[[0.0, 0.0, 0.0]]);
        apply_fields(&mut stayed, &[step_one.clone(), rest_second.clone()]).expect("a rest stack");
        let live = stayed.position(VertexId(0)).expect("alive");
        let tail = 5.0 * (-2.0f32).exp();
        assert!((live[2] - tail).abs() < 1e-5, "rest basis samples the batch start: {live:?}");

        let mut reordered = point_mesh(&[[0.0, 0.0, 0.0]]);
        apply_fields(&mut reordered, &[rest_second, step_one.clone()]).expect("a reordered rest stack");
        assert_eq!(reordered.position(VertexId(0)), stayed.position(VertexId(0)), "rest layers add independently of order");

        let mut current_reordered = point_mesh(&[[0.0, 0.0, 0.0]]);
        apply_fields(&mut current_reordered, &[second, step_one]).expect("a reordered current stack");
        assert_ne!(
            current_reordered.position(VertexId(0)),
            current.position(VertexId(0)),
            "current layers depend on execution order"
        );
    }

    #[test]
    fn a_morph_bakes_only_moved_vertices_and_validates_its_name() {
        let mesh = point_mesh(&[[0.0, 0.0, 0.0], [100.0, 0.0, 0.0]]);
        let mut lift = field([0.0, 0.0, 0.0], [10.0, 10.0, 10.0], [0.0, 4.0, 0.0]);
        lift.threshold = 0.01;
        let morph = morph_from_fields(&mesh, "lift", 0.5, &[lift]).expect("a baked morph");
        assert_eq!(morph.name, "lift");
        assert!((morph.weight - 0.5).abs() < 1e-6);
        assert_eq!(morph.offsets, vec![VertexOffset { vertex: VertexId(0), offset: [0.0, 4.0, 0.0] }]);
        crate::morph::validate(&mesh, &morph).expect("the baked morph validates");
        let error = morph_from_fields(&mesh, " ", 1.0, &[]).expect_err("a name is required");
        assert!(error.message.contains("name"), "{}", error.message);
    }

    #[test]
    fn a_rotation_morph_turns_selected_vertices_about_the_pivot() {
        let mesh = point_mesh(&[[10.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 20.0, 0.0]]);
        let morph = morph_rotation(&mesh, "blink", 0.0, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 90.0, &FieldMask::All)
            .expect("a quarter turn");
        assert_eq!(morph.offsets.len(), 2, "the pivot vertex stays and is not stored");
        assert!((morph.offsets[0].offset[0] + 10.0).abs() < 1e-4, "{:?}", morph.offsets[0]);
        assert!((morph.offsets[0].offset[1] - 10.0).abs() < 1e-4, "{:?}", morph.offsets[0]);
        assert!((morph.offsets[1].offset[0] + 20.0).abs() < 1e-4, "{:?}", morph.offsets[1]);

        let masked = morph_rotation(
            &mesh,
            "half",
            0.0,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            90.0,
            &FieldMask::Vertices { vertices: vec![VertexId(1)] },
        )
        .expect("a masked turn");
        assert!(masked.offsets.is_empty(), "only the pivot vertex is selected");

        let error = morph_rotation(&mesh, "bad", 0.0, [0.0, 0.0, 0.0], [0.0, 0.0, 0.0], 90.0, &FieldMask::All)
            .expect_err("a zero axis has no rotation");
        assert!(error.message.contains("axis"), "{}", error.message);
        let error = morph_rotation(&mesh, "bad", 0.0, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], f32::NAN, &FieldMask::All)
            .expect_err("a non-finite angle");
        assert!(error.message.contains("degrees"), "{}", error.message);
    }
}
