//! PMX 2.0 layout constants and the value-domain enums this stage evaluates.

/// The four magic bytes every PMX file starts with.
pub const MAGIC: [u8; 4] = *b"PMX ";

/// PMX 2.0 version number read from the header.
pub const VERSION_2_0: f32 = 2.0;
/// PMX 2.1 version number recognized but only partially evaluable in this stage.
pub const VERSION_2_1: f32 = 2.1;

/// Text encoding declared in the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEncoding {
    /// UTF-16 little-endian.
    Utf16Le,
    /// UTF-8.
    Utf8,
}

impl TextEncoding {
    /// Decode the header byte.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Utf16Le),
            1 => Some(Self::Utf8),
            _ => None,
        }
    }
}

/// How one vertex is bound to its skeleton.
///
/// The weights are retained as a raw record; skinning itself is unevaluated in
/// this static stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeformType {
    /// One bone, no weight.
    Bdef1,
    /// Two bones, one blend weight.
    Bdef2,
    /// Four bones, four blend weights.
    Bdef4,
    /// Spherical deformation: two bones, center and normal.
    Sdef,
    /// Dual quaternion deformation: four bones, four weights.
    Qdef,
}

impl DeformType {
    /// Decode the deform type byte.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Bdef1),
            1 => Some(Self::Bdef2),
            2 => Some(Self::Bdef4),
            3 => Some(Self::Sdef),
            4 => Some(Self::Qdef),
            _ => None,
        }
    }
}

/// Sphere (environmental reflection) texture blend mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SphereMode {
    /// No sphere texture.
    None,
    /// Multiplicative sphere map.
    Multiply,
    /// Additive sphere map.
    Additive,
    /// Combined sphere map.
    Combination,
}

impl SphereMode {
    /// Decode the sphere mode byte.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::None),
            1 => Some(Self::Multiply),
            2 => Some(Self::Additive),
            3 => Some(Self::Combination),
            _ => None,
        }
    }
}

/// Whether the toon reference is an independent texture or a shared toon table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToonMode {
    /// Independent per-material toon texture.
    Independent,
    /// Shared toon table entry.
    Shared,
}

impl ToonMode {
    /// Decode the toon flag byte.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Independent),
            1 => Some(Self::Shared),
            _ => None,
        }
    }
}

/// Validate an index size byte: PMX index tables are 1, 2 or 4 bytes wide.
pub fn valid_index_size(size: u8) -> bool {
    matches!(size, 1 | 2 | 4)
}

/// PMX morph record type, by the PMX byte value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MorphType {
    /// Group morph that blends child morphs.
    Group,
    /// Vertex position offset morph.
    Vertex,
    /// Bone translation/rotation offset morph.
    Bone,
    /// Primary UV offset morph.
    Uv0,
    /// Additional UV channel 1 offset morph.
    Uv1,
    /// Additional UV channel 2 offset morph.
    Uv2,
    /// Additional UV channel 3 offset morph.
    Uv3,
    /// Additional UV channel 4 offset morph.
    Uv4,
    /// Material color/parameter morph.
    Material,
    /// Flip (switch) morph.
    Flip,
    /// Impulse morph applied to a rigid body.
    Impulse,
}

impl MorphType {
    /// Decode the morph type byte.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Group),
            1 => Some(Self::Vertex),
            2 => Some(Self::Bone),
            3 => Some(Self::Uv0),
            4 => Some(Self::Uv1),
            5 => Some(Self::Uv2),
            6 => Some(Self::Uv3),
            7 => Some(Self::Uv4),
            8 => Some(Self::Material),
            9 => Some(Self::Flip),
            10 => Some(Self::Impulse),
            _ => None,
        }
    }

    /// Whether this morph is a group-like record that references another morph
    /// by index (group or flip).
    #[must_use]
    pub fn references_morph(self) -> bool {
        matches!(self, Self::Group | Self::Flip)
    }
}

/// PMX rigid body collision shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RigidShape {
    /// Sphere; the size X component is the radius.
    Sphere,
    /// Box; the size components are half-extents.
    Box,
    /// Capsule; the size X is radius and size Y is length.
    Capsule,
}

impl RigidShape {
    /// Decode the shape byte.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Sphere),
            1 => Some(Self::Box),
            2 => Some(Self::Capsule),
            _ => None,
        }
    }
}

/// PMX rigid body follow mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RigidFollowMode {
    /// Body follows the bone directly, no simulation.
    BoneFollow,
    /// Body is simulated only; it does not back-feed the bone.
    Physics,
    /// Simulation back-feeds the attached bone.
    PhysicsWithBone,
}

impl RigidFollowMode {
    /// Decode the follow-mode byte.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::BoneFollow),
            1 => Some(Self::Physics),
            2 => Some(Self::PhysicsWithBone),
            _ => None,
        }
    }
}

/// PMX joint constraint type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JointType {
    /// Spring 6DOF (the PMX 2.0 joint).
    SpringSixDof,
    /// Plain 6DOF.
    SixDof,
    /// Point-to-point.
    PointToPoint,
    /// Cone twist.
    ConeTwist,
    /// Slider.
    Slider,
    /// Hinge.
    Hinge,
}

impl JointType {
    /// Decode the joint type byte.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::SpringSixDof),
            1 => Some(Self::SixDof),
            2 => Some(Self::PointToPoint),
            3 => Some(Self::ConeTwist),
            4 => Some(Self::Slider),
            5 => Some(Self::Hinge),
            _ => None,
        }
    }
}

/// Display-frame referenced record kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// The frame entry references a bone.
    Bone,
    /// The frame entry references a morph.
    Morph,
}

impl FrameKind {
    /// Decode the frame type byte.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Bone),
            1 => Some(Self::Morph),
            _ => None,
        }
    }
}

// --- Bone flag bit positions (two flag bytes in file order) ---

/// Bone flag byte 0, bit 0: tail is a bone index rather than a position offset.
pub const BONE_FLAG0_INDEXED_TAIL: u8 = 1 << 0;
/// Bone flag byte 0, bit 1: rotatable.
pub const BONE_FLAG0_ROTATABLE: u8 = 1 << 1;
/// Bone flag byte 0, bit 2: translatable.
pub const BONE_FLAG0_TRANSLATABLE: u8 = 1 << 2;
/// Bone flag byte 0, bit 3: visible.
pub const BONE_FLAG0_VISIBLE: u8 = 1 << 3;
/// Bone flag byte 0, bit 4: operable.
pub const BONE_FLAG0_ENABLED: u8 = 1 << 4;
/// Bone flag byte 0, bit 5: this bone carries an IK chain.
pub const BONE_FLAG0_IS_IK: u8 = 1 << 5;
/// Bone flag byte 1, bit 0: inherits rotation.
pub const BONE_FLAG1_INHERIT_ROTATION: u8 = 1 << 0;
/// Bone flag byte 1, bit 1: inherits translation.
pub const BONE_FLAG1_INHERIT_TRANSLATION: u8 = 1 << 1;
/// Bone flag byte 1, bit 2: fixed axis.
pub const BONE_FLAG1_FIXED_AXIS: u8 = 1 << 2;
/// Bone flag byte 1, bit 3: local coordinate system.
pub const BONE_FLAG1_LOCAL_COORD: u8 = 1 << 3;
/// Bone flag byte 1, bit 4: physics runs after deform.
pub const BONE_FLAG1_PHYSICS_AFTER: u8 = 1 << 4;
/// Bone flag byte 1, bit 5: external parent deform.
pub const BONE_FLAG1_EXTERNAL_PARENT: u8 = 1 << 5;
