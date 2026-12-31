//! `winfsp` との接続。引数とエラーの変換だけを行い、判断は `tagfs-core` に置く。
#![cfg(windows)]

mod fs;

use std::io;
use std::sync::Arc;

use tagfs_core::Library;
use winfsp::host::{DebugMode, FileSystemHost, FileSystemParams, VolumeParams};

use fs::TagFs;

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
}

impl Mounted {
    /// `drive`（`T:` の形）にマウントし、応答を始める。`failed` は、異常終了したときに呼ばれる。
    pub fn new(library: Arc<Library>, drive: &str, failed: impl Fn() + Send + Sync + 'static) -> io::Result<Self> {
        let fs = TagFs::new(library, Box::new(failed))?;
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
            // 閉じるたびには呼ばせない。消すときには必ず呼ばれる
            .post_cleanup_when_modified_only(true)
            // 名前を指定した検索では、フォルダ全体の一覧を作らない
            .pass_query_directory_filename(true)
            .filesystem_name("RustTagFS");
        let params = FileSystemParams {
            use_dir_info_by_name: true,
            volume_params: params,
            debug_mode: DebugMode::none(),
        };
        let mut host: FileSystemHost<TagFs> = FileSystemHost::new_with_options(params, fs)?;
        host.mount(drive)?;
        host.start()?;
        Ok(Self { host })
    }

    /// アンマウントする。開いているソフトがあっても待たない。
    pub fn unmount(mut self) {
        self.host.unmount();
        self.host.stop();
    }
}
