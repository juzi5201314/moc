/**
 * 同步根目录 docs/*.md 与品牌视觉资产到 Starlight 内容目录和 public/assets/。
 * 保持仓库根目录 docs/ 与 assets/ 为唯一数据源，避免在 Git 中维护重复副本。
 */

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const siteRoot = path.resolve(__dirname, '..');
const repoRoot = path.resolve(siteRoot, '..');
const sourceDocsDir = path.join(repoRoot, 'docs');
const targetDocsDir = path.join(siteRoot, 'src', 'content', 'docs', 'docs');
const targetAssetsDir = path.join(siteRoot, 'public', 'assets');
const REPO_URL = 'https://github.com/juzi5201314/moc';

/**
 * 每篇文档的简短侧栏标题与摘要（缺失时自动回退到正文标题与首段）。
 * 未来新增其他语言目录时，可扩展为按 locale 分发。
 */
const DOC_META = {
  release: { sidebar: '发布、安装与自更新', order: 1 },
  tui: { sidebar: '终端界面（TUI）', order: 2 },
  web: { sidebar: '浏览器界面（WebUI）', order: 3 },
  'api-parameters': { sidebar: 'API 请求参数配置', order: 4 },
  fusion: { sidebar: 'Fusion 双模型分工', order: 5 },
  images: { sidebar: '图片与音视频', order: 6 },
  'http-errors': { sidebar: '上游错误与自动重试', order: 7 },
  'plan-review': { sidebar: '独立计划审查', order: 8 },
  swarm: { sidebar: '蜂群协作', order: 9 },
  browser: { sidebar: '浏览器协作与侧栏', order: 10 },
  sandbox: { sidebar: '沙盒与路径权限', order: 11 },
  limits: { sidebar: '命令资源限制与后台任务', order: 12 },
  compaction: { sidebar: '上下文压缩', order: 13 },
  'compaction-lab': { sidebar: '上下文压缩测评', order: 14 },
  plugins: { sidebar: '插件系统', order: 15 },
  acp: { sidebar: 'ACP 协议服务（非主要目标）', order: 16 },
};

/** 仅同步正式用户文档，跳过内部开发计划目录。 */
function listSourceDocs() {
  return fs
    .readdirSync(sourceDocsDir, { withFileTypes: true })
    .filter((entry) => entry.isFile() && entry.name.endsWith('.md'))
    .map((entry) => entry.name)
    .sort();
}

/** 仅在非代码块区域内重写相对链接，避免改动示例代码。 */
function rewriteMarkdownLinks(markdown, knownSlugs, docsBasePath) {
  const lines = markdown.split(/\r?\n/);
  let inFence = false;
  let fenceChar = '';

  return lines
    .map((line) => {
      const fenceMatch = line.match(/^\s*(`{3,}|~{3,})/);
      if (fenceMatch) {
        const marker = fenceMatch[1][0];
        if (!inFence) {
          inFence = true;
          fenceChar = marker;
        } else if (marker === fenceChar) {
          inFence = false;
          fenceChar = '';
        }
        return line;
      }
      if (inFence) return line;

      // 跳过行内代码片段，只重写普通文本中的 Markdown 链接
      const parts = line.split(/(`[^`]*`)/g);
      return parts
        .map((segment, index) => {
          if (index % 2 === 1) return segment;
          return segment.replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, (full, text, href) => {
            if (/^(https?:|mailto:|#)/i.test(href)) return full;

            // 同目录文档链接：foo.md 或 foo.md#anchor
            const localDoc = href.match(/^(?:\.\/)?([a-z0-9-]+)\.md(#.*)?$/i);
            if (localDoc && knownSlugs.has(localDoc[1])) {
              const slug = localDoc[1];
              const hash = localDoc[2] ?? '';
              return `[${text}](${docsBasePath}${slug}/${hash})`;
            }

            // 指向仓库源码/其他文件的相对链接：../...
            if (href.startsWith('../')) {
              const [rawPath, hashPart] = href.split('#');
              const repoRel = path.posix.normalize(path.posix.join('docs', rawPath));
              const absPath = path.join(repoRoot, repoRel);
              const isDir = fs.existsSync(absPath) && fs.statSync(absPath).isDirectory();
              const mode = isDir ? 'tree' : 'blob';
              const hash = hashPart ? `#${hashPart}` : '';
              return `[${text}](${REPO_URL}/${mode}/master/${repoRel}${hash})`;
            }

            return full;
          });
        })
        .join('');
    })
    .join('\n');
}

/** 提取第一个一级标题作为 frontmatter title，并从正文移除避免双 H1。 */
function extractTitleAndBody(raw, fallbackTitle) {
  const normalized = raw.replace(/^\uFEFF/, '');
  const lines = normalized.split(/\r?\n/);
  const h1Index = lines.findIndex((line) => /^#\s+/.test(line));
  if (h1Index === -1) {
    return { title: fallbackTitle, body: normalized.trimStart() };
  }
  const title = lines[h1Index].replace(/^#\s+/, '').trim();
  const rest = [...lines.slice(0, h1Index), ...lines.slice(h1Index + 1)].join('\n').trimStart();
  return { title, body: rest };
}

/** 提取正文首段作为 SEO 摘要。 */
function extractDescription(body) {
  const paragraphs = body.split(/\r?\n\s*\r?\n/);
  for (const para of paragraphs) {
    const trimmed = para.trim();
    if (!trimmed || trimmed.startsWith('#') || trimmed.startsWith('```') || trimmed.startsWith('|')) {
      continue;
    }
    const plain = trimmed
      .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
      .replace(/[`*_~]/g, '')
      .replace(/\s+/g, ' ')
      .trim();
    if (plain.length > 0) {
      return plain.length > 140 ? `${plain.slice(0, 137)}...` : plain;
    }
  }
  return 'moc 官方文档。';
}

function escapeYaml(value) {
  return JSON.stringify(value);
}

/** 生成 /docs/ 总览页。 */
function buildDocsOverview() {
  return `---
title: 文档总览
description: moc 终端界面、浏览器界面、模型参数、工作流协作、安全沙盒与扩展系统完整指南。
---

moc 是一款用 Rust 编写的本地 AI 编码助手，以终端界面（TUI）与浏览器界面（WebUI）为主要前端，另提供非交互批处理命令行（\`--print\`）。两端内嵌同一套 \`moc-core\` 内核，共享本地配置（\`~/.moc/\`）与会话历史。

## 安装与起步

\`\`\`bash
# Linux / macOS
curl -fsSL https://moc.harnes.si/install | bash
\`\`\`

\`\`\`powershell
# Windows (PowerShell)
irm https://moc.harnes.si/install.ps1 | iex
\`\`\`

首次运行直接输入 \`moc\` 启动终端界面，或运行 \`moc web\` 在浏览器中打开工作台。更多安装选项、更新通道与多平台发布细节见 [发布、安装与自更新](/docs/release/)。

## 按主题浏览

### 使用界面

- [终端界面（TUI）](/docs/tui/) — 五区布局、快捷键、斜杠命令、鼠标交互与上下文面板
- [浏览器界面（WebUI）](/docs/web/) — 多工作区、右侧检查工作台、交互组件、矢量画板与图片批注

### 模型与输入

- [API 请求参数配置](/docs/api-parameters/) — OpenAI、Anthropic、Gemini 与 Vertex AI 协议参数及并发限流
- [Fusion 双模型分工](/docs/fusion/) — Lead 主模型与 Sidekick 执行搭档协同工作
- [图片、音视频发送与请求体诊断](/docs/images/) — 图片预处理、原生音视频输入与体积排查
- [上游错误与自动重试](/docs/http-errors/) — 状态码说明、指数退避重试与故障恢复

### 工作流与协作

- [独立计划审查](/docs/plan-review/) — \`/plan\` 逐段批注、版本对比与独立 \`plan-reviewer\` 复核
- [蜂群协作](/docs/swarm/) — \`/swarm\` 同工作区多成员分工、消息板互审与看板管理
- [浏览器协作与侧栏](/docs/browser/) — 内置 Chromium 子代理、跨帧操作与实时人工接管

### 控制与扩展

- [沙盒与路径权限](/docs/sandbox/) — \`full\` / \`workspace\` / \`workspace-only\` 三档权限与放行规则
- [命令资源限制与后台任务](/docs/limits/) — CPU 与内存上限、后台任务调度与会话存储维护
- [上下文压缩](/docs/compaction/) — 三种压缩算法、历史归档读取与诊断机制
- [上下文压缩测评](/docs/compaction-lab/) — 离线对照实验、缓存命中与时延评测
- [插件系统](/docs/plugins/) — 本地 JavaScript（QuickJS）扩展工具、命令、钩子与子代理
- [ACP 协议服务](/docs/acp/) — 面向外部编辑器的协议适配（非前端、非主要支持目标，仅尽量维持基础可用）
`;
}

function syncDocs() {
  const files = listSourceDocs();
  const knownSlugs = new Set(files.map((file) => file.replace(/\.md$/, '')));

  fs.rmSync(targetDocsDir, { recursive: true, force: true });
  fs.mkdirSync(targetDocsDir, { recursive: true });

  fs.writeFileSync(path.join(targetDocsDir, 'index.md'), buildDocsOverview(), 'utf8');

  for (const file of files) {
    const slug = file.replace(/\.md$/, '');
    const raw = fs.readFileSync(path.join(sourceDocsDir, file), 'utf8');
    const { title, body } = extractTitleAndBody(raw, slug);
    const rewrittenBody = rewriteMarkdownLinks(body, knownSlugs, '/docs/');
    const description = extractDescription(rewrittenBody);
    const meta = DOC_META[slug];

    const frontmatterLines = [
      '---',
      `title: ${escapeYaml(title)}`,
      `description: ${escapeYaml(description)}`,
    ];
    if (meta?.sidebar) {
      frontmatterLines.push('sidebar:');
      frontmatterLines.push(`  label: ${escapeYaml(meta.sidebar)}`);
      if (typeof meta.order === 'number') {
        frontmatterLines.push(`  order: ${meta.order}`);
      }
    }
    frontmatterLines.push('---', '');

    fs.writeFileSync(
      path.join(targetDocsDir, file),
      `${frontmatterLines.join('\n')}\n${rewrittenBody.trimEnd()}\n`,
      'utf8',
    );
  }

  return files.length;
}

function syncAssets() {
  fs.mkdirSync(targetAssetsDir, { recursive: true });
  const assetPairs = [
    [path.join(repoRoot, 'docs', 'assets', 'banner-light.png'), path.join(targetAssetsDir, 'banner-light.png')],
    [path.join(repoRoot, 'docs', 'assets', 'banner-dark.png'), path.join(targetAssetsDir, 'banner-dark.png')],
    [path.join(repoRoot, 'docs', 'assets', 'social-preview.png'), path.join(targetAssetsDir, 'social-preview.png')],
    [path.join(repoRoot, 'assets', 'icons', 'moc-icon-dark.png'), path.join(targetAssetsDir, 'moc-icon-dark.png')],
    [path.join(repoRoot, 'assets', 'icons', 'moc-icon-light.png'), path.join(targetAssetsDir, 'moc-icon-light.png')],
    [path.join(repoRoot, 'assets', 'icons', 'moc.ico'), path.join(siteRoot, 'public', 'favicon.ico')],
  ];

  for (const [src, dest] of assetPairs) {
    if (!fs.existsSync(src)) {
      throw new Error(`缺少必需的视觉资产文件: ${path.relative(repoRoot, src)}`);
    }
    fs.copyFileSync(src, dest);
  }
}

const docCount = syncDocs();
syncAssets();
console.log(`[prepare] 已同步 ${docCount} 篇文档与 6 份视觉资产到 site/`);
