//! 調査用のFUSE。メモリ上のファイルだけを扱い、届いた呼び出しをすべて記録する。
//!
//! 使い方: `probe <マウント先> <初期画像のフォルダ> <ログ> [no-cfr] [no-xattr] [no-notify] [noreplace-einval] [strict] [no-dots] [no-subtype]`
//!
//! 標準入力から次の命令を受け取る（外部での変更の再現と、記録の区切りに使う）。
//! - `mark <文字列>`: ログに区切りを書く
//! - `add <フォルダ> <名前>` / `del <フォルダ> <名前>` / `ren <フォルダ> <旧> <新>`:
//!   仮想フォルダの外で起きた変更として反映し、Notifier でカーネルに伝える
//! - `quit`: アンマウントして終了する
//!
//! 本物の画像フォルダには決して触れない。初期画像は読み込むだけで書き戻さない。

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    linux::main()
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::{BTreeMap, HashMap};
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::{self, BufRead, Write};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::{Duration, Instant, SystemTime};

    use fuser::*;

    const TTL: Duration = Duration::from_secs(3600);
    const ROOT: u64 = 1;

    struct Node {
        parent: u64,
        name: String,
        /// `None` ならフォルダ
        data: Option<Vec<u8>>,
        mode: u16,
        mtime: SystemTime,
        atime: SystemTime,
        xattr: BTreeMap<String, Vec<u8>>,
    }

    struct State {
        nodes: HashMap<u64, Node>,
        next: u64,
        next_fh: u64,
        log: File,
        start: Instant,
    }

    #[derive(Clone, Copy)]
    struct Options {
        copy_file_range: bool,
        xattr: bool,
        notify: bool,
        noreplace: bool,
        /// 指示書3章のとおり、ルート直下・`タグあり` 直下のファイル・タグ内のフォルダを拒否する
        strict: bool,
        /// `readdirplus` で `.` と `..` を返す（返さないと何が起きるかの比較用に切れる）
        dots: bool,
    }

    struct Probe {
        state: Arc<Mutex<State>>,
        opt: Options,
    }

    impl State {
        fn add(&mut self, parent: u64, name: &str, data: Option<Vec<u8>>) -> u64 {
            let ino = self.next;
            self.next += 1;
            let now = SystemTime::now();
            let mode = if data.is_some() { 0o644 } else { 0o755 };
            self.nodes.insert(
                ino,
                Node {
                    parent,
                    name: name.into(),
                    data,
                    mode,
                    mtime: now,
                    atime: now,
                    xattr: BTreeMap::new(),
                },
            );
            ino
        }

        fn child(&self, parent: u64, name: &str) -> Option<u64> {
            self.nodes
                .iter()
                .find(|(i, n)| **i != ROOT && n.parent == parent && n.name == name)
                .map(|(i, _)| *i)
        }

        fn path(&self, ino: u64) -> String {
            match self.nodes.get(&ino) {
                _ if ino == ROOT => "/".into(),
                // 削除済みの親は u64::MAX にしてある
                Some(n) if n.parent == u64::MAX => format!("(削除済み){}", n.name),
                Some(n) => format!("{}/{}", self.path(n.parent).trim_end_matches('/'), n.name),
                None => format!("(不明 {ino})"),
            }
        }

        fn attr(&self, ino: u64) -> Option<FileAttr> {
            let n = self.nodes.get(&ino)?;
            let size = n.data.as_ref().map_or(0, |d| d.len() as u64);
            Some(FileAttr {
                ino: INodeNo(ino),
                size,
                blocks: size.div_ceil(512),
                atime: n.atime,
                mtime: n.mtime,
                ctime: n.mtime,
                crtime: n.mtime,
                kind: if n.data.is_some() {
                    FileType::RegularFile
                } else {
                    FileType::Directory
                },
                perm: n.mode,
                nlink: if n.data.is_some() { 1 } else { 2 },
                // SAFETY: getuid / getgid は常に成功し、副作用がない
                uid: unsafe { libc::getuid() },
                gid: unsafe { libc::getgid() },
                rdev: 0,
                blksize: 4096,
                flags: 0,
            })
        }

        fn line(&mut self, text: &str) {
            let ms = self.start.elapsed().as_secs_f64() * 1000.0;
            if let Err(e) = writeln!(self.log, "{ms:10.1} {text}") {
                eprintln!("ログを書けません: {e}");
            }
        }

        fn op(&mut self, req: &Request, text: &str) {
            let pid = req.pid();
            self.line(&format!("{} {text}", process_name(pid)));
        }

        fn children(&self, ino: u64) -> Vec<(u64, u64, String)> {
            let mut v: Vec<_> = self
                .nodes
                .iter()
                .filter(|(i, n)| **i != ROOT && n.parent == ino)
                .map(|(i, n)| (*i, n.name.clone()))
                .collect();
            v.sort();
            v.into_iter()
                .enumerate()
                .map(|(k, (i, n))| (k as u64 + 3, i, n))
                .collect()
        }
    }

    /// `プロセス名[スレッド番号/プロセス番号]` を返す。
    fn process_name(tid: u32) -> String {
        let comm =
            |id: &str| std::fs::read_to_string(format!("/proc/{id}/comm")).map_or("?".into(), |s| s.trim().to_owned());
        let status = std::fs::read_to_string(format!("/proc/{tid}/status")).unwrap_or_default();
        let tgid = status
            .lines()
            .find_map(|l| l.strip_prefix("Tgid:"))
            .map_or("?", str::trim);
        if tgid == tid.to_string() {
            format!("{}[{tid}]", comm(tgid))
        } else {
            format!("{}[スレッド{tid}/{tgid}]", comm(tgid))
        }
    }

    fn time(t: Option<TimeOrNow>) -> Option<SystemTime> {
        t.map(|t| match t {
            TimeOrNow::SpecificTime(t) => t,
            TimeOrNow::Now => SystemTime::now(),
        })
    }

    fn open_flags(f: OpenFlags) -> String {
        let mut s = match f.acc_mode() {
            OpenAccMode::O_RDONLY => "RDONLY",
            OpenAccMode::O_WRONLY => "WRONLY",
            OpenAccMode::O_RDWR => "RDWR",
        }
        .to_owned();
        for (bit, name) in [
            (libc::O_TRUNC, "TRUNC"),
            (libc::O_EXCL, "EXCL"),
            (libc::O_CREAT, "CREAT"),
            (libc::O_APPEND, "APPEND"),
            (libc::O_DIRECT, "DIRECT"),
            (libc::O_NOATIME, "NOATIME"),
        ] {
            if f.0 & bit != 0 {
                s.push('|');
                s.push_str(name);
            }
        }
        s
    }

    impl Probe {
        /// 作成を拒否すべき場所なら真。`strict` のときだけ判断する。
        fn refuses(&self, s: &State, parent: u64, folder: bool) -> bool {
            let place = s.path(parent);
            self.opt.strict
                && match place.trim_start_matches('/') {
                    "" => true,
                    "タグあり" => !folder,
                    _ => folder,
                }
        }

        fn lock(&self) -> MutexGuard<'_, State> {
            self.state.lock().expect("別スレッドの異常終了でロックが壊れました")
        }

        fn remove(&self, req: &Request, op: &str, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
            let mut s = self.lock();
            let name = name.to_string_lossy();
            let dir = s.path(parent.0);
            s.op(req, &format!("{op} {dir}/{name}"));
            match s.child(parent.0, &name) {
                Some(i) if op == "rmdir" && !s.children(i).is_empty() => {
                    s.line("    → ENOTEMPTY");
                    reply.error(Errno::ENOTEMPTY);
                }
                Some(i) => {
                    // 開いたままの利用者のために中身は残す
                    if let Some(n) = s.nodes.get_mut(&i) {
                        n.parent = u64::MAX;
                    }
                    reply.ok();
                }
                None => reply.error(Errno::ENOENT),
            }
        }
    }

    impl Filesystem for Probe {
        fn init(&mut self, _req: &Request, config: &mut KernelConfig) -> io::Result<()> {
            let want = InitFlags::FUSE_DO_READDIRPLUS | InitFlags::FUSE_READDIRPLUS_AUTO;
            if let Err(refused) = config.add_capabilities(want) {
                eprintln!("カーネルが対応していない機能: {refused:?}");
            }
            let mut s = self.lock();
            s.line(&format!(
                "init ABI={} 機能={:?}",
                config.kernel_abi(),
                config.capabilities()
            ));
            Ok(())
        }

        fn lookup(&self, req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
            let mut s = self.lock();
            let name = name.to_string_lossy();
            let found = s.child(parent.0, &name);
            let dir = s.path(parent.0);
            s.op(
                req,
                &format!(
                    "lookup {dir}/{name} → {}",
                    if found.is_some() { "あり" } else { "ENOENT" }
                ),
            );
            match found.and_then(|i| s.attr(i)) {
                Some(a) => reply.entry(&TTL, &a, Generation(0)),
                None => reply.error(Errno::ENOENT),
            }
        }

        fn getattr(&self, req: &Request, ino: INodeNo, fh: Option<FileHandle>, reply: ReplyAttr) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(
                req,
                &format!("getattr {p} fh={}", fh.map_or("-".into(), |f| f.0.to_string())),
            );
            match s.attr(ino.0) {
                Some(a) => reply.attr(&TTL, &a),
                None => reply.error(Errno::ENOENT),
            }
        }

        fn setattr(
            &self,
            req: &Request,
            ino: INodeNo,
            c: SetAttr,
            fh: Option<FileHandle>,
            _kill: bool,
            reply: ReplyAttr,
        ) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            let mut what = String::new();
            if let Some(v) = c.size {
                what += &format!(" size={v}");
            }
            if let Some(v) = c.mode {
                what += &format!(" mode={:o}", v.bits());
            }
            if c.uid.is_some() || c.gid.is_some() {
                what += " owner";
            }
            if let Some(v) = c.atime {
                what += if matches!(v, TimeOrNow::Now) {
                    " atime=now"
                } else {
                    " atime=指定"
                };
            }
            if let Some(v) = c.mtime {
                what += if matches!(v, TimeOrNow::Now) {
                    " mtime=now"
                } else {
                    " mtime=指定"
                };
            }
            s.op(
                req,
                &format!("setattr {p}{what} fh={}", fh.map_or("-".into(), |f| f.0.to_string())),
            );
            if let Some(n) = s.nodes.get_mut(&ino.0) {
                if let (Some(v), Some(d)) = (c.size, n.data.as_mut()) {
                    d.resize(v as usize, 0);
                    n.mtime = SystemTime::now();
                }
                if let Some(v) = c.mode {
                    n.mode = v.bits() & 0o7777;
                }
                n.atime = time(c.atime).unwrap_or(n.atime);
                n.mtime = time(c.mtime).unwrap_or(n.mtime);
            }
            match s.attr(ino.0) {
                Some(a) => reply.attr(&TTL, &a),
                None => reply.error(Errno::ENOENT),
            }
        }

        fn mknod(
            &self,
            req: &Request,
            parent: INodeNo,
            name: &OsStr,
            kind: FileType,
            _mode: Mode,
            _umask: Mode,
            _rdev: u32,
            _owner: Owner,
            _ctx: &[SecurityContext<'_>],
            reply: ReplyEntry,
        ) {
            let mut s = self.lock();
            let p = s.path(parent.0);
            s.op(req, &format!("mknod {p}/{} {kind:?}", name.to_string_lossy()));
            reply.error(Errno::EPERM);
        }

        fn symlink(
            &self,
            req: &Request,
            parent: INodeNo,
            name: &OsStr,
            target: &std::path::Path,
            _owner: Owner,
            _ctx: &[SecurityContext<'_>],
            reply: ReplyEntry,
        ) {
            let mut s = self.lock();
            let p = s.path(parent.0);
            s.op(
                req,
                &format!("symlink {p}/{} → {}", name.to_string_lossy(), target.display()),
            );
            reply.error(Errno::EPERM);
        }

        fn link(&self, req: &Request, ino: INodeNo, newparent: INodeNo, newname: &OsStr, reply: ReplyEntry) {
            let mut s = self.lock();
            let (a, b) = (s.path(ino.0), s.path(newparent.0));
            s.op(req, &format!("link {a} → {b}/{} (EPERM)", newname.to_string_lossy()));
            reply.error(Errno::EPERM);
        }

        fn mkdir(
            &self,
            req: &Request,
            parent: INodeNo,
            name: &OsStr,
            _mode: Mode,
            _umask: Mode,
            _owner: Owner,
            _ctx: &[SecurityContext<'_>],
            reply: ReplyEntry,
        ) {
            let mut s = self.lock();
            let name = name.to_string_lossy();
            let dir = s.path(parent.0);
            s.op(req, &format!("mkdir {dir}/{name}"));
            if s.child(parent.0, &name).is_some() {
                return reply.error(Errno::EEXIST);
            }
            if self.refuses(&s, parent.0, true) {
                s.line("    → EPERM");
                return reply.error(Errno::EPERM);
            }
            let i = s.add(parent.0, &name, None);
            match s.attr(i) {
                Some(a) => reply.entry(&TTL, &a, Generation(0)),
                None => reply.error(Errno::EIO),
            }
        }

        fn unlink(&self, req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
            self.remove(req, "unlink", parent, name, reply);
        }

        fn rmdir(&self, req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
            self.remove(req, "rmdir", parent, name, reply);
        }

        fn rename(
            &self,
            req: &Request,
            parent: INodeNo,
            name: &OsStr,
            newparent: INodeNo,
            newname: &OsStr,
            flags: RenameFlags,
            _owner: Option<Owner>,
            reply: ReplyEmpty,
        ) {
            let mut s = self.lock();
            let (name, newname) = (name.to_string_lossy(), newname.to_string_lossy());
            let (a, b) = (s.path(parent.0), s.path(newparent.0));
            let target = s.child(newparent.0, &newname);
            s.op(
                req,
                &format!(
                    "rename {a}/{name} → {b}/{newname} flags={flags:?} 移動先={}",
                    if target.is_some() { "既存" } else { "なし" }
                ),
            );
            if !flags.is_empty() && !self.opt.noreplace {
                s.line("    → EINVAL");
                return reply.error(Errno::EINVAL);
            }
            if target.is_some() && !flags.is_empty() {
                s.line("    → EEXIST");
                return reply.error(Errno::EEXIST);
            }
            let Some(i) = s.child(parent.0, &name) else {
                return reply.error(Errno::ENOENT);
            };
            if let Some(n) = target.filter(|t| *t != i).and_then(|t| s.nodes.get_mut(&t)) {
                n.parent = u64::MAX;
            }
            if let Some(n) = s.nodes.get_mut(&i) {
                n.parent = newparent.0;
                n.name = newname.into_owned();
            }
            reply.ok();
        }

        fn open(&self, req: &Request, ino: INodeNo, flags: OpenFlags, _kill: bool, reply: ReplyOpen) {
            let mut s = self.lock();
            let fh = s.next_fh;
            s.next_fh += 1;
            let p = s.path(ino.0);
            s.op(req, &format!("open {p} {} → fh={fh}", open_flags(flags)));
            reply.opened(FileHandle(fh), FopenFlags::empty());
        }

        fn create(
            &self,
            req: &Request,
            parent: INodeNo,
            name: &OsStr,
            mode: Mode,
            _umask: Mode,
            flags: OpenFlags,
            _kill: bool,
            _owner: Owner,
            _ctx: &[SecurityContext<'_>],
            reply: ReplyCreate,
        ) {
            let mut s = self.lock();
            let name = name.to_string_lossy();
            let fh = s.next_fh;
            s.next_fh += 1;
            let dir = s.path(parent.0);
            s.op(
                req,
                &format!(
                    "create {dir}/{name} {} mode={:o} → fh={fh}",
                    open_flags(flags),
                    mode.bits()
                ),
            );
            if self.refuses(&s, parent.0, false) {
                s.line("    → EPERM");
                return reply.error(Errno::EPERM);
            }
            let i = match s.child(parent.0, &name) {
                Some(i) => i,
                None => s.add(parent.0, &name, Some(Vec::new())),
            };
            if let Some(n) = s.nodes.get_mut(&i) {
                n.mode = mode.bits() & 0o7777;
            }
            match s.attr(i) {
                Some(a) => reply.created(&TTL, &a, Generation(0), FileHandle(fh), FopenFlags::empty()),
                None => reply.error(Errno::EIO),
            }
        }

        fn read(
            &self,
            req: &Request,
            ino: INodeNo,
            fh: FileHandle,
            offset: u64,
            size: u32,
            _flags: OpenFlags,
            _lock: Option<LockOwner>,
            reply: ReplyData,
        ) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(req, &format!("read {p} fh={} @{offset}+{size}", fh.0));
            match s.nodes.get(&ino.0).and_then(|n| n.data.as_ref()) {
                Some(d) => {
                    let a = (offset as usize).min(d.len());
                    let b = (a + size as usize).min(d.len());
                    reply.data(&d[a..b]);
                }
                None => reply.error(Errno::EISDIR),
            }
        }

        fn write(
            &self,
            req: &Request,
            ino: INodeNo,
            fh: FileHandle,
            offset: u64,
            data: &[u8],
            _wf: WriteFlags,
            _flags: OpenFlags,
            _lock: Option<LockOwner>,
            reply: ReplyWrite,
        ) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(req, &format!("write {p} fh={} @{offset}+{}", fh.0, data.len()));
            match s.nodes.get_mut(&ino.0) {
                Some(Node {
                    data: Some(d), mtime, ..
                }) => {
                    let end = offset as usize + data.len();
                    if d.len() < end {
                        d.resize(end, 0);
                    }
                    d[offset as usize..end].copy_from_slice(data);
                    *mtime = SystemTime::now();
                    reply.written(data.len() as u32);
                }
                _ => reply.error(Errno::EISDIR),
            }
        }

        fn copy_file_range(
            &self,
            req: &Request,
            ino_in: INodeNo,
            fh_in: FileHandle,
            offset_in: u64,
            ino_out: INodeNo,
            fh_out: FileHandle,
            offset_out: u64,
            len: u64,
            _flags: CopyFileRangeFlags,
            reply: ReplyCopyFileRange,
        ) {
            let mut s = self.lock();
            let (a, b) = (s.path(ino_in.0), s.path(ino_out.0));
            s.op(
                req,
                &format!(
                    "copy_file_range {a} fh={} @{offset_in} → {b} fh={} @{offset_out} +{len}{}",
                    fh_in.0,
                    fh_out.0,
                    if self.opt.copy_file_range { "" } else { " (ENOSYS)" }
                ),
            );
            if !self.opt.copy_file_range {
                return reply.error(Errno::ENOSYS);
            }
            let Some(src) = s.nodes.get(&ino_in.0).and_then(|n| n.data.as_ref()) else {
                return reply.error(Errno::EINVAL);
            };
            let from = (offset_in as usize).min(src.len());
            let to = from.saturating_add(len as usize).min(src.len());
            let part = src[from..to].to_vec();
            let Some(dst) = s.nodes.get_mut(&ino_out.0).and_then(|n| n.data.as_mut()) else {
                return reply.error(Errno::EINVAL);
            };
            let end = offset_out as usize + part.len();
            if dst.len() < end {
                dst.resize(end, 0);
            }
            dst[offset_out as usize..end].copy_from_slice(&part);
            reply.copied(part.len() as u64);
        }

        fn fallocate(
            &self,
            req: &Request,
            ino: INodeNo,
            _fh: FileHandle,
            offset: u64,
            length: u64,
            _mode: FallocateFlags,
            reply: ReplyEmpty,
        ) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(req, &format!("fallocate {p} @{offset}+{length} (EOPNOTSUPP)"));
            reply.error(Errno::EOPNOTSUPP);
        }

        fn flush(&self, req: &Request, ino: INodeNo, fh: FileHandle, _lock: LockOwner, reply: ReplyEmpty) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(req, &format!("flush {p} fh={}", fh.0));
            reply.ok();
        }

        fn release(
            &self,
            req: &Request,
            ino: INodeNo,
            fh: FileHandle,
            _flags: OpenFlags,
            _lock: Option<LockOwner>,
            _flush: bool,
            reply: ReplyEmpty,
        ) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(req, &format!("release {p} fh={}", fh.0));
            reply.ok();
        }

        fn fsync(&self, req: &Request, ino: INodeNo, fh: FileHandle, _d: bool, reply: ReplyEmpty) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(req, &format!("fsync {p} fh={}", fh.0));
            reply.ok();
        }

        fn opendir(&self, req: &Request, ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(req, &format!("opendir {p}"));
            reply.opened(FileHandle(0), FopenFlags::empty());
        }

        fn readdir(&self, req: &Request, ino: INodeNo, _fh: FileHandle, offset: u64, mut reply: ReplyDirectory) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(req, &format!("readdir {p} @{offset}"));
            for (k, name) in [(1, "."), (2, "..")] {
                if offset < k && reply.add(ino, k, FileType::Directory, name) {
                    return reply.ok();
                }
            }
            for (k, i, name) in s.children(ino.0) {
                let Some(a) = s.attr(i) else { continue };
                if offset < k && reply.add(a.ino, k, a.kind, name) {
                    break;
                }
            }
            reply.ok();
        }

        fn readdirplus(
            &self,
            req: &Request,
            ino: INodeNo,
            _fh: FileHandle,
            offset: u64,
            mut reply: ReplyDirectoryPlus,
        ) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(req, &format!("readdirplus {p} @{offset}"));
            let up = s
                .nodes
                .get(&ino.0)
                .map_or(ROOT, |n| if ino.0 == ROOT { ROOT } else { n.parent });
            for (k, i, name) in [(1, ino.0, "."), (2, up, "..")] {
                let Some(a) = s.attr(i).filter(|_| self.opt.dots) else {
                    continue;
                };
                if offset < k && reply.add(k, name, &TTL, &a, Generation(0)) {
                    return reply.ok();
                }
            }
            for (k, i, name) in s.children(ino.0) {
                let Some(a) = s.attr(i) else { continue };
                if offset < k && reply.add(k, name, &TTL, &a, Generation(0)) {
                    break;
                }
            }
            reply.ok();
        }

        fn statfs(&self, req: &Request, ino: INodeNo, reply: ReplyStatfs) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(req, &format!("statfs {p}"));
            reply.statfs(1 << 28, 1 << 27, 1 << 27, 1 << 20, 1 << 19, 4096, 255, 4096);
        }

        fn access(&self, req: &Request, ino: INodeNo, mask: AccessFlags, reply: ReplyEmpty) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(req, &format!("access {p} {mask:?}"));
            reply.ok();
        }

        fn getxattr(&self, req: &Request, ino: INodeNo, name: &OsStr, size: u32, reply: ReplyXattr) {
            let mut s = self.lock();
            let (p, name) = (s.path(ino.0), name.to_string_lossy());
            s.op(req, &format!("getxattr {p} {name}"));
            if !self.opt.xattr {
                return reply.error(Errno::ENOSYS);
            }
            match s.nodes.get(&ino.0).and_then(|n| n.xattr.get(&*name)) {
                Some(v) if size == 0 => reply.size(v.len() as u32),
                Some(v) if v.len() > size as usize => reply.error(Errno::ERANGE),
                Some(v) => reply.data(v),
                None => reply.error(Errno::ENODATA),
            }
        }

        fn setxattr(
            &self,
            req: &Request,
            ino: INodeNo,
            name: &OsStr,
            value: &[u8],
            _flags: XattrFlags,
            _position: u32,
            _kill: bool,
            reply: ReplyEmpty,
        ) {
            let mut s = self.lock();
            let (p, name) = (s.path(ino.0), name.to_string_lossy());
            s.op(req, &format!("setxattr {p} {name} ({}バイト)", value.len()));
            if !self.opt.xattr {
                return reply.error(Errno::ENOSYS);
            }
            if let Some(n) = s.nodes.get_mut(&ino.0) {
                n.xattr.insert(name.into_owned(), value.to_vec());
            }
            reply.ok();
        }

        fn listxattr(&self, req: &Request, ino: INodeNo, size: u32, reply: ReplyXattr) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(req, &format!("listxattr {p}"));
            if !self.opt.xattr {
                return reply.error(Errno::ENOSYS);
            }
            let mut out = Vec::new();
            for k in s.nodes.get(&ino.0).into_iter().flat_map(|n| n.xattr.keys()) {
                out.extend_from_slice(k.as_bytes());
                out.push(0);
            }
            if size == 0 {
                reply.size(out.len() as u32);
            } else if out.len() > size as usize {
                reply.error(Errno::ERANGE);
            } else {
                reply.data(&out);
            }
        }

        fn ioctl(
            &self,
            req: &Request,
            ino: INodeNo,
            _fh: FileHandle,
            _flags: IoctlFlags,
            cmd: u32,
            _in: &[u8],
            _out: u32,
            reply: ReplyIoctl,
        ) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(req, &format!("ioctl {p} cmd={cmd:#x} (ENOTTY)"));
            reply.error(Errno::ENOTTY);
        }

        fn lseek(&self, req: &Request, ino: INodeNo, fh: FileHandle, offset: u64, whence: Whence, reply: ReplyLseek) {
            let mut s = self.lock();
            let p = s.path(ino.0);
            s.op(req, &format!("lseek {p} fh={} @{offset} {whence:?} (ENOSYS)", fh.0));
            reply.error(Errno::ENOSYS);
        }
    }

    /// 仮想フォルダの外で起きた変更を反映し、必要ならカーネルに伝える。
    fn external(state: &Mutex<State>, notifier: &Notifier, notify: bool, line: &str) -> io::Result<()> {
        let words: Vec<&str> = line.split('\t').collect();
        // 通知はロックを放してから送る。カーネルがフォルダのロックを待つ間に
        // このプロセスへの要求が止まると、互いに待ち合って固まるためである
        let send: Vec<(u64, Option<u64>, String)> = {
            let mut s = state.lock().expect("別スレッドの異常終了でロックが壊れました");
            s.line(&format!("==== {}", words.join(" ")));
            let dir = |s: &State, name: &str| {
                let mut at = ROOT;
                for part in name.split('/') {
                    at = s.child(at, part)?;
                }
                Some(at)
            };
            match words.as_slice() {
                ["add", d, name] => match dir(&s, d) {
                    Some(d) => {
                        let any = s.nodes.values().find_map(|n| n.data.clone()).unwrap_or_default();
                        s.add(d, name, Some(any));
                        vec![(d, None, (*name).into())]
                    }
                    None => vec![],
                },
                ["del", d, name] => match dir(&s, d).and_then(|d| Some((d, s.child(d, name)?))) {
                    Some((d, i)) => {
                        if let Some(n) = s.nodes.get_mut(&i) {
                            n.parent = u64::MAX;
                        }
                        vec![(d, Some(i), (*name).into())]
                    }
                    None => vec![],
                },
                ["ren", d, old, new] => match dir(&s, d).and_then(|d| Some((d, s.child(d, old)?))) {
                    Some((d, i)) => {
                        if let Some(n) = s.nodes.get_mut(&i) {
                            n.name = (*new).into();
                        }
                        vec![(d, Some(i), (*old).into()), (d, None, (*new).into())]
                    }
                    None => vec![],
                },
                _ => vec![],
            }
        };
        if !notify {
            return Ok(());
        }
        for (parent, child, name) in send {
            let name = OsStr::new(&name);
            let sent = match child {
                Some(c) => notifier.delete(INodeNo(parent), INodeNo(c), name),
                None => notifier.inval_entry(INodeNo(parent), name),
            };
            let inval = notifier.inval_inode(INodeNo(parent), 0, 0);
            let mut s = state.lock().expect("別スレッドの異常終了でロックが壊れました");
            s.line(&format!("    通知 {name:?}: {sent:?} / フォルダ: {inval:?}"));
        }
        Ok(())
    }

    pub fn main() -> io::Result<()> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let [mount, seed, log, rest @ ..] = args.as_slice() else {
            return Err(io::Error::other(
                "使い方: probe <マウント先> <初期画像のフォルダ> <ログ> [no-cfr] [no-xattr] [no-notify] [noreplace-einval] [strict] [no-dots] [no-subtype]",
            ));
        };
        let has = |s: &str| rest.iter().any(|r| r == s);
        let opt = Options {
            copy_file_range: !has("no-cfr"),
            xattr: !has("no-xattr"),
            notify: !has("no-notify"),
            noreplace: !has("noreplace-einval"),
            strict: has("strict"),
            dots: !has("no-dots"),
        };
        let mut s = State {
            nodes: HashMap::new(),
            next: ROOT,
            next_fh: 1,
            log: File::create(log)?,
            start: Instant::now(),
        };
        s.add(ROOT, "", None);
        let tagged = s.add(ROOT, "タグあり", None);
        let none = s.add(ROOT, "タグなし", None);
        let landscape = s.add(tagged, "風景", None);
        s.add(tagged, "海", None);
        let mut files: Vec<PathBuf> = std::fs::read_dir(seed)?
            .map(|e| e.map(|e| e.path()))
            .collect::<Result<_, _>>()?;
        files.sort();
        for f in files {
            let data = std::fs::read(&f)?;
            let name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
            s.add(landscape, &name, Some(data.clone()));
            s.add(none, &format!("no_{name}"), Some(data));
        }
        let state = Arc::new(Mutex::new(s));
        let mut config = Config::default();
        config.mount_options = vec![MountOption::FSName("rusttagfs-probe".into())];
        if !has("no-subtype") {
            config.mount_options.push(MountOption::Subtype("rusttagfs".into()));
        }
        config.n_threads = Some(4);
        let session = spawn_mount(
            Probe {
                state: state.clone(),
                opt,
            },
            mount,
            &config,
        )?;
        let notifier = session.notifier();
        println!("準備完了");
        for line in io::stdin().lock().lines() {
            let line = line?;
            if line == "quit" {
                break;
            }
            external(&state, &notifier, opt.notify, &line)?;
        }
        session.umount_and_join()
    }
}
