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
    /// Component or additional instance memberships not used as whole-object assignments.
    pub has_partial_surface: bool,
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
    /// Maya intermediate shape; retained as a possible authoring cage.
    pub intermediate: bool,
    /// Whether the node is authored visible.
    pub visible: Option<bool>,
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

/// A whole-object diffuse surface suitable for a neutral material preview.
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
    /// Resolve the supported whole-object shading path without choosing an arbitrary
    /// shading group or treating a component membership as the entire mesh.
    pub fn diffuse_surface(&self, mesh: &MayaNode) -> Result<Option<MayaDiffuseSurface<'_>>, &'static str> {
        if mesh.has_partial_surface { return Err("component or nonzero-instance shading assignment"); }
        let group = match mesh.surface_groups.as_slice() {
            [] => return Ok(None),
            [group] => *group,
            _ => return Err("multiple whole-object shading assignments"),
        };
        let node = |i: i64| usize::try_from(i).ok().and_then(|i| self.nodes.get(i));
        let group_node = node(group).ok_or("missing shading group")?;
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
        Ok(Some(MayaDiffuseSurface { group, shader, texture, factor }))
    }
}
