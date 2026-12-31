//! 似た画像の整理の結合テスト。生成した絵だけを使い、確認画面と同じ要求を送る。

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use common::{Env, trash};
use serde_json::{Value, json};
use tagfs_meta::testimg::{jpeg_segment, jpeg_xmp, xmp};
use tagfs_meta::{TagUpdate, Writer, read_metadata};
use tagfs_similar::image::imageops::{FilterType, resize};
use tagfs_similar::testimg::{Face, drawing, jpeg, png};

const W: u32 = 608;
const H: u32 = 416;

/// 起動した確認画面。
struct Screen {
    child: Child,
    host: String,
    token: String,
    /// 画面に出た行
    shown: String,
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn command(e: &Env, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_rusttagfs"));
    c.arg("similar").arg(e.src("")).args(args);
    common::isolate(&mut c, &e.dir.path().join("data"));
    c
}

fn scan(e: &Env) -> String {
    let out = command(e, &["--scan-only"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

impl Screen {
    fn open(e: &Env) -> Self {
        let mut c = command(e, &["--no-browser"]);
        // 合図がテスト自身に届かないように、グループを分ける
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(
            &mut c,
            windows::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP.0,
        );
        let mut child = c.stdout(Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.as_mut().unwrap()).lines();
        let mut shown = String::new();
        let url = loop {
            let line = lines.next().expect("確認画面が始まらない").unwrap();
            if let Some(url) = line.strip_prefix("確認画面: http://") {
                break url.to_owned();
            }
            shown += &line;
        };
        let (host, token) = url.trim_end_matches('/').split_once('/').unwrap();
        Self {
            host: host.into(),
            token: token.into(),
            child,
            shown,
        }
    }

    fn raw(&self, method: &str, path: &str, host: &str, body: &str) -> (u16, Vec<u8>, String) {
        let mut s = TcpStream::connect(&self.host).unwrap();
        // 1回で送る。分けると、断られて閉じられた後に残りを送ることがある
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        s.write_all(request.as_bytes()).unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        let at = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8(all[..at].to_vec()).unwrap().to_lowercase();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, all[at + 4..].to_vec(), head)
    }

    fn get(&self, path: &str) -> Vec<u8> {
        let (status, body, _) = self.raw("GET", &format!("/{}/{path}", self.token), &self.host, "");
        assert_eq!(status, 200, "{path}: {}", String::from_utf8_lossy(&body));
        body
    }

    fn list(&self, same: bool) -> Value {
        serde_json::from_slice(&self.get(&format!("pairs?same={same}&page=0"))).unwrap()
    }

    /// 決めたことを送り、エラーの一覧を返す。
    fn decide(&self, all: &Value) -> Vec<Value> {
        let path = format!("/{}/decide", self.token);
        let (status, body, _) = self.raw("POST", &path, &self.host, &all.to_string());
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        let out: Vec<Value> = serde_json::from_slice(&body).unwrap();
        out.iter()
            .map(|o| o["error"].clone())
            .filter(|e| !e.is_null())
            .collect()
    }

    /// 端末から止めたときの合図を送る。
    #[cfg(unix)]
    fn interrupt(&self) {
        let id = self.child.id().to_string();
        assert!(Command::new("kill").args(["-INT", &id]).status().unwrap().success());
    }

    // 別のグループには Ctrl+C を送れないので、同じ扱いの Ctrl+Break を送る
    #[cfg(windows)]
    fn interrupt(&self) {
        use windows::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
        // SAFETY: 数値を渡すだけ
        unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, self.child.id()) }.unwrap();
    }

    fn quit(mut self) {
        let path = format!("/{}/quit", self.token);
        assert_eq!(self.raw("POST", &path, &self.host, "null").0, 204);
        assert!(self.child.wait().unwrap().success());
    }
}

/// 組の中の画像の番号を、名前から求める。
fn id(pair: &Value, name: &str) -> Value {
    ["a", "b"]
        .into_iter()
        .map(|s| &pair[s])
        .find(|s| s["name"] == name)
        .unwrap_or_else(|| panic!("{name} がない: {pair}"))["id"]
        .clone()
}

fn choice(pair: &Value, action: &str, keep: &str) -> Value {
    json!({"a": pair["a"]["id"], "b": pair["b"]["id"], "action": action, "keep": id(pair, keep)})
}

fn big(seed: u64, face: Face) -> Vec<u8> {
    png(&drawing(seed, W, H, face).into())
}

fn half(seed: u64) -> Vec<u8> {
    jpeg(
        &resize(&drawing(seed, W, H, Face::Open), W / 2, H / 2, FilterType::Lanczos3),
        85,
    )
}

fn tag(e: &Env, name: &str, tags: &[&str]) {
    let subjects: Vec<String> = tags.iter().map(|t| (*t).to_owned()).collect();
    let to = TagUpdate {
        subjects: &subjects,
        names: &[],
        image_date: 1_700_000_000_000_000_000,
        backup: None,
        always_restore: false,
    };
    // 本体と同じく、正規化したパスを渡す
    let path = e.src(name).canonicalize().unwrap();
    Writer::new("exiftool").write(&path, &to).unwrap();
}

fn tags(path: &Path) -> Vec<String> {
    let mut t = read_metadata(path).unwrap().subjects;
    t.sort();
    t
}

#[test]
fn 判定と記録() {
    let e = Env::new();
    e.write("大.png", &big(1, Face::Open));
    e.write("小.jpg", &half(1));
    e.write("閉じ目.png", &big(1, Face::Closed));
    e.write("別.png", &big(2, Face::Open));
    e.write("壊れ.png", &big(3, Face::Open)[..5000]);
    let before: Vec<_> = common::files(&e, "")
        .into_iter()
        .filter(|p| !p.starts_with(e.src(".rusttagfs")))
        .map(|p| fs::read(p).unwrap())
        .collect();
    let want = "同じ画像: 1 組 / 要確認（差分の可能性）: 2 組\n";
    assert_eq!(scan(&e), want);
    // 判定だけでは、画像を変えない
    let after: Vec<_> = common::files(&e, "")
        .into_iter()
        .filter(|p| !p.starts_with(e.src(".rusttagfs")))
        .map(|p| fs::read(p).unwrap())
        .collect();
    assert!(before == after);
    assert!(trash(&e).is_empty());
    // 2回目は、前の結果を使う
    assert_eq!(scan(&e), want);
    let log = common::log(&e);
    assert!(
        log.contains("新しく調べた 5 枚") && log.contains("新しく比べた 3 組"),
        "{log}"
    );
    assert!(
        log.contains("新しく調べた 0 枚") && log.contains("新しく比べた 0 組"),
        "{log}"
    );
    // 中身が変わった画像だけ調べ直す
    e.write("小.jpg", &half(2));
    assert_eq!(scan(&e), "同じ画像: 1 組 / 要確認（差分の可能性）: 1 組\n");
    assert!(common::log(&e).contains("新しく調べた 1 枚"));
    // 境目は設定で変えられる
    let config = e.dir.path().join("data/rusttagfs/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(config, "[similar]\nmax = 0.1\n").unwrap();
    assert_eq!(scan(&e), "同じ画像: 0 組 / 要確認（差分の可能性）: 2 組\n");
}

#[test]
fn 一枚を残すとタグを引き継ぐ() {
    let e = Env::new();
    e.write("大.png", &big(1, Face::Open));
    // 規則外のタグも引き継ぐ
    let mut small = half(1);
    small.splice(2..2, jpeg_xmp(&xmp(&["海", "風景", "a:b"], true, "")));
    small.splice(2..2, jpeg_segment(0xFE, &[b'x'; 5000]));
    e.write("小.jpg", &small);
    tag(&e, "大.png", &["風景", "夏"]);
    let s = Screen::open(&e);
    assert!(s.shown.contains("同じ画像: 1 組"), "{}", s.shown);
    let list = s.list(true);
    assert_eq!((&list["same"], &list["check"]), (&json!(1), &json!(0)));
    let pair = &list["pairs"][0];
    // 解像度の高い方を、残す候補にする
    assert_eq!(pair["keep"], id(pair, "大.png"));
    assert!(s.decide(&json!([choice(pair, "one", "大.png")])).is_empty());
    assert_eq!(tags(&e.src("大.png")), ["a:b", "夏", "海", "風景"]);
    assert!(!e.src("小.jpg").exists());
    let gone = trash(&e);
    assert_eq!(gone.len(), 1);
    assert!(gone[0].to_string_lossy().ends_with("小.jpg"));
    assert_eq!(fs::read(&gone[0]).unwrap(), small, "移した画像が変わった");
    assert_eq!(s.list(true)["same"], 0);
    // もうない組は受け付けない
    assert_eq!(s.decide(&json!([choice(pair, "one", "大.png")])).len(), 1);
    s.quit();
    assert_eq!(scan(&e), "同じ画像: 0 組 / 要確認（差分の可能性）: 0 組\n");
}

#[test]
fn 日本語の長いパスでも整理できる() {
    let e = Env::deep();
    e.write("海 🌊/大.png", &big(1, Face::Open));
    e.write("海 🌊/小.jpg", &half(1));
    tag(&e, "海 🌊/小.jpg", &["海"]);
    let s = Screen::open(&e);
    let pair = s.list(true)["pairs"][0].clone();
    assert!(s.decide(&json!([choice(&pair, "one", "大.png")])).is_empty());
    s.quit();
    assert_eq!(tags(&e.src("海 🌊/大.png")), ["海"]);
    assert_eq!(trash(&e).len(), 1);
    let log = common::log(&e);
    assert!(!log.contains("監視できません") && !log.contains(r"\\?\"), "{log}");
}

#[test]
fn 端末から止めても正常に終わる() {
    let e = Env::new();
    e.write("大.png", &big(1, Face::Open));
    e.write("小.jpg", &half(1));
    let mut s = Screen::open(&e);
    s.interrupt();
    assert!(s.child.wait().unwrap().success());
}

#[test]
fn 三枚をまとめて整理しても1枚は残る() {
    let e = Env::new();
    e.write("大.png", &big(1, Face::Open));
    e.write("小.jpg", &half(1));
    e.write("中.jpg", &jpeg(&drawing(1, W, H, Face::Open), 85));
    tag(&e, "大.png", &["1"]);
    tag(&e, "小.jpg", &["2"]);
    tag(&e, "中.jpg", &["3"]);
    let s = Screen::open(&e);
    let list = s.list(true);
    let all: Vec<Value> = list["pairs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| json!({"a": p["a"]["id"], "b": p["b"]["id"], "action": "one", "keep": p["keep"]}))
        .collect();
    assert_eq!(all.len(), 3);
    assert!(s.decide(&json!(all)).is_empty());
    s.quit();
    assert_eq!(
        common::names(&e.src("")),
        if cfg!(windows) {
            vec![".rusttagfs", ".trash", "大.png"]
        } else {
            vec![".rusttagfs", "大.png"]
        }
    );
    assert_eq!(tags(&e.src("大.png")), ["1", "2", "3"]);
    assert_eq!(trash(&e).len(), 2);
}

#[test]
fn 両方残すと次から出ない() {
    let e = Env::new();
    for seed in [1, 2] {
        e.write(&format!("{seed}大.png"), &big(seed, Face::Open));
        e.write(&format!("{seed}小.jpg"), &half(seed));
        tag(&e, &format!("{seed}大.png"), &["大"]);
        tag(&e, &format!("{seed}小.jpg"), &["小"]);
    }
    let s = Screen::open(&e);
    let list = s.list(true);
    let pairs = list["pairs"].as_array().unwrap();
    let of = |name: &str| {
        let has = |p: &&Value| p["a"]["name"] == name || p["b"]["name"] == name;
        pairs.iter().find(has).unwrap()
    };
    assert!(
        s.decide(&json!([
            choice(of("1大.png"), "both", "1大.png"),
            choice(of("2大.png"), "share", "2大.png")
        ]))
        .is_empty()
    );
    assert_eq!(s.list(true)["same"], 0);
    s.quit();
    assert_eq!(tags(&e.src("1大.png")), ["大"]);
    assert_eq!(tags(&e.src("1小.jpg")), ["小"]);
    assert_eq!(tags(&e.src("2大.png")), ["大", "小"]);
    assert_eq!(tags(&e.src("2小.jpg")), ["大", "小"]);
    assert!(trash(&e).is_empty());
    let none = "同じ画像: 0 組 / 要確認（差分の可能性）: 0 組\n";
    assert_eq!(scan(&e), none);
    // 外で改名やタグの変更をしても、決めたことは残る
    fs::rename(e.src("1大.png"), e.src("改名.png")).unwrap();
    tag(&e, "改名.png", &["別のタグ"]);
    assert_eq!(scan(&e), none);
}

#[test]
fn 比べた後で変わった画像は整理しない() {
    let e = Env::new();
    e.write("大.png", &big(1, Face::Open));
    e.write("小.jpg", &half(1));
    tag(&e, "小.jpg", &["海"]);
    let s = Screen::open(&e);
    let pair = s.list(true)["pairs"][0].clone();
    // 監視のスレッドが気付く前でも後でも、断る
    e.write("小.jpg", &half(2));
    let errors = s.decide(&json!([choice(&pair, "one", "大.png")]));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(fs::read(e.src("小.jpg")).unwrap().len(), half(2).len());
    assert!(e.src("大.png").exists() && trash(&e).is_empty());
    s.quit();
}

#[test]
fn 確認画面を守る() {
    let e = Env::new();
    e.write("大.png", &big(1, Face::Open));
    e.write("小.jpg", &half(1));
    let s = Screen::open(&e);
    let list = s.list(true);
    let pair = &list["pairs"][0];
    let body = json!([choice(pair, "one", "大.png")]).to_string();
    let good = format!("/{}/decide", s.token);
    for (path, host) in [
        ("/", &*s.host),
        ("/decide", &s.host),
        ("/違う/decide", &s.host),
        (&format!("/{}/decide", "0".repeat(64)), &s.host),
        // 宛先の名前が違うもの（別のサイトからの呼び出し）
        (&good, "example.com"),
    ] {
        assert_eq!(s.raw("POST", path, host, &body).0, 403, "{path} {host}");
    }
    assert!(e.src("小.jpg").exists());
    assert!(s.host.starts_with("127.0.0.1:"));
    let (_, page, head) = s.raw("GET", &format!("/{}/", s.token), &s.host, "");
    assert!(String::from_utf8(page).unwrap().contains("似た画像の整理"));
    assert!(head.contains("content-security-policy: default-src 'none'"), "{head}");
    // 画像と、差を示す絵
    let (big, small) = (id(pair, "大.png"), id(pair, "小.jpg"));
    assert!(s.get(&format!("image/{small}")).starts_with(&[0xFF, 0xD8]));
    assert!(s.get(&format!("image/{big}?full=true")).starts_with(b"\x89PNG"));
    assert!(s.get(&format!("diff/{big}/{small}")).starts_with(b"\x89PNG"));
    // 使っている間は、マウントも2つ目の確認画面も断る
    #[cfg(target_os = "linux")]
    assert!(e.fails(&e.src(""), &e.mnt("")).contains("既に使われています"));
    assert!(!command(&e, &["--scan-only"]).output().unwrap().status.success());
    s.quit();
}
