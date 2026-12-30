use std::collections::BTreeMap;

use crate::source::Source;
use crate::{Container, Layout, MetaError, Part, Result, XmpKind};

const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXTENDED: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";

pub(crate) struct Jpeg;

impl Container for Jpeg {
    fn parse(&self, src: &mut Source<'_>) -> Result<Layout> {
        let mut at = 2;
        let mut size = None;
        let mut body = Vec::new();
        let mut packets: Vec<Vec<u8>> = Vec::new();
        let mut extended = BTreeMap::new();
        // XMP がなければ、先頭に並ぶ JFIF と Exif の後ろに入れる
        let mut xmp_at = 2..2;
        let mut leading = true;
        let mut exif = 0;
        loop {
            let [ff, marker] = src.array(at)?;
            if ff != 0xFF {
                return Err(MetaError::Broken("JPEGの区切りが見つかりません"));
            }
            match marker {
                // 詰め物
                0xFF => {
                    at += 1;
                    continue;
                }
                // 長さを持たない区切り
                0x01 | 0xD0..=0xD7 => {
                    at += 2;
                    continue;
                }
                0xD8 | 0xD9 => return Err(MetaError::Broken("JPEGの本体がありません")),
                // SOS 以降はファイルの最後まで本体とみなす（EOI の後ろの余分なデータも含む）
                0xDA => {
                    body.push(Part::Range {
                        offset: at,
                        len: src.len() - at,
                    });
                    break;
                }
                _ => {}
            }
            let len = u64::from(u16::from_be_bytes(src.array(at + 2)?));
            let next = at + 2 + len;
            if len < 2 || next > src.len() {
                return Err(MetaError::Broken("JPEGの区画が途中で切れています"));
            }
            let (data, data_len) = (at + 4, len - 2);
            match marker {
                0xE1 if data_len > 5 => {
                    let segment = src.vec(data, data_len)?;
                    if segment.starts_with(b"Exif\0") {
                        exif += data_len;
                    }
                    if leading && segment.starts_with(b"Exif\0") {
                        xmp_at = next..next;
                    } else {
                        leading = false;
                    }
                    if let Some(p) = segment.strip_prefix(XMP) {
                        if packets.is_empty() {
                            xmp_at = at..next;
                        }
                        packets.push(p.to_vec());
                    } else if let Some(p) = segment.strip_prefix(EXTENDED) {
                        // GUID 32バイト、全体の長さ4バイト、この区画の位置4バイト
                        if let Some((head, chunk)) = p.split_at_checked(40) {
                            let offset = u32::from_be_bytes([head[36], head[37], head[38], head[39]]);
                            extended.insert(offset, chunk.to_vec());
                        }
                    }
                }
                0xE0 if leading => xmp_at = next..next,
                0xE0..=0xEF | 0xFE => leading = false,
                _ => {
                    leading = false;
                    if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
                        let [_, h1, h0, w1, w0] = src.array(data)?;
                        size = Some((
                            u32::from(u16::from_be_bytes([w1, w0])),
                            u32::from(u16::from_be_bytes([h1, h0])),
                        ));
                    }
                    body.push(Part::Range {
                        offset: at,
                        len: next - at,
                    });
                }
            }
            at = next;
        }
        let (width, height) = size.ok_or(MetaError::Broken("JPEGの大きさが分かりません"))?;
        let xmp_kind = match (packets.len(), extended.is_empty()) {
            (0, true) => XmpKind::None,
            (_, false) => XmpKind::Extended,
            (1, true) => XmpKind::Plain,
            _ => XmpKind::Multiple,
        };
        packets.truncate(1);
        if !extended.is_empty() {
            packets.push(extended.into_values().flatten().collect());
        }
        Ok(Layout {
            width,
            height,
            body,
            comparable: true,
            // EOI があるかは、取り込むときだけ `check` で調べる
            complete: true,
            texts: Vec::new(),
            exif,
            xmp: packets,
            xmp_kind,
            xmp_at,
        })
    }

    fn wrap(&self, packet: &[u8]) -> Result<Vec<u8>> {
        let len = u16::try_from(2 + XMP.len() + packet.len())
            .map_err(|_| MetaError::Unsupported("JPEGの1区画に収まらないXMP"))?;
        Ok([&[0xFF, 0xE1], &len.to_be_bytes()[..], XMP, packet].concat())
    }
}
