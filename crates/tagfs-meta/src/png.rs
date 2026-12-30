use flate2::read::ZlibDecoder;

use crate::source::Source;
use crate::{Container, Layout, MetaError, Part, Result, XmpKind, read_limited};

pub(crate) const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const XMP_KEYWORD: &[u8] = b"XML:com.adobe.xmp\0";

pub(crate) struct Png;

impl Container for Png {
    fn parse(&self, src: &mut Source<'_>) -> Result<Layout> {
        let mut at = SIGNATURE.len() as u64;
        let mut size = None;
        // 本体は IHDR・PLTE・tRNS・IDAT。IDAT の分割の仕方に左右されないよう、区切りは種類の変わり目だけに入れる
        let mut head = Vec::new();
        let mut data = vec![Part::Bytes(b"IDAT".to_vec())];
        let mut animated = false;
        let mut xmp = Vec::new();
        let mut xmp_kind = XmpKind::None;
        // XMP がなければ IHDR の直後に入れる
        let mut xmp_at = 0..0;
        let mut texts = Vec::new();
        let mut exif = 0;
        loop {
            let header: [u8; 8] = src.array(at)?;
            let len = u64::from(u32::from_be_bytes([header[0], header[1], header[2], header[3]]));
            let kind = &header[4..8];
            let body = at + 8;
            let next = body + len + 4;
            if next > src.len() {
                return Err(MetaError::Broken("PNGのチャンクが途中で切れています"));
            }
            if size.is_none() && kind != b"IHDR" {
                return Err(MetaError::Broken("PNGの先頭がIHDRではありません"));
            }
            if matches!(kind, b"tEXt" | b"zTXt" | b"iTXt") {
                // キーワードは79バイトまでで、NUL で終わる
                let head = src.vec(body, len.min(80))?;
                let key = head.split(|b| *b == 0).next().unwrap_or_default();
                if key != &XMP_KEYWORD[..XMP_KEYWORD.len() - 1] {
                    texts.push((key.to_vec(), at..next));
                }
            }
            match kind {
                b"IHDR" => {
                    if len != 13 || size.is_some() {
                        return Err(MetaError::Broken("PNGのIHDRが不正です"));
                    }
                    size = Some((src.u32(body)?, src.u32(body + 4)?));
                    head.push(Part::Bytes(b"IHDR".to_vec()));
                    head.push(Part::Range { offset: body, len });
                    xmp_at = next..next;
                }
                // tRNS は透明色。これだけが違う画像を同じとみなさないよう、本体に含める
                b"PLTE" | b"tRNS" => {
                    let mut mark = kind.to_vec();
                    mark.extend_from_slice(&len.to_be_bytes());
                    head.push(Part::Bytes(mark));
                    head.push(Part::Range { offset: body, len });
                }
                b"IDAT" => data.push(Part::Range { offset: body, len }),
                b"acTL" => animated = true,
                b"eXIf" => exif += len,
                b"iTXt" if len > XMP_KEYWORD.len() as u64 => {
                    let mut key = [0; XMP_KEYWORD.len()];
                    src.read_at(body, &mut key)?;
                    if key == XMP_KEYWORD {
                        let (packet, compressed) = itxt_text(&src.vec(body, len)?)?;
                        xmp_kind = match (xmp.is_empty(), compressed) {
                            (false, _) => XmpKind::Multiple,
                            (true, true) => XmpKind::Compressed,
                            (true, false) => XmpKind::Plain,
                        };
                        if xmp.is_empty() {
                            xmp.push(packet);
                            xmp_at = at..next;
                        }
                    }
                }
                b"IEND" => break,
                _ => {}
            }
            at = next;
        }
        let (width, height) = size.ok_or(MetaError::Broken("PNGのIHDRがありません"))?;
        if data.len() == 1 {
            return Err(MetaError::Broken("PNGのIDATがありません"));
        }
        head.append(&mut data);
        Ok(Layout {
            width,
            height,
            body: head,
            comparable: !animated,
            complete: true,
            texts,
            exif,
            xmp,
            xmp_kind,
            xmp_at,
        })
    }

    fn wrap(&self, packet: &[u8]) -> Result<Vec<u8>> {
        // 圧縮なし、言語と訳は空
        chunk(b"iTXt", &[XMP_KEYWORD, &[0; 4], packet].concat())
    }
}

/// `iTXt` の本文と、圧縮されていたかを返す。
fn itxt_text(chunk: &[u8]) -> Result<(Vec<u8>, bool)> {
    let broken = MetaError::Broken("PNGのiTXtが不正です");
    let rest = &chunk[XMP_KEYWORD.len()..];
    let [flag, _method, rest @ ..] = rest else {
        return Err(broken);
    };
    // 言語とキーワードの訳を読み飛ばす
    let mut fields = rest.splitn(3, |b| *b == 0);
    let (Some(_), Some(_), Some(text)) = (fields.next(), fields.next(), fields.next()) else {
        return Err(broken);
    };
    match flag {
        0 => Ok((text.to_vec(), false)),
        _ => Ok((read_limited(ZlibDecoder::new(text))?, true)),
    }
}

fn chunk(kind: &[u8; 4], data: &[u8]) -> Result<Vec<u8>> {
    let len = i32::try_from(data.len()).map_err(|_| MetaError::Unsupported("XMPが大きすぎます"))?;
    let mut out = len.to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = flate2::Crc::new();
    crc.update(&out[4..]);
    out.extend_from_slice(&crc.sum().to_be_bytes());
    Ok(out)
}
