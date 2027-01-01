//! 元フォルダに原本を1枚持ち、Dolphin の保存場所（`~/.cache/thumbnails/`）へ、画像が見える場所ごとに配る。
//!
//! Dolphin は場所（URI）ごとにサムネイルを持つので、移動や改名のたびに作り直しになる。それをなくす。

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use md5::{Digest, Md5};
use tagfs_core::{Image, ImageId, Library, Thumbnailer, Thumbs, WORK_DIR};
use tracing::{debug, info, warn};

use crate::config::Thumbnails;
use crate::paths;

/// 原本の置き場所
const ORIGINALS: &str = "thumbs";
/// 配ったものの一覧
const LIST: &str = "thumbnails.txt";
const SOFTWARE: &str = "RustTagFS";
/// 元の画像本体のハッシュ。更新日時が同じ秒の別の画像が、同じ名前になったことを見分ける
const BODY: &str = "RustTagFS::Body";
const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

type Error = Box<dyn std::error::Error + Send + Sync>;
/// Dolphin の保存場所でのファイル名（URI の MD5）
type Name = [u8; 16];

/// 裏で作り始める。使わない設定か、始められなければ `None`。
pub fn start(library: &Arc<Library>, mount_point: &Path, config: &Thumbnails) -> Option<Thumbs> {
    if !config.enabled {
        return None;
    }
    match Maker::new(library.root(), mount_point, config) {
        Ok(m) => Some(Thumbs::start(library, Arc::new(m))),
        Err(e) => {
            warn!("サムネイルを先に作れません。Dolphin が、開いたときに作ります: {e}");
            None
        }
    }
}

struct Maker {
    mount_point: PathBuf,
    size: u32,
    /// ツリーのフォルダのうち、配るもの
    places: Vec<String>,
    originals: PathBuf,
    /// 配る先のフォルダと、その名前
    cache: PathBuf,
    kind: &'static str,
    list: PathBuf,
    state: Mutex<State>,
}

struct State {
    /// 配った場所 → その画像。別の画像が同じ名前になったときに、消し間違えないため
    owners: HashMap<Name, ImageId>,
    placed: HashMap<ImageId, Vec<Name>>,
    /// 前回までに配ったもの（`large/<MD5>`）。起動時の分を終えたら空にする
    before: Vec<String>,
    /// 配ったものの一覧へ書き足す
    log: File,
    /// 失敗を知らせた画像
    failed: HashSet<ImageId>,
}

impl Maker {
    fn new(root: &Path, mount_point: &Path, config: &Thumbnails) -> Result<Self, Error> {
        let kind = match config.size {
            128 => "normal",
            256 => "large",
            512 => "x-large",
            _ => "xx-large",
        };
        let here = paths::data_dir(root)?;
        fs::create_dir_all(&here)?;
        let list = here.join(LIST);
        let before = match fs::read_to_string(&list) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            r => r?,
        };
        let cache = paths::cache_home()?.join("thumbnails").join(kind);
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&cache)?;
        Ok(Self {
            mount_point: mount_point.to_owned(),
            size: config.size,
            places: config.places.iter().map(|p| p.trim_matches('/').to_owned()).collect(),
            originals: root.join(WORK_DIR).join(ORIGINALS),
            cache,
            kind,
            state: Mutex::new(State {
                owners: HashMap::new(),
                placed: HashMap::new(),
                before: before.lines().map(str::to_owned).collect(),
                log: OpenOptions::new().create(true).append(true).open(&list)?,
                failed: HashSet::new(),
            }),
            list,
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 使っている大きさの、原本のフォルダ。
    fn sized(&self) -> PathBuf {
        self.originals.join(self.size.to_string())
    }

    fn file(&self, name: &Name) -> PathBuf {
        self.cache.join(format!("{}.png", hex(name)))
    }

    /// 偽なら、画像を展開する必要がある。
    fn place(&self, library: &Library, id: ImageId, make: bool) -> Result<bool, Error> {
        let (image, paths) = {
            let index = library.index();
            (index.image(id).cloned(), index.shown_at(id, &self.places))
        };
        let uris: Vec<String> = paths.iter().map(|p| uri(&self.mount_point.join(p))).collect();
        let names: Vec<Name> = uris.iter().map(|u| Md5::digest(u).into()).collect();
        self.leave(id, &names);
        let Some(image) = image else { return Ok(true) };
        let time = image.shown_time().div_euclid(1_000_000_000);
        let body = library.with_db(|db| db.body_hash(id))?.map(body_hex);
        let missing: Vec<_> = uris
            .iter()
            .zip(&names)
            .filter(|(_, n)| !is_fresh(&self.file(n), time, image.size, body.as_deref()))
            .collect();
        if !missing.is_empty() {
            if !make && body.is_none() {
                // 画像をすべて読まないと、原本を探せない
                return Ok(false);
            }
            let Some((png, body)) = self.original(library, id, &image, make)? else {
                return Ok(false);
            };
            for (uri, name) in missing {
                let data = labelled(
                    &png,
                    &[
                        ("Thumb::URI", uri),
                        ("Thumb::MTime", &time.to_string()),
                        ("Software", SOFTWARE),
                        (BODY, &body),
                    ],
                )?;
                // 先に自分のものにする。前の持ち主が、後から消さないようにするため
                {
                    let mut s = self.state();
                    if s.owners.insert(*name, id) != Some(id) {
                        s.placed.entry(id).or_default().push(*name);
                    }
                    writeln!(s.log, "{}/{}", self.kind, hex(name))?;
                }
                save(&self.file(name), &data, 0o600)?;
            }
        }
        // 前からあったものも覚える。この画像が場所を離れたときに消すため
        let mut s = self.state();
        for name in names {
            if s.owners.insert(name, id) != Some(id) {
                s.placed.entry(id).or_default().push(name);
            }
        }
        Ok(true)
    }

    /// この画像が見えなくなった場所の分を消す。
    fn leave(&self, id: ImageId, now: &[Name]) {
        let mut s = self.state();
        let Some(old) = s.placed.remove(&id) else { return };
        let (mut kept, gone): (Vec<_>, Vec<_>) = old.into_iter().partition(|n| now.contains(n));
        kept.retain(|n| s.owners.get(n) == Some(&id));
        s.placed.insert(id, kept);
        for name in gone {
            if s.owners.get(&name) == Some(&id) {
                s.owners.remove(&name);
                remove_own(&self.file(&name));
            }
        }
    }

    /// 原本の PNG と、画像本体のハッシュ。原本がまだなく、`make` が偽なら `None`。
    fn original(
        &self,
        library: &Library,
        id: ImageId,
        image: &Image,
        make: bool,
    ) -> Result<Option<(Vec<u8>, String)>, Error> {
        let hash = library
            .image_hash(id, image)
            .map_err(|e| e.to_string())?
            .ok_or("画像本体を見分けられない形式です")?;
        let source = library.root().join(&image.path);
        let look = tagfs_similar::look(&source)?;
        let hash = body_hex(hash);
        let mut name = format!("{hash}-{}", look.orientation);
        if let Some(icc) = &look.icc {
            write!(name, "-{}", &blake3::hash(icc).to_hex()[..16])?;
        }
        let path = self.sized().join(&hash[..2]).join(name + ".png");
        match fs::read(&path) {
            // 書いている途中で電源が切れたものは使わない
            Ok(png) if png.starts_with(SIGNATURE) && png.ends_with(b"IEND\xaeB`\x82") => return Ok(Some((png, hash))),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ if !make => return Ok(None),
            _ => {}
        }
        let png = tagfs_similar::thumbnail(&source, self.size)?;
        // 作っている間に中身が入れ替わっていたら、別の絵を残さない
        library.unchanged(image).map_err(|e| e.to_string())?;
        fs::create_dir_all(path.parent().unwrap_or(&self.originals))?;
        save(&path, &png, 0o644)?;
        Ok(Some((png, hash)))
    }

    /// 前回までに配って、今は使っていないものを消す。
    fn tidy_cache(&self) -> Result<usize, Error> {
        let mut s = self.state();
        let now: HashSet<String> = s.owners.keys().map(|n| format!("{}/{}", self.kind, hex(n))).collect();
        let root = self.cache.parent().unwrap_or(&self.cache);
        let mut count = 0;
        for old in std::mem::take(&mut s.before) {
            // 壊れた一覧で、ほかの場所を指さないようにする
            let plain = old
                .split_once('/')
                .is_some_and(|(k, n)| matches!(k, "normal" | "large" | "x-large" | "xx-large") && !n.contains('/'));
            if plain && !now.contains(&old) && remove_own(&root.join(old + ".png")) {
                count += 1;
            }
        }
        let text: String = now.iter().flat_map(|n| [n, "\n"]).collect();
        save(&self.list, text.as_bytes(), 0o600)?;
        s.log = OpenOptions::new().create(true).append(true).open(&self.list)?;
        Ok(count)
    }

    /// どの画像からも使われなくなった原本と、使っていない大きさの原本を消す。
    fn tidy_originals(&self, library: &Library) -> Result<usize, Error> {
        let used: HashSet<String> = library.with_db(|db| db.hashes())?.into_iter().map(body_hex).collect();
        let mut count = 0;
        let sized = self.sized();
        for size in list(&self.originals)? {
            let current = size == sized;
            for dir in list(&size)? {
                for file in list(&dir)? {
                    let name = file.file_name().unwrap_or_default().to_string_lossy();
                    if current && name.split_once('-').is_some_and(|(h, _)| used.contains(h)) {
                        continue;
                    }
                    fs::remove_file(&file)?;
                    count += 1;
                }
                // 空でなければ失敗する
                let _ = fs::remove_dir(&dir);
            }
            let _ = fs::remove_dir(&size);
        }
        Ok(count)
    }
}

impl Thumbnailer for Maker {
    fn begin(&self) {
        // SAFETY: 値だけを渡す。Linux では、0 は呼び出したスレッドだけを指す
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) };
    }

    fn update(&self, library: &Library, id: ImageId, make: bool) -> bool {
        let before = library.index().image(id).cloned();
        match self.place(library, id, make) {
            Ok(done) => done,
            Err(e) => {
                // 途中で移動や変更があった画像は、変わった知らせが別に来る
                let now = library.index().image(id).cloned();
                if let Some(i) = now.filter(|i| Some(i) == before.as_ref() && library.unchanged(i).is_ok())
                    && self.state().failed.insert(id)
                {
                    warn!("{} のサムネイルを先に作れません: {e}", i.path.display());
                }
                true
            }
        }
    }

    fn finished(&self, library: &Library) {
        let cache = self.tidy_cache();
        match cache.and_then(|a| Ok((a, self.tidy_originals(library)?))) {
            Ok((cache, originals)) => info!(
                "サムネイルをそろえました（不要になったもの: 配った分 {cache} 枚、原本 {originals} 枚を消しました）"
            ),
            Err(e) => warn!("使わなくなったサムネイルを片付けられません: {e}"),
        }
    }
}

fn body_hex(hash: [u8; 32]) -> String {
    blake3::Hash::from(hash).to_hex().to_string()
}

fn hex(name: &Name) -> String {
    name.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn list(dir: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        r => r?.map(|e| Ok(e?.path())).collect(),
    }
}

/// Dolphin（Qt の `QUrl`）と同じ書き方の URI。1文字でも違うと使われない。
fn uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for b in path.as_os_str().as_encoded_bytes() {
        if b.is_ascii_alphanumeric() || b"/!$&'()*+,;=:@-._~".contains(b) {
            out.push(char::from(*b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// 一時ファイルに書いてから改名する。
fn save(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temp)
        .and_then(|mut f| f.write_all(data))
        .and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// 見出しのすぐ後に、テキストを入れる。画素には触らない。
fn labelled(png: &[u8], texts: &[(&str, &str)]) -> Result<Vec<u8>, Error> {
    // 署名と IHDR は、必ずこの長さになる
    let (head, rest) = png.split_at_checked(33).ok_or("原本が壊れています")?;
    let mut out = head.to_vec();
    for (key, value) in texts {
        let body = [b"tEXt", key.as_bytes(), b"\0", value.as_bytes()].concat();
        let mut crc = flate2::Crc::new();
        crc.update(&body);
        out.extend(u32::try_from(body.len() - 4)?.to_be_bytes());
        out.extend(&body);
        out.extend(crc.sum().to_be_bytes());
    }
    out.extend(rest);
    Ok(out)
}

/// PNG の `tEXt` を読む。
fn texts(path: &Path) -> io::Result<HashMap<String, String>> {
    let mut f = BufReader::new(File::open(path)?);
    let mut head = [0; 8];
    f.read_exact(&mut head)?;
    let mut out = HashMap::new();
    if head != SIGNATURE {
        return Ok(out);
    }
    loop {
        f.read_exact(&mut head)?;
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        match &head[4..] {
            b"IEND" => return Ok(out),
            b"tEXt" if len < 64 * 1024 => {
                let mut body = vec![0; len as usize];
                f.read_exact(&mut body)?;
                if let Some(at) = body.iter().position(|b| *b == 0) {
                    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
                    out.insert(text(&body[..at]), text(&body[at + 1..]));
                }
                f.seek_relative(4)?;
            }
            _ => {
                f.seek(SeekFrom::Current(i64::from(len) + 4))?;
            }
        }
    }
}

/// Dolphin が使う、この画像のサムネイルか。誰が作ったものでもよい。
fn is_fresh(path: &Path, time: i64, size: u64, body: Option<&str>) -> bool {
    texts(path).is_ok_and(|t| {
        let other = is_own(&t) && t.get(BODY).map(String::as_str) != body;
        !other
            && t.get("Thumb::MTime").is_some_and(|v| *v == time.to_string())
            && t.get("Thumb::Size").is_none_or(|v| *v == size.to_string())
    })
}

fn is_own(texts: &HashMap<String, String>) -> bool {
    texts.get("Software").is_some_and(|s| s == SOFTWARE)
}

/// 自分で作ったものなら消す。
fn remove_own(path: &Path) -> bool {
    texts(path).is_ok_and(|t| is_own(&t))
        && fs::remove_file(path)
            .inspect_err(|e| debug!("サムネイル {} を消せません: {e}", path.display()))
            .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 場所の書き方はdolphinと同じ() {
        // 2027-01-01 に、KIO 6.33.0 が作ったサムネイルの Thumb::URI で確かめた
        let u = |p: &str| uri(Path::new(p));
        assert_eq!(u("/タグ/b (2).png"), "file:///%E3%82%BF%E3%82%B0/b%20(2).png");
        assert_eq!(
            u("/記 !$&'()+,;=@[]{}~^`.png"),
            "file:///%E8%A8%98%20!$&'()+,;=@%5B%5D%7B%7D~%5E%60.png"
        );
        assert_eq!(u("/#1 100%?\"|<>*\\"), "file:///%231%20100%25%3F%22%7C%3C%3E*%5C");
    }

    #[test]
    fn テキストを足しても絵は変わらない() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        let image = tagfs_similar::image::RgbImage::from_fn(20, 10, |x, y| [x as u8, y as u8, 7].into());
        image.save(&path).unwrap();
        let png = fs::read(&path).unwrap();
        let data = labelled(&png, &[("Thumb::MTime", "5"), ("Software", SOFTWARE), (BODY, "ab")]).unwrap();
        fs::write(&path, data).unwrap();
        assert_eq!(tagfs_similar::image::open(&path).unwrap().into_rgb8(), image);
        assert!(is_fresh(&path, 5, 1, Some("ab")) && !is_fresh(&path, 6, 1, Some("ab")));
        assert!(
            !is_fresh(&path, 5, 1, Some("cd")) && !is_fresh(&path, 5, 1, None),
            "別の画像"
        );
        assert!(remove_own(&path) && !path.exists());
        let data = labelled(&png, &[("Thumb::MTime", "5"), ("Thumb::Size", "9")]).unwrap();
        fs::write(&path, data).unwrap();
        assert!(is_fresh(&path, 5, 9, None) && !is_fresh(&path, 5, 1, None));
        assert!(!remove_own(&path) && path.exists(), "ほかのソフトのものは消さない");
        fs::write(&path, &png[..40]).unwrap();
        assert!(!is_fresh(&path, 5, 9, None), "途中で切れている");
    }
}
