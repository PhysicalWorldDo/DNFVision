import { renderToStaticMarkup } from 'react-dom/server';
import { expect, test } from 'vitest';
import App from './App';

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
