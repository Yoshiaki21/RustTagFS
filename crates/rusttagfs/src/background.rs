//! `mount --background`。画面のないプロセスとして自分を起動し直し、結果を見届けて戻る。

use std::io::{self, BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

use windows::Win32::Foundation::{HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
use windows::Win32::System::Console::{
    FreeConsole, GetConsoleProcessList, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

/// マウントできたときに最初に表示する行の始まり
pub const MOUNTED: &str = "マウントしました";

/// 起動し直し、マウントできるか失敗するまで待つ。
pub fn start() -> Result<(), String> {
    let failed = |e: io::Error| format!("起動できません: {e}");
    let program = std::env::current_exe().map_err(failed)?;
    release_console();
    let mut child = Command::new(program)
        .args(std::env::args_os().skip(1))
        .arg("--detached")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // 見えないコンソールを持たせる。まったくないと、ExifTool を起動するたびに画面が出る
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .map_err(failed)?;
    let mut line = String::new();
    if let Some(out) = child.stdout.take() {
        BufReader::new(out).read_line(&mut line).map_err(failed)?;
    }
    match line.trim_end() {
        l if l.starts_with(MOUNTED) => {
            crate::open::say(io::stdout(), l);
            Ok(())
        }
        "" => Err("起動できませんでした。理由はログにあります".into()),
        l => Err(l.to_owned()),
    }
}

/// 自分だけのために開かれた画面（タスクスケジューラやダブルクリックでの起動）なら、すぐに閉じる。
/// 自分の出力先を子に受け継がせない。受け継ぐと、出力を読む側が、マウントが終わるまで待ち続ける。
fn release_console() {
    // SAFETY: 標準の入出力のハンドルの印を変えるだけ。リダイレクトされた出力は、画面を閉じても使える
    unsafe {
        for kind in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            if let Ok(h) = GetStdHandle(kind) {
                let _ = SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
            }
        }
        if GetConsoleProcessList(&mut [0; 2]) == 1 {
            let _ = FreeConsole();
        }
    }
}
