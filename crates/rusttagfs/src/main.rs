//! RustTagFS の実行ファイル。

#[cfg(target_os = "linux")]
mod config;
#[cfg(target_os = "linux")]
mod log;
#[cfg(target_os = "linux")]
mod migrate;
#[cfg(target_os = "linux")]
mod mount;
#[cfg(target_os = "linux")]
mod paths;
#[cfg(target_os = "linux")]
mod progress;
#[cfg(target_os = "linux")]
mod similar;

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
    /// ジャンル別フォルダから、新しい元フォルダを作る（現在のフォルダは変更しない）
    ///
    /// 何も付けなければ計画を作るだけで、画像は写さない。対応表を直してから --apply で実行する。
    Migrate {
        /// 今のジャンル別フォルダ
        current: PathBuf,
        /// 新しい元フォルダ（空か、まだないフォルダ）
        source: PathBuf,
        /// 計画どおりに写し、最後に全画像を検証する。途中で止めても、同じコマンドで再開できる
        #[arg(long)]
        apply: bool,
        /// 計画と対応表の置き場所（既定: 新しい元フォルダの名前に「-移行」を付けたフォルダ）
        #[arg(long)]
        work: Option<PathBuf>,
    },
    /// 似た画像を探し、ブラウザで確かめながら整理する（マウント中は使えない）
    Similar {
        /// 画像が入っている元フォルダ
        source: PathBuf,
        /// 判定だけを行い、組の数を表示して終わる
        #[arg(long)]
        scan_only: bool,
        /// ブラウザを自動で開かない
        #[arg(long)]
        no_browser: bool,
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
        Command::Migrate {
            current,
            source,
            apply,
            work,
        } => migrate::run(&current, &source, work.as_deref(), apply, &config),
        Command::Similar {
            source,
            scan_only,
            no_browser,
        } => similar::run(&source, scan_only, !no_browser, &config),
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
