import { toast } from "sonner";
import { create } from "zustand";
import { formatBytes } from "@/lib/format";
import { t } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type { ConfigAction, ConfigReply, StorageReport } from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { deleteSessions } from "@/store/lifecycle";
import { bytes, type Operation, total } from "./model";

// 短时间切换设置页或关闭再打开时复用同一份统计，不持久化会话信息。
const lifetime = 5 * 60_000;
type StorageState = {
  report?: StorageReport;
  policy: string;
  expires: number;
  scanning: boolean;
  updating: boolean;
  error: string;
};

export const useStorage = create<StorageState>()(() => ({
  report: undefined,
  policy: "",
  expires: 0,
  scanning: false,
  updating: false,
  error: "",
}));

function manage(action: ConfigAction) {
  return rpc.call<ConfigReply>("config/manage", action);
}

function failure(error: unknown) {
  return t("storage.failed", { error: error instanceof Error ? error.message : String(error) });
}

function withoutDeleted(report: StorageReport, ids: Set<string>): StorageReport {
  if (!ids.size) return report;
  const sessions = report.sessions.filter((s) => !ids.has(s.id));
  if (sessions.length === report.sessions.length) return report;
  const samples = report.samples.slice();
  const last = samples.length - 1;
  if (last >= 0) {
    samples[last] = { ...samples[last], bytes: sessions.reduce((sum, s) => sum + total(s), 0) };
  }
  return { ...report, sessions, samples };
}

// 在检查引用期间也允许删除；晚到的统计响应不能重新插入已删除的行。
let deletedDuringScan: Set<string> | undefined;
function removeSessions(ids: string[]) {
  for (const id of ids) deletedDuringScan?.add(id);
  const { report } = useStorage.getState();
  if (report) useStorage.setState({ report: withoutDeleted(report, new Set(ids)) });
}

rpc.on("session/status_updated", (status) => {
  if (status.state === "deleted") removeSessions([status.session_id]);
});
useConnection.subscribe(({ status }, previous) => {
  if (status !== previous.status && status !== "online") {
    deletedDuringScan = undefined;
    useStorage.setState(useStorage.getInitialState());
  }
});

export async function scanStorage(policy: string, force = false) {
  const state = useStorage.getState();
  if (state.scanning || state.updating) return;
  if (!force && state.policy === policy && Date.now() < state.expires) return;
  const deleted = new Set<string>();
  deletedDuringScan = deleted;
  useStorage.setState({ scanning: true, error: "", expires: 0 });
  const unsubscribe = rpc.on("storage/usage", (usage) => {
    if (deletedDuringScan === deleted)
      useStorage.setState({ report: withoutDeleted(usage, deleted) });
  });
  try {
    const reply = await manage({ action: "session_storage" });
    if (deletedDuringScan !== deleted) return;
    if (reply.kind !== "maintenance" || !reply.data.storage)
      throw new Error(t("ss.maint_bad_reply"));
    useStorage.setState({
      report: withoutDeleted(reply.data.storage, deleted),
      policy,
      expires: Date.now() + lifetime,
    });
  } catch (e) {
    if (deletedDuringScan === deleted) useStorage.setState({ error: failure(e) });
  } finally {
    unsubscribe();
    if (deletedDuringScan === deleted) {
      deletedDuringScan = undefined;
      useStorage.setState({ scanning: false });
    }
  }
}

export async function applyStorage(op: Operation) {
  const state = useStorage.getState();
  if (state.updating || (state.scanning && op.type !== "delete")) return;
  useStorage.setState({ updating: true, error: "" });
  try {
    switch (op.type) {
      case "delete": {
        const removed = await deleteSessions(
          op.items.map((item) => item.id),
          { worktreeAction: "keep", refresh: false },
        );
        removeSessions(removed);
        const failed = op.items.length - removed.length;
        if (failed) toast.error(t("storage.not_deleted", { ok: removed.length, failed }));
        else toast.success(t("storage.deleted", { n: removed.length }));
        return;
      }
      case "protect": {
        const reply = await manage({
          action: "protect_storage",
          session_id: op.item.id,
          protected: !op.item.protected,
        });
        if (reply.kind !== "updated") throw new Error(t("ss.maint_bad_reply"));
        const { report } = useStorage.getState();
        if (!report) return;
        const sessions = report.sessions.map((s) =>
          s.id === op.item.id ? { ...s, protected: !op.item.protected } : s,
        );
        useStorage.setState({ report: { ...report, sessions } });
        // 已保护会话未参与候选检查，取消保护后才需要补算。
        if (!op.item.protected || !report.enabled) return;
        break;
      }
      case "clean": {
        const reply = await manage({
          action: "clean_storage",
          tokens: op.groups.map((g) => g.token),
        });
        if (reply.kind !== "maintenance" || !reply.data.applied)
          throw new Error(t("ss.maint_bad_reply"));
        const actual = formatBytes(reply.data.bytes);
        if (reply.data.bytes !== bytes(op.groups))
          toast.warning(t("storage.partial", { bytes: actual }));
        else toast.success(t("ss.maint_done", { n: reply.data.removed.length, bytes: actual }));
        break;
      }
    }
  } catch (e) {
    useStorage.setState({ error: failure(e) });
    return;
  } finally {
    useStorage.setState({ updating: false });
  }
  await scanStorage(state.policy, true);
}
