//! Windows で、ほかのプロセスや Windows から終了を頼まれる仕組み。
//!
//! `mount` は、ドライブ文字ごとに「合図」（イベント）と「動いている印」（ミューテックス）を作る。
//! `unmount` は合図を送り、印が放されるのを待つ。既定のアクセス権なので、ほかのユーザーは使えない。

use std::sync::OnceLock;
use std::time::Duration;

use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WAIT_ABANDONED, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, MUTEX_ALL_ACCESS, OpenEventW, OpenMutexW, ReleaseMutex,
    SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW,
};
use windows::core::{HSTRING, w};

/// `unmount` が、待っていることを知らせるまでの時間
const PATIENCE: Duration = Duration::from_secs(2);

/// 終了を頼まれたときに呼ぶもの。1つのプロセスで1つだけ
static STOP: OnceLock<fn()> = OnceLock::new();

fn name(kind: &str, drive: &str) -> HSTRING {
    let letter = drive.trim_end_matches(':');
    HSTRING::from(format!(r"Local\RustTagFS-{kind}-{letter}"))
}

/// 破棄すると閉じる。
struct Handle(HANDLE);

// SAFETY: イベントとミューテックスのハンドルは、どのスレッドからも使える
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: 自分が開いたハンドルを、1回だけ閉じる
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// 動いている印。作ったスレッドで破棄すると、`unmount` が待つのをやめる。
pub struct Running(Handle);

impl Running {
    /// 印を作り、終了の合図を受け付ける。`drive` は `T:` の形。
    pub fn start(drive: &str, stop: fn()) -> Result<Self, String> {
        let failed = |e: windows::core::Error| format!("終了の合図を受け取れません: {e}");
        // SAFETY: 渡す文字列は、呼び出しが終わるまで有効
        let (mutex, event) = unsafe {
            let mutex = Handle(CreateMutexW(None, false, &name("run", drive)).map_err(failed)?);
            let event = Handle(CreateEventW(None, false, false, &name("stop", drive)).map_err(failed)?);
            (mutex, event)
        };
        // SAFETY: 有効なハンドルを待つだけ。前の持ち主が異常終了していても、自分のものになる
        let got = unsafe { WaitForSingleObject(mutex.0, 0) };
        if got != WAIT_OBJECT_0 && got != WAIT_ABANDONED {
            return Err(format!("{drive} は既に使われています"));
        }
        let _ = STOP.set(stop);
        std::thread::spawn(move || {
            let event = event;
            // SAFETY: event は、このスレッドが持っている
            while unsafe { WaitForSingleObject(event.0, INFINITE) } == WAIT_OBJECT_0 {
                stop();
            }
        });
        std::thread::spawn(watch_session);
        Ok(Self(mutex))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // SAFETY: start を呼んだスレッドが持っている
        unsafe {
            let _ = ReleaseMutex(self.0.0);
        }
    }
}

/// `unmount`。合図を送り、アンマウントが終わるまで待つ。
pub fn stop(drive: &str, waiting: impl FnOnce()) -> Result<(), String> {
    let none = |_| format!("{drive} は RustTagFS でマウントされていません");
    // SAFETY: 渡す文字列は、呼び出しが終わるまで有効
    let (mutex, event) = unsafe {
        let mutex = Handle(OpenMutexW(MUTEX_ALL_ACCESS, false, &name("run", drive)).map_err(none)?);
        let event = Handle(OpenEventW(EVENT_MODIFY_STATE, false, &name("stop", drive)).map_err(none)?);
        SetEvent(event.0).map_err(|e| format!("終了の合図を送れません: {e}"))?;
        (mutex, event)
    };
    // 開いたままだと、相手が終わった後も名前が残る
    drop(event);
    // SAFETY: 有効なハンドルを待つだけ
    let wait = |time| unsafe { WaitForSingleObject(mutex.0, time) };
    let mut result = wait(PATIENCE.as_millis() as u32);
    if result == WAIT_TIMEOUT {
        waiting();
        result = wait(INFINITE);
    }
    if result == WAIT_FAILED {
        return Err("アンマウントが終わるのを待てません".into());
    }
    // SAFETY: 待ちに成功したので、このスレッドが持っている
    unsafe {
        let _ = ReleaseMutex(mutex.0);
    }
    match result {
        WAIT_ABANDONED => Err("マウントしていたプロセスが途中で終わりました。残りのタグは次の起動で書きます".into()),
        _ => Ok(()),
    }
}

/// ログオフとシャットダウンを、隠しウィンドウで受け取る。
///
/// user32 を読み込んだプロセスには、コンソールの合図としては届かない。
fn watch_session() {
    // SAFETY: 渡す文字列は定数。ウィンドウはこのスレッドだけで扱い、プロセスが終わるまで残す
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(session_proc),
            lpszClassName: w!("RustTagFS.Session"),
            ..Default::default()
        };
        // 連絡だけを受けるウィンドウ（HWND_MESSAGE）には届かないので、見えない普通のウィンドウにする
        let made = RegisterClassW(&class) != 0
            && CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class.lpszClassName,
                w!("RustTagFS"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
            .is_ok();
        if !made {
            tracing::warn!("ログオフの合図を受け取れません");
            return;
        }
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            DispatchMessageW(&m);
        }
    }
}

/// Windows が、隠しウィンドウのスレッドで呼ぶ。
unsafe extern "system" fn session_proc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION if w.0 != 0 => {
            if let Some(stop) = STOP.get() {
                stop();
            }
            // 戻ると、いつ終了させられてもおかしくない。後始末が済めばプロセスごと終わる
            loop {
                std::thread::park();
            }
        }
        // SAFETY: 受け取った引数をそのまま渡す
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}
