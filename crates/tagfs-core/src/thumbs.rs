//! サムネイルを先に作る順番と休み方（docs/サムネイル仕様案.md）。作り方と置き場所は、呼び出し側が決める。

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing::error;

use crate::index::{ImageId, Index};
use crate::{FolderId, Library, Node};

/// 仮想フォルダで操作があってから、新しく作るのを休む時間。
const REST: Duration = Duration::from_secs(2);
/// 同時に作る枚数の上限
const THREADS: usize = 4;

/// サムネイルを作って置くもの。
pub trait Thumbnailer: Send + Sync {
    /// 作業スレッドの始めに1回呼ばれる。
    fn begin(&self) {}
    /// この画像のサムネイルを、今見えている場所に合わせる。画像がなくなっていれば片付ける。
    ///
    /// `make` が偽のときは画像を展開せず、展開が必要なら `false` を返すこと。
    fn update(&self, library: &Library, id: ImageId, make: bool) -> bool;
    /// 起動時にあった画像を、すべて調べ終えた。
    fn finished(&self, library: &Library);
}

#[derive(Debug, Default)]
struct State {
    /// 動いているか。偽なら何もためない
    on: bool,
    /// 場所や絵が変わった画像。休まずに処理する
    changed: VecDeque<ImageId>,
    /// `changed` にある画像
    listed: HashSet<ImageId>,
    /// 展開が必要な画像と、起動時からある画像。操作がないときに処理する
    rest: VecDeque<ImageId>,
    running: HashSet<ImageId>,
    /// 起動時からある画像を、まだ調べ終えていない
    first: bool,
    /// 最後に操作があった時刻
    used: Option<Instant>,
}

/// 変わった画像の知らせと、処理を待つ画像。
#[derive(Debug, Default)]
pub(crate) struct Feed {
    state: Mutex<State>,
    wake: Condvar,
}

enum Job {
    /// 2つ目は、画像を展開してよいか
    Image(ImageId, bool),
    Finished,
}

impl Feed {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 場所・名前・中身のどれかが変わった。
    pub fn changed(&self, ids: impl IntoIterator<Item = ImageId>) {
        let mut s = self.state();
        if !s.on {
            return;
        }
        for id in ids {
            if s.listed.insert(id) {
                s.changed.push_back(id);
            }
        }
        drop(s);
        self.wake.notify_all();
    }

    /// 仮想フォルダで操作があった。
    pub fn used(&self) {
        let mut s = self.state();
        if s.on {
            s.used = Some(Instant::now());
        }
    }

    /// 次の仕事を待つ。終わるときは `None`。
    fn next(&self) -> Option<Job> {
        let mut s = self.state();
        loop {
            if !s.on {
                return None;
            }
            // 同じ画像を2つのスレッドで扱わない
            if let Some(at) = s.changed.iter().position(|id| !s.running.contains(id)) {
                let id = s.changed.remove(at)?;
                s.listed.remove(&id);
                s.running.insert(id);
                return Some(Job::Image(id, false));
            }
            let left = s
                .used
                .and_then(|t| REST.checked_sub(t.elapsed()))
                .filter(|d| !d.is_zero());
            if left.is_none() {
                if let Some(at) = s.rest.iter().position(|id| !s.running.contains(id)) {
                    let id = s.rest.remove(at)?;
                    s.running.insert(id);
                    return Some(Job::Image(id, true));
                }
                if s.first && s.rest.is_empty() && s.running.is_empty() {
                    s.first = false;
                    return Some(Job::Finished);
                }
            }
            s = match left {
                Some(d) => self.wake.wait_timeout(s, d).unwrap_or_else(PoisonError::into_inner).0,
                None => self.wake.wait(s).unwrap_or_else(PoisonError::into_inner),
            };
        }
    }

    fn done(&self, id: ImageId, again: bool) {
        let mut s = self.state();
        s.running.remove(&id);
        if again {
            s.rest.push_front(id);
        }
        drop(s);
        self.wake.notify_all();
    }
}

/// 裏でサムネイルを作るスレッド。
pub struct Thumbs {
    feed: Arc<Feed>,
    threads: Vec<JoinHandle<()>>,
}

impl Thumbs {
    pub fn start(library: &Arc<Library>, maker: Arc<dyn Thumbnailer>) -> Self {
        let feed = library.index().feed.clone();
        {
            // 先に受け付けを始め、一覧を作る間の変更も逃さない
            let mut s = feed.state();
            s.on = true;
            s.first = true;
        }
        let mut all: Vec<_> = library.index().images().map(|(id, i)| (i.shown_time(), id)).collect();
        all.sort_unstable_by(|a, b| b.cmp(a));
        feed.state().rest.extend(all.into_iter().map(|(_, id)| id));
        let count = thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, THREADS));
        let run = |_| {
            let (library, maker, feed) = (library.clone(), maker.clone(), feed.clone());
            thread::spawn(move || {
                maker.begin();
                while let Some(job) = feed.next() {
                    match job {
                        Job::Image(id, make) => {
                            let done = maker.update(&library, id, make);
                            feed.done(id, !done && !make);
                        }
                        Job::Finished => maker.finished(&library),
                    }
                }
            })
        };
        Self {
            threads: (0..count).map(run).collect(),
            feed,
        }
    }

    /// 残りを待たずに止める。続きは次の起動で作る。
    pub fn finish(self) {
        {
            let mut s = self.feed.state();
            *s = State::default();
        }
        self.feed.wake.notify_all();
        for t in self.threads {
            if t.join().is_err() {
                error!("サムネイルを作るスレッドが異常終了しました");
            }
        }
    }
}

impl Index {
    /// この画像が見えている場所（マウント先からの相対パス）。ツリーのフォルダは `places` に書いたものだけ。
    pub fn shown_at(&self, id: ImageId, places: &[String]) -> Vec<PathBuf> {
        let Some(image) = self.image(id) else {
            return Vec::new();
        };
        let tree = places.iter().filter_map(|want| {
            let (p, _) = self.tree.places.iter().find(|(_, p)| p.path == *want)?;
            Some(FolderId::Place(*p))
        });
        let folders = image.folders().into_iter().chain(tree);
        folders
            .filter_map(|f| Some(self.folder_path(f)?.join(&*self.name(Node::Image(f, id))?)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(rest: &[ImageId]) -> Feed {
        let f = Feed::default();
        let mut s = f.state();
        s.on = true;
        s.first = true;
        s.rest.extend(rest);
        drop(s);
        f
    }

    fn next(f: &Feed) -> (ImageId, bool) {
        match f.next() {
            Some(Job::Image(id, make)) => (id, make),
            _ => panic!("画像ではない"),
        }
    }

    #[test]
    fn 変わった画像を先に扱い_同じ画像は同時に扱わない() {
        let f = feed(&[1, 2]);
        f.changed([2, 2]);
        assert_eq!(next(&f), (2, false));
        // 処理中にまた変わっても、終わるまで渡さない
        f.changed([2]);
        assert_eq!(next(&f), (1, true));
        f.done(2, true);
        assert_eq!(next(&f), (2, false));
        f.done(2, false);
        assert_eq!(next(&f), (2, true), "展開が必要だったので、後で作る");
        f.done(2, false);
        assert_eq!(next(&f), (2, true), "起動時の分");
        f.done(1, false);
        f.done(2, false);
        assert!(matches!(f.next(), Some(Job::Finished)));
    }

    #[test]
    fn 操作の後は作るのを休む() {
        let f = feed(&[1]);
        f.used();
        let start = Instant::now();
        f.changed([5]);
        assert_eq!(next(&f), (5, false), "場所を合わせるだけなら休まない");
        assert!(start.elapsed() < REST);
        assert_eq!(next(&f), (1, true));
        assert!(start.elapsed() >= REST);
    }

    #[test]
    fn 動いていなければためない() {
        let f = Feed::default();
        f.changed([1]);
        assert!(f.state().changed.is_empty() && f.next().is_none());
    }
}
