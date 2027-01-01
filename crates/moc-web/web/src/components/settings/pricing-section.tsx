// 在线模型价格目录设置与同步状态卡片：
// - 管理 `[models.pricing]`（自动匹配开关、定时更新间隔、价格源优先级与自定义 URL）；
// - 展示匹配覆盖率、最近同步/下次计划时间与每个价格源的实时状态，支持全量或单源手动刷新。

import {
  ArrowDownIcon,
  ArrowUpIcon,
  ChevronDownIcon,
  PlusIcon,
  RefreshCwIcon,
  XIcon,
} from "lucide-react";
import { useEffect, useState } from "react";
import { toast } from "sonner";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { formatDuration, localDateTime, relativeTime } from "@/lib/format";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type {
  ConfigField,
  PricingCandidate,
  PricingCatalogStatus,
  PricingSourceStatus,
  SettingsDocument,
} from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { FieldRow, fieldValues, isFieldOverridden, SettingRow } from "./field";
import { formatPricingPair, PricingBindPopover } from "./pricing-bind";
import { useSettings, writeField } from "./settings-store";

const BUILTIN_SOURCES = ["models.dev", "litellm", "openrouter"] as const;

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function asStringList(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.filter((item): item is string => typeof item === "string" && item.trim() !== "");
}

function isValidPricingSource(raw: string): boolean {
  const value = raw.trim();
  if (!value) return false;
  if ((BUILTIN_SOURCES as readonly string[]).includes(value.toLowerCase())) return true;
  try {
    const parsed = new URL(value);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

function normalizeSource(raw: string): string {
  const value = raw.trim();
  const lower = value.toLowerCase();
  return (BUILTIN_SOURCES as readonly string[]).includes(lower) ? lower : value;
}

function statusBadgeVariant(status: string | undefined): "success" | "secondary" | "destructive" {
  switch (status) {
    case "ok":
      return "success";
    case "error":
      return "destructive";
    default:
      return "secondary";
  }
}

function formatNextSync(nextMs: number): string {
  const diff = nextMs - Date.now();
  if (diff <= 60_000) return localDateTime(nextMs);
  if (diff < 86_400_000) return formatDuration(diff);
  return localDateTime(nextMs);
}

function PricingSourcesRow({
  field,
  doc,
  status,
  busySource,
  refreshing,
  onRefreshSource,
}: {
  field: ConfigField;
  doc: SettingsDocument;
  status: PricingCatalogStatus | null;
  busySource: string | null;
  refreshing: boolean;
  onRefreshSource: (source: string) => void;
}) {
  const t = useT();
  const scope = useSettings((state) => state.scope);
  const { explicit, fallback } = fieldValues(doc, field.path);
  const overridden = isFieldOverridden(explicit, fallback, scope);
  const sources = asStringList(explicit !== undefined ? explicit : fallback);

  const [draft, setDraft] = useState("");
  const [inputError, setInputError] = useState<string | null>(null);

  const statusById = new Map<string, PricingSourceStatus>();
  for (const item of status?.sources ?? []) {
    statusById.set(item.id, item);
  }

  const commitSources = (next: string[]) => {
    setInputError(null);
    void writeField(field.path, next);
  };

  const addSource = (raw: string) => {
    const normalized = normalizeSource(raw);
    if (!isValidPricingSource(normalized)) {
      setInputError(t("ss.pricing_url_invalid"));
      return;
    }
    if (sources.includes(normalized)) {
      setInputError(t("ss.pricing_duplicate_source"));
      return;
    }
    setDraft("");
    commitSources([...sources, normalized]);
  };

  const moveSource = (index: number, delta: -1 | 1) => {
    const target = index + delta;
    if (target < 0 || target >= sources.length) return;
    const next = [...sources];
    const [moved] = next.splice(index, 1);
    next.splice(target, 0, moved);
    commitSources(next);
  };

  const removeSource = (index: number) => {
    commitSources(sources.filter((_, i) => i !== index));
  };

  const missingBuiltins = BUILTIN_SOURCES.filter((id) => !sources.includes(id));

  const statusLabel = (code: string | undefined) => {
    switch (code) {
      case "ok":
        return t("ss.pricing_status_ok");
      case "not_modified":
        return t("ss.pricing_status_not_modified");
      case "error":
        return t("ss.pricing_status_error");
      default:
        return t("ss.pricing_status_pending");
    }
  };

  return (
    <SettingRow
      label={field.label}
      description={field.description}
      title={field.path.join(".")}
      wide
      overridden={overridden}
      onReset={() => void writeField(field.path, undefined)}
      error={inputError}
    >
      <div className="space-y-2.5">
        {missingBuiltins.length > 0 && (
          <div className="flex flex-wrap items-center gap-1.5">
            {missingBuiltins.map((id) => (
              <button
                key={id}
                type="button"
                onClick={() => addSource(id)}
                className="inline-flex h-6 items-center gap-1 rounded-md bg-accent/60 px-2 font-mono text-2xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
              >
                <PlusIcon className="size-3" />
                <span>{id}</span>
              </button>
            ))}
          </div>
        )}

        {sources.length === 0 ? (
          <p className="rounded-lg bg-surface-hover px-3 py-2 text-xs text-text-tertiary">
            {t("ss.pricing_empty_sources")}
          </p>
        ) : (
          <div className="space-y-1.5">
            {sources.map((id, index) => {
              const info = statusById.get(id);
              const syncTs = info?.checked_at_ms ?? info?.fetched_at_ms ?? null;
              const spinning = busySource === id || (refreshing && busySource === null);
              return (
                <div key={id} className="rounded-lg bg-surface-hover px-2.5 py-2">
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex min-w-0 flex-1 items-center gap-2">
                      <span className="w-4 shrink-0 text-right font-mono text-2xs tabular-nums text-text-tertiary">
                        {index + 1}
                      </span>
                      <span
                        title={info?.url || id}
                        className="min-w-0 truncate font-mono text-xs text-foreground"
                      >
                        {id}
                      </span>
                      <Badge variant={statusBadgeVariant(info?.status)} className="shrink-0">
                        {statusLabel(info?.status)}
                      </Badge>
                    </div>
                    <div className="flex shrink-0 items-center gap-0.5">
                      <button
                        type="button"
                        disabled={index === 0}
                        aria-label={t("ss.pricing_move_up")}
                        title={t("ss.pricing_move_up")}
                        onClick={() => moveSource(index, -1)}
                        className="flex size-6 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-accent hover:text-foreground disabled:pointer-events-none disabled:opacity-30 max-md:size-7 pointer-coarse:size-7"
                      >
                        <ArrowUpIcon className="size-3" />
                      </button>
                      <button
                        type="button"
                        disabled={index === sources.length - 1}
                        aria-label={t("ss.pricing_move_down")}
                        title={t("ss.pricing_move_down")}
                        onClick={() => moveSource(index, 1)}
                        className="flex size-6 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-accent hover:text-foreground disabled:pointer-events-none disabled:opacity-30 max-md:size-7 pointer-coarse:size-7"
                      >
                        <ArrowDownIcon className="size-3" />
                      </button>
                      <button
                        type="button"
                        disabled={refreshing || busySource !== null}
                        aria-label={t("ss.pricing_refresh_one", { source: id })}
                        title={t("ss.pricing_refresh_one", { source: id })}
                        onClick={() => onRefreshSource(id)}
                        className="flex size-6 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-accent hover:text-foreground disabled:pointer-events-none disabled:opacity-40 max-md:size-7 pointer-coarse:size-7"
                      >
                        <RefreshCwIcon className={cn("size-3", spinning && "animate-spin")} />
                      </button>
                      <button
                        type="button"
                        aria-label={`${t("common.remove")} ${id}`}
                        title={t("common.remove")}
                        onClick={() => removeSource(index)}
                        className="flex size-6 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-accent hover:text-destructive max-md:size-7 pointer-coarse:size-7"
                      >
                        <XIcon className="size-3" />
                      </button>
                    </div>
                  </div>
                  {info && info.model_count > 0 && (
                    <p className="mt-0.5 pl-6 font-mono text-2xs tabular-nums text-text-tertiary">
                      {t("ss.pricing_models_count", {
                        n: info.model_count.toLocaleString(),
                      })}
                      {syncTs ? ` · ${relativeTime(syncTs)}` : ""}
                    </p>
                  )}
                  {info?.error && (
                    <p className="mt-1 pl-6 break-words text-2xs text-destructive">{info.error}</p>
                  )}
                </div>
              );
            })}
          </div>
        )}

        <div className="flex items-center gap-2">
          <Input
            value={draft}
            placeholder={t("ss.pricing_add_url_ph")}
            aria-label={t("ss.pricing_add_url_ph")}
            spellCheck={false}
            onChange={(event) => {
              setDraft(event.target.value);
              if (inputError) setInputError(null);
            }}
            onKeyDown={(event) => {
              if (event.key === "Enter" && draft.trim()) {
                event.preventDefault();
                addSource(draft);
              }
            }}
            className="h-8 flex-1 rounded-lg font-mono text-xs shadow-none"
          />
          <Button
            type="button"
            variant="secondary"
            size="sm"
            disabled={!draft.trim()}
            onClick={() => addSource(draft)}
          >
            <PlusIcon className="size-3.5" />
            {t("common.add")}
          </Button>
        </div>
      </div>
    </SettingRow>
  );
}

export function PricingCatalogSection({
  doc,
  fields,
}: {
  doc: SettingsDocument;
  fields: ConfigField[];
}) {
  const t = useT();
  const online = useConnection((state) => state.status === "online");
  const status = useConnection((state) => state.pricingStatus);
  const refreshing = useConnection((state) => state.pricingRefreshing);
  const refreshPricingStatus = useConnection((state) => state.refreshPricingStatus);
  const refreshPricing = useConnection((state) => state.refreshPricing);
  const setPricingAlias = useConnection((state) => state.setPricingAlias);
  const [busySource, setBusySource] = useState<string | null>(null);
  const [busyAlias, setBusyAlias] = useState<string | null>(null);

  useEffect(() => {
    void doc.revision;
    if (!online) return;
    void refreshPricingStatus().catch(() => undefined);
  }, [online, doc.revision, refreshPricingStatus]);

  const autoField = fields.find((field) => field.path[2] === "auto");
  const intervalField = fields.find((field) => field.path[2] === "refresh_interval_hours");
  const sourcesField = fields.find((field) => field.path[2] === "sources");

  const aliasEntries = Object.entries(status?.aliases ?? {});
  const unpricedModels = status?.unpriced_models ?? [];

  const handleRefresh = async (source?: string) => {
    if (source) setBusySource(source);
    try {
      const next = await refreshPricing(source);
      toast.success(
        t("slash.pricing_refreshed", {
          matched: next.matched_models,
          total: next.configured_models,
          cached: next.total_models.toLocaleString(),
        }),
      );
    } catch (error) {
      toast.error(t("slash.pricing_refresh_failed", { error: errorText(error) }));
    } finally {
      if (source) setBusySource(null);
    }
  };

  const handleBindAlias = async (modelId: string, candidate: PricingCandidate) => {
    setBusyAlias(modelId);
    try {
      await setPricingAlias(modelId, candidate.target);
      toast.success(t("it.pricing_bound", { model: modelId, target: candidate.target }));
    } catch (error) {
      toast.error(t("it.pricing_bind_failed", { error: errorText(error) }));
    } finally {
      setBusyAlias(null);
    }
  };

  const handleRemoveAlias = async (modelId: string) => {
    setBusyAlias(modelId);
    try {
      await setPricingAlias(modelId, null);
      toast.success(t("it.pricing_unbound", { model: modelId }));
    } catch (error) {
      toast.error(t("it.pricing_bind_failed", { error: errorText(error) }));
    } finally {
      setBusyAlias(null);
    }
  };

  return (
    <div className="space-y-5">
      <section className="space-y-1.5">
        <div className="flex flex-wrap items-center justify-between gap-2 px-0.5">
          <h3 className="text-xs font-medium text-text-tertiary">{t("ss.pricing_title")}</h3>
          <div className="flex items-center gap-2">
            {status && (
              <span className="font-mono text-2xs tabular-nums text-text-tertiary">
                {t("ss.pricing_coverage", {
                  matched: status.matched_models,
                  total: status.configured_models,
                  cached: status.total_models.toLocaleString(),
                })}
              </span>
            )}
            <Button
              type="button"
              variant="secondary"
              size="xs"
              disabled={!online || refreshing || busySource !== null}
              onClick={() => void handleRefresh()}
            >
              <RefreshCwIcon
                className={cn("size-3", (refreshing || busySource !== null) && "animate-spin")}
              />
              {t("ss.pricing_refresh")}
            </Button>
          </div>
        </div>

        <div className="divide-y divide-border-subtle rounded-xl bg-card px-4 ring-1 ring-inset ring-border-subtle">
          {autoField && <FieldRow field={autoField} doc={doc} />}
          {intervalField && <FieldRow field={intervalField} doc={doc} />}
          {status && (
            <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-1 py-2.5 text-2xs text-text-tertiary">
              <span
                title={
                  status.last_updated_at_ms ? localDateTime(status.last_updated_at_ms) : undefined
                }
              >
                {status.last_updated_at_ms
                  ? t("ss.pricing_updated", { time: relativeTime(status.last_updated_at_ms) })
                  : t("ss.pricing_not_synced")}
              </span>
              <span
                className="font-mono tabular-nums"
                title={
                  status.next_refresh_at_ms ? localDateTime(status.next_refresh_at_ms) : undefined
                }
              >
                {status.auto && status.refresh_interval_hours > 0 && status.next_refresh_at_ms
                  ? t("ss.pricing_next_sync", { time: formatNextSync(status.next_refresh_at_ms) })
                  : t("ss.pricing_manual_only")}
              </span>
            </div>
          )}
          {sourcesField && (
            <PricingSourcesRow
              field={sourcesField}
              doc={doc}
              status={status}
              busySource={busySource}
              refreshing={refreshing}
              onRefreshSource={(source) => void handleRefresh(source)}
            />
          )}
        </div>
      </section>

      {unpricedModels.length > 0 && (
        <section className="space-y-1.5">
          <div className="flex items-center justify-between gap-2 px-0.5">
            <div>
              <h3 className="text-xs font-medium text-text-tertiary">
                {t("ss.pricing_unpriced_title")}
              </h3>
              <p className="mt-0.5 text-2xs text-text-tertiary">{t("ss.pricing_unpriced_desc")}</p>
            </div>
            <span className="font-mono text-2xs tabular-nums text-text-tertiary">
              {unpricedModels.length}
            </span>
          </div>
          <div className="divide-y divide-border-subtle rounded-xl bg-card px-4 ring-1 ring-inset ring-border-subtle">
            {unpricedModels.map((item) => {
              const suggestions = item.suggestions ?? [];
              const best = suggestions[0];
              const busy = busyAlias === item.model_id;
              return (
                <div
                  key={item.model_id}
                  className="flex flex-wrap items-center justify-between gap-3 py-3"
                >
                  <div className="min-w-0 flex-1">
                    <div
                      title={item.model_id}
                      className="truncate font-mono text-xs text-foreground"
                    >
                      {item.model_id}
                    </div>
                    <div className="mt-0.5 truncate font-mono text-2xs tabular-nums text-text-tertiary">
                      {best
                        ? `→ ${best.target} · ${formatPricingPair(best.pricing)} · ${best.source}`
                        : t("ss.pricing_no_suggestion")}
                    </div>
                  </div>
                  <div className="flex shrink-0 items-center gap-1">
                    {best && (
                      <Button
                        type="button"
                        variant="secondary"
                        size="xs"
                        disabled={!online || busy}
                        onClick={() => void handleBindAlias(item.model_id, best)}
                      >
                        {t("it.pricing_bind")}
                      </Button>
                    )}
                    <PricingBindPopover
                      modelId={item.model_id}
                      initialSuggestions={suggestions}
                      disabled={!online || busy}
                      onSelect={(cand) => void handleBindAlias(item.model_id, cand)}
                    >
                      {best ? (
                        <Button
                          type="button"
                          variant="ghost"
                          size="xs"
                          aria-label={t("it.pricing_pick_other")}
                          title={t("it.pricing_pick_other")}
                          className="w-6 px-0"
                        >
                          <ChevronDownIcon className="size-3.5" />
                        </Button>
                      ) : (
                        <Button type="button" variant="secondary" size="xs">
                          {t("it.pricing_match")}
                        </Button>
                      )}
                    </PricingBindPopover>
                  </div>
                </div>
              );
            })}
          </div>
        </section>
      )}

      {aliasEntries.length > 0 && (
        <section className="space-y-1.5">
          <div className="flex items-center justify-between gap-2 px-0.5">
            <div>
              <h3 className="text-xs font-medium text-text-tertiary">
                {t("ss.pricing_aliases_title")}
              </h3>
              <p className="mt-0.5 text-2xs text-text-tertiary">{t("ss.pricing_aliases_desc")}</p>
            </div>
            <span className="font-mono text-2xs tabular-nums text-text-tertiary">
              {aliasEntries.length}
            </span>
          </div>
          <div className="divide-y divide-border-subtle rounded-xl bg-card px-4 ring-1 ring-inset ring-border-subtle">
            {aliasEntries.map(([sourceId, targetId]) => (
              <div key={sourceId} className="flex items-center justify-between gap-3 py-2.5">
                <div className="min-w-0 flex-1">
                  <div className="truncate font-mono text-xs text-foreground">{sourceId}</div>
                  <div className="mt-0.5 truncate font-mono text-2xs text-text-tertiary">
                    → {targetId}
                  </div>
                </div>
                <button
                  type="button"
                  disabled={!online || busyAlias === sourceId}
                  aria-label={`${t("it.pricing_remove_alias")} ${sourceId}`}
                  title={t("it.pricing_remove_alias")}
                  onClick={() => void handleRemoveAlias(sourceId)}
                  className="flex size-6 shrink-0 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-accent hover:text-destructive disabled:pointer-events-none disabled:opacity-40"
                >
                  <XIcon className="size-3.5" />
                </button>
              </div>
            ))}
          </div>
        </section>
      )}
    </div>
  );
}
