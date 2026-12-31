# タグ操作と取り込みの速度の計測（Windows。Linux の ops.py にあたる）
# 3MBのPNGの付け替えと取り込み、約5千枚のタグフォルダの改名・削除の時間を測る。
#   ops.ps1 <存在しない作業フォルダ> [枚数] [ドライブ]
# 先に次を実行しておく: cargo build --release -p rusttagfs; cargo build --release -p tagfs-core --example scan_bench
param([Parameter(Mandatory)][string]$Work, [int]$Count = 22000, [string]$Drive = 'R:')
$ErrorActionPreference = 'Stop'
if (Test-Path -LiteralPath $Work) { throw "既にある: $Work" }
$bin = Join-Path (Resolve-Path "$PSScriptRoot\..\..").Path 'target\release'
& "$bin\examples\scan_bench.exe" $Work $Count | Out-Null
if ($LASTEXITCODE -ne 0) { throw '画像を作れない' }
$Work = (Resolve-Path -LiteralPath $Work).Path
# 利用者の設定とDBを使わない
$env:APPDATA = $env:LOCALAPPDATA = "$Work\data"

# 圧縮しない乱数の PNG。PowerShell だけで作ると遅いので C# で書く
Add-Type @'
using System; using System.IO; using System.Text;
public static class Png {
    static uint[] table = new uint[256];
    static Png() { for (uint n = 0; n < 256; n++) { uint c = n; for (int k = 0; k < 8; k++) c = (c & 1) != 0 ? 0xEDB88320 ^ (c >> 1) : c >> 1; table[n] = c; } }
    static byte[] Big(uint v) { return new[] { (byte)(v >> 24), (byte)(v >> 16), (byte)(v >> 8), (byte)v }; }
    static void Chunk(Stream to, string kind, byte[] data) {
        var name = Encoding.ASCII.GetBytes(kind); uint c = 0xFFFFFFFF;
        foreach (var part in new[] { name, data }) foreach (var b in part) c = table[(c ^ b) & 255] ^ (c >> 8);
        to.Write(Big((uint)data.Length), 0, 4); to.Write(name, 0, 4); to.Write(data, 0, data.Length); to.Write(Big(c ^ 0xFFFFFFFF), 0, 4);
    }
    public static void Write(string path, int size, int seed) {
        int side = (int)Math.Sqrt(size / 3.0), row = side * 3 + 1;
        var raw = new byte[row * side]; new Random(seed).NextBytes(raw);
        for (int y = 0; y < side; y++) raw[y * row] = 0;
        var z = new MemoryStream(); z.WriteByte(0x78); z.WriteByte(1);
        for (int at = 0; at < raw.Length; at += 65535) {
            int n = Math.Min(65535, raw.Length - at);
            z.WriteByte((byte)(at + n == raw.Length ? 1 : 0)); z.WriteByte((byte)n); z.WriteByte((byte)(n >> 8)); z.WriteByte((byte)~n); z.WriteByte((byte)(~n >> 8));
            z.Write(raw, at, n);
        }
        uint a = 1, b2 = 0; foreach (var v in raw) { a = (a + v) % 65521; b2 = (b2 + a) % 65521; }
        z.Write(Big(b2 << 16 | a), 0, 4);
        var head = new byte[13]; Big((uint)side).CopyTo(head, 0); Big((uint)side).CopyTo(head, 4); head[8] = 8; head[9] = 2;
        using (var to = File.Create(path)) {
            to.Write(new byte[] { 137, 80, 78, 71, 13, 10, 26, 10 }, 0, 8);
            Chunk(to, "IHDR", head); Chunk(to, "tEXt", Encoding.ASCII.GetBytes("parameters\0prompt, seed 1")); Chunk(to, "IDAT", z.ToArray()); Chunk(to, "IEND", new byte[0]);
        }
    }
}
'@

function Ms([scriptblock]$Block) {
    $w = [Diagnostics.Stopwatch]::StartNew()
    & $Block | Out-Null
    $w.Elapsed.TotalMilliseconds
}
function Show([string]$Name, [double[]]$Times) {
    $t = $Times | Sort-Object
    '{0}: 中央値 {1:N2}ms / 最大 {2:N2}ms（{3}回）' -f $Name, $t[[int][Math]::Floor($t.Count / 2)], $t[-1], $t.Count
}

$n = 100
foreach ($d in 'in', 'plain', 'data') { New-Item -ItemType Directory -Force "$Work\$d" | Out-Null }
$files = 0..($n - 1) | ForEach-Object { '{0:d3}.png' -f $_ }
for ($i = 0; $i -lt $n; $i++) {
    [Png]::Write("$Work\src\big_$($files[$i])", 3000000, $i)
    [Png]::Write("$Work\in\new_$($files[$i])", 3000000, 1000 + $i)
}
& "$bin\rusttagfs.exe" mount --background "$Work\src" $Drive
if ($LASTEXITCODE -ne 0) { throw 'マウントできない' }
try {
    $tags = "$Drive\タグあり"; $none = "$Drive\タグなし"
    foreach ($t in '計測1', '計測2') { [void][IO.Directory]::CreateDirectory("$tags\$t") }
    Show '付け替えの応答（続けて操作）' @(foreach ($f in $files) { Ms { [IO.File]::Move("$none\big_$f", "$tags\計測1\big_$f") } })
    # 書き込み待ちの画像を読むと、書き終わるまで待つ
    Show '付け替え＋ファイルへの書き込み完了' @(foreach ($f in $files) {
        Ms {
            [IO.File]::Move("$tags\計測1\big_$f", "$tags\計測2\big_$f")
            $s = [IO.File]::OpenRead("$tags\計測2\big_$f"); [void]$s.ReadByte(); $s.Dispose()
        }
    })
    # 読む側はキャッシュに載せておく
    foreach ($f in $files) { [void][IO.File]::ReadAllBytes("$Work\in\new_$f") }
    '{0} 枚のコピー（比較用、ふつうのフォルダへ）: {1:N0}ms' -f $n, (Ms { foreach ($f in $files) { [IO.File]::Copy("$Work\in\new_$f", "$Work\plain\new_$f") } })
    # 閉じたときに確定するので、コピーが終われば元フォルダにある
    '{0} 枚の取り込み: {1:N0}ms' -f $n, (Ms { foreach ($f in $files) { [IO.File]::Copy("$Work\in\new_$f", "$tags\計測1\new_$f") } })
    if (@(Get-ChildItem -Recurse -File -Filter "new_*" "$Work\src").Count -ne $n) { throw '確定していない画像がある' }
    '{0} 枚の仮想フォルダ内コピー: {1:N0}ms' -f $n, (Ms { foreach ($f in $files) { [IO.File]::Copy("$tags\計測1\new_$f", "$tags\計測2\new_$f") } })
    $big = "$tags\人物"; $many = [IO.Directory]::GetFiles($big).Count
    "$many 枚のタグの改名の応答: {0:N0}ms" -f (Ms { [IO.Directory]::Move($big, "$tags\改名後") })
    '同じタグの削除の応答（書き込み中）: {0:N0}ms' -f (Ms { [IO.Directory]::Delete("$tags\改名後") })
} finally {
    '残りをすべて書いて終了: {0:N0}ms' -f (Ms { & "$bin\rusttagfs.exe" unmount $Drive })
}
