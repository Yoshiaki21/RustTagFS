use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fuser::*;
use tagfs_core::{Attr, Entry, Index, Library, Node};
use tracing::{debug, error, warn};

use crate::ino::{decode, encode};

/// カーネルが属性と名前を覚えておく時間。
const TTL: Duration = Duration::from_secs(60);
const GENERATION: Generation = Generation(0);

/// 開いているものの表。
struct Handles<T> {
    map: RwLock<HashMap<u64, Arc<T>>>,
    next: AtomicU64,
}

impl<T> Handles<T> {
    fn new() -> Self {
        Self {
            map: RwLock::default(),
            next: AtomicU64::new(1),
        }
    }

    fn add(&self, value: T) -> FileHandle {
        let fh = self.next.fetch_add(1, Ordering::Relaxed);
        self.map
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(fh, Arc::new(value));
        FileHandle(fh)
    }

    fn get(&self, fh: FileHandle) -> Option<Arc<T>> {
        self.map
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&fh.0)
            .cloned()
    }

    fn remove(&self, fh: FileHandle) {
        self.map.write().unwrap_or_else(PoisonError::into_inner).remove(&fh.0);
    }
}

pub(crate) struct TagFs {
    library: Arc<Library>,
    files: Handles<File>,
    /// 開いた時点の一覧。読んでいる途中で中身が変わっても、抜けや重なりが出ないようにする
    folders: Handles<Vec<Entry>>,
    started: SystemTime,
    uid: u32,
    gid: u32,
}

impl TagFs {
    pub fn new(library: Arc<Library>) -> Self {
        // SAFETY: 引数がなく、必ず成功する
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        Self {
            library,
            files: Handles::new(),
            folders: Handles::new(),
            started: SystemTime::now(),
            uid,
            gid,
        }
    }

    fn attr(&self, index: &Index, node: Node) -> Option<FileAttr> {
        let (kind, perm, nlink, size, time) = match index.attr(node)? {
            Attr::Folder => (FileType::Directory, 0o755, 2, 0, self.started),
            Attr::Image { size, mtime } => (FileType::RegularFile, 0o644, 1, size, system_time(mtime)),
        };
        Some(FileAttr {
            ino: encode(node)?,
            size,
            blocks: size.div_ceil(512),
            atime: time,
            mtime: time,
            ctime: time,
            crtime: time,
            kind,
            perm,
            nlink,
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: 4096,
            flags: 0,
        })
    }

    /// 実体を開く。2つ目の値は、索引を作ったときから変わっていないか。
    fn open_image(&self, node: Node) -> Result<(File, bool), Errno> {
        let Node::Image(_, id) = node else {
            return Err(Errno::EISDIR);
        };
        // 索引のロックを放してからファイルに触る
        let (path, size, mtime) = {
            let index = self.library.index();
            index.attr(node).ok_or(Errno::ENOENT)?;
            let image = index.image(id).ok_or(Errno::ENOENT)?;
            (self.library.root().join(&image.path), image.size, image.mtime)
        };
        let open = || {
            let file = File::open(&path)?;
            let m = file.metadata()?;
            Ok((
                file,
                m.len() == size && m.mtime() * 1_000_000_000 + m.mtime_nsec() == mtime,
            ))
        };
        open().map_err(|e: io::Error| {
            error!("{} を開けません: {e}", path.display());
            e.into()
        })
    }
}

fn system_time(nanos: i64) -> SystemTime {
    let d = Duration::from_nanos(nanos.unsigned_abs());
    if nanos >= 0 { UNIX_EPOCH + d } else { UNIX_EPOCH - d }
}

impl Filesystem for TagFs {
    fn init(&mut self, _req: &Request, config: &mut KernelConfig) -> io::Result<()> {
        // 速度のための機能なので、カーネルが対応していなくても続ける
        for flag in [
            InitFlags::FUSE_DO_READDIRPLUS,
            InitFlags::FUSE_READDIRPLUS_AUTO,
            InitFlags::FUSE_PARALLEL_DIROPS,
        ] {
            if config.add_capabilities(flag).is_err() {
                warn!("カーネルが {flag:?} に対応していません");
            }
        }
        Ok(())
    }

    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let index = self.library.index();
        let node = || index.lookup(decode(parent)?, name.to_str()?);
        match node().and_then(|n| self.attr(&index, n)) {
            Some(a) => reply.entry(&TTL, &a, GENERATION),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        match decode(ino).and_then(|n| self.attr(&self.library.index(), n)) {
            Some(a) => reply.attr(&TTL, &a),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn open(&self, _req: &Request, ino: INodeNo, flags: OpenFlags, _kill: bool, reply: ReplyOpen) {
        if flags.acc_mode() != OpenAccMode::O_RDONLY {
            return reply.error(Errno::EROFS);
        }
        match decode(ino).ok_or(Errno::ENOENT).and_then(|n| self.open_image(n)) {
            Ok((file, same)) => {
                debug!("open {ino:?}");
                // 中身が変わっていなければ、前に読んだ内容をカーネルに使い回してもらう
                let flags = if same {
                    FopenFlags::FOPEN_KEEP_CACHE
                } else {
                    FopenFlags::empty()
                };
                reply.opened(self.files.add(file), flags);
            }
            Err(e) => reply.error(e),
        }
    }

    fn read(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock: Option<LockOwner>,
        reply: ReplyData,
    ) {
        let Some(file) = self.files.get(fh) else {
            return reply.error(Errno::EBADF);
        };
        let mut buf = vec![0; size as usize];
        let mut done = 0;
        while done < buf.len() {
            match file.read_at(&mut buf[done..], offset + done as u64) {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    error!("画像の読み込みに失敗しました: {e}");
                    return reply.error(e.into());
                }
            }
        }
        reply.data(&buf[..done]);
    }

    fn flush(&self, _req: &Request, _ino: INodeNo, _fh: FileHandle, _lock: LockOwner, reply: ReplyEmpty) {
        reply.ok();
    }

    fn release(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        self.files.remove(fh);
        reply.ok();
    }

    fn opendir(&self, _req: &Request, ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
        let list = decode(ino).and_then(|n| self.library.index().list(n));
        match list {
            Some(l) => reply.opened(self.folders.add(l), FopenFlags::empty()),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn readdir(&self, _req: &Request, ino: INodeNo, fh: FileHandle, offset: u64, mut reply: ReplyDirectory) {
        let (Some(list), Some(node)) = (self.folders.get(fh), decode(ino)) else {
            return reply.error(Errno::EBADF);
        };
        for (at, name, node) in entries(&list, node, offset) {
            let Some(ino) = encode(node) else { continue };
            let kind = if matches!(node, Node::Image(..)) {
                FileType::RegularFile
            } else {
                FileType::Directory
            };
            if reply.add(ino, at, kind, name) {
                break;
            }
        }
        reply.ok();
    }

    fn readdirplus(&self, _req: &Request, ino: INodeNo, fh: FileHandle, offset: u64, mut reply: ReplyDirectoryPlus) {
        let (Some(list), Some(node)) = (self.folders.get(fh), decode(ino)) else {
            return reply.error(Errno::EBADF);
        };
        let index = self.library.index();
        // `.` と `..` も返す。ないと、Dolphin が空のフォルダに貼り付けられなくなる
        for (at, name, node) in entries(&list, node, offset) {
            // 一覧を作った後になくなった画像は飛ばす
            let Some(attr) = self.attr(&index, node) else { continue };
            if reply.add(at, name, &TTL, &attr, GENERATION) {
                break;
            }
        }
        reply.ok();
    }

    fn releasedir(&self, _req: &Request, _ino: INodeNo, fh: FileHandle, _flags: OpenFlags, reply: ReplyEmpty) {
        self.folders.remove(fh);
        reply.ok();
    }

    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        match statvfs(self.library.root()) {
            Ok(s) => reply.statfs(
                s.f_blocks,
                s.f_bfree,
                s.f_bavail,
                s.f_files,
                s.f_ffree,
                s.f_bsize as u32,
                255,
                s.f_frsize as u32,
            ),
            Err(e) => {
                error!("空き容量を調べられません: {e}");
                reply.error(e.into());
            }
        }
    }

    // ENOSYS を返すと、カーネルは以後この問い合わせを送らなくなる
    fn getxattr(&self, _req: &Request, _ino: INodeNo, _name: &OsStr, _size: u32, reply: ReplyXattr) {
        reply.error(Errno::ENOSYS);
    }

    fn listxattr(&self, _req: &Request, _ino: INodeNo, _size: u32, reply: ReplyXattr) {
        reply.error(Errno::ENOSYS);
    }
}

/// `offset` より後ろの項目を、次に読む位置を付けて返す。
fn entries(list: &[Entry], node: Node, offset: u64) -> impl Iterator<Item = (u64, &str, Node)> {
    let dots = [(".", node), ("..", node.parent())];
    let skip = usize::try_from(offset).unwrap_or(usize::MAX);
    dots.into_iter()
        .chain(list.iter().map(|e| (&*e.name, e.node)))
        .enumerate()
        .skip(skip)
        .map(|(i, (name, node))| (i as u64 + 1, name, node))
}

fn statvfs(path: &std::path::Path) -> io::Result<libc::statvfs> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut out = std::mem::MaybeUninit::uninit();
    // SAFETY: path は NUL で終わり、out は statvfs 1つ分の書き込み先。成功したときだけ初期化済みとして読む
    unsafe {
        match libc::statvfs(path.as_ptr(), out.as_mut_ptr()) {
            0 => Ok(out.assume_init()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}
