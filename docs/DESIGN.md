# DNFVision interface

## Direction

- Skill: design-taste-frontend, app-screen workflow.
- Dealt: true-black-flat, seed 1436538047, 2026-12-01.
- Choice: media work is read for long sessions, and the pixels being inspected should carry the color.
- Shell adjustment: the dealt no-sidebar layout is replaced by compact navigation and a stable right resource inspector because the task explicitly needs a three-pane material workbench. The lightness-only surfaces and inverted primary action are retained.
- Face: a muted equipment-gold hue (#e1b567) appears only on match scores and running/ready status. Source pixels carry their actual colors.
- Signature: the NPK → IMG → frame provenance chain and transparency checkerboard belong to this tool, with no invented gallery content.
- Type: locally bundled Inter variable font, weights 400/500/600, with Microsoft YaHei/PingFang SC fallback for Chinese. Main sizes 11/12/14/16/20. Font source: Google Fonts `ofl/inter/Inter[opsz,wght].ttf`; bundled license `public/fonts/OFL.txt` (SIL Open Font License 1.1).
- All zero counts and empty/model-not-ready states come from the backend. No sample results or fabricated model recognition.

## Screen questions

- Search: which library frames match this picture or description, and where are they?
- Library: which folders have been indexed, and what is the import doing?
- Engine: is semantic inference ready, and how do I load its files?

## Interaction verification contract

Use the Codex built-in browser against the real Rust development server and Vite frontend. Do not use Computer Use.

1. Empty library shows zero assets, add-source action, unloaded model state, and empty provenance inspector.
2. Invalid source folder produces an inline error. Valid import returns a real running job, progress, completion summary and actual thumbnails; cancellation sends a stop request and keeps progress until acknowledged.
3. Image upload / image paste stores through `api.uploadImage`, shows that selected image, and performs a real image search. Full local path entry remains available in browser mode.
4. Without a loaded semantic model, text search is unavailable and links to model configuration; no filename fallback is presented as AI.
5. Model configuration reports backend errors/readiness. Reimport guidance remains visible after model changes.
6. Text query uses its current text and does not retain a stale image path. Query mode changes invalidate pending result application.
7. Selecting a result shows exact original file, inner IMG path and frame (including frame zero); copy source preserves these values.
8. Browser widths 1440, 1100, 768 and 390 have no document horizontal overflow. Navigation folds below 1050; below 760, the selected material becomes a full-width detail pane with a close action.
9. Keyboard Tab focus remains visible; Ctrl+V images work; Ctrl+Enter submits text; errors have role=alert, progress announces politely, tabs expose selection.

## Test-first validation

`npm test -- src/components/search-request.test.ts`

Four tests first failed against the unimplemented request builder and then passed. They cover the requirement for a genuinely ready model for text search, no stale cross-mode data, image path validation, empty queries, finite weights and result limits.

Static skill lint: 0 FAIL, 0 WARN for App.tsx and styles.css. The rendered inspect script is not used because the user requires Codex built-in browser validation. Browser screenshots and visual critique will be recorded by the parent after integration. No browser validation is claimed here.
