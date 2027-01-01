import { toast } from "sonner";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import type { SwarmCleanupAction, WorktreeEntry } from "@/protocol/types";
import { useTabs } from "@/store/tabs";
import { useUi } from "@/store/ui";
import { formatWorktreeBytes, useWorktrees } from "@/store/worktrees";

const labels: Partial<Record<string, import("@/lib/i18n").MsgKey>> = {
  preparing: "wt.swarm_preparing",
  active: "wt.swarm_active",
  resumable: "wt.swarm_resumable",
  checking: "wt.swarm_checking",
  claimed: "wt.swarm_claimed",
  closing: "wt.swarm_closing",
  leftover: "wt.swarm_leftover",
  removing: "wt.swarm_removing",
  ready: "wt.swarm_ready",
  skipped: "wt.swarm_skipped",
  failed: "wt.swarm_failed",
  success: "wt.swarm_success",
};

function retained(row: WorktreeEntry) {
  return row.swarm?.state === "leftover" || row.swarm?.state === "removing";
}

export function SwarmTreeNotice({ sessionId }: { sessionId: string }) {
  const t = useT();
  const entries = useWorktrees((s) => s.overview?.worktrees);
  const rows = entries?.filter(
    (row) => row.swarm?.session_id === sessionId && !row.swarm.transferred && retained(row),
  );
  if (!rows?.length) return null;
  return (
    <div className="flex items-center justify-between gap-3 px-4 py-1.5 text-xs text-warn">
      <span>
        {t("wt.swarm_left", {
          n: rows.length,
          size: formatWorktreeBytes(rows.reduce((total, row) => total + row.disk_bytes, 0)),
        })}
      </span>
      <Button
        size="sm"
        variant="ghost"
        onClick={() => useUi.getState().set({ worktrees: { open: true } })}
      >
        {t("wt.swarm_manage")}
      </Button>
    </div>
  );
}

export function SwarmWorktrees({ entries }: { entries: WorktreeEntry[] }) {
  const t = useT();
  const label = (key: string) => {
    const name = labels[key];
    return name ? t(name) : key;
  };
  const sessionId = useTabs((s) => s.active);
  const busy = useWorktrees((s) => s.sweeping);
  const sweep = useWorktrees((s) => s.sweep);
  const result = sweep?.sessionId === sessionId ? sweep?.result : null;
  const rows = entries.filter((e) => e.swarm);
  if (!rows.length && !result) return null;
  const mine = rows.filter(
    (row) => row.swarm?.session_id === sessionId && !row.swarm?.transferred && retained(row),
  );
  const run = async (action: SwarmCleanupAction, ids: string[]) => {
    if (!sessionId) return;
    try {
      await useWorktrees.getState().swarmCleanup(sessionId, action, ids);
    } catch (error) {
      toast.error(
        t("wt.action_failed", { error: error instanceof Error ? error.message : String(error) }),
      );
    }
  };
  return (
    <section className="mb-3 flex flex-col gap-2 text-ui" aria-label="Swarm">
      <div className="flex items-center justify-between gap-2">
        <span className="font-medium">Swarm · {rows.length}</span>
        {mine.length > 0 && !result?.token && (
          <Button
            variant="destructive"
            size="sm"
            disabled={busy}
            onClick={() =>
              void run(
                "preview",
                mine.map((row) => row.id),
              )
            }
          >
            {t("wt.swarm_all")}
          </Button>
        )}
      </div>
      {result && (
        <Alert variant={result.token ? "destructive" : "default"}>
          <AlertDescription className="flex flex-col gap-2">
            {result.token && <p>{t("wt.swarm_danger")}</p>}
            {result.items.map((item) => (
              <div className="flex flex-col gap-1 break-all text-xs" key={item.id}>
                <span className="font-medium">
                  {item.task || item.id} · {label(item.status)} {item.reason}
                </span>
                {result.token && (
                  <span>
                    {item.path} · {formatWorktreeBytes(item.disk_bytes)} ·{" "}
                    {item.branch || "detached"}
                  </span>
                )}
                {item.changes.length > 0 && <code>{item.changes.join(", ")}</code>}
              </div>
            ))}
            <div className="flex flex-wrap gap-2">
              <Button
                size="sm"
                variant="secondary"
                onClick={() => useWorktrees.getState().dismissSweep()}
              >
                {result.token ? t("common.cancel") : t("common.close")}
              </Button>
              {result.token && sweep && (
                <Button
                  size="sm"
                  variant="destructive"
                  disabled={busy}
                  onClick={() => void run("confirm", sweep.ids)}
                >
                  {t("wt.swarm_discard")}
                </Button>
              )}
            </div>
          </AlertDescription>
        </Alert>
      )}
      {rows.map((entry) => {
        const owner = entry.swarm;
        if (!owner) return null;
        const canManage =
          sessionId && (owner.transferred || owner.session_id === sessionId) && retained(entry);
        return (
          <div className="flex flex-col gap-1.5 rounded-xl bg-code p-3" key={entry.id}>
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-medium">{owner.task}</span>
              <Badge variant="secondary">{label(owner.state)}</Badge>
              <span className="text-xs text-muted-foreground">
                {entry.branch || "detached"} · {formatWorktreeBytes(entry.disk_bytes)}
              </span>
            </div>
            <span className="break-all font-mono text-xs text-muted-foreground">{entry.path}</span>
            {entry.cleanup_error && <p className="text-xs text-warn">{entry.cleanup_error}</p>}
            {canManage && !result?.token && (
              <div className="flex flex-wrap gap-1">
                {owner.state === "leftover" && (
                  <Button
                    variant="ghost"
                    size="sm"
                    disabled={busy}
                    onClick={() => void run(entry.kept ? "unkeep" : "keep", [entry.id])}
                  >
                    {entry.kept ? t("wt.resume_gc") : t("wt.keep_tree")}
                  </Button>
                )}
                <Button
                  variant="ghost"
                  size="sm"
                  disabled={busy || entry.kept}
                  onClick={() => void run("recheck", [entry.id])}
                >
                  {t("wt.swarm_recheck")}
                </Button>
                {owner.state === "leftover" && (
                  <Button
                    variant="destructive"
                    size="sm"
                    disabled={busy || entry.kept}
                    onClick={() => void run("preview", [entry.id])}
                  >
                    {t("wt.swarm_preview")}
                  </Button>
                )}
              </div>
            )}
          </div>
        );
      })}
    </section>
  );
}
