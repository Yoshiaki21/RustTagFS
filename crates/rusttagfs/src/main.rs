//! RustTagFS の実行ファイル。

#[cfg(target_os = "linux")]
mod config;
#[cfg(target_os = "linux")]
mod log;
#[cfg(target_os = "linux")]
mod mount;
#[cfg(target_os = "linux")]
mod paths;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
/// 画像に書かれたタグを、フォルダとして見せる
#[derive(Parser)]
#[command(version)]
struct Args {
    /// 設定ファイル（既定: ~/.config/rusttagfs/config.toml）
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// ExifTool の場所。設定ファイルより優先する
    #[arg(long, global = true)]
    exiftool: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 仮想フォルダをマウントする
    Mount {
        /// 画像が入っている元フォルダ
        source: PathBuf,
        /// マウント先（空のフォルダ）
        mount_point: PathBuf,
    },
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("エラー: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
fn run(args: Args) -> Result<ExitCode, String> {
    let mut config = config::Config::load(args.config.as_deref(), &paths::config_file()?)?;
    if let Some(p) = args.exiftool {
        config.exiftool = p;
    }
    // 終わるまで持ち続ける。破棄すると、残りのログを書いて閉じる
    let _log = log::start(&paths::log_dir()?, config.log);
    let result = match args.command {
        Command::Mount { source, mount_point } => mount::run(&source, &mount_point, &config),
    };
    // 端末とログファイルの両方に残す
    Ok(result.map_or_else(
        |e| {
            tracing::error!("{e}");
            ExitCode::FAILURE
        },
        |()| ExitCode::SUCCESS,
    ))
}

#[cfg(not(target_os = "linux"))]
fn run(_args: Args) -> Result<ExitCode, String> {
    Err("このOSにはまだ対応していません".into())
}
