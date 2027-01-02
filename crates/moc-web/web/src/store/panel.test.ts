import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { sortSubagents } from "@/lib/subagents";
import { createView } from "@/lib/transcript-model";
import type { AgentInfo, SessionInfo } from "@/protocol/types";
import { getActiveTab, selectSessionPanel, tabKey, usePanel } from "./panel";
import {
  cycleFocusedSubagent,
  focusSubagentInMain,
  navigateToSubagent,
  switchAgentTabTarget,
  switchFocusedSubagent,
} from "./panel-actions";
import { useTranscript } from "./transcript";
import { clearSubagentFocus, popSubagentFocus, useUi } from "./ui";

beforeEach(() => {
  localStorage.clear();
  usePanel.setState({ bySession: {}, legacyConsumed: true });
});

afterEach(() => {
  localStorage.clear();
  usePanel.setState({ bySession: {}, legacyConsumed: true });
});

describe("panel store 核心不变量", () => {
  it("恢复旧布局时跳过已移除的标签，并保留其它标签", async () => {
    localStorage.setItem(
      "moc-web-panel-v1",
      JSON.stringify({
        s1: {
          open: true,
          split: "vertical",
          groups: {
            primary: {
              active: "workflows",
              tabs: [{ ref: { kind: "jobs" } }, { ref: { kind: "workflows" } }],
            },
            secondary: {
              active: "workflow:run_old",
              tabs: [{ ref: { kind: "workflow", runId: "run_old" } }],
            },
          },
        },
      }),
    );
    vi.resetModules();
    const { usePanel: reloaded } = await import("./panel");
    const panel = selectSessionPanel(reloaded.getState(), "s1");
    expect(panel.split).toBe("none");
    expect(panel.groups.primary.tabs.map((tab) => tab.key)).toEqual(["jobs"]);
    expect(panel.groups.primary.active).toBe("jobs");
  });
  it("恢复旧 Windows 文件标签时修正混用的分隔符并保留选中项", async () => {
    const cwd = String.raw`\\?\C:\Users\Yueer\MocProject`;
    const path = `${cwd}/omp_to_moc.py`;
    const primary = {
      active: `file:fs:${path}`,
      tabs: [{ ref: { kind: "file", target: { kind: "fs", path } } }, { ref: { kind: "jobs" } }],
    };
    localStorage.setItem("moc-web-panel-v1", JSON.stringify({ s1: { groups: { primary } } }));
    vi.resetModules();
    const { usePanel: reloaded } = await import("./panel");
    const group = selectSessionPanel(reloaded.getState(), "s1").groups.primary;
    expect(group.active).toBe(`file:fs:${cwd}\\omp_to_moc.py`);
    expect(group.tabs[0].ref).toEqual({
      kind: "file",
      target: { kind: "fs", path: `${cwd}\\omp_to_moc.py` },
    });
  });
  it("同组预览槽位唯一，新预览原地替换旧预览并返回被替换项，转正后不再被替换", () => {
    const s = "s1";
    const f1 = { kind: "file" as const, target: { kind: "fs" as const, path: "/w/a.ts" } };
    const f2 = { kind: "file" as const, target: { kind: "fs" as const, path: "/w/b.ts" } };
    const f3 = { kind: "file" as const, target: { kind: "fs" as const, path: "/w/c.ts" } };

    const r1 = usePanel.getState().openTab(s, f1, { preview: true });
    expect(r1.replaced).toBeUndefined();

    const r2 = usePanel.getState().openTab(s, f2, { preview: true });
    expect(r2.replaced).toEqual(f1);
    expect(
      selectSessionPanel(usePanel.getState(), s).groups.primary.tabs.map((x) => x.key),
    ).toEqual([tabKey(f2)]);

    usePanel.getState().promotePreview(s, tabKey(f2));
    const r3 = usePanel.getState().openTab(s, f3, { preview: true });
    expect(r3.replaced).toBeUndefined();
    expect(
      selectSessionPanel(usePanel.getState(), s).groups.primary.tabs.map((x) => x.key),
    ).toEqual([tabKey(f2), tabKey(f3)]);
  });

  it("关闭激活标签按 MRU 回退，支持重开最近关闭；固定标签排在最前且转正", () => {
    const s = "s2";
    const a = { kind: "changes" as const };
    const b = { kind: "btw" as const };
    const c = { kind: "jobs" as const };

    usePanel.getState().openTab(s, a, { preview: false });
    usePanel.getState().openTab(s, b, { preview: false });
    usePanel.getState().openTab(s, c, { preview: true });
    usePanel.getState().activateTab(s, tabKey(a));
    usePanel.getState().activateTab(s, tabKey(c));

    // 固定 c 后它应排到最左且 preview=false
    usePanel.getState().togglePinTab(s, tabKey(c));
    let grp = selectSessionPanel(usePanel.getState(), s).groups.primary;
    expect(grp.tabs.map((x) => x.key)).toEqual([tabKey(c), tabKey(a), tabKey(b)]);
    expect(grp.tabs[0]).toMatchObject({ pinned: true, preview: false });

    // 关闭 c，应按 MRU 回退到刚才访问过的 a
    usePanel.getState().closeTab(s, tabKey(c));
    grp = selectSessionPanel(usePanel.getState(), s).groups.primary;
    expect(grp.active).toBe(tabKey(a));

    // 重开最近关闭栈顶应恢复 c
    const reopened = usePanel.getState().reopenClosedTab(s);
    expect(reopened).toEqual(c);
    expect(selectSessionPanel(usePanel.getState(), s).groups.primary.active).toBe(tabKey(c));
  });

  it("跨组移动自动开启上下分屏；清空 secondary 折叠分屏，清空 primary 提升 secondary", () => {
    const s = "s3";
    const a = { kind: "changes" as const };
    const b = { kind: "btw" as const };

    usePanel.getState().openTab(s, a, { preview: false });
    usePanel.getState().openTab(s, b, { preview: false });
    usePanel.getState().moveTabToGroup(s, tabKey(b), "secondary");

    let panel = selectSessionPanel(usePanel.getState(), s);
    expect(panel.split).toBe("vertical");
    expect(panel.groups.primary.tabs.map((x) => x.key)).toEqual([tabKey(a)]);
    expect(panel.groups.secondary.tabs.map((x) => x.key)).toEqual([tabKey(b)]);

    // 关闭 primary 唯一标签 → secondary 自动提升回 primary 并退出分屏
    usePanel.getState().closeTab(s, tabKey(a));
    panel = selectSessionPanel(usePanel.getState(), s);
    expect(panel.split).toBe("none");
    expect(panel.groups.primary.tabs.map((x) => x.key)).toEqual([tabKey(b)]);
    expect(panel.groups.secondary.tabs).toHaveLength(0);
  });

  it("文件重命名同步 file/diff 标签路径与关闭栈；草稿升格与删除会话正确维护持久化", () => {
    const draftFile = {
      kind: "file" as const,
      target: { kind: "fs" as const, path: "/w/old/a.ts" },
    };
    const draftDiff = { kind: "diff" as const, path: "/w/old/a.ts" };

    usePanel.getState().openTab("draft-session", draftFile, { preview: false });
    usePanel.getState().openTab("draft-session", draftDiff, { preview: false });
    usePanel.getState().migrateDraft("real-1");

    expect(usePanel.getState().bySession["draft-session"]).toBeUndefined();
    expect(selectSessionPanel(usePanel.getState(), "real-1").groups.primary.tabs).toHaveLength(2);

    usePanel.getState().remapFilePaths((p) => p.replace(/^\/w\/old/, "/w/new"));
    const keys = selectSessionPanel(usePanel.getState(), "real-1").groups.primary.tabs.map(
      (x) => x.key,
    );
    expect(keys).toEqual(["file:fs:/w/new/a.ts", "diff:/w/new/a.ts"]);

    const persisted = JSON.parse(localStorage.getItem("moc-web-panel-v1") ?? "{}");
    expect(persisted["real-1"]?.groups?.primary?.tabs).toHaveLength(2);

    usePanel.getState().dropSession("real-1");
    const afterDrop = JSON.parse(localStorage.getItem("moc-web-panel-v1") ?? "{}");
    expect(afterDrop["real-1"]).toBeUndefined();
  });

  it("Launcher 不在标签条中占位，打开实际标签后退出，且支撑空下分屏", () => {
    const s = "s4";
    const a = { kind: "changes" as const };
    const b = { kind: "btw" as const };
    const c = { kind: "jobs" as const };

    usePanel.getState().openTab(s, a, { preview: false });
    usePanel.getState().openTab(s, b, { preview: false });
    usePanel.getState().activateTab(s, tabKey(a));

    // 点击 `+` 打开 Launcher：不增加占位标签，getActiveTab 返回 null。
    usePanel.getState().toggleLauncher(s, "primary");
    let panel = selectSessionPanel(usePanel.getState(), s);
    expect(panel.groups.primary.launcher).toBe(true);
    expect(panel.groups.primary.tabs.map((x) => x.key)).toEqual([tabKey(a), tabKey(b)]);
    expect(getActiveTab(panel)).toBeNull();

    // 再次点击 `+` 退回原激活标签。
    usePanel.getState().toggleLauncher(s, "primary");
    panel = selectSessionPanel(usePanel.getState(), s);
    expect(panel.groups.primary.launcher).toBe(false);
    expect(getActiveTab(panel)?.key).toBe(tabKey(a));

    // 在 Launcher 中打开新标签：自动退出 Launcher 并追加到末尾。
    usePanel.getState().openLauncher(s, "primary");
    usePanel.getState().openTab(s, c, { group: "primary", preview: false });
    panel = selectSessionPanel(usePanel.getState(), s);
    expect(panel.groups.primary.launcher).toBe(false);
    expect(panel.groups.primary.tabs.map((x) => x.key)).toEqual([tabKey(a), tabKey(b), tabKey(c)]);
    expect(panel.groups.primary.active).toBe(tabKey(c));

    // 空下分屏通过 secondary.launcher 维持，不在 secondary.tabs 塞占位项；退出后自动收起分屏。
    usePanel.getState().splitDown(s);
    panel = selectSessionPanel(usePanel.getState(), s);
    expect(panel.split).toBe("vertical");
    expect(panel.groups.secondary.tabs).toHaveLength(0);
    expect(panel.groups.secondary.launcher).toBe(true);

    usePanel.getState().closeLauncher(s, "secondary");
    panel = selectSessionPanel(usePanel.getState(), s);
    expect(panel.split).toBe("none");
  });

  it("子代理侧面板原地切换、Full View 聚焦与收回到侧面板闭环", () => {
    const root = "root-session";
    const changes = { kind: "changes" as const };
    const agentA = { kind: "agent" as const, agentId: "ag-a" };
    const agentB = { kind: "agent" as const, agentId: "ag-b" };

    clearSubagentFocus(root);
    usePanel.getState().openTab(root, changes, { preview: false });
    usePanel.getState().openTab(root, agentA, { preview: false });

    // 原地切换到未打开的 ag-b：替换 ag-a 而不平铺重复标签。
    switchAgentTabTarget(root, "ag-a", "ag-b");
    let panel = selectSessionPanel(usePanel.getState(), root);
    expect(panel.groups.primary.tabs.map((x) => x.key)).toEqual([tabKey(changes), tabKey(agentB)]);
    expect(panel.groups.primary.active).toBe(tabKey(agentB));

    // 切到 Full View：压入聚焦栈，右侧面板切回 MRU 上一个工具标签（changes）而不清空工作台。
    focusSubagentInMain(root, "ag-b");
    expect(useUi.getState().focusedAgents[root]).toEqual(["ag-b"]);
    panel = selectSessionPanel(usePanel.getState(), root);
    expect(panel.groups.primary.active).toBe(tabKey(changes));

    // 返回主会话：清空聚焦栈，保持右侧面板当前标签不变而不打开侧栏子代理标签。
    clearSubagentFocus(root);
    expect(useUi.getState().focusedAgents[root]).toBeUndefined();
    panel = selectSessionPanel(usePanel.getState(), root);
    expect(panel.groups.primary.active).toBe(tabKey(changes));

    // 多层聚焦支持逐层返回。
    focusSubagentInMain(root, "ag-a");
    focusSubagentInMain(root, "ag-b");
    expect(useUi.getState().focusedAgents[root]).toEqual(["ag-a", "ag-b"]);
    popSubagentFocus(root);
    expect(useUi.getState().focusedAgents[root]).toEqual(["ag-a"]);
    popSubagentFocus(root);
    expect(useUi.getState().focusedAgents[root]).toBeUndefined();
  });

  it("Full View 兄弟切换原地替换不加深栈，且按状态优先级循环", () => {
    const root = "root-siblings";
    const baseInfo: SessionInfo = {
      id: root,
      title: "Root",
      model: "m",
      permission: "workspace",
      engine: "standard",
      autonomy: "default",
      plan_active: false,
      fast_mode: false,
      engine_locked: false,
      cwd: "/tmp",
      created_at_ms: 1,
      updated_at_ms: 1,
    };
    const mk = (id: string, status: AgentInfo["status"], updated: number): AgentInfo => ({
      id,
      parent_id: root,
      title: id,
      model: "m",
      cwd: "/tmp",
      status,
      created_at_ms: 1,
      updated_at_ms: updated,
    });
    const view = createView(baseInfo);
    view.agents = {
      "ag-done": mk("ag-done", "completed", 300),
      "ag-run": mk("ag-run", "running", 100),
      "ag-fail": mk("ag-fail", "failed", 200),
    };
    useTranscript.setState({ bySession: { [root]: view } });
    clearSubagentFocus(root);

    // 统一排序：Running → Failed → Completed。
    expect(sortSubagents(Object.values(view.agents)).map((a) => a.id)).toEqual([
      "ag-run",
      "ag-fail",
      "ag-done",
    ]);

    focusSubagentInMain(root, "ag-run");
    expect(useUi.getState().focusedAgents[root]).toEqual(["ag-run"]);

    // 同级替换保持栈深为 1。
    switchFocusedSubagent(root, "ag-fail");
    expect(useUi.getState().focusedAgents[root]).toEqual(["ag-fail"]);

    // Alt+] 顺时针循环，Alt+[ 逆时针回退。
    expect(cycleFocusedSubagent(root, 1)).toBe(true);
    expect(useUi.getState().focusedAgents[root]).toEqual(["ag-done"]);
    expect(cycleFocusedSubagent(root, 1)).toBe(true);
    expect(useUi.getState().focusedAgents[root]).toEqual(["ag-run"]);
    expect(cycleFocusedSubagent(root, -1)).toBe(true);
    expect(useUi.getState().focusedAgents[root]).toEqual(["ag-done"]);

    // 对话流中点同父兄弟走原地替换，点非兄弟（嵌套下级）才压栈。
    navigateToSubagent(root, "ag-fail");
    expect(useUi.getState().focusedAgents[root]).toEqual(["ag-fail"]);
    navigateToSubagent(root, "ag-nested");
    expect(useUi.getState().focusedAgents[root]).toEqual(["ag-fail", "ag-nested"]);

    clearSubagentFocus(root);
    useTranscript.setState({ bySession: {} });
  });
});
