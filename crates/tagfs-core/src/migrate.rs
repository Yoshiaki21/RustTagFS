//! ジャンル別フォルダからの移行（指示書10章）。
//!
//! 現在のフォルダは読むだけで、書き込みは新しい元フォルダにだけ行う。画像は完成させてから置くので、
//! 途中で止まっても、続きから再開できる。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rayon::prelude::*;
#[cfg(windows)]
use tagfs_meta::set_readonly;
use tagfs_meta::{
    ImageInfo, MetaError, TEMP_PREFIX, TagUpdate, Writer, body_hash, check, metadata_amount, outside_xmp_hash,
    read_metadata,
};
use unicode_normalization::UnicodeNormalization;

use crate::index::file_name;
use crate::library::{is_label, split_labels};
use crate::scan::{is_os_trash, mtime_nanos};
use crate::upload::place;
use crate::{TRASH_DIR, TagName, WORK_DIR, is_target, names};

/// 移行の途中であることを示すファイル。中身は計画の指紋。終わると `DONE` に改名する
const RUNNING: &str = "migrating";
const DONE: &str = "migrated";
/// 画像として読めず、そのまま写したファイルの置き場所
const UNREADABLE: &str = "unreadable";

/// フォルダをどうタグにするか。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Rule {
    /// 全階層をそれぞれタグにする
    #[default]
    All,
    /// 一番下の階層だけをタグにする
    Leaf,
    /// `風景_海` のようにつないだ1つのタグにする
    Joined,
    /// 直接指定する
    Tags(Vec<String>),
    /// 移行しない
    Exclude,
}

/// フォルダとタグの対応表。フォルダは、現在のフォルダからの相対パス（直下は `.`）で表す。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Map {
    pub default: Rule,
    pub folders: BTreeMap<String, Rule>,
}

/// 現在のフォルダにある画像1枚。
#[derive(Clone, Debug)]
pub struct Source {
    pub path: PathBuf,
    pub folder: String,
    pub size: u64,
    mtime: i64,
    info: ImageInfo,
    image_date: Option<i64>,
    /// 付くタグ
    pub tags: Vec<String>,
    /// 前に本ソフトで付けた、タグ（比較用の値）ごとの名前
    names: HashMap<String, String>,
}

/// 新しい元フォルダに置く画像1枚。
#[derive(Clone, Debug)]
pub struct Output {
    pub name: String,
    /// 写すファイル（`Plan::sources` の番号）
    pub keep: usize,
    /// まとめる全ファイル。`keep` を含む
    pub members: Vec<usize>,
    pub tags: Vec<String>,
    /// タグごとの名前（`<タグ>/<名前>`）。`name` と違うものだけ
    pub names: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct FolderPlan {
    pub path: String,
    pub images: usize,
    pub rule: Rule,
    pub tags: Vec<String>,
    /// タグにできない名前と理由
    pub problems: Vec<String>,
    /// 対応表に書かれていたか
    pub listed: bool,
}

/// 別々の場所のフォルダが、同じタグになるもの。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mixed {
    pub tag: String,
    pub folders: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub sources: Vec<Source>,
    pub outputs: Vec<Output>,
    pub folders: Vec<FolderPlan>,
    /// タグごとの枚数（まとめた後）
    pub tags: Vec<(String, usize)>,
    pub mixed: Vec<Mixed>,
    /// 画像として読めないファイル。そのまま別の場所へ写す
    pub unreadable: Vec<(PathBuf, String)>,
    /// 途中で切れているなど、問題はあるが移行するファイル
    pub damaged: Vec<(PathBuf, String)>,
    /// 対象外で、移行しないもの
    pub skipped: Vec<(PathBuf, String)>,
    /// 引き継がない `dc:subject`
    pub dropped: Vec<(PathBuf, String)>,
    /// 読めなかったフォルダなど。残っている間は実行しない
    pub errors: Vec<(PathBuf, String)>,
    /// 対応表にあるが、画像のないフォルダ
    pub unknown: Vec<String>,
    /// 写すファイルの合計
    pub bytes: u64,
    /// まとめて減る大きさ
    pub saved: u64,
}

/// 検証の結果。`problem` がなければ合格。
#[derive(Clone, Debug)]
pub struct Checked {
    pub path: PathBuf,
    pub to: PathBuf,
    pub tags: Vec<String>,
    pub problem: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum MigrateError {
    #[error("読み書きに失敗しました: {0}")]
    Io(#[from] io::Error),
    #[error("新しい元フォルダが空ではありません")]
    NotEmpty,
    #[error("この移行は、もう終わっています")]
    Finished,
    #[error(
        "途中まで実行した計画と、今の計画が違います。対応表か現在のフォルダが変わっています。元に戻すか、別の新しい元フォルダを使ってください"
    )]
    Changed,
}

/// 進み具合を伝える。引数は、終わった件数と全体の件数。別々のスレッドから呼ばれる。
pub type Progress<'a> = &'a (dyn Fn(usize, usize) + Sync);

struct Counter<'a> {
    done: std::sync::atomic::AtomicUsize,
    all: usize,
    to: Progress<'a>,
}

impl<'a> Counter<'a> {
    fn new(all: usize, to: Progress<'a>) -> Self {
        Self {
            done: 0.into(),
            all,
            to,
        }
    }

    fn step(&self) {
        let n = self.done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        (self.to)(n, self.all);
    }
}

#[derive(Default)]
struct Walked {
    images: Vec<PathBuf>,
    skipped: Vec<(PathBuf, String)>,
    errors: Vec<(PathBuf, String)>,
}

/// すべてのファイルを調べる。元フォルダの走査と違い、何も消さず、対象外のものも数える。
fn walk(root: &Path, dir: &Path, out: &mut Walked) {
    let entries = match fs::read_dir(root.join(dir)) {
        Ok(e) => e,
        Err(e) => return out.errors.push((dir.to_owned(), e.to_string())),
    };
    for entry in entries {
        let (entry, kind) = match entry.and_then(|e| e.file_type().map(|t| (e, t))) {
            Ok(e) => e,
            Err(e) => {
                out.errors.push((dir.to_owned(), e.to_string()));
                continue;
            }
        };
        let name = entry.file_name();
        let path = dir.join(&name);
        if kind.is_dir() {
            if dir.as_os_str().is_empty() && (name == TRASH_DIR || name == WORK_DIR) {
                out.skipped.push((path, "本ソフトの作業用フォルダ".into()));
            } else if is_os_trash(&name) {
                out.skipped.push((path, "OSのゴミ箱".into()));
            } else {
                walk(root, &path, out);
            }
        } else if !kind.is_file() {
            out.skipped
                .push((path, "リンクなど、ふつうのファイルではないもの".into()));
        } else if is_target(&name.to_string_lossy()) {
            out.images.push(path);
        } else {
            out.skipped.push((path, "対象外の種類".into()));
        }
    }
}

/// フォルダの表し方。区切りはOSによらず `/`、直下は `.`。
fn folder_of(path: &Path) -> String {
    let parts: Vec<_> = path.parent().into_iter().flat_map(Path::components).collect();
    if parts.is_empty() {
        return ".".into();
    }
    let text = |c: &Component| c.as_os_str().to_string_lossy().into_owned();
    parts.iter().map(text).collect::<Vec<_>>().join("/")
}

/// 各階層の名前と、そこまでのパス。
fn levels(folder: &str) -> Vec<(&str, &str)> {
    if folder == "." {
        return Vec::new();
    }
    let mut at = 0;
    let level = |part: &'_ str| {
        let end = at + part.len();
        at = end + 1;
        end
    };
    let ends: Vec<usize> = folder.split('/').map(level).collect();
    folder
        .split('/')
        .zip(ends)
        .map(|(n, end)| (n, &folder[..end]))
        .collect()
}

/// 同じタグを1つにまとめながら足す。表記が違えば、先に出てきた方にそろえる。
#[derive(Default)]
struct Tags(HashMap<String, String>);

impl Tags {
    fn canonical(&mut self, tag: &TagName) -> String {
        self.0.entry(tag.key()).or_insert_with(|| tag.to_string()).clone()
    }
}

fn add(list: &mut Vec<String>, tag: String) {
    if !list.contains(&tag) {
        list.push(tag);
    }
}

/// フォルダに付くタグの候補と、できる元のフォルダ。
fn candidates(folder: &str, rule: &Rule) -> Vec<(String, Option<String>)> {
    let levels = levels(folder);
    let level = |(name, path): &(&str, &str)| ((*name).to_owned(), Some((*path).to_owned()));
    match rule {
        Rule::All => levels.iter().map(level).collect(),
        Rule::Leaf => levels.last().map(level).into_iter().collect(),
        Rule::Joined if levels.is_empty() => Vec::new(),
        Rule::Joined => vec![(levels.iter().map(|l| l.0.trim()).collect::<Vec<_>>().join("_"), None)],
        Rule::Tags(tags) => tags.iter().map(|t| (t.clone(), None)).collect(),
        Rule::Exclude => Vec::new(),
    }
}

/// 計画を作る。どこにも書き込まない。
pub fn plan(from: &Path, map: &Map, progress: Progress) -> Result<Plan, MigrateError> {
    fs::read_dir(from)?;
    let mut walked = Walked::default();
    walk(from, Path::new(""), &mut walked);
    walked.images.sort_unstable();
    walked.skipped.sort_unstable();
    let mut plan = Plan {
        skipped: walked.skipped,
        errors: walked.errors,
        ..Plan::default()
    };

    // フォルダごとのタグ
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for p in &walked.images {
        *counts.entry(folder_of(p)).or_default() += 1;
    }
    let mut known = Tags::default();
    let mut places: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (path, images) in &counts {
        let listed = map.folders.get(path);
        let rule = listed.unwrap_or(&map.default).clone();
        let (mut tags, mut problems) = (Vec::new(), Vec::new());
        for (name, place) in candidates(path, &rule) {
            match TagName::parse(&name) {
                Ok(t) => {
                    let t = known.canonical(&t);
                    if let Some(p) = place {
                        places.entry(t.clone()).or_default().insert(p);
                    }
                    add(&mut tags, t);
                }
                Err(e) => problems.push(format!("「{name}」: {e}")),
            }
        }
        plan.folders.push(FolderPlan {
            path: path.clone(),
            images: *images,
            rule,
            tags,
            problems,
            listed: listed.is_some(),
        });
    }
    plan.unknown = map
        .folders
        .keys()
        .filter(|f| !counts.contains_key(*f))
        .cloned()
        .collect();
    plan.mixed = places
        .into_iter()
        .filter(|(_, p)| p.len() > 1)
        .map(|(tag, p)| Mixed {
            tag,
            folders: p.into_iter().collect(),
        })
        .collect();

    // 画像を読む
    let folders: HashMap<&str, &FolderPlan> = plan.folders.iter().map(|f| (&*f.path, f)).collect();
    let wanted: Vec<_> = walked
        .images
        .iter()
        .filter(|p| folders[&*folder_of(p)].rule != Rule::Exclude)
        .collect();
    let counter = Counter::new(wanted.len(), progress);
    let read: Vec<_> = wanted
        .par_iter()
        .map(|p| {
            let r = read_source(&from.join(p));
            counter.step();
            r
        })
        .collect();
    let mut sources = Vec::new();
    for (path, r) in wanted.into_iter().zip(read) {
        let (size, mtime, meta, problem) = match r {
            Ok(r) => r,
            Err(e) => {
                plan.unreadable.push((path.clone(), e.to_string()));
                plan.bytes += fs::symlink_metadata(from.join(path)).map_or(0, |m| m.len());
                continue;
            }
        };
        if let Some(e) = problem {
            plan.damaged.push((path.clone(), e));
        }
        let folder = folder_of(path);
        let mut tags = folders[&*folder].tags.clone();
        let names = match meta.managed {
            true => split_labels(&meta.names, &file_name(path))
                .map(|(t, n)| (t, n.to_owned()))
                .collect(),
            false => HashMap::new(),
        };
        for s in meta.subjects {
            if !meta.managed {
                plan.dropped.push((path.clone(), s));
                continue;
            }
            // 本ソフトが付けたタグは引き継ぐ。規則外のものも、そのまま残す
            match TagName::parse(&s) {
                Ok(t) => add(&mut tags, known.canonical(&t)),
                Err(_) => add(&mut tags, s),
            }
        }
        sources.push(Source {
            path: path.clone(),
            folder,
            size,
            mtime,
            info: meta.info,
            image_date: meta.image_date,
            tags,
            names,
        });
    }
    plan.sources = sources;
    group(from, &mut plan);
    Ok(plan)
}

type Read = (u64, i64, tagfs_meta::Metadata, Option<String>);

fn read_source(path: &Path) -> Result<Read, MetaError> {
    let m = fs::metadata(path)?;
    let mtime = mtime_nanos(&m).map_err(|e| io::Error::other(e.to_string()))?;
    let (meta, problem) = match check(path) {
        Ok(meta) => (meta, None),
        // 途中で切れていても、構造が分かるならタグを付けて移行する
        Err(e) => (read_metadata(path)?, Some(e.to_string())),
    };
    Ok((m.len(), mtime, meta, problem))
}

/// 同じ画像をまとめ、残すファイルと新しい名前を決める。
fn group(from: &Path, plan: &mut Plan) {
    let sources = &plan.sources;
    let mut same: HashMap<ImageInfo, Vec<usize>> = HashMap::new();
    for (i, s) in sources.iter().enumerate() {
        same.entry(s.info).or_default().push(i);
    }
    // 大きさなどが同じものがある画像だけ、中身を読む
    let hashes: HashMap<usize, Option<[u8; 32]>> = same
        .into_values()
        .filter(|v| v.len() > 1)
        .flatten()
        .collect::<Vec<_>>()
        .into_par_iter()
        // 計算できなければ、重複なしとして扱う
        .map(|i| (i, body_hash(&from.join(&sources[i].path)).unwrap_or(None)))
        .collect();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut by_hash = HashMap::new();
    for i in 0..sources.len() {
        match hashes.get(&i).copied().flatten() {
            Some(h) => {
                let at = *by_hash.entry(h).or_insert_with(|| {
                    groups.push(Vec::new());
                    groups.len() - 1
                });
                groups[at].push(i);
            }
            None => groups.push(vec![i]),
        }
    }
    let keeps: Vec<usize> = groups
        .par_iter()
        .map(|g| match g[..] {
            [i] => i,
            // メタデータが多く、古いもの。それも同じなら、パス順で先のもの
            _ => g
                .iter()
                .copied()
                .min_by_key(|i| {
                    let s = &sources[*i];
                    let amount = metadata_amount(&from.join(&s.path)).unwrap_or(0);
                    (std::cmp::Reverse(amount), s.mtime, *i)
                })
                .unwrap_or(g[0]),
        })
        .collect();
    // Windows でも使えるように、大文字小文字だけの違いも同じ名前とみなす
    let key = |n: &str| n.nfc().flat_map(char::to_lowercase).collect::<String>();
    let mut used = HashSet::new();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for (members, keep) in groups.into_iter().zip(keeps) {
        let file = sources[keep].path.file_name().unwrap_or_default().to_string_lossy();
        let name = names::unique(&file, |n| used.contains(&key(n)));
        used.insert(key(&name));
        let mut tags = Vec::new();
        for i in &members {
            sources[*i].tags.iter().for_each(|t| add(&mut tags, t.clone()));
        }
        for t in &tags {
            *counts.entry(t.clone()).or_default() += 1;
        }
        plan.bytes += sources[keep].size;
        plan.saved += members
            .iter()
            .filter(|i| **i != keep)
            .map(|i| sources[*i].size)
            .sum::<u64>();
        plan.outputs.push(Output {
            name,
            keep,
            members,
            tags,
            names: Vec::new(),
        });
    }
    plan.tags = counts.into_iter().collect();
    name_in_tags(plan);
}

/// それぞれのタグのフォルダで、今のフォルダでの名前のまま見せるようにする。重なれば番号を付ける。
fn name_in_tags(plan: &mut Plan) {
    let mut wanted: HashMap<String, Vec<(usize, String)>> = HashMap::new();
    for (n, o) in plan.outputs.iter().enumerate() {
        for t in &o.tags {
            // 規則外のタグは、フォルダとして見せない
            let Ok(tag) = TagName::parse(t) else { continue };
            let name = |i: &usize| {
                let s = &plan.sources[*i];
                let name = s.names.get(&tag.key()).cloned().unwrap_or_else(|| file_name(&s.path));
                (s.tags.contains(t) && is_label(&name, &o.name)).then_some(name)
            };
            // 残すファイルにもそのタグが付くなら、その名前を優先する
            let name = std::iter::once(&o.keep).chain(&o.members).find_map(name);
            let name = name.unwrap_or_else(|| o.name.clone());
            wanted.entry(t.clone()).or_default().push((n, name));
        }
    }
    let mut chosen: HashMap<(usize, String), String> = HashMap::new();
    for (tag, images) in wanted {
        // 元の名前のまま使えるものを先に決める。Windows でも使えるように、大文字小文字の違いは区別しない
        let mut used = HashSet::new();
        let first: Vec<bool> = images.iter().map(|(_, n)| used.insert(names::caseless(n))).collect();
        for ((n, name), first) in images.into_iter().zip(first) {
            let name = match first {
                true => name,
                false => names::unique(&name, |n| used.contains(&names::caseless(n))),
            };
            used.insert(names::caseless(&name));
            chosen.insert((n, tag.clone()), name);
        }
    }
    for (n, o) in plan.outputs.iter_mut().enumerate() {
        for t in &o.tags {
            if let Some(name) = chosen.remove(&(n, t.clone())).filter(|name| *name != o.name) {
                o.names.push(format!("{t}/{name}"));
            }
        }
    }
}

impl Plan {
    /// 実行できない理由。
    pub fn blockers(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .folders
            .iter()
            .filter(|f| !f.problems.is_empty())
            .map(|f| format!("{} をタグにできません: {}", f.path, f.problems.join("、")))
            .collect();
        out.extend(
            self.errors
                .iter()
                .map(|(p, e)| format!("{} を読めません: {e}", p.display())),
        );
        out
    }

    fn fingerprint(&self) -> String {
        let mut h = blake3::Hasher::new();
        let mut put = |s: &str| {
            h.update(&(s.len() as u64).to_le_bytes());
            h.update(s.as_bytes());
        };
        for o in &self.outputs {
            put(&o.name);
            o.tags.iter().chain(&o.names).for_each(|t| put(t));
            for i in &o.members {
                let s = &self.sources[*i];
                put(&format!("{:?} {} {} {}", s.path, s.size, s.mtime, *i == o.keep));
            }
        }
        self.unreadable.iter().for_each(|(p, _)| put(&format!("{p:?}")));
        h.finalize().to_hex().to_string()
    }

    fn update<'a>(&self, o: &'a Output) -> TagUpdate<'a> {
        let s = &self.sources[o.keep];
        TagUpdate {
            subjects: &o.tags,
            names: &o.names,
            image_date: s.image_date.unwrap_or(s.mtime),
            backup: None,
            always_restore: false,
        }
    }

    /// まだ写していないファイルの合計。タグを足して増える分を含む。
    pub fn remaining_bytes(&self, to: &Path) -> u64 {
        const EXTRA: u64 = 16 * 1024;
        let left = |path: PathBuf, size: u64| if path.exists() { 0 } else { size + EXTRA };
        let images = self
            .outputs
            .iter()
            .map(|o| left(to.join(&o.name), self.sources[o.keep].size));
        let others: u64 = if self.unreadable.is_empty() {
            0
        } else {
            self.bytes - self.outputs.iter().map(|o| self.sources[o.keep].size).sum::<u64>()
        };
        images.sum::<u64>() + others
    }
}

/// 移行の途中のフォルダか。途中のものをマウントすると、まだない画像を「消えた」とみなしてしまう。
pub fn is_migrating(root: &Path) -> bool {
    root.join(WORK_DIR).join(RUNNING).exists()
}

/// 新しい元フォルダを確かめ、始める印を付ける。前回の続きなら真を返す。
pub fn begin(plan: &Plan, to: &Path) -> Result<bool, MigrateError> {
    let work = to.join(WORK_DIR);
    if work.join(DONE).exists() {
        return Err(MigrateError::Finished);
    }
    let mark = plan.fingerprint();
    match fs::read_to_string(work.join(RUNNING)) {
        Ok(old) if old == mark => {
            // 書きかけの一時ファイルは、置く前のものなので消してよい
            for entry in fs::read_dir(to)? {
                let entry = entry?;
                if entry.file_name().to_string_lossy().starts_with(TEMP_PREFIX) {
                    fs::remove_file(entry.path())?;
                }
            }
            return Ok(true);
        }
        Ok(_) => return Err(MigrateError::Changed),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    // 途中で落ちても中身の欠けた印が残らないよう、書き終えてから名前を付ける
    let temp = to.join(format!("{TEMP_PREFIX}mark"));
    if to.exists() {
        for entry in fs::read_dir(to)? {
            let path = entry?.path();
            // 前回、印を付ける直前で止まったときに残るもの
            let ours = path == temp || (path == work && fs::read_dir(&work)?.next().is_none());
            if !ours {
                return Err(MigrateError::NotEmpty);
            }
        }
    }
    fs::create_dir_all(&work)?;
    let mut file = File::create(&temp)?;
    file.write_all(mark.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, work.join(RUNNING))?;
    Ok(false)
}

/// 写してタグを付ける。写せなかったものを返す。もう置いてあるものは飛ばす。
pub fn copy(plan: &Plan, from: &Path, to: &Path, writer: &Writer, progress: Progress) -> Vec<(PathBuf, String)> {
    let counter = Counter::new(plan.outputs.len() + plan.unreadable.len(), progress);
    let mut failed: Vec<_> = plan
        .outputs
        .par_iter()
        .enumerate()
        .filter_map(|(n, o)| {
            let r = copy_image(plan, o, n, from, to, writer);
            counter.step();
            r.err().map(|e| (plan.sources[o.keep].path.clone(), e.to_string()))
        })
        .collect();
    for (n, (path, _)) in plan.unreadable.iter().enumerate() {
        let r = copy_as_is(
            &from.join(path),
            &unreadable_path(to, path),
            &temp_path(to, &format!("u{n}")),
        );
        counter.step();
        failed.extend(r.err().map(|e| (path.clone(), e.to_string())));
    }
    failed
}

fn temp_path(to: &Path, name: &str) -> PathBuf {
    to.join(format!("{TEMP_PREFIX}move-{name}"))
}

fn unreadable_path(to: &Path, path: &Path) -> PathBuf {
    to.join(WORK_DIR).join(UNREADABLE).join(path)
}

fn copy_image(plan: &Plan, o: &Output, n: usize, from: &Path, to: &Path, writer: &Writer) -> Result<(), MetaError> {
    let s = &plan.sources[o.keep];
    let (source, target) = (from.join(&s.path), to.join(&o.name));
    let update = plan.update(o);
    if target.symlink_metadata().is_ok() {
        let m = read_metadata(&target)?;
        let done = m.managed
            && m.subjects == o.tags
            && m.names == o.names
            && m.info == s.info
            && m.image_date == Some(update.image_date);
        // 画像本体は、最後の検証で確かめる
        return if done {
            Ok(())
        } else {
            Err(io::Error::other(format!("{} が既にあり、内容が計画と違います", o.name)).into())
        };
    }
    let m = fs::metadata(&source)?;
    if (m.len(), mtime_nanos(&m).ok()) != (s.size, Some(s.mtime)) {
        return Err(io::Error::other("計画を作った後で変更されました").into());
    }
    let extension = Path::new(&o.name).extension().unwrap_or_default().to_string_lossy();
    let temp = temp_path(to, &format!("{n}.{extension}"));
    let result = (|| {
        fs::copy(&source, &temp)?;
        writer.write(&temp, &update)?;
        finish(&temp, s.mtime)?;
        Ok(place(&temp, &target)?)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn copy_as_is(source: &Path, target: &Path, temp: &Path) -> io::Result<()> {
    if target.symlink_metadata().is_ok() {
        return Ok(());
    }
    if let Some(dir) = target.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::copy(source, temp)?;
    let mtime = mtime_nanos(&fs::metadata(source)?).map_err(|e| io::Error::other(e.to_string()))?;
    finish(temp, mtime)?;
    place(temp, target)
}

/// 日時を元のファイルに合わせ、ディスクに届ける。
fn finish(path: &Path, mtime: i64) -> io::Result<()> {
    let d = Duration::from_nanos(mtime.unsigned_abs());
    let time: SystemTime = if mtime >= 0 { UNIX_EPOCH + d } else { UNIX_EPOCH - d };
    #[cfg(not(windows))]
    let file = File::open(path)?;
    // Windows では書き込み用に開く必要があり、読み取り専用のままでは開けない
    #[cfg(windows)]
    let readonly = fs::metadata(path)?.permissions().readonly();
    #[cfg(windows)]
    let file = {
        if readonly {
            set_readonly(path, false)?;
        }
        File::options().write(true).open(path)?
    };
    file.set_modified(time)?;
    file.sync_all()?;
    #[cfg(windows)]
    if readonly {
        set_readonly(path, true)?;
    }
    Ok(())
}

/// 現在のフォルダの全画像を、ディスクから読み直して確かめる。
pub fn verify(plan: &Plan, from: &Path, to: &Path, progress: Progress) -> Vec<Checked> {
    let counter = Counter::new(plan.sources.len() + plan.unreadable.len(), progress);
    let mut out: Vec<Checked> = plan
        .outputs
        .par_iter()
        .flat_map_iter(|o| {
            let target = to.join(&o.name);
            let meta = read_metadata(&target);
            let hash = image_hash(&target);
            let check = |i: &usize| {
                let s = &plan.sources[*i];
                let problem = match (&meta, &hash, image_hash(&from.join(&s.path))) {
                    (Err(e), ..) | (_, Err(e), _) => Some(format!("新しい画像を読めません: {e}")),
                    (.., Err(e)) => Some(format!("現在の画像を読めません: {e}")),
                    (Ok(m), Ok(a), Ok(b)) => {
                        let missing: Vec<_> = s.tags.iter().filter(|t| !m.subjects.contains(t)).cloned().collect();
                        if *a != b {
                            Some("画像本体が一致しません".into())
                        } else if !m.managed || !missing.is_empty() {
                            Some(format!("タグが足りません: {}", missing.join("、")))
                        } else if m.names != o.names {
                            Some("タグごとの名前が計画と違います".into())
                        } else {
                            None
                        }
                    }
                };
                counter.step();
                Checked {
                    path: s.path.clone(),
                    to: o.name.clone().into(),
                    tags: s.tags.clone(),
                    problem,
                }
            };
            o.members.iter().map(check).collect::<Vec<_>>()
        })
        .collect();
    for (path, _) in &plan.unreadable {
        let target = unreadable_path(to, path);
        let same = file_hash(&from.join(path)).and_then(|a| Ok(a == file_hash(&target)?));
        counter.step();
        out.push(Checked {
            path: path.clone(),
            to: target.strip_prefix(to).unwrap_or(&target).to_owned(),
            tags: Vec::new(),
            problem: match same {
                Ok(true) => None,
                Ok(false) => Some("写したファイルが一致しません".into()),
                Err(e) => Some(e.to_string()),
            },
        });
    }
    // 計画を作った後で増えた画像を見落とさない
    let mut now = Walked::default();
    walk(from, Path::new(""), &mut now);
    let known: HashSet<&Path> = out.iter().map(|c| &*c.path).collect();
    let excluded: HashSet<&str> = plan
        .folders
        .iter()
        .filter(|f| f.rule == Rule::Exclude)
        .map(|f| &*f.path)
        .collect();
    let new = |p: &PathBuf| !known.contains(&**p) && !excluded.contains(&*folder_of(p));
    let missed = now
        .images
        .into_iter()
        .filter(new)
        .map(|p| (p, "計画を作った後で追加されました".to_owned()));
    let missed = missed.chain(now.errors);
    let missed: Vec<_> = missed
        .map(|(path, problem)| Checked {
            path,
            to: PathBuf::new(),
            tags: Vec::new(),
            problem: Some(problem),
        })
        .collect();
    out.extend(missed);
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// 検証に合格したので、マウントできるようにする。
pub fn end(to: &Path) -> io::Result<()> {
    let work = to.join(WORK_DIR);
    fs::rename(work.join(RUNNING), work.join(DONE))?;
    #[cfg(unix)]
    for dir in [to, &work] {
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// 画像本体のハッシュ。本体だけでは比べられないもの（アニメーションPNG）は、タグ以外の全体で比べる。
fn image_hash(path: &Path) -> Result<[u8; 32], MetaError> {
    match body_hash(path)? {
        Some(h) => Ok(h),
        None => outside_xmp_hash(path),
    }
}

fn file_hash(path: &Path) -> io::Result<blake3::Hash> {
    let mut h = blake3::Hasher::new();
    h.update_reader(File::open(path)?)?;
    Ok(h.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn フォルダの階層() {
        assert_eq!(folder_of(Path::new("a.png")), ".");
        assert_eq!(folder_of(Path::new("風景/海/a.png")), "風景/海");
        assert_eq!(levels("風景/海"), [("風景", "風景"), ("海", "風景/海")]);
        assert!(levels(".").is_empty());
        let names = |r: Rule| candidates("a/b", &r).into_iter().map(|c| c.0).collect::<Vec<_>>();
        assert_eq!(names(Rule::All), ["a", "b"]);
        assert_eq!(names(Rule::Leaf), ["b"]);
        assert_eq!(names(Rule::Joined), ["a_b"]);
        assert_eq!(names(Rule::Tags(vec!["x".into(), "y".into()])), ["x", "y"]);
    }
}
