import { expect, test } from 'vitest';
import { buildSearchRequest } from './search-request';

test('builds image-only requests with a trimmed path', () => {
  expect(buildSearchRequest(' E:\\query.png ', 60, 0.2)).toEqual({
    kind: 'image', imagePath: 'E:\\query.png', limit: 60, colorWeight: 0.2,
  });
});

test('image retrieval requires a selected or pasted image', () => {
  expect(() => buildSearchRequest('  ', 60, 0.2)).toThrow(/图片/);
});

test('non-finite or out-of-range parameters are rejected', () => {
  expect(() => buildSearchRequest('query.png', 0, 0.2)).toThrow(/数量/);
  expect(() => buildSearchRequest('query.png', 60, Number.NaN)).toThrow(/颜色/);
  expect(() => buildSearchRequest('query.png', 60, 2)).toThrow(/颜色/);
});
