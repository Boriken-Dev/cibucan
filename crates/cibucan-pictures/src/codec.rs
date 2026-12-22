//! Reading and writing pictures. Each reader is a [`Decoder`] in a table, so a format read by another library (HEIC,
//! a camera's RAW) joins by adding one, and the edges follow from what the table reads.

use alloc::boxed::Box;
use alloc::vec::Vec;
use std::io::Cursor;

use cibucan::guatiao::library::ProviderError;
use image::{ImageFormat, ImageReader, RgbaImage};

/// Something that reads pictures of some types into pixels.
pub trait Decoder: Send + Sync + core::fmt::Debug {
    /// The types it reads.
    fn types(&self) -> &[&'static str];

    /// Reads `bytes`, refusing a picture of more than `max_pixels` before its pixels are made.
    ///
    /// # Errors
    ///
    /// Bad value for bytes that are not a picture it reads, or one too large.
    fn decode(&self, bytes: &[u8], max_pixels: u64) -> Result<RgbaImage, ProviderError>;
}

/// The `image` crate's readers: JPEG, PNG, WebP, GIF (its first picture) and BMP.
#[derive(Debug, Clone, Copy, Default)]
pub struct ImageDecoder;

impl Decoder for ImageDecoder {
    fn types(&self) -> &[&'static str] {
        &[
            "image/jpeg",
            "image/png",
            "image/webp",
            "image/gif",
            "image/bmp",
        ]
    }

    fn decode(&self, bytes: &[u8], max_pixels: u64) -> Result<RgbaImage, ProviderError> {
        let reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|_| cibucan::error::bad_value("the picture cannot be read"))?;
        let (width, height) = reader
            .into_dimensions()
            .map_err(|_| cibucan::error::bad_value("the picture's size cannot be read"))?;
        if u64::from(width) * u64::from(height) > max_pixels {
            return Err(cibucan::error::bad_value(
                "the picture has more pixels than this engine reads",
            ));
        }
        let mut reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|_| cibucan::error::bad_value("the picture cannot be read"))?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(width);
        limits.max_image_height = Some(height);
        reader.limits(limits);
        let picture = reader
            .decode()
            .map_err(|_| cibucan::error::bad_value("the picture cannot be read"))?;
        Ok(picture.into_rgba8())
    }
}

/// Every decoder of this build.
pub fn decoders() -> Vec<Box<dyn Decoder>> {
    alloc::vec![Box::new(ImageDecoder)]
}

/// Reads `bytes` with the first decoder that can.
pub(crate) fn decode(
    decoders: &[Box<dyn Decoder>],
    bytes: &[u8],
    max_pixels: u64,
) -> Result<RgbaImage, ProviderError> {
    let mut last = cibucan::error::unsupported("no decoder here reads this picture");
    for decoder in decoders {
        match decoder.decode(bytes, max_pixels) {
            Ok(picture) => return Ok(picture),
            Err(refused) => last = refused,
        }
    }
    Err(last)
}

/// Writes `picture` as `format`; `quality` counts for JPEG.
pub(crate) fn encode(
    picture: &RgbaImage,
    format: ImageFormat,
    quality: u8,
) -> Result<Vec<u8>, ProviderError> {
    let mut out = Cursor::new(Vec::new());
    let failed = |_| cibucan::error::internal("the picture could not be written");
    match format {
        ImageFormat::Jpeg => {
            let rgb = image::DynamicImage::ImageRgba8(picture.clone()).into_rgb8();
            let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
            rgb.write_with_encoder(encoder).map_err(failed)?;
        }
        ImageFormat::WebP => {
            let encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut out);
            picture.write_with_encoder(encoder).map_err(failed)?;
        }
        _ => picture
            .write_to(&mut out, ImageFormat::Png)
            .map_err(failed)?,
    }
    Ok(out.into_inner())
}
