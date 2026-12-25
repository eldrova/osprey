//! Pictures on the Windows clipboard, as bytes: a `CF_DIB` or `CF_DIBV5` block read into plain
//! pixels for the PNG encoder, and pixels made into a `CF_DIBV5` block for a received image.
//! Nothing here touches the clipboard; `apps/windows/src/shell.rs` moves the blocks.
//!
//! A DIB is a `BITMAPINFOHEADER` (40 bytes) or a later, longer header, then three colour masks
//! when a 40-byte header says `BI_BITFIELDS`, then a colour table for 8 bits or fewer, then rows
//! padded to 4 bytes, bottom row first unless the height is negative. Only 24 and 32 bits per
//! pixel are read: screenshots and every browser and Office copy use them.

/// Largest width or height, as `osprey_core::png::MAX_SIDE`, so whatever is read here can go.
pub const MAX_SIDE: u32 = 16_384;
/// Most pixels, as `osprey_core::png::MAX_PIXELS`.
pub const MAX_PIXELS: u64 = 32 * 1024 * 1024;

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;
const INFO_HEADER: usize = 40;
const V5_HEADER: usize = 124;
/// `LCS_sRGB`, 'sRGB'.
const LCS_SRGB: u32 = 0x7352_4742;
/// `LCS_GM_IMAGES`.
const LCS_GM_IMAGES: u32 = 4;

/// Pixels in rows from the top, 4 bytes each in the order blue, green, red, alpha, with alpha
/// not premultiplied.
#[derive(Clone, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    /// Every alpha is 255, so the encoder can leave alpha out.
    pub opaque: bool,
}

impl std::fmt::Debug for Pixels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pixels({}x{}, opaque {})", self.width, self.height, self.opaque)
    }
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn i32_at(bytes: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// One colour mask: where its bits start and how many there are. A mask of no bits reads 0.
#[derive(Clone, Copy)]
struct Mask {
    shift: u32,
    bits: u32,
}

impl Mask {
    /// None for a mask whose bits are not one run, which no real producer writes.
    fn of(mask: u32) -> Option<Mask> {
        if mask == 0 {
            return Some(Mask { shift: 0, bits: 0 });
        }
        let shift = mask.trailing_zeros();
        let bits = (mask >> shift).trailing_ones();
        let run = if bits == 32 { u32::MAX } else { (1u32 << bits) - 1 };
        (mask >> shift == run).then_some(Mask { shift, bits })
    }

    /// The channel scaled to 8 bits.
    fn read(self, pixel: u32) -> u8 {
        if self.bits == 0 {
            return 0;
        }
        let value = (u64::from(pixel) >> self.shift) & ((1u64 << self.bits) - 1);
        ((value * 255 + ((1u64 << self.bits) - 1) / 2) / ((1u64 << self.bits) - 1)) as u8
    }
}

/// Reads a `CF_DIB` or `CF_DIBV5` block. None for a form this does not read, a block shorter
/// than its rows, or a size over the limits.
pub fn from_dib(block: &[u8]) -> Option<Pixels> {
    let header = u32_at(block, 0)? as usize;
    if header < INFO_HEADER || header > block.len() {
        return None;
    }
    let width = i32_at(block, 4)?;
    let height = i32_at(block, 8)?;
    let depth = u16_at(block, 14)?;
    let compression = u32_at(block, 16)?;
    let colours_used = u32_at(block, 32)?;
    if width <= 0 || height == 0 || height == i32::MIN || !matches!(depth, 24 | 32) {
        return None;
    }
    let (width, top_down, rows) = (width as u32, height < 0, height.unsigned_abs());
    if width > MAX_SIDE || rows > MAX_SIDE || u64::from(width) * u64::from(rows) > MAX_PIXELS {
        return None;
    }

    // Masks and where the pixels start.
    let mut start = header;
    let masks = match (compression, depth) {
        (BI_RGB, _) => None,
        (BI_BITFIELDS | BI_ALPHABITFIELDS, 32) => {
            // After a 40-byte header the masks follow it; a longer header holds them, in the
            // same place.
            let count = if compression == BI_ALPHABITFIELDS { 4 } else { 3 };
            if header == INFO_HEADER {
                start += 4 * count;
            }
            let at = INFO_HEADER;
            let alpha = if count == 4 || header >= 56 { u32_at(block, at + 12)? } else { 0 };
            Some([u32_at(block, at)?, u32_at(block, at + 4)?, u32_at(block, at + 8)?, alpha])
        }
        _ => return None,
    };
    let stride = (width as usize * usize::from(depth)).div_ceil(32) * 4;
    let image = stride.checked_mul(rows as usize)?;
    // Windows writes the masks again after a longer header when it makes a DIBV5 itself, as
    // it does for a screenshot: skip them when they repeat the header's and the pixels still
    // fit after them. Not by length, since a global block may be rounded up.
    if let Some([red, green, blue, _]) = masks
        && header > INFO_HEADER
    {
        let repeated = [u32_at(block, start), u32_at(block, start + 4), u32_at(block, start + 8)];
        if repeated == [Some(red), Some(green), Some(blue)]
            && block.len() >= start.checked_add(12)?.checked_add(image)?
        {
            start += 12;
        }
    }
    // A colour table can sit before the pixels even at these depths.
    start = start.checked_add(colours_used as usize * 4)?;

    let needed = start.checked_add(image)?;
    if block.len() < needed {
        return None;
    }
    let data = &block[start..needed];

    let channels = match masks {
        Some(masks) => Some([Mask::of(masks[0])?, Mask::of(masks[1])?, Mask::of(masks[2])?, Mask::of(masks[3])?]),
        None => None,
    };
    let mut bgra = Vec::with_capacity(width as usize * rows as usize * 4);
    for row in 0..rows as usize {
        let source = if top_down { row } else { rows as usize - 1 - row };
        let line = &data[source * stride..source * stride + stride];
        for x in 0..width as usize {
            match (depth, channels) {
                (24, _) => {
                    let p = &line[x * 3..x * 3 + 3];
                    bgra.extend_from_slice(&[p[0], p[1], p[2], 255]);
                }
                (_, None) => bgra.extend_from_slice(&line[x * 4..x * 4 + 4]),
                (_, Some([red, green, blue, alpha])) => {
                    let pixel = u32::from_le_bytes(line[x * 4..x * 4 + 4].try_into().ok()?);
                    let a = if alpha.bits == 0 { 255 } else { alpha.read(pixel) };
                    bgra.extend_from_slice(&[blue.read(pixel), green.read(pixel), red.read(pixel), a]);
                }
            }
        }
    }
    // A 32-bit DIB with no alpha mask, or one whose alpha is all zero, as a screenshot's, is
    // opaque: its fourth byte means nothing.
    let alpha_meant = depth == 32 && channels.is_none_or(|[.., alpha]| alpha.bits > 0);
    let all_zero = bgra.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0);
    if !alpha_meant || all_zero {
        bgra.as_chunks_mut::<4>().0.iter_mut().for_each(|pixel| pixel[3] = 255);
    }
    let opaque = bgra.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255);
    Some(Pixels { width, height: rows, bgra, opaque })
}

/// A `CF_DIBV5` block for `pixels`: 32 bits, `BI_RGB`, sRGB, bottom row first, with the alpha
/// mask filled in for readers that take alpha from it. Windows makes `CF_DIB` and `CF_BITMAP`
/// from it for programs that ask for those. Not `BI_BITFIELDS`: Windows' own DIBV5 blocks
/// repeat the masks after the 124-byte header (seen on a Win+Shift+S screenshot, 2026-12-06),
/// against the format's documentation, so with masks the system and a reader that follows the
/// documentation would start the pixels 12 bytes apart. `BI_RGB` has no masks to place, and
/// programs that keep alpha take the `PNG` written beside it.
pub fn to_dibv5(pixels: &Pixels) -> Vec<u8> {
    let size = pixels.bgra.len();
    let mut block = Vec::with_capacity(V5_HEADER + size);
    let mut put = |value: u32| block.extend_from_slice(&value.to_le_bytes());
    put(V5_HEADER as u32);
    put(pixels.width);
    put(pixels.height);
    put(1 | (32 << 16)); // planes, then bits per pixel
    put(BI_RGB);
    put(size as u32);
    put(0); // pixels per metre, x
    put(0); // and y
    put(0); // colours used
    put(0); // colours important
    put(0x00FF_0000); // red
    put(0x0000_FF00); // green
    put(0x0000_00FF); // blue
    put(0xFF00_0000); // alpha
    put(LCS_SRGB);
    for _ in 0..9 {
        put(0); // endpoints
    }
    for _ in 0..3 {
        put(0); // gamma
    }
    put(LCS_GM_IMAGES);
    put(0); // profile data
    put(0); // profile size
    put(0); // reserved
    let row = pixels.width as usize * 4;
    if row > 0 {
        for line in pixels.bgra.chunks_exact(row).rev() {
            block.extend_from_slice(line);
        }
    }
    block
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 40-byte header for `width` by `height` at `depth`, with `compression`.
    fn info(width: i32, height: i32, depth: u16, compression: u32) -> Vec<u8> {
        let mut block = Vec::new();
        block.extend_from_slice(&40u32.to_le_bytes());
        block.extend_from_slice(&width.to_le_bytes());
        block.extend_from_slice(&height.to_le_bytes());
        block.extend_from_slice(&1u16.to_le_bytes());
        block.extend_from_slice(&depth.to_le_bytes());
        block.extend_from_slice(&compression.to_le_bytes());
        block.extend_from_slice(&[0; 20]);
        block
    }

    fn masks(block: &mut Vec<u8>, masks: &[u32]) {
        masks.iter().for_each(|mask| block.extend_from_slice(&mask.to_le_bytes()));
    }

    #[test]
    fn a_24_bit_dib_reads_bottom_up_with_padded_rows() {
        // 3 by 2: each row is 9 bytes and 3 of padding. The bottom row comes first.
        let mut block = info(3, 2, 24, BI_RGB);
        block.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 0xEE, 0xEE, 0xEE]);
        block.extend_from_slice(&[10, 11, 12, 13, 14, 15, 16, 17, 18, 0xEE, 0xEE, 0xEE]);
        let pixels = from_dib(&block).unwrap();
        assert_eq!((pixels.width, pixels.height, pixels.opaque), (3, 2, true));
        assert_eq!(
            pixels.bgra,
            [10, 11, 12, 255, 13, 14, 15, 255, 16, 17, 18, 255, 1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255]
        );
    }

    #[test]
    fn a_negative_height_is_top_down() {
        let mut block = info(1, -2, 24, BI_RGB);
        block.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
        assert_eq!(from_dib(&block).unwrap().bgra, [1, 2, 3, 255, 4, 5, 6, 255]);
    }

    #[test]
    fn a_32_bit_dib_with_all_zero_alpha_is_opaque() {
        // As PrtScn leaves it.
        let mut block = info(2, 1, 32, BI_RGB);
        block.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
        let pixels = from_dib(&block).unwrap();
        assert_eq!(pixels.bgra, [1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(pixels.opaque);
    }

    #[test]
    fn bitfields_after_a_40_byte_header_are_read_and_skipped() {
        let mut block = info(2, 1, 32, BI_BITFIELDS);
        masks(&mut block, &[0x00FF_0000, 0x0000_FF00, 0x0000_00FF]);
        block.extend_from_slice(&[1, 2, 3, 77, 4, 5, 6, 0]);
        // No alpha mask: the fourth byte means nothing.
        assert_eq!(from_dib(&block).unwrap().bgra, [1, 2, 3, 255, 4, 5, 6, 255]);

        let mut swapped = info(1, 1, 32, BI_BITFIELDS);
        masks(&mut swapped, &[0x0000_00FF, 0x0000_FF00, 0x00FF_0000]);
        swapped.extend_from_slice(&[1, 2, 3, 0]);
        assert_eq!(from_dib(&swapped).unwrap().bgra, [3, 2, 1, 255], "red in the low byte");
    }

    #[test]
    fn a_v5_block_keeps_its_alpha_and_round_trips() {
        let pixels = Pixels {
            width: 2,
            height: 2,
            bgra: vec![1, 2, 3, 128, 4, 5, 6, 255, 7, 8, 9, 0, 10, 11, 12, 255],
            opaque: false,
        };
        let block = to_dibv5(&pixels);
        assert_eq!(block.len(), 124 + 16);
        assert_eq!(&block[124..132], &[7, 8, 9, 0, 10, 11, 12, 255], "bottom row first");
        assert_eq!(from_dib(&block), Some(pixels));
    }

    #[test]
    fn a_v5_block_as_windows_makes_it_skips_the_repeated_masks() {
        // As a Win+Shift+S screenshot's CF_DIBV5: the masks in the header and again after it.
        let mut block = to_dibv5(&Pixels { width: 2, height: 1, bgra: vec![0; 8], opaque: false });
        block[16..20].copy_from_slice(&BI_BITFIELDS.to_le_bytes());
        block.truncate(V5_HEADER);
        masks(&mut block, &[0x00FF_0000, 0x0000_FF00, 0x0000_00FF]);
        block.extend_from_slice(&[1, 2, 3, 255, 4, 5, 6, 255]);
        assert_eq!(from_dib(&block).unwrap().bgra, [1, 2, 3, 255, 4, 5, 6, 255]);
        // Rounded up by the allocator: still found by the masks, not by the length.
        block.extend_from_slice(&[0; 16]);
        assert_eq!(from_dib(&block).unwrap().bgra, [1, 2, 3, 255, 4, 5, 6, 255]);
        // Pixels that only look like masks, with no room for the masks before them, stay.
        let mut plain = to_dibv5(&Pixels { width: 3, height: 1, bgra: vec![0; 12], opaque: false });
        plain[16..20].copy_from_slice(&BI_BITFIELDS.to_le_bytes());
        plain.truncate(V5_HEADER);
        masks(&mut plain, &[0x00FF_0000, 0x0000_FF00, 0x0000_00FF]);
        assert_eq!(from_dib(&plain).unwrap().bgra.len(), 12);
    }

    #[test]
    fn what_is_written_names_no_masks() {
        let block = to_dibv5(&Pixels { width: 1, height: 1, bgra: vec![1, 2, 3, 4], opaque: false });
        assert_eq!(u32_at(&block, 16), Some(BI_RGB));
        assert_eq!(&block[V5_HEADER..], &[1, 2, 3, 4], "the pixels right after the header");
    }

    #[test]
    fn a_colour_table_before_the_pixels_is_skipped() {
        let mut block = info(1, 1, 24, BI_RGB);
        block[32..36].copy_from_slice(&2u32.to_le_bytes());
        block.extend_from_slice(&[0xAA; 8]);
        block.extend_from_slice(&[1, 2, 3, 0]);
        assert_eq!(from_dib(&block).unwrap().bgra, [1, 2, 3, 255]);
    }

    #[test]
    fn what_cannot_be_read_gives_none() {
        let mut short = info(4, 4, 24, BI_RGB);
        short.extend_from_slice(&[0; 47]);
        assert_eq!(from_dib(&short), None, "one byte short of its rows");
        assert_eq!(from_dib(&info(1, 1, 8, BI_RGB)), None, "palette");
        assert_eq!(from_dib(&info(1, 1, 16, BI_RGB)), None, "16 bits");
        assert_eq!(from_dib(&info(1, 1, 24, 1)), None, "run-length");
        assert_eq!(from_dib(&info(0, 1, 24, BI_RGB)), None);
        assert_eq!(from_dib(&info(1, 0, 24, BI_RGB)), None);
        assert_eq!(from_dib(&info(1, i32::MIN, 24, BI_RGB)), None);
        assert_eq!(from_dib(&info(MAX_SIDE as i32 + 1, 1, 24, BI_RGB)), None);
        assert_eq!(from_dib(&info(MAX_SIDE as i32, 2049, 24, BI_RGB)), None, "pixels");
        assert_eq!(from_dib(&[40, 0, 0]), None);
        let mut header_past_end = info(1, 1, 24, BI_RGB);
        header_past_end[0] = 200;
        assert_eq!(from_dib(&header_past_end), None);
        let mut broken_mask = info(1, 1, 32, BI_BITFIELDS);
        masks(&mut broken_mask, &[0x00F0_F000, 0x0000_FF00, 0x0000_00FF]);
        broken_mask.extend_from_slice(&[0; 4]);
        assert_eq!(from_dib(&broken_mask), None);
    }

    #[test]
    fn five_bit_masks_scale_to_eight_bits() {
        let mask = Mask::of(0x1F).unwrap();
        assert_eq!((mask.read(0x1F), mask.read(0), mask.read(0x10)), (255, 0, 132));
        let full = Mask::of(u32::MAX).unwrap();
        assert_eq!(full.read(u32::MAX), 255);
    }
}
