//! タグの書き込みのテスト。ExifTool が必要。Linux では cjxl・djxl・ImageMagick も使う。
#![allow(non_snake_case)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
use tagfs_meta::testimg::jxl_codestream;
use tagfs_meta::testimg::{jpeg, jpeg_segment, jpeg_xmp, jxl_box, jxl_container, noise, png, png_chunk, png_xmp, xmp};
use tagfs_meta::{Metadata, TagUpdate, Writer, XmpKind, body_hash, carry_texts, check, read_metadata};

const DATE: i64 = 1_767_323_045_123_456_789;
const PROMPT: &str = "<dc:description><rdf:Alt><rdf:li xml:lang='x-default'>1girl, solo,\n&lt;lora:a&gt; 猫</rdf:li></rdf:Alt></dc:description>\
    <y:Seed xmlns:y='https://example.com/ns/'>396286414473170</y:Seed>\
    <y:Parameters xmlns:y='https://example.com/ns/'>{\"width\":2720, \"a\":\"\\\\n\"}</y:Parameters>";

fn run(cmd: &str, args: &[&str], dir: &Path) -> String {
    let out = Command::new(cmd)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("{cmd}: {e}"));
    assert!(
        out.status.success(),
        "{cmd} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn tags(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn update<'a>(subjects: &'a [String], backup: Option<&'a [u8]>) -> TagUpdate<'a> {
    TagUpdate {
        subjects,
        names: &[],
        image_date: DATE,
        backup,
        always_restore: false,
    }
}

/// ExifTool から見た全項目。書き込みで変わってよいもの（ファイルの情報など）は除く。
fn seen(path: &Path) -> String {
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/exiftool.config");
    let args = [
        "-config",
        config.to_str().unwrap(),
        "-G1",
        "-s",
        "-a",
        "-struct",
        "-x",
        "XMPToolkit",
    ];
    let args = [
        &args[..],
        &["--System:all", "--ExifTool:all", "--Jpeg2000:all", "--Composite:all"],
    ]
    .concat();
    let out = run(
        "exiftool",
        &[&args[..], &[path.to_str().unwrap()]].concat(),
        Path::new("/"),
    );
    let mut lines: Vec<_> = out.lines().collect();
    lines.sort_unstable();
    lines.join("\n")
}

#[cfg(target_os = "linux")]
fn plain_jpeg(dir: &Path) {
    run("convert", &["plain.png", "-quality", "90", "plain.jpg"], dir);
}

#[cfg(target_os = "linux")]
fn jxl_files(dir: &Path) {
    run("cjxl", &["plain.png", "raw.jxl", "-d", "1", "--container=0"], dir);
    run("cjxl", &["exif.jpg", "jbrd.jxl", "--lossless_jpeg=1"], dir);
}

// Windows では変換ソフトを使わず、同じ構造の画像を組み立てる
#[cfg(windows)]
fn plain_jpeg(dir: &Path) {
    fs::write(dir.join("plain.jpg"), jpeg(60, 40, 1, 5000, &[])).unwrap();
}

#[cfg(windows)]
fn jxl_files(dir: &Path) {
    let code = jxl_codestream(1, 5000);
    fs::write(dir.join("raw.jxl"), &code).unwrap();
    let boxes = [jxl_box(b"jbrd", &noise(5, 300)), jxl_box(b"jxlc", &code)];
    fs::write(dir.join("jbrd.jxl"), jxl_container(&boxes)).unwrap();
}

/// いろいろな作りの画像。
fn samples(dir: &Path) -> Vec<PathBuf> {
    let packet = xmp(&["古い", "a:b"], false, PROMPT);
    let text = png_chunk(b"tEXt", b"parameters\0prompt, seed 42");
    fs::write(dir.join("plain.png"), png(60, 40, 1, 500, std::slice::from_ref(&text))).unwrap();
    fs::write(
        dir.join("xmp.png"),
        png(60, 40, 1, 500, &[text, png_xmp(&packet, false)]),
    )
    .unwrap();
    plain_jpeg(dir);
    fs::copy(dir.join("plain.jpg"), dir.join("exif.jpg")).unwrap();
    run(
        "exiftool",
        &[
            "-q",
            "-overwrite_original",
            "-EXIF:Artist=me",
            "-IPTC:Keywords=k",
            "exif.jpg",
        ],
        dir,
    );
    fs::write(dir.join("xmp.jpg"), jpeg(640, 480, 1, 5000, &[jpeg_xmp(&packet)])).unwrap();
    jxl_files(dir);
    // ComfyUI が書く形: jxlp の間に XMP がある
    let code = fs::read(dir.join("raw.jxl")).unwrap();
    let part = |n: u32, d: &[u8]| jxl_box(b"jxlp", &[&n.to_be_bytes()[..], d].concat());
    let parts = [
        part(0, &code[..7]),
        jxl_box(b"xml ", &packet),
        part(0x8000_0001, &code[7..]),
    ];
    fs::write(dir.join("jxlp.jxl"), jxl_container(&parts)).unwrap();
    [
        "plain.png",
        "xmp.png",
        "plain.jpg",
        "exif.jpg",
        "xmp.jpg",
        "raw.jxl",
        "jbrd.jxl",
        "jxlp.jxl",
    ]
    .map(|n| dir.join(n))
    .into()
}

fn leftovers(dir: &Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with('.'))
        .count()
}

#[test]
fn 直接書いた結果はExifToolと同じになる() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let writer = Writer::new("exiftool");
    let subjects = tags(&["風景", "海 & <空>", "🌊", "a:b", "改行\nあり", "#1"]);
    let names = tags(&["風景/01 & <空>.png", "🌊/#猫 'x'.jpg"]);
    for direct in samples(a.path()) {
        let name = direct.file_name().unwrap().to_str().unwrap();
        // 組み立てた画像の jbrd は中身が本物ではなく、ExifTool が受け付けない
        if cfg!(windows) && name == "jbrd.jxl" {
            continue;
        }
        let tool = b.path().join(name);
        fs::copy(&direct, &tool).unwrap();
        let hash = body_hash(&direct).unwrap().unwrap();
        let info = read_metadata(&direct).unwrap().info;
        // 最後から2番目は、名前だけの変更
        for (tags, names) in [
            (&subjects[..], &names[..]),
            (&subjects[..1], &names[..1]),
            (&subjects[..1], &[]),
            (&[], &[]),
        ] {
            let to = TagUpdate {
                names,
                ..update(tags, None)
            };
            assert!(writer.write(&direct, &to).unwrap().changed);
            assert!(!writer.write(&direct, &to).unwrap().changed);
            assert!(writer.write_with_exiftool(&tool, &to).unwrap().changed);
            assert_eq!(seen(&direct), seen(&tool), "{name}");
            let m = read_metadata(&direct).unwrap();
            assert_eq!(
                (&m.subjects[..], &m.names[..], m.managed, m.image_date),
                (tags, names, true, Some(DATE)),
                "{name}"
            );
            assert_eq!((m.xmp_kind, m.info), (XmpKind::Plain, info), "{name}");
            assert_eq!(body_hash(&direct).unwrap(), Some(hash), "{name}");
            assert_eq!(body_hash(&tool).unwrap(), Some(hash), "{name}");
        }
    }
    assert_eq!((leftovers(a.path()), leftovers(b.path())), (0, 0));
}

#[test]
fn タグの追加と削除を繰り返してもほかは変わらない() {
    let dir = tempfile::tempdir().unwrap();
    let writer = Writer::new("/存在しない/exiftool");
    for path in samples(dir.path()) {
        let one = tags(&["海"]);
        writer.write(&path, &update(&[], None)).unwrap();
        let (before, view) = (fs::read(&path).unwrap(), seen(&path));
        for _ in 0..5 {
            writer.write(&path, &update(&one, None)).unwrap();
            assert_ne!(seen(&path), view);
            writer.write(&path, &update(&[], None)).unwrap();
        }
        assert!(fs::read(&path).unwrap() == before, "{}: 元に戻らない", path.display());
        // 変化がなければ書かない
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        assert!(!writer.write(&path, &update(&[], None)).unwrap().changed);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), time);
    }
}

// XMP を圧縮する cjxl と、JPEG に戻す djxl がいる
#[cfg(target_os = "linux")]
#[test]
fn 圧縮されたXMPは展開して書く() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    samples(d);
    let x = xmp(&["古い"], false, PROMPT);
    fs::write(d.join("zip.png"), png(60, 40, 1, 500, &[png_xmp(&x, true)])).unwrap();
    fs::write(d.join("tagged.jpg"), fs::read(d.join("exif.jpg")).unwrap()).unwrap();
    let writer = Writer::new("/存在しない/exiftool");
    writer
        .write(&d.join("tagged.jpg"), &update(&tags(&["古い"]), None))
        .unwrap();
    run(
        "cjxl",
        &["tagged.jpg", "brob.jxl", "--lossless_jpeg=1", "--compress_boxes=1"],
        d,
    );
    for name in ["zip.png", "brob.jxl"] {
        let path = d.join(name);
        let hash = body_hash(&path).unwrap();
        assert_eq!(read_metadata(&path).unwrap().xmp_kind, XmpKind::Compressed);
        writer.write(&path, &update(&tags(&["海"]), None)).unwrap();
        let m = read_metadata(&path).unwrap();
        assert_eq!((&m.subjects, m.xmp_kind), (&tags(&["海"]), XmpKind::Plain), "{name}");
        assert_eq!(body_hash(&path).unwrap(), hash, "{name}");
    }
    assert!(text(&read_metadata(&d.join("zip.png")).unwrap()).contains("396286414473170"));
    // XMP のない JPEG から変換した画像は、タグを付けた後も元の JPEG に完全に戻せる。
    // XMP のある JPEG から変換した画像では、jbrd が元の XMP の長さを持つため、形式上戻せなくなる
    writer
        .write(&d.join("jbrd.jxl"), &update(&tags(&["海"]), None))
        .unwrap();
    run("djxl", &["jbrd.jxl", "back.jpg"], d);
    assert!(fs::read(d.join("back.jpg")).unwrap() == fs::read(d.join("exif.jpg")).unwrap());
}

#[test]
fn 特殊な構造はExifToolで書く() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let x = xmp(&["古い"], false, PROMPT);
    // 1区画に収まらない XMP と、XMP が2つある画像
    let big = xmp(
        &["古い"],
        false,
        &format!("<dc:source>{}</dc:source>", "x".repeat(64_000)),
    );
    fs::write(d.join("big.jpg"), jpeg(640, 480, 1, 5000, &[jpeg_xmp(&big)])).unwrap();
    fs::write(
        d.join("two.jpg"),
        jpeg(640, 480, 1, 5000, &[jpeg_xmp(&x), jpeg_xmp(&x)]),
    )
    .unwrap();
    let writer = Writer::new("exiftool");
    let many: Vec<String> = (0..100).map(|i| format!("タグ{i}{}", "長".repeat(20))).collect();
    for (name, kind) in [("big.jpg", XmpKind::Plain), ("two.jpg", XmpKind::Multiple)] {
        let path = d.join(name);
        let before = (read_metadata(&path).unwrap(), body_hash(&path).unwrap());
        assert_eq!(before.0.xmp_kind, kind, "{name}");
        assert!(
            Writer::new("/存在しない/exiftool")
                .write(&path, &update(&many, None))
                .is_err(),
            "{name}"
        );
        assert_eq!(read_metadata(&path).unwrap(), before.0, "失敗したら元のまま");
        writer
            .write(&path, &update(&many, None))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let m = read_metadata(&path).unwrap();
        assert_eq!((m.subjects, m.managed), (many.clone(), true), "{name}");
        assert_eq!(body_hash(&path).unwrap(), before.1, "{name}");
    }
    assert!(
        seen(&d.join("big.jpg")).contains(&"x".repeat(64_000)),
        "ほかの項目が残る"
    );
    assert_eq!(leftovers(d), 0);
}

fn text(m: &Metadata) -> String {
    String::from_utf8(m.xmp.clone().unwrap()).unwrap()
}

#[test]
fn 消されたXMPを控えから引き継ぐ() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.png");
    let writer = Writer::new("/存在しない/exiftool");
    let sizes = "<tiff:ImageWidth xmlns:tiff='http://ns.adobe.com/tiff/1.0/'>60</tiff:ImageWidth>\
        <exif:PixelXDimension xmlns:exif='http://ns.adobe.com/exif/1.0/'>60</exif:PixelXDimension>";
    let backup = xmp(&["海"], true, &format!("{PROMPT}{sizes}"));
    let one = tags(&["海"]);
    // XMP がまったくない
    fs::write(&path, png(99, 40, 2, 500, &[])).unwrap();
    writer.write(&path, &update(&one, Some(&backup))).unwrap();
    let t = text(&read_metadata(&path).unwrap());
    assert!(
        t.contains("396286414473170") && t.contains("1girl") && !t.contains("ImageWidth") && !t.contains("Dimension")
    );
    // 編集ソフトが別の XMP を入れた。同じ項目は新しい方を優先する
    let new = "<y:Seed xmlns:y='https://example.com/ns/'>7</y:Seed><dc:creator><rdf:Seq><rdf:li>A</rdf:li><rdf:li>B</rdf:li></rdf:Seq></dc:creator>\
        <tiff:ImageWidth xmlns:tiff='http://ns.adobe.com/tiff/1.0/'>99</tiff:ImageWidth>";
    fs::write(&path, png(99, 40, 2, 500, &[png_xmp(&xmp(&["x"], false, new), false)])).unwrap();
    writer.write(&path, &update(&one, Some(&backup))).unwrap();
    let m = read_metadata(&path).unwrap();
    let t = text(&m);
    assert_eq!(m.subjects, one);
    assert!(t.contains("1girl") && !t.contains("396286414473170") && t.contains("99") && !t.contains("Dimension"));
    assert!(seen(&path).contains("[A,B]"), "{}", seen(&path));
    // 印のあるファイルには、控えを混ぜない
    fs::write(&path, png(99, 40, 2, 500, &[png_xmp(&xmp(&[], true, ""), false)])).unwrap();
    writer.write(&path, &update(&one, Some(&backup))).unwrap();
    assert!(!text(&read_metadata(&path).unwrap()).contains("1girl"));
    // 上書き保存では、印が残っていても消えた項目を引き継ぐ
    fs::write(&path, png(99, 40, 2, 500, &[png_xmp(&xmp(&[], true, ""), false)])).unwrap();
    let mut over = update(&one, Some(&backup));
    over.always_restore = true;
    writer.write(&path, &over).unwrap();
    let t = text(&read_metadata(&path).unwrap());
    assert!(t.contains("1girl") && !t.contains("ImageWidth"));
}

#[test]
fn PNGのテキストを引き継ぐ() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = (dir.path().join("old.png"), dir.path().join("new.png"));
    let texts = [
        &b"parameters\0old prompt"[..],
        b"Comment\0old comment",
        b"exif:PixelXDimension\x00123456",
    ];
    fs::write(&old, png(60, 40, 1, 500, &texts.map(|t| png_chunk(b"tEXt", t)))).unwrap();
    fs::write(
        &new,
        png(30, 20, 2, 500, &[png_chunk(b"tEXt", b"Comment\0new comment")]),
    )
    .unwrap();
    let hash = body_hash(&new).unwrap();
    assert!(carry_texts(&old, &new).unwrap());
    let seen = seen(&new);
    assert!(seen.contains("old prompt") && seen.contains("new comment"), "{seen}");
    assert!(!seen.contains("old comment") && !seen.contains("123456"), "{seen}");
    assert_eq!(body_hash(&new).unwrap(), hash);
    check(&new).unwrap();
    assert!(!carry_texts(&old, &new).unwrap(), "2回目は何もしない");
    let other = dir.path().join("a.jpg");
    fs::write(&other, jpeg(64, 64, 1, 5000, &[])).unwrap();
    assert!(!carry_texts(&old, &other).unwrap());
}

#[test]
fn 途中で切れた画像を見分ける() {
    let dir = tempfile::tempdir().unwrap();
    for path in samples(dir.path()) {
        check(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        // JXL の生のコードストリームには長さの情報がなく、切れていても分からない
        let data = fs::read(&path).unwrap();
        if data.starts_with(&[0xFF, 0x0A]) {
            continue;
        }
        let cut = dir.path().join("cut");
        for len in [data.len() - 1, data.len() / 2, 20] {
            fs::write(&cut, &data[..len]).unwrap();
            assert!(check(&cut).is_err(), "{} を {len} バイトで切った", path.display());
        }
    }
}

#[test]
fn 書けないときは元の画像を変えない() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.jpg");
    let writer = Writer::new("/存在しない/exiftool");
    let one = tags(&["海"]);
    let good = jpeg(64, 64, 1, 5000, &[jpeg_segment(0xE0, &noise(3, 14))]);
    fs::write(&path, &good).unwrap();
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"\xFF\xD8\xFFbroken").unwrap();
    assert!(writer.write(&path, &update(&one, None)).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"\xFF\xD8\xFFbroken");
}

#[test]
fn 読み取り専用の画像にも書いて属性を保つ() {
    let dir = tempfile::tempdir().unwrap();
    let writer = Writer::new("exiftool");
    let one = tags(&["海"]);
    for (name, tool) in [("a.jpg", false), ("b.jpg", true)] {
        let path = dir.path().join(name);
        fs::write(&path, jpeg(64, 64, 1, 5000, &[])).unwrap();
        let hash = body_hash(&path).unwrap();
        let mut p = fs::metadata(&path).unwrap().permissions();
        p.set_readonly(true);
        fs::set_permissions(&path, p).unwrap();
        let result = match tool {
            true => writer.write_with_exiftool(&path, &update(&one, None)),
            false => writer.write(&path, &update(&one, None)),
        };
        result.unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(read_metadata(&path).unwrap().subjects, one, "{name}");
        assert_eq!(body_hash(&path).unwrap(), hash, "{name}");
        assert!(fs::metadata(&path).unwrap().permissions().readonly(), "{name}");
    }
    assert_eq!(leftovers(dir.path()), 0);
}

#[test]
fn ほかのソフトが開いている画像にも書ける() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.png");
    fs::write(&path, png(60, 40, 1, 500, &[])).unwrap();
    let before = fs::read(&path).unwrap();
    let one = tags(&["海"]);
    let mut open = fs::File::open(&path).unwrap();
    Writer::new("/存在しない/exiftool")
        .write(&path, &update(&one, None))
        .unwrap();
    assert_eq!(read_metadata(&path).unwrap().subjects, one);
    // 開いていた側には、前の内容がそのまま見える
    let mut seen = Vec::new();
    std::io::Read::read_to_end(&mut open, &mut seen).unwrap();
    assert!(seen == before);
}

/// 削除を共有せずに開かれている間は書けないが、元の画像も属性も変わらず、閉じられれば書ける。
#[cfg(windows)]
#[test]
fn 占有されている画像は変えずに失敗する() {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ: u32 = 1;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.png");
    fs::write(&path, png(60, 40, 1, 500, &[])).unwrap();
    let mut p = fs::metadata(&path).unwrap().permissions();
    p.set_readonly(true);
    fs::set_permissions(&path, p).unwrap();
    let before = fs::read(&path).unwrap();
    let one = tags(&["海"]);
    let writer = Writer::new("/存在しない/exiftool");
    let open = fs::File::options()
        .read(true)
        .share_mode(SHARE_READ)
        .open(&path)
        .unwrap();
    assert!(writer.write(&path, &update(&one, None)).is_err());
    assert!(fs::read(&path).unwrap() == before);
    assert!(fs::metadata(&path).unwrap().permissions().readonly());
    assert_eq!(leftovers(dir.path()), 0);
    drop(open);
    writer.write(&path, &update(&one, None)).unwrap();
    assert_eq!(read_metadata(&path).unwrap().subjects, one);
}

#[cfg(unix)]
#[test]
fn 書けないフォルダでは元の画像を変えない() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.jpg");
    let writer = Writer::new("/存在しない/exiftool");
    let one = tags(&["海"]);
    fs::write(&path, jpeg(64, 64, 1, 5000, &[])).unwrap();
    // 読み取り専用の画像には、権限を保ったまま書ける
    fs::set_permissions(&path, fs::Permissions::from_mode(0o440)).unwrap();
    writer.write(&path, &update(&one, None)).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o440);
    // 読み取り専用のフォルダには書けない
    let before = fs::read(&path).unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
    let result = writer.write(&path, &update(&[], None));
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(result.is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
}
