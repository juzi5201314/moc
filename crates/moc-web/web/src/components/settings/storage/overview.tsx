import { useMemo } from "react";
import { formatBytes, localDateTime } from "@/lib/format";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { StorageReport, StorageSample } from "@/protocol/types";
import { type Part, parts, type Size, summarize, total } from "./model";

const colors = {
  history: "var(--chart-1)",
  attachments: "var(--chart-7)",
  outputs: "var(--chart-5)",
  logs: "var(--chart-6)",
};

export function UsageBar({ size, small = false }: { size: Size; small?: boolean }) {
  return (
    <div
      aria-hidden
      className={cn("flex overflow-hidden rounded bg-accent", small ? "h-1" : "h-3 gap-0.5")}
    >
      {parts.map(
        (key) =>
          size[key] > 0 && (
            <span key={key} style={{ background: colors[key], flexGrow: size[key] }} />
          ),
      )}
    </div>
  );
}

export function Breakdown({
  size,
  active,
  onPart,
}: {
  size: Size;
  active?: Part;
  onPart?: (key: Part) => void;
}) {
  const t = useT();
  return (
    <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
      {parts.map((key) => {
        const label = (
          <>
            <span className="flex items-center gap-1.5 text-xs text-muted-foreground">
              <span className="size-2 shrink-0 rounded-xs" style={{ background: colors[key] }} />
              {t(`storage.${key}`)}
            </span>
            <span className="pl-3.5 font-medium text-ui">{formatBytes(size[key])}</span>
          </>
        );
        if (!onPart) return <div key={key}>{label}</div>;
        return (
          <button
            key={key}
            type="button"
            aria-pressed={active === key}
            onClick={() => onPart(key)}
            className="rounded-lg p-1.5 text-left hover:bg-surface-hover aria-pressed:bg-accent"
            title={`${Math.round((100 * size[key]) / (total(size) || 1))}%`}
          >
            {label}
          </button>
        );
      })}
    </div>
  );
}

function Trend({ samples }: { samples: StorageSample[] }) {
  const t = useT();
  if (samples.length < 2)
    return <span className="text-xs text-muted-foreground">{t("storage.first")}</span>;
  const first = samples[0],
    last = samples[samples.length - 1];
  const values = samples.map((item) => item.bytes);
  const min = Math.min(...values),
    diff = Math.max(...values) - min;
  const delta = last.bytes - first.bytes;
  const points = samples
    .map(
      ({ at_ms, bytes }) =>
        `${(160 * (at_ms - first.at_ms)) / (last.at_ms - first.at_ms)},${30 - (26 * (bytes - min)) / (diff || 1)}`,
    )
    .join(" ");
  return (
    <div
      className="text-right text-xs text-muted-foreground"
      title={samples.map((s) => `${localDateTime(s.at_ms)} · ${formatBytes(s.bytes)}`).join("\n")}
    >
      {t("storage.trend", {
        date: localDateTime(first.at_ms).slice(0, 10),
        delta: `${delta >= 0 ? "+" : "−"}${formatBytes(Math.abs(delta))}`,
      })}
      <svg viewBox="0 0 160 34" aria-hidden="true" className="ml-auto h-8 max-w-full text-brand">
        <polyline points={points} stroke="currentColor" fill="none" strokeWidth="1.5" />
      </svg>
    </div>
  );
}

export function Overview({
  report,
  active,
  onPart,
}: {
  report: StorageReport;
  active?: Part;
  onPart: (key: Part) => void;
}) {
  const t = useT();
  const size = useMemo(() => summarize(report.sessions), [report]);
  const count = useMemo(() => new Set(report.sessions.map((item) => item.cwd)).size, [report]);
  return (
    <div className="flex flex-col gap-2">
      <div className="mb-1 flex flex-wrap items-center justify-between gap-2">
        <div>
          <div className="text-2xl font-semibold tracking-tight">{formatBytes(size.total)}</div>
          <p className="text-xs text-muted-foreground">
            {t("storage.summary", { n: report.sessions.length, w: count })}
          </p>
        </div>
        <Trend samples={report.samples} />
      </div>
      <UsageBar size={size} />
      <Breakdown size={size} active={active} onPart={onPart} />
    </div>
  );
}
