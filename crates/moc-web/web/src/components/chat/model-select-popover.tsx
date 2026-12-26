// 模型选择器：可搜索列表 + 锚在高亮项旁的详情卡。列表高亮项（悬停或方向键）决定详情卡内容；
// 详情卡里改思考强度会直接切到该模型，Fast Mode 是会话级开关。
// selector 形如 `provider/model[:level]`；规范 Fusion selector 经 Fusion 卡配置。

import { CheckIcon, ChevronDownIcon, PinIcon, Settings2Icon } from "lucide-react";
import { type ReactNode, useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import {
  Command,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command";
import { Popover, PopoverAnchor, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { t, useT } from "@/lib/i18n";
import {
  compactTokens,
  fusionSelector,
  groupByProvider,
  modelName,
  parseFusion,
  parseSelector,
  providerOf,
  reasoningLevels,
} from "@/lib/models";
import { useNarrow } from "@/lib/use-narrow";
import { cn } from "@/lib/utils";
import type { ModelInfo, ModelPricing } from "@/protocol/types";
import {
  selectModelLevels,
  selectModels,
  selectPinnedModels,
  selectRecentModels,
  setModelPinned,
  useConnection,
} from "@/store/connection";
import { setSessionFastMode, setSessionModel } from "@/store/lifecycle";
import { useTranscript } from "@/store/transcript";
import { openSettings, useUi } from "@/store/ui";

/** 列表里 Fusion 项的 cmdk value；模型 ID 都带 `provider/` 前缀，不会撞名。 */
const FUSION_VALUE = "fusion";
/** 「最近使用」项的 cmdk value 前缀：同一模型可同时出现在最近使用与供应商分组，value 不能相同。 */
const RECENT_PREFIX = "recent:";
/** 固定项独立于供应商分组，避免 cmdk value 重复。 */
const PINNED_PREFIX = "pinned:";
/** 角色特殊项（inherit / local / none / 默认回落）的 cmdk value 前缀，避免与空串或模型 ID 撞名。 */
const SPECIAL_PREFIX = "special:";

/** 模型选择器顶部的角色特殊项（如继承、本地生成、禁用或恢复默认）。 */
export type SpecialModelOption = {
  /** 写回配置的伪值；空串表示删除当前作用域覆写、回到默认/继承值。 */
  value: string;
  label: string;
  keywords?: string[];
};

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

/** 每百万 token 单价：最多三位小数并去掉尾随零，`$1`、`$0.075`、`$1.25`。 */
function price(value: number): string {
  return `$${Number(value.toFixed(3))}`;
}

/** selector 的短模型名（去供应商前缀与思考等级），组合展示用。 */
function shortName(selector: string, models: ModelInfo[]): string {
  return modelName(parseSelector(selector, models).id);
}

/** 详情卡的一行：左标签、右控件。 */
function CardRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex h-8 items-center justify-between gap-3">
      <span className="text-ui text-muted-foreground">{label}</span>
      {children}
    </div>
  );
}

/** 详情卡里的思考强度下拉：无边框、只在悬停时出底色。 */
function LevelSelect({
  value,
  levels,
  onChange,
}: {
  value: string | undefined;
  levels: string[];
  onChange: (level: string) => void;
}) {
  const t = useT();
  return (
    <Select value={value ?? ""} onValueChange={onChange}>
      <SelectTrigger
        size="sm"
        aria-label={t("mp.level")}
        className="h-7 gap-1 border-0 bg-transparent px-2 text-ui text-foreground shadow-none hover:bg-accent dark:bg-transparent dark:hover:bg-accent [&_svg]:size-3.5"
      >
        <SelectValue placeholder={t("mp.default")} />
      </SelectTrigger>
      <SelectContent position="popper" align="end" className="min-w-32">
        {levels.map((level) => (
          <SelectItem key={level} value={level} className="text-ui">
            {level}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

function FastModeRow({
  label = "Fast Mode",
  enabled,
  onChange,
}: {
  label?: string;
  enabled: boolean;
  onChange: (next: boolean) => void;
}) {
  return (
    <CardRow label={label}>
      <Switch checked={enabled} onCheckedChange={onChange} aria-label={label} />
    </CardRow>
  );
}

/** 价格格：只画配置了的单价，模型没配 pricing 时整段不出现。 */
function PriceGrid({
  pricing,
  origin,
}: {
  pricing: ModelPricing;
  origin?: ModelInfo["pricing_origin"];
}) {
  const t = useT();
  const cells: [string, number][] = [[t("mp.input"), pricing.input]];
  if (pricing.cache_read != null) cells.push([t("mp.cache_read"), pricing.cache_read]);
  if (pricing.cache_write != null) cells.push([t("mp.cache_write"), pricing.cache_write]);
  cells.push([t("mp.output"), pricing.output]);
  return (
    <div
      className={cn(
        "@container/price grid gap-1 border-t border-border-subtle px-2 pt-2.5 pb-1",
        cells.length === 2 && "grid-cols-2",
        cells.length === 3 && "grid-cols-3",
        cells.length === 4 && "grid-cols-2 @min-[22rem]/price:grid-cols-4",
      )}
    >
      {cells.map(([label, value]) => (
        <div key={label} className="min-w-0 rounded-lg px-2 py-1.5">
          <div className="truncate text-2xs text-text-tertiary">{label}</div>
          <div className="mt-0.5 whitespace-nowrap text-ui text-foreground tabular-nums">
            {price(value)}
            <span className="whitespace-nowrap text-2xs text-text-tertiary"> / 1M</span>
          </div>
        </div>
      ))}
      {origin?.kind === "auto" && (
        <div
          title={origin.matched_id}
          className="col-span-full px-2 pb-1 text-2xs text-text-tertiary"
        >
          {t("mp.pricing_auto", { source: origin.source })}
        </div>
      )}
    </div>
  );
}

function modelSpecs(model: ModelInfo) {
  return [
    providerOf(model.id),
    model.context_window ? t("mp.ctx", { n: compactTokens(model.context_window) }) : "",
    model.max_output_tokens ? t("mp.out", { n: compactTokens(model.max_output_tokens) }) : "",
    model.inputs?.includes("image") ? t("mp.images") : "",
    model.inputs?.includes("audio") ? "Audio" : "",
    model.inputs?.includes("video") ? "Video" : "",
  ].filter(Boolean);
}

function ModelCard({
  model,
  level,
  preferOff,
  fast,
  onLevel,
  onFast,
  pinned,
  pinPending,
  onPin,
}: {
  model: ModelInfo;
  level: string | undefined;
  /** 为真时在思考强度列表中补入 `off`（用于标题模型等默认关闭思考的角色）。 */
  preferOff?: boolean;
  fast: boolean;
  onLevel: (level: string) => void;
  /** 会话级开关；非会话目标（新会话模型、设置角色）不传，行整体隐藏。 */
  onFast?: (next: boolean) => void;
  pinned: boolean;
  pinPending: boolean;
  /** 缺省时隐藏图钉按钮（只读选择器如 `model://` 补全）。 */
  onPin?: () => void;
}) {
  const t = useT();
  const baseLevels = model.thinking_levels ?? [];
  const levels =
    preferOff && reasoningLevels(model).length > 0 && !baseLevels.includes("off")
      ? ["off", ...baseLevels]
      : baseLevels;
  const meta = modelSpecs(model);
  return (
    <>
      <div className="px-4 pt-3 pb-2">
        <div className="flex min-h-8 items-center justify-between gap-2">
          <div className="min-w-0 truncate text-sm font-medium text-foreground">
            {modelName(model.id)}
          </div>
          {onPin && (
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              aria-label={t(pinned ? "mp.unpin" : "mp.pin")}
              title={t(pinned ? "mp.unpin" : "mp.pin")}
              aria-pressed={pinned}
              aria-disabled={pinPending}
              onClick={onPin}
              className={cn("-mr-1", pinned && "text-foreground")}
            >
              <PinIcon className={cn(pinned && "fill-current")} />
            </Button>
          )}
        </div>
        <div className="mt-1 text-xs text-text-tertiary">{meta.join(" · ")}</div>
      </div>
      {(reasoningLevels(model).length > 0 || model.fast_mode) && (
        <div className="px-4 pb-2">
          {reasoningLevels(model).length > 0 && (
            <CardRow label={t("mp.level")}>
              <LevelSelect value={level} levels={levels} onChange={onLevel} />
            </CardRow>
          )}
          {model.fast_mode && onFast && <FastModeRow enabled={fast} onChange={onFast} />}
        </div>
      )}
      {model.pricing && <PriceGrid pricing={model.pricing} origin={model.pricing_origin} />}
    </>
  );
}

type FusionDraft = { lead: string; sidekick: string };

/** 最近组合和草稿都可能引用已下线的模型。不能静默改用另一个模型或等级。 */
function validSlot(side: ReturnType<typeof parseSelector>): boolean {
  return Boolean(
    side.model &&
      (!side.level || side.level === "off" || side.model.thinking_levels?.includes(side.level)),
  );
}

function validPair({ lead, sidekick }: FusionDraft, models: ModelInfo[]): boolean {
  return (
    !lead.includes("+") &&
    validSlot(parseSelector(lead, models)) &&
    validSlot(parseSelector(sidekick, models))
  );
}

/** Fusion 组合的一侧：模型下拉（按供应商分组）+ 思考强度下拉（模型不支持时省略）。 */
function FusionSlotRow({
  label,
  value,
  models,
  rememberedLevels,
  onChange,
}: {
  label: "Lead" | "Sidekick";
  value: string;
  models: ModelInfo[];
  rememberedLevels: Record<string, string>;
  onChange: (selector: string) => void;
}) {
  const t = useT();
  const parsed = parseSelector(value, models);
  const levels = parsed.model?.thinking_levels ?? [];
  const hasReasoning = reasoningLevels(parsed.model).length > 0;
  const choices = label === "Lead" ? models.filter((model) => !model.id.includes("+")) : models;
  const valid = validSlot(parsed) && (label !== "Lead" || !value.includes("+"));
  const pricing = parsed.model?.pricing;
  return (
    <div className="space-y-1">
      <div className="flex items-center gap-2">
        <span className="w-16 shrink-0 text-ui text-muted-foreground">{label}</span>
        <Select
          value={parsed.id || undefined}
          onValueChange={(id) => {
            const next = models.find((model) => model.id === id);
            const remembered = rememberedLevels[id];
            const level =
              remembered && next?.thinking_levels?.includes(remembered)
                ? remembered
                : parsed.level && next?.thinking_levels?.includes(parsed.level)
                  ? parsed.level
                  : undefined;
            onChange(level ? `${id}:${level}` : id);
          }}
        >
          <SelectTrigger
            size="sm"
            aria-label={label}
            className="h-8 min-w-0 flex-1 rounded-lg text-ui shadow-none"
          >
            <SelectValue placeholder={t("mp.unselected")} />
          </SelectTrigger>
          <SelectContent>
            {groupByProvider(choices).map(([provider, list]) => (
              <SelectGroup key={provider}>
                <SelectLabel className="text-2xs">{provider}</SelectLabel>
                {list.map((model) => (
                  <SelectItem key={model.id} value={model.id}>
                    {modelName(model.id)}
                  </SelectItem>
                ))}
              </SelectGroup>
            ))}
          </SelectContent>
        </Select>
        {hasReasoning && (
          <Select
            value={parsed.level ?? ""}
            onValueChange={(level) => onChange(`${parsed.id}:${level}`)}
          >
            <SelectTrigger
              size="sm"
              className="h-8 w-[84px] shrink-0 rounded-lg text-ui shadow-none"
              aria-label={`${label} ${t("mp.level")}`}
            >
              <SelectValue placeholder={t("mp.level_short")} />
            </SelectTrigger>
            <SelectContent>
              {levels.map((level) => (
                <SelectItem key={level} value={level}>
                  {level}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        )}
      </div>
      {value && !valid ? (
        <div className="text-xs text-destructive">{t("mp.fusion_unavailable")}</div>
      ) : parsed.model ? (
        <div className="flex flex-wrap justify-between gap-x-2 text-2xs text-text-tertiary">
          <span className="break-words">{modelSpecs(parsed.model).join(" · ")}</span>
          <span className="tabular-nums" title={t("mp.fusion_price")}>
            {pricing
              ? `in ${price(pricing.input)} · out ${price(pricing.output)} / 1M`
              : t("mp.fusion_no_price")}
          </span>
        </div>
      ) : null}
    </div>
  );
}

function FusionCard({
  draft,
  models,
  rememberedLevels,
  current,
  fast,
  onDraft,
  onApply,
  onFast,
}: {
  draft: FusionDraft;
  models: ModelInfo[];
  rememberedLevels: Record<string, string>;
  current: string;
  fast: boolean;
  onDraft: (draft: FusionDraft) => void;
  onApply: () => void;
  onFast?: (next: boolean) => void;
}) {
  const t = useT();
  const lead = parseSelector(draft.lead, models).model;
  const ready = validPair(draft, models);
  return (
    <>
      <div className="px-4 pt-3.5 pb-2">
        <div className="text-sm font-medium text-foreground">Fusion</div>
        <div className="mt-1 text-xs text-text-tertiary">{t("mp.fusion_desc")}</div>
      </div>
      <div className="flex flex-col gap-2 px-4 pt-1 pb-2">
        <FusionSlotRow
          label="Lead"
          value={draft.lead}
          models={models}
          rememberedLevels={rememberedLevels}
          onChange={(selector) => onDraft({ ...draft, lead: selector })}
        />
        <FusionSlotRow
          label="Sidekick"
          value={draft.sidekick}
          models={models}
          rememberedLevels={rememberedLevels}
          onChange={(selector) => onDraft({ ...draft, sidekick: selector })}
        />
        {lead?.fast_mode && onFast && (
          <FastModeRow label="Lead Fast Mode" enabled={fast} onChange={onFast} />
        )}
      </div>
      <div className="px-4 pt-1 pb-3.5">
        <Button
          size="sm"
          variant="success"
          className="w-full"
          disabled={!ready || fusionSelector(draft.lead, draft.sidekick) === current}
          onClick={onApply}
        >
          {t("mp.apply")}
        </Button>
      </div>
    </>
  );
}

/** 弹层内容：每次打开都重新挂载，草稿与高亮项随之按当前 selector 初始化。
 *  受控组件：`selector` 是当前值，`onPick` 收到新 selector；`sessionId` 仅
 *  会话目标需要（Fast Mode 行）。
 *  详情卡是锚在高亮项上的子浮层：优先出现在列表右侧，放不下时翻到左侧。 */
export function PickerPanel({
  selector,
  sessionId,
  specials,
  allowFusion = true,
  showManage = true,
  preferOff = false,
  readOnly = false,
  initialSearch,
  onPick,
  onClose,
}: {
  selector: string;
  sessionId?: string;
  /** 角色专属伪值项，排在列表最前。 */
  specials?: SpecialModelOption[];
  /** 是否允许选择 Fusion 组合（设置页角色与槽位关闭）。 */
  allowFusion?: boolean;
  /** 是否在底部显示「Manage providers」跳转入口。 */
  showManage?: boolean;
  /** 未显式带 `:level` 的模型默认落到 `off`（标题生成角色）。 */
  preferOff?: boolean;
  /** 只读继承排序/记忆等级/置顶，不修改置顶、最近使用、思考等级记忆或会话模型。 */
  readOnly?: boolean;
  /** 初始搜索过滤词（如 `model://gpt` 触发时带入 `gpt`）。 */
  initialSearch?: string;
  onPick: (next: string) => void;
  onClose: () => void;
}) {
  const t = useT();
  const narrow = useNarrow();
  const models = useConnection(selectModels);
  const recents = useConnection(selectRecentModels);
  const rememberedLevels = useConnection(selectModelLevels);
  const pinned = useConnection(selectPinnedModels);
  const pinnedIds = useMemo(() => new Set(pinned), [pinned]);
  const pinnedModels = useMemo(() => {
    const byId = new Map(models.map((model) => [model.id, model]));
    return pinned.flatMap((id) => {
      const model = byId.get(id);
      return model ? [model] : [];
    });
  }, [models, pinned]);
  const [pinPending, setPinPending] = useState(false);
  const pinBusy = useRef(false);
  const fusionDefaults = useConnection((state) => state.config?.fusion);
  const info = useTranscript((state) => (sessionId ? state.bySession[sessionId]?.info : undefined));
  const fast = Boolean(info?.fast_mode);

  // 详情卡改思考强度不关闭弹层：在异步保存返回前先反映本次选择，
  // 防止用户紧接着点列表行时读到旧 selector 把刚选的等级覆盖回默认/off。
  const [picked, setPicked] = useState<{ base: string; next: string } | null>(null);
  const effectiveSelector = picked && picked.base === selector ? picked.next : selector;

  const fusion = allowFusion ? parseFusion(effectiveSelector) : null;
  const parsed = parseSelector(effectiveSelector, models);
  const isSpecialSelected = Boolean(specials?.some((option) => option.value === effectiveSelector));
  const [draftLevels, setDraftLevels] = useState<Record<string, string>>({});
  const [activeValue, setActive] = useState(() => {
    if (isSpecialSelected) return `${SPECIAL_PREFIX}${effectiveSelector}`;
    if (fusion) return FUSION_VALUE;
    if (parsed.id) return pinnedIds.has(parsed.id) ? `${PINNED_PREFIX}${parsed.id}` : parsed.id;
    if (initialSearch) {
      const query = initialSearch.toLowerCase();
      const match = models.find((model) => model.id.toLowerCase().includes(query));
      if (match) return match.id;
    }
    if (pinnedModels.length > 0) return `${PINNED_PREFIX}${pinnedModels[0].id}`;
    const firstRecent = recents.find((item) => {
      if (parseFusion(item)) return false;
      const id = parseSelector(item, models).id;
      return models.some((model) => model.id === id);
    });
    if (firstRecent) return `${RECENT_PREFIX}${parseSelector(firstRecent, models).id}`;
    return models[0]?.id ?? "";
  });
  const [search, setSearch] = useState(() => initialSearch ?? "");
  // 固定项与 Recent 重排时保持详情身份；搜索只显示供应商分组。
  const pinnedActiveId = activeValue.startsWith(PINNED_PREFIX)
    ? activeValue.slice(PINNED_PREFIX.length)
    : null;
  const recentActiveId = activeValue.startsWith(RECENT_PREFIX)
    ? activeValue.slice(RECENT_PREFIX.length)
    : null;
  let active = activeValue;
  if (pinnedActiveId && (search || !pinnedIds.has(pinnedActiveId))) {
    active = pinnedActiveId;
  } else if (recentActiveId && pinnedIds.has(recentActiveId)) {
    active = search ? recentActiveId : `${PINNED_PREFIX}${recentActiveId}`;
  }
  // 只有高亮项挂这个 ref；换高亮时换成新的锚对象，Popper 据此重新定位。
  const [anchor, setAnchor] = useState<HTMLElement | null>(null);
  const [narrowDetailMaxHeight, setNarrowDetailMaxHeight] = useState<number>();
  const list = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (!narrow) {
      setNarrowDetailMaxHeight(undefined);
      return;
    }
    const update = () => {
      const box = list.current?.parentElement;
      if (!box) return;
      const rect = box.getBoundingClientRect();
      const above = rect.top - 20;
      const below = window.innerHeight - rect.bottom - 20;
      setNarrowDetailMaxHeight(Math.max(140, Math.floor(Math.max(above, below))));
    };
    update();
    const box = list.current?.parentElement;
    if (!box || typeof ResizeObserver === "undefined") {
      window.addEventListener("resize", update);
      return () => window.removeEventListener("resize", update);
    }
    let frame: number | null = null;
    const schedule = () => {
      if (frame !== null) return;
      frame = requestAnimationFrame(() => {
        frame = null;
        update();
      });
    };
    const observer = new ResizeObserver(schedule);
    observer.observe(box);
    window.addEventListener("resize", schedule);
    return () => {
      if (frame !== null) cancelAnimationFrame(frame);
      observer.disconnect();
      window.removeEventListener("resize", schedule);
    };
  }, [narrow]);
  const trackAnchor = useCallback((node: HTMLElement | null) => {
    // 焦点留在详情卡时，固定分组的重排也必须让新锚点保持可见。
    if (node && !list.current?.contains(document.activeElement)) {
      node.scrollIntoView({ block: "nearest" });
    }
    setAnchor(node);
  }, []);
  const anchorRef = useMemo(
    () =>
      anchor && {
        current: {
          // 窄屏锚在整张列表上下，避免侧置详情越界；宽屏继续与高亮行对齐。
          getBoundingClientRect: () => {
            if (narrow && list.current?.parentElement) {
              return list.current.parentElement.getBoundingClientRect();
            }
            const row = anchor.getBoundingClientRect();
            const box = (list.current ?? anchor).getBoundingClientRect();
            return new DOMRect(box.left, row.top, box.width, row.height);
          },
          // floating-ui 据此找滚动祖先：列表滚动时卡片跟着行走。
          contextElement: anchor,
        },
      },
    [anchor, narrow],
  );
  const anchorFor = (value: string) => (value === active ? trackAnchor : undefined);
  // 初始草稿：当前已是 Fusion 时保持两侧；否则取 models.fusion 默认；都没有则把当前值放进 lead。
  const [draft, setDraft] = useState<FusionDraft>(
    () => fusion ?? fusionDefaults ?? { lead: effectiveSelector, sidekick: "" },
  );

  // 非 Fusion 场景过滤掉最近使用里的 Fusion；preferOff 角色去掉会话最近记录的思考等级并去重，避免误带高思考等级。
  const visibleRecents = useMemo(() => {
    const filtered = recents.filter((item) => {
      const pair = parseFusion(item);
      return !pair || (allowFusion && validPair(pair, models));
    });
    if (!preferOff) return filtered;
    const seen = new Set<string>();
    const bare: string[] = [];
    for (const item of filtered) {
      const id = parseSelector(item, models).id;
      if (id && !seen.has(id)) {
        seen.add(id);
        bare.push(id);
      }
    }
    return bare;
  }, [allowFusion, models, preferOff, recents]);

  /** 按模型 ID 查找持久化的上次思考等级（兼容旧后端未下发 model_levels 时回退查 recents）。 */
  const rememberedLevelFor = (model: ModelInfo): string | undefined => {
    const allowed = model.thinking_levels;
    if (!allowed?.length) return undefined;
    const saved = rememberedLevels[model.id];
    if (saved && allowed.includes(saved)) return saved;
    for (const item of recents) {
      if (parseFusion(item)) continue;
      const entry = parseSelector(item, models);
      if (entry.id === model.id && entry.level && allowed.includes(entry.level)) {
        return entry.level;
      }
    }
    return undefined;
  };

  /** 该模型被选中时实际生效的思考等级：当前模型保持其等级；`preferOff` 默认 `off`；
   * 其余优先恢复该模型上次记忆等级，再回落到当前会话兼容等级。 */
  const levelFor = (model: ModelInfo): string | undefined => {
    if (readOnly && draftLevels[model.id]) return draftLevels[model.id];
    const hasReasoning = reasoningLevels(model).length > 0;
    if (!fusion && model.id === parsed.id) {
      if (parsed.level) return parsed.level;
      return preferOff && hasReasoning ? "off" : undefined;
    }
    if (preferOff) return hasReasoning ? "off" : undefined;
    const remembered = rememberedLevelFor(model);
    if (remembered) return remembered;
    return parsed.level && model.thinking_levels?.includes(parsed.level) ? parsed.level : undefined;
  };

  const pick = (next: string) => {
    onClose();
    if (next !== effectiveSelector) {
      setPicked({ base: selector, next });
      onPick(next);
    }
  };

  const pickModel = (model: ModelInfo) => {
    const level = levelFor(model);
    if (preferOff && (!level || level === "off")) {
      pick(model.id);
      return;
    }
    pick(level ? `${model.id}:${level}` : model.id);
  };

  const pickRecent = (
    item: string,
    entry: ReturnType<typeof parseSelector>,
    useCurrentLevel: boolean,
  ) => {
    if (
      entry.model &&
      (preferOff || useCurrentLevel || (readOnly && Boolean(draftLevels[entry.model.id])))
    ) {
      pickModel(entry.model);
      return;
    }
    pick(item);
  };

  const pickLevel = (model: ModelInfo, level: string) => {
    if (readOnly) {
      setDraftLevels((previous) => ({ ...previous, [model.id]: level }));
      return;
    }
    const next = preferOff && level === "off" ? model.id : `${model.id}:${level}`;
    if (next !== effectiveSelector) {
      setPicked({ base: selector, next });
      onPick(next);
    }
  };

  const applyFusion = () => {
    if (validPair(draft, models)) pick(fusionSelector(draft.lead, draft.sidekick));
  };

  const toggleFast = (next: boolean) => {
    if (!sessionId) return;
    setSessionFastMode(sessionId, next).catch((error) =>
      toast.error(t("mp.fast_failed", { error: errorText(error) })),
    );
  };

  // 单模型 Recent 条目按模型 ID 固定 cmdk value，避免详情卡改等级刷新 recents 时高亮失配、详情卡关闭。
  const recentItemValue = (item: string): string => {
    if (allowFusion && parseFusion(item)) return `${RECENT_PREFIX}${item}`;
    return `${RECENT_PREFIX}${parseSelector(item, models).id}`;
  };

  /** 高亮到最近使用的 Fusion 组合时，详情卡的草稿换成该组合。 */
  const highlight = (value: string) => {
    setActive(value);
    const matched =
      allowFusion && value.startsWith(RECENT_PREFIX)
        ? visibleRecents.find((item) => recentItemValue(item) === value)
        : undefined;
    const pair = matched ? parseFusion(matched) : null;
    if (pair) setDraft(pair);
  };

  const specialActive = active.startsWith(SPECIAL_PREFIX);
  const recent = active.startsWith(RECENT_PREFIX)
    ? (visibleRecents.find((item) => recentItemValue(item) === active) ?? null)
    : null;
  const fusionActive =
    allowFusion && (active === FUSION_VALUE || Boolean(recent && parseFusion(recent)));
  const recentParsed = recent && !fusionActive ? parseSelector(recent, models) : null;
  const activeModel =
    specialActive || fusionActive
      ? undefined
      : models.find(
          (model) =>
            model.id ===
            (recentParsed?.id ??
              (active.startsWith(PINNED_PREFIX) ? active.slice(PINNED_PREFIX.length) : active)),
        );
  const activeLevel = activeModel
    ? readOnly && draftLevels[activeModel.id]
      ? draftLevels[activeModel.id]
      : recentParsed
        ? !fusion &&
          !isSpecialSelected &&
          activeModel.id === parsed.id &&
          parsed.level !== undefined
          ? levelFor(activeModel)
          : (recentParsed.level ?? levelFor(activeModel))
        : levelFor(activeModel)
    : undefined;

  const togglePin = async () => {
    if (!activeModel || pinBusy.current) return;
    const modelId = activeModel.id;
    const next = !pinnedIds.has(modelId);
    pinBusy.current = true;
    setPinPending(true);
    try {
      await setModelPinned(modelId, next);
      setActive((previous) => {
        if (previous !== activeValue) return previous;
        return next && !search ? `${PINNED_PREFIX}${modelId}` : modelId;
      });
    } catch (error) {
      toast.error(t("mp.pin_failed", { error: errorText(error) }));
    } finally {
      pinBusy.current = false;
      setPinPending(false);
    }
  };

  const modelItem = (model: ModelInfo, value: string, pinnedGroup = false) => {
    const selected = !fusion && !isSpecialSelected && model.id === parsed.id;
    const level = pinnedGroup || selected ? levelFor(model) : undefined;
    return (
      <CommandItem
        key={value}
        ref={anchorFor(value)}
        value={value}
        // 固定分组只在无搜索时出现；跳过注册，避免卸载固定项时 cmdk 自动高亮首项。
        forceMount={pinnedGroup}
        keywords={[model.id]}
        onSelect={() => pickModel(model)}
        className="gap-3 rounded-lg px-2 py-1.5"
      >
        <span className="min-w-0 flex-1 truncate text-ui text-foreground">
          {modelName(model.id)}
          {level && level !== "off" && <span className="text-text-tertiary"> {level}</span>}
        </span>
        {pinnedGroup && (
          <span className="shrink-0 text-xs text-text-tertiary">{providerOf(model.id)}</span>
        )}
        {pinnedIds.has(model.id) && (
          <PinIcon aria-label={t("mp.group_pinned")} className="size-3 text-muted-foreground" />
        )}
        <CheckIcon className={cn("size-3.5 text-muted-foreground", !selected && "invisible")} />
      </CommandItem>
    );
  };
  return (
    <Popover open={Boolean(anchorRef && (fusionActive || activeModel))} onOpenChange={onClose}>
      {anchorRef && <PopoverAnchor virtualRef={anchorRef} />}
      <Command
        ref={list}
        loop
        className="min-h-0 flex-1"
        value={active}
        onValueChange={highlight}
        filter={(value, search, keywords) => {
          const query = search.toLowerCase();
          return [value, ...(keywords ?? [])].some((text) => text.toLowerCase().includes(query))
            ? 1
            : 0;
        }}
      >
        <CommandInput
          value={search}
          onValueChange={setSearch}
          placeholder={t("mp.search")}
          className="h-10 text-ui"
        />
        <CommandList
          className={cn(
            "min-h-0 p-1",
            narrow ? "max-h-[min(14rem,36dvh)]" : "max-h-[min(20rem,45dvh)]",
          )}
          onWheel={(event) => event.stopPropagation()}
        >
          <CommandEmpty className="py-8 text-center text-xs text-text-tertiary">
            {models.length === 0 && !specials?.length ? t("mp.empty") : t("mp.no_match")}
          </CommandEmpty>
          {specials && specials.length > 0 && (
            <CommandGroup heading={t("mp.group_options")} className="p-0 pb-1">
              {specials.map((option) => {
                const value = `${SPECIAL_PREFIX}${option.value}`;
                const selected = effectiveSelector === option.value;
                return (
                  <CommandItem
                    key={value}
                    value={value}
                    keywords={[option.label, ...(option.keywords ?? [])]}
                    onSelect={() => pick(option.value)}
                    className="gap-3 rounded-lg px-2 py-1.5"
                  >
                    <span className="min-w-0 flex-1 truncate text-ui text-foreground">
                      {option.label}
                    </span>
                    <CheckIcon
                      className={cn("size-3.5 text-muted-foreground", !selected && "invisible")}
                    />
                  </CommandItem>
                );
              })}
            </CommandGroup>
          )}
          {!search && pinnedModels.length > 0 && (
            <CommandGroup heading={t("mp.group_pinned")} className="p-0 pb-1">
              {pinnedModels.map((model) => modelItem(model, `${PINNED_PREFIX}${model.id}`, true))}
            </CommandGroup>
          )}
          {/* 搜索时不列最近使用：同一模型会在两组各命中一次。 */}
          {!search && visibleRecents.length > 0 && (
            <CommandGroup heading={t("mp.group_recent")} className="p-0 pb-1">
              {visibleRecents.map((item) => {
                const pair = allowFusion ? parseFusion(item) : null;
                const entry = parseSelector(item, models);
                const value = recentItemValue(item);
                const isCurrentModel =
                  !pair && !fusion && !isSpecialSelected && entry.id === parsed.id;
                const useCurrentLevel = isCurrentModel && parsed.level !== undefined;
                const levelLabel =
                  readOnly && draftLevels[entry.id]
                    ? draftLevels[entry.id]
                    : preferOff
                      ? isCurrentModel
                        ? parsed.level
                        : undefined
                      : useCurrentLevel
                        ? parsed.level
                        : entry.level;
                const selected = pair
                  ? item === effectiveSelector
                  : preferOff
                    ? isCurrentModel
                    : useCurrentLevel || item === effectiveSelector;
                return (
                  <CommandItem
                    key={value}
                    ref={anchorFor(value)}
                    value={value}
                    onSelect={() => (pair ? pick(item) : pickRecent(item, entry, useCurrentLevel))}
                    className="gap-3 rounded-lg px-2 py-1.5"
                  >
                    <span className="min-w-0 flex-1 truncate text-ui text-foreground">
                      {pair ? "Fusion" : modelName(entry.id)}
                      <span className="text-text-tertiary">
                        {pair
                          ? ` ${shortName(pair.lead, models)} + ${shortName(pair.sidekick, models)}`
                          : levelLabel && levelLabel !== "off" && ` ${levelLabel}`}
                      </span>
                    </span>
                    {!pair && (
                      <span className="shrink-0 text-xs text-text-tertiary">
                        {providerOf(entry.id)}
                      </span>
                    )}
                    <CheckIcon
                      className={cn("size-3.5 text-muted-foreground", !selected && "invisible")}
                    />
                  </CommandItem>
                );
              })}
            </CommandGroup>
          )}
          {allowFusion && (
            <CommandGroup heading={t("mp.group_combo")} className="p-0 pb-1">
              <CommandItem
                ref={anchorFor(FUSION_VALUE)}
                value={FUSION_VALUE}
                keywords={["lead", "sidekick", t("mp.fusion_kw")]}
                onSelect={applyFusion}
                className="gap-3 rounded-lg px-2 py-1.5"
              >
                <span className="min-w-0 flex-1 truncate text-ui text-foreground">
                  Fusion
                  {fusion && (
                    <span className="text-text-tertiary">
                      {" "}
                      {shortName(fusion.lead, models)} + {shortName(fusion.sidekick, models)}
                    </span>
                  )}
                </span>
                <CheckIcon
                  className={cn("size-3.5 text-muted-foreground", !fusion && "invisible")}
                />
              </CommandItem>
            </CommandGroup>
          )}
          {groupByProvider(models).map(([provider, list]) => (
            <CommandGroup key={provider} heading={provider} className="p-0 pb-1">
              {list.map((model) => modelItem(model, model.id))}
            </CommandGroup>
          ))}
        </CommandList>
      </Command>
      {showManage && (
        <button
          type="button"
          onClick={() => {
            onClose();
            openSettings("providers");
          }}
          className="flex h-9 w-full items-center gap-2 border-t border-border-subtle px-3 text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
        >
          <Settings2Icon className="size-3.5" />
          {t("mp.manage")}
        </button>
      )}

      {/* 列表区的点击不算「外部」：关闭交给外层弹层；Esc 先到这一层，直接关掉整个选择器。 */}
      <PopoverContent
        side={narrow ? "top" : "right"}
        align="start"
        sideOffset={8}
        alignOffset={narrow ? 0 : -4}
        collisionPadding={12}
        hideWhenDetached
        onOpenAutoFocus={(event) => event.preventDefault()}
        onCloseAutoFocus={(event) => event.preventDefault()}
        onInteractOutside={(event) => event.preventDefault()}
        style={narrow && narrowDetailMaxHeight ? { maxHeight: narrowDetailMaxHeight } : undefined}
        className="max-h-[min(24rem,var(--radix-popover-content-available-height))] w-[min(20rem,calc(100vw-1.5rem))] max-w-[calc(100vw-1.5rem)] overflow-y-auto p-0 pb-1"
      >
        {activeModel ? (
          <ModelCard
            key={activeModel.id}
            model={activeModel}
            level={activeLevel}
            preferOff={preferOff}
            fast={fast}
            onLevel={(level) => pickLevel(activeModel, level)}
            onFast={sessionId && !readOnly ? toggleFast : undefined}
            pinned={pinnedIds.has(activeModel.id)}
            pinPending={pinPending}
            onPin={readOnly ? undefined : () => void togglePin()}
          />
        ) : (
          <FusionCard
            draft={draft}
            models={models}
            rememberedLevels={rememberedLevels}
            current={effectiveSelector}
            fast={fast}
            onDraft={setDraft}
            onApply={applyFusion}
            onFast={sessionId ? toggleFast : undefined}
          />
        )}
      </PopoverContent>
    </Popover>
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

  const setOpen = (next: boolean) => {
    useUi.getState().set({ modelPicker: next ? sessionId : null });
  };

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          disabled={disabled}
          className="inline-flex h-8 min-w-0 max-w-full items-center gap-1.5 overflow-hidden rounded-lg px-2.5 text-ui text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:pointer-events-none disabled:opacity-50 data-[state=open]:bg-accent data-[state=open]:text-foreground"
          aria-label={t("mp.pick")}
        >
          <span className="min-w-0 max-w-[180px] truncate">{label}</span>
          {!fusion && parsed.level && parsed.level !== "off" && (
            <span className="shrink-0 whitespace-nowrap text-text-tertiary">· {parsed.level}</span>
          )}
        </button>
      </PopoverTrigger>

      <PopoverContent
        align="end"
        side="top"
        sideOffset={8}
        className="flex max-h-(--radix-popover-content-available-height) w-72 max-w-[calc(100vw-2rem)] flex-col overflow-hidden p-0"
      >
        <PickerPanel
          selector={selector}
          sessionId={sessionId}
          onPick={(next) => void apply(sessionId, next)}
          onClose={() => setOpen(false)}
        />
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
        <PickerPanel selector={value} onPick={onChange} onClose={() => setOpen(false)} />
      </PopoverContent>
    </Popover>
  );
}

/**
 * 设置页模型角色与 Fusion 槽位的可搜索弹窗选择器：复用聊天栏 `PickerPanel`，
 * 支持角色专属特殊项与可选默认关闭思考。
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
        <PickerPanel
          selector={value}
          specials={specials}
          allowFusion={false}
          showManage={false}
          preferOff={preferOff}
          onPick={onChange}
          onClose={() => setOpen(false)}
        />
      </PopoverContent>
    </Popover>
  );
}
