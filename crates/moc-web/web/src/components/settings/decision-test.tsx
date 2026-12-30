import { useState } from "react";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type {
  ConfigAction,
  ConfigReply,
  DecisionAnswer,
  DecisionSample,
  DecisionTestResult,
} from "@/protocol/types";
import { useSettings } from "./settings-store";

type Target = { providerId: string; modelId: string; image: boolean; disabled: boolean };

type TestState =
  | { status: "pending" }
  | { status: "error"; message: string }
  | { status: "done"; report: DecisionTestResult };

function answerText(answer: DecisionAnswer, refusal: string): string {
  switch (answer.type) {
    case "predicate":
      return answer.probability.toFixed(3);
    case "choice":
      return answer.choice;
    case "score":
      return answer.score.toFixed(3);
    case "refusal":
      return refusal;
  }
}

export function DecisionTest({ revision, ...target }: Target & { revision: string }) {
  const cwd = useSettings((s) => s.cwd);
  const scope = useSettings((s) => s.scope);
  const busy = useSettings((s) => s.saving > 0 || !!s.errors[s.scope] || !!s.loading[s.scope]);
  // RPC 不支持中断；切换目标或提交配置时卸载旧实例，迟到的结果只属于旧实例。
  const key = [cwd, scope, target.providerId, target.modelId, revision, busy].join("\0");
  return <SampleTest key={key} {...target} cwd={cwd} disabled={busy || target.disabled} />;
}

function SampleTest({ cwd, providerId, modelId, image, disabled }: Target & { cwd: string }) {
  const t = useT();
  const [test, setTest] = useState<TestState>();
  const pending = test?.status === "pending";
  const report = test?.status === "done" ? test.report : undefined;
  const usage = report?.response.usage;

  const run = async (sample: DecisionSample) => {
    if (pending || disabled) return;
    setTest({ status: "pending" });
    const action: ConfigAction = {
      action: "test_decision",
      cwd,
      provider_id: providerId,
      model_id: modelId,
      sample,
    };
    try {
      const reply = await rpc.call<ConfigReply>("config/manage", action);
      if (reply.kind !== "decision_test") throw new Error(t("sp.bad_reply"));
      setTest({ status: "done", report: reply.data });
    } catch (error) {
      setTest({ status: "error", message: String(error) });
    }
  };

  return (
    <section className="space-y-1.5">
      <h4 className="px-0.5 text-xs font-medium text-text-tertiary">{t("sp.decision_test")}</h4>
      <div className="space-y-2.5 rounded-xl bg-card px-4 py-3 ring-1 ring-inset ring-border-subtle">
        <p className="text-xs text-muted-foreground">{t("sp.decision_test_hint")}</p>
        <div className="flex flex-wrap items-center gap-2">
          <Button
            size="sm"
            variant="secondary"
            disabled={disabled || pending}
            onClick={() => void run("text")}
          >
            {t("sp.decision_text")}
          </Button>
          {image && (
            <Button
              size="sm"
              variant="secondary"
              disabled={disabled || pending}
              onClick={() => void run("image")}
            >
              {t("sp.decision_image")}
            </Button>
          )}
          {pending && (
            <span role="status" className="text-xs text-muted-foreground">
              {t("sp.decision_pending")}
            </span>
          )}
        </div>
        {test?.status === "error" && (
          <p role="alert" className="break-words text-xs text-destructive">
            {test.message}
          </p>
        )}
        {report && (
          <div className="flex flex-wrap gap-x-4 gap-y-1 text-xs tabular-nums" aria-live="polite">
            {Object.entries(report.response.answers).map(([id, answer]) => (
              <span key={id}>
                <span className="text-muted-foreground">{id}: </span>
                {answerText(answer, t("sp.decision_refusal"))}
              </span>
            ))}
            <span className="text-text-tertiary">
              {report.latency_ms} ms{usage && ` · ${usage.input_tokens} in`}
              {usage?.output_tokens != null && ` · ${usage.output_tokens} out`}
            </span>
          </div>
        )}
      </div>
    </section>
  );
}
