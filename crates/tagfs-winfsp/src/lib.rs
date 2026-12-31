//! `winfsp` との接続。引数とエラーの変換だけを行い、判断は `tagfs-core` に置く。
#![cfg(windows)]

mod fs;
mod notify;

use std::io;
use std::path::Path;
use std::sync::Arc;

use tagfs_core::Library;
use winfsp::host::{DebugMode, FileSystemHost, FileSystemParams, VolumeParams};

use fs::TagFs;
use notify::{Changes, INTERVAL, Screen};

unsafe extern "C" {
    /// 上位16ビットがメジャー、下位16ビットがマイナーの番号
    fn FspVersion(version: *mut u32) -> i32;
}

/// 必要な WinFsp の版（2.2）
const REQUIRED: u32 = 2 << 16 | 2;

/// WinFsp を読み込む。マウントする前に呼ぶこと。
pub fn init() -> Result<(), String> {
    let help = "https://winfsp.dev/rel/ から入れてください";
    winfsp::winfsp_init().map_err(|_| format!("WinFsp が見つかりません。{help}"))?;
    let mut version = 0;
    // SAFETY: DLL は上で読み込み済み。書き込み先は呼び出しが終わるまで有効
    unsafe { FspVersion(&mut version) };
    if version < REQUIRED {
        let (major, minor) = (version >> 16, version & 0xFFFF);
        return Err(format!(
            "WinFsp {major}.{minor} は古いため使えません。2.2 以降を {help}"
        ));
    }
    Ok(())
}

/// マウントした仮想フォルダ。破棄するとアンマウントされる。
pub struct Mounted {
    host: FileSystemHost<TagFs>,
    screen: Arc<Screen>,
}

impl Mounted {
    /// `drive`（`T:` の形）にマウントし、応答を始める。`stopped` は、異常終了したときに呼ばれる。
    /// `failed` は、受け取ったデータを取り込めなかったときに、その名前と残した場所を付けて呼ばれる。待たずに戻ること。
    pub fn new(
        library: Arc<Library>,
        drive: &str,
        stopped: impl Fn() + Send + Sync + 'static,
        failed: impl Fn(&str, &Path) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let screen = Arc::new(Screen::default());
        library.set_listener(Box::new(Changes {
            screen: screen.clone(),
            failed: Box::new(failed),
        }));
        let fs = TagFs::new(library, screen.clone(), Box::new(stopped))?;
        let mut params = VolumeParams::new();
        params
            .sector_size(512)
            .sectors_per_allocation_unit((fs::CLUSTER / 512) as u16)
            .max_component_length(255)
            .volume_creation_time(fs.started())
            .volume_serial_number(0x5241_4753)
            // 属性は覚えさせない。メモリの索引だけで答えられ、タグを書いた後の大きさがすぐに伝わるため
            .file_info_timeout(0)
            .volume_info_timeout(1000)
            .case_sensitive_search(false)
            .case_preserved_names(true)
            .unicode_on_disk(true)
            .persistent_acls(true)
            // 閉じるたびには呼ばせない。書き込んだときと消すときには必ず呼ばれる
            .post_cleanup_when_modified_only(true)
            // メモリに割り当てて書かれたものも、確定する前に届くようにする
            .flush_and_purge_on_cleanup(true)
            // 名前を指定した検索では、フォルダ全体の一覧を作らない
            .pass_query_directory_filename(true)
            .filesystem_name("RustTagFS");
        let params = FileSystemParams {
            use_dir_info_by_name: true,
            volume_params: params,
            debug_mode: DebugMode::none(),
        };
        let mut host: FileSystemHost<TagFs> = FileSystemHost::new_with_timer::<(), INTERVAL>(params, fs)?;
        host.mount(drive)?;
        host.start()?;
        Ok(Self { host, screen })
    }

    /// 新しい操作を断る。書き込み中のものは最後まで受け取る。
    pub fn close(&self) {
        self.screen.stop();
    }

    /// アンマウントする。開いているソフトがあっても待たない。
    pub fn unmount(mut self) {
        self.screen.stop();
        self.host.unmount();
        self.host.stop();
    }
}
