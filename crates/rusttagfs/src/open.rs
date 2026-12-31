//! 元フォルダを開くところと、画面への表示。どのコマンドも使う。

use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::Path;

use tagfs_core::migrate::is_migrating;
use tagfs_core::{DB_FILE, Library, StartReport, backup_db, copy_db, db_dir, is_source};
use tracing::{info, warn};

use crate::config::Config;
use crate::{paths, recycle};

/// 画像のある元フォルダとして使ったことを、この PC に残す印
const USED: &str = "source.txt";
/// SQLite が Linux で開けるパスの長さ（バイト）
const MAX_DB_PATH: usize = 500;

/// 元フォルダを、ほかから使われないようにして開く。`source` は正規化したパス。
///
/// 占有の印は、プロセスが落ちればOSが外すので、残骸が次の起動を妨げない。
pub fn open_library(source: &Path, config: &Config) -> Result<(File, Library, StartReport), String> {
    if is_migrating(source) {
        return Err(
            "この元フォルダへの移行が終わっていません。migrate を --apply 付きでもう一度実行してください".into(),
        );
    }
    if let Some(outer) = source.ancestors().skip(1).find(|p| is_source(p)) {
        return Err(format!(
            "{} は、別の元フォルダ {} の中にあります。画像が二重に見えるため、外へ移してください",
            source.display(),
            outer.display()
        ));
    }
    let data = db_dir(source);
    let db = data.join(DB_FILE);
    if cfg!(not(windows)) && db.as_os_str().len() > MAX_DB_PATH {
        return Err(format!("元フォルダのパスが長すぎて、DBを開けません: {}", db.display()));
    }
    let here = paths::data_dir(source)?;
    let used = here.join(USED);
    // ドライブがつながっていないと、マウント先の空のフォルダが見える。そこへ新しく作り始めない
    if used.exists() && is_empty(source)? {
        return Err(format!(
            "元フォルダ {} が空です。ドライブが接続されているか確認してください（空のまま使い始めるなら、{} を消してください）",
            source.display(),
            used.display()
        ));
    }
    fs::create_dir_all(&data).map_err(|e| format!("{} を作れません: {e}", data.display()))?;
    let lock = lock(&data.join("lock"))?;
    adopt(&here, &data)?;
    // 控えが取れなくても使えるので、続ける
    match backup_db(&db) {
        Ok(Some(to)) => info!("DBの控えを取りました: {}", to.display()),
        Ok(None) => {}
        Err(e) => warn!("DBの控えを取れません: {e}"),
    }
    let (library, report) = Library::open(source, &db, &config.exiftool).map_err(|e| e.to_string())?;
    recycle::connect(&library);
    if report.images > 0 && !used.exists() {
        let mark = paths::plain(&source.to_string_lossy()).into_owned();
        if let Err(e) = fs::create_dir_all(&here).and_then(|()| fs::write(&used, mark)) {
            warn!("{} を作れません: {e}", used.display());
        }
    }
    Ok((lock, library, report))
}

fn is_empty(dir: &Path) -> Result<bool, String> {
    let mut entries = fs::read_dir(dir).map_err(|e| format!("{} を開けません: {e}", dir.display()))?;
    Ok(entries.next().is_none())
}

/// 前の版が `from` に置いたDBと控えを、元フォルダの中の `to` へ引き継ぐ。
///
/// 前のDBは消さずに、名前を変えて残す。そのままだと、元フォルダのDBを消したときに、古いタグで上書きしてしまう。
fn adopt(from: &Path, to: &Path) -> Result<(), String> {
    let (old, new) = (from.join(DB_FILE), to.join(DB_FILE));
    if new.exists() || !old.exists() {
        return Ok(());
    }
    // 前の版が動いている間は写さない
    let _lock = lock(&from.join("lock"))?;
    // DBを最後に写す。途中で落ちても、次の起動でやり直せる
    copy_backups(&from.join("backup"), &to.join("backup")).unwrap_or_else(|e| warn!("前のDBの控えを写せません: {e}"));
    copy_db(&old, &new).map_err(|e| format!("前のDB {} を写せません: {e}", old.display()))?;
    let kept = (1..)
        .map(|n| from.join(format!("{DB_FILE}.moved{n}")))
        .find(|p| !p.exists())
        .unwrap_or_default();
    match fs::rename(&old, &kept) {
        Ok(()) => info!(
            "DBを元フォルダの中へ移しました: {}（前のDBは {} に残しています）",
            new.display(),
            kept.display()
        ),
        Err(e) => warn!("前のDB {} の名前を変えられません: {e}", old.display()),
    }
    Ok(())
}

fn copy_backups(from: &Path, to: &Path) -> io::Result<()> {
    if !from.exists() {
        return Ok(());
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        if entry.path().extension().is_some_and(|e| e == "db") {
            fs::copy(entry.path(), to.join(entry.file_name()))?;
        }
    }
    Ok(())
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
