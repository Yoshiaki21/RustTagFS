# 一覧の速度の計測（Windows）。画像を生成してマウントし、約5千枚のタグフォルダの一覧の時間を測る。
#   list.ps1 <存在しない作業フォルダ> [枚数] [ドライブ]
# 先に次を実行しておく: cargo build --release -p rusttagfs; cargo build --release -p tagfs-core --example scan_bench
param([Parameter(Mandatory)][string]$Work, [int]$Count = 22000, [string]$Drive = 'R:')
$ErrorActionPreference = 'Stop'
if (Test-Path -LiteralPath $Work) { throw "既にある: $Work" }
$bin = Join-Path (Resolve-Path "$PSScriptRoot\..\..").Path 'target\release'
& "$bin\examples\scan_bench.exe" $Work $Count
if ($LASTEXITCODE -ne 0) { throw '画像を作れない' }
$Work = (Resolve-Path -LiteralPath $Work).Path
# 利用者の設定とDBを使わない
$env:APPDATA = $env:LOCALAPPDATA = "$Work\data"
New-Item -ItemType Directory -Force "$Work\data" | Out-Null

function Ms([scriptblock]$Block) {
    $w = [Diagnostics.Stopwatch]::StartNew()
    $n = & $Block
    '{0:N1}ms（{1}件）' -f $w.Elapsed.TotalMilliseconds, $n
}
$big = "$Drive\タグあり\人物"
foreach ($turn in 1..4) {
    $info = New-Object Diagnostics.ProcessStartInfo "$bin\rusttagfs.exe", "mount `"$Work\src`" $Drive"
    $info.UseShellExecute = $false
    $info.RedirectStandardOutput = $true
    # 既定の文字コードで読むと、行末の「）」が改行を巻き込み、行の終わりが見つからない
    $info.StandardOutputEncoding = [Text.Encoding]::UTF8
    $info.RedirectStandardError = $true
    $info.CreateNoWindow = $true
    $w = [Diagnostics.Stopwatch]::StartNew()
    $p = [Diagnostics.Process]::Start($info)
    [void]$p.StandardOutput.ReadLine()
    $start = '{0:N0}ms' -f $w.Elapsed.TotalMilliseconds
    try {
        # 大きさと日時も一緒に返る、エクスプローラーと同じ種類の一覧
        $list = { (New-Object IO.DirectoryInfo $big).GetFileSystemInfos().Count }
        $first = Ms $list
        $second = Ms $list
        # 1枚ずつ属性を問い合わせる
        $names = [IO.Directory]::GetFiles($big)
        $each = Ms { foreach ($n in $names) { [void][IO.File]::GetAttributes($n) }; $names.Count }
        "$turn 回目: 起動 $start / 一覧 初回 $first / 一覧 2回目 $second / 1枚ずつの属性 $each"
    } finally {
        $p.Kill(); $p.WaitForExit()
    }
}
