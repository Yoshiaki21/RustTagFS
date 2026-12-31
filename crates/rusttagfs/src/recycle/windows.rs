//! Windows のごみ箱。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use windows::Win32::Foundation::E_ABORT;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::UI::Shell::{
    FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation,
    IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::core::{HRESULT, HSTRING, PCWSTR, Ref, Result, implement};

/// これより長いパスは、ごみ箱に入らずに失敗したり、完全に消されたりする
const MAX_PATH: usize = 260;

/// ごみ箱へ移し、移した先を返す。`path` は正規化したパス。
pub fn recycle(path: &Path) -> io::Result<PathBuf> {
    let text = path.to_string_lossy();
    // シェルは `\\?\` の付いたパスを受け付けない
    let short = match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned(),
    };
    if short.encode_utf16().count() >= MAX_PATH {
        return Err(io::Error::other("パスが長すぎます"));
    }
    // 末尾が空白や「.」のフォルダなどは、外すと別の場所を指すことがある
    if Path::new(&short).canonicalize()? != path.canonicalize()? {
        return Err(io::Error::other("ごみ箱で扱えない名前です"));
    }
    // 呼び出し元のスレッドの COM の状態を変えないように、別のスレッドで行う
    std::thread::spawn(move || run(&short))
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("ごみ箱の処理が異常終了しました")))
}

fn run(path: &str) -> io::Result<PathBuf> {
    // SAFETY: 成功したときだけ、同じスレッドで CoUninitialize と対にする
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.ok()?;
    let result = delete(path);
    // SAFETY: 上と対になる。COM のものは、delete の中ですべて破棄されている
    unsafe { CoUninitialize() };
    result
}

fn delete(path: &str) -> io::Result<PathBuf> {
    let moved = Arc::new(Mutex::new(None));
    let sink: IFileOperationProgressSink = Sink(moved.clone()).into();
    // SAFETY: COM を初期化したスレッドで、有効な値だけを渡している
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        op.SetOperationFlags(
            FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOFX_EARLYFAILURE | FOFX_RECYCLEONDELETE,
        )?;
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
        op.DeleteItem(&item, &sink)?;
        op.PerformOperations()?;
        if op.GetAnyOperationsAborted()?.as_bool() {
            return Err(io::Error::other("ごみ箱に入れられません"));
        }
    }
    let moved = moved.lock().unwrap_or_else(PoisonError::into_inner).take();
    moved.ok_or_else(|| io::Error::other("ごみ箱に入りませんでした"))
}

/// 完全に消されそうなら止め、移した先を受け取る。
#[implement(IFileOperationProgressSink)]
struct Sink(Arc<Mutex<Option<PathBuf>>>);

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> Result<()> {
        // 大きすぎるなどでごみ箱に入らないものには、この印がない
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            return Err(E_ABORT.into());
        }
        Ok(())
    }

    fn PostDeleteItem(&self, _: u32, _: Ref<IShellItem>, result: HRESULT, new: Ref<IShellItem>) -> Result<()> {
        // 完全に消されたときは、移した先がない
        if result.is_ok()
            && let Some(new) = new.as_ref()
        {
            // SAFETY: 受け取った文字列は、読んだ後に1回だけ解放する
            let path = unsafe {
                let text = new.GetDisplayName(SIGDN_FILESYSPATH)?;
                let path = text.to_string();
                CoTaskMemFree(Some(text.0 as *const _));
                path
            };
            let path = PathBuf::from(path.unwrap_or_default());
            *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(path);
        }
        Ok(())
    }

    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn ごみ箱へ移す() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("ごみ箱の確認.png");
        fs::write(&path, "x").unwrap();
        let to = recycle(&path).unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read(&to).unwrap(), b"x");
        // 利用者のごみ箱に残さない。情報は、名前の先頭が `$R` の代わりに `$I` のファイルにある
        let name = to.file_name().unwrap().to_string_lossy().replacen("$R", "$I", 1);
        fs::remove_file(&to).unwrap();
        let _ = fs::remove_file(to.with_file_name(name));
    }

    #[test]
    fn 長いパスは消さずに断る() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir
            .path()
            .canonicalize()
            .unwrap()
            .join(vec!["長い名前のフォルダ"; 30].join("\\"));
        fs::create_dir_all(&deep).unwrap();
        let path = deep.join("a.png");
        fs::write(&path, "x").unwrap();
        assert!(recycle(&path).is_err());
        assert!(path.exists());
    }
}
