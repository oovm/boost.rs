//! Face brightness as an explicit preview parameter.
//!
//! The absorbed preview multiplied each channel by one of six fixed
//! constants chosen by face direction. Those constants are a display
//! preset, not a physical material or a light model, so they no longer
//! live on the mesh: a [`Shading`] strategy is passed in when the preview
//! plan is built, and [`Shading::FixedSixDir`] reproduces the preset
//! byte-for-byte.

use geometry::Rgba;

use crate::mesh::Direction;

/// How a face colour becomes a painted colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shading {
    /// The absorbed preset: +Y `1.0`, -Y `0.45`, +X `0.72`, -X `0.62`,
    /// +Z `0.58`, -Z `0.66`. Named for what it is — six display constants
    /// keyed by direction — never presented as a lighting model.
    FixedSixDir,
    /// One multiplier for every direction.
    Uniform(f32),
}

impl Default for Shading {
    fn default() -> Self {
        Self::FixedSixDir
    }
}

impl Shading {
    /// The brightness multiplier for one direction.
    #[must_use]
    pub fn factor(self, direction: Direction) -> f32 {
        match self {
            Self::FixedSixDir => match direction {
                Direction::PosY => 1.0,
                Direction::NegY => 0.45,
                Direction::PosX => 0.72,
                Direction::NegX => 0.62,
                Direction::PosZ => 0.58,
                Direction::NegZ => 0.66,
            },
            Self::Uniform(value) => value,
        }
    }

    /// Paint one face: channel-wise multiply with truncating `u8`
    /// conversion and alpha forced to `255`. The forced alpha is the
    /// documented preview contract inherited from the source — the preview
    /// is an opaque picture; voxel alpha is not carried into it.
    #[must_use]
    pub fn paint(self, direction: Direction, color: Rgba) -> Rgba {
        let shade = self.factor(direction);
        Rgba([(color.0[0] as f32 * shade) as u8, (color.0[1] as f32 * shade) as u8, (color.0[2] as f32 * shade) as u8, 255])
    }
}

