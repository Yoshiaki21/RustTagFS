//! 元フォルダの監視（指示書8章）。
//!
//! 通知は「どこを見直すか」を知るためだけに使い、何が起きたかは、元フォルダと索引を見比べて決める。
//! 自分の書き込みは、大きさと更新時刻が索引と一致するので、見直しても何も起きない。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use notify::{Config, EventKind, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher as _};
use rayon::prelude::*;
use tagfs_meta::{MetaError, Metadata, TEMP_PREFIX, check, read_metadata};
use tracing::{debug, error, info, warn};

use crate::index::{ImageId, NEW, Names};
use crate::library::{Before, decide, pair_moves};
use crate::ops::{Change, OpError};
use crate::queue::{ImageLock, SETTLE, is_recent};
use crate::scan::{Found, find, is_os_trash, real_path, scan_dir};
use crate::tree::{self, Tree};
use crate::{CONF_DIR, FolderId, Library, Node, TRASH_DIR, WORK_DIR};

type Result<T> = std::result::Result<T, OpError>;

/// 最後の通知から見直すまでの時間。続けて来る通知をまとめる。
const QUIET: Duration = Duration::from_millis(200);
/// 見つからなくなった画像の記録を消すまでの時間。
/// 消してから作り直すソフトで保存されたときに、同じ画像とみなせるようにする。
const GONE: Duration = Duration::from_secs(2);
/// 画像がすべて見えなくなったとき、次に確かめるまでの時間
const ALL_GONE: Duration = Duration::from_secs(60);
/// 1回のトランザクションで扱う枚数。多すぎると、その間の操作を待たせる
const CHUNK: usize = 100;

enum Message {
    /// 見直す場所（元フォルダからの相対パス）。空のパスは全体
    Look(Vec<PathBuf>),
    /// `tree.toml` が変わったかもしれない
    Tree,
    Stop,
}

/// 監視しているスレッド。`finish` で止める。
pub struct Watcher {
    _notify: RecommendedWatcher,
    send: Sender<Message>,
    thread: JoinHandle<()>,
}

impl Watcher {
    pub fn start(library: &Arc<Library>) -> std::result::Result<Self, String> {
        let (send, receive) = channel();
        let (events, root) = (send.clone(), library.root().to_owned());
        let handler = move |event: notify::Result<notify::Event>| {
            let conf = |p: &PathBuf| p.strip_prefix(&root).is_ok_and(|p| p.starts_with(CONF_DIR));
            if let Ok(e) = &event
                && !matches!(e.kind, EventKind::Access(_))
                && (e.need_rescan() || e.paths.iter().any(conf))
            {
                let _ = events.send(Message::Tree);
            }
            let places = match event {
                Ok(e) if e.need_rescan() => {
                    warn!("元フォルダの変更の通知があふれたため、全体を見直します");
                    vec![PathBuf::new()]
                }
                Ok(e) if matches!(e.kind, EventKind::Access(_)) => return,
                Ok(e) => e.paths.iter().filter_map(|p| place(&root, p)).collect(),
                Err(e) => {
                    error!("元フォルダの監視で問題が起きたため、全体を見直します: {e}");
                    vec![PathBuf::new()]
                }
            };
            if !places.is_empty() {
                let _ = events.send(Message::Look(places));
            }
        };
        let config = Config::default()
            .with_follow_symlinks(false)
            .with_event_kinds(EventKindMask::CORE);
        let mut notify = RecommendedWatcher::new(handler, config).map_err(|e| e.to_string())?;
        notify
            .watch(library.root(), RecursiveMode::Recursive)
            .map_err(|e| e.to_string())?;
        // 起動時の走査から監視を始めるまでの間の変更を拾う
        let _ = send.send(Message::Look(vec![PathBuf::new()]));
        let watch = Watch {
            library: library.clone(),
            due: HashMap::new(),
            missing: HashMap::new(),
            tree: Some(Instant::now()),
        };
        let thread = std::thread::spawn(move || watch.run(&receive));
        Ok(Self {
            _notify: notify,
            send,
            thread,
        })
    }

    pub fn finish(self) {
        let _ = self.send.send(Message::Stop);
        if self.thread.join().is_err() {
            error!("監視スレッドが異常終了しました");
        }
    }
}

/// 見直す必要のある場所なら、元フォルダからの相対パスにする。
fn place(root: &Path, path: &Path) -> Option<PathBuf> {
    let path = path.strip_prefix(root).ok()?;
    let first = path.iter().next();
    let own = first.is_some_and(|n| n == TRASH_DIR || n == WORK_DIR || n == CONF_DIR) || path.iter().any(is_os_trash);
    let temporary = path
        .file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with(TEMP_PREFIX));
    (!own && !temporary).then(|| path.to_owned())
}

struct Watch {
    library: Arc<Library>,
    /// 見直す場所と時刻
    due: HashMap<PathBuf, Instant>,
    /// 見つからなくなった画像と、記録を消す時刻
    missing: HashMap<ImageId, Instant>,
    /// `tree.toml` を読み直す時刻
    tree: Option<Instant>,
}

/// 読み終えた画像。
struct Read {
    found: Found,
    meta: Option<Metadata>,
}

impl Watch {
    fn run(mut self, receive: &Receiver<Message>) {
        loop {
            let next = self.due.values().chain(self.missing.values()).chain(&self.tree).min();
            let first = match next {
                Some(at) => receive.recv_timeout(at.saturating_duration_since(Instant::now())),
                None => receive.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            let first = match first {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            for m in first.into_iter().chain(receive.try_iter()) {
                match m {
                    Message::Look(places) => places.into_iter().for_each(|p| self.look(p, QUIET)),
                    Message::Tree => self.tree = Some(Instant::now() + QUIET),
                    Message::Stop => return,
                }
            }
            let now = Instant::now();
            if self.tree.is_some_and(|at| at <= now) {
                self.tree = None;
                self.library.reload_tree();
            }
            let places: HashSet<_> = self.due.extract_if(|_, at| *at <= now).map(|(p, _)| p).collect();
            if !places.is_empty() {
                self.compare(places);
            }
            self.remove_missing();
        }
    }

    fn look(&mut self, place: PathBuf, after: Duration) {
        self.due.insert(place, Instant::now() + after);
    }

    /// これらの場所を索引と見比べ、違いを反映する。
    fn compare(&mut self, mut places: HashSet<PathBuf>) {
        let library = self.library.clone();
        let root = library.root();
        let (mut found, mut errors) = (HashMap::new(), 0);
        // 今ある場所の、実際の表記。違う表記の記録は「見つからない」とみなし、移動として扱う
        let now: HashSet<PathBuf> = match cfg!(windows) {
            true => places.iter().filter_map(|p| real_path(root, p)).collect(),
            false => places.clone(),
        };
        places.extend(now.iter().cloned());
        for place in &now {
            match find(root, place) {
                Ok(Some(f)) => {
                    found.insert(f.path.clone(), f);
                }
                Ok(None) if root.join(place).symlink_metadata().is_ok_and(|m| m.is_dir()) => {
                    let scan = scan_dir(root, place);
                    errors += scan.errors;
                    found.extend(scan.files.into_iter().map(|f| (f.path.clone(), f)));
                }
                Ok(None) => {}
                Err(e) => {
                    warn!("{} を読めません: {e}", place.display());
                    errors += 1;
                }
            }
        }
        let mut changed = Vec::new();
        for (id, image) in library.index().images() {
            if !image.path.ancestors().any(|p| places.contains(p)) {
                continue;
            }
            match found.remove(&image.path) {
                Some(f) => {
                    self.missing.remove(&id);
                    if (f.size, f.mtime) != (image.size, image.mtime) {
                        changed.push((id, f));
                    }
                }
                // 読めない場所があるときは、消えたとみなさない
                None if errors == 0 => {
                    self.missing.entry(id).or_insert_with(|| Instant::now() + GONE);
                }
                None => {}
            }
        }
        let mut new: Vec<_> = found.into_values().collect();
        // 名前の番号が、見つかった順に左右されないようにする
        new.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        self.find_left(&new);
        self.follow_moves(&mut new);

        let read: Vec<_> = changed
            .into_par_iter()
            .map(|(id, f)| (Some(id), f))
            .chain(new.into_par_iter().map(|f| (None, f)))
            .map(|(id, f)| (id, read(root, f)))
            .collect();
        let mut new = Vec::new();
        for (id, result) in read {
            match (id, result) {
                // 書いている途中かもしれないので、少し待って読み直す
                (_, Err(path)) => self.look(path, Duration::from_secs(1)),
                (Some(id), Ok(r)) => {
                    let path = r.found.path.clone();
                    match self.library.changed_outside(id, r) {
                        Ok(true) => {}
                        Ok(false) => self.look(path, QUIET),
                        Err(e) => error!("{} の変更を反映できません: {e}", path.display()),
                    }
                }
                (None, Ok(r)) => new.push(r),
            }
        }
        while !new.is_empty() {
            let rest = new.split_off(new.len().min(CHUNK));
            let paths: Vec<_> = new.iter().map(|r| r.found.path.clone()).collect();
            match self.library.added_outside(std::mem::replace(&mut new, rest)) {
                Ok(again) => again.into_iter().for_each(|p| self.look(p, QUIET)),
                Err(e) => {
                    for p in paths {
                        error!("{} を追加できません: {e}", p.display());
                    }
                }
            }
        }
    }

    /// 新しいファイルの移動元かもしれない画像がなくなっていれば、見つからない画像に加える。
    ///
    /// 移動先と移動元の見直しは、同じ回になるとは限らない。移動先が先だと、新しい画像とみなしてしまう。
    fn find_left(&mut self, new: &[Found]) {
        if new.is_empty() {
            return;
        }
        let keys: HashSet<_> = new.iter().map(|f| (f.size, f.mtime)).collect();
        let same: Vec<_> = {
            let index = self.library.index();
            let images = index.images().filter(|(_, i)| keys.contains(&(i.size, i.mtime)));
            images.map(|(id, i)| (id, i.path.clone())).collect()
        };
        for (id, path) in same {
            let now = self.library.root().join(path).symlink_metadata();
            if now.is_err_and(|e| is_gone(&e)) {
                self.missing.entry(id).or_insert_with(|| Instant::now() + GONE);
            }
        }
    }

    /// 外部での移動・改名を反映する。残りは新しい画像として扱う。
    fn follow_moves(&mut self, new: &mut Vec<Found>) {
        if new.is_empty() || self.missing.is_empty() {
            return;
        }
        let library = self.library.clone();
        let pairs = {
            let index = library.index();
            let gone: Vec<_> = self
                .missing
                .keys()
                .filter_map(|id| Some((*id, index.image(*id)?)))
                .collect();
            pair_moves(&gone, &new.iter().collect::<Vec<_>>())
        };
        let moves: Vec<_> = new.iter().filter_map(|f| Some((*pairs.get(&f.path)?, f))).collect();
        let mut done = HashSet::new();
        for part in moves.chunks(CHUNK) {
            match library.moved_outside(part) {
                Ok(ids) => done.extend(ids),
                Err(e) => {
                    for (_, f) in part {
                        error!("{} への移動を反映できません: {e}", f.path.display());
                    }
                }
            }
        }
        self.missing.retain(|id, _| !done.contains(id));
        new.retain(|f| !pairs.get(&f.path).is_some_and(|id| done.contains(id)));
    }

    fn remove_missing(&mut self) {
        let now = Instant::now();
        let mut ids: Vec<_> = self.missing.extract_if(|_, at| *at <= now).map(|(id, _)| id).collect();
        while !ids.is_empty() {
            let rest = ids.split_off(ids.len().min(CHUNK));
            // 残りの分も数えて、すべてなくなるかを判断する
            match self.library.removed_outside(&ids, rest.len()) {
                Ok(Removed::Done(back)) => back.into_iter().for_each(|p| self.look(p, QUIET)),
                Ok(Removed::Everything) => {
                    warn!(
                        "元フォルダの画像がすべて見えなくなりました。記録は残します。\
                         ドライブが接続されているか確かめ、起動し直してください"
                    );
                    let at = Instant::now() + ALL_GONE;
                    self.missing.extend(ids.into_iter().chain(rest).map(|id| (id, at)));
                    return;
                }
                Err(e) => error!("消えた画像を反映できません: {e}"),
            }
            ids = rest;
        }
    }
}

/// 画像を読む。書いている途中に見えれば、パスを `Err` で返す。
fn read(root: &Path, found: Found) -> std::result::Result<Read, PathBuf> {
    let path = root.join(&found.path);
    let meta = match check(&path) {
        Ok(m) => Some(m),
        Err(MetaError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Err(found.path),
        Err(_) if is_recent(found.mtime) => return Err(found.path),
        // 途中で切れていても、読めるところまでは使う（起動時の走査と同じ）
        Err(e) => {
            warn!("{}: {e}", found.path.display());
            read_metadata(&path).ok()
        }
    };
    Ok(Read { found, meta })
}

enum Removed {
    /// 消した。実際にはあった画像のパスを返す
    Done(Vec<PathBuf>),
    /// 1枚も残らないので、何もしなかった
    Everything,
}

impl Library {
    /// ファイルが、調べたときのままか。
    fn still(&self, f: &Found) -> bool {
        find(self.root(), &f.path).is_ok_and(|now| now.as_ref() == Some(f))
    }

    /// 外部で書き換えられた画像を読み直した結果を反映する。その間にまた変わっていれば偽を返す。
    fn changed_outside(&self, id: ImageId, r: Read) -> Result<bool> {
        let (old, new) = {
            // 自分の書き込みの途中なら、終わるまで待ってから比べる
            let _lock = self.queue.lock(id);
            let mut db = self.db();
            let Some(old) = self.index().image(id).cloned() else {
                return Ok(false);
            };
            if old.path != r.found.path || !self.still(&r.found) {
                return Ok(false);
            }
            if (old.size, old.mtime) == (r.found.size, r.found.mtime) {
                return Ok(true);
            }
            let waiting = self.queue.is_waiting(id);
            // 前は途中までしか書かれておらず読めなかったなら、編集ではなく、書き終わっただけとみなす
            let unread = !waiting && old.is_untagged() && db.info(id)?.is_none();
            let before = Before::load(&db, id)?;
            let mut tags = Vec::new();
            let tx = db.transaction()?;
            let known = if unread {
                None
            } else {
                Some((&old, tx.was_managed(id)?))
            };
            let (mut record, restore) = decide(r.found, known, waiting, r.meta, |tag| {
                let (id, new) = tx.tag(tag)?;
                if new {
                    tags.push((id, tag.as_str().to_owned(), tag.key()));
                }
                Ok(id)
            })?;
            // 書き終わっただけの画像は、絵が変わったのではない
            if !unread {
                before.redate(&old, &mut record, &self.root().join(&old.path));
            }
            // この回で新しくできたタグのフォルダには、まだ何もないので、重なることもない
            Names::new(&self.index()).settle(id, &mut record.image, Some(&old));
            tx.put(Some(id), &record)?;
            if restore {
                tx.queue_write(id)?;
            }
            tx.commit()?;
            let new = record.image.clone();
            self.add_tags(tags);
            // 編集ソフトの保存と重ならないよう、落ち着いてから書く
            if restore || waiting {
                self.queue.hold(id, SETTLE);
                self.queue.push([id]);
            }
            self.index_mut().put(id, record.image);
            (old, new)
        };
        info!(target: "operation", "外部での変更を反映しました: {}", new.path.display());
        if let Some(l) = self.listener() {
            // 占有を解いてから伝える。カーネルが読み込みの応答を待っていると、伝え終わらないため
            let nodes: HashSet<Node> = old.nodes(id).into_iter().chain(new.nodes(id)).collect();
            l.rewritten(&nodes.into_iter().collect::<Vec<_>>());
        }
        self.tell(&[(old, new)]);
        Ok(true)
    }

    /// 外部で追加された画像。調べた後に変わっていたもののパスを返す。
    fn added_outside(&self, read: Vec<Read>) -> Result<Vec<PathBuf>> {
        let mut again = Vec::new();
        let mut added = Vec::new();
        {
            let mut db = self.db();
            // 仮想フォルダからの取り込みと重なったものを除く
            let known: HashSet<PathBuf> = {
                let wanted: HashSet<&Path> = read.iter().map(|r| &*r.found.path).collect();
                let index = self.index();
                let paths = index.images().map(|(_, i)| &i.path);
                paths.filter(|p| wanted.contains(&***p)).cloned().collect()
            };
            let mut tags = Vec::new();
            let tx = db.transaction()?;
            let index = self.index();
            let mut names = Names::new(&index);
            for r in read {
                if known.contains(&r.found.path) {
                    continue;
                }
                if !self.still(&r.found) {
                    again.push(r.found.path);
                    continue;
                }
                // 起動時に確かめられず、見せていなかった画像かもしれない
                let hidden = tx.image_at(&r.found.path)?;
                if let Some((id, i, waiting)) = &hidden
                    && (i.size, i.mtime) == (r.found.size, r.found.mtime)
                {
                    let mut image = i.clone();
                    names.settle(*id, &mut image, None);
                    if image != *i {
                        tx.change(*id, &image, false)?;
                    }
                    names.change(*id, None, Some(&image));
                    added.push((*id, image, *waiting));
                    continue;
                }
                let waiting = hidden.as_ref().is_some_and(|(_, _, w)| *w);
                let old = match &hidden {
                    Some((id, i, _)) => Some((i, tx.was_managed(*id)?)),
                    None => None,
                };
                let (mut record, restore) = decide(r.found, old, waiting, r.meta, |tag| {
                    let (id, new) = tx.tag(tag)?;
                    if new {
                        tags.push((id, tag.as_str().to_owned(), tag.key()));
                    }
                    Ok(id)
                })?;
                names.settle(NEW, &mut record.image, hidden.as_ref().map(|(_, i, _)| i));
                let id = tx.put(hidden.as_ref().map(|(id, ..)| *id), &record)?;
                names.change(id, None, Some(&record.image));
                if restore {
                    tx.queue_write(id)?;
                }
                added.push((id, record.image, restore || waiting));
            }
            tx.commit()?;
            drop(names);
            drop(index);
            self.add_tags(tags);
            let mut index = self.index_mut();
            for (id, image, write) in &added {
                index.put(*id, image.clone());
                if *write {
                    self.queue.hold(*id, SETTLE);
                    self.queue.push([*id]);
                }
            }
        }
        let mut folders = HashSet::new();
        for (_, image, _) in &added {
            info!(target: "operation", "外部で追加されました: {}", image.path.display());
            folders.extend(image.folders());
        }
        if let Some(l) = self.listener() {
            l.refresh(&folders.into_iter().map(Node::Folder).collect::<Vec<_>>());
        }
        Ok(again)
    }

    /// 外部での移動・改名をまとめて反映する。反映したものを返す。調べた後に変わっていたものは飛ばす。
    ///
    /// 1枚ずつ確定するとディスクへの同期を毎回待つので、フォルダごとの移動に時間がかかる。
    fn moved_outside(&self, moves: &[(ImageId, &Found)]) -> Result<HashSet<ImageId>> {
        let mut moves = moves.to_vec();
        let _locks = self.lock_all(moves.iter().map(|(id, _)| *id).collect());
        let mut db = self.db();
        {
            let wanted: HashSet<&Path> = moves.iter().map(|(_, f)| &*f.path).collect();
            let index = self.index();
            let known: HashSet<&Path> = index
                .images()
                .map(|(_, i)| &*i.path)
                .filter(|p| wanted.contains(p))
                .collect();
            moves.retain(|(_, f)| !known.contains(&*f.path));
        }
        let mut changes = Vec::new();
        let tx = db.transaction()?;
        let index = self.index();
        let mut names = Names::new(&index);
        for (id, to) in moves {
            let Some(old) = index.image(id).cloned() else {
                continue;
            };
            let same = (old.size, old.mtime) == (to.size, to.mtime);
            if !same || !self.still(to) || real_path(self.root(), &old.path).is_some_and(|p| p == old.path) {
                continue;
            }
            if tx.image_at(&to.path)?.is_some() {
                continue;
            }
            let mut new = old.moved_to(&to.path);
            names.settle(id, &mut new, None);
            names.change(id, Some(&old), Some(&new));
            changes.push(Change { id, old, new });
        }
        drop(names);
        drop(index);
        drop(tx);
        for c in &changes {
            info!(target: "operation", "外部で移動されました: {} → {}", c.old.path.display(), c.new.path.display());
        }
        let ids = changes.iter().map(|c| c.id).collect();
        self.apply(&mut db, changes, |_| Ok(()))?;
        Ok(ids)
    }

    /// 複数の画像を占有する。使うのは監視のスレッドだけなので、互いに待ち合うことはない。
    fn lock_all(&self, mut ids: Vec<ImageId>) -> Vec<ImageLock<'_>> {
        ids.sort_unstable();
        ids.into_iter().map(|id| self.queue.lock(id)).collect()
    }

    /// 外部で消された画像の記録を消す。`more` は、このほかに見つからない枚数。
    fn removed_outside(&self, ids: &[ImageId], more: usize) -> Result<Removed> {
        let _locks = self.lock_all(ids.to_vec());
        let mut db = self.db();
        let (mut gone, mut back) = (Vec::new(), Vec::new());
        {
            let images: Vec<_> = {
                let index = self.index();
                ids.iter()
                    .filter_map(|id| Some((*id, index.image(*id)?.clone())))
                    .collect()
            };
            for (id, image) in images {
                let other = || real_path(self.root(), &image.path).is_some_and(|p| p != image.path);
                match self.root().join(&image.path).symlink_metadata() {
                    Err(e) if is_gone(&e) => gone.push((id, image)),
                    // 大文字小文字だけが違う名前になり、別の画像として記録されている
                    Ok(_) if other() => gone.push((id, image)),
                    _ => back.push(image.path),
                }
            }
        }
        if gone.is_empty() {
            return Ok(Removed::Done(back));
        }
        if self.index().image_count() <= gone.len() + more {
            return Ok(Removed::Everything);
        }
        let tx = db.transaction()?;
        for (id, _) in &gone {
            tx.remove(*id)?;
        }
        tx.commit()?;
        let mut folders = HashSet::new();
        for (id, image) in gone {
            self.queue.forget(id);
            self.index_mut().remove(id);
            info!(target: "operation", "外部で消されました: {}", image.path.display());
            for f in image.folders() {
                if let Some(l) = self.listener() {
                    l.changed_name(Node::Folder(f), image.name_in(f));
                }
                folders.insert(f);
            }
        }
        if let Some(l) = self.listener() {
            l.refresh(&folders.into_iter().map(Node::Folder).collect::<Vec<_>>());
        }
        Ok(Removed::Done(back))
    }

    /// `tree.toml` を読み直し、変わっていれば見せ方を変える。書き間違いがあれば、前のものを使い続ける。
    pub fn reload_tree(&self) {
        // タグの改名で書き換えている途中のものを読まない
        let db = self.db();
        let before = self.index().tree.clone();
        let new = match Tree::read(self.root(), &before) {
            Ok(t) => t,
            Err(e) => {
                let file = tree::file(self.root());
                return error!("{} に間違いがあるため、前の内容を使います: {e}", file.display());
            }
        };
        if !new.differs(&before) {
            return;
        }
        let nodes = |t: &Tree| -> HashSet<Node> {
            let places = t.places.keys().map(|p| Node::Folder(FolderId::Place(*p)));
            places.chain([Node::Root]).collect()
        };
        let mut folders = nodes(&before);
        folders.extend(nodes(&new));
        let list = |f: &HashSet<Node>| -> HashMap<Node, HashSet<(std::sync::Arc<str>, Node)>> {
            let index = self.index();
            let list = |n: &Node| Some((*n, index.list(*n)?.into_iter().map(|e| (e.name, e.node)).collect()));
            f.iter().filter_map(list).collect()
        };
        let old = list(&folders);
        self.index_mut().set_tree(new);
        let now = list(&folders);
        drop(db);
        info!("フォルダツリーを読み直しました（{} フォルダ）", folders.len() - 1);
        let Some(l) = self.listener() else { return };
        for (folder, entries) in &old {
            let now = now.get(folder);
            for (name, _) in entries.iter().filter(|e| now.is_none_or(|n| !n.contains(*e))) {
                l.changed_name(*folder, name);
            }
        }
        l.refresh(&folders.into_iter().collect::<Vec<_>>());
    }

    fn add_tags(&self, tags: Vec<(i64, String, String)>) {
        if tags.is_empty() {
            return;
        }
        let mut index = self.index_mut();
        for (id, name, key) in tags {
            debug!("新しいタグ: {name}");
            index.add_tag(id, &name, key);
        }
        drop(index);
        if let Some(l) = self.listener() {
            l.refresh(&[Node::Tagged]);
        }
    }
}

fn is_gone(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    matches!(e.kind(), NotFound | NotADirectory)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 移動先と移動元の通知が別々の回に分かれても、どちらが先でも、移動とみなす。
    #[test]
    fn 移動先を先に見直しても移動とみなす() {
        for order in [["new", "old"], ["old", "new"]] {
            let dir = tempfile::tempdir().unwrap();
            let src = dir.path().join("src");
            std::fs::create_dir_all(src.join("old")).unwrap();
            for (i, name) in ["old/a.png", "keep.png"].iter().enumerate() {
                let data = tagfs_meta::testimg::png(8, 8, i as u64, 64 + i, &[]);
                std::fs::write(src.join(name), data).unwrap();
            }
            let db = dir.path().join("tagfs.db");
            let src = src.canonicalize().unwrap();
            let (library, _) = Library::open(&src, &db, Path::new("exiftool")).unwrap();
            let id = |p: &str| {
                let index = library.index();
                index.images().find(|(_, i)| i.path == Path::new(p)).map(|(id, _)| id)
            };
            let before = id("old/a.png").unwrap();
            let library = Arc::new(library);
            let mut watch = Watch {
                library: library.clone(),
                due: HashMap::new(),
                missing: HashMap::new(),
                tree: None,
            };
            std::fs::create_dir(src.join("new")).unwrap();
            std::fs::rename(src.join("old/a.png"), src.join("new/a.png")).unwrap();
            for place in order {
                watch.compare(HashSet::from([PathBuf::from(place)]));
            }
            let index = library.index();
            let (_, image) = index.images().find(|(id, _)| *id == before).unwrap();
            assert_eq!(
                (&*image.path, &*image.name),
                (Path::new("new/a.png"), "a.png"),
                "{order:?}"
            );
            assert_eq!(index.image_count(), 2);
            assert!(watch.missing.is_empty());
        }
    }

    #[test]
    fn 見直す場所() {
        let root = Path::new("/元");
        let at = |p: &str| place(root, Path::new(p)).map(|p| p.to_string_lossy().into_owned());
        assert_eq!(at("/元/a/b.png").as_deref(), Some("a/b.png"));
        assert_eq!(at("/元").as_deref(), Some(""));
        let temporary = format!("/元/a/{TEMP_PREFIX}x.png");
        for p in [
            "/元/.trash/2026/a.png",
            "/元/.rusttagfs/staging/x",
            "/元/.Trash-1000/files/a.png",
            "/元/$RECYCLE.BIN/S-1/$R1.png",
            &temporary,
            "/外/a.png",
        ] {
            assert_eq!(at(p), None, "{p}");
        }
    }
}
