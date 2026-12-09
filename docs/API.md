# DNFVision first-version bridge contract

Rust core owns actual storage, model inference, resource decoding and ranking. Both Tauri IPC and a localhost development server invoke the same core. Browser testing uses this real localhost server, not simulated responses. JSON uses camelCase.

## Data

`ModelStatus { ready: boolean, name: string, message: string, path: string | null }`

`Asset { id: string, path: string, source: string, innerPath: string | null, frameIndex: number | null, width: number, height: number, thumbnail: string, tags: string[] }`

`SearchRequest { kind: 'image', imagePath: string, limit: number, colorWeight: number }`

`SearchHit { asset: Asset, score: number, visualScore: number | null, colorScore: number | null, semanticScore: number | null }`

`SearchResponse { hits: SearchHit[], elapsedMs: number, engine: string, message: string }`

`AppSnapshot { assetCount: number, model: ModelStatus, dataDir: string, libraryRoots: string[], indexAvailable: boolean, missingNpks: string[], mismatchedNpks: string[] }`

`ImportProgress { processed: number, total: number, current: string }`

`ImportReport { added: number, skipped: number, failed: number, cancelled: boolean, errors: string[] }`

`JobStatus { running: boolean, progress: ImportProgress, report: ImportReport | null, error: string | null }`

`DefaultExclusionRules { playerAvatar: boolean, playerWeapon: boolean, officialOnly: boolean }`

`NpkExclusionItem.officialNpk: boolean` is classified by the Rust backend from the filename: `sprite.NPK` or `sprite_*.NPK`, case-insensitively. When `officialOnly` is enabled, other packages are wholly excluded with `defaultExcludedImg = imgTotal` and reason `非官方 NPK`; avatar/weapon exclusions are not added again. Disabling it restores the other rules without changing manual selections. New libraries default all three rules to `true`; saved rules, including explicit `false`, are preserved.

## Core interface

`Engine::open(data_dir: &Path) -> anyhow::Result<Engine>`

`Engine::status(&self) -> AppSnapshot`

`Engine::configure_model(&mut self, model_dir: &Path) -> anyhow::Result<ModelStatus>`

`Engine::import_folder(&mut self, path: &Path, cancel: &AtomicBool, progress: impl Fn(ImportProgress)) -> anyhow::Result<ImportReport>`

`Engine::search(&mut self, request: SearchRequest) -> anyhow::Result<SearchResponse>`

`Engine::list_assets(&self, limit: usize) -> anyhow::Result<Vec<Asset>>`

`Engine::remove_library_root(&mut self, path: &Path) -> anyhow::Result<()>` disconnects a reusable compact index source while retaining its trained data for rebinding. Ordinary imported image sources remove their derived entries. Original files remain untouched. The source stays disconnected after reopening the library.

`Engine::bind_library_root(&mut self, path: &Path) -> anyhow::Result<()>` checks saved NPK paths against the selected directory, then binds it to the existing compact index. Missing files produce `missingNpks` warnings; files differing from their saved stamps produce `mismatchedNpks` warnings. Neither warning prevents binding. Missing sources are skipped. A changed NPK is resolved per IMG using the saved inner path, payload length and SHA-256; identical IMG payloads reuse their existing features even if directory entries have moved. Only changed, unreadable or unverifiable IMG entries are omitted before filling candidate limits. No per-frame compatibility scan is performed. Rebinding a compatible directory clears the corresponding warnings. Other binding failures never start an import or modify the saved binding.

Compact training updates an existing library incrementally by normalized IMG inner path, raw payload length and SHA-256. Unchanged IMG records retain their IDs and features; only added or changed IMG entries need feature extraction, and deleted entries are removed. NPK directory reordering updates entry positions without recomputing unchanged IMG features. An existing PQ codebook is reused with the same model. Compatibility comparison reads IMG payloads, without decoding or comparing individual frames.

`CompactIndex::capture_img_identities(cancel, progress)` fills the `img_identity` table from reference NPK files whose stamps still match the indexed version. It reads raw IMG payloads without decoding pixels or running a model, and leaves views, visual records, source stamps and the PQ codebook intact. Existing indexes can be supplemented once with `cargo run --release -p vision-core --example compact_img_identity -- --data-dir <index-directory> --report <report.json>`; changed-package IMG checks are then performed on demand and cached by the current NPK stamp.

Images in `thumbnail` are PNG data URLs. The `id` remains stable across re-imports. NPK hits preserve original archive path, exact IMG entry and frame number. Source files are never changed.

## Frontend API (root provides src/api.ts)

`api.status(): Promise<AppSnapshot>`

`api.importFolder(path: string): Promise<JobStatus>`

`api.startTraining(path: string, excludedNpks?: string[], defaultRules?: DefaultExclusionRules): Promise<JobStatus>` submits `officialOnly` with the other rule switches. Omitting `defaultRules` keeps the library's saved rules; explicit `false` is sent unchanged.

`api.removeSource(path: string): Promise<AppSnapshot>` uses Tauri `remove_source` or `POST /api/sources/remove`. Removal requires an idle import/training job and returns the refreshed library status.

`api.bindSource(path: string): Promise<AppSnapshot>` uses Tauri `bind_source` or `POST /api/sources/bind`, with the same idle gate. An unbound packaged index reports `indexAvailable: true`, `libraryRoots: []` and `assetCount: 0`; its trained model and vectors are retained.

`api.job(): Promise<JobStatus>`

`api.cancelImport(): Promise<void>`

`api.search(request: SearchRequest): Promise<SearchResponse>`

`api.assets(limit?: number): Promise<Asset[]>`

`api.configureModel(path: string): Promise<ModelStatus>`

`api.chooseFolder(): Promise<string | null>` / `api.chooseImage(): Promise<string | null>` (native dialogs in desktop; browser returns null so UI must offer editable path inputs).

`api.copy(text: string): Promise<void>`

`api.uploadImage(file: File): Promise<string>` (browser testing / pasted screenshot; native also through Rust bridge, writes only to app data).

`api.environment: 'desktop' | 'browser'`

## IMG frame browser

`api.imgInfo(asset): Promise<ImgInfo>` uses Tauri `img_info` or `POST /api/img/info` with `{ path, innerPath }`. It opens the original IMG read-only and returns its complete frame table, including frames absent from the search index.

`ImgInfo { path: string, innerPath: string, frameCount: number, frames: ImgFrameInfo[] }`

`ImgFrameInfo { index: number, width: number, height: number, canvasWidth: number, canvasHeight: number, offsetX: number, offsetY: number, linkTo: number | null, error: string | null }`

`api.imgFrame(asset, frameIndex, thumbnail = false): Promise<ImgFrame>` uses Tauri `img_frame` or `POST /api/img/frame` with `{ path, innerPath, frameIndex, thumbnail }`. Full previews preserve original pixels; thumbnail previews have a maximum side of 96 pixels. Frames are numbered from zero. Link frames retain the requested frame number, and transparent frames remain navigable.

`ImgFrame { frameIndex: number, image: string, width: number, height: number, empty: boolean }`

`image` is a PNG data URL. Decode failures return the normal bridge error and do not prevent navigating to another frame. The UI keeps the currently viewed frame separate from the original search hit; copying the complete source uses the current frame, while similarity scores remain attached to the original hit.

Types are exported from src/api.ts. The current version accepts image queries only; text queries are no longer supported. Frontend must show genuine empty/model-not-installed/error/import-progress states. It must offer image path/upload/paste, real results, selectable detail showing NPK/IMG/frame, copy source, library path with import/cancel, model directory configure and model state. Do not show invented library counts or pre-filled fake results.
