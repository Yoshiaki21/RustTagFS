#!/usr/bin/env python3
"""タグ操作と取り込みの速度の計測。3MBのPNGの付け替えと取り込み、約5千枚のタグフォルダの改名・削除の時間を測る。

使い方: ops.py <存在しない作業フォルダ> [枚数]
先に次を実行しておく:
  cargo build --release -p rusttagfs && cargo build --release -p tagfs-core --example scan_bench
"""

import os
import signal
import struct
import subprocess
import sys
import time
import zlib
from pathlib import Path

root = Path(sys.argv[1]).absolute()
count = sys.argv[2] if len(sys.argv) > 2 else "22000"
release = Path(__file__).resolve().parents[2] / "target/release"
MOVES = 100


def png(size):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    side = int((size / 3) ** 0.5)
    rows = b"".join(b"\0" + os.urandom(side * 3) for _ in range(side))
    head = struct.pack(">IIBBBBB", side, side, 8, 2, 0, 0, 0)
    text = b"parameters\0" + b"prompt, " * 200
    parts = [(b"IHDR", head), (b"tEXt", text), (b"IDAT", zlib.compress(rows, 0)), (b"IEND", b"")]
    return b"\x89PNG\r\n\x1a\n" + b"".join(chunk(*p) for p in parts)


def ms(action):
    start = time.perf_counter()
    action()
    return (time.perf_counter() - start) * 1000


def show(name, times):
    times = sorted(times)
    print(f"{name}: 中央値 {times[len(times) // 2]:.2f}ms / 最大 {times[-1]:.2f}ms（{len(times)}回）")


def mount():
    env = os.environ | {f"XDG_{k}_HOME": str(root / "data") for k in ("DATA", "STATE", "CONFIG", "CACHE")}
    args = [release / "rusttagfs", "mount", root / "src", root / "mnt"]
    p = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env, text=True)
    print(p.stdout.readline().strip())
    return p


def stop(p):
    p.send_signal(signal.SIGTERM)
    p.wait()


subprocess.run([release / "examples/scan_bench", root, count], check=True, stdout=subprocess.DEVNULL)
for i in range(MOVES):
    (root / f"src/big_{i:03}.png").write_bytes(png(3_000_000))
(root / "in").mkdir()
for i in range(MOVES):
    (root / f"in/new_{i:03}.png").write_bytes(png(3_000_000))
for d in ("mnt", "data", "plain"):
    (root / d).mkdir()
os.sync()
p = mount()
try:
    tags, none = root / "mnt/タグあり", root / "mnt/タグなし"
    for t in ("計測1", "計測2"):
        (tags / t).mkdir()
    names = [f"big_{i:03}.png" for i in range(MOVES)]
    show("付け替えの応答（続けて操作）", [ms(lambda: os.rename(none / n, tags / "計測1" / n)) for n in names])

    def move_and_write(n):
        # 書き込み待ちの画像を開くと、書き終わるまで待つ
        os.rename(tags / "計測1" / n, tags / "計測2" / n)
        with open(tags / "計測2" / n, "rb"):
            pass

    show("付け替え＋ファイルへの書き込み完了", [ms(lambda: move_and_write(n)) for n in names])
    files = sorted((root / "in").iterdir())
    subprocess.run(["cat", *files], stdout=subprocess.DEVNULL, check=True)

    def copy(to):
        subprocess.run(["cp", *files, to], check=True)

    print(f"{MOVES} 枚のコピー（比較用、ふつうのフォルダへ）: {ms(lambda: copy(root / 'plain')):.0f}ms")
    start = time.perf_counter()
    print(f"{MOVES} 枚の取り込み（cp が終わるまで）: {ms(lambda: copy(tags / '計測1')):.0f}ms")
    # 確定すると、元フォルダの中のタグのフォルダに現れる
    while not all((root / "src/計測1" / f.name).exists() for f in files):
        os.sched_yield()
    print(f"  すべて確定するまで: {(time.perf_counter() - start) * 1000:.0f}ms")
    print(f"{MOVES} 枚の仮想フォルダ内コピー: {ms(lambda: subprocess.run(['cp', *(tags / '計測1' / f.name for f in files), tags / '計測2'], check=True)):.0f}ms")
    big = tags / "人物"
    print(f"{len(os.listdir(big))} 枚のタグの改名の応答: {ms(lambda: os.rename(big, tags / '改名後')):.0f}ms")
    print(f"同じタグの削除の応答（書き込み中）: {ms(lambda: os.rmdir(tags / '改名後')):.0f}ms")
    print(f"残りをすべて書いて終了: {ms(lambda: stop(p)):.0f}ms")
finally:
    if p.poll() is None:
        stop(p)
