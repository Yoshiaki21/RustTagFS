//! FreeDesktop.org のゴミ箱（Trash specification 1.0）。Dolphin などから見え、元の場所へ戻せる。

use std::env;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Write as _};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

/// `.trashinfo` を付けられるファイル名の長さ（バイト）
const MAX_NAME: usize = 255 - INFO.len();
const INFO: &str = ".trashinfo";

/// ゴミ箱のフォルダと、元の場所の書き方。
struct Trash {
    dir: PathBuf,
    /// 元の場所を、ここからの相対パスで書く。`None` なら絶対パス
    top: Option<PathBuf>,
}

/// ゴミ箱へ移し、移した先を返す。`path` は正規化したパス。
pub fn recycle(path: &Path) -> io::Result<PathBuf> {
    let trash = find(path)?;
    for d in ["files", "info"] {
        make_private(&trash.dir.join(d))?;
    }
    let from = trash.top.as_deref().and_then(|t| path.strip_prefix(t).ok());
    let text = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        encode(from.unwrap_or(path)),
        jiff::Zoned::now().strftime("%Y-%m-%dT%H:%M:%S")
    );
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    for n in 1.. {
        let name = numbered(name, n);
        let mut info_name = name.clone();
        info_name.push(INFO);
        let info = trash.dir.join("info").join(info_name);
        // 先に情報のファイルを作れた方が、その名前を使う
        let mut file = match File::create_new(&info) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            r => r?,
        };
        let to = trash.dir.join("files").join(name);
        let moved = (|| -> io::Result<bool> {
            // 情報のないファイルが残っていれば、それを上書きしない
            if to.symlink_metadata().is_ok() {
                return Ok(false);
            }
            file.write_all(text.as_bytes())?;
            fs::rename(path, &to)?;
            Ok(true)
        })();
        if !matches!(moved, Ok(true)) {
            let _ = fs::remove_file(&info);
        }
        if moved? {
            return Ok(to);
        }
    }
    unreachable!("番号は尽きない")
}

/// 写さずに移せる（同じところにマウントされている）ゴミ箱。
fn find(path: &Path) -> io::Result<Trash> {
    let mounts = mount_points(&fs::read("/proc/self/mountinfo")?);
    let top = mount_of(path, &mounts);
    let home = home_trash();
    if let Some(home) = &home
        // まだなければ、作られる場所で見る
        && let Some(real) = home.ancestors().find_map(|p| p.canonicalize().ok())
        && mount_of(&real, &mounts) == top
    {
        return Ok(Trash {
            dir: home.clone(),
            top: None,
        });
    }
    // SAFETY: 引数のない、値を返すだけの呼び出し
    let user = unsafe { libc::getuid() };
    // 管理者が用意した共用のゴミ箱。だれでも消せる設定なら使わない
    let shared = top.join(".Trash");
    let dir = match shared.symlink_metadata() {
        Ok(m) if m.is_dir() && m.mode() & 0o1000 != 0 => shared.join(user.to_string()),
        _ => top.join(format!(".Trash-{user}")),
    };
    make_private(&dir)?;
    Ok(Trash {
        dir,
        top: Some(top.to_owned()),
    })
}

fn home_trash() -> Option<PathBuf> {
    let absolute = |name| env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let data = absolute("XDG_DATA_HOME").or_else(|| Some(absolute("HOME")?.join(".local/share")))?;
    Some(data.join("Trash"))
}

/// 本人だけが使えるフォルダを作る。リンクは、別の場所へ移してしまうので使わない。
fn make_private(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    if dir.symlink_metadata()?.is_dir() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{} はフォルダではありません", dir.display())))
    }
}

/// マウントされている場所のすべて。
fn mount_points(info: &[u8]) -> Vec<PathBuf> {
    let lines = info.split(|b| *b == b'\n');
    lines
        .filter_map(|l| l.split(|b| *b == b' ').nth(4))
        .map(unescape)
        .collect()
}

/// `path` のあるマウント。
fn mount_of<'a>(path: &Path, mounts: &'a [PathBuf]) -> &'a Path {
    let holders = mounts.iter().filter(|m| path.starts_with(m));
    holders
        .max_by_key(|m| m.as_os_str().len())
        .map_or(Path::new("/"), |m| m)
}

/// 空白などは `\040` のように書かれている。
fn unescape(text: &[u8]) -> PathBuf {
    let mut out = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let code = text.get(at + 1..at + 4).filter(|_| text[at] == b'\\');
        let code = code.and_then(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 8).ok());
        out.push(code.unwrap_or(text[at]));
        at += if code.is_some() { 4 } else { 1 };
    }
    std::ffi::OsString::from_vec(out).into()
}

/// URL と同じ方法で符号にする。`/` はそのまま。
fn encode(path: &Path) -> String {
    let mut out = String::new();
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b.into());
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// 2つ目からは番号を付ける。長すぎれば、拡張子を残して縮める。
fn numbered(name: &OsStr, n: usize) -> std::ffi::OsString {
    let name = name.to_string_lossy();
    let (stem, ext) = name.rsplit_once('.').unwrap_or((&name, ""));
    let mut tail = if n > 1 { format!(" ({n})") } else { String::new() };
    if !ext.is_empty() {
        let _ = write!(tail, ".{ext}");
    }
    let mut end = stem.len().min(MAX_NAME.saturating_sub(tail.len()));
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{tail}", &stem[..end]).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn マウントの場所を読む() {
        let info = "22 1 0:20 / / rw - btrfs /dev/a rw\n\
                    23 22 0:21 / /mnt/私の\\040盤 rw - ntfs3 /dev/b rw\n"
            .as_bytes();
        let mounts = mount_points(info);
        assert_eq!(mounts, [Path::new("/"), Path::new("/mnt/私の 盤")]);
        assert_eq!(mount_of(Path::new("/mnt/私の 盤/画像/a.png"), &mounts), mounts[1]);
        assert_eq!(mount_of(Path::new("/mnt/私の 盤2/a.png"), &mounts), mounts[0]);
    }

    #[test]
    fn 名前と符号() {
        assert_eq!(encode(Path::new("/a b/画.png")), "/a%20b/%E7%94%BB.png");
        assert_eq!(numbered(OsStr::new("a.png"), 1), "a.png");
        assert_eq!(numbered(OsStr::new("a.png"), 3), "a (3).png");
        let long = format!("{}.png", "画".repeat(83));
        let short = numbered(OsStr::new(&long), 2);
        assert!(short.len() <= MAX_NAME && short.to_string_lossy().ends_with("画 (2).png"));
    }
}
