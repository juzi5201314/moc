// 设置字段：一行一个配置项，左侧标签与说明，右侧编辑器；改动即保存。
// 显示规则：
// - 默认/继承值以柔和排版与干净真实值呈现，不拼冗长的 "Default · 继承自 ..." 前缀；
// - 2–4 项短枚举自动升级为带滑动胶囊的 SegmentedControl，一步点选；
// - 字节字段自动使用 ByteSizeEditor 提供 KiB/MiB/GiB 人类可读回显；
// - 字符串列表自动使用 StringListEditor 支持多条增删与多行粘贴；
// - 高级选项位于按钮正下方，通过 FoldPanel 原地展开，避免向已滚过区域插入。

import {
  ArrowRightIcon,
  CheckIcon,
  ChevronDownIcon,
  Loader2Icon,
  RefreshCwIcon,
} from "lucide-react";
import { type ReactNode, useEffect, useId, useMemo, useState } from "react";
import { AnimatedHeight, FoldPanel, useDelayedFlag } from "@/components/common/motion";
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
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { type MsgKey, useT } from "@/lib/i18n";
import { autoPricingOf, autoPricingOriginOf } from "@/lib/models";
import { navigate } from "@/lib/route";
import {
  choiceLabel,
  formatField,
  getPath,
  isByteField,
  parseField,
  valuesEqual,
} from "@/lib/settings-doc";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type {
  ChoiceOption,
  ConfigAction,
  ConfigField,
  ConfigReply,
  ConfigScope,
  SettingsDocument,
} from "@/protocol/types";
import { selectModels, useConnection } from "@/store/connection";
import { useUi } from "@/store/ui";
import { useBrowserChoices, useShellChoices } from "./discovery";
import { NetworkRouteEditor } from "./network-route-editor";
import {
  ApiKeyInput,
  EndpointEditor,
  effortMapKeys,
  KeyValueEditor,
  PricingEditor,
  ThinkingLevelsEditor,
  TokenCountEditor,
} from "./provider-widgets";
import {
  AdvancedDisclosure,
  ByteSizeEditor,
  FieldResetButton,
  SegmentedControl,
  StringListEditor,
  useTextDraft,
} from "./settings-controls";
import { SettingsLoading } from "./settings-loading";
import { captureExecutableWrite, selectBrowser, useSettings, writeField } from "./settings-store";

const CUSTOM_LANG = "__custom__";

const TITLE_LANG_PRESETS: readonly { value: string; label?: string }[] = [
  { value: "auto" },
  { value: "zh", label: "中文" },
  { value: "en", label: "English" },
  { value: "ja", label: "日本語" },
  { value: "ko", label: "한국어" },
  { value: "fr", label: "Français" },
  { value: "de", label: "Deutsch" },
  { value: "es", label: "Español" },
];

const TITLE_LANG_PRESET_SET = new Set(TITLE_LANG_PRESETS.map((item) => item.value));

/** 解析 `"zsh (/bin/zsh)"` 形式的 shell 选项标签为名称与路径，便于双栏对齐展示。 */
function splitShellOption(option: ChoiceOption): { name: string; path: string | null } {
  const suffix = ` (${option.value})`;
  if (option.label.endsWith(suffix)) {
    return {
      name: option.label.slice(0, -suffix.length),
      path: option.value,
    };
  }
  return { name: option.label, path: option.label === option.value ? null : option.value };
}

/** 精简 `"Auto（zsh (/usr/bin/zsh)）"` 或 `"Auto (bash (/bin/bash))"` 为 `"Auto · zsh"` 防止触发器内严重截断。 */
function compactAutoShellLabel(label: string): string {
  const match = /^Auto\s*[（(]([^()（）]+)(?:\s*\([^)]+\))?[)）]$/.exec(label.trim());
  if (match) return `Auto · ${match[1].trim()}`;
  return label;
}

/**
 * `[tools.bash].shell` 编辑器：Popover 下拉展示探测到的可用 shell 与末项自定义路径输入框，
 * 提交后当场调用 `test_shell` 校验可用性，通过再保存。
 */
function BashShellEditor({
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
  const scope = useSettings((state) => state.scope);
  const { data, loading, error, load } = useShellChoices();
  const showRefresh = useDelayedFlag(loading && Boolean(data));
  const options = data ?? (field.kind.type === "choice" ? field.kind.options : []);
  const autoOption = options.find((option) => option.value === "auto");
  const detectedOptions = options.filter((option) => option.value !== "auto");

  const explicitText = typeof explicit === "string" ? explicit.trim() : "";
  const overridden = explicit !== undefined;
  const fallbackText = typeof fallback === "string" && fallback.trim() ? fallback.trim() : "auto";
  const effectiveText = overridden ? explicitText || "auto" : fallbackText;
  const isCustomExplicit =
    explicitText !== "" &&
    explicitText !== "auto" &&
    !detectedOptions.some((item) => item.value === explicitText);

  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useTextDraft(isCustomExplicit ? explicitText : "");
  const [testing, setTesting] = useState<string | null>(null);
  const showTesting = useDelayedFlag(testing !== null);
  const [localError, setLocalError] = useState<string | null>(null);
  const [verified, setVerified] = useState<string | null>(null);

  useEffect(() => {
    void explicitText;
    setLocalError(null);
    if (!overridden) setVerified(null);
  }, [explicitText, overridden]);

  const optionLabel = (value: string) => {
    if (value === "auto") {
      return compactAutoShellLabel(autoOption?.label ?? t("common.auto"));
    }
    const found = detectedOptions.find((option) => option.value === value);
    if (found) {
      const { name } = splitShellOption(found);
      return name;
    }
    return value;
  };

  const triggerLabel = optionLabel(effectiveText);
  const isDefaultState = !overridden || effectiveText === fallbackText;

  const selectAuto = async () => {
    if (testing !== null) return;
    setLocalError(null);
    setVerified(null);
    onError(null);
    const nextValue = fallbackText === "auto" ? undefined : "auto";
    const saved = await writeField(field.path, nextValue);
    if (saved) {
      setDraft(null);
      setOpen(false);
    }
  };

  const testAndCommit = async (candidate: string, marker: string) => {
    const trimmed = candidate.trim();
    if (!trimmed || testing !== null) return;
    if (
      [...trimmed].some((ch) => {
        const code = ch.charCodeAt(0);
        return code < 32 || code === 127;
      })
    ) {
      const msg = t("ss.shell_custom_err");
      setLocalError(msg);
      onError(msg);
      return;
    }
    const apply = captureExecutableWrite(field.path);
    setTesting(marker);
    setLocalError(null);
    setVerified(null);
    onError(null);
    try {
      const action: ConfigAction = { action: "test_shell", shell: trimmed };
      const reply = await rpc.call<ConfigReply>("config/manage", action);
      if (reply.kind !== "shell_test") {
        throw new Error(t("sd.bad_reply"));
      }
      if (!reply.data.ok) {
        setLocalError(reply.data.message);
        onError(reply.data.message);
        return;
      }
      const saved = await apply(trimmed);
      if (saved) {
        setDraft(null);
        setVerified(reply.data.message);
        setOpen(false);
      }
    } catch (error) {
      const msg = error instanceof Error ? error.message : String(error);
      setLocalError(msg);
      onError(msg);
    } finally {
      setTesting(null);
    }
  };

  return (
    <div className="flex flex-col gap-1">
      <Popover
        open={open}
        onOpenChange={(next) => {
          if (testing !== null) return;
          setOpen(next);
          if (next) {
            setLocalError(null);
            void load();
          }
        }}
      >
        <PopoverTrigger asChild>
          <button
            type="button"
            role="combobox"
            aria-expanded={open}
            aria-label={field.label}
            title={autoOption && effectiveText === "auto" ? autoOption.label : effectiveText}
            className={cn(
              "flex h-8 w-full items-center justify-between gap-2 rounded-lg bg-accent/70 px-2.5 text-left text-ui transition-colors outline-none hover:bg-accent data-[state=open]:bg-accent",
              isDefaultState ? "text-muted-foreground" : "text-foreground",
            )}
          >
            <span className="min-w-0 truncate">{triggerLabel}</span>
            {showTesting ? (
              <Loader2Icon className="size-3.5 shrink-0 animate-spin text-muted-foreground" />
            ) : (
              <ChevronDownIcon className="size-4 shrink-0 opacity-50" />
            )}
          </button>
        </PopoverTrigger>
        <PopoverContent
          align="end"
          sideOffset={4}
          className="w-[max(var(--radix-popover-trigger-width),288px)] max-w-[min(420px,calc(100vw-2rem))] rounded-[10px] bg-popover/95 p-1 backdrop-blur-md shadow-[var(--elevation-popover)]"
        >
          <div className="flex items-center gap-1">
            <button
              type="button"
              disabled={testing !== null}
              onClick={() => void selectAuto()}
              className="relative flex min-w-0 flex-1 cursor-default items-center justify-between gap-2 rounded-md py-1.5 pr-8 pl-2 text-left text-ui transition-colors hover:bg-accent focus-visible:bg-accent focus-visible:outline-none disabled:opacity-50"
            >
              <span className="min-w-0 truncate">{optionLabel("auto")}</span>
              {fallbackText === "auto" && (
                <span className="shrink-0 text-2xs text-text-tertiary">
                  {scope === "project" ? t("sd.scope_global") : t("common.default")}
                </span>
              )}
              {effectiveText === "auto" && (
                <CheckIcon className="absolute right-2 size-4 text-muted-foreground" />
              )}
            </button>
            <Button
              type="button"
              variant="ghost"
              size="icon-xs"
              disabled={loading}
              aria-label={t("ss.shell_rescan")}
              title={t("ss.shell_rescan")}
              onClick={() => void load(true)}
            >
              <RefreshCwIcon className={showRefresh ? "animate-spin" : undefined} />
            </Button>
          </div>
          <AnimatedHeight>
            {loading && !data && (
              <SettingsLoading
                label={t("ss.shell_scanning")}
                className="h-8 justify-start px-2 py-0"
              />
            )}
            {error && <p className="break-words px-2 py-1 text-xs text-destructive">{error}</p>}
            <div
              className={cn("max-h-52 overflow-y-auto", data && "moc-fade-in")}
              aria-busy={loading}
            >
              {detectedOptions.map((option) => {
                const { name, path } = splitShellOption(option);
                const active = effectiveText === option.value;
                const isFallback = fallbackText === option.value;
                const busy = showTesting && testing === option.value;
                return (
                  <button
                    key={option.value}
                    type="button"
                    disabled={testing !== null}
                    onClick={() => void testAndCommit(option.value, option.value)}
                    className="relative flex w-full cursor-default items-center gap-2 rounded-md py-1.5 pr-8 pl-2 text-left text-ui transition-colors hover:bg-accent focus-visible:bg-accent focus-visible:outline-none disabled:opacity-50"
                  >
                    <span className="shrink-0 font-medium text-foreground">{name}</span>
                    {path && (
                      <span className="min-w-0 flex-1 truncate font-mono text-xs text-muted-foreground">
                        {path}
                      </span>
                    )}
                    {isFallback && (
                      <span className="shrink-0 text-2xs text-text-tertiary">
                        {scope === "project" ? t("sd.scope_global") : t("common.default")}
                      </span>
                    )}
                    {busy ? (
                      <Loader2Icon className="absolute right-2 size-3.5 animate-spin text-muted-foreground" />
                    ) : active ? (
                      <CheckIcon className="absolute right-2 size-4 text-muted-foreground" />
                    ) : null}
                  </button>
                );
              })}
            </div>
          </AnimatedHeight>
          <div className="my-1 h-px bg-border-subtle" />
          <div className="space-y-1.5 p-1.5">
            <div className="flex items-center justify-between text-2xs font-medium text-text-tertiary">
              <span>{t("ss.shell_custom")}</span>
              {data && isCustomExplicit && <CheckIcon className="size-3.5 text-muted-foreground" />}
            </div>
            <div className="flex flex-wrap items-center gap-1.5">
              <Input
                type="text"
                value={draft}
                placeholder={t("ss.shell_custom_ph")}
                aria-label={t("ss.shell_custom")}
                autoComplete="off"
                spellCheck={false}
                disabled={testing !== null}
                onChange={(event) => {
                  setDraft(event.target.value);
                  if (localError) setLocalError(null);
                }}
                onKeyDown={(event) => {
                  if (event.key === "Enter") {
                    event.preventDefault();
                    void testAndCommit(draft, "__custom__");
                  }
                }}
                className="h-8 min-w-0 basis-40 flex-1 rounded-md font-mono text-xs"
              />
              <Button
                type="button"
                size="xs"
                variant="success"
                disabled={testing !== null || !draft.trim()}
                onClick={() => void testAndCommit(draft, "__custom__")}
                className="h-8 shrink-0 px-2.5 text-xs"
              >
                {showTesting && testing === "__custom__" ? (
                  <Loader2Icon className="size-3.5 animate-spin" />
                ) : (
                  t("ss.shell_apply")
                )}
              </Button>
            </div>
            {showTesting && (
              <p className="text-xs text-muted-foreground">{t("ss.shell_checking")}</p>
            )}
            {localError && (
              <p className="break-words text-xs leading-4 text-destructive">{localError}</p>
            )}
          </div>
        </PopoverContent>
      </Popover>
      {verified && (
        <p className="flex items-center gap-1 text-xs text-success" title={verified}>
          <CheckIcon className="size-3 shrink-0" />
          <span className="min-w-0 truncate">{verified}</span>
        </p>
      )}
    </div>
  );
}

/** 标题生成语言编辑器：触发器直接显示干净语言名，选择 Custom 时平滑展开自由输入框。 */
function TitleLanguageEditor({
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
  const scope = useSettings((state) => state.scope);
  const explicitText = typeof explicit === "string" ? explicit.trim() : "";
  const fallbackText = typeof fallback === "string" && fallback.trim() ? fallback.trim() : "auto";
  const effectiveText = explicitText || fallbackText;
  const isCustomExplicit = explicitText !== "" && !TITLE_LANG_PRESET_SET.has(explicitText);
  const [customMode, setCustomMode] = useState(isCustomExplicit);
  const [draft, setDraft] = useState(isCustomExplicit ? explicitText : "");

  useEffect(() => {
    setCustomMode(isCustomExplicit);
    setDraft(isCustomExplicit ? explicitText : "");
  }, [explicitText, isCustomExplicit]);

  const presetLabel = (value: string) => {
    if (value === "auto") return t("common.auto");
    return TITLE_LANG_PRESETS.find((item) => item.value === value)?.label ?? value;
  };

  const selectValue = customMode ? CUSTOM_LANG : effectiveText;
  const isDefaultState = !explicitText || explicitText === fallbackText;

  const commitCustom = () => {
    const trimmed = draft.trim();
    if (!trimmed) {
      if (isCustomExplicit) setDraft(explicitText);
      else setCustomMode(false);
      onError(null);
      return;
    }
    if (
      [...trimmed].some((ch) => {
        const code = ch.charCodeAt(0);
        return code < 32 || code === 127;
      })
    ) {
      onError(t("ss.title_lang_custom_err"));
      return;
    }
    onError(null);
    if (trimmed !== explicitText) void writeField(field.path, trimmed);
  };

  return (
    <div className="flex flex-col gap-1.5">
      <Select
        value={selectValue}
        onValueChange={(value) => {
          onError(null);
          if (value === CUSTOM_LANG) {
            setCustomMode(true);
            setDraft(isCustomExplicit ? explicitText : "");
            return;
          }
          setCustomMode(false);
          const next = value === fallbackText && scope === "global" ? undefined : value;
          void writeField(field.path, next);
        }}
      >
        <SelectTrigger
          size="sm"
          className={cn(
            "h-8 w-full rounded-lg text-ui shadow-none",
            isDefaultState && !customMode && "text-muted-foreground",
          )}
          aria-label={field.label}
        >
          <SelectValue>
            {customMode ? draft || t("ss.title_lang_custom") : presetLabel(effectiveText)}
          </SelectValue>
        </SelectTrigger>
        <SelectContent>
          {TITLE_LANG_PRESETS.map((item) => (
            <SelectItem key={item.value} value={item.value}>
              <span className="flex w-full items-center justify-between gap-3">
                <span>{presetLabel(item.value)}</span>
                {item.value === fallbackText && (
                  <span className="text-2xs text-text-tertiary">
                    {scope === "project" ? t("sd.scope_global") : t("common.default")}
                  </span>
                )}
              </span>
            </SelectItem>
          ))}
          <SelectItem value={CUSTOM_LANG}>{t("ss.title_lang_custom")}</SelectItem>
        </SelectContent>
      </Select>
      <FoldPanel open={customMode}>
        <Input
          type="text"
          value={draft}
          placeholder={t("ss.title_lang_custom_ph")}
          aria-label={t("ss.title_lang_custom")}
          autoComplete="off"
          spellCheck={false}
          onChange={(event) => setDraft(event.target.value)}
          onBlur={commitCustom}
          onKeyDown={(event) => {
            if (event.key === "Enter") event.currentTarget.blur();
            if (event.key === "Escape") {
              setDraft(isCustomExplicit ? explicitText : "");
              if (!isCustomExplicit) setCustomMode(false);
              onError(null);
            }
          }}
          className="h-8 rounded-lg text-ui shadow-none"
        />
      </FoldPanel>
    </div>
  );
}

/** 字段在当前范围的显式值与回落值（继承 → 默认）。 */
export function fieldValues(doc: SettingsDocument, path: string[]) {
  const explicit = getPath(doc.document, path);
  const inherited = getPath(doc.inherited, path);
  const compat = path[0] === "providers" && path[2] === "models" && path[4] === "compat";
  const inheritBody =
    path[5] === "extra_body" &&
    (getPath(doc.effective, ["providers", path[1], "api"]) === "decisions" ||
      getPath(doc.effective, [...path.slice(0, 4), "decision"]) !== true);
  const providerDefault =
    compat && (inheritBody || path[5] === "headers" || path[5] === "decision_dialect")
      ? getPath(doc.effective, [...path.slice(0, 2), ...path.slice(5)])
      : undefined;
  const fallback =
    inherited ??
    providerDefault ??
    getPath(doc.defaults, path) ??
    (explicit === undefined ? getPath(doc.effective, path) : undefined);
  return { explicit, fallback, effective: getPath(doc.effective, path) };
}

/** 判断字段是否真正处于「已修改 / 已覆写」态，避免默认态显示无意义的 Reset 按钮。 */
export function isFieldOverridden(
  explicit: unknown,
  fallback: unknown,
  scope: "global" | "project",
): boolean {
  if (explicit === undefined) return false;
  if (scope === "project") return !valuesEqual(explicit, fallback);
  if (fallback === undefined) return true;
  return !valuesEqual(explicit, fallback);
}

export function SettingRow({
  label,
  description,
  title,
  overridden,
  onReset,
  wide,
  compactControl,
  scope: targetScope,
  error,
  children,
}: {
  label: ReactNode;
  description?: string;
  title?: string;
  overridden?: boolean;
  onReset?: () => void;
  scope?: ConfigScope;
  /** 编辑器另起一行占满宽度（多行文本、JSON、列表、定价 4 格）。 */
  wide?: boolean;
  /** 开关、分段器、步进器等固有宽度控件：按内容自适应靠右对齐，给左侧留出充裕空间且永不折行。 */
  compactControl?: boolean;
  error?: string | null;
  children: ReactNode;
}) {
  const t = useT();
  const scope = useSettings((state) => targetScope ?? state.scope);
  return (
    <div className="group/row py-3">
      <div
        className={cn(
          "flex",
          wide
            ? "flex-col gap-2"
            : "flex-col gap-2 md:flex-row md:items-center md:justify-between md:gap-6",
        )}
      >
        <div className="min-w-0 flex-1" title={title}>
          <div className="flex flex-wrap items-center gap-1.5 text-sm font-medium text-foreground">
            <span className="break-words">{label}</span>
            {overridden && scope === "project" && (
              <Badge variant="brand">{t("sf.scope_override")}</Badge>
            )}
            {onReset && <FieldResetButton visible={Boolean(overridden)} onClick={onReset} />}
          </div>
          {description && (
            <p className="mt-0.5 break-words text-xs leading-5 text-muted-foreground">
              {Array.from(description.matchAll(/`([^`]+)`|([^`]+)/g), (match) =>
                match[1] ? (
                  <code
                    key={match.index}
                    className="rounded bg-accent/60 px-1 py-px font-mono text-2xs text-foreground/85"
                  >
                    {match[1]}
                  </code>
                ) : (
                  match[2]
                ),
              )}
            </p>
          )}
        </div>
        <div
          className={cn(
            "min-w-0 shrink-0",
            wide
              ? "w-full"
              : compactControl
                ? "flex w-full justify-start md:w-auto md:max-w-[58%] md:justify-end"
                : "w-full md:w-60 md:max-w-[52%]",
          )}
        >
          {children}
        </div>
      </div>
      {error && <p className="mt-1.5 text-xs text-destructive">{error}</p>}
    </div>
  );
}

/** 文本类编辑器：失焦或回车时解析并保存。 */
function TextEditor({
  field,
  explicitText,
  placeholder,
  onError,
}: {
  field: ConfigField;
  explicitText: string;
  placeholder: string;
  onError: (error: string | null) => void;
}) {
  const t = useT();
  const [draft, setDraft] = useTextDraft(explicitText);
  const multiline =
    field.kind.type === "multiline" || field.kind.type === "object" || field.kind.type === "json";
  const isBaseUrl =
    field.path[0] === "providers" && field.path.length === 3 && field.path[2] === "base_url";

  const commit = () => {
    if (draft === explicitText) {
      setDraft(null);
      return;
    }
    if (isBaseUrl) {
      const trimmed = draft.trim();
      if (trimmed && !trimmed.startsWith("http://") && !trimmed.startsWith("https://")) {
        onError(t("sp.url_scheme_err"));
        return;
      }
    }
    const parsed = parseField(draft, field.kind);
    if (!parsed.ok) {
      onError(parsed.error);
      return;
    }
    onError(null);
    void writeField(field.path, parsed.value);
    setDraft(null);
  };

  const common = {
    value: draft,
    placeholder,
    onBlur: commit,
    "aria-label": field.label,
  };

  if (multiline) {
    return (
      <Textarea
        {...common}
        onChange={(event) => setDraft(event.target.value)}
        onKeyDown={(event) => {
          if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) commit();
        }}
        className={cn(
          "min-h-24 rounded-lg text-ui shadow-none",
          (field.kind.type === "object" || field.kind.type === "json") && "font-mono text-xs",
        )}
      />
    );
  }
  if (field.kind.type === "secret") {
    return (
      <ApiKeyInput
        value={draft}
        placeholder={placeholder}
        ariaLabel={field.label}
        onBlur={commit}
        onChange={setDraft}
        onKeyDown={(event) => {
          if (event.key === "Enter") event.currentTarget.blur();
          if (event.key === "Escape") {
            setDraft(null);
            onError(null);
          }
        }}
      />
    );
  }
  return (
    <Input
      {...common}
      type="text"
      autoComplete="off"
      spellCheck={false}
      onChange={(event) => setDraft(event.target.value)}
      onKeyDown={(event) => {
        if (event.key === "Enter") event.currentTarget.blur();
        if (event.key === "Escape") {
          setDraft(null);
          onError(null);
        }
      }}
      className={cn(
        "h-8 rounded-lg text-ui shadow-none",
        ["integer", "number", "signed_integer", "signed_number"].includes(field.kind.type) &&
          "font-mono tabular-nums",
      )}
    />
  );
}

/** 判断一个 choice 枚举是否适合用现代 SegmentedControl（2–4 个短标签选项，一步点选）。 */
function shouldUseSegmented(field: ConfigField, options: ChoiceOption[]): boolean {
  const leaf = field.path.at(-1);
  // 协议 API 列表保持下拉以便辨识完整协议名。
  if (leaf === "api") return false;
  if (options.length < 2 || options.length > 4) return false;
  const totalLen = options.reduce((acc, opt) => acc + choiceLabel(opt).length, 0);
  const maxLen = Math.max(...options.map((opt) => choiceLabel(opt).length));
  return maxLen <= 16 && totalLen <= 44;
}

// 浏览器分区使用完整探测报告，搜索命中的路径行才需要单独订阅下拉候选。
function BrowserExecutableRow({ field, doc }: { field: ConfigField; doc: SettingsDocument }) {
  const browser = useBrowserChoices();
  return <FieldRow field={field} doc={doc} browser={browser} />;
}
export function FieldRow({
  field,
  doc,
  labelOverride,
  descriptionOverride,
  paramDefault,
  browser,
}: {
  field: ConfigField;
  doc: SettingsDocument;
  labelOverride?: ReactNode;
  descriptionOverride?: string;
  paramDefault?: string | boolean;
  browser?: ReturnType<typeof useBrowserChoices.getState>;
}) {
  const t = useT();
  const network = field.path[0] === "network";
  const scope = useSettings((state) => (network ? "global" : state.scope));
  const models = useConnection(selectModels);
  const [error, setError] = useState<string | null>(null);
  const fieldId = useId();
  const { explicit, fallback = paramDefault } = fieldValues(doc, field.path);
  const cdp = browser ? fieldValues(doc, ["tools", "browser", "cdp_url"]) : undefined;
  const overridden =
    cdp?.explicit !== undefined ||
    (paramDefault !== undefined
      ? explicit !== undefined
      : isFieldOverridden(explicit, fallback, scope));
  const reset = () => {
    setError(null);
    if (browser) void selectBrowser(undefined, scope);
    else void writeField(field.path, undefined, scope);
  };
  const kind = field.kind;
  const leaf = field.path.at(-1);
  const isModelField =
    (field.path[0] === "providers" && field.path[2] === "models" && field.path.length === 5) ||
    (field.path[0] === "defaults" && field.path[1] === "models" && field.path.length === 4);
  const isProviderEndpoint =
    field.path[0] === "providers" && field.path.length === 3 && leaf === "endpoint";
  const isHeadersKv = kind.type === "object" && leaf === "headers";
  const isEffortMap = kind.type === "object" && leaf === "effort_map";
  const isTokenCount = isModelField && (leaf === "context_window" || leaf === "max_output_tokens");
  const isPricing = isModelField && leaf === "pricing";
  const isThinkingLevels = isModelField && leaf === "thinking_levels";
  const isTitleLanguage =
    field.path.length === 2 && field.path[0] === "session" && leaf === "title_language";
  const isBashShell =
    field.path.length === 3 &&
    field.path[0] === "tools" &&
    field.path[1] === "bash" &&
    leaf === "shell";
  const isByteNumeric =
    (kind.type === "integer" || kind.type === "number") && isByteField(field.path);

  let editor: ReactNode;
  let wide =
    kind.type === "multiline" ||
    kind.type === "object" ||
    kind.type === "json" ||
    kind.type === "strings";
  let compactControl = false;

  if (network && kind.type === "choice") {
    const value = String(explicit ?? fallback);
    editor = (
      <NetworkRouteEditor
        key={value}
        field={field}
        options={kind.options}
        value={value}
        fallback={fallback}
        onError={setError}
      />
    );
  } else if (isBashShell) {
    wide = false;
    editor = (
      <BashShellEditor field={field} explicit={explicit} fallback={fallback} onError={setError} />
    );
  } else if (isTitleLanguage) {
    wide = false;
    editor = (
      <TitleLanguageEditor
        field={field}
        explicit={explicit}
        fallback={fallback}
        onError={setError}
      />
    );
  } else if (isPricing) {
    wide = true;
    const providerModelId =
      field.path[0] === "providers" && field.path[2] === "models" && field.path.length === 5
        ? `${field.path[1]}/${field.path[3]}`
        : null;
    const matchedModel = providerModelId
      ? models.find((item) => item.id === providerModelId)
      : undefined;
    const autoPricing = autoPricingOf(matchedModel);
    const autoOrigin = autoPricingOriginOf(matchedModel);
    editor = (
      <PricingEditor
        path={field.path}
        explicit={explicit}
        fallback={fallback}
        autoPricing={autoPricing}
        autoOrigin={autoOrigin}
        onError={setError}
      />
    );
  } else if (isModelField && leaf === "input") {
    const decision =
      getPath(doc.effective, [...field.path.slice(0, -1), "decision"]) === true ||
      (field.path[0] === "providers" &&
        getPath(doc.effective, ["providers", field.path[1], "api"]) === "decisions");
    const inputs = decision ? ["text", "image"] : ["text", "image", "audio", "video"];
    const current = explicit ?? fallback;
    const selected = Array.isArray(current) ? current : ["text"];
    const api =
      field.path[0] === "providers"
        ? getPath(doc.effective, ["providers", field.path[1], "api"])
        : undefined;
    wide = true;
    editor = (
      <div className="flex flex-wrap gap-x-5 gap-y-2">
        {inputs.map((key) => {
          const checked = selected.includes(key);
          const unsupported =
            (key === "video" && api === "openai_chat") ||
            ((key === "video" || key === "audio") && api === "anthropic_messages");
          return (
            <label
              key={key}
              htmlFor={`${fieldId}-${key}`}
              className="flex items-center gap-2 text-ui capitalize"
            >
              <Switch
                id={`${fieldId}-${key}`}
                checked={checked}
                disabled={checked ? selected.length === 1 : unsupported}
                onCheckedChange={(on) =>
                  void writeField(
                    field.path,
                    inputs.filter((item) => (item === key ? on : selected.includes(item))),
                  )
                }
              />
              {key}
            </label>
          );
        })}
      </div>
    );
  } else if (isThinkingLevels) {
    wide = true;
    editor = (
      <ThinkingLevelsEditor
        path={field.path}
        responses={
          field.path[0] === "providers" &&
          getPath(doc.effective, ["providers", field.path[1], "api"]) === "openai_responses"
        }
        explicit={explicit}
        fallback={fallback}
        onError={setError}
      />
    );
  } else if (isProviderEndpoint) {
    wide = false;
    const rawApi = getPath(doc.effective, ["providers", field.path[1], "api"]);
    const providerApi = typeof rawApi === "string" ? rawApi : undefined;
    editor = (
      <EndpointEditor
        path={field.path}
        api={providerApi}
        explicit={explicit}
        fallback={fallback}
        onError={setError}
      />
    );
  } else if (isHeadersKv) {
    wide = true;
    editor = <KeyValueEditor path={field.path} explicit={explicit} fallback={fallback} />;
  } else if (isEffortMap) {
    wide = true;
    editor = (
      <KeyValueEditor
        path={field.path}
        explicit={explicit}
        fallback={fallback}
        fixedKeys={effortMapKeys(doc, field.path)}
        allowCustom={false}
        compactGrid
      />
    );
  } else if (isTokenCount) {
    wide = false;
    editor = (
      <TokenCountEditor field={field} explicit={explicit} fallback={fallback} onError={setError} />
    );
  } else if (isByteNumeric) {
    wide = false;
    editor = (
      <ByteSizeEditor field={field} explicit={explicit} fallback={fallback} onError={setError} />
    );
  } else if (kind.type === "strings") {
    wide = true;
    editor = (
      <StringListEditor field={field} explicit={explicit} fallback={fallback} scope={scope} />
    );
  } else if (kind.type === "bool") {
    wide = false;
    compactControl = true;
    const checked = Boolean(explicit !== undefined ? explicit : fallback);
    editor = (
      <div className="flex items-center justify-end gap-3">
        {field.path.join(".") === "tools.report.enabled" && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => {
              useUi.getState().set({ settings: { open: false } });
              navigate("reports");
            }}
          >
            {t("reports.open")}
            <ArrowRightIcon aria-hidden="true" />
          </Button>
        )}
        <Switch
          checked={checked}
          onCheckedChange={(next) => {
            const shouldClear =
              scope === "global" && fallback !== undefined && next === Boolean(fallback);
            void writeField(field.path, shouldClear ? undefined : next);
          }}
          aria-label={field.label}
        />
      </div>
    );
  } else if (kind.type === "optional_bool") {
    wide = false;
    compactControl = true;
    const current = paramDefault === undefined ? explicit : (explicit ?? fallback);
    const options = [
      { value: "true", label: t("common.on") },
      { value: "false", label: t("common.off") },
    ];
    if (paramDefault === undefined) {
      const auto = t("common.auto");
      const inherited =
        typeof fallback === "boolean" ? t(fallback ? "common.on" : "common.off") : null;
      options.unshift({ value: "auto", label: inherited ? `${auto} (${inherited})` : auto });
    }
    editor = (
      <SegmentedControl
        value={typeof current === "boolean" ? String(current) : "auto"}
        ariaLabel={field.label}
        onChange={(next) =>
          void writeField(field.path, next === "auto" ? undefined : next === "true")
        }
        options={options}
      />
    );
  } else if (kind.type === "choice") {
    wide = false;
    const options = browser?.data ?? kind.options;
    const fallbackText = formatField(fallback, kind);
    const effectiveText =
      String(cdp?.explicit ?? cdp?.fallback ?? "").trim() ||
      (explicit !== undefined ? formatField(explicit, kind) : fallbackText);
    const isDefaultState = !overridden;

    if (field.path.join(".") === "sandbox.default_mode") {
      compactControl = true;
      const workspace = options.some((opt) => opt.value === "workspace");
      const strict = options.some((opt) => opt.value === "workspace_only");
      const inWorkspace = effectiveText === "workspace" || effectiveText === "workspace_only";
      const writeMode = (mode: string) =>
        void writeField(field.path, scope === "global" && mode === fallbackText ? undefined : mode);
      const available = options.some((opt) => opt.value === effectiveText);
      const selected = inWorkspace ? "workspace" : effectiveText;
      const choices = options
        .filter((opt) => opt.value !== "workspace_only" || !workspace)
        .map((opt) => {
          if (opt.value === "workspace_only") {
            return { value: "workspace", label: t("perm.workspace"), title: opt.label };
          }
          return { value: opt.value, label: choiceLabel(opt) };
        });
      editor = (
        <div className="flex min-w-0 flex-col items-start gap-2 md:items-end">
          <SegmentedControl
            className="flex-nowrap max-md:[&>button]:px-2"
            ariaLabel={field.label}
            value={available ? selected : ""}
            options={choices}
            onChange={(mode) =>
              writeMode(mode === "workspace" && !workspace ? "workspace_only" : mode)
            }
          />
          {available && inWorkspace && (
            <div className="flex items-center gap-2 text-xs text-muted-foreground">
              {t("perm.strict")}
              <Switch
                aria-label={t("perm.strict")}
                size="sm"
                checked={effectiveText === "workspace_only"}
                disabled={!workspace || !strict}
                onCheckedChange={(checked) => writeMode(checked ? "workspace_only" : "workspace")}
              />
              {(!workspace || !strict) && <span>{t("perm.locked")}</span>}
            </div>
          )}
          {!available && <span className="text-xs text-warn">{t("perm.unavailable")}</span>}
        </div>
      );
    } else if (!browser && shouldUseSegmented(field, options)) {
      compactControl = true;
      editor = (
        <SegmentedControl
          value={effectiveText}
          ariaLabel={field.label}
          onChange={(next) => {
            const shouldClear =
              paramDefault === undefined && scope === "global" && next === fallbackText;
            void writeField(field.path, shouldClear ? undefined : next);
          }}
          options={options.map((opt) => ({
            value: opt.value,
            label: choiceLabel(opt),
            title: opt.value !== opt.label ? opt.value : undefined,
          }))}
        />
      );
    } else {
      const currentOption = options.find((opt) => opt.value === effectiveText);
      editor = (
        <Select
          value={effectiveText || undefined}
          onOpenChange={(open) => {
            if (open && browser) void browser.load();
          }}
          onValueChange={(value) => {
            if (browser) {
              void selectBrowser(value, scope);
              return;
            }
            const shouldClear = scope === "global" && value === fallbackText;
            void writeField(field.path, shouldClear ? undefined : value);
          }}
        >
          <SelectTrigger
            size="sm"
            className={cn(
              "h-8 w-full rounded-lg text-ui shadow-none",
              isDefaultState && "text-muted-foreground",
            )}
            aria-label={field.label}
          >
            <SelectValue placeholder={t("sf.unset")}>
              {currentOption ? choiceLabel(currentOption) : effectiveText || t("sf.unset")}
            </SelectValue>
          </SelectTrigger>
          <SelectContent>
            {options.map((option) => (
              <SelectItem key={option.value} value={option.value}>
                <span className="flex w-full items-center justify-between gap-3">
                  <span>{choiceLabel(option)}</span>
                  {option.value === fallbackText && (
                    <span className="text-2xs text-text-tertiary">
                      {scope === "project" ? t("sd.scope_global") : t("common.default")}
                    </span>
                  )}
                </span>
              </SelectItem>
            ))}
            {browser?.loading && !browser.data && (
              <SettingsLoading label={t("brs.scanning")} className="h-8 justify-start px-2 py-0" />
            )}
            {browser?.error && (
              <p className="px-2 py-1 text-xs text-destructive">{browser.error}</p>
            )}
          </SelectContent>
        </Select>
      );
    }
  } else {
    const fallbackText = formatField(fallback, kind);
    const placeholder =
      kind.type === "secret"
        ? fallback
          ? t("sf.inherited_ph")
          : t("sf.unset")
        : fallbackText
          ? fallbackText
          : t("sf.unset");
    editor = (
      <TextEditor
        field={field}
        explicitText={formatField(explicit, kind)}
        placeholder={placeholder}
        onError={setError}
      />
    );
  }

  return (
    <SettingRow
      label={labelOverride ?? field.label}
      description={descriptionOverride ?? field.description}
      title={field.path.join(".")}
      scope={scope}
      overridden={overridden}
      onReset={reset}
      wide={wide}
      compactControl={compactControl}
      error={error}
    >
      {editor}
    </SettingRow>
  );
}

const GROUP_TITLES: Record<string, MsgKey> = {
  compaction: "sg.compaction",
  agents: "sg.agents",
  plugins: "sg.plugins",
  mcp: "sg.mcp",
  skills: "sg.skills",
  sandbox: "sg.sandbox",
  session: "sg.session",
  tools: "sg.tools",
  "compaction.threshold": "sg.compaction_threshold",
  "compaction.shake": "sg.compaction_shake",
  "compaction.shake.target": "sg.compaction_shake_target",
  limits: "sg.limits",
  "tools.bash": "sg.tools_bash",
  "tools.bash.limits": "sg.tools_bash_limits",
  "tools.browser": "sg.tools_browser",
  "tools.edit": "sg.tools_edit",
  "tools.find": "sg.tools_find",
  "tools.grep": "sg.tools_grep",
  "tools.job": "sg.tools_job",
  "tools.output": "sg.tools_output",
  "tools.ptc": "sg.tools_ptc",
  "tools.read": "sg.tools_read",
  "tools.report": "sg.tools_report",
  "tools.todo": "sg.tools_todo",
  "tools.write": "sg.tools_write",
  web_fetch: "sg.web_fetch",
  workspace: "sg.workspace",
  "session.retention": "sg.session_retention",
  context_files: "sg.context_files",
  system_prompt: "sg.system_prompt",
  git: "sg.git",
  "plugins.limits": "sg.plugins_limits",
  retry: "sg.retry",
  compat: "sg.compat",
  "compat.thinking": "sg.compat_thinking",
  headers: "sg.headers",
  extra_body: "sg.extra_body",
  "extra_body.reasoning": "sg.eb_reasoning",
  "extra_body.thinking": "sg.eb_thinking",
  "extra_body.text": "sg.eb_text",
  "extra_body.text.format": "sg.eb_text_format",
  "extra_body.response_format": "sg.eb_response_format",
  "extra_body.response_format.json_schema": "sg.eb_response_format_json",
  "extra_body.output_config": "sg.eb_output_config",
  "extra_body.output_config.format": "sg.eb_output_config_format",
  "extra_body.metadata": "sg.eb_metadata",
  "extra_body.prediction": "sg.eb_prediction",
  "extra_body.prompt": "sg.eb_prompt",
  "extra_body.prompt_cache_options": "sg.eb_prompt_cache",
  "extra_body.cache_control": "sg.eb_cache_control",
  "extra_body.stream_options": "sg.eb_stream_options",
  "extra_body.tool_choice": "sg.eb_tool_choice",
  "extra_body.moderation": "sg.eb_moderation",
  "extra_body.moderation.policy.input": "sg.eb_mod_input",
  "extra_body.moderation.policy.output": "sg.eb_mod_output",
  "extra_body.image": "sg.eb_image",
  "extra_body.access_programs": "sg.eb_access_programs",
  "extra_body.diagnostics": "sg.eb_diagnostics",
};

/** 字段归组：保留路径分段，避免含点号的 model ID（如 `gpt-5.4`）被误切。 */
function groupSegments(path: string[], strip: number): string[] {
  const parent = path.slice(strip, -1);
  if (parent[0] === "compat" && ["extra_body", "headers"].includes(parent[1])) parent.shift();
  return parent;
}

function formatGroupTitle(segments: string[], t: ReturnType<typeof useT>): string {
  const dotKey = segments.join(".");
  if (GROUP_TITLES[dotKey]) return t(GROUP_TITLES[dotKey]);
  if (segments[0] === "providers" && segments[2] === "models" && segments.length >= 4) {
    const rest = segments.slice(4);
    return rest.length > 0
      ? `${segments[1]} / ${segments[3]} · ${rest.join(".")}`
      : `${segments[1]} / ${segments[3]}`;
  }
  if (segments[0] === "defaults" && segments[1] === "models" && segments.length >= 3) {
    const rest = segments.slice(3);
    return rest.length > 0
      ? `defaults / ${segments[2]} · ${rest.join(".")}`
      : `defaults / ${segments[2]}`;
  }
  return segments.at(-1) ?? "";
}

function groupFields(fields: ConfigField[], strip: number) {
  const result: { key: string; segments: string[]; fields: ConfigField[] }[] = [];
  for (const field of fields) {
    const segments = groupSegments(field.path, strip);
    const key = segments.join("\0");
    const group = result.find((item) => item.key === key);
    if (group) group.fields.push(field);
    else result.push({ key, segments, fields: [field] });
  }
  return result;
}

function GroupedCards({
  fields,
  doc,
  strip,
  showGroups,
  forceTitles = false,
}: {
  fields: ConfigField[];
  doc: SettingsDocument;
  strip: number;
  showGroups: boolean;
  /** 高级区独立展开时，哪怕只有 1 个分组也展示所属小节名便于辨识。 */
  forceTitles?: boolean;
}) {
  const t = useT();
  const groups = useMemo(() => groupFields(fields, strip), [fields, strip]);

  return (
    <div className="space-y-4">
      {groups.map((group) => (
        <section key={group.key || "_"} className="space-y-1.5">
          {showGroups && (forceTitles || groups.length > 1) && group.segments.length > 0 && (
            <h3 className="px-0.5 text-xs font-medium text-text-tertiary">
              {formatGroupTitle(group.segments, t)}
            </h3>
          )}
          <div className="divide-y divide-border-subtle rounded-xl bg-card px-4 ring-1 ring-inset ring-border-subtle">
            {group.fields.map((field) => {
              const key = field.path.join("\0");
              return key === "tools\0browser\0executable" ? (
                <BrowserExecutableRow key={key} field={field} doc={doc} />
              ) : (
                <FieldRow key={key} field={field} doc={doc} />
              );
            })}
          </div>
        </section>
      ))}
    </div>
  );
}

export function FieldList({
  fields,
  doc,
  strip = 0,
  showGroups = true,
  includeAdvanced = false,
}: {
  fields: ConfigField[];
  doc: SettingsDocument;
  /** 归组时忽略的前缀段数（例如供应商内字段去掉 `providers.<id>`）。 */
  strip?: number;
  showGroups?: boolean;
  /** 由外层容器直接渲染全部字段（如 Advanced 分区、搜索结果或 Compat 页）。 */
  includeAdvanced?: boolean;
}) {
  const scope = useSettings((state) => state.scope);
  const basicFields = useMemo(
    () => (includeAdvanced ? fields : fields.filter((field) => !field.advanced)),
    [fields, includeAdvanced],
  );
  const advancedFields = useMemo(
    () => (includeAdvanced ? [] : fields.filter((field) => field.advanced)),
    [fields, includeAdvanced],
  );

  const modifiedAdvancedCount = useMemo(
    () =>
      advancedFields.filter((field) => {
        const { explicit, fallback } = fieldValues(doc, field.path);
        return isFieldOverridden(explicit, fallback, scope);
      }).length,
    [advancedFields, doc, scope],
  );

  return (
    <div className="space-y-5">
      {basicFields.length > 0 && (
        <GroupedCards fields={basicFields} doc={doc} strip={strip} showGroups={showGroups} />
      )}
      {advancedFields.length > 0 && (
        <AdvancedDisclosure count={advancedFields.length} modifiedCount={modifiedAdvancedCount}>
          <GroupedCards
            fields={advancedFields}
            doc={doc}
            strip={strip}
            showGroups={showGroups}
            forceTitles
          />
        </AdvancedDisclosure>
      )}
    </div>
  );
}
