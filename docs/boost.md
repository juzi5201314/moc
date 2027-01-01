# Boost 接力（`/boost`）

`/boost <任务>` 用于单次任务的串行接力增强：主代理依次派两名独立子代理先做、再复核改进，最后由主代理验收。

```text
/boost 调查 @src/cache.rs 的命中率为什么下降，给出证据，不修改代码。
/boost 修复 @src/cache.rs 过期条目仍被命中的问题，补充测试并运行。
```

主代理根据任务描述自动走**编码**或**调查**分支；该命令只作用于本次请求，不影响后续普通对话。也可以先用 `/plan --boost` 起草计划，审批时再选择 Boost 执行。

## 执行流程

每轮分三步：

1. **Work**：初做者根据原始任务、附件与必要背景完成实现和测试（或调查取证）。
2. **Improve**：改进者在新会话中重读需求、第一棒报告与当前文件，寻找反例、复跑检查并修正问题。
3. **Verify**：主代理对照需求抽查。通过、受阻或达到轮数上限时输出结论；仍有具体缺口则再开一轮。

两名工作者共享当前工作目录，不继承彼此的思考和工具历史。进度显示在顶栏（如 `Boost · Code · 2/3 · Improve`），可在子代理视图中查看各棒历史和用量。

## 配置与费用

**默认不限轮数。** 每轮主代理与两名工作者都会独立消耗模型用量；要控制开销，可先将 `max_rounds` 设为 `1`。

在设置页的 **Roles**（`Boost Worker` / `Boost Improver`）和 **Session → Boost Round Limit** 中配置，或写入配置文件：

```toml
[models.roles]
boost_worker = "inherit"
boost_improver = "inherit"

[boost]
max_rounds = 1  # 含首轮，0 表示不限
```

角色模型可填具体选择器（如 `cloud/reviewer:high`），也可引用其他对话角色（如 `role:explore`、`role:boost_worker`，不可成环）。

## 权限、停止与恢复

- 需在空闲主会话启动（先退出 Plan、暂停活跃 Goal、退出蜂群并收回 Fusion 交接）。
- 编码工作者使用当前会话权限，Bash 仅前台运行；调查工作者和主代理验收采用[只读角色](sandbox.md#只读子代理)。
- 按 `Esc`（WebUI 点 **Stop**）会停止派发下一棒，已写入工作目录的改动保留。
- 用 Boost 执行已批准计划时，主代理给出最终答复即自动退出 Boost；若验收结论为「受阻」或「未完成」，计划与后续队列保持暂停，可直接在主会话补充信息继续验收。
- 上游中断或休眠后，用 `/retry` 或 **Resume** 从断点继续，已交付的工作者不会重跑；如需放弃挂起的 Boost，在 TUI 输入 `/boost` 或在 WebUI 点击 **Abandon Boost**。
