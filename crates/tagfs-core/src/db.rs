//! DB。タグの最新の状態を持つ。
//!
//! タグ操作では、ファイルより先にここへ記録する。`pending_writes` にある画像は、
//! ファイルへの書き込みがまだ済んでおらず、DBのタグを正とする（docs/決定事項.md）。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use tagfs_meta::{Format, ImageInfo};

use crate::index::{Image, ImageId, TagId};
use crate::names::{caseless, fold};
use crate::similar::{Compared, Known, Looks, hash_bytes, hash_from};
use crate::{Error, Result, TagName};

const VERSION: i64 = 4;

/// 版1
const SCHEMA: &str = "
-- 番号は inode に使うので、消した画像やタグの番号を使い回さない（AUTOINCREMENT）
CREATE TABLE images (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    path TEXT NOT NULL UNIQUE,      -- 元フォルダからの相対パス（区切りは /）
    name TEXT NOT NULL UNIQUE,      -- 仮想フォルダでの名前
    size INTEGER NOT NULL,
    mtime INTEGER NOT NULL,         -- ナノ秒
    image_date INTEGER,             -- ナノ秒
    managed INTEGER NOT NULL,
    format TEXT, width INTEGER, height INTEGER, body_len INTEGER,  -- 読めない画像では NULL
    body_hash BLOB                  -- 必要になってから計算する
);
CREATE INDEX images_body ON images (format, width, height, body_len);
CREATE TABLE tags (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, key TEXT NOT NULL UNIQUE);
CREATE TABLE image_tags (
    image_id INTEGER NOT NULL REFERENCES images (id) ON DELETE CASCADE,
    tag_id INTEGER NOT NULL REFERENCES tags (id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    PRIMARY KEY (image_id, tag_id)
) WITHOUT ROWID;
CREATE INDEX image_tags_tag ON image_tags (tag_id);
-- 規則に合わず、フォルダとして見せないタグ。画像からは消さない
CREATE TABLE other_tags (
    image_id INTEGER NOT NULL REFERENCES images (id) ON DELETE CASCADE,
    value TEXT NOT NULL,
    PRIMARY KEY (image_id, value)
) WITHOUT ROWID;
-- 編集で消えたときに書き戻すための控え。大きいので表を分ける
CREATE TABLE image_xmp (image_id INTEGER PRIMARY KEY REFERENCES images (id) ON DELETE CASCADE, data BLOB NOT NULL);
-- ファイルへの書き込み待ち
CREATE TABLE pending_writes (image_id INTEGER PRIMARY KEY REFERENCES images (id) ON DELETE CASCADE);
";

/// 似た画像の判定の記録（版2で追加）
const SIMILAR: &str = "
-- 展開して調べた結果。中身が変わったら消す。hash が NULL なら、比べられない画像
CREATE TABLE looks (
    image_id INTEGER PRIMARY KEY REFERENCES images (id) ON DELETE CASCADE,
    width INTEGER, height INTEGER, hash BLOB, lossless INTEGER
);
-- 画素で比べた結果。a < b
CREATE TABLE compared (
    a INTEGER NOT NULL REFERENCES looks (image_id) ON DELETE CASCADE,
    b INTEGER NOT NULL REFERENCES looks (image_id) ON DELETE CASCADE,
    max REAL NOT NULL, shift REAL NOT NULL, mean REAL NOT NULL,
    PRIMARY KEY (a, b)
) WITHOUT ROWID;
CREATE INDEX compared_b ON compared (b);
-- 「全部残す」と決めた組。画像本体のハッシュで、a <= b
CREATE TABLE decided (a BLOB NOT NULL, b BLOB NOT NULL, PRIMARY KEY (a, b)) WITHOUT ROWID;
";

/// 大文字小文字の違いをなくした表示名（版3で追加）。
///
/// 版2までの Windows 版は、自作の関数を使う索引（`images_fold`）で探していた。
/// 関数のない CachyOS 版では、その索引があるだけで書き込みに失敗する。
const CASELESS: &str = "
DROP INDEX IF EXISTS images_fold;
ALTER TABLE images ADD COLUMN caseless TEXT NOT NULL DEFAULT '';
CREATE INDEX images_caseless ON images (caseless);
";

/// 上書き保存の前の画像の記録（版4で追加）。
///
/// 元の画像を消しても記録は残すので、`images` への参照にはしない。番号は使い回さないので、別の画像を指すことはない。
const OVERWRITTEN: &str = "
CREATE TABLE overwritten (
    path TEXT PRIMARY KEY,          -- 元フォルダからの相対パス（区切りは /）
    image_id INTEGER NOT NULL,      -- 上書きした画像
    saved INTEGER NOT NULL          -- 上書きした時刻。ナノ秒
) WITHOUT ROWID;
";

/// 上書き保存の前の画像1枚の記録。
pub(crate) struct Overwritten {
    pub path: String,
    /// 上書きした画像の、今の場所。もうなければ `None`
    pub image: Option<String>,
    pub saved: i64,
}

/// DBに書く画像1枚分。
pub(crate) struct Record {
    pub image: Image,
    pub managed: bool,
    pub info: Option<ImageInfo>,
    /// `None` なら前の記録を残す
    pub other_tags: Option<Vec<String>>,
    /// `None` なら前の控えを残す
    pub xmp: Option<Vec<u8>>,
}

/// 書き込んだ後のファイルの状態。
pub(crate) struct FileState<'a> {
    pub size: u64,
    pub mtime: i64,
    pub info: ImageInfo,
    pub xmp: Option<&'a [u8]>,
    /// 外部で変更されていて、計算済みのハッシュが当てにならない
    pub body_changed: bool,
}

/// 起動時に読むもの。XMP の控えとハッシュは読まない。
#[derive(Default)]
pub(crate) struct Loaded {
    pub tags: Vec<(TagId, String, String)>,
    pub images: HashMap<ImageId, Image>,
    pub pending: HashSet<ImageId>,
}

/// 表示名で探す条件。Windows では大文字小文字を区別しない
const NAMED: &str = if cfg!(windows) {
    CASELESS_NAMED
} else {
    "SELECT 1 FROM images WHERE name = ?1"
};

const CASELESS_NAMED: &str = "SELECT 1 FROM images WHERE caseless = ?1";

/// 残しておく控えの数
const BACKUPS: usize = 7;

/// 使われていないDBを `to` へ写す。途中で落ちても、`to` に中身の欠けたものは残らない。
pub fn copy(path: &Path, to: &Path) -> Result<()> {
    // 前回が異常終了だと、変更の一部が別のファイル（WAL）に残っている。まとめてから写す
    let conn = Connection::open(path)?;
    let busy: bool = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    if busy {
        return Err(std::io::Error::from(std::io::ErrorKind::ResourceBusy).into());
    }
    drop(conn);
    let temp = to.with_file_name("tagfs.db.tmp");
    fs::copy(path, &temp)?;
    fs::File::options().write(true).open(&temp)?.sync_all()?;
    fs::rename(&temp, to)?;
    Ok(())
}

/// DBの控えを、1日1回 `backup/` に取る。DBを開く前に呼ぶこと。取ったら置き場所を返す。
pub fn backup(path: &Path) -> Result<Option<PathBuf>> {
    let (Some(dir), true) = (path.parent().map(|d| d.join("backup")), path.exists()) else {
        return Ok(None);
    };
    let to = dir.join(format!("tagfs-{}.db", jiff::Zoned::now().strftime("%Y-%m-%d")));
    if to.exists() {
        return Ok(None);
    }
    fs::create_dir_all(&dir)?;
    copy(path, &to)?;
    let mut old = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.starts_with("tagfs-") && name.ends_with(".db") {
            old.push(name);
        }
    }
    old.sort_unstable();
    for name in old.iter().rev().skip(BACKUPS) {
        fs::remove_file(dir.join(name))?;
    }
    Ok(Some(to))
}

pub struct Db {
    conn: Connection,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        Self::prepare(Connection::open(path)?)
    }

    fn prepare(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // 応答した時点でディスクに届いているようにする。タグの最新の状態はDBにしかないため
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if !(0..=VERSION).contains(&version) {
            return Err(Error::NewerDb(version));
        }
        if version < VERSION {
            let tx = conn.transaction()?;
            if version < 1 {
                tx.execute_batch(SCHEMA)?;
            }
            if version < 2 {
                tx.execute_batch(SIMILAR)?;
            }
            if version < 3 {
                tx.execute_batch(CASELESS)?;
                fill_caseless(&tx)?;
            }
            tx.execute_batch(OVERWRITTEN)?;
            tx.pragma_update(None, "user_version", VERSION)?;
            tx.commit()?;
        }
        Ok(Self { conn })
    }

    pub(crate) fn load(&self) -> Result<Loaded> {
        let mut out = Loaded::default();
        let mut q = self.conn.prepare("SELECT id, name, key FROM tags")?;
        for row in q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))? {
            out.tags.push(row?);
        }
        let mut q = self
            .conn
            .prepare("SELECT id, path, name, size, mtime, image_date FROM images")?;
        let rows = q.query_map([], |r| {
            let image = Image {
                path: PathBuf::from(r.get::<_, String>(1)?),
                name: r.get::<_, String>(2)?.into(),
                size: r.get(3)?,
                mtime: r.get(4)?,
                image_date: r.get(5)?,
                tags: Vec::new(),
                has_other_tags: false,
            };
            Ok((r.get(0)?, image))
        })?;
        for row in rows {
            let (id, image) = row?;
            out.images.insert(id, image);
        }
        let mut q = self
            .conn
            .prepare("SELECT image_id, tag_id FROM image_tags ORDER BY image_id, position")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            if let Some(i) = out.images.get_mut(&r.get(0)?) {
                i.tags.push(r.get(1)?);
            }
        }
        let mut q = self.conn.prepare("SELECT DISTINCT image_id FROM other_tags")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            if let Some(i) = out.images.get_mut(&r.get(0)?) {
                i.has_other_tags = true;
            }
        }
        let mut q = self.conn.prepare("SELECT image_id FROM pending_writes")?;
        out.pending = q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(out)
    }

    pub(crate) fn transaction(&mut self) -> Result<Tx<'_>> {
        Ok(Tx(self.conn.transaction()?))
    }

    pub(crate) fn overwritten(&self) -> Result<Vec<Overwritten>> {
        let mut q = self.conn.prepare(
            "SELECT o.path, i.path, o.saved FROM overwritten o LEFT JOIN images i ON i.id = o.image_id ORDER BY o.path",
        )?;
        let rows = q.query_map([], |r| {
            Ok(Overwritten {
                path: r.get(0)?,
                image: r.get(1)?,
                saved: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 上書き保存の前の画像の記録を消す。
    pub(crate) fn forget_overwritten(&mut self, paths: &[String]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for p in paths {
            tx.prepare_cached("DELETE FROM overwritten WHERE path = ?1")?
                .execute([p])?;
        }
        Ok(tx.commit()?)
    }

    /// 控えてある XMP 全体。
    pub fn xmp(&self, id: ImageId) -> Result<Option<Vec<u8>>> {
        let data: Option<Vec<u8>> = self
            .conn
            .query_row("SELECT data FROM image_xmp WHERE image_id = ?1", [id], |r| r.get(0))
            .optional()?;
        let unzip = |d: Vec<u8>| {
            let mut out = Vec::new();
            ZlibDecoder::new(&d[..]).read_to_end(&mut out).map(|_| out)
        };
        Ok(data.map(unzip).transpose()?)
    }

    /// 規則に合わず、フォルダとして見せていないタグ。
    pub(crate) fn other_tags(&self, id: ImageId) -> Result<Vec<String>> {
        let mut q = self
            .conn
            .prepare_cached("SELECT value FROM other_tags WHERE image_id = ?1")?;
        Ok(q.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
    }

    /// ファイルへの書き込みの結果を記録する。
    ///
    /// ここだけはディスクに届くのを待たない。停電で失われても、次の起動で同じ書き込みを確かめ直すだけで済む。
    pub(crate) fn written(&mut self, id: ImageId, w: &FileState, done: bool) -> Result<()> {
        self.conn.pragma_update(None, "synchronous", "NORMAL")?;
        let result = self.transaction().and_then(|tx| {
            tx.file_state(id, w)?;
            if done {
                tx.0.prepare_cached("DELETE FROM pending_writes WHERE image_id = ?1")?
                    .execute([id])?;
            }
            tx.commit()
        });
        self.conn.pragma_update(None, "synchronous", "FULL")?;
        result
    }

    /// 画像情報の4つが一致する画像と、計算済みのハッシュ。
    pub(crate) fn candidates(&self, i: &ImageInfo) -> Result<Vec<(ImageId, Option<Vec<u8>>)>> {
        let mut q = self.conn.prepare_cached(
            "SELECT id, body_hash FROM images
             WHERE format = ?1 AND width = ?2 AND height = ?3 AND body_len = ?4 ORDER BY id",
        )?;
        let rows = q.query_map(params![i.format.as_str(), i.width, i.height, i.body_len], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn set_hash(&self, id: ImageId, hash: &[u8; 32]) -> Result<()> {
        self.conn
            .prepare_cached("UPDATE images SET body_hash = ?2 WHERE id = ?1")?
            .execute(params![id, hash])?;
        Ok(())
    }

    pub(crate) fn hash(&self, id: ImageId) -> Result<Option<[u8; 32]>> {
        let mut q = self.conn.prepare_cached("SELECT body_hash FROM images WHERE id = ?1")?;
        Ok(q.query_row([id], |r| r.get(0)).optional()?.flatten())
    }

    pub(crate) fn similar_known(&self) -> Result<Known> {
        let mut out = Known::default();
        let mut q = self
            .conn
            .prepare("SELECT image_id, width, height, hash, lossless FROM looks")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            let looks = match r.get::<_, Option<Vec<u8>>>(3)? {
                None => None,
                Some(h) => Some(Looks {
                    width: r.get(1)?,
                    height: r.get(2)?,
                    hash: hash_from(&h)?,
                    lossless: r.get(4)?,
                }),
            };
            out.looks.insert(r.get(0)?, looks);
        }
        let mut q = self.conn.prepare("SELECT a, b, max, shift, mean FROM compared")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            let c = Compared {
                max: r.get(2)?,
                shift: r.get(3)?,
                mean: r.get(4)?,
            };
            out.pairs.insert((r.get(0)?, r.get(1)?), c);
        }
        Ok(out)
    }

    pub(crate) fn is_compared(&self, (a, b): (ImageId, ImageId)) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM compared WHERE a = ?1 AND b = ?2")?
            .exists([a, b])?)
    }

    pub(crate) fn decided(&self) -> Result<HashSet<([u8; 32], [u8; 32])>> {
        let mut q = self.conn.prepare("SELECT a, b FROM decided")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn decide(&self, a: [u8; 32], b: [u8; 32]) -> Result<()> {
        self.conn
            .prepare_cached("INSERT OR IGNORE INTO decided VALUES (?1, ?2)")?
            .execute([a, b])?;
        Ok(())
    }

    /// この表示名が使われているか。今回見せていない画像も数える。
    pub(crate) fn has_name(&self, name: &str) -> Result<bool> {
        Ok(self.conn.prepare_cached(NAMED)?.exists([fold(name)])?)
    }

    /// 大文字小文字だけが違うものも含めて、この表示名が使われているか。
    pub(crate) fn has_similar_name(&self, name: &str) -> Result<bool> {
        Ok(self.conn.prepare_cached(CASELESS_NAMED)?.exists([caseless(name)])?)
    }

    /// 画像情報。読めなかった画像では `None`。
    pub fn info(&self, id: ImageId) -> Result<Option<ImageInfo>> {
        let sql = "SELECT format, width, height, body_len FROM images WHERE id = ?1 AND format IS NOT NULL";
        let row = self.conn.query_row(sql, [id], |r| {
            Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        });
        Ok(row.optional()?.and_then(|(f, width, height, body_len)| {
            Some(ImageInfo {
                format: Format::parse_str(&f)?,
                width,
                height,
                body_len,
            })
        }))
    }
}

/// まとめて確定する変更。`commit` しなければ何も変わらない。
pub(crate) struct Tx<'a>(Transaction<'a>);

impl Tx<'_> {
    /// タグの番号。なければ登録する。2つ目の値は、新しく登録したか。
    pub fn tag(&self, name: &TagName) -> Result<(TagId, bool)> {
        let key = name.key();
        let mut find = self.0.prepare_cached("SELECT id FROM tags WHERE key = ?1")?;
        if let Some(id) = find.query_row([&key], |r| r.get(0)).optional()? {
            return Ok((id, false));
        }
        self.0
            .prepare_cached("INSERT INTO tags (name, key) VALUES (?1, ?2)")?
            .execute([name.as_str(), &key])?;
        Ok((self.0.last_insert_rowid(), true))
    }

    /// 画像を追加（`id` が `None`）または更新する。ハッシュは古くなるので消す。
    pub fn put(&self, id: Option<ImageId>, r: &Record) -> Result<ImageId> {
        let i = &r.image;
        let mut q = self.0.prepare_cached(
            "INSERT INTO images
                 (id, path, name, size, mtime, image_date, managed, format, width, height, body_len, caseless)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT (id) DO UPDATE SET path = excluded.path, name = excluded.name, size = excluded.size,
                 mtime = excluded.mtime, image_date = excluded.image_date, managed = excluded.managed,
                 format = excluded.format, width = excluded.width, height = excluded.height,
                 body_len = excluded.body_len, caseless = excluded.caseless, body_hash = NULL",
        )?;
        q.execute(params![
            id,
            db_path(&i.path),
            &*i.name,
            i.size,
            i.mtime,
            i.image_date,
            r.managed,
            r.info.map(|x| x.format.as_str()),
            r.info.map(|x| x.width),
            r.info.map(|x| x.height),
            r.info.map(|x| x.body_len),
            caseless(&i.name),
        ])?;
        if let Some(id) = id {
            self.forget_looks(id)?;
        }
        let id = id.unwrap_or_else(|| self.0.last_insert_rowid());
        self.set_tags(id, &i.tags)?;
        if let Some(others) = &r.other_tags {
            self.0
                .prepare_cached("DELETE FROM other_tags WHERE image_id = ?1")?
                .execute([id])?;
            self.add_other_tags(id, others)?;
        }
        if let Some(xmp) = &r.xmp {
            self.set_xmp(id, xmp)?;
        }
        Ok(id)
    }

    fn set_xmp(&self, id: ImageId, xmp: &[u8]) -> Result<()> {
        let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
        z.write_all(xmp)?;
        let data = z.finish()?;
        self.0
            .prepare_cached("INSERT OR REPLACE INTO image_xmp VALUES (?1, ?2)")?
            .execute(params![id, data])?;
        Ok(())
    }

    fn file_state(&self, id: ImageId, w: &FileState) -> Result<()> {
        let mut q = self.0.prepare_cached(
            "UPDATE images SET size = ?2, mtime = ?3, managed = 1, format = ?4, width = ?5, height = ?6,
                 body_len = ?7, body_hash = iif(?8, NULL, body_hash) WHERE id = ?1",
        )?;
        let i = &w.info;
        q.execute(params![
            id,
            w.size,
            w.mtime,
            i.format.as_str(),
            i.width,
            i.height,
            i.body_len,
            w.body_changed
        ])?;
        if w.body_changed {
            self.forget_looks(id)?;
        }
        w.xmp.map_or(Ok(()), |x| self.set_xmp(id, x))
    }

    /// 中身が変わったので、似た画像の判定をやり直させる。
    fn forget_looks(&self, id: ImageId) -> Result<()> {
        self.0
            .prepare_cached("DELETE FROM looks WHERE image_id = ?1")?
            .execute([id])?;
        Ok(())
    }

    pub fn put_looks(&self, id: ImageId, image: &Image, looks: Option<&Looks>) -> Result<()> {
        let mut q = self.0.prepare_cached(
            "INSERT OR REPLACE INTO looks SELECT id, ?4, ?5, ?6, ?7 FROM images WHERE id = ?1 AND size = ?2 AND mtime = ?3",
        )?;
        q.execute(params![
            id,
            image.size,
            image.mtime,
            looks.map(|l| l.width),
            looks.map(|l| l.height),
            looks.map(|l| hash_bytes(&l.hash)),
            looks.map(|l| l.lossless),
        ])?;
        Ok(())
    }

    /// 比べている間にどちらかの画像が変わっていたら、記録しない。
    pub fn put_compared(&self, (a, b): (ImageId, ImageId), c: &Compared) -> Result<()> {
        let mut q = self.0.prepare_cached(
            "INSERT OR REPLACE INTO compared SELECT ?1, ?2, ?3, ?4, ?5
             WHERE 2 = (SELECT count(*) FROM looks WHERE image_id IN (?1, ?2))",
        )?;
        q.execute(params![a, b, c.max, c.shift, c.mean])?;
        Ok(())
    }

    pub fn add_other_tags(&self, id: ImageId, tags: &[String]) -> Result<()> {
        for v in tags {
            self.0
                .prepare_cached("INSERT OR IGNORE INTO other_tags VALUES (?1, ?2)")?
                .execute(params![id, v])?;
        }
        Ok(())
    }

    /// タグ・日付・名前・場所を変え、ファイルへの書き込み待ちにする（`write` が真のとき）。
    pub fn change(&self, id: ImageId, i: &Image, write: bool) -> Result<()> {
        let mut q = self
            .0
            .prepare_cached("UPDATE images SET path = ?2, name = ?3, image_date = ?4, caseless = ?5 WHERE id = ?1")?;
        q.execute(params![id, db_path(&i.path), &*i.name, i.image_date, caseless(&i.name)])?;
        self.set_tags(id, &i.tags)?;
        if write { self.queue_write(id) } else { Ok(()) }
    }

    pub fn rename_tag(&self, id: TagId, name: &TagName) -> Result<()> {
        self.0.execute(
            "UPDATE tags SET name = ?2, key = ?3 WHERE id = ?1",
            params![id, name.as_str(), name.key()],
        )?;
        Ok(())
    }

    pub fn remove_tag(&self, id: TagId) -> Result<()> {
        self.0.execute("DELETE FROM tags WHERE id = ?1", [id])?;
        Ok(())
    }

    fn set_tags(&self, id: ImageId, tags: &[TagId]) -> Result<()> {
        self.0
            .prepare_cached("DELETE FROM image_tags WHERE image_id = ?1")?
            .execute([id])?;
        let mut q = self.0.prepare_cached("INSERT INTO image_tags VALUES (?1, ?2, ?3)")?;
        for (n, tag) in tags.iter().enumerate() {
            q.execute(params![id, tag, n as i64])?;
        }
        Ok(())
    }

    /// 中身が同じまま場所だけが変わった画像。
    pub fn moved(&self, id: ImageId, path: &Path, name: &str) -> Result<()> {
        let mut q = self
            .0
            .prepare_cached("UPDATE images SET path = ?2, name = ?3, caseless = ?4 WHERE id = ?1")?;
        q.execute(params![id, db_path(path), name, caseless(name)])?;
        Ok(())
    }

    /// この表示名が使われているか。今回見せていない画像も数える。
    pub fn has_name(&self, name: &str) -> Result<bool> {
        Ok(self.0.prepare_cached(NAMED)?.exists([fold(name)])?)
    }

    /// 画像本体のハッシュを記録する。
    pub fn set_hash(&self, id: ImageId, hash: &[u8; 32]) -> Result<()> {
        let mut q = self
            .0
            .prepare_cached("UPDATE images SET body_hash = ?2 WHERE id = ?1")?;
        q.execute(params![id, hash])?;
        Ok(())
    }

    /// 前に読んだとき、本ソフトの印があったか。
    pub fn was_managed(&self, id: ImageId) -> Result<bool> {
        Ok(self
            .0
            .prepare_cached("SELECT 1 FROM images WHERE id = ?1 AND managed")?
            .exists([id])?)
    }

    /// この場所の画像の記録と、書き込み待ちかどうか。
    pub fn image_at(&self, path: &Path) -> Result<Option<(ImageId, Image, bool)>> {
        let mut q = self.0.prepare_cached(
            "SELECT id, name, size, mtime, image_date,
                 EXISTS (SELECT 1 FROM other_tags WHERE image_id = id),
                 EXISTS (SELECT 1 FROM pending_writes WHERE image_id = id)
             FROM images WHERE path = ?1",
        )?;
        let row = q.query_row([db_path(path)], |r| {
            let image = Image {
                path: path.to_owned(),
                name: r.get::<_, String>(1)?.into(),
                size: r.get(2)?,
                mtime: r.get(3)?,
                image_date: r.get(4)?,
                tags: Vec::new(),
                has_other_tags: r.get(5)?,
            };
            Ok((r.get(0)?, image, r.get(6)?))
        });
        let Some((id, mut image, waiting)) = row.optional()? else {
            return Ok(None);
        };
        let mut q = self
            .0
            .prepare_cached("SELECT tag_id FROM image_tags WHERE image_id = ?1 ORDER BY position")?;
        image.tags = q.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(Some((id, image, waiting)))
    }

    /// 使われている表示名のすべて（`fold` した値）。
    pub fn names(&self) -> Result<HashSet<String>> {
        let mut q = self.0.prepare("SELECT name FROM images")?;
        let rows = q.query_map([], |r| Ok(fold(r.get_ref(0)?.as_str()?).into_owned()))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 名前とパスを、ほかと重ならない仮の値にする。続けて `moved` を呼ぶこと。
    pub fn park(&self, id: ImageId) -> Result<()> {
        let mut q = self.0.prepare_cached(
            "UPDATE images SET path = '/' || id, name = '/' || id, caseless = '/' || id WHERE id = ?1",
        )?;
        q.execute([id])?;
        Ok(())
    }

    pub fn remove(&self, id: ImageId) -> Result<()> {
        self.0
            .prepare_cached("DELETE FROM images WHERE id = ?1")?
            .execute([id])?;
        Ok(())
    }

    /// 上書き保存の前の画像を `path` に残したことを記録する。
    pub fn add_overwritten(&self, path: &Path, id: ImageId, saved: i64) -> Result<()> {
        self.0
            .prepare_cached("INSERT INTO overwritten VALUES (?1, ?2, ?3)")?
            .execute(params![db_path(path), id, saved])?;
        Ok(())
    }

    /// ファイルへの書き込み待ちにする。
    pub fn queue_write(&self, id: ImageId) -> Result<()> {
        self.0
            .prepare_cached("INSERT OR IGNORE INTO pending_writes VALUES (?1)")?
            .execute([id])?;
        Ok(())
    }

    pub fn commit(self) -> Result<()> {
        Ok(self.0.commit()?)
    }
}

fn fill_caseless(tx: &Transaction) -> Result<()> {
    let mut all = tx.prepare("SELECT id, name FROM images")?;
    let rows: Vec<(ImageId, String)> = all
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut q = tx.prepare("UPDATE images SET caseless = ?2 WHERE id = ?1")?;
    for (id, name) in rows {
        q.execute(params![id, caseless(&name)])?;
    }
    Ok(())
}

/// OSによらず `/` 区切りにする。UTF-8 でないパスは走査の時点で除いてある。
pub(crate) fn db_path(path: &Path) -> String {
    path.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("/")
}
