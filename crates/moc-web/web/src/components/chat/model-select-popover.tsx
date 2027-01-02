// 模型选择器触发器与懒加载弹层宿主：静态入口不引入 ui/command（cmdk），打开弹层时再按需加载面板。

import { BotIcon, ChevronDownIcon } from "lucide-react";
import { type ComponentType, lazy, Suspense, useState } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { t, useT } from "@/lib/i18n";
import { compactTokens, modelName, parseFusion, parseSelector } from "@/lib/models";
import { cn } from "@/lib/utils";
import { selectModels, useConnection } from "@/store/connection";
import { setSessionModel } from "@/store/lifecycle";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";
import type { PickerPanelProps, SpecialModelOption } from "./model-select-panel";

export type { PickerPanelProps, SpecialModelOption };

let cachedPickerPanel: ComponentType<PickerPanelProps> | null = null;
const LazyPickerPanel = lazy(() =>
  import("./model-select-panel").then((module) => {
    cachedPickerPanel = module.PickerPanel;
    return { default: module.PickerPanel };
  }),
);

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

async function apply(sessionId: string, selector: string): Promise<void> {
  try {
    const result = await setSessionModel(sessionId, selector);
    if (result?.compaction_error) {
      toast.error(t("mp.compact_failed", { error: result.compaction_error }));
    } else if (result?.overflow) {
      const { tokens, context_window } = result.overflow;
      toast(
        t("mp.overflow", {
          tokens: compactTokens(tokens),
          window: compactTokens(context_window),
        }),
        {
          description: t("mp.overflow_hint"),
        },
      );
    }
  } catch (error) {
    toast.error(t("mp.switch_failed", { error: errorText(error) }));
  }
}

export function PickerPanel(props: PickerPanelProps) {
  const [mountSync] = useState(() => cachedPickerPanel !== null);
  if (mountSync && cachedPickerPanel) {
    const Resolved = cachedPickerPanel;
    return <Resolved {...props} />;
  }
  return (
    <Suspense fallback={null}>
      <LazyPickerPanel {...props} />
    </Suspense>
  );
}

export function ModelPicker({ sessionId, disabled }: { sessionId: string; disabled?: boolean }) {
  const t = useT();
  const open = useUi((state) => state.modelPicker === sessionId);
  const models = useConnection(selectModels);
  const fallback = useConnection((state) => state.config?.default_model ?? "");
  const selector = useTranscript((state) => state.bySession[sessionId]?.info.model) || fallback;

  const fusion = parseFusion(selector);
  const parsed = parseSelector(selector, models);
  const label = fusion ? "Fusion" : modelName(parsed.id) || t("mp.default_model");
  const level = fusion ? undefined : parsed.level;

  const setOpen = (next: boolean) => {
    useUi.getState().set({ modelPicker: next ? sessionId : null });
  };

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          disabled={disabled}
          className="inline-flex h-8 min-w-0 max-w-full items-center gap-1.5 overflow-hidden rounded-lg px-2.5 text-ui text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:pointer-events-none disabled:opacity-50 data-[state=open]:bg-accent data-[state=open]:text-foreground @max-[6rem]/model:w-8 @max-[6rem]/model:justify-center @max-[6rem]/model:px-0"
          title={level ? `${label} · ${level}` : label}
          aria-label={t("mp.pick")}
        >
          <BotIcon className="hidden size-4 @max-[6rem]/model:block" />
          <span className="min-w-0 max-w-[180px] truncate @max-[6rem]/model:hidden">{label}</span>
          {level && (
            <span className="shrink-0 whitespace-nowrap text-text-tertiary @max-[15em]/model:hidden">
              · {level}
            </span>
          )}
        </button>
      </PopoverTrigger>

      <PopoverContent
        align="end"
        side="top"
        sideOffset={8}
        className="flex max-h-(--radix-popover-content-available-height) w-72 max-w-[calc(100vw-2rem)] flex-col overflow-hidden p-0"
      >
        {open && (
          <PickerPanel
            selector={selector}
            sessionId={sessionId}
            onPick={(next) => void apply(sessionId, next)}
            onClose={() => setOpen(false)}
          />
        )}
      </PopoverContent>
    </Popover>
  );
}

/**
 * 计划审阅「新会话模型」的受控选择器：只把 selector 交给 onChange，
 * 不写回会话。触发器采用无描边柔灰风格，符合 DESIGN.md 表单规范。
 */
export function ExecutionModelPicker({
  value,
  onChange,
  disabled,
  className,
  side = "top",
}: {
  /** 生效的 selector；未单独选择时调用方传入会话当前模型。 */
  value: string;
  onChange: (next: string) => void;
  disabled?: boolean;
  className?: string;
  side?: "top" | "bottom" | "left" | "right";
}) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const models = useConnection(selectModels);

  const fusion = parseFusion(value);
  const parsed = parseSelector(value, models);
  const label = fusion ? "Fusion" : modelName(parsed.id) || t("mp.default_model");

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <Button
          size="sm"
          variant="secondary"
          disabled={disabled}
          title={t("pr.new_model_title")}
          className={cn(
            "group/mp justify-between gap-1.5 bg-accent/70 px-2.5 font-normal text-ui hover:bg-accent",
            className,
          )}
        >
          <span className="truncate">{label}</span>
          <ChevronDownIcon className="size-3.5 shrink-0 opacity-60 transition-transform duration-150 group-data-[state=open]/mp:rotate-180" />
        </Button>
      </PopoverTrigger>
      <PopoverContent
        align="end"
        side={side}
        sideOffset={8}
        className="flex max-h-(--radix-popover-content-available-height) w-72 max-w-[calc(100vw-2rem)] flex-col overflow-hidden p-0"
      >
        {open && <PickerPanel selector={value} onPick={onChange} onClose={() => setOpen(false)} />}
      </PopoverContent>
    </Popover>
  );
}

/**
 * 设置页模型角色与 Fusion 槽位的可搜索弹窗选择器：复用聊天栏 `PickerPanel`，
 * 支持角色专属选项与标题模型的默认等级。
 */
export function RoleModelPicker({
  value,
  displayLabel,
  displayLevel,
  muted,
  specials,
  preferOff,
  disabled,
  ariaLabel,
  className,
  onChange,
}: {
  /** 当前显式 selector；空串表示未显式覆盖（使用默认/继承值）。 */
  value: string;
  displayLabel: string;
  displayLevel?: string;
  /** 处于默认/未配置态时弱化主文字色，与显式配置清晰区隔。 */
  muted?: boolean;
  specials?: SpecialModelOption[];
  preferOff?: boolean;
  disabled?: boolean;
  ariaLabel?: string;
  className?: string;
  onChange: (next: string) => void;
}) {
  const [open, setOpen] = useState(false);

  return (
    <Popover open={disabled ? false : open} onOpenChange={(next) => !disabled && setOpen(next)}>
      <PopoverTrigger asChild>
        <Button
          type="button"
          size="sm"
          variant="secondary"
          disabled={disabled}
          aria-label={ariaLabel}
          className={cn(
            "group/rmp h-8 w-full justify-between gap-2 rounded-lg bg-accent/70 px-2.5 font-normal text-ui hover:bg-accent",
            (muted ?? !value) && "text-muted-foreground",
            className,
          )}
        >
          <span className="min-w-0 truncate text-left">
            {displayLabel}
            {displayLevel && <span className="text-text-tertiary"> · {displayLevel}</span>}
          </span>
          <ChevronDownIcon className="size-3.5 shrink-0 opacity-60 transition-transform duration-150 group-data-[state=open]/rmp:rotate-180" />
        </Button>
      </PopoverTrigger>
      <PopoverContent
        align="end"
        side="bottom"
        sideOffset={6}
        collisionPadding={12}
        className="flex max-h-(--radix-popover-content-available-height) w-72 max-w-[calc(100vw-2rem)] flex-col overflow-hidden p-0"
      >
        {open && (
          <PickerPanel
            selector={value}
            specials={specials}
            allowFusion={false}
            showManage={false}
            preferOff={preferOff}
            onPick={onChange}
            onClose={() => setOpen(false)}
          />
        )}
      </PopoverContent>
    </Popover>
  );
}
