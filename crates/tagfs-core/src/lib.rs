//! 索引・DB・タグ規則・取り込み・操作の判断。OSに依存しない。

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
mod upload;
mod view;
mod watch;

pub use db::{Db, backup as backup_db};
pub use index::{Folder, Image, ImageId, Index, TagId};
pub use library::{Library, Listener, StartReport};
pub use ops::OpError;
pub use queue::Writers;
pub use scan::is_target;
pub use similar::{Compared, Known, Looks, pair};
pub use tags::{TagError, TagName};
pub use upload::{OpenFile, OpenMark};
pub use view::{Attr, Entry, FolderId, Node, TAGGED, UNTAGGED};
pub use watch::Watcher;

/// 元フォルダの直下に置く、本ソフトの作業用フォルダ
pub const WORK_DIR: &str = ".rusttagfs";
/// 削除した画像の移動先
pub const TRASH_DIR: &str = ".trash";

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
}

pub type Result<T> = std::result::Result<T, Error>;
