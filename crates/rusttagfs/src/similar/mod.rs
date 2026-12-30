//! `similar` コマンド。似た画像を探し、確認画面を開く（指示書11章）。

mod web;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use rayon::prelude::*;
use tagfs_core::{Compared, Image, ImageId, Library, Looks, Watcher, Writers, pair};
use tagfs_similar::{DecodeError, Features, Limits, Picture, compare, decode};
use tracing::{error, info, warn};

use crate::config::Config;
use crate::mount::{open_library, say};
use crate::progress::progress;

/// 一度に展開しておく画素数の上限。1画素3バイトで、約2GBになる
const BUDGET: u64 = 700_000_000;
/// 途中で止めても無駄にならないよう、この枚数ごとに記録する
const CHUNK: usize = 512;

/// 似た画像の組。`a < b`
#[derive(Clone, Copy, Debug)]
pub struct Pair {
    pub a: ImageId,
    pub b: ImageId,
    pub distance: u32,
    pub compared: Compared,
    /// 同じ画像（A）とみなすか
    pub same: bool,
}

pub fn run(source: &Path, scan_only: bool, browser: bool, config: &Config) -> Result<(), String> {
    let source = source
        .canonicalize()
        .map_err(|e| format!("{} を開けません: {e}", source.display()))?;
    let (_lock, library, _) = open_library(&source, config)?;
    let library = Arc::new(library);
    let pairs = find(&library, config)?;
    let same = pairs.iter().filter(|p| p.same).count();
    say(
        std::io::stdout(),
        &format!(
            "同じ画像: {same} 組 / 要確認（差分の可能性）: {} 組",
            pairs.len() - same
        ),
    );
    if scan_only {
        return Ok(());
    }
    if pairs.is_empty() {
        say(std::io::stdout(), "確認するものはありません");
        return Ok(());
    }
    let writers = Writers::start(&library);
    let watcher = Watcher::start(&library)
        .inspect_err(|e| error!("元フォルダを監視できません: {e}"))
        .ok();
    let limits = limits(config);
    let result = web::serve(library, pairs, limits, browser);
    if let Some(w) = watcher {
        w.finish();
    }
    let left = writers.finish();
    if left > 0 {
        say(
            std::io::stdout(),
            &format!("{left} 枚の画像にタグを書けませんでした。次の起動で書きます"),
        );
    }
    result
}

fn limits(config: &Config) -> Limits {
    Limits {
        max: config.similar.max,
        shift: config.similar.shift,
    }
}

/// 似た画像の組を求める。前に調べた結果があれば使う。同じ画像を先に、似ている順に並べる。
fn find(library: &Library, config: &Config) -> Result<Vec<Pair>, String> {
    let failed = |e: tagfs_core::Error| e.to_string();
    let clock = Instant::now();
    let mut known = library.similar_known().map_err(failed)?;
    let images: HashMap<ImageId, Image> = library.index().images().map(|(id, i)| (id, i.clone())).collect();

    let mut todo: Vec<ImageId> = images
        .keys()
        .copied()
        .filter(|id| !known.looks.contains_key(id))
        .collect();
    todo.sort_unstable();
    let show = progress("画像を調べています");
    let mut done = 0;
    let mut broken = 0;
    for chunk in todo.chunks(CHUNK) {
        let found: Vec<_> = chunk
            .par_iter()
            .filter_map(|id| {
                let image = images[id].clone();
                let looks = match decode(&library.root().join(&image.path)) {
                    Ok(p) => Some(looks(&p)),
                    Err(DecodeError::Animated) => None,
                    Err(DecodeError::Io(e)) => {
                        // 次は読めるかもしれないので、記録しない
                        warn!("{}: {e}", image.path.display());
                        return None;
                    }
                    Err(e) => {
                        warn!("{}: 似た画像を調べられません: {e}", image.path.display());
                        None
                    }
                };
                Some((*id, image, looks))
            })
            .collect();
        library.similar_save_looks(&found).map_err(failed)?;
        broken += chunk.len() - found.iter().filter(|f| f.2.is_some()).count();
        known.looks.extend(found.into_iter().map(|(id, _, l)| (id, l)));
        done += chunk.len();
        show(done, todo.len());
    }
    let looked = clock.elapsed();

    let mut all: Vec<(ImageId, Looks)> = known
        .looks
        .iter()
        .filter(|(id, _)| images.contains_key(id))
        .filter_map(|(id, l)| Some((*id, (*l)?)))
        .collect();
    all.sort_unstable_by_key(|(id, _)| *id);
    let features: Vec<Features> = all.iter().map(|(_, l)| features(l)).collect();
    let near = tagfs_similar::candidates(&features, config.similar.candidate);
    let distances: HashMap<(ImageId, ImageId), u32> = near
        .iter()
        .map(|(a, b)| (pair(all[*a].0, all[*b].0), features[*a].distance(&features[*b])))
        .collect();
    let narrowed = clock.elapsed();

    let mut wanted: Vec<_> = distances.keys().copied().collect();
    wanted.sort_unstable();
    let wanted = library.similar_undecided(wanted).map_err(|e| e.to_string())?;
    let new = by_cluster(
        wanted
            .iter()
            .copied()
            .filter(|p| !known.pairs.contains_key(p))
            .collect(),
    );
    let area = |id: ImageId| {
        let l = known.looks.get(&id).copied().flatten();
        l.map_or(0, |l| u64::from(l.width) * u64::from(l.height))
    };
    let show = progress("似た画像を比べています");
    let mut done = 0;
    for batch in batches(&new, area) {
        let found = compare_all(library, &images, batch);
        library.similar_save_pairs(&found).map_err(failed)?;
        known.pairs.extend(found);
        done += batch.len();
        show(done, new.len());
    }
    let limits = limits(config);
    let mut out: Vec<Pair> = wanted
        .iter()
        .filter_map(|p| {
            let compared = *known.pairs.get(p)?;
            Some(Pair {
                a: p.0,
                b: p.1,
                distance: distances[p],
                compared,
                same: limits.is_same(compared.max, compared.shift),
            })
        })
        .collect();
    out.sort_by(|x, y| {
        let key = |p: &Pair| p.compared.max.max(p.compared.shift);
        y.same
            .cmp(&x.same)
            .then(key(x).total_cmp(&key(y)))
            .then((x.a, x.b).cmp(&(y.a, y.b)))
    });
    info!(
        "似た画像の判定: 画像 {} 枚（新しく調べた {} 枚、比べられない {broken} 枚）、候補 {} 組（新しく比べた {} 組）、\
         展開 {looked:.1?}、絞り込み {:.1?}、比較 {:.1?}",
        images.len(),
        todo.len(),
        distances.len(),
        new.len(),
        narrowed - looked,
        clock.elapsed() - narrowed,
    );
    if broken > 0 {
        say(
            std::io::stderr(),
            &format!("{broken} 枚は、動画形式か、展開できないため比べていません（ログに記録しました）"),
        );
    }
    Ok(out)
}

fn looks(p: &Picture) -> Looks {
    let f = Features::new(p);
    Looks {
        width: f.width,
        height: f.height,
        hash: f.hash,
        lossless: p.lossless,
    }
}

fn features(l: &Looks) -> Features {
    Features {
        width: l.width,
        height: l.height,
        hash: l.hash,
    }
}

/// つながっている組が続くように並べ替える。同じ画像を何度も展開しないため。
fn by_cluster(mut pairs: Vec<(ImageId, ImageId)>) -> Vec<(ImageId, ImageId)> {
    // 画像 → 同じ集まりの、より小さい番号の画像
    let mut parents: HashMap<ImageId, ImageId> = HashMap::new();
    fn root(parents: &mut HashMap<ImageId, ImageId>, id: ImageId) -> ImageId {
        let mut at = id;
        while let Some(next) = parents.get(&at).copied() {
            // たどる道を短くしておく
            if let Some(skip) = parents.get(&next).copied() {
                parents.insert(at, skip);
            }
            at = next;
        }
        at
    }
    for (a, b) in &pairs {
        let (x, y) = pair(root(&mut parents, *a), root(&mut parents, *b));
        if x != y {
            parents.insert(y, x);
        }
    }
    pairs.sort_by_cached_key(|p| (root(&mut parents, p.0), *p));
    pairs
}

/// 展開した画像が上限に収まるように、組を区切る。
fn batches(pairs: &[(ImageId, ImageId)], area: impl Fn(ImageId) -> u64) -> impl Iterator<Item = &[(ImageId, ImageId)]> {
    let mut left = pairs;
    std::iter::from_fn(move || {
        let (mut seen, mut total) = (HashSet::new(), 0);
        let mut n = 0;
        for (a, b) in left {
            total += [*a, *b]
                .into_iter()
                .filter(|id| seen.insert(*id))
                .map(&area)
                .sum::<u64>();
            if n > 0 && total > BUDGET {
                break;
            }
            n += 1;
        }
        let (batch, rest) = left.split_at(n);
        left = rest;
        (n > 0).then_some(batch)
    })
}

fn compare_all(
    library: &Library,
    images: &HashMap<ImageId, Image>,
    pairs: &[(ImageId, ImageId)],
) -> Vec<((ImageId, ImageId), Compared)> {
    let ids: HashSet<ImageId> = pairs.iter().flat_map(|(a, b)| [*a, *b]).collect();
    let pictures: HashMap<ImageId, Picture> = ids
        .into_par_iter()
        .filter_map(|id| {
            let path = library.root().join(&images[&id].path);
            let warn = |e: &DecodeError| warn!("{}: {e}", path.display());
            Some((id, decode(&path).inspect_err(warn).ok()?))
        })
        .collect();
    pairs
        .par_iter()
        .filter_map(|p| {
            let d = compare(pictures.get(&p.0)?, pictures.get(&p.1)?);
            let compared = Compared {
                max: d.max,
                shift: d.shift,
                mean: d.mean,
            };
            Some((*p, compared))
        })
        .collect()
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 似た画像の集まりごとに並べる() {
        let pairs = vec![(1, 9), (2, 3), (3, 8), (4, 9), (5, 6), (7, 8)];
        let want = [(1, 9), (4, 9), (2, 3), (3, 8), (7, 8), (5, 6)];
        assert_eq!(by_cluster(pairs), want);
    }

    #[test]
    fn 展開する量で区切る() {
        let pairs = [(1, 2), (1, 3), (2, 3), (4, 5)];
        let all = |area| batches(&pairs, move |_| area).map(<[_]>::len).collect::<Vec<_>>();
        assert_eq!(all(1), [4]);
        assert_eq!(all(BUDGET / 3), [3, 1]);
        assert_eq!(all(BUDGET * 2), [1, 1, 1, 1], "1組で上限を超えても進む");
    }
}
