# Windows process-tree idle measurement. Run after installer smoke/manual launch.
# Working set = resident bytes (shared pages can be counted multiple times).
# Private bytes = private committed virtual memory, NOT private resident memory or Linux PSS.
param(
    [Parameter(Mandatory=$true)][int]$RootProcessId,
    [ValidateRange(5,600)][int]$DurationSeconds = 60,
    [ValidateRange(1,10)][int]$IntervalSeconds = 2,
    [string]$Label = 'idle'
)
$ErrorActionPreference = 'Stop'
$root = Get-Process -Id $RootProcessId
if ($root.ProcessName -ne 'ora-tray') { throw 'Root process must be ora-tray' }

function Get-TreeSample {
    $rows = @(Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId)
    $ids = [Collections.Generic.HashSet[int]]::new()
    [void]$ids.Add($RootProcessId)
    do {
        $changed = $false
        foreach ($row in $rows) {
            if ($ids.Contains([int]$row.ParentProcessId) -and $ids.Add([int]$row.ProcessId)) {
                $changed = $true
            }
        }
    } while ($changed)
    $sample = @{}
    foreach ($processId in $ids) {
        $proc = Get-Process -Id $processId -ErrorAction SilentlyContinue
        if ($null -eq $proc) { continue }
        try {
            $key = "$($proc.Id):$($proc.StartTime.ToUniversalTime().Ticks)"
            $sample[$key] = [pscustomobject]@{
                Name = $proc.ProcessName
                Resident = [double]$proc.WorkingSet64
                Private = [double]$proc.PrivateMemorySize64
                Cpu = [double]$proc.TotalProcessorTime.TotalSeconds
            }
        } catch { continue }
    }
    return $sample
}

$timer = [Diagnostics.Stopwatch]::StartNew()
$previous = Get-TreeSample
$peakResident = 0.0
$peakPrivate = 0.0
$cpuSeconds = 0.0
$exitedBetweenSamples = 0
$sampleCount = 0
do {
    if (-not (Get-Process -Id $RootProcessId -ErrorAction SilentlyContinue)) {
        throw 'Ora exited during measurement'
    }
    $current = Get-TreeSample
    $resident = 0.0
    $private = 0.0
    foreach ($key in $current.Keys) {
        $item = $current[$key]
        $resident += $item.Resident
        $private += $item.Private
        if ($previous.ContainsKey($key)) {
            $cpuSeconds += [Math]::Max(0.0, $item.Cpu - $previous[$key].Cpu)
        } else {
            $cpuSeconds += $item.Cpu
        }
    }
    foreach ($key in $previous.Keys) {
        if (-not $current.ContainsKey($key)) { $exitedBetweenSamples++ }
    }
    $peakResident = [Math]::Max($peakResident, $resident)
    $peakPrivate = [Math]::Max($peakPrivate, $private)
    $sampleCount++
    $previous = $current
    if ($timer.Elapsed.TotalSeconds -ge $DurationSeconds) { break }
    Start-Sleep -Seconds $IntervalSeconds
} while ($true)
$elapsed = $timer.Elapsed.TotalSeconds
[pscustomobject]@{
    Label = $Label
    DurationSeconds = [Math]::Round($elapsed, 2)
    Samples = $sampleCount
    PeakWorkingSetMB = [Math]::Round($peakResident / 1000000, 2)
    PeakPrivateCommitMB = [Math]::Round($peakPrivate / 1000000, 2)
    CpuPercentOneCore = [Math]::Round(100 * $cpuSeconds / $elapsed, 2)
    WorkingSetUnder200MB = $peakResident -lt 200000000
    ExitedProcessesBetweenSamples = $exitedBetweenSamples
} | Format-List
Write-Host 'CPU is sampled process-tree usage; short-lived children can be missed. Private commit is not PSS.'
