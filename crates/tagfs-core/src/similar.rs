//! 似た画像の整理（指示書11章）のうち、記録と、画像の整理。判定は `tagfs-similar` が行う。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;

use rayon::prelude::*;
use tagfs_meta::{body_hash, read_metadata};
use tracing::warn;

use crate::index::{Image, ImageId, Names};
use crate::ops::{Change, OpError, Result};
use crate::scan::mtime_nanos;
use crate::{Library, TagName};

/// 画像1枚を展開して調べた結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Looks {
    pub width: u32,
    pub height: u32,
    pub hash: [u64; 4],
    pub lossless: bool,
}

/// 2枚を画素で比べた結果。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Compared {
    pub max: f32,
    pub shift: f32,
    pub mean: f32,
}

/// 画像の組。小さい番号を先にする。
pub fn pair(a: ImageId, b: ImageId) -> (ImageId, ImageId) {
    (a.min(b), a.max(b))
}

/// これまでに調べた結果。
#[derive(Debug, Default)]
pub struct Known {
    /// `None` は、調べたが比べられなかった画像
    pub looks: HashMap<ImageId, Option<Looks>>,
    pub pairs: HashMap<(ImageId, ImageId), Compared>,
}

impl Library {
    pub fn similar_known(&self) -> crate::Result<Known> {
        self.db().similar_known()
    }

    /// 調べた結果を記録する。`Image` は調べる前の状態で、調べている間に変わっていたら記録しない。
    pub fn similar_save_looks(&self, found: &[(ImageId, Image, Option<Looks>)]) -> crate::Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        for (id, image, looks) in found {
            tx.put_looks(*id, image, looks.as_ref())?;
        }
        tx.commit()
    }

    pub fn similar_save_pairs(&self, found: &[((ImageId, ImageId), Compared)]) -> crate::Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        for (pair, compared) in found {
            tx.put_compared(*pair, compared)?;
        }
        tx.commit()
    }

    /// 「全部残す」と決めた組を除く。画像本体で覚えているので、改名やタグの変更をしても効く。
    pub fn similar_undecided(&self, pairs: Vec<(ImageId, ImageId)>) -> Result<Vec<(ImageId, ImageId)>> {
        let decided = self.db().decided()?;
        if decided.is_empty() {
            return Ok(pairs);
        }
        let ids: HashSet<ImageId> = pairs.iter().flat_map(|(a, b)| [*a, *b]).collect();
        let hashes: HashMap<ImageId, [u8; 32]> = ids
            .into_par_iter()
            .filter_map(|id| match self.similar_hash(id) {
                Ok(h) => Some((id, h)),
                Err(e) => {
                    warn!("画像 {id} の本体を調べられません: {e}");
                    None
                }
            })
            .collect();
        let is_decided = |(a, b): &(ImageId, ImageId)| {
            let (Some(a), Some(b)) = (hashes.get(a), hashes.get(b)) else {
                return false;
            };
            decided.contains(&(*a.min(b), *a.max(b)))
        };
        Ok(pairs.into_iter().filter(|p| !is_decided(p)).collect())
    }

    /// 画像本体のハッシュ。記録があれば、それを使う。
    fn similar_hash(&self, id: ImageId) -> Result<[u8; 32]> {
        let image = self.index().image(id).cloned().ok_or(OpError::NotFound)?;
        self.image_hash(id, &image)?
            .ok_or_else(|| OpError::Other("画像本体を比べられない形式です".into()))
    }

    /// 画像本体のハッシュ。記録がなければ計算して記録する。`image` の状態から変わっていればエラー。
    /// 本体だけでは見分けられない形式（アニメーションPNGなど）では `None`。
    pub fn image_hash(&self, id: ImageId, image: &Image) -> Result<Option<[u8; 32]>> {
        self.unchanged(image)?;
        if let Some(h) = self.db().hash(id)? {
            return Ok(Some(h));
        }
        let hash = body_hash(&self.root().join(&image.path))?;
        self.unchanged(image)?;
        if let Some(h) = &hash {
            self.db().set_hash(id, h)?;
        }
        Ok(hash)
    }

    /// 索引にある状態のままか。
    pub fn unchanged(&self, image: &Image) -> Result<()> {
        let m = fs::metadata(self.root().join(&image.path))?;
        let now = (m.len(), mtime_nanos(&m).map_err(OpError::from)?);
        if now == (image.size, image.mtime) {
            Ok(())
        } else {
            Err(OpError::Other(format!("{} は、比べた後で変更されています", image.name)))
        }
    }

    /// 整理してよい組か。比べた後で画像が変わっていれば、記録が消えているか、大きさか日時が違う。
    /// 両方の画像を占有した状態で呼ぶこと。
    fn check_pair(&self, a: ImageId, b: ImageId) -> Result<()> {
        for id in [a, b] {
            let image = self.index().image(id).cloned().ok_or(OpError::NotFound)?;
            self.unchanged(&image)?;
        }
        if self.db().is_compared(pair(a, b))? {
            Ok(())
        } else {
            Err(OpError::Other("比べた後で画像が変更されています".into()))
        }
    }

    /// `to` に `from` のタグをすべて足し、ファイルに書かれたことを確かめる。`to` を占有した状態で呼ぶこと。
    fn hand_over(&self, from: ImageId, to: ImageId) -> Result<()> {
        let wanted = {
            let mut db = self.db();
            let (source, old) = {
                let index = self.index();
                let get = |id| index.image(id).cloned().ok_or(OpError::NotFound);
                (get(from)?, get(to)?)
            };
            let others = db.other_tags(from)?;
            let mut new = old.clone();
            for t in &source.tags {
                if !new.tags.contains(t) {
                    new.add_tag(*t, new.file_name().into());
                }
            }
            Names::new(&self.index()).settle(to, &mut new, Some(&old));
            new.has_other_tags |= !others.is_empty();
            new.image_date = Some(old.shown_time());
            let tags = new.tags.clone();
            self.apply(&mut db, vec![Change { id: to, old, new }], |tx| {
                tx.add_other_tags(to, &others)
            })?;
            let index = self.index();
            let names = tags.iter().filter_map(|t| index.tag_name(*t)).map(|n| n.to_string());
            names.chain(db.other_tags(to)?).collect::<Vec<_>>()
        };
        self.write_now(to)?;
        if self.queue.is_waiting(to) {
            return Err(OpError::Other(
                "タグをまだ書けません。少し待ってから、もう一度実行してください".into(),
            ));
        }
        // 記録ではなく、ファイルを読み直して確かめる
        let image = self.index().image(to).cloned().ok_or(OpError::NotFound)?;
        let written = read_metadata(&self.root().join(&image.path))?;
        let key = |s: &String| TagName::parse(s).map_or_else(|_| s.clone(), |t| t.key());
        let written_tags: HashSet<String> = written.subjects.iter().map(key).collect();
        if !written.managed || !wanted.iter().all(|t| written_tags.contains(&key(t))) {
            return Err(OpError::Other(format!("{} にタグが書かれていません", image.name)));
        }
        Ok(())
    }

    /// `remove` のタグをすべて `keep` に付け、書けたことを確かめてから、`remove` をOSのゴミ箱へ移す。
    /// 途中で失敗したら、画像は2枚とも残る。
    pub fn keep_one(&self, keep: ImageId, remove: ImageId) -> Result<()> {
        if keep == remove {
            return Err(OpError::Denied);
        }
        // 同時に来ても互いに待ち続けないように、番号の順に占有する
        let (a, b) = pair(keep, remove);
        let _locks = (self.queue.lock(a), self.queue.lock(b));
        self.check_pair(keep, remove)?;
        self.hand_over(remove, keep)?;
        self.move_to_trash(remove, |_| true)
    }

    /// 両方残し、次から似た画像として出さない。`share` が真なら、両方に両方のタグを付ける。
    pub fn keep_both(&self, a: ImageId, b: ImageId, share: bool) -> Result<()> {
        if a == b {
            return Err(OpError::Denied);
        }
        let (a, b) = pair(a, b);
        let _locks = (self.queue.lock(a), self.queue.lock(b));
        self.check_pair(a, b)?;
        let hashes = (self.similar_hash(a)?, self.similar_hash(b)?);
        if share {
            self.hand_over(a, b)?;
            self.hand_over(b, a)?;
        }
        self.db().decide(hashes.0.min(hashes.1), hashes.0.max(hashes.1))?;
        Ok(())
    }
}

impl From<rusqlite::Error> for OpError {
    fn from(e: rusqlite::Error) -> Self {
        crate::Error::from(e).into()
    }
}

/// DBに入れる形。
pub(crate) fn hash_bytes(hash: &[u64; 4]) -> Vec<u8> {
    hash.iter().flat_map(|v| v.to_le_bytes()).collect()
}

pub(crate) fn hash_from(bytes: &[u8]) -> io::Result<[u64; 4]> {
    let (words, rest) = bytes.as_chunks::<8>();
    match words {
        [a, b, c, d] if rest.is_empty() => Ok([a, b, c, d].map(|w| u64::from_le_bytes(*w))),
        _ => Err(io::Error::other("DBの知覚ハッシュの長さが違います")),
    }
}
