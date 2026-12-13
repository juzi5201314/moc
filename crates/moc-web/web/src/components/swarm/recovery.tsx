import { useId, useState } from "react";
import { toast } from "sonner";
import { RoleModelPicker } from "@/components/chat/model-select-popover";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { useT } from "@/lib/i18n";
import type { SwarmMember } from "@/protocol/types";
import type { BoardProps } from "./data";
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
    <section className="flex min-h-0 flex-1 flex-col gap-2 overflow-y-auto px-3 py-2 text-ui">
      <div className="flex items-center justify-between gap-2">
        <h3 className="font-medium">{t("sw.recover_title")}</h3>
        <Button size="xs" variant="ghost" disabled={busy} onClick={close}>
          {t("sw.return")}
        </Button>
      </div>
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
        <span className="ml-auto text-xs tabular-nums text-muted-foreground">
          {t("sw.selection", { n: targets.length, failed: retry.length })}
        </span>
      </div>
      <fieldset
        disabled={busy || stale}
        className="flex min-h-28 min-w-0 flex-1 flex-col gap-1 overflow-y-auto"
      >
        <legend className="sr-only">{t("sw.members")}</legend>
        {members.map((m) => (
          <div key={m.name} className="flex flex-col gap-1 rounded-lg bg-code px-2.5 py-2">
            <label
              htmlFor={`${group}-${m.name}`}
              className="flex cursor-pointer items-center gap-2"
            >
              <Checkbox
                id={`${group}-${m.name}`}
                aria-label={`@${m.name}`}
                checked={selected.has(m.name)}
                onCheckedChange={(checked) =>
                  setSelected((previous) => {
                    const next = new Set(previous);
                    if (checked === true) next.add(m.name);
                    else next.delete(m.name);
                    return next;
                  })
                }
              />
              <span className="min-w-0 flex-1 truncate">@{m.name}</span>
              <MemberStatus member={m} />
            </label>
            <div className="flex flex-wrap gap-1 pl-6 text-xs text-muted-foreground [overflow-wrap:anywhere]">
              {m.kind ? (
                <button
                  type="button"
                  className="min-w-0 truncate text-left hover:underline"
                  aria-label={t("sw.select_model", { model: m.model })}
                  title={t("sw.select_model", { model: m.model })}
                  onClick={() => setSelected(names(bees.filter((b) => b.model === m.model)))}
                >
                  {m.model}
                </button>
              ) : (
                m.model
              )}
              {m.next_model && <span>→ {m.next_model}</span>}
            </div>
            {m.suspended && m.reason && (
              <p
                className="line-clamp-2 pl-6 text-xs text-warn [overflow-wrap:anywhere]"
                title={m.reason}
              >
                {m.reason}
              </p>
            )}
          </div>
        ))}
      </fieldset>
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
          <p className="text-xs leading-relaxed text-muted-foreground">{t("sw.billing")}</p>
          <div className="flex flex-wrap justify-end gap-1.5">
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
        </>
      )}
    </section>
  );
}
