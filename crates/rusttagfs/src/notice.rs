//! Windows の通知。閉じた後の失敗はコピーした側に返せないので、これで知らせる。

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use tracing::{info, warn};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, HWND_MESSAGE, IDI_WARNING, LoadIconW, MSG, PM_REMOVE,
    PeekMessageW, WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows::core::w;

/// 続けて起きた失敗を1つにまとめる時間
const GATHER: Duration = Duration::from_millis(500);
/// 通知領域にアイコンを出しておく時間。消すと通知も消える
const SHOW: Duration = Duration::from_secs(30);
/// 出している間に、ウィンドウへの連絡を片付ける間隔
const PUMP: Duration = Duration::from_millis(200);

/// 通知を出すスレッドへの送り口。
pub struct Notice(Sender<String>);

impl Notice {
    pub fn start() -> Self {
        let (send, receive) = channel();
        std::thread::spawn(move || run(&receive));
        Self(send)
    }

    /// 取り込めなかったファイルを知らせる。待たずに戻る。
    pub fn not_received(&self, name: &str) {
        let _ = self.0.send(name.to_owned());
    }
}

/// テストの間は、利用者の画面に出さない。
fn is_quiet() -> bool {
    std::env::var_os("RUSTTAGFS_NO_NOTICE").is_some()
}

/// 画面なしで動いているときに、起動の失敗や異常終了を知らせる。読めるだけの間、待ってから戻る。
pub fn stopped(why: &str) {
    if is_quiet() {
        return;
    }
    let Some(icon) = Icon::new("RustTagFS: エラーで終了しました") else {
        return;
    };
    icon.show(NIM_ADD, &crate::paths::plain(why));
    let end = Instant::now() + SHOW;
    while Instant::now() < end {
        pump();
        std::thread::sleep(PUMP);
    }
}

fn run(receive: &Receiver<String>) {
    let quiet = is_quiet();
    while let Ok(first) = receive.recv() {
        let mut names = gather(receive, vec![first]);
        if quiet {
            continue;
        }
        let Some(icon) = Icon::new("RustTagFS: 取り込めないファイルがあります") else {
            warn!("通知を出せません");
            continue;
        };
        icon.show(NIM_ADD, &message(&names));
        let mut end = Instant::now() + SHOW;
        while Instant::now() < end {
            pump();
            match receive.recv_timeout(PUMP) {
                Ok(name) => {
                    names.push(name);
                    names = gather(receive, names);
                    icon.show(NIM_MODIFY, &message(&names));
                    end = Instant::now() + SHOW;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

fn gather(receive: &Receiver<String>, mut names: Vec<String>) -> Vec<String> {
    let end = Instant::now() + GATHER;
    while let Ok(n) = receive.recv_timeout(end.saturating_duration_since(Instant::now())) {
        names.push(n);
    }
    names
}

fn message(names: &[String]) -> String {
    let what = match names {
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first} ほか {} 個", rest.len()),
        [] => String::new(),
    };
    format!("{what}\nデータは元フォルダの .rusttagfs\\failed に残しました。理由はログにあります。")
}

/// 通知領域のアイコン。破棄すると消える。
struct Icon(NOTIFYICONDATAW);

impl Icon {
    fn new(title: &str) -> Option<Self> {
        // SAFETY: 渡す文字列は定数。作ったウィンドウは、同じスレッドで破棄する
        unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("RustTagFS"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
            .ok()?;
            let mut data = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: window,
                uID: 1,
                uFlags: NIF_ICON | NIF_TIP | NIF_INFO,
                hIcon: LoadIconW(None, IDI_WARNING).unwrap_or_default(),
                dwInfoFlags: NIIF_WARNING,
                ..Default::default()
            };
            put(&mut data.szTip, "RustTagFS");
            put(&mut data.szInfoTitle, title);
            Some(Self(data))
        }
    }

    fn show(&self, how: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE, text: &str) {
        let mut data = self.0;
        put(&mut data.szInfo, text);
        // SAFETY: data は正しい大きさを持つ構造体で、呼び出しの間だけ使われる
        if unsafe { Shell_NotifyIconW(how, &data) }.as_bool() {
            info!("通知を出しました: {}", text.lines().next().unwrap_or_default());
        } else {
            warn!("通知を出せません");
        }
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        // SAFETY: 自分が作ったアイコンとウィンドウを、作ったスレッドで1回だけ片付ける
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.0);
            let _ = DestroyWindow(self.0.hWnd);
        }
    }
}

/// 固定長の欄に、終わりの0を残して書く。入らない分は切る。
fn put(to: &mut [u16], text: &str) {
    to.fill(0);
    let mut at = 0;
    for c in text.chars() {
        let end = at + c.len_utf16();
        if end >= to.len() {
            break;
        }
        c.encode_utf16(&mut to[at..end]);
        at = end;
    }
}

fn pump() {
    let mut m = MSG::default();
    // SAFETY: このスレッドのウィンドウへの連絡を取り出して渡すだけ
    unsafe {
        while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&m);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 通知の文章() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(message(&names(&["a.png"])).starts_with("a.png\n"));
        assert!(message(&names(&["a.png", "b.png", "c.png"])).starts_with("a.png ほか 2 個\n"));
    }

    #[test]
    fn 欄に書く() {
        let mut to = [9; 5];
        put(&mut to, "a🌊bcd");
        assert_eq!(to[4], 0);
        assert_eq!(String::from_utf16(&to[..4]).unwrap(), "a🌊b");
        put(&mut to, "ab");
        assert_eq!(to[2..], [0, 0, 0]);
    }
}
