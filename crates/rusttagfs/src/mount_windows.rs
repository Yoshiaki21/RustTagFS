//! Windows の `mount`。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use tagfs_core::Writers;
use tagfs_winfsp::Mounted;

use crate::config::Config;
use crate::open::{announce, open_library, say};
use crate::system::{Stop, drives};

pub fn run(source: &Path, mount_point: &Path, config: &Config) -> Result<(), String> {
    tagfs_winfsp::init()?;
    let (source, drive) = check(source, mount_point)?;
    // 起動の途中で止められてもよいように、合図は先に受け付ける
    let mut stop = Stop::new().map_err(|e| format!("合図を受け取れません: {e}"))?;
    // 1つ目は終了するまで持ち続ける
    let (_lock, library, report) = open_library(&source, config)?;
    let library = Arc::new(library);
    // 合図と異常終了の、先に来た方で終わる
    let (finished, wait) = mpsc::channel();
    let failed = finished.clone();
    let mounted = Mounted::new(library.clone(), &drive, move || {
        let _ = failed.send(false);
    })
    .map_err(|e| format!("{drive} にマウントできません: {e}"))?;
    let writers = Writers::start(&library);
    announce(&source, Path::new(&drive), &report);
    let waiting = library.clone();
    std::thread::spawn(move || {
        stop.wait();
        let n = waiting.waiting_writes();
        if n > 0 {
            say(io::stderr(), &format!("{n} 枚の画像にタグを書いてから終了します"));
        }
        waiting.wait_writes();
        let _ = finished.send(true);
    });
    let normally = wait.recv().unwrap_or(true);
    mounted.unmount();
    // 異常終了した場合のために、残りを書く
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
