//! 取り込み・仮想フォルダ内コピー・上書き保存（指示書4章と5章）を、実際にマウントして確かめる。
#![allow(non_snake_case)]

mod common;

use std::fs::{self, File};
use std::io::{Read, Seek, Write};
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use common::{Env, errno, files, names, trash, until};
use tagfs_meta::testimg::{
    jpeg, jpeg_xmp, jxl_box, jxl_codestream, jxl_container, noise, png, png_chunk, png_xmp, xmp,
};
use tagfs_meta::{body_hash, read_metadata};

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

/// 元フォルダの画像の場所。
fn sources(e: &Env) -> Vec<String> {
    let place = |p: PathBuf| p.strip_prefix(e.src("")).unwrap().to_str().unwrap().replace('\\', "/");
    let mut all: Vec<_> = files(e, "")
        .into_iter()
        .map(place)
        .filter(|n| !n.starts_with('.'))
        .collect();
    all.sort();
    all
}

/// 外からの取り込みで使う画像の置き場所。`タグなし` に入れるものだけが直下になる。
fn placed(name: &str) -> String {
    match name {
        "n.jxl" => name.into(),
        _ => format!("B/{name}"),
    }
}

#[cfg(not(windows))]
/// マウント先で、シェルのコマンドを実行する。`$O` は外のフォルダ。
fn sh(e: &Env, cmd: &str) -> bool {
    let out = std::process::Command::new("sh")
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

#[cfg(not(windows))]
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
    assert!(time("タグなし/n.jxl") > std::time::SystemTime::now() - Duration::from_secs(60));
    e.stop("-TERM");
    assert_eq!(
        sources(&e),
        ["B/n.jpg", "B/n.png", "B/猫🐈.png", "a.png", "free.png", "n.jxl"]
    );
    for (n, d) in &data {
        assert_eq!(file_hash(e.src(&placed(n))), hash(d), "{n}");
    }
    assert_eq!(
        ["n.png", "n.jpg", "n.jxl", "猫🐈.png"].map(|n| tags(&e, &placed(n))),
        [vec!["B"], vec!["B"], vec![], vec!["B"]]
    );
    let x = String::from_utf8(read_metadata(&e.src("B/n.jpg")).unwrap().xmp.unwrap()).unwrap();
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
    until("確定する", || e.src("A/w2.png").exists());
    assert_eq!(names(&e.mnt("タグあり/A")), ["a.png", "w2.png"]);
    e.stop("-TERM");
    assert_eq!(tags(&e, "A/w2.png"), ["A"]);
}

#[cfg(not(windows))]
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
    assert_eq!(
        sources(&e),
        ["B/big.png", "B/tail.jpg", "B/wrong.png", "a.png", "free.png"]
    );
    assert_eq!(
        ["tail.jpg", "wrong.png", "big.png"].map(|n| tags(&e, &placed(n))),
        [["B"], ["B"], ["B"]]
    );
}

#[cfg(not(windows))]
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
        // 直下は読み取り専用に見せるので、カーネルが断る
        assert_eq!(create(p), if p == "x.png" { 13 } else { 1 }, "{p}");
    }
    assert_eq!(create("タグあり/A/a.png"), 17);
    // 空のファイルは、書かれるのを待つ。何も書かれなければ何も残らない
    assert!(sh(&e, ": > B/empty.png"));
    assert_eq!(names(&e.mnt("タグあり/B")), ["empty.png"]);
    assert!(sh(&e, "rm B/empty.png && : > B/empty2.png"));
    e.stop("-TERM");
    assert_eq!((sources(&e).len(), failed(&e).len(), staged(&e)), (2, 0, 0));
}

#[cfg(not(windows))]
#[test]
fn 同じ画像は1枚にまとめる() {
    let mut e = setup();
    // メタデータだけが違う同じ画像と、大きさなどが同じで中身が違う画像
    fs::write(outside(&e, "same.png"), png(40, 30, 1, 100, &[])).unwrap();
    fs::write(outside(&e, "other.png"), png(40, 30, 99, 8192, &[])).unwrap();
    let info = |n: &str| read_metadata(&outside(&e, n)).unwrap().info;
    assert_eq!(info("same.png"), info("other.png"));
    assert!(sh(&e, "cp $O/same.png B/ && stat B/same.png && chmod 600 B/same.png"));
    // 新しく付いたタグでは、書いた名前で見せる。前からあるフォルダでの名前は変えない
    until("まとめる", || names(&e.mnt("タグあり/B")) == ["same.png"]);
    assert_eq!(names(&e.mnt("タグあり/A")), ["a.png"]);
    assert!(sh(&e, "cp $O/same.png A/x.png && stat A/x.png"));
    until("まとめる", || names(&e.mnt("タグあり/A")) == ["a.png"]);
    // タグなし宛てなら、既存の画像のタグは変えない
    assert!(sh(&e, "cp $O/same.png \"$N/\" && stat \"$N/same.png\""));
    until("まとめる", || names(&e.mnt("タグなし")) == ["free.png"]);
    assert!(sh(&e, "cp $O/other.png B/"));
    until("別の画像になる", || e.src("B/other.png").exists());
    let shown = fs::metadata(e.mnt("タグあり/B/same.png")).unwrap().modified().unwrap();
    assert_eq!(
        shown,
        UNIX_EPOCH + Duration::from_nanos(1_767_323_045_123_456_789),
        "既存の画像の日時は変えない"
    );
    e.stop("-TERM");
    assert_eq!(sources(&e), ["B/other.png", "a.png", "free.png"]);
    assert_eq!(tags(&e, "a.png"), ["A", "残る", "B"]);
    assert_eq!((failed(&e).len(), staged(&e)), (0, 0));
}

#[cfg(not(windows))]
#[test]
fn 名前はフォルダごとに調べる() {
    let mut e = setup();
    let (data, other) = (image(40, &[]), image(41, &[]));
    fs::write(outside(&e, "a.png"), &data).unwrap();
    // A には別の a.png があるが、B にはないので番号は付かない
    assert!(sh(&e, "cp $O/a.png B/ && stat B/a.png && cmp -n 60 $O/a.png B/a.png"));
    assert_eq!(names(&e.mnt("タグあり/B")), ["a.png"]);
    // 実ファイルの名前が使われていても、見える名前は書いたとおりにする
    fs::remove_file(e.mnt("タグあり/B/a.png")).unwrap();
    fs::write(e.mnt("タグあり/B/a.png"), &other).unwrap();
    assert_eq!(names(&e.mnt("タグあり/B")), ["a.png"]);
    assert_eq!(names(&e.mnt("タグなし")), ["a.png", "free.png"]);
    // 裏でタグを書いている間は、一時ファイルがある
    until("書き終わる", || {
        sources(&e) == ["B/a (2).png", "B/a.png", "a.png", "free.png"]
    });
    // 直後に移動や改名もできる
    assert!(sh(&e, "mv B/a.png A/a2.png"));
    assert_eq!(names(&e.mnt("タグあり/A")), ["a.png", "a2.png"]);
    // タグなしには実ファイルの名前で現れる。そこで重なれば番号を付ける
    assert!(sh(&e, "rm A/a.png 残る/a.png A/a2.png"));
    until("番号が付く", || {
        names(&e.mnt("タグなし")) == ["a (2) (2).png", "a (2).png", "a.png", "free.png"]
    });
    e.stop("-TERM");
    assert_eq!(file_hash(e.src("B/a (2).png")), hash(&other));
    assert_eq!(file_hash(e.src("B/a.png")), hash(&data));
    assert!(trash(&e).is_empty());
}

#[cfg(not(windows))]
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
    assert_eq!(sources(&e), ["B/free.png", "a.png"]);
    assert_eq!((tags(&e, "a.png").len(), tags(&e, "B/free.png").len()), (0, 0));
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
    assert!(!e.src("B/n.png").exists());
    fs::rename(&part, e.mnt("タグあり/B/n.png")).unwrap();
    assert!(e.src("B/n.png").exists(), "改名した時点で確定する");
    drop(f);
    // 壊れていれば改名を断り、仮の名前のまま残す
    fs::write(&part, &data[..1000]).unwrap();
    assert!(fs::rename(&part, e.mnt("タグあり/B/bad.png")).is_err());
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
    assert_eq!(sources(&e), ["B/n.png", "a.png", "free.png"]);
    assert_eq!(
        (tags(&e, "a.png"), tags(&e, "B/n.png")),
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
    #[cfg(not(windows))]
    let _ = sh(&e, "head -c 100 A/a.png > B/half.png");
    #[cfg(windows)]
    fs::write(e.mnt("タグあり/B/half.png"), &good[..100]).unwrap();
    drop(f);
    until("failed へ移る", || failed(&e).len() == 2);
    until("元の中身に戻る", || {
        fs::read(e.mnt("タグあり/A/a.png")).unwrap() == good
    });
    let time = || fs::metadata(e.mnt("タグあり/A/a.png")).unwrap().modified().unwrap();
    let new_time = time();
    assert_ne!(new_time, old_time, "絵が変わったら、日時も変わる");
    // 開いただけ・触っただけでは差し替えない
    drop(File::options().write(true).open(e.mnt("タグあり/A/a.png")).unwrap());
    // 自分自身や同じ画像へのコピーでも差し替えない
    #[cfg(not(windows))]
    let _ = sh(&e, "cp A/a.png 残る/a.png");
    #[cfg(windows)]
    let _ = fs::copy(e.mnt("タグあり/A/a.png"), e.mnt("タグあり/残る/a.png"));
    assert_eq!(time(), new_time);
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

#[cfg(not(windows))]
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
        read_metadata(&e.src("B/done.png")).is_ok_and(|m| m.managed)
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
        (tags(&e, "B/done.png"), tags(&e, "a.png")),
        (vec!["B".into()], vec!["A".into(), "残る".into()])
    );
    assert_eq!(fs::read(e.src("a.png")).unwrap(), image(1, &["A", "残る"]));
}

#[cfg(not(windows))]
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
        (tags(&e, "B/slow.png"), file_hash(e.src("B/slow.png"))),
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
    let all: Vec<_> = sources(&e)
        .into_iter()
        .filter(|n| n.len() == "A/000.png".len())
        .collect();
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

/// Windows での書き込み方で確かめる。`fs::copy` は、エクスプローラーと同じ `CopyFileEx` を使う。
/// 閉じるときにはエラーを返せないので、失敗しても書いた側には分からない。
#[cfg(windows)]
mod windows_only {
    use std::os::windows::fs::{FileExt, OpenOptionsExt};
    use std::path::Path;

    use super::*;

    const DELETE: u32 = 0x0001_0000;
    const WRITE: u32 = 0x4000_0000;
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;

    fn modified(p: &Path) -> std::time::SystemTime {
        fs::metadata(p).unwrap().modified().unwrap()
    }

    #[test]
    fn 外から取り込む() {
        let mut e = setup();
        let old = UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        let data = [
            ("n.png", image(10, &["元のタグ", "a:b"])),
            (
                "n.jpg",
                jpeg(64, 64, 11, 700_000, &[jpeg_xmp(&xmp(&["x"], false, PROMPT))]),
            ),
            ("n.jxl", jxl_codestream(7, 5000)),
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
            let folder = if *n == "n.jxl" {
                "タグなし"
            } else {
                "タグあり/B"
            };
            let to = e.mnt(folder).join(n);
            fs::copy(outside(&e, n), &to).unwrap();
            // 閉じたときには確定している
            assert!(e.src(&placed(n)).exists(), "{n}");
            // 日時は受け継ぎ、書いた直後の確認・属性の変更・読み込みが通る
            assert_eq!(modified(&to), old);
            fs::set_permissions(&to, fs::metadata(&to).unwrap().permissions()).unwrap();
            assert_eq!(hash(&fs::read(&to).unwrap()), hash(d));
        }
        assert_eq!(names(&e.mnt("タグあり/B")), ["n.jpg", "n.png", "猫🐈.png"]);
        assert_eq!(names(&e.mnt("タグなし")), ["free.png", "n.jxl"]);
        assert_eq!(names(&e.mnt("タグあり")), ["A", "B", "残る"], "元のタグは引き継がない");
        e.stop("");
        for (n, d) in &data {
            assert_eq!(file_hash(e.src(&placed(n))), hash(d), "{n}");
        }
        assert_eq!(
            ["n.png", "n.jpg", "n.jxl", "猫🐈.png"].map(|n| tags(&e, &placed(n))),
            [vec!["B"], vec!["B"], vec![], vec!["B"]]
        );
        let x = String::from_utf8(read_metadata(&e.src("B/n.jpg")).unwrap().xmp.unwrap()).unwrap();
        assert!(x.contains("1girl, 猫"));
        assert_eq!((failed(&e).len(), staged(&e), trash(&e).len()), (0, 0, 0));
    }

    #[test]
    fn 壊れた画像は失われない() {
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
            let to = e.mnt("タグあり/B").join(n);
            let mut f = File::create_new(&to).unwrap();
            f.write_all(d).unwrap();
            // ディスクへの書き出しを頼まれたときは、エラーを返せる
            assert!(f.sync_all().is_err(), "{n}");
            drop(f);
            assert!(!to.exists(), "{n}");
        }
        let mut kept: Vec<_> = failed(&e).iter().map(|p| fs::read(p).unwrap()).collect();
        let mut want: Vec<_> = bad.iter().map(|(_, d)| d.to_vec()).collect();
        kept.sort();
        want.sort();
        assert!(kept == want);
        // 後ろに余分なデータがある JPEG、拡張子の違う画像、256KBを超える1つの IDAT は受け入れる
        let good = [
            ("tail.jpg", [&j[..], &noise(1, 100_000)].concat()),
            ("wrong.png", jpeg(64, 64, 32, 5000, &[])),
            ("big.png", png(400, 300, 33, 1_000_000, &[])),
        ];
        for (n, d) in &good {
            fs::write(e.mnt("タグあり/B").join(n), d).unwrap();
        }
        e.stop("");
        assert_eq!(
            sources(&e),
            ["B/big.png", "B/tail.jpg", "B/wrong.png", "a.png", "free.png"]
        );
        for (n, _) in &good {
            assert_eq!(tags(&e, &placed(n)), ["B"]);
        }
    }

    #[test]
    fn 作れないファイルと試し書き() {
        let mut e = setup();
        let create = |p: &str| errno(File::create_new(e.mnt(p)).map(|_| ()));
        for p in [
            "x.png",
            "タグあり/x.png",
            "タグなし/x.txt",
            "タグあり/B/folder.jpg",
            "タグあり/B/a",
        ] {
            assert_eq!(create(p), 5, "{p}");
        }
        assert_eq!(create("タグあり/A/A.png"), 80);
        // 閉じたら消すファイルは、どんな名前でも作れて、何も残らない
        let scratch = |p: &str| {
            File::options()
                .access_mode(WRITE | DELETE)
                .custom_flags(DELETE_ON_CLOSE)
                .create_new(true)
                .write(true)
                .open(e.mnt(p))
        };
        for p in ["タグあり/A/a", "タグあり/A/new.png", "タグなし/x.txt"] {
            drop(scratch(p).unwrap());
            assert!(!e.mnt(p).exists(), "{p}");
            scratch(p).unwrap().write_all(&image(5, &[])).unwrap();
            assert!(!e.mnt(p).exists(), "{p}");
        }
        assert_eq!(errno(scratch("a").map(drop)), 5);
        assert_eq!(names(&e.mnt("タグあり/A")), ["a.png"]);
        // 空のファイルは、書かれるのを待つ。何も書かれなければ何も残らない
        drop(File::create_new(e.mnt("タグあり/B/empty.png")).unwrap());
        assert_eq!(names(&e.mnt("タグあり/B")), ["empty.png"]);
        fs::write(e.mnt("タグあり/B/empty.png"), image(6, &[])).unwrap();
        drop(File::create_new(e.mnt("タグあり/B/empty2.png")).unwrap());
        e.stop("");
        assert_eq!(sources(&e), ["B/empty.png", "a.png", "free.png"]);
        assert_eq!((failed(&e).len(), staged(&e)), (0, 0));
    }

    #[test]
    fn 同じ画像は1枚にまとめる() {
        let mut e = setup();
        fs::write(outside(&e, "same.png"), png(40, 30, 1, 100, &[])).unwrap();
        fs::write(outside(&e, "other.png"), png(40, 30, 99, 8192, &[])).unwrap();
        fs::copy(outside(&e, "same.png"), e.mnt("タグあり/B/same.png")).unwrap();
        assert_eq!(names(&e.mnt("タグあり/B")), ["same.png"], "書いた名前で見せる");
        fs::copy(outside(&e, "same.png"), e.mnt("タグあり/A/x.png")).unwrap();
        assert!(e.mnt("タグあり/A/x.png").exists(), "直後は、書いた名前でも通じる");
        assert_eq!(names(&e.mnt("タグあり/A")), ["a.png"]);
        // タグなし宛てなら、既存の画像のタグは変えない
        fs::copy(outside(&e, "same.png"), e.mnt("タグなし/same.png")).unwrap();
        assert_eq!(names(&e.mnt("タグなし")), ["free.png"]);
        fs::copy(outside(&e, "other.png"), e.mnt("タグあり/B/other.png")).unwrap();
        e.stop("");
        assert_eq!(sources(&e), ["B/other.png", "a.png", "free.png"]);
        assert_eq!(tags(&e, "a.png"), ["A", "残る", "B"]);
        assert_eq!((failed(&e).len(), staged(&e)), (0, 0));
    }

    #[test]
    fn 名前はフォルダごとに調べる() {
        let mut e = setup();
        let (data, other) = (image(40, &[]), image(41, &[]));
        // A には別の a.png があるが、B にはないので番号は付かない
        fs::write(e.mnt("タグあり/B/A.PNG"), &data).unwrap();
        assert_eq!(names(&e.mnt("タグあり/B")), ["A.PNG"]);
        // 実ファイルの名前が使われていても、見える名前は書いたとおりにする
        fs::remove_file(e.mnt("タグあり/B/a.png")).unwrap();
        fs::write(e.mnt("タグあり/B/a.png"), &other).unwrap();
        assert_eq!(names(&e.mnt("タグあり/B")), ["a.png"]);
        assert_eq!(names(&e.mnt("タグなし")), ["A.PNG", "free.png"]);
        // 裏でタグを書いている間は、一時ファイルがある
        until("書き終わる", || {
            sources(&e) == ["B/A.PNG", "B/a (2).png", "a.png", "free.png"]
        });
        // 直後に移動や改名もできる
        fs::rename(e.mnt("タグあり/B/a.png"), e.mnt("タグあり/A/a2.png")).unwrap();
        assert_eq!(names(&e.mnt("タグあり/A")), ["a.png", "a2.png"]);
        e.stop("");
        assert_eq!(file_hash(e.src("B/a (2).png")), hash(&other));
        assert_eq!(file_hash(e.src("B/A.PNG")), hash(&data));
    }

    #[test]
    fn 仮想フォルダ内のコピー() {
        let mut e = setup();
        let old = modified(&e.mnt("タグあり/A/a.png"));
        let copy = |a: &str, b: &str| fs::copy(e.mnt(a), e.mnt(b)).unwrap();
        copy("タグあり/A/a.png", "タグあり/B/a.png");
        assert_eq!(names(&e.mnt("タグあり/B")), ["a.png"]);
        assert_eq!(modified(&e.mnt("タグあり/B/a.png")), old);
        // 別名でのコピーでも複製しない
        copy("タグあり/A/a.png", "タグあり/A/copy.png");
        assert_eq!(names(&e.mnt("タグあり/A")), ["a.png"]);
        copy("タグなし/free.png", "タグあり/B/free.png");
        assert_eq!(names(&e.mnt("タグあり/B")), ["a.png", "free.png"]);
        // タグなしへのコピーは全タグを外す
        copy("タグあり/A/a.png", "タグなし/a.png");
        assert_eq!(names(&e.mnt("タグなし")), ["a.png"]);
        // 外から同じ画像を入れても、少し前に読んだだけならタグは変えない
        fs::write(outside(&e, "x.png"), fs::read(e.mnt("タグあり/B/free.png")).unwrap()).unwrap();
        let after = std::time::Instant::now() + Duration::from_millis(2200);
        until("時間が過ぎる", || std::time::Instant::now() > after);
        fs::copy(outside(&e, "x.png"), e.mnt("タグなし/x.png")).unwrap();
        assert_eq!(names(&e.mnt("タグあり/B")), ["free.png"]);
        e.stop("");
        assert_eq!(sources(&e), ["B/free.png", "a.png"]);
        assert_eq!((tags(&e, "a.png").len(), tags(&e, "B/free.png")), (0, vec!["B".into()]));
        assert_eq!((failed(&e).len(), staged(&e), trash(&e).len()), (0, 0, 0));
    }

    #[test]
    fn 途中で取り消したコピーと書き込み中の削除() {
        let mut e = setup();
        let data = image(70, &[]);
        // エクスプローラーは、先に全体の大きさにしてから書き、取り消されると消す
        let half = e.mnt("タグあり/B/half.png");
        let mut f = File::create_new(&half).unwrap();
        f.set_len(data.len() as u64).unwrap();
        f.write_all(&data[..3000]).unwrap();
        fs::remove_file(&half).unwrap();
        drop(f);
        until("消える", || !half.exists());
        assert_eq!(failed(&e).len(), 1);
        // 書き終えた直後の削除は、タグフォルダならタグを外すだけ
        fs::write(e.mnt("タグあり/B/n.png"), &data).unwrap();
        fs::remove_file(e.mnt("タグあり/B/n.png")).unwrap();
        assert_eq!(names(&e.mnt("タグなし")), ["free.png", "n.png"]);
        // 書き込み中のタグフォルダを消しても、画像は残る
        let mut f = File::create_new(e.mnt("タグあり/B/late.png")).unwrap();
        f.write_all(&image(71, &[])).unwrap();
        let _ = fs::remove_dir(e.mnt("タグあり/B"));
        drop(f);
        e.stop("");
        assert_eq!(staged(&e), 0);
        assert!(sources(&e).iter().any(|n| n.ends_with("late.png")));
    }

    #[test]
    fn 権限と位置の指定による書き込み() {
        let mut e = setup();
        let data = image(75, &[]);
        let path = e.mnt("タグあり/B/w.png");
        let f = File::create_new(&path).unwrap();
        // 後ろから書く
        f.seek_write(&data[3000..], 3000).unwrap();
        f.seek_write(&data[..3000], 0).unwrap();
        assert_eq!(f.metadata().unwrap().len(), data.len() as u64);
        drop(f);
        assert_eq!(file_hash(e.src("B/w.png")), hash(&data));
        // 末尾への追記は、元の画像に直接は書かない
        until("タグまで書き終わる", || {
            read_metadata(&e.src("B/w.png")).is_ok_and(|m| m.subjects == ["B"])
        });
        let before = fs::read(e.src("B/w.png")).unwrap();
        let mut f = File::options().append(true).open(&path).unwrap();
        f.write_all(b"ta").unwrap();
        f.write_all(b"il").unwrap();
        assert!(fs::read(e.src("B/w.png")).unwrap() == before);
        drop(f);
        assert!(fs::read(e.src("B/w.png")).unwrap().ends_with(b"tail"));
        // 同じ場所への切り詰めと、短くする変更
        let f = File::options().write(true).open(&path).unwrap();
        f.set_len(before.len() as u64).unwrap();
        drop(f);
        assert_eq!(fs::metadata(&path).unwrap().len(), before.len() as u64);
        e.stop("");
        assert_eq!((tags(&e, "B/w.png"), trash(&e).len()), (vec!["B".into()], 2));
        assert_eq!(file_hash(e.src("B/w.png")), hash(&data));
    }

    #[test]
    fn 三つの形式の上書き保存() {
        let mut e = Env::new();
        let jxl = |n: u64, x: Option<&[u8]>| {
            let mut boxes = vec![jxl_box(b"jxlc", &jxl_codestream(n, 5000))];
            boxes.extend(x.map(|x| jxl_box(b"xml ", x)));
            jxl_container(&boxes)
        };
        let old = xmp(&["A"], false, PROMPT);
        e.write("p.png", &image(1, &["A"]));
        e.write("j.jpg", &jpeg(64, 64, 2, 9000, &[jpeg_xmp(&old)]));
        e.write("x.jxl", &jxl(3, Some(&old)));
        e.mount();
        // 編集ソフトは、XMP を消して書くことがある
        let new = [
            ("p.png", png(20, 15, 4, 900, &[])),
            ("j.jpg", jpeg(32, 32, 5, 9000, &[])),
            ("x.jxl", jxl(6, None)),
        ];
        for (n, d) in &new {
            fs::write(e.mnt("タグあり/A").join(n), d).unwrap();
        }
        assert_eq!(trash(&e).len(), 3);
        e.stop("");
        for (n, d) in &new {
            assert_eq!(file_hash(e.src(n)), hash(d), "{n}");
            assert_eq!(tags(&e, n), ["A"], "{n}");
            let x = String::from_utf8(read_metadata(&e.src(n)).unwrap().xmp.unwrap()).unwrap();
            assert!(x.contains("1girl, 猫"), "{n}: {x}");
        }
    }

    #[test]
    fn 書き込み中に終了の合図が来たら待つ() {
        let mut e = setup();
        let data = image(90, &[]);
        let mut f = File::create_new(e.mnt("タグあり/B/slow.png")).unwrap();
        f.write_all(&data[..3000]).unwrap();
        let probe = e.mnt("タグあり/B/probe.png");
        let writer = std::thread::spawn(move || {
            // 合図の後は、新しいファイルを作れない。書き込み中のものは書き終えられる
            until("新しい操作を断る", || {
                let made = File::create_new(&probe);
                let refused = made.is_err();
                drop(made);
                let _ = fs::remove_file(&probe);
                refused
            });
            f.write_all(&data[3000..]).unwrap();
            drop(f);
            data
        });
        e.stop("");
        let data = writer.join().unwrap();
        assert_eq!(
            (tags(&e, "B/slow.png"), file_hash(e.src("B/slow.png"))),
            (vec!["B".into()], hash(&data))
        );
    }
}

/// 上書き保存を、`days` 日前のことにする。止めてから呼ぶこと。
fn age(e: &Env, days: i64) {
    let conn = rusqlite::Connection::open(e.src(".rusttagfs/db/tagfs.db")).unwrap();
    let ago = days * 24 * 60 * 60 * 1_000_000_000;
    conn.execute("UPDATE overwritten SET saved = saved - ?1", [ago])
        .unwrap();
}

fn clean(e: &Env, more: &[&str]) -> String {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_rusttagfs"));
    c.arg("clean").arg(e.src("")).args(more);
    common::isolate(&mut c, &e.dir.path().join("data"));
    let out = c.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn 上書き前の画像を日数で片付ける() {
    let mut e = setup();
    let save = |e: &Env, seed| {
        let left = trash(e).len();
        fs::write(e.mnt("タグあり/A/a.png"), image(seed, &[])).unwrap();
        until("差し替わる", || trash(e).len() == left + 1);
    };
    save(&e, 21);
    // マウント中でも使える。1時間以内のものは残す
    assert!(clean(&e, &["--apply"]).contains("残すもの: 1 枚"));
    e.stop("-TERM");
    age(&e, 6);
    e.mount();
    save(&e, 22);
    e.stop("-TERM");
    assert_eq!(trash(&e).len(), 2, "7日たつまでは残す");

    // 7日を過ぎた方だけを、マウントしたときに消す
    let conn = rusqlite::Connection::open(e.src(".rusttagfs/db/tagfs.db")).unwrap();
    conn.execute(
        "UPDATE overwritten SET saved = saved - 86400000000000 WHERE saved = (SELECT min(saved) FROM overwritten)",
        [],
    )
    .unwrap();
    drop(conn);
    e.mount();
    until("古い方が消える", || trash(&e).len() == 1);
    e.stop("-TERM");

    // 設定で止められる。コマンドは日数を待たない
    age(&e, 30);
    let config = e.dir.path().join("data/rusttagfs/config.toml");
    fs::write(&config, "[trash]\noverwritten_days = 0\n").unwrap();
    e.mount();
    assert!(clean(&e, &[]).contains("画像: 1 枚"));
    assert_eq!(trash(&e).len(), 1, "--apply がなければ消さない");
    assert!(clean(&e, &["--apply"]).contains("1 枚（0.0 MB）を消しました"));
    assert_eq!(trash(&e).len(), 0);
    save(&e, 23);
    e.stop("-TERM");
    assert_eq!(
        (tags(&e, "a.png"), trash(&e).len()),
        (vec!["A".into(), "残る".into()], 1)
    );
}
