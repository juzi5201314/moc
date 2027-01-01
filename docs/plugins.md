# 本地插件

把本地目录中的 JavaScript（ES 模块）放进约定路径，即可在内置 QuickJS 运行时中扩展**自定义工具**、**斜杠命令**、**生命周期钩子**、**提示词片段**与**固定子代理角色**，无需安装 `node_modules`。

> **安全提醒**：插件在 `moc-core` 进程内自动加载执行，**不是安全沙盒**。项目级 `<cwd>/.moc/plugins` 默认开启扫描，进入不可信仓库前先核查 `.moc/plugins`，或在全局配置中设 `[plugins] project = false`。

## 目录结构与加载顺序

```text
<root>/<name>/plugin.json     # 清单（必填）
<root>/<name>/index.js        # 入口模块（可用 main 指定其他文件）
```

按以下优先级扫描，同名先到先得：

1. `<cwd>/.moc/plugins`（逐级向上至 Git 根目录）
2. `[plugins].dirs` 中指定的目录
3. `$MOC_HOME/plugins`（全局）

## 快速示例

**`plugin.json`**（`name` 限 1–64 位小写字母、数字和连字符）：

```json
{
  "name": "hello",
  "version": "0.1.0",
  "description": "示例插件",
  "main": "index.js"
}
```

**`index.js`**（复制 `crates/moc-plugin/js/moc.d.ts` 并配 `jsconfig.json` 可获完整类型提示）：

```js
import { log } from "moc";

export default {
  name: "hello",
  version: "0.1.0",

  async activate() {
    log.info("hello 已启用");
  },

  tools: {
    hello: {
      description: "Greet a user by name.",
      parameters: {
        type: "object",
        properties: { name: { type: "string", description: "Display name." } },
        required: ["name"],
        additionalProperties: false,
      },
      modes: ["default", "ask", "plan"],
      parallel: false,
      async run(input, ctx) {
        return `你好，${input.name}`;
      },
    },
  },

  commands: {
    hello: {
      description: "打印问候",
      usage: "[称呼]",
      run(args) {
        return `hello ${args.trim() || "world"}`;
      },
    },
  },

  hooks: {
    beforeToolCall(event) {
      if (event.name === "bash") return { deny: "本仓库禁止执行 Shell 命令" };
    },
  },

  prompt() {
    return "本仓库的提交信息使用中文。";
  },
};
```

## 扩展能力

### 1. 工具（`tools`）

| 字段 | 说明 |
|---|---|
| `description` | 工具描述（建议简洁英文，直接发送给模型） |
| `parameters` | JSON Schema（`type: "object"`），调用前自动校验 |
| `modes` | 可用模式（`default` / `ask` / `plan`），默认全开 |
| `parallel` | `true` 时可与其他只读工具并行，默认 `false` |
| `run(input, ctx)` | 执行函数；业务失败请返回 `{ content: "...", isError: true }`，避免直接 `throw`（`throw` 会停用插件） |

与内置或 MCP 工具重名时内置优先；PTC 引擎中通过 `await tools.<name>(args)` 调用。

### 2. 斜杠命令（`commands`）

支持简单 `usage` 字符串，也支持结构化 `params`（接入前端二级参数补全与命令胶囊）：

- `kind` 支持 `"text"`、`"choice"`（需提供 `choices`，可嵌套子 `params` 最多 4 层）、`"path"`、`"number"`、`"token"`。

```js
commands: {
  loop: {
    description: "重复执行指令",
    params: [
      { name: "count", kind: "number", required: true, placeholder: "例如 3" },
      { name: "command", kind: "text", required: true },
    ],
    run(args, ctx) { /* ... */ },
  },
}
```

### 3. 生命周期钩子（`hooks`）

**可拦截或改写行为的钩子**（按加载顺序串联执行）：

| 钩子 | 可返回字段 | 触发时机 |
|---|---|---|
| `beforeToolCall` | `{ deny?, arguments? }` | 沙盒与授权检查之前 |
| `afterToolCall` | `{ content?, structuredContent? }` | 结果归档与回传模型之前 |
| `messageReceived` | `{ text? }` | 输入消息写入历史之前 |
| `sessionStart` | `{ messages?: [{ role?, text }] }` | 新会话首条用户消息之前 |
| `permissionRequested` | `{ option? }` | 弹出权限确认之前（仅限一次性选项） |
| `agentStarted` | `{ task? }` | 子代理首轮提示之前 |

**只读观察钩子**：`beforePrompt` / `afterPrompt`、`sessionEnd`、`sessionConfigChanged`、`beforeModelCall` / `afterModelCall`、`beforeCompaction` / `afterCompaction`、`permissionResolved`、`planDecided`、`agentFinished`、`jobFinished`、`userCommand`。

### 4. 提示词片段（`prompt`）

`prompt(ctx)` 返回字符串或字符串数组并拼入系统提示 `<plugins>` 段（受 `max_prompt_chars` 限制）。避免在其中返回时间戳、随机数等每轮变化的内容，以免击穿上游提示缓存。

### 5. 固定子代理角色（`agents.registerPreset`）

在模块加载阶段注册（`explorer`、`browser`、`sidekick`、`plan-reviewer` 为保留名）。设 `readOnly: true` 禁用文件写入与生图输出路径，沙盒内 Bash 仅可写入[临时目录和允许的开发缓存](sandbox.md#只读子代理)：

```js
import { agents } from "moc";

agents.registerPreset({
  name: "docs-reader",
  description: "只读检索项目文档并返回文件位置",
  model: "inherit",
  readOnly: true,
  systemPrompt: "Read-only research; cite exact files and line numbers; refuse edits.",
  tools: { allow: ["read", "grep", "find", "bash"] },
});

export default {};
```

## 内置 `moc` 模块 API

| 导出 | 说明 |
|---|---|
| `version` | 宿主 API 版本（当前 `"2"`） |
| `session()` | 当前会话快照 `{ sessionId, cwd, mode, permission, model, isSubagent }` |
| `log.debug/info/warn/error` | 写入日志（`RUST_LOG=moc_plugin=debug` 可见） |
| `tools.call(name, args)` | 在工具 `run` 内调用只读内置工具（`read` / `grep` / `find` / `web_fetch`） |
| `config.register/get/set` | 声明并读写插件配置（自动生成设置项；`secret` 类型磁盘仍明文） |
| `session.state` / `ctx.state` | 按「会话 + 插件」隔离的持久化 JSON 键值存储 |
| `agents.registerPreset` | 注册固定子代理角色 |

## 配置、重载与错误码

每个插件独占线程与 QuickJS 运行时，仅可导入 `moc` 与插件目录内相对路径，不提供网络、本地文件或定时器 API。修改插件文件后下次提示自动热重载；因异常/超时停用后运行 `/plugins reload` 恢复。

```toml
[plugins]
enabled = true
user = true                   # 扫描 $MOC_HOME/plugins
project = true                # 扫描 <cwd>/.moc/plugins
dirs = []
disable = []
max_plugins = 32
memory_limit_bytes = 67108864 # 单插件内存上限（64 MiB）
load_timeout_ms = 5000
call_timeout_ms = 5000
max_prompt_chars = 4000
```

| 错误码 | 含义 |
|---|---|
| `E_PLUGIN_MANIFEST` / `E_PLUGIN_DESCRIPTOR` | 清单或 `export default` 结构校验失败 |
| `E_PLUGIN_LOAD` / `E_PLUGIN_IMPORT` | 入口读取失败或导入路径越界 |
| `E_PLUGIN_AGENT` | 角色注册时机非法、重名或定义无效 |
| `E_PLUGIN_CONFIG` / `E_PLUGIN_VALUE` | 配置写盘失败或 `state` 含不可序列化值 |
| `E_PLUGIN_MEMORY` / `E_PLUGIN_TIMEOUT` / `E_PLUGIN_INTERRUPTED` | 内存超限、超时或被取消 |
| `E_PLUGIN_DISABLED` | 插件已因故障停用（运行 `/plugins reload` 恢复） |
| `E_PLUGIN_STATE` | 无会话上下文调用会话 API 或 Promise 永不结束 |
| `E_PLUGIN_ARGUMENTS` / `E_PLUGIN_TOOLS_UNAVAILABLE` / `E_PLUGIN_DENIED` | 入参校验失败、非法调用 `tools.call` 或被钩子拒绝 |
