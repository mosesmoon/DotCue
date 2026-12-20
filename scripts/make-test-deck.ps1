# 產生 DotCue 的 PowerPoint 測試簡報：7 張「標題及內容」，標題「第 N 頁」，內文「內容 N」，背景純白。
#   - 備註：第 N 張為「備註 N」；第 2 張備註含換行；第 4 張沒有備註。
#   - 第 4 張的內文有一個「按一下才出現」的動畫（驗證有動畫的頁面按下一頁時頁碼不變）。
#   - 第 5 張是隱藏投影片（放映時下一頁會跳過它，但仍算在總頁數裡）。
#   - 第 1、2 張與最後兩張沒有動畫也不隱藏，`dotcue --ppt-check` 的翻頁檢查才對得上。
# 預設輸出到專案根目錄的 target\ppt-fixture\，可用 -OutDir 指定其他資料夾。
# 用法：powershell -NoProfile -ExecutionPolicy Bypass -File scripts\make-test-deck.ps1 [-Aspect43] [-OutDir <資料夾>]
#
# 注意：這個腳本不會結束 PowerPoint（不呼叫 Quit）。PowerPoint 可能正開著使用者自己的簡報，
# 受保護的檢視裡的簡報也不在 Presentations 裡，無法可靠判斷 PowerPoint 是不是這個腳本啟動的。
param(
    [switch]$Aspect43,   # 產生 4:3 的 dotcue-test-43.pptx（預設 16:9 的 dotcue-test.pptx）
    [string]$OutDir = ''
)

$ErrorActionPreference = 'Stop'
if ($OutDir -eq '') {
    $root = Split-Path -Parent $PSScriptRoot
    $OutDir = Join-Path $root 'target\ppt-fixture'
}
$name = if ($Aspect43) { 'dotcue-test-43.pptx' } else { 'dotcue-test.pptx' }

if (-not (Test-Path -LiteralPath 'Registry::HKEY_CLASSES_ROOT\PowerPoint.Application')) {
    Write-Host '找不到 PowerPoint（沒有登錄 PowerPoint.Application）。請先安裝 Microsoft PowerPoint 桌面版。'
    exit 2
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
# 給 PowerPoint 的路徑一律用絕對路徑
$path = Join-Path (Resolve-Path -LiteralPath $OutDir).ProviderPath $name

$app = $null
$pres = $null
try {
    $app = New-Object -ComObject PowerPoint.Application
    $pres = $app.Presentations.Add(0)   # 0 = msoFalse：不開視窗
    if ($Aspect43) {
        $pres.PageSetup.SlideWidth = 720
        $pres.PageSetup.SlideHeight = 540
    } else {
        $pres.PageSetup.SlideWidth = 960
        $pres.PageSetup.SlideHeight = 540
    }
    # 背景固定純白：像素檢查靠它分辨投影片與黑邊、雷射光點與畫線
    $bg = $pres.SlideMaster.Background.Fill
    $bg.Solid()
    $bg.ForeColor.RGB = 0xFFFFFF

    for ($n = 1; $n -le 7; $n++) {
        $slide = $pres.Slides.Add($n, 2)   # 2 = ppLayoutText（標題及內容）
        $slide.Shapes.Title.TextFrame.TextRange.Text = "第 $n 頁"
        $body = $slide.Shapes.Placeholders.Item(2)
        $body.TextFrame.TextRange.Text = "內容 $n"
        $note = switch ($n) {
            2 { "備註 2 第一行`r第二行" }
            4 { '' }
            default { "備註 $n" }
        }
        if ($note -ne '') {
            $slide.NotesPage.Shapes.Placeholders.Item(2).TextFrame.TextRange.Text = $note
        }
        if ($n -eq 4) {
            # 1 = msoAnimEffectAppear、0 = msoAnimateLevelNone、1 = msoAnimTriggerOnPageClick
            [void]$slide.TimeLine.MainSequence.AddEffect($body, 1, 0, 1)
            $body.TextFrame.TextRange.Text = '內容 4（按一下才出現）'
        }
        if ($n -eq 5) {
            $slide.SlideShowTransition.Hidden = -1   # msoTrue
            $slide.Shapes.Title.TextFrame.TextRange.Text = '第 5 頁（隱藏）'
        }
    }

    $pres.SaveAs($path)
    $pres.Close()
    $pres = $null
    Write-Host "已產生：$path"
} catch {
    Write-Host ('產生失敗：' + $_.Exception.Message)
    exit 1
} finally {
    if ($pres -ne $null) {
        # 失敗時只關閉這個腳本自己新增的簡報（不存檔）
        try { $pres.Saved = -1; $pres.Close() } catch { }
        [void][Runtime.InteropServices.Marshal]::ReleaseComObject($pres)
    }
    if ($app -ne $null) { [void][Runtime.InteropServices.Marshal]::ReleaseComObject($app) }
    [GC]::Collect()
    [GC]::WaitForPendingFinalizers()
}
exit 0
