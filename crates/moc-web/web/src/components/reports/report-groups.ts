import type { ToolReport } from "@/lib/web-api";
import { SEVERITIES } from "./report-meta";

export type ReportGroup = {
  id: string;
  reports: ToolReport[];
  representative: ToolReport;
  latest: ToolReport;
  occurrences: number;
};

function bySeverity(a: ToolReport, b: ToolReport): number {
  return SEVERITIES[a.severity].rank - SEVERITIES[b.severity].rank;
}

export function byReportPriority(a: ToolReport, b: ToolReport): number {
  return bySeverity(a, b) || b.occurrences - a.occurrences || b.last_seen_ms - a.last_seen_ms;
}

function byRecent(a: ReportGroup, b: ReportGroup): number {
  return b.latest.last_seen_ms - a.latest.last_seen_ms;
}

function byCount(a: ReportGroup, b: ReportGroup): number {
  return b.occurrences - a.occurrences || byRecent(a, b);
}

export const REPORT_SORT = {
  severity: (a: ReportGroup, b: ReportGroup) =>
    bySeverity(a.representative, b.representative) || byCount(a, b),
  count: byCount,
  recent: byRecent,
} as const;

export function groupReports(reports: ToolReport[]): ReportGroup[] {
  const groups = new Map<string, ReportGroup>();
  for (const report of reports) {
    const id = report.error_code
      ? JSON.stringify([report.tool, report.kind, report.error_code])
      : report.fingerprint;
    const group = groups.get(id);
    if (!group) {
      groups.set(id, {
        id,
        reports: [report],
        representative: report,
        latest: report,
        occurrences: report.occurrences,
      });
      continue;
    }
    group.reports.push(report);
    group.occurrences += report.occurrences;
    if (byReportPriority(report, group.representative) < 0) group.representative = report;
    if (report.last_seen_ms > group.latest.last_seen_ms) group.latest = report;
  }
  return [...groups.values()];
}
