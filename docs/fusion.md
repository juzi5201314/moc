# Fusion 双模型

Fusion 在同一会话中组合两个模型，由主模型按需拆活并统一验收：

- **Lead（主模型）**：负责对话、架构判断、关键修改与最终验收。
- **Sidekick（执行搭档）**：由 Lead 委派，处理范围清楚、可独立验证的子任务（如迁移测试、复现问题、批量检查）。

简单问答或小改动直接用单模型即可，委派交接本身会产生额外上下文开销。

## 启用方式

- **TUI**：按 `Ctrl+P`（或输入 `/model`）切到 **Fusion**，分别选择 Lead 与 Sidekick。
- **WebUI**：按 `Alt+P` 打开模型选择器切到 **Fusion**。
- **命令行**：
  ```bash
  moc --model 'fusion:work/reasoner:high+local/coder:8b:off'
  ```
- **配置文件简写**：在 `~/.moc/config.toml` 配好两侧后，可直接用 `moc --model fusion`：
  ```toml
  [models.fusion]
  lead = "work/reasoner:high"
  sidekick = "local/coder:8b:off"
  ```

两侧可以选用相同模型，也可以跨供应商搭配。

## 工作方式

- **单主线视图**：对话中统一显示为 `Fusion`，两侧的文件读写、命令与审批按常规工具调用呈现；内部委派与汇报默认折叠。
- **独立上下文与验收**：Lead 与 Sidekick 各自维护上下文。Lead 默认等待搭档完成并核对交付报告后输出最终答复，也可在存在独立并行任务时异步委派并随后用 `wait_agent` 收回。
- **续用与重试**：搭档支持 `keep`（续用同一搭档）、`compact`（先压缩搭档历史）、`fresh`（新开搭档会话）与 `retry`（原地重试中断任务）。
- **中断恢复**：遇到限流或断网挂起时，在主会话运行 `/retry`（WebUI 点 **Resume**）恢复，详见 [子代理恢复](tui.md#聚焦子代理与故障恢复)。

## 切换模型与费用

- **更换搭档**：Lead 上下文不变；空闲搭档在下次委派时切到新模型，运行中的任务按原模型完成。
- **切回单模型**：若仍有未结束的搭档交接，在普通模式下发送下一条消息时会先结束搭档，并把交接摘要注入 `<fusion-handoff>` 交给单模型接管。
- **分项统计**：`/usage` 与 WebUI 用量面板会分别列出 **Lead**、**Sidekick** 和 **Total** 的调用次数与估算费用。

## 注意事项

- Lead 与 Sidekick 共用当前工作目录，没有文件锁，避免安排两侧同时修改同一文件。
- Fast Mode 仅对 Lead 生效。
- 仅在常规模式下支持新派发 Sidekick；存在未完结的搭档交接时不能启动 `/swarm`。
- 跨供应商搭配时，Sidekick 会读取权限范围内的项目文件与 Lead 转交的资料，请确认供应商的数据合规要求。
