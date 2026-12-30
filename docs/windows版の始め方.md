# Windows 11 版の始め方（フェーズ9）

Windows 機で Claude Code に続きを頼むときの準備と、最初に貼り付ける指示文。
Windows 版の詳細は着手前に別の指示書で決めるので、最初は実装ではなく、調査と指示書の案の作成を頼む。

## 1. Windows 機の準備

- Git、Rust（rustup）、Claude Code
- Visual Studio Build Tools（「C++によるデスクトップ開発」）
- [WinFsp](https://winfsp.dev/)（インストール時に Developer の項目も選ぶ）
- LLVM（`winfsp` のビルドに必要になる見込み）
- ExifTool、IrfanView

```powershell
git clone https://github.com/Yoshiaki21/RustTagFS.git
git clone https://github.com/Yoshiaki21/TagFS.git
cd RustTagFS
claude
```

## 2. 最初に貼り付ける指示文

```
CLAUDE.md、docs/指示書.md、docs/決定事項.md を読んで、フェーズ9（Windows 11 版）を始めてください。
CachyOS版は実装済みで、main に入っています。
C#版の TagFS は ..\TagFS にあります。仕様の確認のために読むだけで、変更しないでください。
CLAUDE.md にある /home/lucifar/... はCachyOS機のパスです。

まだWindows版の実装には入らず、phase-9 ブランチで次の順に進めてください。

1. cargo test -p tagfs-core -p tagfs-meta -p tagfs-similar --all-features を実行し、
   失敗の原因を調べて直す。CIのWindowsは phase-6 で合格し、phase-7 で失敗した
2. winfsp で小さな調査用の仮想ドライブを作り、エクスプローラーと IrfanView が
   コピー・移動・改名・削除・上書き保存で出す呼び出しを記録して、docs/windows調査.md にまとめる
3. 調査の結果をもとに docs/指示書-windows.md の案を書く。次を含める
   - ドライブ文字でのマウントと、終了の方法
   - ごみ箱への移動、タグフォルダでの削除の扱い
   - 設定・DB・ログの置き場所、自動起動
   - Linux だけで有効な mount・migrate・similar を Windows で動かす方法
     （migrate.rs の finish は読み取り専用で開いて日時を変えるので、Windows では失敗する恐れがある）
   - 段階の分け方と、それぞれの完了条件

決まっていないことは推測せず、質問してください。案ができたら報告し、承認を待ってください。

守ること
- 本物の画像フォルダは使わない。画像は生成したものか、私が指定したコピーだけを使う
- CachyOS版の動作を変えない。共通部分を変えたら、CIのLinuxで合格を確かめる
- push の前に確認を取る
```

`phase-6` と `phase-7` のブランチは `main` に統合して削除した。コミットは `5b02b60`（フェーズ6）と `fe3a30b`（フェーズ7）。

## 3. 案ができたら

内容を確認し、「この指示書で進めて」と返す。以後は段階ごとに実装と報告が進む。

## 注意

- CachyOS 版の実用確認と並行するときは、CachyOS 版の修正を先に `main` へ入れ、Windows 側で取り込む。先に実用確認を終えるほうが簡単
- タグは画像の中にあるので、どちらの OS でも読める。DB は別々なので、画像のない空のタグフォルダや「全部残す」の記録は共有されない
- 同じ元フォルダを、両方の OS から同時にマウントしない
