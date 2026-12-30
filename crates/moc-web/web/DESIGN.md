# moc WebUI 设计语言

本文定义 moc WebUI 的视觉风格、令牌用法与交互外观规范，改动前端界面前必读。
所有色值、字号与时长令牌以 `src/index.css` 为唯一来源，本文只说明意图与使用边界。

## 1. 品味与原则

视觉基准为低对比灰阶工作台：最左侧常驻 52px 页面导航栏（`AppRail`），相邻一列可折叠会话栏（栏头放置搜索与收起），中间为内嵌主舞台，右侧按需展开检查工作台。

目标气质：**克制、清晰、安静**。

### 1.1 核心原则

1. **安静优先**：灰阶承担主要信息层级，强调色（`brand`）仅用于选中、链接与进行中状态。
2. **发丝轮廓**：层级主要靠灰阶面差与柔和阴影区分；窗框分区、输入卡与确认卡可用 `border-subtle` / `border` 发丝线，避免高对比实线外框。
3. **静态几何**：控件外观在聚焦或悬停时不加粗边框、不加焦点蓝环、不产生位移；悬停仅微调文字色或极淡底色。
4. **只展示有区分度的信息**：几乎所有选项都具备的共性能力不做徽标，只保留有区分度的标记（如图片输入、上下文长度）；与文字语义重复的图标直接省去。
5. **严格对齐**：同列文字左缘对齐；增删图标时整组统一处理，避免局部错位。
6. **原文与本地化分工**：会话工作区（活动流、工具视图、diff、终端、任务与子代理工作块）、思考强度（`off` `minimal` `low` `medium` `high` `xhigh` `max`）、动词与 1–2 词短标签、专有名词、命令名、模型 ID 与配置字段名保留英文；描述性正文、配置说明、空态引导与错误提示使用用户语言 i18n。
7. **少即是多**：界面不放装饰性图标、占位插画与无意义圆点；除命令面板底栏与文件空态快捷键提示外，不设常驻键位提示条。

### 1.2 禁忌对照

| 避免                                             | 改为                                         |
| ------------------------------------------------ | -------------------------------------------- |
| 聚焦时边框变粗或出现焦点 ring                    | 聚焦前后轮廓一致                             |
| 卡片、输入框用高对比实线描边                     | 灰阶面差 + 发丝内环或贴身柔影                |
| 浮层用 `border` 勾边                             | `--elevation-popover` / `--elevation-dialog` |
| 悬停出现高对比底色或字重跳变                     | 低对比灰阶底或仅提亮文字色                   |
| 菜单项冗余图标、1px 白框按钮                     | 去除冗余图标，按钮使用无框变体               |
| 彩色大面积铺底                                   | 灰阶面 + 文字色或 10% 淡底徽标               |
| 任意像素字号 `text-[13px]`                       | 字号阶梯类                                   |
| 把英文短标签或术语硬翻成中文（如「高」「最大」） | 保留英文原文                                 |

## 2. 色彩

基于中性灰阶（浅色派生自 `#171717` 透明度，深色派生自白色透明度）与单一强调色：

- **面层级**（由低到高）：`chrome`（外框）< `panel` ≤ `sidebar` / `background`（浅色 `#fcfcfc`）< `card` / `popover`。
- **文字三级**：`foreground` → `muted-foreground` → `text-tertiary`（过程信息、时间戳与元数据用 tertiary）。
- **强调色 `brand`**（浅 `#3b6ff5` / 深 `#6d97ff`）：选中态、链接、进行中与品牌标识。
- **语义色**（`success` / `warn` / `destructive`）：仅用于文字、图标或 10% 淡底，不做大面积实色填充。
- **半透明层**：选区 `--selection` 与行内代码 `--inline-code-bg` 采用半透明色。
- **深色层级**：深色模式下输入框托盘 `--composer-tray` 比输入卡片更深，保持嵌入层次。

## 3. 层级与阴影

阴影令牌只用于浮层与模态框；常规卡片、输入框与控件一律零投影，通过面差与 `ring-border-subtle` 建立边界：

| 令牌                  | 用途                                   | 构成                      |
| --------------------- | -------------------------------------- | ------------------------- |
| `--elevation-popover` | 菜单、下拉、补全、悬浮卡、回到底部按钮 | 发丝阴影环 + 软长投影     |
| `--elevation-dialog`  | 模态框                                 | 发丝阴影环 + 更长更散投影 |

新增浮层直接复用上述令牌，禁止自定义 `shadow-*`；如需新层级，在 `index.css` 浅色与深色两处成对添加。

## 4. 字号与字体

组件中只使用字号阶梯类，禁止 `text-[Npx]`。UI 字号按 `--moc-font-size`（默认 14px，12–20px 可调）等比缩放，代码与终端字号由 `--moc-code-font-size`（默认 13px，11–20px 可调）独立控制：

| 类             | 默认尺寸 | 用途                           |
| -------------- | -------- | ------------------------------ |
| `text-2xs`     | 11px     | 徽标、计数、kbd、分组小标题    |
| `text-xs`      | 12px     | 次要说明、元信息               |
| `text-ui`      | 13px     | 菜单项、列表行、控件、侧栏     |
| `text-sm`      | 14px     | 标题行、普通正文               |
| `text-chat`    | 14px     | 对话正文、用户气泡、输入框     |
| `text-title`   | 15px     | 区块标题                       |
| `text-heading` | 17px     | 弹窗标题                       |
| `text-mono`    | 13px     | 代码块、diff、工具等宽卡与终端 |
- 新增字号阶梯需同步登记到 `src/lib/utils.ts` 的 `cn` 配置，且不可与 `--color-*` 重名。
- 字重：正文 400，标题与选中项 500–600（仅 Logo 允许 700+）。
- 字体：内置 Noto Sans SC 可变 WOFF2（按需加载）；UI 预设支持 Auto / System / Noto Sans SC / Serif / Monospace，支持本机字体与上传字体包（TTF / OTF / WOFF / WOFF2 / ZIP，存放于 `{config_home}/web-fonts/`）。UI 字体同步应用于正文、控件、Mermaid、画板与沙盒 Widget；代码、编辑器与终端使用独立等宽字体。

## 5. 形状、布局与基础规范

- **圆角与同心规则**：小控件 `rounded-md`/`rounded-lg`，菜单与卡片 `rounded-xl`，模态框 `rounded-2xl`，输入托盘 22px / 内卡 16px（外半径 = 内半径 + `p-1.5`），用户气泡 18px，发送按钮圆形。
- **页面导航栏（`AppRail`，52px）**：位于 `chrome` 最左侧，顶部 `MocLogo` 与侧栏头 `h-12` 齐平，下方依次为会话 `/`、Image Playground `/image-playground`、插件 `/plugins`，底部为 Remote、设置与折叠开关。侧栏收起时导航栏常驻。
- **Remote**：只在本机导航栏和移动抽屉显示，任一入口运行时天线图标用 `brand`，待确认时用 `waiting`。登录申请置顶，展示入口、浏览器、地址和六位码；面板关闭时用通知处理。Direct 和 Cloudflare 共用状态行、访问地址与扫码操作，设置收在 `⋯`。二维码默认收起，一次只展开一个入口；保留浅色静区，窄屏时操作换至码下方。底部合并设备列表，标明入口和最近使用时间。撤销、重置等操作需确认。
- **会话栏**：行高 36px；会话列表项为 44px 双行（13px 标题 + 12px 时间/状态，间距 2px），行尾悬停显示操作菜单（同步支持键盘聚焦、右键与触屏）。栏头 `h-12`，底栏展示连接状态，均不画分割线。
- **产品更新**：连接点只表示在线状态。可更新时在 `moc` 右侧显示版本链接；下载时显示进度，安装后显示重启入口。无更新时不占位、不弹窗。
- **Tool Reports（`/reports`）**：经 `Settings → Tools → Report` 进入；按 UTC 月份统计去重问题与上报次数，支持按严重程度/工具/类别筛选分组，宽屏详情并排、窄屏接于下方，提供 `Copy as Markdown`。
- **图标**：统一使用 lucide，全局 `stroke-width: 1.5`，导航栏 20px，常规 `size-4`，辅助 `size-3.5`。
- **选中态与滚动条**：白底选中态用无描边 `bg-accent`；全站不使用 1px 描边白框按钮。滚动条细而半透明，指针移入滚动区后显示（局部可用 `[scrollbar-width:none]` 覆盖）。
- **增删统计与路径截断**：统一使用 `DiffStat`（`+N` 与等宽减号 `−M`，U+2212）。文件变更卡显示相对工作区路径，优先截断目录前缀以完整保留文件名。
- **对话列宽**：`.moc-chat-column` 取 `min(var(--moc-chat-max-width, 768px), 100cqi - 48px)`（Standard 768px / Wide 1024px / Full 100%），输入框与正文等宽。

## 6. 关键组件

### 6.1 基础控件原语（`src/components/ui/`）

业务界面统一使用内部原语（由 `src/design-system.test.ts` 守卫）：

- **Button**：零描边、零投影、无焦点外环。
  - `default`：反色主操作（`bg-primary text-primary-foreground`），用于 `Review plan`、`Approve & run`、`Save`。
  - `secondary`：无框柔灰（`bg-accent`），用于次要动作与选择器触发器。
  - `success`：10% 青绿淡底，用于 `Apply`、`Resume`。
  - `destructive`：10% 柔红淡底，用于 `Delete`、`Stop`、`Clean` 等危险操作。
  - `ghost`：透明态，用于 `Cancel` / `Close` 与图标按钮。
  - `bg-brand/10 text-brand` 仅用于激活态切换与状态徽标。
- **表单控件**（`Input` / `Textarea` / `SelectTrigger` / `Checkbox` / `Switch`）：采用柔灰填底（`bg-accent/65`–`70`），无描边无投影；未选中 `Checkbox` 用 `ring-1 ring-inset ring-border-strong`。
- **Badge / Card / Alert**：`Badge` 统一无描边 `rounded-md text-2xs`；`Card` 用 `ring-1 ring-inset ring-border-subtle`；对话流与侧栏内嵌卡用 `rounded-xl bg-code`；`Alert` 为无描边柔底。

### 6.2 输入框与状态条（Composer）

- **托盘结构**：欢迎页（最大宽度 688px）与会话页共用「灰托盘 `--composer-tray` + 内嵌白卡」；状态条位于托盘顶部（36px、`text-ui`、文字与输入区左右对齐），待发队列紧随其后。`!` 命令模式用 `ring-warn/50` 标识，拖拽文件时外层显示 `ring-brand/40`。
- **状态条**：有待办时显示任务进度与变更 chip；无待办有改动时显示 `✎ N files changed +/−`；都为空时显示 `Tips:` 与单条提示（末尾提供切换按钮）。
- **上下文指示器**：占一个圆环槽位，支持 5 种样式（`Zones` 默认 / `Pie` / `Level` / `Percent` / `Classic`）。告警色跟随压缩阈值（距阈值 10 个百分点内转 `warn`，达线或 ≥95% 转 `destructive`）。点击弹出简略 Popover（总量与分段占用条、分组明细、`Compact…` 原地确认与 `Details ›` 只读详情模态）。
- **状态触发器与原地钻取浮层**：右侧保留紧凑的 `xx tps` 触发器（MCP 异常时左侧附状态点）。点击打开单一浮层：上部为 `Usage` 摘要，下部为 `MCP` 与 `Skills` 菜单项；点选后在浮层内原地切换到带 `←` 返回栏的二级视图（`Esc` 逐级退回）。
- **发送按钮**：空闲时为 `size-8` 圆形反色按钮；运行中右端保留独立的 `Stop` 按钮，有草稿时在其左侧显示分体胶囊（左排队、右按偏好补充或中断；开启 `Queue on Enter` 后快捷键互换），所有动作经 Tooltip 标注快捷键。
- **引用控件**：输入框基于 CodeMirror 6，已落定的 `/命令`（含结构化参数）、`@路径`、技能、计划与交付物、`#N` 图片与 `#name` 文件渲染为灰底原子胶囊 `RefChip`（显示可读标题，用户气泡共用同一渲染）。
- **「+」上下文菜单**：按附件、命令与技能、会话产物分组，行尾以 `/`、`$` 提示输入前缀（点选 `Skills` 直接插入 `$`）；工作区文件与目录统一通过 `@` 搜索。`Plans` 与 `Artifacts` 仅在当前会话存在计划或面向用户的交付物（文档/组件/画板/生图）时作为带计数的二级子菜单出现，点选条目直接插入为可读引用胶囊，空组不留分隔线；`history://` 等内部协议仅用于手动补全与检查面板 `Internal` 分组。
- **附件与大文本**：图片以 40px 方形缩略图横排，左下角标 `#N`，右上角悬停浮起删除按钮（模型不支持图片时缩略图灰化并提示）；文件以 inline 附件条展示，音视频标注「原生输入」或「仅路径」。单次粘贴达到 1,000 字符或 4 行时折叠为 `#N` 文本胶囊，点击可就地编辑全文。
- **结构化提问（`ask-panel.tsx`）**：直接接管底部灰托盘，顶栏放置多题横向题签与 `Skip` / 收起按钮，选项无边框展示（含 `preview` 的单选自动双栏预览），下方复用输入白卡用于自定义补充；收起后缩为托盘顶部细条。

### 6.3 浮层、补全与模型选择器

- **统一样式**：菜单、右键菜单与补全浮层采用 `rounded-[10px] bg-popover/95 backdrop-blur-md p-1 shadow-[var(--elevation-popover)]`，无边框，选中标记用 `muted-foreground` 对勾。模态框为 `rounded-2xl p-6`，标题 `text-heading`，描述 `text-ui text-muted-foreground`。
- **斜杠命令补全（`CommandMenu`，宽 22rem）**：无行首图标；空查询按分组展示，输入后拍平高亮命中字符，不可用命令置灰。行尾仅对子命令项保留 `›`（状态类附可读当前值），不贴 `Required` / `Optional` 徽标；右侧独立面板（320px，窄屏降为内嵌区）展示二级子命令、参数说明或当前值。
- **`@` 路径与资源补全（`SuggestionMenu`，宽 28rem）**：标题栏按前缀语境动态显示 `Files` / `Skills` / `Plans` / `Artifacts` / `Session history` / `Tools` / `Resources`。工作区 `@` 路径拆分为文件名（命中高亮 `text-brand`）与目录（`dir=rtl` 左侧省略）；内部资源 URI 保持完整可读标题、语义图标与紧凑行尾标记，完整路径/URI 与说明置于侧边详情卡（288px）。
- **模型选择器**：触发器显示「模型 · 思考强度」且无下箭头。可搜索列表按 `Pinned` → `Recent` → 组合与供应商分组排列；侧边独立详情卡（锚定高亮行，右上角置无框图钉按钮）仅展示真实配置的字段（上下文、输出上限、多模态、思考强度、Fast Mode、价格），缺失项整段隐藏。

### 6.4 对话转写与活动流

- **消息与内嵌工件**：用户消息为右对齐 `bg-bubble` 无框气泡；助手正文直接落在主舞台。交互组件（`widget`）默认落在 `rounded-xl bg-widget-stage p-4 ring-1 ring-inset ring-border-subtle` 画布中，上方配极简眉标与悬停显露的操作钮；矢量画板（`sketch`）透明底融入主舞台（带底图时加轻发丝框），支持 `Hand-drawn` / `Clean` / `Blueprint` 三种风格。
- **过程折叠（Working / Worked）**：活跃段默认展开，标题带 `Shimmer` 与实时计时。`Settings → General → Collapse Work` 控制回复结束后的自动折叠：`Never` 保持展开，`Previous Turns`（默认）在发送下一条用户消息时收起当前轮，`All Turns` 在每轮结束时收起。收起后显示「Worked X +N −M」（无改动省略 `+N −M`）。
- **工作段**：中间正文将过程切为多段，正常交付只归组紧邻其前的过程。计划卡、子代理交付卡、正式答复、便签和常显告警留在原位；两侧工作段独立计时、统计改动，等待审批不计时。失败、中断或等待时保留中间正文。展开后左侧 `border-border-subtle` 发丝线收纳子行，外层与内层折叠标题在滚动时支持层级吸顶。宽屏（≥56rem）悬停顶层活动行时在正文左外槽展示时刻。回到底部按钮置于独立层叠上下文之上（`z-30`）。
- **轮次刻度轨（`TurnRail`）**：主对话区左侧 `2px` 圆端微阶梯纯灰阶扁横线（≥2 条用户消息显示，仅 1 条且内容超出一屏时亦显示）；左留白充足时常驻，紧凑时隐去并由左缘 20px 热区悬停覆盖正文（不挤窄对话列）；悬停单条刻度弹出跟手 `--elevation-popover` 预览卡（用户消息、助手摘要、`N / Total` 与时刻），点击跨页直达并轻闪目标气泡。
- **章节刻度轨（`MarkdownOutline`）**：左轨只定位用户轮次，右轨只定位当前助手正文的 H1–H6。至少两个标题时显示 2px 圆端短线，按层级递减，当前项用 `brand`。悬停或聚焦向左展开目录。右侧净空不足 44px、触屏或无悬停时仅在 `Overview` 旁显示目录按钮，不占正文列宽。
- **活动行与工具块**：活动行高 26px，整行 tertiary 灰（动词 + 目标 + 紧跟尾注），无卡片外框与行首图标。内置工具使用首字母大写的规范名，MCP/插件保留原名；会话工件（Widget / Sketch / Artifact）展示自然语言动作与标题，不暴露原始扩展名或 diff。失败时动词染 `destructive`，原始错误收进尾注后的静默失败徽标浮层；工具级警告同样收进尾注后的静默警告徽标浮层（常规分页落在尾注）。连续同类只读工具合并为 `Read (N)` / `Grep (N)`，合并组头汇总显示警告计数。
- **工具全局档位**：`Hidden` / `Brief`（`Ctrl+O` 切换），完整输出由单条点击展开至 `rounded-xl bg-code` 等宽卡。流式参数预览按终态形态渲染（`execute` 展示子调用树、`write`/`edit` 展示 6 行 `DiffCard`、`todo` 展示任务树），不吐原始 JSON。
- **告警与本地便签**：`NoticeRow` 为左缘对齐无框单行，多行详情默认折叠至 `Details`。`/debuginfo`、`/session`、`/compact-skills` 等本地命令输出渲染为 `NoteBlockCard`（同心圆角灰托盘 + 白卡），新便签默认展开，下一条消息后自动收为单行摘要。上下文压缩以居中发丝分隔条 `CompactionDivider` 随工作段一起折叠，悬停展示分阶段明细。
- **计划卡与审阅（`PlanCard` / `PlanReview`）**：对话内计划卡为 `rounded-xl bg-code` 轻卡（待审用主色 `Review plan`，其余用柔灰 `View`）。右侧审阅面板提供 `Plan` / `Diff` / `Source` / `Auto Review` 分段切换、版本切换、块级与行内批注及固定底栏（`Dismiss`、`Revise`/`Submit` 与执行分裂按钮）。主按钮初始为 `Approve & run`，之后沿用本浏览器上次审批成功的执行方式，不沿用模型、引擎或风险确认。
- **计划批注**：选区下划线、上标和段下批注编号同色，同段按批注 ID 从主题色板取色，一轮内不重复。整段批注或引文无法唯一定位时用左引导线。点击左侧计数折叠本段批注，点击选区展开定位；已提交批注默认隐藏，从顶栏查看。编辑器原位展开，仅保留正文、`Cancel` 和 `Save`。
- **权限确认与 Sandbox 设置**：`PermissionCard` 无外框、用左侧 2px 引导线标识挂起态，命令落在 `bg-code` 块内并高亮危险片段或可调授权范围；高危将 `Deny` 置首主色，常规将 `Allow once` 置首。`Settings → Sandbox` 置顶展示 `Allowed Folders` 与 `Allowed Commands`，正则模式原地展开三层可视化预览与试测卡。
- **后台任务状态色**：完成/主动停止用中性灰，`monitored` 非零退出、信号终止与停滞用 `text-warn`，超时与常驻服务意外退出用 `text-destructive`；仅失败、停滞或异常退出项进入工作流异常汇总。

### 6.5 右侧工作台、Overview 与终端

- **多标签工作台**：与主舞台同嵌于 `chrome` 内（`rounded-xl bg-background`，6px 间距，默认宽 560px），支持 `file` / `diff` / `changes` / `terminal` / `btw` / `jobs` / `agent` / `browser` / `swarm` 九类标签、拖拽排序、固定、最大化与上下分屏。顶栏 `h-12`，最左侧放 `Explorer` 抽屉开关（宽 ≥660px 并排、窄屏全宽切换），右端放最大化、`···` 与关闭钮。空白工作区与 `+` 共用居中搜索启动页（Launcher）。
- **Explorer 与预览**：抽屉顶栏 `h-10` 切换 `Files` / `Changes`，树行高 28px，目录仅留 chevron，文件复用 `file-icon.tsx`。会话空间顶层展示 `Plans / Artifacts / Widgets / Sketches / Images / Skills`，面向用户工件以自然语言标题展示并支持实时预览与热刷新；`Outputs / Jobs / Browser / History / Tools` 等内部运行空间默认折叠在底部 `Internal` 分组下。CodeMirror 编辑器与大图灯箱（`zoom-preview.tsx`）统一复用全局令牌。
- **Overview Panel（`Alt+O`）**：主舞台顶栏右上角单一图标按钮，浮层分三段：快捷入口、`Subagents` 运行组与 `Artifacts` 清单（条目悬停支持一键引用到输入框）。点击任意子代理条目直达主舞台 Full View（顶栏面包屑支持 `Alt+[` / `Alt+]` 切换同级，首条 `Task` 与交付 `YieldCard` 采用无框左引导线样式）。
- **终端**：xterm 懒加载，背景、光标与 16 色 ANSI 主题均从令牌派生；``Ctrl+` `` 切换或新建终端标签。

## 7. 正文排版（`.moc-prose`）

对话正文、思考块、计划正文与 Markdown 预览共用 `.moc-prose`（通过 `--moc-prose-size` 调字号）：

- **基础排版**：14px / 1.5 行高，硬换行与列表项间追加 0.4em，段距 0.8em；标题无下边框，低分屏自动微调粗体字距。
- **行内引用与图片**：有效文件/目录、会话 URI 与外链渲染为 `bg-accent` 行内胶囊（悬停显示完整路径或 URL）；有效图片内联展示（宽不超列宽、高不超 `70dvh`），点击进入全视口缩放灯箱。
- **代码与 Mermaid**：行内代码半透明底 4px 圆角；代码块灰底大圆角、无边框、悬停显示复制按钮；Mermaid 静态内联渲染，点击打开全屏预览并支持深浅主题切换与 PNG 导出。
- **表格与引用**：表格仅留水平发丝线，文本列保底可读最小宽度，超出时外层横向滚动；限高滚动时表头粘性吸顶。引用采用 2px tertiary 左线。
- **阅读控件**：仅用于助手正文（含流式输出）、Markdown 文件预览及 Plan 正文。文件和计划从顶栏打开目录，当前项跟随各自窗格的阅读位置。标题末尾的箭头折叠本节，保留子节选择；跳到隐藏目标时先展开路径。
- **长代码和宽表格**：普通代码块默认预览前 24 个源码行，支持换行、完整复制与放大。表格横向溢出时提供放大阅读，弹窗内固定表头与首列，支持复制 Markdown / TSV。操作按钮在悬停、键盘聚焦及触屏时显示。
- **选区浮条**：同一正文内选文显示 `Copy`、`Quote` 与 `Ask BTW`，计划审阅合并显示行号与 `Annotate`。引用和旁路提问只追加到对应会话草稿，不自动发送。
- **局部快捷键提示**：命令面板底栏保留 36px 提示条（`↑↓ Navigate / ↵ Select / Esc Close`）；文件分页空编辑区居中展示常用快捷键。

## 8. 动效

核心令牌位于 `index.css`（`--motion-fast: 140ms`、`--motion-normal: 180ms`、`--motion-panel: 220ms`；缓动 `--ease-standard` 与 `--ease-out-expo`），共享原语位于 `components/common/motion.tsx`（`FoldPanel`、`FadePresence`、`AnimatedHeight`、`DrillView`、`useFrozenValue`、`useDelayedFlag`），全局包裹 `<MotionConfig reducedMotion="user">`。

- **浮层与弹窗**：对称无回弹动效——Dialog 200ms 进 / 150ms 出；Popover / Menu / Select 180ms 进 / 140ms 出；Tooltip 140ms 进 / 110ms 出。受控弹窗用 `useFrozenValue` 冻结退场最后一帧内容。
- **面板与折叠**：侧栏、工作台与抽屉 220ms 进 / 170ms 出（拖拽调宽时临时关闭过渡）；折叠区复用 `FoldPanel`（180ms 展开 / 150ms 收起，长列表自动切换纯淡入淡出）。
- **原地钻取与防闪屏**：单浮层钻取联动过渡宽高与 `±8px` 轻位移；短于 150ms 的加载跳过旋转指示器。所有动效尊重 `prefers-reduced-motion`。

## 9. 改动检查清单

1. 优先复用 `index.css` 现有令牌；新增令牌时同步补充浅色与深色定义。
2. 仅使用令牌类与字号阶梯，类名合并使用 `@/lib/utils` 的 `cn`。
3. 在浅色与深色模式下核查对齐、面层级与聚焦态一致性。
4. 提交前运行 `pnpm exec biome check src && pnpm exec tsc -b --noEmit`。
