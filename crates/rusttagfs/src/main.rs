//! RustTagFS の実行ファイル。

#[cfg(windows)]
mod background;
mod clean;
mod config;
mod log;
mod migrate;
#[cfg_attr(windows, path = "mount_windows.rs")]
mod mount;
#[cfg(windows)]
mod notice;
mod open;
mod paths;
mod progress;
mod recycle;
#[cfg(windows)]
mod session;
mod similar;
mod system;
#[cfg(not(windows))]
mod thumbs;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// 画像に書かれたタグを、フォルダとして見せる
#[derive(Parser)]
#[command(version)]
struct Args {
    #[cfg_attr(not(windows), doc = "設定ファイル（既定: ~/.config/rusttagfs/config.toml）")]
    #[cfg_attr(windows, doc = r"設定ファイル（既定: %APPDATA%\rusttagfs\config.toml）")]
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
        #[cfg_attr(not(windows), doc = "マウント先（空のフォルダ）")]
        #[cfg_attr(windows, doc = "マウント先（使われていないドライブ文字。例: T:）")]
        mount_point: PathBuf,
        /// 画面を出さずに動かす。マウントできたら戻る。止めるときは unmount を使う
        #[cfg(windows)]
        #[arg(long)]
        background: bool,
        /// --background で起動し直された側の印
        #[cfg(windows)]
        #[arg(long, hide = true)]
        detached: bool,
    },
    /// マウントを止める。残りのタグを書き、アンマウントが終わるまで待つ
    ///
    /// 書き込み中のファイルがあれば待つ。もう一度実行すると、待たずに終わらせる。
    #[cfg(windows)]
    Unmount {
        /// マウントしているドライブ文字（例: T:）
        drive: PathBuf,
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
    /// 上書き保存の前の画像（.trash/上書き前）を片付ける。マウント中でも使える
    ///
    /// 何も付けなければ一覧を表示するだけ。上書きから1時間以内のものと、上書きした後の画像が無事か確かめられないものは残す。
    Clean {
        /// 画像が入っている元フォルダ
        source: PathBuf,
        /// 完全に消す。元に戻せない
        #[arg(long)]
        apply: bool,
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
    let args = Args::parse();
    #[cfg(windows)]
    let detached = matches!(args.command, Command::Mount { detached: true, .. });
    #[cfg(not(windows))]
    let detached = false;
    let error = match run(args) {
        Ok(None) => return ExitCode::SUCCESS,
        // ログには書いた後
        Ok(Some(e)) => e,
        Err(e) => {
            if !detached {
                eprintln!("エラー: {e}");
            }
            e
        }
    };
    #[cfg(windows)]
    if detached {
        // 起動した側へ伝える。マウントした後の失敗なら、もう誰も読んでいない
        open::say(std::io::stdout(), &error);
        notice::stopped(&error);
    }
    let _ = error;
    ExitCode::FAILURE
}

/// 端末とログの両方に書いたエラーを `Ok` で、ログを始める前のエラーを `Err` で返す。
fn run(args: Args) -> Result<Option<String>, String> {
    #[cfg(windows)]
    if let Command::Mount {
        background: true,
        detached: false,
        ..
    } = args.command
    {
        return background::start().map(|()| None);
    }
    let mut config = config::Config::load(args.config.as_deref(), &paths::config_file()?)?;
    if let Some(p) = args.exiftool {
        config.exiftool = p;
    }
    // 終わるまで持ち続ける。破棄すると、残りのログを書いて閉じる
    let _log = log::start(&paths::log_dir()?, config.log);
    let result = match args.command {
        Command::Mount {
            source, mount_point, ..
        } => {
            tracing::info!("RustTagFS {}", env!("CARGO_PKG_VERSION"));
            mount::run(&source, &mount_point, &config)
        }
        #[cfg(windows)]
        Command::Unmount { drive } => mount::stop(&drive),
        Command::Migrate {
            current,
            source,
            apply,
            work,
        } => migrate::run(&current, &source, work.as_deref(), apply, &config),
        Command::Clean { source, apply } => clean::run(&source, apply),
        Command::Similar {
            source,
            scan_only,
            no_browser,
        } => similar::run(&source, scan_only, !no_browser, &config),
    };
    // 端末とログファイルの両方に残す
    Ok(result.err().inspect(|e| tracing::error!("{e}")))
}
