# The installer also loads these file and process helpers.
[CmdletBinding()]
param(
    [string]$Dest,
    [string]$DataDir,
    [string]$ShortcutDir,
    [string]$SteamConfig,
    [switch]$NoAutostart,
    [switch]$NoStart,
    [switch]$HelpersOnly
)
$ErrorActionPreference = 'Stop'

function Get-SafePath([string]$Path) {
    # Check ancestors from the volume root before examining any descendant.
    $full = [IO.Path]::GetFullPath($Path)
    if ($full -notmatch '^[A-Za-z]:\\' -or $full.Substring(2).Contains(':')) {
        throw "Expected a local path: $Path"
    }
    $part = [IO.Path]::GetPathRoot($full)
    foreach ($name in $full.Substring($part.Length).Split('\')) {
        if (!$name) { continue }
        $part = [IO.Path]::Combine($part, $name)
        try { $attr = [IO.File]::GetAttributes($part) }
        catch [IO.FileNotFoundException], [IO.DirectoryNotFoundException] { break }
        # OneDrive marks its ordinary folders as reparse points too. Only real links have a link type.
        if (($attr -band [IO.FileAttributes]::ReparsePoint) -and (Get-Item -LiteralPath $part -Force).LinkType) {
            throw "Refusing reparse point: $part"
        }
    }
    return $full
}

function Stop-InstalledProgram([string]$Path) {
    $full = Get-SafePath $Path
    Get-Process -Name ([IO.Path]::GetFileNameWithoutExtension($full)) -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -eq $full } | ForEach-Object {
            $_ | Stop-Process
            if (!$_.WaitForExit(10000)) { throw "Could not stop $full" }
        }
}

function Remove-InstalledFile([string]$Path) {
    $file = Get-SafePath $Path
    if ([IO.File]::Exists($file)) { [IO.File]::Delete($file) }
}

function Get-LaunchLink([string]$Path) {
    $link = Get-SafePath $Path
    $shell = New-Object -ComObject WScript.Shell
    return $shell.CreateShortcut($link)
}

function Remove-TileRegistration([string]$Config, [string]$Manifest) {
    $configFile = Get-SafePath (Join-Path $Config 'appconfig.json')
    $tile = Get-SafePath (Join-Path $Config 'vrappconfig\avatar-hub.overlay.vrappconfig')
    if ([IO.File]::Exists($configFile)) {
        # Use the Windows PowerShell JSON serializer without automatic date conversion.
        Add-Type -AssemblyName System.Web.Extensions
        $json = New-Object System.Web.Script.Serialization.JavaScriptSerializer
        $settings = $json.DeserializeObject([IO.File]::ReadAllText($configFile))
        $paths = $settings['manifest_paths']
        if ($null -ne $paths -and $paths -isnot [Array]) { throw "Invalid SteamVR manifest list" }
        if ($paths -contains $Manifest) {
            $remaining = [Collections.Generic.List[object]]::new()
            foreach ($item in $paths) {
                if ($item -ne $Manifest) { $remaining.Add($item) }
            }
            $settings['manifest_paths'] = $remaining.ToArray()
            $tmp = Get-SafePath ($configFile + '.' + [guid]::NewGuid() + '.tmp')
            $backup = Get-SafePath (Join-Path $DataDir ('backups\steam-appconfig-' + [guid]::NewGuid() + '.json'))
            [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($backup))
            [IO.File]::Copy($configFile, $backup)
            [IO.File]::WriteAllText($tmp, $json.Serialize($settings))
            [IO.File]::Replace($tmp, $configFile, [System.Management.Automation.Language.NullString]::Value)
        }
    }
    Remove-InstalledFile $tile
}

if ($HelpersOnly) { return }
$defaultDest = Join-Path $env:LOCALAPPDATA 'Programs\avatar-hub'
if (!$Dest) { $Dest = $defaultDest }
if (!$DataDir) { $DataDir = Join-Path $env:LOCALAPPDATA 'avatar-hub' }
if (!$ShortcutDir) { $ShortcutDir = [Environment]::GetFolderPath('Programs') }
$Dest = Get-SafePath $Dest
$DataDir = Get-SafePath $DataDir
$link = Get-SafePath (Join-Path $ShortcutDir 'Avatar Hub.lnk')
$app = Get-SafePath (Join-Path $Dest 'hub-app.exe')
$logger = Get-SafePath (Join-Path $Dest 'hub-logger.exe')
$manifest = Get-SafePath (Join-Path $Dest 'avatar-hub.vrmanifest')
Stop-InstalledProgram $logger
Stop-InstalledProgram $app

if (!$NoAutostart) {
    $key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $value = (Get-ItemProperty -LiteralPath $key -Name 'avatar-hub' -ErrorAction SilentlyContinue).'avatar-hub'
    if ($value -eq ('"' + $logger + '" run') -or $value -like ('"' + [WildcardPattern]::Escape($logger) + '" run --*')) {
        Remove-ItemProperty -LiteralPath $key -Name 'avatar-hub'
    }
}
if ([IO.File]::Exists($link) -and (Get-LaunchLink $link).TargetPath -eq $app) {
    Remove-InstalledFile $link
}
if ([IO.File]::Exists($manifest)) {
    if (!$SteamConfig -and $Dest -eq $defaultDest) {
        $vrpath = Get-SafePath (Join-Path $env:LOCALAPPDATA 'openvr\openvrpaths.vrpath')
        if ([IO.File]::Exists($vrpath)) {
            $SteamConfig = ([IO.File]::ReadAllText($vrpath) | ConvertFrom-Json).config[0]
        }
    }
    if ($SteamConfig) { Remove-TileRegistration $SteamConfig $manifest }
    else { Write-Warning 'SteamVR config not found. Could not check the tile registration.' }
    Remove-InstalledFile $manifest
}
foreach ($name in 'hub-app.exe','hub-logger.exe','schema.txt','uninstall.cmd','uninstall.ps1') {
    Remove-InstalledFile (Join-Path $Dest $name)
}
Write-Host "Avatar Hub removed. Your library and backups are still in $DataDir"
Write-Host "Any exported notes remain in $env:USERPROFILE\Documents\avatar-hub\notes"
