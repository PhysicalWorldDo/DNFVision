import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { KeyboardEvent } from 'react';
import { ArrowLeft, ArrowRight, Check, ChevronRight, Copy, FileImage, LoaderCircle, Maximize2, RefreshCw, X } from 'lucide-react';
import { api } from '../api';
import type { Asset, ImgFrame, ImgFrameInfo, ImgInfo, SearchHit } from '../api';
import { boundedFrame, frameSource, imgBounds, parseFrame } from './img-browser';

const name = (path: string) => path.replace(/\\/g, '/').split('/').pop() || path;
const errorMessage = (error: unknown) => error instanceof Error ? error.message : String(error);
const THUMB_STEP = 80;

type Props = { asset: Asset | null; hit: SearchHit | null; onBack: () => void };

export default function AssetDetails({ asset, hit, onBack }: Props) {
  if (asset) return <SelectedDetails key={`${asset.path}:${asset.innerPath}:${asset.frameIndex}`} asset={asset} hit={hit} onBack={onBack}/>;
  return <aside className="detail-panel" aria-label="IMG 浏览器"><div className="detail-heading"><h2>IMG 浏览器</h2></div><div className="detail-empty"><div className="detail-empty-preview"><FileImage size={30} strokeWidth={1}/></div><h3>选择一帧素材</h3><p>打开对应 IMG，定位命中帧并浏览前后帧。</p><div className="source-chain"><span>NPK</span><ChevronRight size={12}/><span>IMG</span><ChevronRight size={12}/><span>帧</span></div></div></aside>;
}

function SelectedDetails({ asset, hit, onBack }: { asset: Asset; hit: SearchHit | null; onBack: () => void }) {
  const isImg = asset.innerPath !== null;
  const initialFrame = asset.frameIndex ?? 0;
  const [info, setInfo] = useState<ImgInfo | null>(null);
  const [infoError, setInfoError] = useState('');
  const [current, setCurrent] = useState(initialFrame);
  const [input, setInput] = useState(String(initialFrame));
  const [jumpError, setJumpError] = useState('');
  const [notice, setNotice] = useState('');
  const [frame, setFrame] = useState<ImgFrame | null>(null);
  const [frameError, setFrameError] = useState<{ index: number; message: string } | null>(null);
  const [retry, setRetry] = useState(0);
  const [infoRetry, setInfoRetry] = useState(0);
  const [zoom, setZoom] = useState<'fit' | 'actual'>('fit');
  const [expanded, setExpanded] = useState(false);
  const [copied, setCopied] = useState('');
  const [copyError, setCopyError] = useState('');
  const copyTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const dialog = useRef<HTMLDialogElement>(null);
  const thumbnails = useRef(new Map<number, Promise<ImgFrame>>());

  useEffect(() => () => { if (copyTimer.current) clearTimeout(copyTimer.current); }, []);
  useEffect(() => {
    if (!isImg) return;
    let active = true;
    setInfoError('');
    void api.imgInfo(asset).then(value => {
      if (!active) return;
      setInfo(value);
      const target = boundedFrame(initialFrame, value.frameCount);
      if (target !== null) {
        setCurrent(target);
        if (target !== initialFrame) setNotice(`命中帧 ${initialFrame} 超出当前 IMG 范围，已定位到帧 ${target}。`);
      }
    }).catch(error => { if (active) setInfoError(errorMessage(error)); });
    return () => { active = false; };
  }, [asset, isImg, initialFrame, infoRetry]);

  useEffect(() => {
    if (!info?.frameCount) return;
    let active = true;
    setFrameError(null);
    setFrame(null);
    void api.imgFrame(asset, current).then(value => {
      if (active) setFrame(value);
    }).catch(error => { if (active) setFrameError({ index: current, message: errorMessage(error) }); });
    return () => { active = false; };
  }, [asset, info, current, retry]);

  useEffect(() => { setInput(String(current)); setJumpError(''); setCopied(''); }, [current]);
  useEffect(() => {
    if (expanded && !dialog.current?.open) dialog.current?.showModal();
    if (!expanded && dialog.current?.open) dialog.current.close();
  }, [expanded]);

  const bounds = useMemo(() => imgBounds(info?.frames ?? []), [info]);
  const meta = info?.frames[current];
  const preview = frame?.frameIndex === current ? frame : null;
  const count = info?.frameCount ?? 0;
  const move = (index: number) => {
    const next = boundedFrame(index, count);
    if (next !== null) setCurrent(next);
  };
  const keyboard = (event: KeyboardEvent<HTMLElement>) => {
    if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || (event.target as Element).closest('input, textarea, select, [contenteditable="true"]')) return;
    if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
      event.preventDefault();
      if ((event.target as Element).closest('.img-thumbnail')) event.currentTarget.focus({ preventScroll: true });
      move(current + (event.key === 'ArrowLeft' ? -1 : 1));
    }
  };
  const loadThumbnail = useCallback((index: number) => {
    const cache = thumbnails.current;
    if (!cache.has(index)) {
      if (cache.size >= 160) cache.delete(cache.keys().next().value!);
      cache.set(index, api.imgFrame(asset, index, true));
    }
    return cache.get(index)!;
  }, [asset]);
  const copy = async (value: string, key: string) => {
    setCopyError('');
    try {
      await api.copy(value);
      setCopied(key);
      if (copyTimer.current) clearTimeout(copyTimer.current);
      copyTimer.current = setTimeout(() => setCopied(''), 1800);
    } catch (error) { setCopyError(`复制失败：${errorMessage(error)}`); }
  };

  const viewer = <section className="img-browser" tabIndex={0} onKeyDown={keyboard} onPointerDown={event => { if (!(event.target as Element).closest('button, input, a, summary')) event.currentTarget.focus({ preventScroll: true }); }} aria-label="IMG 帧浏览，左右方向键切换帧">
    <div className="img-file-name" title={asset.innerPath || asset.path}>{name(asset.innerPath || asset.path)}</div>
    {infoError ? <div className="img-canvas checkerboard"><div className="img-status error-text" role="alert"><p>无法打开 IMG</p><p>{infoError}</p><button className="secondary-button" onClick={() => setInfoRetry(value => value + 1)}><RefreshCw size={14}/>重试</button></div></div>
      : !info ? <div className="img-canvas checkerboard"><div className="img-status" role="status"><LoaderCircle size={20} className="spin"/><p>正在打开 IMG…</p></div></div>
      : !count ? <div className="img-canvas checkerboard"><div className="img-status">该 IMG 没有帧</div></div>
      : <FrameCanvas frame={preview} meta={meta} bounds={bounds} zoom={zoom} error={frameError?.index === current ? frameError.message : ''} onRetry={() => setRetry(value => value + 1)}/>}
    <div className="img-view-tools"><span className="num">{preview ? `${preview.width} × ${preview.height} px` : meta ? `${meta.width} × ${meta.height} px` : '原始资源预览'}</span><div><button aria-pressed={zoom === 'fit'} onClick={() => setZoom('fit')}>适应窗口</button><button aria-pressed={zoom === 'actual'} onClick={() => setZoom('actual')}>1:1</button></div></div>
    {info && count > 0 && <>
      <form className="img-frame-navigation" onSubmit={event => {
        event.preventDefault();
        const index = parseFrame(input, count);
        if (index === null) { setJumpError(`请输入 0–${count - 1} 之间的整数帧号`); return; }
        setJumpError(''); setCurrent(index);
      }}>
        <button type="button" className="secondary-button" disabled={current === 0} onClick={() => move(current - 1)} title="上一帧（←）"><ArrowLeft size={14}/><span>上一帧</span></button>
        <label>帧号<input aria-label="帧号输入" inputMode="numeric" value={input} onChange={event => { setInput(event.target.value); setJumpError(''); }} aria-invalid={Boolean(jumpError)} title="输入帧号后按回车跳转"/></label>
        <button type="button" className="secondary-button" disabled={current === count - 1} onClick={() => move(current + 1)} title="下一帧（→）"><span>下一帧</span><ArrowRight size={14}/></button>
        <button type="submit" className="img-jump-submit">跳转</button>
      </form>
      {jumpError && <p className="img-inline-error error-text" role="alert">{jumpError}</p>}
      <div className="img-frame-count"><span>共 {new Intl.NumberFormat('zh-CN').format(count)} 帧 · 编号 0–{count - 1}</span><span className="num" aria-live="polite">当前帧 {current}</span></div>
      <ThumbnailStrip info={info} current={current} hit={initialFrame} onSelect={move} load={loadThumbnail}/>
      <div className="img-hit-row"><span>{hit ? '命中帧' : '定位帧'}：<span className="num">{initialFrame}</span></span><button className="text-button" disabled={current === initialFrame || initialFrame >= count} onClick={() => move(initialFrame)}>{hit ? '回到命中帧' : '回到定位帧'}</button></div>
      {meta?.linkTo != null && <p className="img-frame-note">链接帧 · 引用帧 {meta.linkTo}</p>}
      {notice && <p className="img-frame-note" role="status">{notice}</p>}
    </>}
  </section>;

  const provenance = <><details className="img-provenance"><summary>资源来源{hit ? '与命中相似度' : ''}</summary><div className="resource-location">
    <div className="location-item"><span>{isImg ? 'NPK 文件' : '源文件'}</span><p title={asset.path}>{asset.path}</p><button className="icon-button small" title="复制文件路径" aria-label="复制文件路径" onClick={() => void copy(asset.path, 'path')}>{copied === 'path' ? <Check size={14}/> : <Copy size={14}/>}</button></div>
    {isImg && <><div className="location-item"><span>IMG 路径</span><p title={asset.innerPath!}>{asset.innerPath}</p><button className="icon-button small" title="复制 IMG 路径" aria-label="复制 IMG 路径" onClick={() => void copy(asset.innerPath!, 'inner')}>{copied === 'inner' ? <Check size={14}/> : <Copy size={14}/>}</button></div><div className="location-item frame"><span>当前帧号</span><p className="num">{current}</p></div></>}
  </div>{hit && <div className="match-details"><h3>{isImg ? `命中帧 ${initialFrame} 的相似度` : '检索命中相似度'}</h3><div><span>综合相似度</span><strong className="num">{hit.score.toFixed(3)}</strong></div>{hit.semanticScore != null && <div><span>语义特征</span><span className="num">{hit.semanticScore.toFixed(3)}</span></div>}{hit.visualScore != null && <div><span>视觉特征</span><span className="num">{hit.visualScore.toFixed(3)}</span></div>}{hit.colorScore != null && <div><span>颜色特征</span><span className="num">{hit.colorScore.toFixed(3)}</span></div>}<p>分数属于原检索命中，不代表识别置信度。</p></div>}</details>
    <button className="secondary-button copy-source" onClick={() => void copy(frameSource(asset, isImg ? current : null), `frame-${current}`)}>{copied === `frame-${current}` ? <Check size={15}/> : <Copy size={15}/>}<span>{copied === `frame-${current}` ? '来源已复制' : isImg ? '复制当前帧完整来源' : '复制完整来源'}</span></button>
    {copyError && <p className="img-inline-error error-text" role="alert">{copyError}</p>}</>;

  return <aside className="detail-panel has-asset" aria-label={isImg ? 'IMG 浏览器' : '素材详情'}>
    <button className="detail-back text-button" onClick={onBack}><ArrowLeft size={15}/>返回检索结果</button>
    <div className="detail-heading"><h2>{isImg ? 'IMG 浏览器' : '素材详情'}</h2>{isImg && <button className="text-button" onClick={() => setExpanded(true)} aria-label="展开 IMG 浏览器"><Maximize2 size={14}/>展开</button>}</div>
    {isImg ? !expanded && <>{viewer}{provenance}</> : <><div className="detail-preview checkerboard">{asset.thumbnail ? <img src={asset.thumbnail} alt={name(asset.path)}/> : <FileImage size={36}/>}</div><div className="detail-body"><div className="detail-name"><h3>{name(asset.path)}</h3><span>本地图片</span></div><div className="dimension-line"><span className="num">{asset.width} × {asset.height} px</span><span>静态图片</span></div>{provenance}</div></>}
    <dialog ref={dialog} className="img-expanded-dialog" aria-labelledby="img-expanded-title" onKeyDown={keyboard} onClose={() => setExpanded(false)}><div className="img-expanded-heading"><h2 id="img-expanded-title">IMG 浏览器</h2><button className="icon-button" aria-label="关闭大图浏览" onClick={() => setExpanded(false)} autoFocus><X size={20}/></button></div>{expanded && <div className="img-expanded-content">{viewer}<div className="img-expanded-source">{provenance}</div></div>}</dialog>
  </aside>;
}

function FrameCanvas({ frame, meta, bounds, zoom, error, onRetry }: { frame: ImgFrame | null; meta?: ImgFrameInfo; bounds: ReturnType<typeof imgBounds>; zoom: 'fit' | 'actual'; error: string; onRetry: () => void }) {
  const viewport = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState({ width: 1, height: 1 });
  useEffect(() => {
    const element = viewport.current;
    if (!element) return;
    const update = () => setSize({ width: Math.max(1, element.clientWidth - 24), height: Math.max(1, element.clientHeight - 24) });
    update();
    const observer = new ResizeObserver(update);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  const scale = zoom === 'actual' ? 1 : Math.min(size.width / bounds.width, size.height / bounds.height);
  return <div ref={viewport} className={`img-canvas checkerboard ${zoom === 'actual' ? 'is-actual' : ''}`} aria-busy={!frame && !error}>
    {error ? <div className="img-status error-text" role="alert"><p>该帧读取失败，可继续浏览其他帧。</p><p>{error}</p><button className="secondary-button" onClick={onRetry}><RefreshCw size={14}/>重试当前帧</button></div>
      : !frame ? <div className="img-status" role="status"><LoaderCircle className="spin" size={20}/><p>正在读取帧…</p></div>
      : frame.empty ? <div className="img-status" role="status">透明帧</div>
      : <div className="img-canvas-scroll"><div className="img-frame-footprint" style={{ width: bounds.width * scale, height: bounds.height * scale }}><div className="img-frame-surface" style={{ width: bounds.width, height: bounds.height, transform: `scale(${scale})` }}><img src={frame.image} alt={`当前帧 ${frame.frameIndex}`} width={frame.width} height={frame.height} style={{ left: (meta?.offsetX ?? 0) - bounds.x, top: (meta?.offsetY ?? 0) - bounds.y }}/></div></div></div>}
  </div>;
}

function ThumbnailStrip({ info, current, hit, onSelect, load }: { info: ImgInfo; current: number; hit: number; onSelect: (index: number) => void; load: (index: number) => Promise<ImgFrame> }) {
  const strip = useRef<HTMLDivElement>(null);
  const [range, setRange] = useState({ start: Math.max(0, current - 2), end: Math.min(info.frameCount, current + 6) });
  const updateRange = useCallback(() => {
    const element = strip.current;
    if (element) setRange({ start: Math.max(0, Math.floor(element.scrollLeft / THUMB_STEP) - 2), end: Math.min(info.frameCount, Math.ceil((element.scrollLeft + element.clientWidth) / THUMB_STEP) + 2) });
  }, [info.frameCount]);
  useEffect(() => {
    const element = strip.current;
    if (!element) return;
    const left = current * THUMB_STEP;
    if (left < element.scrollLeft || left + THUMB_STEP > element.scrollLeft + element.clientWidth) element.scrollLeft = Math.max(0, left - (element.clientWidth - THUMB_STEP) / 2);
    updateRange();
  }, [current, updateRange]);
  useEffect(() => {
    if (!strip.current) return;
    const observer = new ResizeObserver(updateRange);
    observer.observe(strip.current);
    return () => observer.disconnect();
  }, [updateRange]);
  return <div className="img-thumbnail-strip" ref={strip} onScroll={updateRange} aria-label="IMG 帧缩略图，可横向滚动"><div className="img-thumbnail-track" style={{ width: Math.max(0, info.frameCount * THUMB_STEP - 8) }}>
    {info.frames.slice(range.start, range.end).map(meta => <Thumbnail key={meta.index} meta={meta} current={current === meta.index} hit={hit === meta.index} onSelect={onSelect} load={load}/>)}
  </div></div>;
}

function Thumbnail({ meta, current, hit, onSelect, load }: { meta: ImgFrameInfo; current: boolean; hit: boolean; onSelect: (index: number) => void; load: (index: number) => Promise<ImgFrame> }) {
  const [frame, setFrame] = useState<ImgFrame | null>(null);
  const [error, setError] = useState(meta.error || '');
  useEffect(() => {
    if (meta.error) return;
    let active = true;
    void load(meta.index).then(value => { if (active) setFrame(value); }).catch(reason => { if (active) setError(errorMessage(reason)); });
    return () => { active = false; };
  }, [meta, load]);
  return <button className={`img-thumbnail ${current ? 'is-current' : ''}`} style={{ left: meta.index * THUMB_STEP }} aria-label={`查看帧 ${meta.index}${hit ? '，命中帧' : ''}`} aria-current={current ? 'true' : undefined} onClick={() => onSelect(meta.index)} title={error || `帧 ${meta.index}${hit ? ' · 命中' : ''}`}><span className="img-thumbnail-picture checkerboard">{error ? <X size={16}/> : frame ? frame.empty ? <span className="img-thumb-empty">透明</span> : <img src={frame.image} alt=""/> : <LoaderCircle size={15} className="spin"/>}</span><span className="img-thumb-label"><span className="num">{meta.index}</span>{hit && <span>命中</span>}</span></button>;
}
