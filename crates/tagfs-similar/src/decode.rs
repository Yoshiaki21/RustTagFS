//! 画像の展開。

use std::fs::File;
use std::io::{self, BufReader, Read, Seek};
use std::path::Path;

use image::codecs::jpeg::JpegDecoder;
use image::codecs::png::PngDecoder;
use image::{DynamicImage, GrayAlphaImage, GrayImage, ImageDecoder, ImageError, RgbImage, RgbaImage};
use jxl_oxide::frame::Encoding;
use jxl_oxide::{JxlImage, JxlThreadPool, PixelFormat};

use crate::{Picture, Pixels};

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("読み込めません: {0}")]
    Io(#[from] io::Error),
    #[error("動画形式の画像は対象外です")]
    Animated,
    #[error("展開できません: {0}")]
    Broken(String),
}

impl From<ImageError> for DecodeError {
    fn from(e: ImageError) -> Self {
        match e {
            ImageError::IoError(e) if e.kind() != io::ErrorKind::UnexpectedEof => Self::Io(e),
            e => Self::Broken(e.to_string()),
        }
    }
}

/// 画像を展開する。形式は、拡張子ではなく中身で決める。
///
/// 1枚を1つのスレッドで処理するので、複数枚は呼び出し側で並列にする。
pub fn decode(path: &Path) -> Result<Picture, DecodeError> {
    let mut file = BufReader::new(File::open(path)?);
    let mut head = Vec::new();
    file.by_ref().take(8).read_to_end(&mut head)?;
    file.rewind()?;
    if head.starts_with(b"\x89PNG") {
        let decoder = PngDecoder::new(file)?;
        if decoder.is_apng()? {
            return Err(DecodeError::Animated);
        }
        Ok(picture(oriented(decoder)?, true))
    } else if head.starts_with(&[0xFF, 0xD8]) {
        Ok(picture(oriented(JpegDecoder::new(file)?)?, false))
    } else {
        jxl(file)
    }
}

fn oriented(mut decoder: impl ImageDecoder) -> Result<DynamicImage, DecodeError> {
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn picture(image: DynamicImage, lossless: bool) -> Picture {
    let pixels = if image.color().has_alpha() {
        let image = image.into_rgba8();
        if image.pixels().all(|p| p.0[3] == 255) {
            Pixels::Opaque(DynamicImage::from(image).into_rgb8())
        } else {
            Pixels::Transparent(image)
        }
    } else {
        Pixels::Opaque(image.into_rgb8())
    };
    Picture { pixels, lossless }
}

/// 向きは `jxl-oxide` が反映する。JXL では、Exif の向きは表示に使わない決まりになっている。
fn jxl(file: impl Read) -> Result<Picture, DecodeError> {
    let broken = |e: Box<dyn std::error::Error + Send + Sync>| match e.downcast::<io::Error>() {
        Ok(e) if e.kind() != io::ErrorKind::UnexpectedEof => DecodeError::Io(*e),
        Ok(e) => DecodeError::Broken(e.to_string()),
        Err(e) => DecodeError::Broken(e.to_string()),
    };
    let image = JxlImage::builder()
        .pool(JxlThreadPool::none())
        .read(file)
        .map_err(broken)?;
    let meta = &image.image_header().metadata;
    if meta.animation.is_some() {
        return Err(DecodeError::Animated);
    }
    let cut = || DecodeError::Broken("JXLの本体が途中で切れています".into());
    if !image.is_loading_done() {
        return Err(cut());
    }
    let modular = image.frame_header(0).is_some_and(|f| f.encoding == Encoding::Modular);
    let lossless = !meta.xyb_encoded && modular;
    let render = image.render_frame(0).map_err(broken)?;
    let mut stream = render.stream();
    let (width, height) = (stream.width(), stream.height());
    let mut data = vec![0u8; width as usize * height as usize * stream.channels() as usize];
    stream.write_to_buffer(&mut data);
    let image = match image.pixel_format() {
        PixelFormat::Gray => GrayImage::from_raw(width, height, data).map(Into::into),
        PixelFormat::Graya => GrayAlphaImage::from_raw(width, height, data).map(Into::into),
        PixelFormat::Rgb => RgbImage::from_raw(width, height, data).map(Into::into),
        PixelFormat::Rgba => RgbaImage::from_raw(width, height, data).map(Into::into),
        PixelFormat::Cmyk | PixelFormat::Cmyka => {
            return Err(DecodeError::Broken("CMYKのJXLには対応していません".into()));
        }
    };
    Ok(picture(image.ok_or_else(cut)?, lossless))
}
