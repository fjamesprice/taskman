# Launches the spike, waits, screenshots its window, then lets it exit (or kills it).
# Usage: pwsh -File shot.ps1 -Out shots\grid.png -At 3 [-ExeArgs '--flyout-at 2'] [-Exit 6]
param(
    [Parameter(Mandatory)] [string]$Out,
    [double]$At = 3,
    [double]$Exit = 0,
    [string]$ExeArgs = ''
)
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$exe = Join-Path $root 'target\release\xaml-island.exe'
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class W {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr h, int a, out RECT r, int s);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
}
'@
[W]::SetProcessDPIAware() | Out-Null

$exitAfter = if ($Exit -gt 0) { $Exit } else { $At + 1.5 }
$allArgs = @('--topmost', '--exit-after', "$exitAfter") + @($ExeArgs -split ' ' | Where-Object { $_ })
$p = Start-Process $exe -ArgumentList $allArgs -PassThru
try {
    $deadline = (Get-Date).AddSeconds(15)
    while ($p.MainWindowHandle -eq 0 -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 100; $p.Refresh() }
    if ($p.MainWindowHandle -eq 0) { throw 'window did not appear' }
    Start-Sleep -Milliseconds ([int]($At * 1000))
    $r = New-Object W+RECT
    [W]::DwmGetWindowAttribute($p.MainWindowHandle, 9, [ref]$r, 16) | Out-Null  # DWMWA_EXTENDED_FRAME_BOUNDS
    $w = $r.R - $r.L; $h = $r.B - $r.T
    $bmp = New-Object System.Drawing.Bitmap $w, $h
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($r.L, $r.T, 0, 0, (New-Object System.Drawing.Size $w, $h))
    $g.Dispose()
    $outPath = Join-Path $root $Out
    New-Item -ItemType Directory -Force (Split-Path $outPath) | Out-Null
    $bmp.Save($outPath, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    Write-Host "saved $outPath (${w}x${h})"
    if (-not $p.WaitForExit([int](($exitAfter + 10) * 1000))) { $p.Kill(); Write-Host 'killed' }
} finally {
    if (-not $p.HasExited) { $p.Kill(); Write-Host 'killed' }
}
Get-Content (Join-Path $root 'target\release\xaml-island.log')
