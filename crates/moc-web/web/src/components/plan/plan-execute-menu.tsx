// 计划审阅执行组合主按钮：主钮一键 Approve & run，分裂下拉收纳 Compact & run 与新会话执行配置。
// 遵循 DESIGN.md：主操作纯黑反色、进阶选项收敛至 --elevation-popover 浮层，不常驻堆叠。

import { ChevronDownIcon, Loader2Icon, Minimize2Icon, PlayIcon, PlusIcon } from "lucide-react";
import { useState } from "react";
import { ExecutionModelPicker } from "@/components/chat/model-select-popover";
import { Button } from "@/components/ui/button";
import { ButtonGroup } from "@/components/ui/button-group";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { type MsgKey, useT } from "@/lib/i18n";
import type { PlanAction, SessionEngine } from "@/protocol/types";
import { selectFeatures, useConnection } from "@/store/connection";

const ALL_ENGINES: {
  id: SessionEngine;
  label: MsgKey;
  feature?: "ptc" | "clm";
}[] = [
  { id: "standard", label: "engine.standard" },
  { id: "ptc", label: "engine.ptc", feature: "ptc" },
  { id: "clm_experimental", label: "engine.clm", feature: "clm" },
];

type Props = {
  sourceEngine: SessionEngine;
  sourceModel: string;
  busy: boolean;
  disabled: boolean;
  disabledTitle?: string;
  onExecute: (action: PlanAction, engine?: SessionEngine, model?: string) => void;
};

export function PlanExecuteMenu({
  sourceEngine,
  sourceModel,
  busy,
  disabled,
  disabledTitle,
  onExecute,
}: Props) {
  const t = useT();
  const features = useConnection(selectFeatures);
  const [open, setOpen] = useState(false);
  // undefined 表示随源会话当前值同步，仅当用户显式覆盖后才固定。
  const [engineOverride, setEngineOverride] = useState<SessionEngine | undefined>(undefined);
  const [modelOverride, setModelOverride] = useState<string | undefined>(undefined);

  const availableEngines = ALL_ENGINES.filter(
    (item) => !item.feature || features?.[item.feature] !== false || item.id === sourceEngine,
  );
  const effectiveEngine =
    engineOverride && availableEngines.some((item) => item.id === engineOverride)
      ? engineOverride
      : sourceEngine;
  const effectiveModel = modelOverride ?? sourceModel;

  const trigger = (action: PlanAction, engine?: SessionEngine, model?: string) => {
    setOpen(false);
    onExecute(action, engine, model);
  };

  return (
    <ButtonGroup>
      <Button
        size="sm"
        className="text-ui"
        onClick={() => trigger("execute")}
        disabled={disabled}
        title={disabledTitle}
      >
        {busy && <Loader2Icon className="animate-spin" />}
        {t("pr.approve_run")}
      </Button>
      <span aria-hidden className="w-px self-stretch bg-primary-foreground/20" />
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <Button
            size="sm"
            className="px-2"
            disabled={disabled}
            aria-label={t("pr.more_run")}
            title={disabledTitle ?? t("pr.more_run")}
          >
            <ChevronDownIcon className="size-3.5" />
          </Button>
        </PopoverTrigger>
        <PopoverContent align="end" side="top" sideOffset={8} className="w-72 p-1.5">
          <div className="space-y-0.5">
            <button
              type="button"
              disabled={disabled}
              onClick={() => trigger("execute")}
              className="flex w-full items-start gap-2.5 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-surface-hover disabled:pointer-events-none disabled:opacity-50"
            >
              <PlayIcon className="mt-0.5 size-3.5 shrink-0 text-muted-foreground" />
              <span className="min-w-0 flex-1">
                <span className="block text-ui font-medium text-foreground">
                  {t("pr.approve_run")}
                </span>
                <span className="block text-xs text-text-tertiary">{t("pr.run_here_desc")}</span>
              </span>
            </button>

            <button
              type="button"
              disabled={disabled}
              onClick={() => trigger("execute_compacted")}
              className="flex w-full items-start gap-2.5 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-surface-hover disabled:pointer-events-none disabled:opacity-50"
            >
              <Minimize2Icon className="mt-0.5 size-3.5 shrink-0 text-muted-foreground" />
              <span className="min-w-0 flex-1">
                <span className="block text-ui font-medium text-foreground">
                  {t("pr.compact_run")}
                </span>
                <span className="block text-xs text-text-tertiary">{t("pr.compact_run_desc")}</span>
              </span>
            </button>
          </div>

          <div className="my-1.5 h-px bg-border-subtle" />

          <div className="space-y-2.5 px-2 py-1.5">
            <div>
              <div className="text-ui font-medium text-foreground">{t("pr.run_new_title")}</div>
              <p className="text-xs text-text-tertiary">{t("pr.run_new_desc")}</p>
            </div>

            <div className="space-y-2">
              <div className="flex items-center justify-between gap-2">
                <span className="text-xs text-muted-foreground">{t("pr.model_label")}</span>
                <ExecutionModelPicker
                  value={effectiveModel}
                  onChange={setModelOverride}
                  disabled={disabled}
                  className="h-7 min-w-0 max-w-44 flex-1"
                />
              </div>

              {availableEngines.length > 1 && (
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs text-muted-foreground">{t("pr.engine_label")}</span>
                  <Select
                    value={effectiveEngine}
                    onValueChange={(value) => setEngineOverride(value as SessionEngine)}
                    disabled={disabled}
                  >
                    <SelectTrigger
                      size="sm"
                      title={t("pr.engine_title")}
                      className="h-7 min-w-0 max-w-44 flex-1 gap-1.5 px-2.5 text-ui"
                    >
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent align="end">
                      {availableEngines.map((engine) => (
                        <SelectItem key={engine.id} value={engine.id}>
                          {t(engine.label)}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </div>
              )}
            </div>

            <Button
              size="sm"
              variant="secondary"
              className="w-full text-ui"
              disabled={disabled}
              onClick={() => trigger("execute_new_session", effectiveEngine, modelOverride)}
            >
              <PlusIcon />
              {t("pr.run_new_title")}
            </Button>
          </div>
        </PopoverContent>
      </Popover>
    </ButtonGroup>
  );
}
