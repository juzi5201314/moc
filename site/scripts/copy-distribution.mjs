/**
 * 构建完成后将 distribution/ 中的安装脚本原样复制到 site/dist/ 根目录，
 * 并合成 Cloudflare Workers Static Assets 使用的 _headers，确保 /install 与
 * /install.ps1 与仓库源文件逐字节一致且无任何路由冲突。
 */

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const siteRoot = path.resolve(__dirname, '..');
const repoRoot = path.resolve(siteRoot, '..');
const distDir = path.join(siteRoot, 'dist');
const distributionDir = path.join(repoRoot, 'distribution');

if (!fs.existsSync(distDir)) {
  throw new Error('site/dist 不存在，请先执行 astro build');
}

for (const scriptName of ['install', 'install.ps1']) {
  const src = path.join(distributionDir, scriptName);
  const dest = path.join(distDir, scriptName);
  const conflictHtml = path.join(distDir, `${scriptName}.html`);

  // 防御构建产物产生同名目录或 .html，避免与纯文本安装脚本冲突
  if (fs.existsSync(dest) && fs.statSync(dest).isDirectory()) {
    throw new Error(`dist/${scriptName} 与构建输出目录冲突，无法覆盖安装脚本`);
  }
  if (fs.existsSync(conflictHtml)) {
    throw new Error(`dist/${scriptName}.html 与安装脚本路径冲突`);
  }

  const expected = fs.readFileSync(src);
  fs.writeFileSync(dest, expected);
  const actual = fs.readFileSync(dest);
  if (!expected.equals(actual)) {
    throw new Error(`dist/${scriptName} 字节校验失败`);
  }
}

const baseHeaders = fs.readFileSync(path.join(distributionDir, '_headers'), 'utf8').trimEnd();
const extraHeaders = [
  '',
  '/_astro/*',
  '  Cache-Control: public, max-age=31536000, immutable',
  '',
  '/assets/*',
  '  Cache-Control: public, max-age=604800',
  '',
].join('\n');

fs.writeFileSync(path.join(distDir, '_headers'), `${baseHeaders}\n${extraHeaders}`, 'utf8');
console.log('[copy-distribution] 已校验并复制 install、install.ps1 与 _headers 到 site/dist/');
