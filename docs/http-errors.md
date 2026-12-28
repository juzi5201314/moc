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

- **会自动重试**：限流（`429`、`rate_limit_*`、`RESOURCE_EXHAUSTED`）、服务过载（Anthropic `529`、`UNAVAILABLE`）、临时 5xx（含 Cloudflare `520`–`526` / `530`）、请求超时（`408` / `524`）、网络断开、未明确永久失败的 `409` 及未分类临时错误。
- **直接失败不重试**：账户欠费或额度耗尽（如 `429` 附带 `insufficient_quota`）、鉴权/权限错误（`401` / `403`）、资源不存在（`404`）、参数或格式错误（`400` / `422`）、请求体或请求头过大（`413` / `431`）、内容审核拒绝、本地构造失败及用户主动取消。
- **专用恢复通道**：上下文超窗与思考签名不匹配（Anthropic 签名或 Gemini `thought_signature` 校验失败）走各自专用恢复流程，不盲目重放。

一次逻辑回答中，HTTP 200 内嵌错误体、首字前错误、连接中断和生成中途断流共用模型的 `retry.max_attempts`：默认最多尝试 **10 次**，退避从 **0.5 秒**指数增长至 **300 秒**（带随机抖动，并遵循合理的 `Retry-After`）。完成一轮回答后重新计数，主动取消会立刻中断等待。可在供应商或模型层逐项覆盖，详见[模型运行参数](api-parameters.md#模型运行参数)。

## 生成中途断流的处理

流式输出写到一半中断并触发重试时：

- **自动清理半截内容**：丢弃本次未完成的回复、思考与尚未执行的工具调用；先前已完成的轮次与工具结果完整保留，已执行过的工具不会重复运行。
- **界面表现**：TUI 与 WebUI 清空失败预览并显示重试倒计时；行式 CLI 与 ACP 输出提示说明上一段预览作废后重新输出。`/btw` 旁路问答独立使用相同清理逻辑，不影响主对话。

## 参考资料

- [IANA HTTP 状态码注册表](https://www.iana.org/assignments/http-status-codes/http-status-codes.xhtml)
- [Cloudflare 5xx 错误说明](https://developers.cloudflare.com/support/troubleshooting/http-status-codes/cloudflare-5xx-errors/)
- [Anthropic API Errors](https://platform.claude.com/docs/en/api/errors)
- [Nginx 错误处理](https://nginx.org/en/docs/http/ngx_http_ssl_module.html#errors)
