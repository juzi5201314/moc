import { ChevronDownIcon, CopyIcon, XIcon } from "lucide-react";
import { type Ref, useMemo, useState } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import type { ToolReport } from "@/lib/web-api";
import { byReportPriority, type ReportGroup } from "./report-groups";
import { REPORT_KIND, SEVERITIES, SeverityBadge } from "./report-meta";

const ORIGIN_LABEL: Record<ToolReport["tool_origin"], string> = {
  builtin: "Built-in",
  mcp: "MCP",
  plugin: "Plugin",
  unknown: "Unknown source",
};

export function ReportDetail({
  group,
  detailRef,
  onClose,
}: {
  group?: ReportGroup;
  detailRef: Ref<HTMLElement>;
  onClose: () => void;
}) {
  const t = useT();
  return (
    <aside
      aria-labelledby="tool-report-detail"
      ref={detailRef}
      tabIndex={-1}
      className="min-w-0 scroll-mt-4 rounded-xl bg-code p-4 outline-none @min-[760px]:sticky @min-[760px]:top-4"
    >
      <div className="mb-3 flex items-center justify-between gap-2">
        <h2 id="tool-report-detail" className="font-medium text-title">
          {t("reports.details")}
        </h2>
        {group && (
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
      {group ? (
        <GroupDetail key={group.id} group={group} />
      ) : (
        <p className="text-ui text-muted-foreground">{t("reports.select_detail")}</p>
      )}
    </aside>
  );
}

function reportModel(report: ToolReport): string {
  return [report.provider, report.model].filter(Boolean).join(" / ");
}

function GroupDetail({ group }: { group: ReportGroup }) {
  const t = useT();
  const [fingerprint, setFingerprint] = useState<string>();
  const reports = useMemo(() => group.reports.toSorted(byReportPriority), [group.reports]);
  const selected =
    reports.find((report) => report.fingerprint === fingerprint) ?? group.representative;

  return (
    <>
      {reports.length > 1 && (
        <details className="group/reports mb-3 rounded-lg bg-accent/40 p-2">
          <summary className="flex cursor-pointer list-none items-center gap-1.5 rounded text-xs text-muted-foreground hover:text-foreground focus-visible:bg-accent">
            <ChevronDownIcon
              aria-hidden="true"
              className="size-3 -rotate-90 group-open/reports:rotate-0"
            />
            {t("reports.group_records", { n: reports.length })}
          </summary>
          <ul className="mt-2 space-y-0.5">
            {reports.map((report) => (
              <li key={report.fingerprint}>
                <button
                  type="button"
                  aria-pressed={selected === report}
                  className="block w-full rounded-md px-1.5 py-1 text-left text-xs outline-none hover:bg-accent focus-visible:bg-accent aria-pressed:bg-brand/10 aria-pressed:text-brand"
                  onClick={() => setFingerprint(report.fingerprint)}
                >
                  <span className="block wrap-anywhere">{report.summary}</span>
                  <span className="block wrap-anywhere font-mono text-2xs text-muted-foreground">
                    moc {report.moc_version}
                    {reportModel(report) ? ` · ${reportModel(report)}` : ""}
                  </span>
                </button>
              </li>
            ))}
          </ul>
        </details>
      )}
      <DetailBody key={selected.fingerprint} report={selected} />
    </>
  );
}

function markdownText(text: string): string {
  return text.replace(/[\\`*_[\]<>&~|#]/g, "\\$&");
}

function markdownSection(title: string, text: string): string {
  const quote = text
    .split(/\r?\n/)
    .map((line) => `> ${markdownText(line)}`)
    .join("\n");
  return `### ${title}\n\n${quote}`;
}

function DetailBody({ report }: { report: ToolReport }) {
  const t = useT();
  const environment: [string, string | undefined][] = [
    ["moc", report.moc_version],
    ["OS / Arch", `${report.os} / ${report.arch}`],
    ["Model", reportModel(report)],
    ["Thinking", report.thinking],
    ["Engine", report.engine],
    ["Mode", report.mode],
    ["Agent", report.subagent ? report.role || "Subagent" : "Main"],
  ];
  const fields = environment.filter((entry): entry is [string, string] => Boolean(entry[1]));

  async function copyMarkdown(): Promise<void> {
    const metadata = [
      [t("reports.tool"), `${report.tool} (${ORIGIN_LABEL[report.tool_origin]})`],
      [t("reports.kind"), REPORT_KIND[report.kind]],
      [t("reports.severity"), SEVERITIES[report.severity].label],
      [t("reports.occurrences"), String(report.occurrences)],
      [t("reports.first_seen"), report.first_seen_at],
      [t("reports.last_seen"), report.last_seen_at],
    ];
    if (report.error_code) metadata.splice(1, 0, [t("reports.error_code"), report.error_code]);
    const bullets = (rows: string[][]) =>
      rows.map(([label, value]) => `- **${label}**: ${markdownText(value)}`).join("\n");
    const sections = [`## ${markdownText(report.summary)}`, bullets(metadata)];
    if (report.cause) sections.push(markdownSection(t("reports.cause"), report.cause));
    if (report.suggestion)
      sections.push(markdownSection(t("reports.suggestion"), report.suggestion));
    sections.push(`### ${t("reports.environment")}\n\n${bullets(fields)}`);

    try {
      await navigator.clipboard.writeText(`${sections.join("\n\n")}\n`);
      toast.success(t("common.copied"));
    } catch {
      toast.error(t("reports.copy_failed"));
    }
  }

  return (
    <>
      <div className="flex flex-wrap items-center justify-between gap-x-2 gap-y-1">
        <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
          <SeverityBadge severity={report.severity} /> {REPORT_KIND[report.kind]}
        </div>
        <Button type="button" variant="ghost" size="xs" onClick={() => void copyMarkdown()}>
          <CopyIcon aria-hidden="true" />
          {t("reports.copy_markdown")}
        </Button>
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
          {fields.map(([label, value]) => (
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
