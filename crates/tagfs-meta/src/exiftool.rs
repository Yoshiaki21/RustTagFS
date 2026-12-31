//! 常駐させた ExifTool。直接書けない構造の画像だけに使う。

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use crate::xmp::date_text;
use crate::{MetaError, Result, TagUpdate};

/// 1枚の書き込みがこれより長くかかったら、固まったとみなす。
const TIMEOUT: Duration = Duration::from_secs(120);

/// 終わるように頼んでから、止めるまで待つ時間。
const CLOSING: Duration = Duration::from_secs(5);

pub(crate) struct ExifTool {
    child: Child,
    stdin: ChildStdin,
    /// 標準出力とエラー出力の行
    lines: Receiver<String>,
    _config: tempfile::NamedTempFile,
}

impl ExifTool {
    pub fn start(program: &Path) -> Result<Self> {
        let mut config = tempfile::Builder::new()
            .prefix("rusttagfs-")
            .suffix(".config")
            .tempfile()?;
        config.write_all(include_bytes!("exiftool.config"))?;
        let mut child = Command::new(program)
            .arg("-config")
            .arg(config.path())
            .args(["-stay_open", "True", "-@", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| MetaError::ExifTool(format!("{} を起動できません: {e}", program.display())))?;
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(MetaError::ExifTool("入出力をつなげません".into()));
        };
        let (send, lines) = channel();
        for pipe in [Box::new(stdout) as Box<dyn Read + Send>, Box::new(stderr)] {
            let send = send.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(pipe).lines().map_while(|l| l.ok()) {
                    if send.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        Ok(Self {
            child,
            stdin,
            lines,
            _config: config,
        })
    }

    /// タグと印を書いた画像を `to` に作る。`from` は変えない。`to` は存在しないこと。
    /// `Err` を返した後は、この ExifTool を使い続けないこと。
    ///
    /// 成否は、できたファイルを読み直して判断する。返す文字列は ExifTool の出力。
    pub fn write(&mut self, from: &Path, to: &Path, update: &TagUpdate) -> Result<String> {
        let text = |p: &Path| {
            p.to_str()
                .map(str::to_owned)
                .ok_or(MetaError::Unsupported("UTF-8でないパス"))
        };
        let mut args = vec![
            "-m".to_owned(),
            "-charset".into(),
            "filename=UTF8".into(),
            "-XMP-dc:Subject=".into(),
        ];
        args.extend(update.subjects.iter().map(|s| format!("-XMP-dc:Subject={s}")));
        args.push("-XMP-rusttagfs:Names=".into());
        args.extend(update.names.iter().map(|s| format!("-XMP-rusttagfs:Names={s}")));
        args.push("-XMP-rusttagfs:Managed=1".into());
        args.push(format!("-XMP-rusttagfs:ImageDate={}", date_text(update.image_date)));
        args.extend(["-o".into(), text(to)?, text(from)?]);
        // 標準出力とエラー出力の両方に印を出させ、2つそろったら終わりとする
        args.extend(["-echo3".into(), "{done}".into(), "-echo4".into(), "{done}".into()]);
        let input: String = args.iter().map(|a| escape(a) + "\n").collect();
        let failed = |e: std::io::Error| MetaError::ExifTool(e.to_string());
        self.stdin
            .write_all((input + "-execute\n").as_bytes())
            .map_err(failed)?;
        self.stdin.flush().map_err(failed)?;
        let (mut output, mut done) = (Vec::new(), 0);
        while done < 2 {
            match self.lines.recv_timeout(TIMEOUT) {
                Ok(l) if l == "{done}" => done += 1,
                Ok(l) if l == "{ready}" => {}
                Ok(l) => output.push(l),
                Err(RecvTimeoutError::Timeout) => return Err(MetaError::ExifTool("応答がありません".into())),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(MetaError::ExifTool(format!("終了しました: {}", output.join(" / "))));
                }
            }
        }
        Ok(output.join(" / "))
    }
}

impl Drop for ExifTool {
    fn drop(&mut self) {
        // 先に、終わるように頼む。本物を子として起動する形の ExifTool（Chocolatey など）では、
        // 止めても子が残り、こちらの標準出力を持ち続けるため。13.59 以前は、入力を閉じるだけでは終わらない
        if self.stdin.write_all(b"-stay_open\nFalse\n").is_ok() && self.stdin.flush().is_ok() {
            let limit = Instant::now() + CLOSING;
            // 終わると、出力が閉じて Disconnected になる
            while self
                .lines
                .recv_timeout(limit.saturating_duration_since(Instant::now()))
                .is_ok()
            {}
        }
        // 書き込みは終わっているので、止めても画像は壊れない
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 改行などを含む値も1行で渡せる形にする。
fn escape(arg: &str) -> String {
    if !arg.contains(|c: char| c.is_control()) && !arg.starts_with(['#', ' ']) {
        return arg.to_owned();
    }
    let mut out = "#[CSTR]".to_owned();
    for c in arg.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}
