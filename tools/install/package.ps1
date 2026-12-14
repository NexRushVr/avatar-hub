# Run at the root of the public checkout after cargo build --release.
param(
    [string]$ReleaseDir = 'target\release',
    [string]$OutDir = 'dist'
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
Add-Type -AssemblyName System.IO.Compression
$version = (Select-String -LiteralPath 'Cargo.toml' -Pattern '^version = "([^"]+)"').Matches[0].Groups[1].Value
$schema = @(Get-ChildItem -LiteralPath 'crates\hub-core\migrations' -Filter '*.sql' -File).Count
$files = [ordered]@{}
foreach ($name in 'hub-app.exe','hub-logger.exe') {
    $path = Join-Path $ReleaseDir $name
    $bytes = [IO.File]::ReadAllBytes([IO.Path]::GetFullPath($path))
    $text = [Text.Encoding]::ASCII.GetString($bytes).Replace([string][char]0, '')
    if ($text -match '(?i)[a-z]:[\\/]+users[\\/]' ) { throw "User path in $name" }
    if ($text -match 'VCRUNTIME\d+(_\d+)?\.dll') { throw "Dynamic Visual C++ dependency in $name" }
    $files[$name] = $path
}
foreach ($name in 'install.cmd','install.ps1','uninstall.cmd','uninstall.ps1') {
    $files[$name] = Join-Path $PSScriptRoot $name
}
foreach ($name in 'README.txt','LICENSE','THIRD-PARTY-NOTICES') { $files[$name] = $name }
$dir = [IO.Directory]::CreateDirectory([IO.Path]::GetFullPath($OutDir))
$leaf = "avatar-hub-$version-windows-x64.zip"
$zip = Join-Path $dir.FullName $leaf
$archive = [IO.Compression.ZipFile]::Open($zip, 'Create')
try {
    foreach ($name in $files.Keys) {
        $path = [IO.Path]::GetFullPath($files[$name])
        if ($name -eq 'install.ps1') {
            $body = [IO.File]::ReadAllText($path)
            $body = $body -replace '(?m)^\$schemaVersion = \d+ ', ('$schemaVersion = ' + $schema + ' ')
            $writer = [IO.StreamWriter]::new($archive.CreateEntry($name).Open())
            try { $writer.Write($body) } finally { $writer.Dispose() }
        } else {
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $path, $name)
        }
    }
} finally { $archive.Dispose() }
$hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -LiteralPath (Join-Path $dir.FullName 'SHA256SUMS.txt') -Encoding ASCII -Value "$hash  $leaf"
Write-Host "Built $zip"
