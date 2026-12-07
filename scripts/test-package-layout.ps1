[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$taskRoot = Join-Path $projectRoot '.work\release-consolidation'
$testRoot = Join-Path $taskRoot ('package-test-' + [Guid]::NewGuid().ToString('N'))
$fixture = Join-Path $testRoot 'project'
$savedTemp = $env:TEMP
$savedTmp = $env:TMP
$script:snapshotCalls = 0

function Assert-True([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

function cargo {
    $arguments = @($args)
    $output = [string]$arguments[[Array]::IndexOf($arguments, '--output') + 1]
    [IO.File]::WriteAllText($output, 'fresh-unbound-index')
    $script:snapshotCalls++
    $global:LASTEXITCODE = 0
    '{"img_count":123,"model_version":"fixture-model","bytes":19}'
}

try {
    New-Item -ItemType Directory -Force -Path (Join-Path $taskRoot 'tmp'), (Join-Path $fixture 'scripts'), (Join-Path $fixture 'src-tauri'), (Join-Path $fixture 'target\release'), (Join-Path $fixture 'licenses'), (Join-Path $fixture 'inputs\model'), (Join-Path $fixture 'inputs\runtime'), (Join-Path $fixture 'inputs\crt') | Out-Null
    $env:TEMP = Join-Path $taskRoot 'tmp'
    $env:TMP = $env:TEMP
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'package.ps1') -Destination (Join-Path $fixture 'scripts\package.ps1')
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'test-package-empty.ps1') -Destination (Join-Path $fixture 'scripts\test-package-empty.ps1')
    [IO.File]::WriteAllText((Join-Path $fixture 'src-tauri\tauri.conf.json'), '{"version":"0.1.0"}')
    [IO.File]::WriteAllText((Join-Path $fixture 'tool.json'), '{"id":"dnf_vision","entry":"DNFVision.exe","version":"0.1.0"}')
    foreach ($file in @('target\release\dnf-vision.exe', 'licenses\fixture.txt', 'LICENSE', 'THIRD_PARTY.md', 'inputs\index.sqlite3', 'inputs\model\vision_model_fp16.onnx')) {
        [IO.File]::WriteAllText((Join-Path $fixture $file), 'fixture')
    }
    foreach ($file in @('onnxruntime.dll', 'onnxruntime_providers_shared.dll', 'DirectML.dll')) { [IO.File]::WriteAllText((Join-Path $fixture "inputs\runtime\$file"), 'runtime') }
    foreach ($file in @('msvcp140.dll', 'msvcp140_1.dll', 'vcruntime140.dll', 'vcruntime140_1.dll')) { [IO.File]::WriteAllText((Join-Path $fixture "inputs\crt\$file"), 'crt') }
    $buildTarget = Join-Path $fixture '.work\build-target'
    New-Item -ItemType Directory -Force -Path (Join-Path $buildTarget 'release') | Out-Null
    Move-Item -LiteralPath (Join-Path $fixture 'target\release\dnf-vision.exe') -Destination (Join-Path $buildTarget 'release\dnf-vision.exe')
    $arguments = @{ SkipBuild = $true; BuildTargetDir = $buildTarget; IndexPath = (Join-Path $fixture 'inputs\index.sqlite3'); ModelDir = (Join-Path $fixture 'inputs\model'); RuntimeDir = (Join-Path $fixture 'inputs\runtime'); CrtDir = (Join-Path $fixture 'inputs\crt') }
    & (Join-Path $fixture 'scripts\package.ps1') @arguments | Out-Null
    $release = Join-Path $fixture 'release'
    Assert-True (Test-Path -LiteralPath (Join-Path $release 'DNFVision.exe') -PathType Leaf) 'EXE must be published directly in the fixed release root.'
    Assert-True ((Get-Content -LiteralPath (Join-Path $release 'data\compact.sqlite3') -Raw) -eq 'fresh-unbound-index') 'First delivery must install the fresh unbound index.'
    $archive = Join-Path $release 'DNFVision-win-x64.zip'
    Assert-True (Test-Path -LiteralPath $archive -PathType Leaf) 'ZIP filename must remain fixed.'
    Assert-True (Test-Path -LiteralPath (Join-Path $release 'DNFVision-win-x64.sha256') -PathType Leaf) 'Checksum filename must remain fixed.'

    foreach ($file in @('compact.sqlite3', 'compact.sqlite3-wal', 'library.sqlite3', 'active-library.json')) { [IO.File]::WriteAllText((Join-Path $release "data\$file"), "user-$file") }
    [IO.File]::WriteAllText((Join-Path $buildTarget 'release\dnf-vision.exe'), 'updated-executable')
    & (Join-Path $fixture 'scripts\package.ps1') @arguments | Out-Null
    foreach ($file in @('compact.sqlite3', 'compact.sqlite3-wal', 'library.sqlite3', 'active-library.json')) {
        Assert-True ((Get-Content -LiteralPath (Join-Path $release "data\$file") -Raw) -eq "user-$file") "Update overwrote user data: $file"
    }
    Assert-True ((Get-Content -LiteralPath (Join-Path $release 'DNFVision.exe') -Raw) -eq 'updated-executable') 'Update must replace the fixed EXE.'
    Assert-True (@(Get-ChildItem -LiteralPath $release -Directory | Where-Object Name -like 'DNFVision-*').Count -eq 0) 'Versioned release directories must not be created.'
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
        $entry = @($zip.Entries | Where-Object FullName -match '^data[/\\]compact\.sqlite3$')[0]
        $reader = [IO.StreamReader]::new($entry.Open())
        try { Assert-True ($reader.ReadToEnd() -eq 'fresh-unbound-index') 'ZIP must use fresh unbound staging, not the installed user index.' } finally { $reader.Dispose() }
        Assert-True (@($zip.Entries | Where-Object FullName -match '(?:^|[/\\])library\.sqlite3$').Count -eq 0) 'ZIP must not include installed user bindings.'
    } finally { $zip.Dispose() }
    $fixtureTask = Join-Path $fixture '.work\release-consolidation'
    Assert-True (@(Get-ChildItem -LiteralPath $fixtureTask -Directory -Filter 'package-*').Count -eq 0) 'Successful package staging must be removed.'

    $beforeCalls = $script:snapshotCalls
    $lock = [IO.File]::Open((Join-Path $release 'DNFVision.exe'), [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    $rejected = $false
    try {
        try { & (Join-Path $fixture 'scripts\package.ps1') @arguments | Out-Null } catch { $rejected = $true }
    } finally { $lock.Dispose() }
    Assert-True $rejected 'An occupied EXE must reject publication.'
    Assert-True ($script:snapshotCalls -eq $beforeCalls) 'Occupied fixed EXE must fail before exporting a new package.'

    function Start-Process {
        param($FilePath, $ArgumentList, $WorkingDirectory, $WindowStyle, [switch]$Wait, [switch]$PassThru, $RedirectStandardOutput, $RedirectStandardError)
        Assert-True ($WorkingDirectory.StartsWith((Join-Path $fixtureTask 'validation'), [StringComparison]::OrdinalIgnoreCase)) 'Empty-source validation must run the extracted ZIP, never the live release.'
        New-Item -ItemType Directory -Path (Join-Path $WorkingDirectory '.work') -Force | Out-Null
        [IO.File]::WriteAllText((Join-Path $WorkingDirectory '.work\desktop-smoke.json'), '{"assetCount":0,"libraryRoots":[],"indexAvailable":true}')
        [IO.File]::WriteAllText($RedirectStandardOutput, '')
        [IO.File]::WriteAllText($RedirectStandardError, '')
        [pscustomobject]@{ ExitCode = 0 }
    }
    & (Join-Path $fixture 'scripts\test-package-empty.ps1') -PackageResult (Join-Path $fixtureTask 'package-result.json') | Out-Null
    Assert-True (@(Get-ChildItem -LiteralPath (Join-Path $fixtureTask 'validation') -Directory -Filter 'extracted-*').Count -eq 0) 'Archive validation extraction must be cleaned.'
    [ordered]@{ passed = $true; checks = @('fixed-root', 'preserved-user-data', 'fresh-unbound-zip', 'occupied-exe-rejected', 'cleaned-staging', 'archive-only-validation') } | ConvertTo-Json
} finally {
    $env:TEMP = $savedTemp
    $env:TMP = $savedTmp
    if (Test-Path -LiteralPath $testRoot) {
        $absolute = [IO.Path]::GetFullPath($testRoot)
        $prefix = [IO.Path]::GetFullPath($taskRoot).TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
        if (-not $absolute.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) { throw "Test cleanup leaves task directory: $absolute" }
        Remove-Item -LiteralPath $absolute -Recurse -Force
    }
}
