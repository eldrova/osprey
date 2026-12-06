# Measures the Windows app against the Windows budget:
# exe size under 5 MB, idle working set under 15 MB and idle CPU under 0.1%. Runs on the PC in
# Windows PowerShell 5.1 or later; this Mac cannot run it.
#
# - Exe size: the file's length.
# - Idle working set: WorkingSet64 of the running app at the end of the window. Private bytes
#   are reported beside it.
# - Idle CPU: TotalProcessorTime used over the window, divided by the wall time, so 100% is one
#   core. This is how scripts/measure-macos.sh counts it.
#
# Targets are in decimal units, the stricter reading: 5,000,000 bytes, 15,000,000 bytes, 0.1%.
#
# The app is measured as a person runs it, after its first run: the first run holds the engine
# back behind the firewall explanation, so the script refuses to measure until that was
# answered. If Mac2Windows is already running from -Exe, the script measures that process. If
# not, it starts one, waits -Settle seconds, measures, and stops only the process it started.
# Leave the panel closed and send nothing during the run.
#
# Usage, from the repository root:
#   powershell -ExecutionPolicy Bypass -File scripts\measure-windows.ps1 [-Exe <path>]
#       [-Settle 30] [-Window 60] [-Append]
# -Append adds the result to docs\measurements.md with the date and commit.
# Exit 0: every target met. 1: a target missed. 2: something could not be measured.
param(
    [string]$Exe = "",
    [int]$Settle = 30,
    [int]$Window = 60,
    [switch]$Append
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
if ($Exe -eq "") {
    $Exe = Join-Path $Root "target\x86_64-pc-windows-gnu\release\m2w-windows.exe"
}

$SizeTarget = 5000000
$WorkingSetTarget = 15000000
$CpuTarget = 0.1

function Fail([string]$Message) {
    Write-Host "measure-windows: $Message"
    exit 2
}

function Grouped([double]$Value) {
    return $Value.ToString("N0", [System.Globalization.CultureInfo]::InvariantCulture)
}

function Verdict([bool]$Met) {
    if ($Met) { return "met" }
    return "missed"
}

if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) {
    Fail "no exe at $Exe; build it or pass -Exe"
}
$Exe = (Resolve-Path -LiteralPath $Exe).Path
$Size = (Get-Item -LiteralPath $Exe).Length

$Explained = Join-Path $env:LOCALAPPDATA "Mac2Windows\firewall-explained"
if (-not (Test-Path -LiteralPath $Explained)) {
    Fail "Mac2Windows has not had its first run: start it once and answer the firewall explanation"
}

$Started = $null
$Process = Get-Process -Name "m2w-windows" -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and ($_.Path -ieq $Exe) } | Select-Object -First 1
if ($null -eq $Process) {
    $Started = Start-Process -FilePath $Exe -PassThru
    Start-Sleep -Seconds $Settle
    $Process = Get-Process -Id $Started.Id -ErrorAction SilentlyContinue
    if ($null -eq $Process) {
        Fail "the app it started exited within $Settle s"
    }
}

# Failures inside the window are noted and reported after the copy the script started is
# stopped, so no exit leaves it running.
$Exited = $false
try {
    $Process.Refresh()
    $CpuStart = $Process.TotalProcessorTime.TotalMilliseconds
    $Clock = [System.Diagnostics.Stopwatch]::StartNew()
    Start-Sleep -Seconds $Window
    $Process.Refresh()
    if ($Process.HasExited) {
        $Exited = $true
    } else {
        $CpuEnd = $Process.TotalProcessorTime.TotalMilliseconds
        $Wall = $Clock.Elapsed.TotalMilliseconds
        $WorkingSet = $Process.WorkingSet64
        $Private = $Process.PrivateMemorySize64
    }
} finally {
    if ($null -ne $Started) {
        Stop-Process -Id $Started.Id -ErrorAction SilentlyContinue
    }
}
if ($Exited) {
    Fail "the app exited during the window"
}

$CpuUsed = $CpuEnd - $CpuStart
$CpuPercent = $CpuUsed / $Wall * 100
$SizeOk = Verdict ($Size -lt $SizeTarget)
$WorkingSetOk = Verdict ($WorkingSet -lt $WorkingSetTarget)
$CpuOk = Verdict ($CpuPercent -lt $CpuTarget)
$CpuText = "{0}% ({1} ms of CPU time in {2} s)" -f `
    $CpuPercent.ToString("0.000", [System.Globalization.CultureInfo]::InvariantCulture), `
    [math]::Round($CpuUsed), `
    ($Wall / 1000).ToString("0.0", [System.Globalization.CultureInfo]::InvariantCulture)
$How = "already running"
if ($null -ne $Started) { $How = "started by the script, $Settle s before the window" }

Write-Host "exe size: $(Grouped $Size) bytes ($SizeOk)"
Write-Host "idle working set: $(Grouped $WorkingSet) bytes, private $(Grouped $Private) bytes ($WorkingSetOk)"
Write-Host "idle cpu: $CpuText ($CpuOk)"

if ($Append) {
    $Commit = "unknown"
    try {
        $Commit = (& git -C $Root rev-parse --short HEAD 2>$null)
        $Dirty = (& git -C $Root status --porcelain 2>$null)
        if ($Dirty) { $Commit = "$Commit with uncommitted changes" }
    } catch {
        $Commit = "unknown"
    }
    $Os = Get-CimInstance Win32_OperatingSystem -ErrorAction SilentlyContinue
    $Lines = @(
        "",
        "## $(Get-Date -Format 'yyyy-MM-dd HH:mm zzz'), commit ${Commit}: scripts/measure-windows.ps1",
        "",
        "| Metric | Measured | Target | Result |",
        "|---|---|---|---|",
        "| Exe size | $(Grouped $Size) bytes | under 5,000,000 bytes | $SizeOk |",
        "| Idle working set | $(Grouped $WorkingSet) bytes (private $(Grouped $Private)) | under 15,000,000 bytes | $WorkingSetOk |",
        "| Idle CPU, over $Window s | $CpuText | under 0.1% | $CpuOk |",
        "",
        "Conditions: $($Os.Caption) $($Os.Version); app $How."
    )
    Add-Content -LiteralPath (Join-Path $Root "docs\measurements.md") -Value $Lines -Encoding UTF8
    Write-Host "measure-windows: appended to docs\measurements.md"
}

if ($SizeOk -eq "met" -and $WorkingSetOk -eq "met" -and $CpuOk -eq "met") { exit 0 }
exit 1
