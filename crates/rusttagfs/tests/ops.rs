//! 仮想フォルダでの操作（指示書4章）を、実際にマウントして確かめる。
#![cfg(target_os = "linux")]
#![allow(non_snake_case)]

mod common;

use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, UNIX_EPOCH};

use common::{Env, names};
use tagfs_meta::testimg::{jpeg, jpeg_xmp, jxl_codestream, png, png_chunk, png_xmp, xmp};
use tagfs_meta::{body_hash, read_metadata};

const PROMPT: &str = "<dc:source>1girl, 猫 &amp; 犬</dc:source>";

/// 種ごとに中身が違う PNG。プロンプトを XMP とテキストの両方に持つ。
fn image(seed: u64, tags: &[&str]) -> Vec<u8> {
    let text = png_chunk(b"tEXt", b"parameters\0prompt, seed 42");
    png(40, 30, seed, 8192, &[text, png_xmp(&xmp(tags, true, PROMPT), false)])
}

/// 元の画像のタグ。書き込みが終わった後（マウントを外した後）に呼ぶ。
fn tags(e: &Env, name: &str) -> Vec<String> {
    let m = read_metadata(&e.src(name)).unwrap();
    assert!(m.managed, "{name} に印がない");
    m.subjects
}

fn errno(r: std::io::Result<()>) -> i32 {
    r.unwrap_err().raw_os_error().unwrap()
}

/// 条件が成り立つまで待つ。名前の変更は、応答した後に別のスレッドからカーネルへ伝わるため。
fn until(what: &str, ok: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < limit, "{what}");
        std::thread::yield_now();
    }
}

/// `.trash/` の中のファイル。
fn trash(e: &Env) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for f in fs::read_dir(dir).into_iter().flatten() {
            let p = f.unwrap().path();
            if p.is_dir() { walk(&p, out) } else { out.push(p) }
        }
    }
    let mut out = Vec::new();
    walk(&e.src(".trash"), &mut out);
    out
}

#[test]
fn フォルダの作成と改名と削除() {
    let mut e = Env::new();
    e.write("a.png", &image(1, &["海", "空"]));
    e.write("b.png", &image(2, &["海"]));
    e.write(
        "c.jpg",
        &jpeg(64, 64, 3, 5000, &[jpeg_xmp(&xmp(&["空"], false, PROMPT))]),
    );
    let hashes = ["a.png", "b.png", "c.jpg"].map(|n| body_hash(&e.src(n)).unwrap());
    let before = fs::read(e.src("c.jpg")).unwrap();
    e.mount();
    let t = |n: &str| e.mnt(&format!("タグあり/{n}"));
    fs::create_dir(t("山🏔")).unwrap();
    assert_eq!(names(&t("山🏔")).len(), 0);
    assert_eq!(errno(fs::create_dir(t("海"))), libc_errno::EEXIST);
    assert_eq!(errno(fs::create_dir(t("a:b"))), libc_errno::EINVAL);
    assert_eq!(errno(fs::create_dir(e.mnt("x"))), libc_errno::EPERM);
    assert_eq!(errno(fs::create_dir(e.mnt(".Trash-1000"))), libc_errno::EPERM);
    assert_eq!(errno(fs::create_dir(t("海/x"))), libc_errno::EPERM);
    // 改名: 同名のタグがあれば拒否する。大文字小文字だけの変更はできる
    fs::create_dir(t("Sea")).unwrap();
    assert!(errno(fs::create_dir(t("sea"))) == libc_errno::EEXIST);
    fs::rename(t("Sea"), t("sea")).unwrap();
    assert!(fs::rename(t("海"), t("空")).is_err());
    assert!(fs::rename(t("海"), t("SEA")).is_err());
    fs::rename(t("海"), t("大海原")).unwrap();
    assert_eq!(names(&e.mnt("タグあり")), ["sea", "大海原", "山🏔", "空"]);
    assert_eq!(names(&t("大海原")), ["a.png", "b.png"]);
    assert!(!t("海").exists());
    // 削除: 中身があっても受け付け、画像は残る
    fs::remove_dir(t("大海原")).unwrap();
    fs::remove_dir(t("山🏔")).unwrap();
    assert_eq!(names(&e.mnt("タグあり")), ["sea", "空"]);
    assert_eq!(names(&e.mnt("タグなし")), ["b.png"]);
    assert_eq!(names(&t("空")), ["a.png", "c.jpg"]);
    assert_eq!(errno(fs::remove_dir(e.mnt("タグなし"))), libc_errno::EPERM);
    assert_eq!(errno(fs::remove_dir(e.mnt("タグあり"))), libc_errno::EPERM);
    e.stop("-TERM");
    assert_eq!(tags(&e, "a.png"), ["空"]);
    assert_eq!(tags(&e, "b.png"), [""; 0]);
    assert_eq!(
        fs::read(e.src("c.jpg")).unwrap(),
        before,
        "操作していない画像には触らない"
    );
    assert_eq!(
        ["a.png", "b.png", "c.jpg"].map(|n| body_hash(&e.src(n)).unwrap()),
        hashes
    );
    // 作った空のタグは、起動し直しても残る
    e.mount();
    assert_eq!(names(&e.mnt("タグあり")), ["sea", "空"]);
    e.stop("-TERM");
}

/// 使うエラー番号だけを定義する。
mod libc_errno {
    pub const EPERM: i32 = 1;
    pub const EEXIST: i32 = 17;
    pub const EINVAL: i32 = 22;
}

#[test]
fn 画像の移動() {
    let mut e = Env::new();
    for (i, n) in ["a", "b", "c", "d"].iter().enumerate() {
        e.write(&format!("{n}.png"), &image(i as u64 + 1, &["A", "残る"]));
    }
    e.write("free.jxl", &jxl_codestream(9, 5000));
    let all = ["a.png", "b.png", "c.png", "d.png", "free.jxl"];
    let hashes = all.map(|n| body_hash(&e.src(n)).unwrap());
    let prompt = |e: &Env, n: &str| fs::read(e.src(n)).unwrap().windows(15).any(|w| w == b"prompt, seed 42");
    e.mount();
    let m = |p: &str| e.mnt(p);
    fs::create_dir(m("タグあり/B")).unwrap();
    let time = |p: &str| fs::metadata(m(p)).unwrap().modified().unwrap();
    let old = (time("タグあり/A/a.png"), time("タグなし/free.jxl"));
    // タグA → タグB
    fs::rename(m("タグあり/A/a.png"), m("タグあり/B/a.png")).unwrap();
    // タグA → タグなし。ほかのタグが残るので、タグなしには現れない
    fs::rename(m("タグあり/A/b.png"), m("タグなし/b.png")).unwrap();
    until("タグなしに現れない", || !m("タグなし/b.png").exists());
    // 残るタグも外すと現れる
    fs::rename(m("タグあり/残る/b.png"), m("タグなし/b.png")).unwrap();
    assert!(m("タグなし/b.png").exists());
    // タグなし → タグB
    fs::rename(m("タグなし/free.jxl"), m("タグあり/B/free.jxl")).unwrap();
    // 移動と同時の改名
    fs::rename(m("タグあり/A/c.png"), m("タグあり/B/新しい名前.png")).unwrap();
    // 移動先に同じ画像がある
    fs::rename(m("タグあり/A/d.png"), m("タグあり/残る/d.png")).unwrap();
    assert_eq!(names(&m("タグあり/A")).len(), 0);
    assert_eq!(names(&m("タグあり/B")), ["a.png", "free.jxl", "新しい名前.png"]);
    assert_eq!(names(&m("タグあり/残る")), ["a.png", "d.png", "新しい名前.png"]);
    assert_eq!(names(&m("タグなし")), ["b.png"]);
    assert_eq!(
        (time("タグあり/B/a.png"), time("タグあり/B/free.jxl")),
        old,
        "見せる日時は変わらない"
    );
    // 移動した直後に開いても、書き終えた中身が正しい大きさで読める
    let data = fs::read(m("タグあり/B/free.jxl")).unwrap();
    assert_eq!(data, fs::read(e.src("free.jxl")).unwrap());
    assert_eq!(read_metadata(&m("タグあり/B/free.jxl")).unwrap().subjects, ["B"]);
    e.stop("-TERM");
    assert!(!e.src("c.png").exists());
    let now = ["a.png", "b.png", "新しい名前.png", "d.png", "free.jxl"];
    assert_eq!(now.map(|n| body_hash(&e.src(n)).unwrap()), hashes);
    assert_eq!(
        now.map(|n| tags(&e, n)),
        [vec!["残る", "B"], vec![], vec!["残る", "B"], vec!["残る"], vec!["B"]]
    );
    assert!(now[..4].iter().all(|n| {
        prompt(&e, n)
            && String::from_utf8(read_metadata(&e.src(n)).unwrap().xmp.unwrap())
                .unwrap()
                .contains("1girl, 猫")
    }));
}

#[test]
fn 画像の改名() {
    let mut e = Env::new();
    e.write("a.png", &image(1, &["A", "B"]));
    e.write("sub/b.png", &image(2, &["A"]));
    e.write("sub/x.png", &image(3, &["C"]));
    e.write("x.png", &image(4, &["C"]));
    e.mount();
    let m = |p: &str| e.mnt(p);
    assert_eq!(names(&m("タグあり/C")), ["x (2).png", "x.png"]);
    // ほかのフォルダの古い名前を、カーネルに覚えさせておく
    assert!(m("タグあり/B/a.png").exists());
    fs::rename(m("タグあり/A/a.png"), m("タグあり/A/猫.png")).unwrap();
    assert_eq!(names(&m("タグあり/A")), ["b.png", "猫.png"]);
    assert_eq!(names(&m("タグあり/B")), ["猫.png"]);
    assert!(m("タグあり/B/猫.png").exists());
    until("ほかのフォルダの古い名前が消える", || {
        !m("タグあり/B/a.png").exists()
    });
    assert!(
        e.src("猫.png").exists() && !e.src("a.png").exists(),
        "元の画像も改名する"
    );
    // 別の画像の名前へは、どのフォルダからも変えられない
    for (from, to) in [("A/b.png", "A/猫.png"), ("A/b.png", "C/x.png"), ("A/b.png", "A/x.png")] {
        let r = fs::rename(m(&format!("タグあり/{from}")), m(&format!("タグあり/{to}")));
        assert_eq!(errno(r), libc_errno::EEXIST, "{from} → {to}");
    }
    for to in ["b.jpg", "b", "b.txt", ".b.png", "folder.jpg"] {
        let r = fs::rename(m("タグあり/A/b.png"), m(&format!("タグあり/A/{to}")));
        assert_eq!(errno(r), libc_errno::EPERM, "{to}");
    }
    assert_eq!(names(&m("タグあり/A")), ["b.png", "猫.png"]);
    e.stop("-TERM");
    assert_eq!(tags(&e, "猫.png"), ["A", "B"]);
    // 改名した名前は、起動し直しても変わらない
    e.mount();
    assert_eq!(names(&e.mnt("タグあり/B")), ["猫.png"]);
    e.stop("-TERM");
}

#[test]
fn 画像の削除() {
    let mut e = Env::new();
    e.write("a.png", &image(1, &["A", "B"]));
    e.write("b.png", &image(2, &[]));
    let hashes = ["a.png", "b.png"].map(|n| body_hash(&e.src(n)).unwrap());
    e.mount();
    let m = |p: &str| e.mnt(p);
    fs::remove_file(m("タグあり/A/a.png")).unwrap();
    assert!(!m("タグあり/A/a.png").exists() && m("タグあり/B/a.png").exists() && !m("タグなし/a.png").exists());
    fs::remove_file(m("タグあり/B/a.png")).unwrap();
    assert!(m("タグなし/a.png").exists() && trash(&e).is_empty());
    let mut open = File::open(m("タグなし/b.png")).unwrap();
    fs::remove_file(m("タグなし/a.png")).unwrap();
    fs::remove_file(m("タグなし/b.png")).unwrap();
    // 開いている画像は、消した後も読める
    let mut data = Vec::new();
    open.read_to_end(&mut data).unwrap();
    assert_eq!(data, image(2, &[]));
    drop(open);
    assert_eq!(names(&m("タグなし")).len(), 0);
    assert!(!e.src("a.png").exists() && !e.src("b.png").exists());
    let mut files = trash(&e);
    files.sort_by_key(|p| p.to_string_lossy().rsplit('_').next().unwrap().to_owned());
    assert_eq!(files.iter().map(|p| body_hash(p).unwrap()).collect::<Vec<_>>(), hashes);
    let place = files[0]
        .strip_prefix(e.src(".trash"))
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        place.split('/').map(str::len).collect::<Vec<_>>(),
        [4, 2, 2, 32 + "_a.png".len()],
        "{place}"
    );
    // 移す前に、最新のタグを書き終えている
    assert_eq!(read_metadata(&files[0]).unwrap().subjects, [""; 0]);
    e.stop("-TERM");
}

#[test]
fn 全体を消しても画像は残る() {
    let mut e = Env::new();
    for i in 0..30 {
        e.write(
            &format!("{i}.png"),
            &image(i + 1, &["A", if i % 2 == 0 { "B" } else { "C" }]),
        );
    }
    e.mount();
    let run = |cmd: &str| {
        Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .current_dir(e.mnt(""))
            .output()
            .unwrap()
    };
    // `タグあり` と `タグなし` 自体は消せないので、失敗で終わる
    assert!(!run("rm -rf タグあり タグなし").status.success());
    assert_eq!(
        (names(&e.mnt("タグあり")).len(), names(&e.mnt("タグなし")).len()),
        (0, 0)
    );
    assert_eq!(trash(&e).len(), 30);
    e.stop("-TERM");
}

#[test]
fn コマンドで操作する() {
    let mut e = Env::new();
    e.write("a.png", &image(1, &["A"]));
    e.write("b.png", &image(2, &["A"]));
    e.mount();
    let run = |cmd: &str| {
        let out = Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .current_dir(e.mnt("タグあり"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{cmd}: {}", String::from_utf8_lossy(&out.stderr));
    };
    run("mkdir B && mv A/a.png B/ && mv A/b.png B/c.png && rmdir A");
    run("touch -d @1000000000 B/a.png && chmod 600 B/a.png");
    assert_eq!(
        fs::metadata(e.mnt("タグあり/B/a.png")).unwrap().modified().unwrap(),
        UNIX_EPOCH + Duration::from_secs(1_000_000_000)
    );
    run("cp B/a.png B/c.png ../../data/");
    run("rm B/c.png");
    // 外へコピーした画像にも、最新のタグが入っている
    assert_eq!(read_metadata(&e.dir.path().join("data/a.png")).unwrap().subjects, ["B"]);
    assert_eq!(names(&e.mnt("タグなし")), ["c.png"]);
    e.stop("-TERM");
    assert_eq!((tags(&e, "a.png"), tags(&e, "c.png")), (vec!["B".to_owned()], vec![]));
    assert_eq!(
        read_metadata(&e.src("a.png")).unwrap().image_date,
        Some(1_000_000_000_000_000_000)
    );
}

#[test]
fn 強制終了しても続きから書く() {
    let mut e = Env::new();
    let count = 200;
    for i in 0..count {
        e.write(&format!("{i:03}.png"), &image(i + 1, &["A"]));
    }
    let hashes: Vec<_> = (0..count)
        .map(|i| body_hash(&e.src(&format!("{i:03}.png"))).unwrap())
        .collect();
    e.mount();
    fs::rename(e.mnt("タグあり/A"), e.mnt("タグあり/B")).unwrap();
    e.kill();
    e.mount();
    assert_eq!(names(&e.mnt("タグあり")), ["B"]);
    assert_eq!(names(&e.mnt("タグあり/B")).len(), count as usize);
    e.stop("-TERM");
    for (i, h) in hashes.iter().enumerate() {
        let n = format!("{i:03}.png");
        assert_eq!(
            (tags(&e, &n), &body_hash(&e.src(&n)).unwrap()),
            (vec!["B".to_owned()], h)
        );
    }
    assert_eq!(names(&e.src("")).len(), count as usize, "一時ファイルが残っていない");
}

#[test]
fn 書けない画像は次の起動で書く() {
    let mut e = Env::new();
    e.write("ro/a.png", &image(1, &["A"]));
    let before = fs::read(e.src("ro/a.png")).unwrap();
    let mode = |m| fs::set_permissions(e.src("ro"), fs::Permissions::from_mode(m)).unwrap();
    mode(0o555);
    e.mount();
    fs::rename(e.mnt("タグあり/A"), e.mnt("タグあり/B")).unwrap();
    assert_eq!(
        fs::read(e.mnt("タグあり/B/a.png")).unwrap(),
        before,
        "書けなくても読める"
    );
    e.stop("-TERM");
    e.mount();
    assert_eq!(names(&e.mnt("タグあり/B")), ["a.png"]);
    e.stop("-TERM");
    assert_eq!(fs::read(e.src("ro/a.png")).unwrap(), before);
    fs::set_permissions(e.src("ro"), fs::Permissions::from_mode(0o755)).unwrap();
    e.mount();
    e.stop("-TERM");
    assert_eq!(tags(&e, "ro/a.png"), ["B"]);
}

#[test]
fn 同時に操作しながら読む() {
    let mut e = Env::new();
    let count = 6u64;
    let hashes: Vec<_> = (0..count)
        .map(|i| {
            let n = format!("{i}.png");
            e.write(
                &n,
                &png(400, 300, i + 1, 8192, &[png_xmp(&xmp(&["A"], true, PROMPT), false)]),
            );
            body_hash(&e.src(&n)).unwrap()
        })
        .collect();
    e.mount();
    fs::create_dir(e.mnt("タグあり/とても長い名前のタグ")).unwrap();
    let e = &mut e;
    std::thread::scope(|s| {
        for i in 0..count {
            let (e, hash) = (&*e, hashes[i as usize]);
            s.spawn(move || {
                let at = |t: &str| e.mnt(&format!("タグあり/{t}/{i}.png"));
                let (a, b) = (at("A"), at("とても長い名前のタグ"));
                for n in 0..40 {
                    let (from, to) = if n % 2 == 0 { (&a, &b) } else { (&b, &a) };
                    fs::rename(from, to).unwrap();
                    // 書き込みで大きさが変わっても、途中で切れたり混ざったりしない
                    assert_eq!(body_hash(to).unwrap(), hash, "{i} の {n} 回目");
                    let tag = to.parent().unwrap().file_name().unwrap().to_str().unwrap();
                    assert_eq!(read_metadata(to).unwrap().subjects, [tag]);
                    assert_eq!(fs::read(to).unwrap().len() as u64, fs::metadata(to).unwrap().len());
                }
            });
        }
        // 同じ画像を、別のスレッドからも読み続ける
        for _ in 0..2 {
            let e = &*e;
            s.spawn(move || {
                for n in 0..200 {
                    let path = e.mnt(&format!("タグあり/A/{}.png", n % count));
                    if let Ok(data) = fs::read(path) {
                        assert_eq!(&data[data.len() - 8..data.len() - 4], b"IEND");
                    }
                }
            });
        }
    });
    e.stop("-TERM");
    for i in 0..count {
        assert_eq!(tags(e, &format!("{i}.png")), ["A"]);
    }
}
