import { useEffect, useState } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { useConnection } from "@/store/connection";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";
import { formatWorktreeBytes, useWorktrees } from "@/store/worktrees";
import { SwarmTreeNotice } from "./swarm-worktrees";

const checkInterval = 5 * 60 * 1000;

export function WorktreeNotice({ sessionId }: { sessionId: string }) {
  const t = useT();
  const online = useConnection((state) => state.status === "online");
  const running = useTranscript((state) => Boolean(state.bySession[sessionId]?.running));
  const tree = useTranscript((state) => state.bySession[sessionId]?.info.worktree);
  const overview = useWorktrees((state) => state.overview);
  const [busy, setBusy] = useState(false);
  const warnings = overview?.warnings;
  const entry = overview?.worktrees?.find((row) => row.id === tree?.id);

  useEffect(() => {
    if (!sessionId || !online || running) return;
    const refresh = () => {
      if (!document.hidden) void useWorktrees.getState().checkOverview();
    };
    const initial = window.setTimeout(refresh, 500);
    const interval = window.setInterval(refresh, checkInterval);
    window.addEventListener("focus", refresh);
    return () => {
      window.clearTimeout(initial);
      window.clearInterval(interval);
      window.removeEventListener("focus", refresh);
    };
  }, [online, running, sessionId]);

  useEffect(() => {
    if (!warnings?.last_gc_ms || Date.now() - warnings.last_gc_ms > checkInterval) return;
    const key = "moc.worktree.lastGc";
    if (Number(sessionStorage.getItem(key)) >= warnings.last_gc_ms) return;
    sessionStorage.setItem(key, String(warnings.last_gc_ms));
    toast.success(
      t("wt.gc_done", {
        cleaned: warnings.last_gc_count ?? 0,
        freed: formatWorktreeBytes(warnings.last_gc_bytes ?? 0),
      }),
    );
  }, [warnings, t]);

  if (
    online &&
    overview?.worktrees?.some(
      (e) =>
        e.swarm?.session_id === sessionId &&
        !e.swarm.transferred &&
        ["leftover", "removing"].includes(e.swarm.state),
    )
  ) {
    return <SwarmTreeNotice sessionId={sessionId} />;
  }
  if (!online || !warnings || (tree && tree.status !== "active" && tree.status !== "detached_main"))
    return null;
  const current =
    tree?.status === "active" && entry && !entry.kept && (entry.merged || entry.cleanup_error)
      ? entry
      : null;
  const pressure = warnings.disk_exceeded || warnings.repo_count_exceeded;
  const attention = warnings.attention_count ?? 0;
  if (!current && !pressure && !attention) return null;

  async function run(action: () => Promise<unknown>) {
    if (busy) return;
    setBusy(true);
    try {
      await action();
    } catch (err) {
      toast.error(
        t("wt.action_failed", { error: err instanceof Error ? err.message : String(err) }),
      );
    } finally {
      setBusy(false);
    }
  }

  const release = async () => {
    const store = useWorktrees.getState();
    if (current) {
      const result = await store.cleanSessionWorktree(sessionId);
      toast.success(result.shared_remaining ? t("wt.shared") : t("wt.cleaned_toast"));
    } else {
      const result = await store.runGc(undefined, true);
      const cleaned = result.removed_ids?.length ?? 0;
      if (cleaned)
        toast.success(t("wt.gc_done", { cleaned, freed: formatWorktreeBytes(result.freed_bytes) }));
      else toast.info(t("wt.gc_none"));
    }
  };

  let text = t("wt.attention", { n: attention });
  if (current) {
    text =
      current.cleanup_error ??
      (current.can_release && current.auto_gc
        ? t("wt.after_merge", { size: formatWorktreeBytes(current.disk_bytes) })
        : current.can_release
          ? t("wt.merged")
          : t("wt.merge_dirty"));
  } else if (pressure) {
    text = t("wt.pressure", {
      count: overview?.worktrees?.length ?? 0,
      size: formatWorktreeBytes(warnings.total_disk_bytes),
    });
  }
  return (
    <div
      role="status"
      className="mx-auto flex w-full max-w-[46rem] flex-wrap items-center gap-2 rounded-xl bg-accent/60 px-3.5 py-2 text-xs text-muted-foreground"
    >
      <span className="min-w-0 flex-1 basis-48 break-words">{text}</span>
      {(current
        ? current.can_release && (current.sessions?.length ?? 0) <= 1
        : warnings.cleanable_count > 0) && (
        <Button
          size="xs"
          variant="secondary"
          disabled={busy || running}
          onClick={() => void run(release)}
        >
          {current
            ? t("wt.release_now")
            : t("wt.release_safe", {
                n: warnings.cleanable_count,
                size: formatWorktreeBytes(warnings.cleanable_bytes ?? 0),
              })}
        </Button>
      )}
      {current && (
        <Button
          size="xs"
          variant="ghost"
          disabled={busy}
          onClick={() => void run(() => useWorktrees.getState().setKeep(current, true))}
        >
          {t("wt.keep_tree")}
        </Button>
      )}
      <Button
        size="xs"
        variant="ghost"
        onClick={() => useUi.getState().set({ worktrees: { open: true } })}
      >
        {t("wt.details")}
      </Button>
    </div>
  );
}
