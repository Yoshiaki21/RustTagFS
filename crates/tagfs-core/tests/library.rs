//! 起動時の突き合わせのテスト。元フォルダを変えながら、開き直した結果を確かめる。
#![allow(non_snake_case)]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tagfs_core::{Error, Folder, Library, StartReport};
use tagfs_meta::testimg::{jpeg, jpeg_xmp, jxl_box, jxl_codestream, jxl_container, png, png_xmp, xmp};

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join("src").join(name)
    }

    fn write(&self, name: &str, data: &[u8]) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join("tagfs.db")
    }

    fn open(&self) -> (Library, StartReport) {
        Library::open(&self.path(""), &self.db(), Path::new("exiftool")).unwrap()
    }

    fn sql(&self, sql: &str) -> Vec<String> {
        let conn = rusqlite::Connection::open(self.db()).unwrap();
        let mut q = conn.prepare(sql).unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

/// 種ごとに中身と大きさが違う PNG。
fn image(seed: u64, tags: &[&str], managed: bool) -> Vec<u8> {
    png(
        8 + seed as u32,
        8,
        seed,
        100,
        &[png_xmp(&xmp(tags, managed, ""), false)],
    )
}

fn names(f: &Folder) -> Vec<String> {
    f.entries().iter().map(|(n, _)| n.to_string()).collect()
}

fn tagged(lib: &Library, tag: &str) -> Vec<String> {
    let index = lib.index();
    names(index.tag_folder(index.tag(tag).unwrap()).unwrap())
}

fn untagged(lib: &Library) -> Vec<String> {
    names(lib.index().untagged())
}

fn all_tags(lib: &Library) -> Vec<String> {
    let mut v: Vec<_> = lib.index().tags().map(|(_, n)| n.to_string()).collect();
    v.sort();
    v
}

#[test]
fn タグごとに分けて平らに見せる() {
    let e = Env::new();
    e.write("a.png", &image(1, &["風景", "海"], false));
    e.write("sub/b.jpg", &jpeg(8, 8, 1, 50, &[jpeg_xmp(&xmp(&["海"], true, ""))]));
    e.write(
        "sub/deep/c.jxl",
        &jxl_container(&[
            jxl_box(b"xml ", &xmp(&["Sea"], true, "")),
            jxl_box(b"jxlc", &jxl_codestream(1, 50)),
        ]),
    );
    e.write("d.png", &image(4, &[], false));
    e.write("e.png", &image(5, &["SEA", "a:b"], false));
    e.write("hidden.png", &image(6, &["a/b"], false));
    e.write("broken.png", b"not an image");
    for skip in [
        ".trash/x.png",
        ".rusttagfs/staging/x.png",
        ".Trash-1000/files/x.png",
        "sub/$RECYCLE.BIN/S-1/$Rx.png",
        "folder.jpg",
        "memo.txt",
    ] {
        e.write(skip, &image(9, &["除外"], false));
    }
    let (lib, r) = e.open();
    assert_eq!((r.images, r.added, r.read, r.unreadable, r.hidden), (7, 7, 7, 1, 1));
    assert_eq!(tagged(&lib, "海"), ["a.png", "b.jpg"]);
    assert_eq!(tagged(&lib, "風景"), ["a.png"]);
    assert_eq!(tagged(&lib, "sea"), ["c.jxl", "e.png"]);
    // 読めない画像も見失わないように表示する
    assert_eq!(untagged(&lib), ["broken.png", "d.png"]);
    assert_eq!(lib.index().tags().count(), 3);
    let id = lib.index().untagged().get("d.png").unwrap();
    let info = lib.with_db(|db| db.info(id)).unwrap().unwrap();
    assert_eq!((info.width, info.height), (12, 8));
    assert!(lib.with_db(|db| db.xmp(id)).unwrap().unwrap().starts_with(b"<?xpacket"));
}

#[test]
fn 変更がなければ画像を読まない() {
    let e = Env::new();
    e.write("a.png", &image(1, &["海"], true));
    e.write("b.png", &image(2, &[], false));
    let before = e.open().0;
    let (after, r) = e.open();
    assert_eq!((r.images, r.read, r.added, r.changed, r.removed), (2, 0, 0, 0, 0));
    assert_eq!(tagged(&after, "海"), tagged(&before, "海"));
    let id = after.index().untagged().get("b.png").unwrap();
    assert_eq!(after.index().image(id), before.index().image(id));
}

#[test]
fn 同じ名前には番号を付けて変えない() {
    let e = Env::new();
    for (n, dir) in ["1", "2", "3"].iter().enumerate() {
        e.write(&format!("{dir}/a.png"), &image(n as u64 + 1, &["海"], true));
    }
    // 番号付きの名前を元から持つ画像を優先する
    e.write("4/a (2).png", &image(4, &["海"], true));
    let want = ["a (2).png", "a (3).png", "a (4).png", "a.png"];
    assert_eq!(tagged(&e.open().0, "海"), want);
    let path = |lib: &Library, name: &str| {
        let index = lib.index();
        let id = index.tag_folder(index.tag("海").unwrap()).unwrap().get(name).unwrap();
        index.image(id).unwrap().path.clone()
    };
    let lib = e.open().0;
    assert_eq!(path(&lib, "a.png"), Path::new("1/a.png"));
    assert_eq!(path(&lib, "a (2).png"), Path::new("4/a (2).png"));
    // 1つ目が消えても、ほかの番号は変わらない
    fs::remove_file(e.path("1/a.png")).unwrap();
    let (lib, r) = e.open();
    assert_eq!(r.removed, 1);
    assert_eq!(tagged(&lib, "海"), &want[..3]);
}

#[test]
fn 印のあるファイルはファイルのタグを正とする() {
    let e = Env::new();
    e.write("a.png", &image(1, &["海"], true));
    e.open();
    e.write("a.png", &image(2, &["山"], true));
    let (lib, r) = e.open();
    assert_eq!((r.changed, r.restored), (1, 0));
    assert!(tagged(&lib, "海").is_empty(), "画像がなくなったタグも残る");
    assert_eq!(tagged(&lib, "山"), ["a.png"]);
    // タグをすべて外した画像に、古いタグが戻らない
    e.write("a.png", &image(3, &[], true));
    let (lib, r) = e.open();
    assert_eq!((r.restored, untagged(&lib)), (0, vec!["a.png".to_owned()]));
}

#[test]
fn 外部で絵が変わると日時も変わる() {
    let e = Env::new();
    let date = |lib: &Library| lib.index().images().next().unwrap().1.image_date.unwrap();
    e.write("a.png", &image(1, &["海"], true));
    let first = date(&e.open().0);
    // どのファイルにも、同じ日時が書いてある
    e.write("a.png", &image(2, &["海"], true));
    let second = date(&e.open().0);
    assert_ne!(first / 1_000_000_000, second / 1_000_000_000);
    assert_eq!(
        e.sql("SELECT 'x' FROM pending_writes").len(),
        0,
        "ファイルのタグを正としたままにする"
    );
    // ファイルには前の日時が残っているが、タグだけの変更で前の日時に戻さない
    e.write("a.png", &image(2, &["山"], true));
    let (lib, _) = e.open();
    assert_eq!((date(&lib), tagged(&lib, "山")), (second, vec!["a.png".to_owned()]));
}

#[test]
fn 編集で消えたタグはDBから戻す() {
    let e = Env::new();
    e.write("a.png", &image(1, &["海", "a:b"], true));
    let id = {
        let lib = e.open().0;
        let index = lib.index();
        index
            .tag_folder(index.tag("海").unwrap())
            .unwrap()
            .get("a.png")
            .unwrap()
    };
    e.write("a.png", &png(99, 8, 7, 100, &[]));
    let (lib, r) = e.open();
    assert_eq!(r.restored, 1);
    assert_eq!(tagged(&lib, "海"), ["a.png"]);
    let image = lib.index().image(id).unwrap().clone();
    assert!(image.has_other_tags && image.image_date.is_some());
    let info = lib.with_db(|db| db.info(id)).unwrap().unwrap();
    assert_eq!(info.width, 99, "画像の情報は新しくなる");
    let xmp = String::from_utf8(lib.with_db(|db| db.xmp(id)).unwrap().unwrap()).unwrap();
    assert!(xmp.contains("海"), "控えの XMP は残る");
    assert_eq!(e.sql("SELECT value FROM other_tags"), ["a:b"]);
    assert_eq!(e.sql("SELECT 'x' FROM pending_writes").len(), 1);
}

#[test]
fn 書き込み待ちの間はDBのタグを正とする() {
    let e = Env::new();
    e.write("a.png", &image(1, &["海"], true));
    e.open();
    e.sql("INSERT INTO pending_writes (image_id) SELECT id FROM images RETURNING 'x'");
    // 印のあるファイルに別のタグが入っていても、まだ書いていない操作を失わない
    e.write("a.png", &image(2, &["山"], true));
    let (lib, r) = e.open();
    assert_eq!((r.changed, r.restored), (1, 0));
    assert_eq!(tagged(&lib, "海"), ["a.png"]);
    assert_eq!(e.sql("SELECT 'x' FROM pending_writes").len(), 1);
}

#[test]
fn 停止中の移動と改名は読み直さない() {
    let e = Env::new();
    e.write("a.png", &image(1, &["海"], true));
    e.write("b.png", &image(2, &["海"], true));
    e.open();
    fs::create_dir(e.path("sub")).unwrap();
    fs::rename(e.path("a.png"), e.path("sub/b.png")).unwrap();
    fs::rename(e.path("b.png"), e.path("sub/c.png")).unwrap();
    let (lib, r) = e.open();
    assert_eq!((r.moved, r.read, r.removed, r.images), (2, 0, 0, 2));
    assert_eq!(tagged(&lib, "海"), ["b.png", "c.png"]);
}

#[test]
fn 見分けのつかない移動は新しい画像として読む() {
    let e = Env::new();
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let put = |name: &str, tag: &str| {
        e.write(name, &image(1, &[tag], true));
        fs::File::options()
            .write(true)
            .open(e.path(name))
            .unwrap()
            .set_modified(time)
            .unwrap();
    };
    put("a.png", "海");
    put("b.png", "山");
    put("keep.png", "川");
    e.open();
    fs::rename(e.path("a.png"), e.path("c.png")).unwrap();
    fs::rename(e.path("b.png"), e.path("d.png")).unwrap();
    let (lib, r) = e.open();
    assert_eq!((r.moved, r.added, r.removed), (0, 2, 2));
    assert_eq!(
        (tagged(&lib, "海"), tagged(&lib, "山")),
        (vec!["c.png".into()], vec!["d.png".into()])
    );
}

/// 続けて作ったファイルなどでは、更新時刻が重なることがある。
#[test]
fn 更新時刻が重なってもフォルダごとの移動を見分ける() {
    let e = Env::new();
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let names = ["a.png", "b.png", "x/same.png", "y/same.png"];
    e.write("keep.png", &image(2, &["川"], true));
    for n in names {
        e.write(&format!("old/{n}"), &image(1, &["海"], true));
        let f = fs::File::options()
            .write(true)
            .open(e.path(&format!("old/{n}")))
            .unwrap();
        f.set_modified(time).unwrap();
    }
    e.open();
    fs::rename(e.path("old"), e.path("new")).unwrap();
    let (lib, r) = e.open();
    // 名前まで同じものが2つあれば、決めつけない
    assert_eq!((r.moved, r.added, r.removed, r.images), (2, 2, 2, 5));
    assert_eq!(tagged(&lib, "海")[..2], ["a.png", "b.png"]);
}

#[test]
fn 元フォルダが空ならDBの記録を消さずに止まる() {
    let e = Env::new();
    e.write("a.png", &image(1, &["海"], true));
    e.open();
    fs::remove_file(e.path("a.png")).unwrap();
    assert!(matches!(
        Library::open(&e.path(""), &e.db(), Path::new("exiftool")),
        Err(Error::SourceEmpty(1))
    ));
    assert_eq!(e.sql("SELECT name FROM images"), ["a.png"]);
    assert!(Library::open(&e.path("missing"), &e.db(), Path::new("exiftool")).is_err());
}

#[cfg(unix)]
#[test]
fn 読めないフォルダの画像の記録は消さない() {
    use std::os::unix::fs::PermissionsExt;
    let e = Env::new();
    e.write("a.png", &image(1, &["海"], true));
    e.write("locked/b.png", &image(2, &["山"], true));
    e.open();
    let set = |mode| fs::set_permissions(e.path("locked"), fs::Permissions::from_mode(mode)).unwrap();
    set(0);
    if fs::read_dir(e.path("locked")).is_ok() {
        set(0o755);
        panic!("root で実行すると、このテストは確かめられません");
    }
    e.write("b.png", &image(3, &["川"], true));
    let result = Library::open(&e.path(""), &e.db(), Path::new("exiftool"));
    set(0o755);
    let (lib, r) = result.unwrap();
    assert_eq!((r.scan_errors, r.removed, r.images), (1, 0, 2));
    // 別のタグなら、名前は重ならない
    assert_eq!(tagged(&lib, "川"), ["b.png"]);
    assert_eq!(tagged(&e.open().0, "山"), ["b.png"]);
}

#[test]
fn 日本語と絵文字と結合文字を扱う() {
    let e = Env::new();
    e.write("か\u{3099}🌊.png", &image(1, &["か\u{3099}🌊"], false));
    let (lib, _) = e.open();
    assert_eq!(all_tags(&lib), ["が🌊"]);
    assert_eq!(tagged(&lib, "が🌊"), ["か\u{3099}🌊.png"], "ファイル名は変えない");
    assert_eq!(e.open().1.read, 0);
}

/// 版4の形に戻したDB。
fn old_db(e: &Env) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(e.db()).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys = 0;
         CREATE TABLE old (
             id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL UNIQUE, name TEXT NOT NULL UNIQUE,
             size INTEGER NOT NULL, mtime INTEGER NOT NULL, image_date INTEGER, managed INTEGER NOT NULL,
             format TEXT, width INTEGER, height INTEGER, body_len INTEGER, body_hash BLOB,
             caseless TEXT NOT NULL DEFAULT '');
         INSERT INTO old SELECT id, path, name, size, mtime, image_date, managed, format, width, height, body_len,
             body_hash, name FROM images;
         DROP TABLE images;
         ALTER TABLE old RENAME TO images;
         CREATE INDEX images_body ON images (format, width, height, body_len);
         CREATE INDEX images_caseless ON images (caseless);
         ALTER TABLE image_tags DROP COLUMN name;
         ALTER TABLE pending_writes DROP COLUMN place;
         PRAGMA user_version = 4",
    )
    .unwrap();
    conn
}

/// 版4までは、表示名の番号を全体で付けていた。見えている名前と番号は、版5にしても変えない。
#[test]
fn 版4の表示名を引き継ぐ() {
    let e = Env::new();
    e.write("1/a.png", &image(1, &["海", "山"], true));
    e.write("2/b.png", &image(2, &["海"], true));
    e.write("3/c.png", &image(3, &[], true));
    e.write("4/d.png", &image(4, &["海"], true));
    drop(e.open());
    let conn = old_db(&e);
    conn.execute_batch(
        "UPDATE images SET name = 'a (2).png' WHERE path = '1/a.png';
         UPDATE images SET name = 'c (3).png' WHERE path = '3/c.png';
         DELETE FROM images WHERE path = '4/d.png';
         INSERT INTO pending_writes (image_id) VALUES (1);",
    )
    .unwrap();
    drop(conn);
    fs::remove_file(e.path("4/d.png")).unwrap();
    for _ in 0..2 {
        let (lib, r) = e.open();
        assert_eq!((r.images, r.read, lib.waiting_writes()), (3, 0, 1));
        assert_eq!(tagged(&lib, "海"), ["a (2).png", "b.png"]);
        assert_eq!(tagged(&lib, "山"), ["a (2).png"]);
        assert_eq!(untagged(&lib), ["c (3).png"]);
    }
    assert_eq!(
        e.sql("SELECT name FROM images ORDER BY id"),
        ["a.png", "b.png", "c (3).png"]
    );
    // 消した画像の番号を使い回さない
    e.write("5/e.png", &image(5, &["川"], true));
    let lib = e.open().0;
    let index = lib.index();
    let id = index.tag_folder(index.tag("川").unwrap()).unwrap().get("e.png");
    assert_eq!(id, Some(5));
}

/// DB がなくても、画像だけからタグごとの名前を戻せる。
#[test]
fn タグごとの名前を画像から読む() {
    let e = Env::new();
    let names = |list: &[&str]| {
        let items: String = list.iter().map(|n| format!("<rdf:li>{n}</rdf:li>")).collect();
        format!("<rusttagfs:Names><rdf:Bag>{items}</rdf:Bag></rusttagfs:Names>")
    };
    let put = |file: &str, seed: u64, tags: &[&str], list: &[&str]| {
        let packet = xmp(tags, true, &names(list));
        e.write(file, &png(8 + seed as u32, 8, seed, 100, &[png_xmp(&packet, false)]));
    };
    put(
        "a.png",
        1,
        &["Sea", "山"],
        &["SEA/01.png", "ない/x.png", "山/x.jpg", "山", "山/.x.png"],
    );
    put("b.png", 2, &["Sea"], &["Sea/01.png"]);
    put("sub/a.png", 3, &["山"], &[]);
    let lib = e.open().0;
    assert_eq!(tagged(&lib, "Sea"), ["01 (2).png", "01.png"]);
    assert_eq!(tagged(&lib, "山"), ["a (2).png", "a.png"], "使えない名前は無視する");
    drop(lib);
    let (lib, r) = e.open();
    assert_eq!(r.read, 0);
    assert_eq!(tagged(&lib, "Sea"), ["01 (2).png", "01.png"]);
    drop(lib);
    // 元のファイル名を変えても、付けた名前は変わらない
    fs::rename(e.path("a.png"), e.path("c.png")).unwrap();
    let lib = e.open().0;
    assert_eq!(tagged(&lib, "Sea"), ["01 (2).png", "01.png"]);
    assert_eq!(tagged(&lib, "山"), ["a (2).png", "c.png"]);
}

#[test]
fn 前の版のDBを引き継ぐ() {
    let e = Env::new();
    e.write("a.png", &image(1, &["海"], true));
    drop(e.open());
    // 版1には、似た画像の表がなかった
    let conn = old_db(&e);
    conn.execute_batch(
        "DROP TABLE overwritten; DROP TABLE compared; DROP TABLE looks; DROP TABLE decided; 
         DROP INDEX images_caseless; ALTER TABLE images DROP COLUMN caseless; PRAGMA user_version = 1",
    )
    .unwrap();
    drop(conn);
    let (lib, report) = e.open();
    assert_eq!((report.images, report.read), (1, 0));
    assert!(lib.index().tag("海").is_some());
    assert!(lib.similar_known().unwrap().looks.is_empty());
}

#[test]
fn 版3のDBに上書き前の記録を足す() {
    let e = Env::new();
    e.write("a.png", &image(1, &["海"], true));
    drop(e.open());
    let conn = old_db(&e);
    conn.execute_batch("DROP TABLE overwritten; PRAGMA user_version = 3")
        .unwrap();
    drop(conn);
    let (lib, report) = e.open();
    assert_eq!((report.images, report.read), (1, 0));
    assert_eq!(tagged(&lib, "海"), ["a.png"]);
    assert!(e.sql("SELECT path FROM overwritten").is_empty());
}

/// 版2の Windows 版は、自作の関数を使う索引を作っていた。関数のない CachyOS 版でも書き込めること。
#[test]
fn 前の版のWindowsのDBも引き継ぐ() {
    let e = Env::new();
    e.write("a.png", &image(1, &["海"], true));
    drop(e.open());
    let conn = old_db(&e);
    let flags =
        rusqlite::functions::FunctionFlags::SQLITE_UTF8 | rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("fold", 1, flags, |c| Ok(c.get::<String>(0)?.to_uppercase()))
        .unwrap();
    conn.execute_batch(
        "DROP TABLE overwritten; DROP INDEX images_caseless; ALTER TABLE images DROP COLUMN caseless;
         CREATE INDEX images_fold ON images (fold(name)); PRAGMA user_version = 2",
    )
    .unwrap();
    drop(conn);
    e.write("b.png", &image(2, &["海"], true));
    let (lib, report) = e.open();
    assert_eq!((report.images, report.read), (2, 1));
    assert_eq!(tagged(&lib, "海"), ["a.png", "b.png"]);
    assert_eq!(e.sql("SELECT caseless FROM images ORDER BY id"), ["A.PNG", "B.PNG"]);
    assert!(
        e.sql("SELECT name FROM sqlite_master WHERE name = 'images_fold'")
            .is_empty()
    );
}

/// CachyOS で並べた名前を Windows で開くと、後の方に番号が付く。
#[test]
fn 大文字小文字だけが違う表示名() {
    let e = Env::new();
    e.write("1/a.png", &image(1, &["海"], true));
    e.write("2/b.png", &image(2, &["海"], true));
    drop(e.open());
    let conn = rusqlite::Connection::open(e.db()).unwrap();
    conn.execute_batch(
        "UPDATE image_tags SET name = 'A.png' WHERE image_id = (SELECT id FROM images WHERE name = 'b.png')",
    )
    .unwrap();
    drop(conn);
    let want = if cfg!(windows) {
        ["A (2).png", "a.png"]
    } else {
        ["A.png", "a.png"]
    };
    for _ in 0..2 {
        let (lib, report) = e.open();
        assert_eq!((report.images, report.read), (2, 0));
        assert_eq!(tagged(&lib, "海"), want);
    }
}

#[test]
fn 元フォルダを丸ごと写しても続きから使える() {
    let e = Env::new();
    e.write("1/a.png", &image(1, &["海"], true));
    e.write("2/a.png", &image(2, &["海"], true));
    let db = |root: &Path| {
        fs::create_dir_all(tagfs_core::db_dir(root)).unwrap();
        tagfs_core::db_dir(root).join(tagfs_core::DB_FILE)
    };
    let open = |root: &Path| Library::open(root, &db(root), Path::new("exiftool"));
    let (lib, _) = open(&e.path("")).unwrap();
    lib.create_folder(tagfs_core::Node::Tagged, "空のタグ").unwrap();
    drop(lib);
    let copy = e.dir.path().join("写し");
    copy_all(&e.path(""), &copy);
    let (lib, report) = open(&copy).unwrap();
    assert_eq!((report.images, report.read), (2, 0));
    assert_eq!(all_tags(&lib), ["海", "空のタグ"]);
    assert_eq!(tagged(&lib, "海"), ["a (2).png", "a.png"]);
    drop(lib);
    // 元フォルダの中にある、別の元フォルダは断る
    copy_all(&copy, &e.path("3/中"));
    assert!(matches!(open(&e.path("")), Err(Error::Nested(p)) if p == Path::new("3").join("中")));
}

/// 更新日時を保って写す（エクスプローラーや Dolphin と同じ）。
fn copy_all(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let (from, to) = (entry.as_ref().unwrap().path(), to.join(entry.unwrap().file_name()));
        if from.is_dir() {
            copy_all(&from, &to);
            continue;
        }
        fs::copy(&from, &to).unwrap();
        let time = fs::metadata(&from).unwrap().modified().unwrap();
        fs::File::options()
            .write(true)
            .open(&to)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }
}
