<#
.SYNOPSIS
    Finds NVIDIA's DLSS model (nvngx_dlss.dll) and ray reconstruction's (nvngx_dlssd.dll) that PC
    games installed on this computer, and can set them in the AnyXboxX-diffbase launcher (DLSS on,
    Quality, ray reconstruction on).

.DESCRIPTION
    The DLSS model is NVIDIA's file and is not shipped with this project: VIctory uses the copy a
    DLSS game already installed. This script looks in the usual game folders of every fixed drive
    (Steam libraries, Epic, Xbox app, EA, GOG, Ubisoft, Battle.net, a "Games" folder) and picks the
    newest copy by its file version. DLSS 4.5's preset M, which this line uses, needs 310.5 or later.

    Nothing is copied: the launcher is only told where the file is.

.PARAMETER Apply
    Writes the files found into the launcher's settings (%LOCALAPPDATA%\AnyXboxX-diffbase\launcher\
    settings.toml): DLSS on, mode Quality (two thirds of the output size), that model, and ray
    reconstruction on with the newest nvngx_dlssd.dll when one is found. Close the launcher first; a backup of the file is
    kept beside it (settings.toml.bak).

.PARAMETER All
    Lists every copy found, newest first.

.PARAMETER Root
    More folders to search, besides the usual ones.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File tools\Find-Dlss.ps1 -Apply
#>
[CmdletBinding()]
param(
    [switch]$Apply,
    [switch]$All,
    [string[]]$Root = @()
)

$ErrorActionPreference = 'Stop'
$model = 'nvngx_dlss.dll'
$rrModel = 'nvngx_dlssd.dll'
$minimum = [version]'310.5.0.0'

# Steam libraries: Steam's own list of them, from its install folder in the registry.
function Get-SteamLibraries {
    $libraries = @()
    foreach ($key in 'HKCU:\Software\Valve\Steam', 'HKLM:\SOFTWARE\WOW6432Node\Valve\Steam', 'HKLM:\SOFTWARE\Valve\Steam') {
        try {
            $item = Get-ItemProperty -Path $key -ErrorAction Stop
            foreach ($name in 'SteamPath', 'InstallPath') {
                if ($item.$name) { $libraries += ($item.$name -replace '/', '\') }
            }
        } catch {}
    }
    foreach ($steam in ($libraries | Select-Object -Unique)) {
        $vdf = Join-Path $steam 'steamapps\libraryfolders.vdf'
        if (Test-Path -LiteralPath $vdf) {
            foreach ($line in Get-Content -LiteralPath $vdf) {
                if ($line -match '"path"\s+"([^"]+)"') { $libraries += ($Matches[1] -replace '\\\\', '\') }
            }
        }
    }
    $libraries | Select-Object -Unique | ForEach-Object { Join-Path $_ 'steamapps\common' }
}

# The usual game folders on every fixed drive.
function Get-GameFolders {
    $names = @(
        'Program Files (x86)\Steam\steamapps\common', 'Program Files\Steam\steamapps\common',
        'SteamLibrary\steamapps\common', 'Steam\steamapps\common', 'Games\Steam\steamapps\common',
        'Program Files\Epic Games', 'Epic Games', 'Games\Epic Games',
        'XboxGames', 'Program Files\WindowsApps',
        'Program Files\EA Games', 'Program Files (x86)\EA Games', 'EA Games', 'Program Files\Electronic Arts',
        'GOG Games', 'Program Files (x86)\GOG Galaxy\Games', 'Program Files\GOG Galaxy\Games',
        'Program Files (x86)\Ubisoft\Ubisoft Game Launcher\games', 'Program Files\Ubisoft\Ubisoft Game Launcher\games',
        'Program Files (x86)\Battle.net', 'Program Files\Battle.net',
        'Games'
    )
    $drives = Get-CimInstance Win32_LogicalDisk -Filter 'DriveType = 3' | ForEach-Object { $_.DeviceID + '\' }
    foreach ($drive in $drives) {
        foreach ($name in $names) { Join-Path $drive $name }
    }
}

function Get-ModelVersion([System.IO.FileInfo]$file) {
    $info = $file.VersionInfo
    $text = if ($info.FileVersion) { $info.FileVersion } else { $info.ProductVersion }
    $text = ($text -replace ',', '.' -replace '[^0-9.]', '').Trim('.')
    try { [version]$text } catch { [version]'0.0' }
}

# The engine's own folder first: a model there is the one victory.exe takes by itself.
$engineDir = if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'victory\dlss' } else { $null }
$folders = @($engineDir) + @(Get-SteamLibraries) + @(Get-GameFolders) + $Root |
    Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Container) } |
    ForEach-Object { (Resolve-Path -LiteralPath $_).Path } |
    Select-Object -Unique

Write-Host "Looking for $model in $($folders.Count) game folder(s)..."
$found = foreach ($folder in $folders) {
    # Games keep it a few folders deep at most (bin\x64, Engine\Binaries\...).
    Get-ChildItem -LiteralPath $folder -Filter $model -File -Recurse -Depth 6 -Force -ErrorAction SilentlyContinue
}
$found = $found | Sort-Object FullName -Unique | ForEach-Object {
    [pscustomobject]@{ Version = Get-ModelVersion $_; Path = $_.FullName }
} | Sort-Object Version -Descending
# Ray reconstruction's model, in the same folders.
$rrFound = foreach ($folder in $folders) {
    Get-ChildItem -LiteralPath $folder -Filter $rrModel -File -Recurse -Depth 6 -Force -ErrorAction SilentlyContinue
}
$rrBest = $rrFound | Sort-Object FullName -Unique | ForEach-Object {
    [pscustomobject]@{ Version = Get-ModelVersion $_; Path = $_.FullName }
} | Sort-Object Version -Descending | Select-Object -First 1

if (-not $found) {
    Write-Host ''
    Write-Host "No $model found. Install or update a game that uses DLSS (most recent PC games do), or name"
    Write-Host 'its folder with -Root "D:\Some\Folder". DLSS stays off; the title''s own anti-aliasing runs.'
    exit 1
}

if ($All) {
    Write-Host ''
    $found | Format-Table -AutoSize | Out-String | Write-Host
}

$best = $found | Select-Object -First 1
Write-Host ''
Write-Host "Newest: $($best.Path)"
Write-Host "Version: $($best.Version)"
if ($rrBest) {
    Write-Host "Ray reconstruction: $($rrBest.Path) ($($rrBest.Version))"
} else {
    Write-Host "No $rrModel found: DLSS runs without ray reconstruction."
}
if ($best.Version -lt $minimum) {
    Write-Host "Older than $minimum : DLSS runs, but preset M (DLSS 4.5) needs $minimum or later; the model's own preset is used."
}
try {
    Set-Clipboard -Value $best.Path
    Write-Host '(The path is on the clipboard: paste it into the launcher''s DLSS model field.)'
} catch {}

if (-not $Apply) {
    Write-Host ''
    Write-Host 'Run again with -Apply to set it in the launcher (DLSS on, Quality), with the launcher closed.'
    exit 0
}

# The launcher's settings: [options.features] dlss, dlss_dll, dlss_mode.
if (Get-Process -Name 'anyxboxx-launcher' -ErrorAction SilentlyContinue) {
    Write-Host ''
    Write-Host 'The launcher is open: close it first (it writes its settings when it closes), then run this again.'
    exit 2
}
$dir = Join-Path $env:LOCALAPPDATA 'AnyXboxX-diffbase\launcher'
$file = Join-Path $dir 'settings.toml'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$lines = @()
if (Test-Path -LiteralPath $file) {
    Copy-Item -LiteralPath $file -Destination "$file.bak" -Force
    $lines = @(Get-Content -LiteralPath $file)
}
# A TOML literal string holds a Windows path as it is (no quote of its own in such a path).
$wanted = [ordered]@{
    'dlss'      = 'true'
    'dlss_dll'  = "'" + $best.Path + "'"
    'dlss_mode' = '"quality"'
    'ray_reconstruction' = 'true'
}
if ($rrBest) { $wanted['rr_dll'] = "'" + $rrBest.Path + "'" }
$start = [Array]::IndexOf(($lines | ForEach-Object { $_.Trim() }), '[options.features]')
if ($start -lt 0) {
    $lines += ''
    $lines += '[options.features]'
    foreach ($key in $wanted.Keys) { $lines += "$key = $($wanted[$key])" }
} else {
    $end = $lines.Count
    for ($i = $start + 1; $i -lt $lines.Count; $i++) {
        if ($lines[$i].Trim().StartsWith('[')) { $end = $i; break }
    }
    $section = [System.Collections.Generic.List[string]]::new()
    foreach ($line in $lines[($start + 1)..($end - 1)] | Where-Object { $null -ne $_ }) {
        $key = ($line -split '=', 2)[0].Trim()
        if (-not $wanted.Contains($key)) { $section.Add($line) }
    }
    foreach ($key in $wanted.Keys) { $section.Insert(0, "$key = $($wanted[$key])") }
    $before = if ($start -gt 0) { $lines[0..$start] } else { @($lines[0]) }
    $after = if ($end -lt $lines.Count) { $lines[$end..($lines.Count - 1)] } else { @() }
    $lines = @($before) + @($section) + @($after)
}
# UTF-8 without a byte-order mark, as the launcher writes it.
[System.IO.File]::WriteAllLines($file, [string[]]$lines, (New-Object System.Text.UTF8Encoding $false))
Write-Host ''
Write-Host "Set in the launcher ($file): DLSS on, Quality, $($best.Path)"
if ($rrBest) { Write-Host "Ray reconstruction on, $($rrBest.Path)" }
Write-Host 'Start the launcher: the DLSS feature shows the model, mode Quality. Without a usable model the title''s own anti-aliasing runs.'
exit 0
