//! RustTagFS の実行ファイル。サブコマンドは各フェーズで追加する。

use std::process::ExitCode;

fn main() -> ExitCode {
    eprintln!("rusttagfs {}: まだ実装されていません。", env!("CARGO_PKG_VERSION"));
    ExitCode::FAILURE
}
