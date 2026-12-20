# DotCue 驗收腳本：依序執行 fmt、clippy、test；任一步失敗即結束並回傳 1
$ErrorActionPreference = 'Continue'
Set-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)

$steps = @(
    @{ Title = 'cargo fmt --check'; Args = @('fmt', '--check') },
    @{ Title = 'cargo clippy --all-targets --locked -- -D warnings'; Args = @('clippy', '--all-targets', '--locked', '--', '-D', 'warnings') },
    @{ Title = 'cargo test --locked'; Args = @('test', '--locked') }
)

foreach ($s in $steps) {
    Write-Host ''
    Write-Host ('== ' + $s.Title + ' ==')
    & cargo @($s.Args)
    if ($LASTEXITCODE -ne 0) {
        Write-Host ('失敗：' + $s.Title + '（結束碼 ' + $LASTEXITCODE + '）')
        exit 1
    }
}

Write-Host ''
Write-Host '全部通過'
exit 0
