//! タグの読み書きと画像本体のハッシュ。OSに依存しない。
//!
//! 画像を展開せず、入れ物の構造だけを調べる。本体のデータは読み飛ばすので、大きな画像でも速い。

mod exiftool;
mod jpeg;
mod jxl;
mod png;
mod source;
mod write;
mod xmp;

#[cfg(windows)]
pub use write::set_readonly;
pub use write::{TEMP_PREFIX, TagUpdate, Writer, Written, carry_texts, is_busy, patiently, rename, replace};
pub use xmp::NAMESPACE;

#[cfg(any(test, feature = "testimg"))]
pub mod testimg;

use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::Path;

use source::Source;

/// 画像の形式。拡張子ではなく中身で決める。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    Png,
    Jpeg,
    Jxl,
}

impl Format {
    /// 拡張子から決まる形式。対象外なら `None`。
    pub fn from_extension(name: &str) -> Option<Self> {
        let (stem, ext) = name.rsplit_once('.')?;
        if stem.is_empty() {
            return None;
        }
        match ext.to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "jxl" => Some(Self::Jxl),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Jxl => "jxl",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        [Self::Png, Self::Jpeg, Self::Jxl].into_iter().find(|f| f.as_str() == s)
    }

    fn container(self) -> &'static dyn Container {
        match self {
            Self::Png => &png::Png,
            Self::Jpeg => &jpeg::Jpeg,
            Self::Jxl => &jxl::Jxl,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MetaError {
    #[error("読み込めません: {0}")]
    Io(#[from] io::Error),
    #[error("対応していない形式です")]
    UnknownFormat,
    #[error("画像の構造が壊れています: {0}")]
    Broken(&'static str),
    /// 直接は書けない構造。ExifTool へ回す
    #[error("直接書き込めない構造です: {0}")]
    Unsupported(&'static str),
    #[error("ExifTool で書き込めません: {0}")]
    ExifTool(String),
    #[error("書き込んだ結果が目標と一致しません")]
    Verify,
}

pub type Result<T> = std::result::Result<T, MetaError>;

/// 重複の候補を絞るための情報。この4つが一致した画像だけ、本体のハッシュを比べる。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageInfo {
    pub format: Format,
    pub width: u32,
    pub height: u32,
    /// 画像本体のバイト数
    pub body_len: u64,
}

/// XMP の入れ方。`Extended`・`Multiple`・`Broken` は、直接書き換えずに ExifTool へ回す。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum XmpKind {
    #[default]
    None,
    Plain,
    /// 圧縮された XMP（JXL の `brob`、圧縮された `iTXt`）
    Compressed,
    /// JPEG の拡張 XMP
    Extended,
    /// XMP が2つ以上ある
    Multiple,
    /// XMP として解析できない
    Broken,
}

/// 画像1枚から読み取ったもの。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub info: ImageInfo,
    /// `dc:subject` の値。加工せず、入っていた順に並べる
    pub subjects: Vec<String>,
    /// `rusttagfs:Names` の値（`<タグ>/<名前>`）。加工せず、入っていた順に並べる
    pub names: Vec<String>,
    /// `rusttagfs:Managed` があるか
    pub managed: bool,
    /// `rusttagfs:ImageDate`。1970年からのナノ秒
    pub image_date: Option<i64>,
    /// XMP 全体（控え用）
    pub xmp: Option<Vec<u8>>,
    pub xmp_kind: XmpKind,
}

/// 画像本体や、書き換えた後のファイルを作る部品。
enum Part {
    /// ファイルにないバイト列。本体では区切りとして混ぜ、大きさには数えない
    Bytes(Vec<u8>),
    /// ファイル内の範囲
    Range { offset: u64, len: u64 },
}

/// 入れ物の構造を調べた結果。
struct Layout {
    width: u32,
    height: u32,
    body: Vec<Part>,
    /// 本体の比較だけでは同じ画像と言えない場合は偽（アニメーションPNGなど）
    comparable: bool,
    /// 本体の終わりまでそろっているか
    complete: bool,
    /// PNG のテキスト（XMP を除く）のキーワードと範囲
    texts: Vec<(Vec<u8>, std::ops::Range<u64>)>,
    /// Exif の大きさ
    exif: u64,
    /// XMP の本文。JPEG の拡張 XMP があれば2つ目に入る
    xmp: Vec<Vec<u8>>,
    xmp_kind: XmpKind,
    /// 今の XMP が占める範囲（入れ物の見出しを含む）。XMP がなければ、入れるべき位置の空の範囲
    xmp_at: std::ops::Range<u64>,
}

/// 形式ごとの処理。
trait Container: Sync {
    fn parse(&self, src: &mut Source<'_>) -> Result<Layout>;

    /// XMP を、この形式の入れ物に包む。
    fn wrap(&self, packet: &[u8]) -> Result<Vec<u8>>;

    /// XMP を差し替えたファイルの部品を返す。ほかの部分は1バイトも変えない。
    fn replace(&self, layout: &Layout, len: u64, packet: &[u8]) -> Result<Vec<Part>> {
        splice(self, layout, len, packet)
    }
}

/// XMP の範囲だけを差し替える。
fn splice(c: &(impl Container + ?Sized), layout: &Layout, len: u64, packet: &[u8]) -> Result<Vec<Part>> {
    let at = &layout.xmp_at;
    Ok(vec![
        Part::Range {
            offset: 0,
            len: at.start,
        },
        Part::Bytes(c.wrap(packet)?),
        Part::Range {
            offset: at.end,
            len: len - at.end,
        },
    ])
}

trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

fn detect(src: &mut Source<'_>) -> Result<Format> {
    let mut head = [0; 12];
    let n = src.len().min(12) as usize;
    src.read_at(0, &mut head[..n])?;
    let head = &head[..n];
    if head.starts_with(png::SIGNATURE) {
        Ok(Format::Png)
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Ok(Format::Jpeg)
    } else if head.starts_with(&[0xFF, 0x0A]) || head == jxl::SIGNATURE {
        Ok(Format::Jxl)
    } else {
        Err(MetaError::UnknownFormat)
    }
}

fn layout(src: &mut Source<'_>) -> Result<(Format, Layout)> {
    let format = detect(src)?;
    Ok((format, format.container().parse(src)?))
}

/// タグ・印・画像情報を読む。画像本体の中身は読まない。
pub fn read_metadata(path: &Path) -> Result<Metadata> {
    let mut file = File::open(path)?;
    let (format, l) = layout(&mut Source::new(&mut file)?)?;
    Ok(metadata(format, &l))
}

/// 途中で切れていないかも調べて読む。外から受け取った画像の検査用。
pub fn check(path: &Path) -> Result<Metadata> {
    let mut file = File::open(path)?;
    let mut src = Source::new(&mut file)?;
    let (format, l) = layout(&mut src)?;
    if !l.complete {
        return Err(MetaError::Broken("画像の本体が途中で切れています"));
    }
    if let (Format::Jpeg, Some(Part::Range { offset, len })) = (format, l.body.last())
        && !has_eoi(&mut src, *offset, *len)?
    {
        return Err(MetaError::Broken("JPEGの終わり（EOI）がありません"));
    }
    Ok(metadata(format, &l))
}

/// SOS 以降に EOI があるか。後ろに余分なデータがあってもよいので、終わりから順に探す。
fn has_eoi(src: &mut Source<'_>, start: u64, len: u64) -> Result<bool> {
    const STEP: u64 = 64 * 1024;
    let mut end = start + len;
    while end > start {
        let from = end.saturating_sub(STEP).max(start);
        if src.vec(from, end - from)?.windows(2).any(|w| w == [0xFF, 0xD9]) {
            return Ok(true);
        }
        // 境目をまたぐ場合のため、1バイト重ねる
        end = if from == start { start } else { from + 1 };
    }
    Ok(false)
}

fn metadata(format: Format, l: &Layout) -> Metadata {
    let body_len = l
        .body
        .iter()
        .map(|p| if let Part::Range { len, .. } = p { *len } else { 0 })
        .sum();
    let info = ImageInfo {
        format,
        width: l.width,
        height: l.height,
        body_len,
    };
    let mut meta = Metadata {
        info,
        subjects: Vec::new(),
        names: Vec::new(),
        managed: false,
        image_date: None,
        xmp: None,
        xmp_kind: l.xmp_kind,
    };
    for packet in &l.xmp {
        match xmp::parse(packet) {
            Ok(x) => {
                if meta.subjects.is_empty() {
                    meta.subjects = x.subjects;
                }
                if meta.names.is_empty() {
                    meta.names = x.names;
                }
                meta.managed |= x.managed;
                meta.image_date = meta.image_date.or(x.image_date);
            }
            Err(()) => meta.xmp_kind = XmpKind::Broken,
        }
    }
    meta.xmp = l.xmp.first().cloned();
    meta
}

/// 画像本体のハッシュ。タグなどのメタデータが違っても、本体が同じなら同じ値になる。
///
/// 本体だけでは同じ画像と言い切れないものは `None` を返す。呼び出し側は「重複なし」として扱う。
pub fn body_hash(path: &Path) -> Result<Option<[u8; 32]>> {
    let mut file = File::open(path)?;
    let mut src = Source::new(&mut file)?;
    let (format, l) = layout(&mut src)?;
    if !l.comparable {
        return Ok(None);
    }
    hash_parts(&mut src, format, l.body).map(Some)
}

/// XMP を除いたファイル全体のハッシュ。本体だけでは比べられない画像を、写した後に確かめるためのもの。
pub fn outside_xmp_hash(path: &Path) -> Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut src = Source::new(&mut file)?;
    let (format, l) = layout(&mut src)?;
    let range = |offset, end| Part::Range {
        offset,
        len: end - offset,
    };
    let parts = vec![range(0, l.xmp_at.start), range(l.xmp_at.end, src.len())];
    hash_parts(&mut src, format, parts)
}

/// `dc:subject` と本ソフトの印を除いた、XMP・Exif・PNG のテキストの量。
pub fn metadata_amount(path: &Path) -> Result<u64> {
    let mut file = File::open(path)?;
    let (_, l) = layout(&mut Source::new(&mut file)?)?;
    let texts: u64 = l.texts.iter().map(|(_, r)| r.end - r.start).sum();
    Ok(l.exif + texts + l.xmp.iter().map(|p| xmp::amount(p)).sum::<u64>())
}

fn hash_parts(src: &mut Source<'_>, format: Format, parts: Vec<Part>) -> Result<[u8; 32]> {
    let mut hash = blake3::Hasher::new();
    hash.update(format.as_str().as_bytes());
    let mut buf = vec![0; 256 * 1024];
    for part in parts {
        match part {
            Part::Bytes(m) => {
                hash.update(&m);
            }
            Part::Range { mut offset, mut len } => {
                while len > 0 {
                    let n = len.min(buf.len() as u64) as usize;
                    src.read_at(offset, &mut buf[..n])?;
                    hash.update(&buf[..n]);
                    offset += n as u64;
                    len -= n as u64;
                }
            }
        }
    }
    Ok(hash.finalize().into())
}

/// 展開した XMP の上限。壊れたデータでメモリを使い切らないようにする。
const MAX_XMP: u64 = 64 * 1024 * 1024;

/// 上限付きで最後まで読む。
fn read_limited(r: impl Read) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    r.take(MAX_XMP + 1)
        .read_to_end(&mut out)
        .map_err(|_| MetaError::Broken("圧縮されたXMPを展開できません"))?;
    if out.len() as u64 > MAX_XMP {
        return Err(MetaError::Broken("XMPが大きすぎます"));
    }
    Ok(out)
}
