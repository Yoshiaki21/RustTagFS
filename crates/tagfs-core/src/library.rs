//! 元フォルダ・DB・索引をまとめて扱う。

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use rayon::prelude::*;
use tagfs_meta::{Metadata, Writer, XmpKind, read_metadata};
use tracing::{info, warn};

use crate::db::{Db, Loaded, Record};
use crate::index::{Image, ImageId, Index};
use crate::names::fold;
use crate::queue::{Queue, SETTLE, is_recent};
use crate::scan::{Found, scan};
use crate::upload::{self, Uploads};
use crate::{Error, FolderId, Node, Result, names, tags};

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
    fn changed_name(&self, folder: FolderId, name: &str);
    /// これらのフォルダの中身が変わった。開いているソフトの表示を更新させること。待たずに戻ること。
    fn refresh(&self, folders: &[Node]);
    /// `name` として受け取ったデータを取り込めず、`place` に残した。待たずに戻ること。
    fn failed(&self, _name: &str, _place: &Path) {}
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
            let tx = db.transaction()?;
            for id in &missing {
                tx.remove(*id)?;
                images.remove(id);
            }
            // 見せない記録の名前も使えないので、DBにある名前をすべて数える
            let mut used: HashSet<String> = tx.names()?;
            for id in clashes {
                if let Some(i) = images.get_mut(&id) {
                    let name = names::unique(&i.name, |n| used.contains(&*fold(n)));
                    tx.moved(id, &i.path, &name)?;
                    used.insert(fold(&name).into_owned());
                    info!("{} の表示名を {name} に変えました（ほかの画像と重なるため）", i.name);
                    i.name = name.into();
                }
            }
            for (id, _) in &moves {
                if let Some(i) = images.get(id) {
                    used.remove(&*fold(&i.name));
                }
            }
            let wanted = moves
                .iter()
                .map(|(_, p)| p)
                .chain(todo.iter().filter(|t| t.old.is_none()).map(|t| &t.found.path));
            let mut names = assign_names(wanted, &mut used).into_iter();
            // 名前を入れ替える移動でも一意の制約に触れないよう、先に仮の名前へ逃がす
            for (id, _) in &moves {
                tx.park(*id)?;
            }
            for (id, path) in moves {
                let name = names.next().unwrap_or_default();
                tx.moved(id, &path, &name)?;
                if let Some(i) = images.get_mut(&id) {
                    i.path = path;
                    i.name = name.into();
                }
            }
            for (t, meta) in todo.into_iter().zip(read) {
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
                let name = match old {
                    Some((_, i)) => i.name.to_string(),
                    None => names.next().unwrap_or_default(),
                };
                let waiting = old.is_some_and(|(id, _)| pending.contains(&id));
                let known = old
                    .map(|(id, i)| Ok::<_, Error>((i, tx.was_managed(id)?)))
                    .transpose()?;
                let (record, restore) = decide(t.found, name, known, waiting, meta, |tag| {
                    let (id, new) = tx.tag(tag)?;
                    if new {
                        tag_rows.push((id, tag.as_str().to_owned(), tag.key()));
                    }
                    Ok(id)
                })?;
                let old = old.map(|(id, _)| id);
                match old {
                    Some(_) => report.changed += 1,
                    None => report.added += 1,
                }
                let id = tx.put(old, &record)?;
                if restore {
                    tx.queue_write(id)?;
                    pending.insert(id);
                    report.restored += 1;
                }
                // 編集ソフトが、まだ書いている途中かもしれない
                if pending.contains(&id) && is_recent(record.image.mtime) {
                    recent.push(id);
                }
                images.insert(id, record.image);
            }
            tx.commit()?;
        }
        report.save_time = lap();

        report.images = images.len();
        report.hidden = images
            .values()
            .filter(|i| i.tags.is_empty() && i.has_other_tags)
            .count();
        let index = Index::build(tag_rows, images);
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
            queue: Queue::new(pending),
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

    pub(crate) fn listener(&self) -> Option<&dyn Listener> {
        self.listener.get().map(|l| &**l)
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

/// 前の画像と表示名が重なるもの。CachyOS では並べられる `a.png` と `A.png` が、Windows では重なる。
fn find_clashes(images: &HashMap<ImageId, Image>, missing: &HashSet<ImageId>) -> Vec<ImageId> {
    let mut ids: Vec<ImageId> = images.keys().copied().filter(|id| !missing.contains(id)).collect();
    ids.sort_unstable();
    let mut seen = HashSet::new();
    ids.retain(|id| !seen.insert(fold(&images[id].name)));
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

/// 新しい画像の表示名を決める。元の名前のまま使えるものを先に確保し、残りに番号を付ける。
fn assign_names<'a>(paths: impl Iterator<Item = &'a PathBuf>, used: &mut HashSet<String>) -> Vec<String> {
    let wanted: Vec<String> = paths
        .map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
        .collect();
    let free: Vec<bool> = wanted.iter().map(|n| used.insert(fold(n).into_owned())).collect();
    let mut out = Vec::with_capacity(wanted.len());
    for (name, free) in wanted.into_iter().zip(free) {
        let name = if free {
            name
        } else {
            names::unique(&name, |n| used.contains(&*fold(n)))
        };
        used.insert(fold(&name).into_owned());
        out.push(name);
    }
    out
}

/// 読み取った内容とDBの記録から、画像の新しい状態を決める（指示書7章と docs/決定事項.md）。
/// `old` は、前の記録と、そのとき印があったか。2つ目の戻り値が真なら、DBの内容をファイルへ書き戻す必要がある。
pub(crate) fn decide(
    found: Found,
    name: String,
    old: Option<(&Image, bool)>,
    waiting: bool,
    meta: Option<Metadata>,
    mut tag_id: impl FnMut(&tags::TagName) -> Result<i64>,
) -> Result<(Record, bool)> {
    let info = meta.as_ref().map(|m| m.info);
    let managed = meta.as_ref().is_some_and(|m| m.managed);
    let mut image = Image {
        path: found.path,
        name: name.into(),
        size: found.size,
        mtime: found.mtime,
        image_date: None,
        tags: Vec::new(),
        has_other_tags: false,
    };
    let subjects = meta.as_ref().map(|m| &m.subjects[..]).unwrap_or_default();
    let (usable, others) = tags::split(subjects);
    // 前から印がなく、外部でタグが付いただけなら、編集で消えたのではないのでファイルに従う
    let lost = |had: bool| !managed && (had || subjects.is_empty());
    if let Some((old, _)) = old.filter(|(_, had)| waiting || lost(*had)) {
        // 書き込み待ちか、編集で印が消えた。タグはDBを正とする。控えの XMP は上書きしない
        image.tags.clone_from(&old.tags);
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
    for tag in &usable {
        image.tags.push(tag_id(tag)?);
    }
    image.has_other_tags = !others.is_empty();
    image.image_date = meta.as_ref().and_then(|m| m.image_date);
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
