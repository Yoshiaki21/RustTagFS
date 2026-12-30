//! 端末での進み具合の表示。

use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicUsize, Ordering};

/// 進み具合を1%ごとに表示する。
pub fn progress(what: &'static str) -> impl Fn(usize, usize) + Sync {
    let shown = AtomicUsize::new(0);
    let screen = io::stderr().is_terminal();
    move |done, all| {
        let percent = done * 100 / all.max(1);
        if screen && (shown.fetch_max(percent, Ordering::Relaxed) < percent || done == all) {
            let end = if done == all { "\n" } else { "" };
            let _ = write!(io::stderr(), "\r{what}: {done}/{all}{end}");
        }
    }
}
