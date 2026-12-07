# IMG 紧凑索引 v3

本次素材根目录为 `E:\WeGameApps\地下城与勇士：创新世纪\ImagePacks2`，原始 NPK/IMG 始终只读。FP16／DirectML 索引 `.work/compact-img-index-20261201/index-fp16` 已完成建库与最终验证，待处理 IMG 为0；不支持及损坏资源保留明确错误。INT8／CPU 旧库 `.work/compact-img-index-20261201/index` 继续暂停，正常用户 `data/` 和旧逐帧测试库保持独立。当前策略为 `img-pq64-fullvisual-v3-no-avatar-weapon`，排除范围版本为 `no-avatar-weapon-v3`。

2026-12-02 按用户要求移除文字搜索；当前查询仅使用图像编码器，不加载文字模型或分词器。现有图像特征、PQ 码本与来源定位继续复用，无需重新建库。下文的双塔性能与文字评测属于此前全量验收的历史记录。

## 启动

解压 `release/DNFVision-0.1.0-win-x64.zip` 后直接双击 `DNFVision.exe`；根目录 `start.cmd` 和 `start-compact.cmd` 也指向该便携版。包内包含桌面程序、视觉模型、DirectML／ONNX Runtime、必要 MSVC 运行文件，以及从完成的 `index-fp16` 只读快照导出的完整索引。相对配置由 `portable.json` 提供，不依赖启动脚本。快照使用 SQLite `VACUUM INTO` 收紧空闲页，不重建向量、不改变模型版本。TEMP/TMP 位于便携目录内；正常用户旧 `data/` 保留。

在检索工作台可选择图片或按 `Ctrl+V` 直接粘贴图片，再执行检索。浏览器验证使用真实 Rust 后端 `target/release/vision-dev-server.exe`，WebView 交互由 Codex 内置浏览器验证；没有进行原生窗口点击自动化测试。

## 已验证的 FP16／DirectML 路径

2026-12-02，RTX 4070 Ti SUPER 16GB 上已通过实际推理与 GPU 节点放置检查。当前仅运行图像编码器；启动配置如下，后端及精度由进程启动环境显式指定：

| 配置 | 本轮 GPU 任务值 |
| --- | --- |
| `DNFVISION_EXECUTION_PROVIDER` | `directml`；默认值为 `cpu` |
| `DNFVISION_MODEL_VARIANT` | `fp16`；默认值为 `int8` |
| `DNFVISION_MODEL_DIR` | `E:\DNFAutoPlay\DNFVision\release\DNFVision-0.1.0-win-x64\models\siglip2` |
| `ORT_DYLIB_PATH` | `E:\DNFAutoPlay\DNFVision\release\DNFVision-0.1.0-win-x64\runtime\onnxruntime.dll` |
| `DNF_VISION_DATA_DIR` | `E:\DNFAutoPlay\DNFVision\release\DNFVision-0.1.0-win-x64\data` |

当前 FP16 图像编码器为 `vision_model_fp16.onnx`，与原 INT8 模型来自同一固定导出 revision `ba1f3b0843f24bc5417d38e19c37b287d719b2f4`；`text_model_fp16.onnx` 和 `tokenizer.json` 不再是运行依赖。运行库为官方 ONNX Runtime DirectML 1.22.0／DirectML 1.15.4，独立存放，原 CPU 模型和运行库保留。DirectML 会话使用 sequential、关闭 memory pattern，执行提供程序注册失败会报错。

新图像模型身份绑定视觉权重、前处理、provider 和 variant。已验证的固定视觉权重与执行配置通过严格兼容映射保留既有索引身份，不再读取文字塔或分词器计算身份；未知视觉权重与不同执行配置不接受该旧身份。本轮 FP16／DirectML 索引继续使用的兼容指纹为：

```text
siglip2:869b2fb4fc0788fa27e50fe840d37f5042d55d347ce0beff67bcf77ea440ec74
```

GPU 新库从旧库的只读快照独立克隆，保留来源目录、IMG ID／entry 定位、视觉指纹、已完成视觉扫描状态及解码错误；清除旧模型的 PQ、语义视图和模型元数据，然后用 FP16／DirectML 重新训练 PQ64、回填语义代表。已完成的视觉扫描直接复用，尚未完成的扫描继续推进；语义回填不会因 `visual_done=1` 而被跳过。旧 CPU 库、旧 PQ 和原有进度独立保留，新库只接受新模型指纹对应的特征。

正式建库最终使用 **8 路 GPU worker**，全部正常退出，保留范围已处理完成；此前由4路安全提交检查点后改为8个分片续建。并行数属于任务启动参数，不是固定实现上限；日志与并行配置位于 `.work/compact-img-index-20261201/gpu-build`。CPU 旧库的任务根目录 `STOP` 仍保留，CPU worker 未恢复。阶段吞吐与显存实测见最终报告。

独立关闭 profiling 的单图基准使用同一真实78×144素材，20次预热后计时20次：生产前处理＋FP16 GPU 推理平均8.7546ms，约114帧/秒；此前 INT8 CPU 四线程为32.9577ms，约3.76倍差异。这是单图流水线基准，不包含全库资源解码、PQ编码和写库，不代表8路建库吞吐或识别率。实际双塔 smoke 已得到768维有限、归一化向量，完整库图文查询已另行冻结样本评测。推理证据见 `gpu-pilot/fp16-first.json`、独立 provider profile 和 `gpu-pilot/dual-first.json`。

## 数据与排除范围

排除范围为玩家时装及玩家武器装备/图标。怪物及其武器资源保留；v3 规则限定玩家资源路径。

- 标准角色时装图层包整包排除，涵盖男女职业、皮肤、特殊时装和补丁前缀。其他包按 IMG 路径排除 `equipment/avatar`、`atequipment/avatar`、`atequipment/paramedic/avatar` 下的明确时装层。
- 玩家角色 `equipment` 或 `atequipment` 路径下的 `weapon`、`weaponavatar` 装备图层排除，包括中间存在职业或其他子目录的情况。`sprite/character/common/` 下明确的玩家 `weaponavatar` 子树同样排除。
- 排除玩家武器图标：`sprite/item/weapon/`、`sprite/item/weapon.img`，以及 `sprite/item/new_equipment/` 下名称为 `weapon` 或以 `_weapon` 结尾的目录。其他物品图标、时装合成界面、技能特效和怪物武器保留；文件名含 `weapon` 不会单独触发排除。
- 混合包只移除符合规则的 IMG；全部 IMG 均被排除时记录为排除包。每个保留 IMG 一条目录记录，保存 NPK、原始 entry 序号、版本、原始帧数和状态，完整 IMG 路径按需从 NPK 目录恢复。

紧凑模式素材数量的单位为 IMG；原始帧数、语义代表视图数和视觉指纹数分别统计。建库记录 NPK 的文件字节大小与完整文件 SHA-256 摘要；v1.0.2 的绑定和启动来源检查只读取文件元数据、比较已有大小字段，不计算整包摘要，也不使用修改时间或创建时间。同大小的内容差异不在绑定阶段判断。检索仍按已保存的 IMG 名称、载荷大小和 SHA-256 核验，只复用兼容 IMG 的候选。

旧索引的 `大小:修改时间` 和新索引的 `大小:sha256:摘要` 均直接使用已有大小字段，无需迁移摘要、重新清点或重新训练；缺少整包摘要本身不再产生提示。绑定只更新素材路径和大小检查结果，保留原始索引记录、识别特征与模型码本。只有大小字段无效的记录仍提示无法校验。

训练与建库页可手动读取实际 NPK 清单，显示默认整包排除、部分 IMG 排除及原因。支持搜索、状态筛选、每页100项分页和勾选额外整包排除。玩家时装、玩家武器规则默认勾选，可分别取消，计数即时更新；规则和自选按素材根目录保存，开始建库时应用，未修改时沿用已保存设置。清空自选只清除额外排除，不改变规则开关。

预览只读 NPK 头和目录，不解码图片、不切换当前索引。新增排除在同一事务中移除已有 IMG 特征并保存选择；撤销排除只重新清点相关来源，其余特征继续复用。2026-12-02实测当前源16,531包，默认整包排除346包、202,176个 IMG，部分排除0包，读取失败0包。证据见 [本轮报告](../.work/npk-exclusions-20261202/REPORT.md)。

## 完整视觉指纹与语义代表

完整视觉扫描遍历每个可解析 IMG 的全部帧，将 LINK 解析到物理目标，在该扫描中每个独立物理帧最多解码一次。透明帧跳过，相同可见像素在该 IMG 内去重，保留可追溯的物理帧号。无法解析 IMG、LINK 或解码帧的错误分别记录，不用替代像素计为成功。

| 记录 | 内容 | 每条占用 |
| --- | --- | --- |
| 完整视觉记录 | 帧号4、dHash8、颜色/比例4、精确摘要16 | 32字节 |
| 语义代表视图 | 帧号4、dHash8、颜色/比例4、PQ64码64 | 80字节 |

视觉摘要取 alpha 大于0的可见包围盒，按宽高及 RGBA 计算 SHA-256 的前16字节；alpha 为0的 RGB 统一为0。dHash 为9×8缩略比较，颜色字段还保存宽高比。额外透明边框、隐藏 RGB 不改变精确摘要；低透明度像素仍参与精确比较。

语义部分使用实际 SigLIP 2 图像编码器，每 IMG 从最多64个分散、去除 LINK 重复的候选帧中选择差异较大的代表，按帧数最多1/2/4/8个。完整视觉扫描发现可见帧而采样未取得代表时，用已扫描的可见帧补充候选；模型前处理仍使用其固定版本规则。语义向量使用同一模型指纹，分布抽样训练 PQ64。全物理帧视觉索引与代表视图语义特征分别完成和计数。

不保存全部帧的浮点特征、源帧像素或缩略图。逐 IMG 处理与释放解码数据，图集缓存仅保留一张，最多64MiB。

## 查询与结果含义

查询完整扫描压缩记录，使用有界 top-K 堆，IVF 分桶未启用。PQ 召回用查表内积除以重构向量范数，得到归一化评分，避免直接使用未归一化的 PQ 内积排序。候选最终从原资源解码，并用完整 SigLIP 向量精排。

图片查询同时使用完整视觉记录与代表视图。精确摘要命中的候选会重新读取原始帧、逐像素验证可见区域，返回明确标示的“像素精确反查”；这类结果没有语义分数，相同内容的多个来源可同时命中。其余候选结合语义与视觉指纹排序，前列 IMG 可按需展开帧，展开检查12秒预算，完整查询耗时另测。

语义精排只在符合原模型前景规则的帧之间择优，低 alpha 帧不会覆盖有效代表；候选未找到语义有效帧时跳过并在响应中计数。真实模型异常仍返回，低 alpha 原图仍可走精确像素匹配。模型前处理、模型指纹和索引数据未因该修复改变。

当前版本已移除文字查询。像素一致、视觉相似、模型语义相似分别解释；相似度不能当作识别置信度或 DNF 身份结论。未选代表帧的图片反查需独立评测。

## 资源解码

支持 IMG V1/V2/V4/V5/V6、调色板、LINK、zlib/Oodle，以及图集中的 BC7/BC7Prep 和 DDS DXT1/3/5（BC1/2/3）。DXT 解码校验 IMG 格式与 DDS FourCC 一致，支持非4倍数边缘尺寸；损坏载荷、非零图集旋转和未知格式仍明确报错。

解码器版本独立记录。升级 DXT 支持时只将此前明确的 DXT 图集格式失败项标记为待重试，保留已有有效语义视图，不重建全部向量。

## 硬容量与恢复

整个索引目录上限为十进制1GB，包含 SQLite、WAL/SHM、码本和上传查询缓存；原始资源、外置模型、任务日志与构建产物存放在索引目录外。SQLite 主文件限制在850MB以内，建库定期检查保留32MB，并在单写事务提交前为本次特征、数据库页和 WAL 增长预留预算。预算不足时明确停止写入。

紧凑模式先在内存编码上传 PNG，查询缓存最多64MB，写入后整个数据目录须不超过968MB。仅回收 `queries` 下旧的 `query-*.png`，其他文件保留；仍无足够空间则拒绝本次上传。普通模式保持原有缓存行为。

每个 IMG 的特征和完成状态在同一事务中发布。停止后保留已完成 IMG，未完成项续建；数据库错误向上传播。排除范围升级时，同 stamp 来源只重读 NPK 目录、删除新排除项，保留其他 IMG 的 ID 与已完成视图。范围完成标记及已删除来源清理仅在未取消的完整清点结束后提交。

Rust 批处理入口 `cargo run --release -p vision-core --example compact_index --`，参数：

```text
--data <索引目录> --source <NPK根目录> --output <日志报告目录>
--phase catalog|train|build|audit
--samples 4096
--workers <并行数> --worker <0至并行数减1>
--limit <试运行IMG数> --stop-after-seconds <可选停止时限>
```

先 catalog，再 train，然后以不同 worker 编号启动 build；相同分片不要重复启动。`--output` 下的 `STOP` 文件用于停止批处理，恢复时移除本任务的 STOP 标记并使用同一索引目录续建。所有任务进程的 TEMP/TMP 显式指向 E 盘任务目录。

## 验证记录（VALIDATION）

2026-12-02，Windows x64。最终回归包含 FP16／DirectML、独立语义克隆、候选 alpha 筛选和剪贴板图片读取。

- `cargo test --locked --workspace`：97项通过，5项需外部资源或模型的集成默认略过。
- `npm test`：14项通过；`npm run build`：TypeScript 检查及前端生产构建通过。
- 三个 crate 的 `cargo clippy --no-deps -p vision-core -p dnf-resource -p dnf-vision-app --lib --tests -- -D warnings` 通过。
- 最终生产原生 EXE 于2026-12-02 02:07（Asia/Shanghai）生成，确认嵌入当前 `index-Uj9jgrCA.js` 并启用 `custom-protocol`；已修复 `dist` 变化未触发原生重建的问题。构建使用 E 盘 Windows SDK 的 `rc.exe` 和任务 TEMP/TMP。

非武器真实 DXT 样本的独立 RGBA 对照已另行通过，最大单通道差1。双塔 GPU smoke、独立 profile 和整库核验为另外显式执行的验证，不计入默认略过的集成数量。内置浏览器已连接真实 Rust 后端验证完整库查询、真实 PNG 的 `Ctrl+V` 预览／上传／检索和普通文字粘贴；原生打包验证包括嵌入资源与生产配置，没有宣称原生窗口点击测试。详细证据见最终报告。

## 最终验收与评测

全量清点16,531个 NPK，按当前范围保留168,130个 IMG：167,157个可语义检索、59个整 IMG 失败、914个透明或空，待处理为0。只读 `compact_verify` 的来源、定位、记录长度、帧界、模型/PQ元数据及 SQLite 检查均通过，结构问题为0；已记录的局部帧错误没有伪装为成功。

完整性核验时索引目录为177,664,160字节；报告生成时包含查询缓存约181.6MB（181,631,075字节），低于十进制1GB上限。交互上传后该目录大小会随缓存变化，模型和运行库仍位于索引目录外。

冻结图像评测中，原图82/82首位像素等价，指定 NPK/IMG 的 Top5 为82/82；这是读取原资源验证的像素反查结果，不是 AI 语义准确率。合成0.5倍缩放指定 IMG Top20为40/48，合成裁剪为41/46；合成变换不等于真实游戏截图。冻结中英文文字查询的指定 IMG Top20仅5/12，文字精确身份与复合布局检索仍较弱。修复候选 alpha 问题后，同一176条图像查询报错为0，未换样本提高结果。

完整覆盖、错误清单、查询出处、耗时和证据见任务目录的 [最终报告](../.work/compact-img-index-20261201/REPORT.md) 与 [机器可读结果](../.work/compact-img-index-20261201/report.json)。
