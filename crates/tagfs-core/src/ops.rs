//! 仮想フォルダでの操作（指示書4章）。
//!
//! どの操作も、DBに記録してから索引を変え、変わった名前を伝える。画像へのタグの書き込みは `queue` に任せる。

use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::sync::Arc;

use tagfs_meta::{Format, MetaError};
use tracing::{info, warn};
use uuid::Uuid;

use crate::db::Db;
use crate::index::{Image, ImageId, TagId};
use crate::scan::mtime_nanos;
use crate::{FolderId, Library, Node, TRASH_DIR, TagError, TagName, is_target, names};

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

type Result<T> = std::result::Result<T, OpError>;

/// 開いた画像。持っている間、この画像は書き換えられない。
pub struct ImageFile {
    library: Arc<Library>,
    id: ImageId,
    pub file: File,
    /// 索引にある大きさと更新時刻のままか。真なら、前に読んだ内容を使い回せる
    pub unchanged: bool,
}

impl Drop for ImageFile {
    fn drop(&mut self) {
        self.library.queue.closed(self.id);
    }
}

/// 画像1枚の変更。
struct Change {
    id: ImageId,
    old: Image,
    new: Image,
}

impl Library {
    fn find(&self, parent: Node, name: &str) -> Result<Node> {
        self.index().lookup(parent, name).ok_or(OpError::NotFound)
    }

    fn image_at(&self, node: Node) -> Result<(FolderId, ImageId, Image)> {
        let Node::Image(folder, id) = node else {
            return Err(OpError::Denied);
        };
        Ok((folder, id, self.index().image(id).cloned().ok_or(OpError::NotFound)?))
    }

    /// 画像の変更を確定する。`more` で、同じトランザクションに変更を足せる。
    fn apply(
        &self,
        db: &mut Db,
        changes: Vec<Change>,
        more: impl FnOnce(&crate::db::Tx) -> crate::Result<()>,
    ) -> Result<()> {
        let mut write = Vec::new();
        let tx = db.transaction()?;
        for c in &changes {
            // タグの名前の変更は、画像の記録には現れない。場所と名前だけの変更でなければ書く
            let same = c.old.tags == c.new.tags && c.old.image_date == c.new.image_date;
            let only_moved = same && (c.old.path != c.new.path || c.old.name != c.new.name);
            tx.change(c.id, &c.new, !only_moved)?;
            if !only_moved {
                write.push(c.id);
            }
        }
        more(&tx)?;
        tx.commit()?;
        self.queue.push(write);
        let mut gone = Vec::new();
        {
            let mut index = self.index_mut();
            for c in changes {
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
        }
        Ok(())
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
        let id = match self.find(parent, name)? {
            Node::Folder(FolderId::Tag(id)) => id,
            Node::Image(..) => return Err(OpError::NotFolder),
            _ => return Err(OpError::Denied),
        };
        let mut db = self.db();
        let changes = self.tag_changes(id, |i| i.tags.retain(|t| *t != id))?;
        info!("タグを消します: {name}（{} 枚）", changes.len());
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

    /// 画像を消す。タグフォルダではそのタグを外し、`タグなし` では元の画像を `.trash/` へ移す。
    pub fn remove_file(&self, parent: Node, name: &str) -> Result<()> {
        let node = self.find(parent, name)?;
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
        if !self.queue.is_open(id)
            && let Err(e) = self.write_now(id)
        {
            warn!("画像 {id} は、最新のタグを書けないまま {TRASH_DIR} へ移します: {e}");
        }
        let mut db = self.db();
        let (_, _, image) = self.image_at(node)?;
        // 待っている間にタグが付いた画像は消さない
        if !image.is_untagged() {
            return Err(OpError::NotFound);
        }
        let now = jiff::Zoned::now();
        let dir = self.root().join(TRASH_DIR).join(now.strftime("%Y/%m/%d").to_string());
        fs::create_dir_all(&dir)?;
        let name = image.path.file_name().unwrap_or_default().to_string_lossy();
        let to = dir.join(names::prefixed(&format!("{}_", Uuid::new_v4().simple()), &name));
        let from = self.root().join(&image.path);
        fs::rename(&from, &to)?;
        let removed = db.transaction().and_then(|tx| {
            tx.remove(id)?;
            tx.commit()
        });
        if let Err(e) = removed {
            // DBに記録できなければ、なかったことにする
            fs::rename(&to, &from)?;
            return Err(e.into());
        }
        self.queue.forget(id);
        self.index_mut().remove(id);
        info!("{} を {} へ移しました", image.path.display(), to.display());
        Ok(())
    }

    /// 移動と改名。`(元のフォルダ, 名前)` を `(先のフォルダ, 新しい名前)` にする。
    pub fn rename(&self, from: Node, name: &str, to: Node, new_name: &str) -> Result<()> {
        match self.find(from, name)? {
            Node::Folder(FolderId::Tag(id)) if to == Node::Tagged => self.rename_folder(id, new_name),
            node @ Node::Image(source, id) => {
                let Node::Folder(target) = to else {
                    return Err(OpError::Denied);
                };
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
        if self.index().image_named(new_name).is_some() {
            return Err(OpError::Exists);
        }
        let mut change = self.move_change(node, source, target)?.unwrap_or_else(|| Change {
            id,
            new: old.clone(),
            old: old.clone(),
        });
        // 元フォルダに同じ名前のファイルがあれば、実体の名前にだけ番号を付ける
        let dir = old.path.parent().unwrap_or(Path::new(""));
        let real = names::unique(new_name, |n| self.root().join(dir).join(n).symlink_metadata().is_ok());
        change.new.path = dir.join(real);
        change.new.name = new_name.into();
        let (a, b) = (self.root().join(&old.path), self.root().join(&change.new.path));
        fs::rename(&a, &b)?;
        // ここで落ちても、次の起動で大きさと更新時刻から改名と分かる
        self.apply(&mut db, vec![change], |_| Ok(())).inspect_err(|_| {
            if let Err(e) = fs::rename(&b, &a) {
                warn!("{} の名前を戻せません: {e}", b.display());
            }
        })
    }

    /// 見せる更新日時を変える（`touch` など）。
    pub fn set_time(&self, node: Node, time: i64) -> Result<()> {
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

    /// 画像を読むために開く。書き込み待ちなら、先に書き終える。
    pub fn open_image(self: &Arc<Self>, node: Node) -> Result<ImageFile> {
        let (_, id, _) = self.image_at(node)?;
        let _lock = self.queue.lock(id);
        // ほかで開かれていれば書き換えない。読んでいる途中の中身が入れ替わるため
        if !self.queue.is_open(id)
            && let Err(e) = self.write_now(id)
        {
            // 読めないよりは、タグが古い画像を見せる方がよい
            warn!("画像 {id} は、最新のタグを書けないまま開きます: {e}");
        }
        let (folder, _, image) = self.image_at(node)?;
        // 移動した直後のカーネルは、移動前のフォルダの inode で開くことがある。そちらには書き込みを伝えていない
        if !image.folders().contains(&folder)
            && let Some(l) = self.listener()
        {
            l.rewritten(id, &[folder]);
        }
        let file = File::open(self.root().join(&image.path))?;
        let m = file.metadata()?;
        self.queue.opened(id);
        Ok(ImageFile {
            unchanged: (m.len(), mtime_nanos(&m)?) == (image.size, image.mtime),
            library: self.clone(),
            id,
            file,
        })
    }
}
