//! 実際にマウントして確かめる。Linux では /dev/fuse と fusermount3、Windows では WinFsp が必要。
#![allow(non_snake_case)]

mod common;

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

#[cfg(windows)]
use common::trash;
use common::{Env, names};
use tagfs_meta::testimg::{jpeg, jpeg_xmp, png, png_xmp, xmp};

#[test]
fn 一覧と中身と属性() {
    let mut e = Env::new();
    let a = png(300, 300, 1, 8192, &[png_xmp(&xmp(&["風景", "海"], true, ""), false)]);
    let b = jpeg(64, 64, 2, 700_000, &[jpeg_xmp(&xmp(&["海"], false, ""))]);
    let c = png(8, 8, 3, 100, &[]);
    e.write("a.png", &a);
    e.write("sub/b.jpg", &b);
    e.write("sub/deep/a.png", &c);
    e.mount();
    assert_eq!(names(&e.mnt("")), ["タグあり", "タグなし"]);
    assert_eq!(names(&e.mnt("タグあり")), ["海", "風景"]);
    assert_eq!(names(&e.mnt("タグあり/海")), ["a.png", "b.jpg"]);
    assert_eq!(names(&e.mnt("タグなし")), ["a (2).png"]);
    for (path, data) in [
        ("タグあり/海/a.png", &a),
        ("タグあり/海/b.jpg", &b),
        ("タグなし/a (2).png", &c),
    ] {
        assert_eq!(&fs::read(e.mnt(path)).unwrap(), data, "{path}");
        assert_eq!(fs::metadata(e.mnt(path)).unwrap().len(), data.len() as u64);
    }
    // 日時は、記録があれば取り込んだときの画像の日時、なければ元ファイルの日時
    let time = |p: PathBuf| fs::metadata(p).unwrap().modified().unwrap();
    assert_eq!(
        time(e.mnt("タグあり/海/a.png")),
        // Windows の時刻は100ナノ秒単位
        UNIX_EPOCH
            + Duration::from_nanos(if cfg!(windows) {
                1_767_323_045_123_456_700
            } else {
                1_767_323_045_123_456_789
            })
    );
    assert_eq!(time(e.mnt("タグあり/海/b.jpg")), time(e.src("sub/b.jpg")));
    // 同じ画像でも、フォルダが違えば inode が違う
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::MetadataExt;
        let inode = |p: &str| fs::metadata(e.mnt(p)).unwrap().ino();
        assert_ne!(inode("タグあり/海/a.png"), inode("タグあり/風景/a.png"));
    }
    for missing in ["x", "タグあり/x", "タグあり/海/x.png", "タグなし/a.png", ".Trash-1000"] {
        assert_eq!(
            fs::metadata(e.mnt(missing)).unwrap_err().kind(),
            ErrorKind::NotFound,
            "{missing}"
        );
    }
    e.stop("-INT");
}

#[test]
fn 五千枚の一覧に抜けと重なりがない() {
    let mut e = Env::new();
    let data = jpeg(8, 8, 1, 10, &[jpeg_xmp(&xmp(&["海"], true, ""))]);
    let want: HashSet<String> = (0..5000)
        .map(|i| format!("とても長い日本語のファイル名_{i:04}.jpg"))
        .collect();
    want.iter().for_each(|n| e.write(n, &data));
    e.mount();
    let got = names(&e.mnt("タグあり/海"));
    assert_eq!(got.len(), 5000);
    assert_eq!(got.into_iter().collect::<HashSet<_>>(), want);
    e.stop("-TERM");
}

#[test]
fn 複数のスレッドから同時に読む() {
    let mut e = Env::new();
    let images: Vec<_> = (0..8)
        .map(|i| jpeg(8, 8, i + 1, 2_000_000, &[jpeg_xmp(&xmp(&["海"], true, ""))]))
        .collect();
    images
        .iter()
        .enumerate()
        .for_each(|(i, d)| e.write(&format!("{i}.jpg"), d));
    e.mount();
    std::thread::scope(|s| {
        for n in 0..16 {
            let (e, images) = (&e, &images);
            s.spawn(move || {
                for i in 0..8 {
                    let i = (i + n) % 8;
                    let mut out = Vec::new();
                    File::open(e.mnt(&format!("タグあり/海/{i}.jpg")))
                        .unwrap()
                        .read_to_end(&mut out)
                        .unwrap();
                    assert!(out == images[i], "{i}");
                }
            });
        }
    });
    e.stop("-TERM");
}

#[cfg(not(windows))]
#[test]
fn 開いたままのファイルがあっても終了する() {
    let mut e = Env::new();
    e.write("a.png", &png(8, 8, 1, 100, &[png_xmp(&xmp(&["海"], true, ""), false)]));
    e.mount();
    let open = File::open(e.mnt("タグあり/海/a.png")).unwrap();
    fs::rename(e.mnt("タグあり/海"), e.mnt("タグあり/山")).unwrap();
    e.stop("-TERM");
    drop(open);
    // 開いていて書けなかったタグは、次の起動で書く
    e.mount();
    assert_eq!(names(&e.mnt("タグあり")), ["山"]);
    e.stop("-TERM");
    let m = tagfs_meta::read_metadata(&e.src("a.png")).unwrap();
    assert_eq!(m.subjects, ["山"]);
}

#[cfg(not(windows))]
#[test]
fn 危険な組み合わせは拒否する() {
    let mut e = Env::new();
    e.write("a.png", &png(8, 8, 1, 100, &[]));
    fs::create_dir_all(e.src("inside")).unwrap();
    assert!(e.fails(&e.src(""), &e.src("inside")).contains("互いに含まない"));
    assert!(e.fails(&e.src("inside"), &e.src("")).contains("互いに含まない"));
    assert!(e.fails(&e.src("なし"), &e.mnt("")).contains("開けません"));
    let full = e.dir.path().join("full");
    fs::create_dir_all(full.join("x")).unwrap();
    assert!(e.fails(&e.src(""), &full).contains("空ではありません"));
    // 二重起動
    e.mount();
    let other = e.dir.path().join("other");
    fs::create_dir(&other).unwrap();
    assert!(e.fails(&e.src(""), &other).contains("既に使われています"));
    e.stop("-TERM");
    // 止めた後は、もう一度起動できる
    e.mount();
    e.stop("-TERM");
}

#[test]
fn 書き戻しを待っている画像も正しい大きさで読める() {
    let mut e = Env::new();
    let plain = png(8, 8, 1, 100, &[]);
    e.write("a.png", &png(8, 8, 1, 100, &[png_xmp(&xmp(&["海"], true, ""), false)]));
    e.mount();
    e.stop("-TERM");
    // 編集で消えたタグは、起動した後に書き戻される。日時が新しいと2秒待つので、古くしておく
    e.write("a.png", &plain);
    let old = std::time::SystemTime::now() - Duration::from_secs(3600);
    let file = File::options().write(true).open(e.src("a.png")).unwrap();
    file.set_modified(old).unwrap();
    drop(file);
    e.mount();
    let mut file = File::open(e.mnt("タグあり/海/a.png")).unwrap();
    let size = file.metadata().unwrap().len();
    let mut data = Vec::new();
    file.read_to_end(&mut data).unwrap();
    assert!(data.len() > plain.len());
    assert_eq!(size, data.len() as u64);
    assert_eq!(fs::read(e.src("a.png")).unwrap(), data);
    drop(file);
    e.stop("-TERM");
    let m = tagfs_meta::read_metadata(&e.src("a.png")).unwrap();
    assert_eq!(m.subjects, ["海"]);
}

#[cfg(windows)]
mod windows_only {
    use std::os::windows::fs::OpenOptionsExt;

    use super::*;

    /// 開いているものの、ドライブ名を除いたパス。ドライブ名を含むパスは、管理者の権限でマウントしないと答えられない。
    fn final_path(file: &File) -> String {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, VOLUME_NAME_NONE};
        let mut buf = [0; 512];
        // SAFETY: ハンドルと書き込み先は、呼び出しが終わるまで有効
        let n = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut buf, VOLUME_NAME_NONE) };
        String::from_utf16(&buf[..n as usize]).unwrap()
    }

    #[test]
    fn 大文字小文字を区別しない() {
        let mut e = Env::new();
        let tags = |t: &str| vec![jpeg_xmp(&xmp(&[t], true, ""))];
        let (a, b) = (jpeg(8, 8, 1, 100, &tags("Sky")), jpeg(8, 8, 2, 100, &tags("Sky")));
        e.write("1/a.jpg", &a);
        e.write("2/A.JPG", &b);
        e.mount();
        let got = names(&e.mnt("タグあり/sky"));
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got.iter().any(|n| n.to_lowercase() == "a (2).jpg"), "{got:?}");
        let read = |n: &str| fs::read(e.mnt("タグあり/SKY").join(n)).unwrap();
        assert_eq!(read("A.jpg"), read("a.JPG"));
        let mut both = [read("a.jpg"), read("A (2).jpg")];
        both.sort();
        let mut want = [a, b];
        want.sort();
        assert!(both == want);
        // 開いたものの名前は、本当の大文字小文字で答える
        let open = File::open(e.mnt("タグあり/sKY/a.JPG")).unwrap();
        let real = final_path(&open);
        assert!(
            real.starts_with(r"\タグあり\Sky\") && got.contains(&real.rsplit('\\').next().unwrap().to_owned()),
            "{real}"
        );
        e.stop("");
    }

    #[test]
    fn 変更は受け付けない() {
        let mut e = Env::new();
        let data = png(8, 8, 1, 100, &[png_xmp(&xmp(&["海"], true, ""), false)]);
        e.write("a.png", &data);
        e.mount();
        let a = e.mnt("タグあり/海/a.png");
        assert!(fs::remove_file(&a).is_err());
        assert!(fs::write(&a, b"x").is_err());
        assert!(fs::write(e.mnt("タグなし/b.png"), &data).is_err());
        assert!(fs::write(e.mnt("b.png"), &data).is_err());
        assert!(fs::create_dir(e.mnt("タグあり/山")).is_err());
        assert!(fs::rename(&a, e.mnt("タグなし/a.png")).is_err());
        assert!(fs::remove_dir_all(e.mnt("タグあり/海")).is_err());
        // 閉じたら消すように頼んで開いても、消えない
        const DELETE: u32 = 0x0001_0000;
        const DELETE_ON_CLOSE: u32 = 0x0400_0000;
        let opened = File::options()
            .access_mode(DELETE)
            .custom_flags(DELETE_ON_CLOSE)
            .open(&a);
        drop(opened);
        assert_eq!(fs::read(&a).unwrap(), data);
        e.stop("");
        assert_eq!(fs::read(e.src("a.png")).unwrap(), data);
        assert!(trash(&e).is_empty());
    }

    #[test]
    fn 開いたままのファイルがあっても終了する() {
        let mut e = Env::new();
        e.write("a.png", &png(8, 8, 1, 100, &[]));
        e.mount();
        let mut open = File::open(e.mnt("タグなし/a.png")).unwrap();
        e.stop("");
        assert!(open.read_to_end(&mut Vec::new()).is_err());
        drop(open);
        e.mount();
        assert_eq!(names(&e.mnt("タグなし")), ["a.png"]);
        e.stop("");
    }

    #[test]
    fn 使えないマウント先は拒否する() {
        let mut e = Env::new();
        e.write("a.png", &png(8, 8, 1, 100, &[]));
        let folder = e.dir.path().join("data");
        assert!(e.fails(&e.src(""), &folder).contains("ドライブ文字にしてください"));
        assert!(e.fails(&e.src(""), "C:".as_ref()).contains("既に使われています"));
        assert!(e.fails(&e.src("なし"), &e.mnt("")).contains("開けません"));
        e.mount();
        assert!(e.fails(&e.src(""), &e.mnt("")).contains("既に使われています"));
        // 二重起動
        let other = Env::new();
        assert!(
            e.fails(&e.src(""), &other.mnt(""))
                .contains("この元フォルダは、既に使われています")
        );
        e.stop("");
    }

    #[test]
    fn 容量は元フォルダのドライブの値を答える() {
        use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW};
        use windows::core::HSTRING;
        let mut e = Env::new();
        e.write("a.png", &png(8, 8, 1, 100, &[]));
        e.mount();
        let total = |p: PathBuf| {
            let mut total = 0;
            // SAFETY: 渡す文字列と書き込み先は、呼び出しが終わるまで有効
            unsafe { GetDiskFreeSpaceExW(&HSTRING::from(p.as_path()), None, Some(&mut total), None) }.unwrap();
            total
        };
        assert_eq!(total(e.mnt("")), total(e.src("")));
        // 固定ドライブ（DRIVE_FIXED）
        // SAFETY: 渡す文字列は、呼び出しが終わるまで有効
        assert_eq!(unsafe { GetDriveTypeW(&HSTRING::from(e.mnt("").as_path())) }, 3);
        e.stop("");
    }
}
