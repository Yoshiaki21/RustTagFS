//! 元フォルダ・DB・索引をまとめて扱う。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use rayon::prelude::*;
use tagfs_meta::{Format, ImageInfo, Metadata, Writer, XmpKind, body_hash, read_metadata};
use tracing::{error, info, warn};

use crate::db::{Db, Loaded, Record};
use crate::index::{Image, ImageId, Index, NEW, Names, TagId, file_name};
use crate::names::fold;
use crate::queue::{Queue, SETTLE, is_recent};
use crate::scan::{Found, scan};
use crate::tree::{self, Tree};
use crate::upload::{self, Uploads};
use crate::{Error, FolderId, Node, Result, is_target, tags};

/// 起動時に行ったことの件数と時間。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartReport {
    pub images: usize,
    pub added: usize,
    pub changed: usize,
    /// 中身は同じで場所だけ変わった画像
    pub moved: usize,
    pub removed: usize,
    /// 編集でタグが消えていたため、書き戻し待ちにした画像
    pub restored: usize,
    /// 中身を読んだ画像。変更がなければ0
    pub read: usize,
    /// 構造が壊れているなどで読めなかった画像
    pub unreadable: usize,
    /// 規則外のタグしか持たず、どこにも表示されない画像
    pub hidden: usize,
    /// 読めなかった場所の数
    pub scan_errors: usize,
    /// 前回の書き込みの途中で残っていて、`.rusttagfs/failed/` へ移したファイル
    pub leftovers: usize,
    pub load_time: Duration,
    pub scan_time: Duration,
    pub read_time: Duration,
    pub save_time: Duration,
    pub index_time: Duration,
}

/// 変更をカーネルへ伝える相手。
pub trait Listener: Send + Sync {
    /// 中身が変わった。大きさと中身のキャッシュを捨てること。呼び出しは、伝え終わるまで戻らないこと。
    fn rewritten(&self, nodes: &[Node]);
    /// 大きさのキャッシュだけを捨てること。FUSE の応答中に呼ばれるので、中身のキャッシュには触らないこと
    /// （読み込み中のページを待つと、それに応答するスレッドがなくなって固まることがある）。
    fn forget_size(&self, nodes: &[Node]);
    /// フォルダのこの名前について、覚えていることを捨てること。FUSE の応答中に呼ばれるので、待たずに戻ること。
    fn changed_name(&self, folder: Node, name: &str);
    /// これらのフォルダの中身が変わった。開いているソフトの表示を更新させること。待たずに戻ること。
    fn refresh(&self, folders: &[Node]);
    /// `name` として受け取ったデータを取り込めず、`place` に残した。待たずに戻ること。
    fn failed(&self, _name: &str, _place: &Path) {}
}

/// 変更を、同じものが見えているすべての場所について伝える。索引を持たずに呼ぶこと。
pub(crate) struct Teller<'a> {
    to: &'a dyn Listener,
    library: &'a Library,
}

impl Teller<'_> {
    fn everywhere(&self, nodes: &[Node]) -> Vec<Node> {
        let index = self.library.index();
        let all: HashSet<Node> = nodes.iter().flat_map(|n| index.everywhere(*n)).collect();
        all.into_iter().collect()
    }

    pub fn rewritten(&self, nodes: &[Node]) {
        self.to.rewritten(&self.everywhere(nodes));
    }

    pub fn forget_size(&self, nodes: &[Node]) {
        self.to.forget_size(&self.everywhere(nodes));
    }

    pub fn changed_name(&self, folder: Node, name: &str) {
        for f in self.everywhere(&[folder]) {
            self.to.changed_name(f, name);
        }
    }

    pub fn refresh(&self, folders: &[Node]) {
        // 複数のタグのフォルダでは、名前が元のタグでのものと違うことがある
        let gone = self.library.index().take_gone();
        for (place, name) in gone {
            self.to.changed_name(Node::Folder(FolderId::Place(place)), &name);
        }
        self.to.refresh(&self.everywhere(folders));
    }

    pub fn failed(&self, name: &str, place: &Path) {
        self.to.failed(name, place);
    }
}

/// 消した画像を入れる、OSのゴミ箱。
pub trait Recycler: Send + Sync {
    /// ゴミ箱へ移し、移した先を返す。入れられないときは、完全に消さずにエラーを返すこと。
    fn recycle(&self, path: &Path) -> std::io::Result<PathBuf>;
}

/// ロックは「画像ごとのロック（queue）→ DB → 索引」の順に取る。索引を持ったまま、ほかを取らない。
/// 索引を変えるときは、必ずDBのロックも取る。
pub struct Library {
    root: PathBuf,
    pub(crate) db: Mutex<Db>,
    index: RwLock<Index>,
    pub(crate) queue: Queue,
    pub(crate) writer: Writer,
    listener: OnceLock<Box<dyn Listener>>,
    recycler: OnceLock<Box<dyn Recycler>>,
    pub(crate) uploads: Uploads,
}

/// 調べ直しが必要な画像。
struct Todo {
    found: Found,
    /// DBに同じパスの記録があれば、その番号
    old: Option<ImageId>,
}

impl Library {
    /// DBと元フォルダを突き合わせ、索引を作る。元フォルダの画像には書き込まない。
    pub fn open(root: &Path, db_path: &Path, exiftool: &Path) -> Result<(Self, StartReport)> {
        let mut report = StartReport::default();
        let mut clock = Instant::now();
        let mut lap = || std::mem::replace(&mut clock, Instant::now()).elapsed();

        report.leftovers = upload::recover(root)?;
        let mut db = Db::open(db_path)?;
        let Loaded {
            tags: mut tag_rows,
            mut images,
            mut pending,
            placing,
        } = db.load()?;
        report.load_time = lap();

        let scanned = scan(root)?;
        report.scan_errors = scanned.errors;
        if let Some(path) = scanned.nested {
            return Err(Error::Nested(path));
        }
        if scanned.files.is_empty() && !images.is_empty() {
            return Err(Error::SourceEmpty(images.len()));
        }
        let (mut todo, mut missing) = compare(scanned.files, &images);
        if scanned.errors > 0 && !missing.is_empty() {
            warn!(
                "読めない場所があるため、見つからない {} 枚の記録を残します",
                missing.len()
            );
            // 記録は残すが、実体を確かめられないので今回は見せない
            for id in std::mem::take(&mut missing) {
                images.remove(&id);
            }
        }
        report.scan_time = lap();

        let moves = find_moves(&mut todo, &mut missing, &images);
        report.read = todo.len();
        let read: Vec<_> = todo
            .par_iter()
            .map(|t| read_metadata(&root.join(&t.found.path)))
            .collect();
        report.read_time = lap();

        let clashes = find_clashes(&images, &missing);
        let mut recent = Vec::new();
        if !(todo.is_empty() && moves.is_empty() && missing.is_empty() && clashes.is_empty()) {
            report.removed = missing.len();
            report.moved = moves.len();
            let before = todo
                .iter()
                .map(|t| t.old.map(|id| Before::load(&db, id)).transpose())
                .collect::<Result<Vec<_>>>()?;
            let tx = db.transaction()?;
            for id in &missing {
                tx.remove(*id)?;
                images.remove(id);
            }
            // 名前を決め直す画像。前の記録があれば、変わっていないフォルダでの名前は保つ
            let mut settling: Vec<(Option<ImageId>, Settle)> = Vec::new();
            for id in clashes {
                if let Some(i) = images.get(&id) {
                    settling.push((Some(id), Settle::Clash(i.clone())));
                }
            }
            // 場所を入れ替える移動でも一意の制約に触れないよう、先に仮の場所へ逃がす
            for (id, path) in moves {
                tx.park(id)?;
                if let Some(i) = images.get(&id) {
                    settling.push((Some(id), Settle::Moved(i.moved_to(&path))));
                }
            }
            for ((t, meta), before) in todo.into_iter().zip(read).zip(before) {
                let old = t.old.and_then(|id| images.get(&id).map(|i| (id, i)));
                let meta = meta
                    .inspect_err(|e| {
                        warn!("{}: {e}", t.found.path.display());
                        report.unreadable += 1;
                    })
                    .ok();
                if meta.as_ref().is_some_and(|m| m.xmp_kind == XmpKind::Broken) {
                    warn!("{}: XMPが壊れているため、タグを読めません", t.found.path.display());
                }
                let waiting = old.is_some_and(|(id, _)| pending.contains(&id));
                let known = old
                    .map(|(id, i)| Ok::<_, Error>((i, tx.was_managed(id)?)))
                    .transpose()?;
                let (mut record, restore) = decide(t.found, known, waiting, meta, |tag| {
                    let (id, new) = tx.tag(tag)?;
                    if new {
                        tag_rows.push((id, tag.as_str().to_owned(), tag.key()));
                    }
                    Ok(id)
                })?;
                let path = root.join(&record.image.path);
                if let (Some((_, old)), Some(before)) = (old, before) {
                    before.redate(old, &mut record, &path);
                }
                match old {
                    Some(_) => report.changed += 1,
                    None => report.added += 1,
                }
                settling.push((old.map(|(id, _)| id), Settle::Read(Box::new(record), restore)));
            }
            let settled: HashSet<ImageId> = settling.iter().filter_map(|(id, _)| *id).collect();
            let empty = Index::default();
            let mut names = Names::new(&empty);
            for (id, i) in images.iter().filter(|(id, _)| !settled.contains(id)) {
                names.change(*id, None, Some(i));
            }
            // 元の名前のまま使えるものを先に確保し、残りに番号を付ける。同じ名前なら、前からあるものが先
            settling.sort_by_key(|(id, _)| id.unwrap_or(ImageId::MAX));
            let mut used: HashMap<(FolderId, String), usize> = HashMap::new();
            for (n, (_, s)) in settling.iter().enumerate() {
                let i = s.image();
                for f in i.folders() {
                    let name = i.name_in(f);
                    if !names.is_used(f, name, NEW) {
                        used.entry((f, fold(name).into_owned())).or_insert(n);
                    }
                }
            }
            for (n, (old, mut s)) in settling.into_iter().enumerate() {
                let before = old.and_then(|id| images.get(&id).cloned());
                let image = s.image_mut();
                for f in image.folders() {
                    let want = image.name_in(f).clone();
                    if used.get(&(f, fold(&want).into_owned())) == Some(&n) {
                        continue;
                    }
                    // 先に確保された名前も避ける
                    let taken = |name: &str| {
                        names.is_used(f, name, NEW) || used.get(&(f, fold(name).into_owned())).is_some_and(|m| *m != n)
                    };
                    let last = before.as_ref().filter(|b| b.is_in(f)).map(|b| b.name_in(f).clone());
                    let name = match last.filter(|b| !taken(b)) {
                        Some(b) => b,
                        None => crate::names::unique(&want, taken).into(),
                    };
                    if before.as_ref().is_some_and(|b| b.is_in(f) && *b.name_in(f) != name) {
                        info!("{want} の表示名を {name} に変えました（ほかの画像と重なるため）");
                    }
                    image.set_name(f, name);
                }
                let id = match &s {
                    Settle::Clash(i) | Settle::Moved(i) => {
                        let id = old.unwrap_or(NEW);
                        tx.change(id, i, false)?;
                        id
                    }
                    Settle::Read(record, restore) => {
                        let id = tx.put(old, record)?;
                        if *restore {
                            tx.queue_write(id)?;
                            pending.insert(id);
                            report.restored += 1;
                        }
                        // 編集ソフトが、まだ書いている途中かもしれない
                        if pending.contains(&id) && is_recent(record.image.mtime) {
                            recent.push(id);
                        }
                        id
                    }
                };
                let image = s.into_image();
                names.change(id, None, Some(&image));
                images.insert(id, image);
            }
            tx.commit()?;
        }
        report.save_time = lap();

        report.images = images.len();
        report.hidden = images
            .values()
            .filter(|i| i.tags.is_empty() && i.has_other_tags)
            .count();
        let tree = Tree::read(root, &Tree::default()).unwrap_or_else(|e| {
            error!(
                "{} を読めないため、決めたフォルダを見せず、新しい画像をタグごとのフォルダに分けません: {e}",
                tree::file(root).display()
            );
            Tree::unreadable()
        });
        let index = Index::build(tag_rows, images, tree);
        report.index_time = lap();
        info!("起動時の走査: {report:?}");
        if report.hidden > 0 {
            warn!(
                "規則外のタグしか持たないため表示されない画像が {} 枚あります",
                report.hidden
            );
        }
        // 見せない画像（実体を確かめられなかったもの）は書かず、待ちのまま残す
        pending.retain(|id| index.image(*id).is_some());
        let library = Self {
            root: root.to_owned(),
            db: Mutex::new(db),
            index: RwLock::new(index),
            queue: Queue::new(pending, placing),
            writer: Writer::new(exiftool),
            listener: OnceLock::new(),
            recycler: OnceLock::new(),
            uploads: Uploads::default(),
        };
        for id in recent {
            library.queue.hold(id, SETTLE);
        }
        Ok((library, report))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 索引を読む。持っている間にファイルやDBを触らないこと。
    pub fn index(&self) -> RwLockReadGuard<'_, Index> {
        self.index.read().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn index_mut(&self) -> RwLockWriteGuard<'_, Index> {
        self.index.write().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn db(&self) -> MutexGuard<'_, Db> {
        self.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 変更を伝える相手を決める。1回だけ呼べる。
    pub fn set_listener(&self, listener: Box<dyn Listener>) {
        let _ = self.listener.set(listener);
    }

    /// 消した画像の行き先。決めなければ `.trash/` へ移す。
    pub fn set_recycler(&self, recycler: Box<dyn Recycler>) {
        let _ = self.recycler.set(recycler);
    }

    pub(crate) fn recycler(&self) -> Option<&dyn Recycler> {
        self.recycler.get().map(|r| &**r)
    }

    pub(crate) fn listener(&self) -> Option<Teller<'_>> {
        self.listener.get().map(|l| Teller {
            to: &**l,
            library: self,
        })
    }

    pub fn with_db<T>(&self, f: impl FnOnce(&mut Db) -> T) -> T {
        f(&mut self.db.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// 変更・追加された画像と、見つからない画像を求める。
fn compare(files: Vec<Found>, images: &HashMap<ImageId, Image>) -> (Vec<Todo>, HashSet<ImageId>) {
    let by_path: HashMap<&Path, (ImageId, &Image)> = images.iter().map(|(id, i)| (&*i.path, (*id, i))).collect();
    let mut missing: HashSet<ImageId> = images.keys().copied().collect();
    let mut todo = Vec::new();
    for found in files {
        match by_path.get(&*found.path) {
            Some((id, i)) => {
                missing.remove(id);
                if (i.size, i.mtime) != (found.size, found.mtime) {
                    todo.push(Todo { found, old: Some(*id) });
                }
            }
            None => todo.push(Todo { found, old: None }),
        }
    }
    (todo, missing)
}

/// 起動時に、名前を決めてから記録する画像。
enum Settle {
    Clash(Image),
    Moved(Image),
    /// 中身を読んだもの。真なら、DBの内容をファイルへ書き戻す
    Read(Box<Record>, bool),
}

impl Settle {
    fn image(&self) -> &Image {
        match self {
            Self::Clash(i) | Self::Moved(i) => i,
            Self::Read(r, _) => &r.image,
        }
    }

    fn image_mut(&mut self) -> &mut Image {
        match self {
            Self::Clash(i) | Self::Moved(i) => i,
            Self::Read(r, _) => &mut r.image,
        }
    }

    fn into_image(self) -> Image {
        match self {
            Self::Clash(i) | Self::Moved(i) => i,
            Self::Read(r, _) => r.image,
        }
    }
}

/// 同じフォルダの中で、前の画像と名前が重なるもの。CachyOS では並べられる `a.png` と `A.png` が、
/// Windows では重なる。前に見せられなかった画像の名前が、その間に使われていることもある。
fn find_clashes(images: &HashMap<ImageId, Image>, missing: &HashSet<ImageId>) -> Vec<ImageId> {
    let mut ids: Vec<ImageId> = images.keys().copied().filter(|id| !missing.contains(id)).collect();
    ids.sort_unstable();
    let mut seen = HashSet::with_capacity(ids.len());
    ids.retain(|id| {
        let image = &images[id];
        let mut clash = false;
        for f in image.folders() {
            clash |= !seen.insert((f, fold(image.name_in(f))));
        }
        clash
    });
    ids
}

/// 停止中の移動・改名を見つける。見分けのつかないものは、新しい画像として読み直す。
fn find_moves(
    todo: &mut Vec<Todo>,
    missing: &mut HashSet<ImageId>,
    images: &HashMap<ImageId, Image>,
) -> Vec<(ImageId, PathBuf)> {
    let gone: Vec<_> = missing.iter().map(|id| (*id, &images[id])).collect();
    let new: Vec<_> = todo.iter().filter(|t| t.old.is_none()).map(|t| &t.found).collect();
    let pairs = pair_moves(&gone, &new);
    let mut moves = Vec::new();
    todo.retain(|t| match pairs.get(&t.found.path) {
        Some(id) if t.old.is_none() => {
            missing.remove(id);
            moves.push((*id, t.found.path.clone()));
            false
        }
        _ => true,
    });
    moves
}

/// なくなった画像と新しいファイルのうち、サイズと更新時刻（ナノ秒）が一致する組を、移動・改名とみなす。
/// 候補が2つ以上あれば、ファイル名も同じ組を選ぶ。それでも1つに決まらなければ、決めつけない。
pub(crate) fn pair_moves(gone: &[(ImageId, &Image)], new: &[&Found]) -> HashMap<PathBuf, ImageId> {
    let mut pairs = pair_by(gone, new, |_| None);
    // 続けて作ったファイルや、時刻を秒までしか残さないソフトが写したファイルでは、更新時刻が重なる。
    // フォルダごと移動されたときに全部を別の画像とみなさないよう、ファイル名でも見分ける
    let taken: HashSet<ImageId> = pairs.values().copied().collect();
    let gone: Vec<_> = gone.iter().filter(|(id, _)| !taken.contains(id)).copied().collect();
    let new: Vec<_> = new.iter().filter(|f| !pairs.contains_key(&f.path)).copied().collect();
    pairs.extend(pair_by(&gone, &new, |p| p.file_name().map(ToOwned::to_owned)));
    pairs
}

/// サイズと更新時刻と `extra` が同じものが、両方に1つずつだけある組。
fn pair_by(
    gone: &[(ImageId, &Image)],
    new: &[&Found],
    extra: impl Fn(&Path) -> Option<OsString>,
) -> HashMap<PathBuf, ImageId> {
    let mut groups: HashMap<_, (Vec<ImageId>, Vec<&Path>)> = HashMap::new();
    for (id, i) in gone {
        let key = (i.size, i.mtime, extra(&i.path));
        groups.entry(key).or_default().0.push(*id);
    }
    for f in new {
        let key = (f.size, f.mtime, extra(&f.path));
        groups.entry(key).or_default().1.push(&f.path);
    }
    groups
        .into_values()
        .filter_map(|(gone, new)| match (&gone[..], &new[..]) {
            ([id], [path]) => Some((path.to_path_buf(), *id)),
            _ => None,
        })
        .collect()
}

/// `rusttagfs:Names` のうち、使えるもの。タグ（比較用の値）と名前の組にする。
pub(crate) fn split_labels<'a>(labels: &'a [String], file: &str) -> impl Iterator<Item = (String, &'a str)> {
    labels.iter().filter_map(move |l| {
        let (tag, name) = l.split_once('/')?;
        let tag = tags::TagName::parse(tag).ok()?;
        is_label(name, file).then(|| (tag.key(), name))
    })
}

/// 実ファイルが `file` の画像を、フォルダの中で `name` と見せてよいか。
pub(crate) fn is_label(name: &str, file: &str) -> bool {
    is_target(name)
        && !name.starts_with('.')
        && name.len() <= 255
        && !name.contains(|c: char| c == '/' || c.is_control())
        && Format::from_extension(name) == Format::from_extension(file)
}

/// 絵が変わった画像で、新しく見せる更新日時。
///
/// OS は、更新日時が同じなら古いサムネイルを使い続ける。Dolphin は秒までしか比べないので、秒が必ず変わるようにする。
pub(crate) fn fresh_time(time: i64, shown: i64) -> i64 {
    const SECOND: i64 = 1_000_000_000;
    match time.div_euclid(SECOND) == shown.div_euclid(SECOND) {
        true => shown.saturating_add(SECOND),
        false => time,
    }
}

/// 外部で編集される前の、画像の記録。読み直した結果をDBに書くと消えるので、その前に取っておく。
#[derive(Clone, Copy)]
pub(crate) struct Before {
    info: Option<ImageInfo>,
    hash: Option<[u8; 32]>,
}

impl Before {
    pub fn load(db: &Db, id: ImageId) -> Result<Self> {
        Ok(Self {
            info: db.info(id)?,
            hash: db.hash(id)?,
        })
    }

    /// 絵が変わったか。タグなどのメタデータだけの変更では偽になる。確かめられなければ偽。
    pub fn is_redrawn(&self, now: &ImageInfo, path: &Path) -> bool {
        match (self.info, self.hash) {
            (None, _) => false,
            (Some(info), _) if info != *now => true,
            (_, None) => false,
            (_, hash) => body_hash(path).is_ok_and(|h| h.is_some() && h != hash),
        }
    }

    /// 外部で絵が変わった画像の、見せる更新日時を新しくする。
    ///
    /// このためだけにファイルへ書くことはしない。書き込み待ちの間はDBのタグを正とするので、続けて外部で変えたタグを
    /// 失うため。次にタグを書くときに一緒に書く。それまでは、ファイルの日時のほうが古い。
    pub fn redate(&self, old: &Image, record: &mut Record, path: &Path) {
        // 日時の記録がなければ、ファイルの更新日時を見せている
        let (Some(info), Some(known), Some(found)) = (&record.info, old.image_date, record.image.image_date) else {
            return;
        };
        record.image.image_date = Some(match self.is_redrawn(info, path) {
            true if found > known => fresh_time(found, known),
            true => fresh_time(record.image.mtime, known),
            false => found.max(known),
        });
    }
}

/// 読み取った内容とDBの記録から、画像の新しい状態を決める（指示書7章と docs/決定事項.md）。
/// 名前がほかの画像と重ならないようにするのは、呼び出し側で行うこと。
/// `old` は、前の記録と、そのとき印があったか。2つ目の戻り値が真なら、DBの内容をファイルへ書き戻す必要がある。
pub(crate) fn decide(
    found: Found,
    old: Option<(&Image, bool)>,
    waiting: bool,
    meta: Option<Metadata>,
    mut tag_id: impl FnMut(&tags::TagName) -> Result<i64>,
) -> Result<(Record, bool)> {
    let info = meta.as_ref().map(|m| m.info);
    let managed = meta.as_ref().is_some_and(|m| m.managed);
    let file = file_name(&found.path);
    let mut image = Image {
        path: found.path,
        name: file.as_str().into(),
        size: found.size,
        mtime: found.mtime,
        image_date: None,
        tags: Vec::new(),
        names: BTreeMap::new(),
        has_other_tags: false,
    };
    let subjects = meta.as_ref().map(|m| &m.subjects[..]).unwrap_or_default();
    let (usable, others) = tags::split(subjects);
    // 前から印がなく、外部でタグが付いただけなら、編集で消えたのではないのでファイルに従う
    let lost = |had: bool| !managed && (had || subjects.is_empty());
    if let Some((old, _)) = old.filter(|(_, had)| waiting || lost(*had)) {
        // 書き込み待ちか、編集で印が消えた。タグはDBを正とする。控えの XMP は上書きしない
        image.tags.clone_from(&old.tags);
        image.names.clone_from(&old.names);
        image.name = old.name.clone();
        image.image_date = old.image_date;
        image.has_other_tags = old.has_other_tags;
        // 読めない画像には書き戻せない。次に変わったときに改めて判断する
        let restore = meta.is_some() && !waiting;
        return Ok((
            Record {
                image,
                managed,
                info,
                other_tags: None,
                xmp: None,
            },
            restore,
        ));
    }
    let labels = meta.as_ref().map(|m| &m.names[..]).unwrap_or_default();
    let labels: HashMap<String, &str> = split_labels(labels, &file).collect();
    for tag in &usable {
        let id: TagId = tag_id(tag)?;
        let name = labels.get(&tag.key()).copied().unwrap_or(&file);
        image.add_tag(id, name.into());
    }
    image.has_other_tags = !others.is_empty();
    image.image_date = meta.as_ref().and_then(|m| m.image_date);
    if let Some((old, _)) = old.filter(|(o, _)| o.is_untagged() && image.tags.is_empty()) {
        image.name = old.name.clone();
    }
    let xmp = meta.and_then(|m| m.xmp);
    Ok((
        Record {
            image,
            managed,
            info,
            other_tags: Some(others),
            xmp,
        },
        false,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tagfs_meta::testimg::{png, png_chunk};

    #[test]
    fn 新しい日時は秒まで変わる() {
        const S: i64 = 1_000_000_000;
        assert_eq!(fresh_time(7 * S + 5, 5 * S), 7 * S + 5);
        assert_eq!(fresh_time(3 * S, 5 * S), 3 * S, "前の日時より古くてもよい");
        assert_eq!(fresh_time(5 * S + 9, 5 * S + 1), 6 * S + 1);
        assert_eq!(fresh_time(-1, -S), -S + S, "1970年より前");
    }

    #[test]
    fn 絵の変化を見分ける() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        let write = |seed, text: &[u8]| {
            std::fs::write(&path, png(20, 10, seed, 300, &[png_chunk(b"tEXt", text)])).unwrap();
            read_metadata(&path).unwrap().info
        };
        let info = write(1, b"a\0b");
        let known = Before {
            info: Some(info),
            hash: body_hash(&path).unwrap(),
        };
        assert!(!known.is_redrawn(&write(1, b"a\0long text"), &path));
        let other = write(2, b"a\0b");
        assert_eq!(other, info, "ハッシュを比べないと分からない");
        assert!(known.is_redrawn(&other, &path));
        assert!(!Before { hash: None, ..known }.is_redrawn(&other, &path));
        assert!(!Before { info: None, ..known }.is_redrawn(&other, &path));
    }
}
