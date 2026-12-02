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
    const preview = { root: 'E:/DNF/ImagePacks2', totalNpk: 3, defaultExcludedNpk: 1, partialExcludedNpk: 1, defaultExcludedImg: 4, selectedExclusions: ['extra.NPK'], items: [] };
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
    await api.startTraining('E:/DNF', undefined, { playerAvatar: false, playerWeapon: false });
    await api.startTraining('E:/DNF', ['extra.NPK'], { playerAvatar: true, playerWeapon: false });
    await api.startTraining('E:/DNF');
    expect(fetcher.mock.calls.map(call => JSON.parse(String(call[1]?.body)))).toEqual([
      { path: 'E:/DNF', defaultRules: { playerAvatar: false, playerWeapon: false } },
      { path: 'E:/DNF', excludedNpks: ['extra.NPK'], defaultRules: { playerAvatar: true, playerWeapon: false } },
      { path: 'E:/DNF' },
    ]);
  });
});
