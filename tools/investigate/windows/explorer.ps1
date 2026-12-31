# エクスプローラーと同じシェルの処理で操作し、調査用ドライブへの呼び出しを記録する
#   explorer.ps1 <作業フォルダ（seed.ps1 で作ったもの）> [-Only シナリオ名,...]
# 記録は <作業フォルダ>\logs\<シナリオ>,<変種>.log。要約は summary.ps1 で見る
# -Real は、調査用ドライブの代わりに実物をマウントし、<作業フォルダ>\real\ に画面の文言と結果を残す
# 全シナリオを、別々のドライブ文字で同時に動かす。-Drive と -Run は、分けて起動した側が使う
param([Parameter(Mandatory)][string]$Work, [string[]]$Only = @(), [string]$Drive, [string]$Run, [switch]$Real)
. "$PSScriptRoot\common.ps1"

$R = $Drive
$Out = Join-Path $Work 'out'
$Mine = Join-Path $Work "run-$($Drive[0])"   # 同時に動く台本どうしで共有しない場所
$Away = Join-Path $Mine 'away'
New-Item -ItemType Directory -Force $Mine | Out-Null

$scenarios = [ordered]@{
    '外からコピー' = { Copy-Paste "$Out\new.png" "$R\タグあり\海"; Wait-Until { Test-Path "$R\タグあり\海\new.png" } 20 'コピー' }
    '外からタグなしへコピー' = { Copy-Paste "$Out\new.jpg" "$R\タグなし"; Wait-Until { Test-Path "$R\タグなし\new.jpg" } 20 'コピー' }
    '仮想内でコピー' = { Copy-Paste "$R\タグあり\風景\b.jpg" "$R\タグあり\海"; Wait-Until { Test-Path "$R\タグあり\海\b.jpg" } 20 'コピー' }
    '仮想内でタグなしへコピー' = { Copy-Paste "$R\タグあり\風景\b.jpg" "$R\タグなし"; Wait-Until { Test-Path "$R\タグなし\b.jpg" } 20 'コピー' }
    '仮想内で移動' = { Copy-Paste "$R\タグあり\風景\b.jpg" "$R\タグあり\海" 'cut'; Wait-Until { -not (Test-Path "$R\タグあり\風景\b.jpg") } 20 '移動' }
    'タグなしへ移動' = { Copy-Paste "$R\タグあり\風景\b.jpg" "$R\タグなし" 'cut'; Wait-Until { -not (Test-Path "$R\タグあり\風景\b.jpg") } 20 '移動' }
    'タグなしから移動' = { Copy-Paste "$R\タグなし\d.png" "$R\タグあり\風景" 'cut'; Wait-Until { -not (Test-Path "$R\タグなし\d.png") } 20 '移動' }
    '外から移動' = {
        Copy-Item "$Out\new.png" "$Mine\new-move.png" -Force
        Copy-Paste "$Mine\new-move.png" "$R\タグあり\海" 'cut'; Wait-Until { -not (Test-Path "$Mine\new-move.png") } 20 '移動'
    }
    'タグから外へ移動' = {
        New-Item -ItemType Directory -Force $Away | Out-Null; Remove-Item "$Away\*" -Force
        Copy-Paste "$R\タグあり\風景\b.jpg" $Away 'cut'; Wait-Until { -not (Test-Path "$R\タグあり\風景\b.jpg") } 20 '移動'
    }
    'タグなしから外へ移動' = {
        New-Item -ItemType Directory -Force $Away | Out-Null; Remove-Item "$Away\*" -Force
        Copy-Paste "$R\タグなし\d.png" $Away 'cut'; Wait-Until { -not (Test-Path "$R\タグなし\d.png") } 20 '移動'
    }
    '外へコピー' = {
        New-Item -ItemType Directory -Force $Away | Out-Null; Remove-Item "$Away\*" -Force
        Copy-Paste "$R\タグあり\風景\a.png" $Away; Wait-Until { Test-Path "$Away\a.png" } 20 'コピー'
    }
    '外から上書きコピー' = {
        # 同じ名前で中身の違う画像を、置き換えて貼り付ける
        New-Item -ItemType Directory -Force "$Mine\same" | Out-Null
        Copy-Item "$Out\new.png" "$Mine\same\a.png" -Force
        $script:Answer = '*置き換え*'
        Copy-Paste "$Mine\same\a.png" "$R\タグあり\風景"
        Wait-Until { (Get-Item "$R\タグあり\風景\a.png").Length -eq (Get-Item "$Out\new.png").Length } 20 '上書き'
    }
    '仮想内で同名へ移動' = {
        # 風景と海の a.png は同じ画像。移動先に同じ名前がある
        $script:Answer = '*置き換え*'
        Copy-Paste "$R\タグあり\海\a.png" "$R\タグあり\風景" 'cut'; Wait-Until { -not (Test-Path "$R\タグあり\海\a.png") } 20 '移動'
    }
    '改名' = { Rename-Item2 "$R\タグあり\風景\b.jpg" 'b2.jpg'; Wait-Until { Test-Path "$R\タグあり\風景\b2.jpg" } 10 '改名' }
    '既にある名前へ改名' = {
        Copy-Paste "$R\タグなし\d.png" "$R\タグあり\風景" 'cut'; Wait-Until { -not (Test-Path "$R\タグなし\d.png") } 20 '移動'; Wait-Async
        Rename-Item2 "$R\タグあり\風景\a.png" 'd.png'; Wait-Async 8
    }
    # 仮想フォルダでは、名前は全体で一意。見えていない画像とも重なる
    'ほかのフォルダにある名前へ改名' = { Rename-Item2 "$R\タグあり\風景\a.png" 'd.png'; Wait-Async 8 }
    '固定のフォルダの改名' = { Rename-Item2 "$R\タグなし" 'x'; Wait-Async 8 }
    '固定のフォルダの削除' = { Delete-Item "$R\タグあり"; Wait-Async 8 }
    '固定のフォルダの削除（タグなし）' = { Delete-Item "$R\タグなし"; Wait-Async 8 }
    '固定のフォルダを外へ移動' = { New-Item -ItemType Directory -Force $Away | Out-Null; Copy-Paste "$R\タグなし" $Away 'cut'; Wait-Async 8 }
    '全体を外へ移動' = { New-Item -ItemType Directory -Force $Away | Out-Null; Copy-Paste "$R\タグあり" $Away 'cut'; Wait-Async 8 }
    'タグフォルダをタグなしへ移動' = { Copy-Paste "$R\タグあり\海" "$R\タグなし" 'cut'; Wait-Async 8 }
    'タグフォルダをタグフォルダへ移動' = { Copy-Paste "$R\タグあり\海" "$R\タグあり\風景" 'cut'; Wait-Async 8 }
    'タグフォルダを外へ移動' = { New-Item -ItemType Directory -Force $Away | Out-Null; Copy-Paste "$R\タグあり\海" $Away 'cut'; Wait-Async 8 }
    'ルートへのフォルダの作成' = { $Shell.NameSpace("$R\").NewFolder('山'); Wait-Async 8 }
    '拡張子の変更' = { Rename-Item2 "$R\タグあり\風景\b.jpg" 'b.png'; Wait-Until { Test-Path "$R\タグあり\風景\b.png" } 10 '改名' }
    'フォルダの改名' = { Rename-Item2 "$R\タグあり\海" '海2'; Wait-Until { Test-Path "$R\タグあり\海2" } 10 '改名' }
    'フォルダの作成' = { $Shell.NameSpace("$R\タグあり").NewFolder('山'); Wait-Until { Test-Path "$R\タグあり\山" } 10 '作成' }
    'ごみ箱へ（タグ）' = { Delete-Item "$R\タグあり\風景\b.jpg"; Wait-Until { -not (Test-Path "$R\タグあり\風景\b.jpg") } 20 '削除' }
    'ごみ箱へ（タグなし）' = { Delete-Item "$R\タグなし\d.png"; Wait-Until { -not (Test-Path "$R\タグなし\d.png") } 20 '削除' }
    'ごみ箱へ（フォルダ）' = { Delete-Item "$R\タグあり\海"; Wait-Until { -not (Test-Path "$R\タグあり\海") } 20 '削除' }
    '完全に削除（タグ）' = {
        Delete-Item "$R\タグあり\風景\b.jpg" 'DeletePermanently'; Wait-Until { -not (Test-Path "$R\タグあり\風景\b.jpg") } 20 '削除'
    }
    '完全に削除（フォルダ）' = {
        Delete-Item "$R\タグあり\海" 'DeletePermanently'; Wait-Until { -not (Test-Path "$R\タグあり\海") } 20 '削除'
    }
    'ごみ箱から戻す' = {
        Delete-Item "$R\タグあり\風景\b.jpg"; Wait-Until { -not (Test-Path "$R\タグあり\風景\b.jpg") } 20 '削除'
        Settle; Mark 'ここから戻す'
        $bin = $Shell.NameSpace(10)
        $item = $bin.Items() | Where-Object { $_.Path -like "$R\*" } | Select-Object -First 1
        if (-not $item) { throw 'ごみ箱に見つからない' }
        $item.InvokeVerb('undelete'); Wait-Until { Test-Path "$R\タグあり\風景\b.jpg" } 20 '戻す'
    }
    'ごみ箱を空にする' = {
        Delete-Item "$R\タグあり\風景\b.jpg"; Wait-Until { -not (Test-Path "$R\タグあり\風景\b.jpg") } 20 '削除'
        Settle; Mark 'ここから空にする'
        $bin = $Shell.NameSpace(10)
        $item = $bin.Items() | Where-Object { $_.Path -like "$R\*" } | Select-Object -First 1
        if (-not $item) { throw 'ごみ箱に見つからない' }
        $item.InvokeVerb('delete')
        Wait-Until { -not ($Shell.NameSpace(10).Items() | Where-Object { $_.Path -like "$R*" }) } 20 '空にする'
    }
}

$variants = [ordered]@{
    'temporary' = @('--temporary')
    'plain' = @()
    # 中身のあるフォルダの削除を受け付ける
    'tree' = @('--remove-tree')
}
if ($Real) { $variants = [ordered]@{ 'plain' = @() } }
# 変種ごとに、意味のあるシナリオだけを動かす
$limited = @{ tree = @('ごみ箱へ（フォルダ）', '完全に削除（フォルダ）') }

if (-not $Run) {
    $all = foreach ($v in $variants.Keys) {
        foreach ($name in $scenarios.Keys) {
            if ($limited[$v] -and $limited[$v] -notcontains $name) { continue }
            if (-not $Only.Count -or $Only -contains $name) { "$v|$name" }
        }
    }
    Start-Parallel $PSCommandPath $Work @($all)
    return
}
try {
    foreach ($turn in $Run -split ';') {
        $v, $name = $turn -split '\|'
        Write-Host "$name ($v)"
        Start-Probe $Work "$name,$v" $variants[$v]
        $script:Answer = $null
        Settle; Mark "開始 $name"
        try { & $scenarios[$name]; Wait-Async } catch { Mark "失敗: $_"; try { Wait-Async 5 } catch {} }
        Settle; Show-Tree; Mark "終了 $name"
    }
} finally { Stop-Probe }
