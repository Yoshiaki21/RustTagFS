//! 移行の結合テスト。現在のフォルダは、すべて生成した画像で作る。

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{Env, names, until};
use tagfs_meta::testimg::{jpeg, jpeg_segment, jpeg_xmp, jxl_codestream, jxl_container, png, png_chunk, png_xmp, xmp};
use tagfs_meta::{body_hash, read_metadata};

/// フォルダとしては作れるが、タグにはできない名前
#[cfg(not(windows))]
const BAD: &str = "a:b";
#[cfg(windows)]
const BAD: &str = "0123456789012345678901234567890123456789012345678901234567890123456789";

struct Migrate {
    env: Env,
}

impl Migrate {
    fn new() -> Self {
        Self { env: Env::new() }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.env.root.join(name)
    }

    fn old(&self, name: &str) -> PathBuf {
        self.path("old").join(name)
    }

    /// 新しい元フォルダ。マウントのテストと同じ場所を使う
    fn new_dir(&self, name: &str) -> PathBuf {
        self.env.src(name)
    }

    /// 現在のフォルダに画像を置く。`day` は更新日時。
    fn put(&self, name: &str, data: &[u8], day: u64) {
        let p = self.old(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, data).unwrap();
        // NTFS に合わせて、100ナノ秒単位にする
        let time = UNIX_EPOCH + Duration::from_secs(day * 86400) + Duration::from_nanos(123_456_700);
        fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    fn command(&self, apply: bool) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_rusttagfs"));
        c.arg("migrate").arg(self.old("")).arg(self.new_dir(""));
        if apply {
            c.arg("--apply");
        }
        common::isolate(&mut c, &self.path("data"));
        c
    }

    fn ok(&self, apply: bool) -> String {
        let out = self.command(apply).output().unwrap();
        assert!(out.status.success(), "{}", text(&out));
        text(&out)
    }

    fn fails(&self, apply: bool) -> String {
        let out = self.command(apply).output().unwrap();
        assert!(!out.status.success(), "{}", text(&out));
        text(&out)
    }

    fn work(&self, name: &str) -> PathBuf {
        self.path("src-移行").join(name)
    }

    fn map(&self, folders: &str) {
        fs::create_dir_all(self.work("")).unwrap();
        fs::write(self.work("対応表.toml"), folders).unwrap();
    }

    /// 新しい元フォルダの画像とタグ。
    fn result(&self) -> BTreeMap<String, Vec<String>> {
        names(&self.new_dir(""))
            .into_iter()
            .filter(|n| n != ".rusttagfs")
            .map(|n| {
                let m = read_metadata(&self.new_dir(&n)).unwrap();
                assert!(m.managed, "{n}");
                (n, m.subjects)
            })
            .collect()
    }
}

/// 画面に出たもの。Windows のパスの区切りは `/` に直す。
fn text(out: &Output) -> String {
    let text = String::from_utf8_lossy(&[&out.stdout[..], &out.stderr].concat()).into_owned();
    assert!(!text.contains(r"\\?\"), "{text}");
    slashes(text)
}

fn slashes(text: String) -> String {
    if cfg!(windows) { text.replace('\\', "/") } else { text }
}

/// フォルダの中身すべて。1バイトも変わっていないことを確かめるためのもの。
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime, fs::Permissions)> {
    let mut out = BTreeMap::new();
    let mut left = vec![dir.to_owned()];
    while let Some(p) = left.pop() {
        let m = fs::symlink_metadata(&p).unwrap();
        let data = if m.is_dir() {
            left.extend(fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
            Vec::new()
        } else {
            fs::read(&p).unwrap()
        };
        out.insert(p, (data, m.modified().unwrap(), m.permissions()));
    }
    out
}

fn tags(list: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
    let own = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect();
    list.iter().map(|(n, t)| ((*n).to_owned(), own(t))).collect()
}

fn simple(seed: u64) -> Vec<u8> {
    png(8, 8, seed, 100, &[])
}

#[test]
fn 重複と入れ子と同名を含むフォルダを移行する() {
    let m = Migrate::new();
    // 同じ画像。メタデータだけが違う
    let shared = |before: &[Vec<u8>]| png(16, 16, 1, 100, before);
    m.put("風景/a.png", &shared(&[]), 1);
    let prompt = png_chunk(b"tEXt", b"parameters\0a very long prompt");
    m.put("海/a.png", &shared(&[prompt]), 9);
    m.put(
        "海/夕日/別名.png",
        &shared(&[png_xmp(&xmp(&["捨てる"; 40], false, ""), false)]),
        2,
    );
    // 名前が同じで、中身が違う
    m.put("海/b.jpg", &jpeg(8, 8, 2, 500, &[]), 3);
    m.put("山/B.JPG", &jpeg(8, 8, 3, 500, &[]), 3);
    // 直下、別の形式、本ソフトのタグ、読み取り専用
    m.put(
        "直下.jxl",
        &jxl_container(&[tagfs_meta::testimg::jxl_box(b"jxlc", &jxl_codestream(4, 300))]),
        4,
    );
    m.put(
        "山/印.jpg",
        &jpeg(9, 9, 5, 500, &[jpeg_xmp(&xmp(&["旅行", "山"], true, ""))]),
        5,
    );
    let mut p = fs::metadata(m.old("山/印.jpg")).unwrap().permissions();
    p.set_readonly(true);
    fs::set_permissions(m.old("山/印.jpg"), p).unwrap();
    // アニメーションPNGは、同じ内容でもまとめない
    let animated = png(8, 8, 6, 100, &[png_chunk(b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0])]);
    m.put("動く/1.png", &animated, 6);
    m.put("動く/2.png", &animated, 6);
    // 読めない画像、途中で切れた画像、対象外
    m.put("山/壊れ.png", "画像ではない".as_bytes(), 7);
    let cut = jpeg(8, 8, 7, 500, &[]);
    m.put("山/切れ.jpg", &cut[..cut.len() - 2], 7);
    m.put("山/メモ.txt", b"memo", 7);
    // Windows では、リンクを作るのに特別な権限がいる
    #[cfg(unix)]
    std::os::unix::fs::symlink("b.jpg", m.old("海/リンク.jpg")).unwrap();
    let before = snapshot(&m.old(""));

    // 計画だけでは、元フォルダに何も書かない
    let shown = m.ok(false);
    assert!(shown.contains("画像: 10 枚 → 8 枚"), "{shown}");
    assert!(shown.contains("海/夕日（1 枚）→ 海, 夕日"), "{shown}");
    assert!(shown.contains("海: 2 枚"), "{shown}");
    assert!(shown.contains("山/壊れ.png: "), "{shown}");
    assert!(shown.contains(".txt（対象外の種類）: 1 件"), "{shown}");
    assert_eq!(names(&m.new_dir("")), Vec::<String>::new());
    let csv = |n: &str| slashes(fs::read_to_string(m.work(n)).unwrap());
    assert!(csv("画像.csv").contains("\"風景/a.png\",\"a.png\",\"海, 夕日, 風景\",\"まとめる\""));
    assert!(csv("捨てるタグ.csv").contains("\"海/夕日/別名.png\",\"捨てる\""));
    assert!(csv("問題のあるファイル.csv").contains("\"山/切れ.jpg\",\"問題あり\""));

    let shown = m.ok(true);
    assert!(shown.contains("検証: 11 枚中 11 枚が合格"), "{shown}");
    assert!(!shown.contains("削除") && !shown.contains("消し"), "{shown}");
    assert_eq!(
        m.result(),
        tags(&[
            ("1.png", &["動く"]),
            ("2.png", &["動く"]),
            // 大文字小文字だけの違いにも番号を付ける。走査はパス順なので、山が先
            ("B.JPG", &["山"]),
            ("a.png", &["海", "夕日", "風景"]),
            ("b (2).jpg", &["海"]),
            ("切れ.jpg", &["山"]),
            ("印.jpg", &["山", "旅行"]),
            ("直下.jxl", &[]),
        ])
    );
    // メタデータの多いものが残り、日時も引き継ぐ
    let kept = fs::read(m.new_dir("a.png")).unwrap();
    assert!(kept.windows(16).any(|w| w == b"very long prompt"));
    let time = |p: PathBuf| fs::metadata(p).unwrap().modified().unwrap();
    assert_eq!(time(m.new_dir("a.png")), time(m.old("海/a.png")));
    assert_eq!(
        read_metadata(&m.new_dir("a.png")).unwrap().image_date,
        Some(9 * 86_400_000_000_000 + 123_456_700)
    );
    // 画像に記録済みの日付は変えない
    assert_eq!(
        read_metadata(&m.new_dir("印.jpg")).unwrap().image_date,
        read_metadata(&m.old("山/印.jpg")).unwrap().image_date
    );
    // 読めないファイルも、そのまま残す
    assert_eq!(
        fs::read(m.new_dir(".rusttagfs/unreadable/山/壊れ.png")).unwrap(),
        "画像ではない".as_bytes()
    );
    assert_eq!(snapshot(&m.old("")), before, "現在のフォルダが変わった");
    assert!(m.fails(true).contains("もう終わっています"));

    // できたものをマウントして使える
    #[cfg(target_os = "linux")]
    {
        let mut e = m.env;
        e.mount();
        assert_eq!(names(&e.mnt("タグあり/海")), ["a.png", "b.jpg"], "今の名前のまま見せる");
        assert_eq!(names(&e.mnt("タグあり/山")), ["B.JPG", "切れ.jpg", "印.jpg"]);
        assert_eq!(read_metadata(&e.src("b (2).jpg")).unwrap().names, ["海/b.jpg"]);
        assert_eq!(names(&e.mnt("タグなし")), ["直下.jxl"]);
        e.stop("-TERM");
    }
}

#[test]
fn 日本語の長いパスでも移行できる() {
    let m = Migrate { env: Env::deep() };
    m.put("風景/海 🌊/a.png", &simple(1), 1);
    // XMP が2つある画像は、ExifTool で書く
    let packet = xmp(&["古い"], false, "");
    m.put(
        "風景/二つ.jpg",
        &jpeg(640, 480, 2, 5000, &[jpeg_xmp(&packet), jpeg_xmp(&packet)]),
        2,
    );
    m.put("風景/壊れ.png", b"broken", 3);
    let before = snapshot(&m.old(""));
    m.ok(false);
    let shown = m.ok(true);
    assert!(shown.contains("検証: 3 枚中 3 枚が合格"), "{shown}");
    assert_eq!(
        m.result(),
        tags(&[("a.png", &["風景", "海 🌊"]), ("二つ.jpg", &["風景"])])
    );
    assert_eq!(snapshot(&m.old("")), before);
}

#[test]
fn 残すファイルの選び方() {
    let m = Migrate::new();
    let image = |before: &[Vec<u8>]| jpeg(8, 8, 1, 500, before);
    let subject = |tags: &[&str], extra: &str| jpeg_xmp(&xmp(tags, false, extra));
    // dc:subject がいくら多くても、量には数えない
    let creator = "<dc:creator><rdf:Seq><rdf:li>someone</rdf:li></rdf:Seq></dc:creator>";
    m.put("a/多いタグ.jpg", &image(&[subject(&["長いタグの名前"; 50], "")]), 1);
    m.put("b/作者.jpg", &image(&[subject(&[], creator)]), 5);
    // 量が同じなら古い方。Exif も量に数える
    let exif = |n: u8| {
        jpeg(
            9,
            9,
            2,
            500,
            &[jpeg_segment(0xE1, &[b"Exif\0\0", &vec![n; 300][..]].concat())],
        )
    };
    m.put("a/新しい.jpg", &exif(1), 8);
    m.put("b/古い.jpg", &exif(2), 7);
    m.put("c/なし.jpg", &jpeg(9, 9, 2, 500, &[]), 1);
    m.ok(false);
    m.ok(true);
    assert_eq!(
        m.result(),
        tags(&[("作者.jpg", &["a", "b"]), ("古い.jpg", &["a", "b", "c"])])
    );
}

#[test]
fn 対応表の指定() {
    let m = Migrate::new();
    for (i, f) in [
        "風景/海",
        "風景/山",
        "作品A/その他",
        "作品B/その他",
        "人物/直接",
        "不要",
        "不要/中",
        "表にない",
    ]
    .into_iter()
    .enumerate()
    {
        m.put(&format!("{f}/{i}.png"), &simple(i as u64), 1);
    }
    m.put("直下.png", &simple(99), 1);
    let shown = m.ok(false);
    assert!(shown.contains("その他 ← 作品A/その他、作品B/その他"), "{shown}");
    // 書き出した表に、警告と提案がある
    let map = fs::read_to_string(m.work("対応表.toml")).unwrap();
    assert!(
        map.contains("分けるなら \"joined\"\n\"作品A/その他\" = \"all\""),
        "{map}"
    );
    m.map(
        "[folders]\n'風景/海' = 'all'\n'風景/山' = 'leaf'\n'作品A/その他' = 'joined'\n'作品B/その他' = 'joined'\n\
         '人物/直接' = ['夏', '海']\n'不要' = 'exclude'\n'.' = ['整理前']\n'もうない' = 'leaf'\n",
    );
    let shown = m.ok(false);
    assert!(!shown.contains("混ざります"), "{shown}");
    assert!(shown.contains("対応表で除外した画像: 1 枚"), "{shown}");
    assert!(shown.contains("もうない"), "{shown}");
    assert!(
        shown.contains("対応表にないフォルダ（既定の決め方を使います）: 2 件"),
        "{shown}"
    );
    m.ok(true);
    assert_eq!(
        m.result(),
        tags(&[
            ("0.png", &["風景", "海"]),
            ("1.png", &["山"]),
            ("2.png", &["作品A_その他"]),
            ("3.png", &["作品B_その他"]),
            ("4.png", &["夏", "海"]),
            ("6.png", &["不要", "中"]),
            ("7.png", &["表にない"]),
            ("直下.png", &["整理前"]),
        ])
    );
}

#[test]
fn 実行できない計画は始めない() {
    let m = Migrate::new();
    m.put(&format!("{BAD}/1.png"), &simple(1), 1);
    m.put("タグなし/2.png", &simple(2), 1);
    let shown = m.ok(false);
    assert!(shown.contains(&format!("{BAD} をタグにできません")), "{shown}");
    assert!(shown.contains("タグなし をタグにできません"), "{shown}");
    assert!(m.fails(true).contains("実行しません"));
    m.map(&format!("[folders]\n'{BAD}' = 'al'\n"));
    assert!(m.fails(true).contains("対応表.toml に誤りがあります"));
    m.map(&format!("[folders]\n'{BAD}' = ['a-b']\n'タグなし' = []\n"));
    // 空でないフォルダには書かない
    fs::write(m.new_dir("既にある.txt"), "x").unwrap();
    assert!(m.fails(true).contains("空ではありません"));
    assert_eq!(names(&m.new_dir("")), ["既にある.txt"]);
    fs::remove_file(m.new_dir("既にある.txt")).unwrap();
    m.ok(true);
    assert_eq!(m.result(), tags(&[("1.png", &["a-b"]), ("2.png", &[])]));
}

#[test]
fn 対応表を確かめる前と空き容量が足りないときは始めない() {
    let m = Migrate::new();
    m.put("a/1.png", &simple(1), 1);
    assert!(m.fails(true).contains("まだ実行しません"));
    // 中身のない巨大なファイル。長さ0の箱は、ファイルの最後まで続く
    let code = [&[0, 0, 0, 0][..], b"jxlc", &jxl_codestream(1, 100)].concat();
    m.put("a/巨大.jxl", &jxl_container(&[code]), 1);
    // Windows では、先に印を付けないと実際に容量を取ろうとする
    #[cfg(windows)]
    assert!(
        Command::new("fsutil")
            .args(["sparse", "setflag"])
            .arg(m.old("a/巨大.jxl"))
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::File::options()
        .write(true)
        .open(m.old("a/巨大.jxl"))
        .unwrap()
        .set_len(1 << 43)
        .unwrap();
    assert!(m.fails(true).contains("空き容量が足りません"));
    assert_eq!(names(&m.new_dir("")), Vec::<String>::new());
}

#[test]
fn 場所が重なる指定は拒否する() {
    let m = Migrate::new();
    m.put("a/1.png", &simple(1), 1);
    let run = |new: &Path, work: Option<&Path>| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_rusttagfs"));
        c.arg("migrate").arg(m.old("")).arg(new);
        common::isolate(&mut c, &m.path("data"));
        work.map(|w| c.arg("--work").arg(w));
        let out = c.output().unwrap();
        assert!(!out.status.success());
        text(&out)
    };
    let before = snapshot(&m.old(""));
    assert!(run(&m.old("新しい"), None).contains("互いに含まない"));
    assert!(run(&m.path(""), None).contains("互いに含まない"));
    assert!(run(&m.new_dir(""), Some(&m.old("計画"))).contains("互いに含まない"));
    assert_eq!(snapshot(&m.old("")), before);
}

#[test]
fn 途中で止めても続きから再開できる() {
    const COUNT: u64 = 400;
    #[cfg_attr(windows, allow(unused_mut))]
    let mut m = Migrate::new();
    for i in 0..COUNT {
        m.put(&format!("a/{i}.png"), &png(64, 64, i, 4096, &[]), i);
    }
    m.ok(false);
    let mut child = m
        .command(true)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let copied = || names(&m.new_dir("")).iter().filter(|n| !n.starts_with('.')).count();
    until("写し始める", || copied() > 5);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(copied() < COUNT as usize, "止める前に終わった");
    // 書きかけのものが残っていても、画像としては残らない
    // 本物の番号は使わない。置いた直後に止まると、写し終えた画像と同じ実体のことがあるため
    fs::write(m.new_dir(".rusttagfs-tmp-move-9999.png"), "書きかけ").unwrap();

    // 途中のものはマウントできない
    #[cfg(target_os = "linux")]
    assert!(
        m.env
            .fails(&m.new_dir(""), &m.env.mnt(""))
            .contains("移行が終わっていません")
    );
    // 計画が変わったら、混ぜない
    let map = fs::read(m.work("対応表.toml")).unwrap();
    m.map("[folders]\na = ['b']\n");
    assert!(m.fails(true).contains("今の計画が違います"));
    fs::write(m.work("対応表.toml"), map).unwrap();

    // 写し終えた画像は、書き直さない
    let done = snapshot(&m.new_dir(""));
    let shown = m.ok(true);
    assert!(shown.contains("前回の続き"), "{shown}");
    assert!(shown.contains("400 枚中 400 枚が合格"), "{shown}");
    let after = snapshot(&m.new_dir(""));
    let image = |p: &Path| p.extension().is_some_and(|e| e == "png") && !p.to_string_lossy().contains("-tmp-");
    assert!(done.iter().filter(|(p, _)| image(p)).all(|(p, v)| after[p] == *v));
    assert_eq!(m.result().len(), COUNT as usize);
    assert!(!names(&m.new_dir("")).iter().any(|n| n.contains("tmp")));
    #[cfg(target_os = "linux")]
    {
        m.env.mount();
        m.env.stop("-TERM");
    }
}

#[test]
fn 検証は壊れた画像と足りないタグを見つける() {
    let m = Migrate::new();
    m.put("a/1.png", &simple(1), 1);
    m.put("a/2.png", &simple(2), 1);
    m.put("a/3.png", &simple(3), 1);
    m.ok(false);
    m.ok(true);
    // 終わる前の状態に戻し、写した画像を壊す
    let work = m.new_dir(".rusttagfs");
    let mark = fs::read(work.join("migrated")).unwrap();
    fs::remove_file(work.join("migrated")).unwrap();
    fs::write(work.join("migrating"), mark).unwrap();
    let mut data = fs::read(m.new_dir("1.png")).unwrap();
    let at = data.len() - 30;
    data[at] ^= 1;
    fs::write(m.new_dir("1.png"), data).unwrap();
    fs::copy(m.old("a/2.png"), m.new_dir("2.png")).unwrap();
    let shown = m.fails(true);
    assert!(shown.contains("3 枚中 1 枚が合格"), "{shown}");
    assert!(shown.contains("a/1.png: 画像本体が一致しません"), "{shown}");
    assert!(shown.contains("a/2.png: タグが足りません"), "{shown}");
    assert!(work.join("migrating").exists(), "終わったことにしてはいけない");
    // 壊れたものを除けば、そこだけ写し直せる
    fs::remove_file(m.new_dir("1.png")).unwrap();
    fs::remove_file(m.new_dir("2.png")).unwrap();
    m.ok(true);
    assert_eq!(
        body_hash(&m.new_dir("1.png")).unwrap(),
        body_hash(&m.old("a/1.png")).unwrap()
    );
}
