#!/usr/bin/env bash
# 隔離環境の中で Dolphin を操作し、調査用FUSEに届く呼び出しを記録する。
# 使い方: dolphin.sh <作業フォルダ> <シナリオ> [probe の追加オプション...]
#   作業フォルダには seed/（a.png b.jpg c.jxl）と out/（new.png new.jpg new2.jpg）が必要。
#   環境変数 RUSTTAGFS=1 を付けると、調査用FUSEの代わりに target/debug/rusttagfs で確かめる（refresh 以外）。
#   結果は <作業フォルダ>/x/<シナリオ+オプション>/ に入る。独立しているので並列に実行できる。
set -u
here=$(cd "$(dirname "$0")" && pwd)
if [ "$1" != --inside ]; then
  base=$1 scenario=$2; shift 2
  tag=${RUSTTAGFS:+real,}$scenario; for o in "$@"; do tag+=,$o; done
  dir=$base/x/$tag
  mkdir -p "$dir"/mnt "$dir"/out && cp -r "$base/seed" "$dir/" && cp "$base"/out/new* "$dir/out/"
  [ -z "${RUSTTAGFS-}" ] || exiftool -q -m -overwrite_original -XMP-dc:Subject=風景 "$dir"/seed/*
  exec timeout 100 "$here/desktop.sh" "$dir" "$here/dolphin.sh" --inside "$dir" "$scenario" "$@" >"$dir/kwin.txt" 2>&1
fi
work=$2 scenario=$3; shift 3
export QT_QPA_PLATFORM=xcb
mnt=$work/mnt log=$work/log out=$work/out
debug=$here/../../target/debug
if [ -n "${RUSTTAGFS-}" ]; then coproc P { exec "$debug/rusttagfs" mount "$work/seed" "$mnt" 2>"$log"; }
else coproc P { "$debug/examples/probe" "$mnt" "$work/seed" "$log" "$@"; }; fi
read -r _ <&"${P[0]}"
t=$mnt/タグあり n=$mnt/タグなし
[ -z "${RUSTTAGFS-}" ] || mkdir "$t/海"
# coproc のファイル記述子はサブシェルから使えないので、IFS は関数内で変える
send() { [ -z "${RUSTTAGFS-}" ] || return 0; local IFS=$'\t'; printf '%s\n' "$*" >&"${P[1]}"; }
mark() { send mark "$*"; }
# 1秒間ログが増えなくなるまで待つ
settle() { local a b=-1 q=0 i=0; while [ $q -lt 5 ] && [ $i -lt 60 ]; do a=$(stat -c %s "$log"); [ "$a" = "$b" ] && q=$((q+1)) || q=0; b=$a; i=$((i+1)); sleep 0.2; done; }
shot() { spectacle -b -n -f -o "$work/$1.png" 2>/dev/null; }
declare -A win
open() { local k=$1; shift; dolphin "$@" 2>/dev/null & win[$k]=org.kde.dolphin-$!
  for _ in $(seq 100); do qdbus6 "${win[$k]}" /dolphin/Dolphin_1 >/dev/null 2>&1 && break; sleep 0.1; done; settle; }
act() { qdbus6 "${win[$1]}" /dolphin/Dolphin_1 org.kde.KMainWindow.activateAction "$2"; settle; }
# transfer <edit_copy|edit_cut> <元ファイル> <貼り付け先> <画面の名前>
transfer() { mark "準備 $1 ${2##*/}"; open dst "$3"; open src --select "$2"; act src "$1"
  mark "貼り付け → ${3#"$mnt"}"; act dst edit_paste; shot "$4"
  if [ "${5-}" = over ]; then mark "上書きを選ぶ"; "$here/keys.py" alt+o; settle; shot "$4-over"; fi
  for w in src dst; do qdbus6 "${win[$w]}" /MainApplication org.qtproject.Qt.QCoreApplication.quit >/dev/null 2>&1; done; settle; }

case $scenario in
  # 比較用: 「リモートのサムネイル」の上限サイズを設定した場合
  listremote) printf '[PreviewSettings]\nMaximumRemoteSize=104857600\nEnableRemoteFolderThumbnail=true\n' | tee "$XDG_CONFIG_HOME/kdeglobals" >"$XDG_CONFIG_HOME/dolphinrc"
    mark "一覧とサムネイル"; open w "$t/風景"; shot fuse ;;
  list) open c "$work/seed"; shot control; mark "一覧とサムネイル"; open w "$t/風景"; shot fuse ;;
  copy) transfer edit_copy "$t/風景/a.png" "$t/海" 1; transfer edit_copy "$t/風景/a.png" "$t/海" 2 ;;
  move) transfer edit_cut "$t/風景/a.png" "$t/海" 1; transfer edit_cut "$t/風景/b.jpg" "$n" 2 ;;
  # 同名があるときに出る確認画面で「上書き(O)」を選ぶ
  over-copy) cp "$out/new.png" "$t/海/a.png"; transfer edit_copy "$t/風景/a.png" "$t/海" 1 over ;;
  over-move) cp "$out/new.png" "$t/海/a.png"; transfer edit_cut "$t/風景/a.png" "$t/海" 1 over ;;
  over-import) cp "$out/new2.jpg" "$t/海/new.jpg"; transfer edit_copy "$out/new.jpg" "$t/海" 1 over ;;
  import) transfer edit_copy "$out/new.png" "$t/海" 1; transfer edit_copy "$out/new.jpg" "$n" 2 ;;
  importmv) transfer edit_cut "$out/new2.jpg" "$t/海" 1; ls -l "$out" >"$work/out.txt" ;;
  trash) open w --select "$t/風景/a.png"; mark "ゴミ箱へ"; act w movetotrash; shot 1
         mark "確認画面で実行"; "$here/keys.py" shift+Tab space; settle; shot 2 ;;
  delete) open w --select "$t/風景/a.png"; mark "完全削除"; act w deletefile; shot 1 ;;
  deldir) open w --select "$t/風景"; mark "フォルダを完全削除"; act w deletefile; shot 1 ;;
  rename) open w --select "$t/風景/a.png"; mark "F2で改名"; act w renamefile; "$here/keys.py" z z Return; settle; shot 1 ;;
  newdir) open w "$t"; mark "フォルダを作る"; act w create_dir; "$here/keys.py" ctrl+a z z Return; settle; shot 1 ;;
  rendir) open w --select "$t/風景"; mark "F2で改名"; act w renamefile; "$here/keys.py" z z Return; settle; shot 1 ;;
  # 以下は実物だけ。seed/.conf/tree.toml に、景色 = 風景、親/景色 = 風景、両方 = [風景, 海] を書いておく
  tree-list) open w "$mnt"; shot 1; act w view_redisplay; open v "$mnt/景色"; shot 2 ;;
  union-move) transfer edit_cut "$mnt/両方/a.png" "$out" 1; open w "$mnt/両方"; shot 2; ls "$out" "$mnt/両方" >"$work/out.txt" ;;
  union-delete) open w --select "$mnt/両方/a.png"; act w deletefile; shot 1 ;;
  union-rename) open w --select "$mnt/両方/a.png"; act w renamefile; "$here/keys.py" z z Return; settle; shot 1; ls "$mnt/両方" "$t/風景" >"$work/out.txt" ;;
  tree-rename) open w --select "$mnt/景色/a.png"; act w renamefile; "$here/keys.py" z z Return; settle; shot 1; ls "$mnt/景色" "$mnt/親/景色" "$t/風景" >"$work/out.txt" ;;
  tree-deldir) open w --select "$mnt/景色"; act w deletefile; shot 1 ;;
  tree-delsub) open w --select "$mnt/親/景色"; act w deletefile; shot 1 ;;
  tree-trashsub) open w --select "$mnt/親/景色"; act w movetotrash; shot 1 ;;
  # 実物で、元フォルダの変更が開いたままの Dolphin に出るかを見る
  watch) open w "$t/風景"; shot 0
    cp "$out/new.png" "$work/seed/ext1.png"; exiftool -q -m -overwrite_original -XMP-dc:Subject=風景 "$work/seed/ext1.png"; settle; shot 1-add
    rm "$work/seed/b.jpg"; for _ in $(seq 60); do [ -e "$t/風景/b.jpg" ] || break; sleep 0.1; done; settle; shot 2-del
    mv "$work/seed/c.jxl" "$work/seed/c2.jxl"; settle; shot 3-ren ;;
  refresh) open w "$t/風景"; shot 0
    send add タグあり/風景 ext1.png; settle; shot 1-add
    send del タグあり/風景 b.jpg; settle; shot 2-del
    send ren タグあり/風景 c.jxl c2.jxl; settle; shot 3-ren
    mark "マウント越しにフォルダの日時を更新"; touch "$t/風景"; settle; shot 4-touch
    send add タグあり/風景 ext2.png; settle
    mark "KDirNotify を送る"
    dbus-send --session --type=signal / org.kde.KDirNotify.FilesAdded string:"file://$t/風景"; settle; shot 5-kdirnotify ;;
esac
find "$HOME/.local/share/Trash" "$mnt" -mindepth 1 >"$work/files.txt" 2>&1
if [ -n "${RUSTTAGFS-}" ]; then
  kill -TERM "$P_PID"; wait "$P_PID"; echo "終了コード $?" >>"$work/files.txt"
  exiftool -m -s3 -p '$FileName: $Subject' -r "$work/seed" >>"$work/files.txt" 2>/dev/null
else printf 'quit\n' >&"${P[1]}"; wait "$P_PID"; fi
