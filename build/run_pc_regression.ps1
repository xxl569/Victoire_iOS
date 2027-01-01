# 双层防挂死实窗口全量自动化回归脚本（外壳硬超时 90s + taskkill /F /T 清理进程树）
param(
    [int]$TimeoutSeconds = 90
)

$ErrorActionPreference = "Stop"
$ProjectRoot = "U:\anti\yz\projects\Victoire_iOS"
$GodotConsole = "U:\anti\yz\tools\godot\Godot_v4.3-stable_win64_console.exe"
$LogDir = "U:\anti\yz\scratchpad\270101"
$LogFile = Join-Path $LogDir "victoire_godot_regression.log"
$ErrFile = Join-Path $LogDir "victoire_godot_regression.err.log"
$TempSaveDir = Join-Path $env:TEMP ("victoire_autotest_save_" + [guid]::NewGuid().ToString("N"))

New-Item -ItemType Directory -Force -Path $LogDir | Out-Null
New-Item -ItemType Directory -Force -Path $TempSaveDir | Out-Null

$env:VICTOIRE_ASSET_DIR = "U:\anti\yz\raw_games\1"
$env:VICTOIRE_SAVE_DIR = $TempSaveDir

Write-Host "[REGRESSION] Launching Godot 4.3 real-window autotest (timeout=${TimeoutSeconds}s)..."
$proc = Start-Process -FilePath $GodotConsole `
    -ArgumentList @("--path", "$ProjectRoot\project", "--", "--victoire-autotest") `
    -PassThru -NoNewWindow `
    -RedirectStandardOutput $LogFile `
    -RedirectStandardError $ErrFile

$sw = [System.Diagnostics.Stopwatch]::StartNew()
$peakWsMb = 0.0
$peakPrivMb = 0.0
$timedOut = $false

while (-not $proc.HasExited) {
    try {
        $p = Get-Process -Id $proc.Id -ErrorAction SilentlyContinue
        if ($p) {
            $ws = [math]::Round($p.WorkingSet64 / 1MB, 2)
            $priv = [math]::Round($p.PrivateMemorySize64 / 1MB, 2)
            if ($ws -gt $peakWsMb) { $peakWsMb = $ws }
            if ($priv -gt $peakPrivMb) { $peakPrivMb = $priv }
            Get-CimInstance Win32_Process -Filter "ParentProcessId=$($proc.Id)" -ErrorAction SilentlyContinue | ForEach-Object {
                $cp = Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue
                if ($cp) {
                    $cws = [math]::Round($cp.WorkingSet64 / 1MB, 2)
                    $cpriv = [math]::Round($cp.PrivateMemorySize64 / 1MB, 2)
                    if ($cws -gt $peakWsMb) { $peakWsMb = $cws }
                    if ($cpriv -gt $peakPrivMb) { $peakPrivMb = $cpriv }
                }
            }
        }
    } catch {}

    if ($sw.Elapsed.TotalSeconds -ge $TimeoutSeconds) {
        $timedOut = $true
        Write-Host "[REGRESSION_TIMEOUT] Exceeded ${TimeoutSeconds}s! Executing taskkill /F /T /PID $($proc.Id)"
        & taskkill /F /T /PID $proc.Id 2>&1 | Out-Null
        break
    }
    Start-Sleep -Milliseconds 250
}

$sw.Stop()
if (-not $timedOut) { $proc.WaitForExit() }
$exitCode = if ($timedOut) { 124 } elseif ($null -eq $proc.ExitCode) { 0 } else { $proc.ExitCode }

# 合并日志输出核心摘要
$stdoutText = if (Test-Path $LogFile) { Get-Content $LogFile -Raw -Encoding UTF8 -ErrorAction SilentlyContinue } else { "" }
$stderrText = if (Test-Path $ErrFile) { Get-Content $ErrFile -Raw -Encoding UTF8 -ErrorAction SilentlyContinue } else { "" }
$combined = "$stdoutText`n$stderrText"

$errorLines = ($combined -split "`r?`n") | Where-Object { $_ -cmatch "(^ERROR:|SCRIPT ERROR|AUTOTEST_FAIL|panic|leaked|RID allocations)" }
$passLines = ($combined -split "`r?`n") | Where-Object { $_ -match "^\[AUTOTEST" -or $_ -match "^AUTOTEST_ALL_PASS" }

Write-Host "=== REGRESSION SUMMARY ==="
Write-Host "ExitCode=$exitCode Elapsed=$([math]::Round($sw.Elapsed.TotalSeconds, 2))s PeakPrivate=${peakPrivMb}MiB PeakWorkingSet=${peakWsMb}MiB"
foreach ($l in $passLines) { Write-Host $l }
if ($errorLines.Count -gt 0) {
    Write-Host "=== ERRORS DETECTED ($($errorLines.Count)) ==="
    foreach ($e in $errorLines) { Write-Host $e }
}

Remove-Item -Recurse -Force $TempSaveDir -ErrorAction SilentlyContinue

if ($exitCode -ne 0) { exit $exitCode }
if ($errorLines.Count -gt 0) { exit 2 }
if (-not ($combined -match "AUTOTEST_ALL_PASS")) {
    Write-Host "[REGRESSION_FAIL] Missing AUTOTEST_ALL_PASS marker!"
    exit 4
}
Write-Host "REGRESSION_100_PERCENT_GREEN"
exit 0
