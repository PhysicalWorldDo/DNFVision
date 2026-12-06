import { renderToStaticMarkup } from 'react-dom/server';
import { expect, test } from 'vitest';
import TrainingPage, { trainingPhase } from './TrainingPage';
import type { JobStatus } from '../api';

test('worker progress uses a user-facing build stage', () => {
  expect(trainingPhase('build_worker_0')).toBe('生成图像索引');
});

test('training explains IMG-level reuse and codebook reuse for incremental updates', () => {
  const snapshot = { assetCount: 17, indexAvailable: true, model: { ready: true, name: 'SigLIP 2', message: '已就绪', path: 'E:/models' }, dataDir: 'E:/indexes/materials', libraryRoots: ['E:/materials'] };
  const markup = renderToStaticMarkup(<TrainingPage snapshot={snapshot} job={null} path="E:/materials" busy={false} starting={false} cancelling={false} error="" onPath={() => {}} onChoose={() => {}} onStart={() => {}} onCancel={() => {}} onModel={() => {}}/>);
  expect(markup).toContain('未变 IMG 复用已有索引');
  expect(markup).toContain('新增或变化 IMG 才提取特征');
  expect(markup).toContain('删除 IMG 时移除对应索引');
  expect(markup).toContain('同模型已有检索码本继续复用');
  expect(markup).toContain('首次训练码本至少 256 个有效 IMG');
  expect(markup).not.toContain('使用预训练图像模型提取特征并训练检索码本');
  expect(markup).toMatch(/aria-label="仅训练官方 NPK"[^>]*checked=""/);
});

test('stopped training retains progress and download choices without claiming completion', () => {
  const job: JobStatus = {
    running: false, kind: 'training', phase: 'cancelled', cancelled: true,
    progress: { processed: 17, total: 256, current: 'E:/materials/test.NPK' },
    report: null, error: null,
  };
  const snapshot = { assetCount: 17, model: { ready: true, name: 'SigLIP 2', message: '已就绪', path: 'E:/models' }, dataDir: 'E:/indexes/materials', libraryRoots: ['E:/materials'] };
  const markup = renderToStaticMarkup(<TrainingPage snapshot={snapshot} job={job} path="E:/materials" busy={false} starting={false} cancelling={false} error="" onPath={() => {}} onChoose={() => {}} onStart={() => {}} onCancel={() => {}} onModel={() => {}}/>);
  expect(markup).toContain('建库已停止');
  expect(markup).toContain('继续建库');
  expect(markup).toContain('17 / 256');
  expect(markup).not.toContain('建库完成');
  expect(markup).toContain('vision_model_fp16.onnx');
  expect(markup).toContain('vision_model_quantized.onnx');
  expect(markup).not.toContain('setup-models.ps1');
  expect(markup).toContain('新目录独立建库，保留预建索引');
  expect(markup).toContain('E:/indexes/materials');
  expect(markup).not.toContain('更新当前索引');
});
