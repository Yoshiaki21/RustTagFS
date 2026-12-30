//! DB・設定・ログの置き場所。

use std::env;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// 環境変数で変えられる置き場所（XDG Base Directory）。
fn base(name: &str, usual: &str) -> Result<PathBuf, String> {
    let absolute = |name| env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let base = absolute(name)
        .or_else(|| Some(absolute("HOME")?.join(usual)))
        .ok_or("環境変数 HOME が設定されていません")?;
    Ok(base.join("rusttagfs"))
}

/// `~/.local/share/rusttagfs/<元フォルダのハッシュ>/`。`source` は正規化したパス。
pub fn data_dir(source: &Path) -> Result<PathBuf, String> {
    let hash = blake3::hash(source.as_os_str().as_bytes()).to_hex();
    Ok(base("XDG_DATA_HOME", ".local/share")?.join(&hash[..16]))
}

pub fn config_file() -> Result<PathBuf, String> {
    Ok(base("XDG_CONFIG_HOME", ".config")?.join("config.toml"))
}

pub fn log_dir() -> Result<PathBuf, String> {
    base("XDG_STATE_HOME", ".local/state")
}
