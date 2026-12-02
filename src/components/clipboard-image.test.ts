import { expect, test, vi } from 'vitest';
import { imageFromClipboard } from './clipboard-image';

const png = (name: string) => new File([new Uint8Array([137, 80, 78, 71])], name, { type: 'image/png' });

test('reads an image clipboard item when the files list is empty', () => {
  const image = png('clipboard.png');
  expect(imageFromClipboard({
    items: [{ kind: 'file', type: 'image/png', getAsFile: () => image }],
    files: [],
  })).toBe(image);
});

test('prefers the image item over the files fallback', () => {
  const itemImage = png('item.png');
  const fallbackImage = png('fallback.png');
  expect(imageFromClipboard({
    items: [{ kind: 'file', type: 'image/png', getAsFile: () => itemImage }],
    files: [fallbackImage],
  })).toBe(itemImage);
});

test('falls back to image files when an image item is empty', () => {
  const image = png('fallback.png');
  const text = new File(['ordinary text'], 'note.txt', { type: 'text/plain' });
  expect(imageFromClipboard({
    items: [null, { kind: 'file', type: 'image/png', getAsFile: () => null }],
    files: [text, image],
  })).toBe(image);
  expect(imageFromClipboard({ files: [image] })).toBe(image);
});

test('leaves plain text and missing or empty clipboard data alone', () => {
  const getAsFile = vi.fn(() => null);
  expect(imageFromClipboard({
    items: [{ kind: 'string', type: 'text/plain', getAsFile }],
    files: [],
  })).toBeNull();
  expect(getAsFile).not.toHaveBeenCalled();
  expect(imageFromClipboard(null)).toBeNull();
  expect(imageFromClipboard(undefined)).toBeNull();
  expect(imageFromClipboard({ items: [null], files: [] })).toBeNull();
});
