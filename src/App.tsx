import { useCallback, useEffect, useRef, useState } from 'react';
import type { DragEvent, FormEvent } from 'react';
import {
  ArrowLeft, ArrowRight, Check, ChevronRight, Copy, Cpu, FileImage,
  FolderOpen, FolderPlus, Layers3, Library,
  LoaderCircle, Menu, Plus, RefreshCw, Search, SlidersHorizontal,
  Square, Upload, X, Workflow,
} from 'lucide-react';
import { api } from './api';
import type { AppSnapshot, Asset, DefaultExclusionRules, JobStatus, SearchHit, SearchResponse } from './api';
import { buildSearchRequest } from './components/search-request';
import { LatestSearch } from './components/latest-search';
import { imageFromClipboard } from './components/clipboard-image';
import WindowTitlebar from './components/WindowTitlebar';
import TrainingPage, { trainingPhase } from './components/TrainingPage';
import ModelDownloads from './components/ModelDownloads';
import './styles.css';

type Page = 'search' | 'library' | 'models' | 'training';
const number = new Intl.NumberFormat('zh-CN');
const fileName = (path: string) => path.replace(/\\/g, '/').split('/').pop() || path;
const message = (error: unknown) => error instanceof Error ? error.message : String(error);
const sourceText = (asset: Asset) => [asset.path, asset.innerPath, asset.frameIndex == null ? null : `帧 ${asset.frameIndex}`].filter(Boolean).join('\n');

function Wordmark() {
  return <div className="wordmark"><svg viewBox="0 0 28 28" aria-hidden="true"><path d="M3 5h5l6 16L20 5h5L16 25h-4z" fill="currentColor"/><path d="M10 3h8v5h-8z" fill="currentColor"/></svg><span>DNF<span className="wordmark-light">Vision</span></span></div>;
}

export function MissingNpkNotice({ missingNpks = [], mismatchedNpks = [], unverifiedNpks = [] }: { missingNpks?: string[]; mismatchedNpks?: string[]; unverifiedNpks?: string[] }) {
  const [missingExpanded, setMissingExpanded] = useState(false);
  const [mismatchedExpanded, setMismatchedExpanded] = useState(false);
  const [unverifiedExpanded, setUnverifiedExpanded] = useState(false);
  if (!missingNpks.length && !mismatchedNpks.length && !unverifiedNpks.length) return null;
  return <>{missingNpks.length > 0 && <div className="missing-npk-note">
    <p className="engine-note" role="status">缺少 {number.format(missingNpks.length)} 个 NPK。已有索引保留，检索将跳过缺失文件。</p>
    <details open={missingExpanded} onToggle={event => setMissingExpanded(event.currentTarget.open)}>
      <summary>查看缺失的 NPK</summary>
      {missingExpanded && <ul>{missingNpks.map(path => <li key={path}>{path}</li>)}</ul>}
    </details>
  </div>}{mismatchedNpks.length > 0 && <div className="missing-npk-note">
    <p className="engine-note" role="status">版本不匹配 {number.format(mismatchedNpks.length)} 个 NPK。按 IMG 核验素材，复用兼容 IMG 的现有索引，仅跳过变化或无法读取的 IMG。</p>
    <details open={mismatchedExpanded} onToggle={event => setMismatchedExpanded(event.currentTarget.open)}>
      <summary>查看版本不匹配的 NPK</summary>
      {mismatchedExpanded && <ul>{mismatchedNpks.map(path => <li key={path}>{path}</li>)}</ul>}
    </details>
  </div>}{unverifiedNpks.length > 0 && <div className="missing-npk-note">
    <p className="engine-note" role="status">{number.format(unverifiedNpks.length)} 个 NPK 的旧索引缺少内容校验信息。已保存的 IMG 内容校验仍用于复用兼容素材；重新清点可补齐 NPK 校验信息。</p>
    <details open={unverifiedExpanded} onToggle={event => setUnverifiedExpanded(event.currentTarget.open)}>
      <summary>查看缺少内容校验信息的 NPK</summary>
      {unverifiedExpanded && <ul>{unverifiedNpks.map(path => <li key={path}>{path}</li>)}</ul>}
    </details>
  </div>}</>;
}

function App() {
  const [page, setPage] = useState<Page>('search');
  const [navigationOpen, setNavigationOpen] = useState(false);
  const [snapshot, setSnapshot] = useState<AppSnapshot | null>(null);
  const [initializing, setInitializing] = useState(true);
  const [connectionError, setConnectionError] = useState('');
  const [assets, setAssets] = useState<Asset[]>([]);
  const [job, setJob] = useState<JobStatus | null>(null);
  const [libraryPath, setLibraryPath] = useState('');
  const [modelPath, setModelPath] = useState('');
  const [trainingPath, setTrainingPath] = useState('');
  const [trainingError, setTrainingError] = useState('');
  const [trainingStarting, setTrainingStarting] = useState(false);
  const [importError, setImportError] = useState('');
  const [removingSource, setRemovingSource] = useState('');
  const [removeError, setRemoveError] = useState('');
  const [modelError, setModelError] = useState('');
  const [modelLoading, setModelLoading] = useState(false);
  const [importStarting, setImportStarting] = useState(false);
  const [cancelPending, setCancelPending] = useState(false);
  const [imagePath, setImagePath] = useState('');
  const [queryPreview, setQueryPreview] = useState('');
  const [limit, setLimit] = useState(60);
  const [colorWeight, setColorWeight] = useState(0.2);
  const [showOptions, setShowOptions] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [uploading, setUploading] = useState(false);
  const [searching, setSearching] = useState(false);
  const [searchError, setSearchError] = useState('');
  const [response, setResponse] = useState<SearchResponse | null>(null);
  const [selected, setSelected] = useState<Asset | null>(null);
  const [selectedHit, setSelectedHit] = useState<SearchHit | null>(null);
  const [copied, setCopied] = useState('');
  const uploadInput = useRef<HTMLInputElement>(null);
  const latestSearch = useRef(new LatestSearch());
  const previewUrl = useRef('');
  const polling = useRef(false);
  const copyTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const modelReady = snapshot?.model.ready ?? false;
  const indexAvailable = snapshot?.indexAvailable ?? false;
  const importing = Boolean(job?.running || importStarting || trainingStarting || removingSource);
  const sourceBusy = importing || modelLoading || searching || uploading;

  const invalidateSearch = useCallback(() => {
    latestSearch.current.invalidate();
    setResponse(null);
    setSelected(null);
    setSelectedHit(null);
    setSearchError('');
    setSearching(false);
  }, []);

  const refresh = useCallback(async () => {
    setConnectionError('');
    try {
      const [status, library, currentJob] = await Promise.all([api.status(), api.assets(200), api.job()]);
      setSnapshot(status);
      setAssets(library);
      setJob(currentJob);
      setLibraryPath(current => current || status.libraryRoots.at(-1) || '');
      setTrainingPath(current => current || status.libraryRoots.at(-1) || '');
      setModelPath(current => current || status.model.path || '');
    } catch (error) {
      setConnectionError(message(error));
    } finally {
      setInitializing(false);
    }
  }, []);

  useEffect(() => { void refresh(); }, [refresh]);
  useEffect(() => () => {
    if (previewUrl.current) URL.revokeObjectURL(previewUrl.current);
    if (copyTimer.current) clearTimeout(copyTimer.current);
    latestSearch.current.invalidate();
  }, []);

  useEffect(() => {
    if (!job?.running) return;
    let disposed = false;
    const timer = setInterval(async () => {
      if (polling.current) return;
      polling.current = true;
      try {
        const current = await api.job();
        if (disposed) return;
        setJob(current);
        if (!current.running) {
          invalidateSearch();
          setCancelPending(false);
          void refresh();
        }
      } catch (error) {
        if (!disposed) job.kind === 'training' ? setTrainingError(message(error)) : setImportError(message(error));
      } finally {
        polling.current = false;
      }
    }, 600);
    return () => { disposed = true; clearInterval(timer); };
  }, [job?.running, job?.kind, refresh, invalidateSearch]);

  const navigate = (next: Page) => {
    setPage(next);
    setNavigationOpen(false);
  };

  const copy = async (value: string, key: string) => {
    try {
      await api.copy(value);
      setCopied(key);
      if (copyTimer.current) clearTimeout(copyTimer.current);
      copyTimer.current = setTimeout(() => setCopied(''), 1800);
    } catch (error) {
      setSearchError(`复制失败：${message(error)}`);
    }
  };

  const upload = useCallback(async (file: File) => {
    if (!file.type.startsWith('image/')) {
      setSearchError('请选择图片文件');
      return;
    }
    invalidateSearch();
    setUploading(true);
    try {
      const path = await api.uploadImage(file);
      invalidateSearch();
      setImagePath(path);
      if (previewUrl.current) URL.revokeObjectURL(previewUrl.current);
      previewUrl.current = URL.createObjectURL(file);
      setQueryPreview(previewUrl.current);
      setPage('search');
    } catch (error) {
      setSearchError(`读取图片失败：${message(error)}`);
    } finally {
      setUploading(false);
    }
  }, [invalidateSearch]);

  const pasteImage = useCallback((event: globalThis.ClipboardEvent) => {
    const file = imageFromClipboard(event.clipboardData);
    if (file) { event.preventDefault(); void upload(file); }
  }, [upload]);

  useEffect(() => {
    window.addEventListener('paste', pasteImage);
    return () => window.removeEventListener('paste', pasteImage);
  }, [pasteImage]);

  const chooseImage = async () => {
    try {
      const path = await api.chooseImage();
      if (path) {
        invalidateSearch();
        setImagePath(path);
        setQueryPreview('');
      } else if (api.environment === 'browser') {
        uploadInput.current?.click();
      }
    } catch (error) { setSearchError(message(error)); }
  };

  const chooseFolder = async (target: 'library' | 'model' | 'training') => {
    try {
      const path = await api.chooseFolder();
      if (path) {
        if (target === 'library') setLibraryPath(path);
        else if (target === 'training') setTrainingPath(path);
        else setModelPath(path);
      }
    } catch (error) {
      if (target === 'library') setImportError(message(error));
      else if (target === 'training') setTrainingError(message(error));
      else setModelError(message(error));
    }
  };

  const startImport = async (event?: FormEvent) => {
    event?.preventDefault();
    if (!snapshot || !libraryPath.trim() || sourceBusy) return;
    invalidateSearch();
    setImportError('');
    setImportStarting(true);
    setCancelPending(false);
    try {
      if (indexAvailable) {
        const status = await api.bindSource(libraryPath.trim());
        invalidateSearch();
        setSnapshot(status);
        setAssets([]);
        setTrainingPath(current => current || status.libraryRoots.at(-1) || '');
        const [library, currentJob] = await Promise.all([api.assets(200), api.job()]);
        setAssets(library);
        setJob(currentJob);
      } else {
        setJob(await api.importFolder(libraryPath.trim()));
      }
    }
    catch (error) { setImportError(message(error)); }
    finally { setImportStarting(false); }
  };

  const cancelImport = async () => {
    setCancelPending(true);
    try { await api.cancelImport(); }
    catch (error) {
      job?.kind === 'training' ? setTrainingError(message(error)) : setImportError(message(error));
      setCancelPending(false);
    }
  };

  const removeSource = async (root: string) => {
    if (importing || modelLoading || searching || uploading) return;
    setRemovingSource(root);
    setRemoveError('');
    try {
      const status = await api.removeSource(root);
      invalidateSearch();
      setSnapshot(status);
      setAssets([]);
      setLibraryPath(current => current === root ? '' : current);
      setTrainingPath(current => current === root ? '' : current);
      const [library, currentJob] = await Promise.all([api.assets(200), api.job()]);
      setAssets(library);
      setJob(currentJob);
    } catch (error) {
      setRemoveError(message(error));
    } finally {
      setRemovingSource('');
    }
  };

  const startTraining = async (event: FormEvent, excludedNpks?: string[], defaultRules?: DefaultExclusionRules) => {
    event.preventDefault();
    if (!trainingPath.trim() || importing || !modelReady) return;
    invalidateSearch();
    setTrainingError('');
    setTrainingStarting(true);
    setCancelPending(false);
    try { setJob(await api.startTraining(trainingPath.trim(), excludedNpks, defaultRules)); return true; }
    catch (error) { setTrainingError(message(error)); return false; }
    finally { setTrainingStarting(false); }
  };

  const loadModel = async (event: FormEvent) => {
    event.preventDefault();
    if (!modelPath.trim() || modelLoading || importing) return;
    setModelLoading(true);
    setModelError('');
    try {
      await api.configureModel(modelPath.trim());
      invalidateSearch();
      await refresh();
    } catch (error) { setModelError(message(error)); }
    finally { setModelLoading(false); }
  };

  const runSearch = async (event?: FormEvent) => {
    event?.preventDefault();
    if (searching || importing || uploading) return;
    setSearchError('');
    let request;
    try { request = buildSearchRequest(imagePath, limit, colorWeight); }
    catch (error) { setSearchError(message(error)); return; }
    setSearching(true);
    await latestSearch.current.run(() => api.search(request), {
      success: result => {
        setResponse(result);
        setSelected(result.hits[0]?.asset || null);
        setSelectedHit(result.hits[0] || null);
      },
      error: error => setSearchError(message(error)),
      settled: () => setSearching(false),
    });
  };

  const drop = (event: DragEvent) => {
    event.preventDefault();
    setDragging(false);
    const file = Array.from(event.dataTransfer.files).find(item => item.type.startsWith('image/'));
    if (file) void upload(file);
    else setSearchError('请拖入图片文件；素材文件夹请在素材库中添加');
  };

  const select = (asset: Asset, hit: SearchHit | null = null) => {
    setSelected(asset);
    setSelectedHit(hit);
  };

  const resultAssets = page === 'library' ? assets : response ? response.hits.map(hit => hit.asset) : assets.slice(0, 24);
  const percent = job?.progress.total ? Math.min(100, job.progress.processed / job.progress.total * 100) : 0;
  const queryHasContent = Boolean(imagePath.trim());

  const importProgress = (compact = false) => job && job.kind !== 'training' && (job.running || job.report || job.error) && <div className={`import-status ${compact ? 'compact' : ''}`} aria-live="polite">
    <div className="inline-between"><span>{job.running ? cancelPending ? '正在停止并保存…' : '正在构建素材库' : job.error ? '导入未完成' : job.report?.cancelled ? '导入已停止' : '导入完成'}</span>{job.running && <span className="num">{number.format(job.progress.processed)} / {number.format(job.progress.total)}</span>}</div>
    {job.running && <><progress max="100" value={percent} aria-label="素材导入进度"/><p className="path-line" title={job.progress.current}>{job.progress.current || '正在扫描素材文件…'}</p><button className="text-button" onClick={() => void cancelImport()} disabled={cancelPending}><Square size={12}/>{cancelPending ? '停止请求已发送' : '停止导入'}</button></>}
    {job.report && !job.running && <p>新增 {number.format(job.report.added)} · 跳过 {number.format(job.report.skipped)} · 失败 {number.format(job.report.failed)}</p>}
    {job.error && <p className="error-text">{job.error}</p>}
    {!compact && job.report?.errors.length ? <details className="error-details"><summary>查看导入诊断（{job.report.errors.length}）</summary>{job.report.errors.map((error, index) => <p key={index}>{error}</p>)}</details> : null}
  </div>;

  return <><WindowTitlebar/><div className={`app-shell ${selected ? 'has-selection' : ''}`}>
    <header className="mobile-bar"><Wordmark/><button className="icon-button" aria-label="打开导航" onClick={() => setNavigationOpen(true)}><Menu size={20}/></button></header>
    {navigationOpen && <button className="navigation-scrim" aria-label="关闭导航" onClick={() => setNavigationOpen(false)}/>}
    <aside className={`sidebar ${navigationOpen ? 'is-open' : ''}`}>
      <div className="brand"><Wordmark/><span className="brand-caption">DNF 素材识别工作台</span></div>
      <div className="workspace-label"><span className="workspace-dot"/>本地工作空间</div>
      <nav aria-label="主导航">
        <button className={page === 'search' ? 'nav-item active' : 'nav-item'} onClick={() => navigate('search')}><Search size={17}/>检索工作台</button>
        <button className={page === 'library' ? 'nav-item active' : 'nav-item'} onClick={() => navigate('library')}><Library size={17}/>素材库</button>
        <button className={page === 'models' ? 'nav-item active' : 'nav-item'} onClick={() => navigate('models')}><Cpu size={17}/>识别引擎</button>
        <button className={page === 'training' ? 'nav-item active' : 'nav-item'} onClick={() => navigate('training')}><Workflow size={17}/>训练与建库</button>
      </nav>
      <div className="sidebar-section"><div className="sidebar-section-title"><span>素材来源</span><button className="icon-button small" aria-label="添加素材来源" onClick={() => navigate('library')}><Plus size={15}/></button></div>
        {snapshot?.libraryRoots.length ? <ul className="root-list">{snapshot.libraryRoots.map(root => <li key={root} title={root}><FolderOpen size={14}/><span>{fileName(root)}</span></li>)}</ul> : <p className="sidebar-note">尚未添加素材文件夹</p>}
        <button className="add-source" onClick={() => navigate('library')}><FolderPlus size={15}/>{indexAvailable ? '绑定素材目录' : '添加素材文件夹'}</button>
      </div>
      {job?.running && <div className="sidebar-progress">{job.kind === 'training' ? <button className="training-sidebar" onClick={() => navigate('training')}><LoaderCircle size={13} className="spin"/><span>{trainingPhase(job.phase)}<small>{number.format(job.progress.processed)} / {number.format(job.progress.total)}</small></span></button> : importProgress(true)}</div>}
      <div className="sidebar-bottom">
        <button className={`engine-summary ${modelReady ? 'is-ready' : ''}`} onClick={() => navigate('models')}><span className={`status-dot ${modelReady ? 'ready' : ''}`}/><span><strong>{modelReady ? '图像引擎已就绪' : '图像引擎未加载'}</strong><small>{snapshot?.model.name || 'SigLIP 2 · 本地推理'}</small></span><ChevronRight size={14}/></button>
        <div className="local-note"><span>v1.0.1</span></div>
      </div>
    </aside>

    <main className="main-area">
      <header className="page-header"><div className="breadcrumb">工作空间 <ChevronRight size={13}/><h1>{page === 'search' ? '检索工作台' : page === 'library' ? '素材库' : page === 'training' ? '训练与建库' : '识别引擎'}</h1></div><div className="header-actions"><span className="local-indicator"><span className={`status-dot ${snapshot && !connectionError ? 'ready' : ''}`}/>{snapshot && !connectionError ? '本地运行' : '等待连接'}</span><button className="icon-button" aria-label="刷新素材库状态" title="刷新状态" onClick={() => void refresh()} disabled={initializing || importing}><RefreshCw size={16} className={initializing ? 'spin' : ''}/></button></div></header>

      {connectionError && <div className="connection-error" role="alert"><span>无法连接本地引擎：{connectionError}</span><button className="text-button" onClick={() => void refresh()}>重试</button></div>}

      {page === 'search' && <>
        <section className="query-section" aria-label="检索条件">
          <div className="query-heading"><div><h2>找到素材，也找到它的出处</h2><p>从图片或截图出发，定位到 NPK、IMG 与具体帧。</p></div><button className={`icon-button ${showOptions ? 'pressed' : ''}`} title="检索设置" aria-label="检索设置" aria-expanded={showOptions} onClick={() => setShowOptions(!showOptions)}><SlidersHorizontal size={17}/></button></div>
          <form onSubmit={event => void runSearch(event)} className="query-form">
              <div className={`image-drop ${dragging ? 'dragging' : ''} ${queryPreview ? 'with-preview' : ''}`} onDragOver={event => { event.preventDefault(); setDragging(true); }} onDragLeave={() => setDragging(false)} onDrop={drop}>
                {queryPreview ? <div className="query-preview checkerboard"><img src={queryPreview} alt="待检索图片"/></div> : <div className="drop-symbol"><Upload size={24} strokeWidth={1.3}/></div>}
                <div className="drop-copy"><strong>{uploading ? '正在读取图片…' : imagePath ? fileName(imagePath) : '拖入图片，或粘贴游戏截图'}</strong><p>{imagePath ? '查询图片已选定，可更换后重新检索' : '支持透明素材与截图 · Ctrl+V 直接粘贴'}</p><button type="button" className="secondary-button" onClick={() => void chooseImage()} disabled={uploading}><FolderOpen size={15}/>{imagePath ? '更换图片' : '选择图片'}</button></div>
                {imagePath && <button type="button" className="icon-button clear-query" aria-label="清除查询图片" onClick={() => { invalidateSearch(); setImagePath(''); setQueryPreview(''); }}><X size={16}/></button>}
              </div>
              <label className="sr-only" htmlFor="image-path">查询图片路径</label><div className="query-input-row"><input id="image-path" value={imagePath} onChange={event => { invalidateSearch(); setImagePath(event.target.value); setQueryPreview(''); }} placeholder="或输入本地图片的完整路径" spellCheck={false}/><button className="primary-button" type="submit" disabled={!queryHasContent || searching || uploading || importing || !snapshot}>{searching ? <LoaderCircle className="spin" size={16}/> : <Search size={16}/>}<span>{searching ? '检索中' : '开始检索'}</span></button></div>
            {showOptions && <div className="search-options"><label htmlFor="result-limit">返回数量<select id="result-limit" value={limit} onChange={event => { invalidateSearch(); setLimit(Number(event.target.value)); }}>{[20, 60, 100, 200].map(value => <option key={value} value={value}>{value} 个结果</option>)}</select></label><label className="weight-control" htmlFor="color-weight"><span>颜色权重 <span className="num">{Math.round(colorWeight * 100)}%</span></span><input id="color-weight" type="range" min="0" max="1" step="0.05" value={colorWeight} onChange={event => { invalidateSearch(); setColorWeight(Number(event.target.value)); }}/><small>越高越偏向相同配色，仅用于图片查询。</small></label></div>}
          </form>
          {searchError && <div className="inline-error" role="alert"><span>{searchError}</span><button className="icon-button small" aria-label="关闭错误提示" onClick={() => setSearchError('')}><X size={14}/></button></div>}
          <input type="file" ref={uploadInput} className="sr-only" accept="image/*" aria-label="上传查询图片" onChange={event => { const file = event.target.files?.[0]; if (file) void upload(file); event.target.value = ''; }}/>
        </section>

        <section className="results-section" aria-label="检索结果">
          <div className="results-heading"><div className="result-title"><h2>{response ? '检索结果' : '素材浏览'}</h2><span className="count-label">{response ? `${number.format(response.hits.length)} 个候选` : `${number.format(snapshot?.assetCount || 0)} ${snapshot?.assetUnit || '帧'} 素材`}</span></div><span className="result-meta">{response ? `${response.engine} · ${number.format(Math.round(response.elapsedMs))} ms` : assets.length ? indexAvailable ? '已绑定素材' : '最近导入' : '本地素材库'}</span></div>
          {response?.message && <p className="engine-note">{response.message}</p>}
          {!response && snapshot && !modelReady && snapshot.assetCount > 0 && <p className="engine-note">{indexAvailable ? '已有识别索引已保留，请加载与索引匹配的图像模型后检索，无需重新导入。' : '当前可使用颜色与轮廓检索。加载图像模型并重新导入后可使用语义特征。'}</p>}
          {initializing && !assets.length ? <div className="empty-state"><LoaderCircle size={21} className="spin"/><h3>正在连接本地素材库</h3><p>读取素材与识别引擎状态…</p></div> : resultAssets.length ? <div className="asset-grid" aria-busy={searching}>{resultAssets.map((asset, index) => {
            const hit = response?.hits[index];
            return <button className={`asset-card ${selected?.id === asset.id ? 'is-selected' : ''}`} key={asset.id} onClick={() => select(asset, hit || null)} aria-label={`查看素材 ${fileName(asset.innerPath || asset.path)}${asset.frameIndex == null ? '' : ` 第 ${asset.frameIndex} 帧`}`}><div className="asset-image checkerboard">{asset.thumbnail ? <img src={asset.thumbnail} alt="" loading="lazy"/> : <FileImage size={28}/>}<span className="asset-type">{asset.innerPath ? 'NPK' : '图片'}</span></div><div className="asset-caption"><span title={asset.innerPath || asset.path}>{fileName(asset.innerPath || asset.path)}</span><div><span>{asset.frameIndex == null ? `${asset.width} × ${asset.height}` : `帧 ${asset.frameIndex}`}</span>{hit && <span className="score num" title="相似度分数，不代表识别置信度">{hit.score.toFixed(3)}</span>}</div></div></button>;
          })}</div> : response ? <div className="empty-state"><Search size={24} strokeWidth={1.3}/><h3>没有找到可用的候选</h3><p>确认素材目录已绑定或导入，或裁剪目标图片后重试。</p><button className="secondary-button" onClick={() => navigate('library')}>检查素材库 <ArrowRight size={14}/></button></div> : <div className="first-run"><div className="first-run-heading"><Layers3 size={25} strokeWidth={1.3}/><div><h3>{indexAvailable ? '绑定素材目录，复用已有索引' : '先建立你的素材库'}</h3><p>{indexAvailable ? '已有识别索引，选择对应的 NPK 文件夹即可绑定，无需重新训练或导入。' : '选择 NPK 或图片所在的文件夹，让每个结果都有可追溯的来源。'}</p></div></div><div className="setup-steps"><button onClick={() => navigate('library')}><span className="setup-step-status"><FolderPlus size={17}/></span><span><strong>{indexAvailable ? '绑定素材目录' : '添加素材来源'}</strong><small>{indexAvailable ? '复用已有索引，保留原始文件' : '只读扫描，保留原始文件'}</small></span><ChevronRight size={15}/></button><button onClick={() => navigate('models')}><span className="setup-step-status"><Cpu size={17}/></span><span><strong>{modelReady ? '图像引擎已就绪' : '加载图像引擎'}</strong><small>{modelReady ? '沿用当前本地图像模型' : '启用图像语义检索'}</small></span><ChevronRight size={15}/></button></div></div>}
        </section>
      </>}

      {page === 'library' && <div className="settings-content"><div className="section-intro"><div><h2>素材库</h2><p>{indexAvailable ? '绑定素材目录，复用已有识别索引。' : '导入图片与 NPK，建立可反查的本地素材库。'}</p></div><span className="library-total"><strong className="num">{number.format(snapshot?.assetCount || 0)}</strong><span>{snapshot?.assetUnit || '帧'} 素材</span></span></div>
        <section className="settings-panel"><div className="panel-title"><FolderPlus size={18}/><h3>{indexAvailable ? '绑定素材目录' : '添加素材文件夹'}</h3></div><p>{indexAvailable ? '识别索引已准备好。选择与索引匹配的 NPK 文件夹，无需重新训练或导入。' : '索引只写入工作空间；源 NPK 和图片保持只读。再次导入会检查变动。'}</p><form onSubmit={event => void startImport(event)}><label htmlFor="library-path">素材文件夹路径</label><div className="path-input-row"><input id="library-path" value={libraryPath} onChange={event => setLibraryPath(event.target.value)} disabled={sourceBusy} placeholder="例如 E:\DNF\ImagePacks2" spellCheck={false}/><button className="secondary-button" type="button" onClick={() => void chooseFolder('library')} disabled={sourceBusy}>浏览</button></div><div className="form-bottom"><span>{indexAvailable ? '只绑定素材路径，保留已有索引与模型' : modelReady ? '将提取图像语义特征' : '图像模型未加载，先建立颜色与轮廓索引'}</span><button className="primary-button" disabled={!libraryPath.trim() || sourceBusy || !snapshot}>{importing ? <LoaderCircle className="spin" size={16}/> : <Plus size={16}/>}<span>{indexAvailable ? importStarting ? '正在绑定' : '绑定素材目录' : '开始导入'}</span></button></div></form>{importError && <p className="inline-error" role="alert">{importError}</p>}{importProgress()}</section>
        <MissingNpkNotice missingNpks={snapshot?.missingNpks} mismatchedNpks={snapshot?.mismatchedNpks} unverifiedNpks={snapshot?.unverifiedNpks}/>
        <section className="source-section"><h3>已添加的来源</h3>{snapshot?.libraryRoots.length ? <><p className="source-note">移除来源不会修改原始 NPK 和图片；预建识别索引保留以便重新绑定。</p><div className="source-list">{snapshot.libraryRoots.map(root => <div key={root}><FolderOpen size={18}/><span title={root}>{root}</span><span className="subtle-label">只读</span><button type="button" className="text-button remove-source" aria-label={`移除来源 ${root}`} disabled={initializing || sourceBusy} onClick={() => void removeSource(root)}>{removingSource === root ? <LoaderCircle size={14} className="spin"/> : <X size={14}/>}<span>{removingSource === root ? '正在移除' : '移除来源'}</span></button></div>)}</div></> : <p className="empty-line">{indexAvailable ? '尚未绑定素材来源。输入对应的素材文件夹路径即可绑定。' : '尚未添加素材来源。输入文件夹路径后开始导入。'}</p>}{removeError && <p className="inline-error" role="alert">{removeError}</p>}</section>
        <section className="results-section library-results"><div className="results-heading"><h3>已入库素材</h3><span className="result-meta">显示最近 {number.format(assets.length)} 帧</span></div>{assets.length ? <div className="asset-grid">{assets.map(asset => <button className={`asset-card ${selected?.id === asset.id ? 'is-selected' : ''}`} key={asset.id} onClick={() => select(asset)} aria-label={`查看素材 ${fileName(asset.innerPath || asset.path)}`}><div className="asset-image checkerboard">{asset.thumbnail ? <img src={asset.thumbnail} alt="" loading="lazy"/> : <FileImage size={28}/>}<span className="asset-type">{asset.innerPath ? 'NPK' : '图片'}</span></div><div className="asset-caption"><span>{fileName(asset.innerPath || asset.path)}</span><div><span>{asset.frameIndex == null ? '图片' : `帧 ${asset.frameIndex}`}</span><span className="num">{asset.width} × {asset.height}</span></div></div></button>)}</div> : <p className="empty-line">{indexAvailable ? '绑定素材目录后，已有索引中的素材预览会显示在这里。' : '导入完成后，素材预览会显示在这里。'}</p>}</section>
      </div>}

      {page === 'models' && <div className="settings-content model-settings"><div className="section-intro"><div><h2>识别引擎</h2><p>使用图像模型，在本地完成图片与截图识别。</p></div></div>
        <section className="model-status-panel"><div className="model-status-title"><Cpu size={22} strokeWidth={1.4}/><div><h3>{snapshot?.model.name || 'SigLIP 2'}</h3><p>图像语义 · 本地图片识别</p></div><span className={`model-state ${modelReady ? 'ready' : ''}`}><span className={`status-dot ${modelReady ? 'ready' : ''}`}/>{modelReady ? '已就绪' : '未加载'}</span></div><p className="model-message">{snapshot?.model.message || '等待本地引擎状态。'}</p></section>
        <section className="settings-panel"><h3>加载本地图像模型</h3><p>选择包含视觉 ONNX 模型的文件夹。</p><form onSubmit={event => void loadModel(event)}><label htmlFor="model-path">模型文件夹路径</label><div className="path-input-row"><input id="model-path" value={modelPath} onChange={event => setModelPath(event.target.value)} placeholder="E:\DNFAutoPlay\DNFVision\models\siglip2" disabled={modelLoading || importing} spellCheck={false}/><button type="button" className="secondary-button" disabled={modelLoading || importing} onClick={() => void chooseFolder('model')}>浏览</button></div><div className="form-bottom"><span>ONNX Runtime · Rust 原生调用</span><button className="primary-button" disabled={!modelPath.trim() || modelLoading || importing || !snapshot}>{modelLoading ? <LoaderCircle className="spin" size={16}/> : <Cpu size={16}/>}<span>{modelLoading ? '正在加载' : '加载模型'}</span></button></div></form>{modelError && <p className="inline-error" role="alert">{modelError}</p>}</section>
        <section className="model-install"><h3>{indexAvailable ? '复用已有识别索引' : '建立自己的素材库'}</h3><p>{indexAvailable ? '已有识别索引无需重新训练或导入。图像引擎就绪后，只需在素材库绑定对应的素材目录即可开始检索。' : '首次使用时尚未添加素材来源。选择自己的图片或 NPK 文件夹并导入；需要为 NPK 建立图像语义索引时，进入训练与建库页面操作。'}</p><button type="button" className="secondary-button" onClick={() => navigate(indexAvailable ? 'library' : 'training')}>{indexAvailable ? <FolderOpen size={15}/> : <Workflow size={15}/>}<span>{indexAvailable ? '绑定素材目录' : '训练与建库'}</span></button></section>
        <ModelDownloads/>
        <section className="engine-capabilities"><h3>当前能力</h3><div><span>图片反查</span><span>{modelReady ? '语义特征 + 颜色精排' : '颜色与轮廓检索'}</span></div><div><span>资源定位</span><span>NPK / IMG / 帧号</span></div><div><span>原始资源</span><span>只读访问</span></div></section>
      </div>}

      {page === 'training' && <TrainingPage snapshot={snapshot} job={job} path={trainingPath} busy={importing} starting={trainingStarting} cancelling={cancelPending} error={trainingError} onPath={setTrainingPath} onChoose={() => void chooseFolder('training')} onStart={startTraining} onCancel={() => void cancelImport()} onModel={() => navigate('models')}/>}

      <footer className="workspace-footer"><span>{snapshot ? `${number.format(snapshot.assetCount)} ${snapshot.assetUnit || '帧'} 素材` : '等待连接'}<span className="footer-separator">·</span>{api.environment === 'desktop' ? '桌面工作空间' : '浏览器验证工作空间'}</span><span>源文件只读</span></footer>
    </main>

    {(page === 'search' || page === 'library') && <aside className={`detail-panel ${selected ? 'has-asset' : ''}`} aria-label="素材详情">{selected && <button className="detail-back text-button" onClick={() => { setSelected(null); setSelectedHit(null); }}><ArrowLeft size={15}/>返回检索结果</button>}<div className="detail-heading"><h2>素材详情</h2></div>
      {selected ? <><div className="detail-preview checkerboard">{selected.thumbnail ? <img src={selected.thumbnail} alt={fileName(selected.innerPath || selected.path)}/> : <FileImage size={36}/>}</div><div className="detail-body"><div className="detail-name"><h3>{fileName(selected.innerPath || selected.path)}</h3><span>{selected.innerPath ? 'NPK 资源帧' : '本地图片'}</span></div><div className="dimension-line"><span className="num">{selected.width} × {selected.height} px</span><span>{selected.frameIndex == null ? '静态图片' : `第 ${selected.frameIndex} 帧`}</span></div>
        {selectedHit && <div className="match-details"><div><span>综合相似度</span><strong className="num">{selectedHit.score.toFixed(3)}</strong></div>{selectedHit.semanticScore != null && <div><span>语义特征</span><span className="num">{selectedHit.semanticScore.toFixed(3)}</span></div>}{selectedHit.visualScore != null && <div><span>视觉特征</span><span className="num">{selectedHit.visualScore.toFixed(3)}</span></div>}{selectedHit.colorScore != null && <div><span>颜色特征</span><span className="num">{selectedHit.colorScore.toFixed(3)}</span></div>}<p>分数表示候选相似度，不代表识别置信度。</p></div>}
        <div className="resource-location"><h4>资源定位</h4><div className="location-item"><span>{selected.innerPath ? 'NPK 文件' : '源文件'}</span><p title={selected.path}>{selected.path}</p><button className="icon-button small" title="复制文件路径" aria-label="复制文件路径" onClick={() => void copy(selected.path, 'path')}>{copied === 'path' ? <Check size={14}/> : <Copy size={14}/>}</button></div>{selected.innerPath && <div className="location-item"><span>IMG 路径</span><p title={selected.innerPath}>{selected.innerPath}</p><button className="icon-button small" title="复制 IMG 路径" aria-label="复制 IMG 路径" onClick={() => void copy(selected.innerPath!, 'inner')}>{copied === 'inner' ? <Check size={14}/> : <Copy size={14}/>}</button></div>}<div className="location-item frame"><span>帧号</span><p className="num">{selected.frameIndex ?? '—'}</p></div></div>
        {selected.tags.length > 0 && <div className="asset-tags">{selected.tags.map(tag => <span key={tag}>{tag}</span>)}</div>}
        <button className="secondary-button copy-source" onClick={() => void copy(sourceText(selected), 'source')}>{copied === 'source' ? <Check size={15}/> : <Copy size={15}/>}<span>{copied === 'source' ? '来源已复制' : '复制完整来源'}</span></button></div></> : <div className="detail-empty"><div className="detail-empty-preview"><FileImage size={30} strokeWidth={1}/></div><h3>选择一帧素材</h3><p>查看预览、相似度与完整资源位置。</p><div className="location-template"><div><span>NPK 文件</span><span>—</span></div><div><span>IMG 路径</span><span>—</span></div><div><span>帧号</span><span>—</span></div></div><div className="source-chain"><span>NPK</span><ChevronRight size={12}/><span>IMG</span><ChevronRight size={12}/><span>帧</span></div></div>}
    </aside>}
  </div></>;
}

export default App;
