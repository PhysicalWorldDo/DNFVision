# DNFVision

Rust + Tauri 2 / WebView2 的本地 DNF 素材识别工作台。通过图片／截图反查 NPK、IMG 与帧；当前版本仅提供图片识别，已移除文字搜索。运行、资源解码和模型推理均不依赖 Python。

## 启动

本地入口固定为 `E:\DNFAutoPlay\DNFVision\release\DNFVision.exe`，直接双击启动。便携 ZIP 固定为 `release/DNFVision-win-x64.zip`，校验文件为 `release/DNFVision-win-x64.sha256`。解压整个 ZIP 后直接双击其中的 `DNFVision.exe`；程序以 EXE 所在目录为工作区，按旁边的 `portable.json` 加载索引、图像模型和运行库。Windows 需有 WebView2 Runtime。

1. 在“识别引擎”中查看模型状态。默认发现 `models/siglip2`，也可填写完整模型目录并加载。
2. 首次来源列表为空。在“素材库”绑定与已有索引匹配的本地 NPK 文件夹，即可复用索引；其他图片或 NPK 文件夹可另外导入。原始素材始终只读。
3. 在“检索工作台”选择图片、按 `Ctrl+V` 直接粘贴图片／截图，或填写图片路径查询。
4. 点击候选打开对应 IMG 并定位命中帧。可用上一帧／下一帧、帧号输入、缩略图条或左右方向键浏览完整 IMG，随时回到命中帧；支持展开大图、适应窗口和 1:1 查看。复制完整来源使用当前浏览帧，相似度仍归属于原检索命中。

标题栏已内置，支持拖动、双击最大化／还原、最小化和关闭。便携包保留已训练的索引和图像模型；首次打开没有绑定的素材来源，绑定本地素材目录后即可使用已有索引，无需重新训练。“训练与建库”可更新当前索引或为其他 NPK 根目录建立新索引，支持停止或续建，不微调 SigLIP。不同素材根目录使用独立库，重启会恢复选中的库。

NPK 绑定只比较文件字节大小，直接读取文件元数据，不计算整个 NPK 的 SHA-256，也不使用修改时间或创建时间。同大小的内容差异不在绑定阶段判断。目录缺少 NPK 或大小与索引不匹配时，分别显示数量和文件清单，不阻止绑定。检索时仍按已保存的 IMG 名称、载荷大小和 SHA-256 核验素材，只复用兼容 IMG，跳过变化、无法读取或无法确认兼容的部分；目录条目重排仍可定位，不逐帧核验。缺失包和不可用 IMG 不占用候选名额，索引数据继续保留。

旧索引的 `大小:修改时间` 与新索引的 `大小:sha256:摘要` 都直接使用已有大小字段，因此无需摘要迁移、重新清点或重新训练。已有识别特征、模型码本和素材绑定继续保留；只有无法读出文件大小的索引记录会提示无法校验。

同目录建库按 IMG 增量更新，复用同模型已有的检索码本。通过规范化 IMG 名称、原始载荷长度和 SHA-256 比较：未变 IMG 保留特征与 ID；新增或变化 IMG 才提取特征；删除 IMG 移除对应索引。NPK 目录条目重排只更新位置，不重算未变 IMG；兼容比较不逐帧解码。

建库页可查看实际排除的 NPK，并搜索、筛选和勾选其他需要整包排除的素材。“仅训练官方 NPK”新库默认勾选，仅纳入文件名为 `sprite.NPK` 或 `sprite_*.NPK` 的包，文件名不分大小写；取消后可纳入其他 NPK。玩家时装和玩家武器排除规则也默认勾选，可分别取消，怪物武器保留。清单数量随开关即时更新；非官方包整包排除时，不再重复累计其中的时装、武器 IMG。混合 NPK 会显示仅排除其中多少 IMG。

清单预览不修改索引，开始建库时应用并保存规则开关和自选排除。同目录沿用已保存的规则，包括显式关闭的“仅训练官方 NPK”；切换开关不会清除手动排除选择。原始文件始终只读。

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

发布内容只保留一个固定的 `release/` 目录，EXE、`data/`、`models/`、`runtime/` 直接放在该目录，不使用版本号或时间戳发布子目录。默认交付含已训练的紧凑索引、视觉模型、ONNX Runtime／DirectML 和必要 MSVC 运行文件。首次部署的索引为未绑定状态，来源列表为空，不自动使用开发机器的素材路径；绑定本地目录后即可检索。每个紧凑索引目录上限为1GB。

重复打包更新同一个 `release/` 和固定名称的 ZIP、校验文件，保留已有 `release/data/` 中的用户索引、素材绑定及其他用户数据。本机首次打包默认从已完成的 `index-fp16` 只读导出快照，保留向量与模型身份；也可用 `-IndexPath <compact.sqlite3>` 指定初始索引。全库实验的实际检索结果与限制见 [IMG 紧凑索引](docs/COMPACT_INDEX.md) 和 [发布验收](docs/RELEASE_VALIDATION.md)。

```text
crates/vision-core/       图片处理、图像推理、SQLite 与检索
crates/dnf-resource/      只读 NPK/IMG 解码及原生 codec
src-tauri/               Tauri 宿主、IPC、任务和浏览器验证服务
src/                     React / TypeScript 界面
release/DNFVision.exe    固定发布入口，直接双击启动
release/data/            用户索引、素材绑定、配置和查询图片
release/models/siglip2/  外置图像模型
release/runtime/         ONNX Runtime 与 DirectML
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
& .\scripts\package.ps1                # 更新固定 release/、ZIP 和 SHA-256
```

原生脚本自动从注册表寻找 Windows SDK 的 `rc.exe`，支持 SDK 安装在其他磁盘。所有脚本把 TEMP/TMP 和构建输出指向 E 盘项目目录。

浏览器验证地址为 `http://127.0.0.1:1420`，后端仅监听 `127.0.0.1:1421`。桌面版使用 IPC，不依赖这个 HTTP 服务。WebView 界面需用 Codex 内置浏览器验证，不使用 Windows 点击自动化。

已完成的检查及限制见 `docs/VALIDATION.md`。第三方许可见资源 crate 的 `vendor`、字体的 `OFL.txt` 与模型来源。

源码不包含游戏资源、预建索引、模型或本机 `.work` 数据。普通源码构建可直接运行上述开发命令；生成带预建索引的完整发布包时，应提供自己的数据路径：

```powershell
& .\scripts\package.ps1 -IndexPath '<compact.sqlite3>' -ModelDir '<FP16模型目录>' -RuntimeDir '<DirectML运行库目录>' -CrtDir '<MSVC x64 Redist目录>'
```

固定 `release/` 根目录含 `tool.json`，入口为 `DNFVision.exe`，可独立启动，也可通过物理世界的工具箱安装。应用源码许可见 [LICENSE](LICENSE)，组件说明见 [THIRD_PARTY.md](THIRD_PARTY.md)。
