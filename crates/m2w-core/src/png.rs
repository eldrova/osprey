//! The header check for an `image` item (docs/protocol.md section 5.4).
//!
//! An image travels as PNG bytes and is decoded only by the platform's own PNG decoder. A small
//! PNG can still decode to gigabytes, so before anything decodes it, this reads the signature
//! and `IHDR` and caps the size it would decode to. The sender runs it before Ask, the receiver
//! once the item is whole, and both apps before a clipboard write. It never decodes, and it
//! leaves the CRC and every later chunk to the decoder.

use std::fmt;

use crate::wire;

/// The 8 bytes every PNG starts with.
pub const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
/// The signature and a whole `IHDR` chunk, the fewest bytes the check reads.
pub const HEADER_LEN: usize = 33;
/// Largest width or height.
pub const MAX_SIDE: u32 = 16_384;
/// Most pixels, width times height: 128 MiB as 32-bit pixels.
pub const MAX_PIXELS: u64 = 32 * 1024 * 1024;

/// Why bytes are not an image this protocol takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PngError {
    /// Fewer bytes than `HEADER_LEN`, or more than `wire::MAX_IMAGE_SIZE`.
    Size,
    /// No PNG signature, or no `IHDR` of length 13 right after it.
    NotPng,
    /// A width or height of 0, or over `MAX_SIDE`.
    Side,
    /// Width times height is over `MAX_PIXELS`.
    Pixels,
    /// A bit depth and colour type pair PNG does not allow, or an unknown method.
    Format,
}

impl fmt::Display for PngError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PngError::Size => "the image is empty or too large",
            PngError::NotPng => "the image is not a PNG",
            PngError::Side => "the image is too wide or too tall",
            PngError::Pixels => "the image has too many pixels",
            PngError::Format => "the PNG header is invalid",
        })
    }
}

impl std::error::Error for PngError {}

/// What the header says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub width: u32,
    pub height: u32,
}

/// Checks the size of `bytes`, the signature and `IHDR`, and the limits in docs/protocol.md
/// section 9.
pub fn check(bytes: &[u8]) -> Result<Header, PngError> {
    if bytes.len() < HEADER_LEN || bytes.len() as u64 > wire::MAX_IMAGE_SIZE {
        return Err(PngError::Size);
    }
    if bytes[..8] != SIGNATURE || bytes[8..12] != [0, 0, 0, 13] || &bytes[12..16] != b"IHDR" {
        return Err(PngError::NotPng);
    }
    let read = |at: usize| u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let (width, height) = (read(16), read(20));
    if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
        return Err(PngError::Side);
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(PngError::Pixels);
    }
    let (depth, colour) = (bytes[24], bytes[25]);
    let allowed = match colour {
        0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(depth, 1 | 2 | 4 | 8),
        2 | 4 | 6 => matches!(depth, 8 | 16),
        _ => false,
    };
    // Compression, filter and interlace method.
    if !allowed || bytes[26] != 0 || bytes[27] != 0 || bytes[28] > 1 {
        return Err(PngError::Format);
    }
    Ok(Header { width, height })
}

/// A PNG header for tests and probes: `width` by `height`, 8-bit RGBA, with a zero CRC and
/// nothing after it. It passes `check` and no decoder.
pub fn header_for_tests(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = SIGNATURE.to_vec();
    bytes.extend_from_slice(&[0, 0, 0, 13]);
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
    bytes.extend_from_slice(&[0; 4]);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_header_passes_and_gives_its_size() {
        assert_eq!(check(&header_for_tests(1920, 1080)), Ok(Header { width: 1920, height: 1080 }));
        assert_eq!(header_for_tests(1, 1).len(), HEADER_LEN);
    }

    #[test]
    fn sizes_outside_the_limits_are_refused() {
        assert_eq!(check(&header_for_tests(1, 1)[..HEADER_LEN - 1]), Err(PngError::Size));
        let mut large = header_for_tests(1, 1);
        large.resize(wire::MAX_IMAGE_SIZE as usize, 0);
        assert!(check(&large).is_ok());
        large.push(0);
        assert_eq!(check(&large), Err(PngError::Size));
    }

    #[test]
    fn sides_and_pixels_are_capped() {
        assert_eq!(check(&header_for_tests(0, 10)), Err(PngError::Side));
        assert_eq!(check(&header_for_tests(10, 0)), Err(PngError::Side));
        assert_eq!(check(&header_for_tests(MAX_SIDE + 1, 1)), Err(PngError::Side));
        assert_eq!(check(&header_for_tests(1, u32::MAX)), Err(PngError::Side));
        assert!(check(&header_for_tests(MAX_SIDE, 2048)).is_ok());
        assert_eq!(check(&header_for_tests(MAX_SIDE, 2049)), Err(PngError::Pixels));
        assert_eq!(check(&header_for_tests(MAX_SIDE, MAX_SIDE)), Err(PngError::Pixels));
    }

    #[test]
    fn anything_but_a_png_header_is_refused() {
        let good = header_for_tests(4, 4);
        let broken = |at: usize, value: u8| {
            let mut bytes = good.clone();
            bytes[at] = value;
            check(&bytes)
        };
        assert_eq!(broken(0, 0x88), Err(PngError::NotPng));
        assert_eq!(broken(11, 14), Err(PngError::NotPng), "IHDR is 13 bytes");
        assert_eq!(broken(12, b'i'), Err(PngError::NotPng));
        assert_eq!(broken(26, 1), Err(PngError::Format), "compression");
        assert_eq!(broken(27, 1), Err(PngError::Format), "filter");
        assert_eq!(broken(28, 2), Err(PngError::Format), "interlace");
        assert!(broken(28, 1).is_ok(), "Adam7");
        let mut jpeg = good.clone();
        jpeg[..3].copy_from_slice(&[0xFF, 0xD8, 0xFF]);
        assert_eq!(check(&jpeg), Err(PngError::NotPng));
    }

    #[test]
    fn only_the_depths_png_allows_for_each_colour_type_pass() {
        let allowed: &[(u8, &[u8])] =
            &[(0, &[1, 2, 4, 8, 16]), (2, &[8, 16]), (3, &[1, 2, 4, 8]), (4, &[8, 16]), (6, &[8, 16])];
        for colour in 0..=8u8 {
            for depth in 0..=32u8 {
                let mut bytes = header_for_tests(2, 2);
                bytes[24] = depth;
                bytes[25] = colour;
                let ok = allowed.iter().any(|(c, depths)| *c == colour && depths.contains(&depth));
                assert_eq!(check(&bytes).is_ok(), ok, "colour {colour} depth {depth}");
            }
        }
    }
}
