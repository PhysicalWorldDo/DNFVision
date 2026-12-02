import { useEffect, useState } from 'react';
import { Copy, Minus, Square, X } from 'lucide-react';
import { api } from '../api';

export default function WindowTitlebar() {
  const [maximized, setMaximized] = useState(false);
  const [error, setError] = useState('');
  const desktop = api.environment === 'desktop';

  useEffect(() => {
    if (!desktop) return;
    let unlisten: (() => void) | undefined;
    let disposed = false;
    void import('@tauri-apps/api/window').then(async ({ getCurrentWindow }) => {
      const window = getCurrentWindow();
      const update = async () => { const value = await window.isMaximized(); if (!disposed) setMaximized(value); };
      await update();
      const stop = await window.onResized(() => { void update(); });
      if (disposed) stop(); else unlisten = stop;
    }).catch(() => setError('窗口状态读取失败'));
    return () => { disposed = true; unlisten?.(); };
  }, [desktop]);

  const action = async (name: 'minimize' | 'toggleMaximize' | 'close' | 'startDragging') => {
    if (!desktop) return;
    try {
      const { getCurrentWindow } = await import('@tauri-apps/api/window');
      const window = getCurrentWindow();
      await window[name]();
      if (name === 'toggleMaximize') setMaximized(await window.isMaximized());
      setError('');
    } catch { setError('窗口操作失败，请重试'); }
  };

  return <header className="window-titlebar" aria-label="窗口标题栏">
    <div className="titlebar-drag" title={desktop ? '拖动窗口，双击最大化或还原' : '浏览器验证：窗口控制仅在桌面版可用'} onMouseDown={event => {
      if (event.button === 0) void action(event.detail === 2 ? 'toggleMaximize' : 'startDragging');
    }}>
      <svg viewBox="0 0 28 28" aria-hidden="true"><path d="M3 5h5l6 16L20 5h5L16 25h-4zM10 3h8v5h-8z" fill="currentColor"/></svg>
      <span>DNFVision <span className="titlebar-subtitle">· 素材识别工作台</span></span>
      {error && <span className="titlebar-error" role="alert">{error}</span>}
    </div>
    <div className="window-controls">
      <button type="button" aria-label="最小化窗口" title={desktop ? '最小化' : '桌面版可用'} disabled={!desktop} onClick={() => void action('minimize')}><Minus size={15}/></button>
      <button type="button" aria-label={maximized ? '还原窗口' : '最大化窗口'} title={desktop ? maximized ? '还原' : '最大化' : '桌面版可用'} disabled={!desktop} onClick={() => void action('toggleMaximize')}>{maximized ? <Copy size={13}/> : <Square size={13}/>}</button>
      <button type="button" className="window-close" aria-label="关闭窗口" title={desktop ? '关闭' : '桌面版可用'} disabled={!desktop} onClick={() => void action('close')}><X size={17}/></button>
    </div>
  </header>;
}
