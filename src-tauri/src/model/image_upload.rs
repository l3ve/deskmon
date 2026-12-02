use super::{ImageRequestError, PngImage};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::{
    codecs::{png::PngDecoder, webp::WebPEncoder},
    ColorType, DynamicImage, ImageDecoder, ImageEncoder, ImageError, ImageFormat, ImageReader,
    ImageResult, Limits,
};
use std::io::Cursor;

#[derive(Clone, Copy)]
pub(super) struct ImageLimits {
    pub(super) max_side: u32,
    pub(super) max_bytes: usize,
    pub(super) allow_webp: bool,
}

impl Default for ImageLimits {
    fn default() -> Self {
        Self {
            max_side: 8192,
            max_bytes: 32 * 1024 * 1024,
            allow_webp: false,
        }
    }
}

pub(super) async fn data_url(
    image: PngImage,
    limits: ImageLimits,
) -> Result<String, ImageRequestError> {
    tauri::async_runtime::spawn_blocking(move || encode_data_url(&image, limits))
        .await
        .map_err(|_| ImageRequestError::Preparation)?
}

pub(super) async fn attachment_data_url(
    bytes: Vec<u8>,
    limits: ImageLimits,
) -> Result<String, ImageRequestError> {
    tauri::async_runtime::spawn_blocking(move || encode_attachment_data_url(&bytes, limits))
        .await
        .map_err(|_| ImageRequestError::Preparation)?
}

fn encode_attachment_data_url(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<String, ImageRequestError> {
    if bytes.len() > limits.max_bytes {
        return Err(ImageRequestError::Bytes);
    }
    let format = image::guess_format(bytes).map_err(|_| ImageRequestError::Preparation)?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
        return Err(ImageRequestError::Preparation);
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut decode_limits = Limits::default();
    decode_limits.max_image_width = Some(limits.max_side);
    decode_limits.max_image_height = Some(limits.max_side);
    reader.limits(decode_limits);
    // Validate the full image before serializing the original bytes or compressing PNG.
    reader.decode().map_err(|error| match error {
        ImageError::Limits(_) => ImageRequestError::Dimensions,
        _ => ImageRequestError::Preparation,
    })?;

    match format {
        ImageFormat::Png => encode_png_data_url(bytes, limits),
        _ => encode_bytes(bytes, format.to_mime_type(), limits.max_bytes),
    }
}

fn encode_data_url(image: &PngImage, limits: ImageLimits) -> Result<String, ImageRequestError> {
    if image.width.max(image.height) > limits.max_side {
        return Err(ImageRequestError::Dimensions);
    }
    encode_png_data_url(&image.bytes, limits)
}

fn encode_png_data_url(png: &[u8], limits: ImageLimits) -> Result<String, ImageRequestError> {
    let webp = limits
        .allow_webp
        .then(|| lossless_webp(png).ok().flatten())
        .flatten();
    let (mime, bytes) = match webp.as_deref() {
        Some(bytes) if bytes.len() < png.len() => ("image/webp", bytes),
        _ => ("image/png", png),
    };
    encode_bytes(bytes, mime, limits.max_bytes)
}

fn encode_bytes(bytes: &[u8], mime: &str, max_bytes: usize) -> Result<String, ImageRequestError> {
    if bytes.len() > max_bytes {
        return Err(ImageRequestError::Bytes);
    }
    Ok(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}

fn lossless_webp(png: &[u8]) -> ImageResult<Option<Vec<u8>>> {
    let mut decoder = PngDecoder::new(Cursor::new(png))?;
    if !matches!(decoder.color_type(), ColorType::Rgb8 | ColorType::Rgba8) {
        return Ok(None);
    }

    let profile = decoder.icc_profile()?;
    let image = DynamicImage::from_decoder(decoder)?;
    let mut webp = Vec::new();
    let mut encoder = WebPEncoder::new_lossless(&mut webp);
    if let Some(profile) = profile {
        encoder
            .set_icc_profile(profile)
            .map_err(image::ImageError::Unsupported)?;
    }
    encoder.write_image(
        image.as_bytes(),
        image.width(),
        image.height(),
        image.color().into(),
    )?;
    Ok(Some(webp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{codecs::png::PngEncoder, ExtendedColorType, ImageFormat};
    use std::sync::Arc;

    #[test]
    fn upload_uses_smaller_lossless_webp_and_falls_back_to_png() {
        for (color, pixels, expected_format) in [
            (
                ExtendedColorType::Rgb8,
                [30, 60, 90].repeat(128 * 64),
                ImageFormat::WebP,
            ),
            (
                ExtendedColorType::L16,
                1234_u16.to_ne_bytes().repeat(128 * 64),
                ImageFormat::Png,
            ),
        ] {
            let (width, height) = (128, 64);
            let mut png = Vec::new();
            PngEncoder::new(&mut png)
                .write_image(&pixels, width, height, color)
                .unwrap();
            let image = PngImage {
                bytes: Arc::new(png),
                width,
                height,
            };
            let url = encode_data_url(
                &image,
                ImageLimits {
                    max_side: 128,
                    max_bytes: image.bytes.len(),
                    allow_webp: true,
                },
            )
            .unwrap();
            let (prefix, data) = url.split_once(',').unwrap();
            let encoded = STANDARD.decode(data).unwrap();
            assert_eq!(
                prefix,
                format!("data:{};base64", expected_format.to_mime_type())
            );
            assert_eq!(image::guess_format(&encoded).unwrap(), expected_format);
            let decoded = image::load_from_memory(&encoded).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (width, height));
            assert_eq!(decoded.as_bytes(), pixels);
            if expected_format == ImageFormat::WebP {
                assert!(encoded.len() < image.bytes.len());
            }
        }
    }

    #[test]
    fn recognition_respects_the_selected_models_image_limits_and_formats() {
        let image = PngImage {
            bytes: Arc::new(vec![b'x']),
            width: 12,
            height: 8,
        };
        assert_eq!(
            encode_data_url(
                &image,
                ImageLimits {
                    max_side: 12,
                    max_bytes: 1,
                    allow_webp: false
                }
            )
            .unwrap(),
            "data:image/png;base64,eA=="
        );
        assert_eq!(
            encode_data_url(
                &image,
                ImageLimits {
                    max_side: 11,
                    max_bytes: 1,
                    allow_webp: false
                }
            ),
            Err(ImageRequestError::Dimensions),
        );
        assert_eq!(
            encode_data_url(
                &image,
                ImageLimits {
                    max_side: 12,
                    max_bytes: 0,
                    allow_webp: false
                }
            ),
            Err(ImageRequestError::Bytes),
        );
    }
}
