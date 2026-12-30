#!/usr/bin/env bash
# cp / mv / rm / touch が出す呼び出しを調査用FUSEで記録する。
# 使い方: cli.sh <作業フォルダ> <ログ名> [probe の追加オプション...]
# 作業フォルダには seed/（a.png b.jpg c.jxl）と out/（new.png new.jpg）が必要。
set -u
work=$1 name=$2; shift 2
probe=$(dirname "$0")/../../target/debug/examples/probe
mnt=$work/mnt log=$work/logs/$name.log
coproc P { "$probe" "$mnt" "$work/seed" "$log" "$@"; }
read -r _ <&"${P[0]}"
t=$mnt/タグあり n=$mnt/タグなし
step() { printf 'mark\t%s\n' "$*" >&"${P[1]}"; "$@"; local r=$?; [ $r = 0 ] || printf 'mark\t終了コード %s\n' $r >&"${P[1]}"; }
step ls -l "$t/風景"
step cp "$t/風景/a.png" "$t/海/"
step cp "$t/風景/b.jpg" "$n/"
step mv "$t/風景/a.png" "$t/海/a2.png"
step mv "$t/風景/b.jpg" "$n/b.jpg"
step mv -n "$t/風景/c.jxl" "$t/海/c.jxl"
step cp "$work/out/new.png" "$t/海/"
step cp -p "$work/out/new.jpg" "$t/海/"
step cp "$work/out/new.jpg" "$t/海/new.jpg"
cp "$work/out/new.jpg" "$work/out/moving.jpg"
step mv "$work/out/moving.jpg" "$t/海/"
step touch "$t/海/new.jpg"
step rm "$t/海/new.jpg"
step mkdir "$t/空"
step mv "$t/空" "$t/山"
step rm -rf "$t/海"
printf 'quit\n' >&"${P[1]}"
wait "$P_PID"
