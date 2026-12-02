param([switch]$Release)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'native-env.ps1')
Set-Location -LiteralPath $projectRoot
$desktopFeatures = if ($Release) { 'desktop,tauri/custom-protocol' } else { 'desktop' }
$arguments = @('tauri', 'build', '--features', $desktopFeatures, '--no-bundle')
if (-not $Release) { $arguments += '--debug' }
& npx @arguments
if ($LASTEXITCODE -ne 0) { throw 'DNFVision native build failed.' }
