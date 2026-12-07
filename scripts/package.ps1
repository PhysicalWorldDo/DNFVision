[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [string]$WorkDir,
    [string]$BuildTargetDir,
    [string]$IndexPath,
    [string]$ModelDir,
    [string]$RuntimeDir,
    [string]$CrtDir = 'E:\VisualStudio\VC\Redist\MSVC\14.51.36231\x64\Microsoft.VC145.CRT'
)

$ErrorActionPreference = 'Stop'
$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$taskBase = Join-Path $projectRoot '.work\release-consolidation'
$taskRoot = if ($WorkDir) { [IO.Path]::GetFullPath($WorkDir) } else { $taskBase }
$taskTemp = Join-Path $taskRoot 'tmp'
if (-not $BuildTargetDir) { $BuildTargetDir = Join-Path $projectRoot 'target' }
$BuildTargetDir = [IO.Path]::GetFullPath($BuildTargetDir)
$releaseRoot = Join-Path $projectRoot 'release'
$priorTask = Join-Path $projectRoot '.work\compact-img-index-20261201'
if (-not $IndexPath) { $IndexPath = Join-Path $priorTask 'index-fp16\compact.sqlite3' }
if (-not $ModelDir) { $ModelDir = Join-Path $priorTask 'gpu-pilot\models-fp16' }
if (-not $RuntimeDir) { $RuntimeDir = Join-Path $priorTask 'gpu-pilot\runtime-directml-1.22.0' }
$IndexPath = [IO.Path]::GetFullPath($IndexPath)
$ModelDir = [IO.Path]::GetFullPath($ModelDir)
$RuntimeDir = [IO.Path]::GetFullPath($RuntimeDir)
$CrtDir = [IO.Path]::GetFullPath($CrtDir)

function Assert-InDirectory([string]$Path, [string]$Directory) {
    $absolute = [IO.Path]::GetFullPath($Path)
    $prefix = [IO.Path]::GetFullPath($Directory).TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
    if (-not $absolute.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Output path leaves the intended directory: $absolute"
    }
}

function Require-File([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf) -or (Get-Item -LiteralPath $Path).Length -eq 0) {
        throw "Required file was not found or is empty: $Path"
    }
}

function Assert-ExecutableAvailable([string]$Path) {
    if (Test-Path -LiteralPath $Path) {
        try {
            $handle = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
            $handle.Dispose()
        } catch {
            throw "Cannot update the fixed EXE (running, occupied or not writable): $Path. Close the application and retry."
        }
    }
}

function Publish-PortableFiles([string]$Staging, [string]$Destination) {
    Assert-ExecutableAvailable (Join-Path $Destination 'DNFVision.exe')
    $data = Join-Path $Destination 'data'
    $preserveData = Test-Path -LiteralPath $data
    if ($preserveData -and -not (Test-Path -LiteralPath $data -PathType Container)) { throw "User data path is not a directory: $data" }
    New-Item -ItemType Directory -Path $Destination -Force | Out-Null
    foreach ($item in Get-ChildItem -LiteralPath $Staging -Force) {
        if ($preserveData -and $item.Name -eq 'data') { continue }
        Copy-Item -LiteralPath $item.FullName -Destination $Destination -Recurse -Force
    }
}

if (-not $taskRoot.Equals($taskBase, [StringComparison]::OrdinalIgnoreCase)) { Assert-InDirectory $taskRoot $taskBase }
Assert-InDirectory $taskRoot $projectRoot

$runtimeFiles = @('onnxruntime.dll', 'onnxruntime_providers_shared.dll', 'DirectML.dll')
$crtFiles = @('msvcp140.dll', 'msvcp140_1.dll', 'vcruntime140.dll', 'vcruntime140_1.dll')
Require-File $IndexPath
Require-File (Join-Path $ModelDir 'vision_model_fp16.onnx')
foreach ($name in $runtimeFiles) { Require-File (Join-Path $RuntimeDir $name) }
foreach ($name in $crtFiles) { Require-File (Join-Path $CrtDir $name) }
$application = Get-Content -LiteralPath (Join-Path $projectRoot 'src-tauri\tauri.conf.json') -Raw -Encoding utf8 | ConvertFrom-Json
$version = [string]$application.version
if ($version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+(?:[-+][A-Za-z0-9.-]+)?$') { throw "Invalid package version: $version" }
$artifactName = 'DNFVision-win-x64'
$destination = $releaseRoot
Assert-ExecutableAvailable (Join-Path $destination 'DNFVision.exe')
$stageRoot = Join-Path $taskRoot ("package-" + [Guid]::NewGuid().ToString('N'))
$staging = Join-Path $stageRoot 'files'
Assert-InDirectory $stageRoot $taskRoot
Assert-InDirectory $destination $projectRoot
New-Item -ItemType Directory -Path $taskTemp, $releaseRoot, $staging -Force | Out-Null
$savedTemp = $env:TEMP
$savedTmp = $env:TMP
$savedTarget = $env:CARGO_TARGET_DIR
Push-Location -LiteralPath $projectRoot
$packageSucceeded = $false
try {
    $env:TEMP = $taskTemp
    $env:TMP = $taskTemp
    $env:CARGO_TARGET_DIR = $BuildTargetDir
    if (-not $SkipBuild) {
        & (Join-Path $PSScriptRoot 'build-desktop.ps1') -Release
        if ($LASTEXITCODE -ne 0) { throw 'Desktop build failed.' }
        $env:TEMP = $taskTemp
        $env:TMP = $taskTemp
    }
    $compiled = Join-Path $BuildTargetDir 'release\dnf-vision.exe'
    Require-File $compiled
    New-Item -ItemType Directory -Path (Join-Path $staging 'data'), (Join-Path $staging 'models\siglip2'), (Join-Path $staging 'runtime') -Force | Out-Null
    Copy-Item -LiteralPath $compiled -Destination (Join-Path $staging 'DNFVision.exe')
    Copy-Item -LiteralPath (Join-Path $ModelDir 'vision_model_fp16.onnx') -Destination (Join-Path $staging 'models\siglip2\vision_model_fp16.onnx')
    foreach ($name in @('config.json', 'preprocessor_config.json', 'manifest.json', 'LICENSE', 'LICENSE.txt', 'NOTICE', 'NOTICE.txt')) {
        $source = Join-Path $ModelDir $name
        if (Test-Path -LiteralPath $source -PathType Leaf) { Copy-Item -LiteralPath $source -Destination (Join-Path $staging 'models\siglip2') }
    }
    foreach ($name in $runtimeFiles) { Copy-Item -LiteralPath (Join-Path $RuntimeDir $name) -Destination (Join-Path $staging 'runtime') }
    foreach ($name in @('LICENSE', 'LICENSE.txt', 'ThirdPartyNotices.txt', 'NOTICE', 'NOTICE.txt')) {
        $source = Join-Path $RuntimeDir $name
        if (Test-Path -LiteralPath $source -PathType Leaf) { Copy-Item -LiteralPath $source -Destination (Join-Path $staging 'runtime') }
    }
    foreach ($name in $crtFiles) { Copy-Item -LiteralPath (Join-Path $CrtDir $name) -Destination $staging }
    $projectLicense = Join-Path $projectRoot 'LICENSE'
    if (Test-Path -LiteralPath $projectLicense -PathType Leaf) { Copy-Item -LiteralPath $projectLicense -Destination $staging }
    $toolDescriptor = Join-Path $projectRoot 'tool.json'
    $tool = Get-Content -LiteralPath $toolDescriptor -Raw -Encoding utf8 | ConvertFrom-Json
    if ($tool.version -cne $version -or $tool.id -cne 'dnf_vision' -or $tool.entry -cne 'DNFVision.exe') {
        throw 'Tool descriptor must match the application version and portable entry.'
    }
    Copy-Item -LiteralPath $toolDescriptor -Destination $staging
    Copy-Item -LiteralPath (Join-Path $projectRoot 'THIRD_PARTY.md') -Destination $staging
    Copy-Item -LiteralPath (Join-Path $projectRoot 'licenses') -Destination (Join-Path $staging 'licenses') -Recurse
    $portable = [ordered]@{
        modelDir = 'models/siglip2'
        dataDir = 'data'
        runtime = 'runtime/onnxruntime.dll'
        executionProvider = 'directml'
        modelVariant = 'fp16'
    }
    [IO.File]::WriteAllText((Join-Path $staging 'portable.json'), ($portable | ConvertTo-Json), [Text.UTF8Encoding]::new($false))
    @'
# DNFVision 便携版

解压整个压缩包到有写入权限的目录，直接双击 DNFVision.exe。程序以 EXE 所在目录为工作区，前端界面已嵌入，无需 Rust、Node.js、Python 或启动脚本。

本包已含训练完成的索引、图像识别模型和本地推理运行库。首次打开没有绑定的素材来源；在“素材库”选择与索引匹配的本地 NPK 文件夹并绑定，即可复用已有索引，无需重新训练。

索引与本地素材来源分别保存。包内索引初始为未绑定状态，不自动采用开发机器的路径；游戏资源不随本包提供。检索仍需只读访问匹配版本的原始 NPK 素材。

原始资源不会被修改或重新打包。

portable.json 使用相对目录：data/ 为索引和查询缓存，models/siglip2/ 为视觉模型，runtime/ 为 ONNX Runtime 和 DirectML。不要单独移动 EXE 或删除这些配套文件；文字模型和分词器不需要。

Windows 需要已安装的 Microsoft Edge WebView2 Runtime 和支持 DirectML 的 GPU。TEMP/TMP 由程序指向本目录内的临时目录。
'@ | Set-Content -LiteralPath (Join-Path $staging 'README.md') -Encoding utf8
    @'
# 组件来源

- SigLIP 2 Base FP16 图像编码器：onnx-community/siglip2-base-patch16-224-ONNX，固定导出 revision ba1f3b0843f24bc5417d38e19c37b287d719b2f4。
  https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/tree/ba1f3b0843f24bc5417d38e19c37b287d719b2f4
- ONNX Runtime DirectML 1.22.0：Microsoft.ML.OnnxRuntime.DirectML 官方 NuGet 包。
- DirectML 1.15.4：Microsoft.AI.DirectML 官方 NuGet 包。
- MSVC x64 CRT：本机 Visual Studio 官方 VC Redist 目录中的应用本地运行文件。

如源组件目录提供 LICENSE/NOTICE 文件，本包在对应目录保留其副本。
'@ | Set-Content -LiteralPath (Join-Path $staging 'SOURCES.md') -Encoding utf8

    $snapshotLog = Join-Path $stageRoot 'snapshot.json'
    $snapshotOutput = & cargo run --locked --release -p vision-core --example compact_snapshot -- --source $IndexPath --output (Join-Path $staging 'data\compact.sqlite3') --unbound
    if ($LASTEXITCODE -ne 0) { throw 'Read-only compact index snapshot failed; the existing delivery was not changed.' }
    $snapshotOutput | Set-Content -LiteralPath $snapshotLog -Encoding utf8
    $snapshot = ($snapshotOutput -join "`n") | ConvertFrom-Json
    Require-File (Join-Path $staging 'data\compact.sqlite3')
    $files = @(Get-ChildItem -LiteralPath $staging -File -Recurse -Force)
    if (@($files | Where-Object { $_.Name -match '^(?:text_model|tokenizer)' -or $_.Name -eq 'library.sqlite3' }).Count -ne 0) { throw 'A non-portable model/configuration file was staged.' }
    $inventory = [ordered]@{
        version = $version
        modelVersion = $snapshot.model_version
        imgCount = $snapshot.img_count
        files = @($files | ForEach-Object { [ordered]@{ path = $_.FullName.Substring($staging.Length + 1).Replace('\', '/'); bytes = $_.Length } })
    }
    [IO.File]::WriteAllText((Join-Path $staging 'files.json'), ($inventory | ConvertTo-Json -Depth 6), [Text.UTF8Encoding]::new($false))

    $archive = Join-Path $releaseRoot "$artifactName.zip"
    $temporaryArchive = Join-Path $stageRoot "$artifactName.zip"
    Assert-InDirectory $temporaryArchive $stageRoot
    Assert-InDirectory $archive $releaseRoot
    Compress-Archive -Path (Join-Path $staging '*') -DestinationPath $temporaryArchive -CompressionLevel Optimal
    $unpackedBytes = [long]((Get-ChildItem -LiteralPath $staging -File -Recurse -Force | Measure-Object Length -Sum).Sum)
    Publish-PortableFiles $staging $destination
    Move-Item -LiteralPath $temporaryArchive -Destination $archive -Force
    $executable = Join-Path $destination 'DNFVision.exe'
    $exeHash = (Get-FileHash -LiteralPath $executable -Algorithm SHA256).Hash.ToLowerInvariant()
    $zipHash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
    $checksum = Join-Path $releaseRoot "$artifactName.sha256"
    @("$exeHash  DNFVision.exe", "$zipHash  $artifactName.zip") | Set-Content -LiteralPath $checksum -Encoding ascii
    [ordered]@{
        directory = $destination
        archive = $archive
        checksums = $checksum
        unpackedBytes = $unpackedBytes
        archiveBytes = (Get-Item -LiteralPath $archive).Length
        imgCount = $snapshot.img_count
        modelVersion = $snapshot.model_version
    } | ConvertTo-Json | Tee-Object -FilePath (Join-Path $taskRoot 'package-result.json')
    $packageSucceeded = $true
} finally {
    Pop-Location
    $env:TEMP = $savedTemp
    $env:TMP = $savedTmp
    $env:CARGO_TARGET_DIR = $savedTarget
    if ($packageSucceeded -and (Test-Path -LiteralPath $stageRoot)) {
        Assert-InDirectory $stageRoot $taskRoot
        Assert-InDirectory $stageRoot $taskBase
        Remove-Item -LiteralPath $stageRoot -Recurse -Force
    }
}
