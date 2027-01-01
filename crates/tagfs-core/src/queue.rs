//! 裏でのファイルへの書き込み。
//!
//! タグ操作はDBと索引だけを変えて応答し、ここに画像を登録する。実際のファイルは別スレッドが書く。
//! 同じ画像への操作が続いたら、最後の状態だけを書く。

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tagfs_meta::{TagUpdate, check};
use tracing::{debug, error, warn};

use crate::db::{Db, FileState};
use crate::index::{Image, ImageId};
use crate::library::{Before, fresh_time};
use crate::ops::OpError;
use crate::scan::{mtime_nanos, real_path};
use crate::tags::folder_name;
use crate::{Library, Node, names};

/// 外部で保存された画像に書くまで、最後の変更から待つ時間（指示書7章）。
pub(crate) const SETTLE: Duration = Duration::from_secs(2);

/// ほかがつかんでいるせいの失敗を、異常とみなすまでの回数。
const BUSY_LIMIT: u32 = 3;

/// 更新時刻が、ついさっきか。
pub(crate) fn is_recent(mtime: i64) -> bool {
    let at = UNIX_EPOCH + Duration::from_nanos(u64::try_from(mtime).unwrap_or(0));
    SystemTime::now().duration_since(at).is_ok_and(|d| d < SETTLE)
}

#[derive(Default)]
struct State {
    /// 書き込み待ちの画像と、操作のたびに増える番号
    waiting: HashMap<ImageId, u64>,
    /// 書く前に、初めて付いたタグのフォルダへ移す画像
    placing: HashSet<ImageId>,
    /// 書く順番。`waiting` にない画像が残っていることもある
    ready: VecDeque<ImageId>,
    /// `ready` に入っている画像
    listed: HashSet<ImageId>,
    /// 書き込み・改名・開く処理の最中の画像
    locked: HashSet<ImageId>,
    /// 開いている数。開いている間は書かない（読んでいる途中で中身が入れ替わるのを防ぐ）
    open: HashMap<ImageId, usize>,
    /// 失敗した画像の再試行の予定
    retry: BTreeSet<(Instant, ImageId)>,
    failures: HashMap<ImageId, u32>,
    /// この時刻までは書かない画像。外部で保存されたばかりで、まだ書いている途中かもしれないもの
    held: HashMap<ImageId, Instant>,
    /// 書き終えたときに、カーネルへ知らせるもの。今のフォルダのほかに、移動前のフォルダの inode も使われうる
    notify: HashMap<ImageId, HashSet<Node>>,
    next: u64,
    /// 残りを書いたら終わる
    finishing: bool,
}

impl State {
    fn list(&mut self, id: ImageId) {
        if self.waiting.contains_key(&id) && self.listed.insert(id) {
            self.ready.push_back(id);
        }
    }

    fn is_held(&self, id: ImageId) -> bool {
        self.held.get(&id).is_some_and(|at| *at > Instant::now())
    }

    /// 今すぐ書ける画像を取り出す。
    fn take(&mut self) -> Option<ImageId> {
        let free = |id: &ImageId| !self.locked.contains(id) && !self.open.contains_key(id) && !self.is_held(*id);
        let at = self.ready.iter().position(free)?;
        let id = self.ready.remove(at)?;
        self.listed.remove(&id);
        Some(id)
    }
}

pub(crate) struct Queue {
    state: Mutex<State>,
    changed: Condvar,
}

/// 画像1枚を占有している印。破棄すると放す。
pub(crate) struct ImageLock<'a> {
    queue: &'a Queue,
    id: ImageId,
}

impl Drop for ImageLock<'_> {
    fn drop(&mut self) {
        self.queue.state().locked.remove(&self.id);
        self.queue.changed.notify_all();
    }
}

impl Queue {
    pub fn new(waiting: HashSet<ImageId>, placing: HashSet<ImageId>) -> Self {
        let mut state = State {
            placing,
            ..State::default()
        };
        for id in waiting {
            state.waiting.insert(id, 0);
            state.list(id);
        }
        Self {
            state: Mutex::new(state),
            changed: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed.wait(state).unwrap_or_else(PoisonError::into_inner)
    }

    /// 書き込み待ちに加える。DBに記録した後、DBのロックを持ったまま呼ぶこと。
    pub fn push(&self, ids: impl IntoIterator<Item = ImageId>) {
        let mut s = self.state();
        for id in ids {
            s.next += 1;
            let n = s.next;
            s.waiting.insert(id, n);
            s.list(id);
        }
        drop(s);
        self.changed.notify_all();
    }

    /// 書く前に、タグのフォルダへ移すことにする。`push` より先に呼ぶこと。
    pub fn place(&self, id: ImageId) {
        self.state().placing.insert(id);
    }

    /// 消えた画像を待ちから外す。
    pub fn forget(&self, id: ImageId) {
        let mut s = self.state();
        s.waiting.remove(&id);
        s.placing.remove(&id);
        s.failures.remove(&id);
        s.notify.remove(&id);
        s.held.remove(&id);
    }

    /// しばらく書かないようにする。時間が来たら、待っている画像を書く。
    pub fn hold(&self, id: ImageId, time: Duration) {
        let at = Instant::now() + time;
        let mut s = self.state();
        s.held.insert(id, at);
        s.retry.insert((at, id));
        drop(s);
        self.changed.notify_all();
    }

    /// 画像を占有する。ほかが使い終わるまで待つ。
    pub fn lock(&self, id: ImageId) -> ImageLock<'_> {
        let mut s = self.state();
        while !s.locked.insert(id) {
            s = self.wait(s);
        }
        ImageLock { queue: self, id }
    }

    pub fn is_open(&self, id: ImageId) -> bool {
        self.state().open.contains_key(&id)
    }

    pub fn opened(&self, id: ImageId) {
        *self.state().open.entry(id).or_default() += 1;
    }

    pub fn closed(&self, id: ImageId) {
        let mut s = self.state();
        if let Some(n) = s.open.get_mut(&id) {
            *n -= 1;
            if *n == 0 {
                s.open.remove(&id);
            }
        }
        drop(s);
        self.changed.notify_all();
    }

    /// 書き終えたときに知らせるものを加える。
    pub fn notify(&self, id: ImageId, nodes: Vec<Node>) {
        self.state().notify.entry(id).or_default().extend(nodes);
    }

    /// 書き込み待ちか。
    pub fn is_waiting(&self, id: ImageId) -> bool {
        self.number(id).is_some()
    }

    fn number(&self, id: ImageId) -> Option<u64> {
        self.state().waiting.get(&id).copied()
    }

    /// 書き込み待ちの枚数。
    pub fn len(&self) -> usize {
        self.state().waiting.len()
    }
}

/// ファイルに書くもの。
#[derive(Default)]
pub(crate) struct Labels {
    pub subjects: Vec<String>,
    /// `<タグ>/<名前>`
    pub names: Vec<String>,
}

/// 元フォルダの直下にあるか。
pub(crate) fn is_at_root(path: &Path) -> bool {
    path.iter().count() == 1
}

/// 書き込みスレッド。`finish` で残りを書き終えて止める。
pub struct Writers {
    library: Arc<Library>,
    threads: Vec<JoinHandle<()>>,
}

impl Writers {
    pub fn start(library: &Arc<Library>) -> Self {
        library.queue.state().finishing = false;
        let count = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8));
        let run = |_| {
            let library = library.clone();
            std::thread::spawn(move || library.write_loop())
        };
        Self {
            library: library.clone(),
            threads: (0..count).map(run).collect(),
        }
    }

    /// 残りをすべて書いて止める。書けずに残った枚数を返す。残りは次の起動で書く。
    pub fn finish(self) -> usize {
        {
            let mut s = self.library.queue.state();
            s.finishing = true;
            for (_, id) in std::mem::take(&mut s.retry) {
                s.list(id);
            }
        }
        self.library.queue.changed.notify_all();
        for t in self.threads {
            if t.join().is_err() {
                error!("書き込みスレッドが異常終了しました");
            }
        }
        // ほかのスレッドがライブラリを持ったまま終わっても、ExifTool を残さない
        self.library.writer.close();
        let left = self.library.queue.len();
        if left > 0 {
            warn!("{left} 枚の画像にタグを書けていません。次の起動で書きます（タグはDBに残っています）");
        }
        left
    }
}

impl Library {
    /// 今書けるものがなくなるまで待つ。開いている画像と、失敗して再試行を待つ画像は待たない。
    pub fn wait_writes(&self) {
        let mut s = self.queue.state();
        while !s.locked.is_empty()
            || s.ready
                .iter()
                .any(|id| s.waiting.contains_key(id) && !s.open.contains_key(id) && !s.is_held(*id))
        {
            s = self.queue.wait(s);
        }
    }

    /// 書き込み待ちの枚数。
    pub fn waiting_writes(&self) -> usize {
        self.queue.len()
    }

    fn write_loop(&self) {
        while let Some(lock) = self.next_write() {
            let id = lock.id;
            let result = self.write_now(id);
            drop(lock);
            let mut s = self.queue.state();
            match result {
                Ok(_) => {
                    s.failures.remove(&id);
                    // 書いている間に次の操作が来ていれば、続けて書く
                    s.list(id);
                }
                Err(e) => {
                    let n = s.failures.entry(id).or_default();
                    *n += 1;
                    let wait = Duration::from_secs(1 << (*n).min(8));
                    // Windows では、作ったばかりの画像を差し替えられないことがある。待てば書けるので、続いたときだけ知らせる
                    let busy = matches!(&e, OpError::Io(e) if tagfs_meta::is_busy(e));
                    let again = busy && *n < BUSY_LIMIT;
                    // 同じ失敗でログを埋めない
                    if *n == if busy { BUSY_LIMIT } else { 1 } {
                        error!(
                            "画像 {id} にタグを書けません（{}秒後から再試行します）: {e}",
                            wait.as_secs()
                        );
                    } else {
                        debug!("画像 {id} にタグを書けません（{n}回目）: {e}");
                    }
                    if !s.finishing {
                        s.retry.insert((Instant::now() + wait, id));
                    } else if again {
                        s.list(id);
                    }
                }
            }
            drop(s);
            self.queue.changed.notify_all();
        }
    }

    /// 次に書く画像を待って占有する。終わるときは `None`。
    fn next_write(&self) -> Option<ImageLock<'_>> {
        let mut s = self.queue.state();
        loop {
            let now = Instant::now();
            while let Some((at, id)) = s.retry.first().copied().filter(|(at, _)| *at <= now) {
                s.retry.remove(&(at, id));
                if s.held.get(&id).is_some_and(|t| *t <= now) {
                    s.held.remove(&id);
                }
                s.list(id);
            }
            if let Some(id) = s.take() {
                if !s.waiting.contains_key(&id) {
                    continue;
                }
                s.locked.insert(id);
                return Some(ImageLock { queue: &self.queue, id });
            }
            // 開いたままの画像は、待たずに次の起動へ回す
            if s.finishing && s.locked.is_empty() {
                return None;
            }
            s = match s.retry.first() {
                Some((at, _)) => {
                    let wait = at.saturating_duration_since(now);
                    self.queue
                        .changed
                        .wait_timeout(s, wait)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self.queue.wait(s),
            };
        }
    }

    /// ファイルに書くタグと、タグごとの名前。
    pub(crate) fn labels(&self, db: &Db, id: ImageId, image: &Image) -> crate::Result<Labels> {
        let mut out = Labels::default();
        {
            let index = self.index();
            for (t, tag) in image.tags.iter().filter_map(|t| Some((t, index.tag_name(*t)?))) {
                out.subjects.push(tag.to_string());
                if let Some(name) = image.names.get(t) {
                    out.names.push(format!("{tag}/{name}"));
                }
            }
        }
        out.subjects.extend(db.other_tags(id)?);
        Ok(out)
    }

    /// 元フォルダの直下にある画像を、初めて付いたタグのフォルダへ移す。画像を占有した状態で呼ぶこと。
    fn place_image(&self, id: ImageId) -> Result<(), OpError> {
        let mut db = self.db();
        let result = self.place_with(&mut db, id);
        // 移しても移せなくても、この1回で終わりにする
        let tx = db.transaction()?;
        tx.set_placing(id, false)?;
        tx.commit()?;
        result
    }

    fn place_with(&self, db: &mut Db, id: ImageId) -> Result<(), OpError> {
        let (image, tag) = {
            let index = self.index();
            let Some(image) = index.image(id).cloned() else {
                return Ok(());
            };
            let tag = image.tags.iter().find(|t| index.is_sorted(**t));
            let Some(tag) = tag.and_then(|t| index.tag_name(*t)).cloned() else {
                return Ok(());
            };
            (image, tag)
        };
        let from = self.root().join(&image.path);
        let found = std::fs::metadata(&from)?;
        // 外部で編集されている最中の画像は動かさない
        if !is_at_root(&image.path) || (found.len(), mtime_nanos(&found)?) != (image.size, image.mtime) {
            return Ok(());
        }
        let path = self.free_path(db, &self.tag_dir(&tag)?, &image.file_name());
        let to = self.root().join(&path);
        let mut new = image.clone();
        new.set_path_only(path);
        // ここで落ちても、次の起動で大きさと更新時刻から移動と分かる
        tagfs_meta::rename(&from, &to)?;
        let saved = db.transaction().and_then(|tx| {
            tx.change(id, &new, false)?;
            tx.commit()
        });
        if let Err(e) = saved {
            tagfs_meta::rename(&to, &from)?;
            return Err(e.into());
        }
        debug!(target: "operation", "移しました: {} → {}", image.path.display(), new.path.display());
        self.index_mut().put(id, new);
        Ok(())
    }

    /// タグの画像を置くフォルダ（元フォルダからの相対パス）。なければ作る。
    pub(crate) fn tag_dir(&self, tag: &str) -> std::io::Result<PathBuf> {
        let name = folder_name(tag);
        let is_dir = |n: &std::ffi::OsStr| {
            let m = self.root().join(n).symlink_metadata();
            // リンクの先は走査しないので使わない
            m.is_ok_and(|m| m.is_dir())
        };
        if is_dir(name.as_ref()) {
            let path = PathBuf::from(name);
            return Ok(real_path(self.root(), &path).unwrap_or(path));
        }
        // 大文字小文字だけが違うフォルダを並べない。同じ元フォルダを Windows で使うと、片方が見えないため
        let key = names::caseless(&name);
        for entry in std::fs::read_dir(self.root())? {
            let other = entry?.file_name();
            if names::caseless(&other.to_string_lossy()) == key && is_dir(&other) {
                return Ok(other.into());
            }
        }
        std::fs::create_dir(self.root().join(&name))?;
        Ok(name.into())
    }

    /// `dir` の中の、まだ使われていない場所。
    pub(crate) fn free_path(&self, db: &Db, dir: &Path, file: &str) -> PathBuf {
        // 大文字小文字だけが違うファイルを並べない。同じ元フォルダを Windows で使うと、片方を開けないため
        let used = |n: &str| {
            let path = dir.join(n);
            self.root().join(&path).symlink_metadata().is_ok() || db.has_similar_path(&path).unwrap_or(true)
        };
        dir.join(names::unique(file, used))
    }

    /// 書き込み待ちなら今すぐ書く。画像を占有した状態で呼ぶこと。ファイルを差し替えたら真を返す。
    /// 外部で保存されたばかりの画像は、書かずに偽を返す。
    pub(crate) fn write_now(&self, id: ImageId) -> Result<bool, OpError> {
        if self.queue.state().is_held(id) {
            return Ok(false);
        }
        let placing = self.queue.state().placing.remove(&id);
        if placing && let Err(e) = self.place_image(id) {
            warn!("画像 {id} をタグのフォルダへ移せません。元の場所に残します: {e}");
        }
        let (number, image, labels, backup, before) = {
            // DBのロックを持つ間に番号とタグを読むので、番号とタグの組が食い違わない
            let db = self.db();
            let Some(number) = self.queue.number(id) else {
                return Ok(false);
            };
            let Some(image) = self.index().image(id).cloned() else {
                return Ok(false);
            };
            let labels = self.labels(&db, id, &image)?;
            (number, image, labels, db.xmp(id)?, Before::load(&db, id)?)
        };
        let path = self.root().join(&image.path);
        let found = match std::fs::metadata(&path) {
            // 外部で移動か削除をされた。監視のスレッドが反映するのを待つ
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.queue.hold(id, SETTLE);
                return Ok(false);
            }
            r => r?,
        };
        let mtime = mtime_nanos(&found)?;
        let external = (found.len(), mtime) != (image.size, image.mtime);
        let mut date = image.shown_time();
        if external {
            if is_recent(mtime) {
                self.queue.hold(id, SETTLE);
                return Ok(false);
            }
            // 保存の途中で止まった画像には書かない
            let meta = check(&path)?;
            // ここで書くと、監視のスレッドは外部での変更に気づかない
            if before.is_redrawn(&meta.info, &path) {
                date = fresh_time(mtime, date);
            }
        }
        let to = TagUpdate {
            subjects: &labels.subjects,
            names: &labels.names,
            image_date: date,
            backup: backup.as_deref(),
            always_restore: false,
        };
        let w = self.writer.write(&path, &to)?;
        let (size, mtime) = (w.file.len(), mtime_nanos(&w.file)?);
        {
            // 索引は、DBのロックを取ってから変える。取らないと、同時に来た操作が古い大きさで上書きしてしまう
            let mut db = self.db();
            if date != image.shown_time() {
                // 条件の中で借りると、索引を変えるときまで持ち続けて固まる
                let now = self.index().image(id).cloned();
                // 書いている間に、ほかの操作で日時が決まっていれば、そちらを使う
                if let Some(mut now) = now.filter(|i| i.image_date == image.image_date) {
                    now.image_date = Some(date);
                    let tx = db.transaction()?;
                    tx.change(id, &now, false)?;
                    tx.commit()?;
                    self.index_mut().put(id, now);
                }
            }
            self.index_mut().rewritten(id, size, mtime);
            let done = self.queue.number(id) == Some(number);
            let state = FileState {
                size,
                mtime,
                info: w.metadata.info,
                xmp: w.metadata.xmp.as_deref(),
                body_changed: external,
            };
            db.written(id, &state, done)?;
            // 占有している間に伝え終える。これを待たずに開かせると、古い大きさのまま読まれる。
            // 開かれていない画像だけを書くので、カーネルが読み込みの応答を待って止まることはない
            drop(db);
            let mut nodes = self.queue.state().notify.get(&id).cloned().unwrap_or_default();
            if w.changed || external {
                nodes.extend(image.nodes(id));
            }
            if let Some(l) = self.listener() {
                l.rewritten(&nodes.into_iter().collect::<Vec<_>>());
            }
            // 待ちでなくなると、カーネルが大きさを覚えるようになる。必ず知らせた後に外す
            let mut s = self.queue.state();
            if done && s.waiting.get(&id) == Some(&number) {
                s.waiting.remove(&id);
                s.notify.remove(&id);
            }
        }
        debug!(target: "operation", "タグを書きました: {} {:?} {:?}", image.path.display(), labels.subjects, labels.names);
        Ok(w.changed)
    }
}
