export interface ModelStatus { ready: boolean; name: string; message: string; path: string | null }
export interface Asset {
  id: string; path: string; source: string; innerPath: string | null;
  frameIndex: number | null; width: number; height: number; thumbnail: string; tags: string[];
}
export interface ImgFrameInfo {
  index: number; width: number; height: number; canvasWidth: number; canvasHeight: number;
  offsetX: number; offsetY: number; linkTo: number | null; error: string | null;
}
export interface ImgInfo { path: string; innerPath: string; frameCount: number; frames: ImgFrameInfo[] }
export interface ImgFrame { frameIndex: number; image: string; width: number; height: number; empty: boolean }
export interface SearchRequest {
  kind: 'image'; imagePath: string; limit: number; colorWeight: number;
}
export interface SearchHit {
  asset: Asset; score: number; visualScore: number | null;
  colorScore: number | null; semanticScore: number | null;
}
export interface SearchResponse { hits: SearchHit[]; elapsedMs: number; engine: string; message: string }
export interface AppSnapshot { assetCount: number; assetUnit?: 'IMG' | '帧'; indexAvailable?: boolean; missingNpks?: string[]; mismatchedNpks?: string[]; unverifiedNpks?: string[]; model: ModelStatus; dataDir: string; libraryRoots: string[] }
export interface ImportProgress { processed: number; total: number; current: string }
export interface ImportReport { added: number; skipped: number; failed: number; cancelled: boolean; errors: string[] }
export interface CompactStats {
  npk_total: number; npk_excluded: number; npk_catalogued: number;
  img_total: number; img_excluded: number; img_ready: number; img_indexed: number;
  img_visual_ready: number; img_failed: number; img_no_visible_sample: number;
  frames_total: number; frames_decoded: number; transparent_frames: number;
  views: number; bytes: number; trained: boolean; model_version: string;
}
export interface JobStatus {
  running: boolean; progress: ImportProgress; report: ImportReport | null; error: string | null;
  kind?: string; phase?: string; compact?: CompactStats | null; cancelled?: boolean;
}
export interface NpkExclusionItem {
  relativePath: string; imgTotal: number; defaultExcludedImg: number;
  defaultExcluded: boolean; defaultReasons: string[]; error: string | null;
  officialNpk: boolean; avatarNpk: boolean; avatarExcludedImg: number; weaponExcludedImg: number; bothExcludedImg: number;
}
export interface DefaultExclusionRules {
  playerAvatar: boolean; playerWeapon: boolean; officialOnly: boolean;
}
export interface NpkExclusionPreview {
  root: string; totalNpk: number; defaultExcludedNpk: number;
  partialExcludedNpk: number; defaultExcludedImg: number;
  selectedExclusions: string[]; items: NpkExclusionItem[];
  defaultRules: DefaultExclusionRules;
}

const desktop = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

async function call<T>(command: string, path: string, body?: Record<string, unknown>): Promise<T> {
  if (desktop) {
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke<T>(command, body);
  }
  let response: Response;
  try {
    response = await fetch(`/api/${path}`, body === undefined ? undefined : {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body),
    });
  } catch {
    throw new Error('无法连接 Rust 后端，请先运行 start-browser.ps1。');
  }
  let result: unknown;
  try { result = await response.json(); }
  catch { throw new Error('Rust 后端响应异常，请检查后端是否正在运行。'); }
  if (!response.ok) {
    const error = result as { error?: string };
    throw new Error(error?.error ?? `请求失败 (${response.status})`);
  }
  return result as T;
}

async function choose(directory: boolean): Promise<string | null> {
  if (!desktop) return null;
  const { open } = await import('@tauri-apps/plugin-dialog');
  const result = await open({ directory, multiple: false, ...(directory ? {} : {
    filters: [{ name: '图片', extensions: ['png', 'jpg', 'jpeg', 'webp', 'bmp'] }],
  }) });
  return typeof result === 'string' ? result : null;
}

export const api = {
  environment: desktop ? 'desktop' as const : 'browser' as const,
  status: () => call<AppSnapshot>('get_status', 'status'),
  job: () => call<JobStatus>('get_job', 'job'),
  importFolder: (path: string) => call<JobStatus>('import_folder', 'import', { path }),
  bindSource: (path: string) => call<AppSnapshot>('bind_source', 'sources/bind', { path }),
  removeSource: (path: string) => call<AppSnapshot>('remove_source', 'sources/remove', { path }),
  startTraining: (path: string, excludedNpks?: string[], defaultRules?: DefaultExclusionRules) => call<JobStatus>('start_training', 'training', { path, ...(excludedNpks === undefined ? {} : { excludedNpks }), ...(defaultRules === undefined ? {} : { defaultRules }) }),
  previewTrainingExclusions: (path: string) => call<NpkExclusionPreview>('preview_training_exclusions', 'training/exclusions', { path }),
  openDownload: (url: string) => call<void>('open_download', 'open-download', { url }),
  cancelImport: () => call<void>('cancel_import', 'cancel', {}),
  search: (request: SearchRequest) => call<SearchResponse>('search', 'search', { request }),
  assets: (limit = 100) => call<Asset[]>('list_assets', 'assets', { limit }),
  imgInfo: (asset: Pick<Asset, 'path' | 'innerPath'>) => call<ImgInfo>('img_info', 'img/info', { path: asset.path, innerPath: asset.innerPath }),
  imgFrame: (asset: Pick<Asset, 'path' | 'innerPath'>, frameIndex: number, thumbnail = false) => call<ImgFrame>('img_frame', 'img/frame', { path: asset.path, innerPath: asset.innerPath, frameIndex, thumbnail }),
  configureModel: (path: string) => call<ModelStatus>('configure_model', 'model', { path }),
  chooseFolder: () => choose(true),
  chooseImage: () => choose(false),
  async copy(text: string): Promise<void> {
    await navigator.clipboard.writeText(text);
  },
  async uploadImage(file: File): Promise<string> {
    const bytes = new Uint8Array(await file.arrayBuffer());
    const chunks: string[] = [];
    for (let i = 0; i < bytes.length; i += 0x8000) {
      chunks.push(String.fromCharCode(...bytes.subarray(i, i + 0x8000)));
    }
    return call<string>('upload_image', 'upload', { data: btoa(chunks.join('')) });
  },
};
