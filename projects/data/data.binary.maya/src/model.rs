//! Neutral records for a Maya ASCII scene.

use data_binary_asset::{AxisFrame, LossReport, SourceMapping};

/// Which Maya carrier was detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MayaKind {
    /// Maya ASCII (`.ma`).
    Ascii,
    /// Maya binary (`.mb`), recognized but not evaluable in this stage.
    Binary,
}

/// One extracted mesh record carried by a Maya `mesh`/transform node.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MayaMeshRecord {
    /// Vertex positions in source order.
    pub vertices: Vec<[f32; 3]>,
    /// Faces, each a list of vertex indices in source winding order.
    pub faces: Vec<Vec<i64>>,
    /// Primary UVs by face and source corner.
    pub uvs: Vec<Vec<[f32; 2]>>,
}

/// One extracted node transform.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MayaTransform {
    /// Translation.
    pub translation: Option<[f32; 3]>,
    /// Rotation.
    pub rotation: Option<[f32; 3]>,
    /// Scale.
    pub scale: Option<[f32; 3]>,
}

/// One `createNode` record.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MayaNode {
    /// Zero-based file-order node index.
    pub index: i64,
    /// Node type (`transform`, `mesh`, `shadingEngine`, `file`, ...).
    pub kind: String,
    /// Node name as stored.
    pub name: String,
    /// Parent node name, if a `-parent`/`-p` flag was present.
    pub parent: Option<String>,
    /// Mesh geometry when this node carries vertex/face attributes.
    pub mesh: Option<MayaMeshRecord>,
    /// Transform when this node carries translate/rotate/scale attributes.
    pub transform: Option<MayaTransform>,
    /// Material node indices referenced through a shading connection.
    pub material_refs: Vec<i64>,
    /// Shading groups with whole-object membership via instance zero.
    pub surface_groups: Vec<i64>,
    /// Component memberships on instance zero, indexed by object-group plug.
    pub(crate) component_surfaces: Vec<(usize, i64)>,
    /// Unsupported instance membership or unrecognized object-group plug.
    pub(crate) unsupported_surface_membership: bool,
    /// Object group ids and component lists attached to mesh plugs.
    pub(crate) object_group_ids: std::collections::BTreeMap<usize, Vec<i64>>,
    pub(crate) object_group_faces: std::collections::BTreeMap<usize, Option<Vec<FaceSpan>>>,
    /// Shape construction history (only the topology-preserving subset is traversable).
    pub(crate) geometry_inputs: std::collections::BTreeMap<Option<usize>, Vec<(i64, String)>>,
    pub(crate) group_parts_ids: Vec<i64>,
    pub(crate) group_parts_faces: Option<Vec<FaceSpan>>,
    /// Legacy Maya surface color (linear RGB), before its diffuse multiplier.
    pub surface_color: Option<[f32; 3]>,
    /// Legacy Maya diffuse scalar.
    pub diffuse: Option<f32>,
    /// Exact author URI on a file node, including unavailable absolute paths.
    pub file_uri: Option<String>,
    /// Surface shader input(s) of a shading group, using stable node indices.
    pub surface_inputs: Vec<i64>,
    /// Inputs connected to this shader's color port.
    pub color_inputs: Vec<(i64, String)>,
    /// Authored saved data on a skinCluster, keyed by logical Maya array index.
    pub skin: Option<crate::MayaSkinCluster>,
    /// Saved joint bind world matrix, in Maya row-vector order.
    pub joint_bind: Option<[f64; 16]>,
    pub(crate) authored_tweaks: bool,
    /// The transform is driven or contains channels outside static XYZ TRS.
    pub non_trs_transform: bool,
    /// Maya intermediate shape; retained as a possible authoring cage.
    pub intermediate: bool,
    /// Whether the node is authored visible.
    pub visible: Option<bool>,
    /// Numeric `setAttr` values and `addAttr -dv` defaults keyed by the attribute
    /// spelling after `.` (for example `jo`, `ro`, `rp`, `w0`, `tg[0].tor`).
    /// Mesh vertex/face payloads are excluded.
    pub attr_values: std::collections::BTreeMap<String, Vec<f64>>,
    /// Source NURBS curve definition (`setAttr ".cc" -type "nurbsCurve" ...`), retained for curve info nodes.
    pub nurbs_curve: Option<MayaNurbsCurve>,
}

/// One NURBS curve definition from a `nurbsCurve` shape `createNode` (`setAttr ".cc" -type "nurbsCurve"`).
///
/// `knots` holds distinct knot values as stored in `.cc` (end multiplicities are rebuilt from `degree`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MayaNurbsCurve {
    /// Polynomial degree (1 for linear curves, 3 for cubic).
    pub degree: usize,
    /// Curve form flag as stored in `.cc` (`0` open, `1` closed, `2` periodic).
    pub form: i32,
    /// Distinct knot values in ascending order.
    pub knots: Vec<f64>,
    /// Control vertex positions in curve-local coordinates (scene linear unit). For rational
    /// curves these are the Euclidean control vertices; the homogeneous weights live in `weights`.
    pub cvs: Vec<[f64; 3]>,
    /// Homogeneous weights for rational curves (`rational = "yes"`); empty for non-rational curves.
    pub weights: Vec<f64>,
}

/// One resolved attribute-to-attribute connection between scene nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MayaAttrLink {
    /// Source node index.
    pub src: i64,
    /// Source attribute path after `.` (for example `o` or `r`).
    pub src_attr: String,
    /// Destination node index.
    pub dst: i64,
    /// Destination attribute path after `.` (for example `rx` or `tg[0].tr`).
    pub dst_attr: String,
}

/// Parsed `animCurve*` keyframe curve.
///
/// Times are stored in scene frame units (`currentUnit -t`), angular values in
/// degrees and linear values in the scene linear unit (`currentUnit -l`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MayaAnimCurve {
    /// Owning curve node index.
    pub node: i64,
    /// Curve node name.
    pub name: String,
    /// Maya node class (`animCurveTA`, `animCurveTL`, `animCurveTU`, ...).
    pub kind: String,
    /// Key `(time, value)` pairs sorted by time.
    pub keys: Vec<(f64, f64)>,
    /// Global tangent type (`.tan`), if authored.
    pub tan: Option<i32>,
    /// Per-key tangent in overrides (`.kit`) keyed by key index.
    pub kit: std::collections::BTreeMap<usize, i32>,
    /// Per-key tangent out overrides (`.kot`) keyed by key index.
    pub kot: std::collections::BTreeMap<usize, i32>,
    /// Incoming key explicit tangent X component per key index (`kix`).
    pub kix: std::collections::BTreeMap<usize, f64>,
    /// Incoming key explicit tangent Y component per key index (`kiy`).
    pub kiy: std::collections::BTreeMap<usize, f64>,
    /// Outgoing key explicit tangent X component per key index (`kox`).
    pub kox: std::collections::BTreeMap<usize, f64>,
    /// Outgoing key explicit tangent Y component per key index (`koy`).
    pub koy: std::collections::BTreeMap<usize, f64>,
    /// Pre-infinity mode (`.pre`), default constant when absent.
    pub pre: Option<i32>,
    /// Post-infinity mode (`.pst`), default constant when absent.
    pub pst: Option<i32>,
    /// Whether tangent weighting is enabled (`.wgt`).
    pub weighted: bool,
}

/// One file-texture reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MayaTexture {
    /// Zero-based file-order index.
    pub index: i64,
    /// Path exactly as stored.
    pub stored_path: String,
    /// Normalized package-relative URI.
    pub normalized_uri: String,
}

/// One `connectAttr` edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MayaConnection {
    /// Source `node.attribute`.
    pub source: String,
    /// Destination `node.attribute`.
    pub destination: String,
}

/// The assembled Maya scene, published only on a successful ASCII parse.
#[derive(Debug, Clone, PartialEq)]
pub struct MayaDocument {
    /// Detected carrier.
    pub kind: MayaKind,
    /// Declared Maya version/year from the header.
    pub version: String,
    /// `createNode` records in file order.
    pub nodes: Vec<MayaNode>,
    /// File-texture references.
    pub textures: Vec<MayaTexture>,
    /// Attribute connections.
    pub connections: Vec<MayaConnection>,
    /// `connectAttr` edges with both endpoints resolved to node indices.
    pub attr_links: Vec<MayaAttrLink>,
    /// Parsed `animCurve*` curves in node order.
    pub anim_curves: Vec<MayaAnimCurve>,
    /// Scene frame rate from `currentUnit -t` (24 fps when unqualified `film` is default).
    pub frames_per_second: f64,
    /// Stable source-index mapping.
    pub mapping: SourceMapping,
    /// Axis/unit provenance.
    pub axis: AxisFrame,
    /// Millimetres per authored unit.
    pub millimetres: f32,
    /// Whether z is the source up direction.
    pub z_up: bool,
    /// Loss and unevaluated report.
    pub losses: LossReport,
}

/// A compact Maya face-component selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FaceSpan {
    All,
    Range(usize, usize),
}

/// A diffuse surface suitable for a neutral material preview.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MayaDiffuseSurface<'a> {
    /// Shading group and shader identity.
    pub group: i64,
    /// Source shader and display name.
    pub shader: &'a MayaNode,
    /// The exact file-node identity when its RGB output supplies the color.
    pub texture: Option<&'a MayaNode>,
    /// Linear diffuse factor. A direct file replaces the authored constant RGB.
    pub factor: [f32; 3],
}

impl MayaDocument {
    /// Map each saved face to its source shading group. Component assignments
    /// override a whole-object default, but may not conflict with each other.
    /// When using an intermediate cage, the selected components must trace to
    /// that exact cage through known topology-preserving geometry plugs.
    pub fn face_shading_groups(&self, shape: &MayaNode, cage: &MayaNode) -> Result<Vec<Option<i64>>, &'static str> {
        let count = cage.mesh.as_ref().ok_or("missing saved polygon array")?.faces.len();
        if shape.unsupported_surface_membership { return Err("unsupported shading membership or nonzero mesh instance"); }
        let default = match shape.surface_groups.as_slice() {
            [] => None,
            [group] => Some(*group),
            _ => return Err("multiple whole-object shading assignments"),
        };
        if shape.component_surfaces.is_empty() { return Ok(vec![default; count]); }
        let history = if shape.index == cage.index { None } else { Some(self.geometry_history(shape, cage)?) };
        let mut components = vec![None; count];
        for &(object_group, shading_group) in &shape.component_surfaces {
            let spans = match shape.object_group_faces.get(&object_group) {
                Some(Some(saved)) if !saved.is_empty() => saved,
                Some(_) => return Err("missing or unsupported face component list"),
                None => {
                    let [id] = shape.object_group_ids.get(&object_group).map(Vec::as_slice).unwrap_or(&[]) else {
                        return Err("missing or ambiguous mesh object-group identity");
                    };
                    let mut hits = history.iter().flatten().map(|(part, _)| part).filter(|part| part.group_parts_ids.as_slice() == [*id]);
                    let part = hits.next().ok_or("groupParts is not on the saved cage geometry chain")?;
                    if hits.next().is_some() { return Err("ambiguous groupParts on the saved cage geometry chain"); }
                    part.group_parts_faces.as_ref().filter(|spans| !spans.is_empty()).ok_or("missing or unsupported groupParts face list")?
                }
            };
            for span in spans {
                let faces = match *span {
                    FaceSpan::All => components.as_mut_slice(),
                    FaceSpan::Range(first, last) => components.get_mut(first..=last).ok_or("face assignment outside saved polygon array")?,
                };
                for face in faces {
                    if face.is_some_and(|prior| prior != shading_group) { return Err("overlapping face assignments disagree"); }
                    *face = Some(shading_group);
                }
            }
        }
        for face in &mut components { *face = face.or(default); }
        Ok(components)
    }

    pub(crate) fn geometry_history<'a>(&'a self, shape: &'a MayaNode, cage: &MayaNode) -> Result<Vec<(&'a MayaNode, Option<usize>)>, &'static str> {
        use std::collections::BTreeSet;
        let mut history = Vec::new();
        let mut seen = BTreeSet::new();
        let mut current = shape;
        let mut output_index = None;
        loop {
            if !seen.insert(current.index) || seen.len() > 256 { return Err("cyclic or overdeep cage geometry chain"); }
            let [(source, plug)] = current.geometry_inputs.get(&output_index).map(Vec::as_slice).unwrap_or(&[]) else {
                return Err("missing or ambiguous cage geometry input");
            };
            let source = usize::try_from(*source).ok().and_then(|i| self.nodes.get(i)).ok_or("missing cage geometry node")?;
            if source.index == cage.index && source.kind == "mesh"
                && matches!(plug.as_str(), "w" | "w[0]" | "worldMesh" | "worldMesh[0]" | "o" | "outMesh") {
                return Ok(history);
            }
            output_index = match source.kind.as_str() {
                "groupParts" if matches!(plug.as_str(), "og" | "outputGeometry") => None,
                "skinCluster" | "tweak" => {
                    let index = plug.strip_prefix("og[").or_else(|| plug.strip_prefix("outputGeometry["))
                        .and_then(|suffix| suffix.strip_suffix(']')).and_then(|index| index.parse().ok())
                        .ok_or("unsupported indexed deformer output")?;
                    Some(index)
                }
                _ => return Err("unknown topology on cage geometry chain"),
            };
            history.push((source, output_index));
            current = source;
        }
    }

    /// Resolve the supported surface channels for an exact shading group.
    pub fn diffuse_surface(&self, group: i64) -> Result<MayaDiffuseSurface<'_>, &'static str> {
        let node = |i: i64| usize::try_from(i).ok().and_then(|i| self.nodes.get(i));
        let group_node = node(group).filter(|n| n.kind == "shadingEngine").ok_or("missing shading group")?;
        let [index] = group_node.surface_inputs.as_slice() else { return Err("shading group has no unique surface input"); };
        let shader = node(*index).ok_or("unsupported shading group input")?;
        if !matches!(shader.kind.as_str(), "lambert" | "blinn" | "phong" | "phongE") {
            return Err("unsupported surface shader");
        }
        let texture = match shader.color_inputs.as_slice() {
            [] => None,
            [(index, port)] if matches!(port.as_str(), "oc" | "outColor") => {
                Some(node(*index).filter(|n| n.kind == "file").ok_or("color input is not a direct file texture")?)
            }
            _ => return Err("unsupported or ambiguous shader color inputs"),
        };
        let diffuse = shader.diffuse.unwrap_or(0.8);
        let rgb = if texture.is_some() { [1.; 3] } else { shader.surface_color.unwrap_or([0.5; 3]) };
        let factor = rgb.map(|c| c * diffuse);
        if !(0.0..=1.0).contains(&diffuse) || factor.iter().any(|c| !(0.0..=1.0).contains(c)) {
            return Err("diffuse is outside the editable surface range");
        }
        Ok(MayaDiffuseSurface { group, shader, texture, factor })
    }
}
