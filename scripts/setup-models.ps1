param(
    [string]$ModelDir = (Join-Path $PSScriptRoot '..\models\siglip2')
)

$ErrorActionPreference = 'Stop'
$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$workDir = Join-Path $projectRoot '.work\models'
New-Item -ItemType Directory -Path $workDir, $ModelDir -Force | Out-Null
$env:TEMP = $workDir
$env:TMP = $workDir
$ModelDir = [IO.Path]::GetFullPath($ModelDir)
$curlPath = Join-Path $env:SystemRoot 'System32\curl.exe'
if (-not (Test-Path -LiteralPath $curlPath)) { throw "Windows curl.exe was not found: $curlPath" }

# Keep the image encoder on the same immutable export revision as the index.
$revision = 'ba1f3b0843f24bc5417d38e19c37b287d719b2f4'
$baseUrl = "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/$revision"

function Get-ModelFile([string]$Url, [string]$Destination) {
    if ((Test-Path -LiteralPath $Destination) -and (Get-Item -LiteralPath $Destination).Length -gt 0) {
        Write-Host "Using existing $Destination"
        return
    }
    $partial = "$Destination.part"
    Write-Host "Downloading $Url"
    & $curlPath --silent --show-error --location --fail --retry 2 --retry-delay 2 --output $partial $Url
    if ($LASTEXITCODE -ne 0) { throw "Download failed ($LASTEXITCODE): $Url" }
    Move-Item -LiteralPath $partial -Destination $Destination -Force
}

foreach ($name in @('config.json', 'preprocessor_config.json')) {
    Get-ModelFile "$baseUrl/$name" (Join-Path $ModelDir $name)
}
foreach ($name in @('vision_model_quantized.onnx')) {
    Get-ModelFile "$baseUrl/onnx/$name" (Join-Path $ModelDir $name)
}

$runtimeVersion = '1.22.0' # Matches ort 2.0.0-rc.10 / ONNX Runtime API 22.
$runtimeDir = Join-Path $ModelDir 'runtime'
if (-not (Test-Path -LiteralPath (Join-Path $runtimeDir 'onnxruntime.dll'))) {
    # Official native DLLs from Microsoft's NuGet package. This is just a ZIP
    # container; inference does not depend on .NET or a NuGet installation.
    $runtimeZip = Join-Path $workDir "microsoft.ml.onnxruntime.$runtimeVersion.zip"
    Get-ModelFile "https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/$runtimeVersion/microsoft.ml.onnxruntime.$runtimeVersion.nupkg" $runtimeZip
    $unpackDir = Join-Path $workDir "ort-$runtimeVersion"
    Expand-Archive -LiteralPath $runtimeZip -DestinationPath $unpackDir -Force
    New-Item -ItemType Directory -Path $runtimeDir -Force | Out-Null
    $runtimeSource = Join-Path $unpackDir 'runtimes\win-x64\native'
    Get-ChildItem -LiteralPath $runtimeSource -Filter '*.dll' | ForEach-Object {
        Copy-Item -LiteralPath $_.FullName -Destination $runtimeDir -Force
    }
    foreach ($name in @('LICENSE', 'LICENSE.txt', 'ThirdPartyNotices.txt')) {
        $license = Join-Path $unpackDir $name
        if (Test-Path -LiteralPath $license) {
            Copy-Item -LiteralPath $license -Destination (Join-Path $runtimeDir $name) -Force
        }
    }
}

$manifest = [ordered]@{
    name = 'SigLIP 2 Base INT8 image encoder'
    repository = 'onnx-community/siglip2-base-patch16-224-ONNX'
    revision = $revision
    runtime = "onnxruntime-$runtimeVersion-win-x64"
    files = @{}
}
foreach ($name in @('vision_model_quantized.onnx','preprocessor_config.json')) {
    $manifest.files[$name] = (Get-FileHash -LiteralPath (Join-Path $ModelDir $name) -Algorithm SHA256).Hash.ToLowerInvariant()
}
$manifest | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $ModelDir 'model-manifest.json') -Encoding utf8
Write-Host "Ready: $ModelDir"
Write-Host 'Open DNFVision > recognition model, choose this directory, then import/re-import your library.'
Write-Host 'No Python is used. Inference runs locally on CPU. Model files are not included in the executable.'
Write-Host 'Image recognition only: no text model or tokenizer is downloaded or required.'
