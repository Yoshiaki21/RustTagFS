//! 設定ファイル（置き場所は `paths.rs`）。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

/// 書かれていない項目は初期値になる。
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// ExifTool の場所
    pub exiftool: PathBuf,
    pub log: Log,
    pub similar: Similar,
    /// Windows では、まだ使わない
    #[cfg_attr(windows, allow(dead_code))]
    pub thumbnails: Thumbnails,
    pub trash: Trash,
}

/// 似た画像の判定の境目。
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Similar {
    /// 似ているとみなす、知覚ハッシュの違いの上限（0〜256）
    pub candidate: u32,
    /// 同じ画像とみなす、区画の差の上限（0〜255）
    pub max: f32,
    /// 同じ画像とみなす、区画の色の偏りの上限（0〜255）
    pub shift: f32,
}

/// サムネイルを先に作っておくこと。
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[cfg_attr(windows, allow(dead_code))]
pub struct Thumbnails {
    pub enabled: bool,
    /// 長い辺の大きさ。128・256・512・1024 のどれか
    pub size: u32,
    /// 配る先に加える、ツリーのフォルダ
    pub places: Vec<String>,
}

/// `.trash/` の片付け。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Trash {
    /// 上書き保存の前の画像を残す日数。0なら自動では消さない
    pub overwritten_days: u32,
}

impl Trash {
    /// これより古いものを消す。`None` なら自動では消さない。
    pub fn age(self) -> Option<Duration> {
        (self.overwritten_days > 0).then(|| Duration::from_secs(u64::from(self.overwritten_days) * 24 * 60 * 60))
    }
}

/// ログファイルに書くもの。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Log {
    /// 重複をまとめたこと
    pub duplicates: bool,
    /// ExifTool で書いたこと
    pub exiftool: bool,
    /// ファイル操作の細かい記録。偽でも、ゴミ箱への移動など大事なものは残す
    pub operations: bool,
    /// 警告とエラー
    pub errors: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            exiftool: "exiftool".into(),
            log: Log::default(),
            similar: Similar::default(),
            thumbnails: Thumbnails::default(),
            trash: Trash::default(),
        }
    }
}

impl Default for Similar {
    fn default() -> Self {
        Self {
            candidate: 32,
            max: 13.0,
            shift: 7.0,
        }
    }
}

impl Default for Thumbnails {
    fn default() -> Self {
        Self {
            enabled: true,
            size: 256,
            places: Vec::new(),
        }
    }
}

impl Default for Trash {
    fn default() -> Self {
        Self { overwritten_days: 7 }
    }
}

impl Default for Log {
    fn default() -> Self {
        Self {
            duplicates: true,
            exiftool: true,
            operations: false,
            errors: true,
        }
    }
}

impl Config {
    /// `given` は引数で指定された場所。指定がなければ `usual` を読み、それもなければ初期値を使う。
    pub fn load(given: Option<&Path>, usual: &Path) -> Result<Self, String> {
        let path = given.unwrap_or(usual);
        let text = match fs::read_to_string(path) {
            Err(e) if given.is_none() && e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            r => r.map_err(|e| format!("設定ファイル {} を読めません: {e}", path.display()))?,
        };
        let config: Self =
            toml::from_str(&text).map_err(|e| format!("設定ファイル {} に誤りがあります: {e}", path.display()))?;
        if !matches!(config.thumbnails.size, 128 | 256 | 512 | 1024) {
            return Err(format!(
                "設定ファイル {} に誤りがあります: thumbnails の size は、128・256・512・1024 のどれかにしてください",
                path.display()
            ));
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 設定を読む() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(Config::load(None, &path).unwrap(), Config::default());
        assert!(
            Config::load(Some(&path), &path).is_err(),
            "指定されたファイルがなければエラー"
        );
        fs::write(&path, "exiftool = '/opt/exiftool'\n[log]\noperations = true\n").unwrap();
        let c = Config::load(None, &path).unwrap();
        assert_eq!(c.exiftool, Path::new("/opt/exiftool"));
        assert!(c.log.operations && c.log.errors);
        assert_eq!(c.trash.age(), Some(Duration::from_secs(604_800)));
        assert_eq!(Trash { overwritten_days: 0 }.age(), None, "0なら自動では消さない");
        fs::write(&path, "[thumbnails]\nsize = 300\n").unwrap();
        assert!(Config::load(None, &path).unwrap_err().contains("size"));
        fs::write(&path, "[log]\noperation = true\n").unwrap();
        assert!(Config::load(None, &path).unwrap_err().contains("operation"));
    }

    #[test]
    fn 見本は初期値と同じ() {
        let sample = include_str!("../../../docs/config.toml");
        assert_eq!(toml::from_str::<Config>(sample).unwrap(), Config::default());
    }
}
