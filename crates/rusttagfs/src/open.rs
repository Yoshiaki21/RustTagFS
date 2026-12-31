//! 元フォルダを開くところと、画面への表示。どのコマンドも使う。

use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::Path;

use tagfs_core::migrate::is_migrating;
use tagfs_core::{Library, StartReport, backup_db};
use tracing::{info, warn};

use crate::config::Config;
use crate::paths;

/// 元フォルダを、ほかから使われないようにして開く。`source` は正規化したパス。
///
/// 占有の印は、プロセスが落ちればOSが外すので、残骸が次の起動を妨げない。
pub fn open_library(source: &Path, config: &Config) -> Result<(File, Library, StartReport), String> {
    if is_migrating(source) {
        return Err(
            "この元フォルダへの移行が終わっていません。migrate を --apply 付きでもう一度実行してください".into(),
        );
    }
    let data = paths::data_dir(source)?;
    fs::create_dir_all(&data).map_err(|e| format!("{} を作れません: {e}", data.display()))?;
    let lock = lock(&data.join("lock"))?;
    let db = data.join("tagfs.db");
    // 控えが取れなくても使えるので、続ける
    match backup_db(&db) {
        Ok(Some(to)) => info!("DBの控えを取りました: {}", to.display()),
        Ok(None) => {}
        Err(e) => warn!("DBの控えを取れません: {e}"),
    }
    let (library, report) = Library::open(source, &db, &config.exiftool).map_err(|e| e.to_string())?;
    Ok((lock, library, report))
}

/// 1行表示する。端末が閉じられていても、終了処理を止めない。
pub fn say(mut out: impl Write, line: &str) {
    let _ = writeln!(out, "{}", paths::plain(line));
}

pub fn lock(path: &Path) -> Result<File, String> {
    let failed = |e: io::Error| format!("{} を使えません: {e}", path.display());
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(failed)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => {
            Err("この元フォルダは、既に使われています（マウント中か、移行中か、似た画像の整理中）".into())
        }
        Err(TryLockError::Error(e)) => Err(failed(e)),
    }
}

/// マウントできたことを知らせる。
pub fn announce(source: &Path, mount_point: &Path, report: &StartReport) {
    if report.leftovers > 0 {
        say(
            io::stderr(),
            &format!(
                "前回の書き込みの途中で残ったファイル {} 個を {} へ移しました",
                report.leftovers,
                source.join(".rusttagfs/failed").display()
            ),
        );
    }
    say(
        io::stdout(),
        &format!(
            "マウントしました: {}（画像 {} 枚）",
            mount_point.display(),
            report.images
        ),
    );
}
