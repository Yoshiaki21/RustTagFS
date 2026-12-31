//! `タグあり`・`タグなし` と並べて見せる、自分で決めたフォルダ（`.conf/tree.toml`）。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tagfs_meta::{Format, TEMP_PREFIX};
use toml_edit::{Document, DocumentMut, Item, Value};
use unicode_normalization::UnicodeNormalization;

use crate::names::caseless;
use crate::tags::{self, TagName};
use crate::{TAGGED, UNTAGGED};

/// 設定を置く、元フォルダの直下のフォルダ
pub const CONF_DIR: &str = ".conf";
const FILE: &str = "tree.toml";

pub type PlaceId = u32;
/// 番号の上限。inode の桁に収める（`Node::number`）
pub(crate) const MAX_PLACES: u32 = 1 << 23;

/// ツリーのフォルダ1つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    /// マウント先からのパス。区切りは `/`
    pub path: String,
    pub name: Arc<str>,
    pub parent: Option<PlaceId>,
    /// 名前順
    pub children: Vec<PlaceId>,
    /// 見せる画像のタグ。空なら、まとめるだけのフォルダ
    pub tags: Vec<TagName>,
}

impl Place {
    /// 複数のタグのどれかを持つ画像を見せるフォルダか。
    pub fn is_union(&self) -> bool {
        self.tags.len() > 1
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Tree {
    pub places: HashMap<PlaceId, Place>,
    /// 名前順
    pub roots: Vec<PlaceId>,
    /// 保存先のフォルダに使わないタグ
    pub exclude: Vec<TagName>,
    /// 書かれた内容が分からない。除くタグも分からないので、保存先を分けない
    pub unknown: bool,
    /// これまでに使った番号。inode に使うので、同じ場所には同じ番号を使い、ほかの場所には使い回さない
    ids: HashMap<String, PlaceId>,
}

/// `tree.toml` に書かれた内容。
#[derive(Debug, Default, PartialEq, Eq)]
struct Definition {
    folders: BTreeMap<String, Vec<TagName>>,
    exclude: Vec<TagName>,
}

pub(crate) fn file(root: &Path) -> PathBuf {
    root.join(CONF_DIR).join(FILE)
}

impl Tree {
    /// 読めなかったときのツリー。
    pub fn unreadable() -> Self {
        Self {
            unknown: true,
            ..Self::default()
        }
    }

    /// ファイルを読む。なければ、何も定義されていないものとする。番号は `before` から引き継ぐ。
    pub fn read(root: &Path, before: &Self) -> Result<Self, String> {
        let text = match fs::read_to_string(file(root)) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.to_string()),
        };
        Self::build(parse(&text)?, before)
    }

    fn build(d: Definition, before: &Self) -> Result<Self, String> {
        let mut out = Self {
            exclude: d.exclude,
            ids: before.ids.clone(),
            ..Self::default()
        };
        // パス順なので、親は必ず先に来る
        for (path, tags) in d.folders {
            let next = out.ids.len() as PlaceId + 1;
            let id = *out.ids.entry(path.clone()).or_insert(next);
            if id >= MAX_PLACES {
                return Err("フォルダが多すぎます".into());
            }
            let (parent, name) = match path.rsplit_once('/') {
                Some((p, n)) => (out.ids.get(p).copied(), n),
                None => (None, &*path),
            };
            let place = Place {
                name: name.into(),
                parent,
                children: Vec::new(),
                tags,
                path: path.clone(),
            };
            match parent.and_then(|p| out.places.get_mut(&p)) {
                Some(p) => p.children.push(id),
                None => out.roots.push(id),
            }
            out.places.insert(id, place);
        }
        Ok(out)
    }

    /// `parent`（`None` なら直下）の中のフォルダを名前で探す。
    pub fn find(&self, parent: Option<PlaceId>, name: &str) -> Option<PlaceId> {
        let same = |p: &str| match cfg!(windows) {
            true => caseless(p) == caseless(name),
            false => p == name,
        };
        let children = self.children(parent);
        children.iter().copied().find(|id| same(&self.places[id].name))
    }

    pub fn children(&self, parent: Option<PlaceId>) -> &[PlaceId] {
        match parent {
            None => &self.roots,
            Some(p) => self.places.get(&p).map_or(&[], |p| &p.children),
        }
    }

    /// 見せ方か、保存先の分け方が違うか。
    pub fn differs(&self, other: &Self) -> bool {
        (&self.places, &self.exclude, self.unknown) != (&other.places, &other.exclude, other.unknown)
    }

    /// タグの名前が変わった。
    pub fn rename_tag(&mut self, old: &str, new: &TagName) {
        let tags = self.places.values_mut().flat_map(|p| &mut p.tags);
        for t in tags.chain(&mut self.exclude).filter(|t| t.key() == old) {
            *t = new.clone();
        }
    }
}

/// 書かれた内容を調べる。エラーには行番号を付ける。
fn parse(text: &str) -> Result<Definition, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let doc = Document::parse(text).map_err(|e| e.to_string())?;
    let at = |span: Option<std::ops::Range<usize>>, e: String| match span {
        Some(s) => format!("{} 行目: {e}", text[..s.start].matches('\n').count() + 1),
        None => e,
    };
    let mut out = Definition::default();
    for (name, item) in doc.iter() {
        let table = item
            .as_table_like()
            .ok_or_else(|| at(item.span(), format!("{name} は、[{name}] の形で書いてください")))?;
        match name {
            "folders" => {
                let mut seen = HashSet::new();
                for (path, item) in table.iter() {
                    let span = || table.key(path).and_then(|k| k.span()).or_else(|| item.span());
                    let place = place(path).map_err(|e| at(span(), format!("「{path}」: {e}")))?;
                    if !seen.insert(caseless(&place)) {
                        return Err(at(
                            span(),
                            format!("「{path}」が2つあります（大文字小文字の違いは区別しません）"),
                        ));
                    }
                    let tags = tag_list(item, true).map_err(|e| at(span(), format!("「{path}」: {e}")))?;
                    out.folders.insert(place, tags);
                }
            }
            "storage" => {
                for (key, item) in table.iter() {
                    if key != "exclude" {
                        return Err(at(item.span(), format!("[storage] に {key} という項目はありません")));
                    }
                    out.exclude = tag_list(item, false).map_err(|e| at(item.span(), format!("exclude: {e}")))?;
                }
            }
            _ => return Err(at(item.span(), format!("[{name}] という項目はありません"))),
        }
    }
    // 書かれていない途中の階層を足す。表記の違いで、同じ場所が2つできないようにする
    let mut known: HashMap<String, String> = out.folders.keys().map(|p| (caseless(p), p.clone())).collect();
    for path in out.folders.keys().cloned().collect::<Vec<_>>() {
        for (end, _) in path.match_indices('/') {
            let parent = &path[..end];
            let same = known.entry(caseless(parent)).or_insert_with(|| parent.to_owned());
            if same != parent {
                return Err(format!(
                    "「{path}」の途中の「{parent}」は、「{same}」と大文字小文字だけが違います"
                ));
            }
            out.folders.entry(parent.to_owned()).or_default();
        }
    }
    Ok(out)
}

/// 場所の書き方を確かめ、NFC にそろえる。
fn place(path: &str) -> Result<String, String> {
    let path: String = path.nfc().collect();
    for name in path.split('/') {
        tags::check_folder(name)?;
        // 画像の名前と重ならないようにする
        if Format::from_extension(name).is_some() {
            return Err("画像の拡張子で終わる名前は使えません".into());
        }
    }
    let first = path.split('/').next().unwrap_or_default();
    if [TAGGED, UNTAGGED].contains(&first) {
        return Err(format!("{first} は、直下のフォルダの名前に使えません"));
    }
    if path.split('/').any(|n| n.len() > 255) {
        return Err("名前が長すぎます".into());
    }
    Ok(path)
}

fn tag_list(item: &Item, single: bool) -> Result<Vec<TagName>, String> {
    let text = |v: &Value| v.as_str().map(str::to_owned).ok_or("タグは \"\" で囲んでください");
    let names = match item.as_value() {
        Some(Value::Array(a)) => a.iter().map(text).collect::<Result<Vec<_>, _>>()?,
        Some(v @ Value::String(_)) if single => Some(text(v)?).into_iter().filter(|t| !t.is_empty()).collect(),
        _ if single => return Err("\"タグ\" か [\"タグ\", \"タグ\"] の形で書いてください".into()),
        _ => return Err("[\"タグ\", \"タグ\"] の形で書いてください".into()),
    };
    let mut out: Vec<TagName> = Vec::new();
    for n in names {
        let tag = TagName::parse(&n).map_err(|e| format!("タグ「{n}」: {e}"))?;
        if out.iter().all(|t| t.key() != tag.key()) {
            out.push(tag);
        }
    }
    Ok(out)
}

/// ファイルに書かれたタグの名前を変える。書き方やコメントは残す。書かれていなければ何もしない。
pub(crate) fn rename_in_file(root: &Path, old: &TagName, new: &TagName) -> Result<(), String> {
    let path = file(root);
    let text = match fs::read_to_string(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        r => r.map_err(|e| e.to_string())?,
    };
    let Some(text) = renamed(&text, old, new)? else {
        return Ok(());
    };
    let temp = path.with_file_name(format!("{TEMP_PREFIX}{FILE}"));
    let write = || {
        let mut f = fs::File::create(&temp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        tagfs_meta::replace(&temp, &path)
    };
    write().map_err(|e| {
        let _ = fs::remove_file(&temp);
        e.to_string()
    })
}

fn renamed(text: &str, old: &TagName, new: &TagName) -> Result<Option<String>, String> {
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(t) => ("\u{feff}", t),
        None => ("", text),
    };
    let mut doc: DocumentMut = body.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let mut changed = false;
    let mut change = |v: &mut Value| {
        if v.as_str()
            .is_some_and(|s| TagName::parse(s).is_ok_and(|t| t.key() == old.key()))
        {
            let decor = v.decor().clone();
            *v = new.as_str().into();
            *v.decor_mut() = decor;
            changed = true;
        }
    };
    for (_, item) in doc.iter_mut() {
        let Some(table) = item.as_table_like_mut() else {
            continue;
        };
        for (_, item) in table.iter_mut() {
            match item.as_value_mut() {
                Some(Value::Array(a)) => a.iter_mut().for_each(&mut change),
                Some(v) => change(v),
                None => {}
            }
        }
    }
    Ok(changed.then(|| format!("{bom}{doc}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
[folders]
"イラスト" = "イラスト"          # 絵
"イラスト/魔法少女" = "魔法少女"
"実写/実写-水着" = "実写水着"
"作品別" = ""
"アニメ調" = ["魔法少女", "水着", "魔法少女"]

[storage]
exclude = ["お気に入り"] # 分けない
"#;

    fn tag(s: &str) -> TagName {
        TagName::parse(s).unwrap()
    }

    #[test]
    fn 定義を読む() {
        let tree = Tree::build(parse(SAMPLE).unwrap(), &Tree::default()).unwrap();
        let at = |path: &str| {
            let mut now = None;
            for n in path.split('/') {
                now = Some(tree.find(now, n)?);
            }
            now.map(|id| (id, tree.places[&id].clone()))
        };
        assert_eq!(tree.roots.len(), 4);
        assert_eq!(at("イラスト/魔法少女").unwrap().1.tags, [tag("魔法少女")]);
        assert_eq!(at("実写/実写-水着").unwrap().1.tags, [tag("実写水着")]);
        // 書いていない途中の階層
        assert!(at("実写").unwrap().1.tags.is_empty() && at("作品別").unwrap().1.tags.is_empty());
        assert_eq!(at("アニメ調").unwrap().1.tags, [tag("魔法少女"), tag("水着")]);
        assert!(at("水着").is_none());
        assert_eq!(tree.exclude, [tag("お気に入り")]);
        // 書き直しても、同じ場所の番号は変わらず、なくなった番号は使い回さない
        let next = parse("[folders]\n\"新しい\" = \"x\"\n\"イラスト\" = \"y\"").unwrap();
        let next = Tree::build(next, &tree).unwrap();
        assert_eq!(next.find(None, "イラスト"), Some(at("イラスト").unwrap().0));
        assert!(!tree.places.contains_key(&next.find(None, "新しい").unwrap()));
        assert!(Tree::build(parse("").unwrap(), &tree).unwrap().roots.is_empty());
    }

    #[test]
    fn 書き間違いを行番号で知らせる() {
        for (line, text) in [
            (2, "[folders]\n\"タグあり\" = \"x\""),
            (3, "[folders]\n\"a\" = \"x\"\n\"A\" = \"y\""),
            (2, "[folders]\n\"a.png\" = \"x\""),
            (2, "[folders]\n\"a//b\" = \"x\""),
            (2, "[folders]\n\"con\" = \"x\""),
            (2, "[folders]\n\"末尾.\" = \"x\""),
            (2, "[folders]\n\"a\" = \"x/y\""),
            (2, "[folders]\n\"a\" = 1"),
            (2, "[storage]\nexclud = [\"x\"]"),
            (2, "[storage]\nexclude = \"x\""),
        ] {
            let e = parse(text).unwrap_err();
            assert!(e.starts_with(&format!("{line} 行目: ")), "{text}: {e}");
        }
        assert!(
            parse("[folders]\n\"a\" = \"x\"\n\"a\" = \"y\"")
                .unwrap_err()
                .contains("line 3")
        );
        assert!(parse("[folder]\n\"a\" = \"x\"").is_err());
        assert!(parse("[folders]\n\"Ab\" = \"x\"\n\"ab/c\" = \"y\"").is_err());
        assert!(parse("\u{feff}[folders]\n\"a\" = \"x\"").is_ok());
    }

    #[test]
    fn タグの名前だけを書き換える() {
        let to = |old, new| renamed(SAMPLE, &tag(old), &tag(new)).unwrap();
        let want = SAMPLE.replace("= \"魔法少女\"", "= \"魔女\"").replace(
            "[\"魔法少女\", \"水着\", \"魔法少女\"]",
            "[\"魔女\", \"水着\", \"魔女\"]",
        );
        assert_eq!(to("魔法少女", "魔女").unwrap(), want);
        assert_eq!(to("お気に入り", "好き").unwrap(), SAMPLE.replace("お気に入り", "好き"));
        assert_eq!(to("実写", "x"), None, "フォルダの名前は変えない");
    }
}
