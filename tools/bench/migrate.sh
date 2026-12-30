#!/bin/sh
# 移行の速度を測る。使い方: tools/bench/migrate.sh <存在しないフォルダ> [枚数]
# 生成したPNGだけを使う。3割は、別のフォルダにある同じ画像にする。
set -eu
dir=$(realpath -m "$1")
mkdir "$dir"
bin=$(realpath "$(dirname "$0")/../../target/release/rusttagfs")
export XDG_DATA_HOME="$dir/data" XDG_CONFIG_HOME="$dir/data" XDG_STATE_HOME="$dir/data"
python3 -I - "$dir/old" "${2:-22000}" <<'P'
import os, random, struct, sys, zlib
root, count = sys.argv[1], int(sys.argv[2])
def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
for i in range(count):
    d = f"{root}/親{i % 10}/子{i % 40}"
    os.makedirs(d, exist_ok=True)
    seed = i if i % 10 < 7 else i - 7
    width, height = 250, 250
    row = width * 3 + 1
    raw = bytearray(random.Random(seed).randbytes(row * height))
    raw[::row] = bytes(height)
    with open(f"{d}/{i}.png", "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
                + chunk(b"IDAT", zlib.compress(bytes(raw), 0)) + chunk(b"IEND", b""))
P
du -sh "$dir/old"
echo "計画:"; time "$bin" migrate "$dir/old" "$dir/new" | head -3
echo "実行と検証:"; time "$bin" migrate --apply "$dir/old" "$dir/new" | grep 検証
