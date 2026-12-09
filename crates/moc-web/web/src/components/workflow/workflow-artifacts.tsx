// workflow 产物渲染器：按 member 渲染 file / markdown / table / metrics / board / chart，
// 对齐 DESIGN.md 的 prose、水平发丝表格、KPI 卡片与看板样式。

import { CheckIcon, CopyIcon, FileTextIcon, Loader2Icon } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { Streamdown } from "streamdown";
import {
  streamdownControls,
  streamdownPlugins,
  useStreamdownTranslations,
} from "@/components/ai-elements/message";
import { IconButton } from "@/components/common/icon-button";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { formatBytes } from "@/lib/format";
import { t, useT } from "@/lib/i18n";
import { type ChartSpecLite, chartToMermaid } from "@/lib/workflow-chart";
import type { WorkflowRunView } from "@/store/workflow";
import { workflowArtifact } from "@/store/workflow";

type Field = { field?: string; label?: string; unit?: string };

/** report item 的 dot path 取值（"a.b" → item.a.b）。 */
function fieldGet(item: unknown, field: string): unknown {
  let cur = item;
  for (const part of field.split(".")) {
    if (cur == null || typeof cur !== "object") return undefined;
    cur = (cur as Record<string, unknown>)[part];
  }
  return cur;
}

function fieldText(item: unknown, field: string): string {
  const v = fieldGet(item, field);
  return v == null ? "—" : typeof v === "string" ? v : JSON.stringify(v);
}

function fieldLabel(f: Field): string {
  return `${f.label ?? f.field ?? "?"}${f.unit ? ` (${f.unit})` : ""}`;
}

type BinaryMeta = { binary: true; bytes: number; file?: string };

function isBinaryMeta(value: unknown): value is BinaryMeta {
  return (
    value !== null &&
    typeof value === "object" &&
    (value as Record<string, unknown>).binary === true &&
    typeof (value as Record<string, unknown>).bytes === "number"
  );
}

export function CopySnippetButton({ text, label }: { text: string; label?: string }) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<number | null>(null);

  useEffect(
    () => () => {
      if (timer.current !== null) window.clearTimeout(timer.current);
    },
    [],
  );

  const handleCopy = () => {
    void navigator.clipboard?.writeText(text).then(() => {
      setCopied(true);
      if (timer.current !== null) window.clearTimeout(timer.current);
      timer.current = window.setTimeout(() => setCopied(false), 1600);
    });
  };

  return (
    <IconButton label={label ?? "Copy"} size="xs" onClick={handleCopy}>
      {copied ? <CheckIcon className="text-success" /> : <CopyIcon />}
    </IconButton>
  );
}

export function ArtifactCard({
  run,
  artifact,
  versions,
  sessionId,
}: {
  run: WorkflowRunView;
  artifact: Record<string, unknown>;
  /** 同一 artifact_id 的全部声明（=版本序列，索引 0 为 v1）。 */
  versions: Record<string, unknown>[];
  sessionId: string;
}) {
  const translate = useT();
  const translations = useStreamdownTranslations();
  const member = String(artifact.member ?? "file");
  const id = String(artifact.artifact_id ?? "");
  const spec = (artifact.spec ?? {}) as Record<string, unknown>;
  const title = String(spec.title ?? artifact.title ?? id);
  const description =
    typeof spec.description === "string"
      ? spec.description
      : typeof artifact.description === "string"
        ? artifact.description
        : null;
  const isPrimary = Boolean(artifact.primary);
  const items = useMemo(
    () => run.reports.filter((r) => r.artifact_id === id).map((r) => r.item),
    [run.reports, id],
  );
  const [loaded, setLoaded] = useState<{ text?: string; binary?: BinaryMeta } | null>(null);
  const [fetching, setFetching] = useState(false);
  const [version, setVersion] = useState(versions.length);
  const prevVersionCount = useRef(versions.length);

  const load = useCallback(
    (v: number) => {
      setFetching(true);
      void workflowArtifact({
        session_id: sessionId,
        run_id: run.run_id,
        artifact_id: id,
        version: v,
      })
        .then((result) => {
          if (isBinaryMeta(result.content)) {
            setLoaded({ binary: result.content });
          } else {
            setLoaded({
              text:
                typeof result.content === "string"
                  ? result.content
                  : JSON.stringify(result.content, null, 2),
            });
          }
        })
        .catch((error) => toast.error(t("wfr.artifact_failed", { error: String(error) })))
        .finally(() => setFetching(false));
    },
    [id, run.run_id, sessionId],
  );

  // 有新版本发布时，若用户原本停在最新版则自动跟随并刷新已展开内容。
  useEffect(() => {
    const prev = prevVersionCount.current;
    prevVersionCount.current = versions.length;
    if (versions.length > prev && version === prev) {
      setVersion(versions.length);
      if (loaded !== null) load(versions.length);
    }
  }, [versions.length, version, loaded, load]);

  return (
    <div className="space-y-3 rounded-xl bg-card p-3.5 ring-1 ring-inset ring-border-subtle">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="min-w-0 flex-1 space-y-0.5">
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="truncate text-ui font-medium text-foreground">{title}</span>
            <Badge variant="secondary">{member}</Badge>
            {isPrimary && <Badge variant="brand">Primary</Badge>}
          </div>
          {description && <p className="text-xs text-muted-foreground">{description}</p>}
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          {loaded?.text !== undefined && <CopySnippetButton text={loaded.text} />}
          {versions.length > 1 && (
            <Select
              value={String(version)}
              onValueChange={(v) => {
                const next = Number(v);
                setVersion(next);
                if (loaded !== null) load(next);
              }}
            >
              <SelectTrigger className="h-7 w-[92px] text-xs tabular-nums">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {Array.from({ length: versions.length }, (_, i) => i + 1).map((v) => (
                  <SelectItem key={v} value={String(v)}>
                    v{v} / {versions.length}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          )}
        </div>
      </div>

      {(member === "file" || member === "markdown") &&
        (loaded === null ? (
          <Button
            variant="secondary"
            size="xs"
            disabled={fetching}
            onClick={() => load(version)}
            className="gap-1.5"
          >
            {fetching ? (
              <Loader2Icon className="size-3.5 animate-spin" />
            ) : (
              <FileTextIcon className="size-3.5" />
            )}
            {translate("wfr.view")}
          </Button>
        ) : loaded.binary ? (
          <div className="rounded-lg bg-code px-3 py-2 text-xs text-muted-foreground">
            {translate("wfr.binary_artifact", { bytes: formatBytes(loaded.binary.bytes) })}
          </div>
        ) : member === "markdown" ? (
          <div className="moc-prose max-h-[420px] overflow-y-auto rounded-lg bg-code/50 px-3.5 py-2.5 text-ui">
            <Streamdown
              plugins={streamdownPlugins}
              controls={streamdownControls}
              translations={translations}
            >
              {loaded.text ?? ""}
            </Streamdown>
          </div>
        ) : (
          <pre className="max-h-80 overflow-auto rounded-lg bg-code p-3 font-mono text-xs whitespace-pre-wrap text-foreground">
            {loaded.text}
          </pre>
        ))}

      {member === "table" && <TableArtifact spec={spec} items={items} />}
      {member === "metrics" && <MetricsArtifact spec={spec} items={items} />}
      {member === "board" && <BoardArtifact spec={spec} items={items} />}
      {member === "chart" && <ChartArtifact spec={spec} items={items} />}
    </div>
  );
}

function TableArtifact({ spec, items }: { spec: Record<string, unknown>; items: unknown[] }) {
  const translate = useT();
  const columns = (spec.columns ?? []) as Field[];
  const key = spec.key as string | undefined;
  // key 去重：同 key 后续项替换（保序取最后值）。
  const rows = useMemo(() => {
    const map = new Map<string, unknown>();
    for (const item of items) {
      map.set(key ? fieldText(item, key) : String(map.size), item);
    }
    return [...map.values()];
  }, [items, key]);

  if (rows.length === 0) {
    return <p className="text-xs text-text-tertiary">{translate("wfr.no_data")}</p>;
  }

  return (
    <div className="overflow-x-auto rounded-lg ring-1 ring-inset ring-border-subtle">
      <table className="w-full border-collapse text-left text-xs tabular-nums">
        <thead>
          <tr className="border-b border-border-subtle bg-code/70 text-muted-foreground">
            {columns.map((c) => (
              <th key={fieldLabel(c)} className="px-3 py-2 font-medium whitespace-nowrap">
                {fieldLabel(c)}
              </th>
            ))}
          </tr>
        </thead>
        <tbody className="divide-y divide-border-subtle">
          {rows.map((row, i) => (
            <tr
              key={fieldText(row, key ?? "id") + String(i)}
              className="transition-colors hover:bg-surface-hover/60"
            >
              {columns.map((c) => (
                <td key={fieldLabel(c)} className="px-3 py-2 text-foreground">
                  {fieldText(row, c.field ?? "")}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function MetricsArtifact({ spec, items }: { spec: Record<string, unknown>; items: unknown[] }) {
  const fields = (spec.metrics ?? []) as Field[];
  return (
    <div className="grid grid-cols-2 gap-2 sm:grid-cols-3">
      {fields.map((f) => {
        const path = f.field ?? "";
        const latest = [...items].reverse().find((item) => fieldGet(item, path) !== undefined);
        const value = latest === undefined ? "—" : fieldText(latest, path);
        return (
          <div
            key={fieldLabel(f)}
            className="rounded-lg bg-code px-3 py-2 ring-1 ring-inset ring-border-subtle"
          >
            <div className="truncate text-2xs text-text-tertiary">{fieldLabel(f)}</div>
            <div className="mt-0.5 truncate text-md font-semibold text-foreground tabular-nums">
              {value}
            </div>
          </div>
        );
      })}
    </div>
  );
}

function BoardArtifact({ spec, items }: { spec: Record<string, unknown>; items: unknown[] }) {
  const translate = useT();
  const keyF = String(spec.key ?? "");
  const statusF = String(spec.status ?? "");
  const definedColumns = (spec.columns ?? []) as string[];
  const detailFields = ((spec.detail ?? []) as (string | Field)[]).map((entry) =>
    typeof entry === "string" ? { field: entry } : entry,
  );
  // key 去重：后到同 key 卡移动/更新。
  const cards = useMemo(() => {
    const map = new Map<string, unknown>();
    for (const item of items) map.set(fieldText(item, keyF), item);
    return [...map.entries()];
  }, [items, keyF]);
  const titleF = String(spec.card_title ?? spec.cardTitle ?? keyF);
  const otherCards = cards.filter(([, item]) => !definedColumns.includes(fieldText(item, statusF)));
  const columns = otherCards.length > 0 ? [...definedColumns, "other"] : definedColumns;

  if (cards.length === 0) {
    return <p className="text-xs text-text-tertiary">{translate("wfr.no_data")}</p>;
  }

  return (
    <div className="flex gap-2.5 overflow-x-auto pb-1">
      {columns.map((column) => {
        const inColumn =
          column === "other"
            ? otherCards
            : cards.filter(([, item]) => fieldText(item, statusF) === column);
        return (
          <div
            key={column}
            className="min-w-[168px] flex-1 space-y-2 rounded-lg bg-code/70 p-2.5 ring-1 ring-inset ring-border-subtle"
          >
            <div className="flex items-center justify-between gap-2 text-2xs font-medium text-muted-foreground">
              <span className="truncate">{column}</span>
              <span className="tabular-nums text-text-tertiary">{inColumn.length}</span>
            </div>
            <div className="space-y-1.5">
              {inColumn.map(([key, item]) => (
                <div
                  key={key}
                  className="rounded-lg bg-card px-2.5 py-2 ring-1 ring-inset ring-border-subtle"
                >
                  <div className="truncate text-xs font-medium text-foreground">
                    {fieldText(item, titleF)}
                  </div>
                  {detailFields.length > 0 && (
                    <div className="mt-1 space-y-0.5 text-2xs text-text-tertiary">
                      {detailFields.map((df) => (
                        <div key={fieldLabel(df)} className="truncate">
                          {fieldText(item, df.field ?? "")}
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              ))}
            </div>
          </div>
        );
      })}
    </div>
  );
}

function ChartArtifact({ spec, items }: { spec: Record<string, unknown>; items: unknown[] }) {
  const translate = useT();
  const translations = useStreamdownTranslations();
  // 经现有 Streamdown/Mermaid 管线渲染（xychart-beta / quadrantChart）。
  const source = chartToMermaid(spec as ChartSpecLite, items);
  if (!source) return <div className="text-xs text-text-tertiary">{translate("wfr.no_data")}</div>;
  return (
    <div className="moc-prose rounded-lg bg-widget-stage p-2 ring-1 ring-inset ring-border-subtle">
      <Streamdown
        plugins={streamdownPlugins}
        controls={streamdownControls}
        translations={translations}
      >
        {`\`\`\`mermaid
${source}
\`\`\``}
      </Streamdown>
    </div>
  );
}
