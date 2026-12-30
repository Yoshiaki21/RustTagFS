# 本物のエクスプローラーのウィンドウを開き、その中の項目を操作して、呼び出しを記録する
#   explorer-window.ps1 <作業フォルダ（seed.ps1 で作ったもの）>
# explorer.ps1 は同じ処理を PowerShell の中で動かす。ここでは explorer.exe から同じ呼び出しが来ることと、
# 一覧を開いたときの呼び出し（サムネイルなど）を確かめる
param([Parameter(Mandatory)][string]$Work, [string]$Drive)
. "$PSScriptRoot\common.ps1"

# 開いたウィンドウが出した「削除」の画面だけに答える。ほかのエクスプローラーの画面には触らない
function Answer-Delete([int]$ExplorerId, [string]$Name) {
    $root = [Windows.Automation.AutomationElement]::RootElement
    $type = [Windows.Automation.AutomationElement]
    $byId = New-Object Windows.Automation.PropertyCondition $type::ProcessIdProperty, $ExplorerId
    foreach ($w in $root.FindAll('Subtree', (New-Object Windows.Automation.AndCondition $byId, (New-Object Windows.Automation.PropertyCondition $type::ClassNameProperty, '#32770')))) {
        $all = $w.FindAll('Descendants', [Windows.Automation.Condition]::TrueCondition)
        $texts = @($all | ForEach-Object { $_.Current.Name } | Where-Object { $_ })
        if ($w.Current.Name -notmatch '削除' -or -not ($texts -contains $Name)) { continue }
        Mark "画面「$($w.Current.Name)」: $($texts -join ' / ')"
        $yes = $all | Where-Object { $_.Current.Name -match '^はい' } | Select-Object -First 1
        $yes.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        return $true
    }
    $false
}

$folder = "$Drive\タグあり\風景"
try {
    Start-Probe $Work 'window' @('--temporary')
    Settle; Mark '開始 ウィンドウを開く'
    $Shell.Open($folder)
    $script:Window = $null
    Wait-Until {
        $script:Window = $Shell.Windows() | Where-Object { try { $_.Document.Folder.Self.Path -eq $folder } catch { $false } } | Select-Object -First 1
        $script:Window
    } 10 'ウィンドウが開かない'
    $id = 0
    Add-Type -Namespace Native -Name User -MemberDefinition '[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out int pid);'
    [void][Native.User]::GetWindowThreadProcessId([IntPtr]$script:Window.HWND, [ref]$id)
    Settle; Mark '削除'
    # InvokeVerb は確認画面に答えるまで戻らないので、別のスレッドで呼ぶ
    Async {
        param($hwnd, $name)
        $w = (New-Object -ComObject Shell.Application).Windows() | Where-Object { $_.HWND -eq $hwnd } | Select-Object -First 1
        $w.Document.Folder.ParseName($name).InvokeVerb('delete')
    } @($script:Window.HWND, 'b.jpg')
    Wait-Until { (Answer-Delete $id 'b.jpg') -or -not [IO.File]::Exists("$folder\b.jpg") } 10 '削除の画面が出ない'
    Wait-Until { -not [IO.File]::Exists("$folder\b.jpg") } 10 '削除されない'
    Wait-Async 10
    Settle; Mark '別のプロセスが作ったファイルと、消したファイルが一覧に出るか'
    [IO.File]::Copy("$Work\out\new.jpg", "$folder\new.jpg")
    [IO.File]::Delete("$folder\a.png")
    Settle
    Mark "ウィンドウの一覧: $(@($script:Window.Document.Folder.Items() | ForEach-Object { $_.Name }) -join ', ')"
    Mark '終了'
} finally {
    if ($script:Window) { $script:Window.Quit() }
    Stop-Probe
}
