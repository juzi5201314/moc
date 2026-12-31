import { describe, expect, it } from "vitest";
import { t } from "@/lib/i18n";
import type { SlashCommand } from "@/lib/slash";
import {
  applyCommandChipEdit,
  applySlashCommandPrefix,
  buildCommandEntries,
  buildSubmenuItems,
  type CommandContext,
  commandDisabledReason,
  commandTrailing,
  findSlashTrigger,
  firstEnabledIndex,
  parseCommandChip,
  resolveCommandInvocation,
  resolveStage2,
  stepEnabledIndex,
  stripTriggerFromDraft,
} from "./command-params";

const BASE_CTX: CommandContext = {
  isDraft: false,
  promptRunning: false,
  skillsWorking: false,
  autonomy: "dont_ask",
  permission: "workspace",
  permissionModes: ["full", "yolo", "workspace", "workspace_only"],
  mcpServers: [
    {
      name: "github",
      phase: "connected",
      target: "https://mcp.example/github",
      tool_count: 12,
      transport: "http",
    },
    {
      name: "local-db",
      phase: "failed",
      target: "npx db-mcp",
      error: "spawn ENOENT",
      transport: "stdio",
    },
  ],
};

const COMMANDS: SlashCommand[] = [
  {
    name: "export",
    description: "导出为 Markdown",
    group: "session",
    needsSession: true,
    availableDuringTask: true,
    params: [
      {
        name: "path",
        kind: "path",
        required: false,
        description: "自定义保存路径",
        placeholder: "例如 ./session.md",
        defaultBehavior: "保存到默认路径并下载",
      },
    ],
  },
  {
    name: "new",
    description: "新建 session",
    group: "session",
    needsSession: false,
    availableDuringTask: true,
  },
  {
    name: "goal",
    description: "管理 session 目标",
    group: "session",
    needsSession: true,
    availableDuringTask: true,
    params: [
      {
        name: "objective",
        kind: "choice",
        required: false,
        acceptsText: true,
        description: "输入目标或选择子命令",
        placeholder: "输入新的 session 目标…",
        defaultBehavior: "查看当前目标",
        choices: [
          {
            value: "edit",
            description: "修改当前目标",
            params: [
              {
                name: "objective",
                kind: "text",
                required: true,
                description: "替换目标描述",
                placeholder: "输入修改后的目标…",
              },
            ],
          },
          { value: "pause", description: "暂停自动续跑" },
          { value: "clear", description: "清除目标" },
        ],
      },
    ],
  },
  {
    name: "autonomy",
    description: "切换自主程度",
    group: "mode",
    needsSession: false,
    availableDuringTask: false,
    params: [
      {
        name: "level",
        kind: "choice",
        required: false,
        description: "选择自主档位",
        defaultBehavior: "循环切换到下一档",
        choices: [
          { value: "default", description: "常规确认" },
          { value: "dont_ask", description: "减少询问" },
          { value: "unattended", description: "无人值守" },
        ],
      },
    ],
  },
  {
    name: "permission",
    description: "切换权限模式",
    group: "mode",
    needsSession: false,
    availableDuringTask: false,
    params: [
      {
        name: "mode",
        kind: "dynamic",
        required: false,
        description: "选择权限级别",
        defaultBehavior: "查看当前权限",
        dynamic: "sandbox_mode",
        choices: [{ value: "clear", description: "清空授权" }],
      },
    ],
  },
  {
    name: "ask",
    description: "只读问答",
    group: "mode",
    needsSession: false,
    availableDuringTask: true,
    params: [
      {
        name: "question",
        kind: "text",
        required: true,
        description: "只读问题内容",
        placeholder: "输入只读问题…",
      },
    ],
  },
  {
    name: "mcp",
    description: "管理 MCP",
    group: "plugins",
    needsSession: false,
    availableDuringTask: true,
    params: [
      {
        name: "action",
        kind: "choice",
        required: false,
        description: "MCP 操作",
        defaultBehavior: "打开 MCP 面板",
        choices: [
          {
            value: "reconnect",
            description: "重连 MCP",
            params: [
              {
                name: "server",
                kind: "dynamic",
                required: false,
                description: "指定单个 server",
                placeholder: "选择 server",
                defaultBehavior: "重连全部 MCP",
                dynamic: "mcp_server",
              },
            ],
          },
        ],
      },
    ],
  },
  {
    name: "compact-skills",
    description: "压缩 skills",
    group: "context",
    needsSession: false,
    availableDuringTask: false,
    params: [
      {
        name: "action",
        kind: "choice",
        required: false,
        description: "选择维护方式",
        defaultBehavior: "增量压缩",
        choices: [
          { value: "compact", description: "增量压缩" },
          {
            value: "cleanup",
            description: "清理失效缓存",
            params: [
              {
                name: "scope",
                kind: "choice",
                required: false,
                description: "清理范围",
                choices: [{ value: "all", description: "清空全部缓存" }],
              },
            ],
          },
        ],
      },
    ],
  },
];

describe("command-params 结构化参数引擎", () => {
  it("空查询按规范分组排序，输入过滤词拍平，草稿态与运行态正确置灰并跳过首焦", () => {
    const draftCtx: CommandContext = { ...BASE_CTX, isDraft: true };
    const entries = buildCommandEntries("/", COMMANDS, undefined, draftCtx);
    expect(entries.map((e) => e.command.name)).toEqual([
      "export",
      "new",
      "goal",
      "autonomy",
      "permission",
      "ask",
      "compact-skills",
      "mcp",
    ]);
    // 只有每组第一项展示分组标题。
    expect(entries.filter((e) => e.showGroupHeading).map((e) => e.groupKey)).toEqual([
      "session",
      "mode",
      "context",
      "plugins",
    ]);
    // export 在草稿态不可用，首个可用命令为 new（下标 1），步进也自动跳过不可用项。
    expect(entries[0].disabledReason).toBeTruthy();
    expect(firstEnabledIndex(entries)).toBe(1);
    expect(stepEnabledIndex(entries, 1, 1)).toBe(3);

    // 过滤查询时拍平且高亮前缀匹配字符（含前导 `/` 偏移）。
    const searched = buildCommandEntries("/au", COMMANDS, undefined, BASE_CTX);
    expect(searched).toHaveLength(1);
    expect(searched[0].showGroupHeading).toBe(false);
    expect(searched[0].titleMatches).toEqual([1, 2]);
  });

  it("权限快照加载中不展示固定候选或未知的当前值", () => {
    for (const permissionModes of [undefined, []]) {
      const ctx: CommandContext = { ...BASE_CTX, permission: "workspace", permissionModes };
      const entries = buildSubmenuItems(COMMANDS[4], ctx).flat;
      expect(entries.map((item) => item.fillText)).toEqual(["/permission", "/permission clear"]);
      expect(commandTrailing(COMMANDS[4], ctx)).not.toMatchObject({ currentValue: "Workspace" });
    }
  });
  it("一级行尾仅对子命令展示箭头，状态类附可读当前值，不展示 Required/Optional", () => {
    expect(commandTrailing(COMMANDS[1], BASE_CTX)).toBeNull();
    expect(commandTrailing(COMMANDS[0], BASE_CTX)).toBeNull();
    expect(commandTrailing(COMMANDS[5], BASE_CTX)).toBeNull();
    expect(commandTrailing(COMMANDS[3], BASE_CTX)).toEqual({
      kind: "submenu",
      currentValue: "Don't ask",
    });
    expect(commandTrailing(COMMANDS[4], { ...BASE_CTX, permission: "workspace_only" })).toEqual({
      kind: "submenu",
      currentValue: "Workspace only",
    });
  });

  it("二级菜单构建一律填入输入框，展开 1 级子选项并标记当前值与 MCP 状态", () => {
    const goalSub = buildSubmenuItems(COMMANDS[2], BASE_CTX);
    expect(goalSub.flat.map((a) => [a.key, a.fillText, a.closeMenu])).toEqual([
      ["__default__", "/goal", true],
      ["__text__", "/goal ", false],
      ["choice:edit", "/goal edit ", false],
      ["choice:pause", "/goal pause", true],
      ["choice:clear", "/goal clear", true],
    ]);
    // 自由文本入口自身即参数占位，不再重复挂 nextParam 导致 `<objective> objective Required`。
    const goalText = goalSub.flat.find((a) => a.key === "__text__");
    expect(goalText?.label).toBe("<objective>");
    expect(goalText?.nextParam).toBeUndefined();

    const mcpSub = buildSubmenuItems(COMMANDS[6], BASE_CTX);
    expect(mcpSub.flat.map((a) => [a.label, a.fillText, a.statusTone ?? null])).toEqual([
      [expect.any(String), "/mcp", null],
      ["reconnect", "/mcp reconnect", null],
      ["reconnect github", "/mcp reconnect github", "success"],
      ["reconnect local-db", "/mcp reconnect local-db", "destructive"],
    ]);

    const autonomySub = buildSubmenuItems(COMMANDS[3], BASE_CTX);
    const currentItem = autonomySub.flat.find((a) => a.current);
    expect(currentItem?.fillText).toBe("/autonomy dont_ask");
  });

  it("阶段二支持自由文本引导、多级子命令钻取、动态 MCP 列表与精确完成态放行", () => {
    // 必填自由文本：空参数给出 ghostPlaceholder 与 missingRequired。
    const askEmpty = resolveStage2("/ask ", 5, COMMANDS, undefined, BASE_CTX);
    expect(askEmpty?.kind).toBe("hint");
    if (askEmpty?.kind === "hint") {
      expect(askEmpty.missingRequired).toBe(true);
      expect(askEmpty.ghostPlaceholder).toBe("输入只读问题…");
    }

    // 多级钻取 `/goal edit ` 进入必填 objective 引导；输入文本后不再缺失。
    const goalEditEmpty = resolveStage2("/goal edit ", 11, COMMANDS, undefined, BASE_CTX);
    expect(goalEditEmpty?.kind).toBe("hint");
    if (goalEditEmpty?.kind === "hint") {
      expect(goalEditEmpty.commandPath).toBe("/goal edit");
      expect(goalEditEmpty.missingRequired).toBe(true);
      expect(goalEditEmpty.ghostPlaceholder).toBe("输入修改后的目标…");
    }

    // 混合命令 `/goal 新目标` 不命中子命令时切回非阻塞文本提示。
    const goalFreeText = resolveStage2("/goal 修复单测", 10, COMMANDS, undefined, BASE_CTX);
    expect(goalFreeText?.kind).toBe("hint");

    // 已完整输入唯一叶子子命令 `/goal pause` 时返回 null，不拦截回车执行。
    expect(resolveStage2("/goal pause", 11, COMMANDS, undefined, BASE_CTX)).toBeNull();

    // 多级动态钻取 `/mcp reconnect ` 列出实时 MCP server；无 server 时给出空态提示。
    const mcpServers = resolveStage2("/mcp reconnect ", 15, COMMANDS, undefined, BASE_CTX);
    expect(mcpServers?.kind).toBe("choices");
    if (mcpServers?.kind === "choices") {
      expect(mcpServers.items.map((item) => item.fillText)).toEqual([
        "/mcp reconnect github",
        "/mcp reconnect local-db",
      ]);
    }
    const mcpEmpty = resolveStage2("/mcp reconnect ", 15, COMMANDS, undefined, {
      ...BASE_CTX,
      mcpServers: [],
    });
    expect(mcpEmpty?.kind).toBe("hint");
    if (mcpEmpty?.kind === "hint") {
      expect(mcpEmpty.emptyDynamicNotice).toBeTruthy();
    }

    // `/compact-skills cleanup ` 钻取 `all`。
    const cleanup = resolveStage2("/compact-skills cleanup ", 24, COMMANDS, undefined, BASE_CTX);
    expect(cleanup?.kind).toBe("choices");
    if (cleanup?.kind === "choices") {
      expect(cleanup.items[0].fillText).toBe("/compact-skills cleanup all");
    }
  });

  it("命令胶囊收拢非自然语言参数（含多级子命令、路径与插件 usage），保留自然语言正文并支持编辑写回", () => {
    const loopCmd: SlashCommand = {
      name: "loop",
      description: "重复执行指令",
      usage: "<count> <command>",
      plugin: "demo",
    };
    const all = [...COMMANDS, loopCmd];

    // 非自然语言子命令进入胶囊；自由文本自然语言留在胶囊外。
    const goalPause = parseCommandChip("/goal pause", all, BASE_CTX);
    expect(goalPause?.tokens).toEqual(["goal", "pause"]);
    expect(goalPause?.trailingText).toBe("");
    expect(goalPause?.editable).toBe(true);

    const goalEdit = parseCommandChip("/goal edit 修复单测", all, BASE_CTX);
    expect(goalEdit?.tokens).toEqual(["goal", "edit"]);
    expect(goalEdit?.trailingText).toBe(" 修复单测");

    const goalText = parseCommandChip("/goal 修复单测", all, BASE_CTX);
    expect(goalText?.tokens).toEqual(["goal"]);
    expect(goalText?.trailingText).toBe(" 修复单测");

    // 键入中的参数 token 暂不吞入，避免逐字输入/退格时跳变。
    const goalTyping = parseCommandChip("/goal pause", all, BASE_CTX, 11);
    expect(goalTyping?.tokens).toEqual(["goal"]);
    expect(goalTyping?.trailingText).toBe(" pause");

    // 多级子命令、动态参数与路径参数全部收拢进胶囊。
    expect(parseCommandChip("/compact-skills cleanup all", all, BASE_CTX)?.tokens).toEqual([
      "compact-skills",
      "cleanup",
      "all",
    ]);
    expect(parseCommandChip("/mcp reconnect github", all, BASE_CTX)?.tokens).toEqual([
      "mcp",
      "reconnect",
      "github",
    ]);
    expect(parseCommandChip("/export ./notes/session.md", all, BASE_CTX)?.tokens).toEqual([
      "export",
      "./notes/session.md",
    ]);
    // 纯自然语言或无参命令不进入可编辑态。
    expect(parseCommandChip("/ask 这个函数做什么", all, BASE_CTX)).toMatchObject({
      tokens: ["ask"],
      trailingText: " 这个函数做什么",
      editable: false,
    });
    expect(parseCommandChip("/new", all, BASE_CTX)).toMatchObject({
      tokens: ["new"],
      editable: false,
    });

    // 插件命令 `/loop 3 echo pong`：`3` 进胶囊，` echo pong` 留作正文。
    const loopParsed = parseCommandChip("/loop 3 echo pong", all, BASE_CTX);
    expect(loopParsed?.tokens).toEqual(["loop", "3"]);
    expect(loopParsed?.trailingText).toBe(" echo pong");
    expect(loopParsed?.editable).toBe(true);
    expect(
      loopParsed && applyCommandChipEdit(loopParsed, "/loop 3 echo pong", ["5"], BASE_CTX),
    ).toEqual({
      text: "/loop 5 echo pong",
      caret: 17,
      expectsText: true,
    });

    // 混合命令切分支：edit ↔ 直接目标保留正文；切到无正文叶子动作时清理原正文。
    expect(
      goalEdit && applyCommandChipEdit(goalEdit, "/goal edit 修复单测", [""], BASE_CTX),
    ).toMatchObject({ text: "/goal 修复单测" });
    expect(
      goalEdit && applyCommandChipEdit(goalEdit, "/goal edit 修复单测", ["pause"], BASE_CTX),
    ).toMatchObject({ text: "/goal pause" });
    expect(goalPause && applyCommandChipEdit(goalPause, "/goal pause", ["edit"], BASE_CTX)).toEqual(
      { text: "/goal edit ", caret: 11, expectsText: true },
    );
  });

  it("按统一冲突标签禁用一级命令与二级子分支，并保留退出 Plan 的逃生路径", () => {
    const planCmd: SlashCommand = {
      name: "plan",
      description: "切换 Plan 模式",
      group: "mode",
      needsSession: false,
      availableDuringTask: false,
      conflicts: ["swarm_member", "swarm_active", "goal_active"],
    };
    const goalCmd: SlashCommand = {
      name: "goal",
      description: "管理 session 目标",
      group: "session",
      needsSession: true,
      availableDuringTask: true,
      conflicts: ["swarm_member"],
      params: [
        {
          name: "objective",
          kind: "choice",
          required: false,
          acceptsText: true,
          description: "输入目标或选择子命令",
          defaultBehavior: "查看当前目标",
          textConflicts: ["swarm_member", "swarm_active", "plan_active"],
          choices: [
            {
              value: "resume",
              description: "恢复目标",
              conflicts: ["swarm_member", "swarm_active", "plan_active"],
            },
            {
              value: "pause",
              description: "暂停目标",
              conflicts: ["swarm_member", "swarm_active"],
            },
            {
              value: "clear",
              description: "清除目标",
              conflicts: ["swarm_member", "swarm_active"],
            },
          ],
        },
      ],
    };
    const swarmCmd: SlashCommand = {
      name: "swarm",
      description: "管理蜂群",
      group: "agents",
      needsSession: false,
      availableDuringTask: true,
      params: [
        {
          name: "task",
          kind: "choice",
          required: false,
          acceptsText: true,
          description: "输入任务或选择子命令",
          defaultBehavior: "打开蜂群看板",
          textConflicts: ["swarm_member", "plan_active", "goal_active", "fusion_pending"],
          textAvailableDuringTask: false,
          choices: [{ value: "off", description: "退出蜂群" }],
        },
      ],
    };

    // 活跃 Goal 禁用进入 Plan；但若历史状态同时处于 planActive，仍允许点击 /plan 退出。
    expect(commandDisabledReason(planCmd, { ...BASE_CTX, goalActive: true })).toBeTruthy();
    expect(
      commandDisabledReason(planCmd, { ...BASE_CTX, goalActive: true, planActive: true }),
    ).toBeNull();
    // 活跃蜂群下即使 planActive 也禁用 /plan。
    expect(
      commandDisabledReason(planCmd, { ...BASE_CTX, swarmActive: true, planActive: true }),
    ).toBeTruthy();
    // 蜂群成员锁定所有带 swarm_member 冲突的命令。
    expect(commandDisabledReason(goalCmd, { ...BASE_CTX, swarmMember: true })).toBeTruthy();

    // Plan 模式下，/goal 的自由文本新建与 resume 禁用，查看/暂停/清除仍可用。
    const goalSubInPlan = buildSubmenuItems(goalCmd, { ...BASE_CTX, planActive: true });
    const byKey = Object.fromEntries(goalSubInPlan.flat.map((a) => [a.key, a.disabledReason]));
    expect(byKey.__default__).toBeFalsy();
    expect(byKey.__text__).toBeTruthy();
    expect(byKey["choice:resume"]).toBeTruthy();
    expect(byKey["choice:pause"]).toBeFalsy();
    expect(byKey["choice:clear"]).toBeFalsy();

    // 活跃 Goal 或运行中任务时，/swarm 自由文本启动分支禁用，看板与 off 保持可用。
    const swarmInGoal = buildSubmenuItems(swarmCmd, { ...BASE_CTX, goalActive: true });
    const swarmGoalByKey = Object.fromEntries(
      swarmInGoal.flat.map((a) => [a.key, a.disabledReason]),
    );
    expect(swarmGoalByKey.__default__).toBeFalsy();
    expect(swarmGoalByKey.__text__).toBeTruthy();
    expect(swarmGoalByKey["choice:off"]).toBeFalsy();

    const swarmRunning = buildSubmenuItems(swarmCmd, { ...BASE_CTX, promptRunning: true });
    expect(swarmRunning.flat.find((a) => a.key === "__text__")?.disabledReason).toBeTruthy();
  });

  it("正向前提与分支派生禁用、非法胶囊标注及多段多余尾参拦截口径一致", () => {
    const swarmCmd: SlashCommand = {
      name: "swarm",
      description: "管理蜂群",
      group: "agents",
      needsSession: false,
      availableDuringTask: true,
      params: [
        {
          name: "task",
          kind: "choice",
          required: false,
          acceptsText: true,
          description: "输入任务或选择子命令",
          defaultBehavior: "打开蜂群看板",
          defaultRequires: ["swarm_present"],
          textConflicts: ["swarm_member", "plan_active", "goal_active", "fusion_pending"],
          textAvailableDuringTask: false,
          choices: [{ value: "off", description: "退出蜂群", requires: ["swarm_active"] }],
        },
      ],
    };
    const goalCmd: SlashCommand = {
      name: "goal",
      description: "管理目标",
      group: "session",
      needsSession: true,
      availableDuringTask: true,
      conflicts: ["swarm_member"],
      params: [
        {
          name: "objective",
          kind: "choice",
          required: false,
          acceptsText: true,
          description: "输入新目标或选择子命令",
          defaultBehavior: "查看当前目标",
          defaultRequires: ["goal_exists"],
          textConflicts: ["swarm_member", "swarm_active", "plan_active", "goal_unfinished"],
          choices: [
            { value: "pause", description: "暂停目标", requires: ["goal_active"] },
            { value: "resume", description: "恢复目标", requires: ["goal_resumable"] },
          ],
        },
      ],
    };
    const grillCmd: SlashCommand = {
      name: "grill",
      description: "深度追问",
      group: "mode",
      needsSession: false,
      availableDuringTask: true,
      params: [
        {
          name: "level",
          kind: "choice",
          required: false,
          acceptsText: true,
          description: "追问强度或问题",
          choices: [
            { value: "off", description: "关闭追问", requires: ["grill_active"] },
            { value: "deep", description: "深度追问" },
          ],
        },
      ],
    };
    const cmds = [swarmCmd, goalCmd, grillCmd];

    // 1. 新草稿 + Plan 模式：/swarm 所有分支均不可用（默认缺 swarm_present、off 缺 swarm_active、自由文本撞 plan_active），
    //    顶层派生禁用且优先展示 Plan 冲突原因；草稿内的 `/swarm off` 胶囊标为无效。
    const draftPlanCtx: CommandContext = { ...BASE_CTX, isDraft: true, planActive: true };
    const planReason = commandDisabledReason(swarmCmd, draftPlanCtx);
    expect(planReason).toContain("Plan");
    const invalidOffChip = parseCommandChip("/swarm off", cmds, draftPlanCtx);
    expect(invalidOffChip?.invalidReason).toBeTruthy();

    // 2. 新草稿 + 普通模式：/swarm 顶层可用（<task> 分支可用），但 __default__ 与 off 置灰并带前提原因；
    //    手写 `/swarm off` 的胶囊也标为无效（无活跃蜂群）。
    const draftNormalCtx: CommandContext = { ...BASE_CTX, isDraft: true, planActive: false };
    expect(commandDisabledReason(swarmCmd, draftNormalCtx)).toBeNull();
    const sub = buildSubmenuItems(swarmCmd, draftNormalCtx);
    expect(sub.flat.find((a) => a.key === "__default__")?.disabledReason).toBeTruthy();
    expect(sub.flat.find((a) => a.key === "choice:off")?.disabledReason).toBeTruthy();
    expect(sub.flat.find((a) => a.key === "__text__")?.disabledReason).toBeNull();
    expect(parseCommandChip("/swarm off", cmds, draftNormalCtx)?.invalidReason).toBeTruthy();

    // /grill 自由文本入口标为 <prompt> 且不重复挂 nextParam；行尾状态值使用可读文案。
    const grillSub = buildSubmenuItems(grillCmd, draftNormalCtx);
    const grillText = grillSub.flat.find((a) => a.key === "__text__");
    expect(grillText?.label).toBe("<prompt>");
    expect(grillText?.nextParam).toBeUndefined();
    const grillHint = resolveStage2("/grill ", 7, cmds, undefined, draftNormalCtx, true);
    expect(grillHint?.kind).toBe("hint");
    if (grillHint?.kind === "hint") {
      expect(grillHint.param?.name).toBe("prompt");
    }
    expect(commandTrailing(grillCmd, { ...BASE_CTX, planActive: true, grill: "deep" })).toEqual({
      kind: "submenu",
      currentValue: t("grill.level.deep"),
    });

    // 3. 叶子子命令带多余尾参统一拦截，不落入自由文本分支。
    const activeCtx: CommandContext = {
      ...BASE_CTX,
      swarmPresent: true,
      swarmActive: true,
      goalExists: true,
      goalActive: true,
      planActive: true,
      grill: "deep",
    };
    for (const bad of ["/swarm off hello", "/goal pause hello", "/grill off hello"]) {
      const inv = resolveCommandInvocation(bad, cmds, activeCtx);
      expect(inv?.invalidArgsMessage).toBeTruthy();
      expect(inv?.errorToast).toBeTruthy();
    }
  });

  it("已有正文时支持在任意空白边界或行首直接输入斜杠命令，自动前置并保留正文与方案 A 分流", () => {
    const planCmd: SlashCommand = {
      name: "plan",
      description: "切换 Plan 模式",
      group: "mode",
      needsSession: false,
      availableDuringTask: false,
      params: [
        {
          name: "prompt",
          kind: "text",
          required: false,
          description: "直接以 Plan 模式发送任务",
        },
      ],
    };
    const swarmCmd: SlashCommand = {
      name: "swarm",
      description: "管理蜂群",
      group: "session",
      needsSession: false,
      availableDuringTask: true,
      params: [
        {
          name: "task",
          kind: "choice",
          required: false,
          acceptsText: true,
          description: "启动蜂群或控制当前蜂群",
          defaultBehavior: "打开蜂群看板",
          defaultRequires: ["swarm_present"],
          choices: [{ value: "off", description: "退出蜂群", requires: ["swarm_active"] }],
        },
      ],
    };
    const modelCmd: SlashCommand = {
      name: "model",
      description: "切换模型",
      group: "mode",
      needsSession: false,
      availableDuringTask: false,
    };
    const all = [...COMMANDS, planCmd, swarmCmd, modelCmd];

    // 1. 正文末尾按空格直接敲 `/sw` 触发，不误伤路径 `/etc/hosts` 与内联比值 `A/B`。
    const tailText = "帮我重构 auth 模块 /sw";
    const tailTrigger = findSlashTrigger(tailText, tailText.length, all);
    expect(tailTrigger).toMatchObject({
      query: "sw",
      atStart: false,
      hasBody: true,
    });
    expect(findSlashTrigger("读取 /etc/hosts", 10, all)).toBeNull();
    expect(findSlashTrigger("对比 A/B 方案", 7, all)).toBeNull();
    // 已有开头命令后正文内不再二次触发嵌套命令。
    expect(findSlashTrigger("/plan 重构 /sw", "/plan 重构 /sw".length, all)).toBeNull();

    // 2. 选中 `/swarm` 后自动剥离文末 `/sw` 并将 `/swarm ` 前置到开头，光标留在正文末尾。
    if (!tailTrigger) throw new Error("expected trigger");
    const hoisted = applySlashCommandPrefix(tailText, tailTrigger, "/swarm ", {
      keepCaretInBody: true,
    });
    expect(hoisted).toEqual({
      text: "/swarm 帮我重构 auth 模块",
      caret: "/swarm 帮我重构 auth 模块".length,
    });

    // 3. 在行首紧贴已有正文输入 `/pl`（不打空格）也精准触发且不吞正文。
    const headText = "/pl帮我设计架构";
    const headTrigger = findSlashTrigger(headText, 3, all);
    expect(headTrigger).toMatchObject({
      start: 0,
      end: 3,
      query: "pl",
      atStart: true,
      hasBody: true,
    });
    if (!headTrigger) throw new Error("expected head trigger");
    expect(applySlashCommandPrefix(headText, headTrigger, "/plan ")).toEqual({
      text: "/plan 帮我设计架构",
      caret: "/plan ".length,
    });

    // 4. 输入框含正文分流：已有正文时 `/swarm`、`/plan`、`/goal`、`/model`、`/autonomy` 可用，`/new` 置灰；
    //    `/swarm` 的无正文子分支（默认/off）在二级菜单置灰。
    const bodyEntries = buildCommandEntries(
      "重构代码 /",
      all,
      undefined,
      BASE_CTX,
      "重构代码 /".length,
    );
    const byName = Object.fromEntries(bodyEntries.map((e) => [e.command.name, e.disabledReason]));
    expect(byName.swarm).toBeNull();
    expect(byName.plan).toBeNull();
    expect(byName.goal).toBeNull();
    expect(byName.model).toBeNull();
    expect(byName.autonomy).toBeNull();
    expect(byName.new).toBeTruthy();

    const swarmSubWithBody = buildSubmenuItems(swarmCmd, {
      ...BASE_CTX,
      swarmPresent: true,
      swarmActive: true,
      hasDraftBody: true,
    });
    expect(swarmSubWithBody.flat.find((a) => a.key === "__text__")?.disabledReason).toBeNull();
    expect(swarmSubWithBody.flat.find((a) => a.key === "choice:off")?.disabledReason).toBeTruthy();

    // 5. 阶段二按光标边界解析：`/goal |修复单测` 时仅启用可包裹正文的 `edit`，`pause`/`clear` 置灰。
    const stage2BeforeBody = resolveStage2(
      "/goal 修复单测",
      "/goal ".length,
      all,
      undefined,
      BASE_CTX,
    );
    expect(stage2BeforeBody?.kind).toBe("choices");
    if (stage2BeforeBody?.kind === "choices") {
      expect(stage2BeforeBody.replaceEnd).toBe("/goal ".length);
      expect(stage2BeforeBody.items.find((i) => i.value === "edit")?.disabledReason).toBeNull();
      expect(stage2BeforeBody.items.find((i) => i.value === "pause")?.disabledReason).toBeTruthy();
    }

    // 6. 从正文中间剥离只读命令 `/model` 时自动合并多余空格，保持原正文连贯。
    const midText = "重构 /mo 模块";
    const midTrigger = findSlashTrigger(midText, "重构 /mo".length, all);
    if (!midTrigger) throw new Error("expected mid trigger");
    expect(stripTriggerFromDraft(midText, midTrigger)).toEqual({
      body: "重构 模块",
      caret: "重构".length,
    });

    // 7. 一级命令与阶段二参数均支持子串、词首子序列、描述搜索与真实命中下标高亮。
    const anEntries = buildCommandEntries("/an", all, undefined, BASE_CTX);
    expect(anEntries[0].command.name).toBe("plan");
    expect(anEntries[0].titleMatches).toEqual([3, 4]);

    const zhBodyEntries = buildCommandEntries(
      "优化代码 /压缩",
      all,
      undefined,
      BASE_CTX,
      "优化代码 /压缩".length,
    );
    expect(zhBodyEntries.map((e) => e.command.name)).toEqual(["compact-skills"]);
    expect(zhBodyEntries[0].titleMatches).toBeUndefined();
    expect(zhBodyEntries[0].descriptionMatches).toEqual([0, 1]);

    const aliasCmd: SlashCommand = {
      name: "settings",
      aliases: ["config"],
      description: "打开设置面板",
      group: "ui",
      needsSession: false,
      availableDuringTask: true,
    };
    const aliasEntries = buildCommandEntries("/fig", [aliasCmd], undefined, BASE_CTX);
    expect(aliasEntries).toHaveLength(1);
    expect(aliasEntries[0].titleMatches).toBeUndefined();
    expect(aliasEntries[0].aliasMatches).toEqual({ config: [4, 5, 6] });

    const stage2Subseq = resolveStage2(
      "/autonomy da",
      "/autonomy da".length,
      all,
      undefined,
      BASE_CTX,
    );
    expect(stage2Subseq?.kind).toBe("choices");
    if (stage2Subseq?.kind === "choices") {
      // `dont_ask` 双词首命中 `[0, 5]` 优先于 `default` 的 `[0, 3]`。
      expect(stage2Subseq.items.map((item) => item.value)).toEqual(["dont_ask", "default"]);
      expect(stage2Subseq.items[0].matches).toEqual([0, 5]);
      expect(stage2Subseq.items[1].matches).toEqual([0, 3]);
    }

    const stage2Desc = resolveStage2(
      "/autonomy 无人",
      "/autonomy 无人".length,
      all,
      undefined,
      BASE_CTX,
    );
    expect(stage2Desc?.kind).toBe("choices");
    if (stage2Desc?.kind === "choices") {
      expect(stage2Desc.items.map((item) => item.value)).toEqual(["unattended"]);
      expect(stage2Desc.items[0].matches).toEqual([]);
      expect(stage2Desc.items[0].descriptionMatches).toEqual([0, 1]);
    }

    const stage2Boundary = resolveStage2(
      "/permission only",
      "/permission only".length,
      all,
      undefined,
      BASE_CTX,
    );
    expect(stage2Boundary?.kind).toBe("choices");
    if (stage2Boundary?.kind === "choices") {
      // 优先匹配命令名中的单词，补全使用命令拼写而不是协议枚举值。
      expect(stage2Boundary.items[0].value).toBe("workspace-only");
      expect(stage2Boundary.items[0].fillText).toBe("/permission workspace-only");
      expect(stage2Boundary.items[0].matches).toEqual([10, 11, 12, 13]);
      const descHit = stage2Boundary.items.find((item) => item.value === "workspace");
      if (descHit) {
        expect(descHit.matches).toEqual([]);
        expect(descHit.descriptionMatches?.length).toBe(4);
      }
    }
  });

  it("可选参数留空（含多余空格）与混合命令不自动高亮，且混合命令不误撞子命令描述", () => {
    const usageCmd: SlashCommand = {
      name: "usage",
      description: "查看用量或管理价格",
      group: "context",
      needsSession: true,
      availableDuringTask: true,
      params: [
        {
          name: "action",
          kind: "choice",
          required: false,
          description: "用量操作",
          defaultBehavior: "打开当前会话用量详情",
          choices: [
            { value: "pricing", description: "打开在线模型价格配置页" },
            { value: "refresh", description: "刷新在线价格源" },
          ],
        },
      ],
    };
    const swarmCmd: SlashCommand = {
      name: "swarm",
      description: "管理蜂群",
      group: "session",
      needsSession: false,
      availableDuringTask: true,
      params: [
        {
          name: "task",
          kind: "choice",
          required: false,
          acceptsText: true,
          description: "任务描述",
          defaultBehavior: "打开蜂群看板",
          defaultRequires: ["swarm_present"],
          choices: [
            {
              value: "off",
              description: "退出当前蜂群，保留历史与文件改动",
              requires: ["swarm_active"],
            },
          ],
        },
      ],
    };
    const testCommands = [...COMMANDS, usageCmd, swarmCmd];

    // 可选子命令留空（含多个分隔空格）：不自动高亮，默认可执行。
    for (const input of ["/usage ", "/usage  "]) {
      const stage = resolveStage2(input, input.length, testCommands, undefined, BASE_CTX);
      expect(stage?.kind).toBe("choices");
      if (stage?.kind === "choices") {
        expect(stage.autoHighlightFirst).toBe(false);
        expect(stage.defaultDisabledReason).toBeNull();
      }
    }

    // 非混合可选参数输入前缀后恢复自动高亮，方便回车补全。
    const usagePrefix = resolveStage2("/usage p", 8, testCommands, undefined, BASE_CTX);
    expect(usagePrefix?.kind).toBe("choices");
    if (usagePrefix?.kind === "choices") {
      expect(usagePrefix.autoHighlightFirst).toBe(true);
    }

    // 二级可选参数留空同样不自动高亮（避免 `/mcp reconnect ` 误选首个 server）。
    const mcpServers = resolveStage2("/mcp reconnect ", 15, testCommands, undefined, BASE_CTX);
    expect(mcpServers?.kind).toBe("choices");
    if (mcpServers?.kind === "choices") {
      expect(mcpServers.autoHighlightFirst).toBe(false);
      expect(mcpServers.defaultDisabledReason).toBeNull();
    }

    // 混合命令输入中文短任务（命中 `off` 描述里的「改动」）不误弹阻断菜单；
    // 输入子命令前缀 `/swarm of` 时也不自动高亮，Enter 仍按自由文本发送。
    const swarmCtx: CommandContext = { ...BASE_CTX, swarmPresent: true, swarmActive: true };
    const swarmText = resolveStage2("/swarm 改动", 9, testCommands, undefined, swarmCtx);
    expect(swarmText?.kind).toBe("hint");
    const swarmPrefix = resolveStage2("/swarm of", 9, testCommands, undefined, swarmCtx);
    expect(swarmPrefix?.kind).toBe("choices");
    if (swarmPrefix?.kind === "choices") {
      expect(swarmPrefix.autoHighlightFirst).toBe(false);
    }
    const goalPrefix = resolveStage2("/goal p", 7, testCommands, undefined, BASE_CTX);
    expect(goalPrefix?.kind).toBe("choices");
    if (goalPrefix?.kind === "choices") {
      expect(goalPrefix.autoHighlightFirst).toBe(false);
    }
  });

  it("model 动态参数收拢为可编辑胶囊、交由独立模型选择器浮层且拒绝多余尾参", () => {
    const compactCmd: SlashCommand = {
      name: "compact",
      usage: "[model]",
      description: "压缩当前上下文",
      group: "context",
      needsSession: true,
      availableDuringTask: false,
      params: [
        {
          name: "model",
          kind: "dynamic",
          required: false,
          description: "仅用于本次压缩的模型与思考等级",
          placeholder: "provider/model[:level]",
          defaultBehavior: "使用当前会话模型压缩",
          dynamic: "model",
        },
      ],
    };

    // 不在窄二级菜单平铺模型列表，也不走阶段二平铺候选（由 composer-bar 的只读模型选择器处理）。
    expect(buildSubmenuItems(compactCmd, BASE_CTX).flat).toEqual([]);
    expect(resolveStage2("/compact ", 9, [compactCmd], undefined, BASE_CTX)).toBeNull();

    // 单个模型选择器收拢进可点击编辑的命令胶囊。
    const chip = parseCommandChip("/compact compactor/fast:medium", [compactCmd], BASE_CTX);
    expect(chip?.tokens).toEqual(["compact", "compactor/fast:medium"]);
    expect(chip?.editable).toBe(true);
    expect(chip?.invalidReason).toBeNull();

    // 旧式多词自定义压缩指令会报用法错误。
    const invalid = resolveCommandInvocation(
      "/compact keep auth decisions",
      [compactCmd],
      BASE_CTX,
    );
    expect(invalid?.invalidArgsMessage).toContain("/compact [model]");
  });
});
