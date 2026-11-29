// 工作区终端 PTY 元信息缓存：每个工作区（cwd）一份 PTY 列表。
// 终端标签的排序与激活由 store/panel.ts 按会话管理；xterm 实例按 terminal id 附着。

import { toast } from "sonner";
import { create } from "zustand";
import { t } from "@/lib/i18n";
import type { PtyInfo } from "@/lib/web-api";
import { createPty, deletePty, listPty } from "@/lib/web-api";
import { usePanel } from "./panel";
import { useTabs } from "./tabs";

export type TerminalsState = {
  /** workspace cwd → 该工作区的终端列表。 */
  byCwd: Record<string, { items: PtyInfo[] }>;
};

export const useTerminals = create<TerminalsState>()(() => ({ byCwd: {} }));

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** 拉取某工作区的终端列表。 */
export async function refreshTerminals(cwd: string, autoCreate = false): Promise<PtyInfo[]> {
  try {
    let items = await listPty(cwd);
    if (items.length === 0 && autoCreate) {
      items = [await createPty(cwd)];
    }
    useTerminals.setState((state) => ({
      byCwd: { ...state.byCwd, [cwd]: { items } },
    }));
    return items;
  } catch (error) {
    toast.error(t("term.list_failed", { error: errorText(error) }));
    return [];
  }
}

/** 新建 PTY 并写入缓存；打开终端标签由调用方完成。 */
export async function spawnTerminal(cwd: string): Promise<PtyInfo | null> {
  try {
    const item = await createPty(cwd);
    useTerminals.setState((state) => {
      const current = state.byCwd[cwd] ?? { items: [] };
      return {
        byCwd: {
          ...state.byCwd,
          [cwd]: { items: [...current.items, item] },
        },
      };
    });
    return item;
  } catch (error) {
    toast.error(t("term.create_failed", { error: errorText(error) }));
    return null;
  }
}

/** 终止 PTY 进程并从工作区列表移除。 */
export async function closeTerminal(cwd: string, id: number): Promise<void> {
  try {
    await deletePty(id);
  } catch (error) {
    toast.error(t("term.close_failed", { error: errorText(error) }));
  }
  useTerminals.setState((state) => {
    const current = state.byCwd[cwd];
    if (!current) return state;
    const items = current.items.filter((item) => item.id !== id);
    return {
      byCwd: {
        ...state.byCwd,
        [cwd]: { items },
      },
    };
  });
}

/** 文件树「在终端中打开」：新建 PTY 并在当前会话检查面板打开对应标签。 */
export async function openTerminal(cwd: string, sessionId?: string): Promise<void> {
  const item = await spawnTerminal(cwd);
  if (!item) return;
  const sid = sessionId ?? useTabs.getState().active ?? "draft-session";
  usePanel.getState().openTab(sid, { kind: "terminal", ptyId: item.id }, { preview: false });
}
