//! WinFsp の呼び出しの受け口。

use std::ffi::c_void;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use tagfs_core::{Attr, FolderId, Library, Node, OpError, OpenFile, OpenMark};
use tracing::{debug, error};
use windows::Win32::Foundation::{
    HLOCAL, LocalFree, NTSTATUS, STATUS_ACCESS_DENIED, STATUS_END_OF_FILE, STATUS_FILE_IS_A_DIRECTORY,
    STATUS_NOT_A_DIRECTORY, STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_INVALID, STATUS_OBJECT_NAME_NOT_FOUND,
    STATUS_OBJECT_PATH_NOT_FOUND, STATUS_UNEXPECTED_IO_ERROR,
};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{GetSecurityDescriptorLength, PSECURITY_DESCRIPTOR};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::core::{HSTRING, w};
use winfsp::filesystem::{
    DirBuffer, DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, ModificationDescriptor, OpenFileInfo,
    VolumeInfo, WideNameInfo,
};
use winfsp::notify::{Notifier, NotifyingFileSystemContext};
use winfsp::{FspError, U16CStr, U16CString};

use crate::notify::Screen;

type Result<T> = winfsp::Result<T>;

pub(crate) const CLUSTER: u64 = 4096;
const DIRECTORY: u32 = 0x10;
const ARCHIVE: u32 = 0x20;
const FILE_READ_DATA: u32 = 1;
/// `FILE_WRITE_DATA` と `FILE_APPEND_DATA`
const WRITE: u32 = 6;
const FILE_DIRECTORY_FILE: u32 = 1;
const FILE_DELETE_ON_CLOSE: u32 = 0x1000;
/// `cleanup` に付く、消すという印
const CLEANUP_DELETE: u32 = 1;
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
    screen: Arc<Screen>,
    failed: Box<dyn Fn() + Send + Sync>,
}

/// 開いたファイルかフォルダ。
pub(crate) struct Handle {
    /// 移動すると変わる
    node: Mutex<Node>,
    process: u32,
    open: Mutex<Open>,
    dir: DirBuffer,
}

/// 開いた画像の状態。
#[derive(Default)]
struct Open {
    /// 答えた大きさと中身が食い違わないよう、読む前から書き換えを止めておく
    _mark: Option<OpenMark>,
    write: bool,
    /// 最初に読み書きするときに開く。エクスプローラーは、中身を読まずに何百回も開くため
    file: Option<Arc<OpenFile>>,
}

impl Handle {
    /// 開く要求に応答している間に呼ぶこと。
    fn new(node: Node) -> Self {
        Self {
            node: Mutex::new(node),
            // SAFETY: 引数のない、値を返すだけの呼び出し
            process: unsafe { FspFileSystemOperationProcessIdF() },
            open: Mutex::default(),
            dir: DirBuffer::new(),
        }
    }

    fn node(&self) -> Node {
        *lock(&self.node)
    }
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn is_file(node: Node) -> bool {
    matches!(node, Node::Image(..) | Node::Upload(_))
}

fn err<T>(status: NTSTATUS) -> Result<T> {
    Err(status.into())
}

/// 断るときは、必ずアクセス拒否にする。`タグあり` の削除をほかのエラーで断ると、エクスプローラーは
/// 中のタグフォルダを1つずつ消し始め、全画像のタグが外れる。
fn denied<T>() -> Result<T> {
    err(STATUS_ACCESS_DENIED)
}

fn status(what: &str, e: OpError) -> FspError {
    match &e {
        // 外部で消されたか移動された。監視が反映するまでの間に開かれただけなので、異常ではない
        OpError::Io(e) if e.kind() == io::ErrorKind::NotFound => debug!("{what}に失敗しました: {e}"),
        OpError::Io(_) | OpError::Other(_) => error!("{what}に失敗しました: {e}"),
        _ => {}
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
    pub fn new(library: Arc<Library>, screen: Arc<Screen>, failed: Box<dyn Fn() + Send + Sync>) -> io::Result<Self> {
        Ok(Self {
            library,
            security: security()?,
            started: time(SystemTime::now()),
            screen,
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

    /// 終了の途中なら、新しい操作を断る。
    fn accept(&self) -> Result<()> {
        match self.screen.is_stopped() {
            true => denied(),
            false => Ok(()),
        }
    }

    /// 作る・移動する先の、親フォルダとそのパス、名前。
    fn target(&self, path: &U16CStr) -> Result<(Node, String, String)> {
        let Ok(path) = path.to_string() else {
            return err(STATUS_OBJECT_NAME_INVALID);
        };
        let (parent, name) = path.rsplit_once('\\').unwrap_or(("", &path));
        match self.find(&U16CString::from_str_truncate(parent)) {
            Ok((node, real)) => Ok((node, real, name.to_owned())),
            Err(_) => err(STATUS_OBJECT_PATH_NOT_FOUND),
        }
    }

    /// 一覧に出る名前。
    fn name(&self, node: Node) -> Option<Arc<str>> {
        if let Node::Upload(_) = node {
            return self.library.upload_name(node).map(Into::into);
        }
        self.library.index().name(node)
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
        // エクスプローラーはサムネイルをこの番号で見分ける。同じ画像なら、どのフォルダでも同じものを使わせる。
        // 操作の対象は開いたときの場所で決めるので、番号が同じでも取り違えない
        let shared = match node {
            Node::Image(_, id) => Node::Image(FolderId::Untagged, id),
            n => n,
        };
        info.index_number = shared.number().unwrap_or(0);
        info.hard_links = 0;
        info.ea_size = 0;
        Ok(())
    }

    fn copy_security(&self, to: Option<&mut [c_void]>) -> u64 {
        let from = &self.security;
        if let Some(to) = to {
            let len = to.len().min(from.len());
            // SAFETY: 長さは両方の範囲に収めてある。渡された領域は自分のものと重ならない
            unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to.as_mut_ptr().cast(), len) };
        }
        from.len() as u64
    }

    /// 開いた元の画像。まだなら開く。
    fn file(&self, h: &Handle) -> Result<Arc<OpenFile>> {
        if !is_file(h.node()) {
            return err(STATUS_FILE_IS_A_DIRECTORY);
        }
        let mut open = lock(&h.open);
        if let Some(f) = &open.file {
            return Ok(f.clone());
        }
        if open.write {
            self.accept()?;
        }
        let f = self
            .library
            .open_file(h.node(), open.write, h.process)
            .map_err(|e| status("画像を開く処理", e))?;
        Ok(open.file.insert(Arc::new(f)).clone())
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
        let attributes = if is_file(node) { ARCHIVE } else { DIRECTORY };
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
        if is_file(node) && create_options & FILE_DIRECTORY_FILE != 0 {
            return err(STATUS_NOT_A_DIRECTORY);
        }
        // 閉じるときにはエラーを返せないので、消せないものはここで断る
        if create_options & FILE_DELETE_ON_CLOSE != 0 {
            self.accept()?;
            if !node.is_removable() {
                return denied();
            }
        }
        let h = Handle::new(node);
        if is_file(node) && granted_access & (FILE_READ_DATA | WRITE) != 0 {
            lock(&h.open).write = granted_access & WRITE != 0;
            let mark = self.library.mark_open(node);
            // 書き込み待ちの画像は、書き終えると大きさが変わる。答える大きさと中身を合わせるため、先に開く
            if mark.is_none() {
                self.file(&h)?;
            }
            lock(&h.open)._mark = mark;
        }
        self.fill(node, file_info.as_mut())?;
        let real: Vec<u16> = real.encode_utf16().collect();
        file_info.set_normalized_name(&real, None);
        Ok(h)
    }

    fn close(&self, _context: Handle) {}

    fn get_file_info(&self, context: &Handle, file_info: &mut FileInfo) -> Result<()> {
        self.fill(context.node(), file_info)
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
            let here = context.node();
            let Some(entries) = self.library.list(here) else {
                return err(STATUS_NOT_A_DIRECTORY);
            };
            self.screen.listed(here, &entries);
            let lock = context.dir.acquire(true, None)?;
            let mut out: DirInfo = DirInfo::new();
            if here != Node::Root {
                let parent = self.library.index().parent(here);
                for (name, node) in [(".", here), ("..", parent)] {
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
            .and_then(|n| Some((self.library.lookup(context.node(), &n)?, n)));
        let Some((node, name)) = found else {
            return err(STATUS_OBJECT_NAME_NOT_FOUND);
        };
        out.reset();
        self.fill(node, out.file_info_mut())?;
        out.set_name(&*self.name(node).unwrap_or_else(|| name.into()))?;
        Ok(())
    }

    fn read(&self, context: &Handle, buffer: &mut [u8], offset: u64) -> Result<u32> {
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

    /// 閉じるときにはエラーを返せないので、ここで返せるものは返す。
    fn flush(&self, context: Option<&Handle>, file_info: &mut FileInfo) -> Result<()> {
        let Some(h) = context else { return Ok(()) };
        let file = lock(&h.open).file.clone();
        if let Some(f) = file {
            f.flush()
                .and_then(|()| f.sync())
                .map_err(|e| status("書き込みの確認", e))?;
        }
        self.fill(h.node(), file_info)
    }

    fn rename(&self, context: &Handle, _from: &U16CStr, to: &U16CStr, replace_if_exists: bool) -> Result<()> {
        self.accept()?;
        let (parent, _, name) = self.target(to)?;
        // 元の名前は大文字で渡されるので、開いたときに覚えたもので特定する
        let mut node = lock(&context.node);
        match self.library.rename_node(*node, parent, &name, replace_if_exists) {
            Ok(()) => {
                if let (Node::Image(_, id), Node::Folder(f)) = (*node, parent) {
                    *node = Node::Image(f, id);
                }
                Ok(())
            }
            // 「置き換える」を選ばれても、別の画像は消さない。もう一度尋ねさせないよう、別のエラーにする
            Err(OpError::Exists) if replace_if_exists => denied(),
            Err(e) => Err(status("移動か改名", e)),
        }
    }

    fn set_delete(&self, context: &Handle, _file_name: &U16CStr, delete_file: bool) -> Result<()> {
        match delete_file && (self.screen.is_stopped() || !context.node().is_removable()) {
            true => denied(),
            false => Ok(()),
        }
    }

    /// 書き込んだものは、ここで検査して確定する。
    /// 消すのは、消すという印があるときだけ。移動や改名でも、消せる権限で開いて閉じるだけの呼び出しが来る。
    fn cleanup(&self, context: &Handle, _file_name: Option<&U16CStr>, flags: u32) {
        let open = std::mem::take(&mut *lock(&context.open));
        let delete = flags & CLEANUP_DELETE != 0;
        // 書きかけのまま消されるときは、確定する前に消す。画像を消すときは、
        // 自分が開いたままだと最新のタグを書けないので、先に閉じる
        let _until_removed = match delete && matches!(self.library.resolve(context.node()), Node::Upload(_)) {
            true => Some(open),
            false => {
                drop(open);
                None
            }
        };
        if !delete {
            return;
        }
        if let Err(e) = self.library.remove_node(context.node()) {
            error!("削除に失敗しました: {e}");
        }
    }

    fn set_basic_info(
        &self,
        context: &Handle,
        _file_attributes: u32,
        _creation_time: u64,
        _last_access_time: u64,
        last_write_time: u64,
        _last_change_time: u64,
        file_info: &mut FileInfo,
    ) -> Result<()> {
        let node = context.node();
        // 更新日時のほかは持っていないので、受け付けるだけにする
        if is_file(node) && last_write_time != 0 {
            self.fill(node, file_info)?;
            // 100ナノ秒より細かい違いで、日時が変わったとみなさない
            if file_info.last_write_time != last_write_time {
                let nanos = (last_write_time as i64).saturating_sub(EPOCH).saturating_mul(100);
                self.library
                    .set_time(node, nanos)
                    .map_err(|e| status("日時の変更", e))?;
            }
        }
        self.fill(node, file_info)
    }

    /// アクセス権は持っていないので、受け付けるだけにする。
    fn set_security(
        &self,
        _context: &Handle,
        _security_information: u32,
        _modification_descriptor: ModificationDescriptor,
    ) -> Result<()> {
        Ok(())
    }

    fn create(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        _granted_access: u32,
        _file_attributes: u32,
        _security_descriptor: Option<&[c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        file_info: &mut OpenFileInfo,
    ) -> Result<Handle> {
        let (parent, mut real, name) = self.target(file_name)?;
        // エクスプローラーは、あるフォルダも作ろうとする。衝突と答えれば先へ進む
        if self.library.lookup(parent, &name).is_some() {
            return err(STATUS_OBJECT_NAME_COLLISION);
        }
        self.accept()?;
        let mut h = Handle::new(Node::Root);
        let node = if create_options & FILE_DIRECTORY_FILE != 0 {
            self.library
                .create_folder(parent, &name)
                .map_err(|e| status("フォルダの作成", e))?
        } else {
            let made = match create_options & FILE_DELETE_ON_CLOSE != 0 {
                true => self.library.create_scratch(parent, &name, h.process),
                false => self.library.create_file(parent, &name, h.process),
            };
            let (node, file) = made.map_err(|e| status("ファイルの作成", e))?;
            h.open = Mutex::new(Open {
                write: true,
                file: Some(Arc::new(file)),
                ..Default::default()
            });
            node
        };
        h.node = Mutex::new(node);
        self.fill(node, file_info.as_mut())?;
        real.push('\\');
        real.push_str(&self.name(node).unwrap_or_default());
        file_info.set_normalized_name(&real.encode_utf16().collect::<Vec<_>>(), None);
        Ok(h)
    }

    /// 切り詰めて開かれた。元の画像には触らず、上書き保存として受け取り始める。
    fn overwrite(
        &self,
        context: &Handle,
        _file_attributes: u32,
        _replace_file_attributes: bool,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        file_info: &mut FileInfo,
    ) -> Result<()> {
        {
            // 書き込む権限を求めずに切り詰めることもできる
            let mut open = lock(&context.open);
            if !open.write {
                open.write = true;
                open.file = None;
            }
        }
        self.file(context)?.set_len(0).map_err(|e| status("上書き", e))?;
        self.fill(context.node(), file_info)
    }

    fn write(
        &self,
        context: &Handle,
        mut buffer: &[u8],
        mut offset: u64,
        write_to_eof: bool,
        constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> Result<u32> {
        let file = self.file(context)?;
        if write_to_eof || constrained_io {
            self.fill(context.node(), file_info)?;
            let size = file_info.file_size;
            if write_to_eof {
                offset = size;
            } else {
                // 大きさを変えてはいけない書き込み
                let room = size.saturating_sub(offset).min(buffer.len() as u64);
                buffer = &buffer[..room as usize];
            }
        }
        if !buffer.is_empty() {
            file.write_at(buffer, offset).map_err(|e| status("書き込み", e))?;
        }
        self.fill(context.node(), file_info)?;
        Ok(buffer.len() as u32)
    }

    fn set_file_size(
        &self,
        context: &Handle,
        new_size: u64,
        set_allocation_size: bool,
        file_info: &mut FileInfo,
    ) -> Result<()> {
        let file = self.file(context)?;
        self.fill(context.node(), file_info)?;
        let size = file_info.file_size;
        // 場所の確保だけなら、大きさは変わらない。確保した場所より大きいときだけ切り詰める
        let same = if set_allocation_size {
            new_size >= size
        } else {
            new_size == size
        };
        if !same {
            file.set_len(new_size).map_err(|e| status("大きさの変更", e))?;
        }
        self.fill(context.node(), file_info)
    }
}

impl NotifyingFileSystemContext<()> for TagFs {
    /// 一定の間隔で呼ばれる。知らせる先が分かった後は、ここで知らせる。
    fn should_notify(&self) -> Option<()> {
        if self.screen.is_waiting() {
            return Some(());
        }
        self.screen.send(&self.library);
        None
    }

    fn notify(&self, _: (), notifier: &Notifier) {
        self.screen.connect(notifier);
    }
}

/// 全員に全権限。どの場所で何ができるかは、ここではなく各関数で決める。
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
