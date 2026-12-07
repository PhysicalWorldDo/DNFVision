import { afterEach, describe, expect, it, vi } from 'vitest';
import { api } from './api';

afterEach(() => vi.restoreAllMocks());

describe('browser bridge uses the real Rust API', () => {
  it('loads the actual library status', async () => {
    const snapshot = { assetCount: 0, model: { ready: false, name: 'SigLIP 2', message: '未安装', path: null }, dataDir: 'E:/data', libraryRoots: [] };
    const fetcher = vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(JSON.stringify(snapshot)));
    expect(await api.status()).toEqual(snapshot);
    expect(fetcher.mock.calls[0][0]).toBe('/api/status');
  });

  it('removes a source through Rust and returns the persisted library status', async () => {
    const snapshot = { assetCount: 0, model: { ready: false, name: 'SigLIP 2', message: '未安装', path: null }, dataDir: 'E:/data', libraryRoots: [] };
    const fetcher = vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(JSON.stringify(snapshot)));
    expect(api).toHaveProperty('removeSource');
    expect(await api.removeSource('E:/DNF/ImagePacks2')).toEqual(snapshot);
    expect(fetcher.mock.calls[0][0]).toBe('/api/sources/remove');
    expect(JSON.parse(String(fetcher.mock.calls[0][1]?.body))).toEqual({ path: 'E:/DNF/ImagePacks2' });
  });

  it('binds a material directory to the available index without importing it', async () => {
    const snapshot = { assetCount: 168130, indexAvailable: true, model: { ready: true, name: 'SigLIP 2', message: '已就绪', path: 'E:/models' }, dataDir: 'E:/data', libraryRoots: ['E:/DNF/ImagePacks2'] };
    const fetcher = vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(JSON.stringify(snapshot)));
    expect(api).toHaveProperty('bindSource');
    expect(await api.bindSource('E:/DNF/ImagePacks2')).toEqual(snapshot);
    expect(fetcher).toHaveBeenCalledTimes(1);
    expect(fetcher.mock.calls[0][0]).toBe('/api/sources/bind');
    expect(JSON.parse(String(fetcher.mock.calls[0][1]?.body))).toEqual({ path: 'E:/DNF/ImagePacks2' });
  });

  it('reports an invalid source directory without falling back to import or training', async () => {
    const fetcher = vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(JSON.stringify({ error: '素材来源目录不存在' }), { status: 400 }));
    expect(api).toHaveProperty('bindSource');
    await expect(api.bindSource('E:/other')).rejects.toThrow('素材来源目录不存在');
    expect(fetcher).toHaveBeenCalledTimes(1);
    expect(fetcher.mock.calls[0][0]).toBe('/api/sources/bind');
  });

  it('accepts a bound source with missing NPK warnings while preserving its available index', async () => {
    const snapshot = { assetCount: 42, indexAvailable: true, missingNpks: ['sprite_missing.NPK', 'nested/optional.NPK'], model: { ready: true, name: 'SigLIP 2', message: '已就绪', path: 'E:/models' }, dataDir: 'E:/data', libraryRoots: ['E:/DNF/ImagePacks2'] };
    const fetcher = vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(JSON.stringify(snapshot)));
    expect(await api.bindSource('E:/DNF/ImagePacks2')).toEqual(snapshot);
    expect(fetcher).toHaveBeenCalledTimes(1);
    expect(fetcher.mock.calls[0][0]).toBe('/api/sources/bind');
  });

  it('accepts version mismatch warnings and clears them after a compatible rebind without rebuilding', async () => {
    const snapshot = { assetCount: 42, indexAvailable: true, missingNpks: [], mismatchedNpks: ['nested/changed.NPK'], model: { ready: true, name: 'SigLIP 2', message: '已就绪', path: 'E:/models' }, dataDir: 'E:/data', libraryRoots: ['E:/DNF/ImagePacks2'] };
    const compatible = { ...snapshot, mismatchedNpks: [] };
    const fetcher = vi.spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(new Response(JSON.stringify(snapshot)))
      .mockResolvedValueOnce(new Response(JSON.stringify(compatible)));
    expect(await api.bindSource('E:/DNF/ImagePacks2')).toEqual(snapshot);
    expect(await api.bindSource('E:/DNF/ImagePacks2')).toEqual(compatible);
    expect(fetcher.mock.calls.map(call => call[0])).toEqual(['/api/sources/bind', '/api/sources/bind']);
  });

  it('preserves a legacy content identity notice separately from mismatched NPKs', async () => {
    const snapshot = { assetCount: 42, indexAvailable: true, missingNpks: [], mismatchedNpks: [], unverifiedNpks: ['legacy.NPK'], model: { ready: true, name: 'SigLIP 2', message: '已就绪', path: 'E:/models' }, dataDir: 'E:/data', libraryRoots: ['E:/DNF/ImagePacks2'] };
    vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(JSON.stringify(snapshot)));
    const bound = await api.bindSource('E:/DNF/ImagePacks2');
    expect(bound.unverifiedNpks).toEqual(['legacy.NPK']);
    expect(bound.mismatchedNpks).toEqual([]);
  });

  it('keeps source removal errors visible to the caller', async () => {
    vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(JSON.stringify({ error: '训练或导入任务正在运行' }), { status: 400 }));
    expect(api).toHaveProperty('removeSource');
    await expect(api.removeSource('E:/DNF/ImagePacks2')).rejects.toThrow('训练或导入任务正在运行');
  });

  it('propagates engine errors instead of showing invented results', async () => {
    vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(JSON.stringify({ error: '查询图片不存在' }), { status: 400 }));
    await expect(api.search({ kind: 'image', imagePath: 'E:/missing.png', limit: 20, colorWeight: 0.2 })).rejects.toThrow('查询图片不存在');
  });

  it('sends screenshot bytes to Rust for validation and storage', async () => {
    const fetcher = vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(JSON.stringify('E:/data/queries/query.png')));
    const file = new File([new Uint8Array([137, 80, 78, 71])], 'screenshot.png', { type: 'image/png' });
    expect(await api.uploadImage(file)).toBe('E:/data/queries/query.png');
    expect(fetcher.mock.calls[0][0]).toBe('/api/upload');
    expect(JSON.parse(String(fetcher.mock.calls[0][1]?.body))).toEqual({ data: 'iVBORw==' });
  });

  it('starts optional training through the Rust backend', async () => {
    const job = { running: true, kind: 'training', phase: 'catalog', progress: { processed: 0, total: 0, current: '' }, report: null, compact: null, error: null, cancelled: false };
    const fetcher = vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(JSON.stringify(job)));
    expect(await api.startTraining('E:/DNF/ImagePacks2')).toEqual(job);
    expect(fetcher.mock.calls[0][0]).toBe('/api/training');
    expect(JSON.parse(String(fetcher.mock.calls[0][1]?.body))).toEqual({ path: 'E:/DNF/ImagePacks2' });
  });

  it('previews actual default and saved NPK exclusions without starting training', async () => {
    const preview = { root: 'E:/DNF/ImagePacks2', totalNpk: 1, defaultExcludedNpk: 1, partialExcludedNpk: 0, defaultExcludedImg: 4, selectedExclusions: ['custom.NPK'], items: [{ relativePath: 'custom.NPK', officialNpk: false, imgTotal: 4, defaultExcludedImg: 4, defaultExcluded: true, defaultReasons: ['非官方 NPK'], error: null, avatarNpk: false, avatarExcludedImg: 0, weaponExcludedImg: 0, bothExcludedImg: 0 }], defaultRules: { playerAvatar: true, playerWeapon: true, officialOnly: true } };
    const fetcher = vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(JSON.stringify(preview)));
    expect(await api.previewTrainingExclusions('E:/DNF/ImagePacks2')).toEqual(preview);
    expect(fetcher.mock.calls[0][0]).toBe('/api/training/exclusions');
    expect(JSON.parse(String(fetcher.mock.calls[0][1]?.body))).toEqual({ path: 'E:/DNF/ImagePacks2' });
  });

  it('distinguishes explicit empty custom exclusions from retaining saved rules', async () => {
    const fetcher = vi.spyOn(globalThis, 'fetch').mockImplementation(async () => new Response('{}'));
    await api.startTraining('E:/DNF', ['extra.NPK']);
    await api.startTraining('E:/DNF', []);
    await api.startTraining('E:/DNF');
    expect(fetcher.mock.calls.map(call => JSON.parse(String(call[1]?.body)))).toEqual([
      { path: 'E:/DNF', excludedNpks: ['extra.NPK'] },
      { path: 'E:/DNF', excludedNpks: [] },
      { path: 'E:/DNF' },
    ]);
  });

  it('sends explicit false default rules without replacing omitted saved settings', async () => {
    const fetcher = vi.spyOn(globalThis, 'fetch').mockImplementation(async () => new Response('{}'));
    await api.startTraining('E:/DNF', undefined, { playerAvatar: false, playerWeapon: false, officialOnly: false });
    await api.startTraining('E:/DNF', ['extra.NPK'], { playerAvatar: true, playerWeapon: false, officialOnly: true });
    await api.startTraining('E:/DNF');
    expect(fetcher.mock.calls.map(call => JSON.parse(String(call[1]?.body)))).toEqual([
      { path: 'E:/DNF', defaultRules: { playerAvatar: false, playerWeapon: false, officialOnly: false } },
      { path: 'E:/DNF', excludedNpks: ['extra.NPK'], defaultRules: { playerAvatar: true, playerWeapon: false, officialOnly: true } },
      { path: 'E:/DNF' },
    ]);
  });
});
