//! ログの出力先と、書くものの選び方。

use std::io::{self, IsTerminal, Write};
use std::path::Path;

use tracing::{Level, Metadata};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::FormatTime;
use tracing_subscriber::{Layer, fmt, layer::SubscriberExt, util::SubscriberInitExt};

use crate::config::Log;
use crate::paths::plain;

/// 残しておくログファイルの数（1日1つ）
const FILES: usize = 14;

/// 端末とファイルへの出力を始める。戻り値を破棄すると、残りを書き終えて閉じる。
/// ファイルへは別のスレッドが書くので、操作を待たせない。
pub fn start(dir: &Path, log: Log) -> Option<WorkerGuard> {
    // なければ作る。失敗したら、下の build もエラーになる
    let _ = std::fs::create_dir_all(dir);
    let file = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("rusttagfs")
        .filename_suffix("log")
        .max_log_files(FILES)
        .build(dir);
    let (file, guard, failed) = match file {
        Ok(f) => {
            let (writer, guard) = tracing_appender::non_blocking(f);
            let lines = fmt::layer()
                .with_writer(Plain(writer))
                .with_ansi(false)
                .with_target(false)
                .with_timer(LocalTime);
            (
                Some(lines.with_filter(filter_fn(move |m| wanted(m, log)))),
                Some(guard),
                None,
            )
        }
        Err(e) => (None, None, Some(e)),
    };
    let screen = fmt::layer()
        .with_writer(Plain(io::stderr))
        .with_ansi(io::stderr().is_terminal())
        .with_target(false)
        .with_timer(LocalTime)
        .with_filter(filter_fn(|m| wanted(m, Log::default())));
    tracing_subscriber::registry().with(file).with(screen).init();
    if let Some(e) = failed {
        tracing::warn!("ログファイルを {} に作れません: {e}", dir.display());
    }
    guard
}

fn wanted(m: &Metadata, log: Log) -> bool {
    choose(m.target(), *m.level(), log)
}

fn choose(target: &str, level: Level, log: Log) -> bool {
    // fuser は、使っていない呼び出しが来ただけで警告を出すので、エラーだけにする
    if target.starts_with("fuser") {
        return log.errors && level == Level::ERROR;
    }
    if level <= Level::WARN {
        return log.errors;
    }
    match target {
        "duplicate" => log.duplicates && level <= Level::INFO,
        "exiftool" => log.exiftool && level <= Level::INFO,
        "operation" => level <= if log.operations { Level::DEBUG } else { Level::INFO },
        _ => level <= Level::INFO,
    }
}

/// パスを見やすい形に直して書く。1回の呼び出しに、1件の記録がまとめて来る。
struct Plain<W>(W);

impl<'a, M: MakeWriter<'a>> MakeWriter<'a> for Plain<M> {
    type Writer = Plain<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        Plain(self.0.make_writer())
    }
}

impl<W: Write> Write for Plain<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.write_all(plain(&String::from_utf8_lossy(data)).as_bytes())?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

struct LocalTime;

impl FormatTime for LocalTime {
    fn format_time(&self, w: &mut Writer<'_>) -> std::fmt::Result {
        write!(w, "{}", jiff::Zoned::now().strftime("%Y-%m-%d %H:%M:%S%.3f"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 書くものを選ぶ() {
        let on = Log {
            operations: true,
            ..Log::default()
        };
        let off = Log {
            duplicates: false,
            exiftool: false,
            operations: false,
            errors: false,
        };
        for (target, level, default, all, none) in [
            ("duplicate", Level::INFO, true, true, false),
            ("exiftool", Level::INFO, true, true, false),
            ("operation", Level::INFO, true, true, true),
            ("operation", Level::DEBUG, false, true, false),
            ("tagfs_core::queue", Level::DEBUG, false, false, false),
            ("tagfs_core::queue", Level::ERROR, true, true, false),
            ("fuser::session", Level::WARN, false, false, false),
        ] {
            let got = [Log::default(), on, off].map(|l| choose(target, level, l));
            assert_eq!(got, [default, all, none], "{target} {level}");
        }
    }
}
