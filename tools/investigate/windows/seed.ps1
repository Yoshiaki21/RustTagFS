# 調査用ドライブの種（テスト画像）を作る。画像はその場で描く
#   seed.ps1 <作業フォルダ>
# 作るもの
#   <作業フォルダ>\seed\タグあり\風景\a.png b.jpg c.jxl   （タグとプロンプト付き）
#   <作業フォルダ>\seed\タグあり\海\a.png                  （風景の a.png と同じ内容）
#   <作業フォルダ>\seed\タグなし\d.png
#   <作業フォルダ>\out\new.png new.jpg                     （外から持ち込む画像）
#   <作業フォルダ>\ini\i_view64.ini                        （利用者の IrfanView 設定の写し。元は変えない）
param([Parameter(Mandatory)][string]$Work)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$iview = 'C:\Program Files\IrfanView\i_view64.exe'
$exiftool = (Get-Command exiftool).Source

function Draw([string]$path, [int]$seed, [string]$format) {
    $bmp = New-Object System.Drawing.Bitmap 640, 416
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $rand = New-Object System.Random $seed
    $g.Clear([System.Drawing.Color]::FromArgb(255, $rand.Next(256), $rand.Next(256), $rand.Next(256)))
    for ($i = 0; $i -lt 40; $i++) {
        $c = [System.Drawing.Color]::FromArgb(200, $rand.Next(256), $rand.Next(256), $rand.Next(256))
        $brush = New-Object System.Drawing.SolidBrush $c
        $g.FillEllipse($brush, $rand.Next(600), $rand.Next(380), 20 + $rand.Next(120), 20 + $rand.Next(120))
        $brush.Dispose()
    }
    $g.Dispose()
    $fmt = if ($format -eq 'jpeg') { [System.Drawing.Imaging.ImageFormat]::Jpeg } else { [System.Drawing.Imaging.ImageFormat]::Png }
    $bmp.Save($path, $fmt)
    $bmp.Dispose()
}

function Tag([string]$path, [string]$tag) {
    # 日本語を崩さないよう、引数は UTF-8 のファイルで渡す。生の JXL コードストリームは包み直すので -m が要る
    $a = @('-charset', 'filename=utf8', '-overwrite_original', '-q', '-m', "-XMP-dc:Subject=$tag",
        '-XMP-dc:Description=prompt: 1girl, landscape, seed 12345',
        '-XMP-xmp:CreatorTool=調査用の生成画像')
    if ($path.EndsWith('.png')) { $a += '-PNG:Comment=parameters: steps 20, seed 12345' }
    $argfile = Join-Path $Work 'exiftool.args'
    [IO.File]::WriteAllLines($argfile, [string[]]($a + $path), (New-Object System.Text.UTF8Encoding $false))
    & $exiftool -@ $argfile
    if ($LASTEXITCODE -ne 0) { throw "exiftool に失敗: $path" }
}

$seed = Join-Path $Work 'seed'
$out = Join-Path $Work 'out'
$ini = Join-Path $Work 'ini'
$landscape = Join-Path $seed 'タグあり\風景'
$sea = Join-Path $seed 'タグあり\海'
$none = Join-Path $seed 'タグなし'
foreach ($d in @($landscape, $sea, $none, $out, $ini, (Join-Path $Work 'logs'))) { New-Item -ItemType Directory -Force $d | Out-Null }

Draw "$landscape\a.png" 1 png
Draw "$landscape\b.jpg" 2 jpeg
Draw "$landscape\c.png" 3 png
Copy-Item "$env:APPDATA\IrfanView\i_view64.ini" $ini
# JXL は IrfanView のプラグインで変換する（写した設定を使う）
& $iview "$landscape\c.png" "/convert=$landscape\c.jxl" "/ini=$ini\" | Out-Null
Remove-Item "$landscape\c.png"
if (-not (Test-Path "$landscape\c.jxl")) { throw 'JXL を作れなかった' }
foreach ($f in 'a.png', 'b.jpg', 'c.jxl') { Tag "$landscape\$f" '風景' }
Copy-Item "$landscape\a.png" "$sea\a.png"
Draw "$none\d.png" 4 png
Draw "$out\new.png" 5 png
Draw "$out\new.jpg" 6 jpeg
Get-ChildItem -Recurse $seed, $out | Where-Object { -not $_.PSIsContainer } | Select-Object FullName, Length
