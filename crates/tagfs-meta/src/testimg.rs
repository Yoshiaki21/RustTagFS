//! テスト画像の生成。著作物をリポジトリに入れないため、その場で作る。

use std::io::Write;

use flate2::Compression;
use flate2::write::ZlibEncoder;

/// 種から決まる、でたらめなバイト列。
pub fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        out.extend_from_slice(&s.to_le_bytes());
    }
    out.truncate(len);
    out
}

/// タグ・印を持つ XMP。`extra` は `rdf:Description` の中にそのまま入る。
pub fn xmp(subjects: &[&str], managed: bool, extra: &str) -> Vec<u8> {
    let escape = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;");
    let items: String = subjects
        .iter()
        .map(|s| format!("<rdf:li>{}</rdf:li>", escape(s)))
        .collect();
    let subject = if subjects.is_empty() {
        String::new()
    } else {
        format!("<dc:subject><rdf:Bag>{items}</rdf:Bag></dc:subject>")
    };
    let mark = if managed {
        "<rusttagfs:Managed>1</rusttagfs:Managed>\
         <rusttagfs:ImageDate>2026-01-02T03:04:05.123456789Z</rusttagfs:ImageDate>"
    } else {
        ""
    };
    format!(
        "<?xpacket begin='\u{feff}' id='W5M0MpCehiHzreSzNTczkc9d'?><x:xmpmeta xmlns:x='adobe:ns:meta/'>\
         <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'><rdf:Description rdf:about='' \
         xmlns:dc='http://purl.org/dc/elements/1.1/' xmlns:rusttagfs='{}'>{subject}{mark}{extra}\
         </rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end='w'?>",
        crate::NAMESPACE
    )
    .into_bytes()
}

pub fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = flate2::Crc::new();
    crc.update(&out[4..]);
    out.extend_from_slice(&crc.sum().to_be_bytes());
    out
}

/// 展開できる RGB の PNG。`idat` は IDAT の分割の大きさ、`before` は IDAT の前に置くチャンク。
pub fn png(width: u32, height: u32, seed: u64, idat: usize, before: &[Vec<u8>]) -> Vec<u8> {
    let row = width as usize * 3;
    let pixels = noise(seed, row * height as usize);
    let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
    for line in pixels.chunks(row) {
        z.write_all(&[0])
            .and_then(|()| z.write_all(line))
            .expect("メモリへの書き込みは失敗しない");
    }
    let data = z.finish().expect("メモリへの書き込みは失敗しない");
    let mut ihdr = width.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = crate::png::SIGNATURE.to_vec();
    out.extend(png_chunk(b"IHDR", &ihdr));
    before.iter().for_each(|c| out.extend_from_slice(c));
    data.chunks(idat).for_each(|c| out.extend(png_chunk(b"IDAT", c)));
    out.extend(png_chunk(b"IEND", b""));
    out
}

/// XMP を入れた `iTXt`。
pub fn png_xmp(packet: &[u8], compressed: bool) -> Vec<u8> {
    let mut data = b"XML:com.adobe.xmp\0".to_vec();
    data.extend_from_slice(&[u8::from(compressed), 0, 0, 0]);
    if compressed {
        let mut z = ZlibEncoder::new(data, Compression::fast());
        z.write_all(packet).expect("メモリへの書き込みは失敗しない");
        data = z.finish().expect("メモリへの書き込みは失敗しない");
    } else {
        data.extend_from_slice(packet);
    }
    png_chunk(b"iTXt", &data)
}

pub fn jpeg_segment(marker: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, marker];
    out.extend_from_slice(&(data.len() as u16 + 2).to_be_bytes());
    out.extend_from_slice(data);
    out
}

pub fn jpeg_xmp(packet: &[u8]) -> Vec<u8> {
    jpeg_segment(0xE1, &[b"http://ns.adobe.com/xap/1.0/\0", packet].concat())
}

/// 構造だけが正しい JPEG（画素は展開できない）。`before` は SOI の直後に置く区画。
pub fn jpeg(width: u16, height: u16, seed: u64, len: usize, before: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    before.iter().for_each(|s| out.extend_from_slice(s));
    out.extend(jpeg_segment(0xDB, &[1; 65]));
    let mut sof = vec![8];
    sof.extend_from_slice(&height.to_be_bytes());
    sof.extend_from_slice(&width.to_be_bytes());
    sof.extend_from_slice(&[1, 1, 0x11, 0]);
    out.extend(jpeg_segment(0xC0, &sof));
    out.extend(jpeg_segment(0xDA, &[1, 1, 0, 0, 63, 0]));
    out.extend(noise(seed, len).into_iter().map(|b| b & 0x7F));
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

pub fn jxl_box(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32 + 8).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out
}

/// 大きさのヘッダーだけが正しい JXL のコードストリーム（64×40）。
pub fn jxl_codestream(seed: u64, len: usize) -> Vec<u8> {
    // div8=1、高さ 40=(4+1)*8、比率0、幅 64=(7+1)*8 を下位ビットから詰める
    let bits: u16 = 1 | 4 << 1 | 7 << 9;
    let mut out = vec![0xFF, 0x0A];
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend(noise(seed, len));
    out
}

/// 箱を並べた JXL。
pub fn jxl_container(boxes: &[Vec<u8>]) -> Vec<u8> {
    let mut out = crate::jxl::SIGNATURE.to_vec();
    out.extend(jxl_box(b"ftyp", b"jxl \0\0\0\0jxl "));
    boxes.iter().for_each(|b| out.extend_from_slice(b));
    out
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use super::*;
    use crate::*;

    fn save(data: &[u8]) -> tempfile::NamedTempFile {
        let f = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(f.path(), data).unwrap();
        f
    }

    fn meta(data: &[u8]) -> Result<Metadata> {
        read_metadata(save(data).path())
    }

    fn hash(data: &[u8]) -> [u8; 32] {
        body_hash(save(data).path()).unwrap().unwrap()
    }

    const TAGS: [&str; 3] = ["風景", "海 & 空", "🌊"];

    fn check(data: &[u8], format: Format, size: (u32, u32), kind: XmpKind) {
        let m = meta(data).unwrap();
        assert_eq!(
            (m.info.format, (m.info.width, m.info.height), m.xmp_kind),
            (format, size, kind)
        );
        assert_eq!(m.subjects, TAGS);
        assert!(m.managed);
        assert_eq!(m.image_date, Some(1_767_323_045_123_456_789));
    }

    #[test]
    fn PNGのタグと大きさを読む() {
        let x = xmp(&TAGS, true, "");
        check(
            &png(30, 20, 1, 100, &[png_xmp(&x, false)]),
            Format::Png,
            (30, 20),
            XmpKind::Plain,
        );
        check(
            &png(30, 20, 1, 100, &[png_xmp(&x, true)]),
            Format::Png,
            (30, 20),
            XmpKind::Compressed,
        );
        let two = [png_xmp(&x, false), png_xmp(&x, false)];
        check(&png(30, 20, 1, 100, &two), Format::Png, (30, 20), XmpKind::Multiple);
    }

    #[test]
    fn PNGの本体はIDATの分割とメタデータに左右されない() {
        // 1つの IDAT が 256KB を超える
        let whole = png(400, 300, 1, usize::MAX, &[]);
        assert!(whole.len() > 256 * 1024);
        let text = png_chunk(b"tEXt", b"parameters\0prompt");
        let split = png(400, 300, 1, 8192, &[png_xmp(&xmp(&TAGS, true, ""), false), text]);
        assert_eq!(hash(&whole), hash(&split));
        assert_eq!(meta(&whole).unwrap().info, meta(&split).unwrap().info);
        assert_ne!(hash(&whole), hash(&png(400, 300, 2, usize::MAX, &[])));
    }

    #[test]
    fn 透明色だけが違うPNGは別の画像とみなす() {
        let with = |c: &[u8]| png(30, 20, 1, 100, &[png_chunk(b"tRNS", c)]);
        let hashes = [
            hash(&with(&[0; 6])),
            hash(&with(&[0, 1, 0, 1, 0, 1])),
            hash(&png(30, 20, 1, 100, &[])),
        ];
        assert!(hashes[0] != hashes[1] && hashes[0] != hashes[2] && hashes[1] != hashes[2]);
    }

    #[test]
    fn アニメーションPNGは本体だけで比べない() {
        let f = save(&png(8, 8, 1, 100, &[png_chunk(b"acTL", &[0; 8])]));
        assert_eq!(body_hash(f.path()).unwrap(), None);
    }

    #[test]
    fn JPEGのタグと大きさを読む() {
        let x = xmp(&TAGS, true, "");
        check(
            &jpeg(640, 480, 1, 5000, &[jpeg_xmp(&x)]),
            Format::Jpeg,
            (640, 480),
            XmpKind::Plain,
        );
        // 拡張XMPだけに入っている場合。区画の順番は入れ替わりうる
        let ext = |from: usize, to: usize| {
            let mut d = b"http://ns.adobe.com/xmp/extension/\0".to_vec();
            d.extend_from_slice(&[b'A'; 32]);
            d.extend_from_slice(&(x.len() as u32).to_be_bytes());
            d.extend_from_slice(&(from as u32).to_be_bytes());
            d.extend_from_slice(&x[from..to]);
            jpeg_segment(0xE1, &d)
        };
        let parts = [jpeg_xmp(&xmp(&[], false, "")), ext(50, x.len()), ext(0, 50)];
        check(
            &jpeg(640, 480, 1, 5000, &parts),
            Format::Jpeg,
            (640, 480),
            XmpKind::Extended,
        );
    }

    #[test]
    fn JPEGの本体はAPPとコメントに左右されない() {
        let a = jpeg(640, 480, 1, 5000, &[]);
        let b = jpeg(
            640,
            480,
            1,
            5000,
            &[jpeg_xmp(&xmp(&TAGS, true, "")), jpeg_segment(0xFE, b"comment")],
        );
        assert_eq!(hash(&a), hash(&b));
        assert_eq!(meta(&a).unwrap().info, meta(&b).unwrap().info);
        assert_ne!(hash(&a), hash(&jpeg(640, 480, 2, 5000, &[])));
        // EOI の後ろにデータがあっても読める
        assert!(meta(&[&a[..], b"extra"].concat()).is_ok());
    }

    #[test]
    fn JXLは入れ物が違っても本体が同じ() {
        let code = jxl_codestream(1, 3000);
        let x = xmp(&TAGS, true, "");
        let part = |n: u32, d: &[u8]| jxl_box(b"jxlp", &[&n.to_be_bytes()[..], d].concat());
        let one = jxl_container(&[jxl_box(b"jxlc", &code), jxl_box(b"xml ", &x)]);
        // ヘッダーの途中で分かれていても読める
        let many = jxl_container(&[
            jxl_box(b"xml ", &x),
            part(0, &code[..3]),
            part(1, &code[3..500]),
            part(0x8000_0002, &code[500..]),
        ]);
        check(&one, Format::Jxl, (64, 40), XmpKind::Plain);
        check(&many, Format::Jxl, (64, 40), XmpKind::Plain);
        assert_eq!(hash(&code), hash(&one));
        assert_eq!(hash(&code), hash(&many));
        assert_eq!(meta(&code).unwrap().info, meta(&many).unwrap().info);
        let swapped = jxl_container(&[part(1, &code[3..]), part(0, &code[..3])]);
        assert!(meta(&swapped).is_err());
    }

    #[test]
    fn 途中で切れた画像はエラーになる() {
        let x = xmp(&TAGS, true, "");
        let p = png(30, 20, 1, 100, &[png_xmp(&x, false)]);
        let c = jxl_container(&[jxl_box(b"jxlc", &jxl_codestream(1, 300))]);
        for n in 0..p.len() {
            assert!(meta(&p[..n]).is_err(), "PNG {n}");
        }
        for n in 0..c.len() {
            // 箱の境目で切れても、本体の箱がなければ失敗する
            assert!(meta(&c[..n]).is_err(), "JXL {n}");
        }
        let j = jpeg(64, 64, 1, 100, &[]);
        let sos = j.len() - 112;
        for n in 0..sos {
            assert!(meta(&j[..n]).is_err(), "JPEG {n}");
        }
    }

    #[test]
    fn 壊れたXMPでも画像情報は読める() {
        let m = meta(&png(8, 8, 1, 100, &[png_xmp(b"<x:xmpmeta><broken", false)])).unwrap();
        assert_eq!((m.xmp_kind, m.info.width, m.subjects.len()), (XmpKind::Broken, 8, 0));
    }
}
