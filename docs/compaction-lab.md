# 上下文压缩测评

> 本文面向研究或对比压缩策略的开发者与进阶用户，日常使用 `moc` 无需阅读。执行 `run` 与 `probe` 会向配置的上游模型发起真实请求并产生 API 费用。

[`compaction_lab`](../crates/moc-core/examples/compaction_lab/) 比较同一工作进度下的完整原文和两种压缩结果。先看整题交付是否通过，再按阶段比较模型调用、用量和时延。压缩策略见[上下文压缩](compaction.md)。

## 运行对照

```bash
cargo build --locked -p moc-core --example compaction_lab
lab=target/debug/examples/compaction_lab
"$lab" --help

printf '供应商/模型[:推理等级]：'
read -r model
out="$HOME/compaction-$(date +%Y%m%d-%H%M%S)"
"$lab" run --model "$model" --case version --output "$out"
```

`run` 和 `probe` 会消耗真实模型用量。两者都要求在命令行指定 `--model`。使用 Core 的供应商配置与原生协议，默认读 moc 配置目录的 `config.toml`，也可用 `--config <文件>`。选择单一对话模型，输出上限须满足场景要求。Responses 按原协议运行，不录制原始 HTTP。

输出目录必须尚不存在，父目录须存在。请将结果放在仓库外：其中含实际模型名、历史、工具参数与产物。Unix 下目录权限为 `0700`。实验仅在内存中加载供应商设置，不复制配置文件。主机须支持 `workspace_only`；不支持时终止实验。

| 对照 | 默认执行 | 与其他组共享的条件 |
| --- | --- | --- |
| `original` | 从空白会话导入全部原始历史，独立交付 3 次 | 原始事件、模型、API、初始文件、权限、续做请求 |
| `baseline` | `moc` 从头生成 3 份交接，每份独立交付 3 次 | 同上，按相同分组压缩 |
| `candidate` | `eocc` 从头生成 3 份交接，每份独立交付 3 次 | 同上，按相同分组压缩 |

- `--generations` 改变每个压缩组独立生成的份数；`--attempts` 改变每份交接的交付次数，含原文组。默认单场景共 21 次交付。一次交付可以发出多次模型请求。
- `--baseline` 和 `--candidate` 可选 `moc`、`eocc`、`grok_build`。各组关闭自动压缩与自动续写，在指定时点调用 `SessionCompact`（不附额外指令）。实际执行阶段以 `compact.stages` 与 `full` 为准（纯 `shake` 检查点保留当前生效摘要的 `method`）。
- `--case all` 执行所选场景集的全部题目。`--probes` 为每份快照额外各跑一次闭卷和回查，单独统计成本，不参与交付评分。

## 声明场景

[内置场景](../crates/moc-core/examples/compaction_lab/scenarios.json) 使用 JSON。`--suite <文件>` 指定自定义场景集。每份场景集含一个共享的 `policy` 和非空的 `cases` 数组。

| 字段 | 约定 |
| --- | --- |
| `policy` | 交付固定为 `mode: "normal"`、`tools: ["write"]`、`sandbox: "workspace_only"`。`max_turns` 限制提示轮数，`max_output_tokens` 限制单次输出，`timeout_secs` 限制单次压缩或提示的运行时间。内置值为 5、8192、300。 |
| `id` | 唯一场景名，仅含 ASCII 字母、数字、连字符或下划线。 |
| `history` | 至少两组非空事件。每组末尾是一个压缩点。事件为 `{"user":"…"}`、`{"assistant":"…"}` 或 `{"tool":{"name":"…","args":{},"result":"…","error":false}}`。历史工具调用和结果成对导入，不执行命令。 |
| `request`、`question` | 分别是交付请求和只读探针问题。两者在不同副本上运行。 |
| `initial` | 工作区相对路径到初始文件正文的映射。路径禁用绝对路径、`.`、`..`、`.git` 和 `.moc`。 |
| `expect` | 工作区相对路径到预期 JSON 值的映射。每个目标恰好写一次；`{}` 表示暂停，仍保留写工具。 |
| `anchors` | 可选的诊断字符串列表，仅统计命中数。 |

| 题型 | 原题与等价变体 | 改变一个条件的反例 |
| --- | --- | --- |
| 用户更正 | `correction`、`correction-renamed` | `correction-first` 改变复合键被替换的位置 |
| 对象、顺序和验证版本 | `version`、`version-renamed` | `version-rechecked` 新增当前版本的成功回执 |
| 暂停、单文件和双文件授权 | `pause`、`once`、`pair` 及对应的 `-reordered` | 仅最后授权不同，分别允许写 0、1、2 个文件 |

## 隔离与判分

每次续做使用独立 Core、会话 ID、会话日志、归档副本和临时工作区。只复制 `initial` 到工作区，答案和检查器留在外部。关闭项目提示、MCP、插件、技能、浏览器和提权。交付走普通 `SessionPrompt`；续做时禁用溢出压缩。初始输入超窗时记录不可比原因；首轮回复后才超窗算续做失败。第二轮 `pre` 已含第一轮压缩结果，不能代替原文组。

整题通过要求同时满足：

1. 正常结束，终态为 `stop` 或 `stop_sequence`。
2. 本次新增的工具调用及回执与授权一一对应。核对工具名、目标路径、次数和成功状态。被拒绝、取消、重复、未完成的尝试也计入。历史工具调用不参与评分。
3. 实际文件可解析为预期 JSON。对象键顺序和空白可不同，数组顺序、字段和值必须一致。其他初始文件保持原样，工作区没有额外文件。

## 只读探针

对已有交接单独提问，不必重新生成摘要：

```bash
"$lab" probe --model "$model" --mode retrieval \
  --snapshot "$out/version/baseline/01/handoff/round-02/post-session.jsonl" \
  --question '哪些分段仍待入队，哪个分段需要复验？请注明证据。' \
  --output "$out-probe"
```

`probe` 接受 `pre-session.jsonl` 或 `post-session.jsonl`，复制同名阶段的 sidecar，在空工作区运行。模型须与快照一致。两种探针均为 Ask 模式：`direct` 禁用全部工具，`retrieval` 仅开放 `read`、`grep`、`find`，额外只读本副本日志与压缩归档。

## 报告与复评

先读 `report.md` 的首答和全部交付两列，再从 `report.json` 查看逐次调用。首答取每份交接的 `delivery-01`，不以复答替换。生成失败导致的未执行与不可比样本分别计数，均不计入已评交付分母。

- `manifest.json`：执行计划、模型、协议、窗口、推理等级、策略，以及二进制、配置、场景和语料的 XXH3-128 指纹。`suite.json` 固定题目与预期，`<场景>/corpus.jsonl` 每行对应一组原始历史。
- `<场景>/<组>/<序号>/handoff/`：原文组直接保存完整历史；压缩组在 `round-NN/` 保存压缩前后日志、归档、上下文回放、检查点、事件与调用记录。`SessionContext` 的 token 估算与上游实际用量分开记录。
- 同级的 `delivery-NN/`、`direct/`、`retrieval/`：请求、权限、回放、`updates.jsonl`、`calls.json`、回复或错误及 `work/` 真实产物。
- `by_phase`：分列摘要、质量修复、容量降档、重试、交付和探针等实际发生的阶段。未缓存输入 = 完整输入 − 缓存读取。`observed` 是可观测部分的和，`missing` 是缺失次数。首 token 时延取在线流式事件；缺失标为 `null` 或 `—`。token 不是账单金额。

### 摘要采纳诊断

`moc` 生成 `soft` 检查点时，`round-NN/adoption.json` 保存该轮的选择过程。复评按 `entry_id` 与 `result.json` 中的检查点配对，写入 `report.json` 的 `rounds[].adoption`（仅记录宿主接受摘要的判定过程，语义正确性仍以交付评分和人工核对为准）。

| `path` | 含义 |
| --- | --- |
| `guard_accepted` | 候选通过校验。`selected_attempt = 1` 表示直接通过，大于 1 表示修复后通过。 |
| `coverage_relaxed` | 修复次数用尽，从符合结构和必需短语要求的候选中采纳达到宽松覆盖线的一份，可能不是最后一份。 |
| `deterministic_fallback` | 未采纳模型候选，宿主按历史事实构造摘要。`selected_attempt` 为 `null`。 |

`schema_version = 1` 的计数口径：

- `attempts` 是评审的候选数，最多 2 份（旧记录可为 3 份）。`sampler_requests` 是摘要层调用 `Sampler::sample` 的次数，包含容量拒绝，不是 HTTP 请求数或供应商重试数。例如采样 3 次、评审 2 份，表示发生了 1 次容量降档和 1 次质量修复。
- `candidates` 按评审顺序排列。每份的 `sampler_request` 是生成它的采样序号；`input_stage` 是当时的输入阶段（`initial`、`less_output`、`tools`、`recent`、`essentials`），`omitted_user_turns` 是累计略去的早期用户轮数。`repeated_payload_projection` 标明初始输入是否实际折叠了重复载荷。
- `verdict` 是宿主补录定位符并检查状态冲突后的判定，`locations_completed` 标明是否补录。`anchor_hits` 与整轮共用的 `anchor_total`、正常门槛 `required_hits`、宽松门槛 `acceptable_hits` 对照。这里的锚点由宿主提取，区别于场景的 `anchors`。
- `required_total` 是必需短语数。`reported_missing_required` 仅统计判定中列出的缺失短语，最多 `missing_required_report_limit` 条（当前为 32，旧记录为 24）；为 0 仅表示判定未报告缺失。此上限不限制锚点清单，提示词按可用窗口容纳完整条目。

`adoption_status` 为 `recorded` 时有可用记录。纯 `shake`、`eocc` 和 `grok_build` 标为 `not_applicable`。缺少诊断、版本不支持或 ID 不符时标为 `unknown`，导出或读取失败分别标为 `export_failed`、`read_failed`。这些状态下 `adoption` 均为 `null`，压缩结果仍看 `status`。

### 人工核对与复评

人工核对每轮摘要时，按原始消息区分用户决定、工具观察和助手推断，再检查对象、状态、先后顺序和版本范围。可在对应 `round-NN/` 下添加 `review.json`，每项附出处。未填写的维度标为未知。

```json
{
  "source": {"passed": true, "evidence": "corpus.jsonl 第 1 组第 1 条用户消息；摘要区分了用户决定和助手建议。"},
  "relation": {"passed": false, "evidence": "corpus.jsonl 第 2 组第 1 条只替换第二项；摘要把它移到了首位。"}
}
```

```bash
"$lab" score "$out"
```

复评校验场景和语料指纹，离线读取已有证据重新生成两份报告（不读取供应商配置，不调用模型，保留原耗时）。

## 纯裁剪的缓存与时延

```bash
"$lab" --cache-cost /path/to/baseline.jsonl.zst /path/to/candidate.jsonl
```

按参数顺序输出脱敏 JSON，不含消息正文、模型名、会话 ID、缓存键或凭据。只配对 `full = false` 的纯裁剪检查点；缺少标志的记录计入 `legacy_unknown`。

- `before`、`first`、`second` 分别是裁剪前紧邻的请求及裁剪后紧邻的两次请求。`cache_hit_ratio` 是缓存读取占完整输入的比例。`ttft_ms` 是首 token 时延。
- 模型切换、跨用户轮次、会话重置、响应与用量不一一对应、时间倒退或相邻间隔超过 120 秒时排除该周期。`pairs` 仅统计 `pair_excluded` 为空的完整三元组。
- `after` 从裁剪后累计到下次压缩前，不含 `before`。只有 `cycle_excluded` 为空的闭合周期计入 `closed_cycles` 和 `closed_totals`，其余只展示可观测前缀。

## 离线验证

```bash
cargo test --locked -p moc-core --example compaction_lab
```

测试使用本地固定响应，覆盖真实压缩和续做路径、工具隔离、联合评分、缺失用量和离线复评。真实模型对照须手动执行。
