import { describe, expect, it } from "vitest";
import { recordBlockChange } from "@/lib/block-changes";
import { parseYieldPayload } from "@/lib/tool-view";
import type { Block, ToolBlock } from "@/lib/transcript-model";
import {
  activitySnippet,
  createTurnGrouper,
  formatDuration,
  groupTurns,
  summarizeActivity,
} from "@/lib/turn";
import {
  pinnedSegment,
  turnDurationMs,
  turnTimeline,
  workDurationMs,
  workParts,
} from "@/lib/turn-timeline";

function tool(name: string, extra: Partial<ToolBlock> = {}): Block {
  return {
    kind: "tool",
    id: `tool-${name}`,
    toolCallId: `call-${name}`,
    name,
    arguments: '{"path":"src/index.css"}',
    status: "completed",
    isError: false,
    images: [],
    children: [],
    awaitingPermission: false,
    ...extra,
  };
}

const userBlock = (id: string, text = "改一下配色"): Extract<Block, { kind: "user" }> => ({
  kind: "user",
  id,
  text,
  images: [],
  atMs: 1,
});

describe("groupTurns", () => {
  it("用户 shell 独立成轮，增量输出、失败和回退不改写上一轮", () => {
    const group = createTurnGrouper();
    const previous: Block[] = [
      userBlock("u1"),
      { kind: "text", id: "answer", text: "上一轮答案" },
      { kind: "footer", id: "footer", atMs: 2 },
    ];
    const first = group(previous)[0];
    const shell: Block = { kind: "bash", id: "shell", command: "printf CHECK", atMs: 3 };
    let blocks = [...previous, shell];
    expect(group(blocks).map((turn) => turn.id)).toEqual(["u1", "shell"]);
    for (const output of ["", "CHECK", "failed"]) {
      blocks = [...previous, { ...shell, output, isError: output === "failed" }];
      expect(group(blocks)).toEqual(groupTurns(blocks));
      expect(group(blocks)[0]).toEqual(first);
      expect(group(blocks)[1].activity).toHaveLength(1);
    }
    blocks = [...blocks, { ...shell, id: "shell2" }, userBlock("u2")];
    expect(group(blocks).map((turn) => turn.id)).toEqual(["u1", "shell", "shell2", "u2"]);
    for (let end = blocks.length; end >= 0; end--) {
      expect(group(blocks.slice(0, end))).toEqual(groupTurns(blocks.slice(0, end)));
    }
  });

  it("增量分组在前插、历史修改和回退后保持原始轮次语义", () => {
    const group = createTurnGrouper();
    let blocks: Block[] = [
      userBlock("u1"),
      { kind: "text", id: "t1", text: "一" },
      userBlock("u2"),
    ];
    const first = group(blocks);
    blocks = [...blocks, { kind: "text", id: "t2", text: "二" }];
    expect(group(blocks)).toEqual(groupTurns(blocks));
    expect(group(blocks)[0]).toBe(first[0]);
    blocks = blocks.map((block) =>
      block.id === "t2" ? ({ ...block, text: "二三" } as Block) : block,
    );
    expect(group(blocks)).toEqual(groupTurns(blocks));
    expect(group(blocks)[0]).toBe(first[0]);
    const before = blocks;
    const ids = group.ids;
    let historyReads = 0;
    blocks = new Proxy(
      [...before.slice(0, -1), { kind: "text", id: "t2", text: "二三四" } as Block],
      {
        get(target, key, receiver) {
          if (key === "0" || key === "1") historyReads++;
          return Reflect.get(target, key, receiver);
        },
      },
    );
    recordBlockChange(before, blocks, 3);
    const grouped = group(blocks);
    expect(historyReads).toBe(0);
    expect(group.ids).toBe(ids);
    expect(grouped).toEqual(groupTurns(blocks));
    blocks = [userBlock("u0"), { kind: "text", id: "t0", text: "前文" }, ...blocks];
    expect(group(blocks)).toEqual(groupTurns(blocks));
    expect(group(blocks)[1]).toBe(grouped[0]);
    expect(group(blocks)[2]).toBe(grouped[1]);
    blocks = blocks.map((block) =>
      block.id === "t1" ? ({ ...block, text: "历史更新" } as Block) : block,
    );
    expect(group(blocks)).toEqual(groupTurns(blocks));
    for (let end = blocks.length; end >= 0; end--) {
      const prefix = blocks.slice(0, end);
      expect(group(prefix)).toEqual(groupTurns(prefix));
    }
  });

  it("跨页补齐续接轮时只重建变化前缀，保留其后的完整轮次与流式更新起点", () => {
    const group = createTurnGrouper();
    const tail: Block[] = [
      { kind: "text", id: "t1", text: "续接" },
      userBlock("u2"),
      { kind: "text", id: "t2", text: "两页都不变" },
      userBlock("u3"),
    ];
    const before = group(tail);
    const blocks = [userBlock("u0"), userBlock("u1"), ...tail];
    recordBlockChange(tail, blocks, 0);
    const after = group(blocks);
    expect(after).toEqual(groupTurns(blocks));
    expect(after[2]).toBe(before[1]);
    expect(after[3]).toBe(before[2]);
    const live: Block[] = [...blocks, { kind: "text", id: "t3", text: "新回复" }];
    expect(group(live)).toEqual(groupTurns(live));
    expect(group(live)[2]).toBe(before[1]);
    expect(group.changedIndex).toBe(3);
  });

  it("把一轮里的正文、活动与尾部统计分开", () => {
    const turns = groupTurns([
      userBlock("u1"),
      { kind: "reasoning", id: "r1", text: "先看主题包" },
      tool("read_file"),
      { kind: "text", id: "t1", text: "改完了" },
      { kind: "footer", id: "f1", atMs: 2, durationMs: 23_000 },
    ]);

    expect(turns).toHaveLength(1);
    expect(turns[0]?.user?.text).toBe("改一下配色");
    expect(turns[0]?.activity.map((block) => block.kind)).toEqual(["reasoning", "tool"]);
    expect(turns[0]?.texts).toHaveLength(1);
    expect(turns[0]?.footer?.durationMs).toBe(23_000);
  });

  it("按用户块切轮", () => {
    const turns = groupTurns([
      userBlock("u1"),
      { kind: "text", id: "t1", text: "第一轮" },
      userBlock("u2"),
      { kind: "text", id: "t2", text: "第二轮" },
    ]);

    expect(turns.map((turn) => turn.id)).toEqual(["u1", "u2"]);
    expect(turns[1]?.texts[0]?.text).toBe("第二轮");
  });

  it("开头没有用户块时也能成轮", () => {
    const turns = groupTurns([{ kind: "text", id: "t1", text: "续接" }]);
    expect(turns).toHaveLength(1);
    expect(turns[0]?.user).toBeUndefined();
    expect(turns[0]?.id).toBe("t1");
  });

  it("本地命令 Note 在空闲态独立成轮，进行中留在时间线原位并切分工作段，增量分组一致", () => {
    const group = createTurnGrouper();
    const note = (id: string, command = "/debuginfo"): Block => ({
      kind: "note",
      id,
      command,
      tone: "info",
      text: command,
      atMs: 10,
    });
    const stream: Block[] = [
      userBlock("u1"),
      tool("read", { id: "t1", atMs: 2 }),
      note("n-live"),
      tool("edit", { id: "t2", atMs: 11 }),
      { kind: "text", id: "txt1", text: "完成", startMs: 3, endMs: 4 },
      { kind: "footer", id: "f1", atMs: 5 },
      note("n-idle", "/session"),
      note("n-idle-2"),
    ];
    for (let end = 1; end <= stream.length; end++) {
      const slice = stream.slice(0, end);
      expect(group(slice)).toEqual(groupTurns(slice));
    }
    const turns = group(stream);
    expect(turns.map((turn) => turn.id)).toEqual(["u1", "n-idle", "n-idle-2"]);
    expect(turns[0]?.segments.map((segment) => segment.kind)).toEqual([
      "activity",
      "note",
      "activity",
      "text",
    ]);
    expect(pinnedSegment(turns[0]?.segments[1])).toBe(true);
    expect(workParts(turns[0]).map((part) => part.kind)).toEqual(["work", "note", "work", "text"]);
    expect(turns[1]?.note?.id).toBe("n-idle");
    expect(turns[2]?.note?.id).toBe("n-idle-2");
    // 清除中间独立 Note 后增量分组仍与全量一致。
    const dismissed = stream.filter((block) => block.id !== "n-idle");
    expect(group(dismissed)).toEqual(groupTurns(dismissed));
    expect(group(dismissed).map((turn) => turn.id)).toEqual(["u1", "n-idle-2"]);
  });

  it("多版计划和执行中便签按出现顺序分段，各段仅统计自己的工具", () => {
    const plan = (version: number): Block => ({
      kind: "plan",
      id: `v${version}`,
      planId: `p${version}`,
      version,
      title: "方案",
      path: `local://p${version}.md`,
      atMs: version * 1000,
    });
    const [turn] = groupTurns([
      userBlock("u"),
      { kind: "text", id: "intro", text: "准备方案" },
      tool("exit_plan", { id: "submit" }),
      plan(2),
      plan(3),
      tool("read", { atMs: 10_000 }),
      { kind: "note", id: "n", tone: "info", text: "检查", atMs: 12_000 },
      tool("edit", { atMs: 13_000 }),
      { kind: "text", id: "answer", text: "完成", startMs: 15_000 },
      { kind: "footer", id: "f", atMs: 16_000, finishReason: "Stop" },
    ]);
    const { rows } = turnTimeline(turn);
    expect(
      rows.map((row) =>
        row.kind === "work" || row.kind === "group" ? row.blocks.map((block) => block.id) : row.id,
      ),
    ).toEqual([["submit"], "v2", "v3", ["tool-read"], "n", ["tool-edit"], "answer"]);
  });
  it("仅成功交付的 yield 提升为常显片段，失败/进行中/预览留在活动流，截断 JSON 仍可提取报告", () => {
    const turns = groupTurns([
      userBlock("u1"),
      tool("read", { id: "r1", atMs: 2 }),
      tool("yield", {
        id: "y-err",
        status: "error",
        isError: true,
        arguments: JSON.stringify({ report: "失败草稿" }),
      }),
      tool("yield", {
        id: "y-run",
        status: "running",
        arguments: JSON.stringify({ report: "执行中" }),
      }),
      tool("yield", {
        id: "y-ok",
        status: "completed",
        isError: false,
        arguments: JSON.stringify({ report: "完整报告", result: { status: "done" } }),
      }),
    ]);

    expect(turns[0]?.segments.map((segment) => segment.kind)).toEqual(["activity", "yield"]);
    expect(pinnedSegment(turns[0]?.segments[1])).toBe(true);
    const activity = turns[0]?.segments[0];
    expect(activity?.kind === "activity" && activity.blocks.map((block) => block.id)).toEqual([
      "r1",
      "y-err",
      "y-run",
    ]);
    expect(workParts(turns[0]).map((part) => part.kind)).toEqual(["work", "yield"]);
    const run = workParts(turns[0])[0];
    expect(run?.kind === "work" && run.blocks.map((block) => block.id)).toEqual([
      "r1",
      "y-err",
      "y-run",
    ]);

    expect(parseYieldPayload('{"report":"首段\\n…[truncated]…\\n尾段')).toEqual({
      report: "首段\n…[truncated]…\n尾段",
    });
  });
});

it("交付工具后的取消占位不影响收尾，等待、普通工具和缺尾注的正文不算交付", () => {
  const text: Block = { kind: "text", id: "progress", text: "进展说明" };
  const stop: Block = { kind: "footer", id: "f", atMs: 2, finishReason: "Stop" };
  const delivery = (...tail: Block[]) => groupTurns([text, ...tail])[0].delivery;
  expect(delivery()).toBeUndefined();
  expect(delivery(tool("wait_agent"), stop)).toBeUndefined();
  expect(delivery(tool("wait_agent", { status: "cancelled" }), stop)).toBeUndefined();
  expect(delivery(tool("read"), stop)).toBeUndefined();
  expect(delivery(tool("exit_plan"), tool("read", { status: "cancelled" }), stop)).toBeTruthy();
  expect(delivery(tool("yield"), tool("read", { status: "cancelled" }), stop)?.kind).toBe("yield");
});

describe("交付与常显消息的时间线", () => {
  const reply: Block = { kind: "text", id: "答复", text: "完成", startMs: 6000 };
  const stop: Block = { kind: "footer", id: "结束", finishReason: "Stop", atMs: 7000 };
  const wake: Block = {
    kind: "agent-message",
    id: "唤醒",
    delivery: "woken",
    from: "父代理",
    body: "追加任务",
    atMs: 20_000,
  };
  const before = tool("read", { id: "检查", atMs: 1000 });
  const after = tool("edit", { id: "修改", atMs: 21_000 });
  const job = (id: string): Block => ({
    kind: "job-notice",
    id,
    atMs: 8000,
    job: {
      job_id: id,
      tool_call_id: id,
      command: "build",
      status: "timed_out",
      lifecycle: "monitored",
      origin: "explicit",
      output_elided: false,
      stalled: false,
      started_at_ms: 1000,
      log_uri: `artifact://jobs/${id}.log`,
    },
  });
  function layout(...blocks: Block[]) {
    const [turn] = groupTurns([userBlock("提问"), ...blocks]);
    const { rows } = turnTimeline(turn);
    // 外层交付和内层工作全部展开，必须逐一还原原始片段，不能丢失、重复或换序。
    const parts = rows.flatMap((row) => (row.kind === "group" ? row.inner : [row]));
    expect(parts.flatMap((part) => (part.kind === "work" ? part.segments : [part]))).toEqual(
      turn.segments,
    );
    return rows.map((row) =>
      row.kind === "work" || row.kind === "group" ? row.blocks.map((block) => block.id) : row.id,
    );
  }

  it("多次交付之间只折叠相邻过程，不能越过报告或把取消占位提前", () => {
    const first = tool("yield", { id: "报告甲", atMs: 6000 });
    const second = tool("yield", { id: "报告乙", atMs: 27_000 });
    expect(
      layout(before, first, stop, wake, after, second, { ...stop, id: "再结束", atMs: 28_000 }),
    ).toEqual([["检查"], "报告甲", ["唤醒", "修改"], "报告乙"]);
    expect(layout(before, first, tool("read", { id: "取消", status: "cancelled" }), stop)).toEqual([
      ["检查"],
      "报告甲",
      ["取消"],
    ]);
  });

  it("后台异常只合并相邻通知，收尾后到达的异常留在原答复下方", () => {
    const blocks = [before, job("甲"), job("乙"), reply, stop, job("丙")];
    const [turn] = groupTurns(blocks);
    expect(
      turn.segments
        .filter((item) => item.kind === "job-notice")
        .map((item) => item.blocks.map((b) => b.id)),
    ).toEqual([["甲", "乙"], ["丙"]]);
    expect(layout(...blocks)).toEqual([["检查", "甲", "乙"], "答复", ["丙"]]);
    expect(layout(reply, job("丙"), stop)).toEqual(["答复", ["丙"]]);
  });

  it("唤醒后仍保留上次交付的正文，旧日志中的未确认过程说明仍可折叠", () => {
    const next = { ...reply, id: "再答复", startMs: 25_000 };
    const done = { ...stop, id: "再结束", atMs: 26_000 };
    expect(layout(before, reply, stop, wake, after, next, done)).toEqual([
      ["检查"],
      "答复",
      ["唤醒", "修改"],
      "再答复",
    ]);
    const [turn] = groupTurns([userBlock("提问"), before, reply, stop, wake, after, next, done]);
    expect(turnTimeline(turn).rows[2]).toMatchObject({ kind: "work", durationMs: 5000 });
    expect(
      layout(before, reply, { ...stop, finishReason: undefined }, wake, after, next, done),
    ).toEqual([["检查"], "答复", ["唤醒", "修改"], "再答复"]);
    expect(layout(before, reply, { ...stop, finishReason: undefined }, after, next, done)).toEqual([
      ["检查", "修改"],
      "再答复",
    ]);
  });
});
describe("summarizeActivity", () => {
  it("用完成式归纳动作，按类别频次降序、思考不计入", () => {
    const summary = summarizeActivity([
      { kind: "bash", id: "b1", command: "ls", atMs: 1 },
      tool("read_file"),
      tool("read_file"),
      { kind: "reasoning", id: "r1", text: "想想" },
    ]);
    // read 出现两次排在 commands 之前；两类用 "and" 连接。
    expect(summary).toBe("Read files and Ran command");
  });

  it("两类动作按频次连接", () => {
    const summary = summarizeActivity([tool("read_file"), tool("grep")]);
    expect(summary).toBe("Read files and Searched code");
  });

  it("三类并列用逗号，类别超过三个时补 and more", () => {
    const summary = summarizeActivity([
      { kind: "bash", id: "b1", command: "ls", atMs: 1 },
      tool("read_file"),
      tool("write_file"),
      tool("grep"),
      { kind: "reasoning", id: "r1", text: "想想" },
    ]);
    expect(summary).toBe("Ran command, Read files, Wrote files, and more");
  });

  it("纯思考时归纳成 Thought", () => {
    expect(summarizeActivity([{ kind: "reasoning", id: "r1", text: "想想" }])).toBe("Thought");
    expect(summarizeActivity([])).toBe("Thought");
    expect(summarizeActivity([{ kind: "text", id: "t1", text: "只有正文" }])).toBe("Thought");
  });

  it("进行中的组标题取最近动作的进行式", () => {
    expect(
      summarizeActivity(
        [
          { kind: "reasoning", id: "r1", text: "想想" },
          { kind: "bash", id: "b1", command: "ls", atMs: 1 },
        ],
        false,
      ),
    ).toBe("Running command");
    expect(summarizeActivity([{ kind: "reasoning", id: "r1", text: "想想" }], false)).toBe(
      "Thinking",
    );
  });
});

describe("activitySnippet", () => {
  it("摘要折叠空白并截断", () => {
    const long = "a".repeat(120);
    expect(activitySnippet({ kind: "reasoning", id: "r1", text: long })).toHaveLength(81);
    expect(
      activitySnippet({ kind: "reasoning", id: "r2", text: "## 计划\n**先检查**工作区" }),
    ).toBe("计划 先检查工作区");
    expect(
      activitySnippet({ kind: "bash", id: "b1", command: "git  status\n--short", atMs: 1 }),
    ).toBe("git status --short");
    expect(
      activitySnippet(tool("bash", { arguments: '{"command":"cargo run -- --version"}' })),
    ).toBe("cargo run -- --version");
    expect(
      activitySnippet(
        tool("bash", {
          arguments: '{"description":"确认提交结果","command":"git status --short"}',
        }),
      ),
    ).toBe("确认提交结果");
    expect(activitySnippet(tool("read_file", { arguments: '{"path":"src/index.css"}' }))).toBe(
      "src/index.css",
    );
  });

  it("回放里被截断成非法 JSON 的参数仍能捞出 description", () => {
    // session 持久化的 arguments 可能被预算截断，description 在截断点之前时要保住语义标题。
    const truncated =
      '{"description":"确认待提交内容","command":"git diff --cached --stat && git s';
    expect(activitySnippet(tool("bash", { arguments: truncated }))).toBe("确认待提交内容");
  });
});

describe("formatDuration", () => {
  it("按时分秒输出", () => {
    expect(formatDuration(23_000)).toBe("23s");
    expect(formatDuration(737_000)).toBe("12m 17s");
    expect(formatDuration(3_900_000)).toBe("1h 5m");
    expect(formatDuration(0)).toBe("0s");
  });
});

describe("turnDurationMs", () => {
  const firstTurn = (blocks: Block[]) => {
    const turn = groupTurns(blocks).at(0);
    if (!turn) throw new Error("期望至少分出一轮");
    return turn;
  };

  it("实时轮直接用 footer.durationMs", () => {
    const turn = firstTurn([
      userBlock("u1"),
      { kind: "text", id: "t1", text: "好了" },
      { kind: "footer", id: "f1", atMs: 100_000, durationMs: 23_000 },
    ]);
    expect(turnDurationMs(turn)).toBe(23_000);
  });

  it("回放历史会话没有记录耗时时按时间戳推算", () => {
    const turn = firstTurn([
      { ...userBlock("u1"), atMs: 10_000 },
      { kind: "text", id: "t1", text: "好了" },
      { kind: "footer", id: "f1", atMs: 70_000 },
    ]);
    expect(turnDurationMs(turn)).toBe(60_000);
  });

  it("缺少 footer 时给不出用时", () => {
    const turn = firstTurn([userBlock("u1"), { kind: "text", id: "t1", text: "进行中" }]);
    expect(turnDurationMs(turn)).toBeUndefined();
  });

  it("续接轮跳过 atMs 为 undefined 的工具块继续寻找起始时间", () => {
    const turn = firstTurn([
      tool("read", { atMs: undefined }),
      tool("bash", { id: "t2", atMs: 10_000 }),
      { kind: "text", id: "txt", text: "完成" },
      { kind: "footer", id: "f1", atMs: 40_000 },
    ]);
    expect(turnDurationMs(turn)).toBe(30_000);
  });

  it("纯空白正文不切分工作段，无最终正文时外层时长与内层同口径", () => {
    const flatTurn = firstTurn([
      { ...userBlock("u1"), atMs: 0 },
      tool("read", { id: "t1", atMs: 1000 }),
      { kind: "text", id: "blank", text: "\n\n\n\n", startMs: 5000, endMs: 5100 },
      tool("grep", { id: "t2", atMs: 6000 }),
      { kind: "footer", id: "f1", atMs: 60_000, durationMs: 10_000 },
    ]);
    expect(workParts(flatTurn)).toHaveLength(1);
    expect(workDurationMs(flatTurn, undefined)).toBe(60_000);

    // 同轮有中间正文但最终重试以失败收尾（无最终正文，footer.durationMs 只计最后一次重试）：
    // 外层时长仍应从轮次起点算到 footer.atMs，不能短于内层段。
    const retriedTurn = firstTurn([
      { ...userBlock("u2"), atMs: 0 },
      tool("read", { id: "t1", atMs: 1000 }),
      { kind: "text", id: "mid", text: "继续排查", startMs: 300_000, endMs: 301_000 },
      tool("grep", { id: "t2", atMs: 302_000 }),
      { kind: "footer", id: "f2", atMs: 1_800_000, durationMs: 479_000 },
    ]);
    const parts = workParts(retriedTurn);
    expect(parts.map((part) => (part.kind === "work" ? part.durationMs : "text"))).toEqual([
      300_000,
      "text",
      1_499_000,
    ]);
    expect(workDurationMs(retriedTurn, undefined)).toBe(1_800_000);
  });

  it("同轮失败恢复后清除过时终态错误，工作流中途的非致命告警随工作段原位折叠", () => {
    const group = createTurnGrouper();
    const compaction: Block = {
      kind: "status",
      id: "cmp",
      tone: "info",
      text: "上下文已压缩",
      compaction: { phase: "done", method: "soft", tokensBefore: 100_000, tokensAfter: 20_000 },
    };
    const staleErr: Block = {
      kind: "status",
      id: "err-105",
      entryId: "end1",
      tone: "error",
      text: "HTTP 400 当前会话模型已回复 105 轮，达到上限",
    };
    const errFooter: Block = {
      kind: "footer",
      id: "f-err",
      finishReason: { Other: "error" },
      atMs: 2000,
    };

    // 1. 失败后仅执行了压缩（尚未续跑）或收到异步代理结果：旧错误与终态仍常显供重试。
    const beforeResume: Block[] = [
      userBlock("u1"),
      tool("read", { id: "t1", atMs: 1000 }),
      staleErr,
      errFooter,
      compaction,
      {
        kind: "agent-result",
        id: "ar1",
        entryId: "ar1",
        meta: { agent_id: "w1", title: "worker-1", status: "completed" },
        body: "done",
        atMs: 2500,
      },
    ];
    const idleTurns = groupTurns(beforeResume);
    expect(idleTurns[0]?.footer).toEqual(errFooter);
    const idleNotice = idleTurns[0]?.segments.find((segment) => segment.kind === "notice");
    expect(idleNotice && pinnedSegment(idleNotice)).toBe(true);

    // 2. 同轮续跑（如蜂群唤醒/新工具）：清掉旧错误尾注与对应终态错误，合并相邻活动段，增量分组完全一致。
    const resumed: Block[] = [
      ...beforeResume,
      {
        kind: "swarm-wake",
        id: "w1",
        entryId: "w1",
        swarmId: "sw1",
        wakeKind: "board",
        head: 12,
        body: "wake",
        atMs: 3000,
      },
      tool("bash", { id: "t2", atMs: 3500 }),
    ];
    for (let end = 1; end <= resumed.length; end++) {
      expect(group(resumed.slice(0, end))).toEqual(groupTurns(resumed.slice(0, end)));
    }
    const resumedTurn = group(resumed)[0];
    expect(resumedTurn?.footer).toBeUndefined();
    expect(resumedTurn?.segments.some((segment) => segment.kind === "notice")).toBe(false);
    expect(resumedTurn?.activity.some((block) => block.id === "err-105")).toBe(false);
    expect(resumedTurn?.segments.map((segment) => segment.kind)).toEqual([
      "activity",
      "compaction",
      "activity",
    ]);

    // 3. 运行中非致命告警/中途压缩失败（无终态尾注）后面继续跑工具：标记 inline 随工作段原位收纳，活跃等待提示仍常显。
    const midWarn: Block = { kind: "status", id: "warn-1", tone: "warn", text: "上下文文件已截断" };
    const midCompactErr: Block = {
      kind: "status",
      id: "cmp-err",
      tone: "error",
      text: "上下文压缩失败: timeout",
    };
    const activeRetry: Block = {
      kind: "status",
      id: "retry-1",
      tone: "warn",
      text: "10.0s 后重试",
      retryWait: { promptId: "p1", startedAt: 4000, deadline: 14_000 },
    };
    const midStream: Block[] = [
      userBlock("u2"),
      tool("read", { id: "m1", atMs: 1000 }),
      midWarn,
      midCompactErr,
      tool("edit", { id: "m2", atMs: 2000 }),
      activeRetry,
    ];
    const midTurn = firstTurn(midStream);
    expect(midTurn.segments.map((segment) => segment.kind)).toEqual([
      "activity",
      "notice",
      "notice",
      "activity",
      "notice",
    ]);
    const notices = midTurn.segments.filter((segment) => segment.kind === "notice");
    expect(notices.map((segment) => pinnedSegment(segment))).toEqual([false, false, true]);
    const parts = workParts(midTurn);
    expect(parts.map((part) => part.kind)).toEqual(["work", "notice"]);
    expect(parts[0]?.kind === "work" && parts[0].blocks.map((block) => block.id)).toEqual([
      "m1",
      "warn-1",
      "cmp-err",
      "m2",
    ]);
  });

  it("疑似降智提醒在后续继续执行工具后仍保持常显不被折叠吞掉", () => {
    const degNotice: Block = {
      kind: "status",
      id: "deg-1",
      tone: "warn",
      text: "token 2.15×",
      degradation: {
        wave_id: "wave_1",
        model: "p/m",
        signals: ["upstream_tokens"],
        summary: "token 2.15×",
        evidence: ["ev1"],
        dismissed: false,
      },
    };
    const turn = firstTurn([
      userBlock("u-deg"),
      tool("read", { id: "r1", atMs: 1000 }),
      degNotice,
      tool("read", { id: "r2", atMs: 2000 }),
      { kind: "text", id: "t1", text: "done" },
    ]);
    const notice = turn.segments.find((s) => s.kind === "notice");
    expect(notice && pinnedSegment(notice)).toBe(true);
  });
});
