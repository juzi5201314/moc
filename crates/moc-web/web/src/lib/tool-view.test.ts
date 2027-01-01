import { beforeEach, describe, expect, it } from "vitest";
import { useI18n } from "@/lib/i18n";
import {
  commandExit,
  findFiles,
  grepCountText,
  groupActivity,
  noticeTone,
  parseAskAnswers,
  parseBashOutcome,
  parseGrep,
  parseSidekickResult,
  parseTodo,
  preferBuiltinHint,
  preferBuiltinRedirect,
  previewDiff,
  toggledLevel,
  toolDisplayName,
  toolExpandable,
  toolFailed,
  toolFailureText,
  toolGroupSummary,
  toolGroupWarnings,
  toolHeadline,
  toolNotices,
  toolWarnings,
} from "@/lib/tool-view";
import type { Block, ToolBlock } from "@/lib/transcript-model";
import type { JobInfo, JobOrigin, ToolDiff } from "@/protocol/types";

beforeEach(() => {
  useI18n.setState({ locale: "en" });
});

function tool(name: string, extra: Partial<ToolBlock> = {}): ToolBlock {
  return {
    kind: "tool",
    id: `tool-${name}-${extra.toolCallId ?? "1"}`,
    toolCallId: "1",
    name,
    arguments: "{}",
    status: "completed",
    isError: false,
    images: [],
    children: [],
    awaitingPermission: false,
    ...extra,
  };
}

it("省略与扫描警告保留，带行号源码和匹配正文不会被误识别", () => {
  const notices = [
    "[Line 12 is 9 KB and exceeds the limit; content omitted; use bash to inspect it]",
    "[2 files, 3 matches shown; output capped at 1024 bytes. Continue with skip=2]",
    "[More matching files; continue with skip=6]",
    '[Match budget reached in src/a.ts; continue with {"path":"src/a.ts","offset":253,"skip":0}, keeping the same pattern and options]',
    "[namespace scan stopped after 200 files]",
    "[1 files exceeded the 1024-byte limit and were not searched]",
    "[3 more unreadable files skipped]",
    "[Scan incomplete (time limit)]",
    "  [… 10 more; read the subdirectory to continue]",
    "[… 2048 bytes omitted; full output: artifact://large; read, grep, and bash accept this URI]",
    "[Output truncated; edit anchors from reads/greps in this execute call were revoked. Re-read files directly before editing.]",
  ];
  expect(
    toolNotices(
      ["12│[limit 10 reached]", "a.rs:1:[Scan incomplete]", "ordinary body", ...notices].join("\n"),
    ),
  ).toEqual(notices);
  expect(noticeTone("[Showing lines 1-300 of 869. Use offset=301 to continue.]")).toBe("info");
  expect(noticeTone("[… 10 more; use offset=201 to continue]")).toBe("info");
  expect(
    noticeTone('[Continue with read {"path":"a.ts","offset":1,"limit":1,"byte_offset":512}]'),
  ).toBe("info");
  expect(
    noticeTone(
      "[Showing lines 1-120 of 869; byte budget truncated the 300-line page. Use offset=121 to continue.]",
    ),
  ).toBe("warn");
  expect(noticeTone(notices[3])).toBe("warn");
  expect(noticeTone(notices[10])).toBe("warn");
});

describe("grep", () => {
  it("单行与分组两种形态（含 [path#TAG] 锚点）都只把 `:` 行计为匹配，上下文与提示行不计", () => {
    const result = [
      "src/a.rs:1:alpha",
      "src/a.rs-2-2026-10-19 12:34:56",
      "src/b.rs",
      "  3:beta",
      "  4-ctx 12:34:56",
      "  9:gamma",
      "src/c.rs-7-only context",
      "[crates/store/layout.ts#1B7E]",
      "  10:localStorage.getItem(k)",
      "  11-context 12:34:56",
      "  20:localStorage.setItem(k, v)",
      '[app/[id]/page.tsx#C74B]:5:const s = "[fake#FFFF]:9:y";',
      "[crates/store/ctx.ts#018E]-8-only context",
      "[5 files, 6 matches shown; limit reached. Continue with skip=5]",
      '[Match budget reached in crates/store/layout.ts; continue with {"path":"crates/store/layout.ts","offset":21,"skip":0}, keeping the same pattern and options]',
    ].join("\n");
    expect(grepCountText(result)).toBe("6 matches · 4 files");
    const parsed = parseGrep(result);
    expect(parsed.groups.map((group) => [group.path, group.rows.length])).toEqual([
      ["src/a.rs", 2],
      ["src/b.rs", 3],
      ["src/c.rs", 1],
      ["crates/store/layout.ts", 3],
      ["app/[id]/page.tsx", 1],
      ["crates/store/ctx.ts", 1],
    ]);
    expect(parsed.notes).toHaveLength(2);
  });

  it("没有结果时单复数正确", () => {
    expect(grepCountText("No matches found")).toBe("0 matches · 0 files");
    expect(grepCountText("No more matching files")).toBe("0 matches · 0 files");
    expect(grepCountText("x.ts:1:hit")).toBe("1 match · 1 file");
  });
});

it("find 跳过空结果提示与扫描提示", () => {
  const { paths, notes } = findFiles("a.rs\nsrc/b.rs\n\n[limit 2 reached]\n");
  expect(paths).toEqual(["a.rs", "src/b.rs"]);
  expect(notes).toEqual(["[limit 2 reached]"]);
  expect(findFiles("No files found matching pattern").paths).toEqual([]);
});

describe("read", () => {
  it("标题的行号范围以真实交付的分页为准（含字节预算截断），否则按 offset/limit", () => {
    const paged = tool("read", {
      arguments: '{"path":"a.ts","offset":5,"limit":100}',
      result: "[a.ts#0000]\n5│x\n[Showing lines 5-60 of 60. Use offset=61 to continue.]",
    });
    expect(toolHeadline(paged).target).toBe("a.ts:5-60");
    expect(toolHeadline(paged).stat).toBe("of 60");
    const byteCapped = tool("read", {
      arguments: '{"path":"a.ts","offset":1,"limit":300}',
      result:
        "[a.ts#0000]\n1│x\n[Showing lines 1-120 of 869; byte budget truncated the 300-line page. Use offset=121 to continue.]",
    });
    expect(toolHeadline(byteCapped).target).toBe("a.ts:1-120");
    expect(toolHeadline(byteCapped).stat).toBe("of 869");
    const dirMore = tool("read", {
      arguments: '{"path":"src"}',
      result: "a.ts\n[… 10 more; use offset=201 to continue]",
    });
    expect(toolHeadline(dirMore).stat).toBe("+10 more");
    expect(
      toolHeadline(tool("read", { arguments: '{"path":"a.ts","offset":5,"limit":10}' })).target,
    ).toBe("a.ts:5-14");
    expect(toolHeadline(tool("read", { arguments: '{"path":"a.ts"}' })).target).toBe("a.ts");
  });
});

it("bash 前后台同口径：普通非零退出与信号终止仅作警告，超时与基础设施错误才判失败", () => {
  expect(commandExit("ok\n")).toBeNull();
  expect(commandExit("boom\n(exit 2)")).toBe("exit 2");
  expect(commandExit("...\n(killed after 30s timeout)")).toBe("timeout");
  expect(commandExit("...\n(killed after output limit)")).toBe("killed");
  expect(commandExit("...\n(killed)")).toBe("stopped");
  // 正文里出现的 "(exit 1)" 不在末尾就不算
  expect(commandExit("echo '(exit 1)'\ndone")).toBeNull();

  // 槽满提示先剥离再判断退出尾部
  const slotsNote =
    "\n\n[jobs: still running after 30s but all 4 background slots in this session were busy, so it stayed in the foreground; kill or wait for jobs you no longer need]";
  const nonZero = tool("bash", {
    arguments: '{"command":"rg foo"}',
    status: "error",
    isError: true,
    result: `no matches\n(exit 1)${slotsNote}`,
  });
  expect(toolFailed(nonZero)).toBe(false);
  expect(toolExpandable(nonZero)).toBe(true);
  expect(toolHeadline(nonZero)).toMatchObject({
    stat: "exit 1",
    statWarn: true,
    statError: false,
  });

  // 信号终止兼容新版规范名、旧版纯数字与系统描述
  expect(parseBashOutcome("out\n(terminated by signal SIGTERM)")).toEqual({
    kind: "signal",
    signal: "SIGTERM",
    label: "SIGTERM",
  });
  expect(commandExit("out\n(terminated by signal 15)")).toBe("SIGTERM");
  expect(commandExit("out\n(terminated by signal 42)")).toBe("SIG42");
  expect(commandExit("out\n(terminated by signal: Killed)")).toBe("SIGKILL");
  expect(commandExit("out\n(terminated by signal: Custom signal)")).toBe("Custom signal");
  const signaled = tool("bash", {
    arguments: '{"command":"sleep 10"}',
    status: "error",
    isError: true,
    result: "out\n(terminated by signal SIGTERM)",
  });
  expect(toolFailed(signaled)).toBe(false);
  expect(toolHeadline(signaled)).toMatchObject({
    stat: "SIGTERM",
    statWarn: true,
    statError: false,
  });

  // 取消与纯 (killed) 视为已停止而非失败
  const cancelled = tool("bash", {
    arguments: '{"command":"sleep 10"}',
    status: "cancelled",
    isError: true,
    result: "\n[Command cancelled]",
  });
  expect(toolFailed(cancelled)).toBe(false);
  const killed = tool("bash", {
    arguments: '{"command":"sleep 10"}',
    status: "error",
    isError: true,
    result: "out\n(killed)",
  });
  expect(toolFailed(killed)).toBe(false);
  expect(toolHeadline(killed)).toMatchObject({
    stat: "stopped",
    statWarn: false,
    statError: false,
  });

  // 基础设施/策略错误、超时与输出超限明确判失败
  for (const result of [
    "...\n(killed after 30s timeout)",
    "...\n(killed after output limit)",
    "denied\n(exit 1)\n\n[sandbox: file access denied under workspace mode]",
    "oom\n(terminated by signal SIGKILL)\n\n[limits: this termination may be related to the configured memory cap]",
    "[E_BAD_PAYLOAD] command must not be empty",
  ]) {
    const failed = tool("bash", {
      arguments: '{"command":"cmd"}',
      status: "error",
      isError: true,
      result,
    });
    expect(toolFailed(failed), result).toBe(true);
    expect(toolHeadline(failed).statError, result).toBe(true);
  }

  // 实时带前台 job 快照且命中 [sandbox:] 时与刷新回放保持一致
  const liveSandbox = tool("bash", {
    arguments: '{"command":"cat /etc/shadow"}',
    status: "completed",
    isError: false,
    result: "denied\n(exit 1)\n\n[sandbox: file access denied under workspace mode]",
    job: {
      job_id: "job_1",
      tool_call_id: "1",
      command: "cat /etc/shadow",
      status: "exited",
      exit_code: 1,
      lifecycle: "monitored",
      origin: "foreground",
      stalled: false,
      output_elided: false,
      started_at_ms: 1,
      duration_ms: 10,
      log_uri: "artifact://jobs/job_1.log",
    },
  });
  expect(toolFailed(liveSandbox)).toBe(true);

  // exit 0 成功命令即使 stdout 含诊断或退出字样，也不得误判失败或附加警告/错误尾注
  for (const result of [
    "[E_BAD_PAYLOAD] printed by echo",
    "echo output\n(exit 1)",
    "echo output\n(killed after 30s timeout)",
    "echo output\n\n[sandbox: demo]",
    "echo output\n\n[limits: demo]",
  ]) {
    const ok = tool("bash", {
      arguments: '{"command":"echo test"}',
      status: "completed",
      isError: false,
      result,
    });
    expect(toolFailed(ok), result).toBe(false);
    expect(toolHeadline(ok), result).toEqual({
      target: "echo test",
      stat: undefined,
      statError: false,
      statWarn: false,
    });
  }
  const liveExitZero = tool("bash", {
    arguments: '{"command":"echo sandbox"}',
    status: "completed",
    isError: false,
    result: "printed\n\n[sandbox: test]",
    job: {
      job_id: "job_ok",
      tool_call_id: "1",
      command: "echo sandbox",
      status: "exited",
      exit_code: 0,
      lifecycle: "monitored",
      origin: "foreground",
      stalled: false,
      output_elided: false,
      started_at_ms: 1,
      duration_ms: 5,
      log_uri: "artifact://jobs/job_ok.log",
    },
  });
  expect(toolFailed(liveExitZero)).toBe(false);
  expect(toolHeadline(liveExitZero)).toEqual({
    target: "echo sandbox",
    stat: undefined,
    statError: false,
    statWarn: false,
  });
});

it("失败原文只在调用自身返回错误时进入失败徽标：后台启动回执与无结果不算", () => {
  const failedRead = tool("read", {
    status: "error",
    isError: true,
    result: "[E_READ_NOT_FOUND] file not found: a.rs",
  });
  expect(toolFailureText(failedRead)).toBe("[E_READ_NOT_FOUND] file not found: a.rs");
  expect(toolFailureText({ ...failedRead, isError: false, status: "completed" })).toBeUndefined();

  // 只读转发执行后内置工具出错：末尾的模型提醒行不进入浮层
  expect(
    toolFailureText(
      tool("bash", {
        status: "error",
        isError: true,
        result:
          "[E_READ_NOT_FOUND] file not found: a.rs\n[Forwarded to read; call read directly next time]",
      }),
    ),
  ).toBe("[E_READ_NOT_FOUND] file not found: a.rs");

  // 超时的前台任务：结果就是这次调用自身的输出
  const timedOut = (origin: JobOrigin): JobInfo => ({
    job_id: "job_1",
    tool_call_id: "1",
    command: "pnpm dev",
    status: "timed_out",
    lifecycle: "persistent",
    origin,
    stalled: false,
    output_elided: false,
    started_at_ms: 1,
    log_uri: "artifact://jobs/job_1.log",
  });
  const receipt = "Background Persistent job job_1 started; completion is reported automatically";
  const background = tool("bash", { job: timedOut("explicit"), result: receipt });
  expect(toolFailed(background)).toBe(true);
  expect(toolFailureText(background)).toBeUndefined();
  expect(toolFailureText(tool("bash", { job: timedOut("explicit") }))).toBeUndefined();
  expect(
    toolFailureText(
      tool("bash", {
        job: timedOut("foreground"),
        result: "partial\n(killed after 30s timeout)",
      }),
    ),
  ).toBe("partial\n(killed after 30s timeout)");
});

it("todo 结果还原阶段、状态与原因", () => {
  const phases = parseTodo("Rust\n  [x] 协议\n  [/] 迁移\nWeb\n  [!] 截图 (等服务)\n  [ ] 文档\n");
  expect(phases.map((phase) => phase.phase)).toEqual(["Rust", "Web"]);
  expect(phases[0].items.map((item) => item.status)).toEqual(["completed", "in_progress"]);
  expect(phases[1].items[0]).toEqual({ status: "blocked", task: "截图", reason: "等服务" });
  expect(parseTodo("No todos.")).toEqual([]);
});

it("diff 预览跨 hunk 计行，超出部分折成计数", () => {
  const line = (n: number) => ({ kind: "insert" as const, new_no: n, text: `l${n}` });
  const diff: ToolDiff = {
    truncated: false,
    files: [
      {
        path: "/r/a.ts",
        hunks: [
          { old_start: 1, new_start: 1, lines: [1, 2, 3, 4].map(line) },
          { old_start: 20, new_start: 20, lines: [20, 21, 22].map(line) },
        ],
      },
      { path: "/r/b.ts", hunks: [{ old_start: 1, new_start: 1, lines: [1].map(line) }] },
    ],
  };
  const preview = previewDiff(diff, 6);
  expect(preview.hidden).toBe(2);
  expect(preview.diff.files).toHaveLength(1);
  expect(preview.diff.files[0].hunks.map((hunk) => hunk.lines.length)).toEqual([4, 2]);
});

it("手动切换在完整与当前档位的收起形态之间往返", () => {
  expect(toggledLevel("brief", "brief")).toBe("full");
  expect(toggledLevel("brief", "full")).toBe("brief");
  expect(toggledLevel("hidden", "full")).toBe("hidden");
  expect(toggledLevel("full", "full")).toBe("hidden");
  expect(toggledLevel("full", "hidden")).toBe("full");
});

describe("groupActivity", () => {
  it("同批次连续同名的只看标题工具合并，其他保持原样", () => {
    const blocks: Block[] = [
      tool("read", { toolCallId: "a", batchId: "e1" }),
      tool("read", { toolCallId: "b", batchId: "e1" }),
      tool("read", { toolCallId: "c", batchId: "e1" }),
      tool("edit", { toolCallId: "d", batchId: "e1" }),
      tool("edit", { toolCallId: "e", batchId: "e1" }),
      tool("read", { toolCallId: "f", batchId: "e2" }),
    ];
    const items = groupActivity(blocks);
    expect(
      items.map((item) => (item.kind === "group" ? `group:${item.tools.length}` : "one")),
    ).toEqual(["group:3", "one", "one", "one"]);
  });

  it("不同批次或中间隔了别的块不合并", () => {
    const items = groupActivity([
      tool("grep", { toolCallId: "a", batchId: "e1" }),
      { kind: "reasoning", id: "r", text: "想想" },
      tool("grep", { toolCallId: "b", batchId: "e1" }),
    ]);
    expect(items.every((item) => item.kind === "block")).toBe(true);
  });

  it("含警告或分页通知的同类只读工具仍可合并，且汇总保留各工具警告", () => {
    const blocks: Block[] = [
      tool("grep", {
        toolCallId: "g1",
        batchId: "e1",
        arguments:
          '{"path":"crates/moc-core/src/config/schema/tools.rs","pattern":"BrowserToolConfig","limit":2}',
        result:
          'tools.rs:21:pub browser: BrowserToolConfig,\n[Match budget reached in crates/moc-core/src/config/schema/tools.rs; continue with {"path":"crates/moc-core/src/config/schema/tools.rs","offset":356,"skip":0}, keeping the same pattern and options]',
      }),
      tool("grep", {
        toolCallId: "g2",
        batchId: "e1",
        arguments: '{"path":"src","pattern":"foo"}',
        result: "src/a.rs:1:foo\n[Scan incomplete (time limit)]",
      }),
    ];
    const items = groupActivity(blocks);
    expect(items).toHaveLength(1);
    expect(items[0].kind).toBe("group");
    if (items[0].kind === "group") {
      const grouped = toolGroupWarnings(items[0].tools);
      expect(grouped).toHaveLength(2);
      expect(grouped[0].label).toBe("BrowserToolConfig");
      expect(grouped[0].summary).toContain("limit (2)");
      expect(grouped[0].targets).toEqual(["tools.rs"]);
      expect(grouped[0].summary).not.toContain('"offset"');
      expect(grouped[1].label).toBe("foo");
      expect(grouped[1].summary).toContain("Scan incomplete");
    }
  });
});

describe("toolWarnings 人类可读摘要与聚合", () => {
  it("剥离模型原生 JSON 续页参数，并按原因聚合多文件截断、长行省略与跳过文件", () => {
    const grepWithLimit = tool("grep", {
      arguments:
        '{"path":"crates/moc-core/src/config/schema/tools.rs","pattern":"BrowserToolConfig","limit":2}',
      result:
        'tools.rs:21:x\n[Match budget reached in crates/moc-core/src/config/schema/tools.rs; continue with {"path":"crates/moc-core/src/config/schema/tools.rs","offset":356,"skip":0}, keeping the same pattern and options]',
    });
    expect(toolWarnings(grepWithLimit)).toEqual([
      { summary: "Match limit (2) reached; more matches omitted", targets: ["tools.rs"] },
    ]);

    const grepMultiBudget = tool("grep", {
      arguments: '{"path":"src/lib/i18n","pattern":"hit"}',
      result: [
        '[Match budget reached in src/lib/i18n/en.ts; continue with {"path":"src/lib/i18n/en.ts","offset":201,"skip":0}, keeping the same pattern and options]',
        '[Match budget reached in src/lib/i18n/zh.ts; continue with {"path":"src/lib/i18n/zh.ts","offset":201,"skip":0}, keeping the same pattern and options]',
        "[skipped src/a.bin: file exceeds the search limit]",
        "[skipped src/b.bin: file exceeds the search limit]",
        "[skipped src/secret.key: permission denied]",
      ].join("\n"),
    });
    expect(toolWarnings(grepMultiBudget)).toEqual([
      { summary: "Match budget reached; truncated at limit", targets: ["en.ts", "zh.ts"] },
      { summary: "Exceeded search size limit; skipped", targets: ["a.bin", "b.bin"] },
      { summary: "Unreadable; skipped", targets: ["secret.key"] },
    ]);

    const readPaging = tool("read", {
      arguments: '{"path":"a.ts"}',
      result: "[a.ts#0000]\n1│x\n[Showing lines 1-300 of 869. Use offset=301 to continue.]",
    });
    expect(toolWarnings(readPaging)).toEqual([]);

    const longLines = tool("read", {
      arguments: '{"path":"a.ts"}',
      result: [
        "[Line 10 is 9 KB; content omitted; read with offset=10, limit=1, byte_offset=0]",
        "[Line 11 is 12 KB; content omitted; read with offset=11, limit=1, byte_offset=0]",
        "[Line 12 is 8 KB; content omitted; read with offset=12, limit=1, byte_offset=0]",
        "[Line 13 is 7 KB; content omitted; read with offset=13, limit=1, byte_offset=0]",
        "[Long lines omitted; each notice shows a read-only preview]",
      ].join("\n"),
    });
    expect(toolWarnings(longLines)).toEqual([
      { summary: "4 long lines omitted (e.g. lines 10, 11, 12…); cannot edit directly" },
    ]);

    const revoked = tool("execute", {
      result:
        "[Output truncated; edit anchors from reads/greps in this execute call were revoked. Re-read files directly before editing.]",
    });
    expect(toolWarnings(revoked)).toEqual([
      { summary: "Output truncated; edit anchors from this call were revoked" },
    ]);
  });

  it("父调用已覆盖的相同原始通知不会重复出现在子调用警告中", () => {
    const shared = "[Scan incomplete (time limit)]";
    const unique = "[… 4096 bytes omitted; full output: artifact://build]";
    const child = tool("bash", { result: `${shared}\n${unique}` });
    expect(toolWarnings(child, new Set([shared]))).toEqual([
      { summary: "Output truncated (~4.0 KB omitted; full output archived)" },
    ]);
  });
});

describe("toolDisplayName 与 TUI 对齐摘要", () => {
  it("内置工具映射为 PascalCase / 专用名，MCP 与插件保留原名", () => {
    expect(toolDisplayName("bash")).toBe("Bash");
    expect(toolDisplayName("bash", { exclude_from_context: false })).toBe("! Bash");
    expect(toolDisplayName("bash", { exclude_from_context: true })).toBe(
      "!! Bash · excluded from context",
    );
    expect(toolDisplayName("read")).toBe("Read");
    expect(toolDisplayName("execute")).toBe("Execute");
    expect(toolDisplayName("web_fetch")).toBe("WebFetch");
    expect(toolDisplayName("message_agent")).toBe("IRC");
    expect(toolDisplayName("sidekick")).toBe("Sidekick");
    expect(toolDisplayName("mcp__fs__read_file")).toBe("mcp__fs__read_file");
    expect(toolDisplayName("custom_plugin_tool")).toBe("custom_plugin_tool");
  });

  it("todo 汇总 op 与完成/放弃计数，read 保留目录 glob，skill 提取描述", () => {
    const todo = tool("todo", {
      arguments: '{"op":"init","list":[{"phase":"P1","items":["a","b","c"]}]}',
      result: "P1\n  [x] a\n  [-] b\n  [ ] c\n",
    });
    expect(toolHeadline(todo)).toEqual({ target: "init 3 tasks", stat: "2/3" });

    const dirRead = tool("read", { arguments: '{"path":"src","glob":["*.ts","*.tsx"]}' });
    expect(toolHeadline(dirRead)).toEqual({ target: "src", scope: "*.ts *.tsx" });

    const skill = tool("skill", {
      arguments: '{"name":"rust"}',
      result: "Skill description: Rust conventions\nbody",
    });
    expect(toolHeadline(skill)).toEqual({ target: "rust", scope: "Rust conventions" });
  });

  it("识别 prefer_builtin 转发执行/写改拦截及子代理/ask 结构化结果", () => {
    const blocked = tool("bash", {
      status: "error",
      isError: true,
      result:
        '[E_PREFER_BUILTIN] Command was NOT executed.\n- edit {"path":"a.rs"} (instead of sed -i: ...)',
    });
    expect(preferBuiltinRedirect(blocked)).toBe(true);
    expect(preferBuiltinHint(blocked)).toEqual({
      mode: "blocked",
      rawTargets: ["edit"],
      targets: ["Edit"],
      items: [{ tool: "Edit", path: "a.rs" }],
      label: "Edit",
      tooltip: "Not run; prompted to use built-in Edit",
    });
    expect(
      preferBuiltinHint(
        tool("bash", {
          status: "error",
          isError: true,
          result:
            '[E_PREFER_BUILTIN] Use built-in tools:\n- read {"path":"a.rs"}\n- read {"path":"b.rs"}\n- grep {"pattern":"x"}\n- find {"glob":["*.rs"]}',
        }),
      ),
    ).toEqual({
      mode: "blocked",
      rawTargets: ["read", "grep", "find"],
      targets: ["Read", "Grep", "Find"],
      items: [
        { tool: "Read", path: "a.rs" },
        { tool: "Read", path: "b.rs" },
        { tool: "Grep" },
        { tool: "Find" },
      ],
      label: "Read, Grep +1",
      tooltip: "Not run; prompted to use built-in Read, Grep, Find",
    });
    expect(
      preferBuiltinHint(
        tool("bash", {
          status: "error",
          isError: true,
          result: "[E_PREFER_BUILTIN] Use built-in tools instead",
        }),
      ),
    ).toEqual({
      mode: "blocked",
      rawTargets: [],
      targets: [],
      items: [],
      label: "Built-in",
      tooltip: "Not run; prompted to use built-in tool",
    });

    const forwardedGrep = tool("bash", {
      arguments: '{"description":"Search MCP","command":"rg MCP src"}',
      result: "[src/a.ts#1234]:1:MCP here\n[Forwarded to grep; call grep directly next time]",
    });
    expect(preferBuiltinRedirect(forwardedGrep)).toBe(false);
    expect(preferBuiltinHint(forwardedGrep)).toEqual({
      mode: "executed",
      rawTargets: ["grep"],
      targets: ["Grep"],
      cleanResult: "[src/a.ts#1234]:1:MCP here",
      label: "Grep",
      tooltip: "Ran via built-in Grep",
    });
    expect(toolHeadline(forwardedGrep)).toEqual({
      target: "Search MCP",
      stat: "1 match · 1 file",
    });

    const forwardedFilesOnly = tool("bash", {
      arguments: '{"description":"List MCP files","command":"rg -l MCP src"}',
      result: "src/a.ts\nsrc/b.ts\n[Forwarded to grep; call grep directly next time]",
    });
    expect(toolHeadline(forwardedFilesOnly)).toEqual({
      target: "List MCP files",
      stat: "2 files",
    });

    expect(preferBuiltinHint(tool("bash", { result: "ok" }))).toBeNull();

    const msg = tool("message_agent", {
      arguments: '{"target":"all","message":"hi"}',
      result: JSON.stringify({
        receipts: [
          { agent_id: "a1", title: "Worker A", outcome: "injected" },
          { agent_id: "a2", title: "Worker B", outcome: "failed", error: "stopped" },
        ],
      }),
    });
    expect(toolHeadline(msg)).toEqual({
      target: "▶ all",
      stat: "broadcast · 1 delivered · 1 failed",
      statError: true,
    });

    const wait = tool("wait_agent", {
      arguments: '{"agent_ids":["a1","a2"]}',
      result: JSON.stringify({
        agents: [],
        messages_pending: true,
        settled: false,
        timed_out: true,
      }),
    });
    expect(toolHeadline(wait)).toEqual({
      target: "Waiting for 2 agents",
      stat: "new messages · timed out",
      statWarn: true,
    });

    const sidekick = parseSidekickResult(
      JSON.stringify({
        status: "completed",
        delivery: "sync",
        model: "gpt",
        result: {
          status: "ok",
          changes: [{ path: "a.rs" }],
          verification: [{ outcome: "passed" }, { outcome: "failed" }],
          open_issues: ["check edge"],
        },
        report: "done",
      }),
    );
    expect(sidekick?.structured).toEqual({
      status: "ok",
      changesCount: 1,
      passed: 1,
      failed: 1,
      notRun: 0,
      openIssues: ["check edge"],
    });

    const ask = tool("ask", {
      arguments: '{"questions":[{"id":"q1","header":"Mode","question":"Pick?"}]}',
      result: "User answers:\nq1: Fast",
    });
    expect(parseAskAnswers(ask)).toEqual([{ key: "Mode", answer: "Fast", unanswered: false }]);

    const askRich = tool("ask", {
      arguments:
        '{"questions":[{"id":"q1","header":"样式","question":"怎么改？"},{"id":"q2","header":"依赖","question":"同意吗？"}]}',
      result:
        'User answers:\nq1: 方案 A (第一行\n第二行 [Image #1])\nq2: 同意\n\nAttached context:\n[q1]\n<moc-attachment path="/tmp/a.txt" kind="file">\nsecret\n</moc-attachment>',
    });
    expect(parseAskAnswers(askRich)).toEqual([
      { key: "样式", answer: "方案 A (第一行\n第二行 [Image #1])", unanswered: false },
      { key: "依赖", answer: "同意", unanswered: false },
    ]);
  });
});

describe("toolGroupSummary", () => {
  it("read 合并组按路径去重并累计真实交付行数，未返回正文或目录不误报 0 lines", () => {
    const multiSameFile = [
      tool("read", {
        toolCallId: "r1",
        arguments: '{"path":"src/a.ts","offset":1,"limit":10}',
        result: "[src/a.ts#1111]\n1│a\n2│b\n[Showing lines 1-10 of 50. Use offset=11 to continue.]",
      }),
      tool("read", {
        toolCallId: "r2",
        arguments: '{"path":"src/a.ts","offset":20,"limit":12}',
        result: "[src/a.ts#1111]\n20│c\n[Showing lines 20-31 of 50. Use offset=32 to continue.]",
      }),
    ];
    expect(toolGroupSummary("read", multiSameFile)).toEqual({
      target: "1 file · 22 lines",
      targetTitle: "a.ts",
    });

    const plainWholeFiles = [
      tool("read", {
        toolCallId: "r3",
        arguments: '{"path":"src/a.ts"}',
        result: "[src/a.ts#1111]\n1│one\n2│two\n3│three",
      }),
      tool("read", {
        toolCallId: "r4",
        arguments: '{"path":"src/b.ts"}',
        result: "[src/b.ts#2222]\n1│alpha\n2│beta",
      }),
    ];
    expect(toolGroupSummary("read", plainWholeFiles)).toEqual({
      target: "2 files · 5 lines",
      targetTitle: "a.ts, b.ts",
    });

    const pendingOrDir = [
      tool("read", { toolCallId: "r5", arguments: '{"path":"src"}' }),
      tool("read", {
        toolCallId: "r6",
        arguments: '{"path":"tests"}',
        result: "[tests]\na.test.ts\nb.test.ts",
      }),
    ];
    expect(toolGroupSummary("read", pendingOrDir)).toEqual({
      target: "2 files",
      targetTitle: "src, tests",
    });
  });

  it("grep / find / skill / clm_context / stop_agent / 未知工具均输出精简外层摘要", () => {
    const multi = tool("grep", { arguments: '{"literals":["call(","obj{"],"path":"src"}' });
    expect(toolHeadline(multi)).toMatchObject({ target: "call( obj{", scope: "src" });
    const batch = tool("grep", { arguments: '{"pattern":"foo","paths":["src","tests","docs"]}' });
    expect(toolHeadline(batch)).toMatchObject({ target: "foo", scope: "src +2" });
    expect(
      toolGroupSummary("grep", [
        tool("grep", {
          toolCallId: "g1",
          arguments: '{"pattern":"foo","path":"src"}',
          result: "src/a.rs:1:foo\nsrc/a.rs:2:foo",
        }),
        tool("grep", {
          toolCallId: "g2",
          arguments: '{"pattern":"bar","path":"tests"}',
          result: "tests/b.rs:3:bar",
        }),
      ]),
    ).toEqual({
      target: "2 searches",
      targetTitle: "foo, bar",
      stat: "3 matches · 2 files",
    });

    expect(
      toolGroupSummary("find", [
        tool("find", {
          toolCallId: "f1",
          arguments: '{"glob":["*.rs"]}',
          result: "src/a.rs\nsrc/b.rs",
        }),
        tool("find", {
          toolCallId: "f2",
          arguments: '{"glob":["*.ts"]}',
          result: "web/c.ts",
        }),
      ]),
    ).toEqual({
      target: "2 searches",
      targetTitle: "*.rs, *.ts",
      stat: "3 files",
    });

    expect(
      toolGroupSummary("skill", [
        tool("skill", { toolCallId: "s1", arguments: '{"name":"shadcn"}' }),
        tool("skill", { toolCallId: "s2", arguments: '{"name":"vitest"}' }),
      ]),
    ).toEqual({
      target: "2 skills",
      targetTitle: "shadcn, vitest",
    });

    expect(
      toolGroupSummary("clm_context", [
        tool("clm_context", { toolCallId: "c1", arguments: '{"op":"get"}' }),
        tool("clm_context", { toolCallId: "c2", arguments: '{"op":"search"}' }),
      ]),
    ).toEqual({
      target: "2 calls",
      targetTitle: "get, search",
    });

    expect(
      toolGroupSummary("stop_agent", [
        tool("stop_agent", { toolCallId: "a1", arguments: '{"agent_id":"ag-1"}' }),
        tool("stop_agent", { toolCallId: "a2", arguments: '{"agent_id":"ag-2"}' }),
      ]),
    ).toEqual({
      target: "2 agents",
      targetTitle: "ag-1, ag-2",
    });

    expect(
      toolGroupSummary("mcp__fs__stat", [
        tool("mcp__fs__stat", { toolCallId: "m1", arguments: '{"path":"a.rs"}' }),
        tool("mcp__fs__stat", { toolCallId: "m2", arguments: '{"path":"b.rs"}' }),
        tool("mcp__fs__stat", { toolCallId: "m3", arguments: '{"path":"c.rs"}' }),
      ]),
    ).toEqual({
      target: "3 calls",
      targetTitle: "a.rs, b.rs, c.rs",
    });
  });
});
