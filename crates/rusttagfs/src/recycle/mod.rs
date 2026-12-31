//! 消した画像を、OSのゴミ箱へ移す。

use std::io;
use std::path::{Path, PathBuf};

use tagfs_core::{Library, Recycler};

#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(not(windows), path = "linux.rs")]
mod os;

struct Bin;

impl Recycler for Bin {
    fn recycle(&self, path: &Path) -> io::Result<PathBuf> {
        os::recycle(path)
    }
}

/// 消した画像の行き先を、OSのゴミ箱にする。
pub fn connect(library: &Library) {
    // テストの間は、利用者のゴミ箱に入れない（Linux では置き場所を環境変数で変えられるので、要らない）
    if std::env::var_os("RUSTTAGFS_NO_RECYCLE").is_none() {
        library.set_recycler(Box::new(Bin));
    }
}
