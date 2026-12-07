$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$taskTemp = Join-Path $projectRoot '.work\tmp'
New-Item -ItemType Directory -Path $taskTemp -Force | Out-Null
$env:TEMP = $taskTemp
$env:TMP = $taskTemp
if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = Join-Path $projectRoot 'target' }
$env:npm_config_cache = Join-Path $projectRoot '.work\npm-cache'
$env:DNF_VISION_HOME = $projectRoot
$env:CARGO_HTTP_TIMEOUT = '30'
$env:CARGO_HTTP_LOW_SPEED_LIMIT = '1'
$env:CARGO_NET_RETRY = '1'

# Windows SDK can be installed on another drive. Avoid relying on an SDK PATH.
if (-not $env:RC) {
    $sdkRoots = @(
        (Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots' -ErrorAction SilentlyContinue).KitsRoot10
        (Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows Kits\Installed Roots' -ErrorAction SilentlyContinue).KitsRoot10
    ) | Where-Object { $_ } | Select-Object -Unique
    $resourceCompiler = $sdkRoots | ForEach-Object {
        Get-ChildItem -Path (Join-Path $_ 'bin\*\x64\rc.exe') -ErrorAction SilentlyContinue
    } | Sort-Object FullName -Descending | Select-Object -First 1
    if ($resourceCompiler) { $env:RC = $resourceCompiler.FullName }
}
