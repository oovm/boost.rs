//! Wavefront MTL material library records.
//!
//! This module owns the companion `.mtl` text that an OBJ names with
//! `mtllib`. It keeps one material per `newmtl` block: ambient, diffuse and
//! specular colours, specular exponent, optical density, opacity/transparency,
//! the illumination model index and the diffuse/alpha texture references.
//! Records the importer does not carry are listed in [`MtlDocument::unknown`]
//! rather than being dropped silently.
//!
//! The crate carries no rendering policy: whether a factor is linear or sRGB,
//! how `illum` maps to a surface mode, and how a texture reference is resolved
//! stay with whoever consumes the records.

use crate::Error;

/// A parsed MTL library: materials in `newmtl` order plus uncarried records.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MtlDocument {
    /// Materials in the order their `newmtl` lines appear.
    pub materials: Vec<MtlMaterial>,
    /// Records this importer does not carry, each tagged with its source line.
    pub unknown: Vec<String>,
}

/// One `newmtl` material block.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MtlMaterial {
    /// Material name written after `newmtl`.
    pub name: String,
    /// Ambient colour `Ka`, three values in [0, 1].
    pub ka: Option<[f32; 3]>,
    /// Diffuse colour `Kd`, three values in [0, 1].
    pub kd: Option<[f32; 3]>,
    /// Specular colour `Ks`, three values in [0, 1].
    pub ks: Option<[f32; 3]>,
    /// Specular exponent `Ns`.
    pub ns: Option<f32>,
    /// Optical density / index of refraction `Ni`.
    pub ni: Option<f32>,
    /// Opacity written by `d`; wins over [`Self::tr`] when both are present.
    pub d: Option<f32>,
    /// Transparency written by `Tr`; opacity is `1 - Tr`.
    pub tr: Option<f32>,
    /// Illumination model index `illum`.
    pub illum: Option<u32>,
    /// Diffuse texture reference `map_Kd`.
    pub map_kd: Option<String>,
    /// Alpha texture reference `map_d`.
    pub map_d: Option<String>,
}

impl MtlMaterial {
    /// Effective opacity: `d` wins over `Tr`; `None` when neither is written.
    #[must_use]
    pub fn opacity(&self) -> Option<f32> {
        match self.d {
            Some(opacity) => Some(opacity),
            None => self.tr.map(|transparency| 1.0 - transparency),
        }
    }
}

impl MtlDocument {
    /// Parses MTL text into records.
    ///
    /// `#` starts a comment. A record outside a `newmtl` block, or a record
    /// with the wrong number of values, is recorded in [`Self::unknown`] rather
    /// than aborting the whole file.
    ///
    /// # Errors
    /// A numeric value that is not a finite number, or an `illum` index that is
    /// not an unsigned integer, is `Line`.
    pub fn parse(text: &str) -> Result<Self, Error> {
        let mut document = Self::default();
        let mut current: Option<usize> = None;
        for (index, raw) in text.lines().enumerate() {
            let line = index + 1;
            let content = raw.split('#').next().unwrap_or("").trim();
            if content.is_empty() {
                continue;
            }
            let mut parts = content.split_whitespace();
            let keyword = parts.next().expect("a non-empty line has a keyword");
            match keyword {
                "newmtl" => {
                    let name = parts.collect::<Vec<_>>().join(" ");
                    document.materials.push(MtlMaterial { name, ..MtlMaterial::default() });
                    current = Some(document.materials.len() - 1);
                }
                "Ka" | "Kd" | "Ks" => {
                    let Some(material) = current.and_then(|index| document.materials.get_mut(index)) else {
                        document.unknown.push(format!("line {line}: `{keyword}` appears before any `newmtl`"));
                        continue;
                    };
                    let Some(values) = triple(parts, line)? else {
                        document.unknown.push(format!("line {line}: `{keyword}` does not carry three values"));
                        continue;
                    };
                    match keyword {
                        "Ka" => material.ka = Some(values),
                        "Kd" => material.kd = Some(values),
                        _ => material.ks = Some(values),
                    }
                }
                "Ns" | "Ni" | "d" | "Tr" => {
                    let Some(material) = current.and_then(|index| document.materials.get_mut(index)) else {
                        document.unknown.push(format!("line {line}: `{keyword}` appears before any `newmtl`"));
                        continue;
                    };
                    let Some(value) = scalar(parts, line)? else {
                        document.unknown.push(format!("line {line}: `{keyword}` does not carry one value"));
                        continue;
                    };
                    match keyword {
                        "Ns" => material.ns = Some(value),
                        "Ni" => material.ni = Some(value),
                        "d" => material.d = Some(value),
                        _ => material.tr = Some(value),
                    }
                }
                "illum" => {
                    let Some(material) = current.and_then(|index| document.materials.get_mut(index)) else {
                        document.unknown.push(format!("line {line}: `illum` appears before any `newmtl`"));
                        continue;
                    };
                    let Some(token) = parts.next() else {
                        document.unknown.push(format!("line {line}: `illum` does not carry one index"));
                        continue;
                    };
                    material.illum = Some(token.parse::<u32>().map_err(|_| Error::Line {
                        line,
                        detail: format!("`{token}` is not an illumination index"),
                    })?);
                }
                "map_Kd" => {
                    let Some(material) = current.and_then(|index| document.materials.get_mut(index)) else {
                        document.unknown.push(format!("line {line}: `map_Kd` appears before any `newmtl`"));
                        continue;
                    };
                    match texture_path(parts) {
                        Some(path) => material.map_kd = Some(path),
                        None => document.unknown.push(format!("line {line}: `map_Kd` has no texture path")),
                    }
                }
                "map_d" => {
                    let Some(material) = current.and_then(|index| document.materials.get_mut(index)) else {
                        document.unknown.push(format!("line {line}: `map_d` appears before any `newmtl`"));
                        continue;
                    };
                    match texture_path(parts) {
                        Some(path) => material.map_d = Some(path),
                        None => document.unknown.push(format!("line {line}: `map_d` has no texture path")),
                    }
                }
                other => document.unknown.push(format!("line {line}: unknown record `{other}`")),
            }
        }
        Ok(document)
    }

    /// Finds a material by its `newmtl` name.
    #[must_use]
    pub fn by_name(&self, name: &str) -> Option<&MtlMaterial> {
        self.materials.iter().find(|material| material.name == name)
    }
}

/// Reads three finite colour values; `Ok(None)` when the line lacks them.
fn triple<'a>(mut parts: impl Iterator<Item = &'a str>, line: usize) -> Result<Option<[f32; 3]>, Error> {
    let mut values = [0.0; 3];
    for value in values.iter_mut() {
        let Some(token) = parts.next() else { return Ok(None) };
        let parsed = token.parse::<f32>().map_err(|_| Error::Line { line, detail: format!("`{token}` is not a colour value") })?;
        if !parsed.is_finite() {
            return Err(Error::Line { line, detail: format!("colour value `{token}` is not finite") });
        }
        *value = parsed;
    }
    Ok(Some(values))
}

/// Reads one finite scalar; `Ok(None)` when the line carries no value.
fn scalar<'a>(mut parts: impl Iterator<Item = &'a str>, line: usize) -> Result<Option<f32>, Error> {
    let Some(token) = parts.next() else { return Ok(None) };
    let parsed = token.parse::<f32>().map_err(|_| Error::Line { line, detail: format!("`{token}` is not a number") })?;
    if !parsed.is_finite() {
        return Err(Error::Line { line, detail: format!("number `{token}` is not finite") });
    }
    Ok(Some(parsed))
}

/// The texture path is the last token; earlier option flags are dropped here.
fn texture_path<'a>(mut parts: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut last: Option<&str> = None;
    for token in parts {
        if token.starts_with('-') {
            continue;
        }
        last = Some(token);
    }
    last.map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_color_opacity_illum_and_texture_references() {
        let text = "newmtl brass\nKd 0.8 0.4 0.2\nKa 0.1 0.1 0.1\nNs 32\nd 0.5\nillum 2\nmap_Kd tex.png\n";
        let doc = MtlDocument::parse(text).expect("parses");
        let material = doc.by_name("brass").expect("the material");
        assert_eq!(material.kd, Some([0.8, 0.4, 0.2]));
        assert_eq!(material.ka, Some([0.1, 0.1, 0.1]));
        assert_eq!(material.ns, Some(32.0));
        assert_eq!(material.opacity(), Some(0.5));
        assert_eq!(material.illum, Some(2));
        assert_eq!(material.map_kd, Some("tex.png".to_owned()));
        assert!(doc.unknown.is_empty());
    }

    #[test]
    fn tr_is_inverted_and_d_wins_over_tr() {
        let doc = MtlDocument::parse("newmtl a\nTr 0.2\n").expect("tr");
        assert_eq!(doc.by_name("a").expect("a").opacity(), Some(0.8));
        let doc = MtlDocument::parse("newmtl a\nd 0.4\nTr 0.1\n").expect("d and tr");
        assert_eq!(doc.by_name("a").expect("a").opacity(), Some(0.4));
    }

    #[test]
    fn unknown_records_and_missing_values_are_listed_not_dropped() {
        let text = "newmtl a\nmap_Ka ka.png\nbump n.png\nKd 0.1\nspectral 0.5\n";
        let doc = MtlDocument::parse(text).expect("parses");
        assert!(doc.unknown.iter().any(|u| u.contains("map_Ka")));
        assert!(doc.unknown.iter().any(|u| u.contains("bump")));
        assert!(doc.unknown.iter().any(|u| u.contains("Kd")));
        assert!(doc.unknown.iter().any(|u| u.contains("spectral")));
    }

    #[test]
    fn rejects_non_finite_and_non_integer_illum() {
    assert!(MtlDocument::parse("newmtl a\nKd 0.1 nan 0.2\n").is_err());
        assert!(MtlDocument::parse("newmtl a\nillum two\n").is_err());
    }

    #[test]
    fn map_line_options_are_dropped_and_the_path_kept() {
        let doc = MtlDocument::parse("newmtl a\nmap_Kd -o 1 tex.png\n").expect("options");
        assert_eq!(doc.by_name("a").expect("a").map_kd, Some("tex.png".to_owned()));
    }
}
