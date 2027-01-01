# CLAUDE.md

> このファイルはプロジェクトの進行に合わせて Claude Code 自身が更新していく「生きたドキュメント」です。
> 新規プロジェクト開始時はほぼ空の状態で構いません。実装が進むにつれて、下記のルールに従って自動的に育てていってください。

---

## Claude Codeへの指示（自己更新ルール）

あなたはこのプロジェクトで作業するたびに、以下のルールに従って本ファイル（CLAUDE.md）を更新してください。

### 更新すべきタイミング
- 新しいファイル/モジュール/ディレクトリを作成したとき
- 既存のアーキテクチャや設計方針を変更したとき（例: ライブラリの乗り換え、レイヤー構成の変更）
- 「今後も同じ説明をユーザーにさせそうだ」と感じたとき
- ユーザーから明示的に「CLAUDE.mdに書いて」と言われたとき

### 更新時の振る舞い
- 該当する章（下記「## 構成」参照）に、簡潔な箇条書きで追記する。長文の説明文は書かない。
- 「Critical Paths（ファイル所在表）」は特に優先して最新化する。何かを追加/変更したら、まずここを疑う。
- 迷ったら、ユーザーに聞かずにいったん追記し、後で「CLAUDE.mdのここを追記しました」と一言報告する。
- 冗長な履歴は残さない。古い情報は書き換える（変更履歴セクション以外は追記ではなく上書き優先）。
- コード規約・設計判断の「理由」も一言添える（例: 「認証は express-session を採用（JWT不要な単一サーバー構成のため）」）。

### 書かないこと
- 実装の詳細なロジック説明（コード自体やdocstringに書くべきもの）
- 一時的なタスクの進捗（TODOリストや作業ログはここに書かない）
- 憶測・未確定の設計（決まったことだけを書く）

---

## 構成

### 1. プロジェクト概要

- 目的: 画像に書かれたタグをフォルダとして見せる仮想ファイルシステム。C#製 TagFS の作り直し。約22,000枚の重複をなくしつつ、ジャンル別フォルダの使い勝手を保つ
- 想定ユーザー: 本人のみ（配布しない）。CachyOS（KDE Plasma / Dolphin）版を完成させてから Windows 11 版
- 優先順位: ①画像を失わない ②速い ③普通のフォルダと同じ使い勝手
- 仕様の正本は `docs/指示書.md`。後から決めたことは `docs/決定事項.md` にあり、そちらを優先する。この文書は要点だけ

### 2. 技術スタック

- 言語: Rust（edition 2024、1.96以上。`xmp_toolkit` 2系の要件）
- 仮想FS: `fuser` 0.23（Linux）、`winfsp` 0.13（Windows。ビルドにも実行にも WinFsp 2.2 以降が要る。`migrate` と `similar` の実行には要らない）
- DB: `rusqlite`（bundled、WAL）
- 主要ライブラリ: `xmp_toolkit`、`blake3`、`image`、`jxl-oxide`、`moxcms`（色の変換。`image` が使うものと同じ）、`axum`、`rayon`、`notify`、`tracing`、`clap`、`serde` + `toml`（使うフェーズで追加する）
- 外部コマンド: ExifTool（`-stay_open` 常駐。直接書けない構造のときの予備）

### 3. ディレクトリ構造 / Critical Paths（最重要）

| やりたいこと | 場所 |
|---|---|
| 仕様を確認する | `docs/指示書.md` |
| 指示書の後に決めたこと（指示書より優先） | `docs/決定事項.md` |
| Dolphin・cp・mv が出す呼び出しと設計への影響 | `docs/dolphin調査.md` |
| ほかのソフトがタグを読むための仕様（書き方を変えたら直す） | `docs/タグ仕様.md` |
| 起動時の突き合わせ、タグの復元の判断 | `crates/tagfs-core/src/library.rs` |
| メモリの索引（フォルダごとの表、タグごとの名前、名前の重なりの判定） | `crates/tagfs-core/src/index.rs` |
| フォルダツリーの定義（`.conf/tree.toml` の解析、タグ名の書き換え） / 見本 | `crates/tagfs-core/src/tree.rs`、`docs/tree.toml` |
| 仮想フォルダでの操作（作成・移動・改名・削除・開く） | `crates/tagfs-core/src/ops.rs` |
| 受け取り（取り込み・コピー・上書き保存）、重複の判定、開いたファイルの読み書き | `crates/tagfs-core/src/upload.rs` |
| 元フォルダの監視（追加・変更・移動・削除の反映） | `crates/tagfs-core/src/watch.rs` |
| 裏での書き込み（待ち行列、再試行、終了時の書き切り）、初めて付いたタグのフォルダへの移動 | `crates/tagfs-core/src/queue.rs` |
| 上書き前の画像の片付け（完全に消すのはここだけ） / `clean` コマンド | `crates/tagfs-core/src/clean.rs`、`crates/rusttagfs/src/clean.rs` |
| OSのゴミ箱へ移す（Linux / Windows） | `crates/rusttagfs/src/recycle/{linux,windows}.rs` |
| DBの表と読み書き、1日1回の控え | `crates/tagfs-core/src/db.rs` |
| タグ名の規則 / 表示名の番号 / 走査と除外 | `crates/tagfs-core/src/{tags,names,scan}.rs` |
| 形式ごとの構造の解析（trait `Container`） | `crates/tagfs-meta/src/{png,jpeg,jxl}.rs` |
| XMP の項目の読み取りと書き換え、控えからの引き継ぎ | `crates/tagfs-meta/src/xmp.rs` |
| ファイルの差し替え（直接書き込みと ExifTool の選択） / 常駐 ExifTool | `crates/tagfs-meta/src/{write,exiftool}.rs` |
| テスト画像の生成（feature `testimg`） | `crates/tagfs-meta/src/testimg.rs` |
| 元フォルダのファイルを差し替えるテスト（移行・タグ・上書き。両方の OS で動く） | `crates/tagfs-core/tests/files.rs` |
| 起動時間の計測 | `crates/tagfs-core/examples/scan_bench.rs` |
| 移行（計画・実行・検証） / 画面・対応表・CSV | `crates/tagfs-core/src/migrate.rs`、`crates/rusttagfs/src/migrate.rs` |
| 似た画像の判定（pHash・画素の比較） / 展開 / 境目を測る道具 | `crates/tagfs-similar/src/{lib,decode}.rs`、`crates/tagfs-similar/examples/measure.rs` |
| 似た画像の記録と整理（1枚残す・両方残す） | `crates/tagfs-core/src/similar.rs` |
| `similar` コマンドの流れ / 確認画面のサーバー / 画面 | `crates/rusttagfs/src/similar/{mod,web}.rs`、`crates/rusttagfs/src/similar/{page.html,app.js,style.css}` |
| 似た画像の境目の決め方と実測 | `docs/似た画像の調査.md` |
| DBの置き場所（`db_dir`） / 前の版のDBの引き継ぎ、空の元フォルダの検出 | `crates/tagfs-core/src/lib.rs`、`crates/rusttagfs/src/open.rs` |
| 仮想フォルダの見え方（一覧・検索・属性） | `crates/tagfs-core/src/view.rs` |
| FUSE の呼び出しの受け口（引数とエラーの変換だけ）、カーネルへの通知 / マウントの設定 | `crates/tagfs-fuse/src/{fs,lib}.rs` |
| 開いたままの Dolphin の表示を更新させる | `crates/tagfs-fuse/src/refresh.rs` |
| inode などの番号の決め方（Windows に見せる番号は `tagfs-winfsp/src/fs.rs` の `fill`） | `crates/tagfs-core/src/view.rs`（`Node::number`） |
| 絵が変わったかの判定と、見せる更新日時（`Before`、`fresh_time`） | `crates/tagfs-core/src/library.rs` |
| WinFsp の呼び出しの受け口 / マウントの設定 / 開いたままのエクスプローラーの表示を更新させる | `crates/tagfs-winfsp/src/{fs,lib,notify}.rs` |
| 取り込みと起動の失敗を Windows の通知で知らせる | `crates/rusttagfs/src/notice.rs` |
| `unmount` とログオフの合図 / 画面なしの起動（Windows） | `crates/rusttagfs/src/{session,background}.rs` |
| 呼び出しを記録する調査用FUSE | `crates/tagfs-fuse/examples/probe.rs` |
| `mount` コマンド（Linux / Windows） / 元フォルダを開く・二重起動の防止 / 設定・ログの置き場所とパスの見せ方 | `crates/rusttagfs/src/{mount,mount_windows,open,paths}.rs` |
| OSごとに違う機能（空き容量・ブラウザ・終了の合図） | `crates/rusttagfs/src/system.rs` |
| 設定の項目 / 見本 / 書くログの選び方 | `crates/rusttagfs/src/config.rs`、`docs/config.toml`、`crates/rusttagfs/src/log.rs` |
| systemd ユーザーサービスの例 / タスクスケジューラの例 / 使い方と実測値 | `docs/rusttagfs.service`、`docs/rusttagfs-task.xml`、`README.md` |
| 実際にマウントする結合テスト（表示 / 操作 / フォルダツリーと保存先 / 取り込みと上書き / 監視と設定 / 移行 / 似た画像 / サムネイル / 終了と画面なしの起動 / 共通部分） | `crates/rusttagfs/tests/{mount,ops,tree,import,watch,migrate,similar,thumbs,session,common/mod}.rs` |
| 一覧 / タグ操作と取り込み（それぞれ Linux / Windows） / 移行 / サムネイルの速度の計測 | `tools/bench/{list.sh,list.ps1,ops.py,ops.ps1,migrate.sh,thumbs.py}` |
| Dolphin / Windows での手動確認の手順 | `docs/手動確認.md`、`docs/手動確認-windows.md` |
| CachyOS と Windows で同じ元フォルダ（NTFS）を使う手動確認の手順 | `docs/手動確認-ntfs.md` |
| 隔離したKDE環境で Dolphin を自動操作する | `tools/investigate/` |
| CI（Linux では NTFS に置いた元フォルダでも試す） | `.github/workflows/ci.yml` |
| imageviewer（別ソフト）で Delete すると落ちる原因と直し方 | `docs/imageviewer修正指示書.md` |
| Windows 版（フェーズ9）の準備と、最初の指示文 | `docs/windows版の始め方.md` |
| Windows 版の指示書（Windows ではほかの文書より優先） | `docs/指示書-windows.md` |
| エクスプローラー・IrfanView が出す呼び出し、共通部分が Windows でつまずく点 | `docs/windows調査.md` |
| 呼び出しを記録する調査用の仮想ドライブ / それを操作する台本 | `crates/tagfs-winfsp/examples/probe.rs`、`tools/investigate/windows/` |
| 実物をマウントして、エクスプローラーと IrfanView の操作を確かめる（`-Real`） | `tools/investigate/windows/{explorer,irfanview}.ps1` |
| 実物をマウントして、エクスプローラーのサムネイルと IrfanView の表示を確かめる | `tools/investigate/windows/mounted.ps1` |
| サムネイルの仕様と、Dolphin で確かめた結果（先に作る仕組みは、CachyOS だけ実装済み） | `docs/サムネイル仕様案.md` |
| サムネイルを先に作る順番と休み方 / 縮小と色の変換 / 原本と Dolphin への配布 | `crates/tagfs-core/src/thumbs.rs`、`crates/tagfs-similar/src/thumb.rs`、`crates/rusttagfs/src/thumbs/linux.rs` |
| 現行版の仕様を確認する（読むだけ） | `/home/lucifar/GitHub/TagFS/` |

### 4. 設計方針・規約

進め方
- フェーズごとにブランチを切り、完了条件を満たしたら報告して**承認を待つ**
- 仕様に迷ったら推測せず質問する。固定時間の `sleep` で同期を取らない
- コメント・コミットメッセージ・画面表示は日本語

構成
- 展開と画素の処理は `tagfs-similar` だけに置く（`tagfs-core` は画像を展開しない）
- `tagfs-core` は `fuser` / `winfsp` の型を公開APIに出さない。core・meta は Windows 向けにもコンパイルできる状態を保つ

画像を失わないための規則
- 検査や書き込みに失敗しても受け取ったデータを消さず、`.rusttagfs/failed/` へ移す
- `タグなし` での削除と `similar` で残さない画像は、OSのゴミ箱へ移す。入れられなければ `.trash/年/月/日/<UUID>_<名前>` へ移す。終わるまで `staging/` に予備のハードリンクを持つ（OS側で完全に消されても失わないため）
- 上書き保存の前の画像は `.trash/上書き前/年/月/日/` に置き、7日後のマウントで完全に消す。完全に消すのはこれだけで、DBに記録があり、上書き後の画像が無事なものに限る
- 別の画像を上書きする移動・改名は `EEXIST`。内容の一致を確認できないデータは捨てない
- 重複とみなすのは画像本体のハッシュが一致するときだけ。計算できなければ「重複なし」

受け取り（取り込み・コピー・上書き保存）
- `.rusttagfs/staging/` に受け、閉じるとき（`flush`）か改名で検査して確定する。空のファイルは確定せずに待つ
- 確定後10秒は、違う名前で見えることになった画像も、書いた名前で通じる（`cp -p` などが直後に触るため）。その名前への書き込みは別の画像として受ける
- 上書き保存はタグと、消えた XMP・PNG のテキストを引き継ぐ（寸法などは引き継がない）
- 強制終了で残った `staging/` の中身は、次の起動で `failed/` へ移す

元フォルダの監視
- 通知は「どこを見直すか」にだけ使い、何が起きたかは元フォルダと索引を比べて決める（通知の種類や順番に頼らないため）
- 移動先と移動元の通知は、同じ回に来るとは限らない。新しいファイルと大きさ・更新時刻が同じ画像は、通知がなくても、まだあるかを確かめる
- 追加・移動・削除は100枚ずつまとめて確定する（1枚ごとに確定すると、ディスクへの同期で遅くなるため）
- 見つからない画像の記録は2秒待ってから消す（消して作り直す保存でタグを失わないため）。1枚も残らないときは消さない
- 外部で編集された画像への書き戻しは、最後の変更から2秒待つ（`Queue::hold`）
- 前から印のない画像に外部でタグが付いたら、ファイルに従う（「編集で消えた」のではないため）

見え方と操作
- `タグあり/<タグ>/` と `タグなし/` を平らに見せる。その横に `.conf/tree.toml` のフォルダを並べる
- 名前は「フォルダ×画像」ごとに持ち、重なりもフォルダごとに調べる。同名は `name (2).jpg` とし、DBに保存する。DBと XMP（`rusttagfs:Names`）に持つのは、実ファイル名と違うタグでの名前だけ
- タグのあるフォルダでの改名はそのタグでの名前、`タグなし` での改名は実ファイル名を変える（お気に入りなどの並び順を、実ファイルを変えずに変えるため）
- ツリーの場所は `Index::plain` で元のタグのフォルダに直してから扱う。表示の更新は `Teller` が、同じものが見える全部の場所へ広げる
- 複数のタグのフォルダ（Union）は見せるだけ。削除は成功を返して何もしない（外への移動の最後の削除と見分けられないため）
- 直下と、まとめるだけのフォルダは 0555 に見せる（Dolphin はフォルダを消す前に中の画像を消すため）
- Windows では、表示名も大文字小文字を区別しない（比較は `names::fold` を通す。DBでは、OSによらない `caseless` 列で探す）
- タグ名は NFC・UTF-16で64文字まで・大文字小文字を区別しない。規則外のタグは見せず、消しもしない
- 新しい画像は `<元フォルダ>/<初めて付いたタグ>/` に置く。直下のタグなしの画像も、初めてタグが付いたら移す。それ以外は動かさない。`exclude` のタグは数えない
- 移動は「付けて外す」を1回の書き込みで行う。`タグなし` への移動は元のタグだけ、コピーは全タグを外す

版の番号
- ルートの `Cargo.toml` の1か所だけで決め、Git のタグ `v<番号>` を付ける。不具合の修正は3つ目、機能の追加は2つ目、DBの形の変更は1つ目を上げる（2台の PC で版をそろえる必要が、番号で分かるように）

タグ操作と書き込み
- タグ操作はDBと索引だけを更新して応答し、ファイルへは別スレッドで書く。`pending_writes` にある画像は**DBのタグを正とする**
- 書き込み待ちの画像を開く・ゴミ箱へ移すときは、その画像だけ先に書き終える。終了時は書き終えてからアンマウントする

DBの置き場所
- DB一式は `<元フォルダ>/.rusttagfs/db/` に置く（フォルダごと写して引き継ぐため）。設定とログはPCごとの場所
- DBは Windows と CachyOS で共用する。SQLite に自作の関数を足さない（もう一方で書けなくなるため）。中身を OS で変えない
- 元フォルダの中の別の元フォルダは断る（画像が二重に見えるため）

速度
- `getattr` / `lookup` / `readdir` はメモリの索引だけで答える。ロック中にファイルやDBを触らない
- inode は「フォルダ × 画像」ごとに別番号（同じだと rename をカーネルが無視する）。Windows では画像ごとに同じ番号（エクスプローラーが番号でサムネイルを見分けるため、どのフォルダでも使い回せる）
- 絵が変わったら、見せる更新日時を必ず変える（同じだと、OS が古いサムネイルを使い続ける）。タグだけの変更では変えない
- Windows では開くだけならファイルに触らず、最初に読むときに開く（エクスプローラーが何百回も開くため）。書き込み待ちの画像だけは、大きさを合わせるため先に開く。ほかの画像は、読む前から書き換えを止めておく（`mark_open`）
- 変更がなければ、2回目以降の起動で画像の中身を読まない

サムネイル（CachyOS）
- 原本を `.rusttagfs/thumbs/` に1枚持ち、見える場所ごとに `~/.cache/thumbnails/` へ配る（Dolphin は場所ごとに持つため）。作れなくても、Dolphin が作るだけ
- 索引を変えると `Feed` に知らせが入る。配るだけなら休まず、展開が要るものは操作から2秒待つ
- `Thumb::Size` は書かない（タグを書くとファイルの大きさが変わり、使われなくなるため）。消すのは `Software=RustTagFS` のものだけ
- 配ったものの一覧は PC ごとの記録に置く（DB は Windows と共用のため）

タグの保存
- XMP の `dc:subject` と `rusttagfs:{Managed,ImageDate,Names}` だけを書き換える。画像本体とほかのメタデータは1バイトも変えない。IPTC は書かない
- 一時ファイル → fsync → rename。DBにも同じタグとXMPの控えを持ち、編集で消えたら書き戻す
- ロックは「受け取り（io → importing）→ 画像ごと（queue）→ DB → 索引」の順に取る（逆に取ると互いに待ち続ける）。索引はDBのロックを持って変える
- `clean` コマンドはDBに書かない（マウント中のプロセスの書き込みを失敗させないため）。記録は次のマウントで消す
- 開いている画像は書き換えない（読んでいる途中で中身が入れ替わるため）。閉じられてから書く
- 自分の書き込みは、サイズと更新時刻が索引と一致するかで見分ける。この2つは、差し替える前の一時ファイルで調べる（後で調べると、直後の外部での保存を見落とす）

移行と似た画像
- `migrate` は現在のフォルダを読むだけ。既定は計画の表示のみで、`--apply` で実行し、最後に全画像を検証する
- 対応表を作った回の `--apply` は断る（対応表を見ないまま実行しないため）。対応表の指定は、そのフォルダに直接入っている画像だけに効く
- 途中の印（`.rusttagfs/migrating`、中身は計画の指紋）がある間はマウントせず、計画が変わっていたら再開しない（違う計画の画像が混ざるため）
- 読めない画像は `.rusttagfs/unreadable/` へそのまま写す。検証は計画に頼らず、両方のファイルを読み直して比べる
- `similar` は pHash → 区画ごとの差（16画素）と色の偏り（8画素、符号付き）の最大値で判定する。差だけでは、JPEG の劣化と淡い差分を分けられないため。自動では1枚も整理しない
- `similar` はマウント中は動かさない（DBと索引を2つのプロセスで持たないため）
- 1枚を残す操作は、比べた後で両方とも変わっていないこと、残す側のファイルにタグが書けたことを確かめてからゴミ箱へ移す
- 判定の記録は画像の番号で持ち、中身が変わると消える。「全部残す」は画像本体のハッシュで覚える（改名やタグの変更で消えないため）
- 確認画面は 127.0.0.1 だけで待ち受け、URLのトークンと Host の両方を確かめる

### 5. よく使うコマンド

```bash
cargo run --release -p rusttagfs -- mount <元フォルダ> <マウント先>
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features
cargo test --workspace --all-features   # exiftool・cjxl・convert が必要
cargo run --release --example scan_bench -- <空のフォルダ> [枚数]
cargo build --release -p rusttagfs && cargo build --release -p tagfs-core --example scan_bench && tools/bench/ops.py <存在しないフォルダ>
cargo run --release -p rusttagfs -- similar --scan-only <元フォルダ>
cargo run --release -p rusttagfs -- clean <元フォルダ>   # --apply で消す
cargo run --release -p tagfs-similar --features testimg --example similar_bench -- <空のフォルダ> [枚数]
cargo build --examples && tools/investigate/dolphin.sh <作業フォルダ> <シナリオ>
cargo build && RUSTTAGFS=1 tools/investigate/dolphin.sh <作業フォルダ> <シナリオ>   # 実物で確かめる
```

### 6. 既知の制約・注意点

- タグを持つツリーのフォルダの下のフォルダは、Dolphin で完全削除すると中の画像のタグが外れる（親を読み取り専用にできないため）
- Linux で Windows 向けのコードを調べるには、作業用の写しで `winfsp` の機能を `system` から `docsrs` に変え、`RUSTC_BOOTSTRAP=1` と、空のファイルを作るだけの `cl`・`lib` を使って `cargo clippy --target x86_64-pc-windows-msvc` を実行する（型検査だけ。テストは動かない）
- **本物の画像フォルダをマウントしない**。テスト画像はその場で生成し、著作物をリポジトリに入れない
- fuser の `Subtype` は指定しない（種別が `fuse.*` だと Dolphin がサムネイルを出さない）
- `readdirplus` は `.` と `..` を必ず返す（ないと空のフォルダに貼り付けられない）
- `inval_entry` は FUSE の応答中に送らない（カーネルがフォルダをロックしているため固まる）。別スレッドから送るので、移動の直後は一瞬だけ古い名前が残る
- 移動した直後のカーネルは、移動前のフォルダの inode のまま問い合わせてくる
- XMP のある JPEG から可逆変換した JXL は、タグを変えると元の JPEG に戻せなくなる（`jbrd` が元の XMP の長さを持つため。ExifTool でも同じ。表示される画像は変わらない）
- 書き込み待ち・受け取り中の画像は、属性をカーネルに覚えさせない（TTL 0）。後から大きさを捨てる通知では、問い合わせと入れ違って古い大きさで読まれる
- JXL の生のコードストリームには長さがなく、途中で切れていても検査では分からない
- `Notifier` だけでは開いたままの Dolphin は更新されないので、フォルダの日時をマウント越しに変える。アンマウントの前に止める（触っている最中だと失敗するため）
- 外部での変更は、反映されるまでの約0.2秒、古い大きさのまま読まれる
- 新しい Ubuntu の `head` などは、閉じるときのエラーを終了コードに出さない。テストで当てにしない
- `.part` からの改名は、ファイルを開いたまま来る。`flush` は何度も来る。`release` は `cp` の終了を待たせない
- `xmp_toolkit` は途中で切れたXMLを空のXMPとして受け入れる。`xmp::parse` で先に検査している
- 画像とタグの番号は inode に使うので使い回さない（DBは `AUTOINCREMENT`）
- SQLite は Linux では約500バイトを超えるパスを開けない。元フォルダのパスが長すぎれば、始める前に断る
- Windows では、マウント中は元フォルダの改名・移動ができない（中のDBを開いているため）
- 元フォルダの画像が0枚になったら、ドライブ未接続とみなして起動しない（DBの記録を守るため）。読めない場所があるときも記録を消さない
- Windows で画像を差し替えるときは `tagfs_meta::replace` を使う。`tempfile` の `persist` は、誰かが開いているだけで失敗する。読み取り専用の画像は `fs::rename` でも差し替えられない
- Windows で操作を断るときは、必ずアクセス拒否を返す。ほかのエラーで `タグあり` の削除を断ると、エクスプローラーが中のタグフォルダを1つずつ消す
- Windows で画像やタグを消すのは、`cleanup` に Delete の印があるときだけ（移動や改名でも、削除の権限で開かれるため）
- Windows では、日時の変更と fsync に書き込み用のハンドルがいる。読み取り専用で開くと拒否される
- Windows の内部のパスは、正規化した `\\?\` 付きのまま使う（260文字を超えるパスのため）。画面とログに出すときだけ `paths::plain` で外す
- `.ps1` は BOM 付き UTF-8 で保存する（Windows PowerShell 5.1 が日本語を読み違えるため）。変数名は大文字小文字を区別しない
- Windows でファイルを改名・削除するときは `tagfs_meta::{rename,patiently}` を通す。作ったばかりのファイルは、カーネルがつかんでいて1秒ほど差し替えられないことがある
- 続けて作ったファイルなどは、更新時刻が重なることがある（とくに Windows）。移動の判定（`pair_moves`）は、候補が複数ならファイル名でも見分ける
- Windows では閉じるとき（`cleanup`）にエラーを返せない。取り込みの失敗は `Listener::failed` から通知とログで知らせる
- Windows では `ReplaceFileW` で入れ替えるソフトの保存は失敗する（元の画像は変わらない）
- ExifTool は、終わるように頼んでから止める。13.59 以前は入力を閉じても終わらず、別のプログラム経由（Chocolatey など）だと、止めても本物が残る
- Windows の仮想ドライブでは、開いたもののドライブ文字付きのパス（`canonicalize` など）は求められない（エラー1005。管理者の権限でマウントしないと Windows に登録されないため）
- Windows PowerShell 5.1 で出力を1行ずつ読むときは、UTF-8 を指定する。既定では行末の「）」が改行を巻き込み、読み取りが終わらない
- Windows のログオフとシャットダウンは、隠しウィンドウで受け取る（user32 を読み込んだプロセスには、コンソールの合図が届かないため）
- 画面なしの起動では、見えないコンソールを持たせる（まったくないと、ExifTool を起動するたびに画面が出る）
- Windows は「ドライブが付いた・外れた」の知らせを1つずつ配るので、マウントを繰り返すテストの後は、数時間たまって遅れて届くことがある。届くと、同じ文字を開いているエクスプローラーの窓が閉じる（サインアウトし直せば消える見込み）。結合テストの後の手動確認では疑うこと
- Windows のごみ箱は `\\?\` 付きのパスを受け付けず、入らないものを黙って完全に消すことがある。`PreDeleteItem` で止め、`PostDeleteItem` で移した先を確かめる
- テストや計測で、利用者のゴミ箱と `~/.cache/thumbnails` を使わない。Linux は `XDG_DATA_HOME` と `XDG_CACHE_HOME`、Windows は `RUSTTAGFS_NO_RECYCLE` で分ける（`common::isolate`）
- Dolphin は、表示の大きさに合うフォルダのサムネイルしか使わない（倍率1の初期値なら `normal`、1.45なら `large`）
- Dolphin は、画面の外の PNG の先頭を読む（APNG と見分けるため）。サムネイルがあっても防げない
- 現行版の不具合（指示書13章）を引き継がない

### 7. 変更履歴（任意）

---

**運用メモ（ユーザー向け）**
- ある程度育ってきたら、章ごとに `docs/` 配下へ分割してこのファイルからリンクする構成に移行することを検討してください（tududiのCLAUDE.mdのような形）。
- 定期的に「CLAUDE.mdを見直して、実態と合っていない箇所を修正して」とClaude Codeに依頼すると、陳腐化を防げます。
