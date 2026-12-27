import type { SiteDictionary } from './schema';

export const zhCn: SiteDictionary = {
  meta: {
    title: 'moc — Mind Over Code',
    description:
      '用 Rust 编写的本地 AI 编码助手，提供终端界面（TUI）与浏览器界面（WebUI），内嵌同一内核并共享配置与会话历史。',
    ogTitle: 'moc — 本地运行的 AI 编码助手',
  },
  nav: {
    features: '核心能力',
    interfaces: '界面展示',
    install: '安装',
    docs: '文档',
    github: 'GitHub',
    themeToggle: '切换浅色或深色主题',
    languageLabel: '切换语言',
  },
  hero: {
    eyebrow: 'Rust 单文件二进制 · TUI · WebUI',
    tagline: 'Mind Over Code',
    headline: '本地运行的 AI 编码助手',
    description:
      '终端界面（TUI）与浏览器工作台（WebUI）内嵌同一内核，共享本地配置与会话历史，同时支持 --print 批处理命令，无需额外运行环境。',
    primaryCta: '阅读文档',
    secondaryCta: '安装指南',
    quickInstallLabel: '一键安装',
    copy: '复制',
    copied: '已复制',
    platformNote: '预编译提供 Linux x86_64、macOS（Intel / Apple Silicon）与 Windows x86_64，已内置 WebUI。',
  },
  showcase: {
    eyebrow: '同一内核，双端协同',
    title: '在终端与浏览器工作台之间随时接续同一会话',
    subtitle: '共享 ~/.moc/ 配置、模型预设与会话历史；偏好键盘效率用 TUI，需要可视化审阅与多面板协作切到 WebUI。',
    tabs: {
      tui: {
        label: '终端界面（TUI）',
        command: 'moc',
        caption: '五区布局、真彩色主题、鼠标滚动与拖拽选区、右上角 Todo HUD、内联 diff 预览与上下文面板。',
      },
      web: {
        label: '浏览器界面（WebUI）',
        command: 'moc web',
        caption: '低对比灰阶工作台、多工作区管理、折叠工作流明细，以及含 Files / Diff / Terminal / Browser / Swarm 的右侧检查面板。',
      },
    },
  },
  install: {
    eyebrow: '快速开始',
    title: '单文件下载，开箱即用',
    subtitle: '默认选择当前平台附件齐全的最新稳定版（无稳定版时自动选择最新 beta），安装脚本自动完成 SHA-256 校验与原子替换。',
    tabs: [
      {
        id: 'unix',
        label: 'Linux / macOS',
        command: 'curl -fsSL https://moc.harnes.si/install | bash',
        secondaryLabel: '安装 rc 通道或指定版本',
        secondaryCommand: 'curl -fsSL https://moc.harnes.si/install | bash -s -- --rc',
        hint: '默认安装到 ~/.local/bin（可用 MOC_INSTALL_DIR 覆盖），不会擅自修改 shell 配置文件。',
      },
      {
        id: 'windows',
        label: 'Windows (PowerShell)',
        command: 'irm https://moc.harnes.si/install.ps1 | iex',
        secondaryLabel: '指定版本或通道',
        secondaryCommand: '& ([scriptblock]::Create((irm https://moc.harnes.si/install.ps1))) -Channel rc',
        hint: '默认安装到 %LOCALAPPDATA%\\moc\\bin 并加入用户 PATH，校验通过后原子替换现有程序。',
      },
      {
        id: 'update',
        label: '内置更新 / 源码构建',
        command: 'moc update',
        secondaryLabel: '从源码构建（需 Rust nightly、Node ≥ 22 与 pnpm）',
        secondaryCommand: 'cargo build --release',
        hint: '支持按通道升级（moc update --beta）或安装指定版本（moc update v0.1.0-rc.1，允许降级）。',
      },
    ],
    releaseLink: '查看完整安装与发布说明',
    githubReleasesLink: 'GitHub Releases',
  },
  features: {
    eyebrow: '核心能力',
    title: '围绕真实编码工作流打磨',
    subtitle: '覆盖模型调度、计划审阅、多代理协作、浏览器联调、安全边界与本地扩展。',
    items: [
      {
        tag: '模型与路由',
        title: '多协议接入与 Fusion 双模型分工',
        description:
          '原生支持 OpenAI（Chat / Responses）、Anthropic、Gemini 与 Vertex AI；Fusion 模式由 Lead 主模型主导架构与验收，Sidekick 搭档分担实现子任务。',
        docSlug: 'fusion',
        docLabel: '了解 Fusion 分工',
      },
      {
        tag: '计划审阅',
        title: '逐段批注与独立计划审查',
        description:
          '用 /plan 起草方案，支持版本 Diff、行内与块级批注，并可调度独立 plan-reviewer 角色复核方案后再压缩执行。',
        docSlug: 'plan-review',
        docLabel: '查看计划审查',
      },
      {
        tag: '多代理协作',
        title: '同工作区蜂群分工与互审',
        description:
          '用 /swarm 在当前工作区并行拆解任务，成员通过有序消息板协作、点名审查与返工，在 TUI 与 WebUI 看板中实时掌控进度与用量。',
        docSlug: 'swarm',
        docLabel: '了解蜂群协作',
      },
      {
        tag: '可视化与浏览器',
        title: '内置 Chromium 侧栏与交互画板',
        description:
          '浏览器子代理与侧栏共享实例与观测日志，随时 Take over 人工接管；对话内支持 Mermaid 图表、双向矢量画板与沙盒 HTML 交互组件。',
        docSlug: 'browser',
        docLabel: '查看浏览器协作',
      },
      {
        tag: '安全与上下文',
        title: '三档权限沙盒、资源上限与上下文压缩',
        description:
          '提供 full、workspace、workspace-only 三档路径与网络边界，可独立限制命令 CPU 与内存；支持三种压缩策略与历史归档按需回读。',
        docSlug: 'sandbox',
        docLabel: '查看沙盒与权限',
      },
      {
        tag: '扩展生态',
        title: 'MCP 与嵌入式 QuickJS 本地插件',
        description:
          '支持外部 MCP 服务器，也可在本地目录直接放置 ES 模块 JavaScript 插件，零安装扩展工具、斜杠命令、钩子、提示词片段与固定子代理角色。',
        docSlug: 'plugins',
        docLabel: '阅读插件文档',
      },
    ],
  },
  docsDirectory: {
    eyebrow: '完整文档',
    title: '按主题深入阅读',
    subtitle: '与仓库 docs/ 保持同步，涵盖每个界面、协议参数与运行机制。',
    allDocsCta: '进入文档总览',
    groups: [
      {
        title: '界面与安装',
        items: [
          { label: '终端界面（TUI）', slug: 'tui', summary: '布局、键位、斜杠命令与上下文面板' },
          { label: '浏览器界面（WebUI）', slug: 'web', summary: '多工作区、检查面板、交互组件与批注' },
          { label: '安装、发布与自更新', slug: 'release', summary: '四平台分发、通道切换与升级命令' },
        ],
      },
      {
        title: '模型与输入',
        items: [
          { label: 'API 请求参数', slug: 'api-parameters', summary: '多协议参数、并发上限与限流作用域' },
          { label: 'Fusion 双模型分工', slug: 'fusion', summary: 'Lead 与 Sidekick 协作与交接' },
          { label: '图片与音视频', slug: 'images', summary: '预处理管线、原生多模态与请求体积排查' },
          { label: '上游错误与重试', slug: 'http-errors', summary: '状态码解析与指数退避重试策略' },
        ],
      },
      {
        title: '工作流与协作',
        items: [
          { label: '独立计划审查', slug: 'plan-review', summary: '计划批注、多轮审查与仲裁修订' },
          { label: '蜂群协作', slug: 'swarm', summary: '同工作区多成员分工、看板与计费统计' },
          { label: '浏览器协作', slug: 'browser', summary: 'Chromium 侧栏、跨帧操作与接管控制' },
        ],
      },
      {
        title: '控制、压缩与扩展',
        items: [
          { label: '沙盒与路径权限', slug: 'sandbox', summary: '三档沙盒模式与放行规则' },
          { label: '命令资源限制', slug: 'limits', summary: 'CPU/内存上限、后台任务与会话维护' },
          { label: '上下文压缩与测评', slug: 'compaction', summary: '压缩算法、历史归档与离线评测' },
          { label: '本地插件系统', slug: 'plugins', summary: 'QuickJS 进程内扩展与配置注册' },
        ],
      },
    ],
  },
  footer: {
    tagline: 'Mind Over Code · 本地 AI 编码助手',
    docs: '文档',
    installUnix: 'Unix 安装脚本',
    installWindows: 'Windows 安装脚本',
    releases: '版本发布',
    github: 'GitHub',
  },
  notFound: {
    code: '404',
    title: '页面不存在',
    description: '你访问的路径没有对应页面，可以从主页或文档总览重新开始。',
    backHome: '返回主页',
    openDocs: '浏览文档',
  },
};
