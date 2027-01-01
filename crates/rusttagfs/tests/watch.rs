//! 元フォルダの監視・設定・ログ（指示書8章と9章）を、実際にマウントして確かめる。
#![allow(non_snake_case)]

mod common;

use std::fs::{self, File};
use std::io::Write;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant, SystemTime};

use common::{Env, log, names, trash, until};
use notify::{RecursiveMode, Watcher};
use tagfs_meta::testimg::{png, png_xmp, xmp};
use tagfs_meta::{body_hash, read_metadata};

const PROMPT: &str = "<dc:source>1girl, 猫 &amp; 犬</dc:source>";

fn image(seed: u64, tags: &[&str], managed: bool) -> Vec<u8> {
    png(40, 30, seed, 8192, &[png_xmp(&xmp(tags, managed, PROMPT), false)])
}

fn setup() -> Env {
    let mut e = Env::new();
    e.write("a.png", &image(1, &["A"], true));
    e.write("sub/b.png", &image(2, &["A", "B"], true));
    e.write("free.png", &image(3, &[], true));
    e.mount();
    e
}

fn shows(e: &Env, folder: &str, want: &[&str]) {
    let path = e.mnt(folder);
    let list = || if path.is_dir() { names(&path) } else { vec![] };
    let limit = Instant::now() + Duration::from_secs(10);
    while list() != want {
        assert!(Instant::now() < limit, "{folder}: {:?} != {want:?}", list());
        std::thread::yield_now();
    }
}

fn subjects(e: &Env, name: &str) -> Vec<String> {
    read_metadata(&e.src(name)).unwrap().subjects
}

#[test]
fn 外部での追加と削除() {
    let mut e = setup();
    e.write("n.png", &image(10, &["新", "A"], false));
    shows(&e, "タグあり/新", &["n.png"]);
    shows(&e, "タグあり/A", &["a.png", "b.png", "n.png"]);
    assert_eq!(
        fs::read(e.mnt("タグあり/新/n.png")).unwrap(),
        fs::read(e.src("n.png")).unwrap()
    );
    // 追加した後で、外部のソフトでタグを付け直す。印がないので「編集で消えた」とはみなさない
    e.write("n.png", &image(10, &["新", "A", "後から"], false));
    shows(&e, "タグあり/後から", &["n.png"]);
    // 新しいサブフォルダの中と、同じ名前
    e.write("x/y/a.png", &image(11, &["新"], true));
    e.write("x/y/メモ.txt", b"x");
    shows(&e, "タグあり/新", &["a.png", "n.png"]);
    fs::remove_dir_all(e.src("x")).unwrap();
    fs::remove_file(e.src("free.png")).unwrap();
    shows(&e, "タグあり/新", &["n.png"]);
    shows(&e, "タグなし", &[]);
    // 仮想フォルダの操作と混ざってもよい
    fs::rename(e.mnt("タグあり/新/n.png"), e.mnt("タグなし/n.png")).unwrap();
    e.stop("-TERM");
    assert_eq!(subjects(&e, "n.png"), ["A", "後から"]);
    let log = log(&e).replace('\\', "/");
    assert!(log.contains("外部で追加されました: x/y/a.png") && log.contains("外部で消されました: free.png"));
    e.mount();
    assert_eq!(names(&e.mnt("タグあり/A")), ["a.png", "b.png", "n.png"]);
    e.stop("-TERM");
}

/// 更新時刻を決めて、元フォルダに画像を置く。続けて作ったファイルの時刻は環境によって重なり、移動を見分けられなくなるため。
/// 時刻を変える前の状態を監視に見られないよう、外で作ってから移す。
fn put(e: &Env, name: &str, data: &[u8], seconds: u64) {
    let temp = e.dir.path().join("data/put");
    fs::write(&temp, data).unwrap();
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000 + seconds);
    let f = File::options().write(true).open(&temp).unwrap();
    f.set_modified(time).unwrap();
    drop(f);
    fs::create_dir_all(e.src(name).parent().unwrap()).unwrap();
    fs::rename(&temp, e.src(name)).unwrap();
}

#[test]
fn 多くの画像の追加と削除() {
    let mut e = setup();
    // 更新時刻が重なってもファイル名で見分ける。必ず重なるようにして確かめる
    for i in 0..1000 {
        put(&e, &format!("many/{i:04}.png"), &png(8, 8, i, 64, &[]), 0);
    }
    until("すべて現れる", || names(&e.mnt("タグなし")).len() == 1001);
    fs::rename(e.src("many"), e.src("moved")).unwrap();
    std::fs::remove_file(e.src("moved/0000.png")).unwrap();
    until("移動先で読める", || fs::read(e.mnt("タグなし/0999.png")).is_ok());
    until("1枚だけ消える", || names(&e.mnt("タグなし")).len() == 1000);
    let all = names(&e.mnt("タグなし"));
    assert!(all.iter().all(|n| !n.contains('(')), "移動しただけで番号を付けない");
    fs::remove_dir_all(e.src("moved")).unwrap();
    shows(&e, "タグなし", &["free.png"]);
    e.stop("-TERM");
}

#[test]
fn 外部での移動と改名() {
    let mut e = setup();
    fs::rename(e.src("sub"), e.src("dir")).unwrap();
    fs::rename(e.src("a.png"), e.src("dir/a2.png")).unwrap();
    shows(&e, "タグあり/A", &["a2.png", "b.png"]);
    until("移動先を読む", || fs::read(e.mnt("タグあり/B/b.png")).is_ok());
    // 書き込み待ちの間に移動されても、タグは失われない。開いている画像は書き込みを待つ
    let open = File::open(e.mnt("タグあり/A/a2.png")).unwrap();
    fs::rename(e.mnt("タグあり/A/a2.png"), e.mnt("タグあり/B/a2.png")).unwrap();
    fs::rename(e.src("dir/a2.png"), e.src("a3.png")).unwrap();
    shows(&e, "タグあり/B", &["a3.png", "b.png"]);
    drop(open);
    until("タグを書く", || subjects(&e, "a3.png") == ["B"]);
    e.stop("-TERM");
    let log = log(&e);
    assert!(!log.contains("外部で追加") && !log.contains("外部で消され"), "{log}");
}

#[test]
fn まとめて移動しても名前が重ならない() {
    let mut e = setup();
    for i in 0..6 {
        put(&e, &format!("old/{i}.png"), &image(40 + i, &["M"], true), i);
    }
    shows(
        &e,
        "タグあり/M",
        &["0.png", "1.png", "2.png", "3.png", "4.png", "5.png"],
    );
    // 別々のフォルダの同じ名前へ移す。空いた名前は、ほかの画像が使える
    for i in 0..5 {
        fs::create_dir_all(e.src(&format!("new{i}"))).unwrap();
        fs::rename(e.src(&format!("old/{i}.png")), e.src(&format!("new{i}/z.png"))).unwrap();
    }
    fs::rename(e.src("old/5.png"), e.src("new5.png")).unwrap();
    let want = ["new5.png", "z (2).png", "z (3).png", "z (4).png", "z (5).png", "z.png"];
    shows(&e, "タグあり/M", &want);
    for n in want {
        let path = e.mnt("タグあり/M").join(n);
        until("移動先で読める", || fs::read(&path).is_ok());
    }
    e.stop("-TERM");
    let log = log(&e);
    assert_eq!(log.matches("外部で移動されました").count(), 6, "{log}");
    // 名前は記録に残り、次の起動でも変わらない
    e.mount();
    assert_eq!(names(&e.mnt("タグあり/M")), want);
    e.stop("-TERM");
}

#[test]
fn 外部での編集で消えたタグを書き戻す() {
    let mut e = setup();
    let edited = png(80, 60, 20, 8192, &[]);
    // 上書き、一時ファイルからの改名、消してから作り直す、の3通りの保存
    fs::write(e.src("a.png"), &edited).unwrap();
    let saved = SystemTime::now();
    fs::write(e.src("tmp"), png(80, 60, 21, 8192, &[])).unwrap();
    fs::rename(e.src("tmp"), e.src("sub/b.png")).unwrap();
    until("新しい中身が見える", || {
        // 反映されるまでの一瞬は、古い大きさのまま読まれる
        body_hash(&e.mnt("タグあり/A/a.png")).ok() == body_hash(&e.src("a.png")).ok()
            && fs::metadata(e.mnt("タグあり/A/a.png")).unwrap().len() == fs::metadata(e.src("a.png")).unwrap().len()
    });
    assert_eq!(names(&e.mnt("タグあり/A")), ["a.png", "b.png"]);
    until("書き戻す", || {
        subjects(&e, "a.png") == ["A"] && subjects(&e, "sub/b.png") == ["A", "B"]
    });
    assert!(
        saved.elapsed().unwrap() >= Duration::from_secs(2),
        "保存から2秒は書かない"
    );
    let hash = body_hash(&e.src("a.png")).unwrap();
    let xmp = String::from_utf8(read_metadata(&e.src("a.png")).unwrap().xmp.unwrap()).unwrap();
    assert!(xmp.contains("1girl, 猫"));
    fs::remove_file(e.src("a.png")).unwrap();
    std::thread::yield_now();
    fs::write(e.src("a.png"), &edited).unwrap();
    until("もう一度書き戻す", || subjects(&e, "a.png") == ["A"]);
    assert_eq!(body_hash(&e.src("a.png")).unwrap(), hash);
    // 絵が変わったら、見せる更新日時も変わる。変わらないと、OS が古いサムネイルを使い続ける
    let time = || {
        let shown = fs::metadata(e.mnt("タグあり/A/a.png")).unwrap().modified().unwrap();
        shown.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos() as i64
    };
    let before = time();
    fs::write(e.src("a.png"), png(90, 60, 23, 8192, &[])).unwrap();
    until("日時が変わる", || {
        time() / 1_000_000_000 != before / 1_000_000_000
    });
    until("ファイルにも書く", || {
        // Windows の時刻は100ナノ秒単位
        let date = read_metadata(&e.src("a.png")).ok().and_then(|m| m.image_date);
        date.is_some_and(|d| d / 100 == time() / 100)
    });
    // 印があれば、ファイルのタグに従う。タグを外した画像に古いタグは戻らない
    fs::write(e.src("a.png"), image(22, &[], true)).unwrap();
    shows(&e, "タグあり/A", &["b.png"]);
    shows(&e, "タグなし", &["a.png", "free.png"]);
    e.stop("-TERM");
    assert!(subjects(&e, "a.png").is_empty() && trash(&e).is_empty());
}

#[test]
fn 書いている途中の画像には触らない() {
    let mut e = setup();
    let data = image(30, &["A"], false);
    let mut new = File::create(e.src("slow.png")).unwrap();
    let mut old = File::create(e.src("a.png")).unwrap();
    // 間を空けながら、あわせて4秒かけて書く
    for part in data.chunks(data.len().div_ceil(8)) {
        let next = Instant::now() + Duration::from_millis(500);
        new.write_all(part).unwrap();
        old.write_all(part).unwrap();
        until("少し進む", || Instant::now() > next);
    }
    drop((new, old));
    shows(&e, "タグあり/A", &["a.png", "b.png", "slow.png"]);
    until("書き戻す", || read_metadata(&e.src("a.png")).unwrap().managed);
    e.stop("-TERM");
    let hash = |n: &str| body_hash(&e.src(n)).unwrap().unwrap();
    assert_eq!(hash("a.png"), hash("slow.png"));
    assert_eq!(
        fs::read(e.src("slow.png")).unwrap(),
        data,
        "追加された画像は書き換えない"
    );
}

#[test]
fn すべて見えなくなっても記録を残す() {
    let mut e = setup();
    let away = e.dir.path().join("away");
    // Windows では、マウント中はDBを開いているので、元フォルダそのものは動かせない
    let images = |dir: &std::path::Path| names(dir).into_iter().filter(|n| !n.starts_with('.'));
    if cfg!(windows) {
        fs::create_dir(&away).unwrap();
        images(&e.src("")).for_each(|n| fs::rename(e.src(&n), away.join(&n)).unwrap());
    } else {
        fs::rename(e.src(""), &away).unwrap();
        fs::create_dir(e.src("")).unwrap();
    }
    let old = Instant::now() + Duration::from_secs(3);
    until("消えたとみなす時間が過ぎる", || Instant::now() > old);
    assert_eq!(names(&e.mnt("タグあり/A")), ["a.png", "b.png"]);
    e.stop("-TERM");
    if cfg!(windows) {
        images(&away).for_each(|n| fs::rename(away.join(&n), e.src(&n)).unwrap());
    } else {
        fs::remove_dir_all(e.src("")).unwrap();
        fs::rename(&away, e.src("")).unwrap();
    }
    e.mount();
    assert_eq!(names(&e.mnt("タグあり/B")), ["b.png"]);
    e.stop("-TERM");
}

#[test]
fn 自分の書き込みを外部の変更と間違えない() {
    let mut e = setup();
    for i in 0..30 {
        fs::write(e.mnt(&format!("タグあり/A/{i}.png")), image(100 + i, &[], false)).unwrap();
    }
    fs::create_dir(e.mnt("タグあり/C")).unwrap();
    for i in 0..30 {
        let from = e.mnt(&format!("タグあり/A/{i}.png"));
        fs::rename(from, e.mnt(&format!("タグあり/C/x{i}.png"))).unwrap();
    }
    fs::write(e.mnt("タグあり/C/x1.png"), image(200, &[], false)).unwrap();
    fs::rename(e.mnt("タグあり/C"), e.mnt("タグあり/D")).unwrap();
    fs::remove_dir(e.mnt("タグあり/D")).unwrap();
    fs::remove_file(e.mnt("タグなし/0.png")).unwrap();
    // 印になる変更を最後に行い、それが反映されるまでに、前の通知もすべて処理される
    let after = Instant::now() + Duration::from_secs(3);
    until("消えたとみなす時間が過ぎる", || Instant::now() > after);
    e.write("last.png", &image(300, &[], true));
    until("反映される", || e.mnt("タグなし/last.png").exists());
    assert_eq!(names(&e.mnt("タグなし")).len(), 31);
    e.stop("-TERM");
    let log = log(&e);
    let outside: Vec<_> = log.lines().filter(|l| l.contains("外部で")).collect();
    assert_eq!(outside.len(), 1, "{outside:#?}");
    assert!(!log.contains("ERROR"), "{log}");
}

#[cfg(not(windows))]
#[test]
fn 開いているフォルダに知らせる() {
    use notify::{EventKind, event::ModifyKind};
    let mut e = setup();
    let (send, receive) = channel();
    let mut watcher = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
        let ev = ev.unwrap();
        if matches!(ev.kind, EventKind::Modify(ModifyKind::Metadata(_))) {
            let _ = send.send(ev.paths[0].clone());
        }
    })
    .unwrap();
    for f in ["タグあり", "タグあり/A", "タグなし"] {
        watcher.watch(&e.mnt(f), RecursiveMode::NonRecursive).unwrap();
    }
    let wait = |f: &str| {
        let limit = Instant::now() + Duration::from_secs(10);
        while receive.recv_timeout(limit - Instant::now()).unwrap() != e.mnt(f) {}
    };
    e.write("n.png", &image(40, &["A"], true));
    wait("タグあり/A");
    assert!(names(&e.mnt("タグあり/A")).contains(&"n.png".to_owned()));
    e.write("m.png", &image(41, &["新しい"], true));
    wait("タグあり");
    assert!(e.mnt("タグあり/新しい/m.png").exists());
    fs::remove_file(e.src("free.png")).unwrap();
    wait("タグなし");
    assert!(names(&e.mnt("タグなし")).is_empty());
    drop(watcher);
    e.stop("-TERM");
}

#[test]
fn 設定とログと控え() {
    let mut e = setup();
    e.stop("-TERM");
    let data = e.dir.path().join("data").join("rusttagfs");
    let config = data.join("config.toml");
    let find = |suffix: &str| files(&data).into_iter().filter(|n| n.ends_with(suffix)).count();
    assert_eq!((find(".log"), find(".db")), (1, 0));
    // 2回目の起動で控えを取る。古い控えは7つまで残す
    assert!(e.src(".rusttagfs/db/tagfs.db").exists());
    let backup = e.src(".rusttagfs/db/backup");
    fs::create_dir(&backup).unwrap();
    for i in 1..=9 {
        fs::write(backup.join(format!("tagfs-2000-01-0{i}.db")), b"x").unwrap();
    }
    fs::write(&config, "[log]\noperations = true\n").unwrap();
    e.mount();
    let kept = names(&backup);
    assert_eq!(kept.len(), 7);
    assert_eq!(kept[0], "tagfs-2000-01-04.db");
    assert!(fs::read(backup.join(&kept[6])).unwrap().starts_with(b"SQLite format 3"));
    fs::rename(e.mnt("タグあり/A/a.png"), e.mnt("タグあり/B/a.png")).unwrap();
    e.stop("-TERM");
    assert!(log(&e).contains("変更: a.png"));
    // 誤りのある設定では始めない
    fs::write(&config, "[log]\nopration = true\n").unwrap();
    assert!(e.fails(&e.src(""), &e.mnt("")).contains("opration"));
    fs::remove_file(&config).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_rusttagfs"))
        .args(["mount", "/", "/", "--config", "/存在しない"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("設定ファイル /存在しない")
    );
}

fn files(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    for f in fs::read_dir(dir).unwrap() {
        let p = f.unwrap().path();
        if p.is_dir() {
            out.extend(files(&p))
        } else {
            out.push(p.to_str().unwrap().to_owned())
        }
    }
    out
}

/// WinFsp が自動で知らせるのは、操作されたファイルだけ。ほかに変わったものは自分で知らせる。
#[cfg(windows)]
#[test]
fn 開いているフォルダに知らせる() {
    use notify::EventKind::{Create, Modify, Remove};
    let mut e = setup();
    let (send, receive) = channel();
    let mut watcher = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
        let ev = ev.unwrap();
        let kind = match ev.kind {
            Create(_) => '+',
            Remove(_) => '-',
            Modify(_) => '=',
            _ => return,
        };
        for p in ev.paths {
            let _ = send.send((kind, p));
        }
    })
    .unwrap();
    // 一覧を表示しているフォルダだけに知らせる
    for f in ["タグあり", "タグあり/A", "タグあり/B", "タグなし"] {
        names(&e.mnt(f));
        watcher.watch(&e.mnt(f), RecursiveMode::NonRecursive).unwrap();
    }
    // 知らせる順番は決まっていないので、先に来たものも覚えておく
    let mut seen = Vec::new();
    let mut wait = |kind: char, p: &str| {
        let limit = Instant::now() + Duration::from_secs(10);
        let want = (kind, e.at.join(p.replace('/', "\\")));
        while !seen.contains(&want) {
            let left = limit.saturating_duration_since(Instant::now());
            seen.push(receive.recv_timeout(left).unwrap_or_else(|_| panic!("{want:?}")));
        }
        seen.retain(|s| *s != want);
    };
    // 外部での追加・編集・削除
    e.write("n.png", &image(40, &["A"], true));
    wait('+', "タグあり/A/n.png");
    e.write("n.png", &image(41, &["B"], true));
    wait('-', "タグあり/A/n.png");
    wait('+', "タグあり/B/n.png");
    e.write("m.png", &image(42, &["新しい"], true));
    wait('+', "タグあり/新しい");
    fs::remove_file(e.src("free.png")).unwrap();
    wait('-', "タグなし/free.png");
    // ほかのフォルダへの波及
    fs::remove_file(e.mnt("タグあり/B/n.png")).unwrap();
    wait('+', "タグなし/n.png");
    // タグを書くと大きさが変わる
    fs::rename(e.mnt("タグあり/B/b.png"), e.mnt("タグあり/新しい/b.png")).unwrap();
    wait('=', "タグあり/A/b.png");
    // 既にある画像でも、新しく付いたタグでは書いた名前で現れる
    fs::write(e.mnt("タグあり/B/copy.png"), image(1, &[], false)).unwrap();
    wait('+', "タグあり/B/copy.png");
    drop(watcher);
    e.stop("");
}

/// Windows では、大文字小文字だけの改名の前後が同じファイルに見える。
#[cfg(windows)]
#[test]
fn 外部での大文字小文字だけの改名() {
    let mut e = setup();
    fs::rename(e.src("a.png"), e.src("A.png")).unwrap();
    shows(&e, "タグあり/A", &["A.png", "b.png"]);
    fs::rename(e.src("sub"), e.src("SUB")).unwrap();
    e.write("n.png", &image(50, &["A"], true));
    shows(&e, "タグあり/A", &["A.png", "b.png", "n.png"]);
    let after = Instant::now() + Duration::from_secs(3);
    until("消えたとみなす時間が過ぎる", || Instant::now() > after);
    assert_eq!(names(&e.mnt("タグあり/A")), ["A.png", "b.png", "n.png"]);
    e.stop("");
    let log = log(&e);
    assert!(!log.contains("外部で消され"), "{log}");
    // 動いていない間の改名
    fs::rename(e.src("A.png"), e.src("a.PNG")).unwrap();
    e.mount();
    assert_eq!(names(&e.mnt("タグあり/A")), ["a.PNG", "b.png", "n.png"]);
    e.stop("");
}
