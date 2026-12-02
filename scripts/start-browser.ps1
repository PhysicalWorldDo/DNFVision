$ErrorActionPreference = 'Stop'
$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
Set-Location -LiteralPath $projectRoot
$workDir = Join-Path $projectRoot '.work'
New-Item -ItemType Directory -Path (Join-Path $workDir 'tmp') -Force | Out-Null
$env:TEMP = Join-Path $workDir 'tmp'
$env:TMP = $env:TEMP
$env:CARGO_TARGET_DIR = Join-Path $projectRoot 'target'
$env:DNF_VISION_HOME = $projectRoot
if (-not (Test-Path -LiteralPath (Join-Path $projectRoot 'node_modules'))) {
    $env:npm_config_cache = Join-Path $workDir 'npm-cache'
    npm ci --no-fund --no-audit
    if ($LASTEXITCODE -ne 0) { throw 'Frontend dependency installation failed.' }
}
cargo build -p dnf-vision-app --features dev-server --bin vision-dev-server
if ($LASTEXITCODE -ne 0) { throw 'Rust backend build failed.' }
$backend = Start-Process -FilePath (Join-Path $projectRoot 'target\debug\vision-dev-server.exe') -WorkingDirectory $projectRoot -WindowStyle Hidden -PassThru -RedirectStandardOutput (Join-Path $workDir 'backend.log') -RedirectStandardError (Join-Path $workDir 'backend-error.log')
try { npm run dev }
finally { if (-not $backend.HasExited) { Stop-Process -Id $backend.Id } }
