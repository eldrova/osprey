//! A minimal TrueType reader: enough of `cmap`, `glyf`, `hmtx` and the metrics tables to draw
//! panel text from a system font on this Mac. No font crate is approved for this repository, and
//! tiny-skia draws no text. Glyph outlines only: no hinting, kerning, shaping or variations.

use std::fmt;

#[derive(Debug)]
pub struct FontError(String);

impl fmt::Display for FontError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for FontError {
    fn from(message: String) -> FontError {
        FontError(message)
    }
}

fn error<T>(message: impl Into<String>) -> Result<T, FontError> {
    Err(FontError(message.into()))
}

/// One point of a contour, in font units, y up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
    pub on_curve: bool,
}

pub type Contour = Vec<Point>;

/// One face of a font file.
pub struct Face {
    data: Vec<u8>,
    units_per_em: f32,
    long_offsets: bool,
    glyph_count: u16,
    metric_count: u16,
    pub ascender: f32,
    pub descender: f32,
    /// The OS/2 weight class, 400 for regular.
    pub weight: u16,
    pub italic: bool,
    cmap: Cmap,
    loca: usize,
    glyf: usize,
    hmtx: usize,
}

enum Cmap {
    /// Format 4 segments: end, start, delta, range offset position.
    Segments(Vec<(u16, u16, i16, usize)>),
    /// Format 12 groups: first, last, first glyph.
    Groups(Vec<(u32, u32, u32)>),
}

fn u16_at(data: &[u8], at: usize) -> Result<u16, FontError> {
    match data.get(at..at + 2) {
        Some(b) => Ok(u16::from_be_bytes([b[0], b[1]])),
        None => error(format!("read past the end at {at}")),
    }
}

fn i16_at(data: &[u8], at: usize) -> Result<i16, FontError> {
    u16_at(data, at).map(|v| v as i16)
}

fn u32_at(data: &[u8], at: usize) -> Result<u32, FontError> {
    match data.get(at..at + 4) {
        Some(b) => Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]])),
        None => error(format!("read past the end at {at}")),
    }
}

/// The start of each face in `data`: one for a `.ttf`, several for a `.ttc`.
pub fn face_offsets(data: &[u8]) -> Result<Vec<usize>, FontError> {
    if data.get(0..4) == Some(b"ttcf") {
        let count = u32_at(data, 8)? as usize;
        (0..count)
            .map(|index| u32_at(data, 12 + 4 * index).map(|v| v as usize))
            .collect()
    } else {
        Ok(vec![0])
    }
}

impl Face {
    pub fn parse(data: Vec<u8>, offset: usize) -> Result<Face, FontError> {
        let count = u16_at(&data, offset + 4)? as usize;
        let find = |tag: &[u8; 4]| -> Result<Option<usize>, FontError> {
            for index in 0..count {
                let record = offset + 12 + 16 * index;
                if data.get(record..record + 4) == Some(tag.as_slice()) {
                    return Ok(Some(u32_at(&data, record + 8)? as usize));
                }
            }
            Ok(None)
        };
        let need = |table: Option<usize>, name: &str| match table {
            Some(at) => Ok(at),
            None => error(format!("no {name} table: only TrueType outlines are read")),
        };
        let head = need(find(b"head")?, "head")?;
        let hhea = need(find(b"hhea")?, "hhea")?;
        let maxp = need(find(b"maxp")?, "maxp")?;
        let cmap = need(find(b"cmap")?, "cmap")?;
        let loca = need(find(b"loca")?, "loca")?;
        let glyf = need(find(b"glyf")?, "glyf")?;
        let hmtx = need(find(b"hmtx")?, "hmtx")?;
        let os2 = find(b"OS/2")?;

        let (weight, italic_os2) = match os2 {
            Some(at) => (u16_at(&data, at + 4)?, u16_at(&data, at + 62)? & 1 != 0),
            None => (400, false),
        };
        let mac_style = u16_at(&data, head + 44)?;
        let cmap = Self::read_cmap(&data, cmap)?;
        Ok(Face {
            units_per_em: f32::from(u16_at(&data, head + 18)?),
            long_offsets: i16_at(&data, head + 50)? != 0,
            glyph_count: u16_at(&data, maxp + 4)?,
            metric_count: u16_at(&data, hhea + 34)?,
            ascender: f32::from(i16_at(&data, hhea + 4)?),
            descender: f32::from(i16_at(&data, hhea + 6)?),
            weight,
            italic: italic_os2 || mac_style & 2 != 0,
            cmap,
            loca,
            glyf,
            hmtx,
            data,
        })
    }

    fn read_cmap(data: &[u8], cmap: usize) -> Result<Cmap, FontError> {
        let count = u16_at(data, cmap + 2)? as usize;
        let mut format4 = None;
        let mut format12 = None;
        for index in 0..count {
            let record = cmap + 4 + 8 * index;
            let platform = u16_at(data, record)?;
            let encoding = u16_at(data, record + 2)?;
            let at = cmap + u32_at(data, record + 4)? as usize;
            let unicode = platform == 0 || (platform == 3 && (encoding == 1 || encoding == 10));
            if !unicode {
                continue;
            }
            match u16_at(data, at)? {
                4 => format4 = format4.or(Some(at)),
                12 => format12 = format12.or(Some(at)),
                _ => {}
            }
        }
        if let Some(at) = format12 {
            let groups = u32_at(data, at + 12)? as usize;
            let mut out = Vec::with_capacity(groups);
            for index in 0..groups {
                let group = at + 16 + 12 * index;
                out.push((
                    u32_at(data, group)?,
                    u32_at(data, group + 4)?,
                    u32_at(data, group + 8)?,
                ));
            }
            return Ok(Cmap::Groups(out));
        }
        let Some(at) = format4 else {
            return error("no Unicode cmap of format 4 or 12");
        };
        let segments = u16_at(data, at + 6)? as usize / 2;
        let ends = at + 14;
        let starts = ends + 2 * segments + 2;
        let deltas = starts + 2 * segments;
        let ranges = deltas + 2 * segments;
        let mut out = Vec::with_capacity(segments);
        for index in 0..segments {
            out.push((
                u16_at(data, ends + 2 * index)?,
                u16_at(data, starts + 2 * index)?,
                i16_at(data, deltas + 2 * index)?,
                ranges + 2 * index,
            ));
        }
        Ok(Cmap::Segments(out))
    }

    /// The glyph for `c`, or 0, the missing glyph.
    pub fn glyph(&self, c: char) -> u16 {
        let code = c as u32;
        match &self.cmap {
            Cmap::Groups(groups) => groups
                .iter()
                .find(|(first, last, _)| (*first..=*last).contains(&code))
                .map(|(first, _, glyph)| (glyph + code - first) as u16)
                .unwrap_or(0),
            Cmap::Segments(segments) => {
                let Ok(code) = u16::try_from(code) else {
                    return 0;
                };
                for &(end, start, delta, range) in segments {
                    if code > end || code < start {
                        continue;
                    }
                    let range_offset = u16_at(&self.data, range).unwrap_or(0) as usize;
                    if range_offset == 0 {
                        return (code as i32 + delta as i32) as u16;
                    }
                    let at = range + range_offset + 2 * (code - start) as usize;
                    let glyph = u16_at(&self.data, at).unwrap_or(0);
                    return if glyph == 0 {
                        0
                    } else {
                        (glyph as i32 + delta as i32) as u16
                    };
                }
                0
            }
        }
    }

    pub fn units_per_em(&self) -> f32 {
        self.units_per_em
    }

    /// The advance width of `glyph` in font units.
    pub fn advance(&self, glyph: u16) -> f32 {
        let index = glyph.min(self.metric_count.saturating_sub(1)) as usize;
        f32::from(u16_at(&self.data, self.hmtx + 4 * index).unwrap_or(0))
    }

    fn glyph_range(&self, glyph: u16) -> Option<(usize, usize)> {
        if glyph >= self.glyph_count {
            return None;
        }
        let index = glyph as usize;
        let (start, end) = if self.long_offsets {
            (
                u32_at(&self.data, self.loca + 4 * index).ok()? as usize,
                u32_at(&self.data, self.loca + 4 * index + 4).ok()? as usize,
            )
        } else {
            (
                u16_at(&self.data, self.loca + 2 * index).ok()? as usize * 2,
                u16_at(&self.data, self.loca + 2 * index + 2).ok()? as usize * 2,
            )
        };
        (end > start).then_some((self.glyf + start, self.glyf + end))
    }

    /// The outline of `glyph` in font units, composites resolved.
    pub fn outline(&self, glyph: u16) -> Vec<Contour> {
        let mut out = Vec::new();
        self.collect(glyph, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], 0, &mut out);
        out
    }

    /// Appends `glyph`'s contours under the affine `m` (a, b, c, d, dx, dy).
    fn collect(&self, glyph: u16, m: [f32; 6], depth: u32, out: &mut Vec<Contour>) {
        if depth > 8 {
            return;
        }
        let Some((start, _)) = self.glyph_range(glyph) else {
            return;
        };
        let Ok(contours) = i16_at(&self.data, start) else {
            return;
        };
        let transform = |x: f32, y: f32| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
        if contours >= 0 {
            if let Ok(simple) = self.simple(start, contours as usize) {
                out.extend(simple.into_iter().map(|contour| {
                    contour
                        .into_iter()
                        .map(|p| {
                            let (x, y) = transform(p.x, p.y);
                            Point {
                                x,
                                y,
                                on_curve: p.on_curve,
                            }
                        })
                        .collect()
                }));
            }
            return;
        }
        // A composite: each component is another glyph under its own transform.
        let mut at = start + 10;
        loop {
            let (Ok(flags), Ok(component)) = (u16_at(&self.data, at), u16_at(&self.data, at + 2))
            else {
                return;
            };
            at += 4;
            let (dx, dy) = if flags & 1 != 0 {
                let pair = (i16_at(&self.data, at), i16_at(&self.data, at + 2));
                at += 4;
                match pair {
                    (Ok(x), Ok(y)) => (f32::from(x), f32::from(y)),
                    _ => return,
                }
            } else {
                let pair = (self.data.get(at), self.data.get(at + 1));
                at += 2;
                match pair {
                    (Some(&x), Some(&y)) => (f32::from(x as i8), f32::from(y as i8)),
                    _ => return,
                }
            };
            // Point matching (flag 2 clear) is rare in Latin fonts and is read as no offset.
            let (dx, dy) = if flags & 2 != 0 { (dx, dy) } else { (0.0, 0.0) };
            let f2dot14 = |at: usize| f32::from(i16_at(&self.data, at).unwrap_or(0)) / 16384.0;
            let (a, b, c, d) = if flags & 0x8 != 0 {
                let s = f2dot14(at);
                at += 2;
                (s, 0.0, 0.0, s)
            } else if flags & 0x40 != 0 {
                let (x, y) = (f2dot14(at), f2dot14(at + 2));
                at += 4;
                (x, 0.0, 0.0, y)
            } else if flags & 0x80 != 0 {
                let v = (f2dot14(at), f2dot14(at + 2), f2dot14(at + 4), f2dot14(at + 6));
                at += 8;
                v
            } else {
                (1.0, 0.0, 0.0, 1.0)
            };
            let (tx, ty) = transform(dx, dy);
            let inner = [
                m[0] * a + m[2] * b,
                m[1] * a + m[3] * b,
                m[0] * c + m[2] * d,
                m[1] * c + m[3] * d,
                tx,
                ty,
            ];
            self.collect(component, inner, depth + 1, out);
            if flags & 0x20 == 0 {
                return;
            }
        }
    }

    fn simple(&self, start: usize, contours: usize) -> Result<Vec<Contour>, FontError> {
        let data = &self.data;
        let mut ends = Vec::with_capacity(contours);
        for index in 0..contours {
            ends.push(u16_at(data, start + 10 + 2 * index)? as usize);
        }
        let points = ends.last().map_or(0, |end| end + 1);
        let instructions = u16_at(data, start + 10 + 2 * contours)? as usize;
        let mut at = start + 12 + 2 * contours + instructions;
        let byte = |at: usize| match data.get(at) {
            Some(&b) => Ok(b),
            None => error("glyph data ends early"),
        };
        let mut flags = Vec::with_capacity(points);
        while flags.len() < points {
            let flag = byte(at)?;
            at += 1;
            flags.push(flag);
            if flag & 8 != 0 {
                let repeat = byte(at)?;
                at += 1;
                for _ in 0..repeat {
                    flags.push(flag);
                }
            }
        }
        flags.truncate(points);
        let mut read_axis = |short: u8, same: u8| -> Result<Vec<f32>, FontError> {
            let mut value = 0i32;
            let mut out = Vec::with_capacity(points);
            for &flag in &flags {
                if flag & short != 0 {
                    let delta = i32::from(byte(at)?);
                    at += 1;
                    value += if flag & same != 0 { delta } else { -delta };
                } else if flag & same == 0 {
                    value += i32::from(i16_at(data, at)?);
                    at += 2;
                }
                out.push(value as f32);
            }
            Ok(out)
        };
        let xs = read_axis(0x02, 0x10)?;
        let ys = read_axis(0x04, 0x20)?;
        let mut out = Vec::with_capacity(contours);
        let mut first = 0;
        for end in ends {
            if end < first || end >= points {
                return error("bad contour end");
            }
            out.push(
                (first..=end)
                    .map(|i| Point {
                        x: xs[i],
                        y: ys[i],
                        on_curve: flags[i] & 1 != 0,
                    })
                    .collect(),
            );
            first = end + 1;
        }
        Ok(out)
    }
}
