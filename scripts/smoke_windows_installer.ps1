# Run only on a clean, disposable Windows test VM with no existing Ora install.
# Checks the actual NSIS bundle, registry setup, process startup, and uninstall.
# Does not simulate or claim interactive tray, hotkey, notification, or sync testing.
param(
    [Parameter(Mandatory=$true)][string]$Installer
)
$ErrorActionPreference = 'Stop'
$installerPath = (Resolve-Path -LiteralPath $Installer).Path
$clsid = '{B5F8D34A-1E3B-4A6D-9C28-7E4A6F1092B1}'
$clsidKey = "HKCU:\Software\Classes\CLSID\$clsid"
$aumidKey = 'HKCU:\Software\Classes\AppUserModelId\ai.projectora.oratray'
$vault = Join-Path $env:LOCALAPPDATA 'ai.projectora.oratray'
$legacyVault = Join-Path $env:APPDATA 'ai.projectora.oratray'
$installDir = Join-Path $env:TEMP ('ora-smoke-' + [guid]::NewGuid().ToString('N'))

if ((Test-Path $clsidKey) -or (Test-Path $aumidKey) -or
    (Test-Path $vault) -or (Test-Path $legacyVault) -or
    (Get-Process -Name 'ora-tray' -ErrorAction SilentlyContinue)) {
    throw 'Existing Ora data, registration or process detected. Use a disposable clean VM.'
}

function Invoke-BoundedExe([string]$FilePath, [string]$Arguments) {
    $p = Start-Process -FilePath $FilePath -ArgumentList $Arguments -PassThru
    if (-not $p.WaitForExit(120000)) {
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
        throw "Timed out: $FilePath"
    }
    if ($p.ExitCode -ne 0) { throw "Exit code $($p.ExitCode): $FilePath" }
}

$app = $null
try {
    Invoke-BoundedExe $installerPath "/S /D=$installDir"
    $appExe = Join-Path $installDir 'ora-tray.exe'
    if (-not (Test-Path $appExe -PathType Leaf)) { throw 'Ora executable not installed' }
    $registeredCommand = (Get-Item -LiteralPath "$clsidKey\LocalServer32").GetValue('')
    if ($registeredCommand -ne ('"' + $appExe + '" -Embedding')) {
        throw "Unexpected LocalServer32 command: $registeredCommand"
    }
    if ((Get-ItemProperty -LiteralPath $aumidKey -Name CustomActivator).CustomActivator -ne $clsid) {
        throw 'Missing or incorrect CustomActivator'
    }
    Write-Host 'PASS: NSIS install and COM/AUMID registration'
    $app = Start-Process -FilePath $appExe -PassThru
    Start-Sleep -Seconds 10
    $app.Refresh()
    if ($app.HasExited) { throw "Ora exited during startup: $($app.ExitCode)" }
    # A tray framework can create a visible 0x0 helper HWND, so
    # Process.MainWindowHandle alone cannot establish that a panel is shown.
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
public static class OraSmokeWindows {
    public delegate bool EnumProc(IntPtr hwnd, IntPtr lParam);
    [StructLayout(LayoutKind.Sequential)]
    public struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr p);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out Rect r);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    public class WindowInfo {
        public string Title, ClassName;
        public int Width, Height;
        public bool Visible;
    }
    public static WindowInfo[] ForProcess(uint processId) {
        var result = new List<WindowInfo>();
        EnumWindows((h,p) => {
            uint id; GetWindowThreadProcessId(h, out id);
            if (id != processId) return true;
            var title = new StringBuilder(512); var cls = new StringBuilder(256);
            GetWindowText(h, title, title.Capacity);
            GetClassName(h, cls, cls.Capacity);
            Rect r; GetWindowRect(h, out r);
            result.Add(new WindowInfo { Title=title.ToString(), ClassName=cls.ToString(),
                Width=r.Right-r.Left, Height=r.Bottom-r.Top, Visible=IsWindowVisible(h) });
            return true;
        }, IntPtr.Zero);
        return result.ToArray();
    }
}
'@
    $windows = @([OraSmokeWindows]::ForProcess([uint32]$app.Id))
    $windows | Format-Table Title,ClassName,Visible,Width,Height | Out-String | Write-Host
    $visiblePanels = @($windows | Where-Object {
        $_.Visible -and (($_.Width -gt 100 -and $_.Height -gt 100) -or $_.Title -eq 'Ora')
    })
    if ($visiblePanels.Count -gt 0) { throw 'Unexpected visible application-sized window on tray startup' }
    Write-Host 'PASS: tray-process startup and no visible application-sized window'
    # The fresh vault must exist and must not have a plaintext SQLite header.
    $db = Join-Path $vault 'ora.db'
    if (-not (Test-Path $db -PathType Leaf)) { throw 'Vault not initialized' }
    $header = [byte[]]::new(16)
    $stream = [IO.File]::Open($db, 'Open', 'Read', 'ReadWrite')
    try {
        if ($stream.Read($header, 0, 16) -ne 16) { throw 'Vault header missing' }
    } finally { $stream.Dispose() }
    if ([Text.Encoding]::ASCII.GetString($header) -eq "SQLite format 3`0") {
        throw 'Vault has a plaintext SQLite header'
    }
    Write-Host 'PASS: fresh vault has no plaintext SQLite header (not a cryptographic proof)'
    & (Join-Path $PSScriptRoot 'measure_windows_idle.ps1') -RootProcessId $app.Id -DurationSeconds 30 -Label 'CI cold tray'
} finally {
    if ($null -ne $app -and -not $app.HasExited) {
        Stop-Process -Id $app.Id -Force
        $app.WaitForExit()
    }
    $uninstaller = Join-Path $installDir 'uninstall.exe'
    if (Test-Path $uninstaller -PathType Leaf) {
        Invoke-BoundedExe $uninstaller '/S'
        # NSIS can launch a temporary copy of the uninstaller. Wait for its registry cleanup.
        $deadline = [DateTime]::UtcNow.AddSeconds(30)
        while (((Test-Path $clsidKey) -or (Test-Path $aumidKey)) -and
               [DateTime]::UtcNow -lt $deadline) {
            Start-Sleep -Milliseconds 500
        }
        if ((Test-Path $clsidKey) -or (Test-Path $aumidKey)) {
            throw 'Uninstall left COM/AUMID registration behind'
        }
        Write-Host 'PASS: NSIS uninstall and registration cleanup'
    } else {
        throw 'Uninstaller not found'
    }
}
Write-Host 'SMOKE PASS; interactive Windows validation is still required.'
