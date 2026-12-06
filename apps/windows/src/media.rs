//! Whether this PC reads HEIF, for the `heif` a Discover answer carries. A Mac sends its HEIC
//! photos unchanged only when this is true, and converts them to JPEG otherwise, so false is the
//! safe answer.
//!
//! Windows ships HEIF as two Store extensions: the HEIF Image Extensions register WIC's HEIF
//! decoder, and iPhone photos are HEVC-coded inside, which needs the HEVC Video Extensions as
//! well. A registered decoder alone would say yes to photos the PC then cannot show. So this
//! asks two things: is a WIC decoder for the HEIF container registered, and does WIC decode a
//! tiny HEVC-coded HEIC made by a Mac. Only both make it true.

use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatHeif, GUID_WICPixelFormat32bppPBGRA,
    IWICBitmapDecoderInfo, IWICBitmapSource, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapPaletteTypeCustom, WICComponentEnumerateDefault, WICDecodeMetadataCacheOnDemand,
    WICDecoder,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{Interface, Result};

/// 16 by 16 pixels, HEVC-coded, written by ImageIO on a Mac: 553 bytes.
const PROBE: &[u8] = include_bytes!("../assets/heif-probe.heic");
const PROBE_SIDE: u32 = 16;

/// True only when WIC has a HEIF decoder and it decodes an HEVC-coded HEIC. Runs on the UI
/// thread, whose apartment OLE started, once before the engine starts.
pub fn reads_heif() -> bool {
    has_heif_decoder().unwrap_or(false) && decodes_probe().unwrap_or(false)
}

fn factory() -> Result<IWICImagingFactory> {
    // SAFETY: a documented class, created on this thread's apartment.
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

/// A registered decoder whose container is HEIF. Reading the list loads no codec.
fn has_heif_decoder() -> Result<bool> {
    let factory = factory()?;
    // SAFETY: documented component and option values.
    let list = unsafe {
        factory.CreateComponentEnumerator(WICDecoder.0 as u32, WICComponentEnumerateDefault.0 as u32)
    }?;
    loop {
        let mut next = [None];
        let mut fetched = 0u32;
        // SAFETY: a one-element buffer and its count.
        let status = unsafe { list.Next(&mut next, Some(&mut fetched)) };
        if status.is_err() || fetched == 0 {
            return Ok(false);
        }
        let Some(info) = next[0].take().and_then(|item| item.cast::<IWICBitmapDecoderInfo>().ok())
        else {
            continue;
        };
        // SAFETY: a decoder's own info.
        if unsafe { info.GetContainerFormat() }.is_ok_and(|format| format == GUID_ContainerFormatHeif) {
            return Ok(true);
        }
    }
}

/// Decodes `PROBE` to pixels, which needs the HEVC decoder behind the HEIF one.
fn decodes_probe() -> Result<bool> {
    let factory = factory()?;
    // SAFETY: COM objects of this thread. The stream reads `PROBE`, which is static.
    let frame = unsafe {
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(PROBE)?;
        let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(),
            WICDecodeMetadataCacheOnDemand)?;
        if decoder.GetContainerFormat()? != GUID_ContainerFormatHeif {
            return Ok(false);
        }
        decoder.GetFrame(0)?
    };
    let (mut width, mut height) = (0, 0);
    // SAFETY: two valid out pointers.
    unsafe { frame.GetSize(&mut width, &mut height) }?;
    if (width, height) != (PROBE_SIDE, PROBE_SIDE) {
        return Ok(false);
    }
    // SAFETY: as above. No palette is needed for a 32-bit format.
    let converter = unsafe { factory.CreateFormatConverter() }?;
    let source: IWICBitmapSource = frame.cast()?;
    // SAFETY: as above.
    unsafe {
        converter.Initialize(&source, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone,
            None, 0.0, WICBitmapPaletteTypeCustom)
    }?;
    let stride = PROBE_SIDE * 4;
    let mut data = vec![0u8; (stride * PROBE_SIDE) as usize];
    // SAFETY: the buffer holds 16 rows of `stride` bytes; a null rectangle is the whole image.
    unsafe { converter.CopyPixels(std::ptr::null(), stride, &mut data) }?;
    // The probe is opaque blue with a white square: a decoder that gave up leaves zeros.
    let middle = ((8 * PROBE_SIDE + 8) * 4) as usize;
    let corner_alpha = data[3];
    Ok(corner_alpha == 255 && data[middle..middle + 3].iter().all(|channel| *channel > 200))
}
