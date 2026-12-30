#!/usr/bin/env bash
# 隔離した KDE 環境（専用の HOME・D-Bus・仮想画面）の中でコマンドを実行する。
# 普段のデスクトップ、ゴミ箱、設定には触れない。
# 使い方: desktop.sh <作業フォルダ> <コマンド...>
set -eu
work=$1; shift
export HOME=$work/home XDG_RUNTIME_DIR=$work/run
unset DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS XAUTHORITY SESSION_MANAGER
export XDG_CONFIG_HOME=$HOME/.config XDG_DATA_HOME=$HOME/.local/share XDG_CACHE_HOME=$HOME/.cache XDG_STATE_HOME=$HOME/.local/state
mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME" "$XDG_STATE_HOME" "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"
export KWIN_SCREENSHOT_NO_PERMISSION_CHECKS=1 KDE_SESSION_VERSION=6 KDE_FULL_SESSION=true XDG_CURRENT_DESKTOP=KDE
export LANG=ja_JP.UTF-8 LIBGL_ALWAYS_SOFTWARE=1
# 削除の確認画面を出さない（呼び出しの順番だけを調べるため）
cat > "$XDG_CONFIG_HOME/kiorc" <<'R'
[Confirmations]
ConfirmDelete=false
ConfirmTrash=false
ConfirmEmptyTrash=false
R
# keys.py のキー入力（XTEST）を確認画面なしで受け付ける
printf '[Xwayland]\nXwaylandEisNoPrompt=true\n' > "$XDG_CONFIG_HOME/kwinrc"
exec dbus-run-session -- kwin_wayland --virtual --width 1400 --height 900 --no-lockscreen --xwayland \
  --exit-with-session "$*"
