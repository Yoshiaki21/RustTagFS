//! 自分で決めたフォルダ（`.conf/tree.toml`）と保存先の振り分けを、実際にマウントして確かめる。
#![allow(non_snake_case)]

mod common;

use std::fs;

use common::{Env, errno, files, log, names, trash, until};
use tagfs_meta::testimg::{png, png_xmp, xmp};
use tagfs_meta::{body_hash, read_metadata};

const EPERM: i32 = if cfg!(windows) { 5 } else { 1 };
/// 直下と、まとめるだけのフォルダは読み取り専用に見せるので、カーネルが断る
const EACCES: i32 = if cfg!(windows) { 5 } else { 13 };

const TREE: &str = r#"[folders]
"絵" = "イラスト"      # 表示名とタグ名が違う
"絵/魔法少女" = "魔法少女"
"別/絵" = "イラスト"
"まとめ" = ""
"両方" = ["魔法少女", "水着"]
"まだ" = "新しいタグ"

[storage]
exclude = ["お気に入り"]
"#;

fn image(seed: u64, tags: &[&str]) -> Vec<u8> {
    png(40, 30, seed, 8192, &[png_xmp(&xmp(tags, true, ""), false)])
}

fn setup() -> Env {
    let mut e = Env::new();
    e.write(".conf/tree.toml", TREE.as_bytes());
    // 設定のフォルダの画像は見せない
    e.write(".conf/x.png", &image(99, &[]));
    e.write("a.png", &image(1, &["イラスト", "魔法少女"]));
    e.write("b.png", &image(2, &["水着"]));
    e.write("sub/b.png", &image(3, &["魔法少女"]));
    e.write("free.png", &image(4, &[]));
    e.mount();
    e
}

fn tags(e: &Env, name: &str) -> Vec<String> {
    read_metadata(&e.src(name)).unwrap().subjects
}

fn wait(e: &Env, folder: &str, want: &[&str]) {
    until(&format!("{folder} が {want:?} になる"), || {
        e.mnt(folder).is_dir() && names(&e.mnt(folder)) == want
    });
}

#[cfg(windows)]
fn file_number(path: &std::path::Path) -> u64 {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
    };
    let mut options = fs::File::options();
    // フォルダも開けるようにする
    let options = options.read(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0);
    let file = options.open(path).unwrap();
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: 開いているファイルのハンドルと、書き込める構造体を渡している
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.unwrap();
    u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow)
}

#[test]
fn 決めたフォルダを見せる() {
    let mut e = setup();
    let list = |p: &str| names(&e.mnt(p));
    assert_eq!(list(""), ["まだ", "まとめ", "タグあり", "タグなし", "両方", "別", "絵"]);
    assert_eq!(list("絵"), ["a.png", "魔法少女"], "子の画像は含めない");
    assert_eq!(list("絵/魔法少女"), ["a.png", "b.png"]);
    assert_eq!((list("別"), list("まとめ").len()), (vec!["絵".to_owned()], 0));
    assert_eq!(list("タグなし"), ["free.png"]);
    // 先に書いたタグの名前のまま見せ、重なれば番号を付ける
    assert_eq!(list("両方"), ["a.png", "b (2).png", "b.png"]);
    assert_eq!(
        body_hash(&e.mnt("両方/b (2).png")).unwrap(),
        body_hash(&e.src("b.png")).unwrap()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let all = ["絵/a.png", "別/絵/a.png", "両方/a.png", "タグあり/イラスト/a.png"];
        let mut inodes = all.map(|p| fs::metadata(e.mnt(p)).unwrap().ino()).to_vec();
        inodes.sort_unstable();
        inodes.dedup();
        assert_eq!(inodes.len(), 4);
    }
    // Windows では同じにする。エクスプローラーに、1つのサムネイルをどのフォルダでも使わせるため
    #[cfg(windows)]
    {
        let number = |p: &str| file_number(&e.mnt(p));
        let a = number("タグあり/イラスト/a.png");
        for p in ["絵/a.png", "別/絵/a.png", "両方/a.png", "絵/魔法少女/a.png"] {
            assert_eq!(number(p), a, "{p}");
        }
        assert_ne!(number("絵/魔法少女/b.png"), a);
        assert_ne!(number("両方/b.png"), number("両方/b (2).png"));
        assert_ne!(number("絵"), number("別/絵"), "フォルダは別");
    }
    // フォルダの作成・改名・削除は断る
    let m = |p: &str| e.mnt(p);
    for (p, want) in [("絵/x", EPERM), ("まとめ/x", EACCES), ("x", EACCES)] {
        assert_eq!(errno(fs::create_dir(m(p))), want, "{p}");
    }
    for p in ["絵", "絵/魔法少女", "まとめ", "両方", "まだ"] {
        assert!(fs::remove_dir(m(p)).is_err(), "{p}");
        assert!(fs::rename(m(p), m("絵2")).is_err(), "{p}");
    }
    assert!(fs::rename(m("絵/魔法少女"), m("タグあり/魔法少女2")).is_err());
    assert_eq!(list("絵/魔法少女"), ["a.png", "b.png"]);
    e.stop("-TERM");
    assert_eq!(tags(&e, "a.png"), ["イラスト", "魔法少女"]);
}

#[test]
fn 一つのタグのフォルダでの操作() {
    let mut e = setup();
    let m = |p: &str| e.mnt(p);
    // 同じタグの場所の間では何も変わらない
    fs::rename(m("絵/a.png"), m("別/絵/a.png")).unwrap();
    wait(&e, "絵", &["a.png", "魔法少女"]);
    // 改名は、同じタグのすべての場所に現れる
    fs::rename(m("別/絵/a.png"), m("別/絵/01.png")).unwrap();
    wait(&e, "絵", &["01.png", "魔法少女"]);
    wait(&e, "タグあり/イラスト", &["01.png"]);
    until("古い名前が消える", || !m("絵/a.png").exists());
    assert!(m("絵/魔法少女/a.png").exists());
    // 移動すると、見えていた名前のままタグが替わる
    fs::rename(m("絵/01.png"), m("まだ/01.png")).unwrap();
    wait(&e, "絵", &["魔法少女"]);
    wait(&e, "まだ", &["01.png"]);
    wait(&e, "タグあり/新しいタグ", &["01.png"]);
    // 追加した画像は、タグのフォルダに置く。まとめるだけのフォルダには入れられない
    fs::write(m("別/絵/new.png"), image(10, &[])).unwrap();
    until("置かれる", || e.src("イラスト/new.png").exists());
    wait(&e, "絵", &["new.png", "魔法少女"]);
    assert_eq!(errno(fs::write(m("まとめ/n.png"), b"x")), EACCES);
    assert!(fs::rename(m("絵/new.png"), m("まとめ/new.png")).is_err());
    // 外すとタグなしへ
    fs::remove_file(m("絵/new.png")).unwrap();
    wait(&e, "タグなし", &["free.png", "new.png"]);
    e.stop("-TERM");
    assert_eq!(tags(&e, "a.png"), ["魔法少女", "新しいタグ"]);
    assert_eq!(read_metadata(&e.src("a.png")).unwrap().names, ["新しいタグ/01.png"]);
}

#[test]
fn 複数のタグのフォルダでの操作() {
    let mut e = setup();
    let m = |p: &str| e.mnt(p);
    let data = fs::read(m("両方/b (2).png")).unwrap();
    // 追加と別名での保存は断る
    assert_eq!(errno(fs::write(m("両方/n.png"), &data)), EPERM);
    assert!(fs::rename(m("タグなし/free.png"), m("両方/free.png")).is_err());
    // 削除は成功するが、何も起きない
    fs::remove_file(m("両方/a.png")).unwrap();
    until("見せ直す", || m("両方/a.png").exists());
    assert_eq!(names(&m("両方")), ["a.png", "b (2).png", "b.png"]);
    // 外へ移しても残る
    #[cfg(unix)]
    {
        let out = e.dir.path().join("data");
        let status = std::process::Command::new("mv")
            .arg(m("両方/b (2).png"))
            .arg(&out)
            .status();
        assert!(status.unwrap().success());
        assert_eq!(fs::read(out.join("b (2).png")).unwrap(), data);
    }
    until("残る", || m("両方/b (2).png").exists());
    // ほかのタグのフォルダへの移動はコピーになり、`タグなし` へは移せない
    fs::rename(m("両方/b (2).png"), m("絵/b (2).png")).unwrap();
    wait(&e, "絵", &["a.png", "b (2).png", "魔法少女"]);
    until("残る", || m("両方/b (2).png").exists());
    assert!(fs::rename(m("両方/a.png"), m("タグなし/a.png")).is_err());
    // 改名は、名前の元になったタグでの名前を変える
    fs::rename(m("両方/a.png"), m("両方/z.png")).unwrap();
    wait(&e, "両方", &["b (2).png", "b.png", "z.png"]);
    wait(&e, "絵/魔法少女", &["b.png", "z.png"]);
    assert!(m("絵/a.png").exists());
    let same = fs::rename(m("両方/z.png"), m("両方/b.png"));
    assert!(same.is_err());
    // 上書き保存は、直接でも、仮のファイルからの改名でもできる
    let new = |seed| png(20, 15, seed, 900, &[]);
    fs::write(m("両方/z.png"), new(50)).unwrap();
    until("差し替わる", || trash(&e).len() == 1);
    fs::write(m("両方/.b.png.tmp"), new(51)).unwrap();
    fs::rename(m("両方/.b.png.tmp"), m("両方/b.png")).unwrap();
    until("差し替わる", || trash(&e).len() == 2);
    e.stop("-TERM");
    let width = |n: &str| read_metadata(&e.src(n)).unwrap().info.width;
    assert_eq!((width("a.png"), width("sub/b.png"), width("b.png")), (20, 20, 40));
    assert_eq!(tags(&e, "a.png"), ["イラスト", "魔法少女"]);
    assert_eq!(tags(&e, "b.png"), ["水着", "イラスト"]);
    assert_eq!(tags(&e, "sub/b.png"), ["魔法少女"]);
    assert_eq!(read_metadata(&e.src("a.png")).unwrap().names, ["魔法少女/z.png"]);
    // 見せるときだけの番号を、画像に書かない
    assert_eq!(read_metadata(&e.src("b.png")).unwrap().names, ["イラスト/b (2).png"]);
    assert!(files(&e, ".rusttagfs/failed").is_empty() && files(&e, ".rusttagfs/staging").is_empty());
}

#[test]
fn 初めて付いたタグのフォルダへ分ける() {
    let mut e = setup();
    let m = |p: &str| e.mnt(p);
    for t in ["お気に入り", "末尾."] {
        // 末尾がドットの名前は、Windows では作れない
        if cfg!(not(windows)) || !t.ends_with('.') {
            fs::create_dir(m("タグあり").join(t)).unwrap();
        }
    }
    e.write("sub/deep.png", &image(20, &[]));
    fs::create_dir(e.src("ABC")).unwrap();
    fs::create_dir(m("タグあり/abc")).unwrap();
    wait(&e, "タグなし", &["deep.png", "free.png"]);
    // 除くタグでは動かず、次に付いたほかのタグのフォルダへ移る
    fs::rename(m("タグなし/free.png"), m("タグあり/お気に入り/free.png")).unwrap();
    fs::write(m("タグあり/お気に入り/n.png"), image(21, &[])).unwrap();
    until("書き終わる", || {
        ["free.png", "n.png"]
            .iter()
            .all(|n| read_metadata(&e.src(n)).is_ok_and(|m| m.subjects == ["お気に入り"]))
    });
    fs::rename(m("タグあり/お気に入り/free.png"), m("タグあり/お気に入り/1.png")).unwrap();
    fs::copy(m("タグあり/お気に入り/1.png"), m("まだ/2.png")).unwrap();
    until("移る", || e.src("新しいタグ/free.png").exists());
    assert!(!e.src("free.png").exists());
    assert_eq!(names(&m("まだ")), ["2.png"]);
    assert!(fs::read(m("まだ/2.png")).is_ok());
    // サブフォルダの画像と、前からタグのある画像は動かさない
    fs::rename(m("タグなし/deep.png"), m("絵/deep.png")).unwrap();
    fs::rename(m("絵/a.png"), m("まだ/a.png")).unwrap();
    // 大文字小文字だけが違うフォルダがあれば、それを使う
    fs::write(m("タグあり/abc/c.png"), image(22, &[])).unwrap();
    until("置かれる", || e.src("ABC/c.png").exists());
    if cfg!(not(windows)) {
        fs::write(m("タグあり/末尾./d.png"), image(23, &[])).unwrap();
    }
    e.stop("-TERM");
    assert!(["a.png", "n.png", "sub/deep.png"].iter().all(|n| e.src(n).exists()));
    let got = read_metadata(&e.src("新しいタグ/free.png")).unwrap();
    assert_eq!(got.subjects, ["お気に入り", "新しいタグ"]);
    assert_eq!(got.names, ["お気に入り/1.png", "新しいタグ/2.png"]);
    if cfg!(not(windows)) {
        let place = files(&e, "").into_iter().find(|p| p.ends_with("d.png")).unwrap();
        let dir = place.parent().unwrap().file_name().unwrap().to_str().unwrap();
        assert!(dir.starts_with("末尾") && !dir.ends_with('.'), "{dir}");
    }
    assert!(
        !log(&e).contains("外部で移動") && !log(&e).contains("外部で消"),
        "自分の移動と分かる"
    );
    e.mount();
    assert_eq!(names(&e.mnt("まだ")), ["2.png", "a.png"]);
    e.stop("-TERM");
}

#[test]
fn マウント中に書き換える() {
    let mut e = setup();
    let write = |e: &Env, text: &str| {
        // エディタと同じく、別のファイルに書いてから置き換える
        fs::write(e.src(".conf/new"), text).unwrap();
        fs::rename(e.src(".conf/new"), e.src(".conf/tree.toml")).unwrap();
    };
    assert!(e.mnt("絵/a.png").exists());
    write(
        &e,
        &TREE
            .replace("\"まとめ\" = \"\"", "\"水着\" = \"水着\"")
            .replace("\"絵\" = \"イラスト\"", "\"絵\" = \"水着\""),
    );
    wait(&e, "", &["まだ", "タグあり", "タグなし", "両方", "別", "水着", "絵"]);
    wait(&e, "絵", &["b.png", "魔法少女"]);
    until("古い名前が消える", || {
        !e.mnt("まとめ").exists() && !e.mnt("絵/a.png").exists()
    });
    // 書き間違えたら、前の内容を使い続ける
    write(&e, "[folders]\n\"絵\" = \"a/b\"\n");
    write(&e, "[folders]\n\"絵\" = \"イラスト\"\n\"タグあり\" = \"x\"\n");
    e.write("last.png", &image(30, &[]));
    wait(&e, "タグなし", &["free.png", "last.png"]);
    until("間違いを見つける", || log(&e).contains("3 行目"));
    assert_eq!(names(&e.mnt("絵")), ["b.png", "魔法少女"]);
    write(&e, TREE);
    wait(&e, "絵", &["a.png", "魔法少女"]);
    // タグを改名すると、書かれた名前も変わる。コメントは残る
    fs::rename(e.mnt("タグあり/イラスト"), e.mnt("タグあり/イラスト2")).unwrap();
    assert_eq!(
        fs::read_to_string(e.src(".conf/tree.toml")).unwrap(),
        TREE.replace("= \"イラスト\"", "= \"イラスト2\"")
    );
    assert_eq!(names(&e.mnt("絵")), ["a.png", "魔法少女"]);
    assert_eq!(names(&e.src(".conf")), ["tree.toml", "x.png"]);
    // 消すと、決めたフォルダがなくなる
    fs::remove_file(e.src(".conf/tree.toml")).unwrap();
    wait(&e, "", &["タグあり", "タグなし"]);
    e.stop("-TERM");
}

#[test]
fn 起動時に書き間違いがあれば振り分けない() {
    let mut e = setup();
    e.stop("-TERM");
    fs::write(e.src(".conf/tree.toml"), "[storage]\nexclude = \"お気に入り\"\n").unwrap();
    e.mount();
    assert_eq!(names(&e.mnt("")), ["タグあり", "タグなし"]);
    fs::write(e.mnt("タグあり/水着/n.png"), image(40, &[])).unwrap();
    fs::rename(e.mnt("タグなし/free.png"), e.mnt("タグあり/水着/free.png")).unwrap();
    e.stop("-TERM");
    assert_eq!(tags(&e, "n.png"), ["水着"]);
    assert_eq!(tags(&e, "free.png"), ["水着"]);
    assert!(log(&e).contains("2 行目"));
}
