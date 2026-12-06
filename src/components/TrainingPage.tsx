import { useEffect, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import { Cpu, FolderOpen, LoaderCircle, Play, Square } from 'lucide-react';
import { api } from '../api';
import type { AppSnapshot, DefaultExclusionRules, JobStatus, NpkExclusionPreview } from '../api';
import ModelDownloads from './ModelDownloads';
import NpkExclusionList from './NpkExclusionList';
import { LatestSearch } from './latest-search';

const number = new Intl.NumberFormat('zh-CN');
const newLibraryRules: DefaultExclusionRules = { playerAvatar: true, playerWeapon: true, officialOnly: true };
const phases: Record<string, string> = {
  catalog: '清点 NPK / IMG', catalogue: '清点 NPK / IMG', training_samples: '提取训练样本',
  train: '训练检索码本', pq_training: '训练检索码本', build: '生成图像索引',
  complete: '建库完成', completed: '建库完成', cancelled: '已停止', error: '任务未完成', failed: '任务未完成',
};

export function trainingPhase(phase?: string): string {
  if (phase?.startsWith('build_worker_')) return '生成图像索引';
  return phases[phase || ''] || '准备建库';
}

interface Props {
  snapshot: AppSnapshot | null; job: JobStatus | null; path: string; busy: boolean;
  starting: boolean; cancelling: boolean; error: string;
  onPath: (path: string) => void; onChoose: () => void; onStart: (event: FormEvent, excludedNpks?: string[], defaultRules?: DefaultExclusionRules) => void | Promise<boolean | void>;
  onCancel: () => void; onModel: () => void;
}

export default function TrainingPage({ snapshot, job, path, busy, starting, cancelling, error, onPath, onChoose, onStart, onCancel, onModel }: Props) {
  const currentPath = path.trim();
  const pathRef = useRef(currentPath);
  pathRef.current = currentPath;
  const previewRequest = useRef(new LatestSearch());
  const [plan, setPlan] = useState<{ path: string; preview: NpkExclusionPreview; selected: string[]; dirty: boolean } | null>(null);
  const [ruleChoice, setRuleChoice] = useState<{ path: string; rules: DefaultExclusionRules; dirty: boolean } | null>(null);
  const [loadingPath, setLoadingPath] = useState<string | null>(null);
  const [previewError, setPreviewError] = useState('');
  const currentPlan = plan?.path === currentPath ? plan : null;
  const currentRuleChoice = ruleChoice?.path === currentPath ? ruleChoice : null;
  const effectiveRules = currentRuleChoice?.rules || currentPlan?.preview.defaultRules || newLibraryRules;
  const previewLoading = loadingPath === currentPath;
  useEffect(() => {
    previewRequest.current.invalidate();
    setPlan(null);
    setRuleChoice(null);
    setLoadingPath(null);
    setPreviewError('');
  }, [currentPath]);
  useEffect(() => () => previewRequest.current.invalidate(), []);
  const loadPreview = async () => {
    if (!currentPath || busy || previewLoading) return;
    const requestedPath = currentPath;
    setLoadingPath(requestedPath);
    setPreviewError('');
    await previewRequest.current.run(() => api.previewTrainingExclusions(requestedPath), {
      success: preview => {
        if (pathRef.current !== requestedPath) return;
        const available = new Set(preview.items.map(item => item.relativePath));
        setPlan(previous => ({ path: requestedPath, preview, selected: [...new Set(previous?.path === requestedPath && previous.dirty ? previous.selected : preview.selectedExclusions)].filter(value => available.has(value)), dirty: previous?.path === requestedPath && previous.dirty }));
        setRuleChoice(previous => previous?.path === requestedPath && previous.dirty ? previous : { path: requestedPath, rules: preview.defaultRules, dirty: false });
      },
      error: reason => { if (pathRef.current === requestedPath) setPreviewError(reason instanceof Error ? reason.message : String(reason)); },
      settled: () => { if (pathRef.current === requestedPath) setLoadingPath(null); },
    });
  };
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (previewLoading) return;
    const submittedPath = currentPath;
    const accepted = await onStart(event, currentPlan?.selected, currentRuleChoice?.dirty || currentPlan ? effectiveRules : undefined);
    if (accepted && pathRef.current === submittedPath) {
      setPlan(previous => previous?.path === submittedPath ? { ...previous, dirty: false } : previous);
      setRuleChoice(previous => previous?.path === submittedPath ? { ...previous, dirty: false } : previous);
    }
  };
  const training = job?.kind === 'training' ? job : null;
  const stats = training?.compact;
  const modelReady = Boolean(snapshot?.model.ready);
  const progress = training?.progress;
  const percent = progress?.total ? Math.min(100, progress.processed / progress.total * 100) : 0;
  return <div className="settings-content model-settings training-settings">
    <div className="section-intro"><div><h2>训练与建库</h2><p>已有索引只需绑定素材目录即可识别；本页用于增量更新索引或为新目录建库。</p></div></div>
    <section className="settings-panel training-setup">
      <div className="panel-title"><FolderOpen size={18}/><h3>建立或更新素材索引</h3></div>
      <p>未变 IMG 复用已有索引，新增或变化 IMG 才提取特征；删除 IMG 时移除对应索引。同模型已有检索码本继续复用，不微调图像模型。同目录增量续建，新目录独立建库，保留预建索引。玩家时装和玩家武器按所选规则排除，源文件只读。</p>
      <p className="training-hint path-line" title={snapshot?.dataDir}>当前索引：{snapshot?.dataDir || '等待索引状态…'}</p>
      <div className="training-model"><Cpu size={16}/><span>{snapshot?.model.name || '等待识别引擎'}</span><span className={modelReady ? 'ready-text' : ''}>{modelReady ? '已就绪' : '未加载'}</span><button className="text-button" type="button" onClick={onModel}>配置模型</button></div>
      <form onSubmit={event => void submit(event)}>
        <label htmlFor="training-path">NPK 素材根目录</label>
        <div className="path-input-row"><input id="training-path" value={path} onChange={event => onPath(event.target.value)} disabled={busy} spellCheck={false} placeholder="例如 E:\DNF\ImagePacks2"/><button className="secondary-button" type="button" disabled={busy} onClick={onChoose}>浏览</button></div>
        <div className="form-bottom"><span>IMG 增量更新 · 首次训练码本至少 256 个有效 IMG · 索引上限 1 GB</span><button className="primary-button" disabled={!path.trim() || !modelReady || busy || previewLoading || !snapshot}>{starting ? <LoaderCircle className="spin" size={16}/> : <Play size={16}/>}<span>{starting ? '正在启动' : training?.cancelled || training?.error ? '继续建库' : '开始建库'}</span></button></div>
      </form>
      <NpkExclusionList key={currentPath} preview={currentPlan?.preview || null} selected={currentPlan?.selected || []} rules={effectiveRules} busy={busy} loading={previewLoading} error={previewError} dirty={Boolean(currentPlan?.dirty || currentRuleChoice?.dirty)} canLoad={Boolean(currentPath && snapshot)} onLoad={() => void loadPreview()} onSelect={selected => setPlan(previous => previous?.path === currentPath ? { ...previous, selected, dirty: true } : previous)} onRulesChange={rules => setRuleChoice({ path: currentPath, rules, dirty: true })}/>
      {!modelReady && snapshot && <p className="training-hint">先在识别引擎中加载图像模型，再开始建库。模型下载链接见下方。</p>}
      {error && <p className="inline-error" role="alert">{error}</p>}
    </section>
    {training && <section className="training-progress" aria-label="建库任务" aria-live="polite">
      <div className="inline-between"><h3>{training.running ? cancelling ? '正在停止并保存' : trainingPhase(training.phase) : training.error ? '建库未完成' : training.cancelled ? '建库已停止' : '建库完成'}</h3><span className="num">{number.format(progress?.processed || 0)} / {number.format(progress?.total || 0)}</span></div>
      {training.running && <><progress max="100" value={percent} aria-label="当前阶段建库进度"/><p className="path-line" title={progress?.current}>{progress?.current || '准备当前阶段…'}</p><button type="button" className="secondary-button" disabled={cancelling} onClick={onCancel}><Square size={13}/>{cancelling ? '停止请求已发送' : '停止建库'}</button></>}
      {training.error && <p className="inline-error" role="alert">{training.error}</p>}
      {training.cancelled && <p>已完成的索引保留。使用同一素材目录再次开始即可续建。</p>}
      {stats && <dl className="training-stats">
        <div><dt>NPK</dt><dd>{number.format(stats.npk_catalogued)} / {number.format(stats.npk_total)}</dd></div>
        <div><dt>语义 IMG</dt><dd>{number.format(stats.img_indexed)}</dd></div>
        <div><dt>失败 IMG</dt><dd>{number.format(stats.img_failed)}</dd></div>
        <div><dt>已解码帧</dt><dd>{number.format(stats.frames_decoded)}</dd></div>
        <div><dt>透明帧跳过</dt><dd>{number.format(stats.transparent_frames)}</dd></div>
        <div><dt>索引大小</dt><dd>{(stats.bytes / 1_000_000).toFixed(1)} MB</dd></div>
      </dl>}
    </section>}
    <ModelDownloads/>
  </div>;
}
