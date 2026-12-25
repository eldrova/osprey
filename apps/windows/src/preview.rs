//! The JPEG thumbnail of an Ask, made with WIC. The sizes, the qualities, the orientation and
//! the pixel work are `osprey_ui::preview`, tested on the Mac. This decodes the file's first
//! frame, scales it, turns it upright, draws it on white and encodes the pixels alone, so no
//! metadata reaches a peer before an accept.
//!
//! It runs on a thread of its own, with its own COM apartment, never on the UI thread.
//!
//! `decode_incoming` goes the other way, for a peer's preview on the Incoming state: on the UI
//! thread, through the JPEG decoder alone, within `osprey_ui::preview`'s size limits.
//!
//! A clipboard picture goes through here too: `picture` makes the PNG the core sends and the
//! Ask's preview, on the preparation thread, and `decode_received` reads a peer's PNG through
//! the PNG decoder alone, after `osprey_core::png::check`, on a thread of its own.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use osprey_ui::clip;
use osprey_ui::preview::{self, LARGEST, Pixels, QUALITIES, SIDES};
use osprey_ui::send::Picture;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, CLSID_WICJpegDecoder, CLSID_WICPngDecoder, GUID_ContainerFormatJpeg,
    GUID_ContainerFormatPng, IWICBitmapDecoder, GUID_WICPixelFormat24bppBGR,
    GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppPBGRA, IWICBitmapFrameDecode,
    IWICBitmapSource, IWICImagingFactory, IWICStream,
    WICBitmapDitherTypeNone, WICBitmapEncoderNoCache, WICBitmapInterpolationModeFant,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, PROPBAG2, PropVariantClear, PropVariantToUInt16, PROPVARIANT,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::Win32::System::Variant::{VARIANT, VT_R4};
use windows::core::{GUID, PCWSTR, PWSTR, Result, w};

/// The JPEG preview of the image at `path`, or None when WIC cannot read it or no step fits
/// `LARGEST`.
pub fn make(path: &Path) -> Option<Vec<u8>> {
    // SAFETY: once on this thread, which is the preview's own, before any COM use on it.
    let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let jpeg = encode_preview(path).ok().flatten();
    if initialized {
        // SAFETY: balances the successful initialization above, after every COM object here
        // was dropped inside `encode_preview`.
        unsafe { CoUninitialize() };
    }
    jpeg
}

fn encode_preview(path: &Path) -> Result<Option<Vec<u8>>> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: a documented class, created in this process.
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }?;
    // SAFETY: a NUL-terminated path, read only.
    let decoder = unsafe {
        factory.CreateDecoderFromFilename(
            PCWSTR(wide.as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )
    }?;
    // SAFETY: the first frame of a decoder that opened.
    let frame = unsafe { decoder.GetFrame(0) }?;
    let orientation = orientation(&frame);
    let (mut width, mut height) = (0, 0);
    // SAFETY: two valid out pointers.
    unsafe { frame.GetSize(&mut width, &mut height) }?;
    preview_of(&factory, &frame, width, height, orientation)
}

/// The JPEG preview of `source`: the largest step of `SIDES` and `QUALITIES` that fits
/// `LARGEST`, upright and on white.
fn preview_of(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    width: u32,
    height: u32,
    orientation: u16,
) -> Result<Option<Vec<u8>>> {
    for side in SIDES {
        let Some(pixels) = pixels(factory, source, width, height, side)? else {
            return Ok(None);
        };
        let upright = preview::orient(pixels, orientation);
        let bgr = preview::on_white(&upright.data);
        for quality in QUALITIES {
            if let Some(jpeg) = jpeg(factory, upright.width, upright.height, &bgr, quality)?
                && jpeg.len() <= LARGEST
            {
                return Ok(Some(jpeg));
            }
        }
    }
    Ok(None)
}

/// A peer's preview as premultiplied BGRA, scaled so its shorter side fills a tile at the
/// largest scale, or None when it is no JPEG within the limits. Only WIC's JPEG decoder sees
/// the bytes, never a codec WIC would pick by their content, and a picture larger than
/// `INCOMING_SIDE` is refused before its pixels are made. It runs on the UI thread, whose
/// apartment OLE started.
pub fn decode_incoming(jpeg: &[u8]) -> Option<Pixels> {
    if !preview::incoming_ok(jpeg) {
        return None;
    }
    decode_jpeg(jpeg).ok().flatten()
}

fn decode_jpeg(jpeg: &[u8]) -> Result<Option<Pixels>> {
    // SAFETY: documented classes, created on this thread's apartment.
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }?;
    // SAFETY: as above.
    let decoder: IWICBitmapDecoder =
        unsafe { CoCreateInstance(&CLSID_WICJpegDecoder, None, CLSCTX_INPROC_SERVER) }?;
    // SAFETY: COM objects of this thread. The stream reads `jpeg`, which outlives every object
    // here, since all of them are dropped before this returns.
    let frame = unsafe {
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(jpeg)?;
        decoder.Initialize(&stream, WICDecodeMetadataCacheOnDemand)?;
        decoder.GetFrame(0)?
    };
    let (mut width, mut height) = (0, 0);
    // SAFETY: two valid out pointers.
    unsafe { frame.GetSize(&mut width, &mut height) }?;
    if !preview::incoming_size_ok(width, height) {
        return Ok(None);
    }
    let (out_width, out_height) = preview::fill(width, height, preview::TILE_PIXELS);
    let longest = out_width.max(out_height);
    pixels(&factory, &frame, width, height, longest)
}

/// The Exif orientation, 1 when the file has none or WIC cannot read it.
fn orientation(frame: &IWICBitmapFrameDecode) -> u16 {
    // SAFETY: a frame's own metadata reader, read through a documented photo policy.
    let Ok(reader) = (unsafe { frame.GetMetadataQueryReader() }) else {
        return 1;
    };
    let mut value = PROPVARIANT::default();
    // SAFETY: `value` is a valid PROPVARIANT, cleared below whatever it holds.
    let read = unsafe { reader.GetMetadataByName(w!("System.Photo.Orientation"), &mut value) };
    let orientation = if read.is_ok() {
        // SAFETY: `value` is the PROPVARIANT the call filled.
        unsafe { PropVariantToUInt16(&value) }.unwrap_or(1)
    } else {
        1
    };
    // SAFETY: as above.
    let _ = unsafe { PropVariantClear(&mut value) };
    orientation
}

/// The frame scaled to fit `side`, as premultiplied BGRA. None when the size cannot be held.
fn pixels(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapSource,
    width: u32,
    height: u32,
    side: u32,
) -> Result<Option<Pixels>> {
    let (out_width, out_height) = preview::fit(width, height, side);
    // SAFETY: COM objects created and used on this thread.
    let scaler = unsafe { factory.CreateBitmapScaler() }?;
    // SAFETY: as above, with a size of at least one pixel.
    unsafe { scaler.Initialize(frame, out_width, out_height, WICBitmapInterpolationModeFant) }?;
    // SAFETY: as above.
    let converter = unsafe { factory.CreateFormatConverter() }?;
    let source: IWICBitmapSource = scaler.into();
    // SAFETY: as above. No palette is needed for a 32-bit format.
    unsafe {
        converter.Initialize(
            &source,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
    }?;
    let Some(stride) = out_width.checked_mul(4) else {
        return Ok(None);
    };
    let Some(size) = (stride as usize).checked_mul(out_height as usize) else {
        return Ok(None);
    };
    let mut data = vec![0u8; size];
    // SAFETY: the buffer holds `out_height` rows of `stride` bytes; a null rectangle is the
    // whole image.
    unsafe { converter.CopyPixels(std::ptr::null(), stride, &mut data) }?;
    Ok(Some(Pixels {
        width: out_width,
        height: out_height,
        data,
    }))
}

/// `bgr` encoded as a JPEG at `quality`, with nothing but the pixels. None when it comes out
/// larger than `LARGEST`.
fn jpeg(
    factory: &IWICImagingFactory,
    width: u32,
    height: u32,
    bgr: &[u8],
    quality: f32,
) -> Result<Option<Vec<u8>>> {
    let stride = width * 3;
    let mut format: GUID = GUID_WICPixelFormat24bppBGR;
    // SAFETY: the buffer holds `height` rows of `stride` bytes, and WIC copies it.
    let bitmap =
        unsafe { factory.CreateBitmapFromMemory(width, height, &GUID_WICPixelFormat24bppBGR, stride, bgr) }?;
    // SAFETY: a stream on memory it allocates and frees itself.
    let stream = unsafe { CreateStreamOnHGlobal(Default::default(), true) }?;
    // SAFETY: COM objects created and used on this thread.
    let encoder = unsafe { factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null()) }?;
    // SAFETY: as above.
    unsafe { encoder.Initialize(&stream, WICBitmapEncoderNoCache) }?;
    let mut frame = None;
    let mut options = None;
    // SAFETY: two valid out pointers.
    unsafe { encoder.CreateNewFrame(&mut frame, &mut options) }?;
    let frame = frame.ok_or_else(windows::core::Error::empty)?;
    if let Some(options) = &options {
        let mut name: Vec<u16> = "ImageQuality".encode_utf16().chain(std::iter::once(0)).collect();
        let bag = PROPBAG2 {
            pstrName: PWSTR(name.as_mut_ptr()),
            ..Default::default()
        };
        let mut value = VARIANT::default();
        // SAFETY: a VT_R4 VARIANT holds a plain float, which needs no clearing.
        unsafe {
            (*value.Anonymous.Anonymous).vt = VT_R4;
            (*value.Anonymous.Anonymous).Anonymous.fltVal = quality;
            options.Write(1, &bag, &value)?;
        }
    }
    // SAFETY: as above.
    unsafe {
        frame.Initialize(options.as_ref())?;
        frame.SetSize(width, height)?;
        frame.SetPixelFormat(&mut format)?;
        frame.WriteSource(&bitmap, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
    }
    stream_bytes(&stream, LARGEST)
}

/// What an encoder wrote to `stream`, or None past `limit`.
fn stream_bytes(stream: &windows::Win32::System::Com::IStream, limit: usize) -> Result<Option<Vec<u8>>> {
    let mut length = 0u64;
    // SAFETY: a valid out pointer. The end, not the position, since an encoder may seek back.
    unsafe { stream.Seek(0, STREAM_SEEK_END, Some(&mut length)) }?;
    let Ok(length) = usize::try_from(length) else {
        return Ok(None);
    };
    if length > limit {
        return Ok(None);
    }
    let mut out = vec![0u8; length];
    let mut read = 0u32;
    // SAFETY: the buffer holds `length` bytes, read from the stream's start.
    unsafe {
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        stream
            .Read(out.as_mut_ptr().cast::<c_void>(), length as u32, Some(&mut read))
            .ok()?;
    }
    out.truncate(read as usize);
    Ok((out.len() == length).then_some(out))
}

/// What `picture` made.
pub struct Made {
    pub png: Vec<u8>,
    pub preview: Option<Vec<u8>>,
}

/// What a clipboard picture sends: the PNG for the core, and the Ask's JPEG preview when one
/// fits. None when WIC cannot read or write it, or the PNG fails `osprey_core::png::check`, as an
/// image over its limits does. It runs on the preparation thread, with no time limit: the
/// picture is in memory, not on a slow disk.
pub fn picture(picture: &Picture) -> Option<Made> {
    // SAFETY: once on this thread, which is the preparation's own, before any COM use on it.
    let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let made = make_picture(picture).ok().flatten();
    if initialized {
        // SAFETY: balances the initialization above, after every COM object was dropped.
        unsafe { CoUninitialize() };
    }
    made.filter(|made| osprey_core::png::check(&made.png).is_ok())
}

fn make_picture(picture: &Picture) -> Result<Option<Made>> {
    // SAFETY: a documented class, created in this process.
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }?;
    match picture {
        Picture::Png(bytes) => {
            if osprey_core::png::check(bytes).is_err() {
                return Ok(None);
            }
            // The stream reads `bytes`, which the caller holds past every object here.
            let (_stream, frame) = png_frame(&factory, bytes)?;
            let (mut width, mut height) = (0, 0);
            // SAFETY: two valid out pointers.
            unsafe { frame.GetSize(&mut width, &mut height) }?;
            let jpeg = preview_of(&factory, &frame, width, height, 1)?;
            Ok(Some(Made { png: bytes.to_vec(), preview: jpeg }))
        }
        Picture::Pixels(pixels) => {
            let stride = pixels.width * 4;
            // SAFETY: the buffer holds `height` rows of `stride` bytes, and WIC copies it.
            let bitmap = unsafe {
                factory.CreateBitmapFromMemory(
                    pixels.width,
                    pixels.height,
                    &GUID_WICPixelFormat32bppBGRA,
                    stride,
                    &pixels.bgra,
                )
            }?;
            let Some(png) = encode_png(&factory, &bitmap, pixels.width, pixels.height, pixels.opaque)? else {
                return Ok(None);
            };
            let jpeg = preview_of(&factory, &bitmap, pixels.width, pixels.height, 1)?;
            Ok(Some(Made { png, preview: jpeg }))
        }
    }
}

/// The first frame of `png`, through the PNG decoder alone, never a codec WIC would pick by the
/// bytes. The stream comes back too, since the frame reads through it.
fn png_frame(factory: &IWICImagingFactory, png: &[u8]) -> Result<(IWICStream, IWICBitmapFrameDecode)> {
    // SAFETY: a documented class, created in this process.
    let decoder: IWICBitmapDecoder =
        unsafe { CoCreateInstance(&CLSID_WICPngDecoder, None, CLSCTX_INPROC_SERVER) }?;
    // SAFETY: the stream reads `png`, which outlives it at every caller.
    unsafe {
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(png)?;
        decoder.Initialize(&stream, WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        Ok((stream, frame))
    }
}

/// `source` as a PNG of only its pixels, without alpha when it is opaque. None past
/// `wire::MAX_IMAGE_SIZE`.
fn encode_png(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    width: u32,
    height: u32,
    opaque: bool,
) -> Result<Option<Vec<u8>>> {
    let wanted = if opaque { GUID_WICPixelFormat24bppBGR } else { GUID_WICPixelFormat32bppBGRA };
    let mut format: GUID = wanted;
    // SAFETY: a stream on memory it allocates and frees itself.
    let stream = unsafe { CreateStreamOnHGlobal(Default::default(), true) }?;
    // SAFETY: COM objects created and used on this thread.
    let encoder = unsafe { factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null()) }?;
    // SAFETY: as above.
    unsafe { encoder.Initialize(&stream, WICBitmapEncoderNoCache) }?;
    let mut frame = None;
    let mut options = None;
    // SAFETY: two valid out pointers.
    unsafe { encoder.CreateNewFrame(&mut frame, &mut options) }?;
    let frame = frame.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: as above. The encoder may answer with another format, which the converter makes.
    unsafe {
        frame.Initialize(options.as_ref())?;
        frame.SetSize(width, height)?;
        frame.SetPixelFormat(&mut format)?;
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(source, &format, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        frame.WriteSource(&converter, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
    }
    stream_bytes(&stream, osprey_core::wire::MAX_IMAGE_SIZE as usize)
}

/// A peer's PNG as straight BGRA for the clipboard, or None when it fails
/// `osprey_core::png::check` or the PNG decoder refuses it. Runs on a thread of its own.
pub fn decode_received(png: &[u8]) -> Option<clip::Pixels> {
    osprey_core::png::check(png).ok()?;
    // SAFETY: once on this thread, which is the copy's own, before any COM use on it.
    let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let pixels = decode_png(png).ok().flatten();
    if initialized {
        // SAFETY: balances the initialization above, after every COM object was dropped.
        unsafe { CoUninitialize() };
    }
    pixels
}

fn decode_png(png: &[u8]) -> Result<Option<clip::Pixels>> {
    // SAFETY: a documented class, created in this process.
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }?;
    let (_stream, frame) = png_frame(&factory, png)?;
    let (mut width, mut height) = (0, 0);
    // SAFETY: two valid out pointers.
    unsafe { frame.GetSize(&mut width, &mut height) }?;
    // The header said these, and the frame must agree before its pixels are made, in case a
    // decoder ever reads another size than the first IHDR's.
    let header = osprey_core::png::check(png).ok();
    if header.is_none_or(|header| (header.width, header.height) != (width, height)) {
        return Ok(None);
    }
    // SAFETY: COM objects created and used on this thread.
    let converter = unsafe { factory.CreateFormatConverter() }?;
    // SAFETY: as above. No palette is needed for a 32-bit format.
    unsafe {
        converter.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
    }?;
    let stride = width * 4;
    let mut bgra = vec![0u8; stride as usize * height as usize];
    // SAFETY: the buffer holds `height` rows of `stride` bytes; a null rectangle is all of it.
    unsafe { converter.CopyPixels(std::ptr::null(), stride, &mut bgra) }?;
    let opaque = bgra.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255);
    Ok(Some(clip::Pixels { width, height, bgra, opaque }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// A 40 by 30 picture: a red-to-blue ramp, and a transparent corner when `alpha`.
    fn pixels(alpha: bool) -> clip::Pixels {
        let (width, height) = (40u32, 30u32);
        let mut bgra = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let a = if alpha && x < 10 && y < 10 { 0 } else { 255 };
                bgra.extend_from_slice(&[(x * 6) as u8, 40, (y * 8) as u8, a]);
            }
        }
        clip::Pixels { width, height, bgra, opaque: !alpha }
    }

    /// Straight BGRA with the colour of fully transparent pixels left out, which no format keeps.
    fn seen(pixels: &clip::Pixels) -> Vec<[u8; 4]> {
        pixels.bgra.as_chunks::<4>().0.iter().map(|p| if p[3] == 0 { [0; 4] } else { *p }).collect()
    }

    #[test]
    fn a_picture_goes_to_png_and_back_unchanged() {
        for alpha in [false, true] {
            let source = pixels(alpha);
            let made = picture(&Picture::Pixels(Arc::new(source.clone()))).expect("a PNG");
            let header = osprey_core::png::check(&made.png).expect("a header the core takes");
            assert_eq!((header.width, header.height), (40, 30));
            assert_eq!(made.png[25], if alpha { 6 } else { 2 }, "RGBA only with alpha");
            assert!(made.preview.as_ref().is_some_and(|jpeg| jpeg.starts_with(&[0xFF, 0xD8])));
            let back = decode_received(&made.png).expect("decodes");
            assert_eq!(back.opaque, !alpha);
            assert_eq!(seen(&back), seen(&source), "alpha {alpha}");
        }
    }

    #[test]
    fn a_clipboard_png_goes_as_it_is_with_a_preview() {
        let png = picture(&Picture::Pixels(Arc::new(pixels(true)))).expect("a PNG").png;
        let made = picture(&Picture::Png(Arc::from(png.clone()))).expect("taken");
        assert_eq!(made.png, png);
        assert!(made.preview.is_some());
    }

    #[test]
    fn what_is_no_whole_png_is_refused() {
        // Passes the header check, has no image data.
        let header = osprey_core::png::header_for_tests(4, 4);
        assert!(decode_received(&header).is_none());
        assert!(picture(&Picture::Png(Arc::from(header))).is_none());
        // A JPEG never reaches a decoder WIC would pick by its bytes.
        let jpeg = picture(&Picture::Pixels(Arc::new(pixels(false)))).unwrap().preview.unwrap();
        assert!(decode_received(&jpeg).is_none());
        // Over the core's limits, refused before WIC sees it.
        let mut png = picture(&Picture::Pixels(Arc::new(pixels(false)))).unwrap().png;
        png[16..20].copy_from_slice(&(osprey_core::png::MAX_SIDE + 1).to_be_bytes());
        assert!(decode_received(&png).is_none());
    }
}
