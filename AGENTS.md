# DNFVision

- Rust backend and Tauri 2 / WebView2 frontend. No Python runtime, scripts, or services.
- Treat all source NPK/IMG/PVF resources as read-only.
- Keep task temporary files, model downloads, caches, build output and screenshots under this project on E:; set TEMP/TMP explicitly for tools.
- Validate WebView UI and interactions with the Codex built-in browser. Do not use native Computer Use to test the UI.
- First version prioritizes image/screenshot -> NPK/IMG/frame lookup and natural-language material search.
- Report actual engine readiness. Do not present filename search, heuristic labels or sample data as AI recognition.
