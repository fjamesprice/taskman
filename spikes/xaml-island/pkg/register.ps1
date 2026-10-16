# Builds the unsigned sparse package and registers it with target\release as the external location.
# Usage: pwsh -File pkg\register.ps1 [-Unregister]
param([switch]$Unregister)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$name = 'TaskmanSpike.XamlIsland'

Get-AppxPackage -Name $name | ForEach-Object {
    Write-Host "Removing $($_.PackageFullName)"
    Remove-AppxPackage -Package $_.PackageFullName
}
if ($Unregister) { return }

$sdk = 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64'
$layout = Join-Path $PSScriptRoot 'layout'
$msix = Join-Path $PSScriptRoot "$name.msix"
$external = Join-Path $root 'target\release'

Remove-Item -Recurse -Force $layout -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force (Join-Path $layout 'Assets') | Out-Null
Copy-Item (Join-Path $PSScriptRoot 'AppxManifest.xml') $layout

# Placeholder logos (the manifest requires them; AppListEntry="none" hides the app anyway).
Add-Type -AssemblyName System.Drawing
foreach ($a in @(@('StoreLogo', 50), @('Square150x150Logo', 150), @('Square44x44Logo', 44))) {
    $bmp = New-Object System.Drawing.Bitmap $a[1], $a[1]
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.Clear([System.Drawing.Color]::FromArgb(0, 120, 212))
    $g.Dispose()
    $bmp.Save((Join-Path $layout "Assets\$($a[0]).png"), [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

& "$sdk\makeappx.exe" pack /o /d $layout /p $msix /nv
if ($LASTEXITCODE -ne 0) { throw "makeappx failed: $LASTEXITCODE" }

Add-AppxPackage -Path $msix -ExternalLocation $external -AllowUnsigned
Get-AppxPackage -Name $name | Format-List Name, PackageFullName, Publisher, InstallLocation, IsDevelopmentMode, SignatureKind, Dependencies
