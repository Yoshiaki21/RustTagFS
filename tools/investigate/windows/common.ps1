# 調査の台本で共通に使う部品。ほかの台本から . で読み込む
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, Microsoft.VisualBasic

$Repo = (Resolve-Path "$PSScriptRoot\..\..\..").Path
$Probe = Join-Path $Repo 'target\debug\examples\probe.exe'
if (-not $Drive) { $Drive = 'R:' }
$Shell = New-Object -ComObject Shell.Application

# 実物の元フォルダを、種から作る。a.png には 風景 と 海 の両方を付ける
function New-Source([string]$Work, [string]$To) {
    New-Item -ItemType Directory -Force $To | Out-Null
    Copy-Item "$Work\seed\タグあり\風景\*", "$Work\seed\タグなし\*" $To
    $argfile = "$To.args"
    [IO.File]::WriteAllLines($argfile, [string[]]@('-charset', 'filename=utf8', '-overwrite_original', '-q', '-XMP-dc:Subject+=海', "$To\a.png"), (New-Object System.Text.UTF8Encoding $false))
    & (Get-Command exiftool).Source '-@' $argfile
    if ($LASTEXITCODE -ne 0) { throw 'exiftool に失敗' }
}

# シナリオごとに、種から作り直したドライブを立てる。-Real のときは実物をマウントし、記録には画面の文言と結果だけを残す
function Start-Probe([string]$Work, [string]$Name, [string[]]$Options = @()) {
    Stop-Probe
    if ($Real) {
        $dir = Join-Path $Work "real\$Name"
        if (Test-Path -LiteralPath $dir) { throw "既にある: $dir" }
        New-Source $Work "$dir\src"
        $script:Log = "$dir\operation.log"
        [IO.File]::WriteAllText($script:Log, '')
        $info = New-Object Diagnostics.ProcessStartInfo (Join-Path $Repo 'target\release\rusttagfs.exe'), "mount `"$dir\src`" $Drive"
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $info.EnvironmentVariables['APPDATA'] = $info.EnvironmentVariables['LOCALAPPDATA'] = $dir
        $script:ProbeProcess = [Diagnostics.Process]::Start($info)
        Wait-Until { [IO.Directory]::Exists("$Drive\タグあり") } 10 'マウントされない'
        return
    }
    $log = Join-Path $Work "logs\$Name.log"
    Remove-Item -LiteralPath $log -ErrorAction SilentlyContinue
    $script:ProbeProcess = Start-Process -FilePath $Probe -PassThru -WindowStyle Hidden `
        -ArgumentList (@($Drive, "`"$log`"", "`"$Work\seed`"") + $Options)
    Wait-Until { Test-Path "$Drive\" } 10 'マウントされない'
    $script:Log = $log
}

function Stop-Probe {
    if ($script:ProbeProcess -and -not $script:ProbeProcess.HasExited) {
        Stop-Process -Id $script:ProbeProcess.Id -Force
        $script:ProbeProcess.WaitForExit()
        Wait-Until { -not (Test-Path "$Drive\") } 10 'アンマウントされない'
    }
}

# 実物の仮想フォルダの中身を記録する
function Show-Tree {
    if (-not $Real) { return }
    foreach ($d in @([IO.Directory]::GetDirectories("$Drive\タグあり")) + "$Drive\タグなし") {
        Mark "結果 $($d.Substring(3)): $(([IO.Directory]::GetFiles($d) | Split-Path -Leaf) -join ', ')"
    }
    $src = Join-Path (Split-Path $script:Log) 'src'
    Mark "結果 元フォルダ: $((Get-ChildItem -Recurse -File $src | ForEach-Object { $_.FullName.Substring($src.Length + 1) } | Where-Object { $_ -notlike '.*' }) -join ', ')"
    $trash = @(Get-ChildItem -Recurse -File "$src\.trash" -ErrorAction SilentlyContinue)
    Mark "結果 .trash: $(($trash | ForEach-Object { $_.Name -replace '^[0-9a-f]{32}_' }) -join ', ')"
}

# 台本を複数のプロセスに分けて同時に動かす。それぞれ別のドライブ文字を使うので、記録は混ざらない
#   $Run は台本の回（"変種|シナリオ" の列）。空いているドライブ文字へ順に割り振る
function Start-Parallel([string]$Script, [string]$Work, [string[]]$Run, [int]$Max = 12) {
    $used = (Get-PSDrive -PSProvider FileSystem).Name
    $letters = @('R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'L', 'M', 'N', 'O', 'P', 'Q' | Where-Object { $used -notcontains $_ } |
        Select-Object -First ([Math]::Min($Max, $Run.Count)))
    if (-not $letters) { throw '空いているドライブ文字がない' }
    $children = for ($i = 0; $i -lt $letters.Count; $i++) {
        $mine = for ($j = $i; $j -lt $Run.Count; $j += $letters.Count) { $Run[$j] }
        $out = Join-Path $Work "logs\worker-$($letters[$i]).txt"
        $p = Start-Process powershell -PassThru -WindowStyle Hidden -RedirectStandardOutput $out -RedirectStandardError "$out.err" -ArgumentList @(
            '-NoProfile', '-STA', '-ExecutionPolicy', 'Bypass', '-File', ('"' + $Script + '"'), ('"' + $Work + '"'),
            '-Drive', "$($letters[$i]):", '-Run', ('"' + ($mine -join ';') + '"')
            if ($Real) { '-Real' })
        [void]$p.Handle   # 終了コードを後で読むため
        @{ P = $p; Out = $out }
    }
    foreach ($c in $children) {
        $c.P.WaitForExit()
        Get-Content $c.Out
        Get-Content "$($c.Out).err"
        if ($c.P.ExitCode -ne 0) { Write-Warning "$($c.Out) の終了コード $($c.P.ExitCode)" }
    }
}

# 記録に区切りを入れる（調査用ドライブは記録を開いたままなので、追記で書く）
function Mark([string]$text) {
    $f = [IO.File]::Open($script:Log, 'Append', 'Write', 'ReadWrite')
    $b = [Text.Encoding]::UTF8.GetBytes("---------- $text`n")
    $f.Write($b, 0, $b.Length); $f.Close()
    Write-Host "  $text"
}

# 条件が満たされるまで待つ。その間に出た確認画面は、文言を記録して $Answer のボタンを押す
$script:Answer = $null
function Wait-Until([scriptblock]$Cond, [int]$Seconds, [string]$Message) {
    $end = (Get-Date).AddSeconds($Seconds)
    while (-not (& $Cond)) {
        Handle-Dialogs
        if ($script:Pending -and $script:Pending.Handle.IsCompleted -and $script:Pending.PS.HadErrors) { throw "操作が失敗した: $Message" }
        if ((Get-Date) -gt $end) { throw "時間切れ: $Message" }
        Start-Sleep -Milliseconds 100
    }
}

function Handle-Dialogs {
    $root = [Windows.Automation.AutomationElement]::RootElement
    $cond = New-Object Windows.Automation.PropertyCondition ([Windows.Automation.AutomationElement]::ProcessIdProperty), $PID
    foreach ($w in $root.FindAll('Children', $cond)) {
        if ($w.Current.Name -match '完了$') { continue }   # 進行状況の画面。閉じると操作が中止される
        $texts = $w.FindAll('Descendants', [Windows.Automation.Condition]::TrueCondition) |
            ForEach-Object { $_.Current.Name } | Where-Object { $_ } | Select-Object -Unique
        $line = "画面「$($w.Current.Name)」: " + ($texts -join ' / ')
        if ($script:Log) { Mark $line } else { Write-Host $line }
        $buttons = $w.FindAll('Descendants', (New-Object Windows.Automation.PropertyCondition ([Windows.Automation.AutomationElement]::ControlTypeProperty), ([Windows.Automation.ControlType]::Button)))
        $target = $buttons | Where-Object { $script:Answer -and $_.Current.Name -like $script:Answer } | Select-Object -First 1
        if (-not $target) { $target = $buttons | Where-Object { $_.Current.Name -match '^(はい|OK|続行|Yes)' } | Select-Object -First 1 }
        if ($target) {
            Mark "  押す: $($target.Current.Name)"
            $target.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        } else {
            Mark '  押せるボタンがない。閉じる'
            $w.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern).Close()
        }
        Start-Sleep -Milliseconds 300
    }
}

# 記録が1.5秒増えなくなるまで待つ（操作の後に遅れて来る呼び出しも拾うため）
function Settle {
    $last = -1; $quiet = Get-Date
    while (((Get-Date) - $quiet).TotalSeconds -lt 1.5) {
        Handle-Dialogs
        $len = (Get-Item $script:Log).Length
        if ($len -ne $last) { $last = $len; $quiet = Get-Date }
        Start-Sleep -Milliseconds 100
    }
}

function Item([string]$path) {
    $dir = $Shell.NameSpace((Split-Path $path))
    if (-not $dir) { throw "フォルダがない: $path" }
    $item = $dir.ParseName((Split-Path $path -Leaf))
    if (-not $item) { throw "ない: $path" }
    $item
}

# 操作は別のスレッドで行う。確認画面が出ている間も、こちらで文言を記録してボタンを押せるように
function Async([scriptblock]$Block, [object[]]$Arguments) {
    $rs = [RunspaceFactory]::CreateRunspace()
    $rs.ApartmentState = 'STA'
    $rs.Open()
    $init = [PowerShell]::Create()
    $init.Runspace = $rs
    [void]$init.AddScript('Add-Type -AssemblyName Microsoft.VisualBasic').Invoke()
    $init.Dispose()
    $ps = [PowerShell]::Create()
    $ps.Runspace = $rs
    [void]$ps.AddScript($Block.ToString())
    foreach ($a in $Arguments) { [void]$ps.AddArgument($a) }
    $script:Pending = @{ PS = $ps; Handle = $ps.BeginInvoke() }
}

# 別のスレッドの操作が終わるまで待つ。失敗は記録に残す
function Wait-Async([int]$Seconds = 30) {
    if (-not $script:Pending) { return }
    Wait-Until { $script:Pending.Handle.IsCompleted } $Seconds '操作が終わらない'
    $ps = $script:Pending.PS
    foreach ($e in $ps.Streams.Error) { Mark "操作の失敗: $e" }
    try { [void]$ps.EndInvoke($script:Pending.Handle) } catch { Mark "操作の失敗: $($_.Exception.InnerException.Message)" }
    $ps.Runspace.Close(); $ps.Dispose()
    $script:Pending = $null
}

# エクスプローラーと同じコピー処理（IFileOperation）でコピー・移動する。確認画面も同じものが出る
function Copy-Paste([string]$from, [string]$toDir, [string]$verb = 'copy') {
    Async {
        param($from, $toDir, $verb)
        $shell = New-Object -ComObject Shell.Application
        $item = $shell.NameSpace((Split-Path $from)).ParseName((Split-Path $from -Leaf))
        $dir = $shell.NameSpace($toDir)
        if ($verb -eq 'cut') { $dir.MoveHere($item) } else { $dir.CopyHere($item) }
    } @($from, $toDir, $verb)
}

# エクスプローラーの F2 と同じく、シェルの名前の変更で改名する
function Rename-Item2([string]$path, [string]$to) {
    Async {
        param($path, $to)
        $shell = New-Object -ComObject Shell.Application
        $shell.NameSpace((Split-Path $path)).ParseName((Split-Path $path -Leaf)).Name = $to
    } @($path, $to)
}

# Delete キーと同じく、ごみ箱へ移す。$How が DeletePermanently なら Shift+Delete と同じ
function Delete-Item([string]$path, [string]$How = 'SendToRecycleBin') {
    Async {
        param($path, $how)
        if (Test-Path -PathType Container $path) {
            [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory($path, 'AllDialogs', $how)
        } else {
            [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile($path, 'AllDialogs', $how)
        }
    } @($path, $How)
}
