import { ChevronLeftIcon } from "lucide-react";
import { useId, useState } from "react";
import { toast } from "sonner";
import { RoleModelPicker } from "@/components/chat/model-select-popover";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { useT } from "@/lib/i18n";
import { modelName } from "@/lib/models";
import { cn } from "@/lib/utils";
import type { SwarmMember } from "@/protocol/types";
import { BeeSprite, memberBeePose } from "./bees";
import type { BoardProps } from "./data";
import { parseMemberReason } from "./overview-parts";
import { MemberStatus } from "./roster";

function names(members: SwarmMember[]): Set<string> {
  return new Set(members.map((m) => m.name));
}

/** 选择与模型都只存在本地。没有明确提交时，关闭、重连和切换页面不会发控制请求。 */
export function Recovery({
  board,
  busy,
  commit,
  close,
}: Pick<BoardProps, "board" | "busy" | "commit"> & { close: () => void }) {
  const t = useT();
  const group = useId();
  const members = board.members.filter(
    (m) => m.session_id && m.status !== "killed" && (m.kind || m.suspended),
  );
  const bees = members.filter((m) => m.kind);
  const interrupted = members.filter((m) => m.suspended);
  const [version] = useState(board.summary.version);
  const [selected, setSelected] = useState(() => names(interrupted.length ? interrupted : bees));
  const [model, setModel] = useState("");
  const targets = members.filter((m) => selected.has(m.name));
  const retry = targets.filter((m) => m.suspended);
  const coordinator = targets.some((m) => !m.kind);
  const rearm = board.summary.paused && !interrupted.length;
  const stale = board.summary.version !== version || targets.length !== selected.size;
  const keep = t("sw.keep");

  const apply = async (resume: boolean) => {
    const chosen = model ? targets : retry;
    const ok = await commit({
      type: "batch",
      names: chosen.map((m) => m.name),
      model: model || null,
      resume,
    });
    if (ok) {
      toast.success(t(resume ? "sw.resuming" : "sw.staged"));
      close();
    }
  };

  return (
    <section className="flex min-h-0 flex-1 flex-col bg-background text-ui">
      {/* 顶栏：与右侧面板其他二级页齐平 */}
      <header className="flex h-10 shrink-0 items-center gap-2 border-b border-border-subtle px-3">
        <Button size="xs" variant="ghost" disabled={busy} onClick={close}>
          <ChevronLeftIcon data-icon="inline-start" />
          {t("sw.return")}
        </Button>
        <h3 className="min-w-0 flex-1 truncate text-ui font-medium text-foreground">
          {t("sw.recover_title")}
        </h3>
        <span className="shrink-0 font-mono text-2xs tabular-nums text-text-tertiary">
          {t("sw.revision", { version: board.summary.version })}
        </span>
      </header>

      {/* 可滚动成员选择区 */}
      <div className="min-h-0 flex-1 overflow-y-auto px-4 pt-3.5 pb-6">
        <div className="mx-auto flex w-full max-w-3xl flex-col gap-3">
          {board.error && (
            <Alert variant="destructive">
              <AlertDescription>{board.error}</AlertDescription>
            </Alert>
          )}
          <p className="text-xs leading-relaxed text-muted-foreground">{t("sw.batch_hint")}</p>
          <div className="flex flex-wrap items-center gap-1.5">
            {interrupted.length > 0 && (
              <Button size="xs" variant="secondary" onClick={() => setSelected(names(interrupted))}>
                {t("sw.select_failed")}
              </Button>
            )}
            {bees.length > 0 && (
              <Button size="xs" variant="secondary" onClick={() => setSelected(names(bees))}>
                {t("sw.bees")}
              </Button>
            )}
            <span className="ml-auto font-mono text-2xs tabular-nums text-text-tertiary">
              {t("sw.selection", { n: targets.length, failed: retry.length })}
            </span>
          </div>

          <fieldset disabled={busy || stale} className="flex min-w-0 flex-col gap-1.5">
            <legend className="sr-only">{t("sw.members")}</legend>
            {members.map((m) => {
              const checked = selected.has(m.name);
              return (
                <div
                  key={m.name}
                  className={cn(
                    "flex flex-col gap-1 rounded-xl px-3 py-2.5 transition-colors",
                    checked
                      ? "bg-card ring-1 ring-inset ring-border-subtle"
                      : "bg-code/70 hover:bg-code",
                  )}
                >
                  <label
                    htmlFor={`${group}-${m.name}`}
                    className="flex cursor-pointer items-center gap-2.5"
                  >
                    <Checkbox
                      id={`${group}-${m.name}`}
                      aria-label={`@${m.name}`}
                      checked={checked}
                      onCheckedChange={(val) =>
                        setSelected((previous) => {
                          const next = new Set(previous);
                          if (val === true) next.add(m.name);
                          else next.delete(m.name);
                          return next;
                        })
                      }
                    />
                    <BeeSprite name={m.name} pose={memberBeePose(m)} size="xs" />
                    <span className="min-w-0 flex-1 truncate font-medium text-foreground">
                      @{m.name}
                    </span>
                    <MemberStatus member={m} />
                  </label>
                  <div className="flex flex-wrap items-center gap-1.5 pl-7 font-mono text-2xs text-muted-foreground [overflow-wrap:anywhere]">
                    {m.kind ? (
                      <button
                        type="button"
                        className="min-w-0 truncate text-left transition-colors hover:text-brand hover:underline"
                        aria-label={t("sw.select_model", { model: m.model })}
                        title={t("sw.select_model", { model: m.model })}
                        onClick={() => setSelected(names(bees.filter((b) => b.model === m.model)))}
                      >
                        {modelName(m.model)}
                      </button>
                    ) : (
                      <span>{modelName(m.model)}</span>
                    )}
                    {m.next_model && (
                      <span className="text-text-tertiary">→ {modelName(m.next_model)}</span>
                    )}
                  </div>
                  {m.suspended && m.reason && (
                    <p
                      className="line-clamp-2 pl-7 text-xs text-warn [overflow-wrap:anywhere]"
                      title={m.reason}
                    >
                      {parseMemberReason(m.reason).headline}
                    </p>
                  )}
                </div>
              );
            })}
          </fieldset>
        </div>
      </div>

      {/* 吸底提交栏 */}
      <footer className="shrink-0 border-t border-border-subtle bg-background px-4 py-3">
        <div className="mx-auto flex w-full max-w-3xl flex-col gap-2.5">
          {stale ? (
            <p role="alert" className="text-xs text-warn">
              {t("sw.selection_changed")}
            </p>
          ) : (
            <>
              {targets.length > 0 && (
                <RoleModelPicker
                  ariaLabel={t("sw.manage")}
                  value={model}
                  displayLabel={model || keep}
                  disabled={busy}
                  specials={[{ value: "", label: keep, keywords: ["keep"] }]}
                  onChange={setModel}
                />
              )}
              {coordinator && model && <p className="text-xs text-warn">{t("sw.change_lead")}</p>}
              <div className="flex flex-wrap items-center justify-between gap-2">
                <p className="min-w-0 flex-1 text-2xs leading-relaxed text-text-tertiary">
                  {t("sw.billing")}
                </p>
                <div className="flex shrink-0 flex-wrap items-center gap-1.5">
                  {!coordinator && !!targets.length && (
                    <Button
                      size="sm"
                      variant="secondary"
                      disabled={!model || busy}
                      onClick={() => void apply(false)}
                    >
                      {t("sw.stage")}
                    </Button>
                  )}
                  {(!!interrupted.length || rearm) && (
                    <Button
                      size="sm"
                      variant="success"
                      disabled={busy || (!retry.length && !(rearm && !model))}
                      onClick={() => void apply(true)}
                    >
                      {rearm ? t("sw.resume_scheduler") : t("sw.resume_count", { n: retry.length })}
                    </Button>
                  )}
                </div>
              </div>
            </>
          )}
        </div>
      </footer>
    </section>
  );
}
