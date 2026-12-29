// 供应商与模型专用结构化控件：
// - ApiKeyInput：密钥显隐与 env:/! 引用识别；
// - TokenCountEditor：Token 快捷预设与 k/m 紧凑回显；
// - PricingEditor：定价 4 格紧凑数字表单；
// - ThinkingLevelsEditor：一键开关思考等级胶囊 + 清晰默认等级切换 + 自定义等级；
// - EndpointEditor：分段切换 Default / Azure / Vertex AI + FoldPanel 参数展开；
// - KeyValueEditor：支持常规行式与 compactGrid 2 列网格（effort_map）；
// - RequestParamsEditor：常用请求参数、按需参数与请求头。

import {
  CheckIcon,
  Code2Icon,
  EyeIcon,
  EyeOffIcon,
  PlusIcon,
  SearchIcon,
  Trash2Icon,
  XIcon,
} from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { IconButton } from "@/components/common/icon-button";
import { FoldPanel } from "@/components/common/motion";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { useT } from "@/lib/i18n";
import { compactTokens } from "@/lib/models";
import {
  BUILTIN_THINKING_LEVELS,
  EFFORT_MAP_KEYS,
  isValidCustomThinkingLevel,
  secretRefKind,
} from "@/lib/provider-presets";
import { formatField, getPath, parseField } from "@/lib/settings-doc";
import { cn } from "@/lib/utils";
import type { ConfigField, SettingsDocument } from "@/protocol/types";
import { SegmentedControl, useTextDraft } from "./settings-controls";
import { writeField } from "./settings-store";

type Json = Record<string, unknown>;

function isObject(value: unknown): value is Json {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** 比较平面键值表（如定价、headers）是否语义一致；空对象与未设置视为等价。 */
function sameFlatRecord(a: unknown, b: Record<string, string | number> | undefined): boolean {
  if (b === undefined) {
    return a === undefined || (isObject(a) && Object.keys(a).length === 0);
  }
  if (!isObject(a)) return false;
  const aKeys = Object.keys(a);
  const bKeys = Object.keys(b);
  if (aKeys.length !== bKeys.length) return false;
  return bKeys.every((key) => a[key] === b[key]);
}

// ---------- API Key 输入框（带显隐按钮与 env:/! 引用明文识别） ----------

export function ApiKeyInput({
  value,
  onChange,
  onBlur,
  onKeyDown,
  placeholder,
  ariaLabel,
  className,
}: {
  value: string;
  onChange: (value: string) => void;
  onBlur?: () => void;
  onKeyDown?: React.KeyboardEventHandler<HTMLInputElement>;
  placeholder?: string;
  ariaLabel?: string;
  className?: string;
}) {
  const t = useT();
  const [revealed, setRevealed] = useState(false);
  const refKind = secretRefKind(value);
  const showPlain = revealed || refKind !== null;

  return (
    <div className="relative flex items-center">
      <Input
        type={showPlain ? "text" : "password"}
        value={value}
        onChange={(event) => onChange(event.target.value)}
        onBlur={onBlur}
        onKeyDown={onKeyDown}
        placeholder={placeholder}
        aria-label={ariaLabel}
        autoComplete="off"
        spellCheck={false}
        className={cn(
          "h-8 rounded-lg text-ui shadow-none",
          refKind ? "pr-14 font-mono text-xs" : "pr-8",
          className,
        )}
      />
      <div className="absolute right-1.5 flex items-center gap-1">
        {refKind && (
          <Badge variant="brand" className="pointer-events-none px-1.5 py-0 font-mono uppercase">
            {refKind}
          </Badge>
        )}
        {!refKind && (
          <button
            type="button"
            tabIndex={-1}
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => setRevealed((prev) => !prev)}
            className="flex size-6 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-surface-hover hover:text-foreground"
            title={revealed ? t("sp.hide_key") : t("sp.show_key")}
            aria-label={revealed ? t("sp.hide_key") : t("sp.show_key")}
          >
            {revealed ? <EyeOffIcon className="size-3.5" /> : <EyeIcon className="size-3.5" />}
          </button>
        )}
      </div>
    </div>
  );
}

// ---------- Token 数量输入（支持 k/m 缩写、紧凑回显与常用快捷芯片） ----------

const CONTEXT_PRESETS = [
  { label: "128K", value: 128_000 },
  { label: "200K", value: 200_000 },
  { label: "400K", value: 400_000 },
  { label: "1M", value: 1_000_000 },
];

const OUTPUT_PRESETS = [
  { label: "8K", value: 8_192 },
  { label: "16K", value: 16_384 },
  { label: "32K", value: 32_000 },
  { label: "64K", value: 64_000 },
  { label: "128K", value: 128_000 },
];

export function TokenCountEditor({
  field,
  explicit,
  fallback,
  onError,
}: {
  field: ConfigField;
  explicit: unknown;
  fallback: unknown;
  onError: (error: string | null) => void;
}) {
  const t = useT();
  const explicitText = formatField(explicit, field.kind);
  const [draft, setDraft] = useTextDraft(explicitText);

  const key = field.path.at(-1);
  const presets =
    key === "context_window" ? CONTEXT_PRESETS : key === "max_output_tokens" ? OUTPUT_PRESETS : [];
  const effectiveNum =
    typeof explicit === "number" ? explicit : typeof fallback === "number" ? fallback : undefined;
  const parsedPreview = useMemo(() => {
    if (!draft.trim()) return effectiveNum;
    const res = parseField(draft, field.kind);
    return res.ok && typeof res.value === "number" ? res.value : undefined;
  }, [draft, effectiveNum, field.kind]);

  const commit = () => {
    setDraft(null);
    if (draft === explicitText) return;
    const parsed = parseField(draft, field.kind);
    if (!parsed.ok) {
      onError(parsed.error);
      return;
    }
    onError(null);
    void writeField(field.path, parsed.value);
  };

  const fallbackText = typeof fallback === "number" ? String(fallback) : "";
  const placeholder = fallbackText || t("sf.unset");

  return (
    <div className="space-y-1.5">
      <div className="relative flex items-center">
        <Input
          value={draft}
          placeholder={placeholder}
          aria-label={field.label}
          spellCheck={false}
          onBlur={commit}
          onChange={(event) => setDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter") event.currentTarget.blur();
            if (event.key === "Escape") {
              setDraft(null);
              onError(null);
            }
          }}
          className="h-8 rounded-lg pr-14 font-mono text-ui tabular-nums shadow-none"
        />
        {parsedPreview !== undefined && parsedPreview > 0 && (
          <span className="pointer-events-none absolute right-2.5 font-mono text-2xs text-text-tertiary tabular-nums">
            {compactTokens(parsedPreview)}
          </span>
        )}
      </div>
      {presets.length > 0 && (
        <div className="flex flex-wrap gap-1">
          {presets.map((preset) => {
            const active = effectiveNum === preset.value;
            return (
              <button
                key={preset.label}
                type="button"
                aria-pressed={active}
                onClick={() => {
                  setDraft(null);
                  onError(null);
                  const shouldClear = preset.value === fallback;
                  if (shouldClear && explicit !== undefined) {
                    void writeField(field.path, undefined);
                  } else if (!shouldClear && explicit !== preset.value) {
                    void writeField(field.path, preset.value);
                  }
                }}
                className={cn(
                  "rounded-md px-1.5 py-0.5 font-mono text-2xs transition-colors",
                  active
                    ? "bg-accent font-medium text-foreground"
                    : "text-text-tertiary hover:bg-surface-hover hover:text-foreground",
                )}
              >
                {preset.label}
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}

// ---------- Pricing 结构化 4 格输入 ----------

type PricingKey = "input" | "output" | "cache_read" | "cache_write";
type PricingDraft = Record<PricingKey, string>;

const PRICING_KEYS: readonly PricingKey[] = ["input", "output", "cache_read", "cache_write"];

function pricingToDraft(value: unknown): PricingDraft {
  if (!isObject(value)) return { input: "", output: "", cache_read: "", cache_write: "" };
  const fmt = (k: PricingKey) => (typeof value[k] === "number" ? String(value[k]) : "");
  return {
    input: fmt("input"),
    output: fmt("output"),
    cache_read: fmt("cache_read"),
    cache_write: fmt("cache_write"),
  };
}

function parsePriceText(raw: string): number | null | "invalid" {
  const trimmed = raw.trim();
  if (trimmed === "") return null;
  const num = Number(trimmed);
  if (!Number.isFinite(num) || num < 0) return "invalid";
  return num;
}

export function PricingEditor({
  path,
  explicit,
  fallback,
  autoPricing,
  autoOrigin,
  onError,
}: {
  path: string[];
  explicit: unknown;
  fallback: unknown;
  autoPricing?: {
    input: number;
    output: number;
    cache_read?: number | null;
    cache_write?: number | null;
  } | null;
  autoOrigin?: { source: string; matched_id: string } | null;
  onError: (error: string | null) => void;
}) {
  const t = useT();
  const baseDraft = useMemo(() => pricingToDraft(explicit), [explicit]);
  const fallbackDraft = useMemo(() => pricingToDraft(fallback), [fallback]);
  const autoDraft = useMemo(() => pricingToDraft(autoPricing), [autoPricing]);
  const [draft, setDraft] = useState<Partial<PricingDraft>>({});

  const commitField = (key: PricingKey) => {
    const raw = draft[key];
    if (raw === undefined) return;
    const parsedVal = parsePriceText(raw);
    if (parsedVal === "invalid") {
      onError(t("set.err_nonneg"));
      return;
    }
    // 仅提交有效字段并保留其余非法草稿，避免失焦时误清空用户尚未改完的内容。
    const nextExplicit: Record<string, number> = {};
    let hasOtherInvalid = false;
    for (const k of PRICING_KEYS) {
      if (k === key) {
        if (parsedVal !== null) nextExplicit[k] = parsedVal;
        continue;
      }
      const otherRaw = draft[k];
      if (otherRaw !== undefined) {
        const otherParsed = parsePriceText(otherRaw);
        if (otherParsed === "invalid") {
          hasOtherInvalid = true;
          if (isObject(explicit) && typeof explicit[k] === "number") {
            nextExplicit[k] = explicit[k];
          }
        } else if (otherParsed !== null) {
          nextExplicit[k] = otherParsed;
        }
      } else if (isObject(explicit) && typeof explicit[k] === "number") {
        nextExplicit[k] = explicit[k];
      }
    }
    const nextDraft = { ...draft };
    delete nextDraft[key];
    setDraft(nextDraft);
    onError(hasOtherInvalid ? t("set.err_nonneg") : null);
    const nextValue = Object.keys(nextExplicit).length > 0 ? nextExplicit : undefined;
    if (!sameFlatRecord(explicit, nextValue)) void writeField(path, nextValue);
  };

  const cancelField = (key: PricingKey) => {
    const nextDraft = { ...draft };
    delete nextDraft[key];
    setDraft(nextDraft);
    const stillInvalid = PRICING_KEYS.some(
      (k) => nextDraft[k] !== undefined && parsePriceText(nextDraft[k]) === "invalid",
    );
    onError(stillInvalid ? t("set.err_nonneg") : null);
  };

  const fields: { key: PricingKey; label: string }[] = [
    { key: "input", label: t("sp.price_input") },
    { key: "output", label: t("sp.price_output") },
    { key: "cache_read", label: t("sp.price_cache_read") },
    { key: "cache_write", label: t("sp.price_cache_write") },
  ];

  return (
    <div className="space-y-1.5">
      <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
        {fields.map((item) => {
          const hasExplicit = draft[item.key] !== undefined || baseDraft[item.key] !== "";
          const inheritedValue = fallbackDraft[item.key] || autoDraft[item.key];
          const value = draft[item.key] ?? (baseDraft[item.key] || inheritedValue);
          const placeholder = item.key === "input" || item.key === "output" ? "0" : "—";
          return (
            <div key={item.key} className="space-y-1">
              <span className="block text-2xs text-text-tertiary">{item.label}</span>
              <div className="relative flex items-center">
                <Input
                  aria-label={`pricing ${item.key}`}
                  value={value}
                  placeholder={placeholder}
                  inputMode="decimal"
                  spellCheck={false}
                  onBlur={() => commitField(item.key)}
                  onChange={(event) =>
                    setDraft((prev) => ({ ...prev, [item.key]: event.target.value }))
                  }
                  onKeyDown={(event) => {
                    if (event.key === "Enter") event.currentTarget.blur();
                    if (event.key === "Escape") cancelField(item.key);
                  }}
                  className={cn(
                    "h-8 rounded-lg pr-11 font-mono text-xs tabular-nums shadow-none",
                    !hasExplicit && inheritedValue && "text-muted-foreground",
                  )}
                />
                <span className="pointer-events-none absolute right-2 text-2xs text-text-tertiary">
                  $/M
                </span>
              </div>
            </div>
          );
        })}
      </div>
      {autoOrigin && (
        <p className="text-2xs text-text-tertiary">
          {t("sp.pricing_auto_hint", { source: autoOrigin.source, id: autoOrigin.matched_id })}
        </p>
      )}
    </div>
  );
}

// ---------- Thinking Levels 现代可切换胶囊 + 极简默认等级切换 + 自定义等级 ----------

const responsesLevels = [...BUILTIN_THINKING_LEVELS, "persistent"];
export function ThinkingLevelsEditor({
  path,
  responses,
  explicit,
  fallback,
  onError,
}: {
  path: string[];
  responses: boolean;
  explicit: unknown;
  fallback: unknown;
  onError: (error: string | null) => void;
}) {
  const t = useT();
  const [custom, setCustom] = useState("");
  const [addingCustom, setAddingCustom] = useState(false);

  const builtins: readonly string[] = responses ? responsesLevels : BUILTIN_THINKING_LEVELS;
  const current: string[] = useMemo(() => {
    const raw = explicit ?? fallback;
    if (Array.isArray(raw)) return raw.filter((v): v is string => typeof v === "string");
    return [...BUILTIN_THINKING_LEVELS];
  }, [explicit, fallback]);

  const builtinSet = useMemo(() => new Set(builtins), [builtins]);
  const customLevels = useMemo(
    () => current.filter((lvl) => !builtinSet.has(lvl)),
    [current, builtinSet],
  );
  const defaultLevel = current[0] ?? "low";

  const save = (next: string[]) => {
    onError(null);
    const sameAsBuiltin =
      next.length === BUILTIN_THINKING_LEVELS.length &&
      next.every((v, idx) => v === BUILTIN_THINKING_LEVELS[idx]);
    if (next.length === 0 || sameAsBuiltin) {
      void writeField(path, undefined);
    } else {
      void writeField(path, next);
    }
  };

  const toggle = (level: string) => {
    if (current.includes(level)) {
      const next = current.filter((item) => item !== level);
      if (next.length === 0) void writeField(path, undefined);
      else save(next);
    } else {
      save([...current, level]);
    }
  };

  const setAsDefault = (level: string) => {
    if (!current.includes(level) || current[0] === level) return;
    save([level, ...current.filter((item) => item !== level)]);
  };

  const addCustom = () => {
    const trimmed = custom.trim();
    if (!trimmed) {
      setAddingCustom(false);
      return;
    }
    if (!isValidCustomThinkingLevel(trimmed)) {
      onError(t("sp.thinking_level_invalid"));
      return;
    }
    if (current.includes(trimmed)) {
      setCustom("");
      setAddingCustom(false);
      return;
    }
    onError(null);
    setCustom("");
    setAddingCustom(false);
    save([...current, trimmed]);
  };

  return (
    <div className="space-y-2.5">
      <div className="flex flex-wrap items-center gap-1.5">
        {builtins.map((level) => {
          const active = current.includes(level);
          const isDef = active && level === defaultLevel;
          return (
            <button
              key={level}
              type="button"
              aria-pressed={active}
              onClick={() => toggle(level)}
              className={cn(
                "inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 font-mono text-xs transition-colors",
                active
                  ? "bg-accent font-medium text-foreground"
                  : "text-text-tertiary ring-1 ring-inset ring-border-subtle hover:bg-surface-hover hover:text-foreground",
              )}
            >
              {active && <CheckIcon className="size-3 text-muted-foreground" />}
              <span>{level}</span>
              {isDef && (
                <span
                  className="size-1.5 rounded-full bg-brand"
                  title={t("sp.level_default")}
                  aria-hidden="true"
                />
              )}
            </button>
          );
        })}

        {customLevels.map((level) => {
          const isDef = level === defaultLevel;
          return (
            <span
              key={level}
              className="inline-flex h-7 items-center gap-1 rounded-lg bg-accent px-2 font-mono text-xs font-medium text-foreground"
            >
              <span>{level}</span>
              {isDef && (
                <span
                  className="size-1.5 rounded-full bg-brand"
                  title={t("sp.level_default")}
                  aria-hidden="true"
                />
              )}
              <button
                type="button"
                onClick={() => toggle(level)}
                className="rounded p-0.5 text-text-tertiary transition-colors hover:text-destructive"
                aria-label={`${t("sp.remove_model")} ${level}`}
              >
                <XIcon className="size-3" />
              </button>
            </span>
          );
        })}

        {addingCustom ? (
          <div className="inline-flex items-center gap-1">
            <Input
              value={custom}
              onChange={(event) => setCustom(event.target.value)}
              onBlur={() => {
                if (!custom.trim()) setAddingCustom(false);
              }}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  event.preventDefault();
                  addCustom();
                }
                if (event.key === "Escape") {
                  setCustom("");
                  setAddingCustom(false);
                  onError(null);
                }
              }}
              placeholder={t("sp.custom_level_ph")}
              spellCheck={false}
              autoFocus
              className="h-7 w-28 rounded-lg font-mono text-xs shadow-none"
            />
            <Button type="button" size="xs" variant="secondary" onClick={addCustom}>
              {t("common.add")}
            </Button>
          </div>
        ) : (
          <button
            type="button"
            onClick={() => setAddingCustom(true)}
            className="inline-flex h-7 items-center gap-1 rounded-lg px-2 text-xs text-text-tertiary transition-colors hover:bg-surface-hover hover:text-foreground"
          >
            <PlusIcon className="size-3" />
            <span>{t("sp.custom_level_btn")}</span>
          </button>
        )}
      </div>

      {current.length > 1 && (
        <div className="flex items-center gap-2 text-2xs text-text-tertiary">
          <span>{t("sp.default_level_label")}</span>
          <Select value={defaultLevel} onValueChange={setAsDefault}>
            <SelectTrigger
              aria-label={t("sp.default_level_label")}
              className="h-6.5 w-auto min-w-24 rounded-md border-0 bg-accent/60 px-2 font-mono text-2xs text-foreground shadow-none hover:bg-accent"
            >
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {current.map((level) => (
                <SelectItem key={level} value={level} className="font-mono text-xs">
                  {level}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      )}
    </div>
  );
}

// ---------- Endpoint 选择器（Default / Azure / Vertex AI 分段 + FoldPanel 展开） ----------

function isValidVertexSegment(value: string): boolean {
  return Boolean(value) && !/[\s/]/.test(value);
}

export function EndpointEditor({
  path,
  api,
  explicit,
  fallback,
  onError,
}: {
  path: string[];
  api?: string;
  explicit: unknown;
  fallback: unknown;
  onError: (error: string | null) => void;
}) {
  const t = useT();
  const effective = explicit ?? fallback;
  const isAzure = isObject(effective) && isObject(effective.Azure);
  const isVertex = isObject(effective) && isObject(effective.VertexAi);
  const currentVersion =
    isAzure && isObject(effective.Azure) && typeof effective.Azure.api_version === "string"
      ? effective.Azure.api_version
      : "";
  const currentProject =
    isVertex && isObject(effective.VertexAi) && typeof effective.VertexAi.project === "string"
      ? effective.VertexAi.project
      : "";
  const currentLocation =
    isVertex && isObject(effective.VertexAi) && typeof effective.VertexAi.location === "string"
      ? effective.VertexAi.location
      : "";
  const [version, setVersion] = useState(currentVersion || "2025-04-01-preview");
  const [project, setProject] = useState(currentProject || "YOUR-PROJECT-ID");
  const [location, setLocation] = useState(currentLocation || "global");

  useEffect(() => {
    if (currentVersion) setVersion(currentVersion);
  }, [currentVersion]);

  useEffect(() => {
    if (currentProject) setProject(currentProject);
  }, [currentProject]);

  useEffect(() => {
    if (currentLocation) setLocation(currentLocation);
  }, [currentLocation]);

  const selectMode = (mode: "default" | "azure" | "vertex") => {
    onError(null);
    if (mode === "default") {
      const fallbackIsCustom =
        isObject(fallback) && (isObject(fallback.Azure) || isObject(fallback.VertexAi));
      void writeField(path, fallbackIsCustom ? "Default" : undefined);
    } else if (mode === "azure") {
      const v = version.trim() || "2025-04-01-preview";
      setVersion(v);
      void writeField(path, { Azure: { api_version: v } });
    } else {
      const p = isValidVertexSegment(project.trim()) ? project.trim() : "YOUR-PROJECT-ID";
      const l = isValidVertexSegment(location.trim()) ? location.trim() : "global";
      setProject(p);
      setLocation(l);
      void writeField(path, { VertexAi: { project: p, location: l } });
    }
  };

  const commitVersion = () => {
    const trimmed = version.trim();
    if (!trimmed || /\s/.test(trimmed)) {
      onError(t("sp.azure_version_invalid"));
      return;
    }
    onError(null);
    if (trimmed !== currentVersion) {
      void writeField(path, { Azure: { api_version: trimmed } });
    }
  };

  const commitVertex = () => {
    const trimmedProject = project.trim();
    const trimmedLocation = location.trim();
    if (!isValidVertexSegment(trimmedProject) || !isValidVertexSegment(trimmedLocation)) {
      onError(t("sp.vertex_field_invalid"));
      return;
    }
    onError(null);
    if (trimmedProject !== currentProject || trimmedLocation !== currentLocation) {
      void writeField(path, {
        VertexAi: { project: trimmedProject, location: trimmedLocation },
      });
    }
  };

  const modeValue: "default" | "azure" | "vertex" = isAzure
    ? "azure"
    : isVertex
      ? "vertex"
      : "default";
  const allowVertex = api === "gemini_generate_content" || isVertex;

  const modeOptions: { value: "default" | "azure" | "vertex"; label: string }[] = [
    { value: "default", label: t("common.default") },
    { value: "azure", label: "Azure" },
    ...(allowVertex ? [{ value: "vertex" as const, label: "Vertex AI" }] : []),
  ];

  return (
    <div className="flex flex-col items-end gap-2">
      <SegmentedControl value={modeValue} options={modeOptions} onChange={selectMode} />
      <FoldPanel open={isAzure} className="w-full">
        <div className="flex items-center gap-2">
          <span className="shrink-0 font-mono text-2xs text-text-tertiary">api_version</span>
          <Input
            value={version}
            onChange={(event) => setVersion(event.target.value)}
            onBlur={commitVersion}
            onKeyDown={(event) => {
              if (event.key === "Enter") event.currentTarget.blur();
            }}
            placeholder="2025-04-01-preview"
            spellCheck={false}
            className="h-8 rounded-lg font-mono text-xs shadow-none"
          />
        </div>
      </FoldPanel>
      <FoldPanel open={isVertex} className="w-full">
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
          <div className="flex items-center gap-2">
            <span className="shrink-0 font-mono text-2xs text-text-tertiary">project</span>
            <Input
              value={project}
              onChange={(event) => setProject(event.target.value)}
              onBlur={commitVertex}
              onKeyDown={(event) => {
                if (event.key === "Enter") event.currentTarget.blur();
              }}
              placeholder="my-gcp-project"
              spellCheck={false}
              className="h-8 rounded-lg font-mono text-xs shadow-none"
            />
          </div>
          <div className="flex items-center gap-2">
            <span className="shrink-0 font-mono text-2xs text-text-tertiary">location</span>
            <Input
              value={location}
              onChange={(event) => setLocation(event.target.value)}
              onBlur={commitVertex}
              onKeyDown={(event) => {
                if (event.key === "Enter") event.currentTarget.blur();
              }}
              placeholder="global"
              spellCheck={false}
              className="h-8 rounded-lg font-mono text-xs shadow-none"
            />
          </div>
        </div>
      </FoldPanel>
    </div>
  );
}

// ---------- Key-Value 键值表编辑器（headers / effort_map） ----------

type KvRow = { id: string; key: string; value: string; fixed?: boolean };

let kvSeq = 0;
function nextKvId(prefix: string): string {
  kvSeq += 1;
  return `${prefix}-${kvSeq}`;
}

function objectToRows(value: unknown, fixedKeys?: readonly string[]): KvRow[] {
  const obj = isObject(value) ? value : {};
  const rows: KvRow[] = [];
  if (fixedKeys) {
    for (const key of fixedKeys) {
      rows.push({
        id: `fixed:${key}`,
        key,
        value: typeof obj[key] === "string" ? obj[key] : obj[key] != null ? String(obj[key]) : "",
        fixed: true,
      });
    }
  }
  for (const [key, val] of Object.entries(obj)) {
    if (fixedKeys?.includes(key)) continue;
    rows.push({
      id: `entry:${key}`,
      key,
      value: typeof val === "string" ? val : val != null ? String(val) : "",
    });
  }
  return rows;
}

export function KeyValueEditor({
  path,
  explicit,
  fallback,
  fixedKeys,
  keyPlaceholder,
  valuePlaceholder,
  allowCustom = true,
  compactGrid = false,
}: {
  path: string[];
  explicit: unknown;
  fallback: unknown;
  fixedKeys?: readonly string[];
  keyPlaceholder?: string;
  valuePlaceholder?: string;
  allowCustom?: boolean;
  /** 固定键表采用紧凑 2 列网格排布（如 effort_map），大幅压缩垂直占用。 */
  compactGrid?: boolean;
}) {
  const t = useT();
  const initial = useMemo(() => objectToRows(explicit, fixedKeys), [explicit, fixedKeys]);
  const fallbackObj = isObject(fallback) ? fallback : {};
  const [rows, setRows] = useState<KvRow[]>(initial);
  const [newKey, setNewKey] = useState("");
  const [newVal, setNewVal] = useState("");

  useEffect(() => {
    setRows(initial);
  }, [initial]);

  const commit = (nextRows: KvRow[]) => {
    const result: Record<string, string> = {};
    for (const row of nextRows) {
      const k = row.key.trim();
      const v = row.value.trim();
      if (k && v) result[k] = v;
    }
    const nextValue = Object.keys(result).length > 0 ? result : undefined;
    if (sameFlatRecord(explicit, nextValue)) return;
    void writeField(path, nextValue);
  };

  const addRow = () => {
    const k = newKey.trim();
    const v = newVal.trim();
    if (!k) return;
    const next = [...rows.filter((r) => r.key !== k), { id: nextKvId("custom"), key: k, value: v }];
    setRows(next);
    setNewKey("");
    setNewVal("");
    if (v) commit(next);
  };

  return (
    <div className="space-y-2">
      {rows.length === 0 && !allowCustom && (
        <p className="text-xs text-text-tertiary">{t("sf.unset")}</p>
      )}
      <div className={cn(compactGrid ? "grid grid-cols-1 gap-2 sm:grid-cols-2" : "space-y-2")}>
        {rows.map((row) => {
          const rawInherited = fallbackObj[row.key];
          const inheritedVal = typeof rawInherited === "string" ? rawInherited : undefined;
          return (
            <div key={row.id} className="flex items-center gap-2">
              {row.fixed ? (
                <span className="w-18 shrink-0 truncate font-mono text-xs text-muted-foreground">
                  {row.key}
                </span>
              ) : (
                <Input
                  value={row.key}
                  onChange={(event) =>
                    setRows((prev) =>
                      prev.map((item) =>
                        item.id === row.id ? { ...item, key: event.target.value } : item,
                      ),
                    )
                  }
                  onBlur={() => commit(rows)}
                  placeholder={keyPlaceholder ?? "Header-Name"}
                  spellCheck={false}
                  className="h-8 w-44 shrink-0 rounded-lg font-mono text-xs shadow-none"
                />
              )}
              <Input
                value={row.value}
                onChange={(event) =>
                  setRows((prev) =>
                    prev.map((item) =>
                      item.id === row.id ? { ...item, value: event.target.value } : item,
                    ),
                  )
                }
                onBlur={() => commit(rows)}
                onKeyDown={(event) => {
                  if (event.key === "Enter") event.currentTarget.blur();
                }}
                placeholder={inheritedVal ?? valuePlaceholder ?? "—"}
                spellCheck={false}
                className="h-8 min-w-0 flex-1 rounded-lg font-mono text-xs shadow-none"
              />
              {!row.fixed && (
                <button
                  type="button"
                  onClick={() => {
                    const next = rows.filter((item) => item.id !== row.id);
                    setRows(next);
                    commit(next);
                  }}
                  className="flex size-7 shrink-0 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-surface-hover hover:text-destructive"
                  aria-label={t("sp.remove_model")}
                >
                  <Trash2Icon className="size-3.5" />
                </button>
              )}
            </div>
          );
        })}
      </div>
      {allowCustom && (
        <div className="flex items-center gap-2">
          <Input
            value={newKey}
            onChange={(event) => setNewKey(event.target.value)}
            placeholder={keyPlaceholder ?? t("sp.kv_key_ph")}
            spellCheck={false}
            className="h-8 w-44 shrink-0 rounded-lg font-mono text-xs shadow-none"
          />
          <Input
            value={newVal}
            onChange={(event) => setNewVal(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") {
                event.preventDefault();
                addRow();
              }
            }}
            placeholder={valuePlaceholder ?? t("sp.kv_val_ph")}
            spellCheck={false}
            className="h-8 min-w-0 flex-1 rounded-lg font-mono text-xs shadow-none"
          />
          <Button
            type="button"
            size="xs"
            variant="secondary"
            disabled={!newKey.trim()}
            onClick={addRow}
          >
            <PlusIcon className="size-3.5" />
            {t("common.add")}
          </Button>
        </div>
      )}
    </div>
  );
}

// ---------- API 请求参数 ----------

// 使用协议目录中的请求体路径，Chat 和 Responses 的详细程度字段名不同。
const COMMON_PARAMS = ["text.verbosity", "verbosity", "reasoning.summary", "store"];

function commonParamDefault(doc: SettingsDocument, path: string[]): string | boolean {
  switch (path.at(-1)) {
    case "store": {
      const api = getPath(doc.effective, ["providers", path[1], "api"]);
      const websocket =
        path[2] === "models" && getPath(doc.effective, [...path.slice(0, 4), "websocket"]);
      return api === "openai_responses" && !websocket;
    }
    case "summary": {
      // 与请求构建一致，未指定 summary 时先读旧字段 generate_summary。
      const legacy = getPath(doc.effective, [...path.slice(0, -1), "generate_summary"]);
      return typeof legacy === "string" ? legacy : "auto";
    }
    default:
      return "medium";
  }
}

function fieldPathKey(field: ConfigField): string {
  return field.path.join(".");
}

export function RequestParamsEditor({
  fields,
  rawFields,
  doc,
  renderField,
}: {
  fields: ConfigField[];
  rawFields: ConfigField[];
  doc: SettingsDocument;
  renderField: (field: ConfigField, paramDefault?: string | boolean) => React.ReactNode;
}) {
  const t = useT();
  const [pinned, setPinned] = useState<string[]>([]);
  const [pickerOpen, setPickerOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [showRaw, setShowRaw] = useState(false);

  const headersField = rawFields.find((field) => field.path.at(-1) === "headers");
  const { commonFields, activeFields, remaining, configuredCount } = useMemo(() => {
    const common: ConfigField[] = [];
    const activeFields: ConfigField[] = [];
    const remaining: ConfigField[] = [];
    let configuredCount = 0;
    for (const field of fields) {
      const { path } = field;
      const compat = path.lastIndexOf("compat");
      const configured =
        getPath(doc.document, path) !== undefined ||
        getPath(doc.inherited, path) !== undefined ||
        (compat >= 0 &&
          getPath(doc.effective, [...path.slice(0, 2), ...path.slice(compat + 1)]) !== undefined);
      if (configured) configuredCount++;

      const body = path.lastIndexOf("extra_body");
      const index = body < 0 ? -1 : COMMON_PARAMS.indexOf(path.slice(body + 1).join("."));
      if (index >= 0) common[index] = field;
      else if (configured || pinned.includes(fieldPathKey(field))) activeFields.push(field);
      else remaining.push(field);
    }
    return { commonFields: common.filter(Boolean), activeFields, remaining, configuredCount };
  }, [fields, pinned, doc]);

  const needle = query.trim().toLowerCase();
  const available = needle
    ? remaining.filter((field) =>
        `${field.label} ${field.description}`.toLowerCase().includes(needle),
      )
    : remaining;

  const pinField = (field: ConfigField) => {
    const key = fieldPathKey(field);
    setPinned((prev) => (prev.includes(key) ? prev : [...prev, key]));
    setPickerOpen(false);
    setQuery("");
  };

  const removeField = async (field: ConfigField) => {
    if (getPath(doc.document, field.path) !== undefined) {
      const saved = await writeField(field.path, undefined);
      if (!saved) return;
    }
    setPinned((prev) => prev.filter((key) => key !== fieldPathKey(field)));
  };

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="min-w-0">
          <h4 className="text-xs font-medium text-text-tertiary">
            {t("sp.params_title")} · {configuredCount}/{fields.length}
          </h4>
          <p className="mt-0.5 text-xs leading-5 text-muted-foreground">{t("sp.params_desc")}</p>
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          {rawFields.length > 0 && (
            <Button
              type="button"
              size="xs"
              variant={showRaw ? "secondary" : "ghost"}
              onClick={() => setShowRaw((prev) => !prev)}
            >
              <Code2Icon className="size-3.5" />
              Raw JSON
            </Button>
          )}
          {!showRaw && (
            <Popover open={pickerOpen} onOpenChange={setPickerOpen}>
              <PopoverTrigger asChild>
                <Button
                  type="button"
                  size="xs"
                  variant="secondary"
                  disabled={remaining.length === 0}
                >
                  <PlusIcon className="size-3.5" />
                  {t("sp.add_param")}
                </Button>
              </PopoverTrigger>
              <PopoverContent align="end" className="w-80 p-0">
                <div className="flex items-center gap-2 border-b border-border-subtle px-2.5 py-2">
                  <SearchIcon className="size-3.5 shrink-0 text-text-tertiary" />
                  <input
                    value={query}
                    onChange={(event) => setQuery(event.target.value)}
                    placeholder={t("sp.param_search_ph", { n: available.length })}
                    className="h-6 min-w-0 flex-1 bg-transparent text-ui outline-none placeholder:text-text-tertiary"
                  />
                </div>
                <ul className="max-h-64 overflow-y-auto p-1">
                  {available.length === 0 ? (
                    <li className="px-2.5 py-4 text-center text-xs text-text-tertiary">
                      {t("sp.no_param_match")}
                    </li>
                  ) : (
                    available.map((field) => (
                      <li key={fieldPathKey(field)}>
                        <button
                          type="button"
                          onClick={() => pinField(field)}
                          className="flex w-full flex-col rounded-md px-2.5 py-1.5 text-left transition-colors hover:bg-surface-hover"
                        >
                          <span className="truncate font-mono text-xs text-foreground">
                            {field.label}
                          </span>
                          {field.description && (
                            <span className="line-clamp-1 text-2xs text-text-tertiary">
                              {field.description}
                            </span>
                          )}
                        </button>
                      </li>
                    ))
                  )}
                </ul>
              </PopoverContent>
            </Popover>
          )}
        </div>
      </div>

      {(showRaw || commonFields.length > 0) && (
        <div className="divide-y divide-border-subtle rounded-xl bg-card px-4 ring-1 ring-inset ring-border-subtle">
          {(showRaw ? rawFields : commonFields).map((field) => (
            <div key={fieldPathKey(field)}>
              {renderField(field, showRaw ? undefined : commonParamDefault(doc, field.path))}
            </div>
          ))}
        </div>
      )}
      {!showRaw && commonFields.length === 0 && activeFields.length === 0 && (
        <div className="rounded-xl bg-card px-4 py-5 text-center text-xs text-text-tertiary ring-1 ring-inset ring-border-subtle">
          {t("sp.params_empty")}
        </div>
      )}
      {!showRaw && activeFields.length > 0 && (
        <div className="divide-y divide-border-subtle rounded-xl bg-card px-4 ring-1 ring-inset ring-border-subtle">
          {activeFields.map((field) => (
            <div key={fieldPathKey(field)} className="flex items-start gap-2">
              <div className="min-w-0 flex-1">{renderField(field)}</div>
              {(pinned.includes(fieldPathKey(field)) ||
                getPath(doc.document, field.path) !== undefined) && (
                <IconButton
                  size="xs"
                  className="mt-3 shrink-0"
                  label={t("sp.remove_param", { name: field.label })}
                  onClick={() => void removeField(field)}
                >
                  <Trash2Icon />
                </IconButton>
              )}
            </div>
          ))}
        </div>
      )}
      {!showRaw && headersField && (
        <section className="mt-3 flex flex-col gap-1.5">
          <h4 className="px-0.5 text-xs font-medium text-text-tertiary">Headers</h4>
          <div className="rounded-xl bg-card p-4 ring-1 ring-inset ring-border-subtle">
            <KeyValueEditor
              path={headersField.path}
              explicit={getPath(doc.document, headersField.path)}
              fallback={getPath(doc.inherited, headersField.path)}
            />
          </div>
        </section>
      )}
    </div>
  );
}

/** 从配置中推断 effort_map 应展示的固定键（内置等级 + 当前模型自定义等级）。 */
export function effortMapKeys(doc: SettingsDocument, path: string[]): string[] {
  const keys: string[] = [...EFFORT_MAP_KEYS];
  const compatIdx = path.indexOf("compat");
  if (compatIdx > 0) {
    const levels = getPath(doc.effective, [...path.slice(0, compatIdx), "thinking_levels"]);
    if (Array.isArray(levels)) {
      for (const item of levels) {
        if (
          typeof item === "string" &&
          item !== "persistent" &&
          item !== "off" &&
          !keys.includes(item)
        )
          keys.push(item);
      }
    }
  }
  return keys;
}
