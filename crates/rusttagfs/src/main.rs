//! RustTagFS の実行ファイル。

#[cfg(target_os = "linux")]
mod mount;
#[cfg(target_os = "linux")]
mod paths;

use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tracing::level_filters::LevelFilter;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::{Layer, fmt, layer::SubscriberExt, util::SubscriberInitExt};

/// 画像に書かれたタグを、フォルダとして見せる
#[derive(Parser)]
#[command(version)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 仮想フォルダをマウントする（今は読み取り専用）
    Mount {
        /// 画像が入っている元フォルダ
        source: PathBuf,
        /// マウント先（空のフォルダ）
        mount_point: PathBuf,
    },
}

fn main() -> ExitCode {
    let args = Args::parse();
    // fuser は、使っていない呼び出しが来ただけで警告を出すので、エラーだけにする
    let levels = Targets::new()
        .with_default(LevelFilter::INFO)
        .with_target("fuser", LevelFilter::ERROR);
    let lines = fmt::layer()
        .with_writer(io::stderr)
        .with_ansi(io::stderr().is_terminal())
        .with_target(false);
    tracing_subscriber::registry().with(lines.with_filter(levels)).init();
    match run(args.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("エラー: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
fn run(command: Command) -> Result<(), String> {
    match command {
        Command::Mount { source, mount_point } => mount::run(&source, &mount_point),
    }
}

#[cfg(not(target_os = "linux"))]
fn run(_command: Command) -> Result<(), String> {
    Err("このOSにはまだ対応していません".into())
}
