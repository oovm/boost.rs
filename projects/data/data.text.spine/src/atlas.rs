//! Native parser for Spine `.atlas` text files (classic `xy`/`size`/`offset`/`orig`
//! fields and modern `bounds`/`offsets` forms, `rotate`, `index`, `pma`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtlasRegion {
    pub name: String,
    pub index: i32,
    pub x: u32,
    pub y: u32,
    /// Upright logical width (unrotated image width).
    pub width: u32,
    /// Upright logical height (unrotated image height).
    pub height: u32,
    pub degrees: u32,
    pub offset_x: i32,
    /// Bottom-origin offset of trimmed region inside the original image (Spine convention).
    pub offset_y: i32,
    pub original_width: u32,
    pub original_height: u32,
    pub names: Vec<String>,
    pub values: Vec<Vec<String>>,
}

impl AtlasRegion {
    pub fn packed_width(&self) -> u32 {
        if self.degrees == 90 || self.degrees == 270 { self.height } else { self.width }
    }

    pub fn packed_height(&self) -> u32 {
        if self.degrees == 90 || self.degrees == 270 { self.width } else { self.height }
    }

    /// Top whitespace in pixels from top of original image to top of trimmed region.
    pub fn top_whitespace(&self) -> i32 {
        self.original_height as i32 - self.offset_y - self.height as i32
    }

    /// Horizontal UV span on the page (`u2 - u`).
    pub fn u_span(&self, page_width: f32) -> f32 {
        self.packed_width() as f32 / page_width
    }

    pub fn v_span(&self, page_height: f32) -> f32 {
        self.packed_height() as f32 / page_height
    }

    pub fn uvs(&self, page_width: f32, page_height: f32) -> [f32; 8] {
        let u = self.x as f32 / page_width;
        let v = self.y as f32 / page_height;
        let u2 = u + self.u_span(page_width);
        let v2 = v + self.v_span(page_height);
        match self.degrees % 360 {
            90 => [u2, v2, u, v2, u, v, u2, v],
            180 => [u2, v, u2, v2, u, v2, u, v],
            270 => [u, v, u2, v, u2, v2, u, v2],
            _ => [u, v2, u, v, u2, v, u2, v2],
        }
    }

    /// Extracts the upright unrotated RGBA image (`width * height`) from a decoded page buffer.
    /// Page pixels are straight RGBA with row 0 at the top (`page_width * page_height * 4` bytes).
    pub fn extract_upright(&self, page_rgba: &[u8], page_width: u32, page_height: u32) -> Option<Vec<u8>> {
        let pw = page_width as usize;
        let ph = page_height as usize;
        let rw = self.packed_width() as usize;
        let rh = self.packed_height() as usize;
        let x = self.x as usize;
        let y = self.y as usize;
        if x + rw > pw || y + rh > ph || page_rgba.len() < pw * ph * 4 {
            return None;
        }
        let (w, h) = (self.width as usize, self.height as usize);
        let mut out = vec![0u8; w * h * 4];
        match self.degrees % 360 {
            0 => {
                for row in 0..h {
                    let src = ((y + row) * pw + x) * 4;
                    let dst = row * w * 4;
                    out[dst..dst + w * 4].copy_from_slice(&page_rgba[src..src + w * 4]);
                }
            }
            90 => {
                // Upright (i, j) maps to page (x + j, y + (width - 1 - i)), verified against
                // Spine's RegionAttachment 90-degree UV table.
                for i in 0..w {
                    for j in 0..h {
                        let px = x + j;
                        let py = y + (w - 1 - i);
                        let src = (py * pw + px) * 4;
                        let dst = (j * w + i) * 4;
                        out[dst..dst + 4].copy_from_slice(&page_rgba[src..src + 4]);
                    }
                }
            }
            180 => {
                // 180-degree rotation: upright (i, j) comes from page (x + (w - 1 - i), y + (h - 1 - j)).
                for i in 0..w {
                    for j in 0..h {
                        let px = x + (w - 1 - i);
                        let py = y + (h - 1 - j);
                        let src = (py * pw + px) * 4;
                        let dst = (j * w + i) * 4;
                        out[dst..dst + 4].copy_from_slice(&page_rgba[src..src + 4]);
                    }
                }
            }
            270 => {
                // 270-degree rotation: upright (i, j) comes from page (x + (h - 1 - j), y + i),
                // i.e. upright top-left comes from the packed page's top-right corner.
                for i in 0..w {
                    for j in 0..h {
                        let px = x + (h - 1 - j);
                        let py = y + i;
                        let src = (py * pw + px) * 4;
                        let dst = (j * w + i) * 4;
                        out[dst..dst + 4].copy_from_slice(&page_rgba[src..src + 4]);
                    }
                }
            }
            _ => return None,
        }
        Some(out)
    }

    /// Builds a full `original_width * original_height` RGBA canvas with the upright trimmed
    /// pixels placed at their original offset, or returns packed region alone if original size
    /// matches region size (common case). Keeps placement explicit for callers.
    pub fn place_in_original_canvas(&self, upright_rgba: &[u8]) -> Vec<u8> {
        let ow = self.original_width.max(self.width) as usize;
        let oh = self.original_height.max(self.height) as usize;
        let rw = self.width as usize;
        let rh = self.height as usize;
        if (ow == rw && oh == rh) || rw == 0 || rh == 0 || upright_rgba.len() < rw * rh * 4 {
            return upright_rgba.to_vec();
        }
        let mut canvas = vec![0u8; ow * oh * 4];
        let left = self.offset_x.clamp(0, (ow as i32 - rw as i32).max(0)) as usize;
        let top = self.top_whitespace().clamp(0, (oh as i32 - rh as i32).max(0)) as usize;
        for row in 0..rh {
            if top + row >= oh || left + rw > ow {
                continue;
            }
            let dst = ((top + row) * ow + left) * 4;
            let src = row * rw * 4;
            canvas[dst..dst + rw * 4].copy_from_slice(&upright_rgba[src..src + rw * 4]);
        }
        canvas
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtlasPage {
    pub name: String,
    pub size: Option<[u32; 2]>,
    pub format: Option<String>,
    pub filter: Vec<String>,
    pub repeat: Option<String>,
    pub pma: bool,
    pub regions: Vec<AtlasRegion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SpineAtlas {
    pub pages: Vec<AtlasPage>,
}

impl SpineAtlas {
    pub fn find_region(&self, path: &str) -> Option<(&AtlasPage, &AtlasRegion)> {
        for page in &self.pages {
            if let Some(r) = page.regions.iter().find(|r| r.name == path) {
                return Some((page, r));
            }
        }
        // Fallback: match trailing path component after `/`.
        let tail = path.rsplit('/').next().unwrap_or(path);
        for page in &self.pages {
            if let Some(r) = page.regions.iter().find(|r| r.name == tail || r.name.rsplit('/').next() == Some(tail)) {
                return Some((page, r));
            }
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtlasError(pub String);

impl std::fmt::Display for AtlasError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Spine atlas parse error: {}", self.0)
    }
}

impl std::error::Error for AtlasError {}

fn split_entry(line: &str) -> Option<(&str, Vec<String>)> {
    let colon = line.find(':')?;
    let key = line[..colon].trim();
    if key.is_empty() {
        return None;
    }
    let rest = line[colon + 1..].trim();
    let values = if rest.is_empty() {
        Vec::new()
    } else {
        rest.split(',').map(|s| s.trim().to_owned()).collect()
    };
    Some((key, values))
}

fn parse_u32(v: &str) -> Option<u32> {
    v.trim().parse::<i64>().ok().and_then(|n| u32::try_from(n).ok())
}

/// Parses a Spine texture atlas text file.
pub fn parse_atlas(text: &str) -> Result<SpineAtlas, AtlasError> {
    let mut lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    // Strip UTF-8 BOM on first line.
    if let Some(first) = lines.first_mut() {
        if let Some(stripped) = first.strip_prefix('\u{feff}') {
            *first = stripped;
        }
    }
    let mut idx = 0usize;
    while idx < lines.len() && lines[idx].trim().is_empty() {
        idx += 1;
    }
    // Header entries (before first blank line or first entry without ':').
    while idx < lines.len() {
        let line = lines[idx];
        if line.trim().is_empty() || split_entry(line).is_none() {
            break;
        }
        idx += 1;
    }

    let mut atlas = SpineAtlas::default();
    let mut current_page: Option<AtlasPage> = None;
    let mut current_region: Option<AtlasRegion> = None;

    let flush_region = |page: &mut AtlasPage, region: &mut Option<AtlasRegion>| {
        if let Some(mut r) = region.take() {
            r.degrees %= 360;
            if r.original_width == 0 && r.original_height == 0 {
                r.original_width = r.width;
                r.original_height = r.height;
            }
            page.regions.push(r);
        }
    };

    while idx < lines.len() {
        let line = lines[idx];
        idx += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if let Some(p) = current_page.as_mut() {
                flush_region(p, &mut current_region);
            }
            if let Some(page) = current_page.take() {
                atlas.pages.push(page);
            }
            continue;
        }

        if current_page.is_none() {
            current_page = Some(AtlasPage {
                name: trimmed.to_owned(),
                size: None,
                format: None,
                filter: Vec::new(),
                repeat: None,
                pma: false,
                regions: Vec::new(),
            });
            continue;
        }

        let Some((key, vals)) = split_entry(trimmed) else {
            // New region begins.
            let page = current_page.as_mut().unwrap();
            flush_region(page, &mut current_region);
            current_region = Some(AtlasRegion {
                name: trimmed.to_owned(),
                index: 0,
                x: 0,
                y: 0,
                width: 0,
                height: 0,
                degrees: 0,
                offset_x: 0,
                offset_y: 0,
                original_width: 0,
                original_height: 0,
                names: Vec::new(),
                values: Vec::new(),
            });
            continue;
        };

        if let Some(region) = current_region.as_mut() {
            region.names.push(key.to_owned());
            region.values.push(vals.clone());
            let v0 = vals.first().map(String::as_str).unwrap_or("");
            let v1 = vals.get(1).map(String::as_str).unwrap_or("");
            match key {
                "xy" => {
                    region.x = parse_u32(v0).unwrap_or(0);
                    region.y = parse_u32(v1).unwrap_or(0);
                }
                "size" => {
                    region.width = parse_u32(v0).unwrap_or(0);
                    region.height = parse_u32(v1).unwrap_or(0);
                }
                "bounds" if vals.len() >= 4 => {
                    region.x = parse_u32(v0).unwrap_or(0);
                    region.y = parse_u32(v1).unwrap_or(0);
                    region.width = parse_u32(vals[2].as_str()).unwrap_or(0);
                    region.height = parse_u32(vals[3].as_str()).unwrap_or(0);
                }
                "offset" => {
                    region.offset_x = v0.parse::<i32>().unwrap_or(0);
                    region.offset_y = v1.parse::<i32>().unwrap_or(0);
                }
                "orig" => {
                    region.original_width = parse_u32(v0).unwrap_or(0);
                    region.original_height = parse_u32(v1).unwrap_or(0);
                }
                "offsets" if vals.len() >= 4 => {
                    region.offset_x = v0.parse::<i32>().unwrap_or(0);
                    region.offset_y = v1.parse::<i32>().unwrap_or(0);
                    region.original_width = parse_u32(vals[2].as_str()).unwrap_or(0);
                    region.original_height = parse_u32(vals[3].as_str()).unwrap_or(0);
                }
                "rotate" => {
                    region.degrees = if v0 == "true" {
                        90
                    } else if v0 == "false" {
                        0
                    } else {
                        v0.parse::<u32>().unwrap_or(0)
                    };
                }
                "index" => region.index = v0.parse::<i32>().unwrap_or(0),
                _ => {}
            }
        }
        else {
            let page = current_page.as_mut().unwrap();
            let v0 = vals.first().map(String::as_str).unwrap_or("");
            let v1 = vals.get(1).map(String::as_str).unwrap_or("");
            match key {
                "size" if vals.len() >= 2 => {
                    page.size = Some([parse_u32(v0).unwrap_or(0), parse_u32(v1).unwrap_or(0)]);
                }
                "format" => page.format = Some(vals.join(", ")),
                "filter" => page.filter = vals,
                "repeat" => page.repeat = Some(vals.join(", ")),
                "pma" => page.pma = v0 == "true",
                _ => {}
            }
        }
    }
    if let Some(p) = current_page.as_mut() {
        flush_region(p, &mut current_region);
    }
    if let Some(page) = current_page.take() {
        atlas.pages.push(page);
    }
    Ok(atlas)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_modern_atlas_and_rotated_pixel_unpack() {
        let text = "\
demo.png
size: 8, 8
format: RGBA8888
filter: Linear, Linear
repeat: none
pma: false
iconA
  xy: 1, 2
  size: 2, 3
  orig: 4, 5
  offset: 1, 1
  index: 7
  rotate: true
  customKey: a, b
iconB
  bounds: 4, 1, 2, 3
  offsets: 0, 0, 2, 3
  rotate: false

other.png
size: 4, 4
second
  bounds: 0, 0, 4, 4
";
        let atlas = parse_atlas(text).expect("atlas parse");
        assert_eq!(atlas.pages.len(), 2);
        let p0 = &atlas.pages[0];
        assert_eq!(p0.size, Some([8, 8]));
        assert_eq!(p0.regions.len(), 2);
        let ra = &p0.regions[0];
        assert_eq!((ra.width, ra.height), (2, 3));
        assert_eq!((ra.packed_width(), ra.packed_height()), (3, 2));
        assert_eq!(ra.degrees, 90);
        assert_eq!((ra.original_width, ra.original_height, ra.offset_x, ra.offset_y), (4, 5, 1, 1));
        assert_eq!(ra.top_whitespace(), 5 - 1 - 3);
        assert!(ra.names.contains(&"customKey".to_owned()));
        assert_eq!(p0.regions[1].index, 0);

        // Build 8x8 page with unique colors and verify 90-deg unpack orientation:
        // upright 2x3 pixels labelled by upright index; page position of upright (i, j)
        // is (x + j, y + (width - 1 - i)).
        let mut page = vec![0u8; 8 * 8 * 4];
        for j in 0..3u32 {
            for i in 0..2u32 {
                let px = (ra.x + j) as usize;
                let py = (ra.y + (ra.width - 1 - i)) as usize;
                let idx = (py * 8 + px) * 4;
                page[idx] = (j * 10 + i + 1) as u8; // R channel tag
                page[idx + 3] = 255;
            }
        }
        let up = ra.extract_upright(&page, 8, 8).expect("extract");
        assert_eq!(up.len(), 2 * 3 * 4);
        for j in 0..3usize {
            for i in 0..2usize {
                assert_eq!(up[(j * 2 + i) * 4], (j * 10 + i + 1) as u8);
            }
        }
        let canvas = ra.place_in_original_canvas(&up);
        assert_eq!(canvas.len(), 4 * 5 * 4);
        // left = offset_x = 1, top_from_top = origH - offsetY - rh = 5 - 1 - 3 = 1.
        let dst_idx = ((1 * 4 + 1) * 4) as usize;
        assert_eq!(canvas[dst_idx], 1);
    }
}
