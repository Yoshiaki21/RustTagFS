//! 元フォルダのファイルを実際に差し替える処理のテスト。どの OS でも動かす。
#![allow(non_snake_case)]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use tagfs_core::migrate::{self, Map};
use tagfs_core::{
    Attr, Cleaner, Db, FolderId, Keep, Library, Node, Recycler, TAGGED, UNTAGGED, Writers, check_overwritten,
    remove_overwritten,
};
use tagfs_meta::testimg::{jpeg, jxl_box, jxl_codestream, jxl_container, png, png_chunk};
use tagfs_meta::{Writer, body_hash, read_metadata};

fn readonly(path: &Path) {
    let mut p = fs::metadata(path).unwrap().permissions();
    p.set_readonly(true);
    fs::set_permissions(path, p).unwrap();
}

fn prompt() -> Vec<u8> {
    png_chunk(b"tEXt", b"parameters\0old prompt")
}

/// `.trash/` の中のファイル。
fn trashed(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(dir).into_iter().flatten() {
            let path = e.unwrap().path();
            match path.is_dir() {
                true => walk(&path, out),
                false => out.push(path),
            }
        }
    }
    let mut out = Vec::new();
    walk(&root.join(".trash"), &mut out);
    out
}

#[test]
fn 大文字小文字だけが違う名前() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    for (i, d) in ["1", "2", "3"].iter().enumerate() {
        fs::create_dir_all(root.join(d)).unwrap();
        let name = ["a.png", "A.png", "É.PNG"][i];
        fs::write(root.join(d).join(name), png(8, 8, i as u64 + 1, 100, &[])).unwrap();
    }
    let db = dir.path().join("tagfs.db");
    let names = |l: &Library| {
        let mut v: Vec<_> = l.index().images().map(|(_, i)| i.name.to_string()).collect();
        v.sort();
        v
    };
    let (l, _) = Library::open(&root, &db, Path::new("exiftool")).unwrap();
    // 番号を付けるのは Windows だけ。CachyOS では別の名前として扱う
    let first = names(&l);
    let number = first.iter().filter(|n| n.contains(" (2)")).count();
    assert_eq!((first.len(), number), (3, usize::from(cfg!(windows))), "{first:?}");
    let found = l.lookup(Node::Folder(FolderId::Untagged), "é.png");
    assert_eq!(found.is_some(), cfg!(windows));
    drop(l);
    // 次の起動で増えた画像も、DBにある名前と比べる
    fs::write(root.join("é.png"), png(8, 8, 9, 100, &[])).unwrap();
    let (l, _) = Library::open(&root, &db, Path::new("exiftool")).unwrap();
    assert_eq!(names(&l).contains(&"é (2).png".to_owned()), cfg!(windows));
}

#[test]
fn 移行して検証に通る() {
    let dir = tempfile::tempdir().unwrap();
    let (from, to) = (dir.path().join("今"), dir.path().join("新"));
    fs::create_dir_all(from.join("風景")).unwrap();
    fs::create_dir_all(from.join("海")).unwrap();
    let a = png(60, 40, 1, 500, &[prompt()]);
    fs::write(from.join("風景/a.png"), &a).unwrap();
    fs::write(from.join("海/a.png"), &a).unwrap();
    fs::write(from.join("海/b.jpg"), jpeg(64, 64, 2, 5000, &[])).unwrap();
    fs::write(
        from.join("c.jxl"),
        jxl_container(&[jxl_box(b"jxlc", &jxl_codestream(3, 5000))]),
    )
    .unwrap();
    fs::write(from.join("海/壊れた.png"), b"broken").unwrap();
    readonly(&from.join("海/b.jpg"));
    readonly(&from.join("海/壊れた.png"));
    let time = fs::metadata(from.join("海/b.jpg")).unwrap().modified().unwrap();

    let progress = |_, _| {};
    let plan = migrate::plan(&from, &Map::default(), &progress).unwrap();
    assert!(!migrate::begin(&plan, &to).unwrap());
    let failed = migrate::copy(&plan, &from, &to, &Writer::new("/存在しない/exiftool"), &progress);
    assert!(failed.is_empty(), "{failed:?}");
    let checked = migrate::verify(&plan, &from, &to, &progress);
    assert_eq!(checked.len(), 5);
    assert!(checked.iter().all(|c| c.problem.is_none()), "{checked:?}");
    migrate::end(&to).unwrap();

    assert_eq!(read_metadata(&to.join("a.png")).unwrap().subjects.len(), 2);
    let b = fs::metadata(to.join("b.jpg")).unwrap();
    assert_eq!(b.modified().unwrap(), time, "日時を保つ");
    assert!(b.permissions().readonly());
    let left = fs::read_dir(&to).unwrap().map(|e| e.unwrap().file_name());
    let mut left: Vec<_> = left.map(|n| n.into_string().unwrap()).collect();
    left.sort();
    assert_eq!(
        left,
        [".rusttagfs", "a.png", "b.jpg", "c.jxl"],
        "一時ファイルが残らない"
    );
    assert!(
        fs::read(from.join("海/a.png")).unwrap() == a,
        "元のフォルダは変わらない"
    );
}

#[test]
fn タグの付け替えと上書き保存がファイルに届く() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    fs::create_dir(&root).unwrap();
    for (name, seed) in [("a.png", 1), ("b.png", 2)] {
        fs::write(root.join(name), png(60, 40, seed, 500, &[prompt()])).unwrap();
    }
    readonly(&root.join("b.png"));
    let old = body_hash(&root.join("a.png")).unwrap();
    let (library, _) = Library::open(&root, &dir.path().join("tagfs.db"), Path::new("/存在しない/exiftool")).unwrap();
    let library = Arc::new(library);
    let writers = Writers::start(&library);
    let tagged = library.lookup(Node::Root, TAGGED).unwrap();
    let untagged = library.lookup(Node::Root, UNTAGGED).unwrap();
    let sea = library.create_folder(tagged, "海").unwrap();
    assert!(matches!(sea, Node::Folder(FolderId::Tag(_))));
    for name in ["a.png", "b.png"] {
        library.rename(untagged, name, sea, name).unwrap();
    }
    library.wait_writes();
    for name in ["a.png", "b.png"] {
        assert_eq!(
            read_metadata(&root.join("海").join(name)).unwrap().subjects,
            ["海"],
            "{name}"
        );
    }

    // 縮めた画像で上書きする。XMP とテキストは消えている
    for (name, seed) in [("a.png", 3), ("b.png", 4)] {
        let small = png(30, 20, seed, 300, &[]);
        let file = library.open_file(library.lookup(sea, name).unwrap(), true, 1).unwrap();
        file.set_len(0).unwrap();
        file.write_at(&small, 0).unwrap();
        file.flush().unwrap();
        drop(file);
    }
    library.wait_writes();
    assert_eq!(writers.finish(), 0, "書き残しがない");
    for name in ["a.png", "b.png"] {
        let m = read_metadata(&root.join("海").join(name)).unwrap();
        assert_eq!((m.info.width, &m.subjects[..]), (30, &["海".to_owned()][..]), "{name}");
        let data = fs::read(root.join("海").join(name)).unwrap();
        assert!(
            data.windows(10).any(|w| w == b"old prompt"),
            "{name}: プロンプトを引き継ぐ"
        );
    }
    assert!(fs::metadata(root.join("海/b.png")).unwrap().permissions().readonly());
    let trash = trashed(&root);
    assert_eq!(trash.len(), 2);
    assert!(trash.iter().any(|p| body_hash(p).unwrap() == old), "前の画像が残る");
}

/// 見せる更新日時が同じだと、OS は古いサムネイルを使い続ける。
#[test]
fn 絵が変わったときだけ更新日時が新しくなる() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.png"), png(60, 40, 1, 500, &[])).unwrap();
    let db = dir.path().join("tagfs.db");
    let open = || Arc::new(Library::open(&root, &db, Path::new("/存在しない/exiftool")).unwrap().0);
    let time = |library: &Library, node| match library.attr(node) {
        Some(Attr::Image { mtime, .. }) => mtime,
        _ => panic!("画像がない"),
    };
    let second = |t: i64| t / 1_000_000_000;
    let file = root.join("海/a.png");
    let recorded = || read_metadata(&file).unwrap().image_date.unwrap();

    let library = open();
    let writers = Writers::start(&library);
    let tagged = library.lookup(Node::Root, TAGGED).unwrap();
    let sea = library.create_folder(tagged, "海").unwrap();
    let untagged = library.lookup(Node::Root, UNTAGGED).unwrap();
    let mut shown = time(&library, library.lookup(untagged, "a.png").unwrap());
    library.rename(untagged, "a.png", sea, "a.png").unwrap();
    library.wait_writes();
    let image = library.lookup(sea, "a.png").unwrap();
    assert_eq!(
        (time(&library, image), recorded()),
        (shown, shown),
        "タグを付けても変わらない"
    );

    let save = |data: &[u8]| {
        let file = library.open_file(image, true, 1).unwrap();
        file.set_len(0).unwrap();
        file.write_at(data, 0).unwrap();
        file.flush().unwrap();
        drop(file);
        library.wait_writes();
    };
    // 続けて上書きしても、秒まで変わる
    for seed in 2..5 {
        save(&png(30, 20, seed, 300, &[]));
        let now = time(&library, image);
        assert_ne!(second(now), second(shown), "{seed}");
        assert_eq!(recorded(), now, "ファイルにも書く");
        shown = now;
    }
    save(&png(30, 20, 4, 300, &[prompt()]));
    assert_eq!(time(&library, image), shown, "絵が同じなら変わらない");

    // 外部で編集された後、監視が気づく前にタグを書くとき
    // 保存されたばかりの画像には2秒間書かないので、前に保存したことにする
    let edit = |data: &[u8], ago: u64| {
        fs::write(&file, data).unwrap();
        let time = SystemTime::now() - Duration::from_secs(ago);
        let file = fs::File::options().write(true).open(&file).unwrap();
        file.set_modified(time).unwrap();
    };
    edit(&png(31, 20, 5, 300, &[]), 90);
    let hill = library.create_folder(tagged, "山").unwrap();
    library.rename(sea, "a.png", hill, "a.png").unwrap();
    library.wait_writes();
    let image = library.lookup(hill, "a.png").unwrap();
    assert_ne!(second(time(&library, image)), second(shown));
    shown = time(&library, image);
    assert_eq!(recorded(), shown);
    assert_eq!(writers.finish(), 0);
    drop(library);

    // 止まっている間の編集。1回目はメタデータだけ、2回目は絵も変える
    for (width, ago, same) in [(31, 60, true), (32, 30, false)] {
        edit(&png(width, 20, 5, 300, &[prompt()]), ago);
        let library = open();
        let writers = Writers::start(&library);
        library.wait_writes();
        let tagged = library.lookup(Node::Root, TAGGED).unwrap();
        let hill = library.lookup(tagged, "山").unwrap();
        let now = time(&library, library.lookup(hill, "a.png").unwrap());
        assert_eq!(second(now) == second(shown), same, "幅 {width}");
        assert_eq!(recorded(), now);
        shown = now;
        assert_eq!(writers.finish(), 0);
    }
}

/// 決めたとおりに振る舞うゴミ箱。
struct Bin {
    dir: PathBuf,
    how: How,
}

#[derive(Clone, Copy, PartialEq)]
enum How {
    Works,
    Refuses,
    /// 完全に消して、失敗したと言う
    Destroys,
}

impl Recycler for Bin {
    fn recycle(&self, path: &Path) -> io::Result<PathBuf> {
        let to = self.dir.join(path.file_name().unwrap());
        match self.how {
            How::Works => fs::rename(path, &to).map(|()| to),
            How::Refuses => Err(io::Error::other("断る")),
            How::Destroys => fs::remove_file(path).and(Err(io::Error::other("消えた"))),
        }
    }
}

#[test]
fn ゴミ箱に入らなくても画像は残る() {
    for how in [How::Works, How::Refuses, How::Destroys] {
        let dir = tempfile::tempdir().unwrap();
        let (root, bin) = (dir.path().join("src"), dir.path().join("bin"));
        fs::create_dir(&root).unwrap();
        fs::create_dir(&bin).unwrap();
        let data = png(60, 40, 1, 500, &[prompt()]);
        fs::write(root.join("a.png"), &data).unwrap();
        fs::write(root.join("b.png"), png(60, 40, 2, 500, &[])).unwrap();
        readonly(&root.join("a.png"));
        let (library, _) = Library::open(&root, &dir.path().join("tagfs.db"), Path::new("/ない")).unwrap();
        library.set_recycler(Box::new(Bin { dir: bin.clone(), how }));
        let untagged = library.lookup(Node::Root, UNTAGGED).unwrap();
        library.remove_file(untagged, "a.png").unwrap();
        assert!(!root.join("a.png").exists() && library.lookup(untagged, "a.png").is_none());
        let kept = if how == How::Works {
            vec![bin.join("a.png")]
        } else {
            trashed(&root)
        };
        assert_eq!(kept.len(), 1);
        assert!(fs::read(&kept[0]).unwrap() == data);
        assert_eq!(trashed(&root).len(), usize::from(how != How::Works));
        let staging = fs::read_dir(root.join(".rusttagfs/staging")).unwrap();
        assert_eq!(staging.count(), 0, "予備は残さない");
    }
}

#[test]
fn 上書き前の画像を片付ける() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    fs::create_dir(&root).unwrap();
    let names = ["a.png", "b.png", "c.png", "d.png"];
    for (name, seed) in names.iter().zip(1..) {
        fs::write(root.join(name), png(60, 40, seed, 500, &[])).unwrap();
    }
    readonly(&root.join("a.png"));
    let path = dir.path().join("tagfs.db");
    let (library, _) = Library::open(&root, &path, Path::new("/ない")).unwrap();
    let library = Arc::new(library);
    let writers = Writers::start(&library);
    let untagged = library.lookup(Node::Root, UNTAGGED).unwrap();
    for (name, seed) in names.iter().zip(11..) {
        let file = library
            .open_file(library.lookup(untagged, name).unwrap(), true, 1)
            .unwrap();
        file.set_len(0).unwrap();
        file.write_at(&png(30, 20, seed, 300, &[]), 0).unwrap();
        file.flush().unwrap();
    }
    library.wait_writes();
    let top = root.join(".trash/上書き前");
    assert_eq!(trashed(&root).len(), 4);
    assert!(trashed(&root).iter().all(|p| p.starts_with(&top)));
    // b は上書きした後の画像が消え、c は壊れた。ほかに、記録のないものと、片付けの対象でないものがある
    library.remove_file(untagged, "b.png").unwrap();
    fs::write(root.join("c.png"), &png(30, 20, 13, 300, &[])[..200]).unwrap();
    fs::create_dir_all(top.join("2020/01/02")).unwrap();
    fs::create_dir_all(top.join("2020/01/03")).unwrap();
    fs::write(top.join("2020/01/02/x_y.png"), "x").unwrap();

    let db = Mutex::new(Db::open(&path).unwrap());
    let go = AtomicBool::new(false);
    let check = |age| check_overwritten(&root, &db, age, &go).unwrap();
    let recent = check(Duration::from_secs(3600));
    assert_eq!(recent.iter().filter(|o| o.keep == Some(Keep::Recent)).count(), 4);
    assert_eq!(remove_overwritten(&root, &recent, &go), (0, 0));
    assert!(!top.join("2020/01/03").exists() && top.join("2020/01/02").exists());

    let cleaner = Cleaner::start(&library, Some(Duration::ZERO));
    let records = || -> i64 {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.query_row("SELECT count(*) FROM overwritten", [], |r| r.get(0))
            .unwrap()
    };
    let limit = Instant::now() + Duration::from_secs(10);
    while records() > 2 {
        assert!(Instant::now() < limit, "片付かない");
        std::thread::yield_now();
    }
    cleaner.finish();
    let left = check(Duration::ZERO);
    let find = |name: &str| left.iter().find(|o| o.path.to_string_lossy().ends_with(name));
    assert!(find("a.png").is_none() && find("d.png").is_none());
    assert_eq!(find("b.png").unwrap().keep, Some(Keep::Gone));
    assert!(matches!(find("c.png").unwrap().keep, Some(Keep::Broken(_))));
    assert_eq!(find("y.png").unwrap().keep, Some(Keep::Unknown));
    // 上書きした後の画像と、ふつうに消した画像には触らない
    assert!(names.iter().all(|n| root.join(n).exists() == (*n != "b.png")));
    assert_eq!(trashed(&root).len(), 4);
    writers.finish();
}
