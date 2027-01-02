# 浏览器界面（WebUI）

`moc web` 启动本机 HTTP 服务并在浏览器中打开工作台，与终端 TUI 共用同一内核、`~/.moc/` 配置和会话历史。

## 启动与本机登录

```bash
moc web                       # 默认 127.0.0.1:7432（占用时随机分配），自动打开浏览器并登录
moc web --no-open             # 不自动打开浏览器
moc web --port 8080           # 固定端口（占用时报错）
moc web --port 0              # 随机端口
moc web --token               # 使用仅限本次运行的随机令牌
moc web --token my-secret     # 使用指定本机令牌
moc web --cwd ~/project       # 指定初始工作目录
```

- 默认仅监听 `127.0.0.1`。首次启动生成本机令牌并保存到 `{config_home}/web-token`，重启后可直接复用原地址；要更换令牌，停止后删除该文件再启动。
- 若使用 `--no-open`、SSH 或其他浏览器，请打开终端打印的完整链接（页面验证后会将令牌存入 `localStorage` 并从地址栏移除）。

## 工作台与主要功能

### 多工作区与检查面板

- **左侧会话栏**：可同时挂载多个项目目录（`Ctrl+K` 命令面板、`Alt+N` 新建会话、`Ctrl+B` 收起侧栏）。Todo 会话置顶，运行中和未读会话自动浮在上方，支持组内拖动排序。
  - **工作区自动排序**默认关闭。在 `Settings → General → Interaction` 开启 **Auto-sort Workspaces** 后，有进行中或未读会话的工作区优先，按最近活动排序，空工作区排在末尾。关闭后恢复原顺序，可继续拖动。
  - 在工作区标题旁的 **…** 菜单中，**按最近更新排序** 可恢复已读会话自动排序，**恢复旧版会话顺序** 可找回升级前保存的顺序。
- **右侧工作台**（`Alt+R`）：包含 **Files / Changes** 树与多标签区（支持上下分屏、固定标签与拖拽重排）：
  - **Files / Changes**：浏览编辑文件、查看改动 diff，以及按类别查看会话产物（`Plans`、`Artifacts`、`Widgets`、`Sketches`、`Images`、`Skills`）。
  - **Terminal**（``Ctrl+` ``）：内置本机登录 Shell（最多 32 个标签，刷新页面保持进程；与系统终端权限一致，不受代理沙盒与资源限制约束）。
  - **Browser / Swarm / Turbo / Aside / Jobs / Agent**：对应 [浏览器协作](browser.md)、[蜂群看板](swarm.md)、[Turbo 对比](turbo.md)、旁路问答、后台任务与子代理视图。

### 交互组件、矢量画板与图片批注

- **图表与预览**：对话中的 **Mermaid** 与内联 **SVG** 支持流式实时预览。
- **交互组件（`widget`）**：模型可直接在对话中渲染隔离沙盒 `<iframe>` 里的 HTML 交互组件，支持切源码、导出与一键反馈显示问题。 点击「修复显示」只将问题加入草稿，发送后助手才会处理。导出 HTML 会移除宿主通信和诊断代码，使用 Tailwind 的组件可能需要联网。
- **矢量画板（`sketch`）**：基于 Excalidraw 绘制架构图、流程图与线框图，支持 `Hand-drawn` / `Clean` 风格，点击 **Edit in Sketch** 可继续编辑。**Confirm** 只将新绘图或标注放回草稿；**Save version** 只保存画板工件；编辑已有工件时，**Save & Attach** 保存新版本并将渲染图和版本引用放入草稿。
- **Visual Boost**：默认开启，引导模型按需选用 Mermaid、画板或交互组件；偏好纯文本可在 `Settings → General → Appearance` 关闭对应开关（保存在 `~/.moc/web.toml`）。
- **图片批注与生图工作台**：悬停图片、截图或大图预览可点 **Comment**（框选区域附坐标说明）或 **Annotate**（画板标箭头和涂鸦）送回草稿。左侧导航栏另提供独立的 **Image Playground**（见 [图片、生图与音视频](images.md#图像生成与-image-playground)）以及按月查看工具诊断的 `/reports` 页面（见 [工具问题报告](limits.md#工具问题报告可选)）。

### 计划审阅与语音输入

- 在输入框插入 `/plan` 或按 `Alt+J` 进入计划模式后，可在上方选择 **Grill** 访谈强度。点击计划卡片在右侧审阅 Diff、逐段批注修订，或在 **Auto Review** 页启动 [独立计划审查](plan-review.md)。
- **语音听写**：在支持 Web Speech API 的浏览器中，点击输入框旁的麦克风（`Dictate`）即可听写，支持实时预览时用虚线标记识别中的文字，确认文字插入光标处而不自动发送（语言随界面语言在普通话与英语间切换）。本机 `http://localhost` / `http://127.0.0.1` 与 HTTPS 可用，普通局域网 HTTP 或不支持的浏览器不显示该按钮；`moc` 不接收音频，但浏览器可能调用其在线语音识别服务。 停顿约 2 秒会自动结束，也可再次点击麦克风提前结束。点击 **×** 取消只丢弃预览，保留已确认的文字。

### 共享 Core 与多窗口

- **同 Core 多端同步**：同一 `moc web` 实例的多个标签页实时共享状态与读写控制。关闭浏览器标签或输入 `/close` 只解除当前视图订阅，不停止运行中的任务；需要中止请点 **Stop**（TUI 按 `Esc`）。
- **跨终端共享 Core**：在多个终端都设置 `MOC_SHARED_CORE=1` 后再分别启动 `moc web` 与 `moc`，可跨目录连接同一个按需启动的独立 Core；最后一个前端退出 30 秒后，Core 若仍空闲就开始休眠。新会话沿用创建端环境，休眠重开或换终端后可用 `/session env` 绑定当前终端环境。
- **跨 Core 独占**：不同 Core 之间会话独占；一个 Core 持有会话期间，其他 Core 只能查看占用摘要，无法打开正文（含只读），需在原实例卸载空闲会话或退出原进程。

## 快捷键与待发队列

手机端回车换行，点右下角发送或排队。桌面端快捷键（macOS 下 `Ctrl` 同样支持 `Cmd`）：

| 快捷键 | 功能 |
|---|---|
| `Ctrl+K` / `Ctrl+P` | 命令面板 / 快速打开文件或会话 |
| `Alt+N` | 新建会话 |
| `Ctrl+B` / `Alt+R` | 收起或展开左侧栏 / 右侧工作台 |
| `Alt+O` | 打开或收起 Overview 浮层 |
| ``Ctrl+` `` | 打开或收起内置终端 |
| `Alt+W` / `Alt+Shift+T` | 关闭当前标签 / 重新打开刚关闭的标签 |
| `Alt+1`–`9` | 切换右侧标签 |
| `Alt+[` / `Alt+]` | 聚焦子代理时切换同级子代理，否则循环右侧标签 |
| `Alt+P` / `Alt+M` / `Alt+J` | 切换模型 / 切换引擎 / 切换计划模式 |
| `Ctrl+O` | 切换工具显示档位（`Hidden` ↔ `Brief`） |
| `Ctrl+/` | 查看快捷键列表 |
| `Enter` / `Ctrl+Enter` | 发送（运行中按设置插队或中断）/ 排入待发队列 |
| `Shift+Enter` / `Alt+Enter` | 换行 |
| `Esc` | 关闭补全菜单；空输入运行中时停止生成 |

运行中按 `Ctrl+Enter` 排队（每会话最多 50 项、64 MiB）。只要 `moc web` 进程在线，刷新或关标签后队列仍会在前置任务正常完成后继续发送；停止或失败时会暂停队列，点击 **Resume**（或 `/retry`）恢复，或点 **Send now** 立即发送。

输入历史默认按工作区保存在当前浏览器（最多 200 条，可在 `Settings → General → Interaction` 切换 `Workspace` / `Global` / `Off`）。

## Remote：从手机或另一台电脑访问

点击本机左侧导航栏底部的 **Remote** 管理两种远程入口（与工作台共用端口，两者可同时启用）：

- **Direct（直连）**：适用于局域网、Tailscale/ZeroTier 等已有组网或端口转发，无需安装 `cloudflared`。手机打开电脑地址后，在电脑通知或 Remote 面板核对六位码点 **Allow** 即可登录，也可以用 Direct Token 或扫码登录。普通 HTTP 仅建议在可信网络或加密组网内使用；如需直接监听局域网网卡，在 **Direct → ⋯** 开启「监听所有 IPv4 网卡（局域网）」，沿用原端口，无需重启。Windows 转发到 WSL 时，若 HTTP 和 WebSocket 均能转到 WSL 的回环地址，可保持默认监听。
- **Cloudflare 隧道**：需在本机安装 [`cloudflared`](https://developers.cloudflare.com/tunnel/downloads/)（加入 `PATH` 或设 `CLOUDFLARED_PATH`）。
  - **Quick**：无需 Cloudflare 账号，点 **Start** 生成临时 `*.trycloudflare.com` 地址与一次性配对码，停止后失效。
  - **Standard**：在 Cloudflare 仪表板创建专用隧道，将 Tunnel Token 填入本机面板连接，把域名根路径指向工作台回源地址（保留原 Host、开启 WebSocket、关闭缓存）并验证域名；支持私人链接、固定设备授权与按目录自动连接。

> **安全提示**：私人登录链接、二维码与 Direct Token 相当于工作台密码（可读写文件和使用终端），请勿外传；遇到泄露可在面板中撤销设备或重置链接。

## 检查更新与重启

发布版 `moc web` 启动时及运行期间每 6 小时自动在后台检查更新（可在 `Settings → General → About` 手动检查或关闭）。

点击侧栏底部版本号查看更新日志并下载；就绪后点 **重启并应用** 即可替换新版并保留原端口和本机令牌。有任务正在运行或存在其他使用同一可执行文件的实例时，需先结束任务或退出其他实例后再重启。

## 与终端 TUI 的主要差异

| 能力 | TUI | WebUI |
|---|---|---|
| 对话、思考、工具、diff、计划审阅与回退 | 完整支持 | 完整支持 |
| 多工作区目录树、文件编辑与内置终端 | 单会话视图（`/resume` 切换） | 多工作区 + 右侧多标签工作台 |
| 交互组件（`widget`）与矢量画板（`sketch`） | 占位或原始 JSON | 沙盒预览、导出与双向画板编辑 |
| 图片框选批注与涂鸦 | — | 支持 `Comment` 与 `Annotate` |
| 生图工作台与语音听写 | — | 独立 Image Playground 与浏览器语音听写 |
| 浏览器侧栏与元素拾取 | 需 `headless = false` 弹窗 | 侧栏实时预览、`Take over` 与元素拾取 |
| 远程访问（Direct / Cloudflare） | — | 内置 Remote 面板 |

## 日志

运行日志写入 `~/.moc/web.log`（受 `MOC_HOME` 影响），可用 `RUST_LOG` 或 `MOC_LOG` 调整级别，单文件 8 MiB 自动滚动保留 4 份。
