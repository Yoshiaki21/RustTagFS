//! メモリ上の索引。一覧や検索は、ファイルにもDBにも触らずにここだけで答える。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use crate::names::{self, fold};
use crate::thumbs::Feed;
use crate::tree::{PlaceId, Tree};
use crate::{FolderId, Node};

pub type ImageId = i64;
pub type TagId = i64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// 元フォルダからの相対パス
    pub path: PathBuf,
    /// `タグなし` での名前。タグのある画像では、実ファイルの名前と同じ
    pub name: Arc<str>,
    pub size: u64,
    /// 元ファイルの更新時刻（1970年からのナノ秒）
    pub mtime: i64,
    /// 仮想フォルダで見せる更新日時（`rusttagfs:ImageDate`）。なければ `mtime` を見せる
    pub image_date: Option<i64>,
    /// タグ。付いた順
    pub tags: Vec<TagId>,
    /// そのタグのフォルダでの名前。実ファイルの名前と違うものだけ
    pub names: BTreeMap<TagId, Arc<str>>,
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

    /// 実ファイルの名前。
    pub fn file_name(&self) -> String {
        file_name(&self.path)
    }

    /// `タグなし` かタグのフォルダでの名前。
    pub fn name_in(&self, folder: FolderId) -> &Arc<str> {
        match folder {
            FolderId::Tag(t) => self.names.get(&t).unwrap_or(&self.name),
            _ => &self.name,
        }
    }

    pub(crate) fn set_name(&mut self, folder: FolderId, name: Arc<str>) {
        match folder {
            FolderId::Tag(t) if name == self.name => {
                self.names.remove(&t);
            }
            FolderId::Tag(t) => {
                self.names.insert(t, name);
            }
            _ => self.name = name,
        }
    }

    /// タグを付ける。既に付いていれば、名前だけを変える。
    pub(crate) fn add_tag(&mut self, tag: TagId, name: Arc<str>) {
        if !self.tags.contains(&tag) {
            if self.tags.is_empty() {
                self.name = self.file_name().into();
            }
            self.tags.push(tag);
        }
        self.set_name(FolderId::Tag(tag), name);
    }

    pub(crate) fn drop_tag(&mut self, tag: TagId) {
        self.tags.retain(|t| *t != tag);
        self.names.remove(&tag);
    }

    /// 実ファイルの場所を変える。それぞれのフォルダで見せる名前は変えない。
    pub(crate) fn set_path_only(&mut self, path: PathBuf) {
        let file: Arc<str> = file_name(&path).into();
        self.path = path;
        if self.tags.is_empty() || file == self.name {
            return;
        }
        let shown: Vec<_> = self
            .tags
            .iter()
            .map(|t| (*t, self.name_in(FolderId::Tag(*t)).clone()))
            .collect();
        self.name = file;
        for (t, name) in shown {
            self.set_name(FolderId::Tag(t), name);
        }
    }

    /// 元フォルダで移動・改名されたときの画像。自分で変えていない名前は、新しいファイル名に合わせる。
    pub(crate) fn moved_to(&self, path: &Path) -> Self {
        let file = file_name(path);
        let mut new = self.clone();
        // フォルダだけが変わったなら、付いていた番号もそのままにする
        if self.file_name() != file {
            new.name = file.into();
            let name = new.name.clone();
            new.names.retain(|_, n| *n != name);
        }
        new.path = path.to_owned();
        new
    }
}

pub(crate) fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// 仮想フォルダ1つ分の、名前順に並んだ表。
#[derive(Debug, Default)]
pub struct Folder {
    entries: Vec<(Arc<str>, ImageId)>,
    /// 大文字小文字の違いをなくした名前 → 画像。Windows でだけ使う
    folded: HashMap<String, ImageId>,
    /// 起動してから中身が変わった時刻
    changed: Option<SystemTime>,
}

/// まだないタグのフォルダの中身。
static EMPTY: std::sync::LazyLock<Folder> = std::sync::LazyLock::new(Folder::default);

impl Folder {
    fn build(mut entries: Vec<(Arc<str>, ImageId)>) -> Self {
        entries.sort_unstable();
        let folded = match cfg!(windows) {
            true => entries.iter().map(|(n, id)| (fold(n).into_owned(), *id)).collect(),
            false => HashMap::new(),
        };
        Self {
            entries,
            folded,
            changed: None,
        }
    }

    /// 名前から画像を探す。Windows では大文字小文字を区別しない。
    pub fn get(&self, name: &str) -> Option<ImageId> {
        if cfg!(windows) {
            return self.folded.get(&*fold(name)).copied();
        }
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
            if cfg!(windows) {
                self.folded.insert(fold(&name).into_owned(), id);
            }
            self.entries.insert(i, (name, id));
            self.changed = Some(SystemTime::now());
        }
    }

    fn remove(&mut self, name: &str, id: ImageId) {
        if let Ok(i) = self.find(name)
            && self.entries[i].1 == id
        {
            if cfg!(windows) {
                self.folded.remove(&*fold(name));
            }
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

/// 複数のタグのどれかを持つ画像を見せるフォルダの中身。
#[derive(Debug, Default)]
struct Union {
    folder: Folder,
    /// 画像 → 本来の名前と、見せている名前。重なったときだけ違う。番号は、本来の名前が変わるまで変えない
    shown: HashMap<ImageId, (Arc<str>, Arc<str>)>,
}

impl Union {
    /// `name` が `None` なら外す。一覧から消えた名前を返す。
    fn set(&mut self, id: ImageId, name: Option<&Arc<str>>) -> Option<Arc<str>> {
        if name.is_some() && self.shown.get(&id).map(|(n, _)| n) == name {
            return None;
        }
        let old = self.shown.remove(&id).map(|(_, old)| old);
        if let Some(old) = &old {
            self.folder.remove(old, id);
        }
        if let Some(name) = name {
            let shown: Arc<str> = names::unique(name, |n| self.folder.get(n).is_some()).into();
            self.folder.insert(shown.clone(), id);
            self.shown.insert(id, (name.clone(), shown));
        }
        old
    }
}

#[derive(Debug, Default)]
pub struct Index {
    images: HashMap<ImageId, Image>,
    tags: HashMap<TagId, Tag>,
    /// 比較用の値 → タグ
    keys: HashMap<String, TagId>,
    untagged: Folder,
    pub(crate) tree: Tree,
    /// ツリーのフォルダのタグ。まだないタグは入らない。並びは書かれた順
    place_tags: HashMap<PlaceId, Vec<TagId>>,
    /// タグ → それを見せるツリーのフォルダ
    tag_places: HashMap<TagId, Vec<PlaceId>>,
    unions: HashMap<PlaceId, Union>,
    /// 保存先のフォルダに使わないタグ
    excluded: HashSet<TagId>,
    /// 複数のタグのフォルダから消えて、まだ伝えていない名前
    gone: Mutex<Vec<(PlaceId, Arc<str>)>>,
    /// 変わった画像を、サムネイルを作る側へ知らせる
    pub(crate) feed: Arc<Feed>,
}

impl Index {
    /// 起動時にまとめて作る。1枚ずつ足すより速い。
    pub(crate) fn build(tags: Vec<(TagId, String, String)>, images: HashMap<ImageId, Image>, tree: Tree) -> Self {
        let mut index = Self::default();
        let mut entries: HashMap<TagId, Vec<_>> = HashMap::new();
        let mut untagged = Vec::new();
        for (id, image) in &images {
            for tag in &image.tags {
                let name = image.name_in(FolderId::Tag(*tag)).clone();
                entries.entry(*tag).or_default().push((name, *id));
            }
            if image.is_untagged() {
                untagged.push((image.name.clone(), *id));
            }
        }
        for (id, name, key) in tags {
            index.keys.insert(key, id);
            let folder = Folder::build(entries.remove(&id).unwrap_or_default());
            let name = name.into();
            index.tags.insert(id, Tag { name, folder });
        }
        index.untagged = Folder::build(untagged);
        index.images = images;
        index.set_tree(tree);
        index
    }

    pub fn image(&self, id: ImageId) -> Option<&Image> {
        self.images.get(&id)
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

    /// 画像の並ぶフォルダの中身。まとめるだけのフォルダでは空。
    pub(crate) fn folder(&self, id: FolderId) -> Option<&Folder> {
        match id {
            FolderId::Untagged => Some(&self.untagged),
            FolderId::Tag(tag) => self.tag_folder(tag),
            FolderId::Place(p) => {
                if let Some(u) = self.unions.get(&p) {
                    return Some(&u.folder);
                }
                let tag = self.place_tags.get(&p)?.first();
                Some(tag.and_then(|t| self.tag_folder(*t)).unwrap_or(&EMPTY))
            }
        }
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
        self.link_tree();
    }

    /// タグの名前を変える。ツリーに書かれた名前も変える。
    pub fn rename_tag(&mut self, id: TagId, name: &str, key: String) {
        let Some(t) = self.tags.get_mut(&id) else { return };
        let old = std::mem::replace(&mut t.name, name.into());
        self.keys.retain(|_, v| *v != id);
        self.keys.insert(key, id);
        if let (Ok(old), Ok(new)) = (crate::TagName::parse(&old), crate::TagName::parse(name)) {
            self.tree.rename_tag(&old.key(), &new);
        }
        self.link_tree();
        let images = self.tag_folder(id).map_or(&[][..], |f| f.entries());
        self.feed.changed(images.iter().map(|(_, id)| *id));
    }

    /// 画像が1枚もなくなったタグを消す。
    pub fn remove_tag(&mut self, id: TagId) {
        self.tags.remove(&id);
        self.keys.retain(|_, v| *v != id);
        self.link_tree();
    }

    /// ファイルを書き換えた後の大きさと更新時刻を入れる。名前とタグは変わらないので、表は直さなくてよい。
    pub fn rewritten(&mut self, id: ImageId, size: u64, mtime: i64) {
        if let Some(i) = self.images.get_mut(&id) {
            i.size = size;
            i.mtime = mtime;
            self.feed.changed([id]);
        }
    }

    /// 画像を追加または置き換える。関係するフォルダの表も直す。
    pub fn put(&mut self, id: ImageId, image: Image) {
        let old = self.take(id);
        for tag in &image.tags {
            if let Some(t) = self.tags.get_mut(tag) {
                t.folder.insert(image.name_in(FolderId::Tag(*tag)).clone(), id);
            }
        }
        if image.is_untagged() {
            self.untagged.insert(image.name.clone(), id);
        }
        self.update_unions(id, old.as_ref(), Some(&image));
        self.images.insert(id, image);
        self.feed.changed([id]);
    }

    pub fn remove(&mut self, id: ImageId) -> Option<Image> {
        let image = self.take(id)?;
        self.update_unions(id, Some(&image), None);
        self.feed.changed([id]);
        Some(image)
    }

    /// 1つのタグのフォルダと `タグなし` から外す。
    fn take(&mut self, id: ImageId) -> Option<Image> {
        let image = self.images.remove(&id)?;
        for tag in &image.tags {
            if let Some(t) = self.tags.get_mut(tag) {
                t.folder.remove(image.name_in(FolderId::Tag(*tag)), id);
            }
        }
        self.untagged.remove(&image.name, id);
        Some(image)
    }

    fn update_unions(&mut self, id: ImageId, old: Option<&Image>, new: Option<&Image>) {
        if self.unions.is_empty() {
            return;
        }
        let tags = old.into_iter().chain(new).flat_map(|i| &i.tags);
        let places: HashSet<PlaceId> = tags.filter_map(|t| self.tag_places.get(t)).flatten().copied().collect();
        for p in places {
            let Some(u) = self.unions.get_mut(&p) else { continue };
            let tags = &self.place_tags[&p];
            let name = new.and_then(|i| Some(i.name_in(FolderId::Tag(first_tag(tags, i)?))));
            if let Some(gone) = u.set(id, name) {
                let list = self.gone.get_mut().unwrap_or_else(PoisonError::into_inner);
                list.push((p, gone));
            }
        }
    }

    /// 複数のタグのフォルダから消えた名前を取り出す。
    pub(crate) fn take_gone(&self) -> Vec<(PlaceId, Arc<str>)> {
        std::mem::take(&mut *self.gone.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// ツリーを入れ替える。
    pub(crate) fn set_tree(&mut self, tree: Tree) {
        let before = std::mem::replace(&mut self.tree, tree);
        let place_tags = std::mem::take(&mut self.place_tags);
        let mut unions = std::mem::take(&mut self.unions);
        self.link_tree();
        for (p, place) in self.tree.places.iter().filter(|(_, p)| p.is_union()) {
            let tags = &self.place_tags[p];
            // 変わっていないフォルダでは、付けた番号をそのまま使う
            let same = before.places.get(p).is_some_and(|b| b.is_union()) && place_tags.get(p) == Some(tags);
            let union = unions.remove(p).filter(|_| same).unwrap_or_else(|| {
                let mut found: Vec<_> = tags
                    .iter()
                    .filter_map(|t| self.tag_folder(*t))
                    .flat_map(|f| f.entries.iter().map(|(_, id)| *id))
                    .collect();
                // 先に書かれたタグの画像を優先し、同じタグの中では登録した順にする
                let rank = |id: &ImageId| tags.iter().position(|t| self.images[id].tags.contains(t));
                found.sort_unstable();
                found.dedup();
                found.sort_by_key(rank);
                let mut u = Union::default();
                for id in found {
                    let image = &self.images[&id];
                    u.set(id, first_tag(tags, image).map(|t| image.name_in(FolderId::Tag(t))));
                }
                debug_assert!(place.is_union());
                u.folder.changed = None;
                u
            });
            self.unions.insert(*p, union);
        }
        self.feed.changed(self.images.keys().copied());
    }

    /// ツリーに書かれたタグを、番号に結び付ける。
    fn link_tree(&mut self) {
        let id = |t: &crate::TagName| self.keys.get(&t.key()).copied();
        self.excluded = self.tree.exclude.iter().filter_map(id).collect();
        self.place_tags = self
            .tree
            .places
            .iter()
            .map(|(p, place)| (*p, place.tags.iter().filter_map(id).collect()))
            .collect();
        self.tag_places = HashMap::new();
        for (p, tags) in &self.place_tags {
            for t in tags {
                self.tag_places.entry(*t).or_default().push(*p);
            }
        }
    }

    /// 複数のタグのどれかを持つ画像を見せるフォルダか。
    pub(crate) fn is_union(&self, folder: FolderId) -> bool {
        matches!(folder, FolderId::Place(p) if self.tree.places.get(&p).is_some_and(|p| p.is_union()))
    }

    /// ツリーのフォルダを、元になるタグのフォルダに直す。
    ///
    /// 複数のタグのフォルダの画像は、見せている名前の元のタグのものとする。
    /// 複数のタグのフォルダそのものと、まだないタグのフォルダは、そのまま返す。
    pub fn plain(&self, node: Node) -> Node {
        let tags = |p: &PlaceId| self.place_tags.get(p).map_or(&[][..], |t| t);
        match node {
            Node::Folder(FolderId::Place(p)) if !self.is_union(FolderId::Place(p)) => match tags(&p) {
                [t, ..] => Node::Folder(FolderId::Tag(*t)),
                [] => node,
            },
            Node::Image(FolderId::Place(p), id) => {
                let held = self.images.get(&id).and_then(|i| first_tag(tags(&p), i));
                match held.or(tags(&p).first().copied()) {
                    Some(t) => Node::Image(FolderId::Tag(t), id),
                    None => node,
                }
            }
            _ => node,
        }
    }

    /// 同じものが見えている場所のすべて。
    pub(crate) fn everywhere(&self, node: Node) -> Vec<Node> {
        let places = |t: TagId| {
            self.tag_places
                .get(&t)
                .into_iter()
                .flatten()
                .map(|p| FolderId::Place(*p))
        };
        let mut out = vec![node];
        match node {
            Node::Folder(FolderId::Tag(t)) => out.extend(places(t).map(Node::Folder)),
            Node::Image(FolderId::Tag(t), id) => out.extend(places(t).map(|f| Node::Image(f, id))),
            _ => {}
        }
        out
    }

    /// このタグの画像を、保存先のフォルダに分けるか。
    pub(crate) fn is_sorted(&self, tag: TagId) -> bool {
        !self.tree.unknown && !self.excluded.contains(&tag)
    }

    /// 一覧に出る名前。
    pub fn name(&self, node: Node) -> Option<Arc<str>> {
        match node {
            Node::Folder(FolderId::Tag(t)) => self.tag_name(t).cloned(),
            Node::Folder(FolderId::Place(p)) => self.tree.places.get(&p).map(|p| p.name.clone()),
            Node::Image(FolderId::Place(p), id) => match self.unions.get(&p) {
                Some(u) => u.shown.get(&id).map(|(_, shown)| shown.clone()),
                None => match self.plain(node) {
                    Node::Image(FolderId::Place(_), _) => None,
                    plain => self.name(plain),
                },
            },
            Node::Image(folder, id) => {
                let image = self.image(id).filter(|i| i.is_in(folder))?;
                Some(image.name_in(folder).clone())
            }
            _ => None,
        }
    }
}

/// `tags` のうち、画像が持つ最初のタグ。
fn first_tag(tags: &[TagId], image: &Image) -> Option<TagId> {
    tags.iter().copied().find(|t| image.tags.contains(t))
}

/// 索引に、まだ入れていない変化を重ねたもの。フォルダの中で名前が重ならないように決めるために使う。
pub(crate) struct Names<'a> {
    index: &'a Index,
    /// 鍵は `fold` した名前。空いたら `None`
    changed: HashMap<(FolderId, String), Option<ImageId>>,
}

/// まだ番号のない画像
pub(crate) const NEW: ImageId = 0;

impl<'a> Names<'a> {
    pub fn new(index: &'a Index) -> Self {
        Self {
            index,
            changed: HashMap::new(),
        }
    }

    /// `id` のほかの画像が使っているか。
    pub fn is_used(&self, folder: FolderId, name: &str, id: ImageId) -> bool {
        let user = match self.changed.get(&(folder, fold(name).into_owned())) {
            Some(user) => *user,
            None => self.index.folder(folder).and_then(|f| f.get(name)),
        };
        user.is_some_and(|u| u != id || id == NEW)
    }

    /// 画像の変化を重ねる。
    pub fn change(&mut self, id: ImageId, old: Option<&Image>, new: Option<&Image>) {
        let key = |i: &Image, f| (f, fold(i.name_in(f)).into_owned());
        for f in old.into_iter().flat_map(|i| i.folders()) {
            if let Some(i) = old
                && !self.is_used(f, i.name_in(f), id)
            {
                self.changed.insert(key(i, f), None);
            }
        }
        for f in new.into_iter().flat_map(|i| i.folders()) {
            if let Some(i) = new {
                self.changed.insert(key(i, f), Some(id));
            }
        }
    }

    /// 名前が重なるフォルダでだけ、前の名前に戻すか、番号を付ける。
    pub fn settle(&self, id: ImageId, image: &mut Image, old: Option<&Image>) {
        for f in image.folders() {
            let want = image.name_in(f).clone();
            if !self.is_used(f, &want, id) {
                continue;
            }
            let before = old.filter(|o| o.is_in(f)).map(|o| o.name_in(f).clone());
            let name = match before.filter(|b| !self.is_used(f, b, id)) {
                Some(b) => b,
                None => names::unique(&want, |n| self.is_used(f, n, id)).into(),
            };
            image.set_name(f, name);
        }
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
            names: BTreeMap::new(),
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
        let built = Index::build(tags(), images.iter().cloned().collect(), Tree::default());
        let mut added = Index::build(tags(), HashMap::new(), Tree::default());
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
            Tree::default(),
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
        assert_eq!((index.parent(a), index.parent(sea)), (sea, tagged));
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
