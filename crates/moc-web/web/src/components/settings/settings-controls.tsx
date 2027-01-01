// 设置界面共享控件：
// - SegmentedControl / SlidingTabs：带 motion layoutId 选中胶囊的切换控件；
// - SliderControl：自定义范围滑块；
// - ByteSizeEditor：字节字段人类可读单位回显与 KiB/MiB/GiB 缩写解析；
// - StringListEditor：支持逐条新增与多行粘贴的字符串列表编辑器；
// - InlineEditableTitle：模型 / 供应商 ID 原地点击重命名；
// - AdvancedDisclosure：高级选项在按钮正下方展开并滚入视野。

import {
  CheckIcon,
  ChevronRightIcon,
  PencilIcon,
  PlusIcon,
  RotateCcwIcon,
  XIcon,
} from "lucide-react";
import { AnimatePresence, motion, useReducedMotion } from "motion/react";
import { type ReactNode, useEffect, useId, useMemo, useRef, useState } from "react";
import { EASE_OUT_EXPO, EASE_STANDARD, FoldPanel } from "@/components/common/motion";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useT } from "@/lib/i18n";
import { formatBytesHuman, parseByteSize } from "@/lib/settings-doc";
import { cn } from "@/lib/utils";
import type { ConfigField, ConfigScope } from "@/protocol/types";
import { writeField } from "./settings-store";

/** 只有输入后才保留草稿。未编辑时跟随后台重读结果，提交或取消时传入 null。 */
export function useTextDraft(value: string) {
  const [draft, setDraft] = useState<string | null>(null);
  return [draft ?? value, setDraft] as const;
}

// ---------- 分段切换器 ----------

export type SegmentedOption<T extends string> = {
  value: T;
  label: string;
  icon?: ReactNode;
  title?: string;
};

export function SegmentedControl<T extends string>({
  value,
  options,
  onChange,
  size = "sm",
  ariaLabel,
  className,
}: {
  value: T;
  options: readonly SegmentedOption<T>[];
  onChange: (value: T) => void;
  size?: "xs" | "sm";
  ariaLabel?: string;
  className?: string;
}) {
  const id = useId();
  const reducedMotion = useReducedMotion();

  return (
    <fieldset
      aria-label={ariaLabel}
      className={cn(
        "m-0 inline-flex w-fit max-w-full flex-wrap items-center gap-0.5 rounded-lg border-0 p-0.5 ring-1 ring-inset ring-border-subtle",
        className,
      )}
    >
      {options.map((option) => {
        const active = option.value === value;
        return (
          <button
            key={option.value}
            type="button"
            title={option.title}
            aria-pressed={active}
            onClick={() => {
              if (!active) onChange(option.value);
            }}
            className={cn(
              "relative inline-flex shrink-0 items-center gap-1.5 whitespace-nowrap rounded-md transition-colors",
              size === "xs" ? "h-6 px-2 text-2xs" : "h-7 px-2.5 text-xs",
              active
                ? "font-medium text-foreground"
                : "text-muted-foreground hover:text-foreground",
            )}
          >
            {active &&
              (reducedMotion ? (
                <span
                  aria-hidden="true"
                  className="pointer-events-none absolute inset-0 rounded-md bg-accent"
                />
              ) : (
                <motion.span
                  layoutId={`seg-${id}`}
                  aria-hidden="true"
                  transition={{ duration: 0.18, ease: EASE_OUT_EXPO }}
                  className="pointer-events-none absolute inset-0 rounded-md bg-accent"
                />
              ))}
            <span className="relative z-10 inline-flex items-center gap-1.5">
              {option.icon}
              <span>{option.label}</span>
            </span>
          </button>
        );
      })}
    </fieldset>
  );
}

// ---------- 页签条（ProviderDetail / ModelEditor 子页切换） ----------

export type TabItem<T extends string> = {
  id: T;
  label: string;
  count?: number;
};

export function SlidingTabs<T extends string>({
  value,
  tabs,
  onChange,
  className,
}: {
  value: T;
  tabs: readonly TabItem<T>[];
  onChange: (next: T) => void;
  className?: string;
}) {
  const id = useId();
  const reducedMotion = useReducedMotion();

  return (
    <div
      className={cn(
        "flex flex-wrap items-center gap-1 border-b border-border-subtle pb-2.5",
        className,
      )}
    >
      {tabs.map((item) => {
        const active = item.id === value;
        return (
          <button
            key={item.id}
            type="button"
            aria-pressed={active}
            onClick={() => {
              if (!active) onChange(item.id);
            }}
            className={cn(
              "relative inline-flex h-7.5 items-center gap-1.5 rounded-lg px-2.5 text-xs transition-colors max-sm:h-8 max-sm:px-1.5",
              active
                ? "font-medium text-foreground"
                : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
            )}
          >
            {active &&
              (reducedMotion ? (
                <span
                  aria-hidden="true"
                  className="pointer-events-none absolute inset-0 rounded-lg bg-accent"
                />
              ) : (
                <motion.span
                  layoutId={`tabs-${id}`}
                  aria-hidden="true"
                  transition={{ duration: 0.18, ease: EASE_OUT_EXPO }}
                  className="pointer-events-none absolute inset-0 rounded-lg bg-accent"
                />
              ))}
            <span className="relative z-10 inline-flex items-center gap-1.5">
              <span>{item.label}</span>
              {item.count !== undefined && (
                <span
                  className={cn(
                    "font-mono text-2xs tabular-nums",
                    active ? "text-muted-foreground" : "text-text-tertiary",
                  )}
                >
                  {item.count}
                </span>
              )}
            </span>
          </button>
        );
      })}
    </div>
  );
}

// ---------- 范围滑块 ----------

export function SliderControl({
  value,
  min,
  max,
  step = 1,
  unit = "",
  ariaLabel,
  onChange,
  onCommit,
}: {
  value: number;
  min: number;
  max: number;
  step?: number;
  unit?: string;
  ariaLabel: string;
  onChange: (value: number) => void;
  onCommit: (value: number) => void;
}) {
  const pct = max > min ? Math.max(0, Math.min(100, ((value - min) / (max - min)) * 100)) : 0;

  return (
    <div className="flex w-full items-center gap-3">
      <div className="relative flex h-8 flex-1 items-center">
        <div className="h-1.5 w-full overflow-hidden rounded-full bg-accent">
          <div
            className="h-full rounded-full bg-foreground/75 transition-[width] duration-75 dark:bg-foreground/85"
            style={{ width: `${pct}%` }}
          />
        </div>
        <div
          aria-hidden="true"
          className="pointer-events-none absolute top-1/2 size-3.5 -translate-x-1/2 -translate-y-1/2 rounded-full bg-foreground ring-2 ring-card transition-[left] duration-75"
          style={{ left: `${pct}%` }}
        />
        <input
          type="range"
          min={min}
          max={max}
          step={step}
          value={value}
          aria-label={ariaLabel}
          onChange={(event) => onChange(Number(event.target.value))}
          onPointerUp={(event) => onCommit(Number(event.currentTarget.value))}
          onPointerCancel={(event) => onCommit(Number(event.currentTarget.value))}
          onTouchEnd={(event) => onCommit(Number(event.currentTarget.value))}
          onKeyUp={(event) => onCommit(Number(event.currentTarget.value))}
          onBlur={(event) => onCommit(Number(event.currentTarget.value))}
          className="absolute inset-0 h-full w-full cursor-pointer touch-none opacity-0"
        />
      </div>
      <span className="min-w-10 rounded-md bg-accent/65 px-1.5 py-0.5 text-center font-mono text-xs tabular-nums text-foreground">
        {value}
        {unit}
      </span>
    </div>
  );
}

// ---------- 字节配置输入（显示 KiB/MiB/GiB 人类可读提示并支持缩写输入） ----------

export function ByteSizeEditor({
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
  const explicitText = typeof explicit === "number" ? String(explicit) : "";
  const [draft, setDraft] = useTextDraft(explicitText);

  const fallbackNum = typeof fallback === "number" ? fallback : undefined;
  const effectiveNum = typeof explicit === "number" ? explicit : fallbackNum;

  const previewText = useMemo(() => {
    if (draft.trim()) {
      const parsed = parseByteSize(draft);
      if (parsed.ok && typeof parsed.value === "number") {
        return formatBytesHuman(parsed.value);
      }
      return null;
    }
    return effectiveNum !== undefined ? formatBytesHuman(effectiveNum) : null;
  }, [draft, effectiveNum]);

  const commit = () => {
    setDraft(null);
    if (draft === explicitText) return;
    const parsed = parseByteSize(draft);
    if (!parsed.ok) {
      onError(parsed.error);
      return;
    }
    onError(null);
    void writeField(field.path, parsed.value);
  };

  const placeholder =
    fallbackNum !== undefined
      ? formatBytesHuman(fallbackNum) || String(fallbackNum)
      : t("sf.unset");

  return (
    <div className="relative flex items-center">
      <Input
        type="text"
        value={draft}
        placeholder={placeholder}
        aria-label={field.label}
        autoComplete="off"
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
        className="h-8 rounded-lg pr-18 font-mono text-ui tabular-nums shadow-none"
      />
      {previewText && (draft.trim() !== "" || fallbackNum === undefined) && (
        <span className="pointer-events-none absolute right-2.5 font-mono text-2xs text-text-tertiary tabular-nums">
          {previewText}
        </span>
      )}
    </div>
  );
}

// ---------- 字符串列表编辑器（支持逐条新增、多行粘贴拆分与一键移除） ----------

export function StringListEditor({
  field,
  explicit,
  fallback,
  scope,
}: {
  field: ConfigField;
  explicit: unknown;
  fallback: unknown;
  scope?: ConfigScope;
}) {
  const t = useT();
  const [draft, setDraft] = useState("");
  const [expandedInherited, setExpandedInherited] = useState(false);

  const explicitItems = useMemo(
    () =>
      Array.isArray(explicit) ? explicit.filter((v): v is string => typeof v === "string") : [],
    [explicit],
  );
  const fallbackItems = useMemo(
    () =>
      Array.isArray(fallback) ? fallback.filter((v): v is string => typeof v === "string") : [],
    [fallback],
  );
  const isOverridden = explicit !== undefined;
  const items = isOverridden ? explicitItems : fallbackItems;
  // 如 bash deny_patterns 内置超过 20 条长正则，默认态收起为计数提示，避免占满整屏。
  const collapseByDefault = !isOverridden && fallbackItems.length > 6;

  const commit = (next: string[]) => {
    void writeField(
      field.path,
      next.length === 0 && !fallbackItems.length ? undefined : next,
      scope,
    );
  };

  const addRaw = (raw: string) => {
    const parts = raw
      .split(/\r?\n/)
      .map((s) => s.trim())
      .filter(Boolean);
    if (parts.length === 0) return;
    const base = isOverridden ? explicitItems : fallbackItems;
    const next = [...base];
    for (const part of parts) {
      if (!next.includes(part)) next.push(part);
    }
    setDraft("");
    commit(next);
  };

  const removeAt = (idx: number) => {
    const next = items.filter((_, i) => i !== idx);
    commit(next);
  };

  const visibleItems = collapseByDefault && !expandedInherited ? [] : items;

  return (
    <div className="space-y-2">
      {collapseByDefault && (
        <button
          type="button"
          onClick={() => setExpandedInherited((prev) => !prev)}
          className="inline-flex items-center gap-1.5 text-xs text-muted-foreground transition-colors hover:text-foreground"
        >
          <ChevronRightIcon
            className={cn(
              "size-3.5 transition-transform duration-150",
              expandedInherited && "rotate-90",
            )}
          />
          <span>
            {expandedInherited
              ? t("sf.list_hide_defaults", { n: fallbackItems.length })
              : t("sf.list_show_defaults", { n: fallbackItems.length })}
          </span>
        </button>
      )}

      {visibleItems.length > 0 && (
        <div className="max-h-48 space-y-1 overflow-y-auto">
          {(() => {
            const seen = new Map<string, number>();
            return visibleItems.map((item, idx) => {
              const count = seen.get(item) ?? 0;
              seen.set(item, count + 1);
              return (
                <div
                  key={`${item}#${count}`}
                  className={cn(
                    "group/item flex items-center gap-2 rounded-lg px-2.5 py-1.5 font-mono text-xs",
                    isOverridden
                      ? "bg-accent/55 text-foreground"
                      : "bg-accent/35 text-muted-foreground",
                  )}
                >
                  <span className="min-w-0 flex-1 break-all">{item}</span>
                  <button
                    type="button"
                    onClick={() => removeAt(idx)}
                    aria-label={`${t("sp.remove_model")} ${item}`}
                    className="flex size-5 shrink-0 items-center justify-center rounded text-text-tertiary opacity-60 transition-opacity hover:bg-surface-hover hover:text-destructive group-hover/item:opacity-100 max-md:size-7 max-md:opacity-85 pointer-coarse:size-7 pointer-coarse:opacity-85"
                  >
                    <XIcon className="size-3" />
                  </button>
                </div>
              );
            });
          })()}
        </div>
      )}

      <div className="flex items-center gap-1.5">
        <Input
          type="text"
          value={draft}
          aria-label={field.label}
          placeholder={t("sf.list_add_ph")}
          autoComplete="off"
          spellCheck={false}
          onChange={(event) => setDraft(event.target.value)}
          onPaste={(event) => {
            const pasted = event.clipboardData.getData("text");
            if (pasted.includes("\n")) {
              event.preventDefault();
              addRaw(pasted);
            }
          }}
          onKeyDown={(event) => {
            if (event.nativeEvent.isComposing) return;
            if (event.key === "Enter") {
              event.preventDefault();
              addRaw(draft);
            }
          }}
          className="h-8 min-w-0 flex-1 rounded-lg font-mono text-xs shadow-none"
        />
        {draft.trim() && (
          <Button type="button" size="xs" variant="secondary" onClick={() => addRaw(draft)}>
            <PlusIcon className="size-3.5" />
            {t("common.add")}
          </Button>
        )}
      </div>
    </div>
  );
}

// ---------- 原地点击重命名标题（Model ID / Provider ID / Pattern） ----------

export function InlineEditableTitle({
  value,
  subtitle,
  badges,
  canEdit,
  disabledReason,
  placeholder,
  ariaLabel,
  validate,
  affectedRefs,
  onCommit,
}: {
  value: string;
  subtitle?: string;
  badges?: ReactNode;
  canEdit: boolean;
  disabledReason?: string;
  placeholder?: string;
  ariaLabel: string;
  /** 返回错误文本表示不可保存；返回 `null` 表示合法。 */
  validate: (next: string) => string | null;
  /** 将被自动同步更新的引用列表（如 `models.roles.explore`）。 */
  affectedRefs?: string[];
  onCommit: (next: string) => Promise<boolean>;
}) {
  const t = useT();
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(value);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    setDraft(value);
    setEditing(false);
  }, [value]);

  const trimmed = draft.trim();
  const validationError = editing ? validate(trimmed) : null;
  const changed = trimmed !== value;

  const submit = async () => {
    if (busy || validationError) return;
    if (!changed) {
      setEditing(false);
      return;
    }
    setBusy(true);
    const ok = await onCommit(trimmed);
    setBusy(false);
    if (ok) setEditing(false);
  };

  if (editing) {
    return (
      <div className="min-w-0 flex-1 space-y-1.5 max-md:basis-full">
        <div className="flex flex-wrap items-center gap-1.5">
          <Input
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.nativeEvent.isComposing) return;
              if (event.key === "Enter") {
                event.preventDefault();
                void submit();
              }
              if (event.key === "Escape") {
                setDraft(value);
                setEditing(false);
              }
            }}
            placeholder={placeholder}
            aria-label={ariaLabel}
            spellCheck={false}
            autoFocus
            className="h-7.5 min-w-0 flex-1 rounded-lg font-mono text-xs font-medium shadow-none md:min-w-44"
          />
          <Button
            type="button"
            size="xs"
            disabled={busy || Boolean(validationError)}
            onClick={() => void submit()}
          >
            <CheckIcon className="size-3.5" />
            {t("common.save")}
          </Button>
          <Button
            type="button"
            size="xs"
            variant="ghost"
            disabled={busy}
            onClick={() => {
              setDraft(value);
              setEditing(false);
            }}
          >
            {t("common.cancel")}
          </Button>
        </div>
        {validationError ? (
          <p className="text-xs text-destructive">{validationError}</p>
        ) : changed && affectedRefs && affectedRefs.length > 0 ? (
          <p className="text-2xs text-brand">
            {t("sp.rename_refs_hint", { refs: affectedRefs.join(", ") })}
          </p>
        ) : null}
      </div>
    );
  }

  return (
    <div className="min-w-0 flex-1 max-md:basis-28">
      <div className="flex flex-wrap items-center gap-1.5">
        {canEdit ? (
          <div className="group/title -ml-1.5 inline-flex max-w-full items-center gap-1 rounded-lg px-1.5 py-0.5 transition-colors hover:bg-accent">
            <h3 className="min-w-0 truncate font-mono text-sm font-semibold text-foreground">
              <button
                type="button"
                onClick={() => {
                  setDraft(value);
                  setEditing(true);
                }}
                className="max-w-full truncate text-left"
              >
                {value}
              </button>
            </h3>
            <button
              type="button"
              onClick={() => {
                setDraft(value);
                setEditing(true);
              }}
              title={ariaLabel}
              aria-label={ariaLabel}
              className="flex size-5 shrink-0 items-center justify-center rounded text-text-tertiary opacity-55 transition-opacity group-hover/title:opacity-100 hover:text-foreground max-md:size-7 max-md:opacity-85 pointer-coarse:size-7 pointer-coarse:opacity-85"
            >
              <PencilIcon className="size-3" />
            </button>
          </div>
        ) : (
          <h3
            title={disabledReason}
            className="truncate font-mono text-sm font-semibold text-foreground"
          >
            {value}
          </h3>
        )}
        {badges}
      </div>
      {subtitle && <p className="truncate text-xs text-text-tertiary">{subtitle}</p>}
    </div>
  );
}

// ---------- 高级选项原地折叠区（点击后就在按钮正下方展开并自动滚动进视野） ----------

export function AdvancedDisclosure({
  count,
  modifiedCount = 0,
  children,
}: {
  count: number;
  modifiedCount?: number;
  children: ReactNode;
}) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const contentRef = useRef<HTMLDivElement>(null);

  const toggle = () => {
    setOpen((prev) => {
      const next = !prev;
      if (next) {
        // 等 FoldPanel 首帧挂载并撑开后，将高级区温和滚入可视区域，避免用户以为没反应。
        window.requestAnimationFrame(() => {
          window.setTimeout(() => {
            contentRef.current?.scrollIntoView({ behavior: "smooth", block: "nearest" });
          }, 120);
        });
      }
      return next;
    });
  };

  return (
    <div className="pt-1">
      <button
        type="button"
        aria-expanded={open}
        onClick={toggle}
        className="group/adv flex w-full items-center justify-between gap-2 rounded-xl bg-accent/40 px-3.5 py-2.5 text-left transition-colors hover:bg-accent/70"
      >
        <span className="flex items-center gap-2 text-xs font-medium text-muted-foreground transition-colors group-hover/adv:text-foreground">
          <ChevronRightIcon
            className={cn(
              "size-3.5 text-text-tertiary transition-transform duration-200 ease-[var(--ease-out-expo)]",
              open && "rotate-90",
            )}
          />
          <span>{open ? t("sf.advanced_hide") : t("sf.advanced_show", { n: count })}</span>
        </span>
        <span className="flex items-center gap-1.5">
          {modifiedCount > 0 && (
            <Badge variant="brand">{t("sf.modified_n", { n: modifiedCount })}</Badge>
          )}
          {open && (
            <span className="font-mono text-2xs text-text-tertiary tabular-nums">{count}</span>
          )}
        </span>
      </button>
      <div ref={contentRef}>
        <FoldPanel open={open} className="pt-3">
          {children}
        </FoldPanel>
      </div>
    </div>
  );
}

// ---------- 字段重置按钮 ----------

export function FieldResetButton({ visible, onClick }: { visible: boolean; onClick: () => void }) {
  const t = useT();
  const reducedMotion = useReducedMotion();

  if (reducedMotion) {
    if (!visible) return null;
    return (
      <button
        type="button"
        onClick={onClick}
        className="inline-flex size-5 shrink-0 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-accent hover:text-foreground max-md:size-7 pointer-coarse:size-7"
        title={t("sf.reset_hint")}
        aria-label={t("sf.reset")}
      >
        <RotateCcwIcon className="size-3" />
      </button>
    );
  }

  return (
    <AnimatePresence initial={false}>
      {visible && (
        <motion.button
          type="button"
          initial={{ opacity: 0, scale: 0.85 }}
          animate={{ opacity: 1, scale: 1, transition: { duration: 0.14, ease: EASE_OUT_EXPO } }}
          exit={{ opacity: 0, scale: 0.85, transition: { duration: 0.12, ease: EASE_STANDARD } }}
          onClick={onClick}
          className="inline-flex size-5 shrink-0 items-center justify-center rounded-md text-text-tertiary opacity-50 transition-all group-hover/row:opacity-100 hover:bg-accent hover:text-foreground focus-visible:opacity-100 max-md:size-7 max-md:opacity-85 pointer-coarse:size-7 pointer-coarse:opacity-85"
          title={t("sf.reset_hint")}
          aria-label={t("sf.reset")}
        >
          <RotateCcwIcon className="size-3" />
        </motion.button>
      )}
    </AnimatePresence>
  );
}
