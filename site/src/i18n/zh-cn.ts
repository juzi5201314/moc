import type { SiteDictionary } from './schema';

export const zhCn: SiteDictionary = {
  meta: {
    title: 'moc — Mind Over Code',
    description: '本地运行的 AI 编码助手，用 Rust 编写，提供终端与浏览器两套界面。',
    ogTitle: 'moc — 本地运行的 AI 编码助手',
  },
  nav: {
    interfaces: '界面',
    features: '功能',
    quickstart: '快速开始',
    docs: '文档',
    github: 'GitHub',
    themeToggle: '切换主题',
    languageLabel: '切换语言',
  },
  hero: {
    headline: '本地运行的 AI 编码助手',
    description:
      'Rust 编写的单文件工具，带终端与浏览器两套界面。不用注册账号，填入自己的 API Key 即可使用，配置和会话历史全部保存在本机。',
    primaryCta: '快速上手',
    secondaryCta: '阅读文档',
    quickInstallLabel: '安装命令',
    copy: '复制',
    copied: '已复制',
    installHint: '支持 Linux、macOS 与 Windows。',
    installDocLabel: '安装与通道说明',
    installTabs: [
      {
        id: 'unix',
        label: 'Linux / macOS',
        command: 'curl -fsSL https://moc.harnes.si/install | bash',
      },
      {
        id: 'windows',
        label: 'Windows',
        command: 'irm https://moc.harnes.si/install.ps1 | iex',
      },
      {
        id: 'update',
        label: '更新',
        command: 'moc update',
      },
    ],
  },
  showcase: {
    title: '终端与浏览器，共用同一套状态',
    subtitle: '习惯键盘流用 moc，想看多工作区和侧栏 diff 开 moc web，配置与会话都在 ~/.moc/。',
    tabs: {
      web: {
        label: '浏览器界面',
        command: 'moc web',
        alt: 'moc WebUI 界面截图',
        caption: '多工作区、侧栏文件与 diff、内置终端、图片批注、画板与远程访问。',
        docLabel: 'WebUI 文档',
      },
      tui: {
        label: '终端界面',
        command: 'moc',
        alt: 'moc TUI 界面截图',
        caption: '纯键盘交互、自定义键位、原地回退改提问、内联 diff 与终端图表。',
        docLabel: 'TUI 文档',
      },
    },
  },
  features: {
    title: '主要功能',
    subtitle: '涵盖日常编码、多模型与多代理协作、浏览器联调、沙盒隔离与本地扩展。',
    items: [
      {
        title: '双端共用内核与远程访问',
        summary: 'TUI 与 WebUI 共享本地配置和历史记录，也支持命令行批处理与 ACP 编辑器接入；WebUI 支持直连或 Cloudflare Tunnel 远程访问。',
        docSlug: 'web',
        docLabel: 'WebUI',
        secondarySlug: 'tui',
        secondaryLabel: 'TUI',
      },
      {
        title: '计划模式与独立审查',
        summary: '/plan 支持逐段批注修改，并可启动独立只读审查者对照代码核查方案，确认后再按所选策略执行。',
        docSlug: 'plan-review',
        docLabel: '计划审查',
      },
      {
        title: '多模型与多代理协作',
        summary: '提供 Fusion 双模型分工、/boost 两棒接力、/swarm 分工并行以及 /turbo 多副本同验收择优写回。',
        docSlug: 'swarm',
        docLabel: '蜂群',
        secondarySlug: 'turbo',
        secondaryLabel: 'Turbo',
      },
      {
        title: 'Git 工作树',
        summary: '用 /worktree 或 moc -w 给会话创建独立分支目录，复用构建缓存与依赖，多分支并行开发不必反复 stash。',
        docSlug: 'worktree',
        docLabel: '工作树',
      },
      {
        title: '浏览器协作与接管',
        summary: '驱动本机 Chromium 调试网页，WebUI 侧栏可实时查看操作并随时接管登录或验证，支持拾取页面元素。',
        docSlug: 'browser',
        docLabel: '浏览器协作',
      },
      {
        title: '沙盒、压缩与本地插件',
        summary: '默认工作区沙盒，可单独限制命令 CPU 与内存；上下文压缩前归档原文可回读；支持 MCP 与本地 QuickJS 插件。',
        docSlug: 'sandbox',
        docLabel: '沙盒',
        secondarySlug: 'plugins',
        secondaryLabel: '插件',
      },
    ],
  },
  quickstart: {
    title: '快速开始',
    subtitle: '安装后三步即可开始第一次对话。',
    steps: [
      {
        step: '01',
        title: '安装',
        description: '运行页首安装命令获取单文件程序，后续更新直接运行：',
        code: 'moc update',
      },
      {
        step: '02',
        title: '配置模型',
        description: '启动 moc 或 moc web，在设置中添加供应商并勾选模型，或写入 ~/.moc/config.toml。',
        code: '[providers.openai]\napi = "openai_responses"\nbase_url = "https://api.openai.com/v1"\napi_key = "env:OPENAI_API_KEY"',
      },
      {
        step: '03',
        title: '开始对话',
        description: '在项目目录运行 moc 或 moc web；脚本批处理用 moc --print，编辑器接入用 moc acp。',
        code: 'moc\nmoc web',
      },
    ],
    guideLink: '快速上手文档',
    releaseLink: '下载与发布',
  },
  docsDirectory: {
    title: '文档目录',
    allDocsCta: '全部文档',
    groups: [
      {
        title: '开始使用',
        items: [
          { label: '快速上手', slug: 'getting-started' },
          { label: '终端界面（TUI）', slug: 'tui' },
          { label: '浏览器界面（WebUI）', slug: 'web' },
          { label: 'ACP 接入', slug: 'acp' },
        ],
      },
      {
        title: '工作流',
        items: [
          { label: '计划审查', slug: 'plan-review' },
          { label: 'Fusion 双模型', slug: 'fusion' },
          { label: 'Boost 接力', slug: 'boost' },
          { label: '蜂群协作', slug: 'swarm' },
          { label: 'Turbo 并行验收', slug: 'turbo' },
        ],
      },
      {
        title: '工具与环境',
        items: [
          { label: 'Git 工作树', slug: 'worktree' },
          { label: '浏览器协作', slug: 'browser' },
          { label: '沙盒与权限', slug: 'sandbox' },
          { label: '命令资源限制', slug: 'limits' },
          { label: '本地插件', slug: 'plugins' },
        ],
      },
      {
        title: '模型与排错',
        items: [
          { label: '上下文压缩', slug: 'compaction' },
          { label: 'API 参数与并发', slug: 'api-parameters' },
          { label: '图片、生图与音视频', slug: 'images' },
          { label: '错误、重试与代理', slug: 'http-errors' },
          { label: '下载与发布', slug: 'release' },
        ],
      },
    ],
  },
  footer: {
    tagline: 'moc · Mind Over Code',
    gettingStarted: '快速上手',
    docs: '文档',
    releases: 'Releases',
    github: 'GitHub',
  },
  notFound: {
    code: '404',
    title: '页面不存在',
    description: '访问的路径没有对应页面，可以返回主页或浏览文档。',
    backHome: '返回主页',
    openDocs: '浏览文档',
  },
};
