//! マウントするテストの共通部分。
#![allow(dead_code)]

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct Env {
    pub dir: tempfile::TempDir,
    /// 元フォルダとマウント先を置く場所
    pub root: PathBuf,
    /// マウント先。Windows ではドライブ
    pub at: PathBuf,
    /// 持っている間、ほかのテストは同じマウント先を使わない
    _claim: Option<fs::File>,
    pub child: Option<Child>,
}

impl Env {
    pub fn new() -> Self {
        Self::under("")
    }

    /// 日本語を含む長い場所に置く。Windows では通常の上限（260文字）を超える。
    /// Linux では、SQLite が開ける長さ（約500バイト）に収める。
    pub fn deep() -> Self {
        let depth = if cfg!(windows) { 20 } else { 9 };
        let e = Self::under(&vec!["長い名前のフォルダ 🌊 その"; depth].join("/"));
        assert!(cfg!(not(windows)) || e.root.to_string_lossy().encode_utf16().count() > 260);
        e
    }

    fn under(place: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(place);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir(dir.path().join("data")).unwrap();
        let (at, claim) = mount_point(&root);
        Self {
            dir,
            root,
            at,
            _claim: claim,
            child: None,
        }
    }

    pub fn src(&self, name: &str) -> PathBuf {
        self.root.join("src").join(name)
    }

    pub fn mnt(&self, name: &str) -> PathBuf {
        self.at.join(name)
    }

    pub fn write(&self, name: &str, data: &[u8]) {
        fs::create_dir_all(self.src(name).parent().unwrap()).unwrap();
        fs::write(self.src(name), data).unwrap();
    }

    fn command(&self, source: &Path, mount: &Path) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_rusttagfs"));
        c.arg("mount").arg(source).arg(mount);
        isolate(&mut c, &self.dir.path().join("data"));
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut c, NEW_GROUP);
        c
    }

    pub fn mount(&mut self) {
        let mut child = self
            .command(&self.src(""), &self.mnt(""))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        self.child = Some(child);
        assert!(line.starts_with("マウントしました"), "{line:?}");
    }

    /// 合図を送り、正常に終わることを確かめる。
    pub fn stop(&mut self, signal: &str) {
        let mut child = self.child.take().unwrap();
        send(signal, child.id());
        let status = child.wait().unwrap();
        assert!(status.success(), "{status}");
        let left = fs::read_dir(self.mnt("")).map_or(0, |d| d.count());
        assert_eq!(left, 0, "アンマウントされていない");
        assert_eq!(self.mnt("").exists(), cfg!(not(windows)));
    }

    /// 異常終了させる。書きかけのものは残る。
    pub fn kill(&mut self) {
        let mut child = self.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        detach(&self.mnt(""));
    }

    pub fn fails(&self, source: &Path, mount: &Path) -> String {
        let out = self.command(source, mount).output().unwrap();
        assert!(!out.status.success());
        String::from_utf8(out.stderr).unwrap()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // テストが途中で失敗した場合の後始末。異常終了でもマウントは自動で外れる
            let _ = child.kill();
            let _ = child.wait();
            detach(&self.mnt(""));
        }
    }
}

#[cfg(not(windows))]
fn mount_point(root: &Path) -> (PathBuf, Option<fs::File>) {
    let at = root.join("mnt");
    fs::create_dir(&at).unwrap();
    (at, None)
}

/// 空いているドライブ。別のプロセスで動くテストとも重ならないように、文字ごとのファイルを独占して開く。
#[cfg(windows)]
fn mount_point(_: &Path) -> (PathBuf, Option<fs::File>) {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::GetLogicalDrives;
    let dir = std::env::temp_dir().join("rusttagfs-test-drives");
    fs::create_dir_all(&dir).unwrap();
    let limit = Instant::now() + Duration::from_secs(60);
    loop {
        for letter in 'D'..='Z' {
            let mut o = fs::File::options();
            let Ok(claim) = o
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(dir.join(letter.to_string()))
            else {
                continue;
            };
            // SAFETY: 引数のない、値を返すだけの呼び出し
            if unsafe { GetLogicalDrives() } & 1 << (letter as u32 - 'A' as u32) == 0 {
                return (format!("{letter}:\\").into(), Some(claim));
            }
        }
        assert!(Instant::now() < limit, "空いているドライブがない");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(windows)]
const NEW_GROUP: u32 = windows::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP.0;

#[cfg(not(windows))]
fn send(signal: &str, id: u32) {
    let status = Command::new("kill").args([signal, &id.to_string()]).status();
    assert!(status.unwrap().success());
}

/// Ctrl+C は1つのプロセスだけには送れないので、同じ扱いの Ctrl+Break を送る。
#[cfg(windows)]
fn send(_: &str, id: u32) {
    use windows::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
    // SAFETY: 値だけを渡す。相手は、自分が別のグループとして起動したプロセス
    unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, id) }.unwrap();
}

/// 自動でアンマウントされるのを待たずに外す。既に外れていれば失敗するが、問題ない。
/// Windows では、プロセスが終わると外れる。
fn detach(at: &Path) {
    if cfg!(not(windows)) {
        let _ = Command::new("fusermount3").args(["-u", "-q", "-z"]).arg(at).status();
    }
}

/// 設定・DB・ログを、利用者のものではなく `data` に置かせる。
pub fn isolate(c: &mut Command, data: &Path) {
    for v in [
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "APPDATA",
        "LOCALAPPDATA",
    ] {
        c.env(v, data);
    }
    // 失敗させるテストの通知を、利用者の画面に出さない
    c.env("RUSTTAGFS_NO_NOTICE", "1");
    // Linux のゴミ箱は XDG_DATA_HOME の中なので、`data` にできる。Windows では、利用者のごみ箱に入れない
    if cfg!(windows) {
        c.env("RUSTTAGFS_NO_RECYCLE", "1");
    }
}

pub fn names(path: &Path) -> Vec<String> {
    let mut v: Vec<_> = fs::read_dir(path)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

/// 条件が成り立つまで待つ。名前の変更は、応答した後に別のスレッドからカーネルへ伝わるため。
pub fn until(what: &str, ok: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < limit, "{what}");
        std::thread::yield_now();
    }
}

/// 元フォルダの中の、このフォルダより下にあるファイル。
pub fn files(e: &Env, dir: &str) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for f in fs::read_dir(dir).into_iter().flatten() {
            let p = f.unwrap().path();
            if p.is_dir() { walk(&p, out) } else { out.push(p) }
        }
    }
    let mut out = Vec::new();
    walk(&e.src(dir), &mut out);
    out
}

/// ログファイルの中身。別のスレッドが書くので、終了した後に読むこと。
pub fn log(e: &Env) -> String {
    let dir = e.dir.path().join(match cfg!(windows) {
        true => "data/rusttagfs/logs",
        false => "data/rusttagfs",
    });
    let logs = names(&dir).into_iter().filter(|n| n.ends_with(".log"));
    logs.map(|n| fs::read_to_string(dir.join(n)).unwrap()).collect()
}

/// 消した画像と、上書き保存の前の画像。
pub fn trash(e: &Env) -> Vec<PathBuf> {
    let mut out = files(e, ".trash");
    if cfg!(not(windows)) {
        let bin = e.dir.path().join("data/Trash/files");
        out.extend(fs::read_dir(bin).into_iter().flatten().map(|f| f.unwrap().path()));
    }
    out
}

pub fn errno(r: std::io::Result<()>) -> i32 {
    r.unwrap_err().raw_os_error().unwrap()
}
