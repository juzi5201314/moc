// 模型详情编辑子视图（General / Runtime / Compat / Params & Headers）与通配模型默认规则视图（[defaults.models]）。
// - 支持原地点击直接重命名现有模型 ID / 通配规则，并实时提示受影响的角色/Fusion 引用；
// - General 按「定位与能力 / 上下文与输出 / 计费」三张轻卡组织，关闭思考时自动折叠 Thinking Levels；
// - Compat 按语义分为 Request & Output、Tools & Schema、Reasoning & Thinking 三组。

import {
  ArrowLeftIcon,
  CopyIcon,
  GitBranchIcon,
  ImageIcon,
  MessageSquareIcon,
  PencilIcon,
  PlusIcon,
  Trash2Icon,
} from "lucide-react";
import { useMemo, useRef, useState } from "react";
import { IconButton } from "@/components/common/icon-button";
import { DrillView, FadePresence, FoldPanel } from "@/components/common/motion";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { useT } from "@/lib/i18n";
import { compactTokens } from "@/lib/models";
import { nextCopyId } from "@/lib/provider-presets";
import { getPath, setPath } from "@/lib/settings-doc";
import type { ConfigField, SettingsDocument } from "@/protocol/types";
import { DecisionTest } from "./decision-test";
import { FieldRow, SettingRow } from "./field";
import { RequestParamsEditor } from "./provider-widgets";
import {
  InlineEditableTitle,
  SegmentedControl,
  SlidingTabs,
  type TabItem,
} from "./settings-controls";
import { useSettings, writeField, writeSettings, writeSettingsWithUndo } from "./settings-store";

type Json = Record<string, unknown>;
type ModelTab = "general" | "runtime" | "compat" | "params";

function isObject(value: unknown): value is Json {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

const COMPAT_REQUEST_KEYS = new Set([
  "max_request_bytes",
  "max_output_tokens_field",
  "supports_stop",
  "supports_prompt_cache_key",
  "developer_role",
  "response_format_dialect",
]);

const COMPAT_TOOL_KEYS = new Set([
  "tool_choice_dialect",
  "tool_schema_dialect",
  "parallel_tool_calls",
  "requires_assistant_content_for_tool_calls",
]);

function compatGroupKey(field: ConfigField, prefixLen: number): "request" | "tools" | "reasoning" {
  const sub = field.path.slice(prefixLen);
  const leaf = sub[0] === "compat" ? sub[1] : sub[0];
  if (leaf && COMPAT_REQUEST_KEYS.has(leaf)) return "request";
  if (leaf && COMPAT_TOOL_KEYS.has(leaf)) return "tools";
  return "reasoning";
}

/** 独立全宽的模型编辑器：用于供应商下的具体模型，也复用于 `[defaults.models."pattern"]`。 */
export function ModelEditor({
  doc,
  basePath,
  title,
  subtitle,
  inherited,
  siblingIds,
  renameLabel,
  renameDisabledReason,
  affectedRefs,
  onBack,
  onCloned,
  onRename,
  onDeleted,
}: {
  doc: SettingsDocument;
  /** `["providers", providerId, "models", modelId]` 或 `["defaults", "models", pattern]` */
  basePath: string[];
  title: string;
  subtitle?: string;
  inherited: boolean;
  siblingIds: string[];
  renameLabel?: string;
  renameDisabledReason?: string;
  affectedRefs?: string[];
  onBack: () => void;
  onCloned?: (newId: string) => void;
  onRename?: (nextId: string) => Promise<boolean>;
  onDeleted: () => void;
}) {
  const t = useT();
  const [tab, setTab] = useState<ModelTab>("general");
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [cloning, setCloning] = useState(false);
  const [cloneName, setCloneName] = useState("");

  const model = getPath(doc.effective, basePath);
  const info = isObject(model) ? model : {};
  const explicitObj = getPath(doc.document, basePath);
  const explicit = explicitObj !== undefined;
  const enabled = info.enabled !== false;

  // 现代模型默认开启思考；仅当显式或有效值为 false 时才收起 Thinking Levels。
  const reasoningEnabled = info.reasoning !== false;
  const isProviderModel = basePath[0] === "providers";
  const dedicated =
    isProviderModel && getPath(doc.effective, ["providers", basePath[1], "api"]) === "decisions";
  const decision = dedicated || info.decision === true;
  const imageGen = !decision && info.image_gen === true;
  const prefixLen = basePath.length;

  const allFields = useMemo(
    () =>
      doc.fields.filter(
        (field) =>
          field.path.length > prefixLen && basePath.every((seg, idx) => field.path[idx] === seg),
      ),
    [doc.fields, basePath, prefixLen],
  );

  const {
    generalByKey,
    extraGeneral,
    runtimeFields,
    compatGroups,
    compatCount,
    paramFields,
    rawParamFields,
  } = useMemo(() => {
    const byKey = new Map<string, ConfigField>();
    const knownGeneral = new Set([
      "image_gen",
      "context_window",
      "max_output_tokens",
      "reasoning",
      "thinking_levels",
      "input",
      "fast_mode",
      "websocket",
      "pricing",
      "detect_degradation",
    ]);
    const extra: ConfigField[] = [];
    const runtime: ConfigField[] = [];
    const requestCompat: ConfigField[] = [];
    const toolCompat: ConfigField[] = [];
    const reasoningCompat: ConfigField[] = [];
    const params: ConfigField[] = [];
    const rawParams: ConfigField[] = [];

    for (const field of allFields) {
      const sub = field.path.slice(prefixLen);
      if (sub.length === 1 && sub[0] === "enabled") continue;
      if (sub[0] === "decision" || (dedicated && sub[0] === "image_gen")) continue;
      if (sub[0] === "compat" && sub[1] === "decision_dialect") {
        if (decision) byKey.set("decision_dialect", field);
        continue;
      }
      // 切换模型类型时，保存回执前的字段目录仍属于旧类型。
      if (
        decision &&
        ![
          "image_gen",
          "input",
          "max_request_bytes",
          "max_concurrency",
          "timeout_secs",
          "retry",
        ].includes(sub[0]) &&
        !(sub[0] === "compat" && sub.length === 2 && ["headers", "extra_body"].includes(sub[1]))
      )
        continue;
      if (["max_concurrency", "timeout_secs", "cache", "retry"].includes(sub[0])) {
        runtime.push(field);
      } else if (sub[0] === "compat") {
        if (sub.length === 2 && (sub[1] === "headers" || sub[1] === "extra_body")) {
          rawParams.push(field);
        } else if (sub.length > 2 && (sub[1] === "extra_body" || sub[1] === "headers")) {
          params.push(field);
        } else {
          const bucket = compatGroupKey(field, prefixLen);
          if (bucket === "request") requestCompat.push(field);
          else if (bucket === "tools") toolCompat.push(field);
          else reasoningCompat.push(field);
        }
      } else if (field.advanced) {
        const bucket = compatGroupKey(field, prefixLen);
        if (bucket === "request") requestCompat.push(field);
        else if (bucket === "tools") toolCompat.push(field);
        else reasoningCompat.push(field);
      } else if (sub.length === 1 && knownGeneral.has(sub[0])) {
        byKey.set(sub[0], field);
      } else {
        extra.push(field);
      }
    }

    const groups = [
      { id: "request", title: t("sp.compat_request"), fields: requestCompat },
      { id: "tools", title: t("sp.compat_tools"), fields: toolCompat },
      { id: "reasoning", title: t("sp.compat_reasoning"), fields: reasoningCompat },
    ].filter((g) => g.fields.length > 0);

    return {
      generalByKey: byKey,
      extraGeneral: extra,
      runtimeFields: runtime,
      compatGroups: groups,
      compatCount: requestCompat.length + toolCompat.length + reasoningCompat.length,
      paramFields: params,
      rawParamFields: rawParams,
    };
  }, [allFields, prefixLen, decision, dedicated, t]);

  const configuredParamCount = useMemo(
    () =>
      paramFields.filter(
        (field) =>
          getPath(doc.document, field.path) !== undefined ||
          getPath(doc.inherited, field.path) !== undefined,
      ).length,
    [paramFields, doc],
  );

  const handleDelete = async () => {
    const previous = explicitObj;
    const ok = await writeSettingsWithUndo(
      (current) => setPath(current, basePath, undefined),
      (current) => setPath(current, basePath, previous),
      t("sp.model_deleted", { id: title }),
      t("sp.model_restored", { id: title }),
    );
    if (ok) onDeleted();
  };

  const handleClone = async () => {
    const trimmed = cloneName.trim();
    if (!trimmed || siblingIds.includes(trimmed)) return;
    const source = isObject(explicitObj)
      ? structuredClone(explicitObj)
      : isObject(model)
        ? structuredClone(model)
        : {};
    const targetPath = [...basePath.slice(0, -1), trimmed];
    const ok = await writeSettings(
      (current) => setPath(current, targetPath, source),
      t("sp.model_cloned", { id: trimmed }),
    );
    if (ok) {
      setCloning(false);
      setCloneName("");
      onCloned?.(trimmed);
    }
  };

  const tabs: TabItem<ModelTab>[] = [
    { id: "general", label: t("sp.tab_general") },
    ...(runtimeFields.length ? [{ id: "runtime" as const, label: t("sp.tab_runtime") }] : []),
    ...(!imageGen && compatCount > 0
      ? [{ id: "compat" as const, label: t("sp.tab_compat"), count: compatCount }]
      : []),
    ...(paramFields.length > 0 || rawParamFields.length > 0
      ? [
          {
            id: "params" as const,
            label: t("sp.tab_params"),
            count: configuredParamCount > 0 ? configuredParamCount : undefined,
          },
        ]
      : []),
  ];

  const activeTab: ModelTab = tabs.some((item) => item.id === tab) ? tab : "general";

  const imageGenField = generalByKey.get("image_gen");
  const contextField = generalByKey.get("context_window");
  const maxOutField = generalByKey.get("max_output_tokens");
  const reasoningField = generalByKey.get("reasoning");
  const thinkingLevelsField = generalByKey.get("thinking_levels");
  const inputField = generalByKey.get("input");
  const fastModeField = generalByKey.get("fast_mode");
  const websocketField = generalByKey.get("websocket");
  const pricingField = generalByKey.get("pricing");
  const degradationField = generalByKey.get("detect_degradation");

  const dialectField = generalByKey.get("decision_dialect");
  const modeOverridden =
    isObject(explicitObj) &&
    (explicitObj.image_gen !== undefined || explicitObj.decision !== undefined);
  const changeMode = (mode?: string) => {
    // 同一份文档内成对修改，覆盖继承的互斥标志；重置时一并移除。
    void writeSettings((current) => {
      let next = current;
      for (const [key, kind] of [
        ["image_gen", "image"],
        ["decision", "decision"],
      ] as const) {
        const value = mode === undefined ? undefined : mode === kind;
        if (value === undefined || value !== (info[key] === true))
          next = setPath(next, [...basePath, key], value);
      }
      return next;
    });
  };

  const validateId = (next: string): string | null => {
    if (!next) return t("sp.id_empty");
    if (next !== title && siblingIds.includes(next)) return t("sp.exists");
    return null;
  };

  return (
    <DrillView viewKey={`model:${basePath.join("/")}`} direction={1} className="space-y-5">
      {/* 顶栏：返回 + 原地点击编辑 ID + 启用/克隆/删除 */}
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="flex min-w-0 flex-1 items-start gap-2 max-md:basis-60">
          <Button
            type="button"
            size="xs"
            variant="ghost"
            onClick={onBack}
            className="-ml-1.5 mt-0.5"
          >
            <ArrowLeftIcon className="size-3.5" />
            {t("common.back")}
          </Button>
          <span className="mt-1 text-border-strong">/</span>
          <InlineEditableTitle
            value={title}
            subtitle={subtitle}
            canEdit={Boolean(onRename)}
            disabledReason={renameDisabledReason}
            ariaLabel={renameLabel ?? t("sp.rename_model")}
            validate={validateId}
            affectedRefs={affectedRefs}
            onCommit={async (next) => (onRename ? onRename(next) : false)}
            badges={
              <>
                {inherited && <Badge variant="secondary">Global</Badge>}
                {!enabled && <Badge variant="secondary">{t("sp.disabled")}</Badge>}
                {imageGen && <Badge variant="brand">Image</Badge>}
                {decision && <Badge variant="brand">Decision</Badge>}
              </>
            }
          />
        </div>

        <div className="flex max-w-full shrink-0 flex-wrap items-center gap-2">
          {isProviderModel && (
            <div className="flex items-center gap-1.5 text-xs text-muted-foreground">
              <span>{t("sp.enabled")}</span>
              <Switch
                checked={enabled}
                onCheckedChange={(checked) =>
                  void writeField([...basePath, "enabled"], checked ? undefined : false)
                }
                aria-label={t("sp.enabled")}
              />
            </div>
          )}
          <IconButton
            label={t("sp.clone_model")}
            size="sm"
            active={cloning}
            onClick={() => {
              setConfirmDelete(false);
              setCloneName(nextCopyId(title, siblingIds));
              setCloning((prev) => !prev);
            }}
          >
            <CopyIcon />
          </IconButton>
          {explicit &&
            (confirmDelete ? (
              <FadePresence show className="flex items-center gap-1">
                <Button size="xs" variant="ghost" onClick={() => setConfirmDelete(false)}>
                  {t("common.cancel")}
                </Button>
                <Button size="xs" variant="destructive" onClick={() => void handleDelete()}>
                  {t("sp.confirm_delete")}
                </Button>
              </FadePresence>
            ) : (
              <IconButton
                label={t("sp.remove_model")}
                size="sm"
                onClick={() => {
                  setCloning(false);
                  setConfirmDelete(true);
                }}
              >
                <Trash2Icon />
              </IconButton>
            ))}
        </div>
      </div>

      {/* 克隆输入框（平滑折叠展开） */}
      <FoldPanel open={cloning}>
        <div className="flex flex-wrap items-center gap-2 rounded-xl bg-card p-3 ring-1 ring-inset ring-border-subtle">
          <span className="text-xs text-muted-foreground">{t("sp.clone_as")}</span>
          <Input
            value={cloneName}
            onChange={(event) => setCloneName(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") void handleClone();
              if (event.key === "Escape") setCloning(false);
            }}
            spellCheck={false}
            className="h-7 min-w-44 flex-1 rounded-lg font-mono text-xs shadow-none"
            autoFocus
          />
          <Button size="xs" variant="ghost" onClick={() => setCloning(false)}>
            {t("common.cancel")}
          </Button>
          <Button
            size="xs"
            disabled={!cloneName.trim() || siblingIds.includes(cloneName.trim())}
            onClick={() => void handleClone()}
          >
            {t("sp.clone")}
          </Button>
        </div>
      </FoldPanel>

      <SlidingTabs value={activeTab} tabs={tabs} onChange={setTab} />

      <div key={activeTab} className="moc-fade-in">
        {activeTab === "general" && (
          <div className="space-y-5">
            {/* 1. 定位与能力 */}
            {(imageGenField ||
              inputField ||
              reasoningField ||
              thinkingLevelsField ||
              fastModeField ||
              websocketField) && (
              <section className="space-y-1.5">
                <h4 className="px-0.5 text-xs font-medium text-text-tertiary">
                  {t("sp.group_capabilities")}
                </h4>
                <div className="divide-y divide-border-subtle rounded-xl bg-card px-4 ring-1 ring-inset ring-border-subtle">
                  {imageGenField && (
                    <SettingRow
                      label={t("sp.model_mode")}
                      description={t("sp.model_mode_desc")}
                      overridden={modeOverridden}
                      onReset={() => changeMode()}
                      compactControl
                    >
                      <SegmentedControl
                        value={decision ? "decision" : imageGen ? "image" : "chat"}
                        ariaLabel={t("sp.model_mode")}
                        onChange={changeMode}
                        options={[
                          {
                            value: "chat",
                            label: t("sp.mode_chat"),
                            icon: <MessageSquareIcon className="size-3.5" />,
                          },
                          {
                            value: "image",
                            label: t("sp.mode_image"),
                            icon: <ImageIcon className="size-3.5" />,
                          },
                          {
                            value: "decision",
                            label: "Decision",
                            icon: <GitBranchIcon className="size-3.5" />,
                          },
                        ]}
                      />
                    </SettingRow>
                  )}

                  {dialectField && <FieldRow field={dialectField} doc={doc} />}
                  {!imageGen && inputField && <FieldRow field={inputField} doc={doc} />}
                  {!imageGen && reasoningField && <FieldRow field={reasoningField} doc={doc} />}
                  {!imageGen && thinkingLevelsField && (
                    <FoldPanel open={reasoningEnabled}>
                      <FieldRow field={thinkingLevelsField} doc={doc} />
                    </FoldPanel>
                  )}
                  {!imageGen && fastModeField && <FieldRow field={fastModeField} doc={doc} />}
                  {!imageGen && websocketField && <FieldRow field={websocketField} doc={doc} />}
                </div>
              </section>
            )}
            {isProviderModel && decision && (
              <DecisionTest
                revision={doc.revision}
                providerId={basePath[1]}
                modelId={basePath[3]}
                image={Array.isArray(info.input) && info.input.includes("image")}
                disabled={
                  !enabled ||
                  getPath(doc.effective, ["providers", basePath[1], "enabled"]) === false
                }
              />
            )}

            {/* 2. 上下文与输出上限 */}
            {!imageGen && (contextField || maxOutField) && (
              <section className="space-y-1.5">
                <h4 className="px-0.5 text-xs font-medium text-text-tertiary">
                  {t("sp.group_limits")}
                </h4>
                <div className="divide-y divide-border-subtle rounded-xl bg-card px-4 ring-1 ring-inset ring-border-subtle">
                  {contextField && <FieldRow field={contextField} doc={doc} />}
                  {maxOutField && <FieldRow field={maxOutField} doc={doc} />}
                </div>
              </section>
            )}

            {/* 3. 计费单价 */}
            {!imageGen && pricingField && (
              <section className="space-y-1.5">
                <h4 className="px-0.5 text-xs font-medium text-text-tertiary">
                  {t("sp.group_pricing")}
                </h4>
                <div className="divide-y divide-border-subtle rounded-xl bg-card px-4 ring-1 ring-inset ring-border-subtle">
                  <FieldRow field={pricingField} doc={doc} />
                </div>
              </section>
            )}

            {/* 4. 高度实验性检测 */}
            {!imageGen && degradationField && (
              <section className="space-y-1.5">
                <h4 className="px-0.5 text-xs font-medium text-text-tertiary">
                  {t("sp.group_experimental")}
                </h4>
                <div className="divide-y divide-border-subtle rounded-xl bg-card px-4 ring-1 ring-inset ring-border-subtle">
                  <FieldRow field={degradationField} doc={doc} />
                </div>
              </section>
            )}

            {/* 其他未归类的 General 字段 */}
            {!imageGen && extraGeneral.length > 0 && (
              <div className="divide-y divide-border-subtle rounded-xl bg-card px-4 ring-1 ring-inset ring-border-subtle">
                {extraGeneral.map((field) => (
                  <FieldRow key={field.path.join("\0")} field={field} doc={doc} />
                ))}
              </div>
            )}
          </div>
        )}

        {activeTab === "runtime" && (
          <section className="space-y-1.5">
            {isProviderModel && (
              <h4 className="px-0.5 text-xs font-medium text-text-tertiary">
                {t("sp.provider_cap", {
                  n: Number(getPath(doc.effective, ["providers", basePath[1], "max_concurrency"])),
                })}
              </h4>
            )}
            <div className="divide-y divide-border-subtle rounded-xl bg-card px-4 ring-1 ring-inset ring-border-subtle">
              {runtimeFields.map((field) => (
                <FieldRow key={field.path.join("\0")} field={field} doc={doc} />
              ))}
            </div>
          </section>
        )}

        {activeTab === "compat" && (
          <div className="space-y-5">
            {compatGroups.map((group) => (
              <section key={group.id} className="space-y-1.5">
                <h4 className="px-0.5 text-xs font-medium text-text-tertiary">{group.title}</h4>
                <div className="divide-y divide-border-subtle rounded-xl bg-card px-4 ring-1 ring-inset ring-border-subtle">
                  {group.fields.map((field) => (
                    <FieldRow key={field.path.join("\0")} field={field} doc={doc} />
                  ))}
                </div>
              </section>
            ))}
          </div>
        )}

        {activeTab === "params" && (
          <RequestParamsEditor
            fields={paramFields}
            rawFields={rawParamFields}
            doc={doc}
            renderField={(field, paramDefault) => (
              <FieldRow field={field} doc={doc} paramDefault={paramDefault} />
            )}
          />
        )}
      </div>
    </DrillView>
  );
}

// ---------- `[defaults.models."<pattern>"]` 通配模型默认规则管理 ----------

export function ModelDefaultsView({ doc, onBack }: { doc: SettingsDocument; onBack?: () => void }) {
  const t = useT();
  const scope = useSettings((state) => state.scope);
  const [editing, setEditing] = useState<string | null>(null);
  const [pattern, setPattern] = useState("");
  const [renaming, setRenaming] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState("");
  const [renameBusy, setRenameBusy] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);
  const pendingRenameRef = useRef<{ from: string; to: string } | null>(null);

  const patterns = useMemo(() => {
    const map = getPath(doc.effective, ["defaults", "models"]);
    return isObject(map) ? Object.keys(map).toSorted() : [];
  }, [doc.effective]);

  const canRenamePattern = (pat: string) =>
    getPath(doc.document, ["defaults", "models", pat]) !== undefined &&
    !(scope === "project" && getPath(doc.inherited, ["defaults", "models", pat]) !== undefined);

  const renameRule = async (oldPat: string, nextPat: string): Promise<boolean> => {
    const trimmed = nextPat.trim();
    if (!trimmed) return false;
    if (trimmed === oldPat) return true;
    if (patterns.includes(trimmed)) return false;
    pendingRenameRef.current = { from: oldPat, to: trimmed };
    const ok = await writeSettings(
      (current) => {
        const prev = getPath(current, ["defaults", "models", oldPat]);
        if (prev === undefined) return current;
        const withoutOld = setPath(current, ["defaults", "models", oldPat], undefined);
        return setPath(withoutOld, ["defaults", "models", trimmed], structuredClone(prev));
      },
      t("sp.defaults_renamed", { from: oldPat, to: trimmed }),
    );
    pendingRenameRef.current = null;
    if (ok) {
      setEditing((current) => (current === oldPat ? trimmed : current));
    }
    return ok;
  };

  const resolvedEditing =
    editing && patterns.includes(editing)
      ? editing
      : editing &&
          pendingRenameRef.current?.from === editing &&
          patterns.includes(pendingRenameRef.current.to)
        ? pendingRenameRef.current.to
        : null;

  if (resolvedEditing) {
    const inherited = getPath(doc.document, ["defaults", "models", resolvedEditing]) === undefined;
    const canRename = canRenamePattern(resolvedEditing);
    return (
      <ModelEditor
        doc={doc}
        basePath={["defaults", "models", resolvedEditing]}
        title={resolvedEditing}
        subtitle={t("sp.defaults_rule_sub")}
        inherited={inherited}
        siblingIds={patterns}
        renameLabel={t("sp.defaults_rename")}
        onBack={() => setEditing(null)}
        onCloned={(newId) => setEditing(newId)}
        onRename={canRename ? (next) => renameRule(resolvedEditing, next) : undefined}
        onDeleted={() => setEditing(null)}
      />
    );
  }

  const addRule = async () => {
    const trimmed = pattern.trim();
    if (!trimmed || patterns.includes(trimmed)) return;
    // 默认模板已开启 reasoning = true，新建通配规则不再写入 reasoning: false。
    const ok = await writeSettings(
      (current) =>
        setPath(current, ["defaults", "models", trimmed], {
          context_window: 200_000,
          max_output_tokens: 32_000,
        }),
      t("sp.defaults_added", { pattern: trimmed }),
    );
    if (ok) {
      setPattern("");
      setEditing(trimmed);
    }
  };

  const commitRowRename = async (pat: string) => {
    const trimmed = renameDraft.trim();
    if (renameBusy || !trimmed || (trimmed !== pat && patterns.includes(trimmed))) return;
    if (trimmed === pat) {
      setRenaming(null);
      return;
    }
    setRenameBusy(true);
    const ok = await renameRule(pat, trimmed);
    setRenameBusy(false);
    if (ok) {
      setRenaming(null);
      setRenameDraft("");
    }
  };

  const removeRule = async (pat: string) => {
    const previous = getPath(doc.document, ["defaults", "models", pat]);
    await writeSettingsWithUndo(
      (current) => setPath(current, ["defaults", "models", pat], undefined),
      (current) => setPath(current, ["defaults", "models", pat], previous),
      t("sp.defaults_deleted", { pattern: pat }),
      t("sp.defaults_restored", { pattern: pat }),
    );
    setConfirmDelete(null);
  };

  return (
    <DrillView viewKey="defaults:list" direction={1} className="space-y-5">
      <div className="flex items-start justify-between gap-3">
        <div>
          <div className="flex items-center gap-2">
            {onBack && (
              <Button type="button" size="xs" variant="ghost" onClick={onBack} className="-ml-1.5">
                <ArrowLeftIcon className="size-3.5" />
                {t("common.back")}
              </Button>
            )}
            <h3 className="text-title font-semibold">{t("sp.defaults_title")}</h3>
          </div>
          <p className="mt-1 text-xs leading-5 text-muted-foreground">{t("sp.defaults_desc")}</p>
        </div>
      </div>

      <div className="divide-y divide-border-subtle overflow-hidden rounded-xl bg-card ring-1 ring-inset ring-border-subtle">
        {patterns.length === 0 && (
          <p className="px-4 py-6 text-center text-ui text-text-tertiary">
            {t("sp.defaults_empty")}
          </p>
        )}
        {patterns.map((pat) => {
          const val = getPath(doc.effective, ["defaults", "models", pat]);
          const info = isObject(val) ? val : {};
          const explicit = getPath(doc.document, ["defaults", "models", pat]) !== undefined;
          const canRename = canRenamePattern(pat);
          if (renaming === pat && canRename) {
            const trimmed = renameDraft.trim();
            const duplicate = trimmed !== pat && patterns.includes(trimmed);
            return (
              <div key={pat} className="flex items-center gap-2 px-3 py-2">
                <Input
                  value={renameDraft}
                  onChange={(event) => setRenameDraft(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.nativeEvent.isComposing) return;
                    if (event.key === "Enter") void commitRowRename(pat);
                    if (event.key === "Escape") setRenaming(null);
                  }}
                  aria-label={t("sp.defaults_rename")}
                  spellCheck={false}
                  className="h-7 min-w-0 flex-1 rounded-lg font-mono text-xs shadow-none"
                  autoFocus
                />
                <Button size="xs" variant="ghost" onClick={() => setRenaming(null)}>
                  {t("common.cancel")}
                </Button>
                <Button
                  size="xs"
                  disabled={renameBusy || !trimmed || duplicate}
                  onClick={() => void commitRowRename(pat)}
                >
                  {duplicate ? t("sp.exists") : t("common.save")}
                </Button>
              </div>
            );
          }
          const ctx = typeof info.context_window === "number" ? info.context_window : undefined;
          const out =
            typeof info.max_output_tokens === "number" ? info.max_output_tokens : undefined;
          const noThinking = info.reasoning === false;
          const vision = Array.isArray(info.input) && info.input.includes("image");
          return (
            <div
              key={pat}
              className="group/rule flex items-center gap-2 px-3 py-2.5 transition-colors hover:bg-surface-hover"
            >
              <button
                type="button"
                onClick={() => setEditing(pat)}
                className="flex min-w-0 flex-1 items-center gap-2 text-left"
              >
                <span className="truncate font-mono text-xs font-medium text-foreground">
                  {pat}
                </span>
                {!explicit && <Badge variant="secondary">Global</Badge>}
                <span className="ml-auto flex shrink-0 items-center gap-2 text-xs text-text-tertiary">
                  {noThinking && <Badge variant="secondary">{t("sp.no_thinking")}</Badge>}
                  {vision && <ImageIcon className="size-3.5" />}
                  {ctx && (
                    <span className="font-mono tabular-nums">
                      {compactTokens(ctx)}
                      {out ? ` / ${compactTokens(out)}` : ""}
                    </span>
                  )}
                </span>
              </button>
              {explicit && confirmDelete === pat ? (
                <div className="flex shrink-0 items-center gap-1">
                  <Button size="xs" variant="ghost" onClick={() => setConfirmDelete(null)}>
                    {t("common.cancel")}
                  </Button>
                  <Button size="xs" variant="destructive" onClick={() => void removeRule(pat)}>
                    {t("sp.confirm_delete")}
                  </Button>
                </div>
              ) : (
                (canRename || explicit) && (
                  <div className="flex shrink-0 items-center gap-1 opacity-100 transition-opacity md:opacity-0 md:group-hover/rule:opacity-100 md:focus-within:opacity-100">
                    {canRename && (
                      <IconButton
                        label={t("sp.defaults_rename")}
                        size="xs"
                        onClick={() => {
                          setConfirmDelete(null);
                          setRenaming(pat);
                          setRenameDraft(pat);
                        }}
                      >
                        <PencilIcon />
                      </IconButton>
                    )}
                    {explicit && (
                      <IconButton
                        label={t("sp.remove_model")}
                        size="xs"
                        onClick={() => {
                          setRenaming(null);
                          setConfirmDelete(pat);
                        }}
                      >
                        <Trash2Icon />
                      </IconButton>
                    )}
                  </div>
                )
              )}
            </div>
          );
        })}
        <div className="flex items-center gap-2 px-3 py-2">
          <PlusIcon className="size-3.5 shrink-0 text-text-tertiary" />
          <input
            value={pattern}
            onChange={(event) => setPattern(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") void addRule();
            }}
            placeholder={t("sp.defaults_ph")}
            spellCheck={false}
            className="h-7 min-w-0 flex-1 bg-transparent font-mono text-xs outline-none placeholder:font-sans placeholder:text-text-tertiary"
          />
          {pattern.trim() && (
            <Button
              size="xs"
              variant="ghost"
              disabled={patterns.includes(pattern.trim())}
              onClick={() => void addRule()}
            >
              {patterns.includes(pattern.trim()) ? t("sp.exists") : t("common.add")}
            </Button>
          )}
        </div>
      </div>
    </DrillView>
  );
}
