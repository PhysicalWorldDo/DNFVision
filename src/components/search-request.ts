import type { SearchRequest } from '../api';

export function buildSearchRequest(
  imagePath: string,
  limit: number,
  colorWeight: number,
): SearchRequest {
  if (!Number.isInteger(limit) || limit < 1 || limit > 200) {
    throw new Error('返回数量应在 1 到 200 之间');
  }
  if (!Number.isFinite(colorWeight) || colorWeight < 0 || colorWeight > 1) {
    throw new Error('颜色权重应在 0 到 1 之间');
  }
  if (!imagePath.trim()) throw new Error('请先选择或粘贴一张图片');
  return { kind: 'image', imagePath: imagePath.trim(), limit, colorWeight };
}
