//! 取り込み・仮想フォルダ内コピー・上書き保存（指示書4章と5章）を、実際にマウントして確かめる。
#![cfg(target_os = "linux")]
#![allow(non_snake_case)]

mod common;

use std::fs::{self, File};
use std::io::{Read, Seek, Write};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{Env, errno, files, names, trash, until};
use tagfs_meta::testimg::{
    jpeg, jpeg_xmp, jxl_box, jxl_codestream, jxl_container, noise, png, png_chunk, png_xmp, xmp,
};
use tagfs_meta::{body_hash, read_metadata};

const EIO: i32 = 5;
const EPERM: i32 = 1;
const EEXIST: i32 = 17;
const PROMPT: &str = "<dc:source>1girl, 猫 &amp; 犬</dc:source>";

/// 種ごとに中身が違う PNG。プロンプトを XMP とテキストの両方に持つ。
fn image(seed: u64, tags: &[&str]) -> Vec<u8> {
    let text = png_chunk(b"tEXt", b"parameters\0prompt, seed 42");
    png(40, 30, seed, 8192, &[text, png_xmp(&xmp(tags, true, PROMPT), false)])
}

fn hash(data: &[u8]) -> [u8; 32] {
    let f = tempfile::NamedTempFile::new().unwrap();
    fs::write(f.path(), data).unwrap();
    body_hash(f.path()).unwrap().unwrap()
}

fn file_hash(path: PathBuf) -> [u8; 32] {
    body_hash(&path).unwrap().unwrap()
}

fn tags(e: &Env, name: &str) -> Vec<String> {
    let m = read_metadata(&e.src(name)).unwrap();
    assert!(m.managed, "{name} に印がない");
    m.subjects
}

fn failed(e: &Env) -> Vec<PathBuf> {
    files(e, ".rusttagfs/failed")
}

/// `.rusttagfs/staging/` に何も残っていないこと。
fn staged(e: &Env) -> usize {
    files(e, ".rusttagfs/staging").len()
}

/// 元フォルダの直下の画像。
fn sources(e: &Env) -> Vec<String> {
    names(&e.src("")).into_iter().filter(|n| !n.starts_with('.')).collect()
}

/// マウント先で、シェルのコマンドを実行する。`$O` は外のフォルダ。
fn sh(e: &Env, cmd: &str) -> bool {
    let out = Command::new("sh")
        .args(["-c", cmd])
        .current_dir(e.mnt("タグあり"))
        .env("O", e.dir.path().join("data"))
        .env("N", e.mnt("タグなし"))
        .output()
        .unwrap();
    out.status.success()
}

fn outside(e: &Env, name: &str) -> PathBuf {
    e.dir.path().join("data").join(name)
}

/// 仮想フォルダ `A` と `B` と、画像 `a.png`（A・残る）、`free.png`（タグなし）がある状態。
fn setup() -> Env {
    let mut e = Env::new();
    e.write("a.png", &image(1, &["A", "残る"]));
    e.write("free.png", &image(2, &[]));
    e.mount();
    fs::create_dir(e.mnt("タグあり/B")).unwrap();
    e
}

#[test]
fn 外から取り込む() {
    let mut e = setup();
    let raw = jxl_codestream(7, 5000);
    let old = UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    let data = [
        ("n.png", image(10, &["元のタグ", "a:b"])),
        (
            "n.jpg",
            jpeg(64, 64, 11, 700_000, &[jpeg_xmp(&xmp(&["x"], false, PROMPT))]),
        ),
        ("n.jxl", raw),
        ("猫🐈.png", image(12, &[])),
    ];
    for (n, d) in &data {
        fs::write(outside(&e, n), d).unwrap();
        File::options()
            .write(true)
            .open(outside(&e, n))
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    assert!(sh(
        &e,
        "cp $O/n.png B/ && cp -p $O/n.jpg B/ && cp $O/n.jxl \"$N/\" && mv $O/猫🐈.png B/"
    ));
    // 閉じた直後の確認・権限・日時の設定が通る
    assert!(sh(
        &e,
        "stat B/n.png && chmod 644 B/n.png && touch -d @1400000000 B/n.png && cat B/n.png >/dev/null"
    ));
    assert_eq!(names(&e.mnt("タグあり/B")), ["n.jpg", "n.png", "猫🐈.png"]);
    assert_eq!(names(&e.mnt("タグなし")), ["free.png", "n.jxl"]);
    assert_eq!(names(&e.mnt("タグあり")), ["A", "B", "残る"], "元のタグは引き継がない");
    let time = |p: &str| fs::metadata(e.mnt(p)).unwrap().modified().unwrap();
    assert_eq!(time("タグあり/B/n.jpg"), old);
    assert_eq!(time("タグあり/B/猫🐈.png"), old);
    assert_eq!(
        time("タグあり/B/n.png"),
        UNIX_EPOCH + Duration::from_secs(1_400_000_000)
    );
    assert!(time("タグなし/n.jxl") > SystemTime::now() - Duration::from_secs(60));
    e.stop("-TERM");
    assert_eq!(
        sources(&e),
        ["a.png", "free.png", "n.jpg", "n.jxl", "n.png", "猫🐈.png"]
    );
    for (n, d) in &data {
        assert_eq!(file_hash(e.src(n)), hash(d), "{n}");
    }
    assert_eq!(
        ["n.png", "n.jpg", "n.jxl", "猫🐈.png"].map(|n| tags(&e, n)),
        [vec!["B"], vec!["B"], vec![], vec!["B"]]
    );
    let x = String::from_utf8(read_metadata(&e.src("n.jpg")).unwrap().xmp.unwrap()).unwrap();
    assert!(x.contains("1girl, 猫"));
    assert_eq!((failed(&e).len(), staged(&e), trash(&e).len()), (0, 0, 0));
}

#[test]
fn 書き込み中のファイルが見える() {
    let mut e = setup();
    let data = image(20, &[]);
    let path = e.mnt("タグあり/B/w.png");
    let mut f = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    assert!(names(&e.mnt("タグあり/B")).contains(&"w.png".to_owned()));
    f.write_all(&data[..3000]).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), 3000);
    assert_eq!(fs::read(&path).unwrap(), data[..3000]);
    f.write_all(&data[3000..]).unwrap();
    // 名前もフォルダも、書いている途中で変えられる
    fs::rename(&path, e.mnt("タグあり/A/w2.png")).unwrap();
    f.rewind().unwrap();
    let mut back = Vec::new();
    f.read_to_end(&mut back).unwrap();
    assert!(back == data && sources(&e) == ["a.png", "free.png"]);
    drop(f);
    until("確定する", || e.src("w2.png").exists());
    assert_eq!(names(&e.mnt("タグあり/A")), ["a.png", "w2.png"]);
    e.stop("-TERM");
    assert_eq!(tags(&e, "w2.png"), ["A"]);
}

#[test]
fn 壊れた画像は閉じるときにエラーになり失われない() {
    let mut e = setup();
    let (p, j) = (image(30, &[]), jpeg(64, 64, 31, 200_000, &[]));
    let x = jxl_container(&[jxl_box(b"jxlc", &jxl_codestream(1, 5000))]);
    let part = jxl_container(&[jxl_box(b"jxlp", &[&[0; 4][..], &jxl_codestream(1, 5000)].concat())]);
    let bad: [(&str, &[u8]); 5] = [
        ("p.png", &p[..p.len() - 12]),
        ("j.jpg", &j[..j.len() - 2]),
        ("x.jxl", &x[..x.len() - 1]),
        ("part.jxl", &part),
        ("text.png", b"hello"),
    ];
    for (n, d) in bad {
        fs::write(outside(&e, n), d).unwrap();
        // 閉じるときに失敗するので、mv は元を消さない
        assert!(!sh(&e, &format!("mv $O/{n} B/")), "{n}");
        assert!(outside(&e, n).exists(), "{n}");
    }
    until("failed へ移る", || failed(&e).len() == bad.len());
    let mut kept: Vec<_> = failed(&e).iter().map(|p| fs::read(p).unwrap()).collect();
    let mut want: Vec<_> = bad.iter().map(|(_, d)| d.to_vec()).collect();
    kept.sort();
    want.sort();
    assert!(kept == want);
    until("見えなくなる", || names(&e.mnt("タグあり/B")).is_empty());
    // 後ろに余分なデータがある JPEG と、拡張子の違う画像は受け入れる
    fs::write(outside(&e, "tail.jpg"), [&j[..], &noise(1, 100_000)].concat()).unwrap();
    fs::write(outside(&e, "wrong.png"), jpeg(64, 64, 32, 5000, &[])).unwrap();
    // 256KBを超える1つの IDAT
    fs::write(outside(&e, "big.png"), png(400, 300, 33, 1_000_000, &[])).unwrap();
    assert!(sh(&e, "cp $O/tail.jpg $O/wrong.png $O/big.png B/"));
    e.stop("-TERM");
    assert_eq!(sources(&e), ["a.png", "big.png", "free.png", "tail.jpg", "wrong.png"]);
    assert_eq!(
        ["tail.jpg", "wrong.png", "big.png"].map(|n| tags(&e, n)),
        [["B"], ["B"], ["B"]]
    );
}

#[test]
fn 作れないファイル() {
    let mut e = setup();
    let create = |p: &str| errno(File::create_new(e.mnt(p)).map(|_| ()));
    for p in [
        "x.png",
        "タグあり/x.png",
        "タグなし/x.txt",
        "タグあり/B/folder.jpg",
        "タグあり/B/.directory",
    ] {
        assert_eq!(create(p), EPERM, "{p}");
    }
    assert_eq!(create("タグあり/A/a.png"), EEXIST);
    // 空のファイルは、書かれるのを待つ。何も書かれなければ何も残らない
    assert!(sh(&e, ": > B/empty.png"));
    assert_eq!(names(&e.mnt("タグあり/B")), ["empty.png"]);
    assert!(sh(&e, "rm B/empty.png && : > B/empty2.png"));
    e.stop("-TERM");
    assert_eq!((sources(&e).len(), failed(&e).len(), staged(&e)), (2, 0, 0));
}

#[test]
fn 同じ画像は1枚にまとめる() {
    let mut e = setup();
    // メタデータだけが違う同じ画像と、大きさなどが同じで中身が違う画像
    fs::write(outside(&e, "same.png"), png(40, 30, 1, 100, &[])).unwrap();
    fs::write(outside(&e, "other.png"), png(40, 30, 99, 8192, &[])).unwrap();
    let info = |n: &str| read_metadata(&outside(&e, n)).unwrap().info;
    assert_eq!(info("same.png"), info("other.png"));
    assert!(sh(&e, "cp $O/same.png B/ && stat B/same.png && chmod 600 B/same.png"));
    until("まとめる", || names(&e.mnt("タグあり/B")) == ["a.png"]);
    // タグなし宛てなら、既存の画像のタグは変えない
    assert!(sh(&e, "cp $O/same.png \"$N/\" && stat \"$N/same.png\""));
    until("まとめる", || names(&e.mnt("タグなし")) == ["free.png"]);
    assert!(sh(&e, "cp $O/other.png B/"));
    until("別の画像になる", || e.src("other.png").exists());
    let shown = fs::metadata(e.mnt("タグあり/B/a.png")).unwrap().modified().unwrap();
    assert_eq!(
        shown,
        UNIX_EPOCH + Duration::from_nanos(1_767_323_045_123_456_789),
        "既存の画像の日時は変えない"
    );
    e.stop("-TERM");
    assert_eq!(sources(&e), ["a.png", "free.png", "other.png"]);
    assert_eq!(tags(&e, "a.png"), ["A", "残る", "B"]);
    assert_eq!((failed(&e).len(), staged(&e)), (0, 0));
}

#[test]
fn 名前が重なれば番号を付ける() {
    let mut e = setup();
    let data = image(40, &[]);
    fs::write(outside(&e, "a.png"), &data).unwrap();
    // B には a.png がないが、別の画像が全体でこの名前を使っている
    assert!(sh(&e, "cp $O/a.png B/ && stat B/a.png && cmp -n 60 $O/a.png B/a.png"));
    until("番号が付く", || names(&e.mnt("タグあり/B")) == ["a (2).png"]);
    assert_eq!(names(&e.mnt("タグあり/A")), ["a.png"]);
    // 直後に同じ名前で別の画像を書いても、前の画像を上書きしない
    let other = image(41, &[]);
    fs::write(e.mnt("タグあり/B/a.png"), &other).unwrap();
    until("別の画像になる", || {
        names(&e.mnt("タグあり/B")) == ["a (2).png", "a (3).png"]
    });
    assert_eq!(hash(&fs::read(e.mnt("タグあり/B/a (2).png")).unwrap()), hash(&data));
    assert!(trash(&e).is_empty());
    fs::remove_file(e.mnt("タグあり/B/a (2).png")).unwrap();
    // 直後なら、書いた名前のままで移動や削除もできる
    assert!(sh(&e, "mv B/a.png A/a2.png"));
    assert_eq!(names(&e.mnt("タグあり/A")), ["a.png", "a2.png"]);
    e.stop("-TERM");
    assert_eq!(file_hash(e.src("a2.png")), hash(&other));
    assert_eq!(file_hash(e.src("a (2).png")), hash(&data));
}

#[test]
fn 仮想フォルダ内のコピー() {
    let mut e = setup();
    let time = |p: &str| fs::metadata(e.mnt(p)).unwrap().modified().unwrap();
    let old = time("タグあり/A/a.png");
    assert!(sh(&e, "cp A/a.png B/"));
    until("タグが付く", || names(&e.mnt("タグあり/B")) == ["a.png"]);
    assert_eq!(time("タグあり/B/a.png"), old);
    // 別名でのコピーでも複製しない。既にあるフォルダへなら何も変わらない
    assert!(sh(&e, "cp A/a.png A/copy.png"));
    until("まとめる", || names(&e.mnt("タグあり/A")) == ["a.png"]);
    // copy_file_range を使わないコピー
    assert!(sh(&e, "cat \"$N/free.png\" > B/free.png"));
    until("タグが付く", || {
        names(&e.mnt("タグあり/B")) == ["a.png", "free.png"]
    });
    // タグなしへのコピーは全タグを外す
    assert!(sh(&e, "cp A/a.png \"$N/\""));
    until("全タグを外す", || names(&e.mnt("タグなし")) == ["a.png"]);
    // copy_file_range を使わなくても、同じプロセスが読んで書いたなら同じ結果になる
    let data = fs::read(e.mnt("タグあり/B/free.png")).unwrap();
    fs::write(e.mnt("タグなし/free.png"), data).unwrap();
    until("全タグを外す", || names(&e.mnt("タグあり/B")).is_empty());
    assert_eq!(names(&e.mnt("タグなし")), ["a.png", "free.png"]);
    e.stop("-TERM");
    assert_eq!(sources(&e), ["a.png", "free.png"]);
    assert_eq!((tags(&e, "a.png").len(), tags(&e, "free.png").len()), (0, 0));
    assert_eq!((failed(&e).len(), staged(&e), trash(&e).len()), (0, 0, 0));
}

#[test]
fn 仮の名前から改名する() {
    let mut e = setup();
    let data = image(50, &[]);
    let part = e.mnt("タグあり/B/n.png.part");
    // Dolphin と同じく、開いたまま改名し、その後で閉じる
    let mut f = File::create_new(&part).unwrap();
    f.write_all(&data).unwrap();
    assert!(!e.src("n.png").exists());
    fs::rename(&part, e.mnt("タグあり/B/n.png")).unwrap();
    assert!(e.src("n.png").exists(), "改名した時点で確定する");
    drop(f);
    // 壊れていれば改名を断り、仮の名前のまま残す
    fs::write(&part, &data[..1000]).unwrap();
    assert_eq!(errno(fs::rename(&part, e.mnt("タグあり/B/bad.png"))), EIO);
    assert!(part.exists() && failed(&e).is_empty());
    // 既存の画像の名前へ改名すると、上書き保存になる
    let new = png(80, 60, 51, 8192, &[]);
    let temp = e.mnt("タグあり/A/.a.png.x1");
    fs::write(&temp, &new).unwrap();
    fs::rename(&temp, e.mnt("タグあり/A/a.png")).unwrap();
    let shown = fs::read(e.mnt("タグあり/残る/a.png")).unwrap();
    assert_eq!(hash(&shown), hash(&new));
    until("新しい中身が見える", || {
        fs::read(e.mnt("タグあり/A/a.png")).unwrap() == shown
    });
    // 自分で片付けた仮のファイルは残らない
    let gone = e.mnt("タグあり/A/.b.jpg.tmp");
    fs::write(&gone, b"x").unwrap();
    fs::remove_file(&gone).unwrap();
    e.stop("-TERM");
    let left = failed(&e);
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(fs::read(&left[0]).unwrap() == data[..1000]);
    assert_eq!(sources(&e), ["a.png", "free.png", "n.png"]);
    assert_eq!(
        (tags(&e, "a.png"), tags(&e, "n.png")),
        (vec!["A".into(), "残る".into()], vec!["B".into()])
    );
    assert_eq!(trash(&e).len(), 1);
}

#[test]
fn 上書き保存() {
    let mut e = setup();
    // 印のない画像にもプロンプトの引き継ぎが効くこと
    let before = fs::read(e.src("a.png")).unwrap();
    let old_time = fs::metadata(e.mnt("タグあり/A/a.png")).unwrap().modified().unwrap();
    let sized = "<tiff:ImageWidth xmlns:tiff='http://ns.adobe.com/tiff/1.0/'>80</tiff:ImageWidth>";
    let new = png(80, 60, 60, 8192, &[png_xmp(&xmp(&["編集ソフト"], false, sized), false)]);
    assert_eq!(fs::read(e.mnt("タグあり/A/a.png")).unwrap(), before);
    fs::write(e.mnt("タグあり/A/a.png"), &new).unwrap();
    // 書いた直後に、どのフォルダからも新しい中身が最後まで読める
    for f in ["A", "残る"] {
        let path = e.mnt(&format!("タグあり/{f}/a.png"));
        until("新しい中身", || hash(&fs::read(&path).unwrap()) == hash(&new));
    }
    until("差し替わる", || trash(&e).len() == 1);
    assert!(fs::read(&trash(&e)[0]).unwrap() == before);
    // 一部だけの書き換え
    let len = fs::metadata(e.mnt("タグあり/A/a.png")).unwrap().len();
    let mut f = File::options()
        .read(true)
        .write(true)
        .open(e.mnt("タグあり/A/a.png"))
        .unwrap();
    f.seek(std::io::SeekFrom::End(0)).unwrap();
    f.write_all(b"tail").unwrap();
    drop(f);
    until("差し替わる", || trash(&e).len() == 2);
    // 壊れた内容では差し替えない
    // 前の画像を残してから差し替えるので、差し替わるのはその後
    until("書き足した分だけ増える", || {
        fs::metadata(e.src("a.png")).unwrap().len() == len + 4
    });
    let good = fs::read(e.src("a.png")).unwrap();
    let mut f = File::create(e.mnt("タグあり/A/a.png")).unwrap();
    f.write_all(b"broken").unwrap();
    // 閉じるときのエラーを知らせない head もあるので、終了コードは見ない
    let _ = sh(&e, "head -c 100 A/a.png > B/half.png");
    drop(f);
    until("failed へ移る", || failed(&e).len() == 2);
    until("元の中身に戻る", || {
        fs::read(e.mnt("タグあり/A/a.png")).unwrap() == good
    });
    // 開いただけ・触っただけでは差し替えない
    drop(File::options().write(true).open(e.mnt("タグあり/A/a.png")).unwrap());
    // 自分自身や同じ画像へのコピーでも差し替えない
    let _ = sh(&e, "cp A/a.png 残る/a.png");
    assert_eq!(
        fs::metadata(e.mnt("タグあり/A/a.png")).unwrap().modified().unwrap(),
        old_time
    );
    e.stop("-TERM");
    let after = fs::read(e.src("a.png")).unwrap();
    assert_eq!(trash(&e).len(), 2);
    assert_eq!(tags(&e, "a.png"), ["A", "残る"]);
    let m = read_metadata(&e.src("a.png")).unwrap();
    let x = String::from_utf8(m.xmp.unwrap()).unwrap();
    assert!(x.contains("1girl, 猫") && x.contains("ImageWidth>80<"), "{x}");
    assert_eq!((m.info.width, m.info.height), (80, 60));
    assert!(
        after.windows(15).any(|w| w == b"prompt, seed 42"),
        "PNG のテキストも引き継ぐ"
    );
    assert_eq!(sources(&e), ["a.png", "free.png"]);
}

#[test]
fn 一度も書いていない画像の上書き保存() {
    let mut e = Env::new();
    let text = png_chunk(b"tEXt", b"parameters\0prompt, seed 42");
    e.write(
        "a.png",
        &png(
            40,
            30,
            1,
            100,
            &[text, png_xmp(&xmp(&["A", "a:b"], false, PROMPT), false)],
        ),
    );
    e.mount();
    fs::write(e.mnt("タグあり/A/a.png"), png(20, 15, 2, 100, &[])).unwrap();
    e.stop("-TERM");
    let mut found = tags(&e, "a.png");
    found.sort();
    assert_eq!(found, ["A", "a:b"], "規則外のタグも残る");
    let data = fs::read(e.src("a.png")).unwrap();
    assert!(String::from_utf8_lossy(&data).contains("1girl, 猫") && String::from_utf8_lossy(&data).contains("seed 42"));
}

#[test]
fn 途中で取り消したコピーと直後の削除() {
    let mut e = setup();
    let data = image(70, &[]);
    fs::write(outside(&e, "n.png"), &data).unwrap();
    // 書き終えた直後の削除は、タグフォルダならタグを外すだけ
    assert!(sh(&e, "cp $O/n.png B/ && rm B/n.png"));
    until("タグなしに現れる", || {
        names(&e.mnt("タグなし")) == ["free.png", "n.png"]
    });
    // 途中までのファイルの削除
    let path = e.mnt("タグあり/B/half.png");
    let mut f = File::create_new(&path).unwrap();
    f.write_all(&data[..3000]).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(f.write_all(b"x").is_err() && !path.exists());
    drop(f);
    assert_eq!(failed(&e).len(), 1);
    // 書き込み中のタグフォルダを消しても、画像は残る
    let mut f = File::create_new(e.mnt("タグあり/B/late.png")).unwrap();
    f.write_all(&image(71, &[])).unwrap();
    fs::remove_dir(e.mnt("タグあり/B")).unwrap();
    drop(f);
    until("タグなしになる", || {
        names(&e.mnt("タグなし")) == ["free.png", "late.png", "n.png"]
    });
    e.stop("-TERM");
    assert_eq!(staged(&e), 0);
}

#[test]
fn 強制終了しても受け取ったデータを失わない() {
    let mut e = setup();
    let data = image(80, &[]);
    fs::write(e.mnt("タグあり/B/done.png"), &data).unwrap();
    let mut f = File::create_new(e.mnt("タグあり/B/half.png")).unwrap();
    f.write_all(&data[..3000]).unwrap();
    let mut over = File::options().write(true).open(e.mnt("タグあり/A/a.png")).unwrap();
    over.write_all(b"0123").unwrap();
    until("タグまで書き終わる", || {
        read_metadata(&e.src("done.png")).is_ok_and(|m| m.managed)
    });
    e.kill();
    drop((f, over));
    assert_eq!(staged(&e), 2);
    e.mount();
    assert_eq!((staged(&e), failed(&e).len()), (0, 2));
    assert!(failed(&e).iter().any(|p| fs::read(p).unwrap() == data[..3000]));
    assert_eq!(names(&e.mnt("タグあり/B")), ["done.png"]);
    e.stop("-TERM");
    assert_eq!(
        (tags(&e, "done.png"), tags(&e, "a.png")),
        (vec!["B".into()], vec!["A".into(), "残る".into()])
    );
    assert_eq!(fs::read(e.src("a.png")).unwrap(), image(1, &["A", "残る"]));
}

#[test]
fn 書き込み中に終了の合図が来たら待つ() {
    let mut e = setup();
    let data = image(90, &[]);
    let mut f = File::create_new(e.mnt("タグあり/B/slow.png")).unwrap();
    f.write_all(&data[..3000]).unwrap();
    let mnt = e.mnt("タグあり");
    let writer = std::thread::spawn(move || {
        // アンマウントされた後も、書き終えられる
        until("アンマウント", || !mnt.exists());
        f.write_all(&data[3000..]).unwrap();
        drop(f);
        data
    });
    e.stop("-TERM");
    let data = writer.join().unwrap();
    assert_eq!(
        (tags(&e, "slow.png"), file_hash(e.src("slow.png"))),
        (vec!["B".into()], hash(&data))
    );
}

#[test]
fn 百枚の同時コピー() {
    let mut e = setup();
    // 2枚ずつ同じ画像。別々のフォルダへ、別の名前で同時に書く
    let data: Vec<_> = (0..50).map(|i| png(400, 300, 1000 + i, 8192, &[])).collect();
    std::thread::scope(|s| {
        for n in 0..100 {
            let (e, data) = (&e, &data[n / 2]);
            s.spawn(move || {
                let folder = if n % 2 == 0 { "A" } else { "B" };
                fs::write(e.mnt(&format!("タグあり/{folder}/{n:03}.png")), data).unwrap();
            });
        }
    });
    e.stop("-TERM");
    let all: Vec<_> = sources(&e).into_iter().filter(|n| n.len() == 7).collect();
    assert_eq!(all.len(), 50);
    let mut got: Vec<_> = all.iter().map(|n| file_hash(e.src(n))).collect();
    let mut want: Vec<_> = data.iter().map(|d| hash(d)).collect();
    got.sort();
    want.sort();
    assert!(got == want);
    for n in &all {
        let mut t = tags(&e, n);
        t.sort();
        assert_eq!(t, ["A", "B"], "{n}");
    }
    assert_eq!((failed(&e).len(), staged(&e)), (0, 0));
}
