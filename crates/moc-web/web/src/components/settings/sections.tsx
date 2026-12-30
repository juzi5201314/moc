// 设置里需要定制界面的分区：通用（webui 前端偏好）、快捷键、模型角色、插件、会话存储维护。

import {
  Loader2Icon,
  MinusIcon,
  MonitorIcon,
  MoonIcon,
  PlusIcon,
  RefreshCwIcon,
  RotateCcwIcon,
  SunIcon,
} from "lucide-react";
import { type ReactNode, useEffect, useState } from "react";
import { toast } from "sonner";
import {
  ContextIndicatorGlyph,
  type ContextIndicatorStyle,
} from "@/components/chat/context-indicator";
import { RoleModelPicker, type SpecialModelOption } from "@/components/chat/model-select-popover";
import { Kbd } from "@/components/common/icon-button";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { useT } from "@/lib/i18n";
import { modelName, parseSelector, swarmRoleOptions } from "@/lib/models";
import { getPath } from "@/lib/settings-doc";
import { SHORTCUTS, shortcutLabel } from "@/lib/shortcuts";
import { type DetailLevel, LEVEL_LABEL } from "@/lib/tool-view";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type {
  ConfigAction,
  ConfigField,
  ConfigReply,
  MaintenanceReport,
  PluginInfo,
  PluginListResult,
  SettingsDocument,
} from "@/protocol/types";
import { selectModels, useConnection } from "@/store/connection";
import { clearInputHistory } from "@/store/input-history";
import { refreshSideData } from "@/store/lifecycle";
import {
  type ChatWidth,
  DEFAULT_CODE_FONT_SIZE,
  DEFAULT_FONT_SIZE,
  MAX_CODE_FONT_SIZE,
  MAX_FONT_SIZE,
  MIN_CODE_FONT_SIZE,
  MIN_FONT_SIZE,
  type Theme,
  usePrefs,
} from "@/store/prefs";
import { allSessions, useSessions } from "@/store/sessions";
import { useTabs } from "@/store/tabs";
import { updateLabel, useUpdates } from "@/store/updates";
import { FieldRow, fieldValues, isFieldOverridden, SettingRow } from "./field";
import { FontPicker } from "./font-picker";
import { SegmentedControl } from "./settings-controls";
import { SettingsLoading } from "./settings-loading";
import { useSettings, useSettingsScope, writeField } from "./settings-store";

const DETAIL_OPTIONS = (["hidden", "brief", "full"] as const).map((value) => ({
  value,
  label: LEVEL_LABEL[value],
}));
const TOOL_DETAIL_OPTIONS = DETAIL_OPTIONS.filter((option) => option.value !== "full");
const CONTEXT_INDICATOR_OPTIONS = [
  { value: "zones", label: "ss.context_indicator_zones" },
  { value: "pie", label: "ss.context_indicator_pie" },
  { value: "level", label: "ss.context_indicator_level" },
  { value: "percent", label: "ss.context_indicator_percent" },
  { value: "classic", label: "ss.context_indicator_classic" },
] as const;

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 ** 2) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 ** 3) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
  return `${(bytes / 1024 ** 3).toFixed(2)} GB`;
}

export function Card({ children, className }: { children: ReactNode; className?: string }) {
  return (
    <div
      className={cn(
        "divide-y divide-border-subtle rounded-xl bg-card px-4 ring-1 ring-inset ring-border-subtle",
        className,
      )}
    >
      {children}
    </div>
  );
}

function PixelStepper({
  value,
  min,
  max,
  defaultValue,
  label,
  onChange,
}: {
  value: number;
  min: number;
  max: number;
  defaultValue: number;
  label: string;
  onChange: (value: number) => void;
}) {
  const t = useT();
  return (
    <div className="flex w-fit items-center gap-1">
      {value !== defaultValue && (
        <button
          type="button"
          onClick={() => onChange(defaultValue)}
          aria-label={`${t("sf.reset")} ${label}`}
          title={t("sf.reset")}
          className="flex size-7 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-accent hover:text-foreground"
        >
          <RotateCcwIcon className="size-3.5" />
        </button>
      )}
      <button
        type="button"
        disabled={value <= min}
        onClick={() => onChange(Math.max(min, value - 1))}
        aria-label={`${label}: ${t("ss.font_size_decrease")}`}
        className="flex size-7 items-center justify-center rounded-md bg-accent/60 text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:pointer-events-none disabled:opacity-35"
      >
        <MinusIcon className="size-3.5" />
      </button>
      <span className="min-w-[44px] text-center font-mono text-xs tabular-nums text-foreground">
        {value}px
      </span>
      <button
        type="button"
        disabled={value >= max}
        onClick={() => onChange(Math.min(max, value + 1))}
        aria-label={`${label}: ${t("ss.font_size_increase")}`}
        className="flex size-7 items-center justify-center rounded-md bg-accent/60 text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:pointer-events-none disabled:opacity-35"
      >
        <PlusIcon className="size-3.5" />
      </button>
    </div>
  );
}

// ---------- 通用 ----------

export function GeneralSection({ activeCwd }: { activeCwd: string }) {
  const t = useT();
  const prefs = usePrefs();
  const [confirmClearHistory, setConfirmClearHistory] = useState(false);
  const server = useConnection((state) => state.server);
  const online = useConnection((state) => state.status === "online");
  const cwd = useConnection((state) => state.config?.cwd);
  const { doc: globalDoc, error: globalError } = useSettingsScope(activeCwd, "global");
  const langField = globalDoc?.fields.find(
    (field) => field.path.length === 1 && field.path[0] === "language",
  );
  const langValues = globalDoc ? fieldValues(globalDoc, ["language"]) : null;
  const langCurrent = String(langValues?.explicit ?? langValues?.fallback ?? "auto") || "auto";
  const showLanguageRow = Boolean(langField || (online && !globalDoc));

  const toggleNotify = async (on: boolean) => {
    if (!on) {
      prefs.set({ notify: false });
      return;
    }
    if (typeof Notification === "undefined") {
      toast.error(t("ss.notify_unsupported"));
      return;
    }
    const permission =
      Notification.permission === "default"
        ? await Notification.requestPermission()
        : Notification.permission;
    if (permission !== "granted") {
      toast.error(t("ss.notify_denied"));
      return;
    }
    prefs.set({ notify: true });
  };

  return (
    <div className="space-y-6">
      <section className="space-y-1.5">
        <h3 className="px-0.5 text-xs font-medium text-text-tertiary">{t("ss.appearance")}</h3>
        <Card>
          <SettingRow label={t("ss.theme")} description={t("ss.theme_desc")} compactControl>
            <SegmentedControl<Theme>
              value={prefs.theme}
              ariaLabel={t("ss.theme")}
              onChange={(theme) => prefs.set({ theme })}
              options={[
                {
                  value: "system",
                  label: t("ss.theme_system"),
                  icon: <MonitorIcon className="size-3.5" />,
                },
                {
                  value: "light",
                  label: t("ss.theme_light"),
                  icon: <SunIcon className="size-3.5" />,
                },
                {
                  value: "dark",
                  label: t("ss.theme_dark"),
                  icon: <MoonIcon className="size-3.5" />,
                },
              ]}
            />
          </SettingRow>
          {showLanguageRow && (
            <SettingRow
              label={langField?.label || t("ss.language")}
              description={langField?.description || t("ss.language_desc")}
              compactControl
              error={globalError && t("sd.load_failed", { error: globalError })}
            >
              {!globalDoc ? (
                !globalError && <SettingsLoading className="h-8 py-0" />
              ) : (
                <SegmentedControl
                  value={langCurrent}
                  ariaLabel={langField?.label || t("ss.language")}
                  onChange={(value) => void writeField(["language"], value, "global")}
                  options={[
                    { value: "auto", label: t("common.auto") },
                    { value: "zh", label: "中文" },
                    { value: "en", label: "English" },
                  ]}
                />
              )}
            </SettingRow>
          )}
          <SettingRow label={t("ss.font")} description={t("ss.font_desc")}>
            <FontPicker
              kind="ui"
              value={prefs.fontFamily}
              label={t("ss.font")}
              onChange={(fontFamily) => prefs.set({ fontFamily })}
            />
          </SettingRow>
          <SettingRow label={t("ss.code_font")} description={t("ss.code_font_desc")}>
            <FontPicker
              kind="code"
              value={prefs.codeFontFamily}
              label={t("ss.code_font")}
              onChange={(codeFontFamily) => prefs.set({ codeFontFamily })}
            />
          </SettingRow>
          <SettingRow label={t("ss.font_size")} description={t("ss.font_size_desc")} compactControl>
            <PixelStepper
              value={prefs.fontSize}
              min={MIN_FONT_SIZE}
              max={MAX_FONT_SIZE}
              defaultValue={DEFAULT_FONT_SIZE}
              label={t("ss.font_size")}
              onChange={(fontSize) => prefs.set({ fontSize })}
            />
          </SettingRow>
          <SettingRow
            label={t("ss.code_font_size")}
            description={t("ss.code_font_size_desc")}
            compactControl
          >
            <PixelStepper
              value={prefs.codeFontSize}
              min={MIN_CODE_FONT_SIZE}
              max={MAX_CODE_FONT_SIZE}
              defaultValue={DEFAULT_CODE_FONT_SIZE}
              label={t("ss.code_font_size")}
              onChange={(codeFontSize) => prefs.set({ codeFontSize })}
            />
          </SettingRow>
          <SettingRow
            label={t("ss.chat_width")}
            description={t("ss.chat_width_desc")}
            compactControl
          >
            <SegmentedControl<ChatWidth>
              value={prefs.chatWidth}
              ariaLabel={t("ss.chat_width")}
              onChange={(chatWidth) => prefs.set({ chatWidth })}
              options={[
                { value: "standard", label: t("ss.chat_width_standard") },
                { value: "wide", label: t("ss.chat_width_wide") },
                { value: "full", label: t("ss.chat_width_full") },
              ]}
            />
          </SettingRow>
          <SettingRow label={t("ss.thinking")} description={t("ss.thinking_desc")} compactControl>
            <SegmentedControl<DetailLevel>
              value={prefs.thinkingDetail}
              ariaLabel={t("ss.thinking")}
              onChange={(thinkingDetail) => prefs.set({ thinkingDetail })}
              options={DETAIL_OPTIONS.map((option) => ({ ...option, label: t(option.label) }))}
            />
          </SettingRow>
          <SettingRow
            label={t("ss.tool_display")}
            description={t("ss.tool_display_desc")}
            compactControl
          >
            <SegmentedControl<DetailLevel>
              value={prefs.toolDetail}
              ariaLabel={t("ss.tool_display")}
              onChange={(toolDetail) => prefs.set({ toolDetail })}
              options={TOOL_DETAIL_OPTIONS.map((option) => ({ ...option, label: t(option.label) }))}
            />
          </SettingRow>
          <SettingRow
            label={t("ss.work_collapse")}
            description={t("ss.work_collapse_desc")}
            compactControl
          >
            <SegmentedControl
              value={prefs.workCollapse}
              ariaLabel={t("ss.work_collapse")}
              onChange={(workCollapse) => prefs.set({ workCollapse })}
              options={[
                { value: "never", label: t("ss.work_collapse_never") },
                { value: "previous", label: t("ss.work_collapse_previous") },
                { value: "all", label: t("ss.work_collapse_all") },
              ]}
            />
          </SettingRow>
          <SettingRow label={t("ss.widgets")} description={t("ss.widgets_desc")} compactControl>
            <Switch
              aria-label={t("ss.widgets")}
              checked={prefs.widgets}
              onCheckedChange={(widgets) => prefs.set({ widgets })}
            />
          </SettingRow>
          <SettingRow label={t("ss.sketches")} description={t("ss.sketches_desc")} compactControl>
            <Switch
              aria-label={t("ss.sketches")}
              checked={prefs.sketches}
              onCheckedChange={(sketches) => prefs.set({ sketches })}
            />
          </SettingRow>
          <SettingRow
            label={t("ss.sketch_style")}
            description={t("ss.sketch_style_desc")}
            compactControl
          >
            <SegmentedControl
              value={prefs.sketchStyle}
              ariaLabel={t("ss.sketch_style")}
              onChange={(sketchStyle) => prefs.set({ sketchStyle })}
              options={[
                { value: "hand_drawn", label: t("sk.style_hand") },
                { value: "clean", label: t("sk.style_clean") },
                { value: "blueprint", label: t("sk.style_blueprint") },
              ]}
            />
          </SettingRow>
          <SettingRow
            label={t("ss.visual_boost")}
            description={t("ss.visual_boost_desc")}
            compactControl
          >
            <Switch
              aria-label={t("ss.visual_boost")}
              checked={prefs.visualBoost}
              onCheckedChange={(visualBoost) => prefs.set({ visualBoost })}
            />
          </SettingRow>
          <SettingRow
            label={t("ss.context_indicator")}
            description={t("ss.context_indicator_desc")}
            compactControl
          >
            <SegmentedControl<ContextIndicatorStyle>
              value={prefs.contextIndicator}
              ariaLabel={t("ss.context_indicator")}
              onChange={(contextIndicator) => prefs.set({ contextIndicator })}
              options={CONTEXT_INDICATOR_OPTIONS.map(({ value, label }) => ({
                value,
                label: t(label),
                icon: (
                  <ContextIndicatorGlyph
                    variant={value}
                    percent={55}
                    threshold={80}
                    className="size-3.5"
                  />
                ),
              }))}
            />
          </SettingRow>
        </Card>
      </section>

      <section className="space-y-1.5">
        <h3 className="px-0.5 text-xs font-medium text-text-tertiary">{t("ss.interaction")}</h3>
        <Card>
          <SettingRow
            label={t("ss.running_enter")}
            description={t("ss.running_enter_desc")}
            compactControl
          >
            <SegmentedControl
              value={prefs.runningEnter}
              ariaLabel={t("ss.running_enter")}
              onChange={(runningEnter) => prefs.set({ runningEnter })}
              options={[
                { value: "steer", label: t("q.steer") },
                { value: "interrupt", label: t("ss.interrupt") },
              ]}
            />
          </SettingRow>
          <SettingRow
            label={t("ss.queue_on_enter")}
            description={t("ss.queue_on_enter_desc")}
            compactControl
          >
            <Switch
              aria-label={t("ss.queue_on_enter")}
              checked={prefs.queueOnEnter}
              onCheckedChange={(queueOnEnter) => prefs.set({ queueOnEnter })}
            />
          </SettingRow>
          <SettingRow
            label={t("ss.input_history")}
            description={t(confirmClearHistory ? "ss.history_clear_confirm" : "ss.history_desc")}
            compactControl
          >
            <div className="flex flex-wrap items-center gap-1.5">
              {confirmClearHistory ? (
                <>
                  <Button size="xs" variant="ghost" onClick={() => setConfirmClearHistory(false)}>
                    {t("common.cancel")}
                  </Button>
                  <Button
                    size="xs"
                    variant="destructive"
                    onClick={() => {
                      if (clearInputHistory()) toast.success(t("ss.history_cleared"));
                      else toast.error(t("ss.history_clear_failed"));
                      setConfirmClearHistory(false);
                    }}
                  >
                    {t("common.confirm")}
                  </Button>
                </>
              ) : (
                <>
                  <SegmentedControl
                    value={prefs.historyScope}
                    ariaLabel={t("ss.input_history")}
                    onChange={(historyScope) => prefs.set({ historyScope })}
                    options={[
                      { value: "off", label: t("common.off") },
                      { value: "workspace", label: t("ft.workspace") },
                      { value: "global", label: t("sd.scope_global") },
                    ]}
                  />
                  <Button size="xs" variant="ghost" onClick={() => setConfirmClearHistory(true)}>
                    {t("common.clear")}
                  </Button>
                </>
              )}
            </div>
          </SettingRow>
          <SettingRow label={t("ss.notify")} description={t("ss.notify_desc")} compactControl>
            <Switch
              aria-label={t("ss.notify")}
              checked={prefs.notify}
              onCheckedChange={(value) => void toggleNotify(value)}
            />
          </SettingRow>
        </Card>
      </section>

      <section className="space-y-1.5">
        <h3 className="px-0.5 text-xs font-medium text-text-tertiary">{t("ss.about")}</h3>
        <Card className="py-1">
          <InfoRow
            label={t("ss.server")}
            value={
              server ? `${server.server.name} ${server.server.version}` : t("sd.not_connected")
            }
          />
          <UpdateSettings />
          <InfoRow label={t("ss.protocol")} value={server?.protocol_version ?? "—"} />
          <InfoRow label={t("ss.cwd")} value={cwd ?? "—"} mono />
        </Card>
      </section>
    </div>
  );
}

function UpdateSettings() {
  const t = useT();
  const { status, act, connected, pending, setOpen } = useUpdates();
  if (!status) return null;
  if (status.phase === "unavailable")
    return <InfoRow label={t("up.title")} value={t("up.unavailable")} />;
  const label = updateLabel(status);
  return (
    <>
      <SettingRow label={t("up.auto")} description={t("up.auto_hint")} compactControl>
        <Switch
          aria-label={t("up.auto")}
          checked={status.autoCheck}
          disabled={!connected || !!pending}
          onCheckedChange={(enabled) => void act({ action: "auto_check", enabled })}
        />
      </SettingRow>
      <SettingRow label={t("up.title")} compactControl>
        <div className="flex flex-wrap justify-end gap-1">
          {label && (
            <Button variant="link" size="xs" onClick={() => setOpen(true)}>
              {label}
            </Button>
          )}
          {(!label || status.phase === "available" || status.phase === "failed") && (
            <Button
              size="xs"
              variant="secondary"
              disabled={!connected || !!pending || status.phase === "checking"}
              onClick={() => {
                setOpen(true);
                void act({ action: "check" });
              }}
            >
              {t(status.phase === "checking" ? "up.checking" : "up.check")}
            </Button>
          )}
        </div>
      </SettingRow>
    </>
  );
}

function InfoRow({ label, value, mono }: { label: string; value: string; mono?: boolean }) {
  return (
    <div className="flex items-center justify-between gap-6 py-2.5 text-ui">
      <span className="shrink-0 text-muted-foreground">{label}</span>
      <span
        className={cn("min-w-0 truncate text-foreground", mono && "font-mono text-xs")}
        title={value}
      >
        {value}
      </span>
    </div>
  );
}

// ---------- 快捷键 ----------

export function ShortcutsSection() {
  const t = useT();
  const queueOnEnter = usePrefs((state) => state.queueOnEnter);
  return (
    <Card className="py-1">
      {SHORTCUTS.map((item) => (
        <div key={item.keys} className="flex items-center justify-between py-2.5 text-ui">
          <span className="text-foreground">{t(shortcutLabel(item.label, queueOnEnter))}</span>
          <span className="flex gap-1">
            {item.keys.split(" ").map((key) => (
              <Kbd key={key} className="h-5 min-w-5 px-1.5 text-2xs">
                {key}
              </Kbd>
            ))}
          </span>
        </div>
      ))}
    </Card>
  );
}

// ---------- 模型角色 ----------

/** 从生效配置文档中收集所有已启用且标记 `image_gen = true` 的生图模型 ID（按字典序）。 */
function extractImageGenModels(effective: unknown): string[] {
  if (!effective || typeof effective !== "object") return [];
  const providers = (effective as { providers?: unknown }).providers;
  if (!providers || typeof providers !== "object") return [];
  const list: string[] = [];
  for (const [providerId, provider] of Object.entries(providers as Record<string, unknown>)) {
    if (!provider || typeof provider !== "object") continue;
    const p = provider as { enabled?: unknown; models?: unknown };
    if (p.enabled === false || !p.models || typeof p.models !== "object") continue;
    for (const [modelId, model] of Object.entries(p.models as Record<string, unknown>)) {
      if (!model || typeof model !== "object") continue;
      const m = model as { enabled?: unknown; image_gen?: unknown };
      if (m.enabled !== false && m.image_gen === true) {
        list.push(`${providerId}/${modelId}`);
      }
    }
  }
  list.sort();
  return list;
}

const UNSET_SELECT_VALUE = "__moc_inherit_default__";

/** `models.roles.image_gen` 专属选择器：仅列出已启用的生图模型与禁用项，不附带思考等级。 */
function ImageRoleSelectorRow({
  field,
  doc,
  label,
}: {
  field: ConfigField;
  doc: SettingsDocument;
  label?: string;
}) {
  const t = useT();
  const scope = useSettings((state) => state.scope);
  const { explicit, fallback } = fieldValues(doc, field.path);
  const explicitText = typeof explicit === "string" ? explicit : "";
  const fallbackText = typeof fallback === "string" && fallback ? fallback : "none";
  const imageModels = extractImageGenModels(doc.effective);
  const overridden = isFieldOverridden(explicit, fallback, scope);
  const rowLabel = label ?? field.label;

  const currentValue = explicitText || (scope === "project" ? UNSET_SELECT_VALUE : fallbackText);
  const fallbackLabel = fallbackText === "none" ? t("ss.disable_image_gen") : fallbackText;

  const missingExplicit =
    explicitText && explicitText !== "none" && !imageModels.includes(explicitText);

  const handleChange = (next: string) => {
    if (next === UNSET_SELECT_VALUE) {
      void writeField(field.path, undefined);
      return;
    }
    const shouldClear = scope === "global" && next === fallbackText;
    void writeField(field.path, shouldClear ? undefined : next);
  };

  return (
    <SettingRow
      label={rowLabel}
      description={field.description}
      title={field.path.join(".")}
      overridden={overridden}
      onReset={() => void writeField(field.path, undefined)}
    >
      <Select value={currentValue} onValueChange={handleChange}>
        <SelectTrigger
          size="sm"
          aria-label={rowLabel}
          className={cn("min-w-[11rem] max-w-[18rem]", !overridden && "text-muted-foreground")}
        >
          <SelectValue />
        </SelectTrigger>
        <SelectContent position="popper" align="end">
          {scope === "project" && (
            <SelectItem value={UNSET_SELECT_VALUE}>
              {t("common.default")} ({fallbackLabel})
            </SelectItem>
          )}
          <SelectItem value="none">{t("ss.disable_image_gen")}</SelectItem>
          {missingExplicit && (
            <SelectItem value={explicitText}>{t("ss.not_found", { id: explicitText })}</SelectItem>
          )}
          {imageModels.map((id) => (
            <SelectItem key={id} value={id}>
              {id}
            </SelectItem>
          ))}
          {imageModels.length === 0 && (
            <div className="max-w-[18rem] px-2.5 py-1.5 text-2xs text-text-tertiary">
              {t("ip.no_image_models_hint")}
            </div>
          )}
        </SelectContent>
      </Select>
    </SettingRow>
  );
}

/** 模型 selector 编辑器：清晰区分未设置、继承与显式指定模型，消除冗余 Reset 与文本截断。 */
export function ModelSelectorRow({
  field,
  doc,
  label,
}: {
  field: ConfigField;
  doc: SettingsDocument;
  /** 可选行标题覆写（供 Browser 等专题设置页展示更贴合上下文的名称）。 */
  label?: string;
}) {
  if (field.path[1] === "roles" && field.path[2] === "image_gen") {
    return <ImageRoleSelectorRow field={field} doc={doc} label={label} />;
  }
  return <ChatModelSelectorRow field={field} doc={doc} label={label} />;
}

const CHAT_ROLES = [
  "explore",
  "browser",
  "title",
  "plan_reviewer",
  "boost_worker",
  "boost_improver",
  "approval",
];

/** 从候选目标出发，只有走回当前角色的边会闭环。带斜杠的是普通模型 ID。 */
function canFollowRole(doc: SettingsDocument, source: string, reference: string, global = false) {
  const seen = [source];
  let selector = reference;
  while (selector.startsWith("role:") && !selector.includes("/")) {
    const key = selector.slice(5);
    if (!CHAT_ROLES.includes(key) || seen.includes(key)) return false;
    seen.push(key);
    const path = ["models", "roles", key];
    const effective = getPath(doc.effective, path);
    const next = global
      ? (getPath(doc.document, path) ?? getPath(doc.defaults, path) ?? effective)
      : effective;
    if (typeof next !== "string") return false;
    selector = next;
  }
  return (
    selector !== "none" &&
    selector !== "local" &&
    selector !== "fusion" &&
    !selector.startsWith("fusion:") &&
    !(source === "approval" && selector === "inherit")
  );
}

function ChatModelSelectorRow({
  field,
  doc,
  label,
}: {
  field: ConfigField;
  doc: SettingsDocument;
  label?: string;
}) {
  const t = useT();
  const scope = useSettings((state) => state.scope);
  const models = useConnection(selectModels);
  const { explicit, fallback } = fieldValues(doc, field.path);
  const selector = typeof explicit === "string" ? explicit : "";
  const parsed = parseSelector(selector, models);
  const fallbackText = typeof fallback === "string" && fallback ? fallback : "";
  const explorer = field.path[1] === "roles" && field.path[2] === "explore";
  const approval = field.path[1] === "roles" && field.path[2] === "approval";
  if (approval && scope === "project") return null;
  const inheritOnly =
    field.path[1] === "roles" &&
    ["plan_reviewer", "boost_worker", "boost_improver"].includes(field.path[2]);
  const browserRole = field.path[1] === "roles" && field.path[2] === "browser";
  const titleRole = field.path[1] === "roles" && field.path[2] === "title";
  const isFusion = field.path[1] === "fusion";
  const swarm = field.path[0] === "swarm";
  const source = swarm ? "swarm" : field.path[2];
  const references = swarm
    ? swarmRoleOptions()
    : doc.fields
        .filter(
          ({ path }) => path[0] === "models" && path[1] === "roles" && CHAT_ROLES.includes(path[2]),
        )
        .map(({ path, label }) => ({
          value: `role:${path[2]}`,
          label: t("ss.follow_role", { role: label }),
          keywords: ["role", path[2]],
        }));
  // 项目覆盖不能掩盖全局配置自身的循环。
  const roleOptions: SpecialModelOption[] = isFusion
    ? []
    : references.filter(
        ({ value }) =>
          canFollowRole(doc, source, value) &&
          (scope !== "global" || canFollowRole(doc, source, value, true)),
      );
  if (swarm) {
    roleOptions.unshift({
      value: "inherit",
      label: t("sw.inherit_coordinator"),
      keywords: ["inherit", "coordinator"],
    });
  }
  const roleFallback = roleOptions.find((option) => option.value === fallbackText);
  const roleSelection = roleOptions.find((option) => option.value === selector);
  const canReset =
    !fallbackText.startsWith("role:") || fallbackText.includes("/") || !!roleFallback;

  let fallbackLabel = isFusion ? t("sf.unset") : t("common.default");
  if (roleFallback) fallbackLabel = roleFallback.label;
  else if ((explorer || browserRole || inheritOnly) && fallbackText === "inherit")
    fallbackLabel = t("ss.use_parent");
  else if (explorer && fallbackText === "none") fallbackLabel = t("ss.disable_explorer");
  else if (approval && fallbackText === "none") fallbackLabel = t("common.off");
  else if (browserRole && fallbackText === "none") fallbackLabel = t("ss.disable_browser");
  else if (titleRole && fallbackText === "inherit") fallbackLabel = t("ss.title_inherit");
  else if (titleRole && fallbackText === "local") fallbackLabel = t("ss.title_local");
  else if (fallbackText) fallbackLabel = modelName(fallbackText);

  const specials: SpecialModelOption[] = [];
  if (canReset) {
    specials.push({ value: "", label: fallbackLabel, keywords: ["default", "unset", "clear"] });
  }
  if (explorer || inheritOnly) {
    if (fallbackText !== "inherit") {
      specials.push({
        value: "inherit",
        label: t("ss.use_parent"),
        keywords: ["inherit", "parent"],
      });
    }
    if (explorer && fallbackText !== "none") {
      specials.push({
        value: "none",
        label: t("ss.disable_explorer"),
        keywords: ["none", "disable"],
      });
    }
  } else if (browserRole) {
    if (fallbackText !== "inherit") {
      specials.push({
        value: "inherit",
        label: t("ss.use_parent"),
        keywords: ["inherit", "parent"],
      });
    }
    if (fallbackText !== "none") {
      specials.push({
        value: "none",
        label: t("ss.disable_browser"),
        keywords: ["none", "disable"],
      });
    }
  } else if (titleRole) {
    if (fallbackText !== "inherit") {
      specials.push({
        value: "inherit",
        label: t("ss.title_inherit"),
        keywords: ["inherit", "main"],
      });
    }
    if (fallbackText !== "local") {
      specials.push({
        value: "local",
        label: t("ss.title_local"),
        keywords: ["local", "heuristic"],
      });
    }
  }
  specials.push(...roleOptions.filter((option) => option !== roleFallback));

  let displayLabel: string;
  let displayLevel: string | undefined;
  if (!selector) {
    displayLabel = fallbackLabel;
  } else if (roleSelection) {
    displayLabel = roleSelection.label;
  } else if (approval && selector === "none") {
    displayLabel = t("common.off");
  } else if ((explorer || browserRole || inheritOnly) && selector === "inherit") {
    displayLabel = t("ss.use_parent");
  } else if (explorer && selector === "none") {
    displayLabel = t("ss.disable_explorer");
  } else if (browserRole && selector === "none") {
    displayLabel = t("ss.disable_browser");
  } else if (titleRole && selector === "inherit") {
    displayLabel = t("ss.title_inherit");
  } else if (titleRole && selector === "local") {
    displayLabel = t("ss.title_local");
  } else if (parsed.model) {
    displayLabel = modelName(parsed.id);
    displayLevel = parsed.level;
  } else {
    displayLabel = t("ss.not_found", { id: parsed.id });
  }

  const write = (next: string) => {
    const shouldClear = !next || (scope === "global" && next === fallbackText);
    void writeField(field.path, shouldClear ? undefined : next);
  };

  const rowLabel = label ?? field.label;
  const overridden = isFieldOverridden(explicit, fallback, scope);

  return (
    <SettingRow
      label={rowLabel}
      description={field.description}
      title={field.path.join(".")}
      overridden={overridden}
      onReset={canReset ? () => write("") : undefined}
    >
      <RoleModelPicker
        value={selector}
        displayLabel={displayLabel}
        displayLevel={displayLevel}
        muted={!overridden}
        specials={specials}
        preferOff={titleRole}
        ariaLabel={rowLabel}
        onChange={write}
      />
    </SettingRow>
  );
}

export function RolesSection({ doc }: { doc: SettingsDocument }) {
  const t = useT();
  const fields = doc.fields.filter(isRoleField);
  const subagents = fields.filter((f) => f.path[1] === "roles");
  const fusion = fields.filter((f) => f.path[1] === "fusion");
  const picker = fields.filter((f) => f.path[1] === "recent");

  return (
    <div className="space-y-5">
      {subagents.length > 0 && (
        <section className="space-y-1.5">
          <h3 className="px-0.5 text-xs font-medium text-text-tertiary">
            {t("ss.roles_subagents")}
          </h3>
          <Card>
            {subagents.map((field) =>
              field.kind.type === "bool" ? (
                <FieldRow key={field.path.join(".")} field={field} doc={doc} />
              ) : (
                <ModelSelectorRow key={field.path.join(".")} field={field} doc={doc} />
              ),
            )}
          </Card>
        </section>
      )}
      {fusion.length > 0 && (
        <section className="space-y-1.5">
          <h3 className="px-0.5 text-xs font-medium text-text-tertiary">{t("ss.roles_fusion")}</h3>
          <Card>
            {fusion.map((field) => (
              <ModelSelectorRow key={field.path.join(".")} field={field} doc={doc} />
            ))}
          </Card>
        </section>
      )}
      {picker.length > 0 && (
        <section className="space-y-1.5">
          <h3 className="px-0.5 text-xs font-medium text-text-tertiary">{t("ss.roles_picker")}</h3>
          <Card>
            {picker.map((field) => (
              <FieldRow key={field.path.join(".")} field={field} doc={doc} />
            ))}
          </Card>
        </section>
      )}
    </div>
  );
}

export function SwarmSection({ doc, fields }: { doc: SettingsDocument; fields?: ConfigField[] }) {
  const rows = fields ?? doc.fields.filter((f) => f.path[0] === "swarm");
  return (
    <Card>
      {rows.map((field) =>
        field.path[1] === "models" ? (
          <ModelSelectorRow key={field.path.join(".")} field={field} doc={doc} />
        ) : (
          <FieldRow key={field.path.join(".")} field={field} doc={doc} />
        ),
      )}
    </Card>
  );
}

/** 「Roles」分页的字段：角色与 Fusion 的 selector，以及选择器置顶的最近使用条数。 */
export function isRoleField(field: ConfigField): boolean {
  return (
    field.path[0] === "models" &&
    (field.path[1] === "roles" || field.path[1] === "fusion" || field.path[1] === "recent")
  );
}

/** 「Pricing」分页的字段：在线模型价格自动匹配、定时更新与价格源列表。 */
export function isPricingField(field: ConfigField): boolean {
  return field.path[0] === "models" && field.path[1] === "pricing";
}

// ---------- 插件 ----------

export function PluginsOverview() {
  const t = useT();
  const active = useTabs((state) => state.active);
  // plugin/list 按会话 cwd 发现插件，core 只认已存在的会话：草稿时退回最近一次会话。
  const latest = useSessions((state) => allSessions(state)[0]?.id);
  const sessionId = active && active !== "draft-session" ? active : (latest ?? "");
  // 直接打开 /plugins 时握手可能还没完成，等连上再读，避免「连接已关闭」。
  const online = useConnection((state) => state.status === "online");
  const [plugins, setPlugins] = useState<PluginInfo[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const load = async (reload: boolean) => {
    if (!sessionId) {
      setPlugins(null);
      return;
    }
    if (!online) return;
    setBusy(true);
    setError(null);
    try {
      if (reload) {
        await rpc.call("plugin/reload", { session_id: sessionId });
        if (sessionId) void refreshSideData(sessionId);
      }
      const result = await rpc.call<PluginListResult>("plugin/list", { session_id: sessionId });
      setPlugins(result.plugins);
      if (reload) toast.success(t("slash.plugins_reloaded"));
    } catch (loadError) {
      setError(errorText(loadError));
    } finally {
      setBusy(false);
    }
  };

  // biome-ignore lint/correctness/useExhaustiveDependencies: 进入分区或切换会话时读取一次
  useEffect(() => {
    void load(false);
  }, [sessionId, online]);

  return (
    <section className="space-y-1.5">
      <div className="flex items-center justify-between">
        <h3 className="px-0.5 text-xs font-medium text-text-tertiary">
          {t("ss.plugins_loaded", { n: plugins?.length ?? 0 })}
        </h3>
        <Button
          size="xs"
          variant="secondary"
          disabled={busy || !sessionId}
          onClick={() => void load(true)}
        >
          {busy ? <Loader2Icon className="animate-spin" /> : <RefreshCwIcon />}
          {t("ss.reload")}
        </Button>
      </div>
      {error && <p className="text-xs text-destructive">{error}</p>}
      <Card>
        {!sessionId && (
          <p className="py-6 text-center text-ui text-text-tertiary">
            {t("ss.plugins_no_session")}
          </p>
        )}
        {plugins?.length === 0 && (
          <p className="py-6 text-center text-ui text-text-tertiary">{t("ss.no_plugins")}</p>
        )}
        {plugins?.map((plugin) => (
          <div key={`${plugin.source}:${plugin.name}`} className="space-y-1.5 py-3">
            <div className="flex items-center gap-2">
              <span
                className={cn(
                  "size-1.5 shrink-0 rounded-full",
                  plugin.error ? "bg-destructive" : "bg-success",
                )}
              />
              <span className="text-sm font-medium">{plugin.name}</span>
              {plugin.version && (
                <span className="font-mono text-2xs text-text-tertiary">{plugin.version}</span>
              )}
              <span className="ml-auto shrink-0 text-2xs text-text-tertiary">{plugin.source}</span>
            </div>
            {plugin.description && (
              <p className="pl-3.5 text-xs leading-5 text-muted-foreground">{plugin.description}</p>
            )}
            {plugin.error && (
              <p className="pl-3.5 text-xs leading-5 break-words text-destructive">
                {plugin.error}
              </p>
            )}
            {((plugin.tools?.length ?? 0) > 0 || (plugin.commands?.length ?? 0) > 0) && (
              <div className="flex flex-wrap gap-1 pl-3.5">
                {(plugin.tools ?? []).map((tool) => (
                  <span
                    key={tool.name}
                    title={tool.description}
                    className="rounded bg-muted px-1.5 py-px font-mono text-2xs text-muted-foreground"
                  >
                    {tool.name}
                  </span>
                ))}
                {(plugin.commands ?? []).map((command) => (
                  <Badge
                    key={command.name}
                    variant="brand"
                    title={command.description}
                    className="font-mono font-normal"
                  >
                    /{command.name}
                  </Badge>
                ))}
              </div>
            )}
          </div>
        ))}
      </Card>
    </section>
  );
}

// ---------- 会话存储维护 ----------

export function MaintenanceCard() {
  const t = useT();
  const [report, setReport] = useState<MaintenanceReport | null>(null);
  const [busy, setBusy] = useState(false);

  const run = async (apply: boolean) => {
    setBusy(true);
    try {
      const action: ConfigAction = { action: "maintenance", apply };
      const reply = await rpc.call<ConfigReply>("config/manage", action);
      if (reply.kind !== "maintenance") throw new Error(t("ss.maint_bad_reply"));
      setReport(reply.data);
      if (apply)
        toast.success(
          t("ss.maint_done", {
            n: reply.data.removed.length,
            bytes: formatBytes(reply.data.bytes),
          }),
        );
    } catch (error) {
      toast.error(t("ss.maint_failed", { error: errorText(error) }));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Card>
      <SettingRow
        label={t("ss.maint_label")}
        description={
          report && !report.applied
            ? t("ss.maint_preview", {
                n: report.removed.length,
                bytes: formatBytes(report.bytes),
                protected: report.protected,
              })
            : t("ss.maint_desc")
        }
        compactControl
      >
        <div className="flex justify-end gap-1.5">
          <Button size="xs" variant="secondary" disabled={busy} onClick={() => void run(false)}>
            {busy && !report && <Loader2Icon className="animate-spin" />}
            {t("ss.maint_check")}
          </Button>
          <Button
            size="xs"
            variant="destructive"
            disabled={busy || !report || report.applied || report.removed.length === 0}
            onClick={() => void run(true)}
          >
            {t("ss.maint_run")}
          </Button>
        </div>
      </SettingRow>
    </Card>
  );
}
