// 面向非正则用户的即时三层正则可视化器（遵循 DESIGN.md 低对比灰阶与克制 10% 语义淡底规范）：
// 1. 双向联动语义步骤流：自然语言胶囊拆解 + 悬停同步高亮正则原文对应片段；
// 2. 自动合成正/反例 + 漏锚点/裸点号一键修复提示；
// 3. 原地实时试测输入框：输入任意路径/命令立即查看命中高亮与放行结论。

import {
  AlertTriangleIcon,
  ArrowRightIcon,
  CheckIcon,
  ShieldAlertIcon,
  SparklesIcon,
  XIcon,
} from "lucide-react";
import { Fragment, useMemo, useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useI18n, useT } from "@/lib/i18n";
import {
  analyzeRegex,
  type ExampleCase,
  evaluateSample,
  REGEX_PRESETS,
  type RegexAnalysis,
  type RegexStep,
  type RuleDomain,
  type VisualLocale,
} from "@/lib/regex-visual";
import { cn } from "@/lib/utils";

/** 按字符区间高亮命中片段，避免整行铺满高饱和底色。 */
function HighlightedSlice({
  text,
  span,
  tone,
}: {
  text: string;
  span?: [number, number];
  tone: "success" | "warn" | "brand";
}) {
  if (!span || span[0] >= span[1] || span[0] < 0 || span[1] > text.length) {
    return <span>{text}</span>;
  }
  const before = text.slice(0, span[0]);
  const hit = text.slice(span[0], span[1]);
  const after = text.slice(span[1]);
  const markClass =
    tone === "success"
      ? "rounded-xs bg-success/10 px-0.5 text-success"
      : tone === "warn"
        ? "rounded-xs bg-warn/10 px-0.5 text-warn"
        : "rounded-xs bg-brand/15 px-0.5 text-foreground";
  return (
    <>
      {before && <span className="text-muted-foreground">{before}</span>}
      <mark className={cn("font-medium", markClass)}>{hit}</mark>
      {after && <span className="text-muted-foreground">{after}</span>}
    </>
  );
}

/** 带步骤悬停同步高亮的正则原文预览条。 */
function ExpressionStrip({
  pattern,
  steps,
  hoveredStepId,
  onHoverStep,
}: {
  pattern: string;
  steps: readonly RegexStep[];
  hoveredStepId: string | null;
  onHoverStep: (id: string | null) => void;
}) {
  const activeStep = hoveredStepId ? steps.find((s) => s.id === hoveredStepId) : undefined;
  if (!pattern) return null;

  // 把原文按 step.span 切分，让指针停留在原文任意片段也能反向高亮下方步骤胶囊。
  const segments: { text: string; step?: RegexStep }[] = [];
  let cursor = 0;
  for (const step of steps) {
    const [start, end] = step.span;
    if (start < cursor || end <= start || end > pattern.length) continue;
    if (start > cursor) {
      segments.push({ text: pattern.slice(cursor, start) });
    }
    segments.push({ text: pattern.slice(start, end), step });
    cursor = end;
  }
  if (cursor < pattern.length) {
    segments.push({ text: pattern.slice(cursor) });
  }

  return (
    <div className="flex flex-wrap items-center gap-y-1 rounded-lg bg-card px-2.5 py-1.5 font-mono text-xs leading-5 ring-1 ring-inset ring-border-subtle">
      {segments.map((seg, index) => {
        const isActive = Boolean(seg.step && activeStep && seg.step.id === activeStep.id);
        if (!seg.step) {
          return (
            // biome-ignore lint/suspicious/noArrayIndexKey: 切片顺序与原文字符偏移一一对应
            <span key={index} className="whitespace-pre-wrap text-text-tertiary">
              {seg.text}
            </span>
          );
        }
        const stepId = seg.step.id;
        return (
          <button
            key={stepId}
            type="button"
            onMouseEnter={() => onHoverStep(stepId)}
            onMouseLeave={() => onHoverStep(null)}
            onFocus={() => onHoverStep(stepId)}
            onBlur={() => onHoverStep(null)}
            className={cn(
              "inline cursor-default border-0 bg-transparent p-0 font-mono text-xs leading-5 whitespace-pre-wrap rounded-xs transition-colors outline-none",
              isActive
                ? "bg-brand/15 text-foreground"
                : activeStep
                  ? "text-text-tertiary"
                  : "text-foreground hover:bg-accent",
            )}
          >
            {seg.text}
          </button>
        );
      })}
    </div>
  );
}

function StepPill({
  step,
  active,
  dimmed,
  onEnter,
  onLeave,
}: {
  step: RegexStep;
  active: boolean;
  dimmed: boolean;
  onEnter: () => void;
  onLeave: () => void;
}) {
  return (
    <button
      type="button"
      onMouseEnter={onEnter}
      onMouseLeave={onLeave}
      onFocus={onEnter}
      onBlur={onLeave}
      title={step.detail ?? step.label}
      className={cn(
        "inline-flex max-w-full cursor-default items-center gap-1 rounded-md border-0 px-2 py-0.5 text-left text-xs transition-colors outline-none ring-1 ring-inset",
        active
          ? "bg-brand/10 text-foreground ring-brand/30"
          : "bg-card text-foreground ring-border-subtle hover:bg-accent",
        dimmed && "opacity-55",
      )}
    >
      {step.kind === "literal" ? (
        <span className="max-w-44 truncate font-mono text-xs text-foreground">
          {`"${step.label}"`}
        </span>
      ) : step.kind === "choice" && step.choices ? (
        <span className="inline-flex flex-wrap items-center gap-1">
          <span className="text-2xs text-text-tertiary">{step.label}</span>
          {step.choices.map((choice, idx) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: 候选项来自正则分支顺序
            <Fragment key={`${choice}-${idx}`}>
              {idx > 0 && <span className="text-2xs text-text-tertiary">/</span>}
              <span className="rounded bg-accent/80 px-1 font-mono text-2xs text-foreground">
                {choice}
              </span>
            </Fragment>
          ))}
        </span>
      ) : (
        <span
          className={cn(
            "text-xs",
            step.broad
              ? "font-medium text-warn"
              : step.kind === "anchor" || step.kind === "flag"
                ? "text-muted-foreground"
                : "text-foreground",
          )}
        >
          {step.label}
        </span>
      )}
      {step.quantifier && (
        <span
          className={cn(
            "rounded bg-accent/80 px-1 text-2xs tabular-nums",
            step.broad ? "bg-warn/10 text-warn" : "text-text-tertiary",
          )}
        >
          {step.quantifier}
        </span>
      )}
    </button>
  );
}

function ExampleRow({ item }: { item: ExampleCase }) {
  const tone = item.protected ? "warn" : "success";
  return (
    <div className="space-y-0.5">
      <div className="flex items-start gap-1.5 font-mono text-xs leading-4.5">
        {item.protected ? (
          <ShieldAlertIcon className="mt-0.5 size-3 shrink-0 text-warn" />
        ) : item.matched ? (
          <CheckIcon className="mt-0.5 size-3 shrink-0 text-success" />
        ) : (
          <XIcon className="mt-0.5 size-3 shrink-0 text-text-tertiary" />
        )}
        <span className="min-w-0 break-all">
          {item.matched ? (
            <HighlightedSlice text={item.text} span={item.matchSpan} tone={tone} />
          ) : (
            <span className="text-text-tertiary">{item.text}</span>
          )}
        </span>
      </div>
      {item.note && (
        <p
          className={cn(
            "pl-4.5 text-2xs leading-4",
            item.protected || item.matched ? "text-warn" : "text-text-tertiary",
          )}
        >
          {item.note}
        </p>
      )}
    </div>
  );
}

export function RegexVisualizer({
  domain,
  pattern,
  analysis: externalAnalysis,
  onChangePattern,
  readOnly = false,
  showPresets = true,
  className,
}: {
  domain: RuleDomain;
  pattern: string;
  /** 外部已计算过分析结果时直接复用，避免重复解析。 */
  analysis?: RegexAnalysis;
  onChangePattern?: (next: string) => void;
  readOnly?: boolean;
  showPresets?: boolean;
  className?: string;
}) {
  const t = useT();
  const locale = useI18n((state) => state.locale);
  const visualLocale: VisualLocale = locale === "zh" ? "zh" : "en";
  const [hoveredStepId, setHoveredStepId] = useState<string | null>(null);
  const [sample, setSample] = useState("");

  const trimmed = pattern.trim();
  const analysis = useMemo(
    () => externalAnalysis ?? analyzeRegex(trimmed, domain, visualLocale),
    [externalAnalysis, trimmed, domain, visualLocale],
  );

  const sampleResult = useMemo(() => {
    if (!trimmed || !sample.trim() || !analysis.valid) return null;
    return evaluateSample(domain, "regex", trimmed, sample, visualLocale);
  }, [trimmed, sample, analysis.valid, domain, visualLocale]);

  const presets = REGEX_PRESETS[domain];

  return (
    <div
      className={cn(
        "space-y-2.5 rounded-xl bg-code p-3 ring-1 ring-inset ring-border-subtle",
        className,
      )}
    >
      {/* 顶栏：标题 + 常用模板一键填入 */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="inline-flex items-center gap-1.5 text-2xs font-medium text-text-tertiary">
          <SparklesIcon className="size-3" />
          <span>{t("rv.title")}</span>
        </span>
        {showPresets && !readOnly && onChangePattern && (
          <div className="flex flex-wrap items-center gap-1">
            <span className="text-2xs text-text-tertiary">{t("rv.presets")}:</span>
            {presets.map((preset) => (
              <button
                key={preset.id}
                type="button"
                onClick={() => onChangePattern(preset.pattern)}
                className="rounded-md bg-card px-1.5 py-0.5 text-2xs text-muted-foreground transition-colors ring-1 ring-inset ring-border-subtle hover:bg-accent hover:text-foreground"
              >
                {preset.label[visualLocale]}
              </button>
            ))}
          </div>
        )}
      </div>

      {!trimmed ? (
        <p className="text-xs leading-5 text-text-tertiary">{t("rv.empty_hint")}</p>
      ) : !analysis.valid ? (
        <div className="flex items-start gap-2 rounded-lg bg-destructive/10 px-2.5 py-2 text-xs text-destructive">
          <AlertTriangleIcon className="mt-0.5 size-3.5 shrink-0" />
          <span className="min-w-0 leading-4.5">{analysis.compileError}</span>
        </div>
      ) : (
        <>
          {/* 第 1 层：正则原文片段高亮条 + 自然语言步骤流 */}
          <div className="space-y-2">
            <ExpressionStrip
              pattern={trimmed}
              steps={analysis.steps}
              hoveredStepId={hoveredStepId}
              onHoverStep={setHoveredStepId}
            />
            <div className="space-y-1">
              <div className="flex items-center justify-between gap-2 text-2xs text-text-tertiary">
                <span>{t("rv.flow_label")}</span>
                <span className="hidden sm:inline">{t("rv.hover_hint")}</span>
              </div>
              <div className="flex flex-wrap items-center gap-1">
                {analysis.steps.map((step, idx) => (
                  <Fragment key={step.id}>
                    {idx > 0 && (
                      <ArrowRightIcon
                        aria-hidden="true"
                        className="size-3 shrink-0 text-text-tertiary/70"
                      />
                    )}
                    <StepPill
                      step={step}
                      active={hoveredStepId === step.id}
                      dimmed={hoveredStepId !== null && hoveredStepId !== step.id}
                      onEnter={() => setHoveredStepId(step.id)}
                      onLeave={() => setHoveredStepId(null)}
                    />
                  </Fragment>
                ))}
              </div>
            </div>
          </div>

          {/* 诊断与一键纠偏（仅存在隐患时出现，零多余噪音） */}
          {analysis.diagnostics.length > 0 && (
            <div className="space-y-1.5">
              {analysis.diagnostics.map((diag) => (
                <div
                  key={diag.id}
                  className={cn(
                    "flex flex-wrap items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-xs",
                    diag.severity === "error"
                      ? "bg-destructive/10 text-destructive"
                      : "bg-warn/10 text-warn",
                  )}
                >
                  <span className="flex min-w-0 flex-1 items-start gap-1.5 leading-4.5">
                    <AlertTriangleIcon className="mt-0.5 size-3.5 shrink-0" />
                    <span className="min-w-0">{diag.message}</span>
                  </span>
                  {diag.fix && !readOnly && onChangePattern && (
                    <Button
                      type="button"
                      size="xs"
                      variant="secondary"
                      onClick={() => onChangePattern(diag.fix?.apply(trimmed) ?? trimmed)}
                      className="shrink-0"
                    >
                      {diag.fix.label}
                    </Button>
                  )}
                </div>
              ))}
            </div>
          )}

          {/* 第 2 层：自动合成的正/反样例对照 */}
          {(analysis.matches.length > 0 || analysis.nonMatches.length > 0) && (
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              <div className="space-y-1.5 rounded-lg bg-card p-2.5 ring-1 ring-inset ring-border-subtle">
                <div className="text-2xs font-medium text-text-tertiary">{t("rv.will_match")}</div>
                <div className="space-y-1.5">
                  {analysis.matches.map((item) => (
                    <ExampleRow key={item.text} item={item} />
                  ))}
                </div>
              </div>
              <div className="space-y-1.5 rounded-lg bg-card p-2.5 ring-1 ring-inset ring-border-subtle">
                <div className="text-2xs font-medium text-text-tertiary">{t("rv.wont_match")}</div>
                <div className="space-y-1.5">
                  {analysis.nonMatches.map((item) => (
                    <ExampleRow key={item.text} item={item} />
                  ))}
                </div>
              </div>
            </div>
          )}

          {/* 第 3 层：实时试测输入框 */}
          <div className="space-y-1.5">
            <div className="flex flex-wrap items-center gap-2">
              <Input
                type="text"
                value={sample}
                onChange={(event) => setSample(event.target.value)}
                placeholder={domain === "dir" ? t("rv.test_dir_ph") : t("rv.test_cmd_ph")}
                aria-label={domain === "dir" ? t("rv.test_dir_ph") : t("rv.test_cmd_ph")}
                autoComplete="off"
                spellCheck={false}
                className="h-7.5 min-w-48 flex-1 rounded-lg bg-card font-mono text-xs shadow-none"
              />
              {sampleResult && sampleResult.verdict !== "invalid" && (
                <span
                  className={cn(
                    "inline-flex shrink-0 items-center gap-1 rounded-md px-2 py-1 text-2xs font-medium",
                    sampleResult.verdict === "allow"
                      ? "bg-success/10 text-success"
                      : sampleResult.verdict === "protected"
                        ? "bg-warn/10 text-warn"
                        : "bg-accent text-muted-foreground",
                  )}
                >
                  {sampleResult.verdict === "allow" ? (
                    <CheckIcon className="size-3" />
                  ) : sampleResult.verdict === "protected" ? (
                    <ShieldAlertIcon className="size-3" />
                  ) : (
                    <XIcon className="size-3" />
                  )}
                  <span>
                    {sampleResult.verdict === "allow"
                      ? t("rv.verdict_allow")
                      : sampleResult.verdict === "protected"
                        ? t("rv.verdict_protected")
                        : t("rv.verdict_no_match")}
                  </span>
                </span>
              )}
            </div>
            {sampleResult && sampleResult.verdict !== "invalid" && (
              <div className="flex flex-wrap items-center justify-between gap-2 px-0.5 text-2xs">
                {sampleResult.matchSpan && (
                  <span className="min-w-0 break-all font-mono text-xs">
                    <HighlightedSlice
                      text={sample.trim()}
                      span={sampleResult.matchSpan}
                      tone={sampleResult.verdict === "protected" ? "warn" : "success"}
                    />
                  </span>
                )}
                <span
                  className={cn(
                    sampleResult.verdict === "protected"
                      ? "text-warn"
                      : sampleResult.verdict === "allow"
                        ? "text-success"
                        : "text-text-tertiary",
                  )}
                >
                  {sampleResult.reason}
                </span>
              </div>
            )}
          </div>
        </>
      )}
    </div>
  );
}
