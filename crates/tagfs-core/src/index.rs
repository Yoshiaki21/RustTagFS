//! メモリ上の索引。一覧や検索は、ファイルにもDBにも触らずにここだけで答える。

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use crate::names::fold;

pub type ImageId = i64;
pub type TagId = i64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// 元フォルダからの相対パス
    pub path: PathBuf,
    /// 仮想フォルダでの名前。全体で一意
    pub name: Arc<str>,
    pub size: u64,
    /// 元ファイルの更新時刻（1970年からのナノ秒）
    pub mtime: i64,
    /// 仮想フォルダで見せる更新日時（`rusttagfs:ImageDate`）。なければ `mtime` を見せる
    pub image_date: Option<i64>,
    /// タグ。付いた順
    pub tags: Vec<TagId>,
    /// 規則外のタグを持つか。タグがほかになくても `タグなし` に出さない
    pub has_other_tags: bool,
}

impl Image {
    pub fn is_untagged(&self) -> bool {
        self.tags.is_empty() && !self.has_other_tags
    }

    pub fn shown_time(&self) -> i64 {
        self.image_date.unwrap_or(self.mtime)
    }
}

/// 仮想フォルダ1つ分の、名前順に並んだ表。
#[derive(Debug, Default)]
pub struct Folder {
    entries: Vec<(Arc<str>, ImageId)>,
    /// 起動してから中身が変わった時刻
    changed: Option<SystemTime>,
}

impl Folder {
    pub fn get(&self, name: &str) -> Option<ImageId> {
        self.find(name).ok().map(|i| self.entries[i].1)
    }

    pub fn entries(&self) -> &[(Arc<str>, ImageId)] {
        &self.entries
    }

    pub fn changed(&self) -> Option<SystemTime> {
        self.changed
    }

    fn find(&self, name: &str) -> Result<usize, usize> {
        self.entries.binary_search_by(|(n, _)| (**n).cmp(name))
    }

    fn insert(&mut self, name: Arc<str>, id: ImageId) {
        if let Err(i) = self.find(&name) {
            self.entries.insert(i, (name, id));
            self.changed = Some(SystemTime::now());
        }
    }

    fn remove(&mut self, name: &str) {
        if let Ok(i) = self.find(name) {
            self.entries.remove(i);
            self.changed = Some(SystemTime::now());
        }
    }
}

#[derive(Debug)]
struct Tag {
    name: Arc<str>,
    folder: Folder,
}

#[derive(Debug, Default)]
pub struct Index {
    images: HashMap<ImageId, Image>,
    tags: HashMap<TagId, Tag>,
    /// 比較用の値 → タグ
    keys: HashMap<String, TagId>,
    /// 表示名（`fold` した値） → 画像
    names: HashMap<Arc<str>, ImageId>,
    untagged: Folder,
}

impl Index {
    /// 起動時にまとめて作る。1枚ずつ足すより速い。
    pub(crate) fn build(tags: Vec<(TagId, String, String)>, images: HashMap<ImageId, Image>) -> Self {
        let mut index = Self::default();
        for (id, name, key) in tags {
            index.add_tag(id, &name, key);
        }
        for (id, image) in &images {
            for tag in &image.tags {
                if let Some(t) = index.tags.get_mut(tag) {
                    t.folder.entries.push((image.name.clone(), *id));
                }
            }
            if image.is_untagged() {
                index.untagged.entries.push((image.name.clone(), *id));
            }
        }
        let folders = index.tags.values_mut().map(|t| &mut t.folder);
        folders
            .chain([&mut index.untagged])
            .for_each(|f| f.entries.sort_unstable());
        index.names = images.iter().map(|(id, i)| (key(&i.name), *id)).collect();
        index.images = images;
        index
    }

    pub fn image(&self, id: ImageId) -> Option<&Image> {
        self.images.get(&id)
    }

    /// 表示名から画像を探す。表示名は全体で一意。Windows では大文字小文字を区別しない。
    pub fn image_named(&self, name: &str) -> Option<ImageId> {
        self.names.get(&*fold(name)).copied()
    }

    /// 画像の一覧（順不同）。
    pub fn images(&self) -> impl Iterator<Item = (ImageId, &Image)> {
        self.images.iter().map(|(id, i)| (*id, i))
    }

    pub fn image_count(&self) -> usize {
        self.images.len()
    }

    /// タグ名からタグを探す。大文字小文字の違いは無視する。
    pub fn tag(&self, name: &str) -> Option<TagId> {
        self.keys.get(&crate::TagName::parse(name).ok()?.key()).copied()
    }

    /// タグの一覧（順不同）。画像が1枚もないタグも含む。
    pub fn tags(&self) -> impl Iterator<Item = (TagId, &Arc<str>)> {
        self.tags.iter().map(|(id, t)| (*id, &t.name))
    }

    pub fn tag_name(&self, id: TagId) -> Option<&Arc<str>> {
        self.tags.get(&id).map(|t| &t.name)
    }

    pub fn tag_folder(&self, id: TagId) -> Option<&Folder> {
        self.tags.get(&id).map(|t| &t.folder)
    }

    pub fn untagged(&self) -> &Folder {
        &self.untagged
    }

    pub fn add_tag(&mut self, id: TagId, name: &str, key: String) {
        self.keys.insert(key, id);
        self.tags.insert(
            id,
            Tag {
                name: name.into(),
                folder: Folder::default(),
            },
        );
    }

    /// タグの名前を変える。
    pub fn rename_tag(&mut self, id: TagId, name: &str, key: String) {
        if let Some(t) = self.tags.get_mut(&id) {
            t.name = name.into();
            self.keys.retain(|_, v| *v != id);
            self.keys.insert(key, id);
        }
    }

    /// 画像が1枚もなくなったタグを消す。
    pub fn remove_tag(&mut self, id: TagId) {
        self.tags.remove(&id);
        self.keys.retain(|_, v| *v != id);
    }

    /// ファイルを書き換えた後の大きさと更新時刻を入れる。名前とタグは変わらないので、表は直さなくてよい。
    pub fn rewritten(&mut self, id: ImageId, size: u64, mtime: i64) {
        if let Some(i) = self.images.get_mut(&id) {
            i.size = size;
            i.mtime = mtime;
        }
    }

    /// 画像を追加または置き換える。関係するフォルダの表も直す。
    pub fn put(&mut self, id: ImageId, image: Image) {
        self.remove(id);
        for tag in &image.tags {
            if let Some(t) = self.tags.get_mut(tag) {
                t.folder.insert(image.name.clone(), id);
            }
        }
        if image.is_untagged() {
            self.untagged.insert(image.name.clone(), id);
        }
        self.names.insert(key(&image.name), id);
        self.images.insert(id, image);
    }

    pub fn remove(&mut self, id: ImageId) -> Option<Image> {
        let image = self.images.remove(&id)?;
        for tag in &image.tags {
            if let Some(t) = self.tags.get_mut(tag) {
                t.folder.remove(&image.name);
            }
        }
        self.untagged.remove(&image.name);
        self.names.remove(&*fold(&image.name));
        Some(image)
    }
}

fn key(name: &Arc<str>) -> Arc<str> {
    match fold(name) {
        Cow::Borrowed(_) => name.clone(),
        Cow::Owned(s) => s.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(name: &str, tags: &[TagId]) -> Image {
        Image {
            path: name.into(),
            name: name.into(),
            size: 1,
            mtime: 5,
            image_date: None,
            tags: tags.to_vec(),
            has_other_tags: false,
        }
    }

    fn names(f: &Folder) -> Vec<&str> {
        f.entries().iter().map(|(n, _)| &**n).collect()
    }

    #[test]
    fn まとめて作っても1枚ずつ足しても同じ() {
        let tags = || vec![(1, "海".into(), "海".into()), (2, "Sky".into(), "sky".into())];
        let images = [
            (10, image("b.png", &[1, 2])),
            (11, image("a.png", &[1])),
            (12, image("c.png", &[])),
        ];
        let built = Index::build(tags(), images.iter().cloned().collect());
        let mut added = Index::build(tags(), HashMap::new());
        images.iter().for_each(|(id, i)| added.put(*id, i.clone()));
        for index in [&built, &added] {
            assert_eq!(names(index.tag_folder(1).unwrap()), ["a.png", "b.png"]);
            assert_eq!(names(index.tag_folder(index.tag("SKY").unwrap()).unwrap()), ["b.png"]);
            assert_eq!(names(index.untagged()), ["c.png"]);
            assert_eq!(index.tag_folder(1).unwrap().get("a.png"), Some(11));
        }
        // タグを付け替えると、元のフォルダから消える
        added.put(10, image("b.png", &[]));
        assert_eq!(names(added.tag_folder(1).unwrap()), ["a.png"]);
        assert_eq!(names(added.untagged()), ["b.png", "c.png"]);
        added.remove(11);
        assert!(added.tag_folder(1).unwrap().entries().is_empty());
        assert_eq!(added.tags().count(), 2);
    }

    #[test]
    fn 仮想フォルダをたどる() {
        use crate::{Attr, FolderId, Node};
        let mut index = Index::build(
            vec![(1, "海".into(), "海".into()), (2, "Sky".into(), "sky".into())],
            HashMap::new(),
        );
        index.put(
            10,
            Image {
                image_date: Some(7),
                ..image("a.png", &[1, 2])
            },
        );
        let tagged = index.lookup(Node::Root, crate::TAGGED).unwrap();
        let sea = index.lookup(tagged, "海").unwrap();
        let sky = index.lookup(tagged, "Sky").unwrap();
        // 大文字小文字の違いを受け付けるのは Windows だけ
        assert_eq!(index.lookup(tagged, "sky"), cfg!(windows).then_some(sky));
        let upper = index.lookup(sea, "A.PNG");
        assert_eq!(upper, cfg!(windows).then(|| index.lookup(sea, "a.png").unwrap()));
        assert_eq!(index.lookup(Node::Root, "海"), None);
        // 同じ画像でも、フォルダごとに別のもの
        let (a, b) = (index.lookup(sea, "a.png").unwrap(), index.lookup(sky, "a.png").unwrap());
        assert_ne!(a, b);
        assert_eq!((a.parent(), sea.parent()), (sea, tagged));
        assert_eq!(index.attr(a), Some(Attr::Image { size: 1, mtime: 7 }));
        assert_eq!(index.attr(Node::Image(FolderId::Untagged, 10)), index.attr(a));
        assert_eq!(index.attr(Node::Image(FolderId::Untagged, 11)), None);
        assert_eq!(index.attr(Node::Folder(FolderId::Tag(9))), None);
        let names = |n| {
            index
                .list(n)
                .unwrap()
                .iter()
                .map(|e| e.name.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            (names(Node::Root), names(tagged)),
            (
                vec!["タグあり".into(), "タグなし".into()],
                vec!["Sky".into(), "海".into()]
            )
        );
        assert!(index.list(a).is_none());
    }

    #[test]
    fn 規則外のタグしかない画像はタグなしに出さない() {
        let mut index = Index::default();
        index.put(
            1,
            Image {
                has_other_tags: true,
                ..image("a.png", &[])
            },
        );
        assert!(index.untagged().entries().is_empty());
        assert_eq!(index.image_count(), 1);
    }
}
