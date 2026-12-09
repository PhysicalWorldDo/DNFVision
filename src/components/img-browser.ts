import type { Asset, ImgFrameInfo } from '../api';

export function boundedFrame(index: number, count: number): number | null {
  return count > 0 ? Math.max(0, Math.min(count - 1, index)) : null;
}

export function parseFrame(value: string, count: number): number | null {
  if (!/^\d+$/.test(value.trim())) return null;
  const index = Number(value);
  return Number.isSafeInteger(index) && index >= 0 && index < count ? index : null;
}

export function frameSource(asset: Pick<Asset, 'path' | 'innerPath'>, frame: number | null): string {
  return [asset.path, asset.innerPath, frame === null ? null : `帧 ${frame}`].filter(value => value !== null && value !== '').join('\n');
}

export function imgBounds(frames: Pick<ImgFrameInfo, 'width' | 'height' | 'canvasWidth' | 'canvasHeight' | 'offsetX' | 'offsetY'>[]) {
  const bounds = frames.reduce((value, frame) => ({
    x: Math.min(value.x, frame.offsetX), y: Math.min(value.y, frame.offsetY),
    right: Math.max(value.right, frame.canvasWidth, frame.offsetX + frame.width),
    bottom: Math.max(value.bottom, frame.canvasHeight, frame.offsetY + frame.height),
  }), { x: 0, y: 0, right: 1, bottom: 1 });
  return { x: bounds.x, y: bounds.y, width: bounds.right - bounds.x, height: bounds.bottom - bounds.y };
}
