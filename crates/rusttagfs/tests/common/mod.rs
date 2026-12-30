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
    pub child: Option<Child>,
}

impl Env {
    pub fn new() -> Self {
        Self::under("")
    }

    /// 日本語を含み、Windows の通常の上限（260文字）を超える場所に置く。
    pub fn deep() -> Self {
        let e = Self::under(&["長い名前のフォルダ 🌊 その"; 20].join("/"));
        assert!(e.root.to_string_lossy().encode_utf16().count() > 260);
        e
    }

    fn under(place: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(place);
        for d in ["src", "mnt"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::create_dir(dir.path().join("data")).unwrap();
        Self { dir, root, child: None }
    }

    pub fn src(&self, name: &str) -> PathBuf {
        self.root.join("src").join(name)
    }

    pub fn mnt(&self, name: &str) -> PathBuf {
        self.root.join("mnt").join(name)
    }

    pub fn write(&self, name: &str, data: &[u8]) {
        fs::create_dir_all(self.src(name).parent().unwrap()).unwrap();
        fs::write(self.src(name), data).unwrap();
    }

    fn command(&self, source: &Path, mount: &Path) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_rusttagfs"));
        c.arg("mount").arg(source).arg(mount);
        isolate(&mut c, &self.dir.path().join("data"));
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
        assert!(
            Command::new("kill")
                .args([signal, &child.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let status = child.wait().unwrap();
        assert!(status.success(), "{status}");
        assert_eq!(
            fs::read_dir(self.mnt("")).unwrap().count(),
            0,
            "アンマウントされていない"
        );
    }

    /// 異常終了させる。書きかけのものは残る。
    pub fn kill(&mut self) {
        let mut child = self.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        // 自動でアンマウントされるのを待たずに外す。既に外れていれば失敗するが、問題ない
        let _ = Command::new("fusermount3")
            .args(["-u", "-q", "-z"])
            .arg(self.mnt(""))
            .status();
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
            let _ = Command::new("fusermount3")
                .args(["-u", "-q", "-z"])
                .arg(self.mnt(""))
                .status();
        }
    }
}

/// 設定・DB・ログを、利用者のものではなく `data` に置かせる。
pub fn isolate(c: &mut Command, data: &Path) {
    for v in [
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "APPDATA",
        "LOCALAPPDATA",
    ] {
        c.env(v, data);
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

pub fn trash(e: &Env) -> Vec<PathBuf> {
    files(e, ".trash")
}

pub fn errno(r: std::io::Result<()>) -> i32 {
    r.unwrap_err().raw_os_error().unwrap()
}
