//! タグの書き込み。

use std::fs::{self, File, Permissions};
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
    /// `rusttagfs:Names` のすべて（`<タグ>/<名前>`）
    pub names: &'a [String],
    /// `rusttagfs:ImageDate`（1970年からのナノ秒）
    pub image_date: i64,
    /// 控えの XMP。ファイルから印が消えていたら、ここから引き継ぐ
    pub backup: Option<&'a [u8]>,
    /// 印が残っていても、消えた項目を控えから引き継ぐ（上書き保存用）
    pub always_restore: bool,
}

impl TagUpdate<'_> {
    fn is_done(&self, m: &Metadata) -> bool {
        m.managed && m.subjects == self.subjects && m.names == self.names && m.image_date == Some(self.image_date)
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

    /// 起動した ExifTool を終わらせる。次に必要になれば、また起動する。
    pub fn close(&self) {
        *self.exiftool.lock().unwrap_or_else(PoisonError::into_inner) = None;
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
                info!(target: "exiftool", "{}: ExifTool で書きます（{why}）", path.display());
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
        // 自分が開いたままだと、差し替えられない環境がある（Windows）
        drop(file);
        // 差し替えた後に調べると、直後の外部での保存を、自分が書いたものと取り違える
        let written = out.metadata()?;
        // 読み取り専用の画像でも一時ファイルには書けるように、権限は最後に合わせる
        swap(temp, path, Some(before.permissions()))?;
        sync_dir(path)?;
        Ok(Written {
            metadata: new,
            file: written,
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

/// PNG のテキスト（生成時のプロンプトなど）のうち、`to` にないものを `from` から引き継ぐ。
/// 引き継いだら真を返す。どちらかが PNG でなければ何もしない。
pub fn carry_texts(from: &Path, to: &Path) -> Result<bool> {
    let (mut old, mut new) = (File::open(from)?, File::open(to)?);
    let mut old_src = Source::new(&mut old)?;
    let (old_format, old_layout) = layout(&mut old_src)?;
    let (new_format, new_layout) = layout(&mut Source::new(&mut new)?)?;
    if (old_format, new_format) != (Format::Png, Format::Png) {
        return Ok(false);
    }
    let mut chunks = Vec::new();
    for (key, at) in &old_layout.texts {
        if !describes_shape(key) && !new_layout.texts.iter().any(|(k, _)| k == key) {
            chunks.extend(old_src.vec(at.start, at.end - at.start)?);
        }
    }
    if chunks.is_empty() {
        return Ok(false);
    }
    // 署名と IHDR の直後に入れる
    let head = 8 + 25;
    let len = new.metadata()?.len();
    let parts = vec![
        Part::Range { offset: 0, len: head },
        Part::Bytes(chunks),
        Part::Range {
            offset: head,
            len: len - head,
        },
    ];
    let temp = assemble(to, &new, new_format, parts)?;
    if read_metadata(&temp)?.info != metadata(new_format, &new_layout).info {
        return Err(MetaError::Verify);
    }
    File::options().write(true).open(&temp)?.sync_all()?;
    drop(new);
    swap(temp, to, None)?;
    Ok(true)
}

/// 画像の寸法や見え方、作成日を表すキーワード。変わった後の画像には当てはまらない。
fn describes_shape(key: &[u8]) -> bool {
    let key = key.to_ascii_lowercase();
    ["exif:", "tiff:", "png:", "date:", "raw profile type"]
        .iter()
        .any(|p| key.starts_with(p.as_bytes()))
}

/// XMP だけを差し替えた一時ファイルを作る。
fn direct(path: &Path, file: &File, format: Format, l: &Layout, to: &TagUpdate) -> Result<TempPath> {
    // 圧縮された XMP は、展開した形に置き換える（ExifTool は Brotli のモジュールがないと扱えない）
    if !matches!(l.xmp_kind, XmpKind::None | XmpKind::Plain | XmpKind::Compressed) {
        return Err(MetaError::Unsupported("XMPの入れ方が特殊"));
    }
    let packet = xmp::update(l.xmp.first().map(Vec::as_slice), to)
        .map_err(|()| MetaError::Unsupported("XMPをそのまま保てない"))?;
    let len = file.metadata()?.len();
    let parts = format.container().replace(l, len, &packet)?;
    assemble(path, file, format, parts)
}

/// 部品をつないで、`path` と同じフォルダに一時ファイルを作る。
fn assemble(path: &Path, mut file: &File, format: Format, parts: Vec<Part>) -> Result<TempPath> {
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

/// 一時ファイルで `to` を差し替える。失敗したら一時ファイルを消し、`to` は変えない。
#[cfg(not(windows))]
fn swap(temp: TempPath, to: &Path, permissions: Option<Permissions>) -> io::Result<()> {
    if let Some(p) = permissions {
        fs::set_permissions(&temp, p)?;
    }
    temp.persist(to).map_err(|e| e.error)
}

// `persist` は、ほかのソフトが開いているだけで失敗するので使わない
#[cfg(windows)]
fn swap(temp: TempPath, to: &Path, permissions: Option<Permissions>) -> io::Result<()> {
    // 一時ファイルの属性を外す。ほかの属性も消えるので、権限より先に行う
    let temp = temp.keep().map_err(|e| e.error)?;
    let result = permissions
        .map_or(Ok(()), |p| fs::set_permissions(&temp, p))
        .and_then(|()| replace(&temp, to));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// ほかがファイルをつかんでいるせいの失敗か。Windows でだけ真になる。
pub fn is_busy(e: &io::Error) -> bool {
    // アクセス拒否、共有違反、メモリに割り当てられている
    cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 1224))
}

/// ほかがファイルをつかんでいるせいの失敗なら、少しの間やり直す。
///
/// Windows では、作ったばかりのファイルをカーネルがしばらくつかむことがあり、その間は差し替えられない。
/// ふつうは0.3秒以内に放すが、混んでいると1秒を超える（docs/windows調査.md）。
pub fn patiently<T>(mut run: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    #[cfg(windows)]
    {
        use std::time::{Duration, Instant};
        let limit = Instant::now() + Duration::from_secs(1);
        loop {
            match run() {
                Err(e) if is_busy(&e) && Instant::now() < limit => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                r => return r,
            }
        }
    }
    #[cfg(not(windows))]
    run()
}

/// 改名する。つかまれている間は、少し待つ。
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    patiently(|| fs::rename(from, to))
}

/// `from` を `to` に改名する。`to` があれば差し替える。失敗したら、どちらも変わらない。
#[cfg(not(windows))]
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

/// `from` を `to` に改名する。`to` があれば、読み取り専用でも差し替える。失敗したら、どちらも変わらない。
///
/// 削除を共有せずに開いているソフトがある間は失敗する。
#[cfg(windows)]
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    match fs::metadata(to) {
        Ok(m) if m.permissions().readonly() => {
            set_readonly(to, false)?;
            let result = rename(from, to);
            if result.is_err() {
                set_readonly(to, true)?;
            }
            result
        }
        _ => rename(from, to),
    }
}

/// 読み取り専用の属性を変える。
#[cfg(windows)]
pub fn set_readonly(path: &Path, on: bool) -> io::Result<()> {
    let mut p = fs::metadata(path)?.permissions();
    p.set_readonly(on);
    fs::set_permissions(path, p)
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
