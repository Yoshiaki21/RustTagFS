//! 表示名の割り当て。

/// ファイル名の上限（Linux）
const MAX_BYTES: usize = 255;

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
    fn 長い名前は上限に収める() {
        let long = format!("{}.jpg", "あ".repeat(83));
        let name = unique(&long, |n| n == long);
        assert!(name.len() <= 255 && name.ends_with("あ (2).jpg"));
        let name = prefixed("0123456789_", &long);
        assert!(name.len() <= 255 && name.starts_with("0123456789_あ") && name.ends_with("あ.jpg"));
    }
}
