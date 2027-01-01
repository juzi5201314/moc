// Sandbox 与持久化权限设置分区：
// - Allowed Folders：当前工作目录默认允许 + 用户自定义允许目录（支持普通目录与 re: 正则 + 即时可视化）；
// - Allowed Commands：用户自定义免确认命令（支持单段 AST 前缀与 re: 正则 + 即时可视化）；
// - Isolation & Policy：隔离模式、网络、越界策略、允许沙盒外重试、Linux HOME 写时复制层；
// - Fine-grained Sandbox Paths：折叠区内的 deny/extra 读写路径（保持 deny_* 最高优先级）。

import { ChevronDownIcon, FolderIcon, PlusIcon, TerminalIcon, XIcon } from "lucide-react";
import { useMemo, useState } from "react";
import { toast } from "sonner";
import { FoldPanel } from "@/components/common/motion";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useI18n, useT } from "@/lib/i18n";
import {
  analyzeRegex,
  type RuleDomain,
  type RuleMode,
  type VisualLocale,
  validatePlainRule,
} from "@/lib/regex-visual";
import { setPath } from "@/lib/settings-doc";
import { cn } from "@/lib/utils";
import type { ConfigField, SettingsDocument } from "@/protocol/types";
import { FieldRow, fieldValues, isFieldOverridden } from "./field";
import { RegexVisualizer } from "./regex-visualizer";
import { Card } from "./sections";
import { AdvancedDisclosure, FieldResetButton, SegmentedControl } from "./settings-controls";
import { useSettings, writeField, writeSettingsWithUndo } from "./settings-store";

const REGEX_PREFIX = "re:";

const POLICY_KEYS = new Set([
  "default_mode",
  "network",
  "on_denied",
  "allow_unsandboxed",
  "overlay_home",
  "share_host_tmp",
  "share_tool_paths",
]);

const ADVANCED_PATH_KEYS = new Set([
  "deny_read_paths",
  "deny_write_paths",
  "extra_read_paths",
  "extra_write_paths",
]);

function splitRule(raw: string): { mode: RuleMode; body: string } {
  const trimmed = raw.trim();
  if (trimmed.startsWith(REGEX_PREFIX)) {
    return { mode: "regex", body: trimmed.slice(REGEX_PREFIX.length).trim() };
  }
  return { mode: "plain", body: trimmed };
}

function toStringList(value: unknown): string[] {
  return Array.isArray(value)
    ? value.filter((item): item is string => typeof item === "string")
    : [];
}

function RuleManagerCard({
  domain,
  fieldPath,
  doc,
  workspacePath,
}: {
  domain: RuleDomain;
  fieldPath: string[];
  doc: SettingsDocument;
  workspacePath?: string;
}) {
  const t = useT();
  const locale = useI18n((state) => state.locale);
  const visualLocale: VisualLocale = locale === "zh" ? "zh" : "en";
  const scope = useSettings((state) => state.scope);

  const { explicit, fallback } = fieldValues(doc, fieldPath);
  const explicitItems = useMemo(() => toStringList(explicit), [explicit]);
  const fallbackItems = useMemo(() => toStringList(fallback), [fallback]);
  const overridden = isFieldOverridden(explicit, fallback, scope);
  const inheritedOnly = explicit === undefined;
  const items = inheritedOnly ? fallbackItems : explicitItems;

  const [mode, setMode] = useState<RuleMode>("plain");
  const [draft, setDraft] = useState("");
  const [expandedRule, setExpandedRule] = useState<string | null>(null);

  const trimmedDraft = draft.trim();
  const effectivePattern =
    mode === "regex"
      ? trimmedDraft.startsWith(REGEX_PREFIX)
        ? trimmedDraft.slice(REGEX_PREFIX.length).trim()
        : trimmedDraft
      : "";

  const plainCheck = useMemo(
    () => (mode === "plain" ? validatePlainRule(domain, trimmedDraft, visualLocale) : null),
    [domain, mode, trimmedDraft, visualLocale],
  );
  const regexAnalysis = useMemo(
    () => (mode === "regex" ? analyzeRegex(effectivePattern, domain, visualLocale) : null),
    [domain, mode, effectivePattern, visualLocale],
  );

  const canAdd =
    mode === "plain"
      ? Boolean(trimmedDraft && plainCheck?.ok)
      : Boolean(effectivePattern && regexAnalysis?.acceptable);

  const commitList = (next: string[]) => {
    void writeField(fieldPath, next.length === 0 && fallbackItems.length === 0 ? undefined : next);
  };

  const handleAdd = () => {
    if (!canAdd) return;
    const stored = mode === "regex" ? `${REGEX_PREFIX}${effectivePattern}` : trimmedDraft;
    if (items.includes(stored)) {
      toast.info(t("sb.rule_duplicate"));
      return;
    }
    const next = [...items, stored];
    commitList(next);
    setDraft("");
  };

  const handleRemove = (index: number) => {
    const previous = items;
    const next = items.filter((_, idx) => idx !== index);
    const nextVal = next.length === 0 && fallbackItems.length === 0 ? undefined : next;
    const restoreVal = inheritedOnly ? undefined : previous;
    if (expandedRule === items[index]) setExpandedRule(null);
    void writeSettingsWithUndo(
      (current) => setPath(current, fieldPath, nextVal),
      (current) => setPath(current, fieldPath, restoreVal),
      t("sb.rule_removed"),
      t("sb.rule_restored"),
    );
  };

  const heading = domain === "dir" ? t("sb.allowed_dirs_heading") : t("sb.allowed_cmds_heading");
  const description = domain === "dir" ? t("sb.allowed_dirs_desc") : t("sb.allowed_cmds_desc");

  return (
    <section className="space-y-1.5">
      <div className="flex items-center justify-between gap-2 px-0.5">
        <div className="min-w-0">
          <div className="flex items-center gap-1.5">
            <h3 className="text-xs font-medium text-text-tertiary">{heading}</h3>
            {items.length > 0 && (
              <span className="font-mono text-2xs tabular-nums text-text-tertiary">
                {items.length}
              </span>
            )}
            <FieldResetButton
              visible={overridden}
              onClick={() => void writeField(fieldPath, undefined)}
            />
          </div>
          <p className="mt-0.5 text-xs leading-4.5 text-muted-foreground">{description}</p>
        </div>
      </div>

      <Card className="divide-y-0 px-0 py-0">
        {/* 当前工作区参照行（仅文件夹卡片展示，让“如同工作目录默认允许”一目了然） */}
        {domain === "dir" && workspacePath && (
          <div className="flex items-center justify-between gap-3 border-b border-border-subtle px-4 py-2.5">
            <div className="flex min-w-0 items-center gap-2">
              <FolderIcon className="size-3.5 shrink-0 text-text-tertiary" />
              <span
                title={workspacePath}
                className="min-w-0 truncate font-mono text-xs text-muted-foreground"
              >
                {workspacePath}
              </span>
            </div>
            <Badge variant="secondary" className="shrink-0">
              {t("sb.workspace_badge")}
            </Badge>
          </div>
        )}

        {/* 已保存规则列表 */}
        {items.length > 0 ? (
          <div className="divide-y divide-border-subtle border-b border-border-subtle">
            {(() => {
              const seen = new Map<string, number>();
              return items.map((raw, idx) => {
                const count = seen.get(raw) ?? 0;
                seen.set(raw, count + 1);
                const parsed = splitRule(raw);
                const isRegex = parsed.mode === "regex";
                const summary = isRegex
                  ? analyzeRegex(parsed.body, domain, visualLocale).summary
                  : null;
                const isExpanded = expandedRule === raw;
                return (
                  <div key={`${raw}#${count}`} className="px-4 py-2.5">
                    <div className="group/rule flex items-start gap-2.5">
                      {domain === "dir" ? (
                        <FolderIcon className="mt-0.5 size-3.5 shrink-0 text-text-tertiary" />
                      ) : (
                        <TerminalIcon className="mt-0.5 size-3.5 shrink-0 text-text-tertiary" />
                      )}
                      <div className="min-w-0 flex-1 space-y-0.5">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <span
                            className={cn(
                              "min-w-0 break-all font-mono text-xs",
                              inheritedOnly ? "text-muted-foreground" : "text-foreground",
                            )}
                          >
                            {parsed.body}
                          </span>
                          <Badge variant={isRegex ? "brand" : "secondary"}>
                            {isRegex
                              ? t("sb.badge_regex")
                              : domain === "dir"
                                ? t("sb.badge_folder")
                                : t("sb.badge_prefix")}
                          </Badge>
                          {inheritedOnly && scope === "project" && (
                            <span className="text-2xs text-text-tertiary">
                              {t("sd.scope_global")}
                            </span>
                          )}
                        </div>
                        {summary && (
                          <p className="truncate text-xs leading-4.5 text-text-tertiary">
                            {summary}
                          </p>
                        )}
                      </div>
                      <div className="flex shrink-0 items-center gap-1">
                        {isRegex && (
                          <button
                            type="button"
                            onClick={() => setExpandedRule(isExpanded ? null : raw)}
                            className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-2xs text-text-tertiary transition-colors hover:bg-accent hover:text-foreground"
                          >
                            <span>{isExpanded ? t("sb.hide_preview") : t("sb.inspect_rule")}</span>
                            <ChevronDownIcon
                              className={cn(
                                "size-3 transition-transform duration-150",
                                isExpanded && "rotate-180",
                              )}
                            />
                          </button>
                        )}
                        <button
                          type="button"
                          onClick={() => handleRemove(idx)}
                          aria-label={`${t("sp.remove_model")} ${raw}`}
                          className="flex size-6 items-center justify-center rounded-md text-text-tertiary opacity-65 transition-opacity hover:bg-surface-hover hover:text-destructive group-hover/rule:opacity-100"
                        >
                          <XIcon className="size-3.5" />
                        </button>
                      </div>
                    </div>
                    {isRegex && (
                      <FoldPanel open={isExpanded} className="pt-2.5">
                        <RegexVisualizer
                          domain={domain}
                          pattern={parsed.body}
                          readOnly
                          showPresets={false}
                        />
                      </FoldPanel>
                    )}
                  </div>
                );
              });
            })()}
          </div>
        ) : (
          <div className="border-b border-border-subtle px-4 py-3 text-xs text-text-tertiary">
            {domain === "dir" ? t("sb.empty_dirs") : t("sb.empty_cmds")}
          </div>
        )}

        {/* 内联新增规则构建器（普通 / 正则模式切换，正则态原地展开可视化器） */}
        <div className="space-y-2.5 px-4 py-3">
          <div className="flex flex-wrap items-center gap-2">
            <SegmentedControl<RuleMode>
              size="xs"
              value={mode}
              ariaLabel={heading}
              onChange={(nextMode) => {
                setMode(nextMode);
                // 用户若已输入 `re:` 前缀，切入正则模式时自动剥离前缀减少重复操作。
                if (nextMode === "regex" && draft.trim().startsWith(REGEX_PREFIX)) {
                  setDraft(draft.trim().slice(REGEX_PREFIX.length).trim());
                }
              }}
              options={[
                {
                  value: "plain",
                  label: domain === "dir" ? t("sb.mode_folder") : t("sb.mode_prefix"),
                },
                { value: "regex", label: t("sb.mode_regex") },
              ]}
            />
            <Input
              type="text"
              value={draft}
              onChange={(event) => {
                const value = event.target.value;
                // 若在普通模式手动键入 `re:`，自动平滑切到正则模式展开即时可视化。
                if (mode === "plain" && value.startsWith(REGEX_PREFIX)) {
                  setMode("regex");
                  setDraft(value.slice(REGEX_PREFIX.length));
                  return;
                }
                setDraft(value);
              }}
              onKeyDown={(event) => {
                if (event.nativeEvent.isComposing) return;
                if (event.key === "Enter" && canAdd) {
                  event.preventDefault();
                  handleAdd();
                }
              }}
              placeholder={
                mode === "regex"
                  ? domain === "dir"
                    ? t("sb.dir_regex_placeholder")
                    : t("sb.cmd_regex_placeholder")
                  : domain === "dir"
                    ? t("sb.dir_placeholder")
                    : t("sb.cmd_placeholder")
              }
              aria-label={heading}
              autoComplete="off"
              spellCheck={false}
              className="h-8 min-w-0 basis-44 flex-1 rounded-lg font-mono text-xs shadow-none"
            />
            <Button
              type="button"
              size="xs"
              variant={canAdd ? "default" : "secondary"}
              disabled={!canAdd}
              onClick={handleAdd}
              className="h-8 shrink-0 px-3"
            >
              <PlusIcon className="size-3.5" />
              {t("common.add")}
            </Button>
          </div>

          {mode === "plain" && plainCheck?.error && (
            <p className="text-xs leading-4.5 text-destructive">{plainCheck.error}</p>
          )}
          {mode === "plain" && plainCheck?.hint && (
            <p className="text-xs leading-4.5 text-text-tertiary">{plainCheck.hint}</p>
          )}

          <FoldPanel open={mode === "regex"}>
            <div className="space-y-1.5">
              <RegexVisualizer
                domain={domain}
                pattern={effectivePattern}
                analysis={regexAnalysis ?? undefined}
                onChangePattern={(next) => setDraft(next)}
              />
              {domain === "dir" && (
                <p className="px-0.5 text-2xs leading-4 text-text-tertiary">
                  {t("sb.regex_mount_note")}
                </p>
              )}
            </div>
          </FoldPanel>
        </div>
      </Card>
    </section>
  );
}

function ReadOnlyFolders({ doc, field }: { doc: SettingsDocument; field: ConfigField }) {
  const t = useT();
  const { explicit, fallback } = fieldValues(doc, field.path);
  const entries = explicit ?? fallback;
  if (!Array.isArray(entries) || entries.length === 0) return null;
  return (
    <section className="flex flex-col gap-1.5">
      <h3 className="px-0.5 text-xs font-medium text-text-tertiary">{field.label}</h3>
      <p className="break-words px-0.5 text-xs text-muted-foreground">{field.description}</p>
      <Card>
        {entries.map((entry) => (
          <div key={entry.path} className="flex items-center gap-2 px-3 py-2">
            <code className="min-w-0 flex-1 break-all text-mono">{entry.resolved}</code>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={`${t("sb.revoke_read")} ${entry.path}`}
              onClick={() =>
                void writeField(
                  field.path,
                  entries.filter((item) => item !== entry),
                )
              }
            >
              <XIcon />
            </Button>
          </div>
        ))}
      </Card>
    </section>
  );
}
export function SandboxSection({
  doc,
  fields,
  cwd,
  onlyMatched = false,
}: {
  doc: SettingsDocument;
  fields: ConfigField[];
  cwd?: string;
  /** 搜索结果视图中仅渲染命中的子卡片，避免搜 `network` 时把无关规则整块铺开。 */
  onlyMatched?: boolean;
}) {
  const t = useT();
  const scope = useSettings((state) => state.scope);

  const showDirs =
    !onlyMatched || fields.some((f) => f.path[0] === "sandbox" && f.path[1] === "allowed_dirs");
  const showCommands =
    !onlyMatched || fields.some((f) => f.path[0] === "sandbox" && f.path[1] === "allowed_commands");
  const reads = fields.find((f) => f.path[1] === "allowed_read_dirs");

  const policyFields = useMemo(
    () => fields.filter((f) => POLICY_KEYS.has(f.path[1] ?? "")),
    [fields],
  );
  const advancedPathFields = useMemo(
    () => fields.filter((f) => ADVANCED_PATH_KEYS.has(f.path[1] ?? "")),
    [fields],
  );
  const modifiedAdvancedCount = useMemo(
    () =>
      advancedPathFields.filter((field) => {
        const { explicit, fallback } = fieldValues(doc, field.path);
        return isFieldOverridden(explicit, fallback, scope);
      }).length,
    [advancedPathFields, doc, scope],
  );

  return (
    <div className="space-y-6">
      {showDirs && (
        <RuleManagerCard
          domain="dir"
          fieldPath={["sandbox", "allowed_dirs"]}
          doc={doc}
          workspacePath={cwd}
        />
      )}

      {reads && <ReadOnlyFolders doc={doc} field={reads} />}
      {showCommands && (
        <RuleManagerCard domain="command" fieldPath={["sandbox", "allowed_commands"]} doc={doc} />
      )}

      {policyFields.length > 0 && (
        <section className="space-y-1.5">
          <h3 className="px-0.5 text-xs font-medium text-text-tertiary">
            {t("sb.policy_heading")}
          </h3>
          <Card>
            {policyFields.map((field) => (
              <FieldRow key={field.path.join("\0")} field={field} doc={doc} />
            ))}
          </Card>
        </section>
      )}

      {advancedPathFields.length > 0 &&
        (onlyMatched ? (
          <section className="space-y-1.5">
            <h3 className="px-0.5 text-xs font-medium text-text-tertiary">
              {t("sb.paths_advanced_heading")}
            </h3>
            <Card>
              {advancedPathFields.map((field) => (
                <FieldRow key={field.path.join("\0")} field={field} doc={doc} />
              ))}
            </Card>
          </section>
        ) : (
          <AdvancedDisclosure
            count={advancedPathFields.length}
            modifiedCount={modifiedAdvancedCount}
          >
            <section className="space-y-1.5">
              <h3 className="px-0.5 text-xs font-medium text-text-tertiary">
                {t("sb.paths_advanced_heading")}
              </h3>
              <Card>
                {advancedPathFields.map((field) => (
                  <FieldRow key={field.path.join("\0")} field={field} doc={doc} />
                ))}
              </Card>
            </section>
          </AdvancedDisclosure>
        ))}
    </div>
  );
}
