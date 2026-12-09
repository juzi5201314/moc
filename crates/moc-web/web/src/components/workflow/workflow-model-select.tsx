// workflow role/ModelRef 的模型选择：复用聊天栏与设置页统一的 RoleModelPicker
//（支持搜索、最近使用、供应商分组、悬停详情卡与按模型精准匹配的思考等级）。

import { RoleModelPicker } from "@/components/chat/model-select-popover";
import { useT } from "@/lib/i18n";
import { modelName, parseSelector } from "@/lib/models";
import { selectModels, useConnection } from "@/store/connection";

export type WorkflowModelSelectProps = {
  /** 当前 selector（`provider/model[:level]`；空串或 `"inherit"` = 继承默认）。 */
  value: string;
  onSelect: (selector: string) => void;
  disabled?: boolean;
  ariaLabel?: string;
  className?: string;
};

export function WorkflowModelSelect({
  value,
  onSelect,
  disabled,
  ariaLabel,
  className,
}: WorkflowModelSelectProps) {
  const t = useT();
  const models = useConnection(selectModels);
  const isInherit = !value || value === "inherit";
  const parsed = isInherit ? null : parseSelector(value, models);
  const displayLabel = isInherit ? t("wfm.inherit") : modelName(parsed?.id ?? "") || value;
  const displayLevel = parsed?.level && parsed.level !== "off" ? parsed.level : undefined;

  return (
    <RoleModelPicker
      value={isInherit ? "inherit" : value}
      displayLabel={displayLabel}
      displayLevel={displayLevel}
      muted={isInherit}
      disabled={disabled}
      ariaLabel={ariaLabel}
      className={className}
      specials={[
        {
          value: "inherit",
          label: t("wfm.inherit_item"),
          keywords: ["inherit", "default"],
        },
      ]}
      onChange={onSelect}
    />
  );
}
