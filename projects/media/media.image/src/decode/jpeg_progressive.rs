//! T.81 Annex G: assemble quantized blocks across scans before applying IDCT.
use super::{DecodeError, Frame, HuffmanTable, ScanReader, ZIGZAG, cosine_table, idct, read_marker, write_block};

struct Plane {
    stride: usize,
    blocks: Vec<[i16; 64]>,
    approximation: [Option<u8>; 64],
}

pub(super) struct Coefficients(Vec<Plane>);

const BAD: DecodeError = DecodeError::Malformed("invalid progressive JPEG coefficient stream");
fn narrow(x: i32) -> Result<i16, DecodeError> {
    i16::try_from(x).map_err(|_| BAD)
}

impl Coefficients {
    pub(super) fn new(frame: &Frame) -> Result<Self, DecodeError> {
        let cols = (frame.width as usize).div_ceil(8 * frame.max_h);
        let rows = (frame.height as usize).div_ceil(8 * frame.max_v);
        let mut planes = Vec::new();
        for c in &frame.components {
            let stride = cols * c.h;
            let count = stride.checked_mul(rows).and_then(|n| n.checked_mul(c.v)).ok_or(BAD)?;
            let mut blocks = Vec::new();
            blocks.try_reserve_exact(count).map_err(|_| BAD)?;
            blocks.resize(count, [0; 64]);
            planes.push(Plane { stride, blocks, approximation: [None; 64] });
        }
        Ok(Self(planes))
    }

    pub(super) fn scan(
        &mut self,
        mut reader: ScanReader<'_>,
        frame: &Frame,
        header: &[u8],
        dc: &[Option<HuffmanTable>; 4],
        ac: &[Option<HuffmanTable>; 4],
        restart: usize,
    ) -> Result<usize, DecodeError> {
        let count = usize::from(*header.first().ok_or(BAD)?);
        if !(1..=frame.components.len()).contains(&count) || header.len() != 4 + count * 2 {
            return Err(BAD);
        }
        let end = 1 + count * 2;
        let (ss, se) = (usize::from(header[end]), usize::from(header[end + 1]));
        let (ah, al) = (header[end + 2] >> 4, header[end + 2] & 15);
        if ss > se || se > 63 || (ss == 0 && se != 0) || (ss != 0 && count != 1) || ah > 13 || al > 13 || (ah != 0 && ah != al + 1) {
            return Err(BAD);
        }
        let mut selectors = Vec::with_capacity(count);
        let mut seen = [false; 3];
        for p in header[1..end].chunks_exact(2) {
            let ci = frame.components.iter().position(|c| c.id == p[0]).ok_or(BAD)?;
            if std::mem::replace(&mut seen[ci], true) {
                return Err(BAD);
            }
            let (td, ta) = (usize::from(p[1] >> 4), usize::from(p[1] & 15));
            if td >= 4 || ta >= 4 {
                return Err(BAD);
            }
            let table = if ss > 0 {
                Some(ac[ta].as_ref().ok_or(BAD)?)
            }
            else if ah == 0 {
                Some(dc[td].as_ref().ok_or(BAD)?)
            }
            else {
                None
            };
            let approx = &mut self.0[ci].approximation;
            if ss != 0 && approx[0].is_none() {
                return Err(BAD);
            }
            let expected = if ah == 0 { None } else { Some(ah) };
            if approx[ss..=se].iter().any(|a| *a != expected) {
                return Err(BAD);
            }
            approx[ss..=se].fill(Some(al));
            selectors.push((ci, table));
        }
        let (cols, rows) = if count == 1 {
            let c = &frame.components[selectors[0].0];
            (c.pw.div_ceil(8), c.ph.div_ceil(8))
        }
        else {
            ((frame.width as usize).div_ceil(8 * frame.max_h), (frame.height as usize).div_ceil(8 * frame.max_v))
        };
        let mut predictors = [0i32; 3];
        let mut eob = 0usize;
        let mut next_rst = 0u8;
        for i in 0..cols * rows {
            if restart != 0 && i != 0 && i % restart == 0 {
                if eob != 0 {
                    return Err(BAD);
                }
                let (marker, pos) = read_marker(reader.data, reader.pos)?;
                if marker != 0xD0 + next_rst {
                    return Err(BAD);
                }
                reader.pos = pos;
                reader.bit = -1;
                next_rst = (next_rst + 1) & 7;
                predictors.fill(0);
            }
            for &(ci, table) in &selectors {
                let c = &frame.components[ci];
                let (h, v) = if count == 1 { (1, 1) } else { (c.h, c.v) };
                let p = &mut self.0[ci];
                for y in 0..v {
                    for x in 0..h {
                        let b = &mut p.blocks[(i / cols * v + y) * p.stride + i % cols * h + x];
                        if ss == 0 {
                            if let Some(table) = table {
                                let size = reader.symbol(table)?;
                                if size > 11 {
                                    return Err(BAD);
                                }
                                predictors[ci] = predictors[ci].checked_add(reader.extend(u32::from(size))?).ok_or(BAD)?;
                                b[0] = narrow(predictors[ci].checked_mul(1 << al).ok_or(BAD)?)?;
                            }
                            else if reader.bit()? != 0 {
                                b[0] |= 1 << al;
                            }
                        }
                        else {
                            ac_block(&mut reader, table.ok_or(BAD)?, b, ss..=se, ah != 0, al, &mut eob)?;
                        }
                    }
                }
            }
        }
        if eob != 0 {
            return Err(BAD);
        }
        let (marker, _) = read_marker(reader.data, reader.pos)?;
        if marker == 0 || (0xD0..=0xD7).contains(&marker) {
            return Err(BAD);
        }
        Ok(reader.pos)
    }

    pub(super) fn finish(self, frame: &mut Frame, quant: &[[u16; 64]; 4]) -> Result<(), DecodeError> {
        let cos = cosine_table();
        for (p, c) in self.0.into_iter().zip(&mut frame.components) {
            if p.approximation[0].is_none() || quant[c.qt].contains(&0) {
                return Err(BAD);
            }
            let mut plane = std::mem::take(&mut c.plane);
            for y in 0..c.ph.div_ceil(8) {
                for x in 0..c.pw.div_ceil(8) {
                    let b = &p.blocks[y * p.stride + x];
                    let mut natural = [0; 64];
                    for (k, &v) in b.iter().enumerate() {
                        natural[ZIGZAG[k]] = i32::from(v) * i32::from(quant[c.qt][k]);
                    }
                    let mut pixels = [0; 64];
                    idct(&natural, &cos, &mut pixels);
                    write_block(&mut plane, c, x, y, &pixels);
                }
            }
            c.plane = plane;
        }
        Ok(())
    }
}

fn refine(reader: &mut ScanReader<'_>, c: &mut i16, bit: i16) -> Result<(), DecodeError> {
    if reader.bit()? != 0 && *c & bit == 0 {
        *c = narrow(i32::from(*c) + if *c < 0 { -i32::from(bit) } else { i32::from(bit) })?;
    }
    Ok(())
}

fn ac_block(
    reader: &mut ScanReader<'_>,
    table: &HuffmanTable,
    block: &mut [i16; 64],
    band: std::ops::RangeInclusive<usize>,
    refinement: bool,
    al: u8,
    eob: &mut usize,
) -> Result<(), DecodeError> {
    let (mut k, last) = (*band.start(), *band.end());
    let bit = 1i16 << al;
    if *eob == 0 {
        while k <= last {
            let rs = reader.symbol(table)?;
            let (mut run, size) = (usize::from(rs >> 4), rs & 15);
            if size == 0 && run < 15 {
                *eob = (1usize << run) + reader.bits(run as u32)? as usize;
                break;
            }
            if refinement {
                let value = match size {
                    0 => None,
                    1 => Some(if reader.bit()? != 0 { bit } else { -bit }),
                    _ => return Err(BAD),
                };
                loop {
                    if k > last {
                        return Err(BAD);
                    }
                    let c = &mut block[k];
                    if *c != 0 {
                        refine(reader, c, bit)?;
                    }
                    else if run == 0 {
                        if let Some(value) = value {
                            *c = value;
                        }
                        k += 1;
                        break;
                    }
                    else {
                        run -= 1;
                    }
                    k += 1;
                }
            }
            else if size == 0 {
                k += 16;
                if k > last + 1 {
                    return Err(BAD);
                }
            }
            else {
                k += run;
                if k > last || size > 10 {
                    return Err(BAD);
                }
                block[k] = narrow(reader.extend(u32::from(size))? * i32::from(bit))?;
                k += 1;
            }
        }
    }
    if *eob != 0 {
        if refinement {
            for c in &mut block[k..last + 1] {
                if *c != 0 {
                    refine(reader, c, bit)?;
                }
            }
        }
        *eob -= 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::decode::{DecodeError, DecodeLimits, decode_jpeg};

    // Pillow/libjpeg encodings of the same nonconstant 23 × 15 luma pattern with
    // identical quantization. The progressive file uses restart markers.
    #[test]
    fn progressive_refinement_and_restarts_recover_sequential_samples() {
        let progressive = include_bytes!("jpeg-progressive-fixture.jpg");
        let baseline = include_bytes!("jpeg-baseline-fixture.jpg");
        assert!(progressive.windows(2).any(|s| s == [0xff, 0xd0]));
        let limits = DecodeLimits::pixel_budget(23 * 15);
        let expected = decode_jpeg(baseline, limits).unwrap().bitmap;
        let actual = decode_jpeg(progressive, limits).unwrap().bitmap;
        assert_eq!((actual.width, actual.height), (23, 15));
        assert_eq!(actual.rgba, expected.rgba);
        assert!(matches!(decode_jpeg(progressive, DecodeLimits::pixel_budget(200)), Err(DecodeError::PixelBudget { .. })));
        let mut invalid = progressive.to_vec();
        let marker = invalid.windows(2).position(|m| m == [0xff, 0xd0]).unwrap();
        invalid[marker + 1] = 0xd1;
        assert!(decode_jpeg(&invalid, limits).is_err());
        assert!(decode_jpeg(&progressive[..progressive.len() - 2], limits).is_err());
    }
}
