import { SearchIcon } from "lucide-react";
import { useDeferredValue, useMemo, useRef, useState } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { ReportMonth, ReportSeverity } from "@/lib/web-api";
import { ReportDetail } from "./report-detail";
import { groupReports, REPORT_SORT, type ReportGroup } from "./report-groups";
import { REPORT_KIND, SEVERITIES, SeverityBadge } from "./report-meta";

const LEVELS: ReportSeverity[] = ["high", "medium", "low"];
const ALL = "all";
const TOOL_PREFIX = "tool:";

export function ReportSelect({
  label,
  value,
  options,
  onChange,
  className,
}: {
  label: string;
  value: string;
  options: readonly (readonly [string, string])[];
  onChange: (value: string) => void;
  className?: string;
}) {
  return (
    <Select value={value} onValueChange={onChange}>
      <SelectTrigger size="sm" aria-label={label} className={className}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent position="popper" align="start" className="max-w-[min(22rem,90vw)]">
        {options.map(([id, name]) => (
          <SelectItem key={id} value={id}>
            <span className="wrap-anywhere">{name}</span>
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

function ReportOverview({
  count,
  occurrences,
  levels,
  severity,
  onSeverity,
}: {
  count: number;
  occurrences: number;
  levels: Record<ReportSeverity, number>;
  severity: ReportSeverity | null;
  onSeverity: (value: ReportSeverity) => void;
}) {
  const t = useT();
  return (
    <section
      aria-label={t("reports.overview")}
      className="grid grid-cols-2 gap-px overflow-hidden rounded-xl bg-border-subtle ring-1 ring-border-subtle @min-[600px]:grid-cols-[1fr_1fr_2fr]"
    >
      <ReportMetric label={t("reports.unique")} value={count} hint={t("reports.unique_hint")} />
      <ReportMetric
        label={t("reports.occurrences")}
        value={occurrences}
        hint={t("reports.occurrences_hint")}
      />
      <div className="col-span-2 min-w-0 space-y-2 bg-card px-4 py-3 @min-[600px]:col-span-1">
        <div className="flex flex-wrap justify-between gap-x-3 text-xs text-muted-foreground">
          <span>{t("reports.severity")}</span>
          <span>{t("reports.severity_hint")}</span>
        </div>
        <div
          aria-hidden="true"
          className="flex h-1.5 gap-0.5 overflow-hidden rounded-full bg-accent"
        >
          {LEVELS.filter((level) => levels[level] > 0).map((level) => (
            <span
              key={level}
              className={SEVERITIES[level].swatch}
              style={{ flex: levels[level] }}
            />
          ))}
        </div>
        <div className="-ml-1 flex flex-wrap gap-1">
          {LEVELS.map((level) => (
            <Button
              key={level}
              type="button"
              variant="ghost"
              size="xs"
              aria-pressed={severity === level}
              className="px-1.5 aria-pressed:bg-brand/10 aria-pressed:text-brand"
              onClick={() => onSeverity(level)}
            >
              <span
                aria-hidden="true"
                className={cn("size-1.5 rounded-full", SEVERITIES[level].swatch)}
              />
              {SEVERITIES[level].label} <span className="tabular-nums">{levels[level]}</span>
            </Button>
          ))}
        </div>
      </div>
    </section>
  );
}

function ReportMetric({ label, value, hint }: { label: string; value: number; hint: string }) {
  return (
    <div className="min-w-0 space-y-1 bg-card px-4 py-3">
      <div className="text-xs text-muted-foreground">{label}</div>
      <div className="font-semibold text-heading tabular-nums">{value.toLocaleString()}</div>
      <div className="text-xs text-text-tertiary">{hint}</div>
    </div>
  );
}

export function ReportBrowser({ data }: { data: ReportMonth }) {
  const t = useT();
  const [query, setQuery] = useState("");
  const [tool, setTool] = useState(ALL);
  const [kind, setKind] = useState(ALL);
  const [severity, setSeverity] = useState<ReportSeverity | null>(null);
  const [sort, setSort] = useState<keyof typeof REPORT_SORT>("severity");
  const [selection, setSelection] = useState<string | null>();
  const list = useRef<HTMLElement>(null);
  const detail = useRef<HTMLElement>(null);
  const search = useDeferredValue(query.trim().toLowerCase());
  const toolName = tool === ALL ? null : tool.slice(TOOL_PREFIX.length);

  const { levels, occurrences, tools } = useMemo(() => {
    const levels = { high: 0, medium: 0, low: 0 };
    let occurrences = 0;
    const tools = new Set<string>();
    for (const report of data.records) {
      levels[report.severity]++;
      occurrences += report.occurrences;
      tools.add(report.tool);
    }
    return { levels, occurrences, tools: [...tools].sort() };
  }, [data.records]);
  const groups = useMemo(
    () =>
      groupReports(
        data.records.filter(
          (report) =>
            (severity === null || report.severity === severity) &&
            (toolName === null || report.tool === toolName) &&
            (kind === ALL || report.kind === kind) &&
            (!search ||
              [report.summary, report.tool, report.error_code].some((text) =>
                text?.toLowerCase().includes(search),
              )),
        ),
      ),
    [data.records, severity, toolName, kind, search],
  );
  const visible = useMemo(() => groups.toSorted(REPORT_SORT[sort]), [groups, sort]);
  const selected =
    selection === undefined ? visible[0] : visible.find((group) => group.id === selection);

  function showGroup(group: ReportGroup, row: HTMLButtonElement): void {
    setSelection(group.id);
    // 窄布局把详情放在列表下方，选中时平滑滚动到详情卡并聚焦。
    if (
      detail.current &&
      detail.current.getBoundingClientRect().top > row.getBoundingClientRect().bottom
    ) {
      requestAnimationFrame(() => {
        detail.current?.scrollIntoView?.({ behavior: "smooth", block: "start" });
        detail.current?.focus({ preventScroll: true });
      });
    }
  }

  return (
    <>
      {data.had_damage && (
        <Alert>
          <AlertDescription>{t("reports.partial")}</AlertDescription>
        </Alert>
      )}
      <ReportOverview
        count={data.records.length}
        occurrences={occurrences}
        levels={levels}
        severity={severity}
        onSeverity={(level) => setSeverity((value) => (value === level ? null : level))}
      />
      <div className="grid items-start gap-5 @min-[760px]:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
        <section ref={list} aria-labelledby="tool-report-list" className="min-w-0">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-baseline gap-2">
              <h2 id="tool-report-list" className="font-medium text-title">
                {t("reports.list")}
              </h2>
              <span aria-live="polite" className="text-xs text-text-tertiary">
                {t("reports.results", { n: visible.length })}
              </span>
            </div>
            <ReportSelect
              label={t("reports.sort")}
              value={sort}
              onChange={(value) => setSort(value as keyof typeof REPORT_SORT)}
              options={[
                ["severity", t("reports.sort_severity")],
                ["count", t("reports.sort_count")],
                ["recent", t("reports.sort_recent")],
              ]}
            />
          </div>
          <div className="mt-2 mb-3 flex flex-wrap items-center gap-2">
            <div className="relative min-w-full flex-1 sm:min-w-36">
              <SearchIcon
                aria-hidden="true"
                className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-text-tertiary"
              />
              <Input
                type="search"
                className="h-8 pl-8"
                aria-label={t("reports.search")}
                placeholder={t("reports.search")}
                value={query}
                onChange={(event) => setQuery(event.target.value)}
              />
            </div>
            <ReportSelect
              label={t("reports.tool")}
              value={tool}
              onChange={setTool}
              className="max-w-36"
              options={[
                [ALL, t("reports.all_tools")],
                ...tools.map((name) => [`${TOOL_PREFIX}${name}`, name] as const),
              ]}
            />
            <ReportSelect
              label={t("reports.kind")}
              value={kind}
              onChange={setKind}
              className="max-w-36"
              options={[[ALL, t("reports.all_kinds")], ...Object.entries(REPORT_KIND)]}
            />
          </div>
          <ReportList groups={visible} selected={selected} onSelect={showGroup} />
          {visible.length === 0 && (
            <p className="px-2 py-5 text-ui text-muted-foreground">
              {t(data.records.length ? "reports.no_match" : "reports.empty_month")}
            </p>
          )}
        </section>
        <ReportDetail
          group={selected}
          detailRef={detail}
          onClose={() => {
            const activeRow = list.current?.querySelector<HTMLButtonElement>(
              'button[aria-pressed="true"]',
            );
            setSelection(null);
            activeRow?.scrollIntoView?.({ behavior: "smooth", block: "nearest" });
            activeRow?.focus({ preventScroll: true });
          }}
        />
      </div>
      <p className="text-xs text-text-tertiary">{t("reports.utc")}</p>
    </>
  );
}

const REPORT_COLUMNS = "grid-cols-[minmax(0,1fr)_3.25rem_4.75rem] items-center gap-2 px-2";

function ReportList({
  groups,
  selected,
  onSelect,
}: {
  groups: ReportGroup[];
  selected?: ReportGroup;
  onSelect: (group: ReportGroup, row: HTMLButtonElement) => void;
}) {
  const t = useT();
  if (!groups.length) return null;
  return (
    <>
      <div
        aria-hidden="true"
        className={cn(
          REPORT_COLUMNS,
          "hidden border-border-subtle border-b pb-1.5 text-xs text-text-tertiary @min-[480px]:grid",
        )}
      >
        <span>{t("reports.report")}</span>
        <span className="text-right">{t("reports.count")}</span>
        <span className="text-right">{t("reports.last_seen")}</span>
      </div>
      <ul className="divide-y divide-border-subtle">
        {groups.map((group) => {
          const { representative, latest, reports, occurrences } = group;
          return (
            <li
              key={group.id}
              className="[content-visibility:auto] [contain-intrinsic-size:auto_3.5rem]"
            >
              <button
                type="button"
                aria-pressed={selected === group}
                className={cn(
                  REPORT_COLUMNS,
                  "group grid min-h-14 w-full rounded-lg py-2 text-left outline-none hover:bg-accent/60 focus-visible:bg-accent aria-pressed:bg-brand/10 @max-[480px]:grid-cols-[minmax(0,1fr)_auto] @max-[480px]:gap-y-0",
                )}
                onClick={(event) => onSelect(group, event.currentTarget)}
              >
                <span className="min-w-0 @max-[480px]:row-span-2">
                  <span className="block wrap-anywhere font-medium text-ui group-aria-pressed:text-brand">
                    {representative.summary}
                  </span>
                  <span className="mt-1 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-xs text-muted-foreground">
                    <SeverityBadge severity={representative.severity} />
                    <span className="wrap-anywhere font-mono text-2xs">{representative.tool}</span>
                    <span>{REPORT_KIND[representative.kind]}</span>
                    {reports.length > 1 && (
                      <>
                        <code className="wrap-anywhere font-mono text-2xs">
                          {representative.error_code}
                        </code>
                        <span>{t("reports.group_records", { n: reports.length })}</span>
                      </>
                    )}
                  </span>
                </span>
                <span className="wrap-anywhere text-right text-ui tabular-nums @max-[480px]:self-end">
                  {occurrences.toLocaleString()}
                  <span
                    aria-hidden="true"
                    className="ml-0.5 text-text-tertiary @min-[480px]:hidden"
                  >
                    ×
                  </span>
                  <span className="sr-only"> {t("reports.occurrences")}</span>
                </span>
                <time
                  className="text-right text-xs text-text-tertiary tabular-nums @max-[480px]:self-start"
                  dateTime={latest.last_seen_at}
                >
                  {latest.last_seen_at.slice(5, 10)}
                </time>
              </button>
            </li>
          );
        })}
      </ul>
    </>
  );
}
