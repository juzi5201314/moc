import { useState } from "react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { t } from "@/lib/i18n";
import type { TurboCandidate, TurboSummary } from "@/protocol/types.gen";
import { retrySession } from "@/store/actions";
import { useTranscript } from "@/store/transcript";
import { controlTurbo, turboDetail } from "@/store/turbo";

function Candidate({
  sessionId,
  task,
  item,
  canChoose,
}: {
  sessionId: string;
  task: TurboSummary;
  item: TurboCandidate;
  canChoose: boolean;
}) {
  const [detail, setDetail] = useState<string>();
  const [loading, setLoading] = useState(false);
  async function toggle() {
    if (detail !== undefined) return setDetail(undefined);
    setLoading(true);
    setDetail(await turboDetail(sessionId, task, item.id));
    setLoading(false);
  }
  return (
    <div className="flex min-w-0 flex-col gap-2 rounded-xl bg-code p-3">
      <div className="flex flex-wrap items-center gap-2">
        <span className="truncate text-ui font-medium" title={item.model}>
          {item.model}
        </span>
        <Badge variant="secondary">{item.status}</Badge>
        <span className="ml-auto text-xs text-tertiary">
          {item.id} · #{item.attempt}
        </span>
      </div>
      <p className="text-ui wrap-anywhere">{item.direction}</p>
      {item.reason && (
        <p className="text-xs whitespace-pre-wrap text-muted-foreground wrap-anywhere">
          {item.reason}
        </p>
      )}
      <div className="flex flex-wrap items-center gap-2 text-xs text-tertiary">
        <span>
          {item.files} files · {item.tests} checks
        </span>
        <Button
          variant="ghost"
          size="xs"
          disabled={loading}
          onClick={toggle}
          aria-expanded={detail !== undefined}
        >
          {detail === undefined ? "Details" : "Hide"}
        </Button>
        {canChoose && (
          <Button
            className="ml-auto"
            variant="success"
            size="xs"
            onClick={() =>
              void controlTurbo(sessionId, task, { kind: "choose", candidate: item.id })
            }
          >
            Choose
          </Button>
        )}
      </div>
      {detail !== undefined && (
        <pre className="max-h-96 overflow-auto rounded-lg bg-background p-2 font-mono text-mono">
          {detail}
        </pre>
      )}
    </div>
  );
}

export default function TurboPanel({ sessionId }: { sessionId: string }) {
  const task = useTranscript((s) => s.bySession[sessionId]?.turbo);
  const readOnly = useTranscript((s) => s.bySession[sessionId]?.readOnly);
  const running = useTranscript((s) => s.bySession[sessionId]?.running);
  if (!task) return <p className="p-4 text-ui text-muted-foreground">{t("turbo.empty")}</p>;
  const active = task.phase !== "abandoned" && task.phase !== "delivered";
  const groups = new Map<string, TurboCandidate[]>();
  for (const item of task.candidates) {
    const group = groups.get(item.group);
    if (group) group.push(item);
    else groups.set(item.group, [item]);
  }
  return (
    <section className="flex min-h-0 flex-1 flex-col gap-4 overflow-auto p-4">
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="text-sm font-medium">Turbo · {task.phase}</h2>
        <Badge variant="secondary">{task.selection}</Badge>
        {active && !readOnly && (
          <div className="ml-auto flex items-center gap-2">
            {!running && task.phase === "paused" && (
              <Button variant="success" size="sm" onClick={() => void retrySession(sessionId)}>
                Resume
              </Button>
            )}
            <Button
              variant="destructive"
              size="sm"
              onClick={() => void controlTurbo(sessionId, task, { kind: "abandon" })}
            >
              End task
            </Button>
          </div>
        )}
      </div>
      <div className="flex flex-wrap gap-x-3 gap-y-1 text-xs text-muted-foreground tabular-nums">
        <span>Revision {task.revision}</span>
        <span>{(task.elapsed_ms / 1000).toFixed(1)}s elapsed</span>
        <span>{(task.wait_ms / 1000).toFixed(1)}s waiting</span>
        <span>{(task.verification_ms / 1000).toFixed(1)}s verification</span>
        <span>{task.tokens.toLocaleString()} tokens</span>
      </div>
      {task.message && <p className="text-ui whitespace-pre-wrap wrap-anywhere">{task.message}</p>}
      {Array.from(groups, ([name, items]) => {
        const settled = items.every((v) =>
          ["selected", "passed", "failed", "cancelled"].includes(v.status),
        );
        return (
          <section className="flex flex-col gap-2" key={name}>
            <h3 className="text-xs font-medium text-muted-foreground">{name}</h3>
            {items.map((item) => (
              <Candidate
                key={`${task.task_id}:${item.id}:${item.attempt}:${item.status}`}
                task={task}
                sessionId={sessionId}
                item={item}
                canChoose={
                  !readOnly &&
                  task.phase === "choosing" &&
                  task.selection === "manual" &&
                  settled &&
                  item.status === "passed" &&
                  !item.id.endsWith(".test")
                }
              />
            ))}
          </section>
        );
      })}
    </section>
  );
}
