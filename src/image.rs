//! Image conversion through the Windows Imaging Component. COM must be initialized.

use std::ops::DerefMut;
use std::path::Path;

use windows::Win32::Graphics::Gdi::{HBITMAP, HPALETTE};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, PROPVARIANT};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IStream, STATFLAG_NONAME, STATSTG, STGM_READ,
    STGM_SHARE_DENY_NONE, STREAM_SEEK_SET,
};
use windows::Win32::UI::Shell::SHCreateStreamOnFileEx;
use windows::core::{HSTRING, Interface, PCWSTR, w};

use crate::win::Result;

const THUMBNAIL_WIDTH: u32 = 712;
const THUMBNAIL_HEIGHT: u32 = 320;

/// Endings of files that Windows can show as a picture. Some of them need an extension from the
/// store, without which they are shown like other files.
const PICTURES: [&str; 15] = [
    "png", "jpg", "jpeg", "jpe", "jfif", "bmp", "dib", "gif", "webp", "tif", "tiff", "ico", "heic",
    "heif", "avif",
];

/// Whether a file is a picture, judging by its name.
pub fn is_picture(path: &Path) -> bool {
    path.extension().is_some_and(|ending| {
        let ending = ending.to_string_lossy().to_lowercase();
        PICTURES.contains(&ending.as_str())
    })
}

/// Pixels in blue, green, red, alpha order without padding between rows.
#[derive(Clone, Default)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// A picture file, in memory or on a disk. From a disk, only the parts that are needed are read.
pub trait File {
    /// # Safety
    /// The stream reads from this file, so nothing may keep it for longer.
    unsafe fn stream(&self, factory: &IWICImagingFactory) -> Result<IStream>;
}

impl File for [u8] {
    unsafe fn stream(&self, factory: &IWICImagingFactory) -> Result<IStream> {
        unsafe {
            let stream = factory.CreateStream()?;
            stream.InitializeFromMemory(self)?;
            Ok(stream.cast()?)
        }
    }
}

impl File for Vec<u8> {
    unsafe fn stream(&self, factory: &IWICImagingFactory) -> Result<IStream> {
        unsafe { self.as_slice().stream(factory) }
    }
}

impl File for Path {
    unsafe fn stream(&self, _: &IWICImagingFactory) -> Result<IStream> {
        let mode = (STGM_READ | STGM_SHARE_DENY_NONE).0;
        let path = HSTRING::from(self.as_os_str());
        Ok(unsafe { SHCreateStreamOnFileEx(&path, mode, 0, false, None)? })
    }
}

fn factory() -> Result<IWICImagingFactory> {
    Ok(unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? })
}

fn open(factory: &IWICImagingFactory, file: &(impl File + ?Sized)) -> Result<IWICBitmapSource> {
    let (frame, orientation) = first_frame(factory, file)?;
    upright(factory, &frame, orientation)
}

fn decoder(factory: &IWICImagingFactory, file: &(impl File + ?Sized)) -> Result<IWICBitmapDecoder> {
    unsafe {
        let (stream, options) = (file.stream(factory)?, WICDecodeMetadataCacheOnDemand);
        Ok(factory.CreateDecoderFromStream(&stream, std::ptr::null(), options)?)
    }
}

/// Whether a file contains more than what is shown of it, like an animation or several pages.
pub fn has_more_frames(file: &(impl File + ?Sized)) -> bool {
    const HEAD: usize = 1 << 16;
    let Ok(factory) = factory() else {
        return false;
    };
    let has_more = |decoder: IWICBitmapDecoder| {
        let count = unsafe { decoder.GetFrameCount() };
        count.is_ok_and(|count| count > 1)
    };
    let head = || read_head(&unsafe { file.stream(&factory) }?, HEAD);
    decoder(&factory, file).is_ok_and(has_more) || head().is_ok_and(|head| is_animated(&head))
}

/// Windows shows only one frame of animated PNG and AVIF files and does not tell that there are
/// more, but their beginning does.
fn is_animated(head: &[u8]) -> bool {
    if head.starts_with(b"\x89PNG") {
        let find = |name: &[u8]| head.windows(4).position(|bytes| bytes == name);
        // The number of frames comes before the first of them.
        return find(b"acTL").is_some_and(|at| find(b"IDAT").is_none_or(|data| at < data));
    }
    if head.get(4..8) != Some(b"ftyp") {
        return false;
    }
    let length = head.iter().take(4);
    let length = length.fold(0, |length, byte| length << 8 | usize::from(*byte));
    let brands = head[..length.min(head.len())].chunks_exact(4).skip(2);
    brands.into_iter().any(|brand| brand == b"avis")
}

/// The picture in a file and how a camera noted that it has to be turned.
fn first_frame(
    factory: &IWICImagingFactory,
    file: &(impl File + ?Sized),
) -> Result<(IWICBitmapFrameDecode, u16)> {
    unsafe {
        let decoder = decoder(factory, file)?;
        let container = decoder.GetContainerFormat()?;
        if container != GUID_ContainerFormatIco {
            let frame = decoder.GetFrame(0)?;
            // The decoder of HEIF has turned the picture already, so its note does not count.
            let orientation = if container == GUID_ContainerFormatJpeg {
                orientation(&frame, w!("/app1/ifd/{ushort=274}"))
            } else if [GUID_ContainerFormatTiff, GUID_ContainerFormatWebp].contains(&container) {
                orientation(&frame, w!("/ifd/{ushort=274}"))
            } else {
                1
            };
            return Ok((frame, orientation));
        }
        // Icons contain the same picture in several sizes, often beginning with the smallest.
        let frames = (0..decoder.GetFrameCount()?).filter_map(|index| decoder.GetFrame(index).ok());
        let area = |frame: &IWICBitmapFrameDecode| {
            let (mut width, mut height) = (0, 0);
            let _ = frame.GetSize(&mut width, &mut height);
            width as u64 * height as u64
        };
        Ok((frames.max_by_key(area).ok_or("图片尺寸不受支持")?, 1))
    }
}

fn orientation(frame: &IWICBitmapFrameDecode, place: PCWSTR) -> u16 {
    unsafe {
        let mut note = PROPVARIANT::default();
        frame
            .GetMetadataQueryReader()
            .and_then(|reader| {
                reader.GetMetadataByName(place, &mut note)?;
                u16::try_from(&note)
            })
            .unwrap_or(1)
    }
}

/// Turns the picture of a camera as it noted.
fn upright(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    orientation: u16,
) -> Result<IWICBitmapSource> {
    unsafe {
        // Flips before it turns.
        let flip_and = |turn: WICBitmapTransformOptions| {
            WICBitmapTransformOptions(turn.0 | WICBitmapTransformFlipHorizontal.0)
        };
        let turn = match orientation {
            2 => WICBitmapTransformFlipHorizontal,
            3 => WICBitmapTransformRotate180,
            4 => WICBitmapTransformFlipVertical,
            5 => flip_and(WICBitmapTransformRotate270),
            6 => WICBitmapTransformRotate90,
            7 => flip_and(WICBitmapTransformRotate90),
            8 => WICBitmapTransformRotate270,
            _ => return Ok(frame.cast()?),
        };
        // Turning reads the picture in columns, for which it would be decoded again and again.
        let whole = factory.CreateBitmapFromSource(frame, WICBitmapCacheOnLoad)?;
        let turned = factory.CreateBitmapFlipRotator()?;
        turned.Initialize(&whole, turn)?;
        Ok(turned.cast()?)
    }
}

fn read(source: &IWICBitmapSource, format: *const windows::core::GUID) -> Result<Pixels> {
    let ((width, height), length) = (size(source)?, length(source)?);
    let mut data = vec![0; length];
    unsafe {
        let source = WICConvertBitmapSource(format, source)?;
        source.CopyPixels(std::ptr::null(), width * 4, &mut data)?;
    }
    Ok(Pixels {
        width,
        height,
        data,
    })
}

/// How many bytes the pixels of a picture take.
fn length(source: &IWICBitmapSource) -> Result<usize> {
    let (width, height) = size(source)?;
    let length = width as usize * height as usize * 4;
    if u32::try_from(length).is_err() {
        return Err("图片尺寸不受支持".into());
    }
    Ok(length)
}

/// Decodes any image file format Windows knows.
pub fn decode(file: &(impl File + ?Sized)) -> Result<Pixels> {
    read(&open(&factory()?, file)?, &GUID_WICPixelFormat32bppBGRA)
}

/// Like [`decode`], with colors premultiplied by alpha as Direct2D expects.
pub fn decode_premultiplied(file: &(impl File + ?Sized)) -> Result<Pixels> {
    read(&open(&factory()?, file)?, &GUID_WICPixelFormat32bppPBGRA)
}

/// Scales an image to `size` pixels and cuts `area` (left, top, width, height) out of it.
pub fn resize(
    file: &(impl File + ?Sized),
    size: (u32, u32),
    area: (u32, u32, u32, u32),
) -> Result<Pixels> {
    let factory = factory()?;
    let source = open(&factory, file)?;
    unsafe {
        // Transparent pixels only blend correctly when premultiplied.
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &source)?;
        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(&source, size.0, size.1, WICBitmapInterpolationModeFant)?;
        let clipper = factory.CreateBitmapClipper()?;
        let (left, top, width, height) = area;
        let area = WICRect {
            X: left as i32,
            Y: top as i32,
            Width: width as i32,
            Height: height as i32,
        };
        clipper.Initialize(&scaler, &area)?;
        read(&clipper.cast()?, &GUID_WICPixelFormat32bppPBGRA)
    }
}

/// Scales pixels for Direct2D.
pub fn scale(pixels: &Pixels, (width, height): (u32, u32)) -> Result<Pixels> {
    let factory = factory()?;
    unsafe {
        let source = bitmap(&factory, pixels)?;
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &source)?;
        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(&source, width, height, WICBitmapInterpolationModeFant)?;
        read(&scaler.cast()?, &GUID_WICPixelFormat32bppPBGRA)
    }
}

/// The largest picture in an icon file, if that is a PNG. Windows reads only some kinds of them there,
/// but all of them on their own.
fn largest_png(file: &[u8]) -> Option<&[u8]> {
    if !file.starts_with(&[0, 0, 1, 0]) {
        return None;
    }
    let pictures = file.get(6..)?.chunks_exact(16);
    let pictures = pictures.take(number(file, 4, 2)? as usize);
    let pictures = pictures.filter_map(|note| {
        // The width of 256 does not fit into its byte.
        let width = note[0].wrapping_sub(1);
        let (length, start) = (number(note, 8, 4)?, number(note, 12, 4)?);
        let picture = file.get(start as usize..)?.get(..length as usize)?;
        Some((width, picture))
    });
    let (_, picture) = pictures.max_by_key(|(width, _)| *width)?;
    picture.starts_with(b"\x89PNG").then_some(picture)
}

/// An icon as a PNG that is at most `length` pixels long, and how long its shorter side was before.
pub fn icon(file: &[u8], length: u32) -> Result<(u32, Vec<u8>)> {
    /// No icon is larger than that.
    const MOST: u32 = 4096;
    let factory = factory()?;
    let source = open(&factory, largest_png(file).unwrap_or(file))?;
    let (width, height) = size(&source)?;
    if width.max(height) > MOST || width.min(height) < 8 {
        return Err("图片尺寸不受支持".into());
    }
    let scale = (f64::from(length) / f64::from(width.max(height))).min(1.0);
    let scaled = |length: u32| ((f64::from(length) * scale).round() as u32).max(1);
    let pixels = unsafe {
        // Transparent pixels only blend correctly when premultiplied.
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &source)?;
        let scaler = factory.CreateBitmapScaler()?;
        let mode = WICBitmapInterpolationModeFant;
        scaler.Initialize(&source, scaled(width), scaled(height), mode)?;
        read(&scaler.cast()?, &GUID_WICPixelFormat32bppBGRA)?
    };
    // Some sites have an empty one, so that browsers stop asking.
    if pixels.data.chunks_exact(4).all(|pixel| pixel[3] < 16) {
        return Err("图片是空的".into());
    }
    Ok((width.min(height), encode_png(&pixels)?))
}

/// Turns an image file of any format into a PNG.
pub fn to_png(file: Vec<u8>) -> Result<Vec<u8>> {
    if file.starts_with(b"\x89PNG") {
        return Ok(file);
    }
    encode_png(&decode(&file)?)
}

pub fn encode_png(pixels: &Pixels) -> Result<Vec<u8>> {
    /// As many rows are converted at a time.
    const ROWS: usize = 32;
    let row = pixels.width as usize * 4;
    if pixels.data.is_empty() || pixels.data.len() != row * pixels.height as usize {
        return Err("图片尺寸不受支持".into());
    }
    // Without transparency, the file gets smaller and is made faster.
    let is_opaque = pixels.data.chunks_exact(4).all(|pixel| pixel[3] == 255);
    unsafe {
        let factory = factory()?;
        let stream = CreateStreamOnHGlobal(Default::default(), true)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or("无法编码图片")?;
        frame.Initialize(None)?;
        frame.SetSize(pixels.width, pixels.height)?;
        let (format, length) = match is_opaque {
            true => (GUID_WICPixelFormat24bppBGR, 3),
            false => (GUID_WICPixelFormat32bppBGRA, 4),
        };
        let mut accepted = format;
        frame.SetPixelFormat(&mut accepted)?;
        if accepted != format {
            return Err("无法编码图片".into());
        }
        let mut opaque = Vec::new();
        for rows in pixels.data.chunks(row * ROWS) {
            let count = (rows.len() / row) as u32;
            let rows = if is_opaque {
                opaque.clear();
                rows.chunks_exact(4)
                    .for_each(|pixel| opaque.extend_from_slice(&pixel[..3]));
                &opaque
            } else {
                rows
            };
            frame.WritePixels(count, pixels.width * length, rows)?;
        }
        frame.Commit()?;
        encoder.Commit()?;
        read_stream(&stream)
    }
}

/// A PNG for the list; small images keep their size.
pub fn thumbnail(pixels: &Pixels) -> Result<Vec<u8>> {
    let (width, height) = (pixels.width, pixels.height);
    let scale = (THUMBNAIL_WIDTH as f64 / width as f64)
        .min(THUMBNAIL_HEIGHT as f64 / height as f64)
        .min(1.0);
    if scale == 1.0 {
        return encode_png(pixels);
    }
    let scaled = |length: u32| ((length as f64 * scale).round() as u32).max(1);
    let factory = factory()?;
    let source = bitmap(&factory, pixels)?;
    let small = unsafe {
        let scaler = factory.CreateBitmapScaler()?;
        let (width, height) = (scaled(width), scaled(height));
        scaler.Initialize(&source, width, height, WICBitmapInterpolationModeFant)?;
        read(&scaler.cast()?, &GUID_WICPixelFormat32bppBGRA)?
    };
    encode_png(&small)
}

/// The size of the picture in a file, which is known without decoding it.
pub fn size_of(file: &(impl File + ?Sized)) -> Result<(u32, u32)> {
    let (frame, orientation) = first_frame(&factory()?, file)?;
    let (width, height) = size(&frame.cast()?)?;
    Ok(match orientation {
        5..=8 => (height, width),
        _ => (width, height),
    })
}

fn size(source: &IWICBitmapSource) -> Result<(u32, u32)> {
    let (mut width, mut height) = (0, 0);
    unsafe { source.GetSize(&mut width, &mut height)? };
    if width == 0 || height == 0 {
        return Err("图片尺寸不受支持".into());
    }
    Ok((width, height))
}

/// Converts a bitmap of the shell to pixels for Direct2D and to a PNG file.
pub fn from_shell_bitmap(bitmap: HBITMAP) -> Result<(Pixels, Vec<u8>)> {
    let factory = factory()?;
    let convert = |alpha| -> Result<IWICBitmapSource> {
        Ok(
            unsafe { factory.CreateBitmapFromHBITMAP(bitmap, HPALETTE::default(), alpha)? }
                .cast()?,
        )
    };
    // The shell does not say whether colors are premultiplied: thumbnails are, some icons are not.
    let premultiplied = convert(WICBitmapUsePremultipliedAlpha)?;
    let pixels = read(&premultiplied, &GUID_WICPixelFormat32bppPBGRA)?;
    let is_plausible = pixels
        .data
        .chunks_exact(4)
        .all(|pixel| pixel[..3].iter().all(|color| *color <= pixel[3]));
    let bitmap = if is_plausible {
        premultiplied
    } else {
        convert(WICBitmapUseAlpha)?
    };
    Ok((
        read(&bitmap, &GUID_WICPixelFormat32bppPBGRA)?,
        encode_png(&read(&bitmap, &GUID_WICPixelFormat32bppBGRA)?)?,
    ))
}

fn bitmap(factory: &IWICImagingFactory, pixels: &Pixels) -> Result<IWICBitmapSource> {
    unsafe {
        let bitmap = factory.CreateBitmapFromMemory(
            pixels.width,
            pixels.height,
            &GUID_WICPixelFormat32bppBGRA,
            pixels.width * 4,
            &pixels.data,
        )?;
        Ok(bitmap.cast()?)
    }
}

unsafe fn read_stream(stream: &IStream) -> Result<Vec<u8>> {
    unsafe {
        let mut info = STATSTG::default();
        stream.Stat(&mut info, STATFLAG_NONAME)?;
        read_head(stream, info.cbSize as usize)
    }
}

/// The first bytes of a stream, or all of them if it is shorter.
fn read_head(stream: &IStream, length: usize) -> Result<Vec<u8>> {
    unsafe {
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut data = vec![0; length];
        let mut length = 0;
        stream
            .Read(
                data.as_mut_ptr().cast(),
                data.len() as u32,
                Some(&mut length),
            )
            .ok()?;
        data.truncate(length as usize);
        Ok(data)
    }
}

fn number(dib: &[u8], offset: usize, length: usize) -> Option<u32> {
    let mut bytes = [0; 4];
    bytes[..length].copy_from_slice(dib.get(offset..offset + length)?);
    Some(u32::from_le_bytes(bytes))
}

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;

/// Where the pixels of a clipboard bitmap begin.
fn start_of_pixels(dib: &[u8]) -> Option<u32> {
    let header = number(dib, 0, 4)?;
    let (bits, compression) = (number(dib, 14, 2)?, number(dib, 16, 4)?);
    let palette = match (bits, number(dib, 32, 4)?) {
        (1..=8, 0) => 1 << bits,
        (_, colors) => colors,
    };
    // The short header leaves the color masks outside of itself.
    let masks = if header == 40 && compression == BI_BITFIELDS {
        12
    } else {
        0
    };
    header
        .checked_add(masks)?
        .checked_add(palette.checked_mul(4)?)
}

/// Wraps a clipboard bitmap (`CF_DIB`) into a BMP file.
fn bmp_from_dib(mut dib: Vec<u8>) -> Option<Vec<u8>> {
    let offset = start_of_pixels(&dib)?.checked_add(14)?;
    let length = u32::try_from(dib.len()).ok()?.checked_add(14)?;
    let numbers = [length, 0, offset].map(u32::to_le_bytes);
    dib.splice(
        0..0,
        b"BM".iter().copied().chain(numbers.into_iter().flatten()),
    );
    Some(dib)
}

/// The size of a clipboard bitmap whose pixels can be taken as they are, and the bytes of each.
/// Others have a palette, unusual masks, transparency or rows from top to bottom.
fn plain_dib(dib: &[u8]) -> Option<(u32, u32, usize)> {
    const HEADER: u32 = 40;
    let (width, height) = (number(dib, 4, 4)? as i32, number(dib, 8, 4)? as i32);
    let is_usual = number(dib, 0, 4)? == HEADER && width > 0 && height > 0;
    let bytes = match (number(dib, 14, 2)?, number(dib, 16, 4)?) {
        (24, BI_RGB) => 3,
        (32, BI_RGB) => 4,
        (32, BI_BITFIELDS) => {
            let masks = [40, 44, 48].map(|offset| number(dib, offset, 4));
            (masks == [Some(0xff0000), Some(0xff00), Some(0xff)]).then_some(4)?
        }
        _ => return None,
    };
    let row = (width as usize * bytes).next_multiple_of(4);
    let end = row.checked_mul(height as usize)?;
    let end = end.checked_add(start_of_pixels(dib)? as usize)?;
    (is_usual && end <= dib.len()).then_some((width as u32, height as u32, bytes))
}

/// The picture in a clipboard bitmap (`CF_DIB`).
pub fn decode_dib(mut dib: Vec<u8>) -> Result<Pixels> {
    const UNKNOWN: &str = "无法识别的图片";
    let Some((width, height, bytes)) = plain_dib(&dib) else {
        return decode(&bmp_from_dib(dib).ok_or(UNKNOWN)?);
    };
    let start = start_of_pixels(&dib).ok_or(UNKNOWN)? as usize;
    let (columns, rows) = (width as usize, height as usize);
    if bytes == 4 {
        // Large ones would not fit into memory twice, so they are turned over where they are.
        dib.drain(..start);
        dib.truncate(columns * rows * 4);
        let (upper, lower) = dib.split_at_mut(rows / 2 * columns * 4);
        let lower = lower.chunks_exact_mut(columns * 4).rev();
        for (above, below) in upper.chunks_exact_mut(columns * 4).zip(lower) {
            above.swap_with_slice(below);
        }
        dib.chunks_exact_mut(4).for_each(|pixel| pixel[3] = 255);
        return Ok(Pixels {
            width,
            height,
            data: dib,
        });
    }
    let mut data = Vec::with_capacity(columns * rows * 4);
    let row = (columns * 3).next_multiple_of(4);
    for row in dib[start..start + row * rows].chunks_exact(row).rev() {
        for pixel in row[..columns * 3].chunks_exact(3) {
            data.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
        }
    }
    Ok(Pixels {
        width,
        height,
        data,
    })
}

const DIB_HEADER: usize = 40;

/// Clipboard bitmap (`CF_DIB`) of a picture file for programs without transparency support:
/// blended onto white. `place` makes the memory for so many bytes, all of them zero.
pub fn dib_from_file<T: DerefMut<Target = [u8]>>(
    file: &(impl File + ?Sized),
    place: impl FnOnce(usize) -> Result<T>,
) -> Result<T> {
    let source = open(&factory()?, file)?;
    let ((width, height), length) = (size(&source)?, length(&source)?);
    let mut dib = place(DIB_HEADER + length)?;
    unsafe {
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &source)?;
        source.CopyPixels(std::ptr::null(), width * 4, &mut dib[DIB_HEADER..])?;
    }
    finish_dib(&mut dib, (width, height));
    Ok(dib)
}

/// Turns pixels behind the place for a header into a clipboard bitmap.
fn finish_dib(dib: &mut [u8], (width, height): (u32, u32)) {
    let (header, pixels) = dib.split_at_mut(DIB_HEADER);
    header[..4].copy_from_slice(&(DIB_HEADER as u32).to_le_bytes());
    header[4..8].copy_from_slice(&width.to_le_bytes());
    header[8..12].copy_from_slice(&height.to_le_bytes());
    header[12..14].copy_from_slice(&1u16.to_le_bytes());
    header[14..16].copy_from_slice(&32u16.to_le_bytes());
    for pixel in pixels.chunks_exact_mut(4).filter(|pixel| pixel[3] < 255) {
        let alpha = pixel[3] as u32;
        for channel in &mut pixel[..3] {
            *channel = ((*channel as u32 * alpha + 255 * (255 - alpha)) / 255) as u8;
        }
        pixel[3] = 255;
    }
    // The last row comes first.
    let row = width as usize * 4;
    let (upper, lower) = pixels.split_at_mut(height as usize / 2 * row);
    let lower = lower.chunks_exact_mut(row).rev();
    for (above, below) in upper.chunks_exact_mut(row).zip(lower) {
        above.swap_with_slice(below);
    }
}

#[cfg(test)]
pub fn dib_from_pixels(pixels: &Pixels) -> Vec<u8> {
    let mut dib = [&[0; DIB_HEADER], &pixels.data[..]].concat();
    finish_dib(&mut dib, (pixels.width, pixels.height));
    dib
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::win::initialize_com;
    use windows::core::GUID;

    fn sample() -> Pixels {
        let data = (0..6u8)
            .flat_map(|index| [index * 40, 10, 200 - index, 255])
            .collect();
        Pixels {
            width: 3,
            height: 2,
            data,
        }
    }

    /// A file with several frames and perhaps a note about how to turn them.
    pub fn encode(container: &GUID, frames: &[Pixels], orientation: Option<u16>) -> Vec<u8> {
        let factory = factory().unwrap();
        unsafe {
            let stream = CreateStreamOnHGlobal(Default::default(), true).unwrap();
            let encoder = factory.CreateEncoder(container, std::ptr::null()).unwrap();
            encoder
                .Initialize(&stream, WICBitmapEncoderNoCache)
                .unwrap();
            for pixels in frames {
                let source = bitmap(&factory, pixels).unwrap();
                let mut frame = None;
                encoder
                    .CreateNewFrame(&mut frame, std::ptr::null_mut())
                    .unwrap();
                let frame = frame.unwrap();
                frame.Initialize(None).unwrap();
                if let Some(orientation) = orientation {
                    let notes = frame.GetMetadataQueryWriter().unwrap();
                    let orientation = PROPVARIANT::from(orientation);
                    notes
                        .SetMetadataByName(w!("/ifd/{ushort=274}"), &orientation)
                        .unwrap();
                }
                frame.WriteSource(&source, std::ptr::null()).unwrap();
                frame.Commit().unwrap();
            }
            encoder.Commit().unwrap();
            read_stream(&stream).unwrap()
        }
    }

    #[test]
    fn icons_become_small_pictures() {
        initialize_com();
        let square = |length: u32, color: [u8; 4]| {
            let pixels = Pixels {
                width: length,
                height: length,
                data: color.repeat((length * length) as usize),
            };
            encode_png(&pixels).unwrap()
        };
        let blue = [200, 100, 50, 255];
        let (length, file) = icon(&square(180, blue), 64).unwrap();
        let pixels = decode(&file).unwrap();
        assert_eq!((length, pixels.width, pixels.height), (180, 64, 64));
        assert_eq!(pixels.data[..4], blue);

        // The largest picture of an icon file.
        let pictures = [
            (16, square(16, blue)),
            (48, square(48, blue)),
            (32, vec![1, 2, 3]),
        ];
        let mut file = vec![0, 0, 1, 0, 3, 0];
        let mut start = 6 + 16 * pictures.len();
        for (length, picture) in &pictures {
            file.extend([*length, *length, 0, 0, 1, 0, 32, 0]);
            file.extend((picture.len() as u32).to_le_bytes());
            file.extend((start as u32).to_le_bytes());
            start += picture.len();
        }
        file.extend(pictures.iter().flat_map(|(_, picture)| picture));
        assert_eq!(icon(&file, 64).unwrap().0, 48);

        // Neither what cannot be seen nor what is no picture.
        assert!(icon(&square(32, [0, 0, 0, 0]), 64).is_err());
        assert!(icon(&square(1, blue), 64).is_err());
        assert!(icon(&file[..20], 64).is_err() && icon(b"<html>", 64).is_err());
    }

    #[test]
    fn files_with_several_frames_are_noticed() {
        initialize_com();
        for container in [GUID_ContainerFormatGif, GUID_ContainerFormatTiff] {
            assert!(!has_more_frames(&encode(&container, &[sample()], None)));
            let file = encode(&container, &[sample(), sample()], None);
            assert!(has_more_frames(&file));
        }
        let png = encode_png(&sample()).unwrap();
        assert!(!has_more_frames(&png));
        // The chunk with the number of frames follows the header.
        let chunk = b"\0\0\0\x08acTL\0\0\0\x02\0\0\0\0\xf3\x8d\x93\x70";
        let animated = [&png[..33], chunk, &png[33..]].concat();
        assert!(has_more_frames(&animated));
        // Major brand, version and other brands of an AVIF file.
        assert!(is_animated(b"\0\0\0\x14ftypavis\0\0\0\0avif"));
        assert!(is_animated(b"\0\0\0\x14ftypavif\0\0\0\0avis"));
        assert!(!is_animated(b"\0\0\0\x14ftypavif\0\0\0\0mif1avis"));
        assert!(!is_animated(b"acTL") && !is_animated(b""));
    }

    #[test]
    fn png_and_dib_keep_every_pixel() {
        initialize_com();
        let pixels = sample();
        let png = decode(&encode_png(&pixels).unwrap()).unwrap();
        assert_eq!((png.width, png.height, &png.data), (3, 2, &pixels.data));
        let dib = decode_dib(dib_from_pixels(&pixels)).unwrap();
        assert_eq!((dib.width, dib.height, &dib.data), (3, 2, &pixels.data));
        let file = encode_png(&pixels).unwrap();
        let dib = dib_from_file(&file, |length| Ok(vec![0; length])).unwrap();
        assert_eq!(dib, dib_from_pixels(&pixels));
        // Transparent ones as well, with every value of every channel.
        let pixels = Pixels {
            width: 16,
            height: 16,
            data: (0..=255).flat_map(|i| [i, 255 - i, i ^ 85, i]).collect(),
        };
        let png = decode(&encode_png(&pixels).unwrap()).unwrap();
        assert_eq!(png.data, pixels.data);
    }

    /// A clipboard bitmap with noise for pixels.
    fn dib(header: u32, height: i32, bits: u16, compression: u32, masks: &[u32]) -> Vec<u8> {
        const WIDTH: u32 = 5;
        let mut dib = header.to_le_bytes().to_vec();
        dib.extend(WIDTH.to_le_bytes());
        dib.extend(height.to_le_bytes());
        dib.extend(1u16.to_le_bytes());
        dib.extend(bits.to_le_bytes());
        dib.extend(compression.to_le_bytes());
        dib.resize(40, 0);
        dib.extend(masks.iter().flat_map(|mask| mask.to_le_bytes()));
        dib.resize(dib.len().max(header as usize), 0);
        let row = (WIDTH * u32::from(bits)).div_ceil(32) * 4;
        let mut seed = 7u32;
        dib.extend((0..row * height.unsigned_abs()).map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        }));
        dib
    }

    #[test]
    fn bitmaps_look_the_same_as_windows_shows_them() {
        initialize_com();
        const USUAL: [u32; 4] = [0xff0000, 0xff00, 0xff, 0xff000000];
        let mut plain = 0;
        for (name, dib) in [
            ("32", dib(40, 3, 32, BI_RGB, &[])),
            ("32 even", dib(40, 4, 32, BI_RGB, &[])),
            ("32 one row", dib(40, 1, 32, BI_RGB, &[])),
            ("24", dib(40, 3, 24, BI_RGB, &[])),
            ("32 with masks", dib(40, 3, 32, BI_BITFIELDS, &USUAL[..3])),
            (
                "32 with other masks",
                dib(40, 3, 32, BI_BITFIELDS, &[0xff, 0xff00, 0xff0000]),
            ),
            ("32 from the top", dib(40, -3, 32, BI_RGB, &[])),
            ("24 from the top", dib(40, -3, 24, BI_RGB, &[])),
            ("16", dib(40, 3, 16, BI_RGB, &[])),
            ("version 4", dib(108, 3, 32, BI_BITFIELDS, &USUAL)),
            ("version 5", dib(124, 3, 32, BI_BITFIELDS, &USUAL)),
            ("version 5 opaque", dib(124, 3, 32, BI_RGB, &[])),
        ] {
            plain += usize::from(plain_dib(&dib).is_some());
            let expected = decode(&bmp_from_dib(dib.clone()).unwrap()).unwrap();
            let read = decode_dib(dib).unwrap();
            assert_eq!((read.width, read.height), (5, expected.height), "{name}");
            assert_eq!(read.data, expected.data, "{name}");
        }
        assert_eq!(plain, 5);
        // Some programs leave out what they do not have.
        for length in [0, 10, 40, 60] {
            let mut short = dib(40, 3, 32, BI_RGB, &[]);
            short.truncate(length);
            assert!(plain_dib(&short).is_none());
            let _ = decode_dib(short);
        }
        let mut long = dib(40, 3, 32, BI_RGB, &[]);
        let expected = decode_dib(long.clone()).unwrap().data;
        long.extend([1; 9]);
        assert_eq!(decode_dib(long).unwrap().data, expected);
    }

    #[test]
    fn transparent_pixels_become_white_in_dibs() {
        let pixels = Pixels {
            width: 1,
            height: 1,
            data: vec![9, 9, 9, 0],
        };
        assert_eq!(dib_from_pixels(&pixels)[40..], [255, 255, 255, 255]);
    }

    #[test]
    fn resized_images_have_the_requested_part() {
        initialize_com();
        let file = encode_png(&sample()).unwrap();
        let part = resize(&file, (6, 4), (1, 2, 3, 2)).unwrap();
        assert_eq!((part.width, part.height), (3, 2));
        assert!(resize(&file, (6, 4), (5, 0, 3, 2)).is_err());
    }

    #[test]
    fn thumbnails_shrink_but_never_grow() {
        initialize_com();
        let large = Pixels {
            width: 1424,
            height: 100,
            data: vec![128; 1424 * 100 * 4],
        };
        let small = decode(&thumbnail(&large).unwrap()).unwrap();
        assert_eq!((small.width, small.height), (712, 50));
        let same = decode(&thumbnail(&sample()).unwrap()).unwrap();
        assert_eq!((same.width, same.height), (3, 2));
    }

    #[test]
    fn scaled_pixels_are_premultiplied() {
        initialize_com();
        let pixels = Pixels {
            width: 2,
            height: 2,
            data: [200, 100, 50, 0].repeat(4),
        };
        let scaled = scale(&pixels, (4, 1)).unwrap();
        assert_eq!((scaled.width, scaled.height), (4, 1));
        assert_eq!(scaled.data, [0; 16]);
    }

    /// A JPEG with one red corner that says how it has to be turned.
    fn photo(orientation: u16) -> Vec<u8> {
        let (width, height) = (32u32, 16u32);
        let mut pixels = Pixels {
            width,
            height,
            data: [255, 255, 255, 255].repeat((width * height) as usize),
        };
        for y in 0..8 {
            for x in 0..8 {
                let at = ((y * width + x) * 4) as usize;
                pixels.data[at..at + 3].copy_from_slice(&[0, 0, 255]);
            }
        }
        let factory = factory().unwrap();
        let source = bitmap(&factory, &pixels).unwrap();
        let jpeg = unsafe {
            let source = WICConvertBitmapSource(&GUID_WICPixelFormat24bppBGR, &source).unwrap();
            let stream = CreateStreamOnHGlobal(Default::default(), true).unwrap();
            let encoder = factory
                .CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())
                .unwrap();
            encoder
                .Initialize(&stream, WICBitmapEncoderNoCache)
                .unwrap();
            let mut frame = None;
            encoder
                .CreateNewFrame(&mut frame, std::ptr::null_mut())
                .unwrap();
            let frame = frame.unwrap();
            frame.Initialize(None).unwrap();
            frame.WriteSource(&source, std::ptr::null()).unwrap();
            frame.Commit().unwrap();
            encoder.Commit().unwrap();
            read_stream(&stream).unwrap()
        };
        // The note goes in a segment of its own right behind the start of the file.
        let mut exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01".to_vec();
        exif.extend(orientation.to_be_bytes());
        exif.extend([0; 6]);
        let length = (exif.len() as u16 + 2).to_be_bytes();
        [&jpeg[..2], &[0xff, 0xe1], &length, &exif, &jpeg[2..]].concat()
    }

    #[test]
    fn photos_are_turned_as_the_camera_noted() {
        initialize_com();
        // Where the corner at the top left ends up: right or left, bottom or top.
        for (orientation, right, bottom) in [
            (1, false, false),
            (2, true, false),
            (3, true, true),
            (4, false, true),
            (5, false, false),
            (6, true, false),
            (7, true, true),
            (8, false, true),
        ] {
            let file = photo(orientation);
            let photo = decode(&file).unwrap();
            let size = if orientation < 5 { (32, 16) } else { (16, 32) };
            assert_eq!(size_of(&file).unwrap(), size, "{orientation}");
            assert_eq!((photo.width, photo.height), size, "{orientation}");
            let x = if right { photo.width - 4 } else { 3 };
            let y = if bottom { photo.height - 4 } else { 3 };
            let at = ((y * photo.width + x) * 4) as usize;
            let [blue, _, red] = photo.data[at..at + 3].try_into().unwrap();
            assert!(red > 200 && blue < 80, "{orientation}: {red} {blue}");
        }
    }

    #[test]
    fn tiff_photos_are_turned_as_well() {
        initialize_com();
        let file = encode(&GUID_ContainerFormatTiff, &[sample()], Some(6));
        assert_eq!(size_of(&file).unwrap(), (2, 3));
        let turned = decode(&file).unwrap();
        // The first pixel of the last row comes first after a quarter turn.
        assert_eq!((turned.width, turned.height), (2, 3));
        assert_eq!(turned.data[..4], sample().data[12..16]);
    }

    #[test]
    fn icons_are_read_in_their_largest_size() {
        initialize_com();
        let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets\\xuan.ico");
        let file = std::fs::read(&icon).unwrap();
        assert_eq!(size_of(&file).unwrap(), (256, 256));
        // The same from memory and from the disk.
        assert_eq!(size_of(icon.as_path()).unwrap(), (256, 256));
        let (memory, disk) = (decode(&file).unwrap(), decode(icon.as_path()).unwrap());
        assert!(memory.width == 256 && memory.data == disk.data);
    }

    #[test]
    fn pictures_are_recognized_by_their_ending() {
        for name in ["a.png", "C:\\图\\b.JPG", "c.tar.webp"] {
            assert!(is_picture(Path::new(name)), "{name}");
        }
        for name in ["a.txt", "png", "D:\\a.png\\b", "a.png.zip"] {
            assert!(!is_picture(Path::new(name)), "{name}");
        }
    }
}
