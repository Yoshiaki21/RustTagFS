//! 開いているソフトの表示を更新させる。
//!
//! カーネルへの通知だけでは、Dolphin は一覧を読み直さない。マウント越しにフォルダの日時を変えると、
//! inotify で気付いて読み直す（docs/dolphin調査.md）。

use std::collections::HashSet;
use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use tagfs_core::{Library, Node, TAGGED};
use tracing::debug;

/// 変更が落ち着いたとみなす時間と、変更が続いていても更新する間隔
const QUIET: Duration = Duration::from_millis(200);
const LIMIT: Duration = Duration::from_secs(1);

/// 真の間は、マウント先に触らない。触っている最中だとアンマウントできないため、触る間はロックを持つ。
pub(crate) type Stopped = Arc<Mutex<bool>>;

pub(crate) fn run(receive: &Receiver<Vec<Node>>, library: &Weak<Library>, mount: &Path, stopped: &Stopped) {
    while let Ok(first) = receive.recv() {
        let mut nodes: HashSet<Node> = first.into_iter().collect();
        let limit = Instant::now() + LIMIT;
        while Instant::now() < limit {
            match receive.recv_timeout(QUIET) {
                Ok(more) => nodes.extend(more),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        let Some(library) = library.upgrade() else { return };
        for path in nodes.into_iter().filter_map(|n| path(&library, n)) {
            let stopped = stopped.lock().unwrap_or_else(PoisonError::into_inner);
            if *stopped {
                break;
            }
            if let Err(e) = touch(&mount.join(&path)) {
                debug!("{} の表示を更新できません: {e}", path.display());
            }
        }
    }
}

/// マウント先からの相対パス。もうなければ `None`。
fn path(library: &Library, node: Node) -> Option<PathBuf> {
    let index = library.index();
    match node {
        Node::Root => Some(PathBuf::new()),
        Node::Tagged => Some(TAGGED.into()),
        Node::Folder(folder) => Some(index.folder_path(folder)?),
        _ => None,
    }
}

fn touch(path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: path は NUL で終わる。時刻に NULL を渡すと現在時刻になる
    match unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), std::ptr::null(), 0) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}
