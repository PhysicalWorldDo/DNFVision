import { Download, ExternalLink } from 'lucide-react';
import { useState } from 'react';
import { api } from '../api';

const revision = 'ba1f3b0843f24bc5417d38e19c37b287d719b2f4';
const repository = 'https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX';
export const modelDownloads = [
  { name: 'GPU 图像模型 · FP16', file: 'vision_model_fp16.onnx', size: '约 186 MB' },
  { name: 'CPU 图像模型 · INT8', file: 'vision_model_quantized.onnx', size: '按需下载' },
].map(model => ({ ...model, url: `${repository}/resolve/${revision}/onnx/${model.file}` }));

export default function ModelDownloads() {
  const [error, setError] = useState('');
  const open = (event: React.MouseEvent<HTMLAnchorElement>, url: string) => {
    if (api.environment !== 'desktop') return;
    event.preventDefault();
    void api.openDownload(url).then(() => setError('')).catch(() => setError('无法打开下载页面，可右键复制链接后在浏览器中打开。'));
  };
  return <section className="model-downloads" aria-label="模型下载">
    <h3>模型下载</h3>
    <p>识别版已附带图像模型，无需重复下载。自行建库或补齐缺失文件时，选择与索引一致的模型；不需要文字模型或分词器。</p>
    <div className="download-list">{modelDownloads.map(model => <a key={model.file} href={model.url} target="_blank" rel="noreferrer" onClick={event => open(event, model.url)}><Download size={17}/><span><strong>{model.name}</strong><small>{model.file}</small></span><span className="download-size">{model.size}</span><ExternalLink size={14}/></a>)}</div>
    <a className="model-source-link" href={repository} target="_blank" rel="noreferrer" onClick={event => open(event, repository)}>查看官方模型与版本 <ExternalLink size={12}/></a>
    <p className="download-note">当前便携包使用 GPU FP16 模型，查询图片同样需要它。CPU INT8 是其他配置选项，不可直接替换现有 FP16 模型或混用索引。</p>
    {error && <p className="inline-error" role="alert">{error}</p>}
  </section>;
}
