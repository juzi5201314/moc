# 真实上下文压缩实验

实验直接调用 moc 的真实 Core、配置解析、上下文构建与完整压缩管线，面向 `oh-my-pi`（OMP）真实会话的连续消息流，支持按目标上下文大小多轮追加、压缩、录制与离线重放。模型通过 `--model provider/model:level` 指定。

## 运行

需要 Python 3.11+、可用的 moc 供应商配置及 Rust 构建环境。当前录制网关支持 `openai_chat` 协议。

```bash
cargo build -p moc-core --example compaction_lab
python3 scripts/compaction_lab.py \
  --source /absolute/path/to/session.jsonl \
  --model provider/model:high \
  --window 1000000 --targets 400000,600000 --rounds 3 \
  --output /tmp/moc-compaction-run
```

输出目录必须预先不存在，创建后权限设为 `0700`。源会话以只读方式读取，真实模型凭据仅由本地代理进程转发，隔离配置中仅写入占位凭据。

传入 `--prepare-only` 可仅冻结和转换语料。如需执行新的重复实验，指定新的输出目录重跑即可；真实模型采样存在波动，建议对比多轮或多次运行的结果分布。

## 实验语义

- **本地 token 计数**：目标大小基于 moc 的完整模型上下文计数（含系统指令与工具定义）。Core 通过 `moc-tok` 离线分词引擎按目标模型家族精确计数（支持 OpenAI、Claude、Qwen、DeepSeek、Kimi、GLM，未知模型默认采用 `o200k_base`），图片按视觉切片公式计量；供应商返回的实际 usage 另行记录。
- **消息组追加**：消息沿有效父链顺序消费，每轮按完整的工具调用/结果组追加且跨组去重。为保持工具组完整，到达目标时实际 token 可能略高于设定值，精确数值见各轮报告。
- **压缩参数**：模型窗口由 `--window` 覆盖，每组压缩触发阈值按对应目标值覆盖。实验使用默认 `moc` 压缩方法（`instructions = None`），保留默认的近期保护与裁剪参数，由驱动显式调用 `session/compact`（关闭自动续写）。
- **阶段判断**：`shake` 可以裁剪结果或折叠重复写入。压后占用和回收量同时符合[本地结束条件](compaction.md#何时压缩何时结束)时跳过 `soft`。请按 `full`、`stages` 和新增用量判断是否请求摘要；裁剪复用上次摘要时，`method` 仍可能是 `soft`。
- **摘要输出上限**：`soft` 摘要阶段单次输出上限为 32,768 tokens；本地网关会录制每次实际请求体，便于核查输入是否发生容量降档。
- **环境隔离**：隔离环境关闭外部 MCP、技能和项目上下文文件；语料中的工具调用仅作为历史记录导入，按纯数据回放。

## 真实语料与来源

转换器保留用户正文、助手正文、工具调用与工具结果，排除思考过程、重复的供应商响应字段和历史压缩摘要。若 OMP 曾裁剪的工具结果指向 `artifact://N (region R)`，则从同名 sidecar 目录的 `N.shake.log` 仅按引用区域恢复，并冻结实际使用的归档文件。

语料清单记录源文件哈希、有效分支、转换计数、恢复统计和缺失的归档占位（源语料自带的归档缺失属于语料条件，与本次压缩无关）。原始会话与归档快照保存在实验目录中，可追溯每个消息组的原文行号与条目 ID。

## 观测与产物

- **每组产物**：隔离配置、驱动参数、运行日志、会话与 sidecar；每轮另存压缩前后的上下文、会话快照、阶段事件及结果。
- **HTTP 录制**：`http/` 目录逐次保存请求/响应原始字节、状态码、SHA-256 哈希和耗时（含重试与摘要修复请求）。
- **溯源与实时监控**：根目录记录代码版本、脚本源码快照、语料哈希与二进制哈希；运行期间可实时查看持续追加的 `driver.log` 与 `http/events.jsonl`。
- **数据敏感性**：实验产物包含真实任务内容，应与原会话按同等保密级别保管（凭据仅用于内存转发，源会话自身的敏感信息会保留在快照中）。

## 纯裁剪的缓存与时延

可直接对已有真实会话（JSONL 或 `.jsonl.zst`）离线统计纯裁剪前后的缓存与时延表现，按参数顺序输出每份日志的 JSON 报告，且报告中脱敏不包含消息内容、模型名、会话 ID、缓存键或凭据：

```bash
cargo run --locked -p moc-core --example compaction_lab -- --cache-cost \
  /tmp/baseline.jsonl.zst /tmp/candidate.jsonl.zst
```

统计规则：

- **检查点识别**：仅对明确标记 `full = false` 的纯裁剪检查点配对；缺少该标志的历史记录计入 `legacy_unknown`。
- **指标定义**：`before`、`first`、`second` 分别对应裁剪前紧邻的 1 次及裁剪后紧邻的 2 次请求。`input_tokens` 取上游归一化完整输入，`uncached_input_tokens` 为输入减去缓存读取（含缓存新写入），`cache_hit_ratio` 为缓存读取占总输入之比，`ttft_ms` 为首 token 时延；缺失字段按缺失处理。
- **可比性边界**：模型切换、跨用户轮次、会话重置、响应与用量非一一对应，或相邻请求时间倒退/间隔超过 120 秒时，该周期标记为排除。
- **配对与闭合周期**：`pairs` 仅统计 `pair_excluded` 为空的完整三元组，建议按位置比较未缓存输入总量、逐次命中占比与 `ttft_ms` 中位数。`after` 累计检查点之后至下次压缩前的请求数、输入、未命中输入与首 token 时延（不含 `before`）；仅 `cycle_excluded` 为空时计入 `closed_cycles` 与 `closed_totals`，未闭合或中途排除的周期仅展示可观测前缀。
- **对照原则**：保持语料、工具结果、模型、窗口和触发阈值一致，按相同工作进度对齐并汇报排除数量，再配合下文记忆探针验证回查质量（未命中 token 与实际计费规则存在差异，真实上游时延须以在线请求为准）。

## 离线重放

```bash
python3 scripts/compaction_lab.py \
  --bin /tmp/moc-compaction-run/implementation/compaction_lab \
  --replay /tmp/moc-compaction-run \
  --output /tmp/moc-compaction-replay
```

离线重放完全在本地执行，需使用录制时的同一实验二进制，从相同的规范化语料重新运行管线：逐次校验请求匹配并返回录制响应，同时验证所有录制请求均被消费。重放仅对实验路径和 `prompt_cache_key` 做规范化；消息正文或录制文件哈希不匹配时直接报错。

流式响应在网关侧完整缓冲后转交，因此离线耗时仅供流程核对，用于统计首 token 时延请看在线记录。压缩摘要默认发起非流式请求。

若上游的非流式接口在长请求下容易超时，可传入 `--stream-bridge` 将上游请求转为 SSE 流，再在本地聚合为标准 JSON 返回给 moc（压缩提示、模型与思考等级保持不变）。开启后会额外保存 `*.upstream-request.json`、`*.upstream-response.sse` 及其哈希，并在清单中标记 `stream_bridge = true`；流缺少 `[DONE]` 或结束原因时明确失败。原生非流式结果与桥接结果应分别报告。

## 独立记忆探针

题库文件为 JSON，其中 `prompt` 字段发送给模型，证据和参考答案放在其他字段留作人工核对。

```bash
python3 scripts/compaction_lab_probe.py /tmp/moc-compaction-run /tmp/questions.json \
  --output /tmp/moc-compaction-direct --mode direct
python3 scripts/compaction_lab_probe.py /tmp/moc-compaction-run /tmp/questions.json \
  --output /tmp/moc-compaction-retrieval --mode retrieval \
  --select 400k/round-03,600k/round-03
```

- **工具与沙盒隔离**：`direct` 模式禁用全部工具，`retrieval` 模式仅开放 `read`、`grep`、`find`。两种模式均运行在 `workspace_only` 沙盒下，越界访问直接拒绝，只额外允许读取该副本的会话日志与压缩归档，隔离全量语料、其他轮次和参考答案。
- **独立执行条件**：探针在独立的会话和归档副本上运行，复用正常 `SessionPrompt` 上下文构建流程，单次输出上限为 8,192 tokens，与主实验相互隔离。
- **压缩前对照**：`--stage pre` 只表示本轮压缩前。第二轮起可能已经含有先前的摘要。要判断累计损失，另用从未压缩的完整历史作参照；原文超过窗口时应单列，不能当成完整对照。

## 判断遗忘

先判断任务能否正确继续，再比较压后占用。固定原始事件、交接时点和同一句续做请求，事先写清正确行为，分开报告闭卷与允许回查的结果。联合约束按整项判定：例如改一列后复合键仍要保留其他列和顺序，不能按命中几列计分。

记忆探针不开放写入。要验证真实交付，应另用一次性隔离工作区和合成数据，限制可用工具，隔离宿主与临时目录。核对实际工具调用、写入次数、目标路径和产物的消费结果，拒绝的越界尝试也单列；用户要求暂停时，正确行为可能是没有任何写入。对比首次有效结果，重答同一快照和重新生成摘要的结果分别记录。

先依据原文建立带出处的事实清单，再按三类逐轮核对：

1. 必须随上下文保留的目标、禁止事项、用户修正、已决策方案、未完成工作与当前阻塞。
2. 可从文件或归档按需恢复的细节，例如早期日志中的具体数值、大段代码与已完成的局部步骤。
3. 已被新结论覆盖的历史信息，例如被替代方案、过期状态与已纠正的判断。

判断遗忘应结合闭卷回答、独立副本回查与原文人工核对，区分正确保留、压缩遗漏、被后文覆盖、恢复失败和无法判断。探针的题目与回答仅写入独立输出目录。

## 本地验证

```bash
python3 -m unittest discover -s scripts -p 'test_compaction_lab*.py' -v
cargo check -p moc-core --example compaction_lab
```

以上检查离线验证导入、工具组边界、分支选择、归档恢复、录制与重放逻辑；真实大上下文实验单独运行，纳入手动评测流程。
