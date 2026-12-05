import { Badge } from "@/components/ui/badge";
import type { ReportKind, ReportSeverity } from "@/lib/web-api";

export const SEVERITIES = {
  high: { label: "High", rank: 0, swatch: "bg-destructive/65", badge: "destructive" },
  medium: { label: "Medium", rank: 1, swatch: "bg-warn/65", badge: "warn" },
  low: { label: "Low", rank: 2, swatch: "bg-muted-foreground/40", badge: "secondary" },
} as const;

export const REPORT_KIND: Record<ReportKind, string> = {
  failure: "Failure",
  usability: "Usability",
  error_message: "Error message",
  missing_capability: "Missing capability",
  other: "Other",
};

export function SeverityBadge({ severity }: { severity: ReportSeverity }) {
  const { badge, label } = SEVERITIES[severity];
  return <Badge variant={badge}>{label}</Badge>;
}
