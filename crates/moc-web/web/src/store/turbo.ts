import { toast } from "sonner";
import { t } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type { TurboAction, TurboSummary, TurboViewResult } from "@/protocol/types.gen";
import { usePanel } from "./panel";
import { isSessionSyncing } from "./subscriptions";
import { useTranscript } from "./transcript";

export function openTurbo(sessionId: string) {
  usePanel.getState().openTab(sessionId, { kind: "turbo" }, { preview: false });
}

export async function turboDetail(sessionId: string, task: TurboSummary, candidate: string) {
  try {
    const result = await rpc.call<TurboViewResult>("turbo/view", {
      session_id: sessionId,
      candidate,
    });
    if (result.turbo?.task_id === task.task_id && result.turbo.version === task.version) {
      return result.detail ?? undefined;
    }
    toast(t("turbo.stale"));
  } catch (e) {
    toast.error(String(e));
  }
}

export async function controlTurbo(sessionId: string, task: TurboSummary, action: TurboAction) {
  const view = useTranscript.getState().bySession[sessionId];
  if (isSessionSyncing(sessionId) || view?.readOnly) return;
  if (view?.turbo?.task_id !== task.task_id || view.turbo.version !== task.version) {
    toast(t("turbo.stale"));
    return;
  }
  try {
    await rpc.call("turbo/control", {
      session_id: sessionId,
      task_id: task.task_id,
      version: task.version,
      action,
    });
  } catch (e) {
    toast.error(String(e));
  }
}
