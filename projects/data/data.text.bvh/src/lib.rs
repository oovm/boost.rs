//! Biovision Hierarchy (`BVH`) text parser.
//!
//! Owns the neutral file grammar: joint tree, parent indices, `OFFSET` vectors,
//! declared `CHANNELS` order and per-frame float rows. Target skeleton binding
//! and retargeting belong to downstream consumers, never to this format crate.

#![deny(missing_docs)]

use std::collections::BTreeSet;

use media_types::Error;

/// Maximum accepted input size in bytes.
pub const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
/// Maximum number of joints in one file.
pub const MAX_JOINTS: usize = 8192;
/// Maximum joint nesting depth (root is depth 0).
pub const MAX_DEPTH: usize = 1024;
/// Maximum declared frame count.
pub const MAX_FRAMES: usize = 1_000_000;
/// Maximum number of floats in the motion table.
pub const MAX_TOTAL_FLOATS: usize = 64_000_000;

/// One channel declared by a joint's `CHANNELS` directive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BvhChannel {
    /// X translation channel.
    XPosition,
    /// Y translation channel.
    YPosition,
    /// Z translation channel.
    ZPosition,
    /// Rotation about the X axis, in degrees.
    XRotation,
    /// Rotation about the Y axis, in degrees.
    YRotation,
    /// Rotation about the Z axis, in degrees.
    ZRotation,
}

impl BvhChannel {
    fn from_token(token: &str) -> Result<Self, Error> {
        if token.eq_ignore_ascii_case("xposition") {
            Ok(Self::XPosition)
        } else if token.eq_ignore_ascii_case("yposition") {
            Ok(Self::YPosition)
        } else if token.eq_ignore_ascii_case("zposition") {
            Ok(Self::ZPosition)
        } else if token.eq_ignore_ascii_case("xrotation") {
            Ok(Self::XRotation)
        } else if token.eq_ignore_ascii_case("yrotation") {
            Ok(Self::YRotation)
        } else if token.eq_ignore_ascii_case("zrotation") {
            Ok(Self::ZRotation)
        } else {
            Err(Error::invalid_input(format!("bvh: unknown channel `{token}`")))
        }
    }

    /// Whether this is a position channel.
    #[must_use]
    pub fn is_position(self) -> bool {
        matches!(self, Self::XPosition | Self::YPosition | Self::ZPosition)
    }

    /// Whether this is a rotation channel.
    #[must_use]
    pub fn is_rotation(self) -> bool {
        !self.is_position()
    }

    /// Axis index `0` (X), `1` (Y) or `2` (Z).
    #[must_use]
    pub fn axis(self) -> usize {
        match self {
            Self::XPosition | Self::XRotation => 0,
            Self::YPosition | Self::YRotation => 1,
            Self::ZPosition | Self::ZRotation => 2,
        }
    }
}

/// One BVH joint in parent-before-child order.
#[derive(Debug, Clone, PartialEq)]
pub struct BvhJoint {
    /// Joint name, unique across the file.
    pub name: String,
    /// Parent joint index, or `None` for the root.
    pub parent: Option<usize>,
    /// Static local rest offset from `OFFSET`.
    pub offset: [f32; 3],
    /// Declared channels in exact file order.
    pub channels: Vec<BvhChannel>,
    /// Index of this joint's first channel inside each frame row.
    pub channel_offset: usize,
    /// Optional `End Site` offset in this joint's local space.
    pub end_site: Option<[f32; 3]>,
}

/// A parsed BVH file with its full motion table.
#[derive(Debug, Clone, PartialEq)]
pub struct BvhDocument {
    /// Joints in pre-order, so every parent index is smaller than the child index.
    pub joints: Vec<BvhJoint>,
    /// Root joint index (always `0`).
    pub root: usize,
    /// Declared number of motion frames.
    pub frame_count: usize,
    /// Seconds per frame from `Frame Time`.
    pub frame_time: f32,
    /// Number of channels in every frame row.
    pub channel_count: usize,
    /// Flattened row-major frame values, length `frame_count * channel_count`.
    pub frames: Vec<f32>,
}

impl BvhDocument {
    /// Parses a complete UTF-8 BVH file and rejects any trailing or missing data.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_INPUT_BYTES {
            return Err(Error::invalid_input(format!("bvh: input exceeds {MAX_INPUT_BYTES} byte limit")));
        }
        let text = std::str::from_utf8(bytes).map_err(|err| Error::invalid_input(format!("bvh: input is not UTF-8: {err}")))?;
        // Pad braces so `ROOT hip{` and `}}` split cleanly into standalone tokens.
        let padded = text.replace('{', " { ").replace('}', " } ");
        let tokens: Vec<&str> = padded.split_whitespace().collect();
        let mut cursor = 0usize;
        let mut parser = HierarchyParser { tokens: &tokens, cursor: &mut cursor };
        parser.expect_word_ci("HIERARCHY")?;
        let mut joints: Vec<BvhJoint> = Vec::new();
        let mut flags: Vec<(bool, bool)> = Vec::new();
        let mut names = BTreeSet::new();
        let mut channel_total = 0usize;

        parser.expect_word_ci("ROOT")?;
        let root_name = parser.next_joint_name(&mut names)?;
        let root_index = push_joint(&mut joints, &mut flags, root_name, None, channel_total)?;
        parser.expect_word("{")?;
        let mut open_stack: Vec<usize> = vec![root_index];

        // Iterative hierarchy machine: deep rigs never recurse on the call stack.
        while !open_stack.is_empty() {
            let token = parser.advance()?;
            if token == "}" {
                let closed = open_stack.pop().unwrap_or(0);
                let (has_offset, has_channels) = flags[closed];
                if !has_offset {
                    return Err(Error::invalid_input(format!("bvh: joint `{}` has no OFFSET", joints[closed].name)));
                }
                if !has_channels {
                    return Err(Error::invalid_input(format!("bvh: joint `{}` has no CHANNELS", joints[closed].name)));
                }
                continue;
            }
            if open_stack.is_empty() {
                return Err(Error::invalid_input(format!("bvh: token `{token}` appears after root closed")));
            }
            let current = *open_stack.last().unwrap_or(&0);
            if token.eq_ignore_ascii_case("OFFSET") {
                if flags[current].0 {
                    return Err(Error::invalid_input(format!("bvh: joint `{}` declares OFFSET twice", joints[current].name)));
                }
                let mut offset = [0.0; 3];
                for slot in &mut offset {
                    *slot = parser.next_finite_f32("OFFSET component")?;
                }
                joints[current].offset = offset;
                flags[current].0 = true;
            } else if token.eq_ignore_ascii_case("CHANNELS") {
                if flags[current].1 {
                    return Err(Error::invalid_input(format!("bvh: joint `{}` declares CHANNELS twice", joints[current].name)));
                }
                let count = parser.next_usize("CHANNELS count")?;
                if count > 6 {
                    return Err(Error::invalid_input(format!("bvh: joint `{}` declares {count} channels (max 6)", joints[current].name)));
                }
                joints[current].channel_offset = channel_total;
                let start = joints[current].channels.len();
                for _ in 0..count {
                    let ctoken = parser.advance()?;
                    let channel = BvhChannel::from_token(ctoken)?;
                    if joints[current].channels[start..].contains(&channel) {
                        return Err(Error::invalid_input(format!("bvh: joint `{}` repeats channel `{ctoken}`", joints[current].name)));
                    }
                    joints[current].channels.push(channel);
                }
                channel_total += count;
                flags[current].1 = true;
            } else if token.eq_ignore_ascii_case("JOINT") {
                if open_stack.len() > MAX_DEPTH {
                    return Err(Error::invalid_input(format!("bvh: joint nesting exceeds depth {MAX_DEPTH}")));
                }
                let child_name = parser.next_joint_name(&mut names)?;
                let child = push_joint(&mut joints, &mut flags, child_name, Some(current), channel_total)?;
                parser.expect_word("{")?;
                open_stack.push(child);
            } else if token.eq_ignore_ascii_case("End") {
                parser.expect_word_ci("Site")?;
                parser.expect_word("{")?;
                parser.expect_word_ci("OFFSET")?;
                if joints[current].end_site.is_some() {
                    return Err(Error::invalid_input(format!("bvh: joint `{}` declares End Site twice", joints[current].name)));
                }
                let mut end_site = [0.0; 3];
                for slot in &mut end_site {
                    *slot = parser.next_finite_f32("End Site OFFSET")?;
                }
                joints[current].end_site = Some(end_site);
                parser.expect_word("}")?;
            } else {
                return Err(Error::invalid_input(format!("bvh: unexpected token `{token}` inside joint `{}`", joints[current].name)));
            }
        }
        let root = 0usize;
        parser.expect_word_ci("MOTION")?;

        parser.expect_word_ci("Frames:")?;
        let frame_count = parser.next_usize("Frames")?;
        if frame_count == 0 || frame_count > MAX_FRAMES {
            return Err(Error::invalid_input(format!("bvh: Frames count {frame_count} is outside 1..={MAX_FRAMES}")));
        }
        parser.expect_word_ci("Frame")?;
        parser.expect_word_ci("Time:")?;
        let frame_time = parser.next_finite_f32("Frame Time")?;
        if frame_time <= 0.0 || frame_time >= 3600.0 {
            return Err(Error::invalid_input(format!("bvh: Frame Time {frame_time} is outside (0, 3600)")));
        }
        if channel_total == 0 {
            return Err(Error::invalid_input("bvh: no channels declared in hierarchy"));
        }
        let expected_floats = frame_count
            .checked_mul(channel_total)
            .ok_or_else(|| Error::invalid_input("bvh: frame table size overflows"))?;
        if expected_floats > MAX_TOTAL_FLOATS {
            return Err(Error::invalid_input(format!("bvh: motion table exceeds {MAX_TOTAL_FLOATS} floats")));
        }
        let remaining = tokens.len().saturating_sub(*parser.cursor);
        if remaining != expected_floats {
            return Err(Error::invalid_input(format!(
                "bvh: motion table has {remaining} floats, expected {expected_floats} ({frame_count} frames x {channel_total} channels)"
            )));
        }
        let mut frames = Vec::with_capacity(expected_floats);
        for token in &tokens[*parser.cursor..] {
            frames.push(parse_f32_token(token, "motion value")?);
        }
        Ok(Self { joints, root, frame_count, frame_time, channel_count: channel_total, frames })
    }

    /// Finds a joint index by exact, case-sensitive name.
    #[must_use]
    pub fn joint_by_name(&self, name: &str) -> Option<usize> {
        self.joints.iter().position(|joint| joint.name == name)
    }

    /// Returns frame row `index` (length `channel_count`).
    pub fn frame(&self, index: usize) -> Result<&[f32], Error> {
        if index >= self.frame_count {
            return Err(Error::invalid_input(format!("bvh: frame index {index} out of range 0..{}", self.frame_count)));
        }
        let start = index * self.channel_count;
        Ok(&self.frames[start..start + self.channel_count])
    }

    /// Computes a joint's local position from one frame row: a declared position
    /// channel overrides its axis, and an undeclared axis falls back to `OFFSET`.
    pub fn local_position(&self, joint: usize, row: &[f32]) -> Result<[f32; 3], Error> {
        let entry = self.joints.get(joint).ok_or_else(|| Error::invalid_input(format!("bvh: joint index {joint} out of range")))?;
        if row.len() != self.channel_count {
            return Err(Error::invalid_input(format!("bvh: frame row has {} values, expected {}", row.len(), self.channel_count)));
        }
        let mut position = entry.offset;
        for (offset_in_joint, channel) in entry.channels.iter().enumerate() {
            if channel.is_position() {
                position[channel.axis()] = row[entry.channel_offset + offset_in_joint];
            }
        }
        Ok(position)
    }

    /// Returns `(axis, degrees)` pairs for every rotation channel in exact
    /// declaration order. Composing `q_total = q_total * Q(axis, deg)` in this
    /// order builds `q_c1 * q_c2 * ... * q_ck` (each later channel in local frame).
    pub fn local_rotations(&self, joint: usize, row: &[f32]) -> Result<Vec<(usize, f32)>, Error> {
        let entry = self.joints.get(joint).ok_or_else(|| Error::invalid_input(format!("bvh: joint index {joint} out of range")))?;
        if row.len() != self.channel_count {
            return Err(Error::invalid_input(format!("bvh: frame row has {} values, expected {}", row.len(), self.channel_count)));
        }
        let mut rotations = Vec::new();
        for (offset_in_joint, channel) in entry.channels.iter().enumerate() {
            if channel.is_rotation() {
                rotations.push((channel.axis(), row[entry.channel_offset + offset_in_joint]));
            }
        }
        Ok(rotations)
    }
}

fn parse_f32_token(token: &str, label: &str) -> Result<f32, Error> {
    let value: f32 = token.parse().map_err(|_| Error::invalid_input(format!("bvh: invalid {label} `{token}`")))?;
    if !value.is_finite() {
        return Err(Error::invalid_input(format!("bvh: non-finite {label} `{token}`")));
    }
    Ok(value)
}

fn push_joint(
    joints: &mut Vec<BvhJoint>,
    flags: &mut Vec<(bool, bool)>,
    name: String,
    parent: Option<usize>,
    channel_total: usize,
) -> Result<usize, Error> {
    if joints.len() >= MAX_JOINTS {
        return Err(Error::invalid_input(format!("bvh: joint count exceeds {MAX_JOINTS}")));
    }
    let index = joints.len();
    joints.push(BvhJoint {
        name,
        parent,
        offset: [0.0; 3],
        channels: Vec::new(),
        channel_offset: channel_total,
        end_site: None,
    });
    flags.push((false, false));
    Ok(index)
}

struct HierarchyParser<'a> {
    tokens: &'a [&'a str],
    cursor: &'a mut usize,
}

impl<'a> HierarchyParser<'a> {
    fn advance(&mut self) -> Result<&'a str, Error> {
        let token = self.tokens.get(*self.cursor).copied().ok_or_else(|| Error::invalid_input("bvh: unexpected end of tokens"))?;
        *self.cursor += 1;
        Ok(token)
    }

    fn expect_word(&mut self, expected: &str) -> Result<(), Error> {
        let token = self.advance()?;
        if token == expected {
            Ok(())
        } else {
            Err(Error::invalid_input(format!("bvh: expected `{expected}`, found `{token}`")))
        }
    }

    fn expect_word_ci(&mut self, expected: &str) -> Result<(), Error> {
        let token = self.advance()?;
        if token.eq_ignore_ascii_case(expected) {
            Ok(())
        } else {
            Err(Error::invalid_input(format!("bvh: expected `{expected}`, found `{token}`")))
        }
    }

    fn next_finite_f32(&mut self, label: &str) -> Result<f32, Error> {
        let token = self.advance()?;
        parse_f32_token(token, label)
    }

    fn next_usize(&mut self, label: &str) -> Result<usize, Error> {
        let token = self.advance()?;
        let parsed: u64 = token.parse().map_err(|_| Error::invalid_input(format!("bvh: invalid integer {label} `{token}`")))?;
        usize::try_from(parsed).map_err(|_| Error::invalid_input(format!("bvh: {label} `{token}` does not fit usize")))
    }

    fn next_joint_name(&mut self, names: &mut BTreeSet<String>) -> Result<String, Error> {
        let token = self.advance()?;
        if token == "{" || token == "}" {
            return Err(Error::invalid_input(format!("bvh: invalid joint name `{token}`")));
        }
        if !names.insert(token.to_string()) {
            return Err(Error::invalid_input(format!("bvh: duplicate joint name `{token}`")));
        }
        Ok(token.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
HIERARCHY
ROOT hip
{
    OFFSET 0 0 0
    CHANNELS 6 Xposition Yposition Zposition Zrotation Yrotation Xrotation
    JOINT spine
    {
        OFFSET 0 20 0
        CHANNELS 4 Yposition Xrotation Yrotation Zrotation
        End Site
        {
            OFFSET 0 10 2
        }
    }
}
MOTION
Frames: 2
Frame Time: 0.025
0 100 200 10 20 30   5 7 8 9
1 110 210 -10 -20 -30   6 11 12 13
";

    #[test]
    fn parses_tree_offsets_channels_end_site_and_frames() {
        let doc = BvhDocument::parse(SAMPLE.as_bytes()).expect("valid sample");
        assert_eq!(doc.root, 0);
        assert_eq!(doc.joints.len(), 2);
        assert_eq!(doc.frame_count, 2);
        assert!((doc.frame_time - 0.025).abs() < 1e-7);
        assert_eq!(doc.channel_count, 10);
        let child = &doc.joints[1];
        assert_eq!(child.name, "spine");
        assert_eq!(child.parent, Some(0));
        assert_eq!(child.offset, [0.0, 20.0, 0.0]);
        assert_eq!(child.channel_offset, 6);
        assert_eq!(child.end_site, Some([0.0, 10.0, 2.0]));
        assert_eq!(child.channels, [BvhChannel::YPosition, BvhChannel::XRotation, BvhChannel::YRotation, BvhChannel::ZRotation]);
        assert_eq!(doc.joint_by_name("spine"), Some(1));
        assert_eq!(doc.joint_by_name("Spine"), None);

        let row0 = doc.frame(0).expect("row 0");
        assert_eq!(doc.local_position(0, row0).expect("root pos"), [0.0, 100.0, 200.0]);
        assert_eq!(doc.local_position(1, row0).expect("child pos"), [0.0, 5.0, 0.0]);
        assert_eq!(
            doc.local_rotations(0, row0).expect("root rot"),
            [(2, 10.0), (1, 20.0), (0, 30.0)]
        );
        assert_eq!(
            doc.local_rotations(1, row0).expect("child rot"),
            [(0, 7.0), (1, 8.0), (2, 9.0)]
        );
        assert_eq!(doc.local_rotations(0, doc.frame(1).expect("row 1")).expect("rot1"), [(2, -10.0), (1, -20.0), (0, -30.0)]);
        assert!(doc.frame(2).is_err());
        assert!(doc.local_position(5, row0).is_err());
        assert!(doc.local_position(0, &row0[..3]).is_err());
    }

    #[test]
    fn keywords_are_case_insensitive_and_braces_may_touch_tokens() {
        let text = "\
hierarchy
root Hip{
offset 1 2 3
channels 6 xposition yposition zposition xrotation yrotation zrotation
joint Arm
{
OFFSET 4 0 0
CHANNELS 3 yrotation zrotation xrotation
}
}
motion
frames: 1
frame time: 0.0333333
10 20 30 1 2 3  4 5 6";
        let doc = BvhDocument::parse(text.as_bytes()).expect("case-insensitive");
        assert_eq!(doc.joint_by_name("Hip"), Some(0));
        assert_eq!(doc.local_position(0, doc.frame(0).expect("row")).expect("pos"), [10.0, 20.0, 30.0]);
        assert_eq!(doc.local_rotations(1, doc.frame(0).expect("row")).expect("rot"), [(1, 4.0), (2, 5.0), (0, 6.0)]);
    }

    fn motion_of(hierarchy: &str, frames: &str) -> String {
        format!("{hierarchy}\nMOTION\n{frames}")
    }

    fn valid_one_joint_hierarchy() -> String {
        "HIERARCHY\nROOT r\n{\nOFFSET 0 1 0\nCHANNELS 3 Xrotation Yrotation Zrotation\n}".to_string()
    }

    #[test]
    fn rejects_malformed_structure_and_motion_rows() {
        let good_h = valid_one_joint_hierarchy();
        assert!(BvhDocument::parse(&[0xff, 0xfe, b'H']).is_err());
        assert!(BvhDocument::parse(motion_of("ROOT r {}", "Frames: 1 Frame Time: 0.02 0 0 0").as_bytes()).is_err());
        assert!(BvhDocument::parse(motion_of(&good_h, "Frames: 1 Frame Time: 0.02 0 0").as_bytes()).is_err());
        assert!(BvhDocument::parse(motion_of(&good_h, "Frames: 1 Frame Time: 0.02 0 0 0 99").as_bytes()).is_err());
        assert!(BvhDocument::parse(motion_of(&good_h, "Frames: 0 Frame Time: 0.02").as_bytes()).is_err());
        assert!(BvhDocument::parse(motion_of(&good_h, "Frames: 2.5 Frame Time: 0.02 0 0 0 0 0 0").as_bytes()).is_err());
        assert!(BvhDocument::parse(motion_of(&good_h, "Frames: 1 Frame Time: 0 0 0 0").as_bytes()).is_err());
        assert!(BvhDocument::parse(motion_of(&good_h, "Frames: 1 Frame Time: -0.02 0 0 0").as_bytes()).is_err());
        assert!(BvhDocument::parse(motion_of(&good_h, "Frames: 1 Frame Time: 0.02 NaN 0 0").as_bytes()).is_err());
        assert!(BvhDocument::parse(motion_of(&good_h, "Frames: 1 Frame Time: 0.02 inf 0 0").as_bytes()).is_err());
        assert!(BvhDocument::parse(motion_of(&good_h, "Frames 1 Frame Time: 0.02 0 0 0").as_bytes()).is_err());

        // Missing OFFSET, missing CHANNELS, duplicate channel, CHANNELS > 6, unknown channel, NaN offset.
        for bad in [
            "HIERARCHY\nROOT r\n{\nCHANNELS 3 Xrotation Yrotation Zrotation\n}",
            "HIERARCHY\nROOT r\n{\nOFFSET 0 0 0\n}",
            "HIERARCHY\nROOT r\n{\nOFFSET 0 0 0\nCHANNELS 3 Xrotation Xrotation Yrotation\n}",
            "HIERARCHY\nROOT r\n{\nOFFSET 0 0 0\nCHANNELS 7 Xrotation Yrotation Zrotation Xposition Yposition Zposition Xrotation\n}",
            "HIERARCHY\nROOT r\n{\nOFFSET 0 0 0\nCHANNELS 1 wrotation\n}",
            "HIERARCHY\nROOT r\n{\nOFFSET 0 NaN 0\nCHANNELS 1 Xrotation\n}",
            "HIERARCHY\nROOT r\n{\nOFFSET 0 0 0\nCHANNELS 1 Xrotation\nCHANNELS 1 Yrotation\n}",
            "HIERARCHY\nROOT r\n{\nOFFSET 0 0 0\nOFFSET 1 0 0\nCHANNELS 1 Xrotation\n}",
            "HIERARCHY\nROOT r\n{\nOFFSET 0 0 0\nCHANNELS 1 Xrotation\nJOINT a\n{\nOFFSET 0 1 0\nCHANNELS 1 Xrotation\nJOINT a\n{\nOFFSET 0 1 0\nCHANNELS 1 Xrotation\n}\n}\n}",
            "HIERARCHY\nROOT r\n{\nOFFSET 0 0 0\nCHANNELS 1 Xrotation\nEnd Site { OFFSET 0 1 0 } End Site { OFFSET 0 2 0 }\n}",
            "HIERARCHY\nROOT r\n{\nOFFSET 0 0 0\nCHANNELS 1 Xrotation\n",
        ] {
            let text = motion_of(bad, "Frames: 1 Frame Time: 0.02 0 0 0");
            assert!(BvhDocument::parse(text.as_bytes()).is_err(), "must reject: {bad}");
        }
        // Two roots are rejected because second ROOT token appears where MOTION is expected.
        let two_roots = "HIERARCHY\nROOT a { OFFSET 0 0 0 CHANNELS 1 Xrotation } ROOT b { OFFSET 0 0 0 CHANNELS 1 Xrotation } MOTION Frames: 1 Frame Time: 0.02 0";
        assert!(BvhDocument::parse(two_roots.as_bytes()).is_err());
        // Zero total channels is rejected.
        let no_channels = "HIERARCHY\nROOT r { OFFSET 0 0 0 CHANNELS 0 } MOTION Frames: 1 Frame Time: 0.02";
        assert!(BvhDocument::parse(no_channels.as_bytes()).is_err());
    }

    #[test]
    fn enforces_nesting_depth_budget_without_overflow() {
        // Build a well-formed deep chain.
        let mut chain = String::from("HIERARCHY\n");
        for i in 0..(MAX_DEPTH + 3) {
            let kind = if i == 0 { "ROOT" } else { "JOINT" };
            chain.push_str(&format!("{kind} j{i}\n{{\nOFFSET 0 1 0\nCHANNELS 1 Xrotation\n"));
        }
        for _ in 0..(MAX_DEPTH + 3) {
            chain.push_str("}\n");
        }
        chain.push_str("MOTION\nFrames: 1\nFrame Time: 0.02\n");
        for _ in 0..(MAX_DEPTH + 3) {
            chain.push_str("0 ");
        }
        assert!(BvhDocument::parse(chain.as_bytes()).is_err());
    }
}
