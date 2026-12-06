# DNFVision

- Rust backend and Tauri 2 / WebView2 frontend. No Python runtime, scripts, or services.
- Treat all source NPK/IMG/PVF resources as read-only.
- Keep task temporary files, model downloads, caches, build output and screenshots under this project on E:; set TEMP/TMP explicitly for tools.
- Validate WebView UI and interactions with the Codex built-in browser. Do not use native Computer Use to test the UI.
- First version prioritizes image/screenshot -> NPK/IMG/frame lookup and natural-language material search.
- Report actual engine readiness. Do not present filename search, heuristic labels or sample data as AI recognition.

## 本地发布目录与启动方式

- 只保留项目根目录下一个固定的 `release/` 发布目录，入口固定为 `release/DNFVision.exe`，配套的 `data/`、`models/`、`runtime/` 也直接放在该目录。
- 不创建版本号、时间戳、随机后缀或“(2)”“(3)”等中间发布子目录；重复打包更新同一个固定目录，ZIP 和校验文件使用固定文件名。
- 用户直接双击 EXE 启动，不使用或推荐 CMD 启动脚本作为交付入口。
- 构建、打包暂存和验证副本放在 `.work/<本次任务>/`，不放入 `release/`；验证完成后清理本次发布暂存。
- 更新发布文件时保留已有用户索引、素材绑定和其他用户数据。目标 EXE 正在运行时报告占用，不关闭用户程序，也不另建发布目录绕过占用。
