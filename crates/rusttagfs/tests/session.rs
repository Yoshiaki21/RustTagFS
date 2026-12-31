//! `unmount`、`mount --background`、ログオフの合図（Windows だけ。指示書-windows.md 2章）を、実際にマウントして確かめる。
#![cfg(windows)]
#![allow(non_snake_case)]

mod common;

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};

use common::{Env, files, isolate, log, names, until};
use tagfs_meta::read_metadata;
use tagfs_meta::testimg::{png, png_xmp, xmp};

fn image(seed: u64, tags: &[&str]) -> Vec<u8> {
    png(40, 30, seed, 8192, &[png_xmp(&xmp(tags, true, ""), false)])
}

fn setup() -> Env {
    let e = Env::new();
    e.write("a.png", &image(1, &["A"]));
    e.write("free.png", &image(2, &[]));
    e
}

fn command(e: &Env, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_rusttagfs"));
    c.args(args);
    isolate(&mut c, &e.dir.path().join("data"));
    c
}

fn drive(e: &Env) -> &str {
    e.at.to_str().unwrap().trim_end_matches('\\')
}

fn unmount(e: &Env) -> Output {
    command(e, &["unmount", drive(e)]).output().unwrap()
}

/// マウントしたプロセスが正常に終わったこと。
fn finished(e: &mut Env) {
    let status = e.child.take().unwrap().wait().unwrap();
    assert!(status.success(), "{status}");
    assert!(!e.at.exists(), "アンマウントされていない");
}

fn text(data: &[u8]) -> String {
    String::from_utf8(data.to_vec()).unwrap()
}

fn subjects(path: &Path) -> Vec<String> {
    read_metadata(path).unwrap().subjects
}

/// 受け取り中のファイルがある状態で `unmount` を始め、断られるようになるまで待つ。
fn waiting(e: &Env) -> (File, Child) {
    let mut f = File::create_new(e.mnt("タグあり/A/b.png")).unwrap();
    f.write_all(&image(3, &[])[..4000]).unwrap();
    let child = command(e, &["unmount", drive(e)])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    until("新しい操作を断る", || {
        fs::create_dir(e.mnt("タグあり/x")).is_err() || {
            let _ = fs::remove_dir(e.mnt("タグあり/x"));
            false
        }
    });
    (f, child)
}

#[test]
fn 残りのタグを書いてから止める() {
    let mut e = setup();
    e.mount();
    fs::create_dir(e.mnt("タグあり/B")).unwrap();
    for i in 0..40 {
        fs::write(e.mnt(&format!("タグあり/B/{i}.png")), image(10 + i, &[])).unwrap();
    }
    let out = unmount(&e);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("アンマウントしました"));
    // 戻ったときには終わっている
    assert!(!e.at.exists());
    for i in 0..40 {
        assert_eq!(subjects(&e.src(&format!("B/{i}.png"))), ["B"]);
    }
    finished(&mut e);
    e.mount();
    e.stop("");
}

#[test]
fn マウントしていなければ断る() {
    let e = setup();
    let out = unmount(&e);
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("RustTagFS でマウントされていません"));
    let out = command(&e, &["unmount", "C:\\画像"]).output().unwrap();
    assert!(text(&out.stderr).contains("ドライブ文字を指定してください"));
}

#[test]
fn 書き込み中のファイルを待つ() {
    let mut e = setup();
    e.mount();
    let (mut f, mut child) = waiting(&e);
    f.write_all(&image(3, &[])[4000..]).unwrap();
    assert!(child.try_wait().unwrap().is_none(), "書き終わるまで待つ");
    drop(f);
    assert!(child.wait().unwrap().success());
    finished(&mut e);
    assert_eq!(subjects(&e.src("A/b.png")), ["A"]);
}

#[test]
fn もう一度止めると待たずに終わる() {
    let mut e = setup();
    e.mount();
    let (f, mut child) = waiting(&e);
    let out = unmount(&e);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(child.wait().unwrap().success());
    drop(f);
    finished(&mut e);
    let kept = files(&e, ".rusttagfs/failed");
    assert_eq!(kept.len(), 1);
    assert_eq!(fs::read(&kept[0]).unwrap(), image(3, &[])[..4000]);
}

#[test]
fn 待っている間に相手が落ちたら知らせる() {
    let mut e = setup();
    e.mount();
    let (f, child) = waiting(&e);
    e.kill();
    drop(f);
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("途中で終わりました"),
        "{}",
        text(&out.stderr)
    );
}

/// テストが途中で失敗しても、画面なしのプロセスを残さない。
struct Stop<'a>(&'a Env);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        let _ = command(self.0, &["unmount", drive(self.0)]).output();
    }
}

#[test]
fn 画面を出さずに動かす() {
    let e = setup();
    let _stop = Stop(&e);
    let source = e.src("");
    let start = || {
        // 出力を最後まで読む。マウントしている側が出力先を持ち続けていれば、ここから戻らない
        command(&e, &["mount", "--background", source.to_str().unwrap(), drive(&e)])
            .output()
            .unwrap()
    };
    let out = start();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).starts_with("マウントしました"));
    assert_eq!(names(&e.mnt("タグあり")), ["A"]);
    // 失敗の理由は、起動した側とログの両方に残る
    let again = start();
    assert!(!again.status.success());
    assert!(
        text(&again.stderr).contains("既に使われています"),
        "{}",
        text(&again.stderr)
    );
    assert!(log(&e).contains("既に使われています"));
    fs::rename(e.mnt("タグなし/free.png"), e.mnt("タグあり/A/free.png")).unwrap();
    let out = unmount(&e);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(!e.at.exists());
    assert_eq!(subjects(&e.src("A/free.png")), ["A"]);
}

/// ログオフとシャットダウンでは、Windows が各プロセスのウィンドウに知らせる。
#[test]
fn ログオフの合図で終わる() {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetWindowThreadProcessId, PostMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_ENDSESSION,
        WM_QUERYENDSESSION,
    };
    use windows::core::w;
    let mut e = setup();
    e.mount();
    fs::rename(e.mnt("タグなし/free.png"), e.mnt("タグあり/A/free.png")).unwrap();
    let id = e.child.as_ref().unwrap().id();
    // SAFETY: 渡す文字列は定数。連絡を送る相手は、自分が起動したプロセスのウィンドウだけ
    unsafe {
        let find = || {
            let mut window = None;
            while let Ok(found) = FindWindowExW(None, window, w!("RustTagFS.Session"), None) {
                let mut owner = 0;
                GetWindowThreadProcessId(found, Some(&mut owner));
                window = Some(found);
                if owner == id {
                    return window;
                }
            }
            None
        };
        // 別のスレッドが作るので、少し遅れることがある
        until("ウィンドウができる", || find().is_some());
        let window = find();
        let mut answer = 0;
        SendMessageTimeoutW(
            window.unwrap(),
            WM_QUERYENDSESSION,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            5000,
            Some(&mut answer),
        );
        assert_eq!(answer, 1, "ログオフを妨げない");
        // 取りやめられたときは終わらない
        SendMessageTimeoutW(
            window.unwrap(),
            WM_ENDSESSION,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            5000,
            None,
        );
        assert_eq!(names(&e.mnt("タグあり")), ["A"]);
        PostMessageW(window, WM_ENDSESSION, WPARAM(1), LPARAM(0)).unwrap();
    }
    finished(&mut e);
    assert_eq!(subjects(&e.src("A/free.png")), ["A"]);
}
