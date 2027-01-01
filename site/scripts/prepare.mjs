/**
 * 同步根目录 docs/*.md 与视觉资产到 Starlight 内容目录和 public/assets/。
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

const DOC_META = {
  'getting-started': { sidebar: '快速上手', order: 1 },
  release: { sidebar: '下载与发布', order: 2 },
  tui: { sidebar: '终端界面（TUI）', order: 3 },
  web: { sidebar: '浏览器界面（WebUI）', order: 4 },
  acp: { sidebar: 'ACP 接入', order: 5 },
  'plan-review': { sidebar: '计划审查', order: 6 },
  fusion: { sidebar: 'Fusion 双模型', order: 7 },
  boost: { sidebar: 'Boost 接力', order: 8 },
  swarm: { sidebar: '蜂群协作', order: 9 },
  turbo: { sidebar: 'Turbo 并行验收', order: 10 },
  worktree: { sidebar: 'Git 工作树', order: 11 },
  browser: { sidebar: '浏览器协作', order: 12 },
  sandbox: { sidebar: '沙盒与权限', order: 13 },
  limits: { sidebar: '命令资源限制', order: 14 },
  compaction: { sidebar: '上下文压缩', order: 15 },
  plugins: { sidebar: '本地插件', order: 16 },
  'api-parameters': { sidebar: 'API 参数与并发', order: 17 },
  images: { sidebar: '图片、生图与音视频', order: 18 },
  'http-errors': { sidebar: '错误、重试与代理', order: 19 },
  'compaction-lab': { sidebar: '上下文压缩测评', order: 20 },
  'agent-lab': { sidebar: 'Agent 效果评测', order: 21 },
};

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

      const parts = line.split(/(`[^`]*`)/g);
      return parts
        .map((segment, index) => {
          if (index % 2 === 1) return segment;
          return segment.replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, (full, text, href) => {
            if (/^(https?:|mailto:|#)/i.test(href)) return full;

            const localDoc = href.match(/^(?:\.\/)?([a-z0-9-]+)\.md(#.*)?$/i);
            if (localDoc && knownSlugs.has(localDoc[1])) {
              const slug = localDoc[1];
              const hash = localDoc[2] ?? '';
              return `[${text}](${docsBasePath}${slug}/${hash})`;
            }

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
  return 'moc 文档。';
}

function escapeYaml(value) {
  return JSON.stringify(value);
}

/** 生成 /docs/ 总览页。 */
function buildDocsOverview() {
  return `---
title: 文档总览
description: moc 安装、界面、工作流、沙盒、压缩与插件文档。
---

\`moc\` 是用 Rust 编写的本地 AI 编码助手，提供终端（TUI）与浏览器（WebUI）两套界面，共享 \`~/.moc/\` 配置和会话历史。首次使用请先阅读 [快速上手](/docs/getting-started/)。

## 开始使用

- [快速上手](/docs/getting-started/) — 安装、配置模型供应商、命令行、执行引擎、\`/goal\`、Skills 与 MCP
- [下载与发布](/docs/release/) — 预编译平台、安装参数、版本通道与发布流程

## 界面与入口

- [终端界面（TUI）](/docs/tui/) — 布局、快捷键、斜杠命令、回退与状态栏
- [浏览器界面（WebUI）](/docs/web/) — 多工作区、检查工作台、批注、画板、语音听写与远程访问
- [ACP 接入](/docs/acp/) — 在 Zed 等支持 ACP 的编辑器中使用 moc

## 功能与工作流

- [计划审查](/docs/plan-review/) — \`/plan\` 规划策略、\`/grill\` 访谈、验收清单与独立只读审查
- [Fusion 双模型](/docs/fusion/) — Lead 与 Sidekick 双模型分工与费用统计
- [Boost 接力](/docs/boost/) — \`/boost\` 两棒接力实现、复查与主代理验收
- [蜂群协作](/docs/swarm/) — \`/swarm\` 多成员分工、消息板与看板管理
- [Turbo 并行验收](/docs/turbo/) — \`/turbo\` 多副本并行实现，按同一套验收择优写回
- [Git 工作树](/docs/worktree/) — \`/worktree\` 多分支独立目录、构建缓存与自动清理
- [浏览器协作](/docs/browser/) — 本机 Chromium 调试、侧栏实时预览与人工接管

## 配置与控制

- [沙盒与权限](/docs/sandbox/) — \`full\` / \`workspace\` / \`workspace-only\` 隔离与 Bash 护栏
- [命令资源限制](/docs/limits/) — Shell 命令 CPU / 内存上限、后台任务、存储清理与工具报告
- [上下文压缩](/docs/compaction/) — 原文归档回读、本地裁剪与三种压缩策略
- [本地插件](/docs/plugins/) — 内置 QuickJS 扩展工具、命令、钩子与角色
- [API 参数与并发](/docs/api-parameters/) — 协议参数透传、并发上限、决策模型与 WebSocket
- [图片、生图与音视频](/docs/images/) — 图片自动缩放预算、\`image_gen\` 与 Image Playground、原生音视频
- [错误、重试与代理](/docs/http-errors/) — 上游错误分类、自动重试与网络代理配置

## 评测与开发

- [上下文压缩测评](/docs/compaction-lab/) — 压缩策略离线与在线对照评测
- [Agent 效果评测](/docs/agent-lab/) — 固定任务交付质量与消耗对照评测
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
    [path.join(repoRoot, 'docs', 'assets', 'web-light.png'), path.join(targetAssetsDir, 'web-light.png')],
    [path.join(repoRoot, 'docs', 'assets', 'web-dark.png'), path.join(targetAssetsDir, 'web-dark.png')],
    [path.join(repoRoot, 'docs', 'assets', 'tui-preview.png'), path.join(targetAssetsDir, 'tui-preview.png')],
    [path.join(repoRoot, 'assets', 'icons', 'moc-icon-dark.png'), path.join(targetAssetsDir, 'moc-icon-dark.png')],
    [path.join(repoRoot, 'assets', 'icons', 'moc-icon-light.png'), path.join(targetAssetsDir, 'moc-icon-light.png')],
    [path.join(repoRoot, 'assets', 'icons', 'moc.ico'), path.join(siteRoot, 'public', 'favicon.ico')],
    // 同步安装脚本到 public/ 供本地 dev 预览；生产构建后会由 copy-distribution.mjs 二次覆盖并逐字节校验
    [path.join(repoRoot, 'distribution', 'install'), path.join(siteRoot, 'public', 'install')],
    [path.join(repoRoot, 'distribution', 'install.ps1'), path.join(siteRoot, 'public', 'install.ps1')],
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
console.log(`[prepare] 已同步 ${docCount} 篇文档、视觉资产与安装脚本到 site/`);
