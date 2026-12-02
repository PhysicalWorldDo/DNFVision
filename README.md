# DNFVision

Rust + Tauri 2 / WebView2 的本地 DNF 素材识别工作台。通过图片／截图反查 NPK、IMG 与帧；当前版本仅提供图片识别，已移除文字搜索。运行、资源解码和模型推理均不依赖 Python。

## 启动

便携 ZIP 为 `release/DNFVision-0.1.0-win-x64.zip`；项目根目录的 `start.cmd`／`start-compact.cmd` 指向最新本地交付目录。解压整个 ZIP 后直接双击 `DNFVision.exe`；程序以 EXE 所在目录为工作区，按旁边的 `portable.json` 加载索引、图像模型和运行库，不依赖启动脚本、当前工作目录或 Node 服务。Windows 需有 WebView2 Runtime。

1. 在“识别引擎”中查看模型状态。默认发现 `models/siglip2`，也可填写完整模型目录并加载。
2. 在“素材库”中选择图片或 NPK 所在文件夹，再开始导入。原始素材始终只读。
3. 在“检索工作台”选择图片、按 `Ctrl+V` 直接粘贴图片／截图，或填写图片路径查询。
4. 点击候选查看预览、相似度、原始 NPK 路径、精确 IMG 路径和帧号；可复制完整来源。

标题栏已内置，支持拖动、双击最大化／还原、最小化和关闭。使用预建索引只需识别；自行添加其他 NPK 根目录时进入“训练与建库”，查看模型下载链接并开始、停止或续建。建库提取图像特征、训练检索码本，不微调 SigLIP。不同素材根目录使用独立库，原预建索引保留，重启会恢复选中的库。

建库页可查看实际排除的 NPK，并搜索、筛选和勾选其他需要整包排除的素材。玩家时装和玩家武器排除规则默认勾选，可分别取消，清单数量随开关即时更新；怪物武器保留。混合 NPK 会显示仅排除其中多少 IMG。清单预览不修改索引，开始建库时应用并保存规则开关和自选排除，原始文件始终只读。

模型未就绪时，界面只提供明确标示的“轮廓与颜色匹配”。更换不兼容的图像模型后需重新导入素材，以生成相应版本的语义向量；此次移除文字塔保留原有图像模型与已验证索引的兼容性，无需重新建库。导入可停止，当前未完成源文件事务会回滚；再次导入检查变动，完整扫描后清理已删除来源。

## 模型

本地 CPU 推理使用 SigLIP 2 Base INT8 图像编码器，紧凑全库使用 FP16／DirectML 图像编码器。Rust `ort` 调用 ONNX Runtime 1.22.0，不需要文字模型或分词器。

模型下载／补全命令：

```powershell
& .\scripts\setup-models.ps1
```

脚本固定 ONNX 导出版本，只下载图像模型与其配置；模型来自 `onnx-community/siglip2-base-patch16-224-ONNX`。Runtime 来自微软官方 NuGet 包，只解出原生 DLL，无需 .NET 运行时。图像模型及原生库不包含在 EXE 中。首次准备需要联网，之后检索在本地执行。使用预建索引的用户无需建库，但查询图片仍需由图像模型生成特征，因此运行时仍要保留图像模型。旧模型目录中已存在的文字模型不会被下载脚本主动删除，精简交付无需包含它们。

## 资源支持与当前边界

- PNG、JPEG、WebP、BMP 等图片；只读 NPK 索引及 IMG V1/V2/V4/V5/V6。
- ARGB1555/4444/8888、调色板、LINK、zlib/Oodle、V5 BC7/BC7Prep 图集。
- 资源解码由 Rust 实现；BC7 使用静态链接的便携 C++ codec，Oodle 使用 vendored Rust `oozextract`。无需 Python、Go 服务或用户另找 codec DLL。
- DDS 图集支持 DXT1/3/5（BC1/2/3）与 BC7；直接帧 DXT、非零图集旋转和未知格式明确报告不支持，不使用猜测图像替代。
- 当前结果是语义／视觉相似候选，不是 DNF 专有名称的权威识别。复杂截图中的分层人物、遮挡和多重特效建议先裁剪目标。
- 第一版使用 SQLite 中的版本化向量逐项检索；百万级全库尚未做性能验收。DINO 局部精排、ANN、多帧查询、自动部件检测和 ANI/ACT/PVF 引用关联留待后续实现。

## 数据与目录

已完成全库建库的 FP16／DirectML 紧凑模式可直接打开便携目录中的 EXE，或使用根目录 `start-compact.cmd`。包内含预建索引、视觉模型、ONNX Runtime／DirectML 和必要 MSVC 运行文件，不含文字模型或分词器。预建范围排除玩家时装与玩家武器、保留怪物武器，每个索引目录上限为1GB。预建索引仍需匹配的原始素材目录与版本；自己的目录可独立建库。入口、实际检索结果与限制见 [IMG 紧凑索引](docs/COMPACT_INDEX.md) 和 [发布验收](docs/RELEASE_VALIDATION.md)。

```text
crates/vision-core/       图片处理、图像推理、SQLite 与检索
crates/dnf-resource/      只读 NPK/IMG 解码及原生 codec
src-tauri/               Tauri 宿主、IPC、任务和浏览器验证服务
src/                     React / TypeScript 界面
models/siglip2/           外置模型与 Runtime
data/                    正常启动时的数据库、配置和查询图片
.work/                   本任务的临时文件、测试库、下载和截图
```

可用 `DNF_VISION_HOME` 指定应用根目录，`DNF_VISION_DATA_DIR` 指定独立数据目录。开发验证使用 `.work/browser-data`，不向正常用户库植入测试素材。

## 开发与验证

需要 Node.js、MSVC Rust 工具链和 Windows SDK。项目已固定 Windows MSVC 工具链。

```powershell
npm ci
npm test
cargo test --workspace
& .\scripts\build-desktop.ps1          # 本地可运行的 debug EXE
& .\scripts\build-desktop.ps1 -Release # 优化构建
& .\scripts\start-desktop.ps1          # 桌面热更新开发
& .\scripts\start-browser.ps1          # 浏览器验证：真实 Rust 后端 + Vite
& .\scripts\package.ps1                # 构建并生成便携目录、ZIP、SHA-256
```

原生脚本自动从注册表寻找 Windows SDK 的 `rc.exe`，支持 SDK 安装在其他磁盘。所有脚本把 TEMP/TMP 和构建输出指向 E 盘项目目录。

浏览器验证地址为 `http://127.0.0.1:1420`，后端仅监听 `127.0.0.1:1421`。桌面版使用 IPC，不依赖这个 HTTP 服务。WebView 界面需用 Codex 内置浏览器验证，不使用 Windows 点击自动化。

已完成的检查及限制见 `docs/VALIDATION.md`。第三方许可见资源 crate 的 `vendor`、字体的 `OFL.txt` 与模型来源。

源码不包含游戏资源、预建索引、模型或本机 `.work` 数据。普通源码构建可直接运行上述开发命令；生成带预建索引的完整发布包时，应提供自己的数据路径：

```powershell
& .\scripts\package.ps1 -IndexPath '<compact.sqlite3>' -ModelDir '<FP16模型目录>' -RuntimeDir '<DirectML运行库目录>' -CrtDir '<MSVC x64 Redist目录>'
```

发布包根目录含 `tool.json`，入口为 `DNFVision.exe`，可独立启动，也可通过物理世界的工具箱安装。应用源码许可见 [LICENSE](LICENSE)，组件说明见 [THIRD_PARTY.md](THIRD_PARTY.md)。
