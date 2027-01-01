#!/usr/bin/env python3
"""サムネイルを先に作る速さと、作っている最中の操作の速さの計測。

使い方: thumbs.py <存在しない作業フォルダ> [展開できる画像の枚数]
先に次を実行しておく（Python の Pillow も要る）:
  cargo build --release -p rusttagfs && cargo build --release -p tagfs-core --example scan_bench
"""

import os
import signal
import subprocess
import sys
import time
from multiprocessing import Pool
from pathlib import Path

from PIL import Image

root = Path(sys.argv[1]).absolute()
count = int(sys.argv[2]) if len(sys.argv) > 2 else 2000
release = Path(__file__).resolve().parents[2] / "target/release"
MOVES = 100


def make(i):
    # 写真に近い細かさにする。1536×2048 で、PNG は約4MB、JPEG は約0.6MB
    noise = Image.effect_noise((384, 512), 60).resize((1536, 2048), Image.Resampling.BICUBIC)
    shade = Image.linear_gradient("L").resize((1536, 2048))
    image = Image.merge("RGB", (noise, shade, Image.blend(noise, shade, 0.5)))
    image.putpixel((i % 1536, i // 1536), (255, 0, 0))
    if i % 4 == 0:
        image.save(root / f"src/real_{i:05}.png", compress_level=1)
    else:
        image.save(root / f"src/real_{i:05}.jpg", quality=90)


def ms(action):
    start = time.perf_counter()
    action()
    return (time.perf_counter() - start) * 1000


def show(name, times):
    times = sorted(times)
    print(f"{name}: 中央値 {times[len(times) // 2]:.2f}ms / 最大 {times[-1]:.2f}ms（{len(times)}回）")


def made():
    return sum(len(files) for _, _, files in os.walk(root / "src/.rusttagfs/thumbs"))


def measure(enabled):
    (root / "data/rusttagfs").mkdir(exist_ok=True)
    (root / "data/rusttagfs/config.toml").write_text(f"[thumbnails]\nenabled = {str(enabled).lower()}\n")
    env = os.environ | {f"XDG_{k}_HOME": str(root / "data") for k in ("DATA", "STATE", "CONFIG", "CACHE")}
    args = [release / "rusttagfs", "mount", root / "src", root / "mnt"]
    p = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env, text=True)
    try:
        p.stdout.readline()
        print(f"--- 先に作る: {'する' if enabled else 'しない'}")
        begin, first = time.perf_counter(), made()
        big = root / "mnt/タグあり/人物"
        show(f"{len(os.listdir(big))} 枚のフォルダの ls -l", [ms(lambda: subprocess.run(["ls", "-l", big], stdout=subprocess.DEVNULL)) for _ in range(15)])
        if enabled:
            time.sleep(5)
            n, t = made() - first, time.perf_counter() - begin
            print(f"作る速さ: {t:.1f}秒で {n} 枚（1枚あたり {t / max(n, 1) * 1000:.1f}ms）")
        to = root / f"mnt/タグあり/計測{enabled}"
        to.mkdir()
        names = [f"real_{i:05}.{'jpg' if i % 4 else 'png'}" for i in range(MOVES * enabled, MOVES * (enabled + 1))]

        def move(n):
            os.rename(root / "mnt/タグなし" / n, to / n)
            with open(to / n, "rb"):
                pass

        show("付け替え＋ファイルへの書き込み完了", [ms(lambda: move(n)) for n in names])
        if enabled:
            files = [f for d, _, fs in os.walk(root / "src/.rusttagfs/thumbs") for f in (os.path.join(d, x) for x in fs)]
            print(f"原本の大きさの平均: {sum(map(os.path.getsize, files)) / max(len(files), 1) / 1000:.0f}KB")
    finally:
        print(f"終了: {ms(lambda: (p.send_signal(signal.SIGTERM), p.wait())):.0f}ms")


# Pool は、このファイルを読み込み直すことがある
if __name__ == "__main__":
    subprocess.run([release / "examples/scan_bench", root, "22000"], check=True, stdout=subprocess.DEVNULL)
    with Pool() as pool:
        pool.map(make, range(count), chunksize=16)
    for d in ("mnt", "data"):
        (root / d).mkdir()
    os.sync()
    measure(False)
    measure(True)
