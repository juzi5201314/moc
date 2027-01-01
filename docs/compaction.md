# 上下文压缩

长对话接近上下文上限时，`moc` 会在压缩前把移出视图的原文归档到 `history://compaction/` 供按索引回读；默认策略先在本地折叠旧工具输出（不调用模型），空间仍不够时再生成摘要。

## 策略对比

在设置 **Context** 页或 `[compaction].method` 中切换：

| 策略 | 工作方式 | 适用场景 |
|---|---|---|
| `moc`（默认） | 先本地裁剪（`shake`），空间不足再生成 `soft` 摘要并附关键原话与操作回执 | 绝大多数日常长对话 |
| `grok_build` | 两阶段 9 段式结构化摘要 + 近期用户原话回放 | 偏好固定结构长摘要 |
| `eocc`（实验性） | 用任务原文 + 六段交接简报替代早期历史，不保留普通尾部 | 希望在较短工作窗口内推进多步骤任务 |

## 使用与配置

### 手动压缩与临时换模

输入 `/compact` 立即执行完整摘要；可在后面指定临时模型（完成后自动切回原模型，适合主会话用强推理模型、摘要用快模型）：

```text
/compact openai/gpt-5-mini:low
```

### 自动压缩配置

```toml
[compaction]
enabled = true
method = "moc"                                 # moc | grok_build | eocc
threshold = { mode = "percent", value = 85 }   # 或 { mode = "tokens", value = 120000 }
keep_recent_tokens = 20000                     # 摘要后尾部保留预算（eocc 不使用）
auto = true                                    # 超阈值自动触发
auto_continue = true                           # 压缩达标后自动续写当前轮

[compaction.shake]
enabled = true                                 # false 时跳过本地裁剪，直接调模型摘要
target = { mode = "net_percent", value = 35 }  # net_percent | percent | tokens
```

### 用决策模型筛选工具原文（可选）

在 **Roles → Compaction Evidence** 指定一个[决策模型](api-parameters.md#决策模型)（默认 `"none"` 关闭）：

```toml
[models.roles]
compaction_evidence = "gateway/typesafe/jev-1.16"
```

自动压缩和手动 `/compact` 使用同一规则。`moc` 生成摘要、排除重复及已覆盖的工具原文后，只有剩余原文放不下且有替换候选时，才请求一次评分。每批最多 16 项，共享输入最多 24 KiB。模型只评分，不改写原文；超时（1.5 秒）或不可用时保留本地选择。纯本地裁剪、其他算法与历史回放不评分。

项目的 `.moc/config.toml` 可覆盖全局模型与服务地址，设为 `none` 可关闭。服务会收到部分任务描述和工具输出，可能计费，用量单独统计。

### 回读归档历史

压缩前归档的原文按每段最多 5 MiB 保存，随时可用 `read` 查回（如历史中出现 `[tool output pruned]`）：

- `read history://compaction/INDEX.md`：按条目 ID 或工具调用 ID 查分段和行号。
- `read history://compaction/segment-0000.md`：读取完整原文。

## 工作细节与注意

- **本地裁剪直接结束条件**：启用 `moc` 与 `shake` 时，裁剪后占用同时不超过 `shake.target` 与 `min(触发线, 窗口) / 2`，且至少收回超保留区部分的一半，即直接结束而不调用摘要模型。默认 `net_percent = 35` 按固定开销之后的可用净历史计算。
- **工具调用成对保留**：工具调用与结果始终成对保留，未完成的在途调用不会被拆分。若摘要请求自身遇到超窗或 413，仅在当次摘要视图中逐级降档重试，不影响原始记录。
- **一次生成，最多一次质量修复**：`soft` 首次生成就列出校验锚点。未通过时，尽量把缺失项和初稿一并交给模型，窗口不足时先保留缺失项。增补事实后重新校验；结构或状态有误时要求完整修订。仍不达标时择优采纳或使用本地摘要。容量降档另计。
- **EoCC（实验性）**：围绕剩余工作生成 `Objective`、`Established Facts`、`Applied Changes`、`Verification`、`Dead Ends`、`Remaining Plan` 六段简报（上限 4,096 估算 token）；弱模型或过紧窗口下可能退步，设置小窗口前先用 `/context` 查看常驻开销。
- **费用与缓存**：摘要调用会产生模型费用；压缩会改写历史前缀，可能降低部分供应商的前缀缓存命中（对照评测见 [纯裁剪的缓存与时延](compaction-lab.md#纯裁剪的缓存与时延)）。
- **磁盘占用**：压缩只调整发给模型的视图，不缩短磁盘日志；清理磁盘空间见 [会话存储与缓存](limits.md#会话存储与缓存)。
