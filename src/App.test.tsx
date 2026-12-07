import { renderToStaticMarkup } from 'react-dom/server';
import { expect, test } from 'vitest';
import App from './App';
import * as app from './App';

test('missing NPKs are a non-blocking collapsed notice', () => {
  expect(app).toHaveProperty('MissingNpkNotice');
  const markup = renderToStaticMarkup(<app.MissingNpkNotice missingNpks={['sprite_missing.NPK', 'nested/optional.NPK']}/>);
  expect(markup).toContain('缺少 2 个 NPK');
  expect(markup).toContain('已有索引保留，检索将跳过缺失文件');
  expect(markup).toContain('查看缺失的 NPK');
  expect(markup).not.toContain('role="alert"');
  expect(markup).not.toContain('disabled');
  expect(markup).not.toContain('sprite_missing.NPK');
  expect(renderToStaticMarkup(<app.MissingNpkNotice missingNpks={[]}/>)).toBe('');
});

test('size mismatches are non-blocking and listed separately from missing NPKs', () => {
  const mismatchOnly = renderToStaticMarkup(<app.MissingNpkNotice mismatchedNpks={['nested/changed.NPK']}/>);
  expect(mismatchOnly).toContain('大小不匹配 1 个 NPK');
  expect(mismatchOnly).toContain('按 IMG 核验素材，复用兼容 IMG 的现有索引，仅跳过变化或无法读取的 IMG');
  expect(mismatchOnly).not.toContain('IMG／帧');
  expect(mismatchOnly).not.toContain('跳过不兼容资源');
  expect(mismatchOnly).toContain('查看大小不匹配的 NPK');
  expect(mismatchOnly).not.toContain('缺少');
  expect(mismatchOnly).not.toContain('nested/changed.NPK');
  expect(mismatchOnly).not.toContain('role="alert"');
  expect(mismatchOnly).not.toContain('disabled');
  const mixed = renderToStaticMarkup(<app.MissingNpkNotice missingNpks={['missing.NPK']} mismatchedNpks={['changed.NPK']}/>);
  expect(mixed).toContain('缺少 1 个 NPK');
  expect(mixed).toContain('大小不匹配 1 个 NPK');
  expect(mixed.match(/<details/g)).toHaveLength(2);
  expect(renderToStaticMarkup(<app.MissingNpkNotice missingNpks={[]} mismatchedNpks={[]}/>)).toBe('');
});

test('unreadable indexed sizes are distinct from missing packages and size changes', () => {
  const unverified = renderToStaticMarkup(<app.MissingNpkNotice unverifiedNpks={['legacy.NPK']}/>);
  expect(unverified).toContain('1 个 NPK 的文件大小无法确认');
  expect(unverified).toContain('原索引保留，检索时继续按 IMG 核验素材');
  expect(unverified).toContain('查看无法确认大小的 NPK');
  expect(unverified).not.toContain('迁移');
  expect(unverified).not.toContain('版本不匹配');
  expect(unverified).not.toContain('legacy.NPK');
  expect(unverified).not.toContain('role="alert"');
  const mixed = renderToStaticMarkup(<app.MissingNpkNotice missingNpks={['missing.NPK']} mismatchedNpks={['changed.NPK']} unverifiedNpks={['legacy.NPK']}/>);
  expect(mixed).toContain('缺少 1 个 NPK');
  expect(mixed).toContain('大小不匹配 1 个 NPK');
  expect(mixed).toContain('1 个 NPK 的文件大小无法确认');
  expect(mixed.match(/<details/g)).toHaveLength(3);
});

test('workbench offers image selection and paste without text search controls', () => {
  const markup = renderToStaticMarkup(<App/>);
  expect(markup).toContain('Ctrl+V 直接粘贴');
  expect(markup).toContain('查询图片路径');
  expect(markup).not.toContain('文字搜图');
  expect(markup).not.toContain('text-query');
  expect(markup).not.toContain('查询方式');
  expect(markup).not.toContain('图文引擎');
});

test('workbench exposes an integrated titlebar and optional training page', () => {
  const markup = renderToStaticMarkup(<App/>);
  expect(markup).toContain('aria-label="窗口标题栏"');
  expect(markup).toContain('aria-label="最小化窗口"');
  expect(markup).toContain('aria-label="最大化窗口"');
  expect(markup).toContain('aria-label="关闭窗口"');
  expect(markup).toContain('训练与建库');
});
