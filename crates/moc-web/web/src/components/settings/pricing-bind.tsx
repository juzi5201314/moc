// 未定价模型到在线价格目录条目的搜索与一键绑定共享组件（Usage 浮层与 Settings → Pricing 复用）。

import { SearchIcon } from "lucide-react";
import { type ReactNode, useEffect, useState } from "react";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { useT } from "@/lib/i18n";
import { leadSelector, modelName, parseSelector } from "@/lib/models";
import type { ModelInfo, ModelPricing, PricingCandidate } from "@/protocol/types";
import { useConnection } from "@/store/connection";

const THINKING_LEVELS = new Set(["off", "low", "medium", "high", "xhigh", "max", "persistent"]);

/** 格式化单价对（USD / 1M），避免极小单价被四舍五入成 `$0.00`。 */
export function formatPricingPair(pricing: ModelPricing): string {
  const fmt = (value: number) => {
    if (value === 0) return "$0";
    if (value < 0.01) return `$${Number(value.toFixed(4))}`;
    if (value < 1) return `$${Number(value.toFixed(3))}`;
    return `$${Number(value.toFixed(2))}`;
  };
  return `${fmt(pricing.input)}/${fmt(pricing.output)}`;
}

/** 规范化待绑定的模型键：展开 Fusion Lead 并仅剥离末尾内置思考等级（保留 `:8b`、`:free` 等后缀）。 */
export function normalizeAliasModelKey(selector: string, models: ModelInfo[]): string {
  const actual = leadSelector(selector.trim());
  const parsed = parseSelector(actual, models);
  if (parsed.model) return parsed.id;
  const idx = actual.lastIndexOf(":");
  if (idx > 0 && THINKING_LEVELS.has(actual.slice(idx + 1))) {
    return actual.slice(0, idx);
  }
  return actual;
}

/** 紧凑展示名（去除 `provider/` 前缀），完整 ID 放 `title`。 */
export function displayShortModel(modelId: string): string {
  return modelName(modelId);
}

export function PricingBindPopover({
  modelId,
  initialSuggestions,
  disabled,
  side = "bottom",
  align = "end",
  onSelect,
  children,
}: {
  modelId: string;
  initialSuggestions?: PricingCandidate[];
  disabled?: boolean;
  side?: "top" | "right" | "bottom" | "left";
  align?: "start" | "center" | "end";
  onSelect: (candidate: PricingCandidate) => void;
  children: ReactNode;
}) {
  const t = useT();
  const suggestPricing = useConnection((state) => state.suggestPricing);
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [items, setItems] = useState<PricingCandidate[]>(initialSuggestions ?? []);
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    if (!open) {
      setQuery("");
      return;
    }
    const trimmed = query.trim();
    if (!trimmed && initialSuggestions && initialSuggestions.length > 0) {
      setItems(initialSuggestions);
    }
    let active = true;
    const delay = trimmed ? 160 : 0;
    const timer = window.setTimeout(() => {
      setLoading(true);
      void suggestPricing(modelId, trimmed || undefined)
        .then((next) => {
          if (active) setItems(next);
        })
        .catch(() => {
          if (active) setItems([]);
        })
        .finally(() => {
          if (active) setLoading(false);
        });
    }, delay);
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, [open, query, modelId, initialSuggestions, suggestPricing]);

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild disabled={disabled}>
        {children}
      </PopoverTrigger>
      <PopoverContent
        side={side}
        align={align}
        sideOffset={6}
        collisionPadding={12}
        className="w-72 rounded-[10px] border-0 bg-popover/95 p-1 backdrop-blur-md shadow-[var(--elevation-popover)]"
      >
        <div className="p-1">
          <label className="flex h-8 items-center gap-2 rounded-lg bg-accent/65 px-2.5 transition-colors hover:bg-accent focus-within:bg-accent">
            <SearchIcon className="size-3.5 shrink-0 text-text-tertiary" />
            <input
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder={t("it.pricing_pick_ph")}
              spellCheck={false}
              className="min-w-0 flex-1 bg-transparent font-mono text-xs text-foreground outline-none placeholder:font-sans placeholder:text-text-tertiary"
            />
          </label>
        </div>

        <div className="max-h-60 overflow-y-auto px-1 pb-1">
          {loading && items.length === 0 ? (
            <p className="px-2 py-4 text-center text-2xs text-text-tertiary">
              {t("it.pricing_loading")}
            </p>
          ) : items.length === 0 ? (
            <p className="px-2 py-4 text-center text-2xs text-text-tertiary">
              {t("it.pricing_no_match")}
            </p>
          ) : (
            <div className="space-y-0.5">
              {items.map((cand) => (
                <button
                  key={`${cand.source}:${cand.target}`}
                  type="button"
                  onClick={() => {
                    onSelect(cand);
                    setOpen(false);
                  }}
                  className="flex w-full items-center justify-between gap-2 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-accent"
                >
                  <div className="min-w-0 flex-1">
                    <div
                      title={cand.matched_id}
                      className="truncate font-mono text-xs text-foreground"
                    >
                      {cand.target}
                    </div>
                    <div className="truncate text-2xs text-text-tertiary">{cand.source}</div>
                  </div>
                  <span className="shrink-0 font-mono text-2xs tabular-nums text-muted-foreground">
                    {formatPricingPair(cand.pricing)}
                  </span>
                </button>
              ))}
            </div>
          )}
        </div>
      </PopoverContent>
    </Popover>
  );
}
