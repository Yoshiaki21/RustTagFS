//! 索引・DB・タグ規則・取り込み・操作の判断。OSに依存しない。

use std::path::{Path, PathBuf};

mod clean;
mod db;
mod index;
mod library;
pub mod migrate;
mod names;
mod ops;
mod queue;
mod scan;
mod similar;
mod tags;
mod thumbs;
mod tree;
mod upload;
mod view;
mod watch;

pub use clean::{Cleaner, Keep, Old, check_overwritten, remove_overwritten};
pub use db::{Db, backup as backup_db, copy as copy_db};
pub use index::{Folder, Image, ImageId, Index, TagId};
pub use library::{Library, Listener, Recycler, StartReport};
pub use ops::OpError;
pub use queue::Writers;
pub use scan::is_target;
pub use similar::{Compared, Known, Looks, pair};
pub use tags::{TagError, TagName};
pub use thumbs::{Thumbnailer, Thumbs};
pub use tree::{CONF_DIR, PlaceId};
pub use upload::{OpenFile, OpenMark};
pub use view::{Attr, Entry, FolderId, Node, TAGGED, UNTAGGED};
pub use watch::Watcher;

/// 元フォルダの直下に置く、本ソフトの作業用フォルダ
pub const WORK_DIR: &str = ".rusttagfs";
/// DBのファイル名
pub const DB_FILE: &str = "tagfs.db";
/// 上書き保存の前の画像と、OSのゴミ箱に入れられなかった画像の移動先
pub const TRASH_DIR: &str = ".trash";
/// `TRASH_DIR` の中の、上書き保存の前の画像の置き場所
pub const OVERWRITTEN_DIR: &str = "上書き前";

/// この元フォルダのDB・控え・二重起動を防ぐ印を置く場所。
///
/// 元フォルダごと写せば、写した先でも続きから使えるように、中に置く。
pub fn db_dir(root: &Path) -> PathBuf {
    root.join(WORK_DIR).join("db")
}

/// 元フォルダとして使われているフォルダか。
pub fn is_source(dir: &Path) -> bool {
    db_dir(dir).join(DB_FILE).exists()
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("DBのエラー: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("読み書きに失敗しました: {0}")]
    Io(#[from] std::io::Error),
    #[error("DBの版 {0} は、このソフトより新しいため開けません")]
    NewerDb(i64),
    #[error(
        "元フォルダに画像が1枚もありませんが、DBには {0} 枚の記録があります。\
         ドライブが接続されているか確認してください"
    )]
    SourceEmpty(usize),
    #[error(
        "{} は、別の元フォルダとして使われています。画像が二重に見えるため、\
         元フォルダの外へ移してください",
        .0.display()
    )]
    Nested(PathBuf),
}

pub type Result<T> = std::result::Result<T, Error>;
