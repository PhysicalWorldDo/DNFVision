# DNFVision first-version bridge contract

Rust core owns actual storage, model inference, resource decoding and ranking. Both Tauri IPC and a localhost development server invoke the same core. Browser testing uses this real localhost server, not simulated responses. JSON uses camelCase.

## Data

`ModelStatus { ready: boolean, name: string, message: string, path: string | null }`

`Asset { id: string, path: string, source: string, innerPath: string | null, frameIndex: number | null, width: number, height: number, thumbnail: string, tags: string[] }`

`SearchRequest { kind: 'image', imagePath: string, limit: number, colorWeight: number }`

`SearchHit { asset: Asset, score: number, visualScore: number | null, colorScore: number | null, semanticScore: number | null }`

`SearchResponse { hits: SearchHit[], elapsedMs: number, engine: string, message: string }`

`AppSnapshot { assetCount: number, model: ModelStatus, dataDir: string, libraryRoots: string[] }`

`ImportProgress { processed: number, total: number, current: string }`

`ImportReport { added: number, skipped: number, failed: number, cancelled: boolean, errors: string[] }`

`JobStatus { running: boolean, progress: ImportProgress, report: ImportReport | null, error: string | null }`

## Core interface

`Engine::open(data_dir: &Path) -> anyhow::Result<Engine>`

`Engine::status(&self) -> AppSnapshot`

`Engine::configure_model(&mut self, model_dir: &Path) -> anyhow::Result<ModelStatus>`

`Engine::import_folder(&mut self, path: &Path, cancel: &AtomicBool, progress: impl Fn(ImportProgress)) -> anyhow::Result<ImportReport>`

`Engine::search(&mut self, request: SearchRequest) -> anyhow::Result<SearchResponse>`

`Engine::list_assets(&self, limit: usize) -> anyhow::Result<Vec<Asset>>`

Images in `thumbnail` are PNG data URLs. The `id` remains stable across re-imports. NPK hits preserve original archive path, exact IMG entry and frame number. Source files are never changed.

## Frontend API (root provides src/api.ts)

`api.status(): Promise<AppSnapshot>`

`api.importFolder(path: string): Promise<JobStatus>`

`api.job(): Promise<JobStatus>`

`api.cancelImport(): Promise<void>`

`api.search(request: SearchRequest): Promise<SearchResponse>`

`api.assets(limit?: number): Promise<Asset[]>`

`api.configureModel(path: string): Promise<ModelStatus>`

`api.chooseFolder(): Promise<string | null>` / `api.chooseImage(): Promise<string | null>` (native dialogs in desktop; browser returns null so UI must offer editable path inputs).

`api.copy(text: string): Promise<void>`

`api.uploadImage(file: File): Promise<string>` (browser testing / pasted screenshot; native also through Rust bridge, writes only to app data).

`api.environment: 'desktop' | 'browser'`

Types are exported from src/api.ts. The current version accepts image queries only; text queries are no longer supported. Frontend must show genuine empty/model-not-installed/error/import-progress states. It must offer image path/upload/paste, real results, selectable detail showing NPK/IMG/frame, copy source, library path with import/cancel, model directory configure and model state. Do not show invented library counts or pre-filled fake results.
