//! `fuser` との接続。引数とエラーの変換だけを行い、判断は `tagfs-core` に置く。
#![cfg(target_os = "linux")]

mod fs;
mod ino;
mod refresh;

use std::io;
use std::path::Path;
use std::sync::{Arc, PoisonError};

use fuser::{Config, MountOption, Session, SessionUnmounter};
use tagfs_core::Library;

use fs::{Kernel, TagFs};
use refresh::Stopped;

/// マウントした仮想フォルダ。破棄するとアンマウントされる。
pub struct Mounted {
    session: Session<TagFs>,
    stopped: Stopped,
}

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
        let stopped = Stopped::default();
        library.set_listener(Box::new(Kernel::new(
            session.notifier(),
            &library,
            mount_point,
            &stopped,
        )));
        Ok(Self { session, stopped })
    }

    /// 別のスレッドからアンマウントするためのもの。
    pub fn unmounter(&mut self) -> Unmounter {
        Unmounter {
            session: self.session.unmount_callable(),
            stopped: self.stopped.clone(),
        }
    }

    /// アンマウントされるまで応答を続ける。
    pub fn run(self) -> io::Result<()> {
        self.session.run()
    }
}

/// アンマウントするもの。
pub struct Unmounter {
    session: SessionUnmounter,
    stopped: Stopped,
}

impl Unmounter {
    /// 使用中なら失敗する。その場合はマウントしたままなので、もう一度呼べる。
    pub fn unmount(&mut self) -> io::Result<()> {
        // 自分がマウント先に触っているせいで失敗しないようにする。
        // 触っている間の応答にはこのロックが要らないので、待っても固まらない
        *self.stopped.lock().unwrap_or_else(PoisonError::into_inner) = true;
        let result = self.session.unmount();
        if result.is_err() {
            *self.stopped.lock().unwrap_or_else(PoisonError::into_inner) = false;
        }
        result
    }
}
