# ACP 接入

`moc acp` 通过标准输入输出（stdio / NDJSON）提供 ACP（Agent Client Protocol）代理服务，可供 Zed、Neovim 等支持 ACP 的编辑器调用。

`moc` 的主要开发重心在 TUI 和 WebUI，ACP 保持基础协议可用，部分高级交互仅在 TUI / WebUI 提供。

## 启动参数

```bash
moc acp                       # 启动 ACP 服务
moc acp --model <selector>    # 指定默认模型
moc acp --engine ptc          # 指定默认引擎
moc acp --plan                # 默认进入计划模式
moc acp --cwd ~/project       # 指定默认工作目录
moc acp --session-dir <目录>  # 指定会话目录
moc acp --config extra.toml   # 追加配置覆盖
```

`stdout` 专用于传输 ACP 协议报文，日志写入 `stderr`。排查问题时可用 `RUST_LOG=debug moc acp`。

## 在 Zed 中配置

在 Zed 的 `settings.json` 中加入：

```json
{
  "agent_servers": {
    "moc": {
      "command": "/path/to/moc",
      "args": ["acp"],
      "env": {}
    }
  }
}
```

保存后在 Zed 代理面板新建线程并选择 `moc` 即可。

## 与 TUI / WebUI 互通

`moc acp` 与 TUI、WebUI 共用本地配置、会话存储、沙盒、工具和上下文压缩：

- 编辑器中创建的会话（`ses_*`）可以直接在终端用 `moc --resume <id>` 或在浏览器中继续打开。
- 会话由当前持有的 Core 独占；`moc acp` 打开会话期间其他 Core 无法同时打开正文，在编辑器卸载或关闭后即可在 TUI / WebUI 中继续。
- 权限请求与模型提问分别映射到 ACP 的 `session/request_permission` 与 `elicit`（客户端不支持 `elicit` 时自动降级）。

## 支持的协议方法

| 方法 | 说明 |
|---|---|
| `initialize` | 声明会话管理、图片与内嵌上下文能力 |
| `session/new` | 创建会话并返回可用模式与模型选项 |
| `session/load` / `session/resume` | 加载或恢复会话 |
| `session/list` / `close` / `delete` | 分页列举、卸载或删除会话 |
| `session/prompt` / `session/cancel` | 提交文本与图片提示或取消当前轮次 |
| `session/set_mode` | 切换自主程度（`default` / `dont_ask` / `unattended`）或 `plan` |
| `session/set_config_option` | 切换会话模型 |
| `session/request_permission` | 请求工具执行或路径权限 |
| `elicit` | 向编辑器发送模型提问表单 |
| `session/update` | 推送流式正文、思考、工具状态、diff、待办/计划与用量 |

## 限制

- 忽略 `session/new` 传入的 `mcpServers`；MCP 请在 `moc` 自身配置中管理。
- 不支持 `authenticate`；模型供应商和密钥在 `moc` 设置或配置文件中管理。
- 文件读写与命令均在本地执行，不委托客户端的 `fs/*` 与 `terminal/*`。
- 非 ACP 参数（如 `--print`、`--resume`、`--worktree`、`--port`）在 `moc acp` 下会被拒绝。
