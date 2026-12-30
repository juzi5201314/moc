import type { SiteDictionary } from './schema';

export const zhCn: SiteDictionary = {
  meta: {
    title: 'moc — Mind Over Code',
    description:
      '用 Rust 编写的本地 AI 编码助手，以终端界面（TUI）与浏览器界面（WebUI）为主要前端，内嵌同一内核并共享配置与会话历史。',
    ogTitle: 'moc — 本地运行的 AI 编码助手',
  },
  nav: {
    interfaces: '双端界面',
    features: '差异化设计',
    quickstart: '快速上手',
    docs: '文档',
    github: 'GitHub',
    themeToggle: '切换浅色或深色主题',
    languageLabel: '切换语言',
  },
  hero: {
    eyebrow: 'Mind Over Code · Rust 单文件 · TUI & WebUI',
    headline: '本地运行的 AI 编码助手',
    description:
      '终端（TUI）与浏览器工作台（WebUI）内嵌同一 moc-core 内核，共享 ~/.moc/ 配置与会话历史。在常见代码读写与命令执行之外，专注双模型分工、独立计划审查、同工作区蜂群与可控执行边界。',
    primaryCta: '快速上手',
    secondaryCta: '阅读文档',
    quickInstallLabel: '快速安装',
    copy: '复制',
    copied: '已复制',
    platformNote:
      '提供 Linux x86_64、macOS（Intel / Apple Silicon）与 Windows x86_64 单文件（已内置 WebUI）；macOS/Windows 产物未公证或签名，Unix 按通道自动选版需 Python 3。',
    installTabs: [
      {
        id: 'unix',
        label: 'Linux / macOS',
        command: 'curl -fsSL https://moc.harnes.si/install | bash',
        sourceNote: 'moc.harnes.si/install',
      },
      {
        id: 'windows',
        label: 'Windows (PowerShell)',
        command: 'irm https://moc.harnes.si/install.ps1 | iex',
        sourceNote: 'moc.harnes.si/install.ps1',
      },
      {
        id: 'update',
        label: '自更新 / 源码',
        command: 'moc update',
        sourceNote: 'cargo build --release',
      },
    ],
  },
  showcase: {
    eyebrow: '同一内核，双端切换',
    title: '终端效率与浏览器可视化，共用同一套本地状态',
    subtitle:
      '切换前端无需迁移会话。同一会话同一时刻仅一个窗口可写，其余窗口自动以只读模式打开。',
    tabs: {
      tui: {
        label: '终端界面（TUI）',
        command: 'moc',
        caption:
          '五区布局、自定义键位、原地回退与重答提问、右上角 Todo HUD、内联 diff 与终端表格绘图。',
        docLabel: '查看 TUI 文档',
      },
      web: {
        label: '浏览器界面（WebUI）',
        command: 'moc web',
        caption:
          '点击右侧检查台标签可预览 Diff、Browser 侧栏、Swarm 蜂群与独立计划审查；支持交互组件、矢量画板与图片框选批注。',
        docLabel: '查看 WebUI 文档',
      },
    },
  },
  baseline: {
    label: '通用基础能力（均已内置）',
    items: [
      '文件读写 / 搜索 / 编辑与 Diff',
      'Shell 与后台长任务',
      'OpenAI / Anthropic / Gemini / Vertex AI',
      'AGENTS.md 与 Skills',
      '外部 MCP 服务',
      '/plan · /goal · /btw · /fork',
      '--print 非交互批处理',
    ],
  },
  features: {
    eyebrow: '差异化设计',
    title: 'moc 独有的工作流与控制机制',
    subtitle: '通用能力不再赘述；以下列出 moc 专门解决的问题、用途以及需要提前知道的代价与边界。',
    caveatPrefix: '边界与代价：',
    items: [
      {
        tag: '双模型分工',
        title: 'Fusion：Lead 验收 + Sidekick 执行',
        summary:
          '在同一会话中组合主模型与执行搭档，由 Lead 负责判断与验收、按需把独立子任务交给 Sidekick，对话内保持单一主线与分模型费用统计。',
        caveat: '两侧共用工作目录且无文件锁，避免同时改同一文件；短任务直接用单模型通常更省钱。',
        docSlug: 'fusion',
        docLabel: 'Fusion 使用指南',
      },
      {
        tag: '方案复核',
        title: '独立计划审查（plan-reviewer）',
        summary:
          '计划提交后启动不继承主代理推理历史的只读会话，按 P0–P3 结合代码证据审稿，僵持时引入第三方仲裁，并核验主代理声明“无法实现”的目标。',
        caveat: '审查、修订与仲裁会产生额外模型用量，轮数不固定；审查期间暂停执行与人工批注。',
        docSlug: 'plan-review',
        docLabel: '计划审查指南',
      },
      {
        tag: '同工作区多代理',
        title: '蜂群协作（/swarm）与实时看板',
        summary:
          '无需外部服务或 git worktree，在当前目录内组建持久化成员并通过有序消息板互审、返工，在原生蜂巢看板中局部恢复、暂停或批量换模。',
        caveat: '全员共享工作区无文件锁、不自动回滚；每名成员按各自模型独立计费；默认免名单审批直接开工。',
        docSlug: 'swarm',
        docLabel: '蜂群协作指南',
      },
      {
        tag: '浏览器协作',
        title: '共享 Chromium 侧栏与人工接管',
        summary:
          '浏览器子代理与 WebUI 侧栏共用实例、页签与日志，可实时观看操作、点击 Take over 亲自登录或排障、拾取页面元素回填对话。',
        caveat: '依赖本机 Chromium；默认 persistent Profile 会跨会话保留登录态，跨边界请求受 SSRF 规则约束。',
        docSlug: 'browser',
        docLabel: '浏览器协作指南',
      },
      {
        tag: '沙盒与资源上限',
        title: 'OS 沙盒、Bash 护栏与 cgroup 限流解耦',
        summary:
          '提供 full / workspace / workspace-only 三档隔离与 YOLO 开关，并独立支持限制单条 Shell 命令的 CPU 核数与内存软硬顶，防编译拖死宿主机。',
        caveat: '新会话默认使用 workspace；原生 Windows 无 OS 沙盒，macOS 无 cgroup 限流后端；手动 ! 命令不受沙盒约束。',
        docSlug: 'sandbox',
        docLabel: '沙盒与权限',
        secondarySlug: 'limits',
        secondaryLabel: '资源限制',
      },
      {
        tag: '压缩与本地扩展',
        title: '可追溯上下文压缩与进程内 QuickJS 插件',
        summary:
          '压缩前归档原文供 history:// 按索引回读，默认先本地裁剪再按需摘要，支持 /compact 临时换模；本地目录放 JS ES 模块即成零安装插件。',
        caveat: '压缩可能降低前缀缓存命中率且不减小磁盘日志；项目级 .moc/plugins 默认自动执行，进入不可信仓库前需关闭。',
        docSlug: 'compaction',
        docLabel: '上下文压缩',
        secondarySlug: 'plugins',
        secondaryLabel: '本地插件',
      },
    ],
  },
  quickstart: {
    eyebrow: '三步起步',
    title: '从安装到发起第一次对话',
    subtitle: '不需要数据库、账号系统或云端托管，全部配置与会话保存在本机 ~/.moc/。',
    steps: [
      {
        step: '01',
        title: '安装二进制',
        description:
          '使用页首命令安装预编译单文件（默认选最新稳定版，无稳定版时选最新 beta）。已安装时重复执行会自动升级，或直接运行 moc update。',
        note: '源码构建需 Rust nightly、Node.js ≥ 22 与 pnpm。',
      },
      {
        step: '02',
        title: '接入模型供应商',
        description:
          '运行 moc 按 Ctrl+G（或 moc web 进入 Settings → Providers）添加供应商与拉取模型，也可以直接写入 ~/.moc/config.toml：',
        code: `[providers.openai]\napi = "openai_responses"\nbase_url = "https://api.openai.com/v1"\napi_key = "env:OPENAI_API_KEY"`,
        note: '建议用 env:变量名 引用密钥，避免明文落入配置文件。',
      },
      {
        step: '03',
        title: '选模型并按需收紧边界',
        description:
          '按 Ctrl+P（WebUI 为 Alt+P）选择模型或开启 Fusion。处理陌生仓库前，建议用 /permission 切到 workspace 并留意 .moc/ 下的项目配置与插件。',
        note: '共享机器或转发端口使用 WebUI 时，请加 moc web --token。',
      },
    ],
    guideLink: '阅读完整快速上手指南',
    releaseLink: '下载、通道与发布说明',
    githubReleasesLink: 'GitHub Releases',
  },
  docsDirectory: {
    eyebrow: '文档目录',
    title: '按主题查阅详细手册',
    subtitle: '与仓库根目录 docs/ 保持单一数据源同步。',
    allDocsCta: '打开文档总览',
    groups: [
      {
        title: '起步与界面',
        items: [
          { label: '快速上手', slug: 'getting-started', summary: '安装、首次配置供应商与通用能力速览' },
          { label: '终端界面（TUI）', slug: 'tui', summary: '布局、键位、回退、图表与子代理恢复' },
          { label: '浏览器界面（WebUI）', slug: 'web', summary: '多工作区、工作台、画板、批注与安全边界' },
        ],
      },
      {
        title: 'moc 独有工作流',
        items: [
          { label: 'Fusion 双模型分工', slug: 'fusion', summary: 'Lead 与 Sidekick 委派、验收与成本核算' },
          { label: '独立计划审查', slug: 'plan-review', summary: '独立只读审稿、僵持仲裁与不可实现核验' },
          { label: 'Boost 接力（/boost）', slug: 'boost', summary: '两棒接力、独立验收、轮数限制与中断恢复' },
          { label: '蜂群协作（/swarm）', slug: 'swarm', summary: '同工作区分工、看板、并发限流与局部恢复' },
          { label: '浏览器协作与侧栏', slug: 'browser', summary: '共享 Chromium 配置、人工接管与安全限制' },
        ],
      },
      {
        title: '控制、压缩与扩展',
        items: [
          { label: '沙盒与路径权限', slug: 'sandbox', summary: '三档隔离、YOLO、Bash 护栏与平台差异' },
          { label: '命令资源限制', slug: 'limits', summary: 'CPU/内存软硬限、后台任务与存储清理' },
          { label: '上下文压缩', slug: 'compaction', summary: '原文归档回读、两阶段压缩与三算法对比' },
          { label: '本地插件系统', slug: 'plugins', summary: '进程内 QuickJS 扩展能力与安全边界' },
        ],
      },
      {
        title: '接入、排错与参考',
        items: [
          { label: 'API 参数与运行并发', slug: 'api-parameters', summary: '四协议覆盖、并发上限与 Responses WebSocket' },
          { label: '图片与音视频输入', slug: 'images', summary: '自动预处理、原生音视频协议差异与 413 排查' },
          { label: '上游错误与自动重试', slug: 'http-errors', summary: '状态码识别、重试边界与断流清理' },
          { label: '下载、通道与发布', slug: 'release', summary: '四平台产物、安装参数与维护者发布流程' },
        ],
      },
    ],
  },
  footer: {
    tagline: 'Mind Over Code · 本地 AI 编码助手',
    gettingStarted: '快速上手',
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
