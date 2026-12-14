# Install for this Windows user from the extracted release or a source checkout.
[CmdletBinding()]
param(
    [string]$Exe,
    [string]$Dest = (Join-Path $env:LOCALAPPDATA 'Programs\avatar-hub'),
    [string]$Versions,
    [string]$DataDir = '',
    [string]$VrchatDir = '',
    [string]$ShortcutDir = [Environment]::GetFolderPath('Programs'),
    [switch]$NoAutostart,
    [switch]$NoStart,
    [switch]$NoBuild
)
$ErrorActionPreference = 'Stop'
$helper = Join-Path $PSScriptRoot 'uninstall.ps1'
if ((Get-Item -LiteralPath $helper -Force).LinkType -in 'SymbolicLink','Junction') { throw "Refusing linked $helper" }
. $helper -HelpersOnly -Dest $Dest -DataDir $DataDir -ShortcutDir $ShortcutDir -NoStart:$NoStart -NoAutostart:$NoAutostart

$Dest = Get-SafePath $Dest
if (!$Versions) { $Versions = $Dest.TrimEnd('\') + '-versions' }
$Versions = Get-SafePath $Versions
$target = Get-SafePath (Join-Path $Dest 'hub-logger.exe')
$appTarget = Get-SafePath (Join-Path $Dest 'hub-app.exe')
$shortcut = Get-SafePath (Join-Path $ShortcutDir 'Avatar Hub.lnk')
$schema = Get-SafePath (Join-Path $Dest 'schema.txt')
$schemaVersion = 4 # Replaced from the migrations directory during packaging.
$zipLogger = Get-SafePath (Join-Path $PSScriptRoot 'hub-logger.exe')
if (!$Exe) {
    if ([IO.File]::Exists($zipLogger)) {
        $Exe = $zipLogger
    } else {
        # Only a source checkout builds. An incomplete zip must never pick up another project.
        if ($PSScriptRoot -notmatch '\\tools\\install$') { throw 'Extract the whole release zip before running install.cmd.' }
        $repo = Get-SafePath (Join-Path $PSScriptRoot '..\..')
        $cargoFile = Get-SafePath (Join-Path $repo 'Cargo.toml')
        if (![IO.File]::Exists($cargoFile)) { throw 'Extract the whole release zip before running install.cmd.' }
        if (!$NoBuild) {
            $features = @()
            Write-Host 'Building release exes...'
            Push-Location -LiteralPath $repo
            try {
                cargo build --locked --release --offline @features -p hub-logger -p hub-app
                if ($LASTEXITCODE) { throw 'Release build failed. Nothing installed.' }
            } finally { Pop-Location }
        }
        $schemaVersion = @(Get-ChildItem -LiteralPath (Get-SafePath (Join-Path $repo 'crates\hub-core\migrations')) -Filter '*.sql' -File).Count
        $build = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repo 'target' }
        $Exe = Join-Path $build 'release\hub-logger.exe'
    }
}
$Exe = Get-SafePath $Exe
$appExe = Get-SafePath (Join-Path ([IO.Path]::GetDirectoryName($Exe)) 'hub-app.exe')
if ($Exe -eq $target) { throw 'Run install.cmd from the extracted release folder.' }
$files = [ordered]@{
    'hub-logger.exe' = $Exe
    'hub-app.exe' = $appExe
    'uninstall.ps1' = $helper
    'uninstall.cmd' = Join-Path $PSScriptRoot 'uninstall.cmd'
}
foreach ($name in $files.Keys) {
    $src = Get-SafePath $files[$name]
    if (![IO.File]::Exists($src)) { throw "Missing $src. Extract all files before installing." }
    [void](Get-SafePath (Join-Path $Dest $name))
}
$runArgs = 'run'
$appArgs = ''
if ($DataDir) {
    $DataDir = Get-SafePath $DataDir
    $appArgs = '--data-dir "' + $DataDir.TrimEnd('\') + '"'
    $runArgs += ' ' + $appArgs
} else { $DataDir = Get-SafePath (Join-Path $env:LOCALAPPDATA 'avatar-hub') }
if ($VrchatDir) { $runArgs += ' --vrchat-dir "' + (Get-SafePath $VrchatDir).TrimEnd('\') + '"' }
$logDir = Get-SafePath (Join-Path $DataDir 'logs')
function Get-StartCount {
    $count = 0
    if ([IO.Directory]::Exists($logDir)) {
        foreach ($file in [IO.Directory]::EnumerateFiles($logDir, 'logger.log*')) {
            $count += @(Select-String -LiteralPath (Get-SafePath $file) -Pattern 'Logger started' -SimpleMatch).Count
        }
    }
    return $count
}
function Test-Logger {
    return [bool](Get-Process -Name hub-logger -ErrorAction SilentlyContinue | Where-Object Path -eq $target)
}
function Start-Logger {
    Start-Process -FilePath $target -ArgumentList $runArgs -WindowStyle Hidden
}
function Copy-VersionFile([string]$Source, [string]$Destination) {
    # Stage each file on the same volume. Replacing avoids writing through hard links.
    $destFile = Get-SafePath $Destination
    $temp = Get-SafePath ($destFile + '.' + [guid]::NewGuid() + '.tmp')
    [IO.File]::Copy((Get-SafePath $Source), $temp)
    try {
        if ([IO.File]::Exists($destFile)) {
            [IO.File]::Replace($temp, $destFile, [System.Management.Automation.Language.NullString]::Value)
        } else { [IO.File]::Move($temp, $destFile) }
    } finally { Remove-InstalledFile $temp }
}

[void][IO.Directory]::CreateDirectory($Dest)
[void][IO.Directory]::CreateDirectory((Get-SafePath $ShortcutDir))
$lnk = Get-LaunchLink $shortcut
if ([IO.File]::Exists($shortcut) -and $lnk.TargetPath -ne $appTarget) { throw "A different shortcut exists at $shortcut" }
$kept = $null
$names = @($files.Keys) + 'schema.txt'
if ([IO.File]::Exists($target)) {
    $kept = Get-SafePath (Join-Path $Versions (Get-Date -Format 'yyyyMMdd-HHmmss-fffffff'))
    [void][IO.Directory]::CreateDirectory($kept)
    foreach ($name in $names) {
        $file = Get-SafePath (Join-Path $Dest $name)
        if ([IO.File]::Exists($file)) { [IO.File]::Copy($file, (Get-SafePath (Join-Path $kept $name))) }
    }
    Write-Host "Previous version kept in $kept"
}
$overlay = $false
if (Get-Process -Name hub-app -ErrorAction SilentlyContinue | Where-Object Path -eq $appTarget) {
    $running = @(Get-CimInstance Win32_Process -Filter "Name='hub-app.exe'" | Where-Object ExecutablePath -eq $appTarget)
    $overlay = [bool]($running.CommandLine -match '--vr-overlay')
    if ($running | Where-Object { $_.CommandLine -notmatch '--vr-overlay' }) {
        throw 'Close the Avatar Hub window and run install.cmd again. The logger is still running.'
    }
}
try {
    Stop-InstalledProgram $target
    if ($overlay) { Stop-InstalledProgram $appTarget }
    foreach ($name in $files.Keys) { Copy-VersionFile $files[$name] (Join-Path $Dest $name) }
    Remove-InstalledFile $schema
    [IO.File]::WriteAllText($schema, [string]$schemaVersion)
    if (!$NoStart) {
        $before = Get-StartCount
        Start-Logger
        $ok = $false
        for ($i = 0; $i -lt 30 -and !$ok; $i++) {
            Start-Sleep -Milliseconds 500
            $ok = (Test-Logger) -and ((Get-StartCount) -gt $before)
        }
        if ($ok) { Start-Sleep -Seconds 3 }
        if (!$ok -or !(Test-Logger)) { throw 'Logger failed its startup check.' }
        Write-Host 'Logger started and healthy.'
    }
} catch {
    if ($kept) {
        Stop-InstalledProgram $target
        foreach ($name in $names) {
            $old = Get-SafePath (Join-Path $kept $name)
            if ([IO.File]::Exists($old)) { Copy-VersionFile $old (Join-Path $Dest $name) }
        }
        if (!$NoStart) { Start-Logger }
        Write-Warning "Restored the previous version from $kept"
    }
    throw
} finally {
    if ($overlay -and !$NoStart) { Start-Process -FilePath $appTarget -ArgumentList ("--vr-overlay " + $appArgs) -WindowStyle Hidden }
}
if (!$NoAutostart) {
    $run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    if (!(Test-Path -LiteralPath $run)) { [void](New-Item -Path $run) }
    Set-ItemProperty -LiteralPath $run -Name 'avatar-hub' -Value ('"' + $target + '" ' + $runArgs)
    Write-Host 'The logger will start when you sign in to Windows. Use -NoAutostart to skip setup.'
}
$lnk.TargetPath = $appTarget
$lnk.WorkingDirectory = $Dest
$lnk.Arguments = $appArgs
$lnk.Save()
Write-Host "Installed in $Dest. Open Avatar Hub from the Start menu."
if (!$NoStart) {
    if ($appArgs) { Start-Process -FilePath $appTarget -ArgumentList $appArgs }
    else { Start-Process -FilePath $appTarget }
}
