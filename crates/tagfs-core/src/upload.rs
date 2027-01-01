//! 外からの書き込みの受け取り。取り込み・仮想フォルダ内コピー・上書き保存（指示書4章と5章）。
//!
//! 書かれたデータは `.rusttagfs/staging/` に受け、閉じられた時か、仮の名前から画像の名前へ改名された時に確定する。
//! 確定できなかったデータは消さず、`.rusttagfs/failed/` へ移す。
//!
//! ロックは「`Upload::io` → `importing` → 画像ごとのロック → DB → 索引」の順に取る。
//! `table` と `Upload::state` はこの順で、短い間だけ取る。持っている間にほかを取ってよいのは索引だけ。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime};

use tagfs_meta::{Format, ImageInfo, TEMP_PREFIX, TagUpdate, body_hash, carry_texts, check, read_metadata, replace};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::db::Record;
use crate::index::{Image, ImageId, Names, file_name};
use crate::library::{fresh_time, is_label};
use crate::ops::{Change, OpError, Result};
use crate::scan::{mtime_nanos, now_nanos};
use crate::{Attr, Entry, FolderId, Library, Node, OVERWRITTEN_DIR, WORK_DIR, is_target, names};

const STAGING: &str = "staging";
const FAILED: &str = "failed";
/// 確定した後も、書いた時の名前への問い合わせに答える時間。
/// ファイルマネージャーは、コピーした直後にその名前で確認や日時の設定をする。
const KEEP: Duration = Duration::from_secs(10);
/// 空にされただけの画像を、元の内容に戻して見せるまでの時間
const EMPTY: Duration = Duration::from_secs(60);
/// コピーの手掛かりとして、読んだことを覚えておく時間と件数
const READ_KEEP: Duration = Duration::from_secs(60);
const READ_MAX: usize = 256;
/// Windows で、書き込み先を作る前に読んだものをコピーの手掛かりにする時間
const READ_BEFORE: Duration = Duration::from_secs(2);

/// 書き込み中のファイル1つ。
struct Upload {
    id: u64,
    path: PathBuf,
    /// 書き込みは読み取り側、確定は書き込み側で取る
    io: RwLock<Io>,
    state: Mutex<State>,
}

struct Io {
    /// 確定して、開いているものがなくなれば `None`
    file: Option<File>,
    /// これ以上書き込めない
    closed: bool,
}

struct State {
    folder: FolderId,
    name: String,
    /// 上書きする画像
    over: Option<ImageId>,
    /// 書いた後に設定された更新日時
    time: Option<i64>,
    handles: usize,
    /// 最後の検査の後に書き込みがあった
    unchecked: bool,
    /// 仮想フォルダの画像の先頭から、続けて写した長さ
    copied: Option<(ImageId, u64)>,
    /// `copied` のほかにも書き込みがあった
    mixed: bool,
    /// 作ったプロセス
    process: u32,
    /// 閉じたら捨てる約束で作られた
    scratch: bool,
    since: Instant,
    end: Option<End>,
}

#[derive(Clone, Copy)]
enum End {
    /// 確定した画像。`new` は、新しい画像として取り込んだか
    Image {
        folder: FolderId,
        id: ImageId,
        new: bool,
    },
    Gone,
}

#[derive(Default)]
struct Table {
    next: u64,
    by_id: HashMap<u64, Arc<Upload>>,
    /// 鍵は `key` で作る
    names: HashMap<(FolderId, String), u64>,
    /// 直接書き換えられている画像
    over: HashMap<(FolderId, ImageId), u64>,
    ended: VecDeque<(Instant, u64)>,
    closed: bool,
}

#[derive(Default)]
pub(crate) struct Uploads {
    table: Mutex<Table>,
    changed: Condvar,
    /// 重複の確認から登録までを1つずつ行う。同じ画像が同時に来ても1枚にまとめるため
    importing: Mutex<()>,
    /// 上書きの受け取りを、同じ画像に2つ作らないため
    creating: Mutex<()>,
    reads: Mutex<VecDeque<(u32, ImageId, Instant)>>,
}

/// `Table::names` の鍵。
fn key(folder: FolderId, name: &str) -> (FolderId, String) {
    (folder, names::fold(name).into_owned())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Upload {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn read_io(&self) -> std::sync::RwLockReadGuard<'_, Io> {
        self.io.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write_io(&self) -> std::sync::RwLockWriteGuard<'_, Io> {
        self.io.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// 開いている数を増やす。もう確定していれば偽。
    fn acquire(&self) -> bool {
        // 確定の途中なら終わるまで待つ
        let _io = self.read_io();
        let mut s = self.state();
        if s.end.is_none() {
            s.handles += 1;
        }
        s.end.is_none()
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        match &self.read_io().file {
            Some(f) => read_at(f, buf, offset),
            None => Err(closed()),
        }
    }

    fn write_at(&self, data: &[u8], offset: u64) -> io::Result<()> {
        let io = self.read_io();
        let file = io.file.as_ref().filter(|_| !io.closed).ok_or_else(closed)?;
        self.touched().mixed = true;
        write_all_at(file, data, offset)
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        let io = self.read_io();
        let file = io.file.as_ref().filter(|_| !io.closed).ok_or_else(closed)?;
        {
            let mut s = self.touched();
            s.mixed = len > 0;
            s.copied = None;
        }
        file.set_len(len)
    }

    /// 書き込みがあったことを記録する。
    fn touched(&self) -> MutexGuard<'_, State> {
        let mut s = self.state();
        s.unchecked = true;
        s.time = None;
        s
    }

    fn attr(&self) -> Option<Attr> {
        let io = self.read_io();
        let m = io.file.as_ref()?.metadata().ok()?;
        let time = self.state().time;
        Some(Attr::Image {
            size: m.len(),
            mtime: time.or_else(|| mtime_nanos(&m).ok())?,
        })
    }
}

fn closed() -> io::Error {
    io::Error::other("確定した後のファイルには書き込めません")
}

/// 開いたファイル。破棄すると閉じ、書き込んだものがあれば確定する。
pub struct OpenFile {
    library: Arc<Library>,
    node: Node,
    write: bool,
    process: u32,
    image: Option<ImageFile>,
    upload: Mutex<Option<Arc<Upload>>>,
}

/// 開いた画像。持っている間、この画像は裏で書き換えられない。
struct ImageFile {
    library: Arc<Library>,
    id: ImageId,
    file: File,
    /// 索引にある大きさと更新時刻のままか
    unchanged: bool,
}

/// 画像が開かれている印。持っている間、この画像は裏で書き換えられない。
pub struct OpenMark {
    library: Arc<Library>,
    id: ImageId,
}

impl Drop for OpenMark {
    fn drop(&mut self) {
        self.library.queue.closed(self.id);
    }
}

impl Drop for ImageFile {
    fn drop(&mut self) {
        self.library.queue.closed(self.id);
    }
}

impl OpenFile {
    fn upload(&self) -> Option<Arc<Upload>> {
        lock(&self.upload).clone()
    }

    /// 書き込み先。既存の画像なら、最初の書き込みで受け取り用のファイルに切り替える。
    fn writable(&self, keep: bool) -> Result<Arc<Upload>> {
        if !self.write {
            return Err(OpError::Denied);
        }
        let mut slot = lock(&self.upload);
        if let Some(u) = &*slot {
            return Ok(u.clone());
        }
        let u = self.library.overwrite(self.node, keep, self.process)?;
        *slot = Some(u.clone());
        Ok(u)
    }

    /// 前に読んだ内容を、カーネルが使い回してよいか。
    pub fn unchanged(&self) -> bool {
        self.image.as_ref().is_some_and(|i| i.unchanged)
    }

    pub fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        match (self.upload(), &self.image) {
            (Some(u), _) => u.read_at(buf, offset),
            (None, Some(i)) => read_at(&i.file, buf, offset),
            (None, None) => Err(closed()),
        }
    }

    pub fn write_at(&self, data: &[u8], offset: u64) -> Result<()> {
        Ok(self.writable(true)?.write_at(data, offset)?)
    }

    pub fn set_len(&self, len: u64) -> Result<()> {
        Ok(self.writable(len > 0)?.set_len(len)?)
    }

    /// `from` の一部を写す。仮想フォルダの画像を丸ごと写したときは、確定するときに複製せずタグだけを付ける。
    pub fn copy_from(&self, from: &OpenFile, offset_in: u64, offset_out: u64, len: u64) -> Result<u64> {
        let to = self.writable(true)?;
        let source = match (from.upload(), &from.image) {
            (None, Some(i)) => Some(i.id),
            _ => None,
        };
        let mut buf = vec![0; len.min(1 << 20) as usize];
        let mut done = 0;
        while done < len {
            let want = (len - done).min(buf.len() as u64) as usize;
            let n = from.read_at(&mut buf[..want], offset_in + done)?;
            if n == 0 {
                break;
            }
            let io = to.read_io();
            let file = io.file.as_ref().filter(|_| !io.closed).ok_or_else(closed)?;
            write_all_at(file, &buf[..n], offset_out + done)?;
            done += n as u64;
        }
        if done > 0 {
            let mut s = to.touched();
            let before = s.copied.map_or(0, |(_, n)| n);
            let follows = offset_in == offset_out && offset_out == before;
            match source {
                Some(id) if follows && s.copied.is_none_or(|(i, _)| i == id) => s.copied = Some((id, before + done)),
                _ => s.mixed = true,
            }
        }
        Ok(done)
    }

    /// 書き込んだものを検査し、ディスクに届ける。何度呼んでもよい。
    pub fn flush(&self) -> Result<()> {
        match self.upload() {
            Some(u) if self.write => self.library.check_upload(&u),
            _ => Ok(()),
        }
    }

    pub fn sync(&self) -> Result<()> {
        if let Some(u) = self.upload()
            && let Some(f) = &u.read_io().file
        {
            f.sync_all()?;
        }
        Ok(())
    }
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        // 自分が読んでいるせいで、確定した後の書き込みが止まらないように先に閉じる
        self.image = None;
        if let Some(u) = lock(&self.upload).take() {
            u.state().handles -= 1;
            self.library.settle(&u);
        }
    }
}

impl Library {
    pub(crate) fn staging(&self) -> PathBuf {
        self.root().join(WORK_DIR).join(STAGING)
    }

    /// 番号から探す。確定した後に同じ名前で新しく書き込まれていれば、そちらを返す。
    fn upload_by(&self, id: u64) -> Option<Arc<Upload>> {
        let t = lock(&self.uploads.table);
        let u = t.by_id.get(&id)?;
        let key = {
            let s = u.state();
            s.end.map(|_| key(s.folder, &s.name))
        };
        let newer = key.and_then(|k| t.names.get(&k)).and_then(|n| t.by_id.get(n));
        Some(newer.unwrap_or(u).clone())
    }

    /// 確定した直後だけ通じる名前を、確定した画像に置き換える。
    pub fn resolve(&self, node: Node) -> Node {
        if let Node::Upload(id) = node
            && let Some(u) = self.upload_by(id)
            && let Some(End::Image { folder, id, .. }) = u.state().end
        {
            return Node::Image(folder, id);
        }
        node
    }

    fn overwriting(&self, folder: FolderId, id: ImageId) -> Option<Arc<Upload>> {
        let u = {
            let t = lock(&self.uploads.table);
            t.over.get(&(folder, id)).and_then(|n| t.by_id.get(n))?.clone()
        };
        let idle = {
            let s = u.state();
            s.handles == 0 && s.since.elapsed() > EMPTY
        };
        // 空にされただけで放置されたものは、なかったことにする
        (!(idle && is_empty(&u.read_io()))).then_some(u)
    }

    /// フォルダの中から名前で探す。書き込み中のファイルも含む。
    pub fn lookup(&self, parent: Node, name: &str) -> Option<Node> {
        let (found, parent) = {
            let index = self.index();
            (index.lookup(parent, name), index.plain(parent))
        };
        let Node::Folder(folder) = parent else { return found };
        if found.is_some() {
            return found;
        }
        let u = {
            let t = lock(&self.uploads.table);
            if t.names.is_empty() {
                return None;
            }
            t.by_id.get(t.names.get(&key(folder, name))?)?.clone()
        };
        let (end, since) = {
            let s = u.state();
            (s.end, s.since)
        };
        match end {
            None => Some(Node::Upload(u.id)),
            Some(End::Image { folder, id, new }) if since.elapsed() < KEEP => {
                let index = self.index();
                // 既にあった画像と分かって `タグなし` に出さなかったものも、コピーした側には見せる
                let shown = index.image(id)?.folders().contains(&folder) || (folder == FolderId::Untagged && !new);
                // 画像の番号では返さない。この名前への書き込みは、名前の違うこの画像の上書きではないため
                shown.then_some(Node::Upload(u.id))
            }
            Some(_) => None,
        }
    }

    /// 名前順の一覧。書き込み中のファイルは最後に付ける。
    pub fn list(&self, node: Node) -> Option<Vec<Entry>> {
        let place = self.index().plain(node);
        let uploads: Vec<(String, u64)> = {
            let t = lock(&self.uploads.table);
            let here = |f: &FolderId| Node::Folder(*f) == place;
            let live = |id: &u64| {
                let u = t.by_id.get(id)?;
                let s = u.state();
                (s.end.is_none() && !s.scratch).then(|| (s.name.clone(), *id))
            };
            t.names
                .iter()
                .filter(|((f, _), _)| here(f))
                .filter_map(|(_, id)| live(id))
                .collect()
        };
        let index = self.index();
        let mut out = index.list(node)?;
        for (name, id) in uploads {
            if index.lookup(node, &name).is_none() {
                out.push(Entry {
                    name: name.into(),
                    node: Node::Upload(id),
                });
            }
        }
        Some(out)
    }

    /// 大きさがこれから変わりうるので、カーネルに属性を覚えさせてはいけないもの。`attr` より先に調べること。
    pub fn is_volatile(&self, node: Node) -> bool {
        let node = self.index().plain(node);
        match node {
            Node::Upload(_) => true,
            Node::Image(folder, id) => {
                self.queue.is_waiting(id)
                    || lock(&self.uploads.table).over.contains_key(&(folder, id))
                    // 移動した後も、カーネルが移動前のフォルダの inode を使っている
                    || !self.index().image(id).is_some_and(|i| i.is_in(folder))
            }
            _ => false,
        }
    }

    pub fn attr(&self, node: Node) -> Option<Attr> {
        let node = match node {
            Node::Image(..) => self.index().plain(node),
            _ => node,
        };
        match node {
            Node::Upload(id) => {
                let u = self.upload_by(id)?;
                let end = u.state().end;
                match end {
                    // 調べている間に確定すると受け取り用のファイルはなくなるので、確定した画像を見直す
                    None => u.attr().or_else(|| match u.state().end {
                        Some(End::Image { folder, id, .. }) => self.attr(Node::Image(folder, id)),
                        _ => None,
                    }),
                    Some(End::Image { folder, id, .. }) => self.attr(Node::Image(folder, id)),
                    Some(End::Gone) => None,
                }
            }
            Node::Image(folder, id) => {
                let over = self.overwriting(folder, id).and_then(|u| u.attr());
                over.or_else(|| self.index().attr(node))
            }
            _ => self.index().attr(node),
        }
    }

    /// 書き込み用の新しいファイルを作って開く。
    pub fn create_file(self: &Arc<Self>, parent: Node, name: &str, process: u32) -> Result<(Node, OpenFile)> {
        if !(is_target(name) || names::is_temporary(name)) || name.contains('/') {
            return Err(OpError::Denied);
        }
        // 複数のタグのフォルダには画像を増やせないが、上書き保存のための仮のファイルは受け入れる
        let folder = match parent {
            Node::Folder(f) if !is_target(name) && self.is_union(f) => f,
            _ => self.target(parent)?,
        };
        self.create(folder, name, process, false)
    }

    /// 閉じたら捨てるファイルを作って開く。画像ではない名前でもよい。
    /// IrfanView の保存画面が、保存できる場所かを試すために作る。
    pub fn create_scratch(self: &Arc<Self>, parent: Node, name: &str, process: u32) -> Result<(Node, OpenFile)> {
        let folder = match parent {
            Node::Folder(f) if self.is_union(f) => f,
            _ => self.target(parent)?,
        };
        self.create(folder, name, process, true)
    }

    fn create(self: &Arc<Self>, folder: FolderId, name: &str, process: u32, scratch: bool) -> Result<(Node, OpenFile)> {
        self.index().feed.used();
        if self.lookup(Node::Folder(folder), name).is_some() {
            return Err(OpError::Exists);
        }
        let u = self.receive(folder, name, None, process, |_| Ok(()))?;
        u.state().scratch = scratch;
        let file = OpenFile {
            library: self.clone(),
            node: Node::Upload(u.id),
            write: true,
            process,
            image: None,
            upload: Mutex::new(Some(u.clone())),
        };
        Ok((Node::Upload(u.id), file))
    }

    /// 受け取り中のファイルの、書かれた名前。
    pub fn upload_name(&self, node: Node) -> Option<String> {
        let Node::Upload(id) = node else { return None };
        Some(self.upload_by(id)?.state().name.clone())
    }

    /// 受け取り用のファイルを作って登録する。開いている数は1から始まる。
    fn receive(
        &self,
        folder: FolderId,
        name: &str,
        over: Option<ImageId>,
        process: u32,
        fill: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> Result<Arc<Upload>> {
        let dir = self.staging();
        fs::create_dir_all(&dir)?;
        let path = dir.join(names::prefixed(&format!("{}_", Uuid::new_v4().simple()), name));
        let mut file = File::options().read(true).write(true).create_new(true).open(&path)?;
        if let Err(e) = fill(&mut file) {
            // 元の画像の写しなので、消しても失うものはない
            let _ = fs::remove_file(&path);
            return Err(e.into());
        }
        let mut t = lock(&self.uploads.table);
        t.purge();
        if t.closed || (over.is_none() && t.taken(folder, name)) {
            drop(t);
            let _ = fs::remove_file(&path);
            return Err(OpError::Exists);
        }
        t.next += 1;
        let u = Arc::new(Upload {
            id: t.next,
            path,
            io: RwLock::new(Io {
                file: Some(file),
                closed: false,
            }),
            state: Mutex::new(State {
                folder,
                name: name.to_owned(),
                over,
                time: None,
                handles: 1,
                unchecked: true,
                copied: None,
                mixed: over.is_some(),
                process,
                scratch: false,
                since: Instant::now(),
                end: None,
            }),
        });
        t.by_id.insert(u.id, u.clone());
        match over {
            Some(id) => t.over.insert((folder, id), u.id),
            None => t.names.insert(key(folder, name), u.id),
        };
        Ok(u)
    }

    /// 既存の画像への書き込みを受けるファイル。開いている数を1つ増やして返す。
    fn overwrite(&self, node: Node, keep: bool, process: u32) -> Result<Arc<Upload>> {
        let _creating = lock(&self.uploads.creating);
        let copy = |from: &Path, to: &mut File| match keep {
            true => io::copy(&mut File::open(from)?, to).map(|_| ()),
            false => Ok(()),
        };
        let (folder, id, image) = match node {
            Node::Upload(n) => {
                let u = self.upload_by(n).ok_or(OpError::NotFound)?;
                if u.acquire() {
                    return Ok(u);
                }
                let name = u.state().name.clone();
                let (folder, id, image) = self.image_at(self.resolve(node))?;
                if names::fold(image.name_in(folder)) != names::fold(&name) {
                    // 番号が付いたか、既にあった画像にまとめた直後。同じ名前の別の画像として受け取る
                    let _lock = self.queue.lock(id);
                    let from = self.root().join(&image.path);
                    return self.receive(folder, &name, None, process, |to| copy(&from, to));
                }
                (folder, id, image)
            }
            _ => self.image_at(node)?,
        };
        if let Some(u) = self.overwriting(folder, id)
            && u.acquire()
        {
            return Ok(u);
        }
        let _lock = self.queue.lock(id);
        let from = self.root().join(&image.path);
        self.receive(folder, image.name_in(folder), Some(id), process, |to| copy(&from, to))
    }

    /// 開いていない画像の大きさを変える（`truncate`）。
    pub fn set_len(&self, node: Node, len: u64) -> Result<()> {
        let u = self.overwrite(node, len > 0, 0)?;
        let result = u
            .set_len(len)
            .map_err(OpError::from)
            .and_then(|()| self.check_upload(&u));
        u.state().handles -= 1;
        self.settle(&u);
        result
    }

    /// ファイルには触らずに、開いている印だけを付ける。書き込み待ちなら付けないので、`open_file` で開くこと。
    pub fn mark_open(self: &Arc<Self>, node: Node) -> Option<OpenMark> {
        let Node::Image(_, id) = node else { return None };
        let _lock = self.queue.lock(id);
        if self.queue.is_waiting(id) {
            return None;
        }
        self.queue.opened(id);
        Some(OpenMark {
            library: self.clone(),
            id,
        })
    }

    /// 画像を開く。書き込み待ちなら、先に書き終える。
    pub fn open_file(self: &Arc<Self>, node: Node, write: bool, process: u32) -> Result<OpenFile> {
        self.index().feed.used();
        let file = |node, image, upload| OpenFile {
            library: self.clone(),
            node,
            write,
            process,
            image,
            upload: Mutex::new(upload),
        };
        // 書き込みを受けるときも、元になるタグのフォルダのものとして扱う
        let node = self.index().plain(node);
        let (folder, id) = match node {
            Node::Upload(n) => {
                let u = self.upload_by(n).ok_or(OpError::NotFound)?;
                if u.acquire() {
                    return Ok(file(node, None, Some(u)));
                }
                let end = u.state().end;
                let Some(End::Image { folder, id, .. }) = end else {
                    return Err(OpError::NotFound);
                };
                (folder, id)
            }
            Node::Image(folder, id) => {
                if let Some(u) = self.overwriting(folder, id).filter(|u| u.acquire()) {
                    return Ok(file(node, None, Some(u)));
                }
                (folder, id)
            }
            _ => return Err(OpError::Denied),
        };
        let target = Node::Image(folder, id);
        let _lock = self.queue.lock(id);
        // ほかで開かれていれば書き換えない。読んでいる途中の中身が入れ替わるため
        if !self.queue.is_open(id)
            && let Err(e) = self.write_now(id)
        {
            // 読めないよりは、タグが古い画像を見せる方がよい
            warn!("画像 {id} は、最新のタグを書けないまま開きます: {e}");
        }
        let (_, _, image) = self.image_at(target)?;
        // ここで大きさを捨てるように知らせてはいけない。ほかで問い合わせ中だと、その答えが捨てられて古い大きさが使われる
        let stale = self.is_volatile(node);
        let opened = File::open(self.root().join(&image.path))?;
        let m = opened.metadata()?;
        self.queue.opened(id);
        if !write {
            let mut reads = lock(&self.uploads.reads);
            if reads.len() == READ_MAX {
                reads.pop_front();
            }
            reads.push_back((process, id, Instant::now()));
        }
        let image = ImageFile {
            library: self.clone(),
            id,
            unchanged: !stale && (m.len(), mtime_nanos(&m)?) == (image.size, image.mtime),
            file: opened,
        };
        Ok(file(node, Some(image), None))
    }

    /// 日時を受け取り中のファイルに設定する。確定した画像の番号を返したら、呼び出し側が設定すること。
    pub(crate) fn set_upload_time(&self, node: Node, time: i64) -> Option<Node> {
        let node = self.index().plain(node);
        let u = match node {
            Node::Upload(id) => self.upload_by(id),
            Node::Image(folder, id) => self.overwriting(folder, id),
            _ => None,
        };
        let Some(u) = u else { return Some(node) };
        let _io = u.read_io();
        let mut s = u.state();
        match s.end {
            None => {
                s.time = Some(time);
                None
            }
            Some(End::Image { folder, id, new: true }) => Some(Node::Image(folder, id)),
            // 既にあった画像の日時は変えない
            Some(End::Image { .. }) => None,
            Some(End::Gone) => Some(node),
        }
    }

    /// 閉じる側にエラーを返せるうちに検査する。
    fn check_upload(&self, u: &Upload) -> Result<()> {
        let io = u.read_io();
        if io.closed {
            return Ok(());
        }
        let (name, scratch) = {
            let s = u.state();
            (s.name.clone(), s.scratch)
        };
        if scratch || !is_target(&name) {
            return Ok(());
        }
        self.check_file(u, &io, &name)
    }

    fn check_file(&self, u: &Upload, io: &Io, name: &str) -> Result<()> {
        let file = io.file.as_ref().ok_or_else(closed)?;
        // 空のファイルは、これから書かれるものとして待つ
        if file.metadata()?.len() == 0 || !std::mem::take(&mut u.state().unchecked) {
            return Ok(());
        }
        let result = check(&u.path).map_err(OpError::from).and_then(|m| {
            if Format::from_extension(name) != Some(m.info.format) {
                warn!("{name}: 拡張子と中身の形式（{}）が違います", m.info.format.as_str());
            }
            // `mv` は閉じた後に元のファイルを消すので、その前にディスクへ届ける
            Ok(file.sync_all()?)
        });
        if result.is_err() {
            // 次に閉じられたときも、もう一度調べる
            u.state().unchecked = true;
        }
        result
    }

    /// 閉じられたときの処理。開いているものがなくなれば確定する。
    fn settle(&self, u: &Upload) {
        {
            let mut io = u.write_io();
            let (handles, end, name, scratch) = {
                let s = u.state();
                (s.handles, s.end, s.name.clone(), s.scratch)
            };
            if handles == 0 {
                match end {
                    Some(_) => io.file = None,
                    None if scratch => self.throw_away(u, &mut io),
                    None if is_target(&name) && !is_empty(&io) => {
                        if let Err(e) = self.finish(u, &mut io) {
                            self.fail(u, &mut io, &e.to_string());
                        }
                    }
                    None => {}
                }
            }
        }
        // 待っている側が見落とさないように、表のロックを通してから知らせる
        drop(lock(&self.uploads.table));
        self.uploads.changed.notify_all();
    }

    /// 閉じたら捨てる約束のファイルを捨てる。
    fn throw_away(&self, u: &Upload, io: &mut Io) {
        if let Err(e) = fs::remove_file(&u.path) {
            warn!("{} を消せません: {e}", u.path.display());
        }
        self.end(u, io, End::Gone);
    }

    /// 受け取ったものを確定する。失敗したら、何も変えずに `Err` を返す。
    fn finish(&self, u: &Upload, io: &mut Io) -> Result<(FolderId, ImageId)> {
        let (folder, name, over) = {
            let s = u.state();
            (s.folder, s.name.clone(), s.over)
        };
        self.check_file(u, io, &name)?;
        if cfg!(windows)
            && let Some(f) = &io.file
        {
            // NTFS は、書いたハンドルが閉じられたときに更新時刻を変えることがある。自分で設定すると変わらなくなる。
            // 記録した時刻と食い違うと、外部での編集とみなしてタグを書くのを待ってしまう
            f.set_modified(f.metadata()?.modified()?)?;
        }
        let done = match over {
            Some(id) => self.finish_over(u, folder, id)?,
            None => None,
        };
        let (id, new) = match done {
            Some(id) => (id, false),
            None => self.finish_new(u, folder, &name)?,
        };
        // 書き込み中にタグが消されていたら、`タグなし` に入っている
        let index = self.index();
        let folder = match folder {
            FolderId::Tag(t) if index.tag_name(t).is_none() => FolderId::Untagged,
            f => f,
        };
        drop(index);
        self.end(u, io, End::Image { folder, id, new });
        Ok((folder, id))
    }

    fn end(&self, u: &Upload, io: &mut Io, end: End) {
        io.closed = true;
        let (folder, name, over) = {
            let mut s = u.state();
            s.end = Some(end);
            s.since = Instant::now();
            if s.handles == 0 {
                io.file = None;
            }
            (s.folder, s.name.clone(), s.over)
        };
        let mut t = lock(&self.uploads.table);
        t.ended.push_back((Instant::now(), u.id));
        if let Some(id) = over
            && t.over.get(&(folder, id)) == Some(&u.id)
        {
            t.over.remove(&(folder, id));
        }
        drop(t);
        if let Some(l) = self.listener() {
            l.changed_name(Node::Folder(folder), &name);
            // 書いた名前と違う名前で現れることがある
            l.refresh(&[Node::Folder(folder)]);
        }
    }

    /// 新しい画像として取り込むか、同じ画像があればそのタグを変える。2つ目の値は、新しく取り込んだか。
    fn finish_new(&self, u: &Upload, folder: FolderId, name: &str) -> Result<(ImageId, bool)> {
        let _importing = lock(&self.uploads.importing);
        let (time, copied, process, since) = {
            let s = u.state();
            (s.time, s.copied.filter(|_| !s.mixed), s.process, s.since)
        };
        let len = fs::metadata(&u.path)?.len();
        // 仮想フォルダの画像を、最初から最後まで写したもの
        if let Some((id, _)) = copied.filter(|(_, n)| *n == len)
            && self.retag(id, folder, name, true)?
        {
            self.discard_same(u);
            return Ok((id, false));
        }
        let meta = read_metadata(&u.path)?;
        let (same, hash) = self.duplicate(&u.path, &meta.info)?;
        if let Some(id) = same
            && self.retag(id, folder, name, self.was_read(process, id, since))?
        {
            info!(target: "duplicate", "{name} は既にある画像と同じなので、1枚にまとめました");
            self.discard_same(u);
            return Ok((id, false));
        }

        let mut db = self.db();
        let found = fs::metadata(&u.path)?;
        let mtime = mtime_nanos(&found)?;
        let tags = match folder {
            FolderId::Tag(t) if self.index().tag_name(t).is_some() => vec![t],
            FolderId::Tag(_) => {
                warn!("{name}: 書き込み中にタグが消されたため、タグなしとして取り込みます");
                vec![]
            }
            FolderId::Untagged => vec![],
            // 仮のファイルしか作らせないので、ここへは来ない
            FolderId::Place(_) => return Err(OpError::Denied),
        };
        let folder = tags.first().map_or(FolderId::Untagged, |t| FolderId::Tag(*t));
        // 初めて付いたタグのフォルダへ分ける。一か所に画像があふれないようにするため
        let tag = {
            let index = self.index();
            let sorted = tags.first().filter(|t| index.is_sorted(**t));
            sorted.and_then(|t| index.tag_name(*t)).cloned()
        };
        let dir = tag
            .map_or(Ok(PathBuf::new()), |t| self.tag_dir(&t))
            .unwrap_or_else(|e| {
                warn!("{name}: タグのフォルダを作れないため、元フォルダの直下に置きます: {e}");
                PathBuf::new()
            });
        let path = self.free_path(&db, &dir, name);
        let mut image = Image {
            name: file_name(&path).into(),
            path,
            size: found.len(),
            mtime,
            image_date: Some(time.unwrap_or(mtime)),
            tags,
            names: BTreeMap::new(),
            has_other_tags: false,
        };
        image.set_name(folder, name.into());
        Names::new(&self.index()).settle(crate::index::NEW, &mut image, None);
        let to = self.root().join(&image.path);
        place(&u.path, &to)?;
        let record = Record {
            image,
            managed: false,
            info: Some(meta.info),
            // 元から付いていたタグは引き継がない。書き込みのときにファイルからも消える
            other_tags: Some(Vec::new()),
            xmp: None,
        };
        let saved = db.transaction().and_then(|tx| {
            let id = tx.put(None, &record)?;
            tx.queue_write(id)?;
            // 残しておかないと、同じ寸法の画像が続くたびに、前の画像を読み直すことになる
            if let Some(h) = &hash {
                tx.set_hash(id, h)?;
            }
            tx.commit()?;
            Ok(id)
        });
        let id = match saved {
            Ok(id) => id,
            Err(e) => {
                tagfs_meta::rename(&to, &u.path)?;
                return Err(e.into());
            }
        };
        debug!(target: "operation", "取り込みました: {}", record.image.path.display());
        self.index_mut().put(id, record.image);
        self.queue.push([id]);
        Ok((id, true))
    }

    /// 既存の画像を、受け取った内容に差し替える。画像がもうなければ `None`。
    fn finish_over(&self, u: &Upload, folder: FolderId, id: ImageId) -> Result<Option<ImageId>> {
        let _lock = self.queue.lock(id);
        let Some(image) = self.index().image(id).cloned() else {
            return Ok(None);
        };
        let (time, copied) = {
            let s = u.state();
            (s.time, s.copied.filter(|_| !s.mixed))
        };
        let path = self.root().join(&image.path);
        let len = fs::metadata(&u.path)?.len();
        // Windows ではどこから写したかが分からないので、中身を比べる
        if copied == Some((id, len)) || (cfg!(windows) && same_bytes(&u.path, &path)?) {
            // 同じ画像を自分自身に写しただけ
            self.discard_same(u);
            return Ok(Some(id));
        }
        // 差し替える前に、消えたプロンプトなどとタグを入れておく。失敗しても元の画像は `.trash/` に残る
        if let Err(e) = carry_texts(&path, &u.path) {
            warn!("{}: 前の画像のテキストを引き継げません: {e}", image.name);
        }
        let (labels, backup) = {
            let db = self.db();
            (self.labels(&db, id, &image)?, db.xmp(id)?)
        };
        // 絵が変わったら、見せる更新日時も変える。同じままだと、OS が古いサムネイルを使い続けるため
        let same = matches!((body_hash(&path), body_hash(&u.path)), (Ok(Some(a)), Ok(Some(b))) if a == b);
        let date = match same {
            true => time.unwrap_or(image.shown_time()),
            false => fresh_time(time.unwrap_or_else(now_nanos), image.shown_time()),
        };
        let old = read_metadata(&path).ok().and_then(|m| m.xmp).or(backup);
        let update = TagUpdate {
            subjects: &labels.subjects,
            names: &labels.names,
            image_date: date,
            backup: old.as_deref(),
            always_restore: true,
        };
        if let Err(e) = self.writer.write(&u.path, &update) {
            warn!("{}: 差し替えた後にタグを書きます: {e}", image.name);
        }
        let meta = read_metadata(&u.path)?;
        if let Ok(m) = fs::metadata(&path) {
            fs::set_permissions(&u.path, m.permissions())?;
        }

        let mut db = self.db();
        let Some(image) = self.index().image(id).cloned() else {
            return Ok(None);
        };
        let trash = self.trash_path(OVERWRITTEN_DIR, &image.path)?;
        let kept = trash.strip_prefix(self.root()).unwrap_or(&trash).to_owned();
        keep_old(&path, &trash)?;
        // 差し替えた後に調べると、直後の外部での保存を、自分が書いたものと取り違える
        let found = fs::metadata(&u.path)?;
        replace(&u.path, &path)?;
        let new = Image {
            size: found.len(),
            mtime: mtime_nanos(&found)?,
            image_date: Some(date),
            ..image
        };
        let nodes = new.nodes(id);
        let record = Record {
            image: new,
            managed: meta.managed,
            info: Some(meta.info),
            other_tags: None,
            xmp: meta.xmp.filter(|_| meta.managed),
        };
        let saved = db.transaction().and_then(|tx| {
            tx.put(Some(id), &record)?;
            tx.add_overwritten(&kept, id, now_nanos())?;
            // 書き終えていれば、確かめるだけで済む
            tx.queue_write(id)?;
            tx.commit()
        });
        if let Err(e) = saved {
            tagfs_meta::rename(&path, &u.path)?;
            tagfs_meta::rename(&trash, &path)?;
            return Err(e.into());
        }
        self.index_mut().put(id, record.image);
        info!(target: "operation", "{} を上書きしました。前の画像: {}", path.display(), trash.display());
        let mut nodes = nodes;
        if !nodes.contains(&Node::Image(folder, id)) {
            nodes.push(Node::Image(folder, id));
        }
        if let Some(l) = self.listener() {
            l.forget_size(&nodes);
        }
        self.queue.notify(id, nodes);
        self.queue.push([id]);
        drop(db);
        Ok(Some(id))
    }

    /// 既にある画像のタグを、コピー先に合わせて変える。画像がもうなければ偽。
    /// 新しく付いたタグでは、書かれた名前で見せる。
    fn retag(&self, id: ImageId, folder: FolderId, name: &str, clear: bool) -> Result<bool> {
        let mut db = self.db();
        let Some(old) = self.index().image(id).cloned() else {
            return Ok(false);
        };
        if !self.root().join(&old.path).is_file() {
            return Ok(false);
        }
        let mut new = old.clone();
        match folder {
            FolderId::Tag(t) if self.index().tag_name(t).is_some() && !new.tags.contains(&t) => {
                let file = old.file_name();
                let name = if is_label(name, &file) { name } else { &file };
                new.add_tag(t, name.into());
            }
            FolderId::Untagged if clear => old.tags.iter().for_each(|t| new.drop_tag(*t)),
            _ => {}
        }
        if new.tags != old.tags {
            Names::new(&self.index()).settle(id, &mut new, Some(&old));
            new.image_date = Some(old.shown_time());
            self.apply(&mut db, vec![Change { id, old, new }], |_| Ok(()))?;
        }
        Ok(true)
    }

    /// 内容が既存の画像と同じと確かめた後、受け取ったファイルを消す。
    fn discard_same(&self, u: &Upload) {
        if let Err(e) = fs::remove_file(&u.path) {
            warn!("{} を消せません: {e}", u.path.display());
        }
    }

    /// 画像本体が同じ、既存の画像。確かめられないものは同じとみなさない。
    fn duplicate(&self, path: &Path, info: &ImageInfo) -> Result<(Option<ImageId>, Option<[u8; 32]>)> {
        let candidates = self.db().candidates(info)?;
        if candidates.is_empty() {
            return Ok((None, None));
        }
        let hash = match body_hash(path) {
            Ok(Some(h)) => h,
            Ok(None) => return Ok((None, None)),
            Err(e) => {
                warn!("{}: 重複を調べられません: {e}", path.display());
                return Ok((None, None));
            }
        };
        for (id, known) in candidates {
            // 違うと分かっている画像では、タグの書き込みが終わるのを待たない
            if known.as_ref().is_some_and(|k| *k != hash) && self.is_unchanged(id) {
                continue;
            }
            let _lock = self.queue.lock(id);
            let Some(image) = self.index().image(id).cloned() else {
                continue;
            };
            let other = self.root().join(&image.path);
            let Ok(m) = fs::metadata(&other) else { continue };
            // 外部で変更されていたら、記録したハッシュは使わない
            let unchanged = (m.len(), mtime_nanos(&m)?) == (image.size, image.mtime);
            let same = match known.filter(|_| unchanged) {
                Some(k) => k == hash,
                None => match body_hash(&other) {
                    Ok(Some(h)) => {
                        if unchanged {
                            self.db().set_hash(id, &h)?;
                        }
                        h == hash
                    }
                    Ok(None) => false,
                    Err(e) => {
                        warn!("{}: 重複を調べられません: {e}", other.display());
                        false
                    }
                },
            };
            if same {
                return Ok((Some(id), Some(hash)));
            }
        }
        Ok((None, Some(hash)))
    }

    /// ファイルが、記録したときのままか。
    fn is_unchanged(&self, id: ImageId) -> bool {
        let Some(image) = self.index().image(id).cloned() else {
            return false;
        };
        let now = fs::metadata(self.root().join(&image.path));
        now.is_ok_and(|m| mtime_nanos(&m).is_ok_and(|t| (m.len(), t) == (image.size, image.mtime)))
    }

    /// 同じプロセスが、少し前にこの画像を読んだか。`since` は、書き込み先を作った時刻。
    fn was_read(&self, process: u32, id: ImageId, since: Instant) -> bool {
        // エクスプローラーはサムネイルのためにも読むので、Windows では書き込みに近いものだけをコピーとみなす
        let recent = |at: &Instant| match cfg!(windows) {
            true => *at + READ_BEFORE >= since,
            false => at.elapsed() < READ_KEEP,
        };
        process != 0
            && lock(&self.uploads.reads)
                .iter()
                .any(|(p, i, at)| (*p, *i) == (process, id) && recent(at))
    }

    /// 確定できなかったデータを `failed/` へ移す。
    fn fail(&self, u: &Upload, io: &mut Io, why: &str) {
        let name = u.state().name.clone();
        match move_to_failed(self.root(), &u.path, &name) {
            Ok(to) => {
                error!(
                    "{name} を取り込めません（{why}）。受け取ったデータは {} にあります",
                    to.display()
                );
                if let Some(l) = self.listener() {
                    l.failed(&name, &to);
                }
            }
            Err(e) => error!(
                "{name} を取り込めません（{why}）。受け取ったデータは {} にあります（{FAILED} へ移せません: {e}）",
                u.path.display()
            ),
        }
        self.end(u, io, End::Gone);
    }

    /// 書き込み中のファイルの移動・改名。もう確定していれば偽を返す。
    pub(crate) fn rename_upload(&self, id: u64, place: Node, new: &str) -> Result<bool> {
        let u = self.upload_by(id).ok_or(OpError::NotFound)?;
        let mut io = u.write_io();
        if io.closed {
            return Ok(false);
        }
        if !(is_target(new) || names::is_temporary(new)) || new.contains('/') {
            return Err(OpError::Denied);
        }
        let empty = is_empty(&io);
        let found = self.lookup(place, new);
        let over = match found {
            // 空のファイルで画像を置き換えない
            Some(Node::Image(..)) if empty => return Err(OpError::Exists),
            Some(Node::Image(_, id)) => Some(id),
            Some(Node::Upload(other)) if other == id => return Ok(true),
            Some(Node::Upload(other)) => {
                self.remove_upload(other)?;
                None
            }
            _ => None,
        };
        // 複数のタグのフォルダでは、そこに見えている画像の上書きと、仮の名前への改名だけを受け付ける
        let target = match (place, found) {
            (Node::Folder(f), Some(image @ Node::Image(..))) if self.is_union(f) => self.image_at(image)?.0,
            (Node::Folder(f), _) if !is_target(new) && self.is_union(f) => f,
            _ => self.target(place)?,
        };
        let was_temporary = names::is_temporary(&u.state().name);
        let before = self.relabel(&u, target, new.to_owned(), over);
        if is_target(new)
            && !empty
            && (was_temporary || over.is_some())
            && let Err(e) = self.finish(&u, &mut io)
        {
            // データは元の名前のまま残す
            let (folder, name, over) = before;
            self.relabel(&u, folder, name, over);
            // 確定の途中で一時ファイルが差し替わっていることがあるので、開き直す
            if let Ok(f) = File::options().read(true).write(true).open(&u.path) {
                io.file = Some(f);
            }
            return Err(e);
        }
        if let Some(l) = self.listener() {
            l.changed_name(place, new);
            l.changed_name(Node::Folder(target), new);
        }
        Ok(true)
    }

    /// フォルダと名前を付け替え、前の値を返す。
    fn relabel(
        &self,
        u: &Upload,
        folder: FolderId,
        name: String,
        over: Option<ImageId>,
    ) -> (FolderId, String, Option<ImageId>) {
        let mut t = lock(&self.uploads.table);
        let mut s = u.state();
        let old = std::mem::replace(&mut s.name, name.clone());
        let before = (
            std::mem::replace(&mut s.folder, folder),
            old,
            std::mem::replace(&mut s.over, over),
        );
        t.unname(before.0, &before.1, u.id);
        t.names.insert(key(folder, &name), u.id);
        before
    }

    /// 書き込み中のファイルの削除。もう確定していれば偽を返す。
    pub(crate) fn remove_upload(&self, id: u64) -> Result<bool> {
        let u = self.upload_by(id).ok_or(OpError::NotFound)?;
        let mut io = u.write_io();
        if io.closed {
            return Ok(false);
        }
        let (name, scratch) = {
            let s = u.state();
            (s.name.clone(), s.scratch)
        };
        if scratch || !is_target(&name) || is_empty(&io) {
            // 書いたソフト自身が片付けた仮のファイル
            fs::remove_file(&u.path)?;
            self.end(&u, &mut io, End::Gone);
            return Ok(true);
        }
        match self.finish(&u, &mut io) {
            Ok((folder, id)) => match self.remove_image(Node::Image(folder, id)) {
                // 既にあった画像と分かり、このフォルダには出ていない
                Err(OpError::NotFound) => {}
                r => r?,
            },
            // コピーが途中で取り消された場合など
            Err(e) => self.fail(&u, &mut io, &e.to_string()),
        }
        Ok(true)
    }

    /// 書き込み中のファイルが、すべて閉じられるまで待つ。
    pub fn wait_uploads(&self) {
        let mut t = lock(&self.uploads.table);
        while !t.closed && t.by_id.values().any(|u| u.is_receiving()) {
            t = self.uploads.changed.wait(t).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// 今書き込まれているファイルの数。
    pub fn receiving(&self) -> usize {
        lock(&self.uploads.table)
            .by_id
            .values()
            .filter(|u| u.is_receiving())
            .count()
    }

    /// 受け取りを終わりにする。残っているものは確定し、できなければ `failed/` へ移す。
    pub fn close_uploads(&self) {
        let left: Vec<_> = {
            let mut t = lock(&self.uploads.table);
            t.closed = true;
            t.by_id.values().cloned().collect()
        };
        for u in left {
            let mut io = u.write_io();
            if io.closed {
                continue;
            }
            let (name, scratch) = {
                let s = u.state();
                (s.name.clone(), s.scratch)
            };
            if scratch || is_empty(&io) {
                let _ = fs::remove_file(&u.path);
                self.end(&u, &mut io, End::Gone);
            } else if !is_target(&name) {
                self.fail(&u, &mut io, "仮の名前のまま残っていました");
            } else if let Err(e) = self.finish(&u, &mut io) {
                self.fail(&u, &mut io, &e.to_string());
            }
        }
        self.uploads.changed.notify_all();
    }
}

impl Upload {
    fn is_receiving(&self) -> bool {
        let s = self.state();
        s.end.is_none() && s.handles > 0
    }
}

impl Table {
    /// 書き込み中のものが、この名前を使っているか。
    fn taken(&self, folder: FolderId, name: &str) -> bool {
        let id = self.names.get(&key(folder, name));
        id.and_then(|id| self.by_id.get(id))
            .is_some_and(|u| u.state().end.is_none())
    }

    fn unname(&mut self, folder: FolderId, name: &str, id: u64) {
        let key = key(folder, name);
        if self.names.get(&key) == Some(&id) {
            self.names.remove(&key);
        }
    }

    /// 確定してから時間がたったものを忘れる。
    fn purge(&mut self) {
        while let Some((at, id)) = self.ended.front().copied()
            && at.elapsed() > KEEP
        {
            self.ended.pop_front();
            let Some(u) = self.by_id.get(&id).cloned() else {
                continue;
            };
            let s = u.state();
            if s.handles > 0 {
                // まだ開いているので、後で見直す
                self.ended.push_back((Instant::now(), id));
                continue;
            }
            self.unname(s.folder, &s.name, id);
            self.by_id.remove(&id);
        }
    }
}

fn is_empty(io: &Io) -> bool {
    let len = io.file.as_ref().and_then(|f| f.metadata().ok()).map(|m| m.len());
    len == Some(0)
}

/// 2つのファイルの中身が、1バイトも違わないか。
fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let (a, b) = (File::open(a)?, File::open(b)?);
    let len = a.metadata()?.len();
    if len != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut x, mut y) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    let mut at = 0;
    while at < len {
        let n = (len - at).min(x.len() as u64) as usize;
        io::Read::read_exact(&mut &a, &mut x[..n])?;
        io::Read::read_exact(&mut &b, &mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
        at += n as u64;
    }
    Ok(true)
}

/// 置き場所へ移す。既にファイルがあれば、上書きせずに失敗する。
pub(crate) fn place(from: &Path, to: &Path) -> io::Result<()> {
    match fs::hard_link(from, to) {
        Ok(()) => tagfs_meta::patiently(|| fs::remove_file(from)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        // ハードリンクのないファイルシステム
        Err(_) => tagfs_meta::rename(from, to),
    }
}

/// 差し替える前の画像を `to` に残す。`from` はなくならないので、途中で落ちても画像が消えない。
fn keep_old(from: &Path, to: &Path) -> io::Result<()> {
    if fs::hard_link(from, to).is_err() {
        fs::copy(from, to)?;
        // 写しの日時を元に合わせる。できなくても困らない
        let _ = fs::metadata(from)
            .and_then(|m| m.modified())
            .and_then(|t: SystemTime| File::options().write(true).open(to)?.set_modified(t));
    }
    Ok(())
}

fn move_to_failed(root: &Path, from: &Path, name: &str) -> io::Result<PathBuf> {
    let dir = root.join(WORK_DIR).join(FAILED);
    fs::create_dir_all(&dir)?;
    let to = dir.join(names::prefixed(&format!("{}_", Uuid::new_v4().simple()), name));
    tagfs_meta::rename(from, &to)?;
    Ok(to)
}

/// 前回の途中で残ったファイルを `failed/` へ移し、その数を返す。
pub(crate) fn recover(root: &Path) -> io::Result<usize> {
    let entries = match fs::read_dir(root.join(WORK_DIR).join(STAGING)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        r => r?,
    };
    let mut count = 0;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // 空のファイルと、タグを書く途中の写しには、失うものがない
        if entry.metadata()?.len() == 0 || name.starts_with(TEMP_PREFIX) {
            fs::remove_file(entry.path())?;
            continue;
        }
        let name = name.split_once('_').map_or(&*name, |(_, n)| n);
        let to = move_to_failed(root, &entry.path(), name)?;
        warn!("書き込みの途中で終わったファイルを {} へ移しました", to.display());
        count += 1;
    }
    Ok(count)
}

#[cfg(unix)]
fn read_at(f: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(f, buf, offset)
}

#[cfg(unix)]
fn write_all_at(f: &File, data: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, data, offset)
}

#[cfg(windows)]
fn read_at(f: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(f, buf, offset)
}

#[cfg(windows)]
fn write_all_at(f: &File, mut data: &[u8], mut offset: u64) -> io::Result<()> {
    while !data.is_empty() {
        match std::os::windows::fs::FileExt::seek_write(f, data, offset)? {
            0 => return Err(io::ErrorKind::WriteZero.into()),
            n => {
                data = &data[n..];
                offset += n as u64;
            }
        }
    }
    Ok(())
}
