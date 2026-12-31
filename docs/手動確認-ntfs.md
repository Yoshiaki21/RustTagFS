# CachyOS と Windows で同じ元フォルダを使う確認の手順

NTFS に置いた1つの元フォルダを、Windows → CachyOS → Windows の順に使い、DB とタグが引き継がれることを確かめる。
CI では、Ubuntu の NTFS（`ntfs3`）でテストに合格している。ここで確かめるのは、CachyOS の実機、Dolphin、OS の行き来の3つ。

**本物の画像フォルダは使わない。** 消えてもよい写しだけを使う。1〜4章を順に行い、5・6章は別の日でもよい。

## 使う場所

| 記号 | 意味 | 例 |
|---|---|---|
| `D:\ntfs-test` | Windows から見た、試し用の元フォルダ | NTFS のドライブならどこでもよい |
| `/mnt/ntfs` | CachyOS で、そのドライブをマウントする場所 | |
| `~/tagfs-test` | CachyOS での仮想フォルダ | |

Windows と CachyOS が別の PC なら、NTFS の外付けドライブに置いて行き来する。普段の元フォルダは内蔵ドライブに置く決まりのまま、この確認だけの使い方とする。

## 1. Windows で用意する

1. 画像の写しを20〜30枚、`D:\ntfs-test` に入れる。PNG・JPEG・JXL を混ぜ、うち2枚は、別々のサブフォルダに**同じ名前の違う画像**として置く
2. 新しい版でマウントする

   ```powershell
   C:\GitHub_data\RustTagFS\target\release\rusttagfs.exe mount D:\ntfs-test T:
   ```

3. エクスプローラーで、次の状態を作る
   - `T:\タグあり` に `風景`、`海`、`空のタグ` を作る。`空のタグ` には何も入れない
   - `タグなし` から、何枚かを `風景` へ移す。そのうち1枚を `海` へもコピーする
4. 次の3つを控える
   - 各タグフォルダと `タグなし` の枚数
   - `(2)` の付いた画像の名前と、入っているフォルダ
   - `海` と `風景` の両方にある画像の名前
5. この画面で Ctrl+C を押し、「アンマウントしました」と出るのを待つ
6. Windows を**完全に**終了する。高速スタートアップのまま電源を切ると、NTFS が使用中の扱いで残る

   ```powershell
   shutdown /s /t 0
   ```

   続けて CachyOS を起動するなら、「再起動」でもよい。外付けドライブなら、「ハードウェアの安全な取り外し」をしてから抜く。

## 2. CachyOS で用意する

1. 新しい版をビルドする。入れてある版は変わらない

   ```bash
   cd <RustTagFS を置いた場所>
   git fetch
   git switch db-in-source
   cargo build --release -p rusttagfs --locked
   ```

2. ドライブを調べる。`FSTYPE` が `ntfs` の行の、`/dev/` で始まる名前を使う

   ```bash
   lsblk -o PATH,SIZE,FSTYPE,LABEL,MOUNTPOINTS
   ```

   Dolphin で開いたことがあるなど、既にマウントされていれば、先に外す（`udisksctl unmount -b /dev/<名前>`）。

3. 自分の権限で書けるようにマウントする

   ```bash
   sudo mkdir -p /mnt/ntfs
   sudo mount -t ntfs3 -o uid=$(id -u),gid=$(id -g),windows_names /dev/<名前> /mnt/ntfs
   findmnt -o TARGET,FSTYPE,OPTIONS /mnt/ntfs
   ```

   `windows_names` は、Windows で使えない名前のファイルを作らせない指定。

4. `findmnt` の `OPTIONS` に `rw` と、自分の `uid` があることを確かめる

| 起きたこと | すること |
|---|---|
| マウントできず、`dirty` や `volume` と出る（`sudo dmesg` でも見られる） | **`force` を付けない。** Windows を起動し、1章の6の方法で終了し直す。直らなければ、Windows で `chkdsk` をかける |
| `ro` になっている | 同じ。Windows が休止状態で残っているおそれがある |
| `ntfs3` がないと言われる | 使っているカーネルの版（`uname -r`）と一緒に報告する |

## 3. CachyOS で使う

マウントする。端末は開いたままにする。

```bash
mkdir -p ~/tagfs-test
./target/release/rusttagfs mount /mnt/ntfs/ntfs-test ~/tagfs-test
```

| # | 操作 | 確かめること |
|---|---|---|
| 1 | 起動時に端末へ出る「起動時の走査」の行を見る | **`read: 0`、`added: 0`、`removed: 0`**。画像を読み直さず、Windows の DB を引き継いでいる |
| 2 | Dolphin で `~/tagfs-test` を開く | 枚数、`(2)` の名前、両方のタグが付いた画像が、1章の4の控えと同じ。`空のタグ` もある |
| 3 | `風景` のサムネイルを見て、1枚を開く | 表示される |
| 4 | `タグなし` の画像を `空のタグ` へ移す | 移る。`exiftool <元フォルダの画像>` の Subject が `空のタグ` になる |
| 5 | 新しく `山` を作り、外から画像を2枚コピーして入れる | 現れる。元フォルダにも増える |
| 6 | `海` の画像を1枚、F2 で改名する | `海` での名前だけが変わり、もう一方の OS でも同じ名前で見える |
| 7 | タグフォルダ `風景` を `景色` に改名する | 中の画像がそのまま見える |
| 8 | `タグなし` の画像を1枚、Shift+Delete で消す | ゴミ箱に入る。「復元」で元フォルダに戻る |
| 9 | 元フォルダ（`/mnt/ntfs/ntfs-test`）に画像を1枚、直接コピーする | 数秒で仮想フォルダに現れる |
| 10 | 画像編集ソフトで1枚を上書き保存する | 新しい絵になり、タグが残る |
| 11 | もう一度、各フォルダの枚数を控える | |

終わり方。**ドライブを外す前に、必ず RustTagFS を止める。**

1. 端末で Ctrl+C を押し、「アンマウントしました」と出るのを待つ
2. `sudo umount /mnt/ntfs`。`target is busy` と出たら、そのフォルダを開いている Dolphin や端末を閉じる

## 4. Windows へ戻る

1. 1章の2と同じコマンドでマウントする

| # | 操作 | 確かめること |
|---|---|---|
| 1 | 「起動時の走査」の行を見る | `read: 0`、`added: 0`、`removed: 0` |
| 2 | エクスプローラーで見る | 3章の11の控えと同じ。`景色`・`山`・`空のタグ` があり、`風景` はない |
| 3 | 3章の4〜6・10で触った画像を開く | 表示され、変更が残っている |
| 4 | 画像を1枚、別のタグへ移す | 移る |
| 5 | Ctrl+C で終える | 「アンマウントしました」と出る |

## 5. 元フォルダを丸ごと写して引き継ぐ

CachyOS で行う（2章の2〜4でマウントしておく。RustTagFS は止めておく）。

```bash
cp -a /mnt/ntfs/ntfs-test ~/ntfs-test-copy
./target/release/rusttagfs mount ~/ntfs-test-copy ~/tagfs-test
```

- 「起動時の走査」が `added: 0`、`removed: 0` で、フォルダの中身が写す前と同じ
- `read` も 0 になるはず。0 でなければ、数を報告する（更新日時の細かさが変わった可能性がある。使えなくなるわけではない）

確かめたら Ctrl+C で止める。

## 6. CachyOS の今の DB の引き継ぎ

今の版で使っている元フォルダの DB が、新しい版で元フォルダの中へ移ることを確かめる。
**普段の元フォルダでは行わない。** 新しい版で一度開くと、前の版では開けなくなる。

1. 画像の写しを `~/old-test` に入れ、**入れてある今の版**（`rusttagfs`）でマウントする。空のタグを1つ作り、止める
2. 新しい版（`./target/release/rusttagfs`）で、同じ `~/old-test` をマウントする
   - 「DBを元フォルダの中へ移しました」と出る
   - 空のタグが残っている
   - `~/old-test/.rusttagfs/db/tagfs.db` がある
   - 移す前の DB が、`~/.local/share/rusttagfs/` の中に `tagfs.db.moved1` として残っている

## 7. 片付け

RustTagFS を止め、`/mnt/ntfs` を外してから、作ったものだけを消す。

- `~/ntfs-test-copy`、`~/old-test`、`~/tagfs-test`（空のフォルダ）
- `D:\ntfs-test`
- CachyOS のソースを元に戻す: `git switch main`

## 報告してほしいこと

合わなかった番号と、次の結果。すべて合えば「全部合格」だけでよい。

```bash
uname -r
findmnt -o FSTYPE,OPTIONS /mnt/ntfs    # マウントしている間に
```

- 3章の1、4章の1、5章の「起動時の走査」の行
- 失敗したときは、ログ（`~/.local/state/rusttagfs/`、Windows では `%LOCALAPPDATA%\rusttagfs\logs\`）の `WARN` と `ERROR` の行。画像の名前が入るので、見せたくないものは伏せてよい
