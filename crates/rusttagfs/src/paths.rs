//! DBなどの置き場所。

use std::env;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// `~/.local/share/rusttagfs/<元フォルダのハッシュ>/`。`source` は正規化したパス。
pub fn data_dir(source: &Path) -> Result<PathBuf, String> {
    let absolute = |name| env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let base = absolute("XDG_DATA_HOME")
        .or_else(|| Some(absolute("HOME")?.join(".local/share")))
        .ok_or("環境変数 HOME が設定されていません")?;
    let hash = blake3::hash(source.as_os_str().as_bytes()).to_hex();
    Ok(base.join("rusttagfs").join(&hash[..16]))
}
