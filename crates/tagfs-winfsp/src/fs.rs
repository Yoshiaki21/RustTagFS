//! WinFsp の呼び出しの受け口。

use std::ffi::c_void;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use tagfs_core::{Attr, Library, Node, OpError, OpenFile};
use tracing::error;
use windows::Win32::Foundation::{
    HLOCAL, LocalFree, NTSTATUS, STATUS_ACCESS_DENIED, STATUS_END_OF_FILE, STATUS_FILE_IS_A_DIRECTORY,
    STATUS_MEDIA_WRITE_PROTECTED, STATUS_NOT_A_DIRECTORY, STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_INVALID,
    STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND, STATUS_UNEXPECTED_IO_ERROR,
};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{GetSecurityDescriptorLength, PSECURITY_DESCRIPTOR};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::core::{HSTRING, w};
use winfsp::filesystem::{
    DirBuffer, DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, ModificationDescriptor, OpenFileInfo,
    VolumeInfo, WideNameInfo,
};
use winfsp::{FspError, U16CStr};

type Result<T> = winfsp::Result<T>;

pub(crate) const CLUSTER: u64 = 4096;
const DIRECTORY: u32 = 0x10;
const ARCHIVE: u32 = 0x20;
const FILE_READ_DATA: u32 = 1;
const FILE_DIRECTORY_FILE: u32 = 1;
/// 1601年から1970年まで（100ナノ秒単位）
const EPOCH: i64 = 116_444_736_000_000_000;

unsafe extern "C" {
    /// 作成・開く・改名の要求でだけ、要求元のプロセス番号を返す
    fn FspFileSystemOperationProcessIdF() -> u32;
}

pub(crate) struct TagFs {
    library: Arc<Library>,
    security: Vec<u8>,
    started: u64,
    failed: Box<dyn Fn() + Send + Sync>,
}

/// 開いたファイルかフォルダ。
pub(crate) struct Handle {
    node: Node,
    process: u32,
    /// 最初に読むときに開く。エクスプローラーは、中身を読まずに何百回も開くため
    file: Mutex<Option<Arc<OpenFile>>>,
    dir: DirBuffer,
}

fn err<T>(status: NTSTATUS) -> Result<T> {
    Err(status.into())
}

fn denied<T>() -> Result<T> {
    err(STATUS_MEDIA_WRITE_PROTECTED)
}

fn status(what: &str, e: OpError) -> FspError {
    if let OpError::Io(_) | OpError::Other(_) = e {
        error!("{what}に失敗しました: {e}");
    }
    match e {
        OpError::NotFound => STATUS_OBJECT_NAME_NOT_FOUND.into(),
        OpError::Exists => STATUS_OBJECT_NAME_COLLISION.into(),
        OpError::Denied => STATUS_ACCESS_DENIED.into(),
        OpError::NotFolder => STATUS_NOT_A_DIRECTORY.into(),
        OpError::BadTag(_) => STATUS_OBJECT_NAME_INVALID.into(),
        OpError::Io(e) => e.into(),
        OpError::Other(_) => STATUS_UNEXPECTED_IO_ERROR.into(),
    }
}

/// 1970年からのナノ秒を、Windows の時刻にする。
fn filetime(nanos: i64) -> u64 {
    (nanos.div_euclid(100) + EPOCH).max(0) as u64
}

fn time(t: SystemTime) -> u64 {
    let nanos = t.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    filetime(nanos as i64)
}

impl TagFs {
    pub fn new(library: Arc<Library>, failed: Box<dyn Fn() + Send + Sync>) -> io::Result<Self> {
        Ok(Self {
            library,
            security: security()?,
            started: time(SystemTime::now()),
            failed,
        })
    }

    pub fn started(&self) -> u64 {
        self.started
    }

    /// パス（`\タグあり\海` の形）をたどる。正しい大文字小文字に直したパスも返す。
    fn find(&self, path: &U16CStr) -> Result<(Node, String)> {
        let Ok(path) = path.to_string() else {
            return err(STATUS_OBJECT_NAME_NOT_FOUND);
        };
        let mut node = Node::Root;
        let mut real = String::new();
        let mut parts = path.split('\\').filter(|p| !p.is_empty()).peekable();
        while let Some(part) = parts.next() {
            node = match self.library.lookup(node, part) {
                Some(n) => n,
                None if parts.peek().is_some() => return err(STATUS_OBJECT_PATH_NOT_FOUND),
                None => return err(STATUS_OBJECT_NAME_NOT_FOUND),
            };
            real.push('\\');
            real.push_str(&self.name(node).unwrap_or_else(|| part.into()));
        }
        if real.is_empty() {
            real.push('\\');
        }
        Ok((node, real))
    }

    /// 一覧に出る名前。
    fn name(&self, node: Node) -> Option<Arc<str>> {
        let index = self.library.index();
        match node {
            Node::Folder(tagfs_core::FolderId::Tag(t)) => index.tag_name(t).cloned(),
            Node::Image(_, id) => index.image(id).map(|i| i.name.clone()),
            _ => None,
        }
    }

    fn fill(&self, node: Node, info: &mut FileInfo) -> Result<()> {
        let Some(attr) = self.library.attr(node) else {
            return err(STATUS_OBJECT_NAME_NOT_FOUND);
        };
        let (attributes, size, time) = match attr {
            Attr::Folder { changed } => (DIRECTORY, 0, changed.map_or(self.started, time)),
            Attr::Image { size, mtime } => (ARCHIVE, size, filetime(mtime)),
        };
        info.file_attributes = attributes;
        info.reparse_tag = 0;
        info.file_size = size;
        info.allocation_size = size.div_ceil(CLUSTER) * CLUSTER;
        info.creation_time = time;
        info.last_access_time = time;
        info.last_write_time = time;
        info.change_time = time;
        info.index_number = node.number().unwrap_or(0);
        info.hard_links = 0;
        info.ea_size = 0;
        Ok(())
    }

    fn copy_security(&self, to: Option<&mut [c_void]>) -> u64 {
        if let Some(to) = to {
            let len = to.len().min(self.security.len());
            // SAFETY: 長さは両方の範囲に収めてある。渡された領域は自分のものと重ならない
            unsafe { std::ptr::copy_nonoverlapping(self.security.as_ptr(), to.as_mut_ptr().cast(), len) };
        }
        self.security.len() as u64
    }

    /// 開いた元の画像。まだなら開く。
    fn file(&self, h: &Handle) -> Result<Arc<OpenFile>> {
        let mut slot = h.file.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(f) = &*slot {
            return Ok(f.clone());
        }
        let f = self
            .library
            .open_file(h.node, false, h.process)
            .map_err(|e| status("画像を開く処理", e))?;
        Ok(slot.insert(Arc::new(f)).clone())
    }
}

impl FileSystemContext for TagFs {
    type FileContext = Handle;

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        security_descriptor: Option<&mut [c_void]>,
        _resolver: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> Result<FileSecurity> {
        let (node, _) = self.find(file_name)?;
        let attributes = match node {
            Node::Image(..) | Node::Upload(_) => ARCHIVE,
            _ => DIRECTORY,
        };
        Ok(FileSecurity {
            reparse: false,
            sz_security_descriptor: self.copy_security(security_descriptor),
            attributes,
        })
    }

    fn open(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        granted_access: u32,
        file_info: &mut OpenFileInfo,
    ) -> Result<Handle> {
        let (node, real) = self.find(file_name)?;
        let is_file = matches!(node, Node::Image(..) | Node::Upload(_));
        if is_file && create_options & FILE_DIRECTORY_FILE != 0 {
            return err(STATUS_NOT_A_DIRECTORY);
        }
        let h = Handle {
            node,
            // SAFETY: 開く要求に応答している間だけ呼んでよい。今がその間である
            process: unsafe { FspFileSystemOperationProcessIdF() },
            file: Mutex::new(None),
            dir: DirBuffer::new(),
        };
        // 書き込み待ちの画像は、開くときに書き終えて大きさが変わる。答える大きさと中身を合わせるため、先に開く
        if is_file && granted_access & FILE_READ_DATA != 0 && self.library.is_volatile(node) {
            self.file(&h)?;
        }
        self.fill(node, file_info.as_mut())?;
        let real: Vec<u16> = real.encode_utf16().collect();
        file_info.set_normalized_name(&real, None);
        Ok(h)
    }

    fn close(&self, _context: Handle) {}

    fn get_file_info(&self, context: &Handle, file_info: &mut FileInfo) -> Result<()> {
        self.fill(context.node, file_info)
    }

    fn get_security(&self, _context: &Handle, security_descriptor: Option<&mut [c_void]>) -> Result<u64> {
        Ok(self.copy_security(security_descriptor))
    }

    fn read_directory(
        &self,
        context: &Handle,
        _pattern: Option<&U16CStr>,
        marker: DirMarker,
        buffer: &mut [u8],
    ) -> Result<u32> {
        if marker.is_none() {
            let Some(entries) = self.library.list(context.node) else {
                return err(STATUS_NOT_A_DIRECTORY);
            };
            let lock = context.dir.acquire(true, None)?;
            let mut out: DirInfo = DirInfo::new();
            if context.node != Node::Root {
                for (name, node) in [(".", context.node), ("..", context.node.parent())] {
                    out.reset();
                    self.fill(node, out.file_info_mut())?;
                    out.set_name(name)?;
                    lock.write(&mut out)?;
                }
            }
            for e in entries {
                out.reset();
                // 一覧を取った後に消えたものは飛ばす
                if self.fill(e.node, out.file_info_mut()).is_ok() {
                    out.set_name(&*e.name)?;
                    lock.write(&mut out)?;
                }
            }
        }
        Ok(context.dir.read(marker, buffer))
    }

    fn get_dir_info_by_name(&self, context: &Handle, file_name: &U16CStr, out: &mut DirInfo) -> Result<()> {
        let found = file_name
            .to_string()
            .ok()
            .and_then(|n| Some((self.library.lookup(context.node, &n)?, n)));
        let Some((node, name)) = found else {
            return err(STATUS_OBJECT_NAME_NOT_FOUND);
        };
        out.reset();
        self.fill(node, out.file_info_mut())?;
        out.set_name(&*self.name(node).unwrap_or_else(|| name.into()))?;
        Ok(())
    }

    fn read(&self, context: &Handle, buffer: &mut [u8], offset: u64) -> Result<u32> {
        if !matches!(context.node, Node::Image(..) | Node::Upload(_)) {
            return err(STATUS_FILE_IS_A_DIRECTORY);
        }
        let n = self.file(context)?.read_at(buffer, offset).inspect_err(|e| {
            error!("画像を読めません: {e}");
        })?;
        if n == 0 && !buffer.is_empty() {
            return err(STATUS_END_OF_FILE);
        }
        Ok(n as u32)
    }

    fn get_volume_info(&self, out: &mut VolumeInfo) -> Result<()> {
        // SAFETY: 渡す文字列と書き込み先は、呼び出しが終わるまで有効
        unsafe {
            GetDiskFreeSpaceExW(
                &HSTRING::from(self.library.root()),
                Some(&mut out.free_size),
                Some(&mut out.total_size),
                None,
            )
        }?;
        out.set_volume_label("RustTagFS");
        Ok(())
    }

    fn dispatcher_stopped(&self, normally: bool) {
        if !normally {
            (self.failed)();
        }
    }

    // 段階3では読み取り専用なので、変更は受け付けない

    fn flush(&self, context: Option<&Handle>, file_info: &mut FileInfo) -> Result<()> {
        context.map_or(Ok(()), |h| self.fill(h.node, file_info))
    }

    fn create(
        &self,
        _file_name: &U16CStr,
        _create_options: u32,
        _granted_access: u32,
        _file_attributes: u32,
        _security_descriptor: Option<&[c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        _file_info: &mut OpenFileInfo,
    ) -> Result<Handle> {
        denied()
    }

    fn overwrite(
        &self,
        _context: &Handle,
        _file_attributes: u32,
        _replace_file_attributes: bool,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _file_info: &mut FileInfo,
    ) -> Result<()> {
        denied()
    }

    fn write(
        &self,
        _context: &Handle,
        _buffer: &[u8],
        _offset: u64,
        _write_to_eof: bool,
        _constrained_io: bool,
        _file_info: &mut FileInfo,
    ) -> Result<u32> {
        denied()
    }

    fn rename(&self, _context: &Handle, _from: &U16CStr, _to: &U16CStr, _replace_if_exists: bool) -> Result<()> {
        denied()
    }

    fn set_delete(&self, _context: &Handle, _file_name: &U16CStr, _delete_file: bool) -> Result<()> {
        denied()
    }

    fn set_file_size(
        &self,
        _context: &Handle,
        _new_size: u64,
        _set_allocation_size: bool,
        _file_info: &mut FileInfo,
    ) -> Result<()> {
        denied()
    }

    fn set_basic_info(
        &self,
        _context: &Handle,
        _file_attributes: u32,
        _creation_time: u64,
        _last_access_time: u64,
        _last_write_time: u64,
        _last_change_time: u64,
        _file_info: &mut FileInfo,
    ) -> Result<()> {
        denied()
    }

    fn set_security(
        &self,
        _context: &Handle,
        _security_information: u32,
        _modification_descriptor: ModificationDescriptor,
    ) -> Result<()> {
        denied()
    }
}

/// 全員に全権限。できる操作は、ここではなく各関数で決める。
fn security() -> io::Result<Vec<u8>> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: 成功したときだけ、返された領域を長さの分だけ読み、写した後に1回だけ解放する
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;WD)"),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )?;
        let len = GetSecurityDescriptorLength(sd) as usize;
        let out = std::slice::from_raw_parts(sd.0.cast::<u8>(), len).to_vec();
        LocalFree(Some(HLOCAL(sd.0)));
        Ok(out)
    }
}
