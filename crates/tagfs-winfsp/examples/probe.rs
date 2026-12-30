//! 呼び出しを記録する調査用の仮想ドライブ。メモリ上のファイルだけを扱い、元のフォルダには何も書かない。
//!
//! ```text
//! probe <マウント先> <記録の出力先> <種のフォルダ> [--temporary] [--network] [--deny-recycle]
//!       [--strict] [--remove-tree] [--fsname <名前>] [--timeout <ミリ秒>]
//! ```
//!
//! - 種のフォルダの中身を、階層ごとメモリに読み込んで見せる
//! - `--temporary`: `タグあり\` の下のファイルに TEMPORARY 属性を付ける
//! - `--network`: ネットワークドライブとして見せる（`\rusttagfs\probe`）
//! - `--deny-recycle`: `$RECYCLE.BIN` の作成を拒否する
//! - `--strict`: 画像でも一時ファイルでもない名前のファイルの作成を拒否する（指示書5章の規則）
//! - `--remove-tree`: 中身のあるフォルダの削除を受け付け、中身ごと消す
//!
//! 終了は Ctrl+C か、プロセスを止める。WinFsp はプロセスが終わるとアンマウントする。
#![allow(clippy::too_many_arguments)]

#[cfg(not(windows))]
fn main() {
    eprintln!("Windows でだけ動く");
}

#[cfg(windows)]
fn main() {
    win::main();
}

#[cfg(windows)]
mod win {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::fs::File;
    use std::io::{BufRead, Write};
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    use windows::Win32::Foundation::{
        CloseHandle, HLOCAL, LocalFree, NTSTATUS, STATUS_ACCESS_DENIED, STATUS_DIRECTORY_NOT_EMPTY, STATUS_END_OF_FILE,
        STATUS_FILE_IS_A_DIRECTORY, STATUS_NOT_A_DIRECTORY, STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_NOT_FOUND,
        STATUS_OBJECT_PATH_NOT_FOUND,
    };
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{GetSecurityDescriptorLength, PSECURITY_DESCRIPTOR};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows::core::{PWSTR, w};
    use winfsp::filesystem::{
        DirBuffer, DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, ModificationDescriptor, OpenFileInfo,
        VolumeInfo, WideNameInfo,
    };
    use winfsp::host::{FileSystemHost, VolumeParams};
    use winfsp::{FspError, U16CStr};

    const DIRECTORY: u32 = 0x10;
    const ARCHIVE: u32 = 0x20;
    const TEMPORARY: u32 = 0x100;
    const FILE_DIRECTORY_FILE: u32 = 0x1;
    const FILE_DELETE_ON_CLOSE: u32 = 0x1000;
    const INVALID_ATTRIBUTES: u32 = u32::MAX;
    const CLUSTER: u64 = 4096;

    unsafe extern "C" {
        /// 作成と改名の要求でだけ、要求元のプロセス番号を返す（それ以外は0）
        fn FspFileSystemOperationProcessIdF() -> u32;
    }

    type Result<T> = winfsp::Result<T>;

    fn err<T>(status: NTSTATUS) -> Result<T> {
        Err(FspError::from(status))
    }

    struct Options {
        mount: String,
        log: PathBuf,
        seed: PathBuf,
        temporary: bool,
        network: bool,
        deny_recycle: bool,
        strict: bool,
        remove_tree: bool,
        fsname: String,
        timeout: u32,
    }

    fn options() -> Options {
        let mut args = std::env::args().skip(1);
        let usage = "probe <マウント先> <記録の出力先> <種のフォルダ> [--temporary] [--network] \
                     [--deny-recycle] [--strict] [--remove-tree] [--fsname <名前>] [--timeout <ミリ秒>]";
        let mut next = || args.next().unwrap_or_else(|| panic!("{usage}"));
        let mut o = Options {
            mount: next(),
            log: next().into(),
            seed: next().into(),
            temporary: false,
            network: false,
            deny_recycle: false,
            strict: false,
            remove_tree: false,
            fsname: "NTFS".into(),
            timeout: 1000,
        };
        let rest: Vec<String> = std::env::args().skip(4).collect();
        let mut rest = rest.into_iter();
        while let Some(a) = rest.next() {
            match a.as_str() {
                "--temporary" => o.temporary = true,
                "--network" => o.network = true,
                "--deny-recycle" => o.deny_recycle = true,
                "--strict" => o.strict = true,
                "--remove-tree" => o.remove_tree = true,
                "--fsname" => o.fsname = rest.next().expect(usage),
                "--timeout" => o.timeout = rest.next().expect(usage).parse().expect(usage),
                _ => panic!("{usage}"),
            }
        }
        o
    }

    fn now() -> u64 {
        let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        (d.as_nanos() / 100) as u64 + 116_444_736_000_000_000
    }

    struct Node {
        /// 大文字小文字を保った、ルートからのパス（`\タグあり\風景\a.png`）
        path: String,
        dir: bool,
        data: Vec<u8>,
        attributes: u32,
        created: u64,
        accessed: u64,
        written: u64,
        changed: u64,
    }

    #[derive(Default)]
    struct Tree {
        nodes: HashMap<u64, Node>,
        /// 小文字にしたパス → 番号
        by_path: HashMap<String, u64>,
        next: u64,
    }

    fn key(path: &str) -> String {
        path.to_lowercase()
    }

    fn parent(path: &str) -> Option<&str> {
        if path == "\\" {
            return None;
        }
        let i = path.rfind('\\').unwrap();
        Some(if i == 0 { "\\" } else { &path[..i] })
    }

    fn name(path: &str) -> &str {
        &path[path.rfind('\\').unwrap() + 1..]
    }

    /// 画像の名前か、受け入れる一時ファイルの名前か（指示書5章）
    fn acceptable(name: &str) -> bool {
        let n = name.to_lowercase();
        let images = [".png", ".jpg", ".jpeg", ".jxl"];
        n.starts_with('.') || images.iter().any(|e| n.contains(e))
    }

    fn join(dir: &str, name: &str) -> String {
        if dir == "\\" {
            format!("\\{name}")
        } else {
            format!("{dir}\\{name}")
        }
    }

    impl Tree {
        fn add(&mut self, path: String, dir: bool, data: Vec<u8>, attributes: u32) -> u64 {
            self.next += 1;
            let t = now();
            self.by_path.insert(key(&path), self.next);
            self.nodes.insert(
                self.next,
                Node {
                    path,
                    dir,
                    data,
                    attributes: if dir { DIRECTORY } else { attributes | ARCHIVE },
                    created: t,
                    accessed: t,
                    written: t,
                    changed: t,
                },
            );
            self.next
        }

        fn find(&self, path: &str) -> Option<u64> {
            self.by_path.get(&key(path)).copied()
        }

        fn children(&self, dir: &str) -> Vec<u64> {
            let mut v: Vec<u64> = (self.nodes.iter())
                .filter(|(_, n)| parent(&n.path).is_some_and(|p| key(p) == key(dir)))
                .map(|(id, _)| *id)
                .collect();
            v.sort_by_key(|id| key(name(&self.nodes[id].path)));
            v
        }

        fn remove(&mut self, id: u64) {
            if let Some(n) = self.nodes.remove(&id) {
                self.by_path.remove(&key(&n.path));
            }
        }

        /// 子孫も含めてパスを付け替える
        fn rename(&mut self, id: u64, to: &str) {
            let from = self.nodes[&id].path.clone();
            let prefix = key(&format!("{from}\\"));
            let moved: Vec<u64> = (self.nodes.iter())
                .filter(|(i, n)| **i == id || key(&n.path).starts_with(&prefix))
                .map(|(i, _)| *i)
                .collect();
            for i in moved {
                let n = self.nodes.get_mut(&i).unwrap();
                self.by_path.remove(&key(&n.path));
                n.path = format!("{to}{}", &n.path[from.len()..]);
                n.changed = now();
                self.by_path.insert(key(&n.path), i);
            }
        }
    }

    struct Handle {
        serial: u64,
        node: u64,
        delete: AtomicBool,
        dir: DirBuffer,
    }

    struct Probe {
        tree: Mutex<Tree>,
        log: Mutex<File>,
        start: Instant,
        security: Vec<u8>,
        handles: AtomicU64,
        names: Mutex<HashMap<u32, String>>,
        o: Options,
    }

    fn status<T>(r: &Result<T>) -> String {
        match r {
            Ok(_) => "OK".into(),
            Err(e) => format!("{:#010x}", e.to_ntstatus() as u32),
        }
    }

    fn wide(s: &U16CStr) -> String {
        s.to_string_lossy()
    }

    impl Probe {
        fn log(&self, line: std::fmt::Arguments) {
            let t = self.start.elapsed().as_secs_f64();
            let mut f = self.log.lock().unwrap();
            let _ = writeln!(f, "{t:10.3} {line}");
        }

        /// 要求元のプロセス（作成と改名でだけ分かる）
        fn caller(&self) -> String {
            let pid = unsafe { FspFileSystemOperationProcessIdF() };
            if pid == 0 {
                return "?".into();
            }
            let mut names = self.names.lock().unwrap();
            let name = names.entry(pid).or_insert_with(|| unsafe {
                let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                    return "?".into();
                };
                let mut buf = [0u16; 512];
                let mut len = buf.len() as u32;
                let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut len);
                let _ = CloseHandle(h);
                if ok.is_err() {
                    return "?".into();
                }
                let full = String::from_utf16_lossy(&buf[..len as usize]);
                Path::new(&full).file_name().unwrap().to_string_lossy().into_owned()
            });
            format!("{pid}:{name}")
        }

        /// 作成の要求に付いている、元の DesiredAccess・ShareAccess・作成方法
        fn create_request(&self) -> String {
            unsafe {
                self.with_operation_request(|r| {
                    let c = r.Req.Create;
                    format!(
                        "disp={} opts={:#x} want={:#x} share={:#x} attr={:#x}",
                        disposition(c.CreateOptions >> 24),
                        c.CreateOptions & 0xFF_FFFF,
                        c.DesiredAccess,
                        c.ShareAccess,
                        c.FileAttributes
                    )
                })
            }
            .unwrap_or_default()
        }

        fn attributes(&self, n: &Node) -> u32 {
            let tagged = key(&n.path).starts_with(&key("\\タグあり\\"));
            if self.o.temporary && tagged && !n.dir && n.path.matches('\\').count() >= 3 {
                n.attributes | TEMPORARY
            } else {
                n.attributes
            }
        }

        fn fill(&self, id: u64, n: &Node, info: &mut FileInfo) {
            info.file_attributes = self.attributes(n);
            info.reparse_tag = 0;
            info.file_size = n.data.len() as u64;
            info.allocation_size = (info.file_size).div_ceil(CLUSTER) * CLUSTER;
            info.creation_time = n.created;
            info.last_access_time = n.accessed;
            info.last_write_time = n.written;
            info.change_time = n.changed;
            info.index_number = id;
            info.hard_links = 0;
            info.ea_size = 0;
        }

        fn handle(&self, node: u64) -> Handle {
            Handle {
                serial: self.handles.fetch_add(1, Ordering::Relaxed) + 1,
                node,
                delete: AtomicBool::new(false),
                dir: DirBuffer::new(),
            }
        }

        fn with<T>(&self, h: &Handle, f: impl FnOnce(&mut Tree, &mut Node) -> Result<T>) -> Result<T> {
            let mut tree = self.tree.lock().unwrap();
            let Some(mut n) = tree.nodes.remove(&h.node) else {
                return err(STATUS_OBJECT_NAME_NOT_FOUND);
            };
            let r = f(&mut tree, &mut n);
            tree.nodes.insert(h.node, n);
            r
        }

        fn path_of(&self, h: &Handle) -> String {
            let tree = self.tree.lock().unwrap();
            tree.nodes
                .get(&h.node)
                .map(|n| n.path.clone())
                .unwrap_or_else(|| "(消えた)".into())
        }

        fn is_recycle(&self, path: &str) -> bool {
            self.o.deny_recycle && key(path).starts_with("\\$recycle.bin")
        }
    }

    fn disposition(d: u32) -> &'static str {
        match d {
            0 => "SUPERSEDE",
            1 => "OPEN",
            2 => "CREATE",
            3 => "OPEN_IF",
            4 => "OVERWRITE",
            5 => "OVERWRITE_IF",
            _ => "?",
        }
    }

    fn cleanup_flags(f: u32) -> String {
        let mut v = vec![];
        for (bit, name) in [
            (0x01, "Delete"),
            (0x02, "AllocationSize"),
            (0x10, "ArchiveBit"),
            (0x20, "AccessTime"),
            (0x40, "WriteTime"),
            (0x80, "ChangeTime"),
        ] {
            if f & bit != 0 {
                v.push(name);
            }
        }
        format!("[{}]", v.join(","))
    }

    impl FileSystemContext for Probe {
        type FileContext = Handle;

        fn get_security_by_name(
            &self,
            file_name: &U16CStr,
            security_descriptor: Option<&mut [c_void]>,
            _resolver: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
        ) -> Result<FileSecurity> {
            let path = wide(file_name);
            let tree = self.tree.lock().unwrap();
            let Some(id) = tree.find(&path) else {
                return err(STATUS_OBJECT_NAME_NOT_FOUND);
            };
            if let Some(buf) = security_descriptor {
                let len = buf.len().min(self.security.len());
                unsafe { std::ptr::copy_nonoverlapping(self.security.as_ptr(), buf.as_mut_ptr().cast(), len) };
            }
            Ok(FileSecurity {
                reparse: false,
                sz_security_descriptor: self.security.len() as u64,
                attributes: self.attributes(&tree.nodes[&id]),
            })
        }

        fn open(
            &self,
            file_name: &U16CStr,
            create_options: u32,
            granted_access: u32,
            file_info: &mut OpenFileInfo,
        ) -> Result<Handle> {
            let path = wide(file_name);
            let (caller, req) = (self.caller(), self.create_request());
            let r = (|| {
                let tree = self.tree.lock().unwrap();
                let Some(id) = tree.find(&path) else {
                    return err(STATUS_OBJECT_NAME_NOT_FOUND);
                };
                let n = &tree.nodes[&id];
                if create_options & FILE_DIRECTORY_FILE != 0 && !n.dir {
                    return err(STATUS_NOT_A_DIRECTORY);
                }
                self.fill(id, n, file_info.as_mut());
                Ok(self.handle(id))
            })();
            let doc = if create_options & FILE_DELETE_ON_CLOSE != 0 {
                " DELETE_ON_CLOSE"
            } else {
                ""
            };
            let h = r.as_ref().map(|h| h.serial).unwrap_or(0);
            self.log(format_args!(
                "{caller} open h{h} \"{path}\" granted={granted_access:#x} {req}{doc} -> {}",
                status(&r)
            ));
            r
        }

        fn close(&self, context: Handle) {
            self.log(format_args!("close h{}", context.serial));
        }

        fn create(
            &self,
            file_name: &U16CStr,
            create_options: u32,
            granted_access: u32,
            file_attributes: u32,
            _security_descriptor: Option<&[c_void]>,
            allocation_size: u64,
            _extra_buffer: Option<&[u8]>,
            _extra_buffer_is_reparse_point: bool,
            file_info: &mut OpenFileInfo,
        ) -> Result<Handle> {
            let path = wide(file_name);
            let (caller, req) = (self.caller(), self.create_request());
            let dir = create_options & FILE_DIRECTORY_FILE != 0;
            let r = (|| {
                if self.is_recycle(&path) {
                    return err(STATUS_ACCESS_DENIED);
                }
                if self.o.strict && !dir && !acceptable(name(&path)) {
                    return err(STATUS_ACCESS_DENIED);
                }
                let mut tree = self.tree.lock().unwrap();
                if tree.find(&path).is_some() {
                    return err(STATUS_OBJECT_NAME_COLLISION);
                }
                match parent(&path).and_then(|p| tree.find(p)) {
                    Some(p) if tree.nodes[&p].dir => {}
                    _ => return err(STATUS_OBJECT_PATH_NOT_FOUND),
                }
                let id = tree.add(path.clone(), dir, vec![], file_attributes);
                self.fill(id, &tree.nodes[&id], file_info.as_mut());
                Ok(self.handle(id))
            })();
            let h = r.as_ref().map(|h| h.serial).unwrap_or(0);
            self.log(format_args!(
                "{caller} create h{h} \"{path}\" dir={dir} granted={granted_access:#x} alloc={allocation_size} {req} -> {}",
                status(&r)
            ));
            r
        }

        fn cleanup(&self, context: &Handle, file_name: Option<&U16CStr>, flags: u32) {
            let path = self.path_of(context);
            let delete = flags & 0x01 != 0;
            let mut tree = self.tree.lock().unwrap();
            if let Some(n) = tree.nodes.get_mut(&context.node) {
                let t = now();
                if flags & 0x10 != 0 {
                    n.attributes |= ARCHIVE;
                }
                if flags & 0x20 != 0 {
                    n.accessed = t;
                }
                if flags & 0x40 != 0 {
                    n.written = t;
                }
                if flags & 0x80 != 0 {
                    n.changed = t;
                }
            }
            if delete {
                // --remove-tree のときだけ、子孫が残っていることがある
                let below = key(&format!("{path}\\"));
                let children: Vec<u64> = (tree.nodes.iter())
                    .filter(|(_, n)| key(&n.path).starts_with(&below))
                    .map(|(i, _)| *i)
                    .collect();
                for c in children {
                    tree.remove(c);
                }
                tree.remove(context.node);
            }
            drop(tree);
            let named = file_name.map(wide).unwrap_or_default();
            self.log(format_args!(
                "cleanup h{} \"{path}\" name=\"{named}\" flags={}{}",
                context.serial,
                cleanup_flags(flags),
                if delete { " => 削除した" } else { "" }
            ));
        }

        fn flush(&self, context: Option<&Handle>, file_info: &mut FileInfo) -> Result<()> {
            let Some(h) = context else {
                self.log(format_args!("flush (ボリューム)"));
                return Ok(());
            };
            let r = self.with(h, |_, n| {
                self.fill(h.node, n, file_info);
                Ok(())
            });
            self.log(format_args!("flush h{} -> {}", h.serial, status(&r)));
            r
        }

        fn get_file_info(&self, context: &Handle, file_info: &mut FileInfo) -> Result<()> {
            // 多いので記録しない
            self.with(context, |_, n| {
                self.fill(context.node, n, file_info);
                Ok(())
            })
        }

        fn get_security(&self, _context: &Handle, security_descriptor: Option<&mut [c_void]>) -> Result<u64> {
            if let Some(buf) = security_descriptor {
                let len = buf.len().min(self.security.len());
                unsafe { std::ptr::copy_nonoverlapping(self.security.as_ptr(), buf.as_mut_ptr().cast(), len) };
            }
            Ok(self.security.len() as u64)
        }

        fn set_security(
            &self,
            context: &Handle,
            security_information: u32,
            _modification_descriptor: ModificationDescriptor,
        ) -> Result<()> {
            self.log(format_args!(
                "set_security h{} info={security_information:#x} (無視)",
                context.serial
            ));
            Ok(())
        }

        fn overwrite(
            &self,
            context: &Handle,
            file_attributes: u32,
            replace_file_attributes: bool,
            allocation_size: u64,
            _extra_buffer: Option<&[u8]>,
            file_info: &mut FileInfo,
        ) -> Result<()> {
            let r = self.with(context, |_, n| {
                n.data.clear();
                n.attributes = if replace_file_attributes {
                    file_attributes | ARCHIVE
                } else {
                    n.attributes | file_attributes | ARCHIVE
                };
                n.written = now();
                self.fill(context.node, n, file_info);
                Ok(())
            });
            self.log(format_args!(
                "overwrite h{} \"{}\" attr={file_attributes:#x} replace={replace_file_attributes} alloc={allocation_size} -> {}",
                context.serial,
                self.path_of(context),
                status(&r)
            ));
            r
        }

        fn read_directory(
            &self,
            context: &Handle,
            pattern: Option<&U16CStr>,
            marker: DirMarker,
            buffer: &mut [u8],
        ) -> Result<u32> {
            let first = marker.is_none();
            if first {
                let tree = self.tree.lock().unwrap();
                let Some(n) = tree.nodes.get(&context.node) else {
                    return err(STATUS_OBJECT_NAME_NOT_FOUND);
                };
                if !n.dir {
                    return err(STATUS_NOT_A_DIRECTORY);
                }
                let lock = context.dir.acquire(true, None)?;
                let mut entry: DirInfo = DirInfo::new();
                if n.path != "\\" {
                    for dot in [".", ".."] {
                        entry.reset();
                        self.fill(context.node, n, entry.file_info_mut());
                        entry.set_name(dot)?;
                        lock.write(&mut entry)?;
                    }
                }
                let children = tree.children(&n.path);
                for id in &children {
                    let c = &tree.nodes[id];
                    entry.reset();
                    self.fill(*id, c, entry.file_info_mut());
                    entry.set_name(name(&c.path))?;
                    lock.write(&mut entry)?;
                }
                drop(lock);
                self.log(format_args!(
                    "read_directory h{} \"{}\" pattern={:?} -> {}件",
                    context.serial,
                    n.path,
                    pattern.map(wide),
                    children.len()
                ));
            }
            Ok(context.dir.read(marker, buffer))
        }

        fn rename(
            &self,
            context: &Handle,
            file_name: &U16CStr,
            new_file_name: &U16CStr,
            replace_if_exists: bool,
        ) -> Result<()> {
            let (from, to) = (wide(file_name), wide(new_file_name));
            let caller = self.caller();
            let r = (|| {
                if self.is_recycle(&to) {
                    return err(STATUS_ACCESS_DENIED);
                }
                let mut tree = self.tree.lock().unwrap();
                match parent(&to).and_then(|p| tree.find(p)) {
                    Some(p) if tree.nodes[&p].dir => {}
                    _ => return err(STATUS_OBJECT_PATH_NOT_FOUND),
                }
                if let Some(other) = tree.find(&to).filter(|o| *o != context.node) {
                    if !replace_if_exists {
                        return err(STATUS_OBJECT_NAME_COLLISION);
                    }
                    if tree.nodes[&other].dir {
                        return err(STATUS_ACCESS_DENIED);
                    }
                    tree.remove(other);
                }
                tree.rename(context.node, &to);
                Ok(())
            })();
            self.log(format_args!(
                "{caller} rename h{} \"{from}\" -> \"{to}\" replace={replace_if_exists} -> {}",
                context.serial,
                status(&r)
            ));
            r
        }

        fn set_basic_info(
            &self,
            context: &Handle,
            file_attributes: u32,
            creation_time: u64,
            last_access_time: u64,
            last_write_time: u64,
            last_change_time: u64,
            file_info: &mut FileInfo,
        ) -> Result<()> {
            let r = self.with(context, |_, n| {
                if file_attributes != INVALID_ATTRIBUTES {
                    n.attributes = (file_attributes & !TEMPORARY) | if n.dir { DIRECTORY } else { 0 };
                }
                for (v, slot) in [
                    (creation_time, &mut n.created),
                    (last_access_time, &mut n.accessed),
                    (last_write_time, &mut n.written),
                    (last_change_time, &mut n.changed),
                ] {
                    if v != 0 {
                        *slot = v;
                    }
                }
                self.fill(context.node, n, file_info);
                Ok(())
            });
            let attr = if file_attributes == INVALID_ATTRIBUTES {
                "-".into()
            } else {
                format!("{file_attributes:#x}")
            };
            let set = |v: u64| if v == 0 { "-" } else { "設定" };
            self.log(format_args!(
                "set_basic_info h{} \"{}\" attr={attr} 作成={} 参照={} 更新={} 変更={} -> {}",
                context.serial,
                self.path_of(context),
                set(creation_time),
                set(last_access_time),
                set(last_write_time),
                set(last_change_time),
                status(&r)
            ));
            r
        }

        fn set_delete(&self, context: &Handle, file_name: &U16CStr, delete_file: bool) -> Result<()> {
            let r = self.with(context, |tree, n| {
                if delete_file && n.dir && !self.o.remove_tree && !tree.children(&n.path).is_empty() {
                    return err(STATUS_DIRECTORY_NOT_EMPTY);
                }
                context.delete.store(delete_file, Ordering::Relaxed);
                Ok(())
            });
            self.log(format_args!(
                "set_delete h{} \"{}\" delete={delete_file} -> {}",
                context.serial,
                wide(file_name),
                status(&r)
            ));
            r
        }

        fn set_file_size(
            &self,
            context: &Handle,
            new_size: u64,
            set_allocation_size: bool,
            file_info: &mut FileInfo,
        ) -> Result<()> {
            let r = self.with(context, |_, n| {
                if n.dir {
                    return err(STATUS_FILE_IS_A_DIRECTORY);
                }
                let size = new_size as usize;
                if !set_allocation_size {
                    n.data.resize(size, 0);
                } else if size < n.data.len() {
                    n.data.truncate(size);
                }
                self.fill(context.node, n, file_info);
                Ok(())
            });
            self.log(format_args!(
                "set_file_size h{} size={new_size} allocation={set_allocation_size} -> {}",
                context.serial,
                status(&r)
            ));
            r
        }

        fn read(&self, context: &Handle, buffer: &mut [u8], offset: u64) -> Result<u32> {
            let r = self.with(context, |_, n| {
                let offset = offset as usize;
                if offset >= n.data.len() {
                    return err(STATUS_END_OF_FILE);
                }
                let len = buffer.len().min(n.data.len() - offset);
                buffer[..len].copy_from_slice(&n.data[offset..offset + len]);
                Ok(len as u32)
            });
            let got = r.as_ref().map(|n| *n).unwrap_or(0);
            self.log(format_args!(
                "read h{} off={offset} len={} -> {} {got}",
                context.serial,
                buffer.len(),
                status(&r)
            ));
            r
        }

        fn write(
            &self,
            context: &Handle,
            buffer: &[u8],
            offset: u64,
            write_to_eof: bool,
            constrained_io: bool,
            file_info: &mut FileInfo,
        ) -> Result<u32> {
            let r = self.with(context, |_, n| {
                let mut offset = offset as usize;
                if write_to_eof {
                    offset = n.data.len();
                }
                let mut len = buffer.len();
                if constrained_io {
                    if offset >= n.data.len() {
                        self.fill(context.node, n, file_info);
                        return Ok(0);
                    }
                    len = len.min(n.data.len() - offset);
                }
                if n.data.len() < offset + len {
                    n.data.resize(offset + len, 0);
                }
                n.data[offset..offset + len].copy_from_slice(&buffer[..len]);
                n.written = now();
                self.fill(context.node, n, file_info);
                Ok(len as u32)
            });
            self.log(format_args!(
                "write h{} off={offset} len={} eof={write_to_eof} constrained={constrained_io} -> {}",
                context.serial,
                buffer.len(),
                status(&r)
            ));
            r
        }

        fn get_volume_info(&self, out_volume_info: &mut VolumeInfo) -> Result<()> {
            out_volume_info.total_size = 1 << 40;
            out_volume_info.free_size = 1 << 39;
            out_volume_info.set_volume_label("RustTagFS-probe");
            Ok(())
        }
    }

    fn seed(tree: &mut Tree, dir: &Path, at: &str) {
        let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = join(at, &name);
            if e.file_type().unwrap().is_dir() {
                tree.add(path.clone(), true, vec![], 0);
                seed(tree, &e.path(), &path);
            } else {
                tree.add(path, false, std::fs::read(e.path()).unwrap(), 0);
            }
        }
    }

    fn security() -> Vec<u8> {
        // 所有者は Administrators、全員に全権限
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                w!("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;WD)"),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .unwrap();
            let len = GetSecurityDescriptorLength(sd) as usize;
            let v = std::slice::from_raw_parts(sd.0.cast::<u8>(), len).to_vec();
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            v
        }
    }

    pub fn main() {
        let o = options();
        winfsp::winfsp_init().expect("WinFsp を読み込めない");
        let mut tree = Tree::default();
        tree.add("\\".into(), true, vec![], 0);
        seed(&mut tree, &o.seed, "\\");

        let mut params = VolumeParams::new();
        params
            .sector_size(512)
            .sectors_per_allocation_unit((CLUSTER / 512) as u16)
            .max_component_length(255)
            .volume_creation_time(now())
            .volume_serial_number(0x5241_4753)
            .file_info_timeout(o.timeout)
            .case_sensitive_search(false)
            .case_preserved_names(true)
            .unicode_on_disk(true)
            .persistent_acls(true)
            .post_cleanup_when_modified_only(false)
            .filesystem_name(&o.fsname);
        if o.network {
            params.prefix("\\rusttagfs\\probe");
        }
        let probe = Probe {
            tree: Mutex::new(tree),
            // 台本も区切りを書き足すので、追記で開く
            log: Mutex::new(File::options().create(true).append(true).open(&o.log).unwrap()),
            start: Instant::now(),
            security: security(),
            handles: AtomicU64::new(0),
            names: Mutex::new(HashMap::new()),
            o,
        };
        let mount = probe.o.mount.clone();
        probe.log(format_args!(
            "開始 mount={mount} temporary={} network={} deny_recycle={} fsname={} timeout={}",
            probe.o.temporary, probe.o.network, probe.o.deny_recycle, probe.o.fsname, probe.o.timeout
        ));
        let mut host: FileSystemHost<Probe> = FileSystemHost::new(params, probe).expect("作成に失敗");
        host.mount(&mount).expect("マウントに失敗");
        host.start().expect("開始に失敗");
        println!("{mount} にマウントした。Enter で終了する");
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        if line.is_empty() {
            // 標準入力がない（裏で動かしている）ときは、止められるまで待つ
            loop {
                std::thread::park();
            }
        }
        host.stop();
        host.unmount();
    }
}
