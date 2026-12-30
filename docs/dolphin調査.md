# Dolphin・cp・mv の呼び出し調査（フェーズ0）

調査日 2026-12-30。Dolphin 26.12.0 / KIO 6.33.0 / fuse3 3.18.3 / fuser 0.23.0 / FUSE ABI 7.47。

メモリ上のファイルだけを扱う調査用FUSE（`crates/tagfs-fuse/examples/probe.rs`）を、専用の HOME・D-Bus・仮想画面の中で動かした。
画像は生成したものだけを使った。再現方法は末尾に書く。

**未実施**: IrfanView（フェーズ9で Windows 上で行う）、マウスのドラッグ（切り取り→貼り付けで代用）、実際のデスクトップでの目視。

## 1. 設計で直すべき点

| # | 分かったこと | 指示書との関係 | 提案 |
|---|---|---|---|
| 1 | マウント種別が `fuse.rusttagfs` だと Dolphin は「遅い場所」とみなし、サムネイルを出さない。`fuse` なら PNG・JPEG・JXL とも出る | 記載なし | fuser の `Subtype` を**指定しない**。識別は `FSName` で行う |
| 2 | `Notifier` だけでは、開いたままの Dolphin は**更新されない**。マウント越しにフォルダの日時を更新するか、D-Bus の `org.kde.KDirNotify.FilesAdded` を送ると更新される | 8章 | `Notifier` でカーネルのキャッシュを消した後、別スレッドからフォルダの日時をマウント越しに更新する（D-Bus が不要で、inotify を使うほかのソフトにも効く見込み） |
| 3 | `.part` から本来の名前への `rename` は、**ファイルを開いたまま**来る。`flush` と `release` はその後 | 5章「確定は `release` で1回だけ」「改名された時点で確定」 | 改名の時点で検査と確定を行い、失敗は `rename` のエラーで返す。後から来る `flush`・`release` では何もしない |
| 4 | Dolphin が `.part` を使うのは、確認画面で「上書き」を選んだときだけ。新規のコピーは最初から本来の名前で書く | 5章 | 両方の経路をテストする |
| 5 | `cp` は `release` を待たずに終わる（`release` の呼び出し元は pid 0） | 5章 | `release` ではエラーを返せない。検査だけでなく、失敗しうる処理はできるだけ `flush` で済ませる。`release` 中の失敗は `failed/` への移動とログで知らせる |
| 6 | 1回の `open` に `flush` が何度も来る。Dolphin で「コピー」を押すだけで、dbus-daemon や xdg-document-portal からも来る（計5回）。`cp` の1回目の `flush` より後に日時の設定が来ることもある | 5章 | 書き込みがなければ `flush` は何もしない。`ImageDate` は `release` の時点の日時で決める |
| 7 | `touch` は書き込み用に開いて `flush` し、何も書かずに閉じる | 4章の上書き保存 | 実際に `write` か大きさの変更が来るまで、上書き保存とみなさない |
| 8 | 既存ファイルへの `cp` は、切り詰めずに開き、`setattr size=0` の後に書く | 4章の上書き保存 | 最初の `write` か `setattr size` で staging に切り替え、元の画像には直接書かない |
| 9 | `readdirplus` が `.` と `..` を返さないと、空のタグフォルダに**貼り付けられない** | 6.2 | 必ず返す |
| 10 | 書き込み1回ごとに `getxattr security.capability` が来る。`ENOSYS` を返すと以後は来なくなる（570回 → 0回） | 6章 | xattr は `ENOSYS` を返す。Dolphin の評価・コメントは仮想フォルダでは使えなくなる |
| 11 | KIO が外部から取り込むときは 8KB ずつ書く（4MBで508回） | 6章 | `write` の処理を軽くする。ロックを持ったまま書かない |
| 12 | `copy_file_range` は `cp`・Dolphin とも、仮想フォルダ内のコピーで1回、全体の長さで来る | 5章 | 想定どおり。`ENOSYS` なら読み書きに切り替わることも確認した |
| 13 | `rename` には `RENAME_NOREPLACE` が付くことが多い。同名があるときや「上書き」を選んだときは付かない | 4章 | 両方に対応する。上書きの拒否は指示書どおり `EEXIST` |
| 14 | コピー・移動の確定後にも `chmod` や `stat` が来る | 5章 | 想定どおり。確定後も inode と名前を有効に保つ |

## 2. 承認を求めた点（結論は `決定事項.md`）

### ゴミ箱（Delete キー）

KIO はまずマウント先の直下に `.Trash-1000` を作ろうとする。指示書3章どおり拒否すると、
「このアイテムの場所ではごみ箱を使用できません。代わりに完全に削除しますか？」が毎回出る。
承諾すると `unlink` が来て、タグだけが外れる。拒否しなければ、画像は `.Trash-1000/files/` へ `rename` される。

- 案A（推奨）: 指示書どおり拒否する。画面は出るが、動作は単純で安全。Shift+Delete なら `unlink` が直接来る
- 案B: 仮想の `.Trash-1000` を用意し、そこへの移動を「タグを外す」とみなす。画面は出ないが、
  ゴミ箱の一覧・復元・空にする操作もまねる必要がある

### タグフォルダの削除

Dolphin は、中身があっても最初に `rmdir` を送る。`ENOTEMPTY` なら中身を1枚ずつ `unlink` してから、もう一度 `rmdir` する。
`rm -rf` は最初から1枚ずつ `unlink` する。

- 案A（推奨）: 中身があっても `rmdir` を成功させ、全画像からタグを外す処理を裏で行う（6.4 の一括処理）。5千枚でも1回で済む。
  ただし、シェルの `rmdir` でも中身のあるタグが消える（画像は残る）
- 案B: `ENOTEMPTY` を返す。通常のフォルダと同じだが、枚数分の同期書き込みになる

### 外から同じ名前で「上書き」したとき

表示名は全体で一意なので、確認画面が出るのは、仮想フォルダ内なら「同じ画像」、外からなら主に「別の画像」のときである。
外からの上書きは IrfanView の上書き保存と区別できないため、4章の「上書き保存」（全タグを引き継ぎ、前の画像は `.trash/` へ）として扱う。
新しい内容が**別の既存画像と一致する**場合の扱いは指示書にない。

- 提案: 上書き保存では重複をまとめず、そのまま差し替える。編集中の画像が別の画像に統合されて消えるのを避けるため

## 3. 操作ごとの呼び出し

`access`・`getattr`・一覧の読み直しは省いた。

| 操作 | 順番 |
|---|---|
| `cp` 仮想内 | `lookup`(なし) → `open`(元) → `create EXCL` → `copy_file_range` → `flush` → `release` |
| `cp` 外から | `lookup`(なし) → `create EXCL` → `write`×n（256KB単位） → `flush` → `release` |
| `cp -p`・外からの `mv` | `create` mode=600 → `write`×n → `setattr` 日時 → `setattr` mode → `flush` → `release` |
| `cp` 既存へ | `open WRONLY` → `setattr size=0` → `write`×n → `flush` → `release` |
| `mv` 仮想内 | `lookup` → `rename NOREPLACE`（同名があれば flags=0） |
| `touch` | `open WRONLY` → `flush` → `setattr` 日時 → `flush` → `release` |
| `rm -rf` フォルダ | `readdirplus` → `unlink`×n → `rmdir` |
| Dolphin コピー（仮想内） | `statfs` → `open`(元) → `create EXCL` → `copy_file_range` → `flush` → `setattr` 日時 → `flush` → `release` |
| Dolphin コピー（外から） | `statfs` → `create EXCL` → `write`×n（8KB単位） → （`flush`） → `setattr` 日時 → `flush` → `release` |
| Dolphin 移動（仮想内） | `statfs` → `lookup`(なし) → `rename NOREPLACE` |
| Dolphin 移動（外から） | コピーと同じ → `release` の後に `setattr` mode |
| Dolphin 上書きコピー | `create 名前.part` → 書き込み → `flush` → `setattr` 日時 → `rename .part → 名前` flags=0 → `flush` → `release` |
| Dolphin 上書き移動 | `rename` flags=0 → `setattr` mode |
| Dolphin 改名（F2） | `lookup`(なし) → `rename NOREPLACE`。フォルダも同じ |
| Dolphin 完全削除 | `unlink`。フォルダは `rmdir` → （`ENOTEMPTY`なら）`unlink`×n → `rmdir` |
| Dolphin ゴミ箱（拒否） | `mkdir /.Trash-1000` → `EPERM` → 確認画面 → `unlink` |
| Dolphin ゴミ箱（許可） | `mkdir /.Trash-1000{,/info,/files}` → `info/*.trashinfo` を作成 → `rename` → 一覧の読み直しが多数 |

## 4. JXL のサムネイル

`kimageformats` 6.33.0 と `libjxl` 0.13.0 がある環境で、JXL のサムネイルが出た。どちらもこのPCには導入済みで、追加の作業はいらない。
ただし1章の1のとおり、マウント種別を `fuse` にする必要がある。

## 5. 再現方法

```bash
cargo build --examples
# <作業フォルダ> に seed/（a.png b.jpg c.jxl）、out/（new.png new.jpg new2.jpg）、mnt/、logs/ を用意する
tools/investigate/cli.sh <作業フォルダ> cli              # cp / mv / rm / touch
tools/investigate/dolphin.sh <作業フォルダ> copy strict  # Dolphin。結果は <作業フォルダ>/x/copy,strict/
```

kwin_wayland、Xwayland、spectacle、python-xlib が必要。シナリオの一覧は `dolphin.sh` の `case` を見る。
