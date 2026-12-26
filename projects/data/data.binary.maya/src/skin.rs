use std::collections::{BTreeMap, BTreeSet};

use crate::{MayaDocument, MayaNode};

/// Raw saved skinCluster values, before projection to any mesh engine.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MayaSkinCluster {
    /// Maya skinning method: classical (0), dual quaternion (1), blend (2).
    pub method: Option<i32>,
    /// Bind geometry matrix in Maya row-vector order.
    pub geometry_matrix: Option<[f64; 16]>,
    /// Saved inverse bind matrices, in Maya row-vector order.
    pub prebind: BTreeMap<usize, [f64; 16]>,
    /// Source vertex index -> logical influence index -> saved weight.
    pub weights: BTreeMap<usize, BTreeMap<usize, f64>>,
    /// Influence matrix plugs wired from source world matrices.
    pub links: BTreeMap<usize, i64>,
    pub(crate) invalid: bool,
    dynamic_bind: bool,
    unsupported_deform: bool,
}

/// One supported linear skin and its exact saved input shape.
pub struct MayaLinearBinding<'a> {
    /// Skin node identity.
    pub cluster: &'a MayaNode,
    /// The supported skinCluster data.
    pub data: &'a MayaSkinCluster,
}

fn indexed<'a>(attr: &'a str, short: &str, long: &str) -> Option<(&'a str, &'a str)> {
    let rest = attr.strip_prefix(short).or_else(|| attr.strip_prefix(long))?;
    rest.split_once(']')
}

fn span(text: &str) -> Result<(usize, usize), &'static str> {
    let index = |v: &str| v.parse::<usize>().ok().filter(|n| *n < 10_000_000).ok_or("invalid skin array index");
    let (a, b) = text.split_once(':').unwrap_or((text, text));
    let (a, b) = (index(a)?, index(b)?);
    if b < a {
        return Err("reversed skin array interval");
    }
    Ok((a, b))
}

pub(crate) fn matrix(values: &[&str]) -> Result<[f64; 16], &'static str> {
    if values.len() != 16 {
        return Err("skin matrix needs sixteen scalars");
    }
    let mut m = [0.; 16];
    for (out, src) in m.iter_mut().zip(values) {
        *out = src.parse::<f64>().ok().filter(|x| x.is_finite()).ok_or("invalid skin matrix scalar")?;
    }
    if [3, 7, 11].into_iter().any(|i| m[i] != 0.) || m[15] != 1. {
        return Err("non-affine skin matrix");
    }
    Ok(m)
}

impl MayaSkinCluster {
    pub(crate) fn read_attr(&mut self, attr: &str, w: &[&str]) -> Result<(), &'static str> {
        match attr {
            "skm" | "skinningMethod" => {
                if w.len() != 1 {
                    return Err("malformed skinning method");
                }
                self.method = Some(w[0].parse().map_err(|_| "malformed skinning method")?);
            }
            "gm" | "geomMatrix" => {
                if self.geometry_matrix.replace(matrix(w)?).is_some() {
                    return Err("duplicate Maya geometry bind matrix");
                }
            }
            "en" | "envelope" if w.len() != 1 || w[0].parse::<f64>().ok() != Some(1.0) => self.unsupported_deform = true,
            "nds" | "nodeState" if w != ["0"] => self.unsupported_deform = true,
            _ if indexed(attr, "pm[", "bindPreMatrix[").is_some() => {
                let (range, end) = indexed(attr, "pm[", "bindPreMatrix[").unwrap();
                let (a, b) = span(range)?;
                if !end.is_empty() || (b - a + 1).checked_mul(16) != Some(w.len()) {
                    return Err("invalid bindPreMatrix span");
                }
                for (i, values) in (a..=b).zip(w.chunks_exact(16)) {
                    if self.prebind.insert(i, matrix(values)?).is_some() {
                        return Err("duplicate bindPreMatrix entry");
                    }
                }
            }
            _ if indexed(attr, "wl[", "weightList[").is_some() => {
                let (range, field) = indexed(attr, "wl[", "weightList[").unwrap();
                let (a, b) = span(range)?;
                if matches!(field, ".w" | ".weights") {
                    let mut words = w.iter().copied();
                    for v in a..=b {
                        let count = words
                            .next()
                            .and_then(|x| x.parse::<usize>().ok())
                            .filter(|n| *n <= 1024)
                            .ok_or("invalid packed Maya weight count")?;
                        for _ in 0..count {
                            let joint = words.next().and_then(|x| x.parse::<usize>().ok()).ok_or("missing Maya weight index")?;
                            let weight = words.next().ok_or("missing Maya weight value")?;
                            self.weight(v, joint, weight)?;
                        }
                    }
                    if words.next().is_some() {
                        return Err("trailing packed Maya weight values");
                    }
                }
                else if let Some((range, end)) = indexed(field, ".w[", ".weights[") {
                    let (j, k) = span(range)?;
                    if a != b || !end.is_empty() || k - j + 1 != w.len() {
                        return Err("invalid sparse Maya weight span");
                    }
                    for (joint, weight) in (j..=k).zip(w.iter().copied()) {
                        self.weight(a, joint, weight)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn weight(&mut self, vertex: usize, joint: usize, text: &str) -> Result<(), &'static str> {
        let w = text.parse::<f64>().ok().filter(|w| (0.0..=1.0).contains(w)).ok_or("invalid Maya skin weight")?;
        let row = self.weights.entry(vertex).or_default();
        if row.insert(joint, w).is_some() {
            return Err("duplicate Maya vertex/influence weight");
        }
        Ok(())
    }
}

pub(crate) fn read_link(node: &mut MayaNode, src: Option<i64>, from: &str, to: &str) {
    if let Some((i, "")) = indexed(to, "ma[", "matrix[") {
        let skin = node.skin.get_or_insert_with(Default::default);
        if let Ok(i) = i.parse::<usize>() {
            if matches!(from, "wm" | "wm[0]" | "worldMatrix" | "worldMatrix[0]") {
                if let Some(src) = src {
                    if skin.links.insert(i, src).is_some() {
                        skin.invalid = true;
                    }
                }
                else {
                    skin.invalid = true;
                }
            }
            else {
                skin.invalid = true;
            }
        }
        else {
            skin.invalid = true;
        }
    }
    else if indexed(to, "pm[", "bindPreMatrix[").is_some()
        || indexed(to, "ipg[", "influenceGeometry[").is_some()
        || indexed(to, "wl[", "weightList[").is_some()
        || matches!(to, "gm" | "geomMatrix" | "en" | "envelope" | "skm" | "skinningMethod" | "nds" | "nodeState" | "uc" | "useComponents")
    {
        node.skin.get_or_insert_with(Default::default).dynamic_bind = true;
    }
}

impl MayaDocument {
    /// Validate a linear binding before publishing an editable rig. Unused
    /// influence slots do not require a transform or prebind matrix.
    pub fn linear_binding<'a>(&'a self, shape: &'a MayaNode, cage: &MayaNode) -> Result<Option<MayaLinearBinding<'a>>, &'static str> {
        if shape.geometry_inputs.is_empty() {
            return Ok(None);
        }
        let history = self.geometry_history(shape, cage)?;
        let mut skin = history.iter().filter(|(n, _)| n.kind == "skinCluster");
        let Some(&(cluster, Some(index))) = skin.next()
        else {
            return Ok(None);
        };
        // The unindexed geometry bind matrix is supported for the first geometry only.
        if index != 0 || skin.next().is_some() {
            return Err("multiple or nonzero-output skin geometry");
        }
        if shape.authored_tweaks || cage.authored_tweaks || history.iter().any(|(node, _)| node.authored_tweaks) {
            return Err("Maya history has saved or driven tweaks");
        }
        let data = cluster.skin.as_ref().ok_or("missing saved skin data")?;
        if data.invalid || data.dynamic_bind {
            return Err("invalid or connected skin binding values");
        }
        if data.unsupported_deform {
            return Err("Maya skin envelope or node state is unsupported");
        }
        match data.method {
            // Maya's own FBX/enum writer stores -1 for the unset default skinning
            // method, which Maya evaluates as classic linear skinning.
            None | Some(0 | -1) => (),
            Some(1 | 2) => return Err("declared Maya skinning method is not classical linear"),
            Some(_) => return Err("unrecognized Maya skinning method"),
        }
        if data.geometry_matrix.is_none() {
            return Err("missing Maya geometry bind matrix");
        }
        let count = cage.mesh.as_ref().ok_or("missing saved skin input mesh")?.vertices.len();
        if data.weights.len() != count || !data.weights.keys().copied().eq(0..count) {
            return Err("Maya weights do not cover saved mesh vertices");
        }
        let mut checked = BTreeSet::new();
        for row in data.weights.values() {
            if (row.values().sum::<f64>() - 1.).abs() > 1e-4 {
                return Err("Maya vertex weights do not sum to one");
            }
            for (&i, _) in row.iter().filter(|(_, w)| **w > 0.) {
                if checked.insert(i) {
                    let node = data.links.get(&i).and_then(|id| self.nodes.get(*id as usize)).ok_or("missing Maya influence connection")?;
                    if node.kind != "joint" || !data.prebind.contains_key(&i) {
                        return Err("missing Maya joint or prebind matrix");
                    }
                }
            }
        }
        Ok(Some(MayaLinearBinding { cluster, data }))
    }
}
