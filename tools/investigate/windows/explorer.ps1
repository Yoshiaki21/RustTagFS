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

Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$Uia = [Windows.Automation.AutomationElement]

function Open-Window([string]$Path) {
    Start-Process explorer.exe $Path
    Wait-Until { Find-Window $Path } 15 'ウィンドウが開かない'
}
function Find-Window([string]$Path) { $Shell.Windows() | Where-Object { try { $_.Document.Folder.Self.Path -eq $Path } catch { $false } } | Select-Object -First 1 }
function Close-Window([string]$Path) { $w = Find-Window $Path; if ($w) { $w.Quit() } }

# ウィンドウに見えている項目の名前。シェルに一覧を取り直させず、画面の部品から読む
function Read-Window([string]$Title) {
    $w = Find-Window $(if ($Title -eq 'タグなし') { "$R\タグなし" } else { "$R\タグあり\$Title" })
    if (-not $w) { return '（ウィンドウがない）' }
    $root = $Uia::FromHandle([IntPtr]$w.HWND)
    $type = New-Object Windows.Automation.PropertyCondition $Uia::ClassNameProperty, 'UIItem'
    (@($root.FindAll('Descendants', $type) | ForEach-Object { $_.Current.Name }) | Sort-Object) -join ', '
}

Add-Type -Namespace Native -Name Window -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string name, string title);
[DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr window, int kind, out int value, int size);
'@

# 画面に出ている通知の文章。通知のウィンドウは使い回され、出ていない間は隠されている（RootElement の子には現れない）
function Find-Toast([string]$Text) {
    $script:Toast = $null
    $all = [Windows.Automation.Condition]::TrueCondition
    try {
        Wait-Until {
            $h = [IntPtr]::Zero
            while (($h = [Native.Window]::FindWindowEx([IntPtr]::Zero, $h, 'Windows.UI.Core.CoreWindow', [NullString]::Value)) -ne [IntPtr]::Zero) {
                $hidden = 0
                [void][Native.Window]::DwmGetWindowAttribute($h, 14, [ref]$hidden, 4)
                if ($hidden) { continue }
                $names = @($Uia::FromHandle($h).FindAll('Descendants', $all) | ForEach-Object { $_.Current.Name } | Where-Object { $_ })
                if ("$names" -like "*$Text*") { $script:Toast = ($names | Select-Object -Unique) -join ' / ' }
            }
            $script:Toast
        } 8 '通知が見つからない'
    } catch { return "見つからない（$_）" }
    $script:Toast
}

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
        # 実物は、書かれた後にタグを足すので、大きさでは比べられない
        $trash = Join-Path (Split-Path $script:Log) 'src\.trash'
        Wait-Until {
            if ($Real) { Test-Path $trash } else { (Get-Item "$R\タグあり\風景\a.png").Length -eq (Get-Item "$Out\new.png").Length }
        } 20 '上書き'
    }
    '壊れた画像を外から移動' = {
        # 閉じた後の失敗は、エクスプローラーには伝わらない。通知が出て、中身が failed に残ること
        $all = [IO.File]::ReadAllBytes("$Out\new.png")
        [IO.File]::WriteAllBytes("$Mine\broken.png", $all[0..($all.Length - 100)])
        Copy-Paste "$Mine\broken.png" "$R\タグあり\海" 'cut'; Wait-Until { -not (Test-Path "$Mine\broken.png") } 20 '移動'
        if ($Real) {
            $src = Join-Path (Split-Path $script:Log) 'src'
            Mark "failed: $((Get-ChildItem "$src\.rusttagfs\failed" | ForEach-Object { $_.Length }) -join ', ') バイト（元は $($all.Length - 99) バイト）"
            Mark "通知: $(Find-Toast '取り込めない')"
        }
    }
    # 開いたままのウィンドウに、マウント越しではない変更が現れること（-Real だけ）
    '開いたままの表示' = {
        $src = Join-Path (Split-Path $script:Log) 'src'
        Open-Window "$R\タグあり\海"
        try {
            Mark "最初の表示: $(Read-Window '海')"
            Copy-Item "$src\a.png" "$src\外から.png"
            Wait-Until { (Read-Window '海') -like '*外から*' } 10 '外部での追加が現れない'; Mark "外部での追加: $(Read-Window '海')"
            Remove-Item -LiteralPath "$src\外から.png"
            Wait-Until { (Read-Window '海') -notlike '*外から*' } 10 '外部での削除が現れない'; Mark "外部での削除: $(Read-Window '海')"
        } finally { Close-Window "$R\タグあり\海" }
        Open-Window "$R\タグなし"
        try {
            [IO.File]::Delete("$R\タグあり\風景\b.jpg")
            Wait-Until { (Read-Window 'タグなし') -like '*b*' } 10 'ほかのフォルダへの波及が現れない'; Mark "タグを外した画像: $(Read-Window 'タグなし')"
        } finally { Close-Window "$R\タグなし" }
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
