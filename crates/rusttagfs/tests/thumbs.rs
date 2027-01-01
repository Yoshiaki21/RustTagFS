//! サムネイルを先に作り、Dolphin の保存場所へ配る。
#![cfg(target_os = "linux")]

mod common;

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use common::{Env, files, until};
use tagfs_similar::image::{self, Rgb, RgbImage};

const RED: [u8; 3] = [220, 0, 0];
const BLUE: [u8; 3] = [0, 0, 220];

fn picture(path: &Path, color: [u8; 3]) {
    RgbImage::from_pixel(600, 400, Rgb(color)).save(path).unwrap();
}

fn cache(e: &Env) -> PathBuf {
    e.dir.path().join("data/thumbnails/large")
}

struct Thumb {
    file: PathBuf,
    texts: HashMap<String, String>,
}

/// 置かれているサムネイル。鍵は、マウント先からの URI の残り。
fn thumbs(e: &Env) -> HashMap<String, Thumb> {
    let at = format!("file://{}/", e.mnt("").to_str().unwrap().trim_end_matches('/'));
    let found = fs::read_dir(cache(e)).into_iter().flatten().map(|f| f.unwrap().path());
    let done = found.filter(|p| p.extension().is_some_and(|x| x == "png"));
    done.filter_map(|file| {
        let data = fs::read(&file).ok()?;
        let mut texts = HashMap::new();
        let mut rest = &data[8..];
        while rest.len() > 12 {
            let len = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            if &rest[4..8] == b"tEXt" {
                let text = String::from_utf8(rest[8..8 + len].to_vec()).unwrap();
                let (k, v) = text.split_once('\0').unwrap();
                texts.insert(k.to_owned(), v.to_owned());
            }
            rest = &rest[12 + len..];
        }
        let uri = texts["Thumb::URI"].strip_prefix(&at).unwrap().to_owned();
        Some((uri, Thumb { file, texts }))
    })
    .collect()
}

/// この場所に、今の更新日時の、この色のサムネイルがあるか。
fn shows(e: &Env, uri: &str, path: &str, color: [u8; 3]) -> bool {
    let Ok(m) = fs::metadata(e.mnt(path)) else { return false };
    let time = m.modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_secs();
    thumbs(e).get(uri).is_some_and(|t| {
        let image = image::open(&t.file).unwrap().into_rgb8();
        assert_eq!(image.dimensions(), (256, 171));
        t.texts["Thumb::MTime"] == time.to_string() && image.get_pixel(99, 99).0 == color
    })
}

const TAGGED: &str = "%E3%82%BF%E3%82%B0%E3%81%82%E3%82%8A";
const UNTAGGED: &str = "%E3%82%BF%E3%82%B0%E3%81%AA%E3%81%97";

fn originals(e: &Env) -> usize {
    files(e, ".rusttagfs/thumbs").len()
}

#[test]
fn 操作に合わせて配り直す() {
    let mut e = Env::new();
    picture(&e.src("a.png"), RED);
    e.mount();
    until("タグなしに配る", || {
        shows(&e, &format!("{UNTAGGED}/a.png"), "タグなし/a.png", RED)
    });
    assert_eq!(originals(&e), 1);
    let thumb = &thumbs(&e)[&format!("{UNTAGGED}/a.png")];
    assert!(
        !thumb.texts.contains_key("Thumb::Size"),
        "タグを書くと大きさが変わるため"
    );

    // 移動と改名
    fs::create_dir(e.mnt("タグあり/x")).unwrap();
    fs::rename(e.mnt("タグなし/a.png"), e.mnt("タグあり/x/b #1.png")).unwrap();
    let moved = format!("{TAGGED}/x/b%20%231.png");
    until("移動先に配る", || shows(&e, &moved, "タグあり/x/b #1.png", RED));
    until("移動元の分を消す", || thumbs(&e).len() == 1);

    // タグのフォルダの改名
    fs::rename(e.mnt("タグあり/x"), e.mnt("タグあり/y")).unwrap();
    let named = format!("{TAGGED}/y/b%20%231.png");
    until("改名に合わせる", || {
        shows(&e, &named, "タグあり/y/b #1.png", RED) && thumbs(&e).len() == 1
    });
    assert_eq!(originals(&e), 1, "作り直さない");

    // 上書き。原本は、操作から2秒待って作る
    let new = e.root.join("new.png");
    picture(&new, BLUE);
    let mut f = fs::File::create(e.mnt("タグあり/y/b #1.png")).unwrap();
    f.write_all(&fs::read(&new).unwrap()).unwrap();
    drop(f);
    until("新しい絵にする", || {
        shows(&e, &named, "タグあり/y/b #1.png", BLUE)
    });

    // タグがなくなると、実ファイルの名前で見える
    fs::remove_file(e.mnt("タグあり/y/b #1.png")).unwrap();
    until("タグなしへ戻る", || {
        shows(&e, &format!("{UNTAGGED}/a.png"), "タグなし/a.png", BLUE) && thumbs(&e).len() == 1
    });
    fs::remove_file(e.mnt("タグなし/a.png")).unwrap();
    until("画像を消したら、配った分も消す", || {
        thumbs(&e).is_empty()
    });
    e.stop("-TERM");
    picture(&e.src("c.png"), RED);
    e.mount();
    until("使われない原本を消す", || originals(&e) == 1);
}

#[test]
fn 同じ日時の画像が名前を入れ替えても間違えない() {
    let mut e = Env::new();
    picture(&e.src("a.png"), RED);
    picture(&e.src("b.png"), BLUE);
    let time = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let set = |n: &str| {
        fs::File::options()
            .append(true)
            .open(e.src(n))
            .unwrap()
            .set_modified(time)
            .unwrap()
    };
    set("a.png");
    set("b.png");
    e.mount();
    let (a, b) = (format!("{UNTAGGED}/a.png"), format!("{UNTAGGED}/b.png"));
    until("配る", || {
        shows(&e, &a, "タグなし/a.png", RED) && shows(&e, &b, "タグなし/b.png", BLUE)
    });
    let mv = |x: &str, y: &str| fs::rename(e.mnt(&format!("タグなし/{x}")), e.mnt(&format!("タグなし/{y}"))).unwrap();
    mv("a.png", "t.png");
    mv("b.png", "a.png");
    mv("t.png", "b.png");
    until("入れ替わる", || {
        shows(&e, &a, "タグなし/a.png", BLUE) && shows(&e, &b, "タグなし/b.png", RED) && thumbs(&e).len() == 2
    });
}

#[test]
fn ほかのソフトのサムネイルを変えず_止まっている間の変更に合わせる() {
    let mut e = Env::new();
    for n in ["a.png", "b.png", "c.png"] {
        picture(&e.src(n), RED);
        // 重複とみなされないように、少しだけ変える
        let mut i = image::open(e.src(n)).unwrap().into_rgb8();
        i.put_pixel(0, 0, Rgb([n.as_bytes()[0], 0, 0]));
        i.save(e.src(n)).unwrap();
    }
    e.mount();
    until("3枚とも配る", || thumbs(&e).len() == 3);
    e.stop("-TERM");
    // b のものを、ほかのソフトが作ったことにする
    let other = &thumbs(&e)[&format!("{UNTAGGED}/b.png")].file;
    let data = fs::read(other).unwrap();
    let at = data.windows(18).position(|w| w == b"Software\0RustTagFS").unwrap();
    let mut data2 = data.clone();
    data2[at + 9] = b'X';
    fs::write(other, &data2).unwrap();
    fs::remove_file(e.src("a.png")).unwrap();
    fs::remove_file(e.src("b.png")).unwrap();
    let kept = fs::metadata(&thumbs(&e)[&format!("{UNTAGGED}/c.png")].file).unwrap();
    e.mount();
    until("消えた画像の分を消す", || thumbs(&e).len() == 2);
    assert_eq!(fs::read(other).unwrap(), data2);
    let now = fs::metadata(&thumbs(&e)[&format!("{UNTAGGED}/c.png")].file).unwrap();
    assert_eq!(
        now.modified().unwrap(),
        kept.modified().unwrap(),
        "有効なものは作り直さない"
    );
}

#[test]
fn 設定に従う() {
    let mut e = Env::new();
    picture(&e.src("a.png"), RED);
    fs::create_dir(e.src(".conf")).unwrap();
    fs::write(e.src(".conf/tree.toml"), "[folders]\n\"p/q\" = \"x\"\n").unwrap();
    let conf = e.dir.path().join("data/rusttagfs");
    fs::create_dir_all(&conf).unwrap();
    fs::write(conf.join("config.toml"), "[thumbnails]\nplaces = [\"p/q\"]\n").unwrap();
    e.mount();
    fs::create_dir(e.mnt("タグあり/x")).unwrap();
    fs::rename(e.mnt("タグなし/a.png"), e.mnt("タグあり/x/a.png")).unwrap();
    until("ツリーのフォルダにも配る", || {
        shows(&e, "p/q/a.png", "p/q/a.png", RED) && shows(&e, &format!("{TAGGED}/x/a.png"), "タグあり/x/a.png", RED)
    });
    e.stop("-TERM");
    fs::remove_dir_all(cache(&e)).unwrap();
    fs::write(conf.join("config.toml"), "[thumbnails]\nenabled = false\n").unwrap();
    e.mount();
    e.stop("-TERM");
    assert!(!cache(&e).exists());
}
