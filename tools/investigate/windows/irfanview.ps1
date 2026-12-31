# IrfanView を操作し、調査用ドライブへの呼び出しを記録する
#   irfanview.ps1 <作業フォルダ（seed.ps1 で作ったもの）> [-Only シナリオ名,...] [-Strict]
# -Strict は、画像でも一時ファイルでもない名前の作成を拒否したときの動きを見る（記録の名前に strict- が付く）
# -Real は、調査用ドライブの代わりに実物をマウントし、<作業フォルダ>\real\ に画面の文言と結果を残す
# 記録は <作業フォルダ>\logs\iv-<シナリオ>,<形式>.log。保存された画像は <作業フォルダ>\result\ に写す
# 利用者の設定の写しを使い、元の設定は変えない。メニューの番号は 4.76（日本語）で調べたもの
param([Parameter(Mandatory)][string]$Work, [string[]]$Only = @(), [string]$Drive, [string]$Run, [switch]$Strict, [switch]$Real)
. "$PSScriptRoot\common.ps1"
Add-Type @'
using System; using System.Text; using System.Collections.Generic; using System.Runtime.InteropServices;
public static class Win {
    delegate bool Proc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(Proc p, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr h, Proc p, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern int GetDlgCtrlID(IntPtr h);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendMessageTimeout(IntPtr h, uint m, IntPtr w, StringBuilder l, uint f, uint t, out IntPtr r);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendMessageTimeout(IntPtr h, uint m, IntPtr w, string l, uint f, uint t, out IntPtr r);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
    public static List<IntPtr> Top(int pid) {
        var v = new List<IntPtr>();
        EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); if (p == pid && IsWindowVisible(h)) v.Add(h); return true; }, IntPtr.Zero);
        return v;
    }
    public static List<IntPtr> Children(IntPtr w) {
        var v = new List<IntPtr>();
        EnumChildWindows(w, (h, l) => { if (IsWindowVisible(h)) v.Add(h); return true; }, IntPtr.Zero);
        return v;
    }
    public static string Class(IntPtr h) { var s = new StringBuilder(128); GetClassName(h, s, 128); return s.ToString(); }
    public static string Text(IntPtr h) { var s = new StringBuilder(2048); IntPtr r; SendMessageTimeout(h, 0x0D, (IntPtr)2048, s, 2, 2000, out r); return s.ToString(); }
    public static void SetText(IntPtr h, string t) { IntPtr r; SendMessageTimeout(h, 0x0C, IntPtr.Zero, t, 2, 2000, out r); }
    public static void Click(IntPtr h) { PostMessage(h, 0xF5, IntPtr.Zero, IntPtr.Zero); }
    public static void Command(IntPtr h, int id) { PostMessage(h, 0x111, (IntPtr)id, IntPtr.Zero); }
    public static void Close(IntPtr h) { PostMessage(h, 0x10, IntPtr.Zero, IntPtr.Zero); }
}
'@

$iview = 'C:\Program Files\IrfanView\i_view64.exe'
$Mine = Join-Path $Work "run-$($Drive[0])"
$folder = "$Drive\タグあり\風景"
$files = @{ png = 'a.png'; jpg = 'b.jpg'; jxl = 'c.jxl' }
$command = @{ 改名 = 1137; 移動 = 1116; コピー = 1053; 削除 = 1060; 保存 = 1148; 別名 = 1149; リサイズ = 1139 }

function Open-View([string]$path, [string]$ext) {
    # 保存の形式と、保存・コピー・移動の画面の初期値を、写した設定で決めておく
    $ini = Join-Path $Mine 'ini'
    New-Item -ItemType Directory -Force $ini | Out-Null
    $text = (Get-Content "$Work\ini\i_view64.ini" -Raw) -replace '(?m)^OneInstance=1', 'OneInstance=0' `
        -replace '(?m)^SaveExtension=.*$', "SaveExtension=$ext" `
        -replace '(?m)^SaveDir=.*$', "SaveDir=$folder\"   # 利用者のフォルダへ書かせない
    [IO.File]::WriteAllText("$ini\i_view64.ini", $text, [Text.Encoding]::Unicode)
    $script:View = Start-Process $iview -PassThru -ArgumentList "`"$path`"", "/ini=$ini\"
    Wait-Until { $script:View.Refresh(); $script:View.MainWindowTitle -like "*$(Split-Path $path -Leaf)*" } 10 'IrfanView が開かない'
    $script:Main = $script:View.MainWindowHandle
    $script:Seen = @{}
}

function Close-View {
    if ($script:View -and -not $script:View.HasExited) {
        [Win]::Close($script:Main)
        if (-not $script:View.WaitForExit(3000)) { Mark 'IrfanView が閉じない。止める'; Stop-Process -Id $script:View.Id -Force }
    }
    $script:View = $null
}

# IrfanView が出している画面（本体と、補助の小さな画面を除く）
function Get-Dialog {
    foreach ($h in [Win]::Top($script:View.Id)) {
        if ($h -eq $script:Main -or [Win]::Class($h) -ne '#32770') { continue }
        if (-not $script:Seen[$h]) {
            $script:Seen[$h] = $true
            $parts = [Win]::Children($h) | ForEach-Object { $t = [Win]::Text($_); if ($t) { "$([Win]::Class($_))#$([Win]::GetDlgCtrlID($_))=$t" } }
            Mark "画面「$([Win]::Text($h))」: $(($parts -join ' / ') -replace '\s+', ' ')"
        }
        $h
    }
}

# 題名が合う画面を待ち、入力欄を埋めてボタンを押す
function Answer([string]$Title, [string]$Button, [hashtable]$Fill = @{}) {
    $script:Found = $null
    Wait-Until { $script:Found = Get-Dialog | Where-Object { [Win]::Text($_) -match $Title } | Select-Object -First 1; $script:Found } 8 "画面「$Title」が出ない"
    $all = [Win]::Children($script:Found)
    foreach ($id in $Fill.Keys) {
        $edit = $all | Where-Object { [Win]::Class($_) -eq 'Edit' -and [Win]::GetDlgCtrlID($_) -eq $id } | Select-Object -First 1
        if (-not $edit) { throw "入力欄 $id がない" }
        [Win]::SetText($edit, $Fill[$id])
    }
    $b = $all | Where-Object { [Win]::Class($_) -eq 'Button' -and ([Win]::Text($_) -replace '&') -match $Button } | Select-Object -First 1
    if (-not $b) { throw "ボタン「$Button」がない" }
    Mark "  押す: $([Win]::Text($b))"
    [Win]::Click($b)
}

function Do-Resize {
    [Win]::Command($script:Main, $command.リサイズ)
    Answer 'サイズ変更' '^1/2'
    Answer 'サイズ変更' '^OK'
    Settle; Mark 'リサイズした'
}

$scenarios = [ordered]@{
    '開くだけ' = { }
    'リサイズして上書き保存' = { Do-Resize; [Win]::Command($script:Main, $command.保存); Answer '^保存 ' '^保存\(' }
    'リサイズして別名で保存' = {
        Do-Resize; [Win]::Command($script:Main, $command.別名)
        Answer '名前を付けて' '^保存\(' @{ 1148 = "$folder\saved.$ext" }
        Wait-Until { Test-Path "$folder\saved.$ext" } 10 '保存されない'
    }
    'リサイズして名前を付けて上書き' = {
        Do-Resize; [Win]::Command($script:Main, $command.別名)
        Answer '名前を付けて' '^保存\(' @{ 1148 = "$folder\$($files[$ext])" }
    }
    '改名' = { [Win]::Command($script:Main, $command.改名); Answer '^ファイル名変更' '^OK' @{ 1841 = 'b2' } }
    'コピー' = { [Win]::Command($script:Main, $command.コピー); Answer 'コピー先' '^1$' @{ 1610 = "$Drive\タグあり\海" } }
    '移動' = { [Win]::Command($script:Main, $command.移動); Answer '移動先' '^1$' @{ 1610 = "$Drive\タグあり\海" } }
    '削除' = { [Win]::Command($script:Main, $command.削除); Answer '削除' '^はい' }
}

if (-not $Run) {
    New-Item -ItemType Directory -Force "$Work\result" | Out-Null
    $all = foreach ($name in $scenarios.Keys) {
        # コピー・移動・改名・削除は形式によらないので、JPEG だけで調べる
        $exts = if ($name -match '^(改名|コピー|移動|削除)$') { @('jpg') } else { @('png', 'jpg', 'jxl') }
        foreach ($e in $exts) { if (-not $Only.Count -or $Only -contains $name) { "$(if ($Strict) { 'strict-' })$e|$name" } }
    }
    Start-Parallel $PSCommandPath $Work @($all)
    return
}
New-Item -ItemType Directory -Force $Mine | Out-Null
try {
    foreach ($turn in $Run -split ';') {
        $ext, $name = $turn -split '\|'
        Write-Host "$name ($ext)"
        $label = $ext; $options = @('--temporary')
        if ($ext -like 'strict-*') { $ext = $ext -replace '^strict-'; $options += '--strict' }
        Start-Probe $Work "iv-$name,$label" $options
        try {
            Settle; Mark "開始 $name"
            Open-View "$folder\$($files[$ext])" $ext
            Settle; Mark '開いた'
            & $scenarios[$name]
        } catch { Mark "失敗: $_" }
        # 予想していない画面が残っていれば、記録して「はい」か「OK」を押す（「保存」は、書く場所が分からないので押さない）
        for ($i = 0; $i -lt 4; $i++) {
            Settle
            $rest = @(if ($script:View -and -not $script:View.HasExited) { Get-Dialog })
            if (-not $rest) { break }
            # 保存の途中の問い合わせは、利用者のフォルダへの保存を勧めるものかもしれないので断る
            $saving = @($rest | Where-Object { [Win]::Text($_) -match '^(保存|画像を名前)' }).Count -gt 0
            $replace = @($rest | ForEach-Object { [Win]::Children($_) } | Where-Object { [Win]::Text($_) -match '置き換える:' }).Count -gt 0
            $want = if ($saving -and -not $replace) { '^いいえ' } else { '^(はい|OK$|Yes)' }
            $b = $rest | ForEach-Object { [Win]::Children($_) } | Where-Object { [Win]::Class($_) -eq 'Button' -and ([Win]::Text($_) -replace '&') -match $want } | Select-Object -First 1
            if ($b) { Mark "  残った画面で押す: $([Win]::Text($b))"; [Win]::Click($b) } else { break }
        }
        Mark '閉じる'
        Close-View
        Settle; Show-Tree; Mark "終了 $name"
        $to = Join-Path $Work "result\$name,$label"
        New-Item -ItemType Directory -Force $to | Out-Null
        # 起動した後にできたドライブを PowerShell が知らないことがあるので、.NET で読む
        foreach ($d in '風景', '海') {
            if (-not [IO.Directory]::Exists("$Drive\タグあり\$d")) { continue }
            foreach ($f in [IO.Directory]::GetFiles("$Drive\タグあり\$d", "*.$ext")) {
                [IO.File]::Copy($f, (Join-Path $to "$d-$(Split-Path $f -Leaf)"), $true)
            }
        }
    }
} finally { Close-View; Stop-Probe }
