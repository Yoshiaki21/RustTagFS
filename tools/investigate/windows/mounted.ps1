# 実物をマウントし、エクスプローラーのサムネイルと IrfanView の表示を確かめる
#   mounted.ps1 <作業フォルダ（seed.ps1 で作ったもの）> [-Drive T:]
# 結果は <作業フォルダ>\mounted\ に置く。ウィンドウの写しは、開いたウィンドウだけを撮る
# 先に次を実行しておく: cargo build --release -p rusttagfs
param([Parameter(Mandatory)][string]$Work, [string]$Drive = 'T:')
. "$PSScriptRoot\common.ps1"
Add-Type -ReferencedAssemblies System.Drawing @'
using System; using System.Drawing; using System.Runtime.InteropServices;
public static class Look {
    [ComImport, Guid("bcc18b79-ba16-442f-80c4-8a59c30c463b"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IFactory { void GetImage(SIZE size, int flags, out IntPtr bitmap); }
    [StructLayout(LayoutKind.Sequential)] struct SIZE { public int x, y; }
    [StructLayout(LayoutKind.Sequential)] struct RECT { public int l, t, r, b; }
    [DllImport("shell32.dll", CharSet = CharSet.Unicode, PreserveSig = false)]
    static extern void SHCreateItemFromParsingName(string path, IntPtr ctx, [MarshalAs(UnmanagedType.LPStruct)] Guid id, [MarshalAs(UnmanagedType.Interface)] out IFactory item);
    [DllImport("gdi32.dll")] static extern bool DeleteObject(IntPtr h);
    [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
    // アイコンで代用させず、画像のサムネイルだけを求める（SIIGBF_THUMBNAILONLY）
    public static Bitmap Thumbnail(string path) {
        IFactory f; SHCreateItemFromParsingName(path, IntPtr.Zero, typeof(IFactory).GUID, out f);
        IntPtr h; f.GetImage(new SIZE { x = 256, y = 256 }, 8, out h);
        try { return Image.FromHbitmap(h); } finally { DeleteObject(h); }
    }
    public static void Window(IntPtr h, string to) {
        RECT r; GetWindowRect(h, out r);
        using (var b = new Bitmap(r.r - r.l, r.b - r.t)) {
            using (var g = Graphics.FromImage(b)) { var dc = g.GetHdc(); PrintWindow(h, dc, 2); g.ReleaseHdc(dc); }
            b.Save(to);
        }
    }
}
'@

$bin = Join-Path $Repo 'target\release\rusttagfs.exe'
$to = Join-Path $Work 'mounted'
if (Test-Path -LiteralPath $to) { throw "既にある: $to" }
New-Item -ItemType Directory "$to\data", "$to\ini" | Out-Null
Copy-Item -Recurse "$Work\seed" "$to\src"
$folder = "$Drive\タグあり\風景"
$iview = 'C:\Program Files\IrfanView\i_view64.exe'

$info = New-Object Diagnostics.ProcessStartInfo $bin, "mount `"$to\src`" $Drive"
$info.UseShellExecute = $false
$info.CreateNoWindow = $true
$info.EnvironmentVariables['APPDATA'] = $info.EnvironmentVariables['LOCALAPPDATA'] = "$to\data"
$mount = [Diagnostics.Process]::Start($info)
$window = $null; $view = $null
try {
    Wait-Until { [IO.Directory]::Exists($folder) } 10 'マウントされない'
    $files = [IO.Directory]::GetFiles($folder)
    "一覧: $(($files | Split-Path -Leaf) -join ', ')"
    foreach ($f in $files) {
        $name = Split-Path $f -Leaf
        try {
            $b = [Look]::Thumbnail($f); $b.Save("$to\thumb-$name.png")
            "サムネイル ${name}: $($b.Width)x$($b.Height)"; $b.Dispose()
        } catch { "サムネイル ${name}: 出ない（$($_.Exception.InnerException.Message)）" }
    }
    $Shell.Open($folder)
    Wait-Until {
        $script:window = $Shell.Windows() | Where-Object { try { $_.Document.Folder.Self.Path -eq $folder } catch { $false } } | Select-Object -First 1
        $script:window
    } 10 'ウィンドウが開かない'
    $window.Document.CurrentViewMode = 1
    $window.Document.IconSize = 256
    Wait-Until { $window.Document.Folder.Items().Count -eq $files.Count } 5 '一覧に出ない'
    Start-Sleep 2   # 描き終わったことを知る方法がない
    [Look]::Window([IntPtr]$window.HWND, "$to\explorer.png")

    # 利用者の設定の写しを使う。元の設定は変えない
    $text = (Get-Content "$Work\ini\i_view64.ini" -Raw) -replace '(?m)^OneInstance=1', 'OneInstance=0'
    [IO.File]::WriteAllText("$to\ini\i_view64.ini", $text, [Text.Encoding]::Unicode)
    foreach ($f in $files) {
        $name = Split-Path $f -Leaf
        $script:view = Start-Process $iview -PassThru -ArgumentList "`"$f`"", "/ini=$to\ini\"
        # 読めたときだけ、題名に画像の大きさが付く
        Wait-Until { $view.Refresh(); $view.MainWindowTitle -like "*$name*" } 10 'IrfanView が開かない'
        Start-Sleep -Milliseconds 700
        [Look]::Window($view.MainWindowHandle, "$to\irfanview-$name.png")
        "IrfanView ${name}: $($view.MainWindowTitle)"
        [void]$view.CloseMainWindow()
        if (-not $view.WaitForExit(3000)) { Stop-Process -Id $view.Id -Force }
    }
} finally {
    if ($window) { $window.Quit() }
    if ($view -and -not $view.HasExited) { Stop-Process -Id $view.Id -Force }
    $mount.Kill(); $mount.WaitForExit()
    Get-ChildItem -Recurse "$to\data" -Filter *.log | ForEach-Object { Get-Content -Encoding UTF8 $_.FullName }
}
