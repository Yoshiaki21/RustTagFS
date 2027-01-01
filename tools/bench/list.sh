#!/usr/bin/env bash
# 一覧の速度の計測。画像を生成してマウントし、約5千枚のタグフォルダで `ls -l` の時間を測る。
# 使い方: list.sh <存在しない作業フォルダ> [枚数]
# 先に次を実行しておく: cargo build --release -p rusttagfs && cargo build --release -p tagfs-core --example scan_bench
set -eu
dir=$(realpath -m "$1") count=${2:-22000}
bin=$(cd "$(dirname "$0")/../../target/release" && pwd)
"$bin/examples/scan_bench" "$dir" "$count"
mkdir "$dir/mnt" "$dir/data"
export XDG_DATA_HOME=$dir/data XDG_STATE_HOME=$dir/data XDG_CONFIG_HOME=$dir/data XDG_CACHE_HOME=$dir/data
ms() { local a b; a=$(date +%s%N); "$@" >/dev/null; b=$(date +%s%N); echo "$(((b - a) / 100000))" | sed 's/.$/.&/;s/$/ms/'; }
mounted() { # マウントして、準備ができるまで待つ
  coproc P { exec "$bin/rusttagfs" mount "$dir/src" "$dir/mnt" 2>/dev/null; }
  pid=$P_PID; read -r line <&"${P[0]}"; echo "$line"; }
stop() { kill -TERM "$pid"; wait "$pid" || true; }
mounted; stop
big="$dir/mnt/タグあり/人物"
for n in 1 2 3; do
  mounted >/dev/null
  echo "$n 回目のマウント: ls -l 初回 $(ms ls -l "$big") / 2回目 $(ms ls -l "$big") / ls だけ $(ms ls "$big") / 枚数 $(ls "$big" | wc -l)"
  stop
done
