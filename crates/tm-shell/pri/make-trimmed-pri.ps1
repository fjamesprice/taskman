# Builds a trimmed resources.pri for the clone from the installed Microsoft.UI.Xaml.2.8 framework.
#
# MRT in an unpackaged process reads <exe dir>\resources.pri, and WinUI 2 keeps its theme XAML
# there. The framework's own PRI is 10.6 MB (theme XBFs for seven Windows versions, strings in
# ~85 languages); MrmCoreR walks the whole file at startup, which costs ~450 ms of the UI
# thread. This rebuilds it with the same structure (embedded XBF data, same resource names and
# map name) but only the 21h1 (Windows 11) theme files, the density styles and the strings of
# the given languages: makepri dumps the framework PRI to PriInfo XML, the XML is filtered,
# and makepri's "priinfo" indexer turns it back into a PRI.
#
# Usage: powershell -ExecutionPolicy Bypass -File make-trimmed-pri.ps1 -Out <dir> [-Languages en-US]
# Writes <out>\resources.pri and <out>\resources.pri.version (the framework package full name it
# was built from; the shell uses the trimmed PRI only when that matches the resolved framework).
param(
    [Parameter(Mandatory)] [string]$Out,
    [string[]]$Languages = @('en-US'),
    [string]$Keep = '/(21h1_[^/]+|Compact[^/]*)\.xbf$'
)
$ErrorActionPreference = 'Stop'
$pkg = Get-AppxPackage -Name Microsoft.UI.Xaml.2.8 | Where-Object { $_.Architecture -eq 'X64' } | Sort-Object Version -Descending | Select-Object -First 1
if (-not $pkg) { throw 'Microsoft.UI.Xaml.2.8 (x64) is not installed' }
$makepri = Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10\bin\*\x64\makepri.exe' | Sort-Object FullName -Descending | Select-Object -First 1
if (-not $makepri) { throw 'makepri.exe not found (Windows SDK)' }
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("tm-pri-" + [Guid]::NewGuid())
New-Item -ItemType Directory -Force $tmp, "$tmp\root", $Out | Out-Null
try {
    & $makepri.FullName dump /if (Join-Path $pkg.InstallLocation 'resources.pri') /of "$tmp\dump.xml" /dt detailed /o | Out-Null
    $x = [xml](Get-Content "$tmp\dump.xml" -Raw)
    if ($env:TM_PRI_PATHS) {
        # Path-candidate variant: every resource name is kept (so the map's checksum, which MRT
        # compares with the framework's own map, stays the same); dropped files become 1-byte
        # stubs and strings keep only the chosen languages.
        $root = "$tmp\root"
        foreach ($n in $x.SelectNodes('//NamedResource')) {
            $rel = $n.uri -replace '^ms-resource://Microsoft\.UI\.Xaml\.2\.8/', ''
            if ($rel -like 'Files/*') {
                $dst = Join-Path $root (($rel -replace '^Files/', '') -replace '/', '\')
                New-Item -ItemType Directory -Force (Split-Path $dst) | Out-Null
                $c = $n.Candidate | Select-Object -First 1
                if ($c.type -eq 'EmbeddedData' -and $rel -match $Keep) { [IO.File]::WriteAllBytes($dst, [Convert]::FromBase64String($c.Base64Value)) }
                elseif ($c.type -eq 'Path') { Copy-Item (Join-Path $pkg.InstallLocation $c.Value) $dst }
                else { [IO.File]::WriteAllBytes($dst, [byte[]]@(0)) }
            }
        }
        foreach ($lang in $Languages) {
            $sb = New-Object Text.StringBuilder
            [void]$sb.AppendLine('<?xml version="1.0" encoding="utf-8"?><root>')
            foreach ($n in $x.SelectNodes("//NamedResource[Candidate/@type='String']")) {
                $c = $n.Candidate | Where-Object { $_.QualifierSet.Qualifier.value -eq $lang.ToUpper() } | Select-Object -First 1
                if (-not $c) { $c = $n.Candidate | Select-Object -First 1 }
                [void]$sb.AppendLine("<data name=`"$($n.name)`" xml:space=`"preserve`"><value>$([Security.SecurityElement]::Escape($c.Value))</value></data>")
            }
            [void]$sb.AppendLine('</root>')
            New-Item -ItemType Directory -Force "$root\$lang" | Out-Null
            [IO.File]::WriteAllText("$root\$lang\Resources.resw", $sb.ToString(), [Text.Encoding]::UTF8)
        }
        & $makepri.FullName createconfig /cf "$tmp\priconfig.xml" /dq ($Languages -join '_') /pv 10.0.0 /o | Out-Null
        # Strings live under Microsoft.UI.Xaml/Resources/ in the framework's map.
        $c = Get-Content "$tmp\priconfig.xml" -Raw
        $c = $c.Replace('<indexer-config type="resw" convertDotsToSlashes="true" initialPath=""/>', '<indexer-config type="resw" convertDotsToSlashes="true" initialPath="Microsoft.UI.Xaml"/>')
        Set-Content -Path "$tmp\priconfig.xml" -Value $c -Encoding UTF8
        & $makepri.FullName new /pr $root /cf "$tmp\priconfig.xml" /in Microsoft.UI.Xaml.2.8 /of "$Out\resources.pri" /o | Out-Null
        Get-ChildItem $root -Directory | Copy-Item -Destination $Out -Recurse -Force
        foreach ($lang in $Languages) { Remove-Item -Recurse -Force "$Out\Microsoft.UI.Xaml\$lang" -ErrorAction SilentlyContinue }
        [IO.File]::WriteAllText((Join-Path $Out 'resources.pri.version'), $pkg.PackageFullName)
        "trimmed (paths) resources.pri: $((Get-Item "$Out\resources.pri").Length) bytes"
        return
    }
    $langs = $Languages | ForEach-Object { $_.ToUpper() }
    $removed = 0
    foreach ($n in @($x.SelectNodes('//NamedResource'))) {
        $files = $n.uri -match '/Files/'
        if ($files -and $n.uri -notmatch $Keep) {
            [void]$n.ParentNode.RemoveChild($n); $removed++; continue
        }
        if (-not $files) {
            # Keep the candidates for the chosen languages; a resource with none keeps its first.
            $cands = @($n.SelectNodes('Candidate'))
            $keepc = @($cands | Where-Object { $langs -contains $_.QualifierSet.Qualifier.value })
            if ($keepc.Count -eq 0) { $keepc = @($cands[0]) }
            foreach ($c in $cands) { if ($keepc -notcontains $c) { [void]$n.RemoveChild($c) } }
            # Decisions refer to qualifier sets of removed candidates; the indexer rebuilds them.
            foreach ($d in @($n.SelectNodes('Decision'))) { [void]$n.RemoveChild($d) }
        }
    }
    $x.Save("$tmp\root\resources.xml")
    $cfg = @"
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<resources targetOsVersion="10.0.0" majorVersion="1">
  <index root="\" startIndexAt="resources.xml">
    <default>
      <qualifier name="Language" value="$($Languages[0])"/>
      <qualifier name="Contrast" value="standard"/>
      <qualifier name="Scale" value="100"/>
      <qualifier name="HomeRegion" value="001"/>
      <qualifier name="TargetSize" value="256"/>
      <qualifier name="LayoutDirection" value="LTR"/>
      <qualifier name="Theme" value="dark"/>
      <qualifier name="AlternateForm" value=""/>
      <qualifier name="DXFeatureLevel" value="DX9"/>
      <qualifier name="Configuration" value=""/>
      <qualifier name="DeviceFamily" value="Universal"/>
      <qualifier name="Custom" value=""/>
    </default>
    <indexer-config type="priinfo" emitStrings="true" emitPaths="true" emitEmbeddedData="true"/>
  </index>
</resources>
"@
    Set-Content -Path "$tmp\priconfig.xml" -Value $cfg -Encoding UTF8
    $log = & $makepri.FullName new /pr "$tmp\root" /cf "$tmp\priconfig.xml" /in Microsoft.UI.Xaml.2.8 /of "$Out\resources.pri" /o 2>&1
    if (-not (Test-Path "$Out\resources.pri")) { throw "makepri failed: $log" }
    [IO.File]::WriteAllText((Join-Path $Out 'resources.pri.version'), $pkg.PackageFullName)
    "trimmed resources.pri for $($pkg.PackageFullName): $((Get-Item "$Out\resources.pri").Length) bytes ($removed file resources dropped)"
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
