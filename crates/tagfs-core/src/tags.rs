//! タグ名の規則。

use std::fmt;

use unicode_normalization::UnicodeNormalization;

const MAX_UTF16: usize = 64;
const FORBIDDEN: &[char] = &['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
const RESERVED: &[&str] = &["タグなし", "tag", "_internal", "_reserved", "con", "prn", "aux", "nul"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TagError {
    #[error("タグが空です")]
    Empty,
    #[error("タグは{MAX_UTF16}文字以内にしてください")]
    TooLong,
    #[error("タグに \\ / : * ? \" < > | と制御文字は使えません")]
    Forbidden,
    #[error("ドットで始まるタグは使えません")]
    LeadingDot,
    #[error("予約された名前です")]
    Reserved,
}

/// 規則に合うと確かめたタグ名。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TagName(String);

impl TagName {
    pub fn parse(input: &str) -> Result<Self, TagError> {
        let name: String = input.trim().nfc().collect();
        if name.is_empty() {
            return Err(TagError::Empty);
        }
        if name.starts_with('.') {
            return Err(TagError::LeadingDot);
        }
        if name.contains(|c: char| FORBIDDEN.contains(&c) || c.is_control()) {
            return Err(TagError::Forbidden);
        }
        if name.encode_utf16().count() > MAX_UTF16 {
            return Err(TagError::TooLong);
        }
        let key = fold(&name);
        let port = |p| {
            key.strip_prefix(p)
                .is_some_and(|n: &str| matches!(n.as_bytes(), [b'1'..=b'9']))
        };
        if RESERVED.contains(&key.as_str()) || port("com") || port("lpt") {
            return Err(TagError::Reserved);
        }
        Ok(Self(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 同じタグかどうかを比べるための値。大文字小文字の違いをなくしたもの。
    pub fn key(&self) -> String {
        fold(&self.0)
    }
}

impl fmt::Display for TagName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn fold(s: &str) -> String {
    // str::to_lowercase は語末のギリシャ文字だけ変換が違うので、1文字ずつ変換する
    s.chars().flat_map(char::to_lowercase).collect()
}

/// 画像に入っていた値を、使えるタグと規則外の値に分ける。同じタグは1つにまとめる。
pub(crate) fn split(subjects: &[String]) -> (Vec<TagName>, Vec<String>) {
    let mut tags: Vec<TagName> = Vec::new();
    let mut others = Vec::new();
    for s in subjects {
        match TagName::parse(s) {
            Ok(t) if tags.iter().any(|x| x.key() == t.key()) => {}
            Ok(t) => tags.push(t),
            Err(_) => others.push(s.clone()),
        }
    }
    (tags, others)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 使えるタグ() {
        for (input, want) in [
            ("  風景 ", "風景"),
            ("か\u{3099}", "が"),
            ("🌊海", "🌊海"),
            ("com10", "com10"),
        ] {
            assert_eq!(TagName::parse(input).unwrap().as_str(), want);
        }
    }

    #[test]
    fn 使えないタグ() {
        let long = "🌊".repeat(33);
        for (input, want) in [
            ("　 ", TagError::Empty),
            (".a", TagError::LeadingDot),
            ("a/b", TagError::Forbidden),
            ("a\0b", TagError::Forbidden),
            ("タグなし", TagError::Reserved),
            ("TAG", TagError::Reserved),
            ("Com1", TagError::Reserved),
            ("lpt9", TagError::Reserved),
            (long.as_str(), TagError::TooLong),
        ] {
            assert_eq!(TagName::parse(input), Err(want), "{input:?}");
        }
        assert!(TagName::parse(&"🌊".repeat(32)).is_ok());
    }

    #[test]
    fn 大文字小文字だけの違いは同じタグ() {
        let v = ["Sea", "SEA", "a:b", "ＳＥＡ"].map(String::from);
        let (tags, others) = split(&v);
        assert_eq!(tags.iter().map(TagName::as_str).collect::<Vec<_>>(), ["Sea", "ＳＥＡ"]);
        assert_eq!(others, ["a:b"]);
    }
}
