# vision-core

本地 Rust 识别与检索核心，不启动 Python、外部 AI 服务或其他解释器。

- `Engine::open` 建立 SQLite 数据库，恢复已配置的模型目录。
- `configure_model` 仅加载固定导出版本的 SigLIP 2 图像编码器；支持 INT8／CPU 与 FP16／DirectML，不加载文字模型或分词器。
- 图像与 NPK 帧使用完全相同的透明边界裁剪、居中补灰背景、双线性缩放和归一化。
- 模型输出取明确命名的 `image_embeds` 或 `pooler_output`，不会将局部 patch tokens 当整体特征。
- 图像模型权重、前处理与执行配置构成特征版本，已验证权重保留既有图像索引身份兼容。查询只使用兼容版本，版本不匹配的记录不会混入语义排序。
- 当前仅接受图片查询。未安装模型时允许明确标示的轮廓与颜色比较，不会用文件名匹配冒充语义识别。

导入只访问用户指定的目录，不跟随符号链接，不改写源图片或 NPK。每个源文件的替换、帧元数据、特征和完成标记在同一个 SQLite 事务中提交。取消会回滚正在处理的源文件，之前完成的文件仍保留；再次导入会跳过已完成且未变的文件。仅在目录完整扫描、没有扫描错误且未取消时，清理当前目录内已消失源文件的索引，其他素材目录不受影响。全透明图片显式计入跳过。NPK 中不支持或失败的 IMG/帧会写入导入报告，该包不会被标为全部完成。

当前检索为 SQLite 存储特征后的精确余弦扫描，读取候选特征后只批量获取 Top K 的缩略图与来源信息。它是可验证的首版实现，尚未引入面向百万帧的 ANN 索引、目标检测、截图分层还原或动作分类。相似度分数不是分类置信度。

```powershell
./scripts/setup-models.ps1
cargo test -p vision-core --lib
cargo test -p vision-core --test semantic_model -- --ignored --nocapture
```

显式运行真实 NPK 测试时，设置 `DNFVISION_TEST_NPK` 指向一个较小的自有 NPK。测试会复制到任务临时目录后索引，并验证原文件未变。所有测试的 `TEMP/TMP` 应设置到项目 `.work/tmp`。

模型来源：Google SigLIP 2，ONNX 导出来自 `onnx-community/siglip2-base-patch16-224-ONNX`，固定 revision 见安装脚本。模型与 ONNX Runtime 为按需下载的独立资源，许可证随各自上游发行。

`examples/gpu_probe.rs` 是本地历史诊断入口，包含固定的 E 盘项目路径，并依赖未随源码提供的 `.work/compact-img-index-20261201` 模型、运行库和导出图片；它不参与应用启动，也不是 clone 后可直接运行的通用基准。可配置的推理基准见 `examples/inference_bench.rs`。
