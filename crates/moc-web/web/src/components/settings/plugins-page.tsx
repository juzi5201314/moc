// 插件页：标签栏里的独立页面，复用设置里的插件概览与 plugins.* 配置字段。

import { MobileNavButton } from "@/components/layout/app-rail";
import { useT } from "@/lib/i18n";
import { FieldList } from "./field";
import { PluginsOverview } from "./sections";
import { SaveStatus, ScopeSwitch } from "./settings-dialog";
import { SettingsLoading } from "./settings-loading";
import { useActiveSettings } from "./settings-store";

export function PluginsPage() {
  const t = useT();
  const { scope, doc, error, pending } = useActiveSettings();

  const fields = doc?.fields.filter((field) => field.path[0] === "plugins") ?? [];

  return (
    <div className="flex h-full min-h-0 flex-1 flex-col">
      <header className="flex min-h-12 shrink-0 flex-wrap items-center gap-x-2 gap-y-1.5 px-3 py-2 sm:h-12 sm:flex-nowrap sm:gap-3 sm:px-5 sm:py-0">
        <MobileNavButton />
        <h1 className="shrink-0 text-sm font-medium">{t("sd.plugins")}</h1>
        <div className="ml-auto flex min-w-0 max-w-full flex-wrap items-center justify-end gap-x-2 gap-y-1 sm:flex-nowrap sm:gap-3">
          <SaveStatus />
          <ScopeSwitch doc={doc} />
        </div>
      </header>
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto w-full max-w-[760px] space-y-8 px-4 pt-5 pb-16 sm:px-6 sm:pt-6">
          {/* 页头已有「插件」标题，正文只留一句说明，不再重复大标题。 */}
          <p className="text-sm text-muted-foreground">{t("sd.plugins_desc")}</p>
          <PluginsOverview />
          {error && (
            <p className="rounded-lg bg-destructive/5 px-3 py-2 text-ui text-destructive">
              {t("sd.load_failed", { error })}
            </p>
          )}
          {pending && <SettingsLoading />}
          {!doc && !error && !pending && (
            <p className="py-10 text-center text-ui text-text-tertiary">{t("sd.not_connected")}</p>
          )}
          {doc && fields.length > 0 && <FieldList key={scope} fields={fields} doc={doc} />}
        </div>
      </div>
    </div>
  );
}
