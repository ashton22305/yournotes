//! Which units get a picture, and the pictures. Runs in the parser's child, on an untrusted file.
//! PDF pages are rendered by PDFium and an uploaded image is its own picture. Word and PowerPoint
//! files get none: a renderer for them would be called from `services::parser::read`.

use crate::media;
use crate::parsing::Picture;
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use image::codecs::jpeg::JpegEncoder;
use image::{ImageFormat, ImageReader};
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use std::io::{Cursor, Write};

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct PictureRules {
    /// A page with an image over this much of it, or this many drawn shapes, is pictured.
    pub image_percent: f32,
    pub min_shapes: usize,
    pub side_px: u32,
    pub jpeg_quality: u8,
    pub max_per_file: usize,
    pub max_image_side_px: u32,
    /// The most that a file's drawn pictures may come to, as sent.
    pub max_total_bytes: u64,
}

const BAD_IMAGE: &str = "This image couldn't be opened. It may be damaged.";
const HUGE_IMAGE: &str = "This image has too many pixels. Make it smaller and add it again.";

fn picture(unit: u32, media_type: &str, bytes: &[u8]) -> Picture {
    Picture { unit, media_type: media_type.into(), data: BASE64.encode(bytes) }
}

/// An uploaded image is kept as it is, once its header says it is one of a sensible size.
pub fn uploaded(media_type: &str, bytes: &[u8], rules: &PictureRules) -> Result<Picture, String> {
    let format = if media_type == media::PNG { ImageFormat::Png } else { ImageFormat::Jpeg };
    let size = ImageReader::with_format(Cursor::new(bytes), format).into_dimensions();
    let (width, height) = size.map_err(|_| BAD_IMAGE)?;
    if width.max(height) > rules.max_image_side_px {
        return Err(HUGE_IMAGE.into());
    }
    Ok(picture(1, media_type, bytes))
}

/// Whether a page holds enough that its text does not say: an image, or a drawing.
pub fn is_visual(page: &PdfPage, rules: &PictureRules) -> bool {
    let shapes = page.objects().iter().filter(|o| o.as_path_object().is_some()).count();
    shapes >= rules.min_shapes || super::parser::has_large_image(page, rules.image_percent)
}

/// A picture that a unit should have. Without data it is not drawn.
pub fn wanted(unit: u32) -> Picture {
    Picture { unit, media_type: String::new(), data: String::new() }
}

/// Draws these pages of a PDF, writing one line of JSON for each as soon as it is drawn, so that
/// whatever was drawn survives a crash or the end of the time. Stops at the most pictures a file may
/// have, or the most they may come to.
pub fn draw(bytes: &[u8], pages: &[u32], rules: &PictureRules, out: &mut impl Write) -> Result<(), String> {
    let document = super::parser::open(bytes)?;
    let mut total = 0;
    for &number in pages.iter().take(rules.max_per_file) {
        let index = i32::try_from(number.saturating_sub(1)).map_err(|e| e.to_string())?;
        let found = document.pages().get(index).ok().and_then(|p| page(number, &p, rules));
        let Some(drawn) = found else { continue };
        total += drawn.data.len() as u64;
        if total > rules.max_total_bytes {
            break;
        }
        let mut line = serde_json::to_vec(&drawn).map_err(|e| e.to_string())?;
        line.push(b'\n');
        out.write_all(&line).and_then(|()| out.flush()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The page as a JPEG whose longest side is `side_px`. None if PDFium cannot draw it: the page then
/// keeps its text and has no picture.
pub fn page(number: u32, page: &PdfPage, rules: &PictureRules) -> Option<Picture> {
    let side = i32::try_from(rules.side_px).ok()?;
    let size = PdfRenderConfig::new().set_target_width(side).set_maximum_height(side);
    let drawn = page.render_with_config(&size).ok()?.as_image().ok()?.into_rgb8();
    let mut jpeg = vec![];
    JpegEncoder::new_with_quality(&mut jpeg, rules.jpeg_quality).encode_image(&drawn).ok()?;
    Some(picture(number, media::JPEG, &jpeg))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: PictureRules = PictureRules {
        image_percent: 5.0,
        min_shapes: 25,
        side_px: 100,
        jpeg_quality: 80,
        max_per_file: 2,
        max_image_side_px: 30,
        max_total_bytes: 1000,
    };

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image::RgbImage::new(width, height).write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn an_uploaded_image_is_kept_as_it_is_unless_it_is_broken_or_huge() {
        let bytes = png(30, 2);
        let kept = uploaded(media::PNG, &bytes, &RULES).unwrap();
        assert_eq!((kept.unit, kept.media_type.as_str()), (1, media::PNG));
        assert_eq!(BASE64.decode(kept.data).unwrap(), bytes);
        assert_eq!(uploaded(media::PNG, &png(31, 2), &RULES).err().unwrap(), HUGE_IMAGE);
        assert_eq!(uploaded(media::PNG, &png(2, 31), &RULES).err().unwrap(), HUGE_IMAGE);
        assert_eq!(uploaded(media::JPEG, &bytes, &RULES).err().unwrap(), BAD_IMAGE);
    }
}
