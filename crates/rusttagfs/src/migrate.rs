//! `migrate` コマンド。計画の表示、対応表の読み書き、実行と検証の報告。

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, IsTerminal, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::Deserialize;
use tagfs_core::migrate::{self, FolderPlan, Map, Mixed, Plan, Rule};
use tagfs_meta::Writer;
use tracing::info;

use crate::config::Config;
use crate::mount::{lock, say};

const MAP: &str = "対応表.toml";
/// 画面に出す行数の上限。残りはCSVで見る
const LINES: usize = 30;

pub fn run(current: &Path, source: &Path, work: Option<&Path>, apply: bool, config: &Config) -> Result<(), String> {
    let current = current
        .canonicalize()
        .map_err(|e| format!("{} を開けません: {e}", current.display()))?;
    let source = absolute(source)?;
    let work = match work {
        Some(w) => absolute(w)?,
        None => {
            let name = source.file_name().ok_or("新しい元フォルダの名前がありません")?;
            source.with_file_name(format!("{}-移行", name.to_string_lossy()))
        }
    };
    for (a, b) in [(&current, &source), (&current, &work), (&source, &work)] {
        if a.starts_with(b) || b.starts_with(a) {
            return Err(format!(
                "{} と {} は、互いに含まない別の場所にしてください",
                a.display(),
                b.display()
            ));
        }
    }
    fs::create_dir_all(&work).map_err(|e| format!("{} を作れません: {e}", work.display()))?;
    let _lock = lock(&work.join(".lock"))?;

    let map_path = work.join(MAP);
    let map = match fs::read_to_string(&map_path) {
        Ok(t) => Some(parse(&t).map_err(|e| format!("{} に誤りがあります: {e}", map_path.display()))?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{} を読めません: {e}", map_path.display())),
    };
    let new_map = map.is_none();
    let plan = migrate::plan(&current, &map.unwrap_or_default(), &progress("画像を読んでいます"))
        .map_err(|e| e.to_string())?;
    let save = |name: &str, text: String| {
        let path = work.join(name);
        fs::write(&path, text).map_err(|e| format!("{} に書けません: {e}", path.display()))
    };
    if new_map {
        save(MAP, write_map(&plan))?;
    }
    save_plan(&plan, &save)?;
    show(&plan, new_map);
    let space = free_space(&source)?;
    let need = plan.remaining_bytes(&source);
    line(&format!(
        "必要な空き容量: {} / 今の空き容量: {}",
        size(need),
        size(space)
    ));
    line(&format!("計画の一覧と対応表: {}", work.display()));

    let blockers = plan.blockers();
    if !blockers.is_empty() {
        line("");
        line(
            "このままでは実行できません。対応表で、タグを直接指定する（例: [\"風景\"]）か \"exclude\" にしてください。",
        );
        list(&blockers);
    }
    if !apply {
        line("");
        line("まだ何も写していません。対応表を確かめてから、--apply を付けて実行してください。");
        return Ok(());
    }
    if !blockers.is_empty() {
        return Err("計画に問題があるため、実行しません".into());
    }
    if new_map {
        return Err("対応表を作ったところなので、まだ実行しません。中を確かめてから、もう一度実行してください".into());
    }
    if need > space {
        return Err(format!("空き容量が足りません（あと {} 必要）", size(need - space)));
    }
    if migrate::begin(&plan, &source).map_err(|e| format!("{}: {e}", source.display()))? {
        line("前回の続きから始めます。");
    }
    let failed = migrate::copy(
        &plan,
        &current,
        &source,
        &Writer::new(&config.exiftool),
        &progress("写しています"),
    );
    for (p, e) in &failed {
        tracing::error!("{} を写せません: {e}", p.display());
    }
    let checked = migrate::verify(&plan, &current, &source, &progress("検証しています"));
    let mut csv = Csv::new(&["現在の画像", "新しい画像", "付くはずのタグ", "結果"]);
    for c in &checked {
        let result = c.problem.as_deref().unwrap_or("合格");
        csv.row(&[
            &c.path.to_string_lossy(),
            &c.to.to_string_lossy(),
            &c.tags.join(", "),
            result,
        ]);
    }
    save("検証.csv", csv.0)?;
    let bad: Vec<_> = checked.iter().filter_map(|c| Some((c, c.problem.as_ref()?))).collect();
    line("");
    line(&format!(
        "検証: {} 枚中 {} 枚が合格（一覧: {}）",
        checked.len(),
        checked.len() - bad.len(),
        work.join("検証.csv").display()
    ));
    if !bad.is_empty() {
        list(
            &bad.iter()
                .map(|(c, e)| format!("{}: {e}", c.path.display()))
                .collect::<Vec<_>>(),
        );
        return Err("検証で問題が見つかりました。直してから、もう一度同じコマンドを実行してください".into());
    }
    migrate::end(&source).map_err(|e| format!("終わりの印を付けられません: {e}"))?;
    info!(target: "operation", "移行しました: {} → {}（{} 枚）", current.display(), source.display(), plan.outputs.len());
    line("移行が終わりました。現在のフォルダは変更していません。");
    line(&format!(
        "使うには: rusttagfs mount '{}' <マウント先>",
        source.display()
    ));
    Ok(())
}

/// まだないフォルダも含めて、正規化したパスにする。
fn absolute(path: &Path) -> Result<PathBuf, String> {
    if let Ok(p) = path.canonicalize() {
        return if p.is_dir() {
            Ok(p)
        } else {
            Err(format!("{} はフォルダではありません", path.display()))
        };
    }
    let name = path
        .file_name()
        .ok_or_else(|| format!("{} は使えません", path.display()))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent
        .canonicalize()
        .map_err(|e| format!("{} を開けません: {e}", parent.display()))?;
    Ok(parent.join(name))
}

/// 進み具合を1%ごとに表示する。
fn progress(what: &'static str) -> impl Fn(usize, usize) + Sync {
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

fn line(text: &str) {
    say(io::stdout(), text);
}

fn list(lines: &[String]) {
    for l in lines.iter().take(LINES) {
        line(&format!("  {l}"));
    }
    if lines.len() > LINES {
        line(&format!("  ほか {} 件（一覧はCSVにあります）", lines.len() - LINES));
    }
}

fn size(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    if mb >= 1000.0 {
        format!("{:.1}GB", mb / 1000.0)
    } else {
        format!("{mb:.1}MB")
    }
}

/// これから作るフォルダの場所の空き容量。
fn free_space(path: &Path) -> Result<u64, String> {
    use std::os::unix::ffi::OsStrExt;
    let dir = if path.exists() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    let failed = |e: io::Error| format!("{} の空き容量を調べられません: {e}", dir.display());
    let text = std::ffi::CString::new(dir.as_os_str().as_bytes()).map_err(|e| failed(e.into()))?;
    let mut out = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: text は NUL で終わり、out は statvfs 1つ分の書き込み先。成功したときだけ初期化済みとして読む
    let s = unsafe {
        if libc::statvfs(text.as_ptr(), out.as_mut_ptr()) != 0 {
            return Err(failed(io::Error::last_os_error()));
        }
        out.assume_init()
    };
    Ok(s.f_bavail * s.f_frsize)
}

fn tag_text(tags: &[String]) -> String {
    if tags.is_empty() {
        "タグなし".into()
    } else {
        tags.join(", ")
    }
}

fn show(plan: &Plan, new_map: bool) {
    let excluded: usize = plan
        .folders
        .iter()
        .filter(|f| f.rule == Rule::Exclude)
        .map(|f| f.images)
        .sum();
    line(&format!("画像: {} 枚 → {} 枚", plan.sources.len(), plan.outputs.len()));
    let merged = plan.sources.len() - plan.outputs.len();
    line(&format!(
        "同じ画像をまとめて減る枚数: {merged} 枚（{}）",
        size(plan.saved)
    ));
    line(&format!("写す容量: {}", size(plan.bytes)));
    if excluded > 0 {
        line(&format!("対応表で除外した画像: {excluded} 枚"));
    }
    line("");
    line("フォルダと、付くタグ:");
    list(&plan.folders.iter().map(folder_line).collect::<Vec<_>>());
    line("");
    line("タグごとの枚数:");
    let mut tags = plan.tags.clone();
    tags.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let none = plan.outputs.iter().filter(|o| o.tags.is_empty()).count();
    let tags = tags.iter().map(|(t, n)| format!("{t}: {n} 枚"));
    list(
        &tags
            .chain((none > 0).then(|| format!("（タグなし）: {none} 枚")))
            .collect::<Vec<_>>(),
    );
    let section = |title: String, lines: Vec<String>| {
        if !lines.is_empty() {
            line("");
            line(&format!("{title}: {} 件", lines.len()));
            list(&lines);
        }
    };
    section(
        "注意: 別々の場所の同じ名前のフォルダが、1つのタグに混ざります（分けるなら、対応表で \"joined\" にする）"
            .into(),
        plan.mixed.iter().map(mixed_line).collect(),
    );
    let pairs = |v: &[(PathBuf, String)]| {
        v.iter()
            .map(|(p, e)| format!("{}: {e}", p.display()))
            .collect::<Vec<_>>()
    };
    section(
        "画像として読めないファイル（タグは付けず、.rusttagfs/unreadable/ へそのまま写します）".into(),
        pairs(&plan.unreadable),
    );
    section(
        "途中で切れているなど、問題のある画像（そのまま移行します）".into(),
        pairs(&plan.damaged),
    );
    if !plan.skipped.is_empty() {
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        for (p, why) in &plan.skipped {
            let kind = p.extension().map_or("拡張子なし".into(), |e| {
                format!(".{}", e.to_string_lossy().to_lowercase())
            });
            *kinds.entry(format!("{kind}（{why}）")).or_default() += 1;
        }
        line("");
        line(&format!("移行しないファイル: {} 件", plan.skipped.len()));
        list(&kinds.iter().map(|(k, n)| format!("{k}: {n} 件")).collect::<Vec<_>>());
    }
    if !plan.dropped.is_empty() {
        line("");
        line(&format!(
            "引き継がない、画像に元から入っていたタグ: {} 件（一覧は 捨てるタグ.csv）",
            plan.dropped.len()
        ));
    }
    section("対応表にあるが、画像がないフォルダ".into(), plan.unknown.clone());
    if !new_map {
        let new = plan.folders.iter().filter(|f| !f.listed).map(|f| f.path.clone());
        section("対応表にないフォルダ（既定の決め方を使います）".into(), new.collect());
    }
    line("");
}

fn folder_line(f: &FolderPlan) -> String {
    let to = match f.rule {
        Rule::Exclude => "除外".into(),
        _ => tag_text(&f.tags),
    };
    format!("{}（{} 枚）→ {to}", f.path, f.images)
}

fn mixed_line(m: &Mixed) -> String {
    format!("{} ← {}", m.tag, m.folders.join("、"))
}

fn save_plan(plan: &Plan, save: &impl Fn(&str, String) -> Result<(), String>) -> Result<(), String> {
    let mut csv = Csv::new(&["フォルダ", "枚数", "決め方", "付くタグ", "問題"]);
    for f in &plan.folders {
        csv.row(&[
            &f.path,
            &f.images.to_string(),
            &rule_text(&f.rule),
            &f.tags.join(", "),
            &f.problems.join(" / "),
        ]);
    }
    save("フォルダ.csv", csv.0)?;
    let mut csv = Csv::new(&["タグ", "枚数", "混ざるフォルダ"]);
    for (tag, n) in &plan.tags {
        let mixed = plan.mixed.iter().find(|m| m.tag == *tag);
        csv.row(&[
            tag,
            &n.to_string(),
            &mixed.map(|m| m.folders.join(" / ")).unwrap_or_default(),
        ]);
    }
    save("タグ.csv", csv.0)?;
    let mut csv = Csv::new(&["現在の画像", "新しい画像", "付くタグ", "扱い"]);
    for o in &plan.outputs {
        for i in &o.members {
            let how = match (*i == o.keep, o.members.len()) {
                (true, 1) => "写す",
                (true, _) => "写す（同じ画像の代表）",
                _ => "まとめる",
            };
            csv.row(&[
                &plan.sources[*i].path.to_string_lossy(),
                &o.name,
                &o.tags.join(", "),
                how,
            ]);
        }
    }
    save("画像.csv", csv.0)?;
    let mut csv = Csv::new(&["ファイル", "扱い", "理由"]);
    for (how, files) in [
        ("読めない", &plan.unreadable),
        ("問題あり", &plan.damaged),
        ("移行しない", &plan.skipped),
        ("調べられない", &plan.errors),
    ] {
        for (p, why) in files {
            csv.row(&[&p.to_string_lossy(), how, why]);
        }
    }
    save("問題のあるファイル.csv", csv.0)?;
    let mut csv = Csv::new(&["画像", "捨てるタグ"]);
    for (p, tag) in &plan.dropped {
        csv.row(&[&p.to_string_lossy(), tag]);
    }
    save("捨てるタグ.csv", csv.0)
}

/// 表計算ソフトで開けるCSV（BOM付きUTF-8）。
struct Csv(String);

impl Csv {
    fn new(head: &[&str]) -> Self {
        let mut csv = Self("\u{feff}".into());
        csv.row(head);
        csv
    }

    fn row(&mut self, cells: &[&str]) {
        let quoted = cells.iter().map(|c| format!("\"{}\"", c.replace('"', "\"\"")));
        self.0 += &(quoted.collect::<Vec<_>>().join(",") + "\r\n");
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MapFile {
    #[serde(default)]
    default: Option<RuleFile>,
    #[serde(default)]
    folders: BTreeMap<String, RuleFile>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RuleFile {
    Mode(String),
    Tags(Vec<String>),
}

impl RuleFile {
    fn rule(self) -> Result<Rule, String> {
        Ok(match self {
            Self::Tags(t) => Rule::Tags(t),
            Self::Mode(m) => match &*m {
                "all" => Rule::All,
                "leaf" => Rule::Leaf,
                "joined" => Rule::Joined,
                "exclude" => Rule::Exclude,
                _ => {
                    return Err(format!(
                        "「{m}」は使えません。\"all\"・\"leaf\"・\"joined\"・\"exclude\" か、[\"タグ名\"] にしてください"
                    ));
                }
            },
        })
    }
}

fn parse(text: &str) -> Result<Map, String> {
    let file: MapFile = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut map = Map {
        default: file.default.map_or(Ok(Rule::All), RuleFile::rule)?,
        folders: BTreeMap::new(),
    };
    for (folder, rule) in file.folders {
        let rule = rule.rule().map_err(|e| format!("{folder}: {e}"))?;
        map.folders.insert(folder, rule);
    }
    Ok(map)
}

fn rule_text(rule: &Rule) -> String {
    match rule {
        Rule::All => "\"all\"".into(),
        Rule::Leaf => "\"leaf\"".into(),
        Rule::Joined => "\"joined\"".into(),
        Rule::Exclude => "\"exclude\"".into(),
        Rule::Tags(t) => format!("[{}]", t.iter().map(|t| quote(t)).collect::<Vec<_>>().join(", ")),
    }
}

/// TOML の文字列にする。
fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c.is_control() => _ = write!(out, "\\u{:04X}", c as u32),
            c => out.push(c),
        }
    }
    out + "\""
}

fn write_map(plan: &Plan) -> String {
    let mut out = String::from(
        "# フォルダとタグの対応表。直してから migrate をもう一度実行すると、この表を使って計画を作り直す。
#
#   \"all\"      全階層をそれぞれタグにする（風景/海 → 風景 と 海）
#   \"leaf\"     一番下の階層だけをタグにする（風景/海 → 海）
#   \"joined\"   つないだ1つのタグにする（風景/海 → 風景_海）
#   [\"夏\", \"海\"]  タグを直接指定する。[] ならタグなし
#   \"exclude\"  移行しない
#
# 表は、そのフォルダに直接入っている画像だけに効く。\".\" は直下の画像。

# 下の表にないフォルダの決め方
default = \"all\"

[folders]
",
    );
    for f in &plan.folders {
        let under = |p: &String| f.path == *p || f.path.starts_with(&format!("{p}/"));
        for m in plan
            .mixed
            .iter()
            .filter(|m| f.tags.contains(&m.tag) && m.folders.iter().any(under))
        {
            // 名前に改行が入っていても、コメントからはみ出さないようにする
            let note = mixed_line(m).replace(char::is_control, "?");
            _ = writeln!(out, "# 注意: 混ざるタグ: {note}。分けるなら \"joined\"");
        }
        for p in &f.problems {
            _ = writeln!(out, "# 要修正: {}", p.replace(char::is_control, "?"));
        }
        let note = format!("{} 枚 → {}", f.images, tag_text(&f.tags)).replace(char::is_control, "?");
        _ = writeln!(out, "{} = {}  # {note}", quote(&f.path), rule_text(&f.rule));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 対応表を読む() {
        let map = parse("default = 'leaf'\n[folders]\n'.' = 'exclude'\n'a/b' = ['x', 'y']\n'c' = []\n").unwrap();
        assert_eq!(map.default, Rule::Leaf);
        assert_eq!(map.folders["."], Rule::Exclude);
        assert_eq!(map.folders["a/b"], Rule::Tags(vec!["x".into(), "y".into()]));
        assert_eq!(map.folders["c"], Rule::Tags(vec![]));
        assert!(parse("[folders]\n'a' = 'al'\n").unwrap_err().contains("a: 「al」"));
        assert!(parse("folder = 1\n").is_err());
    }

    #[test]
    fn 書いた対応表を読み戻せる() {
        let paths = [".", "風景/海", "a\"b\\c", "改行\nあり", "#x = 1"];
        let folder = |p: &&str| FolderPlan {
            path: (*p).into(),
            images: 1,
            rule: Rule::All,
            tags: vec!["改行\nあり".into()],
            problems: vec!["だめ\nな名前".into()],
            listed: false,
        };
        let plan = Plan {
            folders: paths.iter().map(folder).collect(),
            ..Plan::default()
        };
        let map = parse(&write_map(&plan)).unwrap();
        assert_eq!(map.folders.len(), paths.len());
        assert!(paths.iter().all(|p| map.folders[*p] == Rule::All));
    }
}
