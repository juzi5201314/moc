# 图片、生图与音视频

发送图片前，`moc` 会在本地对请求副本做自动缩放和体积压缩，避免触发网关 413 拒收；原图始终保留在会话内（`/context` 显示实际发给模型的版本）。配置生图模型后还可在对话中生图/改图，或在 WebUI 的 **Image Playground** 中交互精修；原生音频与视频输入默认关闭，可按模型开启。

## 图片输入与预处理

用户图片在同一会话内按发送顺序编号（`#1`、`#2`…），可直接引用（如「对比 #1 和 #4」）；恢复会话或压缩上下文不重排编号。工具返回的图片可用 `recent:N` 按时间倒序引用。

模型配置的 `input` 包含 `"image"` 即可接收图片。剪贴板粘贴、上传、`@路径` 与工具截图均走统一预处理：

- **格式与上限**：PNG、JPEG、GIF、WebP、BMP；单张原图 ≤ 20 MiB、总像素 ≤ 6,400 万。
- **缩放与压缩**：自动校正方向、不放大小图；单图默认按总像素 `1568 × 1568`、最长边 `8192 px` 缩放，单图体积上限 1 MiB。
- **多图预算**：每轮内联图片总编码上限 **8 MiB** 且不超整份请求空间；全部重压后仍超限时，会在本次请求副本中从最早的历史图片开始降级为文字占位（保留本轮图片与原始会话）。`http(s)://` 链接原样传递。

### 上游拒收图片时如何继续

遇到上游明确的图片张数、尺寸或大小限制时，主对话每轮会自动缩减图片重试最多 **3 次**（按需降级最早历史图或缩小尺寸），成功后在当前会话内存中记住该模型的有效限制。

仍无法发送、或不再需要模型查看旧媒体时，等会话空闲后运行：

```text
/shake media   # 从当前模型上下文移除已有图片和音视频（不删原始日志，不调模型）
/retry         # 继续上一轮失败的请求
```

若所用网关请求体上限小于默认的 **50 MiB**，可在模型配置中调小 `max_request_bytes`：

```toml
[providers.my-provider.models.my-model]
max_request_bytes = 2097152 # 整份请求上限 2 MiB
```

## 图像生成与 Image Playground

兼容 OpenAI Images API 与 Gemini 原生生图协议。

1. 在 **Settings → Providers** 的模型详情中将 **Mode** 设为 **Image Gen**（与 `decision` 互斥，仅用于生图）。
2. 在 **Settings → Roles → Image Gen**（或 `[models.roles].image_gen`）指定默认生图模型：

```toml
[providers.openai.models."gpt-image-1"]
image_gen = true

[models.roles]
image_gen = "openai/gpt-image-1"
```

- **对话中生图与改图（`image_gen`）**：指定默认生图模型后，模型会获得 `image_gen` 工具，可生成新图（单次最多 4 张）或基于最多 5 张参考图编辑（支持 `#N` 会话图片、`recent:N`、工作区路径或 `artifact://`）。默认保存到 `artifact://images/`（Ask / Plan 只读模式亦可用）；传入 `output_path` 写入工作区时遵守沙盒写权限。Gemini 协议不支持透明背景（`background = "transparent"`）。
- **WebUI Image Playground**：左侧导航栏独立入口，支持多会话生图、参考图编辑、涂鸦批注后改图（**Annotate & edit**）、图库与收藏管理、本地输出格式转码压缩与预设参数。对话中的生图卡片也可一键送入 Image Playground 继续精修。

## 音视频输入

在模型设置勾选 `audio` / `video`，或配置 `input = ["text", "image", "audio", "video"]`。开启后发送媒体原文，关闭时仅发送路径与文件大小。单文件上限 512 MiB（视频支持 `MP4 / M4V / MOV / WebM / MPEG / AVI`，音频支持 `MP3 / WAV / M4A / OGG / FLAC / AAC`）。

| 协议 | 支持范围 |
|---|---|
| `openai_responses` | 视频经 Files API 上传，由模型通过 `video_view` 按需取帧/音频；音频小文件内联、大文件走文件 ID（上限 100 MiB） |
| `gemini_generate_content` | 优先内联；Base64 超 16 MiB 或请求预算一半时走 Gemini Files API（Vertex AI 仅支持内联） |
| `openai_chat` | 仅支持预算内的 MP3 / WAV 音频 |
| `anthropic_messages` | 不支持音视频原文，仅发送路径 |

- 上传引用在同一进程内最长复用 23 小时；重启或换供应商时重新读取原文件（原件被修改或删除会报错）。
- **Responses 远程视频读取扩展**：`POST /v1/video/view` 属于非标准网关扩展（接收 `model`、`file_id`、`start`、`end`、`fps`、`resolution`、`modalities`、`cursor`，返回 MCP 风格 `content` 数组与可选 `next_cursor`，每页 ≤ 16 MiB / 256 块）；若网关未实现该接口，仅使用文字路径或关闭 Video 输入即可。

## 413 与 524 排查

- **HTTP 413**：请求体积超过上游限制。在报错详情核对请求体字节数，按需调小 `max_request_bytes` 或先运行 `/shake media`。
- **HTTP 524**：Cloudflare 等待源站超时，与是否带图无关，系统会按超时策略自动重试（见 [错误、重试与代理](http-errors.md)）。
