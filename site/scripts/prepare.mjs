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
  'getting-started': { sidebar: '快速上手', order: 1 },
  tui: { sidebar: '终端界面（TUI）', order: 2 },
  web: { sidebar: '浏览器界面（WebUI）', order: 3 },
  fusion: { sidebar: 'Fusion 双模型分工', order: 4 },
  'plan-review': { sidebar: '独立计划审查', order: 5 },
  boost: { sidebar: 'Boost 接力（/boost）', order: 5.5 },
  swarm: { sidebar: '蜂群协作（/swarm）', order: 6 },
  worktree: { sidebar: '受管 Git Worktree（/worktree）', order: 7 },
  browser: { sidebar: '浏览器协作与侧栏', order: 8 },
  sandbox: { sidebar: '沙盒与路径权限', order: 9 },
  limits: { sidebar: '命令资源限制与后台任务', order: 10 },
  compaction: { sidebar: '上下文压缩', order: 11 },
  plugins: { sidebar: '本地插件系统', order: 12 },
  'api-parameters': { sidebar: 'API 请求参数与运行并发', order: 13 },
  images: { sidebar: '图片与音视频输入', order: 14 },
  'http-errors': { sidebar: '上游错误与自动重试', order: 15 },
  release: { sidebar: '下载、通道与发布流程', order: 16 },
  'compaction-lab': { sidebar: '上下文压缩测评', order: 17 },
  acp: { sidebar: 'ACP 协议服务（非主要目标）', order: 18 },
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
description: moc 终端界面、浏览器界面、Fusion、独立计划审查、蜂群协作、沙盒与压缩使用指南。
---

moc 是一款用 Rust 编写的本地 AI 编码助手，以终端界面（TUI）与浏览器界面（WebUI）为主要前端，另提供非交互批处理命令（\`--print\`）。两端内嵌同一套 \`moc-core\` 内核，共享本地配置（\`~/.moc/\`）与会话历史。

本站文档按「通用能力简述、独有机制详写、代价边界明示」组织：新用户建议直接从 [快速上手](/docs/getting-started/) 完成安装、供应商接入与首次对话。

## 起步与界面

- [快速上手](/docs/getting-started/) — 安装与自更新、配置模型供应商、命令行批处理、常见基础能力速览与安全边界
- [终端界面（TUI）](/docs/tui/) — 布局、快捷键、原地回退/前滚、终端表格绘图、自定义状态栏与子代理恢复
- [浏览器界面（WebUI）](/docs/web/) — 多工作区、右侧检查工作台、交互组件、矢量画板、图片框选批注与访问安全

## moc 独有工作流

- [Fusion 双模型分工](/docs/fusion/) — Lead 主模型负责架构与验收，Sidekick 执行搭档分担边界清晰的子任务
- [独立计划审查](/docs/plan-review/) — 用不继承主代理推理历史的只读会话按 P0–P3 审稿，支持僵持仲裁与不可实现目标复核
- [Boost 接力（/boost）](/docs/boost/) — 两名工作者依次初做、复核和修正，主代理验收
- [蜂群协作（/swarm）](/docs/swarm/) — 在同一工作区组建多成员与有序消息板协作、互审与看板管理（含计费与无文件锁边界）
- [受管 Git Worktree（/worktree）](/docs/worktree/) — 在独立受管工作树中开启多分支并行会话，内置编译缓存复用、CoW 依赖复原与零风险自动回收
- [浏览器协作与侧栏](/docs/browser/) — 共享本机 Chromium 实例、跨帧操作、元素拾取与随时人工接管（Take over）

## 控制、压缩与扩展

- [沙盒与路径权限](/docs/sandbox/) — \`full\` / \`workspace\` / \`workspace-only\` 三档隔离、YOLO 开关、Bash 护栏与持久化规则
- [命令资源限制与后台任务](/docs/limits/) — 独立于沙盒的 CPU / 内存软硬限、后台任务调度与会话缓存清理
- [上下文压缩](/docs/compaction/) — 压缩前原文归档回读、默认两阶段（本地裁剪 + 摘要）及三种算法对比
- [本地插件系统](/docs/plugins/) — 零安装嵌入式 QuickJS 扩展工具、命令、钩子、提示词与固定子代理角色

## 模型接入与排错

- [API 请求参数与运行并发](/docs/api-parameters/) — 四协议参数透传、跨会话并发上限、按模型隔离限流与 Responses WebSocket
- [图片与音视频输入](/docs/images/) — 本地图片自动预处理、多图预算分配、原生音视频协议差异与 413 排查
- [上游错误与自动重试](/docs/http-errors/) — 状态码识别、退避重试边界与生成中途断流清理

## 维护、评测与边缘接入

- [下载、通道与发布流程](/docs/release/) — 四平台产物与版本通道细则，以及仓库维护者的自动构建与发布流程
- [上下文压缩测评](/docs/compaction-lab/) — 面向压缩策略研究的离线/在线对照实验工具（日常使用无需阅读）
- [ACP 协议服务](/docs/acp/) — 面向外部编辑器的协议适配服务（非前端、非主要支持目标，仅维持基础可用）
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
console.log(`[prepare] 已同步 ${docCount} 篇文档、6 份视觉资产与安装脚本到 site/`);
