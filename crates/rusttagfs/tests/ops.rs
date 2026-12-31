//! 仮想フォルダでの操作（指示書4章）を、実際にマウントして確かめる。
#![allow(non_snake_case)]

mod common;

use std::fs::{self, File};
use std::io::Read;
#[cfg(not(windows))]
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

use common::{Env, errno, log, names, trash, until};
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
    assert_eq!(errno(fs::create_dir(t("海"))), code::EEXIST);
    assert_eq!(errno(fs::create_dir(t("a:b"))), code::EINVAL);
    assert_eq!(errno(fs::create_dir(t(&"長".repeat(65)))), code::EINVAL);
    assert_eq!(errno(fs::create_dir(e.mnt("x"))), code::EACCES);
    assert_eq!(errno(fs::create_dir(e.mnt(".Trash-1000"))), code::EACCES);
    assert_eq!(errno(fs::create_dir(t("海/x"))), code::EPERM);
    // 改名: 同名のタグがあれば拒否する。大文字小文字だけの変更はできる
    fs::create_dir(t("Sea")).unwrap();
    assert!(errno(fs::create_dir(t("sea"))) == code::EEXIST);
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
    assert_eq!(errno(fs::remove_dir(e.mnt("タグなし"))), code::EACCES);
    assert_eq!(errno(fs::remove_dir(e.mnt("タグあり"))), code::EACCES);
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
#[cfg(not(windows))]
mod code {
    pub const EPERM: i32 = 1;
    /// 直下は読み取り専用に見せるので、カーネルが断る
    pub const EACCES: i32 = 13;
    pub const EEXIST: i32 = 17;
    pub const EINVAL: i32 = 22;
}

/// 同じ意味の Windows のエラー番号。
#[cfg(windows)]
mod code {
    pub const EPERM: i32 = 5;
    pub const EACCES: i32 = 5;
    pub const EEXIST: i32 = 183;
    pub const EINVAL: i32 = 123;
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
    assert_eq!(
        names(&m("タグあり/残る")),
        ["a.png", "c.png", "d.png"],
        "ほかのタグでの名前は変えない"
    );
    assert_eq!(names(&m("タグなし")), ["b.png"]);
    assert_eq!(
        (time("タグあり/B/a.png"), time("タグあり/B/free.jxl")),
        old,
        "見せる日時は変わらない"
    );
    // 移動した直後に開いても、書き終えた中身が正しい大きさで読める
    let data = fs::read(m("タグあり/B/free.jxl")).unwrap();
    assert_eq!(data, fs::read(e.src("B/free.jxl")).unwrap());
    assert_eq!(read_metadata(&m("タグあり/B/free.jxl")).unwrap().subjects, ["B"]);
    e.stop("-TERM");
    // 前からタグのある画像は動かさず、初めてタグの付いた画像だけを、そのタグのフォルダへ移す
    let now = ["a.png", "b.png", "c.png", "d.png", "B/free.jxl"];
    assert_eq!(read_metadata(&e.src("c.png")).unwrap().names, ["B/新しい名前.png"]);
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
    e.write("free.png", &image(5, &[]));
    let body = body_hash(&e.src("a.png")).unwrap();
    e.mount();
    let m = |p: &str| e.mnt(p);
    let shift = |from: &str, to: &str| fs::rename(m(&format!("タグあり/{from}")), m(&format!("タグあり/{to}")));
    assert_eq!(names(&m("タグあり/C")), ["x (2).png", "x.png"]);
    // タグのフォルダでの改名は、そのタグでの名前だけを変える
    shift("A/a.png", "A/猫.png").unwrap();
    until("古い名前が消える", || !m("タグあり/A/a.png").exists());
    assert_eq!(names(&m("タグあり/A")), ["b.png", "猫.png"]);
    assert_eq!(names(&m("タグあり/B")), ["a.png"]);
    assert!(e.src("a.png").exists(), "実ファイルの名前は変えない");
    // 同じフォルダにある別の画像の名前へは変えられない。ほかのフォルダにあるだけならよい
    for (from, to) in [("A/b.png", "A/猫.png"), ("A/b.png", "C/x.png")] {
        // Windows では「置き換える」指定での改名になるので、その場合の答えが返る
        let want = if cfg!(windows) { code::EPERM } else { code::EEXIST };
        assert_eq!(errno(shift(from, to)), want, "{from} → {to}");
    }
    shift("A/b.png", "A/x.png").unwrap();
    for to in ["b.jpg", "b", "b.txt", ".b.png", "folder.jpg"] {
        assert_eq!(errno(shift("A/x.png", &format!("A/{to}"))), code::EPERM, "{to}");
    }
    // 名前は移動先へ引き継ぐ。`タグなし` へ移すと、実ファイルの名前に戻る
    shift("A/猫.png", "D/猫.png").unwrap_err();
    fs::create_dir(m("タグあり/D")).unwrap();
    shift("A/猫.png", "D/猫.png").unwrap();
    shift("B/a.png", "B/犬.png").unwrap();
    fs::rename(m("タグあり/A/x.png"), m("タグなし/x.png")).unwrap();
    assert_eq!(names(&m("タグなし")), ["b.png", "free.png"]);
    // タグを改名しても、名前は残る
    fs::rename(m("タグあり/D"), m("タグあり/E")).unwrap();
    assert_eq!(names(&m("タグあり/E")), ["猫.png"]);
    // `タグなし` での改名は、実ファイルの名前を変える
    fs::rename(m("タグなし/free.png"), m("タグなし/自由.png")).unwrap();
    assert!(e.src("自由.png").exists() && !e.src("free.png").exists());
    let r = fs::rename(m("タグなし/b.png"), m("タグなし/自由.png"));
    assert!(r.is_err() && e.src("sub/b.png").exists());
    e.stop("-TERM");
    assert_eq!(tags(&e, "a.png"), ["B", "E"]);
    let mut found = read_metadata(&e.src("a.png")).unwrap().names;
    found.sort();
    assert_eq!(found, ["B/犬.png", "E/猫.png"]);
    assert_eq!(body_hash(&e.src("a.png")).unwrap(), body, "画像は変わらない");
    assert!(read_metadata(&e.src("sub/b.png")).unwrap().names.is_empty());
    let shown = |e: &Env| ["B", "C", "E"].map(|t| names(&e.mnt(&format!("タグあり/{t}"))));
    let want = [vec!["犬.png"], vec!["x (2).png", "x.png"], vec!["猫.png"]];
    // 付けた名前は、起動し直しても、DB を失っても変わらない
    e.mount();
    assert_eq!(shown(&e), want);
    e.stop("-TERM");
    fs::remove_dir_all(e.src(".rusttagfs")).unwrap();
    e.mount();
    assert_eq!(shown(&e), want);
    assert_eq!(names(&e.mnt("タグなし")), ["b.png", "自由.png"]);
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
    // Windows では、開いている画像は閉じられたときに消える。その確認は別のテストで行う
    let open = cfg!(not(windows)).then(|| File::open(m("タグなし/b.png")).unwrap());
    fs::remove_file(m("タグなし/a.png")).unwrap();
    fs::remove_file(m("タグなし/b.png")).unwrap();
    // 開いている画像は、消した後も読める
    if let Some(mut open) = open {
        let mut data = Vec::new();
        open.read_to_end(&mut data).unwrap();
        assert_eq!(data, image(2, &[]));
    }
    assert_eq!(names(&m("タグなし")).len(), 0);
    assert!(!e.src("a.png").exists() && !e.src("b.png").exists());
    let mut files = trash(&e);
    files.sort_by_key(|p| p.to_string_lossy().rsplit(['_', '/']).next().unwrap().to_owned());
    assert_eq!(files.iter().map(|p| body_hash(p).unwrap()).collect::<Vec<_>>(), hashes);
    if cfg!(windows) {
        // OSのゴミ箱を使えないときの置き場所
        let place = files[0].strip_prefix(e.src(".trash")).unwrap();
        let place = place.to_str().unwrap().replace('\\', "/");
        assert_eq!(
            place.split('/').map(str::len).collect::<Vec<_>>(),
            [4, 2, 2, 32 + "_a.png".len()],
            "{place}"
        );
    } else {
        assert!(!e.src(".trash").exists());
        let info = fs::read_to_string(e.dir.path().join("data/Trash/info/a.png.trashinfo")).unwrap();
        // ゴミ箱から、元フォルダの元の場所へ戻せる
        let path = info.lines().find_map(|l| l.strip_prefix("Path=")).unwrap();
        assert_eq!(
            std::path::Path::new(path),
            e.src("").canonicalize().unwrap().join("a.png")
        );
        fs::rename(&files[0], path).unwrap();
        until("戻した画像が見える", || m("タグなし/a.png").exists());
        fs::rename(path, &files[0]).unwrap();
    }
    assert!(common::files(&e, ".rusttagfs/staging").is_empty(), "予備は残さない");
    // 移す前に、最新のタグを書き終えている
    assert_eq!(read_metadata(&files[0]).unwrap().subjects, [""; 0]);
    e.stop("-TERM");
    assert_eq!(log(&e).contains("b.png をゴミ箱へ移しました"), cfg!(not(windows)));
}

#[cfg(not(windows))]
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

#[cfg(not(windows))]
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
    assert!(e.dir.path().join("data/c.png").exists(), "見えていた名前で取り出せる");
    assert_eq!(names(&e.mnt("タグなし")), ["b.png"], "実ファイルの名前に戻る");
    e.stop("-TERM");
    assert_eq!((tags(&e, "a.png"), tags(&e, "b.png")), (vec!["B".to_owned()], vec![]));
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
    let left = names(&e.src("")).into_iter().filter(|n| n != ".rusttagfs").count();
    assert_eq!(left, count as usize, "一時ファイルが残っていない");
}

#[cfg(not(windows))]
#[test]
fn 書けない画像は次の起動で書く() {
    use std::os::unix::fs::PermissionsExt;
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
                    let subjects = read_metadata(to).unwrap().subjects;
                    // ほかで開かれている間は書き換えないので、そのときは前のタグのまま読める
                    assert!(i < 3 || subjects == [tag], "{i} の {n} 回目: {subjects:?}");
                    assert_eq!(fs::read(to).unwrap().len() as u64, fs::metadata(to).unwrap().len());
                }
            });
        }
        // 同じ画像を、別のスレッドからも読み続ける
        for _ in 0..2 {
            let e = &*e;
            s.spawn(move || {
                for n in 0..200 {
                    let path = e.mnt(&format!("タグあり/A/{}.png", n % 3));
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

/// エクスプローラーやほかのソフトが使う、Windows の開き方と動かし方で確かめる。
#[cfg(windows)]
mod windows_only {
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    use std::process::Command;

    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_DELETE_ON_CLOSE, MOVE_FILE_FLAGS, MOVEFILE_REPLACE_EXISTING, MoveFileExW,
    };
    use windows::core::HSTRING;

    use super::*;

    const DELETE: u32 = 0x0001_0000;

    fn open(path: &Path, access: u32, flags: u32) -> std::io::Result<File> {
        File::options()
            .access_mode(access)
            .custom_flags(flags | FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(path)
    }

    /// 移動か改名。失敗したらエラー番号を返す。
    fn shift(from: &Path, to: &Path, replace: bool) -> Result<(), i32> {
        let flags = if replace {
            MOVEFILE_REPLACE_EXISTING
        } else {
            MOVE_FILE_FLAGS(0)
        };
        // SAFETY: 渡す文字列は、呼び出しが終わるまで有効
        unsafe { MoveFileExW(&HSTRING::from(from), &HSTRING::from(to), flags) }.map_err(|e| e.code().0 & 0xFFFF)
    }

    #[test]
    fn 削除の権限で開いて閉じるだけでは消えない() {
        let mut e = Env::new();
        e.write("a.png", &image(1, &["A"]));
        e.write("b.png", &image(2, &[]));
        e.mount();
        let all = [
            "タグあり",
            "タグなし",
            "タグあり/A",
            "タグあり/A/a.png",
            "タグなし/b.png",
        ];
        for p in all {
            drop(open(&e.mnt(p), DELETE, 0).unwrap());
            drop(open(&e.mnt(p), DELETE | 0x8000_0000, 0).unwrap());
            assert!(e.mnt(p).exists(), "{p}");
        }
        assert_eq!(names(&e.mnt("タグあり/A")), ["a.png"]);
        assert_eq!(names(&e.mnt("タグなし")), ["b.png"]);
        e.stop("");
        assert!(trash(&e).is_empty());
        assert_eq!(read_metadata(&e.src("a.png")).unwrap().subjects, ["A"]);
    }

    #[test]
    fn 閉じたら消す指定での削除() {
        let mut e = Env::new();
        e.write("a.png", &image(1, &["A", "B"]));
        e.write("b.png", &image(2, &[]));
        e.write("c.png", &image(3, &["B"]));
        e.mount();
        let gone = |p: &str| drop(open(&e.mnt(p), DELETE, FILE_FLAG_DELETE_ON_CLOSE.0).unwrap());
        // 消せないフォルダは、開くときに断る
        for p in ["", "タグあり", "タグなし"] {
            let r = open(&e.mnt(p), DELETE, FILE_FLAG_DELETE_ON_CLOSE.0);
            assert_eq!(errno(r.map(drop)), code::EPERM, "{p}");
        }
        // エクスプローラーは、画像をこの方法で消す
        gone("タグあり/A/a.png");
        assert_eq!(names(&e.mnt("タグあり/A")).len(), 0);
        assert_eq!(names(&e.mnt("タグあり/B")), ["a.png", "c.png"]);
        gone("タグなし/b.png");
        assert_eq!(trash(&e).len(), 1);
        // 中身のあるフォルダは、画像を残してタグだけが外れる
        fs::remove_dir(e.mnt("タグあり/B")).unwrap();
        assert_eq!(names(&e.mnt("タグなし")), ["a.png", "c.png"]);
        e.stop("");
        assert_eq!((tags(&e, "a.png").len(), tags(&e, "c.png").len()), (0, 0));
    }

    #[test]
    fn 開いている画像は閉じたときに消える() {
        let mut e = Env::new();
        let data = image(1, &[]);
        e.write("a.png", &data);
        e.mount();
        let mut open = File::open(e.mnt("タグなし/a.png")).unwrap();
        fs::remove_file(e.mnt("タグなし/a.png")).unwrap();
        let mut got = Vec::new();
        open.read_to_end(&mut got).unwrap();
        assert!(got == data);
        assert!(trash(&e).is_empty());
        drop(open);
        until("閉じた後に消える", || trash(&e).len() == 1);
        assert_eq!(names(&e.mnt("タグなし")).len(), 0);
        e.stop("");
    }

    #[test]
    fn 同じ名前のある場所への移動() {
        let mut e = Env::new();
        e.write("a.png", &image(1, &["A", "B"]));
        e.write("b.png", &image(2, &["A"]));
        e.write("c.png", &image(3, &["B"]));
        e.write("d.png", &image(4, &["A", "B"]));
        e.mount();
        let t = |p: &str| e.mnt(&format!("タグあり/{p}"));
        // 同じ画像なら、「置き換えますか」と尋ねさせずに成功させる
        shift(&t("A/a.png"), &t("B/a.png"), false).unwrap();
        shift(&t("A/d.png"), &t("B/d.png"), true).unwrap();
        assert_eq!(names(&t("A")), ["b.png"]);
        assert_eq!(names(&t("B")), ["a.png", "c.png", "d.png"]);
        // 別の画像なら、「置き換える」と答えても断る
        assert_eq!(shift(&t("A/b.png"), &t("B/c.png"), false), Err(code::EEXIST));
        assert_eq!(shift(&t("A/b.png"), &t("B/c.png"), true), Err(code::EPERM));
        assert_eq!(shift(&t("A"), &t("B"), true), Err(code::EPERM));
        assert_eq!((names(&t("A")), names(&t("B")).len()), (vec!["b.png".to_owned()], 3));
        e.stop("");
        assert!(trash(&e).is_empty());
        assert_eq!(tags(&e, "a.png"), ["B"]);
    }

    #[test]
    fn 大文字小文字だけの改名() {
        let mut e = Env::new();
        e.write("a.png", &image(1, &["Sky"]));
        e.mount();
        fs::rename(e.mnt("タグあり/SKY/A.PNG"), e.mnt("タグあり/sky/A.png")).unwrap();
        assert_eq!(names(&e.mnt("タグあり/Sky")), ["A.png"]);
        assert_eq!(names(&e.src("")).last().unwrap(), "a.png", "実ファイルの名前は変えない");
        fs::rename(e.mnt("タグあり/sky"), e.mnt("タグあり/SKY")).unwrap();
        assert_eq!(names(&e.mnt("タグあり")), ["SKY"]);
        e.stop("");
        assert_eq!(tags(&e, "a.png"), ["SKY"]);
        assert_eq!(read_metadata(&e.src("a.png")).unwrap().names, ["SKY/A.png"]);
    }

    #[test]
    fn 作れない場所と変えられないフォルダ() {
        let mut e = Env::new();
        e.write("a.png", &image(1, &["A"]));
        e.mount();
        for p in ["$RECYCLE.BIN", "x", "タグなし/x", "タグあり/A/x"] {
            assert_eq!(errno(fs::create_dir(e.mnt(p))), code::EPERM, "{p}");
        }
        for p in ["MSI1.tmp", "a.png", "タグあり/a.png", "タグあり/desktop.ini"] {
            assert_eq!(errno(fs::write(e.mnt(p), b"x")), code::EPERM, "{p}");
        }
        for (from, to) in [
            ("タグあり", "x"),
            ("タグなし", "タグあり/x"),
            ("タグあり/A", "A"),
            ("タグあり/A", "タグなし/A"),
            ("タグあり/A/a.png", "a.png"),
            ("タグあり/A/a.png", "タグあり/a.png"),
        ] {
            let r = fs::rename(e.mnt(from), e.mnt(to));
            assert_eq!(errno(r), code::EPERM, "{from} → {to}");
        }
        for p in ["タグあり", "タグなし"] {
            assert_eq!(errno(fs::remove_dir(e.mnt(p))), code::EPERM, "{p}");
        }
        assert_eq!(names(&e.mnt("タグあり/A")), ["a.png"]);
        e.stop("");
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
        for d in ["タグあり", "タグなし"] {
            let _ = Command::new("cmd")
                .args(["/c", "rd", "/s", "/q", d])
                .current_dir(e.mnt(""))
                .output()
                .unwrap();
        }
        assert_eq!(
            (names(&e.mnt("タグあり")).len(), names(&e.mnt("タグなし")).len()),
            (0, 0)
        );
        assert_eq!(trash(&e).len(), 30);
        e.stop("");
    }

    #[test]
    fn 日時と属性の変更() {
        let mut e = Env::new();
        e.write("a.png", &image(1, &["A"]));
        e.mount();
        let a = e.mnt("タグあり/A/a.png");
        let time = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        // FILE_WRITE_ATTRIBUTES
        open(&a, 0x100, 0).unwrap().set_modified(time).unwrap();
        assert_eq!(fs::metadata(&a).unwrap().modified().unwrap(), time);
        // IrfanView は、消す前に属性を変える。失敗させない
        let mut p = fs::metadata(&a).unwrap().permissions();
        p.set_readonly(true);
        fs::set_permissions(&a, p).unwrap();
        fs::remove_file(&a).unwrap();
        assert_eq!(fs::metadata(e.mnt("タグなし/a.png")).unwrap().modified().unwrap(), time);
        e.stop("");
        let m = read_metadata(&e.src("a.png")).unwrap();
        assert_eq!(m.image_date, Some(1_000_000_000_000_000_000));
    }

    #[test]
    fn 書けない画像は次の起動で書く() {
        let mut e = Env::new();
        e.write("a.png", &image(1, &["A"]));
        // 削除を共有せずに開かれていると、差し替えられない
        let busy = File::options().read(true).share_mode(1).open(e.src("a.png")).unwrap();
        e.mount();
        fs::rename(e.mnt("タグあり/A"), e.mnt("タグあり/B")).unwrap();
        assert!(
            fs::read(e.mnt("タグあり/B/a.png")).unwrap() == image(1, &["A"]),
            "書けなくても読める"
        );
        e.stop("");
        drop(busy);
        e.mount();
        assert_eq!(names(&e.mnt("タグあり")), ["B"]);
        e.stop("");
        assert_eq!(tags(&e, "a.png"), ["B"]);
    }

    #[test]
    fn 開いている間にタグが変わっても大きさと中身が合う() {
        let mut e = Env::new();
        e.write("a.png", &image(1, &["A", "B"]));
        e.mount();
        // 開いただけで、まだ読んでいない
        let mut open = File::open(e.mnt("タグあり/A/a.png")).unwrap();
        let size = open.metadata().unwrap().len();
        fs::create_dir(e.mnt("タグあり/とても長い名前のタグ")).unwrap();
        fs::rename(e.mnt("タグあり/B/a.png"), e.mnt("タグあり/とても長い名前のタグ/a.png")).unwrap();
        fs::remove_file(e.mnt("タグあり/とても長い名前のタグ/a.png")).unwrap();
        let mut data = Vec::new();
        open.read_to_end(&mut data).unwrap();
        assert_eq!(size, data.len() as u64);
        assert!(data == image(1, &["A", "B"]));
        drop(open);
        until("閉じた後に書かれる", || {
            read_metadata(&e.src("a.png")).is_ok_and(|m| m.subjects == ["A"])
        });
        e.stop("");
    }
}
