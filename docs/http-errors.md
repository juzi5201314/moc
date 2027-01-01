# 错误、重试与代理

TUI、WebUI 与命令行共用同一套上游错误解析、退避重试和网络代理策略。

## 错误信息与自动重试

报错分为首行摘要（状态码、含义、请求阶段与上游短消息）和可展开详情（脱敏 URL、供应商与模型、Request ID / Ray ID、请求体积与排查建议）。

重试原则：**除非上游明确表明原样重试无效，否则在预算内指数退避重试**。

- **自动重试**：限流（`429`、`RESOURCE_EXHAUSTED`）、服务过载（`529`、`UNAVAILABLE`）、临时 5xx（含 Cloudflare `520`–`527` / `530`）、超时（`408` / `524`）与网络中断。
- **不原样重试**：欠费或额度耗尽（`insufficient_quota`）、鉴权/权限错误（`401` / `403`）、`404`、参数错误（`400` / `422`）、请求过大（`413` / `431`）、内容审核拒绝与主动取消。
- **调整输入恢复**：图片超限会自动[缩减图片重试](images.md#上游拒收图片时如何继续)；上下文超窗与思考签名不匹配有专门恢复路径。

单轮回答默认最多尝试 **10 次**，退避从 **0.5 秒**指数增长至 **300 秒**（带随机抖动并遵循 `Retry-After`），可在供应商或模型层覆盖（见 [模型运行参数](api-parameters.md#模型运行参数)）。

生成中途断流触发重试时，会自动丢弃本次未完成的半截回复、思考和未执行工具调用，保留已完成轮次与工具结果。

## 网络代理

在 TUI 打开 `/config → Network`（需切到 Global）或在 WebUI 打开 `Settings → Network`，也可直接编辑全局 `~/.moc/config.toml`（`[network]` 不接受项目配置覆盖）。

`default` 默认为 `system`；各组件默认 `inherit`（跟随全局），也可设为 `direct`、`system` 或固定代理 URL（支持 `http://`、`https://`、`socks5://`、`socks5h://`，不含凭据与路径）：

```toml
[network]
default = "system"
bash = "direct"
mcp = "socks5h://127.0.0.1:1080"
no_proxy = ["intranet.example", "10.0.0.0/8"]
```

| 组件键 | 范围 |
|---|---|
| `models` | 模型 HTTP/WebSocket、模型列表、文件上传与生图 |
| `web_fetch` | 网页抓取与站点 API |
| `mcp` | HTTP MCP 与 stdio MCP 进程 |
| `bash` | Bash 工具与手动 `!` / `!!` 命令 |
| `terminal` | WebUI 内置终端 |
| `browser` | `moc` 启动的 Chromium（外部 CDP 使用自身设置） |
| `git` | `moc` 直接调用的 Git |
| `pricing` / `update` | 模型价格同步 / `moc update` |

### 系统代理探测

1. 优先读取环境变量 `HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY`（不区分大小写）。
2. 未设置时，分别读取 Windows 静态代理、macOS 系统代理或 Linux GNOME 代理（WSL 通过 `reg.exe` 读取 Windows 代理；不执行 PAC 脚本）。
3. 回环地址默认直连，并合并系统 `NO_PROXY` 与 `network.no_proxy`。修改设置后对新请求和新进程生效。

WSL 下若 Windows 代理仅监听 `127.0.0.1`，NAT 网络无法直连，请改用镜像网络或配置 WSL 可达的代理地址。
