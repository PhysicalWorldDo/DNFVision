import { useMemo, useState } from 'react';
import { ChevronLeft, ChevronRight, ListFilter, LoaderCircle, RefreshCw, Search } from 'lucide-react';
import type { DefaultExclusionRules, NpkExclusionPreview } from '../api';

interface Props {
  preview: NpkExclusionPreview | null; selected: string[]; busy: boolean;
  loading: boolean; error: string; dirty: boolean; canLoad: boolean;
  onLoad: () => void; onSelect: (paths: string[]) => void;
  rules: DefaultExclusionRules; onRulesChange: (rules: DefaultExclusionRules) => void;
}

const number = new Intl.NumberFormat('zh-CN');
const pageSize = 100;

export default function NpkExclusionList({ preview: rawPreview, selected, rules, busy, loading, error, dirty, canLoad, onLoad, onSelect, onRulesChange }: Props) {
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState('all');
  const [page, setPage] = useState(0);
  const selection = useMemo(() => new Set(selected), [selected]);
  const preview = useMemo(() => {
    if (!rawPreview) return null;
    const items = rawPreview.items.map(item => {
      if (rules.officialOnly && !item.officialNpk) {
        return { ...item, defaultExcludedImg: item.imgTotal, defaultExcluded: true, defaultReasons: ['非官方 NPK'] };
      }
      const count = (rules.playerAvatar ? item.avatarExcludedImg : 0) + (rules.playerWeapon ? item.weaponExcludedImg : 0) - (rules.playerAvatar && rules.playerWeapon ? item.bothExcludedImg : 0);
      return {
        ...item, defaultExcludedImg: count,
        defaultExcluded: (rules.playerAvatar && item.avatarNpk) || (item.imgTotal > 0 && count === item.imgTotal),
        defaultReasons: [rules.playerAvatar && (item.avatarNpk || item.avatarExcludedImg > 0) ? '玩家时装' : '', rules.playerWeapon && item.weaponExcludedImg > 0 ? '玩家武器' : ''].filter(Boolean),
      };
    });
    return {
      ...rawPreview, items,
      defaultExcludedNpk: items.filter(item => item.defaultExcluded).length,
      partialExcludedNpk: items.filter(item => !item.defaultExcluded && item.defaultExcludedImg > 0).length,
      defaultExcludedImg: items.reduce((sum, item) => sum + item.defaultExcludedImg, 0),
    };
  }, [rawPreview, rules.playerAvatar, rules.playerWeapon, rules.officialOnly]);
  const filtered = useMemo(() => {
    const search = query.trim().toLowerCase();
    return preview?.items.filter(item => {
      if (search && !item.relativePath.toLowerCase().includes(search)) return false;
      if (filter === 'default') return item.defaultExcluded || item.defaultExcludedImg > 0;
      if (filter === 'manual') return selection.has(item.relativePath);
      if (filter === 'retained') return !item.defaultExcluded && !selection.has(item.relativePath);
      if (filter === 'error') return Boolean(item.error);
      return true;
    }) || [];
  }, [preview, query, filter, selection]);
  const pages = Math.max(1, Math.ceil(filtered.length / pageSize));
  const currentPage = Math.min(page, pages - 1);
  const rows = filtered.slice(currentPage * pageSize, (currentPage + 1) * pageSize);
  const disabled = busy || loading;
  return <section className="npk-exclusions" aria-label="NPK 建库排除规则">
    <div className="npk-exclusion-heading"><div><h3>默认排除规则</h3><p>新库默认仅训练官方 NPK，并排除玩家时装和玩家武器，各规则可分别取消。仅影响索引，不会删除原始文件。</p></div><button type="button" className="secondary-button" disabled={!canLoad || disabled} onClick={onLoad}>{loading ? <LoaderCircle size={15} className="spin"/> : preview ? <RefreshCw size={15}/> : <ListFilter size={15}/>}<span>{loading ? '正在读取 NPK 目录' : preview ? '刷新 NPK 清单' : '读取 NPK 清单'}</span></button></div>
    <div className="npk-default-rules"><label><input type="checkbox" aria-label="仅训练官方 NPK" checked={rules.officialOnly} disabled={disabled} onChange={event => onRulesChange({ ...rules, officialOnly: event.target.checked })}/>仅训练官方 NPK</label><label><input type="checkbox" aria-label="排除玩家时装" checked={rules.playerAvatar} disabled={disabled} onChange={event => onRulesChange({ ...rules, playerAvatar: event.target.checked })}/>玩家时装</label><label><input type="checkbox" aria-label="排除玩家武器" checked={rules.playerWeapon} disabled={disabled} onChange={event => onRulesChange({ ...rules, playerWeapon: event.target.checked })}/>玩家武器</label><span>保留怪物武器</span></div>
    <p className="npk-exclusion-note">官方 NPK 指 sprite.NPK 和 sprite_*.NPK，文件名不分大小写。取消勾选可纳入其他 NPK。</p>
    {!preview && !loading && <p className="npk-exclusion-note">读取清单后显示该目录已保存的设置及实际命中名单。未修改开关时沿用已保存规则；开关更改会在开始建库时应用。其他 NPK 可在清单中自选整包排除。</p>}
    {loading && <p className="npk-exclusion-note" role="status">只读扫描 NPK 目录和 IMG 名单，不解码图片，不启动建库。</p>}
    {error && <p className="inline-error" role="alert">{error}</p>}
    {preview && <>
      <dl className="npk-exclusion-counts"><div><dt>发现 NPK</dt><dd>{number.format(preview.totalNpk)}</dd></div><div><dt>默认整包排除</dt><dd>{number.format(preview.defaultExcludedNpk)}</dd></div><div><dt>默认部分 IMG 排除</dt><dd>{number.format(preview.partialExcludedNpk)} 包</dd></div><div><dt>自选整包排除</dt><dd>{number.format(selected.length)}</dd></div></dl>
      <div className="npk-exclusion-toolbar"><label className="npk-filter-search"><Search size={15}/><input type="search" aria-label="搜索 NPK 名称或路径" value={query} placeholder="搜索 NPK 名称或相对路径" onChange={event => { setQuery(event.target.value); setPage(0); }}/></label><select aria-label="筛选 NPK 排除状态" value={filter} onChange={event => { setFilter(event.target.value); setPage(0); }}><option value="all">全部 NPK</option><option value="default">默认规则命中</option><option value="manual">自选排除</option><option value="retained">保留建库</option><option value="error">读取失败</option></select><button className="text-button" type="button" disabled={disabled || selected.length === 0} onClick={() => onSelect([])}>清空自选</button></div>
      <div className="npk-exclusion-list" aria-label="实际 NPK 排除清单">
        {rows.map(item => {
          const manual = selection.has(item.relativePath);
          const decision = item.defaultExcluded ? '默认整包排除' : manual ? '自选整包排除' : item.defaultExcludedImg > 0 ? `默认排除 ${number.format(item.defaultExcludedImg)} / ${number.format(item.imgTotal)} IMG，其余保留` : item.error ? '目录读取失败' : '保留建库';
          return <label className={`npk-exclusion-row ${item.defaultExcluded || manual ? 'is-excluded' : ''}`} key={item.relativePath}>
            <input type="checkbox" aria-label={`排除 ${item.relativePath}`} disabled={disabled || item.defaultExcluded} checked={item.defaultExcluded || manual} onChange={event => { const next = new Set(selection); if (event.target.checked) next.add(item.relativePath); else next.delete(item.relativePath); onSelect([...next].sort()); }}/>
            <span className="npk-exclusion-file"><strong title={item.relativePath}>{item.relativePath}</strong><small>{item.defaultReasons.length > 0 ? `默认规则：${item.defaultReasons.join('、')} · ` : ''}{item.error && item.imgTotal === 0 ? 'IMG 数量未知' : `${number.format(item.imgTotal)} IMG`}</small>{item.error && <small className="error-text">读取失败：{item.error}</small>}</span>
            <span className="npk-exclusion-decision">{decision}</span>
          </label>;
        })}
        {rows.length === 0 && <p className="empty-line">{query || filter !== 'all' ? '没有符合筛选条件的 NPK。' : '该目录没有 NPK 文件。'}</p>}
      </div>
      <div className="npk-exclusion-bottom"><p>{dirty ? '规则已更改，开始建库时生效。' : '排除规则随素材库保存，开始建库时应用。'}默认规则共排除 {number.format(preview.defaultExcludedImg)} 个 IMG。</p><div className="npk-pagination"><span>{number.format(filtered.length)} 项 · 第 {currentPage + 1} / {pages} 页</span><button className="icon-button" type="button" aria-label="上一页 NPK" disabled={currentPage === 0} onClick={() => setPage(currentPage - 1)}><ChevronLeft size={16}/></button><button className="icon-button" type="button" aria-label="下一页 NPK" disabled={currentPage + 1 >= pages} onClick={() => setPage(currentPage + 1)}><ChevronRight size={16}/></button></div></div>
    </>}
  </section>;
}
