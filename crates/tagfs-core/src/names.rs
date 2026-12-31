//! 表示名の割り当て。

/// ファイル名の上限（Linux）
const MAX_BYTES: usize = 255;

use std::borrow::Cow;

use crate::is_target;

/// 表示名を比べるための値。Windows では、大文字小文字だけが違う名前を同じものとみなす。
pub(crate) fn fold(name: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        Cow::Owned(caseless(name))
    } else {
        Cow::Borrowed(name)
    }
}

/// 大文字小文字の違いをなくした名前。どちらの OS でも同じ値になる。
///
/// Windows と同じように、1文字が1文字に対応する場合だけ大文字にする（`ß` は `SS` にしない）。
pub(crate) fn caseless(name: &str) -> String {
    let one = |c: char| {
        let mut up = c.to_uppercase();
        match (up.next(), up.next()) {
            (Some(u), None) => u,
            _ => c,
        }
    };
    name.chars().map(one).collect()
}

/// `wanted` が使われていれば ` (2)`、` (3)` … を付けて、空いている名前を返す。
pub(crate) fn unique(wanted: &str, used: impl Fn(&str) -> bool) -> String {
    if !used(wanted) {
        return wanted.to_owned();
    }
    let (stem, ext) = wanted
        .rsplit_once('.')
        .map_or((wanted, String::new()), |(s, e)| (s, format!(".{e}")));
    let mut n = 2u64;
    loop {
        let tail = format!(" ({n}){ext}");
        let mut end = stem.len().min(MAX_BYTES.saturating_sub(tail.len()));
        while !stem.is_char_boundary(end) {
            end -= 1;
        }
        let name = format!("{}{tail}", &stem[..end]);
        if !used(&name) {
            return name;
        }
        n += 1;
    }
}

/// 書き込み中の仮の名前か。`name.jpg.part` のように画像の名前に別の文字が続くものと、`.` で始まるもの。
pub(crate) fn is_temporary(name: &str) -> bool {
    // Dolphin の表示設定と、ゴミ箱のフォルダは受け付けない
    if matches!(name, ".directory" | ".hidden") || name.starts_with(".Trash") {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    let inside = |ext: &str| {
        lower
            .match_indices(ext)
            .any(|(i, _)| i > 0 && i + ext.len() < lower.len())
    };
    name.starts_with('.') || (!is_target(name) && [".png", ".jpg", ".jpeg", ".jxl"].iter().any(|e| inside(e)))
}

/// 名前の前に `prefix` を付ける。長すぎれば、拡張子を残して元の名前を縮める。
pub(crate) fn prefixed(prefix: &str, name: &str) -> String {
    let (stem, ext) = name
        .rsplit_once('.')
        .map_or((name, String::new()), |(s, e)| (s, format!(".{e}")));
    let mut end = stem.len().min(MAX_BYTES.saturating_sub(prefix.len() + ext.len()));
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{prefix}{}{ext}", &stem[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 番号を付ける() {
        let used = ["a.jpg", "a (2).jpg"];
        assert_eq!(unique("a.jpg", |n| used.contains(&n)), "a (3).jpg");
        assert_eq!(unique("b.jpg", |n| used.contains(&n)), "b.jpg");
    }

    #[test]
    fn 名前を比べる() {
        assert_eq!(caseless("aé海ß.Png"), "AÉ海ß.PNG");
        assert_eq!(fold("a.png") == fold("A.PNG"), cfg!(windows));
    }

    #[test]
    fn 仮の名前() {
        for n in [
            "a.jpg.part",
            "a.PNG_exiftool_tmp",
            ".a.jpg",
            ".goutputstream-X",
            "a.png.x.y",
        ] {
            assert!(is_temporary(n), "{n}");
        }
        for n in [
            "a.jpg",
            "a.jpg.png",
            "a.txt",
            "folder.jpg",
            ".directory",
            ".Trash-1000",
            "png",
        ] {
            assert!(!is_temporary(n), "{n}");
        }
    }

    #[test]
    fn 長い名前は上限に収める() {
        let long = format!("{}.jpg", "あ".repeat(83));
        let name = unique(&long, |n| n == long);
        assert!(name.len() <= 255 && name.ends_with("あ (2).jpg"));
        let name = prefixed("0123456789_", &long);
        assert!(name.len() <= 255 && name.starts_with("0123456789_あ") && name.ends_with("あ.jpg"));
    }
}
