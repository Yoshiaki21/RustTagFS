//! サムネイルを作る。

use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek};
use std::path::Path;

use image::codecs::jpeg::JpegDecoder;
use image::codecs::png::PngDecoder;
use image::{DynamicImage, ImageDecoder, ImageFormat};
use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};

use crate::decode::{DecodeError, Kind, kind, render_jxl};

/// 画像本体のハッシュには入らないが、見え方を変えるもの。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    /// Exif の向き（1〜8）
    pub orientation: u8,
    /// 色の情報（ICC プロファイル）
    pub icc: Option<Vec<u8>>,
}

fn look_of(decoder: &mut impl ImageDecoder) -> Result<Look, DecodeError> {
    Ok(Look {
        orientation: decoder.orientation()?.to_exif(),
        icc: decoder.icc_profile()?,
    })
}

/// 画像を展開せずに、見え方に関わる情報を読む。JXL ではどちらも画像本体に入っているので、調べない。
pub fn look(path: &Path) -> Result<Look, DecodeError> {
    let mut file = BufReader::new(File::open(path)?);
    match kind(&mut file)? {
        Kind::Png => look_of(&mut PngDecoder::new(file)?),
        Kind::Jpeg => look_of(&mut JpegDecoder::new(file)?),
        Kind::Jxl => Ok(Look {
            orientation: 1,
            icc: None,
        }),
    }
}

/// 長い辺が `size` に収まる PNG を作る。元の画像のほうが小さければ、拡大しない。
///
/// 向きを反映し、色は sRGB に直す（Dolphin が作るものと合わせるため）。動く画像は、最初の1枚を使う。
pub fn thumbnail(path: &Path, size: u32) -> Result<Vec<u8>, DecodeError> {
    let mut file = BufReader::new(File::open(path)?);
    let (image, look) = match kind(&mut file)? {
        Kind::Png => still(PngDecoder::new(file)?)?,
        Kind::Jpeg => still(JpegDecoder::new(file)?)?,
        Kind::Jxl => jxl(file)?,
    };
    let small = if image.width().max(image.height()) > size {
        image.thumbnail(size, size)
    } else {
        image
    };
    let mut small = match small.color().has_alpha() {
        true => DynamicImage::from(small.into_rgba8()),
        false => small.into_rgb8().into(),
    };
    if let Some(icc) = &look.icc {
        to_srgb(&mut small, icc)?;
    }
    if let Some(o) = image::metadata::Orientation::from_exif(look.orientation) {
        small.apply_orientation(o);
    }
    let mut out = Cursor::new(Vec::new());
    small.write_to(&mut out, ImageFormat::Png)?;
    Ok(out.into_inner())
}

fn still(mut decoder: impl ImageDecoder) -> Result<(DynamicImage, Look), DecodeError> {
    let look = look_of(&mut decoder)?;
    Ok((DynamicImage::from_decoder(decoder)?, look))
}

fn jxl(file: impl Read + Seek) -> Result<(DynamicImage, Look), DecodeError> {
    let (image, icc) = render_jxl(file)?;
    Ok((image, Look { orientation: 1, icc }))
}

/// 読めない ICC は、ないものとして扱う（Dolphin と同じ）。RGB でもグレーでもない画像は、正しい色が分からないので断る。
fn to_srgb(image: &mut DynamicImage, icc: &[u8]) -> Result<(), DecodeError> {
    let Ok(from) = ColorProfile::new_from_slice(icc) else {
        return Ok(());
    };
    match from.color_space {
        DataColorSpace::Rgb => {}
        DataColorSpace::Gray => return Ok(()),
        _ => return Err(DecodeError::Broken("RGB ではない色の画像です".into())),
    }
    let (layout, data): (_, &mut [u8]) = match image {
        DynamicImage::ImageRgba8(i) => (Layout::Rgba, i),
        DynamicImage::ImageRgb8(i) => (Layout::Rgb, i),
        _ => return Ok(()),
    };
    let broken = |e: moxcms::CmsError| DecodeError::Broken(format!("色を変換できません: {e}"));
    let to = ColorProfile::new_srgb();
    let change = from
        .create_transform_8bit(layout, &to, layout, TransformOptions::default())
        .map_err(broken)?;
    let source = data.to_vec();
    change.transform(&source, data).map_err(broken)
}

#[cfg(test)]
mod tests {
    use image::codecs::png::PngEncoder;
    use image::{ImageEncoder, Rgb, RgbImage, Rgba, RgbaImage};

    use super::*;

    fn made(path: &Path, size: u32) -> DynamicImage {
        image::load_from_memory(&thumbnail(path, size).unwrap()).unwrap()
    }

    #[test]
    fn 縮めるが拡大はしない() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        RgbImage::from_pixel(900, 600, Rgb([200, 10, 20])).save(&path).unwrap();
        let t = made(&path, 256).into_rgb8();
        assert_eq!(t.dimensions(), (256, 171));
        assert_eq!(t.get_pixel(128, 80).0, [200, 10, 20]);
        RgbaImage::from_pixel(60, 40, Rgba([1, 2, 3, 90])).save(&path).unwrap();
        let t = made(&path, 256).into_rgba8();
        assert_eq!((t.dimensions(), t.get_pixel(5, 5).0), ((60, 40), [1, 2, 3, 90]));
    }

    #[test]
    fn 色を直す() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        // 赤と緑を入れ替えた色の情報
        let mut p = ColorProfile::new_srgb();
        std::mem::swap(&mut p.red_colorant, &mut p.green_colorant);
        let mut e = PngEncoder::new(File::create(&path).unwrap());
        e.set_icc_profile(p.encode().unwrap()).unwrap();
        let pixels = [40, 200, 90].repeat(100 * 50);
        e.write_image(&pixels, 100, 50, image::ExtendedColorType::Rgb8).unwrap();
        assert!(look(&path).unwrap().icc.is_some());
        let t = made(&path, 64).into_rgb8();
        let c = t.get_pixel(30, 10).0;
        assert!(c.iter().zip([200, 40, 90]).all(|(a, b)| a.abs_diff(b) <= 2), "{c:?}");
    }

    #[test]
    fn 壊れた画像はエラーにする() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        std::fs::write(&path, b"\x89PNG\r\n\x1a\nxx").unwrap();
        assert!(thumbnail(&path, 256).is_err() && look(&path).is_err());
    }
}
