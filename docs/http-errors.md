# 上游错误与自动重试

终端 TUI、浏览器 WebUI 与命令行共用同一套上游错误解析与重试策略，统一提供中文摘要、脱敏请求诊断与排查建议。

## 错误信息结构

报错分为**首行摘要**与**按需展开的详情**两层：

- **首行摘要**：HTTP 状态码、简洁含义、请求阶段（如模型推理、视频上传）与非重复上游短消息；重试耗尽时附尝试次数。
- **展开详情**：请求方法、脱敏地址（自动隐藏用户信息、查询参数、片段与上游消息中的 HTTP 链接）、供应商与模型、上游错误码 / Request ID / Cloudflare Ray ID、`Retry-After`、请求体积诊断及按阶段定制的排查建议。

```text
HTTP 431 请求头过大 · 模型推理 · request header fields too large
请求阶段：模型推理
请求地址：POST https://gateway.example/v1/responses
供应商：gateway
模型：gpt-6.3-astra
上游消息：request header fields too large (request_id=req_example)
排查建议：检查附加请求头、Cookie 和重复鉴权字段；压缩图片请求体不能解决请求头超限。
```

- 界面展示的上游消息截断至 512 字符并折叠 HTML 错误页，完整原文保留在运行日志中（分享原始日志前请自行检查响应内容）。
- 自动重试期间仅显示单行摘要与倒计时；WebUI 终态错误默认折为首行，点击 **Details** 展开明细。

## 状态码覆盖与自动重试边界

重试遵循一条清晰原则：**除非上游明确表明原样重试无效，否则在预算内退避重试**。

- **会自动重试**：限流（`429`、`rate_limit_*`、`RESOURCE_EXHAUSTED`）、服务过载（Anthropic `529`、`UNAVAILABLE`）、临时 5xx（含 Cloudflare `520`–`527` / `530`）、请求超时（`408` / `524`）、网络断开、未明确永久失败的 `409` 及未分类临时错误。
- **不原样重试**：账户欠费或额度耗尽（如 `429` 附带 `insufficient_quota`）、鉴权/权限错误（`401` / `403`）、资源不存在（`404`）、参数或格式错误（`400` / `422`）、请求体或请求头过大（`413` / `431`）、内容审核拒绝、本地构造失败及用户主动取消。
- **调整输入后恢复**：主对话遇到明确的图片数量、尺寸或大小限制，会先[缩减图片后重试](images.md#上游拒收图片时如何继续)。请求体超限（`413`）、上下文超窗和思考签名不匹配也有专用恢复流程，不盲目重放。

一次逻辑回答中，HTTP 200 内嵌错误体、首字前错误、连接中断和生成中途断流共用模型的 `retry.max_attempts`：默认最多尝试 **10 次**，退避从 **0.5 秒**指数增长至 **300 秒**（带随机抖动，并遵循合理的 `Retry-After`）。完成一轮回答后重新计数，主动取消会立刻中断等待。可在供应商或模型层逐项覆盖，详见[模型运行参数](api-parameters.md#模型运行参数)。

## 生成中途断流的处理

流式输出写到一半中断并触发重试时：

- **自动清理半截内容**：丢弃本次未完成的回复、思考与尚未执行的工具调用；先前已完成的轮次与工具结果完整保留，已执行过的工具不会重复运行。
- **界面表现**：TUI 与 WebUI 清空失败预览并显示重试倒计时；行式 CLI 与 ACP 输出提示说明上一段预览作废后重新输出。`/btw` 旁路问答独立使用相同清理逻辑，不影响主对话。

## 网络代理

在 TUI 打开 `/config → Network`（若当前为 Project，按 `s` 切到 Global），或在 WebUI 打开 `Settings → Network`。设置作用于运行 moc 的主机，所有项目共用。`[network]` 只允许写在全局配置或 `--config` 指定的文件中，后者优先。

`Default` 默认为 `system`（系统代理）。各组件默认选 `inherit`（跟随全局），也可以单独选 `direct`（直连）、`system` 或固定代理 URL。支持 `http://`、`https://`、`socks5://` 和 `socks5h://`。SOCKS5 需写端口；`socks5h` 让代理解析目标域名。固定地址不接受用户名、密码、路径、查询参数或片段。

例如，在 `~/.moc/config.toml`（设置了 `MOC_HOME` 时为 `$MOC_HOME/config.toml`）中让模型和网页抓取跟随系统代理，Bash 直连，MCP 单独使用 SOCKS5：

```toml
[network]
default = "system"
bash = "direct"
mcp = "socks5h://127.0.0.1:1080"
no_proxy = ["intranet.example", "10.0.0.0/8"]
```

要统一指定代理，把 `default` 换成实际地址，例如 `"http://127.0.0.1:7890"`。删除组件设置或改为 `"inherit"` 即恢复跟随。

| 配置键 | 适用范围 |
|---|---|
| `models` | 模型 HTTP、WebSocket、连接测试、模型列表、密钥命令、文件上传和生图 |
| `web_fetch` | WebFetch 网页和站点 API |
| `mcp` | HTTP MCP 与 stdio 服务进程 |
| `bash` | Bash 工具和 `!`、`!!` 手动命令 |
| `terminal` | WebUI 新建的终端 |
| `browser` | moc 启动的 Chromium；外接 CDP 浏览器使用自身设置 |
| `git` | moc 直接启动的 Git；在 Shell 中运行的 Git 继承该 Shell 的环境 |
| `pricing` | 模型价格手动与自动同步 |
| `update` | `moc update` 的版本查询和下载，读取全局文件 |

其余辅助进程跟随 `default`。moc 为新进程设置大写和小写代理环境变量，直连时移除它们。命令或 MCP 服务显式指定的环境变量优先。子进程是否遵循代理、是否支持 CIDR 由程序自身决定；沙盒网络权限仍然生效。

### 系统代理如何选择

1. `system` 先读取 `HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY`，也识别小写。按协议设置的变量优先于 `ALL_PROXY`。只要已有代理变量，就只使用环境配置。
2. 没有这些变量时，Windows 读取当前用户启用的静态代理，macOS 读取系统网络代理，Linux 读取 GNOME 手动代理。WSL 优先通过 `/mnt/c/Windows/System32/reg.exe` 读取 Windows 设置，需要启用互操作。moc 不执行 PAC 脚本。没有匹配的代理时，内置 HTTP 客户端直连。
3. 系统和固定代理都跳过回环地址，并将 `NO_PROXY`（或 `no_proxy`）与 `network.no_proxy` 合并。域名也匹配子域名，`*` 表示全部直连。使用桌面代理时还会读取其排除列表中的域名、IP 和网段。

在设置页保存后，当前 moc 进程的新请求和新进程使用新策略。已发出的请求、运行中的命令和已打开的终端保持原设置。MCP 在新连接上切换；已打开的托管浏览器请关闭后重开。moc 首次使用系统代理时探测，修改 Network 设置时重新检查。

如果 Windows 浏览器可以访问而 WSL 中的 moc 返回 403，可先检查代理变量和排除列表。Windows 代理只监听 `127.0.0.1` 时，WSL 的 NAT 网络不一定能访问该地址；请使用镜像网络或指定从 WSL 可达的代理 URL。

## 参考资料

- [IANA HTTP 状态码注册表](https://www.iana.org/assignments/http-status-codes/http-status-codes.xhtml)
- [Cloudflare 5xx 错误说明](https://developers.cloudflare.com/support/troubleshooting/http-status-codes/cloudflare-5xx-errors/)
- [Anthropic API Errors](https://platform.claude.com/docs/en/api/errors)
- [Nginx 错误处理](https://nginx.org/en/docs/http/ngx_http_ssl_module.html#errors)
