import { toast } from "sonner";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useI18n } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type { CommandMeta, SessionInfo } from "@/protocol/types";
import { useComposer } from "@/store/composer";
import { refreshSideData } from "@/store/lifecycle";
import { useTranscript } from "@/store/transcript";
import { findNestedCommand, fromMeta, parseSlash, runSlash, slashMatches } from "./slash";

vi.mock("sonner", () => ({ toast: Object.assign(vi.fn(), { success: vi.fn(), error: vi.fn() }) }));

vi.mock("@/store/lifecycle", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/store/lifecycle")>()),
  refreshSideData: vi.fn().mockResolvedValue(undefined),
}));

afterEach(() => vi.restoreAllMocks());

function meta(partial: Partial<CommandMeta> & { name: string }): CommandMeta {
  return {
    aliases: [],
    usage: "",
    description: "",
    group: "ui",
    needsSession: false,
    availableDuringTask: true,
    availableInSide: true,
    ...partial,
  };
}

describe("slash 注册表语义", () => {
  it("/shake media 只对当前会话发起裁剪，缺失或错误参数不执行", async () => {
    const commands = [fromMeta(meta({ name: "shake", needsSession: true }))];
    const call = vi.spyOn(rpc, "call").mockResolvedValue({ removed: 0 });
    runSlash("session", "/shake", commands);
    runSlash("session", "/shake media all", commands);
    expect(call).not.toHaveBeenCalled();
    runSlash("session", "/shake media", commands);
    await vi.waitFor(() => expect(call).toHaveBeenCalledTimes(1));
    expect(call).toHaveBeenCalledWith("session/shake_media", { session_id: "session" });
  });
  it("空历史与草稿显示友好提示，正常压缩和真正失败保持原反馈", async () => {
    const originalLocale = useI18n.getState().locale;
    const call = vi.spyOn(rpc, "call");
    const commands = [fromMeta(meta({ name: "compact", needsSession: true }))];
    try {
      for (const language of ["zh", "en"] as const) {
        useI18n.setState({ locale: language });
        const expected =
          language === "zh" ? "暂无可压缩的对话历史。" : "No conversation history to compact yet.";
        vi.mocked(toast).mockClear();
        call.mockClear();
        runSlash("draft-session", "/compact", commands);
        expect(toast).toHaveBeenCalledWith(expected);
        expect(call).not.toHaveBeenCalled();
        call.mockResolvedValueOnce({
          method: "noop",
          tokens_before: 0,
          tokens_after: 0,
          full: false,
          summary_chars: 0,
        });
        runSlash("session", "/compact", commands);
        await vi.waitFor(() => expect(toast).toHaveBeenCalledTimes(2));
        expect(toast).toHaveBeenLastCalledWith(expected);
        expect(call).toHaveBeenCalledWith("session/compact", { session_id: "session" });
      }
      const success = vi.spyOn(toast, "success").mockImplementation(() => "toast");
      const error = vi.spyOn(toast, "error").mockImplementation(() => "toast");
      call.mockResolvedValueOnce({
        method: "moc",
        tokens_before: 1000,
        tokens_after: 500,
        full: true,
        summary_chars: 100,
      });
      runSlash("session", "/compact", commands);
      await vi.waitFor(() => expect(success).toHaveBeenCalled());
      call.mockResolvedValueOnce({
        method: "moc",
        tokens_before: 1000,
        tokens_after: 400,
        full: true,
        summary_chars: 90,
      });
      runSlash("session", "/compact model://compactor/fast:medium", commands);
      await vi.waitFor(() => expect(success).toHaveBeenCalledTimes(2));
      expect(call).toHaveBeenLastCalledWith("session/compact", {
        session_id: "session",
        model: "compactor/fast:medium",
      });
      // 多词自由文本（旧压缩指令）直接提示正确用法，不发起 RPC。
      const callsBeforeBad = call.mock.calls.length;
      runSlash("session", "/compact 保留当前任务 与路径", commands);
      expect(call).toHaveBeenCalledTimes(callsBeforeBad);
      expect(error).toHaveBeenCalled();
      call.mockRejectedValueOnce(new Error("upstream failed"));
      runSlash("session", "/compact", commands);
      await vi.waitFor(() =>
        expect(error).toHaveBeenCalledWith(expect.stringContaining("upstream failed")),
      );
    } finally {
      useI18n.setState({ locale: originalLocale });
    }
  });
  it("插件重载成功刷新会话命令缓存，草稿或失败不刷新", async () => {
    const refresh = vi.mocked(refreshSideData);
    refresh.mockClear();
    const call = vi.spyOn(rpc, "call").mockResolvedValue({});
    vi.spyOn(toast, "success").mockImplementation(() => "toast");
    const error = vi.spyOn(toast, "error").mockImplementation(() => "toast");
    const commands = [fromMeta(meta({ name: "plugins", usage: "[reload]" }))];
    expect(runSlash("session", "/plugins reload", commands)).toBe(true);
    await vi.waitFor(() => expect(refresh).toHaveBeenCalledWith("session"));
    expect(call).toHaveBeenLastCalledWith("plugin/reload", { session_id: "session" });

    refresh.mockClear();
    runSlash("draft-session", "/plugins reload", commands);
    await vi.waitFor(() => expect(toast.success).toHaveBeenCalledTimes(2));
    expect(call).toHaveBeenLastCalledWith("plugin/reload", { session_id: "" });
    expect(refresh).not.toHaveBeenCalled();

    call.mockRejectedValueOnce(new Error("reload failed"));
    runSlash("session", "/plugins reload", commands);
    await vi.waitFor(() => expect(error).toHaveBeenCalled());
    expect(refresh).not.toHaveBeenCalled();
  });

  it("精确命令名优先，其他候选保持原顺序", () => {
    const commands = ["compact-skills", "compact", "compact-other"].map((name) =>
      fromMeta(meta({ name })),
    );
    expect(slashMatches("/compact", commands).map((c) => c.name)).toEqual([
      "compact",
      "compact-skills",
      "compact-other",
    ]);
    expect(slashMatches("/co", commands)).toEqual(commands);
    expect(slashMatches("/", commands)).toEqual(commands);
    expect(slashMatches("/missing", commands)).toEqual([]);
  });

  it("补全命中主名与别名", () => {
    const commands = [
      fromMeta(meta({ name: "quit", aliases: ["exit"] })),
      fromMeta(meta({ name: "ask" })),
    ];
    expect(slashMatches("/ex", commands).map((c) => c.name)).toEqual(["quit"]);
    expect(slashMatches("/a", commands).map((c) => c.name)).toEqual(["ask"]);
  });

  it("补全支持连续子串、词首子序列、大小写不敏感与描述搜索，并按层级排序", () => {
    const commands = [
      fromMeta(meta({ name: "confirm-plan", description: "重新打开待审计划" })),
      fromMeta(meta({ name: "plan", description: "进入或退出 plan 模式" })),
      fromMeta(meta({ name: "compact", description: "压缩当前上下文" })),
      fromMeta(meta({ name: "settings", aliases: ["config"], description: "Open Settings: UI" })),
      fromMeta(meta({ name: "debuginfo", description: "Show stats and compaction count" })),
    ];

    // `/an` 连续子串联想 `/plan`（位置更靠前）与 `/confirm-plan`，不误撞描述中的 `and`。
    expect(slashMatches("/an", commands).map((c) => c.name)).toEqual(["plan", "confirm-plan"]);
    // 大小写不敏感：`/PL` 命中 `/plan`（前缀）优先于 `/confirm-plan`（词边界子串）。
    expect(slashMatches("/PL", commands).map((c) => c.name)).toEqual(["plan", "confirm-plan"]);
    // 词首子序列缩写：`/cp` 命中 `/confirm-plan`（双词首优先）与 `/compact`。
    expect(slashMatches("/cp", commands).map((c) => c.name)).toEqual(["confirm-plan", "compact"]);
    // 非词首散落字母不误撞：`debu[g]inf[o]` 不被 `/go` 命中。
    expect(slashMatches("/go", commands)).toEqual([]);
    // 描述搜索：中文 `/压缩` 与 2 字符独立词 `/ui` 均命中；名称命中优先于描述命中。
    expect(slashMatches("/压缩", commands).map((c) => c.name)).toEqual(["compact"]);
    expect(slashMatches("/ui", commands).map((c) => c.name)).toEqual(["settings"]);
    expect(slashMatches("/compact", commands).map((c) => c.name)).toEqual(["compact", "debuginfo"]);
  });

  it("flag 关闭的命令不进补全", () => {
    const commands = [
      fromMeta(meta({ name: "browser", flag: "browser", group: "agents" })),
      fromMeta(meta({ name: "new", group: "session" })),
    ];
    const features = { browser: false };
    expect(slashMatches("/", commands, features).map((c) => c.name)).toEqual(["new"]);
    // 快照未加载（undefined）或特性开启时照常提示。
    expect(slashMatches("/", commands).map((c) => c.name)).toEqual(["browser", "new"]);
  });

  it("usage 空串映射为 undefined", () => {
    expect(fromMeta(meta({ name: "x", usage: "<问题>" })).usage).toBe("<问题>");
    expect(fromMeta(meta({ name: "x" })).usage).toBeUndefined();
  });

  it("绝对路径和未注册命令作为普通消息发送", () => {
    const commands = [fromMeta(meta({ name: "goal" }))];
    for (const text of [
      "/tmp/a.txt",
      "/tmp",
      "/goal/file.txt",
      "/tmp/my file.txt 请检查",
      "/unknown-command",
    ]) {
      expect(slashMatches(text, commands)).toEqual([]);
      expect(runSlash("test", text, commands)).toBe(false);
    }
  });

  it("parseSlash 拆分名字与参数", () => {
    expect(parseSlash("/ask 你好")).toEqual({ name: "ask", args: "你好" });
    expect(parseSlash("/retry")).toEqual({ name: "retry", args: "" });
    expect(parseSlash("普通文本")).toBeNull();
  });

  it("嵌套斜杠命令被拦截且保留草稿，路径与 /skill: 前缀不受影响", () => {
    const call = vi.spyOn(rpc, "call").mockResolvedValue({});
    const commands = [
      fromMeta(meta({ name: "plan", rejectNestedCommand: true })),
      fromMeta(meta({ name: "goal", needsSession: true, rejectNestedCommand: true })),
      fromMeta(meta({ name: "swarm", rejectNestedCommand: true })),
      fromMeta(meta({ name: "ask", usage: "<question>", rejectNestedCommand: true })),
    ];

    expect(findNestedCommand("/goal 修复", commands)).toBe("goal");
    expect(findNestedCommand("/etc/hosts 检查", commands)).toBeNull();
    expect(findNestedCommand("/skill:review 代码", commands)).toBeNull();
    expect(findNestedCommand("/unknown-cmd foo", commands)).toBeNull();

    for (const input of [
      "/plan /goal 实现功能",
      "/goal /plan 实现功能",
      "/goal edit /plan 新目标",
      "/swarm /goal 拆解",
      "/ask /plan 看看架构",
    ]) {
      useComposer.getState().setText("s-nested", input);
      vi.mocked(toast).mockClear();
      call.mockClear();
      expect(runSlash("s-nested", input, commands)).toBe(true);
      expect(toast).toHaveBeenCalledTimes(1);
      expect(call).not.toHaveBeenCalled();
      expect(useComposer.getState().drafts["s-nested"]?.text).toBe(input);
    }

    // 路径参数正常放行（清空草稿并走对应 RPC）。
    useComposer.getState().setText("s-nested", "/ask /etc/hosts 是什么");
    call.mockClear();
    expect(runSlash("s-nested", "/ask /etc/hosts 是什么", commands)).toBe(true);
    expect(useComposer.getState().drafts["s-nested"]?.text ?? "").toBe("");
    useComposer.getState().clearDraft("s-nested");
  });

  it("模式冲突在提交时拦截并保留草稿，/plan <内容> 原子携带 enter_plan=true", async () => {
    const sid = "s-control";
    const baseInfo: SessionInfo = {
      id: sid,
      title: "test",
      cwd: "/tmp",
      model: "test/gpt",
      created_at_ms: 1,
      updated_at_ms: 1,
      plan_active: false,
    };
    const commands = [
      fromMeta(
        meta({
          name: "plan",
          conflicts: ["swarm_member", "swarm_active", "goal_active"],
          rejectNestedCommand: true,
        }),
      ),
      fromMeta(
        meta({
          name: "goal",
          needsSession: true,
          conflicts: ["swarm_member"],
          rejectNestedCommand: true,
          params: [
            {
              name: "objective",
              kind: "choice",
              required: false,
              acceptsText: true,
              description: "goal",
              textConflicts: ["swarm_member", "swarm_active", "plan_active"],
              textAvailableDuringTask: false,
              choices: [
                {
                  value: "resume",
                  description: "resume",
                  conflicts: ["swarm_member", "swarm_active", "plan_active"],
                },
                {
                  value: "pause",
                  description: "pause",
                  conflicts: ["swarm_member", "swarm_active"],
                },
              ],
            },
          ],
        }),
      ),
    ];

    const call = vi.spyOn(rpc, "call").mockResolvedValue({});
    try {
      // 1. 活跃 Goal 下拒绝 `/plan 规划`，保留草稿且不发任何 RPC。
      useTranscript.getState().ensureView(baseInfo);
      useTranscript.getState().mutate(sid, (view) => {
        view.goal = {
          id: "g1",
          objective: "完成重构",
          phase: "active",
          revision: 1,
          armed: true,
          rounds_started: 0,
          created_at_ms: 1,
          updated_at_ms: 1,
        };
      });
      useComposer.getState().setText(sid, "/plan 规划重构");
      vi.mocked(toast).mockClear();
      call.mockClear();
      expect(runSlash(sid, "/plan 规划重构", commands)).toBe(true);
      expect(toast).toHaveBeenCalledTimes(1);
      expect(call).not.toHaveBeenCalled();
      expect(useComposer.getState().drafts[sid]?.text).toBe("/plan 规划重构");

      // 2. 暂停 Goal 后，`/plan 规划重构` 仅发一次带 `enter_plan: true` 的 `session/prompt`，不先调 `session/plan_mode`。
      useTranscript.getState().mutate(sid, (view) => {
        if (view.goal) {
          view.goal.phase = "paused";
          view.goal.armed = false;
        }
      });
      call.mockClear();
      expect(runSlash(sid, "/plan 规划重构", commands)).toBe(true);
      await vi.waitFor(() =>
        expect(call).toHaveBeenCalledWith(
          "session/prompt",
          expect.objectContaining({
            session_id: sid,
            enter_plan: true,
          }),
          false,
        ),
      );
      expect(call.mock.calls.some(([method]) => method === "session/plan_mode")).toBe(false);

      // 3. 处于 Plan 模式时，`/goal 新目标` 与 `/goal resume` 被拦截并保留草稿；`/goal pause` 与无参 `/plan` 退出放行。
      useTranscript.getState().mutate(sid, (view) => {
        view.info.plan_active = true;
      });
      for (const blocked of ["/goal 新目标", "/goal resume"]) {
        useComposer.getState().setText(sid, blocked);
        call.mockClear();
        expect(runSlash(sid, blocked, commands)).toBe(true);
        expect(call).not.toHaveBeenCalled();
        expect(useComposer.getState().drafts[sid]?.text).toBe(blocked);
      }

      call.mockClear();
      expect(runSlash(sid, "/goal pause", commands)).toBe(true);
      await vi.waitFor(() =>
        expect(call).toHaveBeenCalledWith("session/goal", {
          session_id: sid,
          action: { action: "pause" },
        }),
      );

      call.mockClear();
      expect(runSlash(sid, "/plan", commands)).toBe(true);
      await vi.waitFor(() =>
        expect(call).toHaveBeenCalledWith("session/plan_mode", {
          session_id: sid,
          active: false,
        }),
      );

      // 4. 非 Plan 模式下 `/goal 新目标` 走原子 `session/prompt(enter_goal=true)` 并保留 `/goal ` 前缀；运行中拦截新建。
      useTranscript.getState().mutate(sid, (view) => {
        view.info.plan_active = false;
        view.goal = null;
      });
      call.mockClear();
      expect(runSlash(sid, "/goal 新目标", commands)).toBe(true);
      await vi.waitFor(() =>
        expect(call).toHaveBeenCalledWith(
          "session/prompt",
          {
            session_id: sid,
            input: [{ type: "text", text: "/goal 新目标" }],
            enter_goal: true,
          },
          false,
        ),
      );
      expect(call.mock.calls.some(([method]) => method === "session/goal")).toBe(false);

      useTranscript.getState().mutate(sid, (view) => {
        view.running = true;
      });
      useComposer.getState().setText(sid, "/goal 运行中新建");
      call.mockClear();
      expect(runSlash(sid, "/goal 运行中新建", commands)).toBe(true);
      expect(call).not.toHaveBeenCalled();
      expect(useComposer.getState().drafts[sid]?.text).toBe("/goal 运行中新建");
    } finally {
      useTranscript.getState().drop(sid);
      useComposer.getState().clearDraft(sid);
    }
  });

  it("提交前门控失败保留草稿、/grill 原子切入 Plan、发提示斜杠命令透传附件", async () => {
    const sid = "s-atomic";
    const baseInfo: SessionInfo = {
      id: sid,
      title: "atomic",
      cwd: "/tmp",
      model: "test/gpt",
      created_at_ms: 1,
      updated_at_ms: 1,
      plan_active: false,
      grill: "off",
    };
    const commands = [
      fromMeta(meta({ name: "debuginfo", needsSession: true })),
      fromMeta(
        meta({
          name: "swarm",
          params: [
            {
              name: "task",
              kind: "choice",
              required: false,
              acceptsText: true,
              description: "task",
              defaultRequires: ["swarm_present"],
              textConflicts: ["plan_active"],
              choices: [{ value: "off", description: "off", requires: ["swarm_active"] }],
            },
          ],
        }),
      ),
      fromMeta(
        meta({
          name: "grill",
          params: [
            {
              name: "level",
              kind: "choice",
              required: false,
              acceptsText: true,
              description: "grill",
              choices: [
                { value: "off", description: "off", requires: ["grill_active"] },
                { value: "deep", description: "deep" },
              ],
            },
          ],
        }),
      ),
      fromMeta(
        meta({
          name: "ask",
          usage: "<question>",
          params: [{ name: "question", kind: "text", required: true, description: "q" }],
        }),
      ),
      fromMeta(
        meta({
          name: "boost",
          usage: "<task>",
          rejectNestedCommand: true,
          availableDuringTask: false,
          params: [{ name: "task", kind: "text", required: true, description: "task" }],
        }),
      ),
      fromMeta(
        meta({
          name: "turbo",
          usage: "[task | off]",
          rejectNestedCommand: true,
          availableDuringTask: true,
        }),
      ),
    ];

    const call = vi.spyOn(rpc, "call").mockResolvedValue({});
    try {
      useTranscript.getState().ensureView(baseInfo);

      // 1. 多余参数与缺失前提在清空草稿前拒绝，零 RPC 且保留草稿。
      for (const bad of [
        "/debuginfo extra",
        "/swarm off",
        "/swarm off extra",
        "/boost",
        "/boost /ask test",
        "/turbo /ask test",
        "/turbo off extra",
      ]) {
        useComposer.getState().setText(sid, bad);
        vi.mocked(toast).mockClear();
        call.mockClear();
        expect(runSlash(sid, bad, commands)).toBe(true);
        expect(toast).toHaveBeenCalledTimes(1);
        expect(call).not.toHaveBeenCalled();
        expect(useComposer.getState().drafts[sid]?.text).toBe(bad);
      }

      // 2. 非发提示命令带附件时拒绝并保留草稿。
      const fakeAttachments = {
        images: [],
        files: [{ id: "f1", name: "a.txt", size: 10, path: "/tmp/a.txt" }],
        keepDraft: { text: "", images: [], files: [], pastes: [] },
        sentDraft: {
          text: "/debuginfo",
          images: [],
          files: [{ id: "f1", name: "a.txt", size: 10, path: "/tmp/a.txt" }],
          pastes: [],
        },
      };
      useComposer.getState().setText(sid, "/debuginfo");
      call.mockClear();
      expect(runSlash(sid, "/debuginfo", commands, undefined, fakeAttachments)).toBe(true);
      expect(call).not.toHaveBeenCalled();
      expect(useComposer.getState().drafts[sid]?.text).toBe("/debuginfo");

      // 3. `/grill deep` 在非 Plan 模式下通过单次 `session/set_grill`（enter_plan: true）原子切换，不再先调 `session/plan_mode`。
      call.mockClear();
      useComposer.getState().setText(sid, "/grill deep");
      expect(runSlash(sid, "/grill deep", commands)).toBe(true);
      await vi.waitFor(() =>
        expect(call).toHaveBeenCalledWith("session/set_grill", {
          session_id: sid,
          intensity: "deep",
          enter_plan: true,
        }),
      );
      expect(call.mock.calls.some(([method]) => method === "session/plan_mode")).toBe(false);

      // Boost 保留附件并走独立主操作，不能走普通提示或忙碌队列。
      call.mockClear();
      expect(runSlash(sid, "/boost", commands, undefined, fakeAttachments)).toBe(true);
      expect(call).not.toHaveBeenCalled();
      expect(
        runSlash(sid, "/boost 查证 #a.txt", commands, undefined, {
          ...fakeAttachments,
          sentDraft: { ...fakeAttachments.sentDraft, text: "/boost 查证 #a.txt" },
        }),
      ).toBe(true);
      await vi.waitFor(() =>
        expect(call).toHaveBeenCalledWith("boost/start", {
          session_id: sid,
          input: expect.arrayContaining([
            expect.objectContaining({ type: "text", text: expect.stringContaining("查证") }),
            expect.objectContaining({ type: "file", path: "/tmp/a.txt" }),
          ]),
        }),
      );
      expect(call.mock.calls.some(([method]) => method === "session/prompt")).toBe(false);

      call.mockClear();
      expect(runSlash(sid, "/turbo", commands)).toBe(true);
      expect(call).not.toHaveBeenCalled();
      expect(
        runSlash(sid, "/turbo fix #a.txt", commands, undefined, {
          ...fakeAttachments,
          sentDraft: { ...fakeAttachments.sentDraft, text: "/turbo fix #a.txt" },
        }),
      ).toBe(true);
      await vi.waitFor(() =>
        expect(call).toHaveBeenCalledWith("turbo/start", {
          session_id: sid,
          input: expect.arrayContaining([
            expect.objectContaining({ type: "text", text: expect.stringContaining("fix") }),
            expect.objectContaining({ type: "file", path: "/tmp/a.txt" }),
          ]),
        }),
      );
      // 4. `/ask` 与 `/swarm <task>` 透传附件至 `session/prompt`。
      call.mockClear();
      expect(
        runSlash(sid, "/ask 看看文件 #a.txt", commands, undefined, {
          ...fakeAttachments,
          sentDraft: { ...fakeAttachments.sentDraft, text: "/ask 看看文件 #a.txt" },
        }),
      ).toBe(true);
      await vi.waitFor(() =>
        expect(call).toHaveBeenCalledWith(
          "session/prompt",
          expect.objectContaining({
            session_id: sid,
            mode: "ask",
            input: expect.arrayContaining([
              expect.objectContaining({ type: "file", path: "/tmp/a.txt" }),
            ]),
          }),
          false,
        ),
      );
    } finally {
      useTranscript.getState().drop(sid);
      useComposer.getState().clearDraft(sid);
    }
  });
});
