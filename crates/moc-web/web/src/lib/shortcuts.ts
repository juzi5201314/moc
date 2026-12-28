// 全局快捷键。Alt 组合用 event.code 判断：macOS 上 Option 会改写 event.key。
// 与 TUI 同义的功能必须用 TUI 的同一个键；浏览器保留、拦不住的键（Ctrl+N/T/W/Tab）
// 用 Alt 替代（如 Alt W 关标签、Alt Shift T 重开最近关闭标签、Alt 1-9 切标签）。
// Esc 由 composer 和各浮层自己处理。
// 键位表同时供设置页「快捷键」分区展示，改动只需改这一处。

import { useEffect } from "react";
import { toast } from "sonner";
import { type MsgKey, t } from "@/lib/i18n";
import { LEVEL_LABEL, NEXT_LEVEL } from "@/lib/tool-view";
import type { SessionEngine } from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { useLayout } from "@/store/layout";
import { createQuickSession, setSessionEngine, togglePlanMode } from "@/store/lifecycle";
import { getActiveTab, selectSessionPanel, usePanel } from "@/store/panel";
import {
  cycleFocusedSubagent,
  requestClosePanelTab,
  toggleTerminalShortcut,
} from "@/store/panel-actions";
import { usePrefs } from "@/store/prefs";
import { useTabs } from "@/store/tabs";
import { useTranscript } from "@/store/transcript";
import { openSettings, requestComposerFocus, useUi } from "@/store/ui";

export const SHORTCUTS: { keys: string; label: MsgKey }[] = [
  { keys: "Ctrl K", label: "keys.palette" },
  { keys: "Ctrl P", label: "keys.quick_open" },
  { keys: "Alt N", label: "keys.new" },
  { keys: "Ctrl B", label: "keys.sidebar" },
  { keys: "Alt O", label: "keys.overview" },
  { keys: "Alt R", label: "keys.inspector" },
  { keys: "Ctrl `", label: "keys.terminal" },
  { keys: "Alt W", label: "keys.close_tab" },
  { keys: "Alt Shift T", label: "keys.reopen_tab" },
  { keys: "Alt 1-9", label: "keys.switch_tab" },
  { keys: "Alt [ / ]", label: "keys.switch_subagent" },
  { keys: "Alt P", label: "keys.model" },
  { keys: "Alt M", label: "keys.engine" },
  { keys: "Alt J", label: "keys.plan" },
  { keys: "Ctrl O", label: "keys.detail" },
  { keys: "Ctrl /", label: "keys.help" },
  { keys: "Enter", label: "keys.send" },
  { keys: "Ctrl Enter", label: "keys.queue" },
  { keys: "Shift/Alt Enter", label: "keys.newline" },
  { keys: "↑ / ↓", label: "keys.input_history" },
];

/** 「Enter 排队」开启后，Enter 与 Ctrl+Enter 在运行中的含义互换，快捷键列表随之改写说明。 */
export function shortcutLabel(label: MsgKey, queueOnEnter: boolean): MsgKey {
  if (!queueOnEnter) return label;
  if (label === "keys.send") return "keys.send_queue";
  return label === "keys.queue" ? "keys.send_active" : label;
}

const ENGINE_CYCLE: SessionEngine[] = ["standard", "ptc", "clm_experimental"];
const ENGINE_LABEL: Record<SessionEngine, MsgKey> = {
  standard: "engine.standard",
  ptc: "engine.ptc",
  clm_experimental: "engine.clm",
};
// 引擎与特性 flag 的对应（与 core 的 flag_for_engine 同一张事实）。
const ENGINE_FLAG: Partial<Record<SessionEngine, string>> = {
  ptc: "ptc",
  clm_experimental: "clm",
};

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function activeSessionId(): string {
  return useTabs.getState().active ?? "draft-session";
}

function activeView() {
  const active = useTabs.getState().active;
  const view = active ? useTranscript.getState().bySession[active] : undefined;
  return active && view && !view.readOnly ? { id: active, view } : null;
}

/** 切换会话引擎；引擎已锁定时只提示。`/clm-experimental` 与循环切换共用。 */
export function applySessionEngine(sessionId: string, engine: SessionEngine): void {
  const view = useTranscript.getState().bySession[sessionId];
  if (view?.info.engine_locked) {
    toast(t("sc.engine_locked"));
    return;
  }
  void setSessionEngine(sessionId, engine)
    .then(() => toast(t("sc.engine_set", { label: t(ENGINE_LABEL[engine]) })))
    .catch((error) => toast.error(t("sc.switch_failed", { error: errorText(error) })));
}

/** 循环到下一个特性可用的引擎；flag 关闭的引擎跳过（与 TUI `/engine` 一致）。 */
export function cycleSessionEngine(sessionId: string): void {
  const features = useConnection.getState().config?.features;
  const allowed = ENGINE_CYCLE.filter(
    (engine) => !ENGINE_FLAG[engine] || features?.[ENGINE_FLAG[engine]] !== false,
  );
  const engine = useTranscript.getState().bySession[sessionId]?.info.engine;
  const index = allowed.indexOf(engine ?? "standard");
  applySessionEngine(sessionId, allowed[(index + 1) % allowed.length] ?? "standard");
}

function cycleEngine(): void {
  const target = activeView();
  if (target) cycleSessionEngine(target.id);
}

export function cyclePlan(): void {
  const target = activeView();
  if (!target) return;
  const next = !target.view.info.plan_active;
  togglePlanMode(target.id, next)
    .then(() => toast(next ? t("slash.plan_on") : t("slash.plan_off")))
    .catch((error) => toast.error(t("sc.switch_failed", { error: errorText(error) })));
}

/** 返回 true 表示已处理（调用方 preventDefault）。 */
function handleAlt(code: string): boolean {
  if (/^Digit[1-9]$/.test(code)) {
    const sid = activeSessionId();
    const panel = selectSessionPanel(usePanel.getState(), sid);
    if (!panel.open) return false;
    usePanel.getState().activateTabByIndex(sid, Number(code.slice(5)) - 1);
    return true;
  }
  switch (code) {
    case "KeyN": {
      const active = useTabs.getState().active;
      const cwd = active ? useTranscript.getState().bySession[active]?.info.cwd : undefined;
      createQuickSession(cwd);
      requestComposerFocus();
      return true;
    }
    case "KeyO": {
      const sid = activeSessionId();
      if (sid === "draft-session") return false;
      const ui = useUi.getState();
      ui.set({ overviewOpen: !ui.overviewOpen });
      return true;
    }
    case "KeyR":
      usePanel.getState().toggleOpen(activeSessionId());
      return true;
    case "KeyW": {
      const sid = activeSessionId();
      const panel = selectSessionPanel(usePanel.getState(), sid);
      if (!panel.open) return false;
      if (panel.groups[panel.focusedGroup].launcher) {
        usePanel.getState().closeLauncher(sid, panel.focusedGroup);
        return true;
      }
      const tab = getActiveTab(panel);
      if (!tab) return false;
      requestClosePanelTab(sid, tab.key);
      return true;
    }
    case "BracketLeft": {
      const sid = activeSessionId();
      const panel = selectSessionPanel(usePanel.getState(), sid);
      if (!(panel.open && panel.maximized) && cycleFocusedSubagent(sid, -1)) return true;
      if (!panel.open) return false;
      usePanel.getState().cycleTab(sid, -1);
      return true;
    }
    case "BracketRight": {
      const sid = activeSessionId();
      const panel = selectSessionPanel(usePanel.getState(), sid);
      if (!(panel.open && panel.maximized) && cycleFocusedSubagent(sid, 1)) return true;
      if (!panel.open) return false;
      usePanel.getState().cycleTab(sid, 1);
      return true;
    }
    case "KeyP": {
      const target = activeView();
      if (target) useUi.getState().set({ modelPicker: target.id });
      return true;
    }
    case "KeyM":
      cycleEngine();
      return true;
    case "KeyJ":
      cyclePlan();
      return true;
    default:
      return false;
  }
}

function handleAltShift(code: string): boolean {
  if (code === "KeyT") {
    const sid = activeSessionId();
    return usePanel.getState().reopenClosedTab(sid) !== null;
  }
  return false;
}

function handleCtrl(code: string): boolean {
  switch (code) {
    case "KeyK": {
      const ui = useUi.getState();
      ui.set({ palette: !ui.palette });
      return true;
    }
    case "KeyP": {
      const ui = useUi.getState();
      ui.set({ quickOpen: !ui.quickOpen });
      return true;
    }
    case "KeyB":
      useLayout.getState().toggleSidebar();
      return true;
    case "Backquote":
      void toggleTerminalShortcut(activeSessionId());
      return true;
    case "Slash":
      openSettings("shortcuts");
      return true;
    case "KeyO": {
      const toolDetail = NEXT_LEVEL[usePrefs.getState().toolDetail];
      usePrefs.getState().set({ toolDetail });
      toast(t("sc.tool_level", { label: t(LEVEL_LABEL[toolDetail]) }));
      return true;
    }
    default:
      return false;
  }
}

export function useGlobalShortcuts(): void {
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.repeat) return;
      const ctrl = event.ctrlKey || event.metaKey;
      let handled = false;
      if (event.altKey && event.shiftKey && !ctrl) handled = handleAltShift(event.code);
      else if (event.altKey && !ctrl && !event.shiftKey) handled = handleAlt(event.code);
      else if (ctrl && !event.altKey && !event.shiftKey) handled = handleCtrl(event.code);
      if (handled) event.preventDefault();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);
}
