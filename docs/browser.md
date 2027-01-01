# 浏览器协作

`moc` 的 `browser` 子代理与 WebUI 浏览器侧栏共用同一个本机 Chromium 实例、页签与日志。AI 调试页面或跑端到端流程时，你可以在侧栏实时观看操作，遇到登录或验证码随时点 **Take over** 亲自接管，也可以拾取页面元素或截图发进对话。

## 配置与启动

浏览器协作默认开启，在 **Tools → Browser** 或 `~/.moc/config.toml` 中调整：

```toml
[tools.browser]
enabled = true                 # 关闭后隐藏 browser 子代理与浏览器工具
executable = "auto"            # 自动探测本机 Chromium 系浏览器，或指定路径
cdp_url = ""                   # 可选：连接已有调试浏览器（如 http://127.0.0.1:9222）
headless = true                # WebUI 建议保持 true；TUI 需要手动登录时设为 false
profile_mode = "persistent"    # persistent（保留登录态）或 ephemeral（每次无痕）
viewport_width = 1280
viewport_height = 800
idle_timeout_secs = 300        # 无活跃会话后的空闲回收秒数
deny_domains = []              # 禁止访问的域名，支持 *.example.com
```

### 托管浏览器与外部 CDP

- **Auto（托管浏览器）**：自动从已安装的 Chrome / Chromium / Edge 中启动独立实例。
- **External CDP**：设置页会自动探测本机 `127.0.0.1` 的 `9222`–`9224` 端口（也可手填其他端口或远程 HTTP/WS 地址）。接入外部 CDP 时，`moc` 只操作自己在其中新建的标签页，不抢焦点、不接管浏览器下载，断开时也不会退出外部浏览器。

## 在 WebUI 中使用

1. 打开右侧工作台的 **Browser** 标签，输入网址打开页面，或直接让 AI 访问目标站点。
2. **手动交互与接管**：AI 空闲时可直接点击、滚动、输入和页内查找（选择 **⋯ → 保持手动控制** 可避免 AI 插手）。AI 操作期间，画布底部提供 **Take over**（当前动作结束后交给你）与 **Stop**（停止所有浏览器子代理），完成后点 **Return to AI** 或 **Resume AI**。
3. **工具栏与调试日志**：
   - 支持多页签、按站点清除 Cookie/存储、桌面/手机视口切换、**元素拾取**与**一键截图入对话**。
   - 底部 **操作 / 控制台 / 网络** 面板展示可筛选的运行日志和请求明细。
   - 无头模式下页面的 `alert` / `confirm` / `prompt` 和文件选择器会桥接到侧栏对话框。

## 把已有页面或屏幕带进对话

在 WebUI 输入框点 **＋ → Browser**（TUI 本机按 `Alt+Y`）：

- **Use tab…**：从已配置的 `cdp_url` 浏览器中借用一个普通 HTTP(S) 标签页（每个对话同时最多借一个）。默认**仅查看**，AI 可读取整页内容与截图；点 **选取元素** 可回原页点选节点；只有你在来源标签中开启 **允许操作** 后，代理才可执行可见节点的点击和填写。
- **Share screen…**（仅 WebUI）：无需 CDP，直接共享标签页、窗口或屏幕并在本机截取全图或选区发送，不提供 DOM 或操作权限。
- **Open browser**：打开 `moc` 托管浏览器工作台。

## 在 TUI / 命令行中使用

TUI 与命令行同样支持 `browser` 子代理。如果流程需要人工登录或过验证码，在配置中设 `headless = false` 弹出真实浏览器窗口，完成后在终端确认交还控制权即可。

## 快照、跨帧与截图回传

- 支持通过 `page.frameLocator(...)` 嵌套操作跨域 iframe（最多 8 层），ARIA 快照自动分配跨帧引用（如 `f1.e2`）。
- 默认 `snapshot_mode = "auto"` 在连续同页操作时输出增量差异，早于最近两步的大快照自动折叠为 `artifact://browser/...` 工件引用。
- 子代理报告中引用 `artifact://browser/shot_*.png` 时，父代理会自动接收对应图片（最多 4 张、总预算 8 MiB）。

## 安全与限制

- **需本机浏览器**：`moc` 不内置 Chromium，需本机安装兼容浏览器或提供外部 `cdp_url`。请只连接可信的调试端点，切勿暴露到公网。
- **登录态共享**：`persistent` 模式将 Cookie 保存在 `~/.moc/browser-profile` 并跨会话共享；需要干净环境请改用 `ephemeral` 或按站点清除数据。
- **SSRF 与下载额度**：受管页面默认阻止公网页面向本机回环和内网发跨边界请求，AI 控制期间拦截高风险可执行文件下载。代理单次下载上限 512 MiB、会话总计 1 GiB / 1,024 个文件，过期且无引用时由[会话存储维护](limits.md#会话存储与缓存)回收。
