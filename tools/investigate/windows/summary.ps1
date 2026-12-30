# 調査用ドライブの記録から、状態を変える呼び出しだけを抜き出す
#   summary.ps1 <記録>,...
# - 情報を見るだけの open と、一覧・close は省く。関係のない常駐ソフトの open も省く
# - 続けて来る read / write は、回数・合計・1回の大きさにまとめる
param([Parameter(Mandatory)][string[]]$Logs)

$noise = 'Dropbox\.exe|MsMpEng\.exe|SearchProtocolHost\.exe|SearchIndexer\.exe'
# 書き込み・追記・削除・属性や権限の変更のどれかを求めているか
$changing = 0x2 -bor 0x4 -bor 0x100 -bor 0x10000 -bor 0x40000 -bor 0x80000

foreach ($log in $Logs) {
    "=== $(Split-Path $log -Leaf)"
    $names = @{}; $on = $false; $io = $null
    $show = { if ($io) { "  $($io.op) $($io.h) $($names[$io.h]) x$($io.n) 計$($io.sum) 1回$(($io.sizes.Keys | Sort-Object) -join ',')" } }
    foreach ($line in [IO.File]::ReadLines($log)) {
        if ($line.StartsWith('-----')) {
            & $show; $io = $null
            if ($line -match '開始') { $on = $true }
            if ($on) { $line.TrimStart('-', ' ') }
            continue
        }
        if ($line -notmatch '^\s*[\d.]+ (.*)$') { continue }
        $body = $Matches[1]
        if ($body -match $noise) { continue }
        $open = $null
        if ($body -match '^\S+ (open|create) (h\d+) "(.*?)" .*?granted=0x(\w+)') {
            $open = @{ op = $Matches[1]; path = $Matches[3]; access = [Convert]::ToInt64($Matches[4], 16) }
            $names[$Matches[2]] = $Matches[3]
        }
        if (-not $on) { continue }
        if ($body -match '^(read|write) (h\d+) off=\d+ len=(\d+).*-> \S+ ?(\d*)$') {
            $op, $h, $len, $got = $Matches[1], $Matches[2], [long]$Matches[3], $Matches[4]
            if (-not $io -or $io.op -ne $op -or $io.h -ne $h) {
                & $show; $io = @{ op = $op; h = $h; n = 0; sum = 0L; sizes = @{} }
            }
            $io.n++; $io.sizes[$len] = 1
            $io.sum += $(if ($got) { [long]$got } else { $len })
            continue
        }
        if ($open -and $open.op -eq 'open' -and $body.Contains('-> OK') -and -not (($open.access -band $changing) -and $open.path -ne '\')) { continue }
        if ($body -match '^(close|read_directory)' -or $body -match '^cleanup.*flags=\[(AccessTime)?\]$') { continue }
        & $show; $io = $null
        "  $body"
    }
    & $show
}
