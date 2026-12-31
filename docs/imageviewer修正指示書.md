# imageviewer 修正指示書

| 作業 | 章 |
|---|---|
| A. RustTagFS のドライブで Delete すると失敗し、落ちるのを直す | 1〜6章 |
| B. I キーの詳細パネルに、RustTagFS のタグを表示する | 7章 |

A と B は互いに関係しないので、別々のコミットにする。A を先に行う。

対象は `C:\GitHub_data\imageviwer`（この文書のファイル名と行番号は、`f48fa39` のもの）。
2026-12-31 に Windows 11 で調べた。imageviewer のコードはまだ変えていない。

## 1. 起きていること

RustTagFS の仮想ドライブ（例: `T:`）の画像で Delete を押すと、次の順に起きる。

1. 「ごみ箱に移動できませんでした」と出る（`CanonicalizePath`）。画像は消えない
2. そのまま数秒たつと「予期しないエラーで停止しました」（`RefCell already borrowed`）と出て、落ちる

原因は別々で、どちらも直す必要がある。1だけ直しても、ほかの理由で削除に失敗すれば、また落ちる。

## 2. 原因

### 不具合A: 削除に失敗する

- `src/viewer.rs:361` の `trash::delete()` は、削除の前に親フォルダを `std::fs::canonicalize` に通す（trash 5.2.9 の `src/lib.rs:249`）
- `canonicalize` は、ドライブ文字付きの正式なパスを Windows に問い合わせる。管理者の権限なしでマウントした WinFsp のドライブは、その問い合わせ先（マウントマネージャー）に登録されないので、エラー1005になる
- 削除の処理そのものには進んでいない。エクスプローラーと IrfanView で起きないのは、この問い合わせをせずに削除しているためと考えられる（両者の内部は調べていない）

### 不具合B: エラー画面を出している間に落ちる

- `on_delete_image` は、gpui が `App` を借用している間（`window.rs:2298` の入力処理）に呼ばれる
- その中で `report::error` が `MessageBoxW` を呼ぶ。`MessageBoxW` は閉じられるまで戻らず、その間も Windows のメッセージを処理し続ける
- そこで gpui のタイマーなどが動き、`this.update(...)` が `App` をもう一度借用しようとしてパニックになる（`async_context.rs:66`）
- きっかけとして最も疑わしいのは、ファイル名の表示を消すタイマー（`viewer.rs:957` 付近）。先読みの完了（`viewer.rs:810`）でも起こりうる
- そのため、**仮想ドライブに限らず**、削除に失敗したときはいつでも落ちうる

CLAUDE.md の6章にある「Windows で Delete すると `RefCell already borrowed` が ERROR で数行出る」も、同じ種類の問題。成功時も、削除の間に Windows のメッセージが処理されている。

## 3. 確かめた結果

生成した画像と、imageviewer.exe の写しで確かめた。

| 試したこと（仮想ドライブの画像に対して） | 結果 |
|---|---|
| `std::fs::canonicalize` | 失敗（エラー1005） |
| `std::path::absolute` | 成功 |
| `trash::delete` | 失敗（添付画像と同じ `CanonicalizePath`） |
| `canonicalize` を通さず、`IFileOperation` を `trash` と同じ設定で呼ぶ | 成功（約0.1秒）。`タグあり` の画像はタグが外れて `タグなし` に残り、`タグなし` の画像は元フォルダの `.trash` へ移った |
| imageviewer で Delete し、エラー画面を閉じずに待つ | 約4.8秒後に、添付画像と同じパニック |

**注意**: 仮想ドライブには Windows のごみ箱がない。`IFileOperation` は、`FOF_WANTNUKEWARNING` や `FOFX_RECYCLEONDELETE` を付けても、警告も失敗もせずに削除した。RustTagFS は自分で画像を残すので問題ないが、**ごみ箱のないほかのドライブで同じことをすると、完全に消えるおそれがある**。

## 4. 直し方

### 4.1 削除を UI スレッドの外で行う（不具合B）

- `on_delete_image` では対象のパスを決めるだけにして、すぐ戻る。`App` を借用したまま、削除もメッセージボックスも呼ばない
- 削除は `std::thread::spawn` で作った専用のスレッドで行う。COM を STA で使うため、gpui の `background_executor` は使わない
- 結果は `async-channel` で返し、`cx.spawn_in` で待って `update_in` で反映する（既にある先読みと同じ形）
- 待っている間に利用者が別の画像やフォルダへ移ることがある。結果を反映するときは、次のようにする
  - 番号は使い回さず、パスで一覧から探し直す。なければ何もしない
  - 消した画像をまだ表示していれば、今と同じ `Pick::Successor` で次へ進む
  - 別の画像を表示していれば、一覧と先読みから外し、`Gallery::index` を合わせるだけにする
- 削除中の Delete は無視する（押しっぱなしで何枚も消さないため）

### 4.2 エラー画面で UI スレッドを止めない（不具合B）

- 削除の失敗を知らせる `MessageBoxW` は、別のスレッドで出す。ログへの記録は今のまま、すぐに行う
- パニックフックと、起動時の失敗（`src/main.rs`）は、表示してから終わる必要があるので今のままにする

### 4.3 RustTagFS のドライブでは `canonicalize` を通さない（不具合A）

- まず今までどおり `trash::delete` を呼ぶ。普通のドライブと Linux の動作は変えない
- Windows で、次の**すべて**に当てはまるときだけ、自前の `IFileOperation` で削除し直す
  1. エラーが `trash::Error::CanonicalizePath`
  2. 対象のファイルがまだある
  3. `GetVolumeInformationW` で調べた、そのドライブのファイルシステム名が `RustTagFS`
- 3を外さないこと。仕様の「完全削除せず、OSのごみ箱へ移す」を、ほかのドライブで破らないため
- パスは `std::path::absolute` で絶対パスにする（`\\?\` を付けない）
- 手順: `CoInitializeEx`（STA）→ `IFileOperation` を作る → `SetOperationFlags(FOF_NO_UI | FOF_ALLOWUNDO | FOF_WANTNUKEWARNING)` → `SHCreateItemFromParsingName` → `DeleteItem` → `PerformOperations`
- 最後に `GetAnyOperationsAborted` も確かめる。中止されていれば失敗として扱う
- COM の呼び出しには `windows` 0.62 を使う（`trash` の依存に既にある。今使っている `windows-sys` は COM のインターフェースを持たない）
- `std::fs::remove_file` は、判定を誤ったときに完全削除になるので使わない
- 先に、`trash` の新しい版でこの問題が直っていないかを確かめる。直っていれば、更新だけで済ませる

## 5. 完了条件

- [ ] `T:\タグあり\<タグ>` で Delete: エラーなく次の画像へ進む。画像は `タグなし` に残る（ほかのタグが付いていれば、そのタグにだけ残る）
- [ ] `T:\タグなし` で Delete: 次の画像へ進む。画像は元フォルダの `.trash` にある
- [ ] 普通のフォルダで Delete: 今までどおり Windows のごみ箱に入り、元に戻せる
- [ ] 削除に失敗させて（例: ほかのソフトが共有なしで開いている画像）、エラー画面を**30秒開いたまま**にしても落ちない。閉じた後も操作できる
- [ ] 画像を切り替えた直後（ファイル名が出ている間）の Delete でも、上と同じ
- [ ] Delete の直後に → や ↓ を押しても、表示と一覧がずれない
- [ ] フォルダの最後の1枚を消すと、空になったことが表示される
- [ ] 成功時に `viewer.log` へ出ていた `RefCell already borrowed` が、出なくなったかを確かめる（残る場合は理由を CLAUDE.md に書く）
- [ ] `cargo test` と `cargo clippy --all-targets` に合格する。Linux 版の動作は変わらない
- [ ] CLAUDE.md の6章（Delete の項目）を、直した後の内容に書き換える

確認には、生成した画像か、消えてもよい画像の写しを使うこと。RustTagFS は次のようにマウントする。

```powershell
C:\GitHub_data\RustTagFS\target\release\rusttagfs.exe mount <試し用のフォルダ> T:
```

## 6. やらないこと

- RustTagFS 側の変更。ドライブを Windows に登録すれば `canonicalize` も通るはずだが、マウントのたびに管理者の権限が要る
- 削除の前の確認画面の追加（仕様で「出さない」と決まっているため）

---

## 7. 追加: I キーの詳細パネルにタグを表示する

### 7.1 表示

- 「形式」の次、プロンプトの前に「タグ」の項目を足す
- 複数のタグは、画像に書かれている順に ` / ` でつなぐ（例: `風景 / 海`）。`/` は RustTagFS のタグ名に使えないので、区切りと間違えない
- タグがなければ、項目ごと出さない（プロンプトと同じ）
- PNG・JPEG・JPEG XL のすべてで表示する。プロンプトは今までどおり JPEG XL だけ

### 7.2 タグの読み方

タグは、画像の XMP の `dc:subject` にある。RustTagFS が実際に書いた JPEG XL では、次の形だった。

```xml
<dc:subject>
  <rdf:Bag>
    <rdf:li>風景</rdf:li>
    <rdf:li>海</rdf:li>
  </rdf:Bag>
</dc:subject>
<rusttagfs:Managed>1</rusttagfs:Managed>
```

| 接頭辞 | 名前空間 |
|---|---|
| `dc` | `http://purl.org/dc/elements/1.1/` |
| `rdf` | `http://www.w3.org/1999/02/22-rdf-syntax-ns#` |
| `rusttagfs` | `https://github.com/Yoshiaki21/RustTagFS/ns/1.0/` |

- `rdf:Description` の直下にある `dc:subject` の `rdf:li` を、すべて読む。接頭辞ではなく名前空間で探す。前後の空白を除き、空のものは飛ばす
- **`rusttagfs:Managed` の有無は見ない。** RustTagFS は、印のない画像の `dc:subject` もタグとして扱うので、フォルダでの見え方とそろえるため
- XMP の末尾に NUL が付いていることがある。`roxmltree` に渡す前に除く

XMP の置き場所は形式ごとに違う。

| 形式 | 場所 |
|---|---|
| JPEG XL | `xml ` ボックス（今の `extract_xmp()` のまま） |
| PNG | キーワードが `XML:com.adobe.xmp` の `iTXt` チャンク。キーワードと NUL の後に、圧縮の有無・圧縮方式（各1バイト）、言語と NUL、訳したキーワードと NUL が続き、残りが XMP。RustTagFS は圧縮せずに書くので、圧縮されたものは読まなくてよい |
| JPEG | `APP1`（`FF E1`）のうち、`http://ns.adobe.com/xap/1.0/` と NUL で始まる区画の残り。`SOS`（`FF DA`）まで来たら終わり |

- どの形式でも、見出しだけを読んで画素は飛ばす。PNG では `IDAT` の後ろにあることもあるので、`IEND` まで見る
- 大きさの上限（`MAX_XMP_BYTES`）と、途中で切れたデータの扱いは、今の JPEG XL と同じにする
- 複数あれば最初のものを使う。JPEG の拡張 XMP（64KB を超えるもの）は読まない

### 7.3 変えるところ

- `src/media/metadata.rs`: `ImageDetails` に `tags: Vec<String>` を足し、`is_empty()` でも見る。PNG と JPEG の XMP を取り出す関数を足す。タグとプロンプトは独立に読み、片方がなくても、もう片方を出す
- `src/media/mod.rs`: `read_details()` は、今は PNG と JPEG で必ず `None` を返す。どちらも読むようにする
- `src/viewer.rs`: `render_info_panel()` に項目を足す
- **F5 で読み直す。** `refresh_info()` は画像のパスが同じなら読み直さないので、表示中にタグを変えても古いまま残る。`on_refresh_listing()` で `info.path` を消す
- `imageviewer_instructions.md` の「ファイルの詳細」、README、CLAUDE.md を合わせて直す

新しい依存は要らない（XML は、今ある `roxmltree` で読む）。

### 7.4 知っておくこと

- RustTagFS はタグを裏で書く。仮想ドライブの画像を開くときは先に書き終えるので、常に最新が読める。**元フォルダの画像を直接開くと、付けた直後は少し古いことがある**
- 読むだけにする。imageviewer からタグを書き換えない
- 読み取りに失敗しても画像は表示し、ログに残す（今と同じ）

### 7.5 完了条件

- [ ] PNG・JPEG・JPEG XL のそれぞれで、付けたタグが順番どおりに出る（日本語と絵文字を含む）
- [ ] タグだけの画像、プロンプトだけの画像、両方ある画像、どちらもない画像で、あるものだけが出る
- [ ] `タグなし` の画像では「タグ」の項目が出ない
- [ ] XMP が壊れた画像、途中で切れた画像でも、画像は表示され、落ちない
- [ ] 表示中にタグを変えて F5 を押すと、新しいタグになる
- [ ] 単体テストを、形式ごとの取り出しとタグの読み取りに足す。`cargo test` と `cargo clippy --all-targets` に合格する
- [ ] Windows の仮想ドライブと、普通のフォルダの両方で確かめる
