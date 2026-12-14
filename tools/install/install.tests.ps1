# This script never runs a binary or changes the Windows startup list.
param([string]$Package)
$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\target'))
[void][IO.Directory]::CreateDirectory($root)
if ([IO.File]::GetAttributes($root) -band [IO.FileAttributes]::ReparsePoint) { throw "Unexpected target link" }
$case = Join-Path $root ("setup test " + [guid]::NewGuid())
$dest = Join-Path $case 'apps'
$data = Join-Path $case 'data'
$steam = Join-Path $case 'Steam config'
$shortcuts = Join-Path $case 'menu'
$versions = Join-Path $case 'versions'
$fake = !$Package
if ($fake) {
    $Package = Join-Path $case 'zip'
    [void][IO.Directory]::CreateDirectory($Package)
    foreach ($file in 'install.ps1','install.cmd','uninstall.ps1','uninstall.cmd') {
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot $file) -Destination $Package
    }
    'v1' | Set-Content -LiteralPath "$Package\hub-app.exe"
    'old' | Set-Content -LiteralPath "$Package\hub-logger.exe"
}
$params = @{Dest=$dest; DataDir=$data; ShortcutDir=$shortcuts; NoStart=$true; NoAutostart=$true}
[void][IO.Directory]::CreateDirectory($data)
'keep' | Set-Content -LiteralPath "$data\hub.db"
& "$Package\install.ps1" @params -Versions $versions
function Assert-True($Value, $Label) { if (!$Value) { throw "Failed: $Label" } }
$link = Join-Path $shortcuts 'Avatar Hub.lnk'
Assert-True ([IO.File]::Exists($link)) 'shortcut exists'
Assert-True ((New-Object -ComObject WScript.Shell).CreateShortcut($link).TargetPath -eq "$dest\hub-app.exe") 'shortcut target'
Assert-True ((Get-Content -LiteralPath "$dest\schema.txt") -eq '4') 'schema'
foreach ($name in 'hub-app.exe','hub-logger.exe') {
    Assert-True ((Get-FileHash -LiteralPath "$dest\$name").Hash -eq (Get-FileHash -LiteralPath "$Package\$name").Hash) $name
}
Write-Host 'PASS install and shortcut'
'keep' | Set-Content -LiteralPath "$dest\unrelated.txt"
if ($fake) {
    'new' | Set-Content -LiteralPath "$Package\hub-logger.exe"
    & "$Package\install.ps1" @params -Versions $versions
    $saved = (Get-ChildItem -LiteralPath $versions -Directory).FullName
    Assert-True ((Get-Content -LiteralPath "$saved\hub-logger.exe") -eq 'old') 'version backup'
    Assert-True (![IO.File]::Exists("$saved\unrelated.txt")) 'backup excludes unrelated files'
    Assert-True ((Get-Content -LiteralPath "$dest\hub-logger.exe") -eq 'new') 'updated logger'
    Write-Host 'PASS update and previous version'
}
[void][IO.Directory]::CreateDirectory("$steam\vrappconfig")
'{}' | Set-Content -LiteralPath "$steam\vrappconfig\avatar-hub.overlay.vrappconfig"
$manifest = "$dest\avatar-hub.vrmanifest"
'{}' | Set-Content -LiteralPath $manifest
@{manifest_paths=@('other', $manifest); flags=@{keep=123}} | ConvertTo-Json | Set-Content -LiteralPath "$steam\appconfig.json"
# Exercise the startup lookup with a missing value on an existing key, without
# reading or modifying the user's startup entries.
& {
    $uninstall = $params.Clone()
    $uninstall.Remove('NoAutostart')
    $lookup = @{checked=$false}
    function Get-ItemProperty {
        param($LiteralPath, $Name)
        Assert-True ($LiteralPath -like '*\Run' -and $Name -eq 'avatar-hub') 'startup lookup'
        $lookup.checked = $true
        Microsoft.PowerShell.Management\Get-ItemProperty -LiteralPath 'HKCU:\Software' -Name ([guid]::NewGuid().ToString()) -ErrorAction SilentlyContinue
    }
    function Get-ItemPropertyValue { throw 'Missing values can throw in Windows PowerShell' }
    function Remove-ItemProperty { throw 'No startup entry should be removed' }
    & "$dest\uninstall.ps1" @uninstall -SteamConfig $steam
    Assert-True $lookup.checked 'checked the missing startup value'
}
Write-Host 'PASS uninstall without a startup value'
$settings = Get-Content -Raw -LiteralPath "$steam\appconfig.json" | ConvertFrom-Json
Assert-True ($settings.flags.keep -eq 123 -and $settings.manifest_paths.Count -eq 1 -and $settings.manifest_paths[0] -eq 'other') 'preserve other SteamVR settings'
Assert-True (![IO.File]::Exists("$steam\vrappconfig\avatar-hub.overlay.vrappconfig")) 'tile settings removed'
Assert-True (@(Get-ChildItem -LiteralPath $dest -Force).Count -eq 1) 'only unrelated file left'
Assert-True ((Get-Content -LiteralPath "$dest\unrelated.txt") -eq 'keep') 'unrelated files'
Assert-True ((Get-Content -LiteralPath "$data\hub.db") -eq 'keep') 'library'
Assert-True (![IO.File]::Exists($link)) 'shortcut removed'
Write-Host 'PASS uninstall, SteamVR and data preservation'

# Reject an ancestor junction even if its target contains plausible app files.
$redirect = Join-Path $case 'redirect'
$foreign = Join-Path $case 'other'
[void][IO.Directory]::CreateDirectory("$foreign\apps")
[IO.File]::WriteAllText("$foreign\apps\hub-app.exe", 'untouched')
[void](New-Item -ItemType Junction -Path $redirect -Target $foreign)
try {
    $params.Dest = "$redirect\apps"
    foreach ($action in 'install','uninstall') {
        try { & "$Package\$action.ps1" @params }
        catch {
            if ($_.Exception.Message -notmatch 'Refusing reparse point') { throw }
            Write-Host "PASS $action refuses linked destination"
            continue
        }
        throw "$action accepted a linked destination"
    }
    Assert-True ([IO.File]::ReadAllText("$foreign\apps\hub-app.exe") -eq 'untouched') 'linked file preserved'
} finally {
    # Unlink just the junction created above, never enumerate the target.
    if ([IO.File]::GetAttributes($redirect) -band [IO.FileAttributes]::ReparsePoint) {
        [IO.Directory]::Delete($redirect)
    }
}
