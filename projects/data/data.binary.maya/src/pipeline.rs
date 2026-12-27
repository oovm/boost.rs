//! Maya carrier probe and ASCII scene import.
//!
//! The ASCII reader extracts the node graph, parent/name records, attribute
//! connections, numeric attributes, NURBS curve definitions and source
//! `animCurve*` records. `import_maya` itself returns a static snapshot and lists
//! what it does not evaluate in the loss report; source curve evaluation is
//! available separately through `MayaAnimEvaluator`. The binary `.mb` reverse
//! format is recognized but rejected with a deterministic unsupported-version
//! diagnostic; it is never fake-parsed.

use data_binary_asset::{AssetCode, AssetError, AxisFrame, BuildMode, LossEntry, LossReport, SourceMapping, UnevaluatedSection, normalize_uri};

use crate::{
    ascii::{split_statements, tokenize},
    model::{MayaAnimCurve, MayaAttrLink, MayaConnection, MayaDocument, MayaKind, MayaMeshRecord, MayaNode, MayaNurbsCurve, MayaTexture, MayaTransform},
};

const PREFIX: &str = "maya";

/// Probe the carrier without parsing the scene graph.
pub fn probe(bytes: &[u8]) -> Result<MayaKind, AssetError> {
    // The ASCII carrier begins with a fixed plain-ASCII header; match it on the
    // raw bytes first so a later non-UTF8 name/path cannot push the whole scene
    // into the binary branch.
    const ASCII_PREFIX: &[u8] = b"//Maya ASCII";
    if bytes.starts_with(ASCII_PREFIX) {
        return Ok(MayaKind::Ascii);
    }
    let Ok(text) = std::str::from_utf8(bytes)
    else {
        return probe_binary(bytes);
    };
    let trimmed = text.trim_start();
    if trimmed.starts_with("//Maya ASCII") {
        return Ok(MayaKind::Ascii);
    }
    if text.chars().any(|c| c == '\0') {
        return probe_binary(bytes);
    }
    Err(AssetError::fatal(PREFIX, AssetCode::MagicMismatch, "bytes are neither a Maya ASCII scene nor a Maya binary file").at_offset(0))
}

fn probe_binary(bytes: &[u8]) -> Result<MayaKind, AssetError> {
    // Maya `.mb` is a proprietary reverse-engineered binary container. This
    // stage only identifies the binary carrier; structure/version evaluation
    // is deferred and must not be faked.
    let has_nul = bytes.contains(&0);
    if has_nul || bytes.len() > 4 {
        Ok(MayaKind::Binary)
    }
    else {
        Err(AssetError::fatal(PREFIX, AssetCode::MagicMismatch, "bytes are not a recognizable Maya carrier").at_offset(0))
    }
}

fn parse_version(text: &str) -> String {
    let header = text.lines().find(|line| line.contains("Maya ASCII")).unwrap_or_default();
    header.chars().filter(|c| c.is_ascii_digit()).collect()
}

/// Drop full-line `//` comments so a comment header cannot glue onto the
/// following statement when the header line has no statement separator.
/// Import one Maya scene from in-memory bytes.
///
/// Returns a deterministic `UnsupportedVersion` diagnostic for a `.mb` binary;
/// only the ASCII carrier is parsed into a document.
pub fn import_maya(bytes: &[u8], mode: BuildMode) -> Result<MayaDocument, AssetError> {
    if bytes.len() > 512 * 1024 * 1024 {
        return Err(AssetError::fatal(PREFIX, AssetCode::BudgetExceeded, "Maya input exceeds 512 MiB"));
    }
    let kind = probe(bytes)?;
    match kind {
        MayaKind::Binary => crate::binary::import(bytes, mode),
        MayaKind::Ascii => {
            let declared_936 = bytes.split(|&b| b == b'\n').take(16).any(|line| line.starts_with(b"//Codeset: 936"));
            let text = if declared_936 {
                encoding_rs::GBK.decode_without_bom_handling_and_without_replacement(bytes)
            }
            else {
                std::str::from_utf8(bytes).ok().map(std::borrow::Cow::Borrowed)
            }
            .ok_or_else(|| AssetError::fatal(PREFIX, AssetCode::EncodingInvalid, "cannot decode the declared Maya ASCII codeset"))?;
            parse_ascii(&text, mode)
        }
    }
}

fn parse_ascii(text: &str, mode: BuildMode) -> Result<MayaDocument, AssetError> {
    use std::collections::BTreeMap;
    let version = parse_version(text);
    let clean = text.lines().filter(|line| !line.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
    let mut nodes = Vec::<MayaNode>::new();
    let mut current = None::<usize>;
    let mut builders = BTreeMap::<usize, Rows>::new();
    let mut names = BTreeMap::<String, Option<usize>>::new();
    let mut paths = Vec::<String>::new();
    let mut textures = Vec::new();
    let mut connections = Vec::new();
    let mut attr_links = Vec::new();
    let mut soft = Vec::new();
    let mut millimetres = 10.0;
    let mut fps = 24.0_f64;
    let mut radians = false;
    let mut z_up = false;
    let mut curve_drafts = BTreeMap::<usize, CurveDraft>::new();
    for s in split_statements(&clean) {
        let s = s.trim();
        let cmd = s.split_whitespace().next().unwrap_or_default();
        if !matches!(cmd, "createNode" | "connectAttr" | "file" | "setAttr" | "select" | "currentUnit" | "upAxis" | "addAttr") {
            continue;
        }
        let t = tokenize(s);
        match cmd {
            "createNode" => {
                let index = nodes.len();
                let mut n = parse_create_node(&t, index as i64);
                if let Some(parent) = n.parent.as_mut() {
                    if let Some(Some(i)) = names.get(parent.as_str()) {
                        parent.clone_from(&paths[*i]);
                    }
                    else if !parent.starts_with('|') {
                        *parent = format!("|{parent}");
                    }
                }
                let full = format!("{}|{}", n.parent.as_deref().unwrap_or_default(), n.name);
                names.entry(full.clone()).and_modify(|v| *v = None).or_insert(Some(index));
                names.entry(n.name.clone()).and_modify(|v| *v = None).or_insert(Some(index));
                paths.push(full);
                nodes.push(n);
                current = Some(index);
            }
            "select" => current = t.last().and_then(|s| names.get(s)).copied().flatten(),
            "currentUnit" => {
                if let Some(v) = flag_value(&t, "-l").or_else(|| flag_value(&t, "-linear")) {
                    millimetres = match v.as_str() {
                        "mm" | "millimeter" => 1.,
                        "cm" | "centimeter" => 10.,
                        "m" | "meter" => 1000.,
                        "km" | "kilometer" => 1000000.,
                        "in" | "inch" => 25.4,
                        "ft" | "foot" => 304.8,
                        "yd" | "yard" => 914.4,
                        _ => return Err(AssetError::fatal(PREFIX, AssetCode::UnsupportedVersion, format!("unknown Maya linear unit {v}"))),
                    };
                }
                radians = flag_value(&t, "-a").or_else(|| flag_value(&t, "-angle")).is_some_and(|v| matches!(v.as_str(), "rad" | "radian"));
                if let Some(v) = flag_value(&t, "-t").or_else(|| flag_value(&t, "-time")) {
                    fps = parse_time_fps(&v).unwrap_or(fps);
                }
            }
            "upAxis" => z_up = flag_value(&t, "-ax").or_else(|| flag_value(&t, "-axis")).as_deref() == Some("z"),
            "connectAttr" => {
                let names: Vec<_> = t.iter().skip(1).filter(|s| !s.starts_with('-') && s.contains('.')).collect();
                if names.len() == 2 {
                    connections.push(MayaConnection { source: names[0].clone(), destination: names[1].clone() });
                }
            }
            "file" => {
                if let Some(path) = flag_value(&t, "-name") {
                    add_texture(&mut textures, path)?;
                }
            }
            "addAttr" => {
                if let (Some(sn), Some(dv)) = (flag_value(&t, "-sn"), flag_value(&t, "-dv")) {
                    if let Ok(value) = dv.parse::<f64>() {
                        if value.is_finite() {
                            if let Some(i) = current {
                                nodes[i].attr_values.entry(sn).or_insert_with(|| vec![value]);
                            }
                        }
                    }
                }
            }
            "setAttr" => {
                let Some((j, target)) = t
                    .iter()
                    .enumerate()
                    .skip(1)
                    .find(|(_, v)| v.contains('.') && v.chars().next().is_some_and(|c| c == '.' || c.is_alphabetic()) && !v.starts_with(".."))
                    .filter(|(_, v)| !v.starts_with('/') && !v.contains('/'))
                else {
                    continue;
                };
                let Some((node, attr)) = target.split_once('.')
                else {
                    continue;
                };
                let Some(i) = (if node.is_empty() { current } else { names.get(node).copied().flatten() })
                else {
                    continue;
                };
                let mut words = Vec::new();
                let mut skip = false;
                for v in t.iter().skip(j + 1) {
                    if skip {
                        skip = false;
                        continue;
                    }
                    if ["-type", "-s", "-size", "-k", "-keyable", "-l", "-lock", "-cb", "-channelBox", "-ch", "-capacityHint"]
                        .contains(&v.as_str())
                    {
                        skip = true;
                        continue;
                    }
                    words.push(v.as_str());
                }
                if words.is_empty() {
                    continue;
                }
                let n = &mut nodes[i];
                if n.kind == "nurbsCurve" && matches!(attr, "cc" | "create" | "curveData") {
                    if let Some(curve) = parse_nurbs_curve(&words) {
                        n.nurbs_curve = Some(curve);
                    }
                    continue;
                }
                if n.kind.starts_with("animCurve") {
                    let draft = curve_drafts.entry(i).or_default();
                    let nums: Option<Vec<f64>> = words.iter().map(|w| w.parse::<f64>().ok()).collect();
                    match attr.split('[').next().unwrap_or(attr) {
                        "ktv" | "keyTimeValue" => {
                            if let Some((start, _)) = attr_range(attr, "ktv", "keyTimeValue") {
                                if let Some(vals) = &nums {
                                    if vals.len() % 2 == 0 {
                                        for (k, pair) in vals.chunks_exact(2).enumerate() {
                                            if pair[0].is_finite() && pair[1].is_finite() {
                                                draft.keys.insert(start + k, (pair[0], pair[1]));
                                            }
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                        "kit" | "keyTanInType" | "kot" | "keyTanOutType" => {
                            let is_in = attr.starts_with("kit") || attr.starts_with("keyTanIn");
                            let (s, l) = if is_in { ("kit", "keyTanInType") } else { ("kot", "keyTanOutType") };
                            if let (Some((start, _)), Some(vals)) = (attr_range(attr, s, l), &nums) {
                                for (k, v) in vals.iter().enumerate() {
                                    if v.is_finite() {
                                        let map = if is_in { &mut draft.kit } else { &mut draft.kot };
                                        map.insert(start + k, *v as i32);
                                    }
                                }
                            }
                            continue;
                        }
                        "kix" | "kiy" | "kox" | "koy" | "keyTanInX" | "keyTanInY" | "keyTanOutX" | "keyTanOutY" => {
                            let (s, l) = match attr.split('[').next().unwrap_or(attr) {
                                "kix" => ("kix", "keyTanInX"),
                                "kiy" => ("kiy", "keyTanInY"),
                                "kox" => ("kox", "keyTanOutX"),
                                _ => ("koy", "keyTanOutY"),
                            };
                            if let (Some((start, _)), Some(vals)) = (attr_range(attr, s, l), &nums) {
                                for (k, v) in vals.iter().enumerate() {
                                    if v.is_finite() {
                                        let map = match s {
                                            "kix" => &mut draft.kix,
                                            "kiy" => &mut draft.kiy,
                                            "kox" => &mut draft.kox,
                                            _ => &mut draft.koy,
                                        };
                                        map.insert(start + k, *v);
                                    }
                                }
                            }
                            continue;
                        }
                        _ => {}
                    }
                    let first = words.first().and_then(|w| w.parse::<i32>().ok());
                    match attr {
                        "tan" | "tangentType" => draft.tan = first,
                        "pre" | "preInfinity" => draft.pre = first,
                        "pst" | "postInfinity" => draft.pst = first,
                        "wgt" | "weightedTangents" => draft.weighted = boolean(words[0]) == Some(true),
                        _ => {}
                    }
                }
                if n.kind != "mesh" && words.len() <= 64 {
                    if let Some(mut vals) = words.iter().map(|w| w.parse::<f64>().ok()).collect::<Option<Vec<f64>>>() {
                        if vals.iter().all(|v| v.is_finite()) {
                            if radians {
                                if matches!(attr, "r" | "rotate" | "rotation" | "rx" | "ry" | "rz" | "rotateX" | "rotateY" | "rotateZ" | "jo" | "jointOrient" | "jox" | "joy" | "joz" | "jointOrientX" | "jointOrientY" | "jointOrientZ") {
                                    for v in &mut vals {
                                        *v = v.to_degrees();
                                    }
                                }
                            }
                            n.attr_values.insert(attr.to_owned(), vals);
                        }
                    }
                }
                match attr {
                    "t" | "translate" | "r" | "rotate" | "rotation" | "s" | "scale" => {
                        if words.len() != 3 {
                            continue;
                        }
                        let p = triple(&words)?;
                        let tr = n.transform.get_or_insert_with(MayaTransform::default);
                        match attr {
                            "t" | "translate" => tr.translation = Some(p),
                            "r" | "rotate" | "rotation" => tr.rotation = Some(if radians { p.map(f32::to_degrees) } else { p }),
                            _ => tr.scale = Some(p),
                        }
                    }
                    "tx" | "ty" | "tz" | "rx" | "ry" | "rz" | "sx" | "sy" | "sz"
                    | "translateX" | "translateY" | "translateZ" | "rotateX" | "rotateY" | "rotateZ" | "scaleX" | "scaleY" | "scaleZ"
                    | "sh" | "shear" | "ro" | "rotateOrder" | "ra" | "rotateAxis" | "rpt" | "rotatePivotTranslate"
                    | "rp" | "rotatePivot" | "spt" | "scalePivotTranslate" | "sp" | "scalePivot"
                    | "it" | "inheritsTransform" | "opm" | "offsetParentMatrix" if n.kind == "transform" => n.non_trs_transform = true,
                    "io" | "intermediateObject" => n.intermediate = boolean(words[0]) == Some(true),
                    "v" | "visibility" if n.kind == "mesh" || n.kind == "transform" => n.visible = boolean(words[0]),
                    "ftn" | "fileTextureName" if n.kind == "file" => {
                        let path = words[0].to_owned();
                        n.file_uri = Some(path.clone());
                        if normalize_uri(PREFIX, &path).is_ok() {
                            add_texture(&mut textures, path)?;
                        }
                    }
                    "ic" | "inputComponents" if n.kind == "groupParts" => {
                        n.group_parts_faces = face_spans(&words);
                    }
                    "bps" | "bindPose" if n.kind == "joint" => {
                        n.joint_bind = crate::skin::matrix(&words).ok();
                    }
                    _ if (n.kind == "tweak" && !matches!(attr, "ihi" | "isHistoricallyInteresting"))
                        || (n.kind == "mesh" && matches!(attr.split(['[', '.']).next(), Some("pt" | "pnts" | "twl" | "tweakLocation"))) => {
                        if words.iter().any(|w| w.parse::<f64>().ok() != Some(0.0)) { n.authored_tweaks = true; }
                    }
                    _ if n.kind == "skinCluster" => {
                        let skin = n.skin.get_or_insert_with(Default::default);
                        if let Err(reason) = skin.read_attr(attr, &words) {
                            if mode == BuildMode::Strict { return Err(malformed(reason).at_index(n.index)); }
                            skin.invalid = true;
                            soft.push(loss("maya.skin.invalid", format!("{}: {reason}", n.name)));
                        }
                    }
                    _ if n.kind == "mesh" && object_group(attr, "gcl", "objectGrpCompList").is_some() => {
                        let group = object_group(attr, "gcl", "objectGrpCompList").unwrap();
                        n.object_group_faces.insert(group, face_spans(&words));
                    }
                    "c" | "color" if is_legacy_shader(&n.kind) && words.len() == 3 => {
                        n.surface_color = Some(triple(&words)?);
                    }
                    "dc" | "diffuse" if is_legacy_shader(&n.kind) && words.len() == 1 => {
                        n.diffuse = Some(point::<1>(&words)?[0]);
                    }
                    _ if n.kind == "mesh" => builders.entry(i).or_default().attribute(attr, &words)?,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    for (i, builder) in builders {
        match builder.finish() {
            Ok(m) if !m.faces.is_empty() => nodes[i].mesh = Some(m),
            Ok(_) => {}
            Err(err) if mode == BuildMode::Soft && err.code == AssetCode::UnknownSegment => {
                soft.push(loss(&err.wire_code(), format!("{}: {}", nodes[i].name, err.message)))
            }
            Err(err) => return Err(err.at_index(i as i64)),
        }
    }
    let materials: Vec<_> =
        nodes.iter().filter(|n| n.kind == "shadingEngine" || is_legacy_shader(&n.kind)).map(|n| n.index).collect();
    for c in &connections {
        let Some((a, pa)) = c.source.split_once('.')
        else {
            continue;
        };
        let Some((b, pb)) = c.destination.split_once('.')
        else {
            continue;
        };
        let Some(Some(dst)) = names.get(b) else { continue; };
        let src = names.get(a).and_then(|v| *v);
        if let Some(sidx) = src {
            attr_links.push(MayaAttrLink { src: sidx as i64, src_attr: pa.to_owned(), dst: *dst as i64, dst_attr: pb.to_owned() });
        }
        if nodes[*dst].kind == "transform" && matches!(pb.split(['[', '.']).next(),
            Some("t" | "tx" | "ty" | "tz" | "r" | "rx" | "ry" | "rz" | "s" | "sx" | "sy" | "sz" |
                 "translate" | "translateX" | "translateY" | "translateZ" | "rotate" | "rotateX" | "rotateY" | "rotateZ" |
                 "scale" | "scaleX" | "scaleY" | "scaleZ" | "it" | "inheritsTransform" | "opm" | "offsetParentMatrix" |
                 "sh" | "shxy" | "shxz" | "shyz" | "shear" | "ro" | "rotateOrder" | "ra" | "rotateAxis" |
                 "rp" | "rpt" | "sp" | "spt" | "rotatePivot" | "rotatePivotTranslate" | "scalePivot" | "scalePivotTranslate")) {
            nodes[*dst].non_trs_transform = true;
        }
        if nodes[*dst].kind == "skinCluster" {
            crate::skin::read_link(&mut nodes[*dst], src.map(|i| i as i64), pa, pb);
        }
        if nodes[*dst].kind == "tweak" && !matches!(pb.rsplit('.').next(), Some("ig" | "inputGeometry" | "gi" | "groupId")) {
            nodes[*dst].authored_tweaks = true;
        }
        if nodes[*dst].kind == "mesh" && matches!(pb.split(['[', '.']).next(), Some("pt" | "pnts" | "twl" | "tweakLocation")) {
            if !src.is_some_and(|i| nodes[i].kind == "tweak" && pa == "vl[0].vt[0]" && pb == "twl") {
                nodes[*dst].authored_tweaks = true;
            }
        }
        if let Some(index) = geometry_input(&nodes[*dst].kind, pb) {
            nodes[*dst].geometry_inputs.entry(index).or_default().push((src.map_or(-1, |i| i as i64), pa.to_owned()));
        }
        let Some(src) = src.as_ref() else { continue; };
        let dst_kind = nodes[*dst].kind.as_str();
        if nodes[*src].kind == "groupId" && matches!(pa, "id" | "groupId") {
            if dst_kind == "mesh" {
                if let Some(group) = object_group(pb, "gid", "objectGroupId") {
                    nodes[*dst].object_group_ids.entry(group).or_default().push(*src as i64);
                }
            } else if dst_kind == "groupParts" && matches!(pb, "gi" | "groupId") {
                nodes[*dst].group_parts_ids.push(*src as i64);
            }
        }
        if nodes[*src].kind == "mesh" && nodes[*dst].kind == "shadingEngine"
            && matches!(pb.split('[').next(), Some("dsm" | "dagSetMembers")) {
            if matches!(pa, "iog" | "instObjGroups" | "iog[0]" | "instObjGroups[0]") {
                nodes[*src].surface_groups.push(*dst as i64);
            } else if let Some(group) = object_group(pa, "", "") {
                nodes[*src].component_surfaces.push((group, *dst as i64));
            } else if pa.starts_with("iog") || pa.starts_with("instObjGroups") {
                nodes[*src].unsupported_surface_membership = true;
            }
        } else if nodes[*dst].kind == "shadingEngine" && matches!(pb, "ss" | "surfaceShader") {
            if matches!(pa, "oc" | "outColor") {
                nodes[*dst].surface_inputs.push(*src as i64);
            } else {
                // Keep an unsupported port distinguishable from the default shader.
                nodes[*dst].surface_inputs.push(-1);
            }
        } else if is_legacy_shader(&nodes[*dst].kind)
            && (matches!(pb, "c" | "color" | "cr" | "cg" | "cb" | "colorR" | "colorG" | "colorB")
                || pb.starts_with("c.") || pb.starts_with("color.")) {
            nodes[*dst].color_inputs.push((*src as i64, if matches!(pb, "c" | "color") { pa.to_owned() } else { String::new() }));
        } else if pb == "shadingEngine" && nodes[*dst].kind == "mesh" && materials.contains(&(*src as i64)) {
            nodes[*dst].material_refs.push(*src as i64);
        }
    }
    let mut anim_curves = Vec::new();
    for n in &nodes {
        if n.kind.starts_with("animCurve") {
            let draft = curve_drafts.remove(&(n.index as usize)).unwrap_or_default();
            let mut pairs: Vec<(usize, (f64, f64))> = draft.keys.into_iter().collect();
            pairs.sort_by_key(|(i, _)| *i);
            let mut keys: Vec<(f64, f64)> = pairs.into_iter().map(|(_, kv)| kv).collect();
            keys.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            keys.dedup_by(|b, a| if (a.0 - b.0).abs() < 1e-12 { a.1 = b.1; true } else { false });
            anim_curves.push(MayaAnimCurve {
                node: n.index,
                name: n.name.clone(),
                kind: n.kind.clone(),
                keys,
                tan: draft.tan,
                kit: draft.kit,
                kot: draft.kot,
                kix: draft.kix,
                kiy: draft.kiy,
                kox: draft.kox,
                koy: draft.koy,
                pre: draft.pre,
                pst: draft.pst,
                weighted: draft.weighted,
            });
        }
    }
    let meshes = nodes.iter().filter(|n| n.kind == "mesh").map(|n| n.index).collect();
    let mut unevaluated = Vec::new();
    for (name, reason) in [
        ("skeleton", "Joints, IK and bind poses are not evaluated"),
        ("skin", "Nonlinear and procedural deformation history is not evaluated"),
        ("animation", "Static import returns a rest snapshot; source animCurve evaluation is available via MayaAnimEvaluator, while expressions remain unevaluated"),
        ("material-shading", "Diffuse color and direct file inputs are projected for supported whole-object and face assignments; other shader channels and procedural graphs are not evaluated"),
        ("transforms", "Static import keeps rest transforms without pivot, shear, inheritsTransform or constraint evaluation; rotation constraints are evaluated by MayaAnimEvaluator"),
        ("mesh-vertices", "Meshes without saved polygon arrays may require history evaluation"),
    ] {
        unevaluated.push(UnevaluatedSection { name: name.into(), declared_count: -1, reason: reason.into() });
    }
    if mode == BuildMode::Strict && !soft.is_empty() {
        return Err(AssetError::fatal(PREFIX, AssetCode::StrictRejected, "strict Maya import rejected incomplete source data"));
    }
    let mapping = SourceMapping {
        objects: nodes.iter().map(|n| n.index).collect(),
        meshes,
        materials,
        textures: textures.iter().map(|t| t.index).collect(),
        bones: Vec::new(),
    };
    Ok(MayaDocument {
        kind: MayaKind::Ascii,
        version,
        nodes,
        textures,
        connections,
        mapping,
        axis: AxisFrame::default(),
        millimetres,
        z_up,
        attr_links,
        anim_curves,
        frames_per_second: fps,
        losses: LossReport { soft_entries: soft, fatal_entries: Vec::new(), unevaluated, undecodable_formats: Vec::new() },
    })
}

#[derive(Default)]
struct CurveDraft {
    keys: std::collections::BTreeMap<usize, (f64, f64)>,
    tan: Option<i32>,
    kit: std::collections::BTreeMap<usize, i32>,
    kot: std::collections::BTreeMap<usize, i32>,
    kix: std::collections::BTreeMap<usize, f64>,
    kiy: std::collections::BTreeMap<usize, f64>,
    kox: std::collections::BTreeMap<usize, f64>,
    koy: std::collections::BTreeMap<usize, f64>,
    pre: Option<i32>,
    pst: Option<i32>,
    weighted: bool,
}

fn attr_range(attr: &str, short: &str, long: &str) -> Option<(usize, usize)> {
    let rest = attr.strip_prefix(short).or_else(|| attr.strip_prefix(long))?;
    if rest.is_empty() {
        return Some((0, 0));
    }
    let inner = rest.strip_prefix('[')?.strip_suffix(']')?;
    let (a, b) = inner.split_once(':').unwrap_or((inner, inner));
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

fn parse_time_fps(v: &str) -> Option<f64> {
    let named = match v {
        "game" => Some(15.0),
        "film" => Some(24.0),
        "pal" => Some(25.0),
        "ntsc" => Some(30.0),
        "show" => Some(48.0),
        "palf" => Some(50.0),
        "ntscf" => Some(60.0),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    let trimmed = v.strip_suffix("fps").unwrap_or(v).trim();
    trimmed.parse::<f64>().ok().filter(|f| f.is_finite() && *f > 0.0)
}

fn boolean(s: &str) -> Option<bool> {
    match s {
        "yes" | "on" | "1" => Some(true),
        "no" | "off" | "0" => Some(false),
        _ => None,
    }
}
fn loss(code: &str, message: String) -> LossEntry {
    LossEntry { code: code.into(), message, segment: Some("scene".into()), resource_uri: None, soft: true }
}
fn object_group(plug: &str, short: &str, long: &str) -> Option<usize> {
    let (object, group) = plug.split_once('.')?;
    if !matches!(object, "iog" | "iog[0]" | "instObjGroups" | "instObjGroups[0]") { return None; }
    let group = group.strip_prefix("og[").or_else(|| group.strip_prefix("objectGroups["))?;
    let (index, suffix) = group.split_once(']')?;
    let suffix_matches = if short.is_empty() { suffix.is_empty() } else {
        suffix.strip_prefix('.').is_some_and(|s| s == short || s == long)
    };
    suffix_matches.then(|| index.parse().ok()).flatten()
}

fn geometry_input(kind: &str, plug: &str) -> Option<Option<usize>> {
    match kind {
        "mesh" if matches!(plug, "i" | "inMesh") => Some(None),
        "groupParts" if matches!(plug, "ig" | "inputGeometry") => Some(None),
        "skinCluster" | "tweak" => {
            let p = plug.strip_prefix("ip[").or_else(|| plug.strip_prefix("input["))?;
            let (i, name) = p.split_once("].")?;
            matches!(name, "ig" | "inputGeometry").then_some(Some(i.parse().ok()?))
        }
        _ => None,
    }
}

fn face_spans(words: &[&str]) -> Option<Vec<crate::model::FaceSpan>> {
    use crate::model::FaceSpan;
    let (&count, spans) = words.split_first()?;
    if count.parse::<usize>().ok()? != spans.len() { return None; }
    spans.iter().map(|s| {
        let range = s.strip_prefix("f[")?.strip_suffix(']')?;
        if range == "*" { return Some(FaceSpan::All); }
        if let Some((first, last)) = range.split_once(':') {
            let (first, last) = (first.parse().ok()?, last.parse().ok()?);
            (first <= last).then_some(FaceSpan::Range(first, last))
        } else {
            let i = range.parse().ok()?;
            Some(FaceSpan::Range(i, i))
        }
    }).collect()
}

fn is_legacy_shader(kind: &str) -> bool {
    matches!(kind, "lambert" | "blinn" | "phong" | "phongE")
}

fn add_texture(t: &mut Vec<MayaTexture>, path: String) -> Result<(), AssetError> {
    let uri = normalize_uri(PREFIX, &path)?;
    t.push(MayaTexture { index: t.len() as i64, stored_path: path, normalized_uri: uri });
    Ok(())
}
fn geometry_error(code: AssetCode, m: &str) -> AssetError {
    AssetError::fatal(PREFIX, code, m).at_segment("mesh")
}
fn malformed(m: &str) -> AssetError {
    geometry_error(AssetCode::MalformedSegment, m)
}
fn parse<T: std::str::FromStr>(s: &str) -> Result<T, AssetError> {
    s.parse().map_err(|_| malformed("invalid Maya array number"))
}
fn point<const N: usize>(w: &[&str]) -> Result<[f32; N], AssetError> {
    let mut p = [0.0f32; N];
    for (i, v) in p.iter_mut().enumerate() {
        *v = parse(w[i])?;
        if !v.is_finite() {
            return Err(malformed("non-finite Maya vertex value"));
        }
    }
    Ok(p)
}
fn triple(w: &[&str]) -> Result<[f32; 3], AssetError> {
    point(w)
}
fn range(s: &str) -> Result<Option<(usize, usize)>, AssetError> {
    let Some((_, r)) = s.rsplit_once('[')
    else {
        return Ok(None);
    };
    let r = r.strip_suffix(']').ok_or_else(|| malformed("invalid Maya attribute index"))?;
    let (start, end) = r.split_once(':').unwrap_or((r, r));
    let (a, b): (usize, usize) = (parse(start)?, parse(end)?);
    if a > b || b >= 8_000_000 {
        return Err(geometry_error(AssetCode::BudgetExceeded, "Maya mesh index exceeds range budget"));
    }
    Ok(Some((a, b - a + 1)))
}
fn store<T>(dest: &mut Vec<Option<T>>, at: usize, values: Vec<T>) -> Result<(), AssetError> {
    let end = at
        .checked_add(values.len())
        .filter(|&n| n <= 8_000_000)
        .ok_or_else(|| geometry_error(AssetCode::BudgetExceeded, "Maya array exceeds size budget"))?;
    if end > dest.len() {
        dest.resize_with(end, || None);
    }
    for (slot, v) in dest[at..end].iter_mut().zip(values) {
        if slot.replace(v).is_some() {
            return Err(malformed("overlapping Maya attribute chunks"));
        }
    }
    Ok(())
}
#[derive(Default)]
struct Rows {
    points: Vec<Option<[f32; 3]>>,
    edges: Vec<Option<[i64; 2]>>,
    uv: Vec<Option<[f32; 2]>>,
    faces: Vec<Option<Polygon>>,
}
struct Polygon {
    edges: bool,
    ids: Vec<i64>,
    uv: Vec<usize>,
}
impl Rows {
    fn attribute(&mut self, a: &str, w: &[&str]) -> Result<(), AssetError> {
        let base = a.split('[').next().unwrap_or(a);
        if !["vt", "vrts", "points", "pointPositions", "ed", "edge", "eg", "fc", "face", "faces", "f", "uvst", "uvSet"].contains(&base) {
            return Ok(());
        }
        if ["uvst", "uvSet"].contains(&base) && !(a.starts_with("uvst[0].uvsp[") || a.starts_with("uvSet[0].uvSetPoints[")) {
            return Ok(());
        }
        let r = range(a)?;
        let start = r.map_or(0, |r| r.0);
        let exact = |stride: usize| w.len() % stride == 0 && r.is_none_or(|r| r.1 == w.len() / stride);
        match base {
            "vt" | "vrts" | "points" | "pointPositions" => {
                if !exact(3) {
                    return Err(malformed("wrong vertex chunk size"));
                }
                store(&mut self.points, start, w.chunks_exact(3).map(triple).collect::<Result<_, _>>()?)
            }
            "ed" | "edge" | "eg" => {
                if !exact(3) {
                    return Err(malformed("wrong edge chunk size"));
                }
                store(&mut self.edges, start, w.chunks_exact(3).map(|v| Ok([parse(v[0])?, parse(v[1])?])).collect::<Result<_, AssetError>>()?)
            }
            "uvst" | "uvSet" => {
                if !exact(2) {
                    return Err(malformed("wrong UV chunk size"));
                }
                store(&mut self.uv, start, w.chunks_exact(2).map(point::<2>).collect::<Result<_, _>>()?)
            }
            _ => {
                let result = if w[0] == "f" {
                    poly_faces(w)?
                }
                else if r.is_none() && w.len() % 4 == 0 {
                    w.chunks_exact(4)
                        .map(|c| Ok(Polygon { edges: false, ids: c.iter().map(|v| parse(v)).collect::<Result<_, _>>()?, uv: Vec::new() }))
                        .collect::<Result<_, AssetError>>()?
                }
                else {
                    return Err(malformed("unsupported Maya polygon chunk"));
                };
                if r.is_some_and(|r| r.1 != result.len()) {
                    return Err(malformed("wrong polygon chunk size"));
                }
                store(&mut self.faces, start, result)
            }
        }
    }
    fn finish(self) -> Result<MayaMeshRecord, AssetError> {
        if self.faces.is_empty() {
            return Ok(MayaMeshRecord::default());
        }
        let incomplete = || geometry_error(AssetCode::UnknownSegment, "incomplete vertex, edge or polygon arrays");
        let vertices = self.points.into_iter().collect::<Option<Vec<_>>>().filter(|p| !p.is_empty()).ok_or_else(incomplete)?;
        let mut faces = Vec::new();
        let mut uvs = Vec::new();
        for f in self.faces.into_iter() {
            let p = f.ok_or_else(incomplete)?;
            let mut face = Vec::new();
            let mut tail = None;
            let mut head = None;
            for id in p.ids {
                let v = if p.edges {
                    let e = if id < 0 { !id } else { id };
                    let &[a, b] = self.edges.get(e as usize).and_then(Option::as_ref).ok_or_else(incomplete)?;
                    let (a, b) = if id < 0 { (b, a) } else { (a, b) };
                    if tail.is_some_and(|prior| prior != a) {
                        return Err(malformed("Maya face edges do not form a connected boundary"));
                    }
                    head.get_or_insert(a);
                    tail = Some(b);
                    a
                }
                else {
                    id
                };
                if v < 0 || v as usize >= vertices.len() {
                    return Err(geometry_error(AssetCode::IndexOutOfRange, "Maya polygon vertex index out of range"));
                }
                face.push(v);
            }
            if face.len() < 3 || head != tail {
                return Err(malformed("Maya face is not a closed polygon"));
            }
            let uv = if p.uv.len() == face.len() {
                p.uv.into_iter().map(|i| self.uv.get(i).copied().flatten()).collect::<Option<Vec<_>>>().unwrap_or_default()
            }
            else {
                Vec::new()
            };
            faces.push(face);
            uvs.push(uv);
        }
        Ok(MayaMeshRecord { vertices, faces, uvs })
    }
}
fn poly_faces(w: &[&str]) -> Result<Vec<Polygon>, AssetError> {
    let mut result = Vec::<Polygon>::new();
    let mut i = 0;
    while i < w.len() {
        let op = w[i];
        i += 1;
        let layer = if matches!(op, "mu" | "mc") {
            let v = parse::<usize>(w.get(i).ok_or_else(|| malformed("missing polygon layer"))?)?;
            i += 1;
            v
        }
        else {
            0
        };
        let n = parse::<usize>(w.get(i).ok_or_else(|| malformed("missing polygon record count"))?)?;
        i += 1;
        let data = w
            .get(i..i.checked_add(n).ok_or_else(|| malformed("polygon record overflow"))?)
            .ok_or_else(|| malformed("truncated polygon record"))?;
        i += n;
        match op {
            "f" => result.push(Polygon { edges: true, ids: data.iter().map(|v| parse(v)).collect::<Result<_, _>>()?, uv: Vec::new() }),
            "mu" | "mf" if layer == 0 => {
                result.last_mut().ok_or_else(|| malformed("UV record before polygon"))?.uv =
                    data.iter().map(|v| parse(v)).collect::<Result<_, _>>()?
            }
            "h" => return Err(geometry_error(AssetCode::UnknownSegment, "Maya polygon contains a hole")),
            "mu" | "mc" | "mf" | "fc" => {}
            _ => return Err(malformed("unknown Maya polyFaces record")),
        }
    }
    Ok(result)
}

fn parse_create_node(tokens: &[String], index: i64) -> MayaNode {
    let kind = tokens.get(1).cloned().unwrap_or_default();
    let mut name = String::new();
    let mut parent: Option<String> = None;
    let mut cursor = 2;
    while cursor < tokens.len() {
        match tokens[cursor].as_str() {
            "-name" | "-n" => {
                name = tokens.get(cursor + 1).cloned().unwrap_or_default();
                cursor += 2;
            }
            "-parent" | "-p" => {
                parent = tokens.get(cursor + 1).cloned();
                cursor += 2;
            }
            _ => cursor += 1,
        }
    }
    MayaNode { index, kind, name, parent, ..MayaNode::default() }
}

fn flag_value(tokens: &[String], flag: &str) -> Option<String> {
    let position = tokens.iter().position(|token| token == flag)?;
    tokens.get(position + 1).cloned()
}


fn parse_nurbs_curve(words: &[&str]) -> Option<MayaNurbsCurve> {
    // Layout after `-type nurbsCurve`: degree, spans, form, rational("no"/"yes"),
    // dimension, distinctKnotCount, knots..., cvCount, cvCoords...
    if words.len() < 7 {
        return None;
    }
    let rational = match words[3] {
        "no" => false,
        "yes" => true,
        _ => return None,
    };
    let degree: usize = words[0].parse::<f64>().ok()?.round() as usize;
    let form: i32 = words[2].parse::<f64>().ok()? as i32;
    let dimension: usize = words[4].parse::<f64>().ok()?.round() as usize;
    let stride = if rational { 4 } else { 3 };
    if dimension != stride {
        return None;
    }
    let nk: usize = words[5].parse::<f64>().ok()? as usize;
    let mut idx = 6usize;
    let mut knots = Vec::with_capacity(nk);
    for w in words.get(idx..idx + nk)? {
        knots.push(w.parse::<f64>().ok()?);
    }
    idx += nk;
    let ncv: usize = words.get(idx)?.parse::<f64>().ok()? as usize;
    idx += 1;
    let coords = words.get(idx..idx + ncv * stride)?;
    let mut cvs = Vec::with_capacity(ncv);
    let mut weights = Vec::with_capacity(if rational { ncv } else { 0 });
    for p in coords.chunks_exact(stride) {
        cvs.push([p[0].parse::<f64>().ok()?, p[1].parse::<f64>().ok()?, p[2].parse::<f64>().ok()?]);
        if rational {
            let w = p[3].parse::<f64>().ok()?;
            if !(w > 0.0) {
                return None;
            }
            weights.push(w);
        }
    }
    if knots.len() < 2 || cvs.len() < degree + 1 || degree == 0 {
        return None;
    }
    Some(MayaNurbsCurve { degree, form, knots, cvs, weights })
}
