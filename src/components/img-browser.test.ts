import { expect, test } from 'vitest';
import * as browser from './img-browser';

test('frame navigation uses original zero-based indices and stops at both ends', () => {
  expect(browser).toHaveProperty('boundedFrame');
  expect(browser.boundedFrame(-1, 280)).toBe(0);
  expect(browser.boundedFrame(280, 280)).toBe(279);
  expect(browser.boundedFrame(127, 280)).toBe(127);
  expect(browser.boundedFrame(0, 0)).toBeNull();
});

test('direct frame jumps reject decimals, empty input and out-of-range numbers', () => {
  expect(browser).toHaveProperty('parseFrame');
  expect(browser.parseFrame('0', 280)).toBe(0);
  expect(browser.parseFrame('279', 280)).toBe(279);
  for (const value of ['', ' ', '-1', '280', '12.5', '1e2', 'abc']) expect(browser.parseFrame(value, 280)).toBeNull();
});

test('copying a browsed neighbor uses its frame instead of the original search hit', () => {
  expect(browser).toHaveProperty('frameSource');
  expect(browser.frameSource({ path: 'E:/sprite.NPK', innerPath: 'character/test.img' }, 0))
    .toBe('E:/sprite.NPK\ncharacter/test.img\n帧 0');
  expect(browser.frameSource({ path: 'E:/picture.png', innerPath: null }, null)).toBe('E:/picture.png');
});

test('frame previews share one canvas so offsets and scale remain stable while browsing', () => {
  expect(browser).toHaveProperty('imgBounds');
  expect(browser.imgBounds([
    { width: 20, height: 30, canvasWidth: 100, canvasHeight: 90, offsetX: -4, offsetY: 12 },
    { width: 10, height: 10, canvasWidth: 100, canvasHeight: 90, offsetX: 95, offsetY: -2 },
  ])).toEqual({ x: -4, y: -2, width: 109, height: 92 });
});
