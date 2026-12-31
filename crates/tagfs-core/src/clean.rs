//! 上書き保存の前の画像の片付け。本ソフトが画像を完全に消すのは、ここだけ。
//!
//! 消すのは、`.trash/上書き前/` にあってDBに記録があり、上書きした後の画像が無事なものに限る。

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tracing::{error, info, warn};

use crate::db::{Db, Overwritten, db_path};
use crate::scan::now_nanos;
use crate::{Library, OVERWRITTEN_DIR, Result, TRASH_DIR};

/// 上書き保存の前の画像。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Old {
    /// 元フォルダからの相対パス
    pub path: PathBuf,
    pub size: u64,
    /// 残す理由。`None` なら消してよい
    pub keep: Option<Keep>,
}

/// 上書き保存の前の画像を、消さずに残す理由。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keep {
    /// 上書きしてから、まだ時間がたっていない
    Recent,
    /// どの画像の前のものか分からない
    Unknown,
    /// 上書きした後の画像がない
    Gone,
    /// 上書きした後の画像を読めない
    Broken(String),
}

impl fmt::Display for Keep {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Recent => write!(f, "上書きしたばかり"),
            Self::Unknown => write!(f, "どの画像の前のものか、記録がない"),
            Self::Gone => write!(f, "上書きした後の画像がない"),
            Self::Broken(e) => write!(f, "上書きした後の画像を読めない: {e}"),
        }
    }
}

/// 上書き保存の前の画像をすべて調べる。`age` より新しいものは残す。何も変えない。
///
/// `stop` が真になったら、そこまでの分を返す。
pub fn check_overwritten(root: &Path, db: &Mutex<Db>, age: Duration, stop: &AtomicBool) -> Result<Vec<Old>> {
    let rows = db.lock().unwrap_or_else(PoisonError::into_inner).overwritten()?;
    let before = now_nanos().saturating_sub(i64::try_from(age.as_nanos()).unwrap_or(i64::MAX));
    let mut known = HashSet::new();
    let mut out = Vec::new();
    for row in rows {
        if stop.load(Ordering::Relaxed) {
            return Ok(out);
        }
        let path = PathBuf::from(&row.path);
        if let Some(size) = size_of(root, &path)? {
            let keep = reason(root, &row, before);
            out.push(Old { path, size, keep });
        }
        known.insert(row.path);
    }
    let mut files = Vec::new();
    walk(root, &Path::new(TRASH_DIR).join(OVERWRITTEN_DIR), &mut files)?;
    for path in files {
        if known.contains(&db_path(&path)) {
            continue;
        }
        if let Some(size) = size_of(root, &path)? {
            let keep = Some(Keep::Unknown);
            out.push(Old { path, size, keep });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn reason(root: &Path, row: &Overwritten, before: i64) -> Option<Keep> {
    // DBが壊れていても、ほかの場所のファイルは消さない
    if !is_ours(Path::new(&row.path)) {
        return Some(Keep::Unknown);
    }
    if row.saved > before {
        return Some(Keep::Recent);
    }
    let Some(image) = &row.image else {
        return Some(Keep::Gone);
    };
    let image = root.join(image);
    if !image.is_file() {
        return Some(Keep::Gone);
    }
    tagfs_meta::check(&image).err().map(|e| Keep::Broken(e.to_string()))
}

fn is_ours(path: &Path) -> bool {
    path.starts_with(Path::new(TRASH_DIR).join(OVERWRITTEN_DIR))
        && path.components().all(|c| matches!(c, Component::Normal(_)))
}

/// ふつうのファイルなら、その大きさ。なければ `None`。
fn size_of(root: &Path, path: &Path) -> io::Result<Option<u64>> {
    match root.join(path).symlink_metadata() {
        Ok(m) => Ok(m.is_file().then_some(m.len())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let entries = match fs::read_dir(root.join(dir)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    for entry in entries {
        let entry = entry?;
        let path = dir.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            walk(root, &path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

/// `check_overwritten` で消してよいとされたものを完全に消し、消した枚数と大きさの合計を返す。
///
/// DBには書かない（マウント中に別のプロセスから呼ばれるため）。記録は、次のマウントで `Cleaner` が消す。
pub fn remove_overwritten(root: &Path, old: &[Old], stop: &AtomicBool) -> (usize, u64) {
    let (mut count, mut size) = (0, 0);
    for o in old.iter().filter(|o| o.keep.is_none()) {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match fs::remove_file(root.join(&o.path)) {
            Ok(()) => {
                info!(target: "operation", "上書き保存の前の画像を消しました: {}", o.path.display());
                count += 1;
                size += o.size;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => warn!("上書き保存の前の画像 {} を消せません: {e}", o.path.display()),
        }
    }
    remove_empty(root);
    (count, size)
}

/// 空になった日付のフォルダを消す。今日と昨日の分は、上書き保存が使おうとしているかもしれないので残す。
fn remove_empty(root: &Path) {
    let top = root.join(TRASH_DIR).join(OVERWRITTEN_DIR);
    let now = jiff::Zoned::now();
    let days = [now.yesterday().ok(), Some(now)];
    let used: Vec<PathBuf> = days
        .iter()
        .flatten()
        .map(|d| top.join(d.strftime("%Y/%m/%d").to_string()))
        .collect();
    fn sweep(dir: &Path, depth: usize, used: &[PathBuf]) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            if depth > 1 {
                sweep(&path, depth - 1, used);
            }
            if !used.iter().any(|u| u.starts_with(&path)) {
                // 空でなければ失敗する
                let _ = fs::remove_dir(&path);
            }
        }
    }
    sweep(&top, 3, &used);
}

/// マウントした後に、裏で1回だけ片付ける。
pub struct Cleaner {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Cleaner {
    /// `age` より古いものを消す。`None` なら画像は消さず、なくなったファイルの記録だけを消す。
    pub fn start(library: &Arc<Library>, age: Option<Duration>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (library, flag) = (library.clone(), stop.clone());
        let thread = thread::spawn(move || {
            if let Err(e) = library.clean(age, &flag) {
                warn!("上書き保存の前の画像を片付けられません: {e}");
            }
        });
        Self { stop, thread }
    }

    /// 途中でも止める。残りは次の起動で片付ける。
    pub fn finish(self) {
        self.stop.store(true, Ordering::Relaxed);
        if self.thread.join().is_err() {
            error!("片付けのスレッドが異常終了しました");
        }
    }
}

impl Library {
    fn clean(&self, age: Option<Duration>, stop: &AtomicBool) -> Result<()> {
        if let Some(age) = age {
            let old = check_overwritten(self.root(), &self.db, age, stop)?;
            for o in &old {
                match &o.keep {
                    None | Some(Keep::Recent) => {}
                    Some(why) => warn!("上書き保存の前の画像 {} を残します: {why}", o.path.display()),
                }
            }
            let (count, size) = remove_overwritten(self.root(), &old, stop);
            if count > 0 {
                info!("上書き保存の前の画像 {count} 枚（{size} バイト）を片付けました");
            }
        }
        let rows = self.db().overwritten()?;
        let mut gone = Vec::new();
        for row in rows {
            if size_of(self.root(), Path::new(&row.path))?.is_none() {
                gone.push(row.path);
            }
        }
        if !gone.is_empty() {
            self.db().forget_overwritten(&gone)?;
        }
        Ok(())
    }
}
