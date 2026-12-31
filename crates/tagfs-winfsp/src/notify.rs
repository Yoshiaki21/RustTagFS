//! 開いているソフトに、フォルダの中身の変化を知らせる。
//!
//! マウント越しの操作は WinFsp が自動で知らせる。ここで知らせるのは、それ以外で変わったもの
//! （ほかのタグフォルダへの波及、外部での変更、別の名前での取り込みなど）。
//! 何が変わったかは、最後に一覧を答えたときの名前と今の名前を比べて決める。
//! 一度も一覧を答えていないフォルダは、誰も表示していないので知らせない。

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Mutex};

use tagfs_core::{Entry, FolderId, Library, Listener, Node, TAGGED, UNTAGGED};
use tracing::debug;
use windows::Win32::Foundation::NTSTATUS;
use windows::Win32::Storage::FileSystem::{
    FILE_ACTION, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
};
use winfsp::notify::Notifier;

use crate::fs::{is_file, lock};

/// 変化を調べる間隔（ミリ秒）
pub(crate) const INTERVAL: u32 = 200;
/// 改名の処理が終わるのを待つ時間（ミリ秒）。過ぎたら次の機会に送る
const WAIT: u32 = 1000;
/// 一度に送る数
const CHUNK: usize = 100;

unsafe extern "C" {
    fn FspFileSystemNotifyBegin(fs: *mut c_void, timeout: u32) -> NTSTATUS;
    fn FspFileSystemNotifyEnd(fs: *mut c_void) -> NTSTATUS;
    fn FspFileSystemNotify(fs: *mut c_void, info: *mut c_void, size: usize) -> NTSTATUS;
}

type Names = HashMap<Arc<str>, Node>;

#[derive(Default)]
struct Pending {
    folders: HashSet<Node>,
    /// 一覧から消えたかもしれない名前
    names: HashSet<(Node, String)>,
    /// 中身が変わった画像
    images: HashSet<Node>,
}

/// 知らせる内容と、その相手。
#[derive(Default)]
pub(crate) struct Screen {
    /// 最後に答えた一覧
    shown: Mutex<HashMap<Node, Names>>,
    pending: Mutex<Pending>,
    /// 知らせる先。マウントした後に決まる
    fs: AtomicPtr<c_void>,
    stopped: AtomicBool,
    sending: Mutex<()>,
}

struct Event {
    path: String,
    filter: u32,
    action: FILE_ACTION,
}

impl Screen {
    /// 一覧を答えたことを覚える。
    pub fn listed(&self, folder: Node, entries: &[Entry]) {
        let names = entries.iter().map(|e| (e.name.clone(), e.node)).collect();
        lock(&self.shown).insert(folder, names);
    }

    /// `connect` を待っているか。
    pub fn is_waiting(&self) -> bool {
        self.fs.load(Ordering::Acquire).is_null() && !self.is_stopped()
    }

    /// これ以上知らせない。操作も新しく受け付けない。
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// 知らせる先を覚える。
    ///
    /// `winfsp` の `Notifier` は、始められなかったときにも終わりの呼び出しをし、始められたかも教えない。
    /// 自分で対にして呼べるように、中の値を取り出す。
    pub fn connect(&self, notifier: &Notifier) {
        const { assert!(size_of::<Notifier>() == size_of::<*mut c_void>()) };
        // SAFETY: Notifier のフィールドはファイルシステムへのポインタ1つだけで、大きさも上で確かめている
        let fs = unsafe { ptr::from_ref(notifier).cast::<*mut c_void>().read() };
        self.fs.store(fs, Ordering::Release);
    }

    /// たまっている変化を知らせる。応答とは別のスレッドから呼ぶこと。
    pub fn send(&self, library: &Library) {
        let fs = self.fs.load(Ordering::Acquire);
        let Ok(_sending) = self.sending.try_lock() else { return };
        if fs.is_null() || self.is_stopped() {
            return;
        }
        let pending = std::mem::take(&mut *lock(&self.pending));
        let events = self.events(library, pending);
        for part in events.chunks(CHUNK) {
            // 送っている間は改名が待たされるので、小分けにする
            // SAFETY: fs は、この関数を呼ぶタイマーが止まるまで有効。始められたときだけ終わりを呼ぶ
            unsafe {
                while FspFileSystemNotifyBegin(fs, WAIT).is_err() {
                    debug!("改名の処理が長引いているため、表示の更新を待っています");
                    if self.is_stopped() {
                        return;
                    }
                }
                for e in part {
                    let mut info = e.encode();
                    let _ = FspFileSystemNotify(fs, info.as_mut_ptr().cast(), usize::from(e.size()));
                }
                let _ = FspFileSystemNotifyEnd(fs);
            }
        }
    }

    fn events(&self, library: &Library, pending: Pending) -> Vec<Event> {
        let mut out = Vec::new();
        let mut folders = pending.folders;
        folders.extend(pending.names.iter().map(|(f, _)| *f));
        for folder in folders {
            if !lock(&self.shown).contains_key(&folder) {
                continue;
            }
            // 名前が変わったフォルダは、新しい名前で知らせる
            let (Some(entries), Some(place)) = (library.list(folder), path(library, folder)) else {
                lock(&self.shown).remove(&folder);
                continue;
            };
            let now: Names = entries.into_iter().map(|e| (e.name, e.node)).collect();
            let before = lock(&self.shown).insert(folder, now.clone()).unwrap_or_default();
            let names = pending.names.iter().filter(|(f, _)| *f == folder);
            let gone: HashSet<&str> = (before.keys().map(|n| &**n))
                .chain(names.map(|(_, n)| &**n))
                .filter(|n| !now.contains_key(*n))
                .collect();
            let filter = match folder {
                Node::Tagged => FILE_NOTIFY_CHANGE_DIR_NAME.0,
                _ => FILE_NOTIFY_CHANGE_FILE_NAME.0,
            };
            let event = |name: &str, action| Event {
                path: format!("{place}\\{name}"),
                filter,
                action,
            };
            out.extend(gone.into_iter().map(|n| event(n, FILE_ACTION_REMOVED)));
            let new = now.keys().filter(|n| !before.contains_key(*n));
            out.extend(new.map(|n| event(n, FILE_ACTION_ADDED)));
        }
        for image in pending.images {
            let folder = image.parent();
            if !lock(&self.shown).contains_key(&folder) || !is_file(image) {
                continue;
            }
            let Node::Image(f, id) = image else { continue };
            let name = {
                let index = library.index();
                index.image(id).filter(|i| i.is_in(f)).map(|i| i.name.clone())
            };
            if let (Some(place), Some(name)) = (path(library, folder), name) {
                out.push(Event {
                    path: format!("{place}\\{name}"),
                    filter: FILE_NOTIFY_CHANGE_SIZE.0 | FILE_NOTIFY_CHANGE_LAST_WRITE.0,
                    action: FILE_ACTION_MODIFIED,
                });
            }
        }
        out
    }
}

impl Event {
    /// `FSP_FSCTL_NOTIFY_INFO` の大きさ（バイト）。
    fn size(&self) -> u16 {
        (12 + self.path.encode_utf16().count() * 2) as u16
    }

    /// `FSP_FSCTL_NOTIFY_INFO` の形にする。大きさ（16ビット）、種類、動作、名前の順。
    fn encode(&self) -> Vec<u32> {
        let name: Vec<u16> = self.path.encode_utf16().collect();
        let pairs = name
            .chunks(2)
            .map(|c| u32::from(c[0]) | u32::from(c.get(1).copied().unwrap_or(0)) << 16);
        [u32::from(self.size()), self.filter, self.action.0]
            .into_iter()
            .chain(pairs)
            .collect()
    }
}

/// `\タグあり\海` の形のパス。もうなければ `None`。
fn path(library: &Library, node: Node) -> Option<String> {
    match node {
        Node::Tagged => Some(format!("\\{TAGGED}")),
        Node::Folder(FolderId::Untagged) => Some(format!("\\{UNTAGGED}")),
        Node::Folder(FolderId::Tag(t)) => Some(format!("\\{TAGGED}\\{}", library.index().tag_name(t)?)),
        _ => None,
    }
}

/// 失敗の知らせ先。受け取った名前と、データを残した場所を渡す。
pub(crate) type Failed = Box<dyn Fn(&str, &std::path::Path) + Send + Sync>;

/// 変化を受け取るもの。応答の途中で呼ばれるので、覚えるだけにする。
pub(crate) struct Changes {
    pub screen: Arc<Screen>,
    pub failed: Failed,
}

impl Listener for Changes {
    // Windows には属性を覚えさせていないので、捨てさせるものはない。サムネイルと大きさの表示だけを更新させる
    fn rewritten(&self, nodes: &[Node]) {
        lock(&self.screen.pending).images.extend(nodes);
    }

    fn forget_size(&self, nodes: &[Node]) {
        self.rewritten(nodes);
    }

    fn changed_name(&self, folder: FolderId, name: &str) {
        lock(&self.screen.pending)
            .names
            .insert((Node::Folder(folder), name.to_owned()));
    }

    fn refresh(&self, folders: &[Node]) {
        lock(&self.screen.pending).folders.extend(folders);
    }

    fn failed(&self, name: &str, place: &std::path::Path) {
        (self.failed)(name, place);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 知らせる形() {
        let e = Event {
            path: "\\a海".into(),
            filter: 1,
            action: FILE_ACTION_REMOVED,
        };
        assert_eq!(e.size(), 18);
        assert_eq!(e.encode(), [18, 1, 2, 0x0061_005C, 0x6D77]);
    }
}
