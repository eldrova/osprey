//! The JPEG thumbnail an Ask carries for an image, as `MediaPreview.swift` makes it on macOS:
//! the first image among the paths, at the first size and quality that fits 64 KiB, upright,
//! with any transparency drawn on white, and pixels only, so no metadata reaches a peer before
//! an accept. `apps/windows` decodes, scales and encodes with WIC; the sizes, the orientation and
//! the pixel work are here, with their tests.

use std::path::Path;
use std::time::Duration;

/// `preview_jpeg` in docs/protocol.md: a larger one fails the whole send.
pub const LARGEST: usize = 65_536;

/// A slow file must not hold up the send, which goes without a preview after this.
pub const TIME_LIMIT: Duration = Duration::from_secs(2);

/// From large to small. The first that fits wins, and a photo fits at the first size.
pub const SIDES: [u32; 5] = [320, 240, 160, 96, 48];

/// JPEG qualities to try at each size, as WIC's `ImageQuality` (0 to 1).
pub const QUALITIES: [f32; 3] = [0.7, 0.5, 0.3];

/// Extensions WIC decodes on a stock Windows 11, or with the photo codecs Microsoft ships. A
/// file whose codec is missing just has no preview.
const IMAGE: [&str; 16] = [
    "jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "dib", "tif", "tiff", "heic", "heif",
    "hif", "webp", "avif", "jxr",
];

/// Whether WIC may make a preview of this file, by its extension.
pub fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| IMAGE.contains(&ext.to_ascii_lowercase().as_str()))
}

/// The first path that may have a preview, as macOS takes the first image or video.
pub fn first_image<P: AsRef<Path>>(paths: &[P]) -> Option<&P> {
    paths.iter().find(|path| is_image(path.as_ref()))
}

/// `width` by `height` scaled to fit a square of `side`, keeping its shape, never larger than
/// it was and never smaller than one pixel.
pub fn fit(width: u32, height: u32, side: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= side || longest == 0 {
        return (width.max(1), height.max(1));
    }
    let scale = |value: u32| {
        let scaled = (u64::from(value) * u64::from(side) + u64::from(longest) / 2) / u64::from(longest);
        (scaled as u32).max(1)
    };
    (scale(width), scale(height))
}

/// A peer's preview is decoded only when it is a JPEG within the protocol's limit: the sender
/// makes one of at most 320 pixels a side, so a larger picture than this is refused before its
/// pixels are made, and no peer can make the receiver hold a large image.
pub const INCOMING_SIDE: u32 = 1_024;

/// The tile's side in device pixels at the largest scale the preview is decoded for: 48 DIPs at
/// 300%. A scale above that draws the same pixels larger.
pub const TILE_PIXELS: u32 = 144;

/// Whether `jpeg`, a peer's `preview_jpeg` after base64, may go to the JPEG decoder: within the
/// size limit, and starting with a JPEG's start-of-image marker.
pub fn incoming_ok(jpeg: &[u8]) -> bool {
    jpeg.len() <= LARGEST && jpeg.starts_with(&[0xFF, 0xD8, 0xFF])
}

/// Whether a peer's preview of `width` by `height` is decoded at all.
pub fn incoming_size_ok(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width <= INCOMING_SIDE && height <= INCOMING_SIDE
}

/// `width` by `height` scaled so the shorter side is `side`, as a tile fills with the middle of
/// the picture, never larger than it was and never smaller than one pixel.
pub fn fill(width: u32, height: u32, side: u32) -> (u32, u32) {
    let shortest = width.min(height);
    if shortest <= side || shortest == 0 {
        return (width.max(1), height.max(1));
    }
    let scale = |value: u32| {
        let scaled = (u64::from(value) * u64::from(side) + u64::from(shortest) / 2) / u64::from(shortest);
        (scaled as u32).max(1)
    };
    (scale(width), scale(height))
}

/// An image's pixels with its size, 4 bytes a pixel, row by row from the top, no padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Turns pixels upright for an Exif orientation, 1 to 8. Any other value leaves them as they
/// are. Turned a quarter, width and height swap.
pub fn orient(pixels: Pixels, orientation: u16) -> Pixels {
    let (w, h) = (pixels.width as usize, pixels.height as usize);
    if !(2..=8).contains(&orientation) || pixels.data.len() != w * h * 4 {
        return pixels;
    }
    let turned = orientation >= 5;
    let (out_w, out_h) = if turned { (h, w) } else { (w, h) };
    let mut data = vec![0u8; pixels.data.len()];
    for y in 0..out_h {
        for x in 0..out_w {
            // The stored pixel that shows at (x, y), for each Exif orientation.
            let (sx, sy) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                _ => (w - 1 - y, x),
            };
            let from = (sy * w + sx) * 4;
            let to = (y * out_w + x) * 4;
            data[to..to + 4].copy_from_slice(&pixels.data[from..from + 4]);
        }
    }
    Pixels {
        width: out_w as u32,
        height: out_h as u32,
        data,
    }
}

/// Premultiplied blue, green, red, alpha pixels, as WIC's `32bppPBGRA`, drawn on white and
/// returned as blue, green, red, 3 bytes a pixel, as the JPEG encoder's `24bppBGR` takes them.
pub fn on_white(pbgra: &[u8]) -> Vec<u8> {
    pbgra
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| {
            let alpha = pixel[3];
            let channel = |c: u8| c.saturating_add(255 - alpha);
            [channel(pixel[0]), channel(pixel[1]), channel(pixel[2])]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_small_jpeg_from_a_peer_is_decoded() {
        assert!(incoming_ok(&[0xFF, 0xD8, 0xFF, 0xE0]));
        assert!(!incoming_ok(b"\x89PNG\r\n"));
        assert!(!incoming_ok(&[]));
        let mut big = vec![0xFF, 0xD8, 0xFF];
        big.resize(LARGEST + 1, 0);
        assert!(!incoming_ok(&big));
        assert!(incoming_size_ok(320, 240));
        assert!(incoming_size_ok(INCOMING_SIDE, 1));
        assert!(!incoming_size_ok(INCOMING_SIDE + 1, 10));
        assert!(!incoming_size_ok(0, 10));
    }

    #[test]
    fn a_tile_fills_with_the_shorter_side() {
        assert_eq!(fill(320, 240, TILE_PIXELS), (192, 144));
        assert_eq!(fill(240, 320, TILE_PIXELS), (144, 192));
        assert_eq!(fill(100, 50, TILE_PIXELS), (100, 50));
        assert_eq!(fill(10_000, 1, 144), (10_000, 1));
    }

    #[test]
    fn images_go_by_extension() {
        assert!(is_image(Path::new("C:\\a\\IMG_1.JPG")));
        assert!(is_image(Path::new("x.heic")));
        assert!(!is_image(Path::new("clip.mov")));
        assert!(!is_image(Path::new("jpg")));
        assert!(!is_image(Path::new("folder")));
        let paths = ["a.txt", "b.png", "c.jpg"];
        assert_eq!(first_image(&paths), Some(&"b.png"));
        assert_eq!(first_image(&["a.txt"]), None);
    }

    #[test]
    fn fitting_keeps_the_shape_and_never_grows() {
        assert_eq!(fit(4032, 3024, 320), (320, 240));
        assert_eq!(fit(3024, 4032, 320), (240, 320));
        assert_eq!(fit(100, 50, 320), (100, 50));
        assert_eq!(fit(10_000, 1, 48), (48, 1));
        assert_eq!(fit(0, 0, 48), (1, 1));
        assert_eq!(fit(u32::MAX, u32::MAX, 320), (320, 320));
    }

    #[test]
    fn the_steps_go_from_large_to_small() {
        assert!(SIDES.windows(2).all(|pair| pair[0] > pair[1]));
        assert!(QUALITIES.windows(2).all(|pair| pair[0] > pair[1]));
        assert_eq!(LARGEST, 64 * 1024);
    }

    /// A 3 by 2 image whose pixels hold their own stored position.
    fn marked() -> Pixels {
        let mut data = Vec::new();
        for y in 0..2u8 {
            for x in 0..3u8 {
                data.extend_from_slice(&[x, y, 0, 255]);
            }
        }
        Pixels { width: 3, height: 2, data }
    }

    fn at(pixels: &Pixels, x: usize, y: usize) -> (u8, u8) {
        let i = (y * pixels.width as usize + x) * 4;
        (pixels.data[i], pixels.data[i + 1])
    }

    #[test]
    fn orientation_turns_and_mirrors_as_exif_says() {
        // Where the stored top left pixel (0, 0) and top right (2, 0) end up.
        type Spot = (usize, usize);
        let cases: [(u16, (u32, u32), Spot, Spot); 8] = [
            (1, (3, 2), (0, 0), (2, 0)),
            (2, (3, 2), (2, 0), (0, 0)),
            (3, (3, 2), (2, 1), (0, 1)),
            (4, (3, 2), (0, 1), (2, 1)),
            (5, (2, 3), (0, 0), (0, 2)),
            (6, (2, 3), (1, 0), (1, 2)),
            (7, (2, 3), (1, 2), (1, 0)),
            (8, (2, 3), (0, 2), (0, 0)),
        ];
        for (orientation, size, top_left, top_right) in cases {
            let out = orient(marked(), orientation);
            assert_eq!((out.width, out.height), size, "{orientation}");
            assert_eq!(at(&out, top_left.0, top_left.1), (0, 0), "{orientation}");
            assert_eq!(at(&out, top_right.0, top_right.1), (2, 0), "{orientation}");
        }
        assert_eq!(orient(marked(), 0), marked());
        assert_eq!(orient(marked(), 9), marked());
    }

    #[test]
    fn transparency_is_drawn_on_white() {
        let pixels = [
            0, 0, 0, 0, // clear
            10, 20, 30, 255, // opaque
            64, 0, 0, 128, // half blue, premultiplied
        ];
        assert_eq!(on_white(&pixels), [255, 255, 255, 10, 20, 30, 191, 127, 127]);
    }
}
