use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use tagfs_core::migrate::is_migrating;
use tagfs_core::{Library, StartReport, Watcher, Writers, backup_db};
use tagfs_fuse::Mounted;
use tracing::{error, info, warn};

use crate::config::Config;
use crate::paths;

pub fn run(source: &Path, mount_point: &Path, config: &Config) -> Result<(), String> {
    let (source, mount_point) = check(source, mount_point)?;
    // 起動の途中で止められてもよいように、合図は先に受け付ける
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP]).map_err(|e| format!("合図を受け取れません: {e}"))?;
    // 1つ目は終了するまで持ち続ける
    let (_lock, library, report) = open_library(&source, config)?;
    let library = Arc::new(library);
    let mut mounted = Mounted::new(library.clone(), &mount_point).map_err(|e| format!("マウントできません: {e}"))?;
    let writers = Writers::start(&library);
    let watcher = Watcher::start(&library)
        .inspect_err(|e| {
            error!("元フォルダを監視できません。外部での変更は、次の起動まで反映されません: {e}");
        })
        .ok();
    let mut unmounter = mounted.unmounter();
    let waiting = library.clone();
    // 先に終わった方の知らせで終了する。アンマウントした後も、ファイルを開いたままのソフトがある間は
    // run が戻らないが、読むだけのソフトを待つ必要はない
    let (finished, wait) = mpsc::channel();
    let unmounted = finished.clone();
    std::thread::spawn(move || {
        for _ in signals.forever() {
            let n = waiting.waiting_writes();
            if n > 0 {
                say(io::stderr(), &format!("{n} 枚の画像にタグを書いてから終了します"));
            }
            waiting.wait_writes();
            match unmounter.unmount() {
                Ok(()) => {
                    let n = waiting.receiving();
                    if n > 0 {
                        say(
                            io::stderr(),
                            &format!("書き込み中のファイル {n} 個を待っています（もう一度止めると待たずに終わります）"),
                        );
                    }
                    let _ = unmounted.send(Ok(()));
                    // もう一度合図が来たら、受け取りを打ち切る
                    if signals.forever().next().is_some() {
                        waiting.close_uploads();
                    }
                    break;
                }
                Err(e) => say(
                    io::stderr(),
                    &format!("アンマウントできません（使用中のソフトを閉じて、もう一度止めてください）: {e}"),
                ),
            }
        }
    });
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
    let receiving = library.clone();
    std::thread::spawn(move || {
        let result = mounted.run();
        receiving.close_uploads();
        finished.send(result)
    });
    let result = wait.recv().unwrap_or(Ok(()));
    // 書き込み中のソフトだけは待つ。途中で切ると、そのデータが使えなくなる
    library.wait_uploads();
    library.close_uploads();
    if let Some(w) = watcher {
        w.finish();
    }
    // 合図を使わずにアンマウントされた場合のために、残りを書く
    let left = writers.finish();
    result.map_err(|e| format!("マウントが異常終了しました: {e}"))?;
    if left > 0 {
        say(
            io::stdout(),
            &format!("{left} 枚の画像にタグを書けませんでした。次の起動で書きます"),
        );
    }
    say(io::stdout(), "アンマウントしました");
    Ok(())
}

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
    let _ = writeln!(out, "{line}");
}

/// 正規化したパスを返す。画像を失う恐れのある組み合わせは拒否する。
fn check(source: &Path, mount_point: &Path) -> Result<(PathBuf, PathBuf), String> {
    let real = |p: &Path| {
        p.canonicalize().map_err(|e| match e.raw_os_error() {
            // ENOTCONN: 前のマウントが異常終了して残っている
            Some(107) => format!(
                "前のマウントが残っています。fusermount3 -u '{}' を実行してください",
                p.display()
            ),
            _ => format!("{} を開けません: {e}", p.display()),
        })
    };
    let (source, mount_point) = (real(source)?, real(mount_point)?);
    if source.starts_with(&mount_point) || mount_point.starts_with(&source) {
        return Err("元フォルダとマウント先は、互いに含まない別の場所にしてください".into());
    }
    let mut entries = fs::read_dir(&mount_point).map_err(|e| format!("{} を開けません: {e}", mount_point.display()))?;
    if entries.next().is_some() {
        return Err(format!("マウント先 {} が空ではありません", mount_point.display()));
    }
    Ok((source, mount_point))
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
