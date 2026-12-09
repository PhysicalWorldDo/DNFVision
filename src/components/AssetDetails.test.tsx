import { renderToStaticMarkup } from 'react-dom/server';
import { expect, test } from 'vitest';
import type { Asset, SearchHit } from '../api';
import AssetDetails from './AssetDetails';

const asset: Asset = { id: 'hit', path: 'E:/sprite.NPK', source: 'npk', innerPath: 'character/test.img', frameIndex: 0, width: 20, height: 30, thumbnail: 'data:old-thumbnail', tags: [] };

test('the empty inspector invites selecting an IMG without invented frames', () => {
  const markup = renderToStaticMarkup(<AssetDetails asset={null} hit={null} onBack={() => {}}/>);
  expect(markup).toContain('IMG 浏览器');
  expect(markup).toContain('选择一帧素材');
  expect(markup).not.toContain('下一帧');
});

test('opening a result loads original pixels and identifies scores as belonging to the original hit', () => {
  const hit: SearchHit = { asset, score: 0.9, semanticScore: null, visualScore: null, colorScore: null };
  const markup = renderToStaticMarkup(<AssetDetails asset={asset} hit={hit} onBack={() => {}}/>);
  expect(markup).toContain('正在打开 IMG');
  expect(markup).not.toContain('data:old-thumbnail');
  expect(markup).toContain('命中帧 0 的相似度');
  expect(markup).toContain('复制当前帧完整来源');
});

test('ordinary image assets retain static preview without IMG frame controls', () => {
  const markup = renderToStaticMarkup(<AssetDetails asset={{ ...asset, innerPath: null, frameIndex: null, path: 'E:/picture.png' }} hit={null} onBack={() => {}}/>);
  expect(markup).toContain('data:old-thumbnail');
  expect(markup).toContain('本地图片');
  expect(markup).not.toContain('上一帧');
  expect(markup).not.toContain('帧号输入');
});
