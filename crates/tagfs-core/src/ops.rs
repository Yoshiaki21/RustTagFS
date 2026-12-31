//! 仮想フォルダでの操作（指示書4章）。
//!
//! どの操作も、DBに記録してから索引を変え、変わった名前を伝える。画像へのタグの書き込みは `queue` に任せる。

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tagfs_meta::{Format, MetaError};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::db::Db;
use crate::index::{Image, ImageId, TagId};
use crate::{FolderId, Library, Node, Recycler, TRASH_DIR, TagError, TagName, is_target, names};

#[derive(Debug, thiserror::Error)]
pub enum OpError {
    #[error("見つかりません")]
    NotFound,
    #[error("同じ名前のものが既にあります")]
    Exists,
    #[error("この場所ではできない操作です")]
    Denied,
    #[error("フォルダではありません")]
    NotFolder,
    #[error(transparent)]
    BadTag(#[from] TagError),
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Other(String),
}

impl From<crate::Error> for OpError {
    fn from(e: crate::Error) -> Self {
        match e {
            crate::Error::Io(e) => Self::Io(e),
            e => Self::Other(e.to_string()),
        }
    }
}

impl From<MetaError> for OpError {
    fn from(e: MetaError) -> Self {
        match e {
            MetaError::Io(e) => Self::Io(e),
            e => Self::Other(e.to_string()),
        }
    }
}

pub(crate) type Result<T> = std::result::Result<T, OpError>;

/// 画像1枚の変更。
pub(crate) struct Change {
    pub id: ImageId,
    pub old: Image,
    pub new: Image,
}

impl Library {
    fn find(&self, parent: Node, name: &str) -> Result<Node> {
        self.lookup(parent, name)
            .map(|n| self.resolve(n))
            .ok_or(OpError::NotFound)
    }

    pub(crate) fn image_at(&self, node: Node) -> Result<(FolderId, ImageId, Image)> {
        let Node::Image(folder, id) = node else {
            return Err(OpError::Denied);
        };
        Ok((folder, id, self.index().image(id).cloned().ok_or(OpError::NotFound)?))
    }

    /// 画像の変更を確定する。`more` で、同じトランザクションに変更を足せる。
    pub(crate) fn apply(
        &self,
        db: &mut Db,
        changes: Vec<Change>,
        more: impl FnOnce(&crate::db::Tx) -> crate::Result<()>,
    ) -> Result<()> {
        let mut write = HashSet::new();
        let tx = db.transaction()?;
        for c in &changes {
            // タグの名前の変更は、画像の記録には現れない。場所と名前だけの変更でなければ書く
            let same = c.old.tags == c.new.tags && c.old.image_date == c.new.image_date;
            let only_moved = same && (c.old.path != c.new.path || c.old.name != c.new.name);
            tx.change(c.id, &c.new, !only_moved)?;
            if !only_moved {
                write.insert(c.id);
            }
        }
        more(&tx)?;
        tx.commit()?;
        for c in &changes {
            debug!(target: "operation", "変更: {} → {}（タグ {:?} → {:?}）", c.old.path.display(), c.new.path.display(), c.old.tags, c.new.tags);
        }
        for c in changes.iter().filter(|c| write.contains(&c.id)) {
            self.queue.notify(c.id, c.old.nodes(c.id));
        }
        self.queue.push(write);
        let mut gone = Vec::new();
        let mut folders = HashSet::new();
        {
            let mut index = self.index_mut();
            for c in changes {
                if c.old.name != c.new.name || c.old.folders() != c.new.folders() {
                    folders.extend(c.old.folders());
                    folders.extend(c.new.folders());
                }
                let kept = |f: &FolderId| c.old.name == c.new.name && c.new.folders().contains(f);
                gone.extend(
                    c.old
                        .folders()
                        .into_iter()
                        .filter(|f| !kept(f))
                        .map(|f| (f, c.old.name.clone())),
                );
                index.put(c.id, c.new);
            }
        }
        if let Some(l) = self.listener() {
            gone.iter().for_each(|(f, n)| l.changed_name(*f, n));
            l.refresh(&folders.into_iter().map(Node::Folder).collect::<Vec<_>>());
        }
        Ok(())
    }

    /// 外部での変更で変わったフォルダを、表示しているソフトに伝える。
    pub(crate) fn tell(&self, changes: &[(Image, Image)]) {
        let Some(l) = self.listener() else { return };
        let mut folders = HashSet::new();
        for (old, new) in changes {
            for f in old.folders().into_iter().filter(|f| !new.is_in(*f)) {
                l.changed_name(f, &old.name);
            }
            folders.extend(old.folders());
            folders.extend(new.folders());
        }
        l.refresh(&folders.into_iter().map(Node::Folder).collect::<Vec<_>>());
    }

    /// `タグあり` にフォルダを作る。
    pub fn create_folder(&self, parent: Node, name: &str) -> Result<Node> {
        if parent != Node::Tagged {
            return Err(OpError::Denied);
        }
        let name = TagName::parse(name)?;
        let mut db = self.db();
        if self.index().tag(name.as_str()).is_some() {
            return Err(OpError::Exists);
        }
        let tx = db.transaction()?;
        let (id, _) = tx.tag(&name)?;
        tx.commit()?;
        self.index_mut().add_tag(id, name.as_str(), name.key());
        Ok(Node::Folder(FolderId::Tag(id)))
    }

    /// タグフォルダを消す。中の画像からはタグが外れるだけで、画像は残る。
    pub fn remove_folder(&self, parent: Node, name: &str) -> Result<()> {
        match self.find(parent, name)? {
            Node::Folder(FolderId::Tag(id)) => self.remove_tag(id),
            Node::Image(..) | Node::Upload(_) => Err(OpError::NotFolder),
            _ => Err(OpError::Denied),
        }
    }

    /// 名前ではなく、開いたときに覚えたもので指定する削除。`Node::is_removable` が偽なら拒否する。
    pub fn remove_node(&self, node: Node) -> Result<()> {
        let mut now = self.resolve(node);
        if let Node::Upload(id) = now {
            if self.remove_upload(id)? {
                return Ok(());
            }
            // 確定と重なったので、確定した後の画像として消す
            now = self.resolve(node);
        }
        match now {
            Node::Folder(FolderId::Tag(id)) => self.remove_tag(id),
            Node::Upload(_) => Err(OpError::NotFound),
            node => self.remove_image(node),
        }
    }

    fn remove_tag(&self, id: TagId) -> Result<()> {
        let mut db = self.db();
        let changes = self.tag_changes(id, |i| i.tags.retain(|t| *t != id))?;
        let name = self.index().tag_name(id).cloned().unwrap_or_default();
        info!(target: "operation", "タグを消します: {name}（{} 枚）", changes.len());
        self.apply(&mut db, changes, |tx| tx.remove_tag(id))?;
        self.index_mut().remove_tag(id);
        Ok(())
    }

    fn rename_folder(&self, id: TagId, name: &str) -> Result<()> {
        let name = TagName::parse(name)?;
        let mut db = self.db();
        // 大文字小文字だけの変更は、同じタグの表記の変更として受け付ける
        if self.index().tag(name.as_str()).is_some_and(|t| t != id) {
            return Err(OpError::Exists);
        }
        let changes = self.tag_changes(id, |_| {})?;
        self.apply(&mut db, changes, |tx| tx.rename_tag(id, &name))?;
        self.index_mut().rename_tag(id, name.as_str(), name.key());
        Ok(())
    }

    /// タグに属する全画像の変更。DBのロックを持ったまま呼ぶこと。
    fn tag_changes(&self, id: TagId, edit: impl Fn(&mut Image)) -> Result<Vec<Change>> {
        let index = self.index();
        let folder = index.tag_folder(id).ok_or(OpError::NotFound)?;
        let change = |(_, id): &(Arc<str>, ImageId)| {
            let old = index.image(*id)?.clone();
            let mut new = old.clone();
            edit(&mut new);
            new.image_date = Some(old.shown_time());
            Some(Change { id: *id, old, new })
        };
        Ok(folder.entries().iter().filter_map(change).collect())
    }

    /// 画像を消す。タグフォルダではそのタグを外し、`タグなし` では元の画像をOSのゴミ箱へ移す。
    pub fn remove_file(&self, parent: Node, name: &str) -> Result<()> {
        let node = loop {
            match self.find(parent, name)? {
                // 確定と重なったら、確定した後の画像として調べ直す
                Node::Upload(id) => {
                    if self.remove_upload(id)? {
                        return Ok(());
                    }
                }
                node => break node,
            }
        };
        self.remove_image(node)
    }

    pub(crate) fn remove_image(&self, node: Node) -> Result<()> {
        let (folder, id, _) = self.image_at(node)?;
        match folder {
            FolderId::Untagged => self.trash(node),
            FolderId::Tag(tag) => {
                let mut db = self.db();
                let (_, _, old) = self.image_at(node)?;
                let mut new = old.clone();
                new.tags.retain(|t| *t != tag);
                new.image_date = Some(old.shown_time());
                self.apply(&mut db, vec![Change { id, old, new }], |_| Ok(()))
            }
        }
    }

    fn trash(&self, node: Node) -> Result<()> {
        let (_, id, _) = self.image_at(node)?;
        let _lock = self.queue.lock(id);
        // 待っている間にタグが付いた画像は消さない
        self.move_to_trash(id, Image::is_untagged)
    }

    /// 画像をOSのゴミ箱へ移す。入れられなければ `.trash/` へ移す。
    ///
    /// `allowed` が偽なら何もしない。画像を占有した状態で呼ぶこと。
    pub(crate) fn move_to_trash(&self, id: ImageId, allowed: impl Fn(&Image) -> bool) -> Result<()> {
        if !self.queue.is_open(id)
            && let Err(e) = self.write_now(id)
        {
            warn!("画像 {id} は、最新のタグを書けないままゴミ箱へ移します: {e}");
        }
        let mut db = self.db();
        let image = self
            .index()
            .image(id)
            .filter(|i| allowed(i))
            .cloned()
            .ok_or(OpError::NotFound)?;
        let from = self.root().join(&image.path);
        let recycled = match self.recycler() {
            Some(r) => self.recycle(r, &from)?,
            None => None,
        };
        let in_os = recycled.is_some();
        let to = match recycled {
            Some(to) => to,
            None => {
                let to = self.trash_path("", &image.path)?;
                tagfs_meta::rename(&from, &to)?;
                to
            }
        };
        let removed = db.transaction().and_then(|tx| {
            tx.remove(id)?;
            tx.commit()
        });
        match removed {
            // ゴミ箱からは戻せない。記録は、次の起動で元フォルダと突き合わせたときに消える
            Err(e) if in_os => warn!("{} を消したことを記録できません: {e}", image.path.display()),
            Err(e) => {
                // DBに記録できなければ、なかったことにする
                tagfs_meta::rename(&to, &from)?;
                return Err(e.into());
            }
            Ok(()) => {}
        }
        self.queue.forget(id);
        self.index_mut().remove(id);
        let path = image.path.display();
        if in_os {
            info!(target: "operation", "{path} をゴミ箱へ移しました");
        } else {
            info!(target: "operation", "{path} を {} へ移しました", to.display());
        }
        Ok(())
    }

    /// OSのゴミ箱へ移し、移した先を返す。入れられず、`from` が残っていれば `None`。
    ///
    /// ゴミ箱へ入れるのはOSの機能で、完全に消されることもありうる。終わるまで、同じ中身を別の名前でも持っておく。
    /// 途中で落ちたら、次の起動で `failed/` へ移る。
    fn recycle(&self, recycler: &dyn Recycler, from: &Path) -> Result<Option<PathBuf>> {
        let name = from.file_name().unwrap_or_default().to_string_lossy();
        let spare = self
            .staging()
            .join(names::prefixed(&format!("{}_", Uuid::new_v4().simple()), &name));
        let linked = fs::create_dir_all(self.staging()).and_then(|()| fs::hard_link(from, &spare));
        let result = recycler.recycle(from);
        if let Err(e) = &result {
            warn!("{} をOSのゴミ箱に入れられません: {e}", from.display());
            if linked.is_ok() && !from.try_exists()? {
                tagfs_meta::rename(&spare, from)?;
                return Ok(None);
            }
        }
        if linked.is_ok()
            && let Err(e) = tagfs_meta::patiently(|| fs::remove_file(&spare))
        {
            warn!("{} を消せません: {e}", spare.display());
        }
        Ok(result.ok())
    }

    /// `.trash/` の `kind` の中の、まだ使われていない置き場所。
    pub(crate) fn trash_path(&self, kind: &str, image: &Path) -> Result<PathBuf> {
        let now = jiff::Zoned::now();
        let dir = self
            .root()
            .join(TRASH_DIR)
            .join(kind)
            .join(now.strftime("%Y/%m/%d").to_string());
        fs::create_dir_all(&dir)?;
        let name = image.file_name().unwrap_or_default().to_string_lossy();
        Ok(dir.join(names::prefixed(&format!("{}_", Uuid::new_v4().simple()), &name)))
    }

    /// 移動と改名。`(元のフォルダ, 名前)` を `(先のフォルダ, 新しい名前)` にする。
    pub fn rename(&self, from: Node, name: &str, to: Node, new_name: &str) -> Result<()> {
        let source = loop {
            match self.find(from, name)? {
                Node::Upload(id) => {
                    if self.rename_upload(id, to, new_name)? {
                        return Ok(());
                    }
                }
                node => break node,
            }
        };
        self.rename_found(source, Some(name), to, new_name)
    }

    /// 名前ではなく、開いたときに覚えたもので指定する移動と改名。
    /// 書き込み中のファイルは、`replace` が真のときだけ、既にあるものと置き換える（上書き保存になる）。
    pub fn rename_node(&self, source: Node, to: Node, new_name: &str, replace: bool) -> Result<()> {
        let mut now = self.resolve(source);
        if let Node::Upload(id) = now {
            let other = self.lookup(to, new_name).map(|n| self.resolve(n));
            if !replace && other.is_some_and(|n| n != now) {
                return Err(OpError::Exists);
            }
            if self.rename_upload(id, to, new_name)? {
                return Ok(());
            }
            now = self.resolve(source);
        }
        self.rename_found(now, None, to, new_name)
    }

    /// `name` は、書かれた元の名前。
    fn rename_found(&self, source: Node, name: Option<&str>, to: Node, new_name: &str) -> Result<()> {
        match source {
            Node::Folder(FolderId::Tag(id)) if to == Node::Tagged => self.rename_folder(id, new_name),
            node @ Node::Image(source, id) => {
                let Node::Folder(target) = to else {
                    return Err(OpError::Denied);
                };
                match self.lookup(to, new_name) {
                    Some(Node::Image(_, other)) if other != id => return Err(OpError::Exists),
                    Some(Node::Upload(_)) => return Err(OpError::Exists),
                    _ => {}
                }
                // 書いた名前と確定した名前が違う直後の画像なら、確定した名前で扱う
                let real = self
                    .index()
                    .image(id)
                    .map(|i| i.name.clone())
                    .ok_or(OpError::NotFound)?;
                let new_name = if name == Some(new_name) { &*real } else { new_name };
                let name = &*real;
                if name == new_name {
                    let mut db = self.db();
                    let change = self.move_change(node, source, target)?;
                    self.apply(&mut db, change.into_iter().collect(), |_| Ok(()))
                } else {
                    // ファイル名も変えるので、書き込みと重ならないように占有する
                    let _lock = self.queue.lock(id);
                    self.rename_image(node, source, target, new_name)
                }
            }
            _ => Err(OpError::Denied),
        }?;
        // カーネルは移動前の inode のまま覚えているので、引き直させる
        if let (Some(l), Node::Folder(f)) = (self.listener(), to) {
            l.changed_name(f, new_name);
        }
        Ok(())
    }

    /// タグの付け替え。何も変わらなければ `None`。DBのロックを持ったまま呼ぶこと。
    fn move_change(&self, node: Node, source: FolderId, target: FolderId) -> Result<Option<Change>> {
        let (_, id, old) = self.image_at(node)?;
        if source == target {
            return Ok(None);
        }
        let mut new = old.clone();
        if let FolderId::Tag(tag) = source {
            new.tags.retain(|t| *t != tag);
        }
        if let FolderId::Tag(tag) = target {
            if self.index().tag_name(tag).is_none() {
                return Err(OpError::NotFound);
            }
            if !new.tags.contains(&tag) {
                new.tags.push(tag);
            }
        }
        new.image_date = Some(old.shown_time());
        Ok(Some(Change { id, old, new }))
    }

    fn rename_image(&self, node: Node, source: FolderId, target: FolderId, new_name: &str) -> Result<()> {
        let extension = |n: &str| Path::new(n).extension().map(|e| e.to_string_lossy().to_lowercase());
        let mut db = self.db();
        let (_, id, old) = self.image_at(node)?;
        if !is_target(new_name) || new_name.starts_with('.') || new_name.contains('/') {
            return Err(OpError::Denied);
        }
        if extension(new_name) != extension(&old.name) || Format::from_extension(new_name).is_none() {
            return Err(OpError::Denied);
        }
        // Windows では、大文字小文字だけの変更で自分自身が見つかる
        if self.index().image_named(new_name).is_some_and(|other| other != id) {
            return Err(OpError::Exists);
        }
        let mut change = self.move_change(node, source, target)?.unwrap_or_else(|| Change {
            id,
            new: old.clone(),
            old: old.clone(),
        });
        // 元フォルダに同じ名前のファイルがあれば、実体の名前にだけ番号を付ける
        let dir = old.path.parent().unwrap_or(Path::new(""));
        let own = old.path.file_name().unwrap_or_default().to_string_lossy();
        let real = names::unique(new_name, |n| {
            let same = cfg!(windows) && names::fold(n) == names::fold(&own);
            !same && self.root().join(dir).join(n).symlink_metadata().is_ok()
        });
        change.new.path = dir.join(real);
        change.new.name = new_name.into();
        let (a, b) = (self.root().join(&old.path), self.root().join(&change.new.path));
        tagfs_meta::rename(&a, &b)?;
        // ここで落ちても、次の起動で大きさと更新時刻から改名と分かる
        self.apply(&mut db, vec![change], |_| Ok(())).inspect_err(|_| {
            if let Err(e) = tagfs_meta::rename(&b, &a) {
                warn!("{} の名前を戻せません: {e}", b.display());
            }
        })
    }

    /// 見せる更新日時を変える（`touch` など）。
    pub fn set_time(&self, node: Node, time: i64) -> Result<()> {
        let Some(node) = self.set_upload_time(node, time) else {
            return Ok(());
        };
        let mut db = self.db();
        let (_, id, old) = self.image_at(node)?;
        if old.shown_time() == time {
            return Ok(());
        }
        let new = Image {
            image_date: Some(time),
            ..old.clone()
        };
        self.apply(&mut db, vec![Change { id, old, new }], |_| Ok(()))
    }
}
