# 產生 DotCue 的 PowerPoint 測試簡報：5 張「標題及內容」，標題「第 N 頁」，備註「備註 N」
# （第 2 張備註含換行，第 4 張沒有備註）。輸出到專案根目錄的 target\ppt-fixture\。
# 用法：powershell -NoProfile -ExecutionPolicy Bypass -File scripts\make-test-deck.ps1 [-Aspect43]
param(
    [switch]$Aspect43   # 產生 4:3 的 dotcue-test-43.pptx（預設 16:9 的 dotcue-test.pptx）
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dir = Join-Path $root 'target\ppt-fixture'
$name = if ($Aspect43) { 'dotcue-test-43.pptx' } else { 'dotcue-test.pptx' }

if (-not (Test-Path -LiteralPath 'Registry::HKEY_CLASSES_ROOT\PowerPoint.Application')) {
    Write-Host '找不到 PowerPoint（沒有登錄 PowerPoint.Application）。請先安裝 Microsoft PowerPoint 桌面版。'
    exit 2
}

New-Item -ItemType Directory -Force -LiteralPath $dir | Out-Null
# 給 PowerPoint 的路徑一律用絕對路徑
$path = Join-Path (Resolve-Path -LiteralPath $dir).ProviderPath $name

$app = $null
$pres = $null
$started = $false
try {
    $app = New-Object -ComObject PowerPoint.Application
    # 原本沒有其他開啟的簡報，才算是這個腳本啟動了 PowerPoint
    $started = ($app.Presentations.Count -eq 0)
    $pres = $app.Presentations.Add(0)   # 0 = msoFalse：不開視窗
    if ($Aspect43) {
        $pres.PageSetup.SlideWidth = 720
        $pres.PageSetup.SlideHeight = 540
    } else {
        $pres.PageSetup.SlideWidth = 960
        $pres.PageSetup.SlideHeight = 540
    }

    for ($n = 1; $n -le 5; $n++) {
        $slide = $pres.Slides.Add($n, 2)   # 2 = ppLayoutText（標題及內容）
        $slide.Shapes.Title.TextFrame.TextRange.Text = "第 $n 頁"
        $slide.Shapes.Placeholders.Item(2).TextFrame.TextRange.Text = "內容 $n"
        $note = switch ($n) {
            2 { "備註 2 第一行`r第二行" }
            4 { '' }
            default { "備註 $n" }
        }
        if ($note -ne '') {
            $slide.NotesPage.Shapes.Placeholders.Item(2).TextFrame.TextRange.Text = $note
        }
    }

    $pres.SaveAs($path)
    $pres.Close()
    Write-Host "已產生：$path"
} catch {
    Write-Host ('產生失敗：' + $_.Exception.Message)
    exit 1
} finally {
    if ($pres -ne $null) { [void][Runtime.InteropServices.Marshal]::ReleaseComObject($pres) }
    if ($app -ne $null) {
        if ($started) { try { $app.Quit() } catch { } }
        [void][Runtime.InteropServices.Marshal]::ReleaseComObject($app)
    }
    [GC]::Collect()
    [GC]::WaitForPendingFinalizers()
}
exit 0