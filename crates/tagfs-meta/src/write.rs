//! タグの書き込み。

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use tempfile::{Builder, TempPath};
use tracing::info;

use crate::exiftool::ExifTool;
use crate::source::Source;
use crate::{Format, Layout, MetaError, Metadata, Part, Result, XmpKind, layout, metadata, read_metadata, xmp};

/// 書き込み中の一時ファイルの名前の始まり。残っていても元の画像は無事なので、消してよい。
pub const TEMP_PREFIX: &str = ".rusttagfs-tmp-";

/// 書きたい状態。
#[derive(Clone, Copy, Debug)]
pub struct TagUpdate<'a> {
    /// `dc:subject` のすべて（規則外のタグも含む）
    pub subjects: &'a [String],
    /// `rusttagfs:ImageDate`（1970年からのナノ秒）
    pub image_date: i64,
    /// 控えの XMP。ファイルから印が消えていたら、ここから引き継ぐ
    pub backup: Option<&'a [u8]>,
}

impl TagUpdate<'_> {
    fn is_done(&self, m: &Metadata) -> bool {
        m.managed && m.subjects == self.subjects && m.image_date == Some(self.image_date)
    }
}

/// 書いた後の状態。
#[derive(Debug)]
pub struct Written {
    pub metadata: Metadata,
    pub file: fs::Metadata,
    /// 既に目標の状態だったので書かなかった場合は偽
    pub changed: bool,
}

/// タグを書くもの。ExifTool は、必要になったときに1つだけ起動する。
pub struct Writer {
    program: PathBuf,
    exiftool: Mutex<Option<ExifTool>>,
}

impl Writer {
    pub fn new(exiftool: impl Into<PathBuf>) -> Self {
        Self {
            program: exiftool.into(),
            exiftool: Mutex::new(None),
        }
    }

    /// 1回の差し替えでタグを書く。画像本体とほかのメタデータは変えない。
    ///
    /// 同じ画像に対して同時に呼ばないこと。失敗したときは、元のファイルは変わらない。
    pub fn write(&self, path: &Path, to: &TagUpdate) -> Result<Written> {
        self.run(path, to, false)
    }

    /// 直接書ける画像でも ExifTool を使う。結果を比べるためのもの。
    pub fn write_with_exiftool(&self, path: &Path, to: &TagUpdate) -> Result<Written> {
        self.run(path, to, true)
    }

    fn run(&self, path: &Path, to: &TagUpdate, force_exiftool: bool) -> Result<Written> {
        let mut file = File::open(path)?;
        let before = file.metadata()?;
        let (format, l) = layout(&mut Source::new(&mut file)?)?;
        let old = metadata(format, &l);
        if to.is_done(&old) {
            return Ok(Written {
                metadata: old,
                file: before,
                changed: false,
            });
        }
        let direct = if force_exiftool {
            Err(MetaError::Unsupported("指定"))
        } else {
            direct(path, &file, format, &l, to)
        };
        let temp = match direct {
            Err(MetaError::Unsupported(why)) => {
                info!("{}: ExifTool で書きます（{why}）", path.display());
                self.with_exiftool(path, format, to)?
            }
            r => r?,
        };
        let new = read_metadata(&temp)?;
        if !to.is_done(&new) || new.info != old.info {
            return Err(MetaError::Verify);
        }
        let out = File::options().read(true).write(true).open(&temp)?;
        out.sync_all()?;
        // 書いている間に外部で変更されていたら、その内容を消さないようにやめる
        let now = fs::metadata(path)?;
        if (now.len(), now.modified()?) != (before.len(), before.modified()?) {
            return Err(io::Error::other("書き込み中に画像が変更されました").into());
        }
        // 読み取り専用の画像でも一時ファイルには書けるように、権限は最後に合わせる
        out.set_permissions(before.permissions())?;
        temp.persist(path).map_err(|e| e.error)?;
        sync_dir(path)?;
        Ok(Written {
            metadata: new,
            file: out.metadata()?,
            changed: true,
        })
    }

    fn with_exiftool(&self, path: &Path, format: Format, to: &TagUpdate) -> Result<TempPath> {
        let temp = temp_file(path, format)?.into_temp_path();
        // ExifTool は既にあるファイルには書かないので、名前だけを使う
        fs::remove_file(&temp)?;
        let mut slot = self.exiftool.lock().unwrap_or_else(PoisonError::into_inner);
        let mut tool = match slot.take() {
            Some(t) => t,
            None => ExifTool::start(&self.program)?,
        };
        // 失敗した ExifTool は戻さず、次の画像では起動し直す
        let output = tool.write(path, &temp, to)?;
        *slot = Some(tool);
        if !temp.exists() {
            return Err(MetaError::ExifTool(output));
        }
        Ok(temp)
    }
}

/// XMP だけを差し替えた一時ファイルを作る。
fn direct(path: &Path, mut file: &File, format: Format, l: &Layout, to: &TagUpdate) -> Result<TempPath> {
    // 圧縮された XMP は、展開した形に置き換える（ExifTool は Brotli のモジュールがないと扱えない）
    if !matches!(l.xmp_kind, XmpKind::None | XmpKind::Plain | XmpKind::Compressed) {
        return Err(MetaError::Unsupported("XMPの入れ方が特殊"));
    }
    let packet = xmp::update(l.xmp.first().map(Vec::as_slice), to)
        .map_err(|()| MetaError::Unsupported("XMPをそのまま保てない"))?;
    let len = file.metadata()?.len();
    let parts = format.container().replace(l, len, &packet)?;
    let mut out = temp_file(path, format)?;
    for part in parts {
        match part {
            Part::Bytes(b) => out.write_all(&b)?,
            Part::Range { offset, len } => {
                file.seek(SeekFrom::Start(offset))?;
                if io::copy(&mut file.take(len), out.as_file_mut())? != len {
                    return Err(MetaError::Broken("途中で切れています"));
                }
            }
        }
    }
    Ok(out.into_temp_path())
}

fn temp_file(path: &Path, format: Format) -> Result<tempfile::NamedTempFile> {
    // 同じフォルダに作り、rename だけで差し替えられるようにする
    let dir = path.parent().unwrap_or(Path::new("."));
    Ok(Builder::new()
        .prefix(TEMP_PREFIX)
        .suffix(&format!(".{}", format.as_str()))
        .tempfile_in(dir)?)
}

#[cfg(unix)]
fn sync_dir(path: &Path) -> Result<()> {
    // 差し替え自体がディスクに届く前に、DBが「書き込み済み」になるのを防ぐ
    Ok(File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()?)
}

#[cfg(not(unix))]
fn sync_dir(_path: &Path) -> Result<()> {
    Ok(())
}
