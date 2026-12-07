# moc WebUI 设计语言

本文记录 moc WebUI 的审美取向与视觉规范，是改动界面前必须读的约束。
令牌的唯一来源是 `src/index.css`，本文只解释意图与用法，数值以 CSS 为准。

## 1. 品味

视觉基准是 Devin 工作台的低对比灰阶、内嵌主舞台和紧凑浮层。moc 只保留一列会话栏，搜索与收起放在栏头，设置与插件放在底部，不设独立导航轨。

目标气质：**高端、大气、优雅、克制**。像一件做工好的工具，而不是一张信息海报。

### 1.1 核心原则

1. **安静优先**：界面退到内容后面。灰阶承担几乎所有信息层级，强调色只出现在「选中、链接、进行中」。
2. **发丝轮廓**：层级靠面的明暗差与柔影区分。窗框分区、输入卡和需要确认的卡片可加发丝轮廓（`border-subtle` / `border`），不用颜色加粗外框。
3. **静态的形**：控件的几何外观不随状态跳变。聚焦、悬停不加粗边框、不加外圈、不位移；悬停最多改文字色或给一层极淡底色。
4. **只显示有区分度的信息**：几乎所有选项都具备的能力（如「支持思考」）不做徽标；只保留能区分彼此的指示（图片输入、上下文长度）。图标同理：与文字重复的图标删掉。
5. **对齐是底线**：同一列的文字左缘必须对齐；删图标时要整组删，不能只删一半导致错位。不同性质的内容用缩进或字号区分，不用颜色堆叠。
6. **原文与本地化分工**：会话工作区（活动流、工具视图、diff、终端、任务与子代理工作块）、思考强度（`off` `minimal` `low` `medium` `high` `xhigh` `max`）、动词与 1–2 词短标签、专有名词、命令名、模型 ID 与具体配置字段名一律保留英文原文；描述性正文、配置项说明、空态引导与错误提示走用户语言 i18n。
7. **少即是多**：不放按键提示条、装饰性图标、占位插画、无意义的圆点。用户能通过帮助找到的信息，不常驻在界面上。

### 1.2 明确不喜欢的

| 不要                                   | 改为                                         |
| -------------------------------------- | -------------------------------------------- |
| 聚焦时边框变粗 / 出现 ring             | 聚焦前后外观完全一致                         |
| 卡片、输入框用高对比实线勾边           | 底色差 + 中性发丝轮廓或贴身柔影              |
| 浮层用 `border` 勾边                   | `--elevation-popover` / `--elevation-dialog` |
| 悬停出现强烈背景色、字重变化           | 低对比灰阶底或只变文字色                     |
| 菜单项前的冗余图标、弹窗底部的键位提示 | 删除                                         |
| 琥珀、蓝等彩色大面积底色               | 灰阶面；彩色只做文字或 10% 淡底徽标          |
| 任意像素字号 `text-[13px]`             | 字号阶梯                                     |
| 把英文术语翻成中文（「高」「最大」）   | 保留原文                                     |

## 2. 色彩

**中性灰阶 + 单一强调色**。浅色基于 `#171717` 的透明度派生，深色基于白色透明度派生，叠在任何面上都能自然混色。

- 面的层级（由低到高）：`chrome`（外框）< `panel` ≤ `sidebar` / `background`（侧栏与主舞台同底色）< `card` / `popover`。
  - 浅色：外框浅灰，侧栏和主舞台同为近白（`#fcfcfc`），输入卡及浮层白色。
  - 深色：保留相同的明度阶梯；文字和焦点标记在每一级保持可见。
- 文字三级：`foreground` → `muted-foreground` → `text-tertiary`。过程信息、时间戳、元数据用 tertiary。
- 强调色 `brand`（浅 `#3b6ff5` / 深 `#6d97ff`）：选中、链接、进行中、品牌徽标。
- 语义色 `success` / `warn` / `destructive` 只用于文字、图标或 10% 淡底，不做大面积填充。
- 选区 `--selection` 与行内代码 `--inline-code-bg` 用半透明，避免不透明色块。
- 深色模式不是浅色反转：托盘 `--composer-tray` 在深色下要比卡片**更深**，否则层级会反过来。

## 3. 层级与阴影

不用实线描边，阴影令牌只留给浮层与模态框：

| 令牌                  | 用途                                   | 构成                        |
| --------------------- | -------------------------------------- | --------------------------- |
| `--elevation-popover` | 菜单、下拉、补全、悬浮卡、回到底部按钮 | 发丝阴影环 + 软长投影       |
| `--elevation-dialog`  | 模态框                                 | 发丝阴影环 + 更长更散的投影 |

新增浮层一律复用上述令牌，不写新的 `shadow-[...]` 或 `shadow-xs/sm/md/lg`；常规卡片、输入框、搜索框与控件一律零投影，靠灰阶面差（`--composer-tray`、`bg-code`、`bg-accent`）与极淡发丝内环（`ring-border-subtle`）建立层级。需要新高度时先在 `index.css` 浅色、深色两处同时加令牌。

## 4. 字号

组件里只用字号阶梯类，**禁止 `text-[Npx]`**；所有阶梯按用户基准字号 `--moc-font-size`（默认 14px，12–20px 可调）等比缩放，等宽代码与终端由 `--moc-code-font-size`（默认 13px，11–20px 可调）独立控制：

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
- 新增阶梯名必须同时登记到 `src/lib/utils.ts` 的 `cn` 配置，且不得与 `--color-*` 重名，否则会被当成颜色类合并或抢占。
- 字重克制：正文 400，标题与选中项 500–600，不用 700 以上（logo 例外）。
- 字体：内嵌完整 Noto Sans SC 可变 WOFF2（100–900 字重，许可随资源分发）。UI 默认 Auto：按界面语言（含浏览器自动识别）与浏览器所在平台选择，非 macOS 中文界面优先内嵌字体再回退系统栈，其余使用系统栈；语言切换实时生效。外观预设提供 Auto / System / Noto Sans SC / Serif / Monospace，手动选择优先且不随语言改变。代码/终端仍默认系统等宽字体（`--moc-font-mono`）。两类字体均支持本机字体或上传 TTF / OTF / WOFF / WOFF2 / ZIP 字体包（识别可变字体，多字重/斜体归为同族），上传文件持久化在 `{config_home}/web-fonts/`；正文、控件、Mermaid、画板与沙盒 Widget 同步 UI 字体，代码、编辑器与终端使用独立代码字体。内嵌资源由 Vite 生成哈希 URL，仅在实际使用时下载并缓存。
- 正文 14px / 1.5 软折行行高，硬换行与列表项间追加 0.4em，段距 0.8em，标题只比正文大一到两级；纯文本消息按显式换行拆行，保持软折行紧、硬换行松的层次。

## 5. 形状与间距

- 圆角随尺寸递增：小控件 `rounded-md`/`rounded-lg`，菜单与卡片 `rounded-xl`，模态框 `rounded-2xl`，输入框托盘 22px / 卡片 16px，用户气泡 18px，主按钮圆形。
- 嵌套圆角要同心：外层半径 = 内层半径 + 内边距（输入框托盘 22px = 卡片 16px + `p-1.5`）。
- 菜单项紧凑对齐；侧栏行 36px、14px；会话列表为 44px 双行（13px 标题 + 12px 时间/状态，行间隔 2px；中文字面比拉丁字母显大，元信息须比标题小一级以上才分得出层级），「更多」按钮悬停时浮在标题行尾，右键弹出同一组操作；操作菜单在悬停、键盘聚焦和触屏下可用；会话头 `h-12`，底部不画分割线。
- 最左侧标签栏（52px，坐在 `chrome` 上）：顶部是与侧栏顶栏 `h-12` 齐平的 `MocLogo` 品牌标（点击返回会话 `/`），其下为会话 `/`、Image Playground `/image-playground`、插件 `/plugins` 三个页面标签，下方为设置与折叠；折叠只收起相邻侧栏，标签栏常驻。侧栏底部放绿点 + moc 连接状态，不画分割线。
- `Tool Reports`（`/reports`）经 `Settings → Tools → Report` 进入。月度总览区分去重报告和上报次数，严重程度分布可筛选列表。工具、类别和错误码相同的筛选结果归为一组，可展开选择其中一条报告。详情在宽屏并排，窄屏接在列表下方，支持 `Copy as Markdown`。
- 图标：lucide 全局 `stroke-width: 1.5`；标签栏图标 20px。
- 选中态统一：白底上用无描边的浅灰底（`bg-accent`）表示选中，分段切换不再用灰色轨道 + 白色浮起块；全站禁止 1px 描边白框按钮（`variant="outline"` 已从 `Button`/`Badge` 移除）。

- 滚动条细而半透明，指针进入滚动区才显现（类 macOS 浮层滚动条），代码卡、diff 卡底部不常驻灰条；规则在 `@layer base`，局部 `[scrollbar-width:none]` 可覆盖。
- 增删统计统一用 `DiffStat`：`+N` 与 `−M`（U+2212 减号，与加号等宽）；与正文同行时加 `font-sans` 并取所在行字号。
- 变更类文件卡片显示相对会话目录的路径，目录先截断、文件名完整保留。
- 对话列宽 `min(var(--moc-chat-max-width, 768px), 100cqi - 48px)`（Standard 768px / Wide 1024px / Full 100%），输入框与正文同宽（`.moc-chat-column`）。
- 图标用 lucide，描边 1.75px，常规 `size-4`，辅助 `size-3.5`。

## 6. 关键组件

### 基础控件原语（`src/components/ui/`）

所有业务界面统一经原语表达视觉，禁止绕回默认 shadcn 描边/投影/聚焦蓝环（由 `src/design-system.test.ts` 静态守卫）：

- **按钮（`Button`）**：零描边、零投影、聚焦无外圈跳变。
  - `default`：纯黑反色主操作（`bg-primary text-primary-foreground`），用于 `Review plan`、`Approve & run`、`Save` 等核心提交动作。
  - `secondary`：无框柔灰（`bg-accent text-foreground hover:bg-foreground/[0.09]`），用于 `Retry`、`Reload`、`Takeover`、`Acquire`、`View` 等常规次要动作与选择器触发器。
  - `success`：10% 青绿淡底（`bg-success/10 text-success hover:bg-success/15`），用于 `Apply`、`Resume`、`Resume AI` 等应用与恢复类正向行为。
  - `destructive`：10% 柔红淡底（`bg-destructive/10 text-destructive hover:bg-destructive/15`），用于 `Delete`、`Stop`、`Clean`、`Confirm reject` 等危险操作，不做大面积实心红填充。
  - `ghost`：透明静默态，用于弹窗取消（`Cancel` / `Close`）与图标按钮。
  - 柔蓝淡底（`bg-brand/10 text-brand`）仅表达**激活切换态与状态徽标**（如 `Plan` 模式激活、`On` 徽标），不作为通用主操作按钮。
- **表单（`Input` / `Textarea` / `SelectTrigger` / `Checkbox` / `Switch`）**：无 `border-input`、无 `shadow-xs`、无 `focus-visible:ring`。输入框与下拉触发器统一采用柔灰填底（`rounded-lg bg-accent/65` / `bg-accent/70`，悬停与聚焦仅微调至 `bg-accent`）；`Checkbox` 未选中态用 `ring-1 ring-inset ring-border-strong`。
- **徽标与卡片（`Badge` / `Card` / `Alert`）**：`Badge` 统一无描边 `rounded-md text-2xs`（`secondary` / `brand` / `success` / `warn` / `destructive`）；`Card` 零投影发丝内环（`ring-1 ring-inset ring-border-subtle`），对话流与侧栏内嵌卡统一 `rounded-xl bg-code`；`Alert` 全变体无描边柔底。

### 输入框（composer）

- 欢迎页：左齐品牌标题、托盘输入卡、状态与目录入口构成居中窄列，最大宽度 688px。会话页与欢迎页统一将输入白卡嵌在灰托盘（`--composer-tray`，纯色无描边无投影，只靠底色与白卡区分）；会话页顶部保留状态条，待发队列排在其后。
- 状态条（36px、13px）文字与输入文字左右对齐（距托盘边 22px）。三种状态：有待办时左侧任务进度（可展开列表）、右侧本会话改动 chip（文件数 +/−）；无待办但有改动时左侧「✎ N files changed +/−」（14px、与 +/− 同字体同基线），右侧不放按钮；都没有时左侧「Tips:」+ core 下发的随机 tip，进入会话与发送消息时换一条，末尾提供手动刷新按钮随机切到下一条；放不下时右缘渐隐，悬停后匀速平移到末尾。状态条右侧不常驻子代理计数 chip（`/agents` 仍可由命令直达）；变更入口点击切到变更分页；会话页输入框不放占位文案；上下文圆环弹简略上下文 Popover（占用条 + 各分块与 Free space 的 token 和窗口占比；每次模型请求结束、工具结果写入、压缩与模式/模型切换后合并重读 `session/context`，圆环即时更新），底部左侧 `Compact` 在浮层内原地切换至确认视图（可附带聚焦说明，支持 Enter 提交与 Esc 返回总览，防误触）、右侧 `Details` 再进大尺寸 Context 模态；详细模态保持纯净只读，不重复放手动压缩。不放快捷键提示、cwd/分支（会话头已有）和运行态。
- 状态条与欢迎页右侧保留紧凑的 `xx tps`（无输出时 `— tps`）触发器，MCP 存在异常或握手中时在左侧透出轻量状态点/加载标；点击打开**单一浮层**（原地钻取，不做嵌套双浮层重叠）：总览上部为整块可点击的 `Usage` 摘要（右侧费用 + 四列等宽 `Input` / `Output` / `Cached` / `Speed`，草稿或零调用时收敛为 `No usage yet`），下部发丝分隔线接全宽 `MCP` 与 `Skills` 菜单行（带状态点与 `N loaded` / 总数）；点选任意项在浮层内原地切换至带统一 `←` 返回顶栏的二级视图（`Usage` / `MCP` / `Skills` 及 `/agents`），`Esc` 从二级退回总览、再按关闭。用量包含子代理，缺失缓存统计或不完整定价显示 `—`；Usage 详情顶部三格核心指标卡用 `bg-code`（避免深色下与浮层同色）加下方精简键值行；Skills 内嵌通栏搜索条、整行可点并在现有文件面板查看 `SKILL.md`，仅已加载项显示 `Loaded` 品牌淡底徽标、仅手动项显示 `Manual`，描述限两行、来源精简为短作用域。
- 托盘内的输入白卡无描边无投影，直接靠底色差与灰托盘区分，点击输入均不改变轮廓。状态描边 `ring-warn/50` 表达 `!` 命令模式而非焦点。
- 点击卡片空白处聚焦输入；拖拽文件时外层出现 `ring-brand/40`。
- 发送按钮：`size-8` 圆形、`bg-foreground` 反色，禁用时降为 tertiary。会话运行中且有草稿时拉长为 `ButtonGroup` 分体胶囊：左半 secondary 浅灰底 + 列表加号图标，排队（Ctrl+Enter）；右半保持主色箭头，按「运行中发送」偏好补充或中断（Enter）。开启「Queue on Enter」后两键互换（Enter 排队、Ctrl+Enter 补充或中断），按钮位置不变，tooltip、占位文案与快捷键列表随之改写。两半与空闲发送按钮都用 tooltip 标注动作与快捷键。Shift/Alt+Enter 换行。
- Plan chip（`bg-brand/10 text-brand`）只在 plan 模式下出现，点击退出；入口是 `/plan` 与 Alt+J。`/plan` 补全选中或其后键入空白即切换（再输一次退出），命令不留在输入框，其后文字保留为草稿。
- 输入框是 CodeMirror 6（`ComposerEditor`），文本模型仍是纯字符串；有效引用渲染成引用控件（`RefChip`）：`rounded-md bg-accent` 灰底小胶囊，低饱和类型色图标（`file-icon.tsx`，与文件树、补全菜单、附件条共用）+ 短名，悬停 tooltip 给完整路径或说明，原子范围（光标跨过、退格整体删除）。认的引用：开头的已知 `/命令` 及其已落定的非自然语言参数（子命令、枚举、动态选项、路径、数值等统一收拢进同一胶囊，命令名正文色、参数 muted 色；自然语言正文留在胶囊外；带非自然语言参数的命令胶囊可点击展开参数编辑浮层修改或清空参数）、存在的 `@路径`、`skill://` 等具体资源 URI（经 `resource/inspect` 校验）、`#N`（本条第 N 张图，图标换成缩略图）与 `#name`（按路径引用的文件）。逐字键入中的那个 token 不成形，敲空白、移走光标、失焦、补全选中或粘贴后才变成控件。用户消息气泡用同一控件渲染正文引用，支持点击打开文件/目录或放大图片，复制时带出原始 token。
- 输入卡左下是「+」（`AddContextMenu`）：Upload files（浏览器本地文件）、Server files（core 所在机器的文件选取器，多选、显示大小，选中直接按路径引用不复制），以及 Files / Folders / Commands / Skills / Plans / Session history / Artifacts。后者只向光标处插入 `@`（文件、目录各带类型过滤）、`/`（仅空输入框）或 `skill://` 等前缀并弹出现有补全，不另做搜索面板；插入与打开选取器都在菜单完全关闭后执行，避免被当作外部点击关掉。
- 图片附件：40px 方形缩略图（`object-cover` 铺满、`rounded-lg`、发丝 ring），左下角半透明底 `#N` 序号（与正文 `#N` 对应，删图后后续序号前移并改写正文），点击放大；删除是 20px 灰阶浮起圆钮（`bg-popover` + `--elevation-popover`，muted 图标，悬停变正文色），骑在右上角外凸 6px，悬停、键盘聚焦或触屏时出现，缩略图间距 12px 保证徽标不压邻图。模型不收图片时仍可添加图片，缩略图灰化并显示浅黄色警告条，悬停说明当前模型不支持图片输入；发送只提交其余内容，图片与编号留在草稿并弹出警告，纯图片不发请求。切换到支持图片的模型后恢复正常。
- 文件附件：缩略图下一行的 inline 附件条（图标 + `#name` + 大小，上传中图标换成旋转加载）。加入时在光标处插入 `#name`；上传到会话目录 `uploads/<sha256>/`，同内容只存一份、不重复传输；草稿会话在发送建出会话后才上传。core 只把路径与大小告诉模型，不内联内容。
- 大文本粘贴：单次达到 1,000 个 Unicode 字符或 4 行时收成 `#N` 文本胶囊；草稿内保存独立占位与原始内容，显示序号接在图片后，避免与图片重号。输入框上方展示两行摘要、行数和字符数，点击查看并直接编辑全文，修改即时写回草稿并同步摘要与计数；编辑区保持原预览的灰底、等宽字体、圆角与滚动高度，聚焦不加描边。移除引用即不再发送；复制到外部应用还原当前文本，跨输入框复制携带载荷。发送、排队与 Ask 补充回答在引用位置单次展开当前文本，不编辑时保留 CRLF、缩进和首尾空白，不递归解释文本里的占位。
- 结构化提问（`ask-panel.tsx`）：不往对话流插入大表单卡片，直接接管底部灰托盘（`--composer-tray`）——顶栏 36px 槽承接多题横向题签（已答绿勾）与右侧固定槽位 `Skip` / 收起箭头，正文与无边框选项行（单选左侧数字 + 选中行尾品牌色勾，多选左侧小方框 + 右侧快捷键号，含 `preview` 的单选自动双栏 `.moc-prose` 悬停/高亮实时预览）直接落在托盘内；下方复用同款输入白卡承接当前题的自定义回答或已选项补充说明（按当前是否已选选项动态切换占位文案，屏蔽 `/` 命令与 `!` bash，保留多行编辑、图片/草图、文件上传与 `@` 引用，草稿按题隔离不干扰普通消息草稿）。按 `Esc` 或点收起缩为托盘顶部细条并恢复正常输入框，细条右侧保持与展开态相同的 `Skip` / 展开箭头槽位以防误触；全部问题已选或已填后启用 `Submit`。

### 浮层

- 菜单、下拉、右键菜单、`/` 与 `@` 补全统一：`rounded-[10px] bg-popover/95 backdrop-blur-md p-1 shadow-[var(--elevation-popover)]`，无 border；菜单项 `rounded-md`，图标 muted。
- 补全对齐输入文字一侧，欢迎页向下、会话页向上优先，空间不足时翻转；不夺取输入焦点。
- 斜杠命令补全（`CommandMenu`）：不放冗余行首图标，浮层宽 22rem；空查询 `/` 按分组聚类，输入过滤词时拍平排序并高亮命中字符，当前上下文不可用的命令置灰并在二级面板说明原因。行尾不展示原始 BNF 语法，只留轻信号：无参留空，有二级菜单给 `›`（状态类附当前值），自由文本参数给 `Required` / `Optional`。二级面板（320px）锚定在当前高亮行旁（优先右侧、放不下翻左，窄屏降级为列表远端内嵌区），按命令形态自适应为可交互子命令/枚举菜单（支持 `→`/`←` 键盘与鼠标进入，选中一律先填入输入框待回车确认，当前生效档位用 `muted-foreground` 勾标记，MCP server 带运行态小圆点）、结构化参数卡（参数名 + `Required`/`Optional` + 用途与留空默认行为）或精简说明卡。敲空格进入参数区后无缝切到阶段二：子命令/动态参数展示候选列表（含 `/mcp reconnect `、`/compact-skills cleanup ` 多级钻取），自由文本参数展示非阻塞参数引导条与输入框末尾淡色行内占位提示（`ghostHint`），必填参数留空回车时轻强调缺省。
- `@` 路径与资源补全（`SuggestionMenu`）：候选拆成文件名（命中字符 `text-brand`）+ 所在目录（tertiary，`dir=rtl` 从左侧省略保留近端目录），浮层宽 28rem；当前高亮项的完整路径与说明展示在侧边独立详情卡（288px，窄屏降级为远端内嵌栏）。 `@` / URI 补全在命令参数内优先于阶段二参数浮层。
- Context 模态的消息目录：每条前的小圆点按来源着色（用户输入 `chart-1`、模型输出 `chart-5`、工具结果与手动命令 `chart-6`、运行时注入等合成消息 `chart-7`、其余 `chart-3`），标题后跟线上 role 的等宽灰徽标；目录顶部有多选筛选浮层，可按来源（Origin）、线上角色（Role）与正文可见性（Readable / Hidden）组合筛选当前页，已选条件以可移除胶囊排在栏内。正文里的工具调用渲染为卡片（工具名、call id、逐项参数），不显示协议原始 JSON。
- 分隔线 `bg-border-subtle`；分组标题 `text-xs font-medium text-muted-foreground`（补全里用 `text-2xs text-text-tertiary`）。
- 选中标记用 `muted-foreground` 的勾，不用强调色。
- 模态框 `rounded-2xl p-6`，标题 `text-heading`，描述 `text-ui text-muted-foreground`。

### 模型选择器

- 触发器只显示「模型 · 思考强度」，不带下箭头。
- 浮层是可搜索列表：顶部「Recent」列出 core 记录的最近使用（完整 selector，条数由 `[models] recent` 配置，搜索时隐藏），其后是组合与按供应商分组的模型。详情卡是锚在高亮项旁的独立浮层，与该行顶端对齐，优先在列表右侧、放不下时翻到左侧，行滚出列表时隐藏；展示上下文、输出上限、图片输入、思考强度、Fast Mode 与价格。
- 只显示模型真有的信息：Fast Mode 开关只在模型配置 `fast_mode = true` 时出现；价格只在配置了 `pricing` 时出现，缺失就整段隐藏，不写「未知」。

### 徽标

- 用 `Badge variant="brand"`：`text-2xs`、`bg-brand/10 text-brand`。颜色随状态变化的才允许手写。

### 对话转写

- 用户消息：右对齐灰色气泡 `bg-bubble`，无边框。
- 助手正文直接落在主舞台上，不套卡片。内嵌交互组件（` ```widget ` 或 `src="artifact://widgets/<name>.html"`）默认（`chrome="flush"`）落在零投影柔和灰阶发丝画布（`rounded-xl bg-widget-stage p-4 ring-1 ring-inset ring-border-subtle`，浅 `#f5f5f6` / 深 `#101010` 略沉于主舞台使内部白卡与浮层自然浮起）中，iframe 保持透明、`14px` 正文字号并本地预加载 Tailwind v4 与全量语义令牌；画布外上方设一行与正文左对齐的极简眉标，左侧只放点击图标与 `Interactive` 徽标（不展开冗长标题），右侧常驻低透明操作按钮组并在悬停/聚焦/触屏时显影、不遮挡画布内容；仅在显式 `chrome="card"` 或切源码时展示带边框卡片顶栏。
- 内联矢量画板（` ```sketch ` 或 `src="artifact://sketches/<name>.json"`）：默认无重外框、透明底自然融入主舞台（带截图底图时套轻量 `rounded-xl ring-1 ring-inset ring-border-subtle`），支持自动分层正交排版（`elkjs` 懒加载）、自由构图与归一化截图批注；提供三种可配视觉风格预设（默认手绘 `Hand-drawn`、几何 `Clean`、蓝图 `Blueprint`，在 `Settings` 与画板顶栏均可实时切换并同步深浅语义色板）；上方设极简眉标，悬停显影 `Edit in Sketch`、风格切换、侧栏打开、源码查看与 PNG/SVG/`.excalidraw` 导出，用户编辑与新建画板均以不可变递增版本（`artifact://sketches/<base>-vN.json`）落盘，绝不覆写历史版本。
- 过程（思考、工具调用）完成后默认折叠成一行「Worked X +N −M」，不附活动摘要（+N −M 为该段全部工具含子调用的改动行数，复用 `DiffStat`，与「Worked」同字体同字号共用基线、降到 75% 不透明度，无改动不显示），展开后左侧一条 `border-border-subtle` 发丝线收纳，发丝线对准 chevron 中心，子行文字与标题左缘对齐，展开/收起带轻量收拢淡出（长列表降级纯淡出，稳态不锁 `overflow-hidden` 以保住粘性标题与时间槽）。中间正文把过程切成多段：进行中的轮次收起已被正文收尾的段，当前活跃段包进可点击动态标题折叠组（默认展开，不加行首小图标，标题带 `Shimmer` 扫光、实时计时与切词过渡，按「MCP 连接 → 活跃工具描述或动作与目标 → 思考小标题或单行贴右滚动思考片段 → 默认 `Working`」推导）；轮次完成后整体再收进一行外层「Worked」（时长与内层同一口径，算到最终回复开始），只露出最后一段正文，展开外层后各段仍折叠、中间正文可见（没有中间正文时直接列出活动行）。计划卡、告警与子代理成功交付的 `yield` 卡片始终显示在折叠之外；子代理结果按到达顺序进入活动流，与普通工具输出一起折叠，遵循工具全局档位并可单独展开；后台任务成功或停止只更新原工具行，异常按下述任务规则展示。展开后滚动时过程标题钉在顶端，内层标题叠在外层之下，子活动标题再叠其下；点击钉住的标题收起时，把标题滚回视口顶端。顶层活动行悬停时在正文列左外侧固定槽显示发生时刻（tertiary `text-2xs`，各级缩进对齐到同一槽），主舞台不足 56rem 时不显示。对话容器与正文滚动区分别使用 `isolate` 建立层叠上下文，回到底部按钮的动画外层使用 `z-30`，始终压在正文及粘性标题之上。悬停只变文字色，不出现底色块。
- 告警与错误通知（`NoticeRow`）：不做大面积彩色铺底或彩色实线边框，与对话流同左缘对齐为无框单行（`text-ui`，`size-3.5` 图标）；语义色只给图标、重试倒计时标签（`text-warn`）和终态错误首行摘要（`text-destructive`），普通告警正文用 `text-muted-foreground`，重试原因用 `text-text-tertiary`。多行诊断/上游原文/排查建议（或超长单行）默认折叠，点击行尾 `Details` 后展开到左缘对齐的 `rounded-xl bg-code` 灰底容器（右上角悬停提供复制）；慢请求等瞬态提醒在恢复输出或结束时自动退场，同一回合重试时清掉前一次失败遗留的终态错误，避免新旧告警叠堆。
- 计划卡（`PlanCard`）：采用 `rounded-xl bg-code` + `ring-border-subtle` 无投影灰底轻卡，左侧直接放细线图标（不套灰圆壳），右侧待审阅态用纯黑主钮 `Review plan`、已通过/查看态用无框柔灰 `View`。计划卡与审阅面板均提供「不执行」，处理后原操作槽改为「恢复待审」（success）；状态使用中性灰，中文界面明确显示中文，避免与工具权限拒绝混淆。恢复只重新加入待审，不自动执行。
- 本地命令便签（`NoteBlockCard`）：`/debuginfo`、`/session`、`/compact-skills` 与插件多行/长输出脱离普通告警与助手正文，复用输入区同款「外层灰托盘（`--composer-tray`，`rounded-[16px] p-1.5`）+ 内嵌净面卡（`rounded-lg bg-card ring-border-subtle`）」同心圆角轻卡；空闲态自成独立轮次，运行中并发触发则外置在当前轮次底部而不劈裂活跃工作块。顶栏落在托盘内且与内卡正文左缘严格对齐，展示等宽命令名、时间（折叠态切单行摘要）与折叠箭头，刷新/复制/关闭操作钮默认隐去并在悬停、聚焦、触屏或加载中显影；`/debuginfo` 顶部置三格 `bg-code` 核心指标（总调用、成功率、压缩次数）配无网格线悬停明细表（零异常以 `—` 淡显，去冗余进度条）；`/session` 顶部提炼标题、点击即复制的 ID 胶囊与总占用，工作目录/日志/附属目录收敛至统一 `bg-code` 路径槽（复制钮悬停显影），活跃命名空间去行首图标保持左缘齐整并在行尾悬停显影打开箭头，空目录默认折叠收敛；`/compact-skills` 警告区收拢进 `bg-code` 轻槽与左发丝线列表（不逐行重复图标）；Markdown 与纯文本复用 `.moc-prose`（`--moc-prose-bg: var(--card)`，内嵌代码块天然成层）并对超长输出提供底部渐隐与原地展开。
- 上下文压缩分隔条（`CompactionDivider`）：`context_compaction_started` / `context_compacted` 不再藏入活动流单行截断，改为对话流内常显的居中发丝分隔线（进行中带旋转加载，完成后标注压缩前后 token 变化）。
- 工具权限确认（`PermissionCard`）：去卡片外框直接融入对话流末尾，用左侧 2px 垂直引导线（高危 `border-destructive/50`，常规 `border-border-strong`）标识挂起态，标题、说明、代码卡与操作条严格同一左缘对齐。首行合并图标、精炼主标题、分类胶囊（高危 `bg-destructive/10 text-destructive`，常规 `bg-accent`）与右侧 `text-2xs` 等宽元信息（规范工具名与可选规则来源）；自然语言风险/理由回归无衬线正文（补充附注降为 tertiary）；命令与路径落在无描边 `rounded-xl bg-code` 块内，单行 `&&` 复合命令默认按顶层逻辑步断行并可切换原文，命中危险子句用 `bg-destructive/10 text-destructive` 局部高亮，右上角悬停提供复制；操作条紧贴主体左对齐排开，无边框无焦点外圈，高危将 `Deny` 置首主色、`Allow once` 淡红底、`Allow for session` 弱化幽灵态，常规将 `Allow once` 置首主色。
- 取消、中断及其他未正常结束的轮次仍保持过程折叠，折叠外常显单行原因；仅末尾空闲且可写的轮次提供文字 `Retry`，悬停栏不重复提供入口。已有终态错误行承载该入口，避免重复提示。历史回放沿用持久化 `finish_reason`，旧记录缺少终态时仅提示末尾轮次未完成，不猜测具体原因。
- 后台任务：模型通知原文不进入对话展示模型；进程结束与通知送达按会话内任务 ID 合并，实时、历史与跨页回放遵守同一规则。原工具行显示任务描述、状态与耗时：正常完成随过程折叠；主动停止（`stopped`）保持中性灰；`monitored` 非零退出（`exit N`）仅状态尾注用温和警示色 `text-warn`，不标失败红叉也不进入异常汇总；超时（`timed out`）与 `persistent` 常驻服务意外退出（即便 `exit 0`，显示 `exited unexpectedly` 并附退出码或信号）属于明确失败（`text-destructive`）；未记录停止意图的信号终止（优先展示规范信号名如 `SIGTERM`，缺失时显示 `no exit code`）与停滞（`stalled`）使用 `text-warn`。仅明确失败、停滞或信号终止/无退出码结束的摘要（描述 + 状态 + 日志入口）收进工作流异常汇总，单条、多条及仅有任务通知的工作段均可随 Worked / Working 折叠；同一轮多条异常合成默认折叠的一组。语义色只标状态，摘要不展示任务 ID、完整命令、绝对路径或内部日志 URI。完整输出点击进入现有 ANSI 日志查看器，与工具输出共用兼容生产构建的 ANSI 组件入口；任务管理沿用 Jobs 面板。
- 活动行只有文字：整行同一档 tertiary 灰（动作与对象同色，悬停整行提到 muted），比「Process」标题低一级；常态不放图标，也不开 `tabular-nums`。工具标题与 TUI 对齐：内置工具用首字母大写的规范工具名（`Bash` / `Read` / `Edit` / `Write` / `Grep` / `Find` / `Execute` / `Todo` / `WebFetch` / `IRC` / `Sidekick` 等，手动命令为 `! Bash` / `!! Bash · excluded from context`），MCP 与插件工具原样保留原始名称；思考行流式时显示 `Thinking` 与实时计时，完成后显示 `Thought for X · N tokens`（旧会话无耗时时显示 `Thought`）。文件类对象（`Read` / `Edit` / `Write`）只显示文件名与行范围，完整路径放悬停提示。失败时动词染成 destructive，尾注后紧跟失败徽标（与警告徽标同构，见「工具与思考块」）；前台 `Bash`（含 `! Bash` 与刷新后的历史回放）与后台任务保持同口径：普通非零退出（`exit N`）与未记录停止意图的信号终止不视为工具失败（动词保持中性、不标红叉、不计入活动组失败数，仅尾注用 `text-warn` 展示退出码或信号名，且仍可展开查看输出），主动停止/取消（`stopped` / `Cancelled`）保持中性灰，仅超时、输出超限及 `[sandbox:` / `[limits:` / `[E_` 等基础设施或策略错误按失败标 `destructive`；内置工具导流分两态呈现且常态均不展开面向模型的原始提示或 JSON——纯只读 `bash` 透明转发执行后标题保持中性（执行出错按普通失败标 `destructive`），对象后紧跟紧凑品牌淡底徽标（`bg-brand/10 text-brand` + 转发图标与目标工具名，悬停 Tooltip 如 `已转交内置工具 Grep 执行` / `Ran via built-in Grep`），简略档不铺正文、展开后剥离模型提醒行；写/改类 `[E_PREFER_BUILTIN]` 拦截未执行标题用警告色 `text-warn` 且不标失败图标，对象后紧跟紧凑警告淡底徽标（`bg-warn/10 text-warn` + 转发图标与目标工具名，悬停 Tooltip 如 `未执行，已提示改用内置工具 Edit`），折叠与简略档仅留标题行，主动展开时展示原命令与面向人类的本地化摘要；行首不插图标，保证整列动词左缘对齐。

### 右侧工作台与文件面板

- 右侧检查面板按会话独立持久化（`moc-web-panel-v1`），采用统一实例多标签页工作台（`file` / `diff` / `changes` / `terminal` / `btw` / `jobs` / `workflows` / `workflow` / `agent`），支持 `@dnd-kit` 组内排序与跨组拖动、预览（斜体）/ 固定（`pinned` 排最前）、脏标记圆点、中键关闭、右键菜单、溢出搜索下拉（`⌄`）、最大化（`⤢` 或双击标签条空白处）与最多上下两组分屏（shadcn `Resizable`）。
- 宽屏时检查面板与主舞台同质嵌在 `chrome` 窗框内（纯净 `rounded-xl bg-background`，零多余硬描边，留等宽 6px 呼吸缝，默认 560px 且按左侧实际占用动态保底主舞台宽度）；最大化时隐藏而不卸载主舞台，占据全部内容宽度。主顶栏 `h-12` 对齐左栏与主舞台基线，主操作按钮统一 `size-7`（16px 图标）；标签 `h-8 rounded-lg text-ui` 带 3.5 号图标，聚焦组选中 `bg-accent font-medium`，未选中悬停 `surface-hover`，标签条下不画分隔线。宽度不足以容纳全部标签时，动态居中当前选中标签并两端渐隐；指针停在标签条上时支持滚轮横向平移查看两侧被遮挡的标签。列宽与分屏拖拽柄悬停/拖动一律保持中性发丝灰阶，不用强调色竖线。
- **会话 Overview Panel（`Alt+O`）**：主舞台顶栏右上角常驻单一无框图标按钮（紧邻右侧面板开关，收纳原独立 `Jobs` 顶栏入口；有子代理运行/失败或待审计划时右上角透出轻量 `size-1.5` 状态点），点击弹出 `--elevation-popover` 浮层，分三段：顶部 `Overview` 快捷入口（`Changes` 附 `DiffStat`、`Files`、`Terminal`、`Browser`、`Jobs`、`Workflows`）、中部 **`Subagents` 实时运行组**（状态统计 + `+` 快捷派发 + 按 `Running → Queued → Failed → Completed → Stopped` 排序的紧凑条目，悬停透出 `Open in side panel` / `Stop` 小图标）、底部 `Artifacts`（合并会话 `Plans` 与 `artifact://artifacts` / `artifact://widgets` / `artifact://sketches` 工件，无内容时整段隐藏；统一展示自然语言标题而非内部文件名——Plan 沿用 `plan.title` 并置顶，Widget、Sketch 与 Artifact 结合后端内容嗅探、消息围栏/链接文本与人性化名称回退，按最近修改时间倒序排列并细分 `Doc`/`Image`/`Data`/`Code`/`Widget`/`Sketch` 图标与角标，真实 URI 退居悬停提示，右侧工作台标签同步使用自然语言标题）。
- **子代理直达 Full View**：主对话流不插入厚重运行组卡片，且全站不放冗余的 `Full View` 按钮——点击 Overview Panel、对话活动流（`SpawnAgent` / `WaitAgent` / `MessageAgent` / `Subagent result`）、`/agents` 浮层、Launcher 或侧面板顶栏里的子代理条目/标题即直接进入主舞台 Full View。Full View 顶栏面包屑末段在存在多个兄弟子代理时可展开同级切换浮层（支持 `Alt+[` / `Alt+]` 循环切换与 `Esc` 逐层返回），右侧以收起图标直接返回主会话（不在侧面板打开）；首条父任务以无框左引导线块（`Task · 耗时 · +N −M`，超长底部渐隐并可就地展开）自然融入对话流顶部，成功交付的 `yield`（`YieldCard`：与首条 `Task` 同款 `border-l-2 border-border pl-3.5` 无框左引导线块，默认展开完整渲染 `.moc-prose` 报告、顶栏支持收起为单行摘要与悬停复制，含 `output_schema` 的 `result` 时附可展开 `bg-code` JSON 区块）直接呈现在 `Worked` 之外的正文位置，底部 `SubagentComposer` 按运行态明确区分 `Inject` 与 `Wake`。
- 右侧检查面板顶栏最左侧仅放单一的 `Explorer` 抽屉开关（有变更且收起时右上角透出轻量品牌点，不设独立竖向导航轨，默认收起以减少初见复杂度）；中段为标签条与紧跟末标签的 `+`（空白起始画布且未开抽屉时隐藏多余 `+`）、按需显露的溢出搜索 `⌄`（溢出或 ≥4 标签时才出现）；右端固定 3 个窗口控制钮：最大化、`···` 布局与快捷菜单（收敛上下分屏/合并、Quick open、New terminal、Files/Changes 与 Close all）及面板开关（主舞台头部此时隐藏同一开关）。面板宽 ≥660px 时 Explorer 抽屉（216–380px 可拖，默认 248px）与内容组并排；窄于 660px 时 Explorer 在顶栏下方整洁全宽切换（无遮罩、不遮挡标签条），选中文件或切换标签自动切回内容区。
- 空白工作区与 `+` 共用「起始画布 / New tab（Launcher）」视图：不在标签条中占位（已有标签时点 `+` 高亮按钮并取消标签选中态；仅主动点击 `+` 时自动聚焦搜索框，避免作为默认首页抢夺主对话焦点）；居中柔和灰底搜索框 + 2 列高频工作台无框轻卡 + 轻量次级动作行 + 按需出现的会话动态上下文；输入关键词后切换全量分组检索列表（Esc 清空或退回原标签）。
- Explorer 抽屉顶部统一 `h-10` 单行无框 `Files` / `Changes` 切换与 1–2 个精炼操作钮（`Files` 仅保留 Quick open 与 `···` 下拉收纳新建、上传、刷新、折叠与显示隐藏文件），其下 `Files` 独占一行根目录选择器（工作区显示完整目录名 / `Session`），与各子面板次级头栏 `h-10` 水平齐平。
- 树行高 28px、`text-ui` 正文色、每级缩进 12px，行左右各缩 8px 并带 `rounded-md`：悬停 `surface-hover`、选中 `bg-accent`；目录只留 chevron，不放文件夹图标，文件复用 `file-icon.tsx` 按扩展名映射低饱和类型图标；agent 改过的文件行尾一个 brand 小圆点。
- 会话空间命名空间（`plans` / `artifacts` / `widgets` / `sketches` / `outputs` / `jobs` / `browser` / `history` / `skills`）显示英文标签，行尾用 tertiary 等宽字回显原始 URI；`artifact://widgets/*.html` 在编辑区默认以沙盒实时预览呈现（支持一键切源码、重置与导出），`artifact://sketches/*.json` 默认以矢量画板预览呈现（支持一键 `Edit in Sketch`、切风格与切源码），`artifact://artifacts/*`、`artifact://widgets/*.html` 与 `artifact://sketches/*.json` 均支持跟随 `write`/`edit` 热刷新，其余只读文本保持源码查看。
- 文件头部的路径是 sans 面包屑：细箭头分隔，前段 muted、末段正文色。
- CodeMirror 主题从令牌派生（跟随 `--font-mono`、tertiary 行号、gutter 无描边、当前行极淡底色、选区 `--selection`、光标 brand）；Markdown 默认渲染 `.moc-prose` 预览，可切源码。
- 侧栏图片预览：本地文件与会话资源图片共用正文的图片地址解析及灯箱组件；面板中保留按比例缩放、透明底纹和文件大小，点击图片打开全视口预览，支持缩放、平移及 Esc 关闭。

### 终端

- 终端标签整体懒加载（xterm 不进主包），每个标签按 PTY id 引用工作区共享的 PTY 进程；标签名是 shell basename，非根 cwd 追加相对目录，已退出条目降为 tertiary 并显示退出码。
- xterm 视觉完全从令牌派生：背景与面板一致、光标 brand、选区 `--selection`；ANSI 16 色深浅各调一套，低饱和克制。容器只留内边距，不加边框。
- 快捷键 ``Ctrl+` ``：面板已开且当前激活为终端标签时收起面板；否则切回已有终端标签或新建 PTY 并打开终端标签。

### 工具与思考块

- 每个活动是一行 26px（`h-6.5`）标题：动词 + 目标（同为 tertiary，单行截断）+ 尾注（耗时、数量、`+N −M`）。工具的尾注靠左紧跟目标与范围，普通目标和尾注同用 tertiary；长目标截断时仍保留尾注空间，单卡、嵌套与合并组一致，操作按钮放在尾注之后。其他活动保留右侧尾注。没有卡片外框，也不加状态色描边；运行中靠动词脉冲表达，失败时动词染成 `destructive`，原始错误收进尾注后的失败徽标浮层。
- 正文落在标题下方，和标题文字左对齐。容器统一用 `rounded-xl bg-code`，不加描边；终端、带行号代码、diff、grep 分组都放在这种灰底卡里，等宽 `text-xs`，行号槽和元信息用 tertiary。
- 工具全局预设只有 `Hidden` / `Brief`，`Ctrl+O` 在两者间循环：`Hidden` 常规只留标题（网页逐页警告保留）；`Brief` 按工具给少量预览：`Read` / `Grep` / `Find` 不显示原始正文，bash 取末尾 4 行，diff 最多 6 行，todo 最多保留前三项、后两项且不因完成而隐藏。完整结果由单条点击展开，仍受 core 输出预算约束；切换全局预设收回手动展开。
- 工具级警告（预算/数量截断、扫描不完整、长行省略、输出归档、锚点撤销等）不再插入工具下方打断工具流，统一收拢为紧跟尾注的无框静默警告图标（`size-3 text-warn/85`，多条附 `tabular-nums` 计数，常态透明底、悬停/打开给 `bg-warn/10` 轻底），悬停、聚焦或轻点在 `--elevation-popover` 浮层内展示面向人类的结构化本地化摘要（剥离发给模型的原生 JSON 与续页参数；浮层不逐行重复警告图标，多条时用顶部微头与发丝分隔线组织，同类截断/跳过按受影响文件短名聚合高亮，长行省略自动合并，父调用已覆盖的相同通知不在子调用重复，原始结果不改写）。常规分页（如 `read` 的 `of N` / `+N more`）落在尾注，不触发警告图标。
- 工具失败与警告同构：尾注后紧跟无框静默失败徽标（`size-3 text-destructive/85`，悬停/打开给 `bg-destructive/10` 轻底），悬停、聚焦或轻点在同一个 `--elevation-popover` 浮层内直接展示原始错误内容（等宽原文，不摘要、不改写，超高内部滚动；只读转发执行的结果同完整档剥离末尾模型提醒行）。隐藏与简略档不在工具下方铺错误行，完整档仍展示原文；转入后台的任务结果只是启动回执（真正输出在任务日志），不挂失败徽标，失败状态仍由红色尾注与任务异常汇总承载。子代理结果/投递失败不是工具失败，沿用行内静态告警图标。
- 简略档的思考在流式时只露末尾几行，顶部用 mask 渐隐，不用分隔线。
- 同批次连续的同名只读工具合并成一行「`Read (N)`」「`Grep (N)`」，含警告的工具照常合并并在折叠态组头紧跟尾注汇总展示警告图标与计数，展开后下沉到各自子行。

## 7. 正文排版（`.moc-prose`）

对话正文、思考内容、计划正文共用一套规则，元素通过 `data-streamdown` 标记命中样式；新增 Markdown 渲染场景必须复用 `.moc-prose`，用 `--moc-prose-size` 调字号，不另写排版。

- 正文 14px / 1.5 行高，硬换行（`<br>`）与列表项间追加 0.4em，段距 0.8em；标题无下边框，标题与加粗使用轻微正向字距补偿（`--moc-heading-tracking` / `--moc-strong-tracking`，在 `≤1.25dppx` 低像素密度屏上自动抬升以消除中文粗体粘连，嵌套行内代码与引用胶囊归零）。
- 行内引用胶囊（对话正文、思考块、`/btw`、子代理报告、Markdown 预览、计划正文共用）：本地文件/目录、会话空间资源 URI 与外部链接统一渲染为 `bg-accent` 灰底小胶囊（`font-sans`、前置类型图标、可选 muted 行号范围如 `L532-725`、Tooltip 展示干净路径或完整 URL，长句外链允许 `box-decoration-break: clone` 折行，嵌套行内代码去除双重灰底，允许正文拖选复制）。裸正文与单 token 行内代码中的内部 URI（`local://` / `artifact://` / `history://` / `skill://` / `tool://`）必须经 `resource/inspect` 确认为真实存在才转胶囊，无效或示例写法保持原文。
- 正文图片：Markdown 图片、本地图片链接与已确认存在的裸图片资源 URI 直接内联展示，左缘对齐正文、保留原图比例，不超过原始尺寸、正文列宽及 `70dvh`，不裁切。点击打开共用的大图预览；本地路径与会话资源须转换为带认证的文件地址，不把内部 URI 直接作为图片地址。带行号的图片文件引用仍按文件胶囊导航。
- 行内代码：半透明底、4px 圆角、0.88em 等宽，跨行时 `box-decoration-break: clone`。
- 代码块：灰底大圆角，无语言头、无行号、无边框；复制按钮悬停才出现。
- Mermaid 图：内联为静态图（居中，宽度不超过原图，高度不超过 70dvh，不拦截滚轮与拖拽），流式输出、渲染中与解析失败都显示源码代码块。点图或悬停出现的放大钮（代码块复制钮同款）打开全屏预览：主题底色 `rounded-2xl` 画板 + `--elevation-dialog`，右上角圆钮为 Copy source / Copy as PNG / 关闭。主题由 `mermaid-theme.ts` 从当前浅深色令牌生成，切换主题时内联图与已打开的预览一起重绘；PNG 按当前主题导出，带不透明底色与留白。
- 大图预览（图片、Mermaid）共用 `components/common/zoom-preview.tsx`：全视口透明舞台，滚轮按滚动量以指针为锚连续缩放（触控板捏合同样平滑），拖拽平移且不出界，双击放大或复位，点空白处或 Esc 关闭。
- 表格：只留水平发丝线，表头透明底、中等字重、次级色，首末列贴边；表头与单元格行内代码按需折行，并按列内容为文本列保留可读最小宽度（超出列宽时仅外层横向滚动，避免中文列被压成单字竖排）；正文默认随流完整展开不做纵向限高，显式传入 `tableMaxHeight` 限高滚动时表头粘性吸顶并在可视区底缘叠加渐隐提示（滚到底部或未溢出时隐去），随 `--moc-prose-bg` 贴合所在底面。
- 命令面板底部一条 36px 提示栏：`↑↓ Navigate / ↵ Select / Esc Close`，`Kbd` + tertiary 文字。
- 文件分页并排布局未打开文件时，编辑区居中列几条常用快捷键（tertiary 文字），代替空状态文案。
- 引用：2px tertiary 左线 + 次级文字色。

## 8. 动效

- 全站采用「丝滑平衡」动效尺度，核心令牌定义于 `index.css`（`--motion-fast: 140ms`、`--motion-normal: 180ms`、`--motion-panel: 220ms`，缓动 `--ease-standard: cubic-bezier(0.2, 0, 0, 1)` 与主曲线 `--ease-out-expo: cubic-bezier(0.16, 1, 0.3, 1)`），共享原语集中在 `components/common/motion.tsx`（`FoldPanel`、`FadePresence`、`AnimatedHeight`、`DrillView`、`useFrozenValue`、`useDelayedFlag`），顶层以 `<MotionConfig reducedMotion="user">` 兜底。
- 浮层与弹窗使用对称进出动画（无回弹/过冲）：Dialog / AlertDialog `200ms` 进 / `150ms` 出（`scale 0.975` + `4px` 轻浮起）；Popover / Menu / Select / HoverCard `180ms` 进 / `140ms` 出（`scale 0.96` + 对称 `4px` 贴边方向位移）；Tooltip `140ms` 进 / `110ms` 出。所有受控弹窗与补全浮层保持常驻受控并用 `useFrozenValue` 冻结退场期间最后一帧内容，禁止条件挂载硬卸载导致无退场或关窗塌陷。
- 抽屉与工作台面板（侧栏、检查区、Explorer、子代理清单）采用 `220ms` 进 / `170ms` 出 `expo-out`，拖拽调宽期间自动关闭过渡保证 1:1 跟手；折叠区统一复用 `FoldPanel`（展开 `180ms` / 收起 `150ms`，稳态恢复 `overflow: visible`，长列表超阈值自动降级纯淡入淡出）。
- 单浮层原地钻取（`SessionStatusPopover`、`ContextRing`、`ContextDialog`）同步过渡宽高（`AnimatedHeight` + 宽度过渡）并辅以 `±8px` 轻方向淡入（`DrillView`）；短于 `150ms` 的本地加载跳过旋转占位避免闪屏。
- 坚持克制与可读性：不做弹跳过冲或装饰性动画，所有 CSS / Motion 动画均严格尊重 `prefers-reduced-motion`。

## 9. 改动流程

1. 先查 `index.css` 有无可用令牌；没有就在浅色、深色两处同时新增，并写注释说明意图。
2. 组件里只用令牌类和字号阶梯，类名合并统一用 `@/lib/utils` 的 `cn`。
3. 浅色、深色都要截图确认，重点看对齐、层级是否反转、聚焦前后是否一致。
4. 提交前运行：`pnpm exec biome check src && pnpm exec tsc -b --noEmit`。
