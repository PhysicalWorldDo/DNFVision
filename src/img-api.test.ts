import { afterEach, expect, test, vi } from 'vitest';
import { api } from './api';

afterEach(() => vi.restoreAllMocks());

test('opens the selected IMG and requests frame zero from original source, without an index id', async () => {
  const fetcher = vi.spyOn(globalThis, 'fetch').mockImplementation(async () => new Response('{}'));
  expect(api).toHaveProperty('imgInfo');
  expect(api).toHaveProperty('imgFrame');
  const asset = { path: 'E:/sprite.NPK', innerPath: 'character/test.img' };
  await api.imgInfo(asset);
  await api.imgFrame(asset, 0);
  await api.imgFrame(asset, 1, true);
  expect(fetcher.mock.calls.map(call => [call[0], JSON.parse(String(call[1]?.body))])).toEqual([
    ['/api/img/info', { path: asset.path, innerPath: asset.innerPath }],
    ['/api/img/frame', { path: asset.path, innerPath: asset.innerPath, frameIndex: 0, thumbnail: false }],
    ['/api/img/frame', { path: asset.path, innerPath: asset.innerPath, frameIndex: 1, thumbnail: true }],
  ]);
});
