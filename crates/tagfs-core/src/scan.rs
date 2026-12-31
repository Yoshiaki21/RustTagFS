//! 元フォルダの走査。

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use tagfs_meta::{Format, TEMP_PREFIX};
use tracing::{info, warn};

use crate::{CONF_DIR, Result, TRASH_DIR, WORK_DIR, is_source, names};

/// 見つかった画像ファイル。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub path: PathBuf,
    pub size: u64,
    pub mtime: i64,
}

pub(crate) struct Scan {
    /// パス順
    pub files: Vec<Found>,
    /// 読めなかった場所の数。0でなければ、見つからない画像を「消えた」とみなしてはいけない
    pub errors: usize,
    /// 中にある、別の元フォルダ。画像は数えていない
    pub nested: Option<PathBuf>,
}

/// OSが作るゴミ箱のフォルダか。元フォルダがドライブの直下などにあると、その中にできる。
pub(crate) fn is_os_trash(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    let user = name.strip_prefix(".Trash-");
    name == ".Trash"
        || user.is_some_and(|u| !u.is_empty() && u.bytes().all(|b| b.is_ascii_digit()))
        || name.eq_ignore_ascii_case("$RECYCLE.BIN")
}

/// 対象の画像ファイル名か。
pub fn is_target(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    Format::from_extension(name).is_some()
        && !name.starts_with(TEMP_PREFIX)
        && lower != "folder.jpg"
        && !lower.contains("_exiftool_tmp")
        && !lower.starts_with("~exiftool_tmp")
        && !lower.starts_with("exiftool_tmp_")
}

pub(crate) fn mtime_nanos(m: &Metadata) -> Result<i64> {
    Ok(nanos(m.modified()?))
}

pub(crate) fn now_nanos() -> i64 {
    nanos(SystemTime::now())
}

fn nanos(t: SystemTime) -> i64 {
    let nanos = |d: std::time::Duration| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX);
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => nanos(d),
        Err(e) => -nanos(e.duration()),
    }
}

/// サブフォルダも含めて並列に走査する。画像の中身は読まない。
pub(crate) fn scan(root: &Path) -> Result<Scan> {
    // 元フォルダ自体が読めないときは、画像なしとみなさずにエラーにする
    fs::read_dir(root)?;
    Ok(run(root, Path::new(""), true))
}

/// 元フォルダの中の `dir` より下だけを走査する。動いている間に使うので、一時ファイルには触らない。
pub(crate) fn scan_dir(root: &Path, dir: &Path) -> Scan {
    run(root, dir, false)
}

/// この場所にある対象の画像。なければ `None`。
pub(crate) fn find(root: &Path, path: &Path) -> Result<Option<Found>> {
    if !path.file_name().and_then(|n| n.to_str()).is_some_and(is_target) || path.to_str().is_none() {
        return Ok(None);
    }
    use io::ErrorKind::{NotADirectory, NotFound};
    match root.join(path).symlink_metadata() {
        Ok(m) if m.is_file() => Ok(Some(Found {
            path: path.to_owned(),
            size: m.len(),
            mtime: mtime_nanos(&m)?,
        })),
        Ok(_) => Ok(None),
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// 元フォルダの中のパスを、実際の表記に直す。なければ `None`。
/// Windows では、大文字小文字の違うパスでも同じファイルが見つかる。
pub(crate) fn real_path(root: &Path, path: &Path) -> Option<PathBuf> {
    if !cfg!(windows) || path.as_os_str().is_empty() {
        return root.join(path).symlink_metadata().is_ok().then(|| path.to_owned());
    }
    let full = root.join(path);
    if full.symlink_metadata().ok()?.is_symlink() {
        return Some(path.to_owned());
    }
    // 開けないファイルなどは、渡された表記のままとみなす
    let real = full.canonicalize().ok();
    let real = real.as_deref().and_then(|r| r.strip_prefix(root).ok());
    Some(real.unwrap_or(path).to_owned())
}

/// `clean` なら、前回の残りの一時ファイルを消す。
fn run(root: &Path, dir: &Path, clean: bool) -> Scan {
    let files = Mutex::new(Vec::new());
    let errors = AtomicUsize::new(0);
    let nested = Mutex::new(None);
    rayon::scope(|s| walk(s, root, dir.to_owned(), clean, &files, &errors, &nested));
    let mut files = files.into_inner().unwrap_or_else(|e| e.into_inner());
    files.sort_unstable_by(|a: &Found, b| a.path.cmp(&b.path));
    let mut errors = errors.into_inner();
    if cfg!(windows) {
        errors += remove_twins(&mut files);
    }
    Scan {
        files,
        errors,
        nested: nested.into_inner().unwrap_or_else(|e| e.into_inner()),
    }
}

/// 大文字小文字だけが違うパスの画像を除き、除いた枚数を返す。
///
/// Linux で作ると同じフォルダに並べられるが、Windows では、どちらを開いても同じ方が開くことがある。
/// 取り違えて書き込まないよう、見せない。
fn remove_twins(files: &mut Vec<Found>) -> usize {
    let key = |f: &Found| names::caseless(&f.path.to_string_lossy());
    let mut counts: HashMap<String, usize> = HashMap::new();
    for f in files.iter() {
        *counts.entry(key(f)).or_default() += 1;
    }
    let before = files.len();
    files.retain(|f| {
        let alone = counts[&key(f)] == 1;
        if !alone {
            warn!(
                "{} は、大文字小文字だけが違う名前のファイルがあるため、Windows では見せません。\
                 CachyOS で名前を変えてください",
                f.path.display()
            );
        }
        alone
    });
    before - files.len()
}

fn walk<'s>(
    scope: &rayon::Scope<'s>,
    root: &'s Path,
    dir: PathBuf,
    clean: bool,
    files: &'s Mutex<Vec<Found>>,
    errors: &'s AtomicUsize,
    nested: &'s Mutex<Option<PathBuf>>,
) {
    let failed = |path: &Path, e: &dyn std::fmt::Display| {
        warn!("{} を読めません: {e}", path.display());
        errors.fetch_add(1, Ordering::Relaxed);
    };
    let entries = match fs::read_dir(root.join(&dir)) {
        Ok(e) => e,
        // 走査している間に消された
        Err(e) if !clean && e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => return failed(&dir, &e),
    };
    let mut found = Vec::new();
    for entry in entries {
        let (entry, kind) = match entry.and_then(|e| e.file_type().map(|t| (e, t))) {
            Ok(e) => e,
            Err(e) => {
                failed(&dir, &e);
                continue;
            }
        };
        let name = entry.file_name();
        let path = dir.join(&name);
        // シンボリックリンクはたどらない（輪になったり、元フォルダの外へ出たりするため）
        if kind.is_dir() {
            if dir.as_os_str().is_empty() && (name == TRASH_DIR || name == WORK_DIR || name == CONF_DIR)
                || is_os_trash(&name)
            {
                continue;
            }
            if is_source(&root.join(&path)) {
                warn!("{} は別の元フォルダなので、中の画像は見せません", path.display());
                *nested.lock().unwrap_or_else(|e| e.into_inner()) = Some(path);
                continue;
            }
            scope.spawn(move |s| walk(s, root, path, clean, files, errors, nested));
        } else if kind.is_file() {
            let Some(text) = path.to_str() else {
                if Format::from_extension(&name.to_string_lossy()).is_some() {
                    failed(&path, &"名前がUTF-8ではありません");
                }
                continue;
            };
            if name.to_string_lossy().starts_with(TEMP_PREFIX) {
                if !clean {
                    continue;
                }
                // 差し替える前に落ちたときの残り。元の画像は無事なので消す
                match fs::remove_file(root.join(&path)) {
                    Ok(()) => info!("書きかけの一時ファイルを消しました: {}", path.display()),
                    Err(e) => warn!("一時ファイル {} を消せません: {e}", path.display()),
                }
                continue;
            }
            if !is_target(name.to_str().unwrap_or(text)) {
                continue;
            }
            match entry
                .metadata()
                .map_err(crate::Error::from)
                .and_then(|m| Ok((m.len(), mtime_nanos(&m)?)))
            {
                Ok((size, mtime)) => found.push(Found { path, size, mtime }),
                Err(crate::Error::Io(e)) if !clean && e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => failed(&path, &e),
            }
        }
    }
    files.lock().unwrap_or_else(|e| e.into_inner()).append(&mut found);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 対象のファイル() {
        for name in ["a.png", "A.JPG", "b.Jpeg", "c.jxl", "風景.png"] {
            assert!(is_target(name), "{name}");
        }
        for name in [
            ".png",
            "Folder.JPG",
            "a.gif",
            "a.png_exiftool_tmp",
            "a_exiftool_tmp.png",
            "~exiftool_tmp1.png",
        ] {
            assert!(!is_target(name), "{name}");
        }
    }

    #[test]
    fn 大文字小文字だけが違うパスは見せない() {
        let found = |p: &str| Found {
            path: p.into(),
            size: 1,
            mtime: 1,
        };
        let mut files: Vec<_> = ["a.png", "A.PNG", "b/é.png", "B/É.png", "b/a.png", "ß.png", "ss.png"]
            .map(found)
            .into();
        assert_eq!(remove_twins(&mut files), 4);
        assert_eq!(files, ["b/a.png", "ß.png", "ss.png"].map(found));
    }
}
