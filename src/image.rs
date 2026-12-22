//! Image conversion through the Windows Imaging Component. COM must be initialized.

use windows::Win32::Graphics::Gdi::{HBITMAP, HPALETTE};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IStream, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::Interface;

use crate::win::Result;

/// Pixels in blue, green, red, alpha order without padding between rows.
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

fn factory() -> Result<IWICImagingFactory> {
    Ok(unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? })
}

fn open(factory: &IWICImagingFactory, file: &[u8]) -> Result<IWICBitmapSource> {
    unsafe {
        let stream = SHCreateMemStream(Some(file)).ok_or("内存不足")?;
        let decoder = factory.CreateDecoderFromStream(
            &stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        Ok(decoder.GetFrame(0)?.cast()?)
    }
}

fn read(source: &IWICBitmapSource, format: *const windows::core::GUID) -> Result<Pixels> {
    unsafe {
        let source = WICConvertBitmapSource(format, source)?;
        let (mut width, mut height) = (0, 0);
        source.GetSize(&mut width, &mut height)?;
        let length = width as usize * height as usize * 4;
        if length == 0 || u32::try_from(length).is_err() {
            return Err("图片尺寸不受支持".into());
        }
        let mut data = vec![0; length];
        source.CopyPixels(std::ptr::null(), width * 4, &mut data)?;
        Ok(Pixels {
            width,
            height,
            data,
        })
    }
}

/// Decodes any image file format Windows knows.
pub fn decode(file: &[u8]) -> Result<Pixels> {
    read(&open(&factory()?, file)?, &GUID_WICPixelFormat32bppBGRA)
}

/// Like [`decode`], with colors premultiplied by alpha as Direct2D expects.
pub fn decode_premultiplied(file: &[u8]) -> Result<Pixels> {
    read(&open(&factory()?, file)?, &GUID_WICPixelFormat32bppPBGRA)
}

/// Scales an image to `size` pixels and cuts `area` (left, top, width, height) out of it.
pub fn resize(file: &[u8], size: (u32, u32), area: (u32, u32, u32, u32)) -> Result<Pixels> {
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

pub fn encode_png(pixels: &Pixels) -> Result<Vec<u8>> {
    let factory = factory()?;
    encode(&factory, &bitmap(&factory, pixels)?)
}

/// A PNG that fits into the given size; smaller images keep theirs.
pub fn thumbnail(pixels: &Pixels, max_width: u32, max_height: u32) -> Result<Vec<u8>> {
    let factory = factory()?;
    let bitmap = bitmap(&factory, pixels)?;
    let scale = (max_width as f64 / pixels.width as f64)
        .min(max_height as f64 / pixels.height as f64)
        .min(1.0);
    let size = |length: u32| ((length as f64 * scale).round() as u32).max(1);
    unsafe {
        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(
            &bitmap,
            size(pixels.width),
            size(pixels.height),
            WICBitmapInterpolationModeFant,
        )?;
        encode(&factory, &scaler.cast()?)
    }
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
        encode(&factory, &bitmap)?,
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

fn encode(factory: &IWICImagingFactory, source: &IWICBitmapSource) -> Result<Vec<u8>> {
    unsafe {
        let stream = CreateStreamOnHGlobal(Default::default(), true)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or("无法编码图片")?;
        frame.Initialize(None)?;
        frame.WriteSource(source, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
        read_stream(&stream)
    }
}

unsafe fn read_stream(stream: &IStream) -> Result<Vec<u8>> {
    unsafe {
        let mut info = STATSTG::default();
        stream.Stat(&mut info, STATFLAG_NONAME)?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut data = vec![0; info.cbSize as usize];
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

/// Wraps a clipboard bitmap (`CF_DIB`) into a BMP file.
pub fn bmp_from_dib(dib: &[u8]) -> Option<Vec<u8>> {
    let number = |offset: usize, length: usize| -> Option<u32> {
        let mut bytes = [0; 4];
        bytes[..length].copy_from_slice(dib.get(offset..offset + length)?);
        Some(u32::from_le_bytes(bytes))
    };
    const BI_BITFIELDS: u32 = 3;
    let header = number(0, 4)?;
    let (bits, compression, colors) = (number(14, 2)?, number(16, 4)?, number(32, 4)?);
    let palette = match (bits, colors) {
        (1..=8, 0) => 1 << bits,
        _ => colors,
    };
    // The short header leaves the color masks outside of itself.
    let masks = if header == 40 && compression == BI_BITFIELDS {
        12
    } else {
        0
    };
    let offset = 14 + header + masks + palette.checked_mul(4)?;
    let mut file = Vec::with_capacity(14 + dib.len());
    file.extend(b"BM");
    file.extend((14 + dib.len() as u32).to_le_bytes());
    file.extend([0; 4]);
    file.extend(offset.to_le_bytes());
    file.extend(dib);
    Some(file)
}

/// Clipboard bitmap (`CF_DIB`) for programs without transparency support: blended onto white.
pub fn dib_from_pixels(pixels: &Pixels) -> Vec<u8> {
    let mut dib = Vec::with_capacity(40 + pixels.data.len());
    dib.extend(40u32.to_le_bytes());
    dib.extend((pixels.width as i32).to_le_bytes());
    dib.extend((pixels.height as i32).to_le_bytes());
    dib.extend(1u16.to_le_bytes());
    dib.extend(32u16.to_le_bytes());
    dib.extend([0; 24]);
    for row in pixels.data.chunks_exact(pixels.width as usize * 4).rev() {
        for pixel in row.chunks_exact(4) {
            let alpha = pixel[3] as u32;
            let blend = |channel: u8| ((channel as u32 * alpha + 255 * (255 - alpha)) / 255) as u8;
            dib.extend([blend(pixel[0]), blend(pixel[1]), blend(pixel[2]), 255]);
        }
    }
    dib
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::initialize_com;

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

    #[test]
    fn png_and_dib_keep_every_pixel() {
        initialize_com();
        let pixels = sample();
        let png = decode(&encode_png(&pixels).unwrap()).unwrap();
        assert_eq!((png.width, png.height, &png.data), (3, 2, &pixels.data));
        let bmp = decode(&bmp_from_dib(&dib_from_pixels(&pixels)).unwrap()).unwrap();
        assert_eq!((bmp.width, bmp.height, &bmp.data), (3, 2, &pixels.data));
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
            width: 400,
            height: 100,
            data: vec![128; 400 * 100 * 4],
        };
        let small = decode(&thumbnail(&large, 200, 200).unwrap()).unwrap();
        assert_eq!((small.width, small.height), (200, 50));
        let same = decode(&thumbnail(&sample(), 200, 200).unwrap()).unwrap();
        assert_eq!((same.width, same.height), (3, 2));
    }
}
