# imageviewer 修正指示書: RustTagFS のドライブで Delete すると失敗し、落ちる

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
