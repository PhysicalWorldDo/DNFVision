[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$PackageResult,
    [string]$WorkDir
)

$ErrorActionPreference = 'Stop'
$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$taskBase = Join-Path $projectRoot '.work\release-consolidation'
$taskRoot = if ($WorkDir) { [IO.Path]::GetFullPath($WorkDir) } else { $taskBase }
if (-not $taskRoot.Equals($taskBase, [StringComparison]::OrdinalIgnoreCase) -and -not $taskRoot.StartsWith($taskBase.TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) { throw 'Validation work directory leaves the release task directory.' }
$testRoot = Join-Path $taskRoot 'validation'
$extracted = Join-Path $testRoot ('extracted-' + [Guid]::NewGuid().ToString('N'))
function Assert-ExtractionPath([string]$Path) {
    $absolute = [IO.Path]::GetFullPath($Path)
    $prefix = [IO.Path]::GetFullPath($testRoot).TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
    if (-not $absolute.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) { throw "Extraction path leaves task directory: $absolute" }
}
Assert-ExtractionPath $extracted
New-Item -ItemType Directory -Path (Join-Path $testRoot 'tmp') -Force | Out-Null
$result = Get-Content -LiteralPath $PackageResult -Raw -Encoding utf8 | ConvertFrom-Json

$savedEnvironment = @{}
foreach ($name in @('TEMP', 'TMP', 'DNF_VISION_HOME', 'DNF_VISION_DATA_DIR', 'DNFVISION_MODEL_DIR', 'ORT_DYLIB_PATH', 'DNFVISION_EXECUTION_PROVIDER', 'DNFVISION_MODEL_VARIANT')) {
    $savedEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
}
try {
    $env:TEMP = Join-Path $testRoot 'tmp'
    $env:TMP = $env:TEMP
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::ExtractToDirectory($result.archive, $extracted)
    $inventory = Get-Content -LiteralPath (Join-Path $extracted 'files.json') -Raw -Encoding utf8 | ConvertFrom-Json
    if ($inventory.imgCount -le 0 -or -not $inventory.modelVersion) { throw 'Default package must preserve the trained index and its model identity.' }
    if (@($inventory.files | Where-Object { $_.path -eq 'data/compact.sqlite3' -and $_.bytes -gt 0 }).Count -ne 1) { throw 'Default package inventory must include the trained compact index.' }
    $indexFile = Join-Path $extracted 'data\compact.sqlite3'
    if (-not (Test-Path -LiteralPath $indexFile -PathType Leaf) -or (Get-Item -LiteralPath $indexFile).Length -eq 0) { throw 'Default package must contain the trained compact index.' }
    $zip = [IO.Compression.ZipFile]::OpenRead($result.archive)
    try {
        if (@($zip.Entries | Where-Object { $_.FullName -match '^data[/\\]compact\.sqlite3$' -and $_.Length -gt 0 }).Count -ne 1) { throw 'Default ZIP must include the trained compact index.' }
        if (@($zip.Entries | Where-Object { $_.FullName -match '(?:^|[/\\])library\.sqlite3(?:-|$)' }).Count -ne 0) { throw 'Default ZIP must not include user-specific source settings.' }
    } finally { $zip.Dispose() }
    foreach ($name in @('DNF_VISION_DATA_DIR', 'DNFVISION_MODEL_DIR', 'ORT_DYLIB_PATH', 'DNFVISION_EXECUTION_PROVIDER', 'DNFVISION_MODEL_VARIANT')) {
        Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
    }
    $env:DNF_VISION_HOME = $extracted
    $stderr = Join-Path $testRoot 'smoke-stderr.log'
    $process = Start-Process -FilePath (Join-Path $extracted 'DNFVision.exe') -ArgumentList '--smoke-test' -WorkingDirectory $extracted -WindowStyle Hidden -Wait -PassThru -RedirectStandardOutput (Join-Path $testRoot 'smoke-stdout.log') -RedirectStandardError $stderr
    if ($process.ExitCode -ne 0) { throw "Packaged executable smoke test failed: $($process.ExitCode); $(Get-Content -LiteralPath $stderr -Raw)" }
    $snapshot = Get-Content -LiteralPath (Join-Path $extracted '.work\desktop-smoke.json') -Raw -Encoding utf8 | ConvertFrom-Json
    if ($snapshot.assetCount -ne 0 -or @($snapshot.libraryRoots).Count -ne 0 -or $snapshot.indexAvailable -ne $true) { throw 'First launch must preserve the available index with no bound sources or searchable assets.' }
    [ordered]@{ passed = $true; validation = 'fresh-unbound-zip'; version = $inventory.version; directory = $result.directory; archive = $result.archive; imgCount = $inventory.imgCount; modelVersion = $inventory.modelVersion; assetCount = $snapshot.assetCount; libraryRoots = @($snapshot.libraryRoots); indexAvailable = $snapshot.indexAvailable; model = $snapshot.model } | ConvertTo-Json
} finally {
    foreach ($name in $savedEnvironment.Keys) {
        if ($null -eq $savedEnvironment[$name]) { Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue }
        else { [Environment]::SetEnvironmentVariable($name, $savedEnvironment[$name], 'Process') }
    }
    if (Test-Path -LiteralPath $extracted) {
        Assert-ExtractionPath $extracted
        Remove-Item -LiteralPath $extracted -Recurse -Force
    }
}
