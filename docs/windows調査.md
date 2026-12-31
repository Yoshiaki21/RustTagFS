# エクスプローラー・IrfanView の呼び出し調査（フェーズ9）

調査日 2026-12-31。Windows 11 Pro（ビルド 26300）/ WinFsp 2.2.26323 / winfsp クレート 0.13.3 / IrfanView 4.76 64bit（日本語）。

メモリ上のファイルだけを扱う調査用ドライブ（`crates/tagfs-winfsp/examples/probe.rs`）をドライブ文字でマウントした。
画像は生成したものだけを使った。IrfanView は利用者の設定の写しで動かした。再現方法は末尾に書く。

**確かめていないこと**

- マウスのドラッグとキー操作。エクスプローラーと同じシェルの処理（`IFileOperation`）を呼んで代用した。
  削除だけは、本物の explorer.exe のウィンドウからも行い、同じ呼び出しが来ることを確かめた
- ごみ箱が使えるマウント方法（管理者の権限がいる。2章）
- 大きなファイル（使った画像は8〜35KB）、多数の同時コピー、`cmd` の `rd /s` や robocopy
- 仮想ドライブの外で起きた変更（タグの付け外しで別のフォルダの中身が変わる場合など）を、開いたままの一覧に反映させる方法

## 1. 設計で直すべき点

| # | 分かったこと | 指示書・CachyOS版との関係 | 提案 |
|---|---|---|---|
| 1 | Delete キー相当の操作でも**ごみ箱は使われず**、「このファイルを完全に削除しますか?」が毎回出る。TEMPORARY 属性の有無で変わらない。`$RECYCLE.BIN` への改名も来ない | 指示書12章（TEMPORARY 属性で確認を出さない、`$R`・`$I` への改名を削除とみなす）が、この方法のマウントでは**成り立たない** | 2章。確認画面はそのまま出す |
| 2 | 閉じる処理（`cleanup`）は、**エラーを返せない**。シェルのコピーも IrfanView の保存も `flush` を呼ばない | 指示書5章「検査は `flush` の中で行い、エラーを返す」ができない | 検査と確定は `cleanup` で行う。失敗したら `failed/` へ移し、ログと通知で知らせる |
| 3 | 移動・改名は、削除の権限（DELETE）付きで開いて `rename` し、削除の印を付けずに閉じる | 指示書13章の1。現行版の不具合の条件が、実際に毎回起きている | 画像を消すのは、`cleanup` に Delete の印があるときだけにする |
| 4 | ファイルの削除は、`DELETE_ON_CLOSE` 付きで開いて閉じるだけで、`set_delete` は**来ない**（シェルの場合）。.NET の削除では `set_delete` が来る | — | 両方とも `cleanup` の Delete の印で判断する。拒否する削除は、開くときと `set_delete` の両方で断る |
| 5 | フォルダの削除は、最初にフォルダ自体へ `set_delete` が来る。`STATUS_DIRECTORY_NOT_EMPTY` を返すと、中身を1枚ずつ消してからもう一度来る。受け付けると、それだけで終わる | CachyOS版は、中身があっても `rmdir` を受け付ける | 同じにする。`remove_folder` を1回呼べばよい |
| 6 | IrfanView の保存画面は、書き込めるかを試すために、**拡張子のない名前**（`a.png` なら `a`）の空のファイルを `CREATE` + `DELETE_ON_CLOSE` で作って、すぐ消す。拒否すると別の「はい/いいえ」の画面になり、上書き保存できない | 指示書5章「対象外の拡張子は拒否する」とぶつかる | `DELETE_ON_CLOSE` 付きの新規作成は、名前によらず受け入れる。閉じたら捨て、取り込まない |
| 7 | IrfanView の上書きは一時ファイルを使わない。`OVERWRITE_IF` で開いて切り詰め、直接書く | 指示書4章の上書き保存 | `overwrite` で staging に切り替え、元の画像には直接書かない。CachyOS版の `setattr size=0` と同じ扱い |
| 8 | 上書き保存すると、PNG と JXL の XMP と PNG のテキストは**すべて消える**。JPEG は XMP が残る | 指示書4章の引き継ぎが必要なことを確認できた | 今の実装のまま使える |
| 9 | `rename`・`cleanup`・`set_delete` に渡される元の名前は**大文字**になっている（`B.JPG`）。新しい名前は元の表記のまま | — | 元の画像は、名前ではなく、開いたときに覚えた番号で特定する |
| 10 | Windows は名前の大文字小文字を区別しない | 表示名の番号は、CachyOS版では大文字小文字を区別して決めている（`a.png` と `A.png` が両方見える） | Windows では区別せずに番号を付け、検索も区別しない |
| 11 | シェルのコピーは、書く前に `set_file_size` で全体の大きさにする。中身は0で埋まった状態になる | — | 大きさが変わっただけでは確定しない。`cleanup` まで待つ |
| 12 | コピーの更新日時は、書いた後、閉じる前に `set_basic_info` で来る。移動では作成日時も来る | `ImageDate` を最後の日時で決める | 今の実装のまま使える |
| 13 | 仮想フォルダ内のコピーも、読んで書くだけで来る（`copy_file_range` にあたる呼び出しがない） | 指示書5章の判定の1が使えない | 判定の2と3を使う。呼び出し元のプロセス番号は、開く・作る・改名のときだけ分かるので、開いたときに覚えておく |
| 14 | 同じ名前がある場所への移動は、`rename replace=false` → 名前の衝突 → 両方を読む → 確認画面 → `rename replace=true` の順 | 指示書4章「同じ画像なら成功、別の画像なら拒否」 | 同じ画像なら、1回目の `replace=false` で成功を返す。確認画面が出ない。別の画像なら、`replace=true` でも拒否する |
| 15 | 上書きコピーは、`CREATE` が6回失敗してから確認画面になり、`OVERWRITE_IF` で書く | 上書き保存と区別できない | CachyOS版と同じく、上書き保存として扱う |
| 16 | コピーの前に、コピー先のフォルダ自体の `CREATE` が来る（`タグあり\海` など）。衝突を返せば先へ進む | — | あるフォルダの作成には、必ず `STATUS_OBJECT_NAME_COLLISION` を返す |
| 17 | ウィンドウを1つ開いて数回操作する間に、explorer.exe が約480回開いた。サムネイルを作るときは、画像の中身を読む | 指示書6.2 | 開くだけの処理ではファイルに触らない。最初の読み書きで初めて開く |
| 18 | 調査中に、**無関係の Windows Installer が、調査用ドライブの直下に一時フォルダ `MSI90460.tmp` を作った**。空き容量を 512GB と答えていたためと思われる | 指示書3章「ルート直下への作成は拒否する」 | 拒否する。空き容量は、元フォルダのあるドライブの実際の値を答える |
| 19 | Dropbox と OneDrive が、マウントした直後にドライブの直下を開いた | — | 害はない。ログに出さない |

### 作りながら分かったこと（段階5）

| 分かったこと | 対応 |
|---|---|
| 作ったばかりのファイルの改名や削除が、まれに「アクセス拒否」になる。少し待つと成功する。ほかのソフト（ウイルス対策など）が一瞬つかんでいるためと思われるが、相手は特定していない | 1秒まで、少しずつやり直す（`tagfs_meta::patiently`） |
| 画像の上書きを `ReplaceFileW` で行うと「置換されるファイルを削除できません」で失敗する。元の画像は変わらない | 既知の制約とする。IrfanView は使わない |
| 開いたままのウィンドウは、`FspFileSystemNotify` を送ると、外部での追加・削除と、ほかのフォルダでの操作の波及が現れる | 指示書-windows.md 8章 |
| エクスプローラーでの「移動」は、取り込みに失敗しても元のファイルを消す | 中身は `failed\` に残り、Windows の通知が出る。両方とも確認した |
| 通知のウィンドウは使い回され、出ていない間は隠されている。UI Automation のルートの子には現れない | 台本では `FindWindowEx` で探す |

IrfanView で縮小して上書き保存した結果（PNG・JPEG・JXL、「保存」と「名前を付けて保存」の両方）は、
どれもタグとプロンプト（`dc:description`）が残り、前の画像が `.trash\` にあった。
別名で保存すると新しい画像になり、宛先のタグだけが付く。PNG と JXL では、IrfanView がプロンプトを書かないので残らない。

## 2. ごみ箱

普通の権限でドライブ文字にマウントすると、シェルはごみ箱を使えないと判断し、確認画面の後で完全に削除する。
本物の explorer.exe でも、IrfanView の Del キーにあたる操作でも同じだった。

- `タグあり\<タグ>` の中なら、承諾してもタグが外れるだけ
- `タグなし` なら、画像は `.trash\` へ移る（指示書4章）。画面には「完全に削除」と出るが、実際には残る

WinFsp には、Windows のマウントマネージャーに登録する方法がある（`\\.\R:` の形で指定する。普通は管理者の権限がいる）。
登録すればごみ箱が使え、現行版（Dokan）と同じ `$R`・`$I` の改名が来る**見込みだが、確かめていない**。
その場合は、ごみ箱の一覧・復元・空にする操作への対応も必要になる。

## 3. 操作ごとの呼び出し

調べるだけの `open`、一覧、`close` は省いた。

### エクスプローラー

| 操作 | 順番 |
|---|---|
| 外からコピー | フォルダの `create`（衝突） → `create` CREATE → `set_file_size` 全体 → `write`×n → `set_basic_info` 更新日時 → `cleanup` |
| 外から移動 | コピーと同じ。`cleanup` の前に `set_basic_info` 作成日時 |
| 外から上書きコピー | `create`×6（衝突） → 確認画面 → `open` OVERWRITE_IF → `overwrite` → `set_file_size` → `write`×n → `set_basic_info` → `cleanup` |
| 仮想内でコピー | 元を `read` → 以下、外からコピーと同じ |
| 仮想内で移動（`タグなし` との間も同じ） | 元を DELETE 権限で `open` → `rename` replace=false → `cleanup`（印なし） |
| 仮想内で、同じ名前のある場所へ移動 | `rename` replace=false（衝突）×2 → 確認画面 → `rename` replace=true |
| 外へコピー | `read` |
| 外へ移動 | `read` → `open` DELETE_ON_CLOSE → `cleanup` Delete |
| 改名（ファイル、フォルダ、拡張子の変更） | DELETE 権限で `open` → `rename` replace=false |
| フォルダの作成 | `create` CREATE（フォルダ） |
| 削除（Delete、Shift+Delete とも） | 確認画面 → `open` DELETE_ON_CLOSE → `cleanup` Delete |
| フォルダの削除 | 確認画面 → `set_delete`（拒否すると、中身を1枚ずつ削除 → もう一度 `set_delete`） → `cleanup` Delete |

### IrfanView

| 操作 | 順番 |
|---|---|
| 開く | 先頭 4KB を `read` → 閉じる → 全体を `read` → 閉じる。表示中は開いたままにしない |
| 上書き保存（Ctrl+S） | 保存画面 → 拡張子なしの空ファイルを作って消す → 「ファイルを置き換える」 → `open` OVERWRITE_IF → `overwrite` → `write`×n → `cleanup` |
| 別名で保存 | 保存画面 → その名前の空ファイルを作って消す → `create` OVERWRITE_IF → `write`×n → `cleanup` |
| 名前を付けて、元と同じ名前に保存 | 「ファイルを置き換える」 → 上書き保存と同じ（空ファイルの試し書きはない） |
| 改名（F2） | エクスプローラーと同じ |
| コピー（F8） | 1回の `create` OVERWRITE_IF。ほかはエクスプローラーと同じ |
| 移動（F7） | エクスプローラーと同じ。その後、次の画像を開く |
| 削除（Del） | `set_basic_info` 属性 0x20 → エクスプローラーと同じ。その後、次の画像を開く |

JPEG は、上書きする直前に元の画像を読み直す（EXIF や XMP を写すため）。

### 保存した後のメタデータ

640×416 を 320×208 に縮めて保存した結果。上書きも別名も同じ。

| 形式 | `dc:subject` | ほかの XMP | PNG のテキスト |
|---|---|---|---|
| PNG | 消える | 消える | 消える |
| JPEG（「元のXMPデータ維持」が有効） | 残る | 残る | — |
| JXL | 消える | 消える | — |

## 4. 共通部分が Windows でつまずく点

調査した時点（`f7db7f5`）の結果。段階1で直した。

**今の共通部分は、Windows ではタグを1枚も書けない。** `Writer::write` を PNG・JPEG・JXL の生成画像で呼ぶと、
3形式とも「アクセスが拒否されました」で失敗した（元の画像は変わらない）。`run` が元の画像を開いたまま
`tempfile` の `persist` で置き換えているためである。PNG のテキストを引き継ぐ `carry_texts` も同じ理由で失敗した。

原因になる呼び出しは、小さなプログラムで1つずつ確かめた。

| 呼び出し | 結果 | 当てはまる場所 |
|---|---|---|
| 読み取り専用で開いて `set_modified` | 拒否される | `tagfs-core/src/migrate.rs` の `finish`。移行が1枚目で失敗する |
| 読み取り専用で開いて `sync_all` | 拒否される | 同じ `finish` と `begin`、`tagfs-meta/src/write.rs` の `carry_texts` |
| `tempfile` の `persist` で、**誰か（自分も含む）が開いている**ファイルを置き換える | 拒否される（削除を共有して開いていても） | `tagfs-meta/src/write.rs` の `run` と `carry_texts` |
| `std::fs::rename` で、削除を共有して開いているファイルを置き換える | 成功する | 上の代わりに使える |
| 読み取り専用属性のファイルを置き換える | どちらの方法でも拒否される | タグの書き込み、移行 |
| `canonicalize` | `\\?\C:\…` の形になる。ExifTool はこの形でも読めた | 画面表示、CSV、DB の場所のハッシュ |

`cargo test -p tagfs-core -p tagfs-meta -p tagfs-similar --all-features` は Windows で全部合格するが、
上の処理を通るテスト（`crates/tagfs-meta/tests/`、`crates/rusttagfs/tests/`）は Linux でだけ動くため、見つかっていなかった。

## 5. 再現方法

```powershell
cargo build -p tagfs-winfsp --examples
tools\investigate\windows\seed.ps1 <作業フォルダ>              # 画像を生成する
tools\investigate\windows\explorer.ps1 <作業フォルダ>          # シェルの操作。約1分
tools\investigate\windows\explorer-window.ps1 <作業フォルダ>   # 本物のウィンドウ
tools\investigate\windows\irfanview.ps1 <作業フォルダ>         # IrfanView。-Strict で試し書きを拒否する
tools\investigate\windows\summary.ps1 (Get-ChildItem <作業フォルダ>\logs\*.log).FullName
```

空いているドライブ文字（L〜Y）を最大12個使い、同時に動かす。確認画面が何度か出て、自動で閉じる。
