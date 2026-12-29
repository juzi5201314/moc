import { memo, useEffect, useState } from "react";
import Markdown, { type Components } from "react-markdown";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Progress } from "@/components/ui/progress";
import { useT } from "@/lib/i18n";
import { formatBytes } from "@/lib/utils";
import {
  fetchReleaseNotes,
  type UpdateStatus,
  updateLabel,
  updatePercent,
  useUpdates,
  versionTag,
} from "@/store/updates";

// 发布说明来自远端，不能复用会触发本地文件、附件或 Widget 的对话渲染器。
const components: Components = {
  a: ({ href, children }) =>
    href?.startsWith("https://") ? (
      <a href={href} target="_blank" rel="noopener noreferrer">
        {children}
      </a>
    ) : (
      children
    ),
  img: () => null,
};

const Changelog = memo(function Changelog({ target }: { target: string }) {
  const t = useT();
  const [notes, setNotes] = useState<Awaited<ReturnType<typeof fetchReleaseNotes>> | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    void fetchReleaseNotes(controller.signal).then(
      (result) => {
        if (!controller.signal.aborted) setNotes(result);
      },
      () => {
        if (!controller.signal.aborted) setNotes([]);
      },
    );
    return () => controller.abort();
  }, []);
  return (
    <section className="flex min-h-0 flex-col gap-2">
      <h3 className="text-ui font-medium">{t("up.notes")}</h3>
      <div className="flex max-h-[38dvh] min-h-0 flex-col gap-3 overflow-y-auto overscroll-contain text-ui">
        {notes === null && <span className="text-muted-foreground">{t("up.loading")}</span>}
        {notes?.length === 0 && (
          <span className="text-muted-foreground">{t("up.notes_error")}</span>
        )}
        {notes?.map(({ tag, body }) => (
          <div key={tag} className="flex flex-col gap-1.5">
            {notes.length > 1 && (
              <span className="text-xs font-medium text-muted-foreground">{versionTag(tag)}</span>
            )}
            {body.trim() ? (
              <div className="moc-prose wrap-anywhere">
                <Markdown skipHtml components={components}>
                  {body}
                </Markdown>
              </div>
            ) : (
              <a
                className="text-brand hover:underline"
                href={`https://github.com/juzi5201314/moc/releases/tag/${encodeURIComponent(tag || target)}`}
                target="_blank"
                rel="noopener noreferrer"
              >
                {t("up.release")}
              </a>
            )}
          </div>
        ))}
      </div>
    </section>
  );
});

function Download({ status }: { status: UpdateStatus }) {
  const t = useT();
  const percent = updatePercent(status);
  return (
    <div className="flex flex-col gap-2 text-ui tabular-nums">
      <div className="flex justify-between">
        <span>{t("up.downloading")}</span>
        {percent !== null && <span>{percent}%</span>}
      </div>
      <Progress value={percent} aria-label={t("up.downloading")} />
      <div className="flex flex-wrap justify-between gap-1 text-xs text-muted-foreground">
        <span>
          {formatBytes(status.downloaded)}
          {status.total ? ` / ${formatBytes(status.total)}` : null}
        </span>
        <span>{formatBytes(status.bytesPerSecond)}/s</span>
      </div>
    </div>
  );
}

function Restart({ status, target }: { status: UpdateStatus; target: string }) {
  const t = useT();
  const { act, connected, pending } = useUpdates();
  const { active, jobs, terminals } = status;
  const [confirmed, setConfirmed] = useState<string | null>(null);
  const risk = jobs || terminals ? `${jobs}:${terminals}` : null;
  const confirm = risk !== null && risk !== confirmed;
  return (
    <>
      <div className="flex flex-col gap-2 text-ui">
        <p>{t(active ? "up.active" : "up.later_hint", { count: active })}</p>
        {risk && <p className="text-warn">{t("up.stop_hint", { jobs, terminals })}</p>}
      </div>
      <DialogFooter>
        <Button variant="ghost" onClick={() => useUpdates.getState().setOpen(false)}>
          {t("up.later")}
        </Button>
        <Button
          variant={risk && !confirm ? "destructive" : "default"}
          disabled={!connected || active > 0 || !!pending}
          onClick={() => {
            if (confirm) setConfirmed(risk);
            else void act({ action: "restart", target, jobs, terminals });
          }}
        >
          {t(risk && !confirm ? "up.confirm" : "up.apply")}
        </Button>
      </DialogFooter>
    </>
  );
}

export default function UpdateDialog() {
  const t = useT();
  const { status, connected, pending, open, setOpen, act, failure } = useUpdates();
  if (!status) return null;
  const { phase, target, total, restarting } = status;
  const checking = pending === "check" || phase === "checking";
  const transferring = phase === "downloading" || phase === "verifying" || phase === "installing";
  const ready = phase === "ready";
  const error = failure ?? status.error;
  let title = t("up.check");
  if (target)
    title = ready ? t("up.installed", { tag: versionTag(target) }) : `moc ${versionTag(target)}`;
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent className="max-h-[90dvh] overflow-y-auto">
        <DialogHeader className="min-w-0 pr-6">
          <DialogTitle className="wrap-anywhere">{title}</DialogTitle>
          <DialogDescription>
            {t("up.current", { tag: versionTag(status.current) })}
            {total && !ready ? ` · ${formatBytes(total)}` : null}
          </DialogDescription>
        </DialogHeader>
        {target && !ready && <Changelog key={target} target={target} />}
        {error && (
          <p role="alert" className="wrap-anywhere text-ui text-destructive">
            {error}
          </p>
        )}
        {restarting ? (
          <p role="status" className="text-ui">
            {t("up.reconnecting")}
          </p>
        ) : ready && target ? (
          <Restart status={status} target={target} />
        ) : (
          <>
            {checking ? (
              <p role="status" className="text-ui">
                {t("up.checking")}
              </p>
            ) : transferring ? (
              phase === "downloading" ? (
                <Download status={status} />
              ) : (
                <p role="status" className="text-ui">
                  {updateLabel(status)}
                </p>
              )
            ) : !target && !error ? (
              <p role="status" className="text-ui">
                {t("up.latest")}
              </p>
            ) : null}
            <DialogFooter>
              <Button variant="ghost" onClick={() => setOpen(false)}>
                {t(transferring ? "up.hide" : target ? "up.later" : "common.close")}
              </Button>
              {!transferring && !checking && (target || error) && (
                <Button
                  disabled={!connected || !!pending}
                  onClick={() =>
                    void act(target ? { action: "install", target } : { action: "check" })
                  }
                >
                  {t(phase === "failed" || !target ? "common.retry" : "up.install")}
                </Button>
              )}
            </DialogFooter>
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
