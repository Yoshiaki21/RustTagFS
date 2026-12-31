//! Windows の `mount`。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use tagfs_core::{Cleaner, Watcher, Writers};
use tagfs_winfsp::Mounted;
use tracing::error;

use crate::config::Config;
use crate::notice::Notice;
use crate::open::{announce, open_library, say};
use crate::session::{self, Running};
use crate::system::{Stop, drives, request_stop};

pub fn run(source: &Path, mount_point: &Path, config: &Config) -> Result<(), String> {
    tagfs_winfsp::init()?;
    let (source, drive) = check(source, mount_point)?;
    // 起動の途中で止められてもよいように、合図は先に受け付ける
    let mut stop = Stop::new().map_err(|e| format!("合図を受け取れません: {e}"))?;
    // 終わったことを unmount に伝えるので、後始末がすべて済んでから破棄する
    let _running = Running::start(&drive, request_stop)?;
    // 1つ目は終了するまで持ち続ける
    let (_lock, library, report) = open_library(&source, config)?;
    let library = Arc::new(library);
    // 合図と異常終了の、先に来た方で終わる
    let (finished, wait) = mpsc::channel();
    let failed = finished.clone();
    let notice = Notice::start();
    let mounted = Mounted::new(
        library.clone(),
        &drive,
        move || {
            let _ = failed.send(false);
        },
        move |name, _| notice.not_received(name),
    )
    .map_err(|e| format!("{drive} にマウントできません: {e}"))?;
    let writers = Writers::start(&library);
    let watcher = Watcher::start(&library)
        .inspect_err(|e| {
            error!("元フォルダを監視できません。外部での変更は、次の起動まで反映されません: {e}");
        })
        .ok();
    let cleaner = Cleaner::start(&library, config.trash.age());
    announce(&source, Path::new(&drive), &report);
    let receiving = library.clone();
    std::thread::spawn(move || {
        stop.wait();
        let _ = finished.send(true);
        // もう一度合図が来たら、受け取りを打ち切る
        if stop.wait() {
            receiving.close_uploads();
        }
    });
    let normally = wait.recv().unwrap_or(true);
    if normally {
        mounted.close();
        let n = library.receiving();
        if n > 0 {
            say(
                io::stderr(),
                &format!("書き込み中のファイル {n} 個を待っています（もう一度止めると待たずに終わります）"),
            );
        }
        // 途中で切ると、そのデータが使えなくなる。アンマウントした後は書き込めないので、先に待つ
        library.wait_uploads();
        let n = library.waiting_writes();
        if n > 0 {
            say(io::stderr(), &format!("{n} 枚の画像にタグを書いてから終了します"));
        }
        library.wait_writes();
    }
    mounted.unmount();
    library.close_uploads();
    cleaner.finish();
    if let Some(w) = watcher {
        w.finish();
    }
    // 開かれていて書けなかったものと、異常終了した場合の残りを書く
    let left = writers.finish();
    if !normally {
        return Err("マウントが異常終了しました".into());
    }
    if left > 0 {
        say(
            io::stdout(),
            &format!("{left} 枚の画像にタグを書けませんでした。次の起動で書きます"),
        );
    }
    say(io::stdout(), "アンマウントしました");
    Ok(())
}

/// `unmount`。
pub fn stop(drive: &Path) -> Result<(), String> {
    let drive = letter(drive)?;
    session::stop(&drive, || {
        say(
            io::stderr(),
            "残りの書き込みを待っています（もう一度 unmount を実行すると、書き込み中のファイルを待たずに終わります）",
        );
    })?;
    say(io::stdout(), "アンマウントしました");
    Ok(())
}

/// `T:` の形にそろえる。
fn letter(path: &Path) -> Result<String, String> {
    match drive_letter(&path.to_string_lossy()) {
        Some(c) => Ok(format!("{c}:")),
        None => Err(format!("ドライブ文字を指定してください（例: T:）: {}", path.display())),
    }
}

/// 正規化した元フォルダと、`T:` の形のドライブ文字を返す。
fn check(source: &Path, mount_point: &Path) -> Result<(PathBuf, String), String> {
    let source = source
        .canonicalize()
        .map_err(|e| format!("{} を開けません: {e}", source.display()))?;
    let Some(letter) = drive_letter(&mount_point.to_string_lossy()) else {
        return Err(format!(
            "マウント先は、使われていないドライブ文字にしてください（例: T:）: {}",
            mount_point.display()
        ));
    };
    if drives() & 1 << (letter as u8 - b'A') != 0 {
        return Err(format!("{letter}: は既に使われています"));
    }
    Ok((source, format!("{letter}:")))
}

/// `T:` か `T:\` の文字。大文字で返す。
fn drive_letter(text: &str) -> Option<char> {
    let mut chars = text.strip_suffix(['\\', '/']).unwrap_or(text).chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(c), Some(':'), None) if c.is_ascii_alphabetic() => Some(c.to_ascii_uppercase()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::drive_letter;

    #[test]
    fn ドライブ文字() {
        for (text, want) in [
            ("t:", Some('T')),
            ("T:\\", Some('T')),
            ("T:/", Some('T')),
            ("T", None),
            ("T:\\x", None),
            ("画:", None),
            ("", None),
        ] {
            assert_eq!(drive_letter(text), want, "{text}");
        }
    }
}
