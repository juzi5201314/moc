# 本地插件系统

## 目的

相比需要配置外部进程或网络服务的 MCP，很多项目只需要一个几十行脚本就能完成的轻定制（例如注册项目专属命令、拦截特定工具调用、注入仓库规范或自定义只读子代理角色）。`moc` 的插件系统把本地目录里的 **JavaScript（ES 模块）** 直接加载到内置 QuickJS 运行时中执行——无需安装命令、无需 `node_modules` 或远程注册表，把目录放进约定路径即可生效。

插件可扩展五类能力：**自定义工具**、**斜杠命令**（支持结构化参数胶囊）、**生命周期钩子**、**提示词片段**与**固定子代理角色**。

> **安全与运行副作用（使用前必读）**
>
> 1. **非安全沙盒且项目插件默认自动执行**：发现到的插件会在 `moc-core` 进程内自动加载执行。项目目录 `<cwd>/.moc/plugins` 默认开启扫描，**进入或克隆不可信仓库前请先核查 `.moc/plugins`，或在全局配置中关闭 `[plugins] project = false`**。
> 2. **动态提示词会击穿上游缓存**：`prompt(ctx)` 每轮重建；不要在其中写入时间戳、随机数等每轮变化的内容，否则会导致提示缓存每轮失效。
> 3. **异常抛出自动停用**：在工具或命令回调中直接 `throw` 会被视为插件故障并自动停用该插件（业务报错应返回 `{ content: "...", isError: true }`）；修复后运行 `/plugins reload` 即可恢复。
> 4. **`secret` 配置磁盘明文**：插件注册的 `secret` 类型配置仅在界面遮罩显示，写入 `.moc/config.toml` 或 `~/.moc/config.toml` 时仍是明文。

## 发现规则与目录结构

```text
<root>/<name>/plugin.json     # 插件清单
<root>/<name>/index.js        # 入口模块（可在清单中用 main 指定其他文件）
```

按以下优先级扫描，**同名插件先到先得**（跳过 `.` 开头目录，符号链接先规范化再去重）：

| 优先级 | 来源目录 | 说明 |
|---|---|---|
| 1（最高） | `<cwd>/.moc/plugins`（逐级向上至 Git 根目录） | 离当前工作目录越近优先级越高 |
| 2 | 配置文件 `[plugins].dirs` 指定的目录 | 支持 `~` 展开 |
| 3 | `$MOC_HOME/plugins` | 跨项目全局可用 |

禁用项目扫描或单个插件：

```toml
[plugins]
project = false      # 不扫描项目目录
disable = ["noisy"]  # 按名称禁用特定插件
```

## 快速编写一个插件

### 1. 清单文件 `plugin.json`

```json
{
  "name": "hello",
  "version": "0.1.0",
  "description": "示例插件",
  "main": "index.js"
}
```

- `name`：必填，1–64 位，小写字母开头，仅含小写字母、数字和连字符（显示在 `/plugins` 中）。
- `main`：可选，默认 `index.js`，必须位于插件目录内且后缀为 `.js` / `.mjs`。不接受未知字段。

### 2. 入口模块 `index.js`

入口文件 `export default` 一个描述对象（参考仓库内 `examples/plugins/hello`，将 `crates/moc-plugin/js/moc.d.ts` 复制到插件目录并配合 `jsconfig.json` 可获完整类型提示）：

```js
import { log, session, tools } from "moc";

export default {
  name: "hello",
  version: "0.1.0",

  // 加载后调用一次（支持 async）；此时无会话上下文，不可调用 session() 或 tools.call()
  async activate() {
    log.info("hello 已启用");
  },
  deactivate() {},

  tools: {
    hello: {
      description: "Greet a user by name.",
      parameters: {
        type: "object",
        properties: { name: { type: "string", description: "Display name." } },
        required: ["name"],
        additionalProperties: false,
      },
      modes: ["default", "ask", "plan"], // 可选，默认全开
      parallel: false,                   // 可选，默认 false（串行）
      async run(input, ctx) {
        return `你好，${input.name}`;
      },
    },
  },

  commands: {
    hello: {
      description: "打印一次问候",
      usage: "[称呼]",
      run(args, ctx) {
        return `hello ${args.trim() || "world"}`;
      },
    },
  },

  hooks: {
    beforeToolCall(event, ctx) {
      if (event.name === "bash") return { deny: "本仓库禁止执行 Shell 命令" };
    },
    afterToolCall(event, ctx) {
      log.debug("工具完成", event.name, event.isError);
    },
  },

  prompt(ctx) {
    return "本仓库的提交信息使用中文。";
  },
};
```

## 五类扩展能力详解

### 1. 工具（`tools`）

| 字段 | 说明 |
|---|---|
| `description` | 必填非空，直接作为工具说明发给模型（建议用简洁准确的英文） |
| `parameters` | 必填，JSON Schema（`type: "object"`），调用前自动校验 |
| `modes` | 可选，`default` / `ask` / `plan` 子集，默认全开 |
| `parallel` | 默认 `false`；设为 `true` 时可与其他只读工具并行执行 |
| `run(input, ctx)` | 必填，接收校验后的入参与会话快照 |

- 工具名全局唯一（字母、数字、下划线、连字符）；与内置或 MCP 工具撞名时内置优先并告警。
- 在 PTC 引擎中可通过 `await tools.<name>(args)` 或 `await tools["name"](args)` 调用。
- 返回值：`string` 直接作为正文；`{ content, structuredContent?, isError? }` 为富结果；其他 JSON 值序列化为文本；`null`/`undefined` 为空正文。业务失败请返回 `{ content: "...", isError: true }`，不要 `throw`。

### 2. 斜杠命令（`commands`）

注册后自动进入 TUI 与 WebUI 补全表（与内置命令撞名时内置优先）。`run(args, ctx)` 接收命令后的原始字符串，参数错误直接返回提示文本。

除简单 `usage` 字符串外，还支持声明结构化 `params`，直接复用前端二级参数补全与可编辑命令胶囊：

- `kind` 支持 `"text"`（自由正文，留在胶囊外）与 `"choice"` / `"path"` / `"number"` / `"token"`（自动收入命令胶囊，点击可编辑）；
- `choice` 须提供非空去重 `choices`（每项可递归嵌套子 `params`，最多 4 层），可设 `acceptsText: true` 同时允许自由文本；
- 可选填写 `required`、`description`、`placeholder`、`defaultBehavior`。

```js
commands: {
  loop: {
    description: "重复执行指令",
    params: [
      { name: "count", kind: "number", required: true, description: "重复次数", placeholder: "例如 3" },
      { name: "command", kind: "text", required: true, description: "要执行的指令" },
    ],
    run(args, ctx) { /* ... */ },
  },
}
```

### 3. 生命周期钩子（`hooks`）

按加载顺序依次执行，后一个插件能看到前一个的改写结果；模型直发与经 `execute` 发起的调用均触发 `beforeToolCall` / `afterToolCall`（插件内部 `tools.call` 不重入钩子）。

**可改写行为的钩子**（返回字段类型不对时忽略并告警，不停用插件）：

| 钩子 | 可返回字段 | 生效时机 |
|---|---|---|
| `beforeToolCall` | `{ deny?, arguments? }` | 沙盒判定、危险命令检查与授权弹窗之前 |
| `afterToolCall` | `{ content?, structuredContent? }` | 结果归档、写盘与回传模型之前 |
| `messageReceived` | `{ text? }` | 用户输入、插队消息或代理消息写入历史之前 |
| `sessionStart` | `{ messages?: [{ role?: "system"\|"user", text }] }` | 新会话创建后、首条用户消息之前 |
| `permissionRequested` | `{ option? }` | 询问用户之前；仅限本次提供的一次性选项（`allow_once` / `reject_once`） |
| `agentStarted` | `{ task? }` | 子代理首轮提示之前 |

**只读观察钩子**（忽略返回值）：

| 钩子 | 时机 | 主要载荷字段 |
|---|---|---|
| `beforePrompt` / `afterPrompt` | 提示发送前 / 结束后 | `promptId`, `model`, `mode`, `text`, `finishReason`, `usage`, `durationMs`, `error` |
| `sessionEnd` | 会话删除或卸载前 | `sessionId`, `reason` (`deleted` \| `unloaded`) |
| `sessionConfigChanged` | 引擎/自主程度/计划态/模型/权限变更后 | `field`, `from`, `to` |
| `beforeModelCall` / `afterModelCall` | 每次模型请求前后 | `promptId`, `attempt`, `provider`, `model`, `effort`, `usage`, `firstTokenMs`, `mismatch`, `error` |
| `beforeCompaction` / `afterCompaction` | 上下文压缩前后 | `reason`, `method`, `tokensBefore`, `tokensAfter`, `ok`, `error` |
| `permissionResolved` / `planDecided` | 权限答复后 / 计划审批后 | `requestId`, `option` / `planId`, `action` |
| `agentFinished` / `jobFinished` / `userCommand` | 子代理结束 / 后台任务结束 / `!` 命令结束 | 对应 ID、状态、耗时与结果摘要 |

### 4. 提示词片段（`prompt`）

`prompt(ctx)` 返回字符串或字符串数组，按插件名排序拼入系统提示的 `<plugins>` 段，受 `[plugins].max_prompt_chars` 限制。

### 5. 固定子代理角色（`agents.registerPreset`）

仅在模块加载阶段可注册（运行期回调不可调用）；`explorer`、`browser`、`sidekick`、`plan-reviewer` 为保留名。角色定义在创建子代理时冻结，工具策略只能收窄、不能超出当前会话权限；独立计划审查不加载插件角色、工具或提示词。

`readOnly` 为可选布尔值，默认 `false`。设为 `true` 时禁用 `write`、`edit` 和 `image_gen.output_path`。沙盒内 Bash 只能写入[临时目录和允许的开发缓存](sandbox.md#只读子代理)。Full 和 YOLO 下仍靠提示词要求模型只读。MCP 服务独立于 Bash 沙盒。角色不会根据提示词或工具列表自动判为只读，嵌套委托受上级的只读限制。

```js
import { agents } from "moc";

agents.registerPreset({
  name: "docs-reader",
  description: "只读检索项目文档并返回文件位置，不负责修改",
  model: "inherit", // 可指定模型，或设 "none" 禁用
  readOnly: true,
  systemPrompt: "Read-only research; cite exact files and line numbers; refuse edits.",
  tools: { allow: ["read", "grep", "find", "bash"] }, // allow 与 deny 互斥；自动保留 yield
});

export default {};
```

## `moc` 内置模块 API

| 导出 | 说明 |
|---|---|
| `version` | 宿主 API 版本（当前 `"2"`） |
| `session()` | 当前会话快照 `{ sessionId, cwd, mode, permission, model, isSubagent }`；在 `activate`/`deactivate` 调用报 `E_PLUGIN_STATE` |
| `log.debug/info/warn/error(...)` | 写入 moc 日志（`RUST_LOG=moc_plugin=debug` 可见） |
| `tools.call(name, args)` | 仅可在工具 `run` 中调用，白名单限于只读内置工具 `read`、`grep`、`find`、`web_fetch` |
| `config.register/get/set` | 声明、读取与写回本插件的持久化配置 |
| `session.state` / `ctx.state` | 按「会话 ID + 插件名」隔离的同步持久化键值存储 |
| `agents.registerPreset` | 模块加载阶段注册固定子代理角色 |

- **插件配置（`config`）**：顶层调用 `config.register(key, def)` 后自动归类到 `[plugins."<name>".config]` 并在 `/config` 生成设置项（支持 `bool` / `integer` / `number` / `text` / `secret` / `multiline` / `strings` / `object` / `choice`）。`config.set(key, value)` 写回插件来源层配置，传 `null` 删除覆盖。
- **会话状态（`session.state`）**：赋值即同步写盘，返回深冻结快照（改嵌套字段需整值回写），仅接受可无损 JSON 序列化的值。与对话历史分文件存放，回退、清空、压缩和恢复均保留 `state`，删会话时一并清理；新会话与子代理状态独立。

## 运行限制、配置与错误码

- **独立线程与资源限制**：每个插件独占线程与 QuickJS 运行时（串行执行，互不阻塞）。仅允许导入 `moc` 与插件目录内相对路径，不提供 `node_modules`、网络、文件或定时器 API（只读文件/网页走 `tools.call`）。
- **热重载与恢复**：修改插件文件或保存配置后在下次提示或查看列表时自动重载；因超限/超时/异常被停用后，执行 `/plugins reload`（Web 点击「重载插件」）恢复。

```toml
[plugins]
enabled = true
user = true                   # 扫描 $MOC_HOME/plugins
project = true                # 扫描 <cwd>/.moc/plugins
dirs = []
disable = []
max_plugins = 32
memory_limit_bytes = 67108864 # 单插件内存上限（64 MiB）
load_timeout_ms = 5000        # 加载与 activate 超时
call_timeout_ms = 5000        # 单次调用超时
max_prompt_chars = 4000       # 插件提示词总字符上限
```

| 错误码 | 含义 |
|---|---|
| `E_PLUGIN_MANIFEST` | `plugin.json` 读取、解析或字段校验失败 |
| `E_PLUGIN_LOAD` / `E_PLUGIN_IMPORT` | 入口读取失败，或模块路径非法/越出插件目录 |
| `E_PLUGIN_DESCRIPTOR` | `export default` 结构非法（未知字段、缺 `run`、名称不合规等） |
| `E_PLUGIN_AGENT` | `agents.registerPreset` 调用时机非法、角色名重复/保留或定义无效 |
| `E_PLUGIN_CONFIG` / `E_PLUGIN_VALUE` | 配置校验/写盘失败，或 `state` 含不可无损序列化 JSON 的值 |
| `E_PLUGIN_MEMORY` / `E_PLUGIN_TIMEOUT` / `E_PLUGIN_INTERRUPTED` | 内存超限、超时或被取消 |
| `E_PLUGIN_DISABLED` | 插件因先前故障已停用（执行 `/plugins reload` 恢复） |
| `E_PLUGIN_STATE` | 无会话上下文访问会话 API，或返回始终 pending 的 Promise |
| `E_PLUGIN_ARGUMENTS` | 模型传入的工具参数不符合 `parameters` Schema |
| `E_PLUGIN_TOOLS_UNAVAILABLE` | 在禁止位置或超出只读白名单调用 `tools.call` |
| `E_PLUGIN_DENIED` | 工具调用被 `beforeToolCall` 钩子拒绝 |
