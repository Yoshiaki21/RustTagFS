//! OS ごとに違う機能。

use std::io;
use std::path::Path;

/// 使える空き容量。`dir` はあるフォルダ。
#[cfg(not(windows))]
pub fn free_space(dir: &Path) -> io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let text = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    let mut out = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: text は NUL で終わり、out は statvfs 1つ分の書き込み先。成功したときだけ初期化済みとして読む
    let s = unsafe {
        if libc::statvfs(text.as_ptr(), out.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        out.assume_init()
    };
    Ok(s.f_bavail * s.f_frsize)
}

#[cfg(windows)]
pub fn free_space(dir: &Path) -> io::Result<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::HSTRING;
    let mut free = 0;
    // SAFETY: 渡す文字列と書き込み先は、呼び出しが終わるまで有効
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir), Some(&mut free), None, None) }?;
    Ok(free)
}

/// 使われているドライブ文字。`A:` が最下位のビット。
#[cfg(windows)]
pub fn drives() -> u32 {
    // SAFETY: 引数のない、値を返すだけの呼び出し
    unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() }
}

/// 既定のブラウザで開く。
#[cfg(not(windows))]
pub fn open_browser(url: &str) -> io::Result<()> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // 終わりを待たないと、終了したプロセスが残り続ける
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(windows)]
pub fn open_browser(url: &str) -> io::Result<()> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, w};
    // SAFETY: 渡す文字列は、呼び出しが終わるまで有効
    let result = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL) };
    // 32以下は失敗を表す
    match result.0 as usize {
        0..=32 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// 終了の合図を受け取るもの。1つのプロセスで1つだけ作る。
#[cfg(not(windows))]
pub struct Stop(signal_hook::iterator::Signals);

#[cfg(not(windows))]
impl Stop {
    pub fn new() -> io::Result<Self> {
        use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
        Ok(Self(signal_hook::iterator::Signals::new([SIGINT, SIGTERM, SIGHUP])?))
    }

    /// 合図が来るまで待つ。もう来ないなら偽。
    pub fn wait(&mut self) -> bool {
        self.0.forever().next().is_some()
    }
}

#[cfg(windows)]
pub struct Stop(std::sync::mpsc::Receiver<()>);

#[cfg(windows)]
static STOPS: std::sync::OnceLock<std::sync::mpsc::Sender<()>> = std::sync::OnceLock::new();

#[cfg(windows)]
impl Stop {
    pub fn new() -> io::Result<Self> {
        use windows::Win32::System::Console::SetConsoleCtrlHandler;
        let (send, receive) = std::sync::mpsc::channel();
        STOPS
            .set(send)
            .map_err(|_| io::Error::other("合図の受け取りは始まっています"))?;
        // SAFETY: handler は終了するまで有効な関数
        unsafe { SetConsoleCtrlHandler(Some(handler), true) }?;
        Ok(Self(receive))
    }

    /// 合図が来るまで待つ。もう来ないなら偽。
    pub fn wait(&mut self) -> bool {
        self.0.recv().is_ok()
    }
}

/// 終了の合図を送る。
#[cfg(windows)]
pub fn request_stop() {
    if let Some(s) = STOPS.get() {
        let _ = s.send(());
    }
}

/// Windows が、合図のたびに別のスレッドで呼ぶ。
#[cfg(windows)]
unsafe extern "system" fn handler(kind: u32) -> windows::core::BOOL {
    use windows::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};
    request_stop();
    if kind != CTRL_C_EVENT && kind != CTRL_BREAK_EVENT {
        // 画面を閉じるときは、戻るとすぐに終了させられる（ログオフなどは session.rs で受け取る）。
        // 後始末が済めばプロセスごと終わる。間に合わなければ Windows が止める
        loop {
            std::thread::park();
        }
    }
    true.into()
}
