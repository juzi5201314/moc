import { ArrowUpRightIcon, CheckIcon, RotateCcwIcon } from "lucide-react";
import { useId, useState } from "react";
import { RoleModelPicker } from "@/components/chat/model-select-popover";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Textarea } from "@/components/ui/textarea";
import { type MsgKey, useT } from "@/lib/i18n";
import type { SwarmMember } from "@/protocol/types";
import { navigateToSubagent } from "@/store/panel-actions";
import { clearSubagentFocus } from "@/store/ui";
import { type BoardProps, isWorker } from "./data";

function Picker({
  label,
  model,
  disabled,
  onChange,
}: {
  label: string;
  model: string;
  disabled: boolean;
  onChange: (model: string) => void;
}) {
  const t = useT();
  const inherit = t("sw.inherit");
  return (
    <RoleModelPicker
      ariaLabel={label}
      value={model}
      disabled={disabled}
      displayLabel={model === "inherit" ? inherit : model}
      muted={model === "inherit"}
      specials={[{ value: "inherit", label: inherit, keywords: ["inherit"] }]}
      onChange={onChange}
    />
  );
}

export function memberState(m: SwarmMember) {
  if (m.status === "killed") return "killed";
  if (m.suspended) return "interrupted";
  if (m.reason === "waiting_for_user" || m.proposed_model) return "user";
  if (m.queued) return "queued";
  return m.status;
}

export function MemberStatus({ member }: { member: SwarmMember }) {
  const t = useT();
  const state = memberState(member);
  const highlight = state === "interrupted" || state === "user";
  return (
    <Badge variant={highlight ? "warn" : state === "working" ? "brand" : "secondary"}>
      {t(`sw.${state}`)}
    </Badge>
  );
}

function MemberRow({
  board,
  member: m,
  readOnly,
  busy,
  commit,
}: BoardProps & { member: SwarmMember }) {
  const t = useT();
  const [confirm, setConfirm] = useState(false);
  const pending = board.summary.phase === "pending";
  const editable =
    !readOnly && m.status !== "killed" && m.kind && board.summary.phase !== "planning";
  const root = board.summary.root_id;
  const enter = () => {
    if (!m.session_id) return;
    if (m.kind) navigateToSubagent(root, m.session_id);
    else clearSubagentFocus(root);
  };
  const source = t(`sw.${m.source}` as MsgKey);
  return (
    <article className="flex min-w-0 flex-col gap-2 py-3 text-ui [overflow-wrap:anywhere]">
      <header className="flex flex-wrap items-center gap-1.5">
        <strong className="font-medium">@{m.name}</strong>
        <span className="text-xs text-muted-foreground">
          {t(`sw.${m.kind ?? "coordinator"}`)}
          {m.group && ` · ${m.group}`}
        </span>
        {m.session_id && <MemberStatus member={m} />}
      </header>
      {m.brief && <p className="whitespace-pre-wrap leading-relaxed">{m.brief}</p>}
      {m.kind && (
        <dl className="grid grid-cols-[minmax(4rem,auto)_1fr] gap-x-2 gap-y-1 text-xs">
          {(
            [
              ["sw.writes", m.writes.join(", ") || "—"],
              ["sw.dependencies", m.dependencies],
              ["sw.acceptance", m.acceptance],
              ["sw.recruiter", m.recruiter && `@${m.recruiter}`],
              [
                "sw.channels",
                Array.from(new Set(["main", ...m.channels]))
                  .map((c) => `#${c}`)
                  .join(" "),
              ],
            ] as const
          ).map(
            ([label, value]) =>
              value && (
                <div key={label} className="contents">
                  <dt className="text-text-tertiary">{t(label)}</dt>
                  <dd className="whitespace-pre-wrap">{value}</dd>
                </div>
              ),
          )}
        </dl>
      )}
      <div className="flex flex-col gap-1">
        <span className="text-xs text-muted-foreground">
          {t("sw.model_title")} · {source}
        </span>
        {editable ? (
          <Picker
            label={`${t("sw.model")} · ${m.name}`}
            disabled={busy}
            model={m.next_model ?? m.model}
            onChange={(model) => void commit({ type: "model", name: m.name, model })}
          />
        ) : (
          <span className="font-mono text-xs">{m.model}</span>
        )}
        {m.next_model && (
          <p className="text-xs text-muted-foreground">
            {m.model} → {t("sw.next")} {m.next_model}
          </p>
        )}
      </div>
      {m.proposed_model && (
        <Alert variant="warning">
          <AlertTitle>{t("sw.proposal")}</AlertTitle>
          <AlertDescription>{m.proposed_model}</AlertDescription>
          {editable && (
            <div className="col-start-2 flex gap-1">
              {([true, false] as const).map((accept) => (
                <Button
                  key={String(accept)}
                  size="xs"
                  variant="secondary"
                  disabled={busy}
                  onClick={() => void commit({ type: "decide_model", name: m.name, accept })}
                >
                  {t(accept ? "sw.yes" : "sw.no")}
                </Button>
              ))}
            </div>
          )}
        </Alert>
      )}
      {m.session_id && (
        <>
          <div className="flex flex-wrap gap-x-3 gap-y-1 text-xs tabular-nums text-muted-foreground">
            <span>
              {m.steps} {t("sw.steps")}
            </span>
            <span>
              {m.posts} {t("sw.posts")}
            </span>
            <span>
              {t("sw.unread")} {m.unread}
            </span>
            <span>{m.tokens.toLocaleString()} tokens</span>
            <span>
              {t("sw.through")} #{m.processed}
            </span>
            <span>
              {t("sw.wait_cursor")} #{m.waiting_since}
            </span>
            <span>{t(m.mentions_only ? "sw.mentions" : "sw.visible")}</span>
          </div>
          {m.activity && <div className="text-xs text-muted-foreground">{m.activity}</div>}
          {m.reason && m.reason !== "waiting_for_user" && (
            <p className="whitespace-pre-wrap text-xs text-destructive">{m.reason}</p>
          )}
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="secondary" size="xs" onClick={enter}>
              <ArrowUpRightIcon data-icon="inline-start" />
              {t(m.kind ? "sw.enter" : "sw.back")}
            </Button>
            {editable &&
              !pending &&
              (confirm ? (
                <>
                  <span className="text-xs text-warn">{t("sw.confirm_kill")}</span>
                  <Button
                    variant="destructive"
                    size="xs"
                    disabled={busy}
                    onClick={() => void commit({ type: "kill", name: m.name })}
                  >
                    {t("sw.kill")}
                  </Button>
                  <Button variant="ghost" size="xs" onClick={() => setConfirm(false)}>
                    {t("sw.cancel")}
                  </Button>
                </>
              ) : (
                <Button variant="ghost" size="xs" onClick={() => setConfirm(true)}>
                  {t("sw.kill")}
                </Button>
              ))}
          </div>
        </>
      )}
    </article>
  );
}

export function Roster(props: BoardProps) {
  const { board, busy, commit, readOnly } = props;
  const t = useT();
  const [showRemoved, setShowRemoved] = useState(false);
  const revealId = useId();
  const [mode, setMode] = useState<"revise" | "cancel" | null>(null);
  const [feedback, setFeedback] = useState("");
  const pending = board.summary.phase === "pending";
  const workers = board.members.filter(isWorker);
  const kinds = new Set(workers.flatMap((m) => (m.kind ? [m.kind] : [])));
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex min-h-0 flex-1 flex-col gap-2 overflow-y-auto px-3 pt-3">
        <p className="text-xs leading-relaxed text-muted-foreground">
          {t(pending ? "sw.reviewing" : "sw.shared")}
        </p>
        {board.warnings.length > 0 && (
          <Alert variant="warning">
            <AlertTitle>{t("sw.overlap")}</AlertTitle>
            <AlertDescription>{board.warnings.join(" · ")}</AlertDescription>
          </Alert>
        )}
        {pending && !readOnly && (
          <fieldset className="flex flex-col gap-1.5 rounded-xl bg-code p-2.5">
            <legend className="sr-only">{t("sw.batch")}</legend>
            <span className="text-xs font-medium">{t("sw.batch")}</span>
            {Array.from(kinds, (kind) => (
              <div
                key={kind}
                className="grid grid-cols-[minmax(4rem,auto)_minmax(0,1fr)] items-center gap-2 text-xs"
              >
                <span>{t(`sw.${kind}`)}</span>
                <Picker
                  label={`${t("sw.batch")} · ${t(`sw.${kind}`)}`}
                  model={board.models[kind] ?? "inherit"}
                  disabled={busy}
                  onChange={(model) => void commit({ type: "kind_model", kind, model })}
                />
              </div>
            ))}
          </fieldset>
        )}
        {board.members.some((m) => m.status === "killed") && (
          <label htmlFor={revealId} className="flex items-center gap-2 text-xs">
            <Checkbox
              id={revealId}
              checked={showRemoved}
              onCheckedChange={(v) => setShowRemoved(v === true)}
            />
            {t("sw.removed")}
          </label>
        )}
        <div className="divide-y divide-border-subtle">
          {board.members
            .filter((m) => showRemoved || m.status !== "killed")
            .map((m) => (
              <MemberRow key={m.name} {...props} member={m} />
            ))}
        </div>
      </div>
      {pending && !readOnly && (
        <div className="flex shrink-0 flex-col gap-2 bg-panel p-3">
          {mode === "revise" && (
            <Textarea
              aria-label={t("sw.revise")}
              placeholder={t("sw.review_reason")}
              value={feedback}
              onChange={(e) => setFeedback(e.target.value)}
            />
          )}
          {mode === "cancel" && <span className="text-ui text-warn">{t("sw.confirm_cancel")}</span>}
          <div className="flex flex-wrap items-center gap-1.5">
            {mode ? (
              <>
                <Button
                  size="sm"
                  disabled={busy}
                  onClick={() =>
                    void commit(
                      mode === "cancel" ? { type: "cancel" } : { type: "revise", feedback },
                    )
                  }
                >
                  {t("sw.confirm")}
                </Button>
                <Button size="sm" variant="ghost" onClick={() => setMode(null)}>
                  {t("common.back")}
                </Button>
              </>
            ) : (
              <>
                <Button
                  size="sm"
                  disabled={busy || !workers.length}
                  onClick={() => void commit({ type: "approve" })}
                >
                  <CheckIcon data-icon="inline-start" />
                  {t("sw.approve")}
                </Button>
                <Button
                  size="sm"
                  variant="secondary"
                  disabled={busy}
                  onClick={() => setMode("revise")}
                >
                  <RotateCcwIcon data-icon="inline-start" />
                  {t("sw.revise")}
                </Button>
                <Button size="sm" variant="ghost" disabled={busy} onClick={() => setMode("cancel")}>
                  {t("sw.cancel")}
                </Button>
              </>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
