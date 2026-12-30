use crate::source::Source;
use crate::{Container, Layout, MetaError, Part, Result, XmpKind, read_limited};

/// コンテナの先頭にある箱
pub(crate) const SIGNATURE: &[u8; 12] = b"\0\0\0\x0cJXL \r\n\x87\n";

pub(crate) struct Jxl;

impl Container for Jxl {
    fn parse(&self, src: &mut Source<'_>) -> Result<Layout> {
        let mut body = Vec::new();
        let mut xmp = Vec::new();
        let mut kinds = Vec::new();
        if src.array::<2>(0)? == [0xFF, 0x0A] {
            body.push((0, src.len()));
        } else {
            let mut at = 0;
            let mut next_part = 0;
            while at < src.len() {
                let size = src.u32(at)?;
                let kind: [u8; 4] = src.array(at + 4)?;
                let (head, size) = match size {
                    0 => (8, src.len() - at),
                    1 => (16, u64::from_be_bytes(src.array(at + 8)?)),
                    n => (8, u64::from(n)),
                };
                let end = at.checked_add(size).filter(|e| size >= head && *e <= src.len());
                let Some(end) = end else {
                    return Err(MetaError::Broken("JXLの箱が途中で切れています"));
                };
                let (data, len) = (at + head, size - head);
                match &kind {
                    b"jxlc" => body.push((data, len)),
                    b"jxlp" => {
                        // 先頭4バイトは番号。最上位ビットは最後の印
                        if len < 4 || src.u32(data)? & 0x7FFF_FFFF != next_part {
                            return Err(MetaError::Broken("JXLのjxlpの順番が不正です"));
                        }
                        next_part += 1;
                        body.push((data + 4, len - 4));
                    }
                    b"xml " => {
                        xmp.push(src.vec(data, len)?);
                        kinds.push(XmpKind::Plain);
                    }
                    b"brob" if len > 4 && src.array::<4>(data)? == *b"xml " => {
                        let packed = src.vec(data + 4, len - 4)?;
                        xmp.push(read_limited(brotli_decompressor::Decompressor::new(&packed[..], 4096))?);
                        kinds.push(XmpKind::Compressed);
                    }
                    _ => {}
                }
                at = end;
            }
        }
        let (width, height) = dimensions(&head(src, &body)?)?;
        let xmp_kind = match kinds[..] {
            [] => XmpKind::None,
            [k] => k,
            _ => XmpKind::Multiple,
        };
        xmp.truncate(1);
        let body = body
            .into_iter()
            .map(|(offset, len)| Part::Range { offset, len })
            .collect();
        Ok(Layout {
            width,
            height,
            body,
            comparable: true,
            xmp,
            xmp_kind,
        })
    }
}

/// コードストリームの先頭を、分割をまたいで読む。
fn head(src: &mut Source<'_>, body: &[(u64, u64)]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for (offset, len) in body {
        let n = (16 - out.len() as u64).min(*len);
        out.extend(src.vec(*offset, n)?);
        if out.len() == 16 {
            break;
        }
    }
    Ok(out)
}

/// 下位ビットから順に読む。
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn take(&mut self, n: usize) -> Result<u32> {
        let mut v = 0;
        for i in 0..n {
            let byte = self
                .data
                .get(self.at / 8)
                .ok_or(MetaError::Broken("JXLのヘッダーが途中で切れています"))?;
            v |= u32::from(byte >> (self.at % 8) & 1) << i;
            self.at += 1;
        }
        Ok(v)
    }

    fn size(&mut self, small: bool) -> Result<u32> {
        if small {
            return Ok((self.take(5)? + 1) * 8);
        }
        let bits = [9, 13, 18, 30][self.take(2)? as usize];
        Ok(self.take(bits)? + 1)
    }
}

/// コードストリームの SizeHeader から幅と高さを読む。
fn dimensions(head: &[u8]) -> Result<(u32, u32)> {
    let data = head
        .strip_prefix(&[0xFF, 0x0A])
        .ok_or(MetaError::Broken("JXLのコードストリームがありません"))?;
    let mut bits = Bits { data, at: 0 };
    let small = bits.take(1)? == 1;
    let height = bits.size(small)?;
    let (num, den) = match bits.take(3)? {
        0 => return Ok((bits.size(small)?, height)),
        1 => (1, 1),
        2 => (12, 10),
        3 => (4, 3),
        4 => (3, 2),
        5 => (16, 9),
        6 => (5, 4),
        _ => (2, 1),
    };
    let width = u64::from(height) * num / den;
    Ok((
        u32::try_from(width).map_err(|_| MetaError::Broken("JXLの幅が大きすぎます"))?,
        height,
    ))
}
