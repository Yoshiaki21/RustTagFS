//! `fuser` との接続。引数とエラーの変換だけを行い、判断は `tagfs-core` に置く。
#![cfg(target_os = "linux")]

mod fs;
mod ino;

use std::io;
use std::path::Path;
use std::sync::Arc;

use fuser::{Config, MountOption, Session, SessionUnmounter};
use tagfs_core::Library;

use fs::{Kernel, TagFs};

/// マウントした仮想フォルダ。破棄するとアンマウントされる。
pub struct Mounted(Session<TagFs>);

impl Mounted {
    /// マウントする。応答は `run` を呼ぶまで始まらない。
    pub fn new(library: Arc<Library>, mount_point: &Path) -> io::Result<Self> {
        let mut config = Config::default();
        // Subtype は指定しない。種別が fuse.* になると、Dolphin が遅い場所とみなしてサムネイルを出さなくなる
        config.mount_options = vec![
            MountOption::FSName("rusttagfs".into()),
            MountOption::NoDev,
            MountOption::NoSuid,
            // 権限の確認をカーネルに任せ、access の呼び出しをなくす
            MountOption::DefaultPermissions,
        ];
        config.n_threads = Some(std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8)));
        config.clone_fd = true;
        // 異常終了してもマウントが残らないようにする。古い fusermount3 は対応していないので、その場合は付けない
        let mut auto = config.clone();
        auto.mount_options.push(MountOption::AutoUnmount);
        let session = match Session::new(TagFs::new(library.clone()), mount_point, &auto) {
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
                Session::new(TagFs::new(library.clone()), mount_point, &config)
            }
            r => r,
        }?;
        library.set_listener(Box::new(Kernel::new(session.notifier())));
        Ok(Self(session))
    }

    /// 別のスレッドからアンマウントするためのもの。
    pub fn unmounter(&mut self) -> SessionUnmounter {
        self.0.unmount_callable()
    }

    /// アンマウントされるまで応答を続ける。
    pub fn run(self) -> io::Result<()> {
        self.0.run()
    }
}
