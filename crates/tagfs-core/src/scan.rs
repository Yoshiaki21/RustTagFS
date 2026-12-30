//! 元フォルダの走査。

use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use tagfs_meta::{Format, TEMP_PREFIX};
use tracing::{info, warn};

use crate::{Result, TRASH_DIR, WORK_DIR};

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
    let nanos = |d: std::time::Duration| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX);
    Ok(match m.modified()?.duration_since(UNIX_EPOCH) {
        Ok(d) => nanos(d),
        Err(e) => -nanos(e.duration()),
    })
}

/// サブフォルダも含めて並列に走査する。画像の中身は読まない。
pub(crate) fn scan(root: &Path) -> Result<Scan> {
    // 元フォルダ自体が読めないときは、画像なしとみなさずにエラーにする
    fs::read_dir(root)?;
    let files = Mutex::new(Vec::new());
    let errors = AtomicUsize::new(0);
    rayon::scope(|s| walk(s, root, PathBuf::new(), &files, &errors));
    let mut files = files.into_inner().unwrap_or_else(|e| e.into_inner());
    files.sort_unstable_by(|a: &Found, b| a.path.cmp(&b.path));
    Ok(Scan {
        files,
        errors: errors.into_inner(),
    })
}

fn walk<'s>(
    scope: &rayon::Scope<'s>,
    root: &'s Path,
    dir: PathBuf,
    files: &'s Mutex<Vec<Found>>,
    errors: &'s AtomicUsize,
) {
    let failed = |path: &Path, e: &dyn std::fmt::Display| {
        warn!("{} を読めません: {e}", path.display());
        errors.fetch_add(1, Ordering::Relaxed);
    };
    let entries = match fs::read_dir(root.join(&dir)) {
        Ok(e) => e,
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
            if dir.as_os_str().is_empty() && (name == TRASH_DIR || name == WORK_DIR) {
                continue;
            }
            scope.spawn(move |s| walk(s, root, path, files, errors));
        } else if kind.is_file() {
            let Some(text) = path.to_str() else {
                if Format::from_extension(&name.to_string_lossy()).is_some() {
                    failed(&path, &"名前がUTF-8ではありません");
                }
                continue;
            };
            if name.to_string_lossy().starts_with(TEMP_PREFIX) {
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
}
