use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fuser::*;
use tagfs_core::{Attr, Entry, Library, Listener, Node, OpError, OpenFile};
use tracing::{debug, error, warn};

use crate::ino::{decode, encode};
use crate::refresh::{self, Stopped};

/// カーネルが属性と名前を覚えておく時間。
const TTL: Duration = Duration::from_secs(60);
/// 書き込み中のファイルと、確定した直後だけ通じる名前を覚えておく時間
const SHORT: Duration = Duration::from_secs(1);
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
    files: Handles<OpenFile>,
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

    fn parent(&self, node: Node) -> Node {
        self.library.index().parent(node)
    }

    fn attr(&self, node: Node) -> Option<(FileAttr, Duration)> {
        // 属性より先に調べる。後だと、その間に書き終わって古い大きさを覚えさせてしまう
        let ttl = if self.library.is_volatile(node) {
            Duration::ZERO
        } else {
            TTL
        };
        let (kind, perm, nlink, size, time) = match self.library.attr(node)? {
            Attr::Folder { changed } => {
                // Dolphin は、フォルダを消す前に中の画像を1枚ずつ消すので、最後に断ってもタグが外れてしまう。
                // 親を読み取り専用にしておけば、消し始めない
                let fixed = self.library.index().is_fixed(node);
                let perm = if fixed { 0o555 } else { 0o755 };
                (FileType::Directory, perm, 2, 0, changed.unwrap_or(self.started))
            }
            Attr::Image { size, mtime } => (FileType::RegularFile, 0o644, 1, size, system_time(mtime)),
        };
        let attr = FileAttr {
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
        };
        Some((attr, ttl))
    }
}

fn target(parent: INodeNo, name: &OsStr) -> Result<(Node, &str), Errno> {
    Ok((
        decode(parent).ok_or(Errno::ENOENT)?,
        name.to_str().ok_or(Errno::EINVAL)?,
    ))
}

fn done(reply: ReplyEmpty, result: Result<(), Errno>) {
    match result {
        Ok(()) => reply.ok(),
        Err(e) => reply.error(e),
    }
}

fn errno(what: &str, e: OpError) -> Errno {
    let code = match &e {
        OpError::NotFound => Errno::ENOENT,
        OpError::Exists => Errno::EEXIST,
        OpError::Denied => Errno::EPERM,
        OpError::NotFolder => Errno::ENOTDIR,
        OpError::BadTag(_) => Errno::EINVAL,
        OpError::Io(e) => e.raw_os_error().map_or(Errno::EIO, Errno::from_i32),
        OpError::Other(_) => Errno::EIO,
    };
    match e {
        OpError::Io(_) | OpError::Other(_) => error!("{what}に失敗しました: {e}"),
        _ => debug!("{what}を断りました: {e}"),
    }
    code
}

/// 変更をカーネルへ伝える。
pub(crate) struct Kernel {
    notifier: Notifier,
    names: Mutex<Sender<(INodeNo, String)>>,
    folders: Mutex<Sender<Vec<Node>>>,
}

impl Kernel {
    pub fn new(notifier: Notifier, library: &Arc<Library>, mount: &Path, stopped: &Stopped) -> Self {
        // カーネルは、応答を待っている間フォルダをロックしている。応答する側で伝えると互いに待ち続けるため、別のスレッドで送る
        let (names, receive) = channel::<(INodeNo, String)>();
        let sender = notifier.clone();
        std::thread::spawn(move || {
            for (parent, name) in receive {
                sent(sender.inval_entry(parent, name.as_ref()));
            }
        });
        let (folders, receive) = channel();
        let (library, mount, stopped) = (Arc::downgrade(library), mount.to_owned(), stopped.clone());
        std::thread::spawn(move || refresh::run(&receive, &library, &mount, &stopped));
        Self {
            notifier,
            names: Mutex::new(names),
            folders: Mutex::new(folders),
        }
    }
}

impl Listener for Kernel {
    fn rewritten(&self, nodes: &[Node]) {
        rewritten(&self.notifier, nodes);
    }

    fn forget_size(&self, nodes: &[Node]) {
        for ino in nodes.iter().filter_map(|n| encode(*n)) {
            // 位置を負にすると、属性だけを捨てる
            sent(self.notifier.inval_inode(ino, -1, 0));
        }
    }

    fn changed_name(&self, folder: Node, name: &str) {
        if let Some(parent) = encode(folder) {
            let names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = names.send((parent, name.to_owned()));
        }
    }

    fn refresh(&self, folders: &[Node]) {
        if !folders.is_empty() {
            let send = self.folders.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = send.send(folders.to_vec());
        }
    }
}

fn rewritten(notifier: &Notifier, nodes: &[Node]) {
    for ino in nodes.iter().filter_map(|n| encode(*n)) {
        sent(notifier.inval_inode(ino, 0, 0));
    }
}

/// スレッド番号のことがあるので、プロセス番号に直す。分からなければそのまま使う。
fn process(pid: u32) -> u32 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let line = status.lines().find_map(|l| l.strip_prefix("Tgid:"));
    line.and_then(|l| l.trim().parse().ok()).unwrap_or(pid)
}

fn sent(result: io::Result<()>) {
    // カーネルが覚えていなければ ENOENT になるが、問題ない
    if let Err(e) = result
        && e.kind() != io::ErrorKind::NotFound
    {
        debug!("変更をカーネルへ伝えられません: {e}");
    }
}

fn nanos(time: SystemTime) -> i64 {
    let to = |d: Duration| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX);
    time.duration_since(UNIX_EPOCH).map_or_else(|e| -to(e.duration()), to)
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
        let Ok((parent, name)) = target(parent, name) else {
            return reply.error(Errno::ENOENT);
        };
        let Some(node) = self.library.lookup(parent, name) else {
            return reply.error(Errno::ENOENT);
        };
        let lasting = self.library.index().lookup(parent, name) == Some(node);
        match self.attr(node) {
            Some((a, ttl)) => reply.entry_with_ttls(&ttl, if lasting { &TTL } else { &SHORT }, &a, GENERATION),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        match decode(ino).and_then(|n| self.attr(n)) {
            Some((a, ttl)) => reply.attr(&ttl, &a),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn setattr(
        &self,
        req: &Request,
        ino: INodeNo,
        changes: SetAttr,
        fh: Option<FileHandle>,
        _kill: bool,
        reply: ReplyAttr,
    ) {
        let Some(node) = decode(ino) else {
            return reply.error(Errno::ENOENT);
        };
        if let Some(size) = changes.size {
            let file = fh.and_then(|f| self.files.get(f));
            let result = file.map_or_else(|| self.library.set_len(node, size), |f| f.set_len(size));
            return match result.map_err(|e| errno("大きさの変更", e)) {
                Ok(()) => self.getattr(req, ino, None, reply),
                Err(e) => reply.error(e),
            };
        }
        // 権限や所有者は持っていない。断ると cp や Dolphin がエラーを出すので、受け付けて何もしない
        let result = match changes.mtime {
            Some(t) if matches!(node, Node::Image(..) | Node::Upload(_)) => self.library.set_time(
                node,
                nanos(match t {
                    TimeOrNow::SpecificTime(t) => t,
                    TimeOrNow::Now => SystemTime::now(),
                }),
            ),
            _ => Ok(()),
        };
        match result.map_err(|e| errno("日時の変更", e)) {
            Ok(()) => self.getattr(req, ino, None, reply),
            Err(e) => reply.error(e),
        }
    }

    fn mkdir(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: Mode,
        _umask: Mode,
        _owner: Owner,
        _security_contexts: &[SecurityContext<'_>],
        reply: ReplyEntry,
    ) {
        let result = target(parent, name).and_then(|(p, n)| {
            let node = self
                .library
                .create_folder(p, n)
                .map_err(|e| errno("フォルダの作成", e))?;
            self.attr(node).ok_or(Errno::ENOENT)
        });
        match result {
            Ok((a, ttl)) => reply.entry(&ttl, &a, GENERATION),
            Err(e) => reply.error(e),
        }
    }

    fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        done(
            reply,
            target(parent, name)
                .and_then(|(p, n)| self.library.remove_folder(p, n).map_err(|e| errno("フォルダの削除", e))),
        );
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        done(
            reply,
            target(parent, name).and_then(|(p, n)| self.library.remove_file(p, n).map_err(|e| errno("画像の削除", e))),
        );
    }

    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: RenameFlags,
        _owner: Option<Owner>,
        reply: ReplyEmpty,
    ) {
        // 既にあるものは上書きしないので、RENAME_NOREPLACE はあってもなくても同じ
        if !(flags - RenameFlags::RENAME_NOREPLACE).is_empty() {
            return reply.error(Errno::EINVAL);
        }
        let result = target(parent, name).and_then(|(p, n)| {
            let (to, new) = target(newparent, newname)?;
            self.library.rename(p, n, to, new).map_err(|e| errno("移動・改名", e))
        });
        done(reply, result);
    }

    fn create(
        &self,
        req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: Mode,
        _umask: Mode,
        _flags: OpenFlags,
        _kill: bool,
        _owner: Owner,
        _security_contexts: &[SecurityContext<'_>],
        reply: ReplyCreate,
    ) {
        let result = target(parent, name).and_then(|(p, n)| {
            let created = self.library.create_file(p, n, process(req.pid()));
            let (node, file) = created.map_err(|e| errno("ファイルの作成", e))?;
            Ok((self.attr(node).ok_or(Errno::ENOENT)?, file))
        });
        match result {
            Ok(((a, ttl), file)) => {
                reply.created_with_ttls(&ttl, &SHORT, &a, GENERATION, self.files.add(file), FopenFlags::empty())
            }
            Err(e) => reply.error(e),
        }
    }

    fn open(&self, req: &Request, ino: INodeNo, flags: OpenFlags, _kill: bool, reply: ReplyOpen) {
        let write = flags.acc_mode() != OpenAccMode::O_RDONLY;
        let result = decode(ino).ok_or(Errno::ENOENT).and_then(|n| {
            let file = self.library.open_file(n, write, process(req.pid()));
            file.map_err(|e| errno("画像を開く処理", e))
        });
        match result {
            Ok(file) => {
                debug!("open {ino:?}");
                // 中身が変わっていなければ、前に読んだ内容をカーネルに使い回してもらう
                let flags = if file.unchanged() {
                    FopenFlags::FOPEN_KEEP_CACHE
                } else {
                    FopenFlags::empty()
                };
                reply.opened(self.files.add(file), flags);
            }
            Err(e) => reply.error(e),
        }
    }

    fn write(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        let Some(file) = self.files.get(fh) else {
            return reply.error(Errno::EBADF);
        };
        match file.write_at(data, offset) {
            Ok(()) => reply.written(data.len() as u32),
            Err(e) => reply.error(errno("書き込み", e)),
        }
    }

    fn copy_file_range(
        &self,
        _req: &Request,
        _ino_in: INodeNo,
        fh_in: FileHandle,
        offset_in: u64,
        _ino_out: INodeNo,
        fh_out: FileHandle,
        offset_out: u64,
        len: u64,
        _flags: CopyFileRangeFlags,
        reply: ReplyCopyFileRange,
    ) {
        let (Some(from), Some(to)) = (self.files.get(fh_in), self.files.get(fh_out)) else {
            return reply.error(Errno::EBADF);
        };
        // 応答の大きさは32ビットのことがある
        match to.copy_from(&from, offset_in, offset_out, len.min(1 << 30)) {
            Ok(n) => reply.copied(n),
            Err(e) => reply.error(errno("コピー", e)),
        }
    }

    fn fsync(&self, _req: &Request, _ino: INodeNo, fh: FileHandle, _datasync: bool, reply: ReplyEmpty) {
        let result = self.files.get(fh).map_or(Ok(()), |f| f.sync());
        done(reply, result.map_err(|e| errno("書き込み", e)));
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

    fn flush(&self, _req: &Request, _ino: INodeNo, fh: FileHandle, _lock: LockOwner, reply: ReplyEmpty) {
        let result = self.files.get(fh).map_or(Ok(()), |f| f.flush());
        done(reply, result.map_err(|e| errno("受け取った画像の検査", e)));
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
        let list = decode(ino).and_then(|n| self.library.list(n));
        match list {
            Some(l) => reply.opened(self.folders.add(l), FopenFlags::empty()),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn readdir(&self, _req: &Request, ino: INodeNo, fh: FileHandle, offset: u64, mut reply: ReplyDirectory) {
        let (Some(list), Some(node)) = (self.folders.get(fh), decode(ino)) else {
            return reply.error(Errno::EBADF);
        };
        for (at, name, node) in entries(&list, node, self.parent(node), offset) {
            let Some(ino) = encode(node) else { continue };
            let kind = if matches!(node, Node::Image(..) | Node::Upload(_)) {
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
        // `.` と `..` も返す。ないと、Dolphin が空のフォルダに貼り付けられなくなる
        for (at, name, node) in entries(&list, node, self.parent(node), offset) {
            // 一覧を作った後になくなった画像は飛ばす
            let Some((attr, ttl)) = self.attr(node) else { continue };
            let entry_ttl = if matches!(node, Node::Upload(_)) { &SHORT } else { &TTL };
            if reply.add_with_ttls(at, name, &ttl, entry_ttl, &attr, GENERATION) {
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
fn entries(list: &[Entry], node: Node, parent: Node, offset: u64) -> impl Iterator<Item = (u64, &str, Node)> {
    let dots = [(".", node), ("..", parent)];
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
