//! 設定・ログの置き場所と、パスの見せ方。DBは元フォルダの中に置く（`tagfs_core::db_dir`）。

use std::borrow::Cow;
use std::env;
use std::path::{Path, PathBuf};

fn absolute(name: &str) -> Option<PathBuf> {
    env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// 環境変数で変えられる置き場所（XDG Base Directory）。
#[cfg(not(windows))]
fn base(name: &str, usual: &str) -> Result<PathBuf, String> {
    let base = absolute(name)
        .or_else(|| Some(absolute("HOME")?.join(usual)))
        .ok_or("環境変数 HOME が設定されていません")?;
    Ok(base.join("rusttagfs"))
}

#[cfg(windows)]
fn base(name: &str) -> Result<PathBuf, String> {
    let base = absolute(name).ok_or_else(|| format!("環境変数 {name} が設定されていません"))?;
    Ok(base.join("rusttagfs"))
}

/// 元フォルダについての、この PC での記録の置き場所。前の版は、ここに DB を置いていた。
///
/// `~/.local/share/rusttagfs/<元フォルダのハッシュ>/`。`source` は正規化したパス。
#[cfg(not(windows))]
pub fn data_dir(source: &Path) -> Result<PathBuf, String> {
    let hash = blake3::hash(source.as_os_str().as_encoded_bytes()).to_hex();
    Ok(base("XDG_DATA_HOME", ".local/share")?.join(&hash[..16]))
}

/// 元フォルダについての、この PC での記録の置き場所。前の版は、ここに DB を置いていた。
///
/// `%LOCALAPPDATA%\rusttagfs\<元フォルダのハッシュ>\`。`source` は正規化したパス。
#[cfg(windows)]
pub fn data_dir(source: &Path) -> Result<PathBuf, String> {
    let hash = blake3::hash(plain(&key(source).to_string_lossy()).as_bytes()).to_hex();
    Ok(base("LOCALAPPDATA")?.join(&hash[..16]))
}

/// ほかのソフトとも共有する、消えてもよいものの置き場所。
#[cfg(not(windows))]
pub fn cache_home() -> Result<PathBuf, String> {
    absolute("XDG_CACHE_HOME")
        .or_else(|| Some(absolute("HOME")?.join(".cache")))
        .ok_or_else(|| "環境変数 HOME が設定されていません".into())
}

pub fn config_file() -> Result<PathBuf, String> {
    #[cfg(not(windows))]
    let dir = base("XDG_CONFIG_HOME", ".config")?;
    #[cfg(windows)]
    let dir = base("APPDATA")?;
    Ok(dir.join("config.toml"))
}

pub fn log_dir() -> Result<PathBuf, String> {
    #[cfg(not(windows))]
    return base("XDG_STATE_HOME", ".local/state");
    #[cfg(windows)]
    Ok(base("LOCALAPPDATA")?.join("logs"))
}

/// 同じ場所かどうかを比べるための形。Windows では大文字小文字を区別しない。
pub fn key(path: &Path) -> Cow<'_, Path> {
    if cfg!(windows) {
        PathBuf::from(path.to_string_lossy().to_lowercase()).into()
    } else {
        path.into()
    }
}

/// 画面・ログに出す形。正規化したパスに Windows が付ける `\\?\` を外す。
///
/// 長いパスや特殊な名前を扱えるように、内部では付けたまま使う。
pub fn plain(text: &str) -> Cow<'_, str> {
    if cfg!(windows) && text.contains(r"\\?\") {
        text.replace(r"\\?\UNC\", r"\\").replace(r"\\?\", "").into()
    } else {
        text.into()
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn 大文字小文字の違いは同じ場所とみなす() {
        let dir = |p: &str| data_dir(Path::new(p)).unwrap();
        assert_eq!(dir(r"\\?\D:\画像\A"), dir(r"\\?\d:\画像\a"));
        assert_ne!(dir(r"\\?\D:\画像\A"), dir(r"\\?\D:\画像\B"));
    }

    #[test]
    fn 表示では正規化の印を外す() {
        assert_eq!(plain(r"\\?\D:\画像 → \\?\E:\新: 失敗"), r"D:\画像 → E:\新: 失敗");
        assert_eq!(plain(r"\\?\UNC\pc\画像"), r"\\pc\画像");
    }
}
