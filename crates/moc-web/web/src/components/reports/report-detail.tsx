import { ChevronDownIcon, XIcon } from "lucide-react";
import type { Ref } from "react";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import type { ToolReport } from "@/lib/web-api";
import { REPORT_KIND, SeverityBadge } from "./report-meta";

const ORIGIN_LABEL: Record<ToolReport["tool_origin"], string> = {
  builtin: "Built-in",
  mcp: "MCP",
  plugin: "Plugin",
  unknown: "Unknown source",
};

export function ReportDetail({
  report,
  detailRef,
  onClose,
}: {
  report?: ToolReport;
  detailRef: Ref<HTMLElement>;
  onClose: () => void;
}) {
  const t = useT();
  return (
    <aside
      aria-labelledby="tool-report-detail"
      ref={detailRef}
      tabIndex={-1}
      className="min-w-0 rounded-xl bg-code p-4 outline-none @min-[760px]:sticky @min-[760px]:top-4"
    >
      <div className="mb-3 flex items-center justify-between gap-2">
        <h2 id="tool-report-detail" className="font-medium text-title">
          {t("reports.details")}
        </h2>
        {report && (
          <Button
            type="button"
            variant="ghost"
            size="icon-xs"
            aria-label={t("reports.close_detail")}
            onClick={onClose}
          >
            <XIcon aria-hidden="true" />
          </Button>
        )}
      </div>
      {report ? (
        <DetailBody key={report.fingerprint} report={report} />
      ) : (
        <p className="text-ui text-muted-foreground">{t("reports.select_detail")}</p>
      )}
    </aside>
  );
}

function DetailBody({ report }: { report: ToolReport }) {
  const t = useT();
  const environment = [
    ["moc", report.moc_version],
    ["OS / Arch", `${report.os} / ${report.arch}`],
    ["Model", [report.provider, report.model].filter(Boolean).join(" / ")],
    ["Thinking", report.thinking],
    ["Engine", report.engine],
    ["Mode", report.mode],
    ["Agent", report.subagent ? report.role || "Subagent" : "Main"],
  ];
  return (
    <>
      <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
        <SeverityBadge severity={report.severity} /> {REPORT_KIND[report.kind]}
      </div>
      <h3 className="mt-1.5 wrap-anywhere font-semibold text-heading">{report.summary}</h3>
      <div className="mt-1.5 flex flex-wrap items-baseline gap-2 text-xs text-muted-foreground">
        <code className="wrap-anywhere font-mono text-foreground">{report.tool}</code>
        <span>{ORIGIN_LABEL[report.tool_origin]}</span>
        {report.error_code && (
          <code className="wrap-anywhere rounded bg-accent px-1.5 py-0.5 font-mono">
            {report.error_code}
          </code>
        )}
      </div>
      <dl className="mt-3 flex flex-wrap gap-x-5 gap-y-2 border-border-subtle border-y py-2.5 text-xs">
        <div>
          <dt className="text-muted-foreground">{t("reports.occurrences")}</dt>
          <dd className="mt-1 tabular-nums">{report.occurrences.toLocaleString()}</dd>
        </div>
        <ReportTime label={t("reports.first_seen")} value={report.first_seen_at} />
        <ReportTime label={t("reports.last_seen")} value={report.last_seen_at} />
      </dl>
      {report.cause && <ReportText title={t("reports.cause")} text={report.cause} />}
      {report.suggestion && <ReportText title={t("reports.suggestion")} text={report.suggestion} />}
      <details className="group/metadata mt-3 border-border-subtle border-t pt-2">
        <summary className="flex cursor-pointer list-none items-center gap-1.5 rounded text-xs text-muted-foreground hover:text-foreground focus-visible:bg-accent">
          <ChevronDownIcon
            aria-hidden="true"
            className="size-3 -rotate-90 group-open/metadata:rotate-0"
          />
          {t("reports.environment")}
        </summary>
        <dl className="mt-3 grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1.5 text-xs">
          {environment
            .filter(([, value]) => value)
            .map(([label, value]) => (
              <div key={label} className="contents">
                <dt className="text-text-tertiary">{label}</dt>
                <dd className="wrap-anywhere font-mono">{value}</dd>
              </div>
            ))}
        </dl>
      </details>
    </>
  );
}

function ReportTime({ label, value }: { label: string; value: string }) {
  return (
    <div>
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="mt-1 tabular-nums">
        <time dateTime={value} className="whitespace-nowrap">
          {value.slice(0, 10)} {value.slice(11, 19)}
        </time>
      </dd>
    </div>
  );
}

function ReportText({ title, text }: { title: string; text: string }) {
  return (
    <section className="mt-3 space-y-1">
      <h4 className="font-medium text-xs">{title}</h4>
      <p className="wrap-anywhere whitespace-pre-wrap text-ui leading-relaxed">{text}</p>
    </section>
  );
}
