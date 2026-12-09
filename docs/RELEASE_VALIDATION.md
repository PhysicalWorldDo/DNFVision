# v1.0.3 发布验收

版本：1.0.3，Windows x64，2026-12-09。发布说明见 [v1.0.3](RELEASE_NOTES_v1.0.3.md)。

- Cargo workspace、npm、Tauri、工具描述和界面版本统一为 1.0.3。
- 右侧 IMG 浏览器打开原始 IMG 并定位命中帧，提供前后帧、帧号输入、虚拟缩略图条、回到命中帧、原始像素预览、1:1 与展开浏览。当前帧来源与原命中相似度分开，透明帧、链接帧和错误帧保留原始编号。
- 三个项目 crate 的单元、集成及 HTTP 契约测试共 187 项通过，7 项既有外部资源或模型测试按标记忽略；前端 46 项、TypeScript 和生产前端构建通过。新增后端测试断言源 NPK 字节不变。
- Codex 内置浏览器连接真实 Rust 后端，在隔离合成素材上验证定位、邻帧、直接跳转、首尾边界、透明/链接/错误帧、来源复制、回到命中帧、展开/关闭和快速切换结果。连续方向键焦点丢失已复现并修复，16 次 Right 可连续前进 16 帧。2048×1536 画布适应窗口与 1:1、960×680 和 390×844 布局检查通过；1.0.3 生产前端版本、帧 3 命中/帧 4 来源复制及展开浏览已另行确认，控制台无错误。
- 原生 production/custom-protocol 构建通过，EXE 文件版本和产品版本均为 1.0.3，并确认嵌入本轮前端资源。
- 正式 ZIP 解压副本自检通过：未绑定来源、预建索引可用，FP16 / DirectML 模型实际就绪。固定 `release/data/` 中两个用户数据库的大小与修改时间保持不变，索引和素材绑定保留；本次打包暂存与解压验证副本已清理。
- ZIP 为 313,394,350 字节，SHA-256：`211f9896c1b605d497811693ba59e21bb3e352aee4533ba0102b7d45caea35df`；EXE SHA-256：`40b2fa1584799dd735b84100c2a2125eca947ce3cacfb1fe82b386be9397e97e`。

发布入口：[GitHub v1.0.3](https://github.com/PhysicalWorldDo/DNFVision/releases/tag/v1.0.3)、[CNB v1.0.3](https://cnb.cool/PhysicalWorldDo/DNFVision/-/releases/tag/v1.0.3)。

## v1.0.2 历史验收

版本：1.0.2，Windows x64，2026-12-07。发布说明见 [v1.0.2](RELEASE_NOTES_v1.0.2.md)。

- Cargo workspace、npm、Tauri、工具描述和界面版本统一为 1.0.2。
- 绑定和启动来源检查只比较 NPK 文件大小，不读取整包内容计算 SHA-256，不使用文件时间。旧 `size:mtime` 与新 `size:sha256` 记录直接读取已有大小字段，索引无需迁移或重训。
- 同大小内容差异不在绑定阶段判断；实际 IMG 检索仍保留名称、载荷大小和 SHA-256 校验。
- 已有用户索引、识别特征、模型码本和素材绑定继续保留。原始 NPK/IMG/PVF 只读。

- 三个项目 crate 的单元、集成及 HTTP 契约测试共 185 项通过，7 项外部资源或模型测试按既有标记忽略；前端 38 项、TypeScript 和生产前端构建通过。Windows 数据锁回归先确认 NPK 内容不可读，再验证绑定仍能靠元数据成功。
- 完整真实索引副本验证：16,532 个旧时间记录端到端绑定耗时 5,087ms，16,448 个内容摘要记录为 4,906ms，均包含同步刷新 200 个预览；这是本机 Rust 验证服务测量，非所有机器的耗时保证。两种索引的 sources、imgs、img_identity、模型/PQ 元数据逐字段比较均无变化，无缺失、大小不匹配或无法核验提示。
- Codex 内置浏览器连接真实 Rust 后端，确认生产前端 v1.0.2、完整旧库直接绑定、166,420 个可检索 IMG、素材来源保留且无摘要迁移提示；控制台无错误。未使用 Windows 界面点击自动化。
- 原生 EXE 版本为 1.0.2；正式 ZIP 解压副本自检通过，首次来源为空、索引可用、FP16 / DirectML 图像模型实际加载成功。本机固定 release/data 更新前后逐文件 SHA-256 相同，打包暂存与解压验证副本已清理。
- ZIP 为 313,923,847 字节，SHA-256：`3dc79525badab2c5e52faeca2a58a1935320e63103fb86a51c5b45cd8b8c1fe3`；EXE SHA-256：`0fb78f8301ceff8b435d9f2b8ca8b1fc5d8f506dd4bdfeaad63935cad754a9b9`。

发布入口：[GitHub v1.0.2](https://github.com/PhysicalWorldDo/DNFVision/releases/tag/v1.0.2)、[CNB Releases](https://cnb.cool/PhysicalWorldDo/DNFVision/-/releases)。

## v1.0.1 历史验收

版本：1.0.1，Windows x64，2026-12-07。发布说明见 [v1.0.1](RELEASE_NOTES_v1.0.1.md)。

- Cargo workspace、npm、Tauri、工具描述和界面版本统一为 1.0.1。
- `cargo test --locked -p vision-core -p dnf-resource -p dnf-vision-app --features dnf-vision-app/dev-server`：项目单元、集成与 HTTP 契约共 180 项通过，7 项外部资源或模型测试按既有标记忽略。发行基准工具另有 4 项回归通过，`compact_verify` 和 `compact_eval` 示例测试共 5 项通过。前端 38 项测试、TypeScript 与生产前端构建通过。
- Codex 内置浏览器连接真实 Rust 后端，在隔离合成素材中验证：仅改变 NPK 修改时间绑定无版本警告；同大小内容变化显示不匹配并保留未变化的 IMG；旧索引缺摘要时独立提示，并可展开文件清单。该验证不代表新的模型识别率评测。
- 旧 `size:mtime` 身份不会从用户首次绑定的文件无条件学习为原始基准。旧时间警告在重启后重分类为缺少校验信息，重新清点补齐大小与完整 SHA-256，兼容 IMG 的已有特征保持不变。
- 在独立未绑定发行快照中，以原建库参考目录核验 16,448 个 NPK（44,383,490,216 字节），每包完整 SHA-256 前后两次一致，166,420 条 IMG 身份全部匹配。原始资源只读；快照的 `imgs`、`img_identity`、模型身份和 PQ 元数据与原索引逐字段一致，全部来源已保存内容摘要。
- 1.0.1 原生 release 构建通过，EXE 文件版本与产品版本均为 1.0.1。生产前端已在 Codex 内置浏览器连接真实 Rust 后端确认 v1.0.1 与旧索引提示、文件清单展开正常，控制台无错误。打包布局回归通过，支持任务目录中的构建产物，并保持固定入口、用户数据保留及 EXE 占用拒绝覆盖行为。
- 全工作区测试仍受 vendored `oozextract` 缺少 `test_log` 阻挡；严格 Clippy 仍有已有的参数数量、类型复杂度等告警，本次未夹带相关重构。

- 正式 ZIP 解压副本自检通过：版本 1.0.1、来源为空、素材数为 0、预建索引可用，实际 FP16 / DirectML 图像模型加载成功。固定 `release/data/` 更新前后逐文件 SHA-256 完全一致；本次打包暂存和解压验证副本已清理。
- 正式 `DNFVision-win-x64.zip` 为 313,925,336 字节，SHA-256：`5dbc115b381d7171a9e70acde15ecbcc30afa7ff7e9ceb9ede4d519279e3fd1c`。EXE SHA-256：`54375a579dd3555cf5d9bd9b864bc19d3fff03827949c69ef455aea9b6b317b2`。

发布入口：[GitHub v1.0.1](https://github.com/PhysicalWorldDo/DNFVision/releases/tag/v1.0.1)、[CNB Releases](https://cnb.cool/PhysicalWorldDo/DNFVision/-/releases)。

## v1.0.0 历史验收

版本：1.0.0，Windows x64，2026-12-06。

- 发布说明见 [v1.0.0](RELEASE_NOTES_v1.0.0.md)。Cargo workspace、npm、Tauri、工具描述和界面版本统一为 1.0.0。
- `cargo test --locked --offline --workspace --features dnf-vision-app/dev-server`：170 项通过，7 项依赖外部资源或模型的集成按既有标记忽略。前端 36 项测试、TypeScript 和生产前端构建通过。排除规则集成测试运行时自行生成合成 NPK，不依赖未提交的本机任务目录。
- v1.0.0 界面已用 Codex 内置浏览器连接真实 Rust 后端检查：页脚版本正确、空目录来源列表为空、FP16 / DirectML 模型就绪、官方 NPK 开关默认勾选，未出现界面警告或控制台错误。
- 预建索引保留 16,448 个官方 NPK 来源、167,129 条 IMG 记录，其中 166,420 个可检索 IMG；可检索项的 IMG 名称、载荷长度和 SHA-256 身份记录已补齐。游戏资源不随包提供，查询仍需绑定自己的素材目录。
- 首次启动来源为空；绑定和移除来源均保留已有识别索引。缺失或版本不匹配的 NPK 仅提示，兼容 IMG 继续检索，不逐帧做兼容扫描。
- 真实模型与内置浏览器验证：同一个重排的 NPK 中保留 2 个 IMG、变化 1 个、新增 1 个、删除 1 个；保留项的 ID、特征和指纹逐字节不变，仅新增与变化项需要提取特征，同模型检索码本保持不变。重复无变化更新不提取新特征。
- 官方包规则按文件名匹配 `sprite.NPK`、`sprite_*.NPK`，忽略大小写。真实隔离训练验证官方模式 8 → 关闭后 12 → 重开后 8 个 IMG；原官方 IMG 的 ID、特征和码本保持不变，保存的 false 开关可重载。
- 发布入口固定为 `release/DNFVision.exe`，ZIP 和校验文件名固定。重复打包跳过现有 `data/`，保留用户索引、绑定、WAL 与查询缓存；新 ZIP 从未绑定快照制作，不包含开发机器的用户设置。
- 1.0.0 原生 release 构建通过，EXE 文件版本与包内工具版本一致。正式 ZIP 解压副本自检通过：来源为空、素材数为 0、预建索引可用；固定交付目录更新前后的用户数据逐文件 SHA-256 一致。
- WebView 交互由 Codex 内置浏览器验证，未使用 Windows 点击自动化；打包和 EXE 后端初始化另用命令行检查。索引的兼容与增量更新不会修改原始 NPK/IMG/PVF。

正式附件位于 [GitHub v1.0.0](https://github.com/PhysicalWorldDo/DNFVision/releases/tag/v1.0.0)，国内同版本镜像见 [CNB Releases](https://cnb.cool/PhysicalWorldDo/DNFVision/-/releases)。源码不包含本机索引、模型、原游戏资源、日志或凭据。

## v0.1.0 历史验收

版本：0.1.0，Windows x64，2026-12-02。

以下数量和查询结果对应当时的历史索引，不代表 v1.0.0 当前预建范围。

- Rust三个crate127项测试通过，7项外部资源／模型集成按既有标记默认忽略；HTTP契约另2项通过。
- 前端26项测试通过，TypeScript、生产前端构建、Clippy和原生release构建通过。
- Codex内置浏览器连接真实Rust后端验证查询、图片粘贴、训练／建库及排除规则，没有使用原生点击自动化。
- 玩家时装／玩家武器规则默认勾选、可分别取消；真实GPU隔离续建258→263（两项关闭）→261（仅武器开启），失败均0，原256条未受影响IMG的ID与特征完全一致。自选NPK排除及保存的false开关重载正常。
- 随包FP16／DirectML索引对指定素材库16,531个NPK完成范围内处理，保留168,130条IMG目录记录，其中167,164个可图像检索。默认规则命中346个整包／202,176个IMG。
- 全库完整性核验待处理0、结构问题0；已记录59个整IMG失败和914个透明／空资源，没有将不支持项伪报成功。
- 冻结原图82／82首位像素等价，指定IMG Top5为82／82；合成缩放和裁剪的指定IMG Top20分别40／48、41／46。该结果不等于实机截图语义识别率。当前版本仅图片检索，文字搜索已移除。
- 正式EXE无关cwd、无DNF／ORT环境覆盖、仅Windows PATH自检退出0；包内图像模型就绪、167,164个可检索IMG，4个CRT齐全。

预建索引仍需访问原NPK文件，并与素材目录及版本相符；源文件不随发布包提供。自己的素材根目录可在“训练与建库”独立建库，索引目录限制为1GB。模型与运行库在索引目录外。

源码和验证代码在本仓库；本机测试数据库、游戏资源、模型、日志和截图不提交Git。正式安装包及校验值位于 [GitHub Release](https://github.com/PhysicalWorldDo/DNFVision/releases/tag/v0.1.0)，国内镜像见 [CNB Releases](https://cnb.cool/PhysicalWorldDo/DNFVision/-/releases)。
