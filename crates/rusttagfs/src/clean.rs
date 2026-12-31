//! `clean` コマンド。上書き保存の前の画像を片付ける。

use std::io;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use tagfs_core::migrate::is_migrating;
use tagfs_core::{DB_FILE, Db, Keep, check_overwritten, db_dir, is_source, remove_overwritten};

use crate::open::say;

/// マウント中の上書き保存と重ならないように、これより新しいものは残す
const RECENT: Duration = Duration::from_secs(60 * 60);

pub fn run(source: &Path, apply: bool) -> Result<(), String> {
    let source = source
        .canonicalize()
        .map_err(|e| format!("{} を開けません: {e}", source.display()))?;
    if !is_source(&source) || is_migrating(&source) {
        return Err(format!(
            "{} は、マウントしたことのある元フォルダではありません",
            source.display()
        ));
    }
    let db = Db::open(&db_dir(&source).join(DB_FILE)).map_err(|e| e.to_string())?;
    let never = AtomicBool::new(false);
    let old = check_overwritten(&source, &Mutex::new(db), RECENT, &never).map_err(|e| e.to_string())?;

    let print = |line: &str| say(io::stdout(), line);
    let (count, size) = old
        .iter()
        .filter(|o| o.keep.is_none())
        .fold((0, 0), |(n, s), o| (n + 1, s + o.size));
    print(&format!(
        "消せる、上書き保存の前の画像: {count} 枚（{}）",
        megabytes(size)
    ));
    let recent = old.iter().filter(|o| o.keep == Some(Keep::Recent)).count();
    if recent > 0 {
        print(&format!("上書きから1時間以内なので残すもの: {recent} 枚"));
    }
    let others: Vec<_> = old
        .iter()
        .filter_map(|o| Some((o, o.keep.as_ref().filter(|k| **k != Keep::Recent)?)))
        .collect();
    if !others.is_empty() {
        print(&format!(
            "確かめられないので残すもの: {} 枚（要らなければ、自分で消してください）",
            others.len()
        ));
        for (o, why) in others {
            print(&format!("  {}（{why}）", o.path.display()));
        }
    }
    if count == 0 {
        return Ok(());
    }
    if !apply {
        print("完全に消すには、--apply を付けて実行してください。元に戻せません");
        return Ok(());
    }
    let (done, size) = remove_overwritten(&source, &old, &never);
    print(&format!("{done} 枚（{}）を消しました", megabytes(size)));
    if done < count {
        return Err(format!("{} 枚を消せませんでした。理由はログにあります", count - done));
    }
    Ok(())
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}
