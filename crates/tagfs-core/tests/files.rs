//! 元フォルダのファイルを実際に差し替える処理のテスト。どの OS でも動かす。
#![allow(non_snake_case)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tagfs_core::migrate::{self, Map};
use tagfs_core::{FolderId, Library, Node, TAGGED, UNTAGGED, Writers};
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
        assert_eq!(read_metadata(&root.join(name)).unwrap().subjects, ["海"], "{name}");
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
        let m = read_metadata(&root.join(name)).unwrap();
        assert_eq!((m.info.width, &m.subjects[..]), (30, &["海".to_owned()][..]), "{name}");
        let data = fs::read(root.join(name)).unwrap();
        assert!(
            data.windows(10).any(|w| w == b"old prompt"),
            "{name}: プロンプトを引き継ぐ"
        );
    }
    assert!(fs::metadata(root.join("b.png")).unwrap().permissions().readonly());
    let trash = trashed(&root);
    assert_eq!(trash.len(), 2);
    assert!(trash.iter().any(|p| body_hash(p).unwrap() == old), "前の画像が残る");
}
