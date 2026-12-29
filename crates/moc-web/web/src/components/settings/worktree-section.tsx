// Worktrees 设置分区：完整覆盖 [worktree] 全部配置项（支持 Global / Project 双作用域），
// 按「存储与命名 / 编译与依赖缓存 / 文件链接与环境变量 / 生命周期与自动回收 / 高级 setup」分组展示，
// 并实时探测当前文件系统是否支持 CoW Reflink、提供一键直达 Worktree 管理弹窗入口。

import { GitForkIcon, HardDriveIcon, SparklesIcon } from "lucide-react";
import { useEffect, useMemo } from "react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import type { ConfigField, SettingsDocument } from "@/protocol/types";
import { useUi } from "@/store/ui";
import { formatWorktreeBytes, useWorktrees } from "@/store/worktrees";
import { FieldRow, fieldValues, isFieldOverridden } from "./field";
import { Card } from "./sections";
import { AdvancedDisclosure } from "./settings-controls";
import { useSettings } from "./settings-store";

const STORAGE_KEYS = new Set(["base_dir", "branch_prefix"]);
const CACHING_KEYS = new Set(["cargo_target", "cow_clone_deps", "offline_install_fallback"]);
const FILES_KEYS = new Set(["copy_ignored", "symlink", "env"]);
const SETUP_KEYS = new Set(["setup"]);
const LIFECYCLE_KEYS = new Set([
  "auto_gc_enabled",
  "auto_gc_grace_hours",
  "warn_max_per_repo",
  "warn_max_disk_mib",
]);

function keyOf(field: ConfigField): string {
  return field.path[1] ?? "";
}

export function WorktreeSection({
  doc,
  fields,
  onlyMatched,
}: {
  doc: SettingsDocument;
  fields: ConfigField[];
  onlyMatched?: boolean;
}) {
  const t = useT();
  const scope = useSettings((state) => state.scope);
  const cwd = useSettings((state) => state.cwd);
  const cowSupported = useWorktrees((state) => state.cowSupported);
  const fsLabel = useWorktrees((state) => state.fsLabel);
  const entries = useWorktrees((state) => state.entries);
  const totalDiskBytes = useWorktrees((state) => state.totalDiskBytes);

  useEffect(() => {
    void useWorktrees.getState().refresh(cwd || undefined, !cwd);
  }, [cwd]);

  const groups = useMemo(() => {
    const storage: ConfigField[] = [];
    const caching: ConfigField[] = [];
    const files: ConfigField[] = [];
    const setup: ConfigField[] = [];
    const lifecycle: ConfigField[] = [];
    const other: ConfigField[] = [];
    for (const field of fields) {
      const k = keyOf(field);
      if (STORAGE_KEYS.has(k)) storage.push(field);
      else if (CACHING_KEYS.has(k)) caching.push(field);
      else if (FILES_KEYS.has(k)) files.push(field);
      else if (SETUP_KEYS.has(k)) setup.push(field);
      else if (LIFECYCLE_KEYS.has(k)) lifecycle.push(field);
      else other.push(field);
    }
    return { storage, caching, files, setup, lifecycle, other };
  }, [fields]);

  const modifiedSetupCount = useMemo(
    () =>
      groups.setup.filter((field) => {
        const { explicit, fallback } = fieldValues(doc, field.path);
        return isFieldOverridden(explicit, fallback, scope);
      }).length,
    [groups.setup, doc, scope],
  );

  const openManager = () => {
    useUi.getState().set({
      settings: { open: false },
      worktrees: { open: true, cwd: cwd || undefined },
    });
  };

  return (
    <div className="space-y-6">
      {/* 环境状态摘要与管理器快捷入口 */}
      {!onlyMatched && (
        <Card className="divide-y-0 px-4 py-3">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
              {cowSupported !== null && (
                <Badge variant={cowSupported ? "brand" : "secondary"} className="gap-1">
                  <SparklesIcon className="size-3" />
                  {cowSupported ? t("wt.cow_supported") : t("wt.cow_fallback")}
                  {fsLabel ? ` (${fsLabel})` : ""}
                </Badge>
              )}
              <span className="inline-flex items-center gap-1 tabular-nums">
                <HardDriveIcon className="size-3.5 text-text-tertiary" />
                <span>
                  {entries.length} · {formatWorktreeBytes(totalDiskBytes)}
                </span>
              </span>
            </div>
            <Button size="sm" variant="secondary" className="gap-1.5" onClick={openManager}>
              <GitForkIcon className="size-3.5" />
              {t("wt.open_manager")}
            </Button>
          </div>
        </Card>
      )}

      {groups.storage.length > 0 && (
        <section className="space-y-1.5">
          <div className="px-0.5">
            <h3 className="text-xs font-medium text-text-tertiary">{t("wt.set_storage")}</h3>
            <p className="mt-0.5 text-xs leading-4.5 text-muted-foreground">
              {t("wt.set_storage_desc")}
            </p>
          </div>
          <Card>
            {groups.storage.map((field) => (
              <FieldRow key={field.path.join("\0")} field={field} doc={doc} />
            ))}
          </Card>
        </section>
      )}

      {groups.caching.length > 0 && (
        <section className="space-y-1.5">
          <div className="px-0.5">
            <h3 className="text-xs font-medium text-text-tertiary">{t("wt.set_caching")}</h3>
            <p className="mt-0.5 text-xs leading-4.5 text-muted-foreground">
              {t("wt.set_caching_desc")}
            </p>
          </div>
          <Card>
            {groups.caching.map((field) => (
              <FieldRow key={field.path.join("\0")} field={field} doc={doc} />
            ))}
          </Card>
        </section>
      )}

      {groups.files.length > 0 && (
        <section className="space-y-1.5">
          <div className="px-0.5">
            <h3 className="text-xs font-medium text-text-tertiary">{t("wt.set_files")}</h3>
            <p className="mt-0.5 text-xs leading-4.5 text-muted-foreground">
              {t("wt.set_files_desc")}
            </p>
          </div>
          <Card>
            {groups.files.map((field) => (
              <FieldRow key={field.path.join("\0")} field={field} doc={doc} />
            ))}
          </Card>
        </section>
      )}

      {groups.lifecycle.length > 0 && (
        <section className="space-y-1.5">
          <div className="px-0.5">
            <h3 className="text-xs font-medium text-text-tertiary">{t("wt.set_lifecycle")}</h3>
            <p className="mt-0.5 text-xs leading-4.5 text-muted-foreground">
              {t("wt.set_lifecycle_desc")}
            </p>
          </div>
          <Card>
            {groups.lifecycle.map((field) => (
              <FieldRow key={field.path.join("\0")} field={field} doc={doc} />
            ))}
          </Card>
        </section>
      )}

      {groups.setup.length > 0 &&
        (onlyMatched ? (
          <section className="space-y-1.5">
            <div className="px-0.5">
              <h3 className="text-xs font-medium text-text-tertiary">{t("wt.set_setup_title")}</h3>
              <p className="mt-0.5 text-xs leading-4.5 text-muted-foreground">
                {t("wt.set_setup_desc")}
              </p>
            </div>
            <Card>
              {groups.setup.map((field) => (
                <FieldRow key={field.path.join("\0")} field={field} doc={doc} />
              ))}
            </Card>
          </section>
        ) : (
          <AdvancedDisclosure count={groups.setup.length} modifiedCount={modifiedSetupCount}>
            <section className="space-y-1.5">
              <div className="px-0.5">
                <h3 className="text-xs font-medium text-text-tertiary">
                  {t("wt.set_setup_title")}
                </h3>
                <p className="mt-0.5 text-xs leading-4.5 text-muted-foreground">
                  {t("wt.set_setup_desc")}
                </p>
              </div>
              <Card>
                {groups.setup.map((field) => (
                  <FieldRow key={field.path.join("\0")} field={field} doc={doc} />
                ))}
              </Card>
            </section>
          </AdvancedDisclosure>
        ))}

      {groups.other.length > 0 && (
        <Card>
          {groups.other.map((field) => (
            <FieldRow key={field.path.join("\0")} field={field} doc={doc} />
          ))}
        </Card>
      )}
    </div>
  );
}
